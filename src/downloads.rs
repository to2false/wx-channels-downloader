mod transfer;

#[cfg(test)]
mod tests;

use channels_core::{
    Action, ClearFinished, Filter, PAGE_SIZE, Page, Query, Status, Task, VideoSource,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use transfer::Transfer;
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("读写下载目录失败：{0}")]
    Io(#[from] io::Error),
    #[error("内置任务记录无法读取，请检查 downloads.json")]
    Records(#[from] serde_json::Error),
}

type Result<T> = std::result::Result<T, Error>;
const CONCURRENCY: usize = 2;

#[derive(Serialize, Deserialize)]
struct Entry {
    task: Task,
    video_id: Option<String>,
    url: Option<String>,
    key: Option<u64>,
    #[serde(skip)]
    partial: Option<transfer::Partial>,
    #[serde(skip)]
    active: Option<Transfer>,
}

fn source(raw: &str) -> Result<Url> {
    let invalid = || Error::Invalid("请填写 HTTP 或 HTTPS 文件直链");
    let parsed = Url::parse(raw.trim()).map_err(|_| invalid())?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid());
    }
    Ok(parsed)
}

fn filename(raw: &str) -> String {
    let mut name = String::new();
    for c in raw.trim_matches([' ', '.']).chars() {
        if name.len() + c.len_utf8() > 190 {
            break;
        }
        name.push(if c.is_control() || matches!(c, '/' | '\\' | ':') {
            '_'
        } else {
            c
        });
    }
    if name.is_empty() {
        "download".into()
    } else {
        name
    }
}

impl Entry {
    fn new(id: u64, name: String, url: Url, video_id: Option<String>, key: Option<u64>) -> Self {
        let status = if video_id.is_some() {
            Status::Preparing
        } else {
            Status::Waiting
        };
        Self {
            task: Task {
                id,
                name,
                status,
                size: 0,
                downloaded: 0,
                speed: 0,
                progress: 0.,
                error: String::new(),
                file: None,
            },
            url: Some(url.into()),
            video_id,
            key,
            partial: None,
            active: None,
        }
    }

    fn fail(&mut self, error: Error) {
        self.active = None;
        self.partial = None;
        self.task.status = Status::Failed;
        self.task.error = error.to_string();
        self.task.speed = 0;
    }
}

pub struct Queue {
    client: reqwest::Client,
    path: PathBuf,
    dest: PathBuf,
    entries: Vec<Entry>,
    next_id: u64,
}

impl Queue {
    pub fn open(dir: &Path, dest: PathBuf) -> Result<Self> {
        let path = dir.join("downloads.json");
        let mut entries: Vec<Entry> = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mut next_id = 1;
        for entry in &mut entries {
            let t = &mut entry.task;
            if t.id < next_id || t.id == u64::MAX {
                return Err(Error::Invalid("内置任务编号异常"));
            }
            next_id = t.id + 1;
            if t.status != Status::Finished {
                entry.url = Some(source(entry.url.as_deref().unwrap_or_default())?.into());
                if matches!(t.status, Status::Downloading | Status::Preparing) {
                    t.status = Status::Paused;
                }
                t.downloaded = 0;
                t.speed = 0;
                t.progress = 0.;
            }
        }
        let client = channels_http::builder()
            .connect_timeout(std::time::Duration::from_secs(12))
            .read_timeout(std::time::Duration::from_secs(45))
            .timeout(std::time::Duration::from_secs(6 * 3600))
            .build()
            .map_err(|_| Error::Invalid("无法初始化下载客户端"))?;
        Ok(Self {
            client,
            path,
            dest,
            entries,
            next_id,
        })
    }

