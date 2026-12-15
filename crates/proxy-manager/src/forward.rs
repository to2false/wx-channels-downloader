use crate::CertificateAuthority;
use flate2::read::{GzDecoder, ZlibDecoder};
use http_body_util::{BodyExt, Empty, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body as HttpBody, Bytes, Frame, Incoming, SizeHint},
    client::conn::http1 as client_http1,
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo, TokioTimer},
};
use std::{
    convert::Infallible,
    io::{self, Read as _},
    net::Ipv4Addr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::{Mutex, mpsc},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

pub enum Activity {
    Tunnel,
    Http,
    Mp4 { url: String, size: Option<u64> },
    Wechat { path: String, body: Vec<u8> },
}

pub struct Forwarder {
    pub port: u16,
    pub activity: mpsc::Receiver<Activity>,
    listener: JoinSet<io::Result<()>>,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

impl Forwarder {
    pub async fn bind(port: u16) -> io::Result<Self> {
        Self::listen(port, None, None).await
    }

    pub async fn bind_with_ca(port: u16, ca: CertificateAuthority) -> io::Result<Self> {
        Self::listen(port, None, Some(ca)).await
    }

    pub(super) async fn listen(
        port: u16,
        tls: Option<tokio_rustls::TlsAcceptor>,
        mitm: Option<CertificateAuthority>,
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
                                        forward(secure, client, None, port, None).await;
                                    }
                                });
                            } else {
                                connections.spawn(forward(stream, client, Some(signal.clone()), port, mitm.clone()));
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
    let host = host.trim_end_matches('.');
    [
        "channels.weixin.qq.com",
        "liteapp.weixin.qq.com",
        "finder.video.qq.com",
        "wxapp.tc.qq.com",
    ]
    .iter()
    .any(|domain| {
        host.eq_ignore_ascii_case(domain)
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
    })
}

type Body = UnsyncBoxBody<Bytes, hyper::Error>;
const MAX_JSON_BODY: usize = 4 * 1024 * 1024;

