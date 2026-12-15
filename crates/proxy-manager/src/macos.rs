use super::{Backend, Device, Endpoint};
use std::{
    io::{self, Write},
    path::Path,
    process::{Command, Output, Stdio},
};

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

pub fn install_root_certificate(path: &Path) -> io::Result<()> {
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
        .arg(keychain()?)
        .arg(path)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other("无法将本次代理根 CA 加入登录钥匙串"))
    }
}

pub fn remove_root_certificate(fingerprint: &str) -> io::Result<()> {
    let output = Command::new("/usr/bin/security")
        .args(["delete-certificate", "-Z", fingerprint])
        .arg(keychain()?)
        .output()?;
    if output.status.success()
        || String::from_utf8_lossy(&output.stderr).contains("could not be found")
    {
        Ok(())
    } else {
        Err(io::Error::other("无法从登录钥匙串移除本次代理根 CA"))
    }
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
