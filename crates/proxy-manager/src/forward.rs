use http_body_util::{BodyExt, Empty, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use std::{convert::Infallible, io, net::Ipv4Addr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};

pub enum Activity {
    Tunnel,
    Http,
    Mp4 { url: String, size: Option<u64> },
}

pub struct Forwarder {
    pub port: u16,
    pub activity: mpsc::Receiver<Activity>,
    listener: JoinSet<io::Result<()>>,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

impl Forwarder {
    pub async fn bind(port: u16) -> io::Result<Self> {
        Self::listen(port, None).await
    }

    pub(super) async fn listen(
        port: u16,
        tls: Option<tokio_rustls::TlsAcceptor>,
    ) -> io::Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = socket.local_addr()?.port();
        let (signal, activity) = mpsc::channel(128);
        let (shutdown, mut stop) = tokio::sync::oneshot::channel();
        let mut listener = JoinSet::new();
        listener.spawn(async move {
            let mut connector = HttpConnector::new();
            connector.set_connect_timeout(Some(Duration::from_secs(12)));
            let client = Client::builder(TokioExecutor::new())
                .pool_max_idle_per_host(0)
                .build(connector);
            let mut connections = JoinSet::new();
            let result = loop {
                tokio::select! {
                    _ = &mut stop => break Ok(()),
                    Some(_) = connections.join_next() => {},
                    accepted = socket.accept() => match accepted {
                        Ok((stream, _)) if connections.len() < 512 => {
                            let client = client.clone();
                            if let Some(acceptor) = tls.clone() {
                                connections.spawn(async move {
                                    if let Ok(Ok(secure)) = timeout(Duration::from_secs(10), acceptor.accept(stream)).await {
                                        forward(secure, client, None, port).await;
                                    }
                                });
                            } else {
                                connections.spawn(forward(stream, client, Some(signal.clone()), port));
                            }
                        }
                        Ok(_) => {},
                        Err(error) => break Err(error),
                    }
                }
            };
            connections.shutdown().await;
            result
        });
        Ok(Self {
            port,
            activity,
            listener,
            shutdown,
        })
    }

    pub async fn stop(mut self) {
        let _ = self.shutdown.send(());
        let _ = self.listener.join_next().await;
    }
}

fn channels_host(host: &str) -> bool {
    [
        "channels.weixin.qq.com",
        "liteapp.weixin.qq.com",
        "finder.video.qq.com",
        "wxapp.tc.qq.com",
    ]
    .iter()
    .any(|domain| host.trim_end_matches('.').eq_ignore_ascii_case(domain))
}

type Body = UnsyncBoxBody<Bytes, hyper::Error>;
fn empty(status: StatusCode) -> Response<Body> {
    let body = Empty::new().map_err(|never| match never {}).boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}

async fn forward(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    client: Client<HttpConnector, Incoming>,
    signal: Option<mpsc::Sender<Activity>>,
    port: u16,
) {
    let (tx, mut rx) = mpsc::channel(1);
    let service = service_fn(move |request| {
        let call = relay(request, client.clone(), signal.clone(), tx.clone(), port);
        async move { Ok::<_, Infallible>(call.await) }
    });
    let Ok(parts) = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(20))
        .max_buf_size(65536)
        .serve_connection(TokioIo::new(stream), service)
        .without_shutdown()
        .await
    else {
        return;
    };
    // A CONNECT can be followed by the beginning of a TLS handshake in the same read.
    if let Ok(mut upstream) = rx.try_recv() {
        let mut downstream = parts.io.into_inner();
        if upstream.write_all(&parts.read_buf).await.is_ok() {
            let _ = copy_bidirectional(&mut downstream, &mut upstream).await;
        }
    }
}

