mod forward;
mod https;
pub use forward::{Activity, Forwarder};
pub use https::{CertificateAuthority, HttpsProxy};
mod guard;
mod macos;
pub use guard::{Guard, run_guard, supervise};
pub use macos::Mac;

use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    path::Path,
};
use tempfile::NamedTempFile;

const JOURNAL: &str = "proxy-recovery.json";
const CA_STATE: &str = "proxy-ca-fingerprint";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Endpoint {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub authenticated: bool,
}
impl Endpoint {
    pub fn local(port: u16) -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".into(),
            port,
            authenticated: false,
        }
    }
    fn matches_saved(&self, saved: &Self) -> bool {
        // networksetup retains the last server in an inactive, previously empty field.
        self == saved
            || (!self.enabled && !saved.enabled && saved.host.is_empty() && !self.authenticated)
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}

pub trait Backend {
    fn primary(&self) -> io::Result<Device>;
    fn verify_effective(&self, port: u16) -> io::Result<()>;
    fn check_conflicts(&self) -> io::Result<()>;
    fn read(&self, device: &Device, secure: bool) -> io::Result<Endpoint>;
    fn write(&self, device: &Device, secure: bool, value: &Endpoint) -> io::Result<()>;
    fn remove_root(&self, dir: &Path) -> io::Result<()>;
}

#[derive(Serialize, Deserialize)]
struct Journal {
    device: Device,
    port: u16,
    before: [Endpoint; 2],
}

fn lock(dir: &Path) -> io::Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("proxy.lock"))?;
    file.try_lock()
        .map_err(|_| io::Error::other("另一个进程正在管理系统代理"))?;
    Ok(file)
}

pub fn pending(dir: &Path) -> bool {
    dir.join(JOURNAL).exists() || dir.join(CA_STATE).exists()
}

pub fn recover(net: &impl Backend, dir: &Path) -> io::Result<bool> {
    if !dir.join(JOURNAL).try_exists()? && !dir.join(CA_STATE).try_exists()? {
        return Ok(false);
    }
    let _lock = lock(dir)?;
    let network = (|| -> io::Result<()> {
        if dir.join(JOURNAL).try_exists()? {
            let journal: Journal = serde_json::from_reader(File::open(dir.join(JOURNAL))?)?;
            journal.restore(net, dir)?;
        }
        Ok(())
    })();
    finish_recovery(net, dir, network)?;
    Ok(true)
}

// Attempt both repairs under the same lock, even if restoring the network failed.
fn finish_recovery(net: &impl Backend, dir: &Path, network: io::Result<()>) -> io::Result<()> {
    let certificate = (|| -> io::Result<()> {
        let path = dir.join(CA_STATE);
        if path.try_exists()? {
            net.remove_root(dir)?;
            fs::remove_file(path)?;
        }
        Ok(())
    })();
    match (network, certificate) {
        (Err(a), Err(b)) => Err(io::Error::other(format!("{a}。{b}"))),
        (result, Ok(())) | (Ok(()), result) => result,
    }
}

impl Journal {
    fn restore(&self, net: &impl Backend, dir: &Path) -> io::Result<()> {
        let mut errors = Vec::new();
        for (secure, saved) in [false, true].into_iter().zip(&self.before) {
            let restore = || -> io::Result<()> {
                let current = net.read(&self.device, secure)?;
                if current != Endpoint::local(self.port) {
                    return Ok(());
                }
                if saved.enabled || saved.authenticated {
                    return Err(io::Error::other("代理恢复记录无效"));
                }
                net.write(&self.device, secure, saved)?;
                if !net.read(&self.device, secure)?.matches_saved(saved) {
                    return Err(io::Error::other("恢复后的代理配置与原配置不一致"));
                }
                Ok(())
            };
            if let Err(e) = restore() {
                errors.push(format!("{} {e}", if secure { "HTTPS" } else { "HTTP" }));
            }
        }
        if !errors.is_empty() {
            return Err(io::Error::other(format!(
                "系统代理恢复未完成，请重试。{}",
                errors.join("，")
            )));
        }
        fs::remove_file(dir.join(JOURNAL))
    }
}

// Only the guard that holds the lock may change this session's network service.
pub struct Session<'a, B> {
    net: &'a B,
    dir: &'a Path,
    saved: Journal,
    _lock: File,
}
impl<'a, B: Backend> Session<'a, B> {
    pub fn begin(net: &'a B, dir: &'a Path, port: u16) -> io::Result<Self> {
        Self::begin_with(net, dir, port, || Ok(()))
    }

    fn begin_with(
        net: &'a B,
        dir: &'a Path,
        port: u16,
        before_enable: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Self> {
        let lock = lock(dir)?;
        if dir.join(JOURNAL).try_exists()? || dir.join(CA_STATE).try_exists()? {
            return Err(io::Error::other("请先恢复上次的系统代理和证书设置"));
        }
        let device = net.primary()?;
        net.check_conflicts()?;
        let before = [net.read(&device, false)?, net.read(&device, true)?];
        if before.iter().any(|p| p.enabled || p.authenticated) {
            return Err(io::Error::other("已有系统代理或认证配置，已保留原设置"));
        }
        let saved = Journal {
            device,
            port,
            before,
        };
        let mut file = NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, &saved)?;
        file.as_file_mut().sync_all()?;
        file.persist(dir.join(JOURNAL))?;
        let session = Self {
            net,
            dir,
            saved,
            _lock: lock,
        };
        if let Err(e) = before_enable().and_then(|_| session.enable()) {
            session.restore()?;
            return Err(e);
        }
        Ok(session)
    }

    fn enable(&self) -> io::Result<()> {
        for secure in [false, true] {
            if self.net.read(&self.saved.device, secure)? != self.saved.before[secure as usize] {
                return Err(io::Error::other("代理设置已发生变化，已取消接管"));
            }
            self.net.write(
                &self.saved.device,
                secure,
                &Endpoint::local(self.saved.port),
            )?;
        }
        self.verify()
    }
    pub fn name(&self) -> &str {
        &self.saved.device.name
    }
    pub fn verify(&self) -> io::Result<()> {
        if self.net.primary()? != self.saved.device {
            return Err(io::Error::other("网络服务已切换，请重新开启系统代理"));
        }
        for secure in [false, true] {
            if self.net.read(&self.saved.device, secure)? != Endpoint::local(self.saved.port) {
                return Err(io::Error::other("系统代理已改变，已停止接管"));
            }
        }
        self.net.verify_effective(self.saved.port)
    }
    pub fn restore(self) -> io::Result<()> {
        let network = self.saved.restore(self.net, self.dir);
        finish_recovery(self.net, self.dir, network)
    }
}