    // The manifest is private to the macOS user and independent of Go's database.
    fn save(&self) -> Result<()> {
        let dir = self.path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let file = NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file(), &self.entries)?;
        file.persist(&self.path).map_err(|e| e.error)?;
        Ok(())
    }

    fn append(&mut self, items: Vec<Entry>) -> Result<()> {
        let before = self.entries.len();
        self.entries.extend(items);
        if let Err(e) = self.save() {
            self.entries.truncate(before);
            return Err(e);
        }
        self.next_id += (self.entries.len() - before) as u64;
        Ok(())
    }

    pub fn create(&mut self, raw: &str) -> Result<()> {
        let url = source(raw)?;
        let name = filename(
            url.path_segments()
                .and_then(|mut p| p.next_back())
                .unwrap_or_default(),
        );
        self.append(vec![Entry::new(self.next_id, name, url, None, None)])
    }

    pub fn submitted(&self, id: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.video_id.as_deref() == Some(id) && e.task.status != Status::Failed)
    }

    pub fn videos(&mut self, sources: Vec<VideoSource>) -> Result<String> {
        let mut entries = Vec::new();
        for video in sources {
            if self.submitted(&video.id) {
                continue;
            }
            let raw = if video.title.trim().is_empty() {
                &video.id
            } else {
                &video.title
            };
            entries.push(Entry::new(
                self.next_id + entries.len() as u64,
                filename(raw),
                source(&video.url)?,
                Some(video.id),
                video.key,
            ));
        }
        let count = entries.len();
        if count == 0 {
            return Err(Error::Invalid("这些视频已在内置下载列表中"));
        }
        self.append(entries)?;
        Ok(format!("已加入内置下载，共 {count} 项"))
    }

    pub fn page(&self, query: Query) -> Page {
        let mut page = Page::default();
        let offset = query.page.saturating_sub(1) * PAGE_SIZE;
        for e in self.entries.iter().rev() {
            let group = match e.task.status {
                Status::Paused => Filter::Paused,
                Status::Finished => Filter::Finished,
                Status::Failed | Status::Cancelled => Filter::Failed,
                _ => Filter::Active,
            };
            page.counts[0] += 1;
            page.counts[group as usize] += 1;
            if query.filter == Filter::All || query.filter == group {
                if page.total >= offset && page.tasks.len() < PAGE_SIZE {
                    page.tasks.push(e.task.clone());
                }
                page.total += 1;
            }
        }
        page
    }

    pub async fn apply(&mut self, id: u64, action: Action) -> Result<()> {
        let e = self
            .entries
            .iter_mut()
            .find(|e| e.task.id == id && e.task.status.action() == Some(action))
            .ok_or(Error::Invalid("任务状态已变化，请刷新后重试"))?;
        if action == Action::Pause {
            if let Some(active) = e.active.take() {
                match active.stop().await {
                    Ok(partial) => {
                        e.task.downloaded = partial.downloaded;
                        e.task.size = partial.size;
                        e.partial = Some(partial);
                    }
                    Err(err) => {
                        e.fail(err);
                        return self.save();
                    }
                }
            }
            e.task.status = Status::Paused;
        } else {
            e.task.status = Status::Preparing;
            e.task.error.clear();
        }
        e.task.speed = 0;
        self.save()
    }

    pub fn clear(&mut self, target: ClearFinished) -> Result<usize> {
        let matches = |e: &Entry| {
            e.task.status == Status::Finished
                && match target {
                    ClearFinished::One(id) => id == e.task.id,
                    ClearFinished::All(_) => true,
                }
        };
        let count = self.entries.iter().filter(|e| matches(e)).count();
        let expected = match target {
            ClearFinished::One(_) => 1,
            ClearFinished::All(n) => n,
        };
        if count == 0 || count != expected {
            return Err(Error::Invalid("已完成记录已变化，请刷新后重新确认"));
        }
        let (removed, kept): (Vec<_>, Vec<_>) = self.entries.drain(..).partition(matches);
        self.entries = kept;
        if let Err(e) = self.save() {
            self.entries.extend(removed);
            self.entries.sort_by_key(|e| e.task.id);
            return Err(e);
        }
        Ok(count)
    }

    pub fn running(&self) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(e.task.status, Status::Preparing | Status::Downloading))
    }

    pub fn tick(&mut self) -> Result<()> {
        let mut dirty = false;
        let mut slots = CONCURRENCY;
        for e in &mut self.entries {
            if let Some(active) = &mut e.active {
                match active.poll(&mut e.task) {
                    Ok(None) => {
                        slots -= 1;
                        continue;
                    }
                    Ok(Some(partial)) => {
                        e.active = None;
                        match partial.finish(e, &self.dest) {
                            Ok(()) => {
                                e.url = None;
                                e.key = None;
                            }
                            Err(err) => e.fail(err),
                        }
                    }
                    Err(err) => e.fail(err),
                }
                dirty = true;
            }
        }
        for e in &mut self.entries {
            if slots == 0 {
                break;
            }
            if e.task.status != Status::Preparing {
                continue;
            }
            match Transfer::start(&self.client, e, &self.dest) {
                Ok(active) => {
                    e.active = Some(active);
                    e.task.status = Status::Downloading;
                    slots -= 1;
                }
                Err(err) => e.fail(err),
            }
            dirty = true;
        }
        if dirty {
            self.save()?;
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        if !self.running() {
            return Ok(());
        }
        for e in &mut self.entries {
            if let Some(active) = e.active.take() {
                let _ = active.stop().await;
            }
            if matches!(e.task.status, Status::Preparing | Status::Downloading) {
                e.task.status = Status::Paused;
            }
        }
        self.save()
    }
}