async fn relay(
    mut request: Request<Incoming>,
    client: Client<HttpConnector, Incoming>,
    signal: Option<mpsc::Sender<Activity>>,
    tunnel: mpsc::Sender<TcpStream>,
    own_port: u16,
) -> Response<Body> {
    // The independent TLS listener only supports opaque CONNECT tunnels.
    if signal.is_none() && request.method() != Method::CONNECT {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    let uri = request.uri();
    let Some(authority) = uri.authority() else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let host = authority.host().trim_matches(['[', ']']);
    let port = authority.port_u16().unwrap_or(80);
    if authority.as_str().contains('@')
        || port == 0
        || (port == own_port
            && (host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|addr| addr.is_loopback())))
    {
        return empty(StatusCode::BAD_REQUEST);
    }
    let related = signal.is_some() && channels_host(host);
    if request.method() == Method::CONNECT {
        if authority.port_u16().is_none() || uri.scheme().is_some() {
            return empty(StatusCode::BAD_REQUEST);
        }
        let Ok(Ok(stream)) =
            timeout(Duration::from_secs(12), TcpStream::connect((host, port))).await
        else {
            return empty(StatusCode::BAD_GATEWAY);
        };
        if tunnel.try_send(stream).is_err() {
            return empty(StatusCode::BAD_GATEWAY);
        }
        if related && let Some(signal) = signal {
            let _ = signal.try_send(Activity::Tunnel);
        }
        return empty(StatusCode::OK);
    }
    let Some(signal) = signal else {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    };
    if uri.scheme_str() != Some("http") {
        return empty(StatusCode::BAD_REQUEST);
    }
    let Ok(host) = header::HeaderValue::from_str(authority.as_str()) else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let media = media_uri(&request);
    let headers = request.headers_mut();
    headers.insert(header::HOST, host);
    headers.remove(header::PROXY_AUTHORIZATION);
    headers.remove("proxy-connection");
    headers.remove(header::CONNECTION);
    match timeout(Duration::from_secs(120), client.request(request)).await {
        Ok(Ok(response)) => {
            if related {
                let _ = signal.try_send(Activity::Http);
            }
            if let Some(mut probe) = media.and_then(|uri| Mp4Probe::new(uri, &response)) {
                return response.map(|body| {
                    body.map_frame(move |frame| {
                        if let Some(data) = frame.data_ref() {
                            probe.push(data, &signal);
                        }
                        frame
                    })
                    .boxed_unsync()
                });
            }
            response.map(|body| body.boxed_unsync())
        }
        Ok(Err(_)) => empty(StatusCode::BAD_GATEWAY),
        Err(_) => empty(StatusCode::GATEWAY_TIMEOUT),
    }
}

fn media_uri<B>(request: &Request<B>) -> Option<hyper::Uri> {
    let uri = request.uri();
    let host = uri.host()?.trim_end_matches('.');
    if request.method() != Method::GET
        || uri.scheme_str() != Some("http")
        || !(host.eq_ignore_ascii_case("finder.video.qq.com")
            || host.eq_ignore_ascii_case("wxapp.tc.qq.com"))
        || request.headers().contains_key(header::COOKIE)
        || request.headers().contains_key(header::AUTHORIZATION)
        || uri.path_and_query()?.as_str().len() > 16000
    {
        return None;
    }
    Some(uri.clone())
}

// Keep only the MP4 box header and major brand. Never buffer or change the stream.
struct Mp4Probe {
    uri: Option<hyper::Uri>,
    size: Option<u64>,
    prefix: [u8; 12],
    used: usize,
}

impl Mp4Probe {
    fn new<B>(uri: hyper::Uri, response: &Response<B>) -> Option<Self> {
        let headers = response.headers();
        let mime = headers
            .get(header::CONTENT_TYPE)?
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim();
        if !mime.eq_ignore_ascii_case("video/mp4")
            && !mime.eq_ignore_ascii_case("application/octet-stream")
        {
            return None;
        }
        let size = match response.status() {
            StatusCode::OK => headers
                .get(header::CONTENT_LENGTH)
                .and_then(|s| s.to_str().ok()?.parse().ok()),
            StatusCode::PARTIAL_CONTENT => {
                let range = headers
                    .get(header::CONTENT_RANGE)?
                    .to_str()
                    .ok()?
                    .strip_prefix("bytes 0-")?;
                let (_, total) = range.split_once('/')?;
                total.parse().ok()
            }
            _ => return None,
        };
        Some(Self {
            uri: Some(uri),
            size,
            prefix: [0; 12],
            used: 0,
        })
    }

