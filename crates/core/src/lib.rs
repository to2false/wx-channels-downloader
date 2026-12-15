use std::path::PathBuf;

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
pub enum CertificateStatus {
    Checking,
    Verified,
    NotVerified,
    Unavailable(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct HttpsEndpoint {
    pub port: u16,
    pub certificate: PathBuf,
    pub fingerprint: String,
    pub status: CertificateStatus,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub author: String,
    pub submitted: bool,
    pub available: bool,
    pub can_resolve: bool,
}

#[derive(Clone, Default, PartialEq)]
pub struct Discovery {
    pub https_detected: bool,
    pub videos: Vec<Video>,
    pub source: Source,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    Idle,
    Proxy,
    Listening,
    Local {
        page: bool,
    },
}

#[derive(Debug)]
pub enum Command {
    Listen,
    ReadRecent,
    ReadDetail(String),
    StopDiscovery,
    Discover,
    DownloadVideos(Vec<String>),
    ReadDetailLink(String),
    EnableProxy,
    StartHttps,
    CheckHttps,
    StopHttps,
    RestoreNetwork,
    Query(Query),
    Create(String),
    Apply(u64, Action),
    ClearFinished(ClearFinished),
    Quit,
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
    pub ready: bool,
    pub discovery: Discovery,
    pub scanning: bool,
    pub discovery_result: Option<String>,
    pub proxy: ProxyState,
    pub https: Option<HttpsEndpoint>,
    pub query: Query,
    pub page: Page,
    pub busy: bool,
    pub notice: Option<String>,
    pub events: Vec<String>,
    pub created: u64,
    pub quit: bool,
}
