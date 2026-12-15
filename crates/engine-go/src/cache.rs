use super::{GoEngine, StartMode};
use channels_core::{CacheAccess, CachePhase};
use std::{
    fs,
    io::{ErrorKind, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub fn wechat_profiles(home: &Path) -> PathBuf {
    home.join(
        "Library/Containers/com.tencent.xinWeChat/Data/Documents/app_data/radium/web/profiles",
    )
}

pub fn probe_cache(profiles: &Path) -> CacheAccess {
    // Opening the directory can prompt macOS. Never enumerate or change its contents.
    match fs::read_dir(profiles) {
        Ok(_) => CacheAccess::Readable,
        Err(e) => match e.kind() {
            ErrorKind::NotFound => CacheAccess::Missing,
            ErrorKind::PermissionDenied => CacheAccess::Denied,
            _ => CacheAccess::Failed,
        },
    }
}

#[derive(Default)]
pub(super) struct EngineLog {
    offset: u64,
    cache: CachePhase,
    pub(super) no_details: bool,
}

impl EngineLog {
    fn observe(&mut self, line: &str) {
        if line.contains("微信 LiteApp SDK 缓存处理未完成")
            || line.contains("无法检查微信 LiteApp SDK 缓存")
        {
            self.cache =
                if line.contains("operation not permitted") || line.contains("permission denied") {
                    CachePhase::Denied
                } else {
                    CachePhase::Failed
                };
        } else if line.contains("微信仍在运行") && line.contains("LiteApp SDK 缓存") {
            self.cache = CachePhase::Waiting;
        } else if line.contains("微信 LiteApp SDK 缓存检查完成")
            || line.contains("已移走微信 LiteApp SDK 缓存")
        {
            self.cache = CachePhase::Complete;
        }
        self.no_details |= line.contains("没有捕获到视频详情");
    }

    fn update(&mut self, path: &Path) -> std::io::Result<()> {
        let mut file = fs::File::open(path)?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = Vec::new();
        file.take(65536).read_to_end(&mut bytes)?;
        // Retry a partially written line on the next poll.
        let end = match bytes.iter().rposition(|&b| b == b'\n') {
            Some(index) => index + 1,
            None if bytes.len() == 65536 => bytes.len(),
            None => return Ok(()),
        };
        for line in String::from_utf8_lossy(&bytes[..end]).lines() {
            self.observe(line);
        }
        self.offset += end as u64;
        Ok(())
    }
}

impl GoEngine {
    pub fn cache_phase(&mut self) -> Option<CachePhase> {
        if self.child.is_none() || self.mode != Some(StartMode::Configured) {
            return None;
        }
        let _ = self.log.update(&self.dir.join("engine.log"));
        Some(self.log.cache)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn probe_distinguishes_missing_denied_recovered_and_invalid_directory() {
        let temp = tempfile::tempdir().unwrap();
        let profiles = temp.path().join("profiles");
        assert_eq!(probe_cache(&profiles), CacheAccess::Missing);
        fs::write(&profiles, []).unwrap();
        assert_eq!(probe_cache(&profiles), CacheAccess::Failed);
        fs::remove_file(&profiles).unwrap();
        fs::create_dir(&profiles).unwrap();
        fs::set_permissions(&profiles, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = probe_cache(&profiles);
        fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(denied, CacheAccess::Denied);
        assert_eq!(probe_cache(&profiles), CacheAccess::Readable);
        assert_eq!(fs::read_dir(profiles).unwrap().count(), 0);
    }

    #[test]
    fn engine_reports_latest_cache_result_independently_of_video_warnings() {
        let mut log = EngineLog::default();
        log.observe(
            "微信 LiteApp SDK 缓存处理未完成：open /private/profiles: operation not permitted",
        );
        log.observe("没有捕获到视频详情");
        assert_eq!(log.cache, CachePhase::Denied);
        assert!(log.no_details);
        log.observe("无法检查微信 LiteApp SDK 缓存：permission denied");
        assert_eq!(log.cache, CachePhase::Denied);
        log.observe("微信 LiteApp SDK 缓存处理未完成：disk full");
        assert_eq!(log.cache, CachePhase::Failed);
    }

    #[test]
    fn delayed_completion_after_a_long_log_replaces_waiting() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut log = EngineLog::default();
        writeln!(
            file,
            "微信仍在运行。请完全退出微信，应用会自动检查并备份移走 LiteApp SDK 缓存"
        )
        .unwrap();
        file.write_all(&b"log\n".repeat(16384)).unwrap();
        log.update(file.path()).unwrap();
        assert_eq!(log.cache, CachePhase::Waiting);
        write!(file, "微信 LiteApp SDK 缓存检查").unwrap();
        log.update(file.path()).unwrap();
        assert_eq!(log.cache, CachePhase::Waiting);
        writeln!(file, "完成，可以重新打开微信。").unwrap();
        log.update(file.path()).unwrap();
        assert_eq!(log.cache, CachePhase::Complete);
    }
}
