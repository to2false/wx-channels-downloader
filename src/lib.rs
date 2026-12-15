mod controller;
mod discovery;
mod downloads;

use nsh_core::prelude::*;
use serde_yaml_ng::Value;
use std::path::PathBuf;
use std::{fs, path::Path};
use tokio::sync::{mpsc, watch};

#[native_module("channels/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

#[component]
pub fn App() -> impl IntoElement {
    let home = PathBuf::from(std::env::var_os("HOME").expect("无法确定用户目录"));
    #[cfg(debug_assertions)]
    let home = std::env::var_os("CHANNELS_TEST_ROOT")
        .map(PathBuf::from)
        .unwrap_or(home);
    let dir = home.join("Library/Application Support/com.to2false.channelsdownloader");
    let (tx, rx) = mpsc::unbounded_channel();
    let (output, updates) = watch::channel(channels_core::Snapshot::default());
    let workdir = dir.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (dest, port) = settings(&workdir, &home);
        runtime.block_on(controller::run(workdir, port, dest, rx, output));
    });
    channels_ui::window(tx, updates, dir)
}

fn settings(dir: &Path, home: &Path) -> (PathBuf, u16) {
    let configured = fs::read(dir.join("config.yaml"))
        .ok()
        .and_then(|bytes| serde_yaml_ng::from_slice::<Value>(&bytes).ok());
    let port = configured
        .as_ref()
        .and_then(|cfg| cfg["api"]["port"].as_u64())
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .unwrap_or(2022);
    let path = configured
        .as_ref()
        .and_then(|cfg| cfg["download"]["dir"].as_str())
        .unwrap_or("")
        .trim();
    if path.is_empty() {
        return (home.join("Downloads"), port);
    }
    let path = path
        .replace("%UserDownloads%", &home.join("Downloads").to_string_lossy())
        .replace("%CWD%", &dir.to_string_lossy());
    let dest = match path.strip_prefix("~/") {
        Some(relative) => home.join(relative),
        None => dir.join(path),
    };
    (dest, port)
}
