use crate::Error;
use channels_core::{Page, Status, Task};
use serde::{Deserialize, de::DeserializeOwned};
use std::{collections::HashMap, path::PathBuf};

#[derive(Deserialize)]
struct Envelope {
    code: i32,
    msg: String,
    data: Option<serde_json::Value>,
}

pub async fn request<T: DeserializeOwned>(request: reqwest::RequestBuilder) -> Result<T, Error> {
    let response = request
        .send()
        .await?
        .error_for_status()?
        .json::<Envelope>()
        .await?;
    if response.code != 0 {
        return Err(Error::Rejected(response.msg));
    }
    Ok(serde_json::from_value(
        response.data.ok_or(Error::Invalid)?,
    )?)
}

#[derive(Deserialize)]
pub struct Health {
    pub version: String,
    pub proxy: Proxy,
}

#[derive(Deserialize)]
pub struct Proxy {
    pub listening: bool,
    #[serde(default)]
    pub addr: String,
}

#[derive(Deserialize)]
pub struct Batch {
    #[serde(alias = "tasks")]
    results: Vec<Outcome>,
}

#[derive(Deserialize)]
struct Outcome {
    success: bool,
    error: Option<String>,
    task_id: Option<u64>,
}

impl Batch {
    pub fn cleared_ids(self, ids: &[u64]) -> Result<Vec<u64>, Error> {
        if self.results.len() != ids.len() {
            return Err(Error::Invalid);
        }
        let mut cleared = Vec::new();
        for (item, &id) in self.results.into_iter().zip(ids) {
            if item.task_id != Some(id) {
                return Err(Error::Invalid);
            }
            if item.success {
                cleared.push(id);
            }
        }
        Ok(cleared)
    }

    pub fn check(self, expected: Option<u64>) -> Result<(), Error> {
        let [item] = self.results.as_slice() else {
            return Err(Error::Invalid);
        };
        if expected.is_some() && item.task_id != expected {
            return Err(Error::Invalid);
        }
        if !item.success {
            return Err(Error::Rejected(
                item.error.clone().unwrap_or_else(|| "操作未成功".into()),
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
pub struct Records {
    list: Option<Vec<Record>>,
    total: usize,
    stats: HashMap<u8, usize>,
}

#[derive(Deserialize)]
pub struct Record {
    id: std::num::NonZeroU64,
    name: String,
    status: i32,
    size: i64,
    downloaded: i64,
    speed: i64,
    progress: f64,
    error: String,
    files: Option<Vec<File>>,
}

#[derive(Deserialize)]
struct File {
    file_path: PathBuf,
}

impl From<Records> for Page {
    fn from(records: Records) -> Page {
        let stat = |s: u8| records.stats.get(&s).copied().unwrap_or_default();
        let counts = [
            records.stats.values().sum(),
            stat(0) + stat(1) + stat(2) + stat(4),
            stat(3),
            stat(5),
            stat(6) + stat(7),
        ];
        let tasks = records
            .list
            .unwrap_or_default()
            .into_iter()
            .map(Task::from)
            .collect();
        Page {
            tasks,
            counts,
            total: records.total,
        }
    }
}

impl From<Record> for Task {
    fn from(r: Record) -> Task {
        let status = match r.status {
            0 => Status::Waiting,
            1 => Status::Preparing,
            2 => Status::Downloading,
            3 => Status::Paused,
            4 => Status::Merging,
            5 => Status::Finished,
            6 => Status::Failed,
            7 => Status::Cancelled,
            _ => Status::Unknown,
        };
        Task {
            id: r.id.get(),
            name: r.name,
            status,
            size: r.size.max(0) as u64,
            downloaded: r.downloaded.max(0) as u64,
            speed: r.speed.max(0) as u64,
            progress: r.progress.clamp(0., 100.),
            error: r.error,
            file: r
                .files
                .unwrap_or_default()
                .into_iter()
                .map(|f| f.file_path)
                .find(|p| p.is_absolute()),
        }
    }
}
