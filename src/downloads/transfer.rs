use super::{Entry, Error, Result, Status, Task, filename};
use rand_core::{RngCore, SeedableRng};
use rand_isaac::Isaac64Rng;
use reqwest::{
    Client, RequestBuilder, Response,
    header::{CONTENT_RANGE, ETAG, HeaderName, HeaderValue, IF_RANGE, LAST_MODIFIED, RANGE},
};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use tokio::{
    io::{AsyncSeekExt, AsyncWriteExt, BufWriter},
    sync::{oneshot, watch},
    task::JoinSet,
};

const PREFIX: usize = 131072;

pub(super) fn decode(bytes: &mut [u8], key: u64) {
    let mut seed = [0; 32];
    seed[..8].copy_from_slice(&key.to_le_bytes());
    let mut rng = Isaac64Rng::from_seed(seed);
    for chunk in bytes.chunks_mut(8) {
        for (byte, mask) in chunk.iter_mut().zip(rng.next_u64().to_be_bytes()) {
            *byte ^= mask;
        }
    }
}

pub(super) struct Partial {
    body: NamedTempFile,
    validator: Option<(HeaderName, HeaderValue)>,
    pub downloaded: u64,
    pub size: u64,
    complete: bool,
}

pub(super) struct Transfer {
    worker: JoinSet<Result<Partial>>,
    cancel: oneshot::Sender<()>,
    progress: watch::Receiver<(u64, u64)>,
    last: Instant,
    bytes: u64,
}

impl Transfer {
    pub fn start(client: &Client, entry: &mut Entry, dest: &Path) -> Result<Self> {
        fs::create_dir_all(dest)?;
        let partial = match entry.partial.take() {
            Some(p) if p.complete || p.validator.is_some() => p,
            _ => Partial {
                body: NamedTempFile::new_in(dest)?,
                validator: None,
                downloaded: 0,
                size: 0,
                complete: false,
            },
        };
        let url = entry
            .url
            .as_deref()
            .ok_or(Error::Invalid("下载地址已失效"))?;
        let offset = partial.downloaded;
        entry.task.downloaded = offset;
        entry.task.size = partial.size;
        if offset == 0 {
            entry.task.progress = 0.;
        }
        let (tx, progress) = watch::channel((offset, partial.size));
        let (cancel, stop) = oneshot::channel();
        let mut worker = JoinSet::new();
        worker.spawn(partial.download(client.get(url), tx, stop));
        Ok(Self {
            worker,
            cancel,
            progress,
            last: Instant::now(),
            bytes: offset,
        })
    }

    pub fn poll(&mut self, task: &mut Task) -> Result<Option<Partial>> {
        let result = self.worker.try_join_next();
        (task.downloaded, task.size) = *self.progress.borrow();
        if task.size > 0 {
            task.progress = (task.downloaded as f64 * 100. / task.size as f64).min(99.9);
        }
        let elapsed = self.last.elapsed();
        if elapsed >= Duration::from_millis(500) {
            task.speed =
                (task.downloaded.saturating_sub(self.bytes) as f64 / elapsed.as_secs_f64()) as u64;
            self.last = Instant::now();
            self.bytes = task.downloaded;
        }
        result
            .map(|r| r.map_err(|_| Error::Invalid("下载任务异常中止"))?)
            .transpose()
    }

    pub async fn stop(mut self) -> Result<Partial> {
        let _ = self.cancel.send(());
        self.worker
            .join_next()
            .await
            .expect("one transfer per task")
            .map_err(|_| Error::Invalid("下载任务异常中止"))?
    }
}

fn network_error(err: reqwest::Error) -> Error {
    // reqwest errors can include the full signed URL.
    Error::Invalid(if err.is_timeout() {
        "下载超时，请重试"
    } else if err.is_redirect() {
        "下载重定向异常，请检查地址"
    } else {
        "下载失败，请检查地址或网络后重试"
    })
}

