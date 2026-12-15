use super::{Catalog, MAX_BODY, MAX_ITEMS};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde_json::{Value, json};
use std::{convert::Infallible, io, net::Ipv4Addr, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};

pub struct Receiver {
    pub port: u16,
    batches: mpsc::Receiver<Catalog>,
    shutdown: oneshot::Sender<()>,
    listener: JoinSet<io::Result<()>>,
}

impl Receiver {
    pub async fn bind(port: u16) -> io::Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = socket.local_addr()?.port();
        let (tx, batches) = mpsc::channel(8);
        let (shutdown, mut stop) = oneshot::channel();
        let mut listener = JoinSet::new();
        listener.spawn(async move {
            let mut connections = JoinSet::new();
            let result = loop {
                tokio::select! {
                    _ = &mut stop => break Ok(()),
                    Some(_) = connections.join_next() => {},
                    accepted = socket.accept(), if connections.len() < 8 => {
                        let (stream, _) = match accepted {
                            Ok(client) => client,
                            Err(error) => break Err(error),
                        };
                        let tx = tx.clone();
                        connections.spawn(async move {
                            let handler = service_fn(move |request| {
                                let tx = tx.clone();
                                async move { Ok::<_, Infallible>(receive(request, port, tx).await) }
                            });
                            let mut http = http1::Builder::new();
                            http.keep_alive(false).timer(TokioTimer::new())
                                .header_read_timeout(Duration::from_secs(5)).max_buf_size(32768);
                            let _ = timeout(Duration::from_secs(10), http.serve_connection(TokioIo::new(stream), handler)).await;
                        });
                    }
                }
            };
            connections.shutdown().await;
            result
        });
        Ok(Self {
            port,
            batches,
            shutdown,
            listener,
        })
    }

    pub async fn recv(&mut self) -> Option<Catalog> {
        self.batches.recv().await
    }

    pub async fn stop(mut self) {
        let _ = self.shutdown.send(());
        let _ = self.listener.join_next().await;
    }
}

type Reply = Response<Full<Bytes>>;

fn reply(status: StatusCode, data: Value) -> Reply {
    let code = if status.is_success() {
        0
    } else {
        status.as_u16()
    };
    let body = json!({"code":code,"msg":status.canonical_reason().unwrap_or_default(),"data":data});
    let mut res = Response::new(Full::new(Bytes::from(body.to_string())));
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    res
}

async fn receive(req: Request<Incoming>, port: u16, tx: mpsc::Sender<Catalog>) -> Reply {
    let error = |status| reply(status, json!({}));
    if req.uri().path() != "/api/browse_history/create" {
        return error(StatusCode::NOT_FOUND);
    }
    if req.method() != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED);
    }
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if req.headers().contains_key(header::ORIGIN)
        || (host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}"))
    {
        return error(StatusCode::FORBIDDEN);
    }
    if !req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
    {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let Ok(body) = Limited::new(req.into_body(), MAX_BODY).collect().await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE);
    };
    let Ok(value) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
        return error(StatusCode::BAD_REQUEST);
    };
    let Some(objects) = value["objects"]
        .as_array()
        .filter(|list| (1..=MAX_ITEMS).contains(&list.len()))
    else {
        return error(StatusCode::BAD_REQUEST);
    };
    let mut batch = Catalog::default();
    for item in objects {
        if item["platform"] == "wxchannels"
            && matches!(item["content"], Value::Object(_) | Value::String(_))
        {
            batch.parse(&item["content"]);
        }
    }
    let count = batch.items.len();
    if count > 0 && tx.try_send(batch).is_err() {
        return error(StatusCode::SERVICE_UNAVAILABLE);
    }
    reply(
        StatusCode::OK,
        json!({"created_count":count,"skipped_count":objects.len().saturating_sub(count),"failed_count":0}),
    )
}
