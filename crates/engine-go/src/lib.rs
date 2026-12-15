mod cache;
pub use cache::{probe_cache, wechat_profiles};
mod discovery;
mod network;
pub use discovery::Recent;
pub mod updates;
mod wire;
pub use network::{download_dir, runtime_config};

use channels_core::{
    Action, ClearFinished, DownloadEngine, Filter, PAGE_SIZE, Page, Query, Service, StartMode,
    Status, Task,
};
use futures_util::StreamExt;
use reqwest::{Client, Url};
use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{Instant, sleep, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("本地引擎请求失败：{0}")]
    Http(#[from] reqwest::Error),
    #[error("无法解析引擎响应：{0}")]
    Json(#[from] serde_json::Error),
    #[error("引擎响应不完整，请检查版本")]
    Invalid,
    #[error("{0}")]
    Rejected(String),
    #[error("引擎文件或进程错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("请填写 HTTP 或 HTTPS 文件直链")]
    InvalidUrl,
    #[error("本地端口已被占用，请刷新连接或检查端口")]
    Busy,
    #[error("本应用没有启动该进程")]
    NotOwned,
    #[error("引擎已退出，请查看启动日志，检查证书和端口")]
    Exited,
    #[error("等待引擎响应超时，请查看启动日志")]
    Timeout,
}

pub struct GoEngine {
    log: cache::EngineLog,
    catalog: discovery::Catalog,
    port: u16,
    base: String,
    client: Client,
    exe: PathBuf,
    dir: PathBuf,
    child: Option<Child>,
    guard: Option<proxy_manager::Guard>,
    config: Option<tempfile::NamedTempFile>,
    mode: Option<StartMode>,
    stream: Option<WebSocketStream<MaybeTlsStream<TcpStream>>>,
}

impl GoEngine {
    pub fn new(port: u16, exe: PathBuf, dir: PathBuf) -> Result<Self, Error> {
        let client = channels_http::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self {
            log: Default::default(),
            catalog: Default::default(),
            port,
            base: format!("http://127.0.0.1:{port}/api"),
            client,
            exe,
            dir,
            child: None,
            guard: None,
            config: None,
            mode: None,
            stream: None,
        })
    }

    fn signal_stop(&mut self) -> Result<(), Error> {
        if !self.owned() {
            return Err(Error::NotOwned);
        }
        let id = self.child.as_ref().unwrap().id();
        if !Command::new("/bin/kill")
            .args(["-TERM", &id.to_string()])
            .status()?
            .success()
        {
            return Err(Error::Rejected("发送停止信号失败".into()));
        }
        Ok(())
    }
}

impl Drop for GoEngine {
    fn drop(&mut self) {
        if self.guard.is_some() {
            let _ = self.restore_network();
        }
        if self.owned() {
            let _ = self.signal_stop();
        }
    }
}

impl DownloadEngine for GoEngine {
    type Error = Error;

    fn owned(&mut self) -> bool {
        if let Some(child) = &mut self.child
            && matches!(child.try_wait(), Ok(Some(_)))
        {
            self.child = None;
            self.config = None;
            self.mode = None;
        }
        self.child.is_some()
    }

    async fn status(&self) -> Result<Service, Error> {
        let s: wire::Health =
            wire::request(self.client.get(format!("{}/status", self.base))).await?;
        Ok(Service {
            version: s.version,
            proxy: s.proxy.listening,
        })
    }

