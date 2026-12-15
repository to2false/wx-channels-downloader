use super::{Backend, CA_STATE, CertificateAuthority, Device, Endpoint};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::NamedTempFile;
use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject};

pub struct Mac;

fn keychain() -> io::Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| io::Error::other("无法确定 macOS 用户目录"))?;
    let login = home.join("Library/Keychains/login.keychain-db");
    if login.exists() {
        return Ok(login);
    }
    Err(io::Error::other("找不到 macOS 登录钥匙串"))
}

fn save_root(dir: &Path, ca: &CertificateAuthority) -> io::Result<()> {
    let mut state = NamedTempFile::new_in(dir)?;
    write!(state, "{}\n{}", ca.fingerprint(), ca.pem())?;
    state.as_file().sync_all()?;
    state
        .persist_noclobber(dir.join(CA_STATE))
        .map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn install_root_certificate(dir: &Path, ca: &CertificateAuthority) -> io::Result<()> {
    let login = keychain()?;
    let mut certificate = NamedTempFile::new_in(dir)?;
    certificate.write_all(ca.pem().as_bytes())?;
    save_root(dir, ca)?;
    let output = Command::new("/usr/bin/security")
        .args([
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-p",
            "ssl",
            "-p",
            "basic",
            "-k",
        ])
        .arg(login)
        .arg(certificate.path())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other("无法将本次代理根 CA 加入登录钥匙串"))
    }
}

fn saved_root(dir: &Path) -> io::Result<(String, CertificateDer<'static>)> {
    let state = fs::read_to_string(dir.join(CA_STATE))?;
    let mut lines = state.trim().splitn(2, '\n');
    let fingerprint = lines.next().unwrap_or_default();
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("代理根 CA 恢复记录无效"));
    }
    // Older clients retained only a fingerprint. Match the exact certificate, never just its name.
    let legacy;
    let pem = if let Some(pem) = lines.next() {
        pem.as_bytes()
    } else {
        legacy = keychain_roots()?;
        &legacy
    };
    let der = matching_root(pem, fingerprint)?
        .ok_or_else(|| io::Error::other("未找到与恢复指纹匹配的代理根 CA，已保留恢复记录"))?;
    Ok((fingerprint.to_owned(), der))
}

fn keychain_roots() -> io::Result<Vec<u8>> {
    let output = Command::new("/usr/bin/security")
        .args([
            "find-certificate",
            "-a",
            "-p",
            "-c",
            "Channels Local HTTPS Root CA",
        ])
        .arg(keychain()?)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("无法核对登录钥匙串中的代理根 CA"));
    }
    Ok(output.stdout)
}

fn matching_root(pem: &[u8], fingerprint: &str) -> io::Result<Option<CertificateDer<'static>>> {
    for der in CertificateDer::pem_slice_iter(pem) {
        let der = der.map_err(io::Error::other)?;
        if format!("{:X}", Sha256::digest(der.as_ref())).eq_ignore_ascii_case(fingerprint) {
            return Ok(Some(der));
        }
    }
    Ok(None)
}

