use proxy_manager::Forwarder;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

#[tokio::test]
async fn tunnel_preserves_early_bytes_and_http_forwards_only_origin_headers() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = origin.local_addr().unwrap();
    let mut proxy = Forwarder::bind(0).await.unwrap();
    let port = proxy.port;
    let mut tunnel = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tunnel
        .write_all(format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n\r\nfirst").as_bytes())
        .await
        .unwrap();
    let (mut server, _) = origin.accept().await.unwrap();
    let mut buf = [0; 5];
    server.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"first");
    server.write_all(b"reply").await.unwrap();
    server.shutdown().await.unwrap();
    let mut reply = String::new();
    tunnel.read_to_string(&mut reply).await.unwrap();
    assert!(
        reply.starts_with("HTTP/1.1 200") && reply.ends_with("\r\n\r\nreply"),
        "{reply}"
    );

    let mut http = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    http.write_all(format!("GET http://{addr}/movie?a=1 HTTP/1.1\r\nHost: {addr}\r\nProxy-Authorization: secret\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let (mut server, _) = origin.accept().await.unwrap();
    let mut buf = [0; 2048];
    let n = server.read(&mut buf).await.unwrap();
    let req = String::from_utf8_lossy(&buf[..n]);
    assert!(req.starts_with("GET /movie?a=1 HTTP/1.1"));
    assert!(!req.contains("secret"));
    server
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nbody")
        .await
        .unwrap();
    let mut reply = String::new();
    http.read_to_string(&mut reply).await.unwrap();
    assert!(reply.ends_with("\r\n\r\nbody"));
    assert!(matches!(
        proxy.activity.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    proxy.stop().await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}
