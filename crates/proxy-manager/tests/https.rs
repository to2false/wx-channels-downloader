use proxy_manager::HttpsProxy;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, pem::PemObject},
    },
};

fn client(cert: CertificateDer<'static>) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let config = ClientConfig::builder_with_provider(rustls_graviola::default_provider().into())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(std::sync::Arc::new(config))
}

#[tokio::test]
async fn explicit_proxy_trust_and_end_to_end_tls_are_independent() {
    let dir = tempfile::tempdir().unwrap();
    let proxy = HttpsProxy::start(dir.path()).await.unwrap();
    let port = proxy.port();
    let address = ("127.0.0.1", port);
    let cert = CertificateDer::from_pem_file(proxy.certificate()).unwrap();
    let pem = std::fs::read_to_string(proxy.certificate()).unwrap();
    assert!(!pem.contains("PRIVATE KEY"));
    // A second independent TLS service provides the destination certificate.
    let destination = HttpsProxy::start(dir.path()).await.unwrap();
    let target = CertificateDer::from_pem_file(destination.certificate()).unwrap();
    assert_ne!(cert, target);
    let check = proxy.certificate_check();
    std::fs::copy(destination.certificate(), proxy.certificate()).unwrap();
    assert_eq!(
        check.verify().unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    std::fs::write(proxy.certificate(), pem).unwrap();
    for (root, name) in [(target.clone(), "localhost"), (cert.clone(), "example.org")] {
        let stream = TcpStream::connect(address).await.unwrap();
        assert!(
            client(root)
                .connect(name.try_into().unwrap(), stream)
                .await
                .is_err()
        );
    }
    let mut outer = client(cert.clone())
        .connect(
            "127.0.0.1".try_into().unwrap(),
            TcpStream::connect(address).await.unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(outer.get_ref().1.peer_certificates().unwrap(), &[cert]);
    let host = format!("127.0.0.1:{}", destination.port());
    outer
        .write_all(format!("CONNECT {host} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = Vec::new();
    while !response.ends_with(b"\r\n\r\n") && response.len() < 4096 {
        response.push(outer.read_u8().await.unwrap());
    }
    assert!(response.starts_with(b"HTTP/1.1 200"));
    let mut inner = client(target.clone())
        .connect("localhost".try_into().unwrap(), outer)
        .await
        .unwrap();
    assert_eq!(inner.get_ref().1.peer_certificates().unwrap(), &[target]);
    inner
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut status = [0; 12];
    inner.read_exact(&mut status).await.unwrap();
    assert_eq!(&status, b"HTTP/1.1 405");
    proxy.stop().await.unwrap();
    assert!(TcpStream::connect(address).await.is_err());
    destination.stop().await.unwrap();
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}
