use crate::{
    discovery::{self, Catalog},
    downloads::Queue,
};
use channels_core::{CacheAccess, Command, PAGE_SIZE, ProxyState, Query, Snapshot};
use proxy_manager::{Forwarder, Guard, Mac};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{MissedTickBehavior, interval},
};

fn record(state: &mut Snapshot, text: impl Into<String>) {
    state.events.insert(0, text.into());
    state.events.truncate(100);
}

struct Session {
    guard: Guard,
    proxy: Forwarder,
}

impl Session {
    async fn start(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let proxy = Forwarder::bind(0).await?;
        let port = proxy.port;
        let dir = dir.to_owned();
        let guard = tokio::task::spawn_blocking(move || Guard::start(&dir, port)).await??;
        Ok(Self { guard, proxy })
    }

    async fn stop(self) -> io::Result<()> {
        // Keep forwarding until the guard has restored both proxy settings.
        let result = tokio::task::spawn_blocking(move || self.guard.stop()).await;
        self.proxy.stop().await;
        result?
    }
}

async fn restore(session: &mut Option<Session>, dir: &Path) -> io::Result<bool> {
    let stopped = match session.take() {
        Some(running) => running.stop().await.map(|_| true),
        None => Ok(false),
    };
    let recovered = proxy_manager::recover(&Mac, dir)?;
    Ok(stopped? || recovered)
}

fn publish(state: &mut Snapshot, queue: &Result<Queue, String>, output: &watch::Sender<Snapshot>) {
    if let Ok(queue) = queue {
        state.page = queue.page(state.query);
        if state.query.page > 1 && state.page.tasks.is_empty() {
            state.query.page = state.page.total.div_ceil(PAGE_SIZE).max(1);
            state.page = queue.page(state.query);
        }
        for video in &mut state.discovery.videos {
            video.submitted = queue.submitted(&video.id);
        }
    }
    if *output.borrow() != *state {
        output.send_replace(state.clone());
    }
}

fn report(state: &mut Snapshot, error: String) {
    record(state, error.clone());
    state.notice = Some(error);
}

fn read_records(
    scans: &mut JoinSet<Result<Catalog, CacheAccess>>,
    profiles: &Path,
    state: &mut Snapshot,
) {
    if !scans.is_empty() {
        return;
    }
    state.scanning = true;
    let profiles = profiles.to_owned();
    scans.spawn_blocking(move || discovery::scan(&profiles));
}

