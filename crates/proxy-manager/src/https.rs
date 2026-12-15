use crate::Forwarder;
use graviola::{hashing::Sha256, signing::ecdsa};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyUsagePurpose,
    PublicKeyData,
};
use sha2::Digest;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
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

impl LocalKey {
    fn private_key(&self) -> io::Result<Vec<u8>> {
        let mut buf = Zeroizing::new([0; 256]);
        self.key
            .to_pkcs8_der(&mut buf[..])
            .map(|der| der.to_vec())
            .map_err(io::Error::other)
    }
}

fn root_issuer() -> io::Result<rcgen::CertifiedIssuer<'static, LocalKey>> {
    let key = ecdsa::SigningKey::<ecdsa::P256>::generate().map_err(io::Error::other)?;
    let root_signer = LocalKey {
        public: key.private_key.public_key_uncompressed(),
        key,
    };
    let now = OffsetDateTime::now_utc();
    let mut root_params = CertificateParams::new(Vec::<String>::new()).map_err(io::Error::other)?;
    root_params.distinguished_name = rcgen::DistinguishedName::new();
    root_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Channels Local HTTPS Root CA");
    root_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    root_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    root_params.serial_number = Some(rcgen::SerialNumber::from_slice(
        &sha2::Sha256::digest(root_signer.public)[..16],
    ));
    root_params.not_before = now - Duration::from_secs(60);
    root_params.not_after = now + LIFETIME;
    rcgen::CertifiedIssuer::self_signed(root_params, root_signer).map_err(io::Error::other)
}

fn leaf(
    issuer: &rcgen::CertifiedIssuer<'static, LocalKey>,
    hosts: Vec<String>,
) -> io::Result<(TlsAcceptor, rcgen::Certificate)> {
    let key = ecdsa::SigningKey::<ecdsa::P256>::generate().map_err(io::Error::other)?;
    let leaf_signer = LocalKey {
        public: key.private_key.public_key_uncompressed(),
        key,
    };
    let mut leaf_params = CertificateParams::new(hosts).map_err(io::Error::other)?;
    leaf_params.distinguished_name = rcgen::DistinguishedName::new();
    leaf_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Channels Local HTTPS Proxy");
    leaf_params.is_ca = IsCa::ExplicitNoCa;
    leaf_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf_params.serial_number = Some(rcgen::SerialNumber::from_slice(
        &sha2::Sha256::digest(leaf_signer.public)[..16],
    ));
    let now = OffsetDateTime::now_utc();
    leaf_params.not_before = now - Duration::from_secs(60);
    leaf_params.not_after = now + LIFETIME;
    let cert = leaf_params
        .signed_by(&leaf_signer, issuer)
        .map_err(io::Error::other)?;
    let private = leaf_signer.private_key()?;
    let mut config =
        ServerConfig::builder_with_provider(rustls_graviola::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone(), issuer.der().clone()],
                PrivatePkcs8KeyDer::from(private).into(),
            )
            .map_err(io::Error::other)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(std::sync::Arc::new(config)), cert))
}

#[derive(Clone)]
pub struct CertificateAuthority {
    issuer: Arc<rcgen::CertifiedIssuer<'static, LocalKey>>,
    root: rcgen::Certificate,
}

impl CertificateAuthority {
    pub fn generate() -> io::Result<Self> {
        let issuer = Arc::new(root_issuer()?);
        Ok(Self {
            root: issuer.as_ref().as_ref().clone(),
            issuer,
        })
    }

    pub fn pem(&self) -> String {
        self.root.pem()
    }

    pub fn fingerprint(&self) -> String {
        format!("{:X}", sha2::Sha256::digest(self.root.der()))
    }

    pub fn tls(&self, host: &str) -> io::Result<(TlsAcceptor, rcgen::Certificate)> {
        leaf(&self.issuer, vec![host.to_owned()])
    }

    pub fn tls_with_names(
        &self,
        hosts: impl IntoIterator<Item = impl Into<String>>,
    ) -> io::Result<(TlsAcceptor, rcgen::Certificate)> {
        leaf(&self.issuer, hosts.into_iter().map(Into::into).collect())
    }
}

pub struct HttpsProxy {
    listener: Forwarder,
    ca: CertificateAuthority,
    root_pem: NamedTempFile,
    leaf_pem: NamedTempFile,
    expires: Instant,
}

pub struct CertificateCheck {
    path: PathBuf,
    identity: PathBuf,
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
            .arg(self.identity)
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
        let ca = CertificateAuthority::generate()?;
        let (tls, leaf) = ca.tls_with_names(["localhost", "127.0.0.1"])?;
        std::fs::create_dir_all(dir)?;
        let mut root_pem = tempfile::Builder::new()
            .prefix("local-https-root-")
            .suffix(".pem")
            .tempfile_in(dir)?;
        root_pem.write_all(ca.pem().as_bytes())?;
        let mut leaf_pem = tempfile::Builder::new()
            .prefix("local-https-leaf-")
            .suffix(".pem")
            .tempfile_in(dir)?;
        leaf_pem.write_all(leaf.pem().as_bytes())?;
        let listener = Forwarder::listen(0, Some(tls), None).await?;
        Ok(Self {
            listener,
            root_pem,
            leaf_pem,
            ca,
            expires,
        })
    }

    pub fn certificate(&self) -> &Path {
        self.root_pem.path()
    }

    pub fn fingerprint(&self) -> String {
        self.ca.fingerprint()
    }

    pub fn certificate_check(&self) -> CertificateCheck {
        CertificateCheck {
            path: self.root_pem.path().to_owned(),
            identity: self.leaf_pem.path().to_owned(),
            expected: self.ca.pem(),
        }
    }

    pub fn port(&self) -> u16 {
        self.listener.port
    }

    pub fn certificate_authority(&self) -> CertificateAuthority {
        self.ca.clone()
    }

    pub async fn wait_closed(&mut self) -> &'static str {
        tokio::select! {
            _ = tokio::time::sleep_until(self.expires) => "本机 HTTPS 代理证书已到期，请重新启动代理",
            _ = self.listener.activity.recv() => "本机 HTTPS 代理监听已中断",
        }
    }

    pub async fn stop(self) -> io::Result<()> {
        self.listener.stop().await;
        self.root_pem.close()?;
        self.leaf_pem.close()
    }
}
