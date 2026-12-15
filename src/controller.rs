use crate::downloads::{self, Queue};
use channels_core::{
    Backend, CacheAccess, Command, DownloadEngine, PAGE_SIZE, ProxyState, Query, Snapshot,
    StartMode,
};
use engine_go::{
    Error, GoEngine,
    updates::{self, Prepared, Release, Store},
};
use std::time::Duration;

enum Update {
    Checked(Release),
    Prepared(Prepared),
}

use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::Instant,
};

fn record(state: &mut Snapshot, text: String) {
    state.events.insert(0, text);
    state.events.truncate(100);
}

async fn refresh(engine: &mut GoEngine, state: &mut Snapshot, queue: Option<&Queue>) {
    if let Err(err) = engine.check_guard() {
        record(state, err.to_string());
        state.notice = Some(err.to_string());
    }
    let proxy = engine.proxy_state();
    if state.proxy != proxy {
        record(
            state,
            match &proxy {
                ProxyState::Active { service, port } => {
                    format!("已接管 {service} 的系统代理 · 127.0.0.1:{port}")
                }
                ProxyState::Inactive => "已结束系统代理接管".into(),
                ProxyState::Pending => "代理恢复未完成，请在服务管理中重试".into(),
            },
        );
        state.proxy = proxy;
    }
    let previous = state.service.take();
    let was_owned = state.owned;
    state.owned = engine.owned();
    state.cache_phase = engine.cache_phase();
    match engine.status().await {
        Ok(service) => {
            if previous.as_ref() != Some(&service) {
                record(
                    state,
                    format!(
                        "已连接引擎 {}，代理端口{}",
                        service.version,
                        if service.proxy {
                            "正在监听"
                        } else {
                            "未监听"
                        }
                    ),
                );
            }
            state.service = Some(service);
        }
        Err(err) => {
            if previous.is_some() || state.events.is_empty() {
                record(state, format!("未连接引擎 · {err}"));
            }
            if was_owned && !state.owned && state.notice.is_none() {
                state.notice = Some("引擎已退出，请检查启动日志".into());
            }
        }
    }
    state.page = if let Some(native) = queue.filter(|_| state.backend == Backend::Native) {
        native.page(state.query)
    } else if state.service.is_some() {
        engine.tasks(state.query).await.unwrap_or_else(|err| {
            state.notice = Some(format!("加载任务失败：{err}"));
            Default::default()
        })
    } else {
        Default::default()
    };
}