pub async fn run(
    dir: PathBuf,
    profiles: PathBuf,
    dest: PathBuf,
    mut input: mpsc::UnboundedReceiver<Command>,
    output: watch::Sender<Snapshot>,
) {
    let mut state = Snapshot::default();
    let mut session: Option<Session> = None;
    match proxy_manager::recover(&Mac, &dir) {
        Ok(true) => record(&mut state, "已恢复上次退出时遗留的代理设置"),
        Err(e) => {
            state.proxy = ProxyState::Pending;
            report(&mut state, e.to_string());
        }
        Ok(false) => {}
    }
    let mut queue = Queue::open(&dir, dest).map_err(|e| e.to_string());
    match &queue {
        Ok(_) => {
            state.ready = true;
            record(&mut state, "内置下载已就绪")
        }
        Err(e) => report(&mut state, e.clone()),
    }
    let mut catalog = Catalog::default();
    let mut scans = JoinSet::new();
    let mut checks = JoinSet::new();
    let mut progress = interval(Duration::from_millis(250));
    let mut guard_check = interval(Duration::from_secs(1));
    let mut refresh = interval(Duration::from_secs(5));
    for timer in [&mut progress, &mut guard_check, &mut refresh] {
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    }
    let mut scheduled = false;
    loop {
        state.busy = false;
        publish(&mut state, &queue, &output);
        let command = tokio::select! {
            cmd = input.recv() => cmd.unwrap_or(Command::Quit),
            _ = progress.tick(), if queue.as_ref().is_ok_and(Queue::running) => {
                if let Ok(q) = &mut queue && let Err(e) = q.tick() {
                    report(&mut state, e.to_string());
                }
                continue;
            }
            Some(result) = checks.join_next() => {
                state.cache_access = result.unwrap_or(CacheAccess::Failed);
                if session.is_none() || state.cache_access == CacheAccess::Readable {
                    continue;
                }
                record(&mut state, "缓存不可读，正在停止微信模式");
                Command::RestoreNetwork
            }
            Some(result) = scans.join_next() => {
                state.scanning = false;
                match result.unwrap_or(Err(CacheAccess::Failed)) {
                    Ok(found) => {
                        state.cache_access = CacheAccess::Readable;
                        catalog = found;
                        state.discovery.scanned = true;
                        state.discovery.videos = catalog.videos();
                        continue;
                    }
                    Err(access) => {
                        state.cache_access = access;
                        state.discovery.scanned = false;
                        catalog = Catalog::default();
                        state.discovery.videos.clear();
                        state.discovery_result = Some("无法读取微信缓存，请在服务管理中重新检测权限".into());
                        if session.is_none() {
                            continue;
                        }
                        record(&mut state, "缓存不可读，正在停止微信模式");
                        Command::RestoreNetwork
                    }
                }
            }
            activity = async { session.as_mut().unwrap().proxy.activity.changed().await }, if session.is_some() => {
                if activity.is_err() {
                    record(&mut state, "本地代理监听已停止，正在恢复网络");
                    Command::RestoreNetwork
                } else {
                    if !state.discovery.detected {
                        record(&mut state, "已检测到视频号相关连接");
                    }
                    state.discovery.detected = true;
                    // A burst of connections should schedule one scan, never defer it indefinitely.
                    if !scheduled {
                        refresh.reset_after(Duration::from_millis(750));
                        scheduled = true;
                    }
                    continue;
                }
            }
            _ = guard_check.tick(), if session.is_some() => {
                if session.as_mut().unwrap().guard.exited().is_ok_and(|exited| !exited) {
                    continue;
                }
                record(&mut state, "代理守护进程已退出，正在检查网络设置");
                Command::RestoreNetwork
            }
            _ = refresh.tick(), if session.is_some() && state.cache_access == CacheAccess::Readable => {
                scheduled = false;
                read_records(&mut scans, &profiles, &mut state);
                continue;
            }
        };
        state.notice = None;
        let tasks = queue.as_mut().map_err(|e| e.clone());
        let result: Result<(), String> = match command {
            Command::Query(query) => {
                state.query = query;
                Ok(())
            }
            Command::CheckCache => {
                if checks.is_empty() && scans.is_empty() {
                    let path = profiles.clone();
                    state.cache_access = CacheAccess::Checking;
                    checks.spawn_blocking(move || discovery::probe(&path));
                }
                continue;
            }
            Command::Discover => {
                state.discovery_result = None;
                if checks.is_empty() {
                    read_records(&mut scans, &profiles, &mut state);
                }
                continue;
            }
            Command::EnableProxy => {
                if session.is_some() {
                    continue;
                }
                if state.cache_access != CacheAccess::Readable {
                    Err("请先检测并允许读取微信缓存".into())
                } else {
                    state.busy = true;
                    output.send_replace(state.clone());
                    match Session::start(&dir).await {
                        Ok(active) => {
                            record(&mut state, "已启动微信模式，退出应用时恢复系统代理");
                            state.proxy = ProxyState::Active {
                                service: active.guard.service.clone(),
                                port: active.proxy.port,
                            };
                            session = Some(active);
                            state.discovery_result = None;
                            refresh.reset_immediately();
                            Ok(())
                        }
                        Err(e) => {
                            if proxy_manager::pending(&dir) {
                                state.proxy = ProxyState::Pending;
                            }
                            Err(e.to_string())
                        }
                    }
                }
            }
            Command::RestoreNetwork | Command::Quit => {
                let quitting = matches!(command, Command::Quit);
                state.busy = true;
                output.send_replace(state.clone());
                let was_active = session.is_some();
                let restored = if quitting && !was_active {
                    Ok(false)
                } else {
                    restore(&mut session, &dir).await
                };
                state.proxy = if proxy_manager::pending(&dir) {
                    ProxyState::Pending
                } else {
                    ProxyState::Inactive
                };
                scheduled = false;
                state.discovery.detected = false;
                if let Ok(true) = restored {
                    record(&mut state, "已恢复系统代理");
                }
                if quitting {
                    if let Ok(q) = &mut queue
                        && let Err(e) = q.shutdown().await
                    {
                        report(&mut state, e.to_string());
                        if !input.is_closed() {
                            continue;
                        }
                    }
                    if let Err(e) = restored
                        && was_active
                        && state.proxy == ProxyState::Pending
                        && !input.is_closed()
                    {
                        report(&mut state, e.to_string());
                        continue;
                    }
                    checks.shutdown().await;
                    scans.shutdown().await;
                    state.quit = true;
                    output.send_replace(state);
                    return;
                }
                restored.map(|_| ()).map_err(|e| e.to_string())
            }
            Command::Create(url) => tasks
                .and_then(|q| q.create(&url).map_err(|e| e.to_string()))
                .map(|_| {
                    state.created += 1;
                    state.query = Query::default();
                    record(&mut state, "已添加直链任务，等待开始");
                }),
            Command::Apply(id, action) => match tasks {
                Ok(q) => q
                    .apply(id, action)
                    .await
                    .map_err(|e| e.to_string())
                    .map(|_| record(&mut state, format!("已提交任务 #{id} 的操作"))),
                Err(e) => Err(e),
            },
            Command::DownloadVideos(ids) => catalog
                .sources(&ids)
                .and_then(|sources| tasks?.videos(sources).map_err(|e| e.to_string()))
                .map(|summary| {
                    record(&mut state, summary.clone());
                    state.discovery_result = Some(summary);
                }),
            Command::ClearFinished(target) => tasks
                .and_then(|q| q.clear(target).map_err(|e| e.to_string()))
                .map(|count| {
                    state.discovery_result = None;
                    record(
                        &mut state,
                        format!("已清理 {count} 条已完成记录，下载文件已保留"),
                    );
                }),
        };
        if let Err(error) = result {
            report(&mut state, error)
        }
        output.send_replace(state.clone());
    }
}