fn checked(output: Output) -> io::Result<String> {
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success()
        || text.contains("** Error")
        || text.contains("AuthorizationCreate() failed")
    {
        return Err(io::Error::other(
            "macOS 网络设置操作失败，请检查网络服务及操作权限",
        ));
    }
    Ok(text.into_owned())
}
fn setup(args: &[&str]) -> io::Result<String> {
    checked(
        Command::new("/usr/sbin/networksetup")
            .args(args)
            .env("LC_ALL", "C")
            .output()?,
    )
}
fn field<'a>(text: &'a str, key: &str) -> io::Result<&'a str> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
        .ok_or_else(|| io::Error::other(format!("无法读取 macOS 网络字段 {key}")))
}
fn show(key: &str) -> io::Result<String> {
    let mut child = Command::new("/usr/sbin/scutil")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(child.stdin.take().unwrap(), "show {key}")?;
    checked(child.wait_with_output()?)
}
fn service(id: &str) -> io::Result<Device> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::Error::other("无法识别活动网络服务"));
    }
    let data = show(&format!("Setup:/Network/Service/{id}"))?;
    let name = field(&data, "UserDefinedName")?;
    if name.is_empty() || name.starts_with('-') {
        return Err(io::Error::other("无法确定网络服务名称"));
    }
    Ok(Device {
        id: id.into(),
        name: name.into(),
    })
}
fn flag(value: &str) -> io::Result<bool> {
    match value {
        "Yes" | "On" | "1" => Ok(true),
        "No" | "Off" | "0" => Ok(false),
        _ => Err(io::Error::other("无法确认代理启用状态")),
    }
}
fn endpoint(text: &str) -> io::Result<Endpoint> {
    Ok(Endpoint {
        enabled: flag(field(text, "Enabled")?)?,
        host: field(text, "Server")?.into(),
        port: field(text, "Port")?
            .parse()
            .map_err(|_| io::Error::other("无法识别原代理端口"))?,
        authenticated: flag(field(text, "Authenticated Proxy Enabled")?)?,
    })
}
fn effective(data: &str, port: u16) -> bool {
    let port = port.to_string();
    let fields = [
        ("HTTPEnable", "1"),
        ("HTTPProxy", "127.0.0.1"),
        ("HTTPPort", port.as_str()),
        ("HTTPSEnable", "1"),
        ("HTTPSProxy", "127.0.0.1"),
        ("HTTPSPort", port.as_str()),
    ];
    let global = data.split("__SCOPED__").next().unwrap_or_default();
    fields
        .iter()
        .all(|(name, expected)| field(global, name).ok() == Some(*expected))
        && [
            "SOCKSEnable",
            "ProxyAutoConfigEnable",
            "ProxyAutoDiscoveryEnable",
        ]
        .iter()
        .all(|name| field(global, name).ok() != Some("1"))
}

impl Backend for Mac {
    fn remove_root(&self, dir: &Path) -> io::Result<()> {
        let (fingerprint, der) = saved_root(dir)?;
        let mut certificate = NamedTempFile::new_in(dir)?;
        certificate.write_all(der.as_ref())?;
        let trust = Command::new("/usr/bin/security")
            .args(["remove-trusted-cert", "-d"])
            .arg(certificate.path())
            .env("LC_ALL", "C")
            .output()?;
        let error = String::from_utf8_lossy(&trust.stderr);
        if !trust.status.success()
            && !(error.contains("SecTrustSettingsRemoveTrustSettings")
                && error.contains("could not be found"))
        {
            return Err(io::Error::other(
                "无法撤销本次代理根 CA 的管理员信任，请重试恢复",
            ));
        }
        let deleted = Command::new("/usr/bin/security")
            .args(["delete-certificate", "-Z", &fingerprint])
            .arg(keychain()?)
            .output()?;
        if !deleted.status.success() && matching_root(&keychain_roots()?, &fingerprint)?.is_some() {
            return Err(io::Error::other(
                "无法从登录钥匙串移除本次代理根 CA，请重试恢复",
            ));
        }
        Ok(())
    }