    async fn start(&mut self, mode: StartMode) -> Result<(), Error> {
        if self.owned()
            || TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, self.port))
                .await
                .is_ok()
        {
            return Err(Error::Busy);
        }
        fs::create_dir_all(&self.dir)?;
        let config = runtime_config(&self.dir, self.port, mode)?;
        let mut command = Command::new(&self.exe);
        if mode == StartMode::DownloadOnly {
            command.arg("server");
        }
        let log = fs::File::create(self.dir.join("engine.log"))?;
        self.log = Default::default();
        self.child = Some(
            command
                .current_dir(&self.dir)
                .env("WX_CHANNELS_DOWNLOAD_CONFIG_FILEPATH", config.path())
                .arg("--workdir")
                .arg(&self.dir)
                .arg("--config")
                .arg(config.path())
                .stdin(Stdio::null())
                .stderr(log.try_clone()?)
                .stdout(log)
                .spawn()?,
        );
        self.config = Some(config);
        self.mode = Some(mode);
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            sleep(Duration::from_millis(200)).await;
            if !self.owned() {
                return Err(Error::Exited);
            }
            if self.status().await.is_ok() {
                return Ok(());
            }
        }
        self.stop().await?;
        Err(Error::Timeout)
    }

    async fn stop(&mut self) -> Result<(), Error> {
        self.restore_network()?;
        self.stream = None;
        self.signal_stop()?;
        for _ in 0..100 {
            sleep(Duration::from_millis(100)).await;
            if !self.owned() {
                return Ok(());
            }
        }
        Err(Error::Timeout)
    }

    async fn tasks(&self, query: Query) -> Result<Page, Error> {
        let status = match query.filter {
            Filter::All => "",
            Filter::Active => "0,1,2,4",
            Filter::Paused => "3",
            Filter::Finished => "5",
            Filter::Failed => "6,7",
        };
        let records: wire::Records = wire::request(self.client.get(format!(
            "{}/v1/download_task/list?page={}&page_size={PAGE_SIZE}&status={status}",
            self.base, query.page
        )))
        .await?;
        Ok(records.into())
    }

    async fn create(&self, url: &str) -> Result<(), Error> {
        let url = Url::parse(url.trim()).map_err(|_| Error::InvalidUrl)?;
        if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
            return Err(Error::InvalidUrl);
        }
        let batch: wire::Batch = wire::request(
            self.client
                .post(format!("{}/v1/download_task/create_by_url", self.base))
                .json(&serde_json::json!({"objects":[{"url":url.as_str(),"auto_start":false}]})),
        )
        .await?;
        batch.check(None)
    }

    async fn apply(&self, id: u64, action: Action) -> Result<(), Error> {
        let path = match action {
            Action::Start => "start",
            Action::Pause => "pause",
            Action::Resume => "resume",
            Action::Retry => "retry",
        };
        let batch: wire::Batch = wire::request(
            self.client
                .post(format!("{}/v1/download_task/{path}", self.base))
                .json(&serde_json::json!({"task_ids":[id]})),
        )
        .await?;
        batch.check(Some(id))
    }

    async fn clear_finished(&mut self, target: ClearFinished) -> Result<usize, Error> {
        let changed = || Error::Rejected("已完成记录已变化，请刷新后重新确认".into());
        let base = format!("{}/v1/download_task", self.base);
        // Collect all pages before clearing. Deleting a page shifts the remaining records.
        let mut ids = Vec::new();
        match target {
            ClearFinished::One(id) => {
                let record: wire::Record =
                    wire::request(self.client.get(format!("{base}/list?task_id={id}"))).await?;
                let task = Task::from(record);
                if task.id != id || task.status != Status::Finished {
                    return Err(changed());
                }
                ids.push(id);
            }
            ClearFinished::All(count) => {
                for page in 1..=count.div_ceil(PAGE_SIZE) {
                    let records = self
                        .tasks(Query {
                            filter: Filter::Finished,
                            page,
                        })
                        .await?;
                    if records.total != count
                        || records.tasks.iter().any(|t| t.status != Status::Finished)
                    {
                        return Err(changed());
                    }
                    ids.extend(records.tasks.into_iter().map(|t| t.id));
                }
                ids.sort_unstable();
                ids.dedup();
                if ids.is_empty() || ids.len() != count {
                    return Err(changed());
                }
            }
        }
        let mut cleared = 0;
        for chunk in ids.chunks(PAGE_SIZE) {
            let result: wire::Batch = wire::request(
                self.client
                    .post(format!("{base}/clear"))
                    .json(&serde_json::json!({"task_ids":chunk, "delete_files":false})),
            )
            .await?;
            let removed = result.cleared_ids(chunk)?;
            self.catalog
                .submitted
                .retain(|_, task_id| !removed.contains(task_id));
            cleared += removed.len();
        }
        if cleared != ids.len() {
            return Err(Error::Rejected(format!(
                "已清理 {cleared} 条记录，另有 {} 条未清理，请刷新后重试",
                ids.len() - cleared
            )));
        }
        Ok(cleared)
    }

    // Events invalidate the current page. A periodic refresh also covers lost connections.
    async fn changed(&mut self) {
        loop {
            if self.stream.is_none() {
                let url = format!("ws://127.0.0.1:{}/ws/v1/download_task", self.port);
                if let Ok(Ok((stream, _))) =
                    timeout(Duration::from_secs(2), connect_async(url)).await
                {
                    self.stream = Some(stream);
                }
            }
            if let Some(stream) = self.stream.as_mut() {
                while let Some(Ok(frame)) = stream.next().await {
                    match frame {
                        Message::Text(_) => return,
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
                self.stream = None;
            }
            sleep(Duration::from_secs(2)).await;
        }
    }
}
