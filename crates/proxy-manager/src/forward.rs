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
    io::{AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinSet,
    time::timeout,
};

pub struct Forwarder {
    pub port: u16,
    pub activity: watch::Receiver<()>,
    listener: JoinSet<io::Result<()>>,
    shutdown: tokio::sync::oneshot::Sender<()>,
}

impl Forwarder {
    pub async fn bind(port: u16) -> io::Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = socket.local_addr()?.port();
        let (signal, activity) = watch::channel(());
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
                            connections.spawn(forward(stream, client.clone(), signal.clone(), port));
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
    stream: TcpStream,
    client: Client<HttpConnector, Incoming>,
    signal: watch::Sender<()>,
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
    signal: watch::Sender<()>,
    tunnel: mpsc::Sender<TcpStream>,
    own_port: u16,
) -> Response<Body> {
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
    let related = channels_host(host);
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
        if related {
            signal.send_replace(());
        }
        return empty(StatusCode::OK);
    }
    if uri.scheme_str() != Some("http") {
        return empty(StatusCode::BAD_REQUEST);
    }
    let Ok(host) = header::HeaderValue::from_str(authority.as_str()) else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let headers = request.headers_mut();
    headers.insert(header::HOST, host);
    headers.remove(header::PROXY_AUTHORIZATION);
    headers.remove("proxy-connection");
    headers.remove(header::CONNECTION);
    match timeout(Duration::from_secs(120), client.request(request)).await {
        Ok(Ok(response)) => {
            if related {
                signal.send_replace(());
            }
            response.map(|body| body.boxed_unsync())
        }
        Ok(Err(_)) => empty(StatusCode::BAD_GATEWAY),
        Err(_) => empty(StatusCode::GATEWAY_TIMEOUT),
    }
}

#[cfg(test)]
#[test]
fn only_known_video_hosts_trigger_refresh() {
    assert!(channels_host("Finder.Video.QQ.com."));
    assert!(!channels_host("finder.video.qq.com.example.org"));
    assert!(!channels_host("example.org"));
}
