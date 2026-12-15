mod controller;
mod discovery;
mod downloads;

use channels_core::Snapshot;
use engine_go::{GoEngine, updates::Store};
use nsh_core::prelude::*;
use std::path::PathBuf;
use tokio::sync::{mpsc, watch};

#[native_module("channels/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

#[component]
pub fn App() -> impl IntoElement {
    let port = std::env::var("WX_ENGINE_TEST_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .unwrap_or(2022);
    let home = PathBuf::from(std::env::var_os("HOME").expect("无法确定用户目录"));
    let dir = home.join("Library/Application Support/com.to2false.channelsdownloader");
    let (tx, rx) = mpsc::unbounded_channel();
    let (output, updates) = watch::channel(Snapshot::default());
    let workdir = dir.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            // Startup recovery must also run if the engine manifest is unreadable.
            let recovery = proxy_manager::recover(&proxy_manager::Mac, &workdir);
            let queue = downloads::Queue::open(&workdir, engine_go::download_dir(&workdir, &home));
            let local = Store::open(&workdir).and_then(|store| {
                GoEngine::new(port, store.executable(), workdir).map(|engine| (store, engine))
            });
            match local {
                Ok((store, engine)) => {
                    controller::run(
                        store,
                        engine,
                        recovery,
                        engine_go::wechat_profiles(&home),
                        queue,
                        rx,
                        output,
                    )
                    .await
                }
                Err(err) => {
                    output.send_modify(|s| {
                        s.notice = Some(match recovery {
                            Err(reason) => format!("{reason} · {err}"),
                            _ => err.to_string(),
                        })
                    });
                }
            }
        });
    });
    channels_ui::window(tx, updates, dir, port)
}
