use crate::{
    discovery::{Catalog, Receiver, Service},
    downloads::Queue,
};
use channels_core::{
    CertificateStatus, Command, HttpsEndpoint, PAGE_SIZE, ProxyState, Query, Snapshot, Source,
};
use proxy_manager::{
    Activity, CertificateAuthority, Forwarder, Guard, HttpsProxy, Mac, install_root_certificate,
    remove_root_certificate,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{MissedTickBehavior, interval},
};

fn record(state: &mut Snapshot, text: impl Into<String>) {
    state.events.insert(0, text.into());
    state.events.truncate(100);
}

const CA_STATE: &str = "proxy-ca-fingerprint";

fn clear_stale_ca(dir: &Path) -> io::Result<()> {
    let path = dir.join(CA_STATE);
    let Ok(value) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let fingerprint = value.trim();
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("代理根 CA 恢复记录无效"));
    }
    remove_root_certificate(fingerprint)?;
    fs::remove_file(path)
}

struct Session {
    guard: Guard,
    proxy: Forwarder,
    root_pem: NamedTempFile,
    fingerprint: String,
}

impl Session {
    async fn start(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        clear_stale_ca(dir)?;
        let ca = CertificateAuthority::generate()?;
        let fingerprint = ca.fingerprint();
        let state_path = dir.join(CA_STATE);
        let mut root_pem = tempfile::Builder::new()
            .prefix("local-https-root-")
            .suffix(".pem")
            .tempfile_in(dir)?;
        std::io::Write::write_all(&mut root_pem, ca.pem().as_bytes())?;
        fs::write(&state_path, &fingerprint)?;
        let proxy = Forwarder::bind_with_ca(0, ca).await?;
        if let Err(error) = install_root_certificate(root_pem.path()) {
            proxy.stop().await;
            let _ = root_pem.close();
            let _ = fs::remove_file(&state_path);
            return Err(error);
        }
        let port = proxy.port;
        let dir = dir.to_owned();
        let guard = match tokio::task::spawn_blocking(move || Guard::start(&dir, port)).await? {
            Ok(guard) => guard,
            Err(error) => {
                let _ = remove_root_certificate(&fingerprint);
                let _ = root_pem.close();
                let _ = fs::remove_file(&state_path);
                proxy.stop().await;
                return Err(error);
            }
        };
        Ok(Self {
            guard,
            proxy,
            root_pem,
            fingerprint,
        })
    }