    fn verify_effective(&self, port: u16) -> io::Result<()> {
        for attempt in 0..=5 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            let active = checked(Command::new("/usr/sbin/scutil").arg("--proxy").output()?)?;
            if effective(&active, port) {
                return Ok(());
            }
        }
        Err(io::Error::other(
            "系统实际生效的代理与本地引擎不一致，已停止接管",
        ))
    }

    fn primary(&self) -> io::Result<Device> {
        for ip in ["IPv4", "IPv6"] {
            let state = show(&format!("State:/Network/Global/{ip}"))?;
            if let Ok(id) = field(&state, "PrimaryService") {
                return service(id);
            }
        }
        Err(io::Error::other("未找到活动网络服务，系统代理保持不变"))
    }
    fn check_conflicts(&self) -> io::Result<()> {
        let name = self.primary()?.name;
        for (option, label) in [
            ("-getautoproxyurl", "Enabled"),
            ("-getproxyautodiscovery", "Auto Proxy Discovery"),
            ("-getsocksfirewallproxy", "Enabled"),
        ] {
            if flag(field(&setup(&[option, &name])?, label)?)? {
                return Err(io::Error::other("存在自动代理或 SOCKS 代理，已保留原设置"));
            }
        }
        let active = checked(Command::new("/usr/sbin/scutil").arg("--proxy").output()?)?;
        if active.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(k, v)| k.trim().ends_with("Enable") && v.trim() == "1")
        }) {
            return Err(io::Error::other("检测到活动代理，请先确认现有网络设置"));
        }
        Ok(())
    }
    fn read(&self, device: &Device, secure: bool) -> io::Result<Endpoint> {
        let name = service(&device.id)?.name;
        endpoint(&setup(&[
            if secure {
                "-getsecurewebproxy"
            } else {
                "-getwebproxy"
            },
            &name,
        ])?)
    }
    fn write(&self, device: &Device, secure: bool, value: &Endpoint) -> io::Result<()> {
        let name = service(&device.id)?.name;
        let option = if secure {
            "-setsecurewebproxy"
        } else {
            "-setwebproxy"
        };
        if !value.enabled {
            setup(&[&format!("{option}state"), &name, "off"])?;
            if value.host.is_empty() || self.read(device, secure)? == *value {
                return Ok(());
            }
        }
        // Setting a server implicitly turns its proxy on, including for saved inactive servers.
        let result = setup(&[option, &name, &value.host, &value.port.to_string(), "off"]);
        if !value.enabled {
            setup(&[&format!("{option}state"), &name, "off"])?;
        }
        result.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_record_preserves_only_the_matching_public_root() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let ca = CertificateAuthority::generate()?;
        save_root(dir.path(), &ca)?;
        let path = dir.path().join(CA_STATE);
        assert!(!fs::read_to_string(&path)?.contains("PRIVATE KEY"));
        let other = CertificateAuthority::generate()?;
        assert!(save_root(dir.path(), &other).is_err());
        let (fingerprint, der) = saved_root(dir.path())?;
        assert_eq!(fingerprint, ca.fingerprint());
        assert_eq!(
            der,
            CertificateDer::from_pem_slice(ca.pem().as_bytes()).unwrap()
        );
        fs::write(&path, format!("{fingerprint}\n{}", other.pem()))?;
        assert!(saved_root(dir.path()).is_err());
        assert!(path.exists());
        Ok(())
    }
    #[test]
    fn parse_networksetup_without_guessing_missing_flags() {
        assert_eq!(
            endpoint("Enabled: No\nServer: \nPort: 0\nAuthenticated Proxy Enabled: 0\n").unwrap(),
            Endpoint::default()
        );
        assert!(endpoint("Enabled: No\nServer: x\nPort: 80").is_err());
    }
    #[test]
    fn require_both_effective_proxies_on_our_port() {
        let data = "  HTTPEnable : 1\n  HTTPProxy : 127.0.0.1\n  HTTPPort : 2023\n  HTTPSEnable : 1\n  HTTPSProxy : 127.0.0.1\n  HTTPSPort : 2023";
        assert!(effective(data, 2023));
        assert!(!effective(
            &data.replace("HTTPSPort : 2023", "HTTPSPort : 7890"),
            2023
        ));
        assert!(!effective(
            &data.replace("HTTPEnable : 1", "HTTPEnable : 0"),
            2023
        ));
        assert!(!effective(
            &format!("{data}\n  ProxyAutoConfigEnable : 1"),
            2023
        ));
    }
    #[test]
    #[ignore = "仅在联网 Mac 上只读校验网络服务格式"]
    fn read_active_network() -> io::Result<()> {
        let device = Mac.primary()?;
        Mac.read(&device, false)?;
        Mac.read(&device, true)?;
        Ok(())
    }
}