enum Tunnel {
    Opaque(TcpStream),
    Mitm {
        stream: TcpStream,
        host: String,
        ca: CertificateAuthority,
    },
}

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
    mitm: Option<CertificateAuthority>,
) {
    let (tx, mut rx) = mpsc::channel(1);
    let forward_signal = signal.clone();
    let service = service_fn(move |request| {
        let call = relay(
            request,
            client.clone(),
            forward_signal.clone(),
            tx.clone(),
            port,
            mitm.clone(),
        );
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
    if let Ok(tunnel) = rx.try_recv() {
        let downstream = parts.io.into_inner();
        match tunnel {
            Tunnel::Opaque(mut upstream) => {
                let mut downstream = downstream;
                if upstream.write_all(&parts.read_buf).await.is_ok() {
                    let _ = copy_bidirectional(&mut downstream, &mut upstream).await;
                }
            }
            Tunnel::Mitm { stream, host, ca } => {
                let downstream = PrefixedIo::new(downstream, parts.read_buf);
                intercept(downstream, stream, host, ca, signal).await;
            }
        }
    }
}

struct PrefixedIo<S> {
    prefix: Bytes,
    inner: S,
}

impl<S> PrefixedIo<S> {
    fn new(inner: S, prefix: Bytes) -> Self {
        Self { prefix, inner }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedIo<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.prefix.is_empty() {
            let size = self.prefix.len().min(buf.remaining());
            buf.put_slice(&self.prefix.split_to(size));
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedIo<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn intercept(
    downstream: impl AsyncRead + AsyncWrite + Unpin,
    upstream: TcpStream,
    host: String,
    ca: CertificateAuthority,
    signal: Option<mpsc::Sender<Activity>>,
) {
    let Ok((acceptor, _)) = ca.tls(&host) else {
        return;
    };
    let Ok(Ok(downstream)) = timeout(Duration::from_secs(10), acceptor.accept(downstream)).await
    else {
        return;
    };
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let Ok(builder) =
        ClientConfig::builder_with_provider(rustls_graviola::default_provider().into())
            .with_safe_default_protocol_versions()
    else {
        return;
    };
    let config = builder.with_root_certificates(roots).with_no_client_auth();
    let connector = TlsConnector::from(Arc::new(config));
    let Ok(name) = ServerName::try_from(host.clone()) else {
        return;
    };
    let Ok(Ok(upstream)) =
        timeout(Duration::from_secs(12), connector.connect(name, upstream)).await
    else {
        return;
    };
    let Ok((sender, connection)) = client_http1::handshake(TokioIo::new(upstream)).await else {
        return;
    };
    tokio::spawn(async move {
        let _ = connection.await;
    });
    if let Some(signal) = &signal {
        let _ = signal.try_send(Activity::Tunnel);
    }
    let sender = Arc::new(Mutex::new(sender));
    let service = service_fn(move |request| {
        let sender = sender.clone();
        let host = host.clone();
        let signal = signal.clone();
        async move { Ok::<_, Infallible>(mitm_relay(request, sender, host, signal).await) }
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(20))
        .max_buf_size(65536)
        .serve_connection(TokioIo::new(downstream), service)
        .await;
}

async fn mitm_relay(
    mut request: Request<Incoming>,
    sender: Arc<Mutex<client_http1::SendRequest<Incoming>>>,
    host: String,
    signal: Option<mpsc::Sender<Activity>>,
) -> Response<Body> {
    let path = request
        .uri()
        .path_and_query()
        .map(|value| value.as_str().to_owned())
        .unwrap_or_else(|| "/".into());
    let media = media_uri_for(&host, &request, "https");
    let headers = request.headers_mut();
    headers.remove(header::PROXY_AUTHORIZATION);
    headers.remove("proxy-connection");
    headers.remove(header::CONNECTION);
    headers.insert(
        header::ACCEPT_ENCODING,
        header::HeaderValue::from_static("identity"),
    );
    let response = timeout(
        Duration::from_secs(120),
        sender.lock().await.send_request(request),
    )
    .await;
    let Ok(Ok(response)) = response else {
        return empty(StatusCode::BAD_GATEWAY);
    };
    if let Some(signal) = &signal {
        let _ = signal.try_send(Activity::Http);
    }
    if let Some(mut probe) = media.and_then(|uri| Mp4Probe::new(uri, &response)) {
        let Some(signal) = signal else {
            return response.map(|body| body.boxed_unsync());
        };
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
    if may_contain_json(&response)
        && response.body().size_hint().lower() <= MAX_JSON_BODY as u64
        && let Some(signal) = signal
    {
        let encoding = response
            .headers()
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if matches!(encoding.as_str(), "" | "identity" | "gzip" | "deflate") {
            return response.map(|inner| {
                JsonBody {
                    inner,
                    encoding,
                    signal,
                    path,
                    buffer: Some(Vec::new()),
                }
                .boxed_unsync()
            });
        }
    }
    response.map(|body| body.boxed_unsync())
}

// Forward each frame immediately. Only the optional copy used for discovery is bounded.
struct JsonBody {
    inner: Incoming,
    encoding: String,
    signal: mpsc::Sender<Activity>,
    path: String,
    buffer: Option<Vec<u8>>,
}

impl HttpBody for JsonBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        let this = self.get_mut();
        let frame = std::task::ready!(Pin::new(&mut this.inner).poll_frame(cx));
        match &frame {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref()
                    && let Some(buffer) = &mut this.buffer
                {
                    if data.len() > MAX_JSON_BODY - buffer.len() {
                        this.buffer = None;
                    } else {
                        buffer.extend_from_slice(data);
                    }
                }
            }
            Some(Err(_)) => this.buffer = None,
            None => {}
        }
        // Hyper may stop polling at the last data frame of a fixed-length response.
        if (frame.is_none() || this.inner.is_end_stream())
            && let Some(bytes) = this.buffer.take()
            && let Some(body) = decoded_json_body(&this.encoding, bytes)
            && matches!(
                body.iter().find(|b| !b.is_ascii_whitespace()),
                Some(b'{') | Some(b'[')
            )
        {
            let _ = this.signal.try_send(Activity::Wechat {
                path: std::mem::take(&mut this.path),
                body,
            });
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

fn decoded_json_body(encoding: &str, body: Vec<u8>) -> Option<Vec<u8>> {
    let decoder: Box<dyn std::io::Read> = match encoding {
        "" | "identity" => return Some(body),
        "gzip" => Box::new(GzDecoder::new(body.as_slice())),
        "deflate" => Box::new(ZlibDecoder::new(body.as_slice())),
        _ => return None,
    };
    let mut decoded = Vec::new();
    decoder
        .take(MAX_JSON_BODY as u64 + 1)
        .read_to_end(&mut decoded)
        .ok()?;
    (decoded.len() <= MAX_JSON_BODY).then_some(decoded)
}

fn may_contain_json<B>(response: &Response<B>) -> bool {
    let Some(value) = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let mime = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "application/json" | "text/json" | "text/plain"
    ) || mime.ends_with("+json")
}

async fn relay(
    mut request: Request<Incoming>,
    client: Client<HttpConnector, Incoming>,
    signal: Option<mpsc::Sender<Activity>>,
    tunnel_tx: mpsc::Sender<Tunnel>,
    own_port: u16,
    mitm: Option<CertificateAuthority>,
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
        let tunnel = if related {
            if let Some(ca) = mitm {
                Tunnel::Mitm {
                    stream,
                    host: host.trim_end_matches('.').to_owned(),
                    ca,
                }
            } else {
                Tunnel::Opaque(stream)
            }
        } else {
            Tunnel::Opaque(stream)
        };
        if tunnel_tx.try_send(tunnel).is_err() {
            return empty(StatusCode::BAD_GATEWAY);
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
    if uri.scheme_str() != Some("http") {
        return None;
    }
    media_uri_for(host, request, "http")
}

fn media_uri_for<B>(host: &str, request: &Request<B>, scheme: &str) -> Option<hyper::Uri> {
    if request.method() != Method::GET
        || !(host.eq_ignore_ascii_case("finder.video.qq.com")
            || host.eq_ignore_ascii_case("wxapp.tc.qq.com"))
        || request.headers().contains_key(header::COOKIE)
        || request.headers().contains_key(header::AUTHORIZATION)
        || request.uri().path_and_query()?.as_str().len() > 16000
    {
        return None;
    }
    let path = request.uri().path_and_query()?.as_str();
    hyper::Uri::builder()
        .scheme(scheme)
        .authority(host)
        .path_and_query(path)
        .build()
        .ok()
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
    assert!(channels_host("media.finder.video.qq.com"));
    assert!(!channels_host("finder.video.qq.com.example.org"));
    assert!(!channels_host("example.org"));
}

#[cfg(test)]
#[test]
fn json_mime_types_include_vendor_json() {
    let response = Response::builder()
        .header(
            header::CONTENT_TYPE,
            "application/problem+json; charset=utf-8",
        )
        .body(())
        .unwrap();
    assert!(may_contain_json(&response));
}

#[tokio::test]
async fn chunked_json_forwards_before_eof_and_stops_collecting_at_limit() {
    use tokio::io::{AsyncBufReadExt, BufReader, duplex};
    for size in [MAX_JSON_BODY, MAX_JSON_BODY + 1] {
        let (client, origin) = duplex(16384);
        let (mut sender, connection) = client_http1::handshake(TokioIo::new(client)).await.unwrap();
        tokio::spawn(connection);
        let (send_tail, wait) = tokio::sync::oneshot::channel();
        let writer = tokio::spawn(async move {
            let mut stream = BufReader::new(origin);
            let mut line = String::new();
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let stream = stream.get_mut();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n[\r\n")
                .await
                .unwrap();
            wait.await.unwrap();
            stream
                .write_all(format!("{:x}\r\n", size - 1).as_bytes())
                .await
                .unwrap();
            stream.write_all(&vec![b' '; size - 2]).await.unwrap();
            stream.write_all(b"]\r\n0\r\n\r\n").await.unwrap();
        });
        let response = sender
            .send_request(Request::new(Empty::<Bytes>::new()))
            .await
            .unwrap();
        let (signal, mut events) = mpsc::channel(1);
        let mut body = JsonBody {
            inner: response.into_body(),
            encoding: String::new(),
            signal,
            path: "/".into(),
            buffer: Some(Vec::new()),
        };
        let first = timeout(Duration::from_secs(2), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first.data_ref().unwrap().as_ref(), b"[");
        assert!(events.try_recv().is_err());
        send_tail.send(()).unwrap();
        let tail = body.collect().await.unwrap().to_bytes();
        writer.await.unwrap();
        assert_eq!(tail.len(), size - 1);
        assert_eq!(tail.last(), Some(&b']'));
        if size == MAX_JSON_BODY {
            let Activity::Wechat { body, .. } = events.try_recv().unwrap() else {
                panic!("expected JSON")
            };
            assert_eq!(&body[1..], tail.as_ref());
        }
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn gzip_json_body_is_decoded_with_a_size_limit() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    for size in [MAX_JSON_BODY, MAX_JSON_BODY + 1] {
        let raw = format!("{{\"data\":\"{}\"}}", "x".repeat(size - 11));
        assert_eq!(raw.len(), size);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(raw.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let decoded = decoded_json_body("gzip", compressed);
        assert_eq!(
            decoded.as_deref(),
            (size == MAX_JSON_BODY).then_some(raw.as_bytes())
        );
    }
}

#[test]
fn http_deflate_uses_zlib_framing() {
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(br#"{"data":[]}"#).unwrap();
    assert_eq!(
        decoded_json_body("deflate", encoder.finish().unwrap()),
        Some(br#"{"data":[]}"#.to_vec())
    );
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
