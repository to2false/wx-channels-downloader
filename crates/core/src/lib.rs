use std::{future::Future, path::PathBuf};

pub const PAGE_SIZE: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Status {
    Waiting,
    Preparing,
    Downloading,
    Paused,
    Merging,
    Finished,
    Failed,
    Cancelled,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Pause,
    Resume,
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearFinished {
    One(u64),
    /// Number of completed records shown at confirmation.
    All(usize),
}

impl Status {
    pub fn action(self) -> Option<Action> {
        match self {
            Self::Waiting => Some(Action::Start),
            Self::Downloading => Some(Action::Pause),
            Self::Paused => Some(Action::Resume),
            Self::Failed | Self::Cancelled => Some(Action::Retry),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Active,
    Paused,
    Finished,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    pub filter: Filter,
    pub page: usize,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            filter: Filter::All,
            page: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Task {
    pub id: u64,
    pub name: String,
    pub status: Status,
    pub size: u64,
    pub downloaded: u64,
    pub speed: u64,
    pub progress: f64,
    pub error: String,
    pub file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub tasks: Vec<Task>,
    pub total: usize,
    pub counts: [usize; 5],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub version: String,
    pub proxy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartMode {
    DownloadOnly,
    Configured,
}

pub trait DownloadEngine {
    type Error: std::error::Error;

    fn status(&self) -> impl Future<Output = Result<Service, Self::Error>>;
    fn start(&mut self, mode: StartMode) -> impl Future<Output = Result<(), Self::Error>>;
    fn stop(&mut self) -> impl Future<Output = Result<(), Self::Error>>;
    fn tasks(&self, query: Query) -> impl Future<Output = Result<Page, Self::Error>>;
    fn create(&self, url: &str) -> impl Future<Output = Result<(), Self::Error>>;
    fn apply(&self, id: u64, action: Action) -> impl Future<Output = Result<(), Self::Error>>;
    fn clear_finished(
        &mut self,
        target: ClearFinished,
    ) -> impl Future<Output = Result<usize, Self::Error>>;
    fn owned(&mut self) -> bool;
    fn changed(&mut self) -> impl Future<Output = ()>;
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineInfo {
    pub installed: Option<String>,
    pub size: u64,
    pub previous: Option<String>,
    pub automatic: bool,
    pub latest: Option<String>,
    pub download_size: u64,
    pub notes: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ProxyState {
    #[default]
    Inactive,
    Active {
        service: String,
        port: u16,
    },
    Pending,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub author: String,
    pub from_wechat: bool,
    pub submitted: bool,
    pub available: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct Discovery {
    pub connected: bool,
    pub videos: Vec<Video>,
    pub warning: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheAccess {
    #[default]
    Unchecked,
    Checking,
    Readable,
    Missing,
    Denied,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CachePhase {
    #[default]
    NoReport,
    Waiting,
    Complete,
    Denied,
    Failed,
}

#[derive(Debug)]
pub enum Command {
    ChooseBackend(Backend),
    CheckCache,
    Discover,
    ReadRecent,
    DownloadVideos(Vec<String>),
    EnableProxy,
    RestoreNetwork,
    CheckUpdate,
    SetAutomatic(bool),
    Install(String),
    Import(PathBuf),
    Rollback,
    Refresh,
    Start(StartMode),
    Stop,
    Query(Query),
    Create(String),
    Apply(u64, Action),
    ClearFinished(ClearFinished),
    Quit,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    #[default]
    Native,
    Go,
}

// Private playback information must never enter the UI snapshot or event log.
pub struct VideoSource {
    pub id: String,
    pub title: String,
    pub url: String,
    pub key: Option<u64>,
}

#[derive(Clone, Default, PartialEq)]
pub struct Snapshot {
    pub backend: Backend,
    pub cache_access: CacheAccess,
    pub cache_phase: Option<CachePhase>,
    pub discovery: Discovery,
    pub reading_recent: bool,
    pub discovery_result: Option<String>,
    pub engine: EngineInfo,
    pub proxy: ProxyState,
    pub updating: Option<&'static str>,
    pub update_message: Option<String>,
    pub service: Option<Service>,
    pub owned: bool,
    pub query: Query,
    pub page: Page,
    pub busy: bool,
    pub notice: Option<String>,
    pub events: Vec<String>,
    pub created: u64,
    pub quit: bool,
}
