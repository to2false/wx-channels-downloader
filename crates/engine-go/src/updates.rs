use crate::{Error, GoEngine};
use channels_core::{DownloadEngine, EngineInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::{NamedTempFile, TempDir};

const REPO: &str = "ltaoo/wx_channels_download";
const BINARY: &str = "wx_video_download";

// Known release hashes also allow a first install without any connection to GitHub.
const OFFLINE: [(&str, &str, &str); 2] = [
    (
        "v261123",
        "8a110cd95f3eb36d12a9820d04fe0e63722662ddd097973bfb547f9589c2013a",
        "87af30628528b6c638d9b06b16a529727706bacfb00b9f070f68e4702a9b2a76",
    ),
    (
        "v261106",
        "bc5b73744fcf9d9b055d61582850a5cd300c0be42788ec6ad80a2f5ecef2c1b3",
        "03a55813adf33c0f055499aa8e916c26cb6a61b102b743ab680f60cc5a0af476",
    ),
];

fn reject(message: &str) -> Error {
    Error::Rejected(message.to_owned())
}
fn valid_tag(tag: &str) -> bool {
    tag.len() == 7 && tag.starts_with('v') && tag[1..].bytes().all(|b| b.is_ascii_digit())
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn digest(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    body: Option<String>,
    prerelease: bool,
    draft: bool,
    assets: Vec<Asset>,
}
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Release {
    tag: String,
    notes: String,
    size: u64,
    sha256: String,
}

fn archive_name(tag: &str) -> String {
    format!("wx_video_download_{tag}_darwin_arm64.zip")
}

async fn fetch(url: &str, file: &Path, seconds: u32, limit: u64) -> Result<(), Error> {
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    let network_error = |_: reqwest::Error| reject("无法从 GitHub 获取引擎资源，请检查网络后重试");
    let mut response = channels_http::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(seconds.into()))
        .build()?
        .get(url)
        .send()
        .await
        .map_err(network_error)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(reject(&format!(
            "获取 GitHub 引擎资源失败（HTTP {}）",
            response.status()
        )));
    }
    if response.content_length().is_some_and(|len| len > limit) {
        return Err(reject("引擎资源超过大小限制"));
    }
    let mut output = tokio::fs::File::create(file).await?;
    let mut remaining = limit;
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .ok_or_else(|| reject("引擎资源超过大小限制"))?;
        output.write_all(&chunk).await?;
    }
    output.flush().await?;
    Ok(())
}

pub async fn latest() -> Result<Release, Error> {
    let file = NamedTempFile::new()?;
    fetch(
        &format!("https://api.github.com/repos/{REPO}/releases/latest"),
        file.path(),
        15,
        4_000_000,
    )
    .await?;
    let release: GithubRelease = serde_json::from_reader(file.reopen()?)?;
    let tag = release.tag_name;
    if !valid_tag(&tag) || release.draft || release.prerelease {
        return Err(reject("上游版本格式不受支持"));
    }
    let asset = release
        .assets
        .into_iter()
        .find(|a| a.name == archive_name(&tag))
        .ok_or_else(|| reject("最新版本没有 Apple Silicon 安装包"))?;
    let hash = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| reject("上游未提供有效的 SHA-256 校验值"))?;
    if !(1..=128_000_000).contains(&asset.size) {
        return Err(reject("发布包大小异常"));
    }
    Ok(Release {
        tag,
        notes: release.body.unwrap_or_default(),
        size: asset.size,
        sha256: hash.to_ascii_lowercase(),
    })
}

#[derive(Clone, Serialize, Deserialize, Default)]
struct Manifest {
    active: Option<String>,
    previous: Option<String>,
    latest: Option<Release>,
    last_check: u64,
    auto_disabled: bool,
}

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    manifest: Manifest,
}

pub struct Prepared {
    tag: String,
    staging: TempDir,
}