pub async fn run(
    mut store: Store,
    mut engine: GoEngine,
    recovery: std::io::Result<bool>,
    profiles: std::path::PathBuf,
    queue: Result<Queue, downloads::Error>,
    mut input: mpsc::UnboundedReceiver<Command>,
    output: watch::Sender<Snapshot>,
) {
    let mut state = Snapshot {
        engine: store.info(),
        ..Snapshot::default()
    };
    let mut queue = queue
        .map_err(|e| {
            state.backend = Backend::Go;
            state.notice = Some(e.to_string());
        })
        .ok();
    let mut progress = tokio::time::interval(Duration::from_millis(250));
    progress.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    match recovery {
        Ok(true) => record(&mut state, "已处理上次退出时遗留的代理设置".into()),
        Ok(false) => {}
        Err(err) => {
            state.notice = Some(err.to_string());
            record(&mut state, err.to_string());
        }
    }
    state.proxy = engine.proxy_state();
    let mut recent = JoinSet::<Result<engine_go::Recent, Error>>::new();
    let mut checks = JoinSet::new();
    let mut scan_timer = tokio::time::interval(Duration::from_secs(4));
    scan_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut jobs = JoinSet::<Result<Update, Error>>::new();
    let mut check_timer = tokio::time::interval(Duration::from_secs(900));
    let mut last_attempt = None;
    output.send_replace(state.clone());
    let mut next = Instant::now();
    let mut last = next;
    loop {
        let command = tokio::select! {
            biased;
            cmd = input.recv() => cmd.unwrap_or(Command::Quit),
            _ = progress.tick(), if queue.as_ref().is_some_and(Queue::running) => {
                let Some(native) = queue.as_mut() else { continue };
                if let Err(e) = native.tick() {
                    state.notice = Some(e.to_string());
                }
                if state.backend == Backend::Native {
                    state.page = native.page(state.query);
                    for video in &mut state.discovery.videos {
                        video.submitted = native.submitted(&video.id);
                    }
                }
                if *output.borrow() != state {
                    output.send_replace(state.clone());
                }
                continue;
            }
            Some(result) = checks.join_next() => {
                state.cache_access = result.unwrap_or(CacheAccess::Failed);
                output.send_replace(state.clone());
                continue;
            }
            _ = check_timer.tick() => {
                if !jobs.is_empty() || !store.check_due()
                    || last_attempt.is_some_and(|at: Instant| at.elapsed() < Duration::from_secs(86400)) {
                    continue;
                }
                Command::CheckUpdate
            }
            Some(finished) = jobs.join_next() => {
                let result = match finished {
                    Ok(Ok(Update::Checked(release))) => {
                        store.checked(release).map(|_| "已检查 GitHub 正式版本")
                    }
                    Ok(Ok(Update::Prepared(package))) => {
                        state.updating = Some("正在切换引擎…");
                        state.busy = true;
                        output.send_replace(state.clone());
                        store.activate(&mut engine, package).await.map(|_| "引擎安装成功")
                    }
                    Ok(Err(e)) => Err(e),
                    Err(e) => Err(Error::Rejected(format!("引擎管理任务中断：{e}"))),
                };
                state.engine = store.info();
                let message = result.map(str::to_owned).unwrap_or_else(|e| e.to_string());
                record(&mut state, message.clone());
                state.update_message = Some(message);
                state.updating = None;
                Command::Refresh
            }
            Some(result) = recent.join_next() => {
                state.reading_recent = false;
                let message = match result {
                    Ok(Ok(page)) => {
                        if engine.add_recent(page) {
                            "已合并微信最近播放，结果仅在本次连接中保留"
                        } else {
                            "微信最近播放中没有可显示的视频"
                        }
                    }
                    _ => "读取最近播放失败，请在微信中重新打开视频号后重试",
                };
                state.discovery_result = Some(message.into());
                Command::Discover
            }
            _ = scan_timer.tick(), if state.service.is_some() => Command::Discover,
            _ = tokio::time::sleep_until(next) => Command::Refresh,
            _ = engine.changed(), if state.service.is_some() && state.backend==Backend::Go => {
                // Coalesce bursts of progress events to at most two list reads per second.
                next = next.min(last + Duration::from_millis(500));
                continue;
            }
        };
        if !matches!(
            command,
            Command::Refresh
                | Command::CheckCache
                | Command::Discover
                | Command::ReadRecent
                | Command::CheckUpdate
                | Command::Install(_)
                | Command::Import(_)
        ) {
            state.notice = None;
            state.busy = true;
            output.send_replace(state.clone());
        }
        let native = queue.as_mut().filter(|_| state.backend == Backend::Native);
        let result = match command {
            Command::ChooseBackend(backend) => {
                if backend == Backend::Native && queue.is_none() {
                    Err(Error::Rejected(
                        "内置任务记录不可用，请检查 downloads.json".into(),
                    ))
                } else {
                    state.backend = backend;
                    state.query.page = 1;
                    state.discovery_result = None;
                    scan_timer.reset_immediately();
                    Ok(())
                }
            }
            Command::CheckCache => {
                if checks.is_empty() {
                    let path = profiles.clone();
                    state.cache_access = CacheAccess::Checking;
                    output.send_replace(state.clone());
                    checks.spawn_blocking(move || engine_go::probe_cache(&path));
                }
                continue;
            }
            Command::Discover => {
                if state.service.is_some() {
                    match engine.discover().await {
                        Ok(mut scan) => {
                            if let Some(native) = native {
                                for v in &mut scan.videos {
                                    v.submitted = native.submitted(&v.id);
                                }
                            }
                            state.discovery = scan;
                        }
                        Err(_) => {
                            state.discovery.warning =
                                Some("读取本地浏览记录失败，请确认引擎版本并刷新。".into())
                        }
                    }
                    if *output.borrow() != state {
                        output.send_replace(state.clone());
                    }
                }
                continue;
            }
            Command::ReadRecent => {
                if state.discovery.connected && recent.is_empty() {
                    state.discovery_result = None;
                    state.reading_recent = true;
                    recent.spawn(engine.recent_request());
                    output.send_replace(state.clone());
                }
                continue;
            }
            Command::DownloadVideos(ids) => {
                state.discovery_result = None;
                let result = match native {
                    None => engine.download_videos(&ids).await,
                    Some(queue) => engine
                        .video_sources(&ids)
                        .and_then(|sources| queue.videos(sources).map_err(native_error)),
                };
                result.map(|summary| {
                    record(&mut state, summary.clone());
                    state.discovery_result = Some(summary);
                    scan_timer.reset_immediately();
                })
            }
            Command::Refresh => Ok(()),
            Command::CheckUpdate | Command::Install(_) | Command::Import(_) if !jobs.is_empty() => {
                continue;
            }
            Command::CheckUpdate => {
                last_attempt = Some(Instant::now());
                jobs.spawn(async { updates::latest().await.map(Update::Checked) });
                state.updating = Some("正在检查更新…");
                output.send_replace(state.clone());
                continue;
            }
            Command::Install(tag) => {
                let source = store.clone();
                jobs.spawn(async move { source.download(&tag).await.map(Update::Prepared) });
                state.updating = Some("正在下载并校验安装包…");
                output.send_replace(state.clone());
                continue;
            }
            Command::Import(path) => {
                let source = store.clone();
                jobs.spawn_blocking(move || source.import(&path).map(Update::Prepared));
                state.updating = Some("正在校验本地文件…");
                output.send_replace(state.clone());
                continue;
            }
            Command::SetAutomatic(on) => store.set_automatic(on).map(|_| {
                state.engine = store.info();
                if on {
                    check_timer.reset_immediately();
                }
            }),
            Command::Rollback => {
                state.update_message = None;
                let result = store.rollback(&mut engine).await;
                state.engine = store.info();
                result.map(|_| record(&mut state, "已切换到上一版本".into()))
            }
            Command::Start(_) if state.engine.installed.is_none() => {
                Err(Error::Rejected("请先下载或导入引擎".into()))
            }
            Command::Start(StartMode::Configured)
                if matches!(
                    state.cache_access,
                    CacheAccess::Unchecked | CacheAccess::Checking
                ) =>
            {
                Err(Error::Rejected("请先完成微信缓存权限检测".into()))
            }
            Command::Query(query) => {
                state.query = query;
                Ok(())
            }
            Command::Start(mode) => match engine.start(mode).await {
                Err(e) => Err(e),
                Ok(()) => {
                    record(&mut state, "已启动本地引擎".into());
                    if mode == StartMode::Configured {
                        engine.enable_proxy().await
                    } else {
                        Ok(())
                    }
                }
            },
            Command::EnableProxy => engine.enable_proxy().await,
            Command::RestoreNetwork => engine.restore_network().map(|changed| {
                record(
                    &mut state,
                    if changed {
                        "已恢复本应用管理的代理设置"
                    } else {
                        "没有需要恢复的代理设置"
                    }
                    .into(),
                );
            }),
            Command::Stop | Command::Quit => {
                let quitting = matches!(command, Command::Quit);
                let stopped = if engine.owned() {
                    engine.stop().await.map(|_| {
                        state.owned = false;
                        record(&mut state, "本地引擎已停止".into());
                    })
                } else if matches!(engine.proxy_state(), ProxyState::Active { .. }) {
                    engine.restore_network().map(|_| ())
                } else {
                    Ok(())
                };
                if quitting && stopped.is_ok() {
                    if let Some(native) = &mut queue
                        && let Err(e) = native.shutdown().await
                    {
                        state.notice = Some(e.to_string());
                        state.busy = false;
                        output.send_replace(state.clone());
                        continue;
                    }
                    state.quit = true;
                    output.send_replace(state);
                    return;
                }
                stopped
            }
            Command::Create(url) => match native {
                Some(queue) => queue.create(&url).map_err(native_error),
                None => engine.create(&url).await,
            }
            .map(|_| {
                state.created += 1;
                state.query = Query::default();
                record(&mut state, "已添加直链任务，等待开始".into());
            }),
            Command::Apply(id, action) => match native {
                Some(queue) => queue.apply(id, action).await.map_err(native_error),
                None => engine.apply(id, action).await,
            }
            .map(|_| {
                record(&mut state, format!("已提交任务 #{id} 的操作"));
            }),
            Command::ClearFinished(target) => {
                let result = match native {
                    Some(queue) => queue.clear(target).map_err(native_error),
                    None => engine.clear_finished(target).await,
                };
                scan_timer.reset_immediately();
                result.map(|count| {
                    record(
                        &mut state,
                        format!("已清理 {count} 条已完成记录，下载文件已保留"),
                    );
                })
            }
        };
        if let Err(err) = result {
            record(&mut state, err.to_string());
            state.notice = Some(err.to_string());
            if input.is_closed() {
                break;
            }
        }
        let was_connected = state.service.is_some();
        refresh(&mut engine, &mut state, queue.as_ref()).await;
        if state.service.is_none() {
            recent.shutdown().await;
            engine.clear_discovery();
            state.discovery = Default::default();
            state.discovery_result = None;
            state.reading_recent = false;
        } else if !was_connected {
            scan_timer.reset_immediately();
        }
        if state.query.page > 1 && state.page.tasks.is_empty() {
            state.query.page = state.page.total.div_ceil(PAGE_SIZE).max(1);
            refresh(&mut engine, &mut state, queue.as_ref()).await;
        }
        state.busy = false;
        last = Instant::now();
        next = last + Duration::from_secs(if state.service.is_some() { 5 } else { 3 });
        output.send_if_modified(|old| {
            if *old == state {
                false
            } else {
                *old = state.clone();
                true
            }
        });
    }
}

fn native_error(e: downloads::Error) -> Error {
    Error::Rejected(e.to_string())
}