    fn push(&mut self, data: &[u8], events: &mpsc::Sender<Activity>) {
        if self.uri.is_none() {
            return;
        }
        let count = data.len().min(self.prefix.len() - self.used);
        self.prefix[self.used..self.used + count].copy_from_slice(&data[..count]);
        self.used += count;
        if self.used == self.prefix.len() {
            let uri = self.uri.take().unwrap();
            if &self.prefix[4..8] == b"ftyp"
                && matches!(
                    &self.prefix[8..],
                    b"isom"
                        | b"iso2"
                        | b"iso4"
                        | b"iso5"
                        | b"iso6"
                        | b"avc1"
                        | b"mp41"
                        | b"mp42"
                        | b"M4V "
                        | b"dash"
                )
            {
                let _ = events.try_send(Activity::Mp4 {
                    url: uri.to_string(),
                    size: self.size,
                });
            }
        }
    }
}

#[cfg(test)]
#[test]
fn only_known_video_hosts_trigger_refresh() {
    assert!(channels_host("Finder.Video.QQ.com."));
    assert!(!channels_host("finder.video.qq.com.example.org"));
    assert!(!channels_host("example.org"));
}

#[cfg(test)]
#[test]
fn only_anonymous_mp4_from_the_start_of_a_media_response_is_reported() {
    let url = "http://finder.video.qq.com/sample?part=1";
    let request = Request::get(url).body(()).unwrap();
    let mut response = Response::builder()
        .status(206)
        .header(header::CONTENT_RANGE, "bytes 0-15/123456")
        .header(header::CONTENT_TYPE, "video/mp4; charset=binary")
        .body(())
        .unwrap();
    let (tx, mut events) = mpsc::channel(4);
    let mut probe = Mp4Probe::new(media_uri(&request).unwrap(), &response).unwrap();
    probe.push(b"\0\0\0\x10ft", &tx);
    assert!(events.try_recv().is_err());
    probe.push(b"ypisom\0\0\0\0", &tx);
    probe.push(b"trailing data", &tx);
    let Activity::Mp4 { url: found, size } = events.try_recv().unwrap() else {
        panic!("expected MP4")
    };
    assert_eq!(found, url);
    assert_eq!(size, Some(123456));
    assert!(events.try_recv().is_err());
    for input in [
        &b"<html>error</html>"[..],
        b"\0\0\0\x10ftypavif",
        b"\0\0\0\x10ftypheic",
    ] {
        let mut probe = Mp4Probe::new(media_uri(&request).unwrap(), &response).unwrap();
        probe.push(input, &tx);
        assert!(events.try_recv().is_err());
    }
    response
        .headers_mut()
        .insert(header::CONTENT_RANGE, "bytes 16-31/123456".parse().unwrap());
    assert!(Mp4Probe::new(media_uri(&request).unwrap(), &response).is_none());
    *response.status_mut() = StatusCode::FORBIDDEN;
    assert!(Mp4Probe::new(media_uri(&request).unwrap(), &response).is_none());
    for denied in [
        Request::get("http://finder.video.qq.com.invalid/a")
            .body(())
            .unwrap(),
        Request::get(url)
            .header(header::COOKIE, "session=private")
            .body(())
            .unwrap(),
        Request::get(url)
            .header(header::AUTHORIZATION, "private")
            .body(())
            .unwrap(),
        Request::post(url).body(()).unwrap(),
        Request::get("https://finder.video.qq.com/a")
            .body(())
            .unwrap(),
    ] {
        assert!(media_uri(&denied).is_none());
    }
}