impl Store {
    pub fn open(workdir: &Path) -> Result<Self, Error> {
        let root = workdir.join("engines");
        let manifest: Manifest = match fs::read(root.join("state.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Manifest::default(),
            Err(e) => return Err(e.into()),
        };
        if manifest
            .active
            .iter()
            .chain(manifest.previous.iter())
            .chain(manifest.latest.iter().map(|r| &r.tag))
            .any(|tag| !valid_tag(tag))
        {
            return Err(reject("本地引擎版本记录无效"));
        }
        Ok(Self { root, manifest })
    }

    fn commit(&mut self, next: Manifest) -> Result<(), Error> {
        fs::create_dir_all(&self.root)?;
        let file = NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(file.as_file(), &next)?;
        file.persist(self.root.join("state.json"))
            .map_err(|e| e.error)?;
        self.manifest = next;
        Ok(())
    }

    pub fn set_automatic(&mut self, enabled: bool) -> Result<(), Error> {
        self.commit(Manifest {
            auto_disabled: !enabled,
            ..self.manifest.clone()
        })
    }

    pub fn check_due(&self) -> bool {
        !self.manifest.auto_disabled && now().saturating_sub(self.manifest.last_check) >= 86400
    }

    pub fn checked(&mut self, release: Release) -> Result<(), Error> {
        self.commit(Manifest {
            last_check: now(),
            latest: Some(release),
            ..self.manifest.clone()
        })
    }

    pub fn executable(&self) -> PathBuf {
        self.manifest
            .active
            .as_ref()
            .map(|tag| self.root.join(tag).join(BINARY))
            .unwrap_or_default()
    }

    pub fn info(&self) -> EngineInfo {
        let size = self
            .executable()
            .metadata()
            .map(|m| m.len())
            .unwrap_or_default();
        let latest = self.manifest.latest.as_ref();
        EngineInfo {
            installed: self.manifest.active.clone().filter(|_| size > 0),
            previous: self.manifest.previous.clone(),
            size,
            automatic: !self.manifest.auto_disabled,
            latest: latest.map(|r| r.tag.clone()),
            download_size: latest.map_or(0, |r| r.size),
            notes: latest.map(|r| r.notes.clone()).unwrap_or_default(),
        }
    }

    pub async fn download(&self, tag: &str) -> Result<Prepared, Error> {
        let release = self
            .manifest
            .latest
            .as_ref()
            .filter(|r| r.tag == tag)
            .ok_or_else(|| reject("发布版本已变化，请重新确认"))?;
        let staging = self.stage()?;
        let copy = staging.path().join("package");
        let url = format!(
            "https://github.com/{REPO}/releases/download/{tag}/{}",
            archive_name(tag)
        );
        fetch(&url, &copy, 180, release.size).await?;
        if copy.metadata()?.len() != release.size {
            return Err(reject("下载文件不完整"));
        }
        if digest(&copy)? != release.sha256 {
            return Err(reject("SHA-256 校验失败，已取消安装"));
        }
        Self::prepare(staging, tag, false)
    }

    fn stage(&self) -> Result<TempDir, Error> {
        fs::create_dir_all(&self.root)?;
        Ok(tempfile::tempdir_in(&self.root)?)
    }

    pub fn import(&self, path: &Path) -> Result<Prepared, Error> {
        let metadata = path.metadata()?;
        if !metadata.is_file() || !(1..=128_000_000).contains(&metadata.len()) {
            return Err(reject("请选择有效的引擎文件或压缩包"));
        }
        let staging = self.stage()?;
        let copy = staging.path().join("package");
        fs::copy(path, &copy)?;
        let hash = digest(&copy)?;
        if let Some(r) = &self.manifest.latest
            && hash == r.sha256
        {
            return Self::prepare(staging, &r.tag, false);
        }
        for (tag, archive, binary) in OFFLINE {
            if hash == archive || hash == binary {
                return Self::prepare(staging, tag, hash == binary);
            }
        }
        Err(reject(
            "文件未通过 SHA-256 校验。请导入官方 Apple Silicon ZIP，或先检查更新获取最新校验值。",
        ))
    }

    fn prepare(staging: TempDir, tag: &str, raw: bool) -> Result<Prepared, Error> {
        let exe = staging.path().join(BINARY);
        let copy = staging.path().join("package");
        if raw {
            fs::rename(copy, &exe)?;
        } else {
            for name in [BINARY, "LICENSE"] {
                let status = Command::new("/usr/bin/unzip")
                    .arg("-p")
                    .arg(&copy)
                    .arg(name)
                    .stdin(Stdio::null())
                    .stdout(File::create(staging.path().join(name))?)
                    .status()?;
                if !status.success() {
                    return Err(reject("发布包缺少引擎或许可证"));
                }
            }
            fs::remove_file(copy)?;
        }
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755))?;
        let version = Command::new(&exe)
            .arg("version")
            .current_dir(staging.path())
            .stdin(Stdio::null())
            .output()?;
        if !version.status.success()
            || String::from_utf8_lossy(&version.stdout)
                .trim()
                .trim_start_matches('v')
                != &tag[1..]
        {
            return Err(reject("引擎自检失败，实际版本与发布信息不符"));
        }
        Ok(Prepared {
            tag: tag.to_owned(),
            staging,
        })
    }

    pub async fn activate(
        &mut self,
        engine: &mut GoEngine,
        package: Prepared,
    ) -> Result<(), Error> {
        let Prepared { tag, staging } = package;
        let dest = self.root.join(&tag);
        fs::create_dir_all(&dest)?;
        for name in ["LICENSE", BINARY] {
            let file = staging.path().join(name);
            if file.exists() {
                fs::rename(file, dest.join(name))?;
            }
        }
        self.switch(engine, tag).await
    }

    pub async fn rollback(&mut self, engine: &mut GoEngine) -> Result<(), Error> {
        let tag = self
            .manifest
            .previous
            .clone()
            .ok_or_else(|| reject("暂无可回退版本"))?;
        self.switch(engine, tag).await
    }

    async fn switch(&mut self, engine: &mut GoEngine, tag: String) -> Result<(), Error> {
        let candidate = self.root.join(&tag).join(BINARY);
        if !candidate.is_file() {
            return Err(reject("所选版本文件不存在，请重新安装"));
        }
        engine.check_guard()?;
        let resume_proxy = engine.guard.is_some();
        let mode = if engine.owned() { engine.mode } else { None };
        if mode.is_some() {
            engine.stop().await?;
        }
        let old = std::mem::replace(&mut engine.exe, candidate);
        let mut next = self.manifest.clone();
        if next.active.as_ref() != Some(&tag) {
            next.previous = next.active.replace(tag.clone());
        }
        let retired = self
            .manifest
            .previous
            .clone()
            .filter(|t| Some(t) != next.previous.as_ref() && t != &tag);
        // Publish the selection only after the running service has passed the API check.
        let result = async {
            if let Some(mode) = mode {
                engine.start(mode).await?;
                let health = engine.status().await?;
                if health.version.trim_start_matches('v') != &tag[1..] {
                    return Err(reject("运行版本与目标版本不符"));
                }
                engine.tasks(Default::default()).await?;
                if resume_proxy {
                    engine.enable_proxy().await?;
                }
            }
            self.commit(next)
        }
        .await;
        if let Err(error) = result {
            engine.exe = old;
            if let Some(mode) = mode {
                if engine.owned() {
                    engine.stop().await?;
                }
                if let Err(restore) = engine.start(mode).await {
                    return Err(Error::Rejected(format!(
                        "切换失败（{error}），原版本重启失败（{restore}）"
                    )));
                }
                if resume_proxy {
                    engine.enable_proxy().await?;
                }
            }
            return Err(Error::Rejected(format!("切换失败，已保留原版本。{error}")));
        }
        if let Some(tag) = retired {
            let folder = self.root.join(tag);
            for name in [BINARY, "LICENSE"] {
                let _ = fs::remove_file(folder.join(name));
            }
            let _ = fs::remove_dir(folder);
        }
        Ok(())
    }
}
