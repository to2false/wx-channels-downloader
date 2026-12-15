use crate::Forwarder;
use graviola::{hashing::Sha256, signing::ecdsa};
use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyUsagePurpose, PublicKeyData};
use sha2::Digest;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tempfile::NamedTempFile;
use time::OffsetDateTime;
use tokio::time::Instant;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
};
use zeroize::Zeroizing;

const LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

// rcgen encodes X.509. Use the same Rust crypto provider as the download client.
struct LocalKey {
    key: ecdsa::SigningKey<ecdsa::P256>,
    public: [u8; 65],
}

impl PublicKeyData for LocalKey {
    fn der_bytes(&self) -> &[u8] {
        &self.public
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for LocalKey {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.key
            .sign_asn1::<Sha256>(&[msg], &mut [0; 72])
            .map(Vec::from)
            .map_err(|_| rcgen::Error::RemoteKeyError)
    }
}

fn identity() -> io::Result<(TlsAcceptor, rcgen::Certificate)> {
    let key = ecdsa::SigningKey::<ecdsa::P256>::generate().map_err(io::Error::other)?;
    let signer = LocalKey {
        public: key.private_key.public_key_uncompressed(),
        key,
    };
    let mut params = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()])
        .map_err(io::Error::other)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Channels Local HTTPS Proxy");
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.serial_number = Some(rcgen::SerialNumber::from_slice(
        &sha2::Sha256::digest(signer.public)[..16],
    ));
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::from_secs(60);
    params.not_after = now + LIFETIME;
    let cert = params.self_signed(&signer).map_err(io::Error::other)?;
    let mut buf = Zeroizing::new([0; 256]);
    let private = signer
        .key
        .to_pkcs8_der(&mut buf[..])
        .map_err(io::Error::other)?;
    let mut config =
        ServerConfig::builder_with_provider(rustls_graviola::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(private.to_vec()).into(),
            )
            .map_err(io::Error::other)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(std::sync::Arc::new(config)), cert))
}

pub struct HttpsProxy {
    listener: Forwarder,
    pem: NamedTempFile,
    cert: rcgen::Certificate,
    expires: Instant,
}

pub struct CertificateCheck {
    path: PathBuf,
    expected: String,
}

impl CertificateCheck {
    pub fn verify(self) -> io::Result<bool> {
        if std::fs::read(&self.path)? != self.expected.as_bytes() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "证书文件与当前代理不符",
            ));
        }
        // Evaluate the local TLS server identity without supplying a trust anchor.
        let result = Command::new("/usr/bin/security")
            .args([
                "verify-cert",
                "-p",
                "ssl",
                "-n",
                "127.0.0.1",
                "-L",
                "-R",
                "offline",
                "-c",
            ])
            .arg(self.path)
            .output()?;
        match result.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(format!(
                "系统证书检查异常退出（{}）",
                result.status
            ))),
        }
    }
}

impl HttpsProxy {
    pub async fn start(dir: &Path) -> io::Result<Self> {
        let expires = Instant::now() + LIFETIME;
        let (tls, cert) = identity()?;
        std::fs::create_dir_all(dir)?;
        let mut pem = tempfile::Builder::new()
            .prefix("local-https-")
            .suffix(".pem")
            .tempfile_in(dir)?;
        pem.write_all(cert.pem().as_bytes())?;
        let listener = Forwarder::listen(0, Some(tls)).await?;
        Ok(Self {
            listener,
            pem,
            cert,
            expires,
        })
    }

    pub fn certificate(&self) -> &Path {
        self.pem.path()
    }

    pub fn fingerprint(&self) -> String {
        format!("{:X}", sha2::Sha256::digest(self.cert.der()))
    }

    pub fn certificate_check(&self) -> CertificateCheck {
        CertificateCheck {
            path: self.certificate().to_owned(),
            expected: self.cert.pem(),
        }
    }

    pub fn port(&self) -> u16 {
        self.listener.port
    }

    pub async fn wait_closed(&mut self) -> &'static str {
        tokio::select! {
            _ = tokio::time::sleep_until(self.expires) => "本机 HTTPS 代理证书已到期，请重新启动代理",
            _ = self.listener.activity.recv() => "本机 HTTPS 代理监听已中断",
        }
    }

    pub async fn stop(self) -> io::Result<()> {
        self.listener.stop().await;
        self.pem.close()
    }
}