    async fn stop(self) -> io::Result<()> {
        // Keep forwarding until the guard has restored both proxy settings.
        let result = tokio::task::spawn_blocking(move || self.guard.stop()).await;
        self.proxy.stop().await;
        let removed = remove_root_certificate(&self.fingerprint);
        let state_path = self.root_pem.path().with_file_name(CA_STATE);
        self.root_pem.close()?;
        if removed.is_ok() {
            let _ = fs::remove_file(state_path);
        }
        result??;
        removed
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

fn proxy_status(dir: &Path) -> ProxyState {
    if proxy_manager::pending(dir) {
        ProxyState::Pending
    } else {
        ProxyState::Inactive
    }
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

enum Update {
    History(Catalog, bool),
    Recent(Catalog),
    Detail(Catalog),
}

type Requests = JoinSet<Result<Update, &'static str>>;

fn refresh_service(requests: &mut Requests, service: &Service) {
    if requests.is_empty() {
        let service = service.clone();
        requests.spawn(async move {
            service
                .history()
                .await
                .map(|(videos, page)| Update::History(videos, page))
        });
    }
}

pub async fn run(
    dir: PathBuf,
    port: u16,
    dest: PathBuf,
    mut input: mpsc::UnboundedReceiver<Command>,
    output: watch::Sender<Snapshot>,
) {
    let mut state = Snapshot::default();
    state.discovery.port = port;
    let mut session: Option<Session> = None;
    let mut https: Option<HttpsProxy> = None;
    let mut checks = JoinSet::<io::Result<bool>>::new();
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
    let mut receiver: Option<Receiver> = None;
    let mut service: Option<Service> = None;
    let mut requests = Requests::new();
    let mut recent = Catalog::default();
    let mut progress = interval(Duration::from_millis(250));
    let mut guard_check = interval(Duration::from_secs(1));
    let mut refresh = interval(Duration::from_secs(5));
    for timer in [&mut progress, &mut guard_check, &mut refresh] {
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    }
    let mut scheduled = false;
    let mut reading_page = false;
    loop {
        state.busy = false;
        publish(&mut state, &queue, &output);
        let command = tokio::select! {
            cmd = input.recv() => cmd.unwrap_or(Command::Quit),
            Some(result) = checks.join_next() => {
                if let Some(endpoint) = &mut state.https {
                    endpoint.status = match result {
                        Ok(Ok(true)) => CertificateStatus::Verified,
                        Ok(Ok(false)) => CertificateStatus::NotVerified,
                        Ok(Err(error)) => CertificateStatus::Unavailable(error.to_string()),
                        Err(_) => CertificateStatus::Unavailable("系统检测中断".into()),
                    };
                }
                continue;
            }
            message = async { https.as_mut().unwrap().wait_closed().await }, if https.is_some() => {
                record(&mut state, message);
                Command::StopHttps
            }
            _ = progress.tick(), if queue.as_ref().is_ok_and(Queue::running) => {
                if let Ok(q) = &mut queue && let Err(e) = q.tick() {
                    report(&mut state, e.to_string());
                }
                continue;
            }
            received = async { receiver.as_mut().unwrap().recv().await }, if receiver.is_some() => {
                if let Some(batch) = received {
                    catalog.merge(batch);
                    state.discovery.videos = catalog.videos();
                    state.discovery_result = None;
                    continue;
                }
                record(&mut state, "本机视频接收服务已中断");
                Command::StopDiscovery
            }
            Some(result) = requests.join_next() => {
                state.scanning = false;
                match result.unwrap_or(Err("数据服务读取中断")) {
                    Ok(Update::History(mut batch, page)) => {
                        state.discovery.source = Source::Local { page };
                        batch.merge(recent.clone());
                        catalog = batch;
                        state.discovery.videos = catalog.videos();
                    }
                    Ok(Update::Detail(batch)) => {
                        recent.merge(batch.clone());
                        catalog.merge(batch);
                        state.discovery.videos = catalog.videos();
                        state.discovery_result = Some("已取得视频详情，可选择下载".into());
                    }
                    Ok(Update::Recent(batch)) => {
                        let count = batch.videos().len();
                        recent = batch;
                        catalog.merge(recent.clone());
                        state.discovery.videos = catalog.videos();
                        state.discovery_result = Some(format!("已读取最近播放，共 {count} 条视频"));
                    }
                    Err(error) => {
                        state.discovery_result = Some(error.into());
                        if !reading_page {
                            service = None;
                            recent = Catalog::default();
                            state.discovery.source = Source::Idle;
                            catalog = Catalog::default();
                            state.discovery.videos.clear();
                            if session.is_some() {
                                record(&mut state, "数据源连接中断，正在恢复网络");
                                if let Err(error) = restore(&mut session,&dir).await {
                                    report(&mut state,error.to_string());
                                }
                                state.proxy = proxy_status(&dir);
                                state.discovery.https_detected = false;
                                scheduled = false;
                            }
                        }
                    }
                }
                reading_page = false;
                continue;
            }
            activity = async { session.as_mut().unwrap().proxy.activity.recv().await }, if session.is_some() => {
                if let Some(activity) = activity {
                    match activity {
                        Activity::Mp4 {url, size} if state.discovery.source == Source::Proxy => {
                            catalog.add_mp4(&url, size);
                            state.discovery.videos = catalog.videos();
                        }
                        Activity::Wechat {body, ..} if state.discovery.source == Source::Proxy => {
                            catalog.parse_bytes(&body);
                            state.discovery.videos = catalog.videos();
                        }
                        Activity::Tunnel if !state.discovery.https_detected => {
                            state.discovery.https_detected = true;
                            record(&mut state, "检测到视频号相关 HTTPS 连接，已建立解密通道");
                        }
                        _ => {}
                    }
                    // A burst of connections should schedule one scan, never defer it indefinitely.
                    if service.is_some() && !scheduled {
                        refresh.reset_after(Duration::from_millis(750));
                        scheduled = true;
                    }
                    continue;
                }
                record(&mut state, "本地代理监听已停止，正在恢复网络");
                Command::RestoreNetwork
            }
            _ = guard_check.tick(), if session.is_some() => {
                if session.as_mut().unwrap().guard.exited().is_ok_and(|exited| !exited) {
                    continue;
                }
                record(&mut state, "代理守护进程已退出，正在检查网络设置");
                Command::RestoreNetwork
            }
            _ = refresh.tick(), if service.is_some() => {
                scheduled = false;
                refresh_service(&mut requests,service.as_ref().unwrap());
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
            Command::Listen => {
                if state.discovery.source != Source::Idle || service.is_some() {
                    continue;
                }
                match Receiver::bind(port).await {
                    Ok(listener) => {
                        state.discovery.port = listener.port;
                        receiver = Some(listener);
                        state.discovery.source = Source::Listening;
                        state.discovery_result = None;
                        record(&mut state, "已开启本机视频记录接收");
                        Ok(())
                    }
                    Err(_) => Err(format!(
                        "无法监听 127.0.0.1:{port}，如果已启动本机数据服务，请选择「连接本机服务」"
                    )),
                }
            }
            Command::Discover => {
                if !matches!(state.discovery.source, Source::Idle | Source::Local { .. })
                    || !requests.is_empty()
                {
                    continue;
                }
                state.discovery_result = None;
                match Service::new(port) {
                    Ok(client) => {
                        state.scanning = true;
                        refresh_service(&mut requests, &client);
                        service = Some(client);
                        refresh.reset();
                        continue;
                    }
                    Err(error) => Err(error.to_owned()),
                }
            }
            Command::ReadDetail(id) => {
                if !matches!(state.discovery.source, Source::Local { page: true })
                    || !requests.is_empty()
                {
                    continue;
                }
                if let (Some(client), Some(nonce)) = (service.clone(), catalog.detail_nonce(&id)) {
                    state.scanning = true;
                    state.discovery_result = None;
                    reading_page = true;
                    requests
                        .spawn(async move { client.detail(&id, &nonce).await.map(Update::Detail) });
                }
                continue;
            }
            Command::ReadRecent => {
                if !matches!(state.discovery.source, Source::Local { page: true })
                    || !requests.is_empty()
                {
                    continue;
                }
                if let Some(service) = service.clone() {
                    reading_page = true;
                    state.scanning = true;
                    state.discovery_result = None;
                    requests.spawn(async move { service.recent().await.map(Update::Recent) });
                }
                continue;
            }
            Command::StopDiscovery => {
                requests.shutdown().await;
                if let Some(listener) = receiver.take() {
                    listener.stop().await
                }
                service = None;
                reading_page = false;
                scheduled = false;
                state.scanning = false;
                state.discovery.source = Source::Idle;
                state.discovery_result = None;
                catalog = Catalog::default();
                recent = Catalog::default();
                state.discovery.videos.clear();
                record(&mut state, "已断开数据源并清空本次发现记录");
                if session.is_some() {
                    let result = restore(&mut session, &dir).await;
                    state.proxy = proxy_status(&dir);
                    state.discovery.https_detected = false;
                    result.map(|_| ()).map_err(|error| error.to_string())
                } else {
                    Ok(())
                }
            }
            Command::StartHttps => {
                if https.is_some() {
                    continue;
                }
                match HttpsProxy::start(&dir).await {
                    Ok(active) => {
                        state.https = Some(HttpsEndpoint {
                            port: active.port(),
                            certificate: active.certificate().to_owned(),
                            fingerprint: active.fingerprint(),
                            status: CertificateStatus::Checking,
                        });
                        let check = active.certificate_check();
                        checks.spawn_blocking(move || check.verify());
                        https = Some(active);
                        record(
                            &mut state,
                            "本机 HTTPS 代理已启动，仅接受加密的 CONNECT 隧道",
                        );
                        Ok(())
                    }
                    Err(error) => Err(format!("本机 HTTPS 代理启动失败，{error}")),
                }
            }
            Command::CheckHttps => {
                if checks.is_empty()
                    && let (Some(active), Some(endpoint)) = (&https, &mut state.https)
                {
                    endpoint.status = CertificateStatus::Checking;
                    let check = active.certificate_check();
                    checks.spawn_blocking(move || check.verify());
                }
                Ok(())
            }
            Command::StopHttps => {
                let Some(active) = https.take() else { continue };
                checks.detach_all();
                state.https = None;
                record(&mut state, "已停止本机 HTTPS 代理");
                active
                    .stop()
                    .await
                    .map_err(|e| format!("临时证书清理失败，{e}"))
            }
            Command::EnableProxy => {
                if session.is_some()
                    || state.scanning
                    || state.proxy != ProxyState::Inactive
                    || !matches!(state.discovery.source, Source::Idle | Source::Local { .. })
                {
                    continue;
                }
                state.busy = true;
                output.send_replace(state.clone());
                match Session::start(&dir).await {
                    Ok(active) => {
                        if state.discovery.source == Source::Idle {
                            state.discovery.source = Source::Proxy;
                        }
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
                state.proxy = proxy_status(&dir);
                scheduled = false;
                state.discovery.https_detected = false;
                if state.discovery.source == Source::Proxy {
                    state.discovery.source = Source::Idle;
                    state.discovery_result = None;
                    state.discovery.videos.clear();
                    catalog = Catalog::default();
                }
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
                    requests.shutdown().await;
                    if let Some(listener) = receiver.take() {
                        listener.stop().await
                    }
                    if let Some(active) = https.take() {
                        checks.detach_all();
                        state.https = None;
                        if let Err(error) = active.stop().await {
                            report(&mut state, format!("临时证书清理失败，{error}"));
                        }
                    }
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
