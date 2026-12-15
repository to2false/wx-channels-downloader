use super::{Backend, CertificateAuthority, Mac, Session, macos::install_root_certificate};
use std::{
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
    pub fn start(dir: &Path, port: u16, ca: &CertificateAuthority) -> io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .process_group(0)
            .arg("--proxy-guard")
            .arg(dir)
            .arg(port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line)?;
        if line.trim() != "ready" {
            finish(child)?;
            return Err(io::Error::other("代理守护进程未就绪"));
        }
        // The guard now owns the lock and can roll back even if the client disappears.
        if let Err(error) = install_root_certificate(dir, ca) {
            drop(child.stdin.take());
            if let Err(cleanup) = finish(child) {
                return Err(io::Error::other(format!("{error}。{cleanup}")));
            }
            return Err(error);
        }
        child.stdin.as_mut().unwrap().write_all(b"y")?;
        line.clear();
        output.read_line(&mut line)?;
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
    let session = Session::begin_with(net, dir, port, || {
        writeln!(io::stdout(), "ready")?;
        let mut ack = [0];
        if io::stdin().read(&mut ack)? == 0 || ack != *b"y" {
            return Err(io::Error::other("代理启动已取消"));
        }
        Ok(())
    })?;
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
    if args.next().is_some() {
        return Err(invalid());
    }
    supervise(&Mac, Path::new(&dir), port.get(), || {})
}
