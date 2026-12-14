use super::{Backend, Mac, Session};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

pub struct Guard {
    child: Child,
    pub service: String,
    pub port: u16,
}
impl Guard {
    pub fn start(dir: &Path, port: u16, pid: u32, config: &Path) -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .process_group(0)
            .arg("--proxy-guard")
            .arg(dir)
            .arg(port.to_string())
            .arg(pid.to_string())
            .arg(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line)?;
        if line.trim().is_empty() {
            finish(child)?;
            return Err(io::Error::other("代理守护进程启动失败"));
        }
        Ok(Self {
            child,
            service: line.trim().into(),
            port,
        })
    }
    pub fn exited(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }
    pub fn stop(mut self) -> io::Result<()> {
        if let Some(mut pipe) = self.child.stdin.take() {
            let _ = pipe.write_all(b"q");
        }
        finish(self.child)
    }
}

fn finish(child: Child) -> io::Result<()> {
    let output = child.wait_with_output()?;
    if output.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(if reason.trim().is_empty() {
        "代理守护进程意外退出".to_owned()
    } else {
        reason.trim().to_owned()
    }))
}

fn healthy(port: u16) -> io::Result<()> {
    TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(1))
        .map(|_| ())
        .map_err(|_| io::Error::other("本地代理端口无响应"))
}

// A closed pipe without a stop message means the client disappeared.
pub fn supervise(
    net: &impl Backend,
    dir: &Path,
    port: u16,
    on_disconnect: impl FnOnce(),
) -> io::Result<()> {
    healthy(port)?;
    let session = Session::begin(net, dir, port)?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut byte = [0];
        let normal = io::stdin().read_exact(&mut byte).is_ok() && byte == *b"q";
        let _ = tx.send(normal);
    });
    let outcome = (|| {
        writeln!(io::stdout(), "{}", session.name())?;
        let mut ticks = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(normal) => return Ok(normal),
                Err(RecvTimeoutError::Disconnected) => return Ok(false),
                Err(RecvTimeoutError::Timeout) => {
                    healthy(port)?;
                    ticks += 1;
                    if ticks % 3 == 0 {
                        session.verify()?;
                    }
                }
            }
        }
    })();
    let restored = session.restore();
    if matches!(outcome, Ok(false)) {
        on_disconnect();
    }
    restored?;
    outcome.map(|_| ())
}

pub fn run_guard() -> io::Result<()> {
    let mut args = std::env::args_os().skip(2);
    let invalid = || io::Error::other("代理守护进程参数无效");
    let dir = args.next().ok_or_else(invalid)?;
    let port = args
        .next()
        .and_then(|s| s.to_str()?.parse::<std::num::NonZeroU16>().ok())
        .ok_or_else(invalid)?;
    let pid = args
        .next()
        .and_then(|s| s.to_str()?.parse::<std::num::NonZeroU32>().ok())
        .ok_or_else(invalid)?;
    let config = args.next().ok_or_else(invalid)?;
    let path = Path::new(&config);
    if path.parent() != Some(Path::new(&dir))
        || !path
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with(".engine-session-"))
        || !path.is_file()
    {
        return Err(invalid());
    }
    supervise(&Mac, Path::new(&dir), port.get(), || {
        // Only terminate the orphan whose command still names this unique session config.
        let pid = pid.to_string();
        if let Ok(info) = Command::new("/bin/ps")
            .args(["-ww", "-p", &pid, "-o", "command="])
            .output()
            && info.status.success()
            && let Ok(cmd) = String::from_utf8(info.stdout)
            && cmd.contains("/wx_video_download ")
            && cmd
                .trim_end()
                .ends_with(&format!("--config {}", path.display()))
        {
            let _ = Command::new("/bin/kill").args(["-TERM", &pid]).status();
            let _ = fs::remove_file(path);
        }
    })
}