impl Partial {
    fn check_response(&mut self, response: &Response) -> Result<()> {
        let headers = response.headers();
        if headers
            .iter()
            .map(|(k, v)| k.as_str().len() + v.len() + 4)
            .sum::<usize>()
            > 65536
        {
            return Err(Error::Invalid("下载响应头过大"));
        }
        let status = response.status().as_u16();
        if matches!(status, 401 | 403 | 410) {
            return Err(Error::Invalid("下载地址已失效，请重新获取"));
        }
        if self.downloaded == 0 {
            if status == 206 {
                return Err(Error::Invalid("服务器只返回了部分内容"));
            }
            if status != 200 {
                return Err(Error::Invalid("下载失败，请检查地址或网络后重试"));
            }
            self.size = response.content_length().unwrap_or(0);
            self.validator = headers
                .get(ETAG)
                .filter(|tag| tag.as_bytes().starts_with(b"\"") && tag.as_bytes().ends_with(b"\""))
                .map(|tag| (ETAG, tag.clone()))
                .or_else(|| {
                    headers
                        .get(LAST_MODIFIED)
                        .map(|time| (LAST_MODIFIED, time.clone()))
                });
            return Ok(());
        }
        let invalid = || Error::Invalid("文件已变化或服务器不支持续传，请重试以重新下载");
        let prefix = format!("bytes {}-", self.downloaded);
        let (end, total) = headers
            .get(CONTENT_RANGE)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix(&prefix))
            .and_then(|s| s.split_once('/'))
            .ok_or_else(invalid)?;
        let total = total.parse::<u64>().map_err(|_| invalid())?;
        if status != 206
            || total <= self.downloaded
            || end.parse::<u64>().ok() != Some(total - 1)
            || (self.size != 0 && self.size != total)
            || response
                .content_length()
                .is_some_and(|n| n != total - self.downloaded)
            || self
                .validator
                .as_ref()
                .is_some_and(|(key, old)| headers.get(key).is_some_and(|new| new != old))
        {
            return Err(invalid());
        }
        self.size = total;
        Ok(())
    }

    async fn download(
        mut self,
        mut request: RequestBuilder,
        progress: watch::Sender<(u64, u64)>,
        mut stop: oneshot::Receiver<()>,
    ) -> Result<Self> {
        if self.complete {
            return Ok(self);
        }
        if self.downloaded > 0
            && let Some((_, tag)) = &self.validator
        {
            request = request
                .header(RANGE, format!("bytes={}-", self.downloaded))
                .header(IF_RANGE, tag.clone());
        }
        let mut response = tokio::select! {
            _ = &mut stop => return Ok(self),
            result = request.send() => result.map_err(network_error)?,
        };
        self.check_response(&response)?;
        progress.send_replace((self.downloaded, self.size));
        let mut file = tokio::fs::File::from_std(self.body.reopen()?);
        file.seek(SeekFrom::Start(self.downloaded)).await?;
        let mut output = BufWriter::with_capacity(128 * 1024, file);
        loop {
            let chunk = tokio::select! {
                _ = &mut stop => break,
                result = response.chunk() => result.map_err(network_error)?,
            };
            let Some(chunk) = chunk else {
                self.complete = true;
                break;
            };
            output.write_all(&chunk).await?;
            self.downloaded += chunk.len() as u64;
            progress.send_replace((self.downloaded, self.size));
        }
        output.flush().await?;
        Ok(self)
    }

    pub fn finish(self, entry: &mut Entry, dest: &Path) -> Result<()> {
        let task = &mut entry.task;
        if task.downloaded == 0 || (task.size != 0 && task.downloaded != task.size) {
            return Err(Error::Invalid("下载文件不完整，请重试"));
        }
        let mut body = self.body;
        if entry.video_id.is_some() {
            let file = body.as_file_mut();
            let limit = if entry.key.is_some() { PREFIX } else { 8 };
            let mut bytes = vec![0; task.downloaded.min(limit as u64) as usize];
            file.read_exact(&mut bytes)?;
            if let Some(key) = entry.key {
                decode(&mut bytes, key);
            }
            if bytes.get(4..8) != Some(b"ftyp") {
                return Err(Error::Invalid("视频格式或解码信息无效，请重新播放后再下载"));
            }
            if entry.key.is_some() {
                file.rewind()?;
                file.write_all(&bytes)?;
            }
        }
        let mut name = filename(&task.name);
        if entry.video_id.is_some() && !name.to_lowercase().ends_with(".mp4") {
            name.push_str(".mp4");
        }
        let path = Path::new(&name);
        let stem = path.file_stem().unwrap().to_string_lossy();
        let suffix = path
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy()))
            .unwrap_or_default();
        for n in 0..10000 {
            let target = if n == 0 {
                dest.join(&name)
            } else {
                dest.join(format!("{stem} ({n}){suffix}"))
            };
            match body.persist_noclobber(&target) {
                Ok(_) => {
                    task.status = Status::Finished;
                    task.file = Some(target);
                    task.progress = 100.;
                    task.size = task.downloaded;
                    task.speed = 0;
                    return Ok(());
                }
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => body = e.file,
                Err(e) => return Err(e.error.into()),
            }
        }
        Err(Error::Invalid("下载目录同名文件过多"))
    }
}
