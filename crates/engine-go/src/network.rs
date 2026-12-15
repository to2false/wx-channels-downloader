use super::{DownloadEngine, Error, GoEngine, StartMode, wire};
use channels_core::ProxyState;
use proxy_manager::{Guard, Mac};
use serde_yaml_ng::Value;
use std::{
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
};
use tempfile::NamedTempFile;
use tokio::time::{Duration, Instant, sleep};

pub fn download_dir(dir: &Path, home: &Path) -> std::path::PathBuf {
    let configured = fs::read(dir.join("config.yaml"))
        .ok()
        .and_then(|bytes| serde_yaml_ng::from_slice::<Value>(&bytes).ok());
    let path = configured
        .as_ref()
        .and_then(|cfg| cfg["download"]["dir"].as_str())
        .unwrap_or("")
        .trim();
    if path.is_empty() {
        return home.join("Downloads");
    }
    let path = path
        .replace("%UserDownloads%", &home.join("Downloads").to_string_lossy())
        .replace("%CWD%", &dir.to_string_lossy());
    match path.strip_prefix("~/") {
        Some(relative) => home.join(relative),
        None => dir.join(path),
    }
}

pub fn runtime_config(dir: &Path, port: u16, mode: StartMode) -> Result<NamedTempFile, Error> {
    let original = dir.join("config.yaml");
    if !original.try_exists()? {
        fs::write(
            &original,
            format!(
                "api:\n  hostname: 127.0.0.1\n  port: {port}\nproxy:\n  enabled: true\n  system: false\n"
            ),
        )?;
    }
    let mut settings: Value = serde_yaml_ng::from_reader(fs::File::open(original)?)
        .map_err(|e| Error::Rejected(format!("无法解析引擎配置：{e}")))?;
    if !settings.is_mapping() || !(settings["proxy"].is_null() || settings["proxy"].is_mapping()) {
        return Err(Error::Rejected("引擎配置格式错误".into()));
    }
    // Do not let an older config give both the Go process and the guard ownership.
    // Viper also accepts dotted keys and ignores case. Reject ambiguous overrides.
    if settings
        .as_mapping()
        .unwrap()
        .keys()
        .filter_map(Value::as_str)
        .any(|key| {
            (key.eq_ignore_ascii_case("proxy") && key != "proxy")
                || key.to_ascii_lowercase().starts_with("proxy.")
        })
    {
        return Err(Error::Rejected("请将代理配置放在小写 proxy 节点下".into()));
    }
    let proxy = &mut settings["proxy"];
    if let Some(fields) = proxy.as_mapping_mut() {
        fields.retain(|key, _| {
            !key.as_str().is_some_and(|key| {
                ["system", "hostname", "tun"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
            })
        });
    }
    proxy["system"] = false.into();
    proxy["hostname"] = "127.0.0.1".into();
    proxy["tun"] = false.into();
    if mode == StartMode::DownloadOnly {
        proxy["enabled"] = false.into();
        proxy["skipInstallRootCert"] = true.into();
    }
    let file = tempfile::Builder::new()
        .prefix(".engine-session-")
        .suffix(".yaml")
        .tempfile_in(dir)?;
    serde_yaml_ng::to_writer(file.as_file(), &settings)
        .map_err(|e| Error::Rejected(e.to_string()))?;
    Ok(file)
}

impl GoEngine {
    pub fn proxy_state(&self) -> ProxyState {
        if let Some(guard) = &self.guard {
            ProxyState::Active {
                service: guard.service.clone(),
                port: guard.port,
            }
        } else if proxy_manager::pending(&self.dir) {
            ProxyState::Pending
        } else {
            ProxyState::Inactive
        }
    }

    pub fn restore_network(&mut self) -> Result<bool, Error> {
        let guard = self.guard.take();
        let active = guard.is_some();
        if let Some(guard) = guard {
            let _ = guard.stop();
        }
        let restored =
            proxy_manager::recover(&Mac, &self.dir).map_err(|e| Error::Rejected(e.to_string()))?;
        Ok(active || restored)
    }

    pub fn check_guard(&mut self) -> Result<(), Error> {
        let alive = self.owned();
        if let Some(guard) = &mut self.guard
            && (!alive || guard.exited()?)
        {
            let result = self.guard.take().unwrap().stop();
            self.restore_network()?;
            result.map_err(|e| Error::Rejected(e.to_string()))?;
        }
        Ok(())
    }

    pub async fn enable_proxy(&mut self) -> Result<(), Error> {
        if !self.owned() || self.mode != Some(StartMode::Configured) {
            return Err(Error::NotOwned);
        }
        if self.guard.is_some() {
            return Ok(());
        }
        // The API can answer before certificate setup and proxy startup finish.
        let deadline = Instant::now() + Duration::from_secs(15);
        let health = loop {
            if !self.owned() {
                return Err(Error::Exited);
            }
            let health: wire::Health =
                wire::request(self.client.get(format!("{}/status", self.base))).await?;
            if health.proxy.listening {
                break health;
            }
            if Instant::now() >= deadline {
                return Err(Error::Rejected(
                    "代理端口还未就绪，系统代理保持不变。请检查引擎日志或稍后重试。".into(),
                ));
            }
            sleep(Duration::from_millis(400)).await;
        };
        let addr = health
            .proxy
            .addr
            .parse::<SocketAddrV4>()
            .ok()
            .filter(|a| *a.ip() == Ipv4Addr::LOCALHOST && a.port() != 0)
            .ok_or_else(|| {
                Error::Rejected("本地代理未就绪，未修改系统代理。请检查引擎配置和日志。".into())
            })?;
        let child = self.child.as_ref().ok_or(Error::NotOwned)?;
        let config = self.config.as_ref().ok_or(Error::NotOwned)?;
        match Guard::start(&self.dir, addr.port(), child.id(), config.path()) {
            Ok(guard) => {
                self.guard = Some(guard);
                Ok(())
            }
            Err(err) => {
                self.restore_network()?;
                Err(Error::Rejected(err.to_string()))
            }
        }
    }
}
