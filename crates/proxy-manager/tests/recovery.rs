use proxy_manager::{Backend, Device, Endpoint, Session, recover};
use std::{fs, io, path::Path};

struct Settings<'a>(&'a Path);
impl Backend for Settings<'_> {
    fn primary(&self) -> io::Result<Device> {
        Ok(Device {
            id: "wifi-id".into(),
            name: "Wi-Fi".into(),
        })
    }
    fn verify_effective(&self, port: u16) -> io::Result<()> {
        if self.0.join("inactive").exists()
            || self.read(&self.primary()?, false)? != Endpoint::local(port)
        {
            return Err(io::Error::other("inactive"));
        }
        Ok(())
    }
    fn check_conflicts(&self) -> io::Result<()> {
        Ok(())
    }
    fn read(&self, _: &Device, secure: bool) -> io::Result<Endpoint> {
        Ok(serde_json::from_slice(&fs::read(
            self.0.join(secure.to_string()),
        )?)?)
    }
    fn write(&self, _: &Device, secure: bool, value: &Endpoint) -> io::Result<()> {
        if !value.enabled && self.0.join("deny-restore").exists() {
            return Err(io::Error::other("permission denied"));
        }
        if secure && value.enabled && self.0.join("deny-https").exists() {
            return Err(io::Error::other("denied"));
        }
        fs::write(self.0.join(secure.to_string()), serde_json::to_vec(value)?)
    }
}

#[test]
fn restore_only_owned_protocols_after_restart() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let settings = Settings(dir.path());
    let device = settings.primary()?;
    let old = Endpoint {
        enabled: false,
        host: "previous.local".into(),
        port: 8080,
        authenticated: false,
    };
    settings.write(&device, false, &old)?;
    settings.write(&device, true, &Endpoint::default())?;
    fs::write(dir.path().join("deny-https"), "")?;
    assert!(Session::begin(&settings, dir.path(), 2023).is_err());
    assert_eq!(settings.read(&device, false)?, old);
    fs::remove_file(dir.path().join("deny-https"))?;
    fs::write(dir.path().join("inactive"), "")?;
    assert!(Session::begin(&settings, dir.path(), 2023).is_err());
    assert_eq!(settings.read(&device, true)?, Endpoint::default());
    fs::remove_file(dir.path().join("inactive"))?;
    let session = Session::begin(&settings, dir.path(), 2023)?;
    assert_eq!(settings.read(&device, true)?, Endpoint::local(2023));
    assert!(recover(&settings, dir.path()).is_err());
    drop(session);
    settings.write(&device, true, &Endpoint::local(7890))?;
    fs::write(dir.path().join("deny-restore"), "")?;
    assert!(recover(&settings, dir.path()).is_err());
    assert!(proxy_manager::pending(dir.path()));
    fs::remove_file(dir.path().join("deny-restore"))?;
    assert!(recover(&settings, dir.path())?);
    assert_eq!(settings.read(&device, false)?, old);
    assert_eq!(settings.read(&device, true)?, Endpoint::local(7890));
    assert!(!recover(&settings, dir.path())?);
    assert!(Session::begin(&settings, dir.path(), 2023).is_err());
    assert_eq!(settings.read(&device, false)?, old);
    Ok(())
}

#[test]
fn guard_process() -> io::Result<()> {
    let Some(folder) = std::env::var_os("WX_TEST_RECOVERY_DIR") else {
        return Ok(());
    };
    let path = Path::new(&folder);
    let port = fs::read_to_string(path.join("port"))?.parse().unwrap();
    proxy_manager::supervise(&Settings(path), path, port, || {
        fs::write(path.join("disconnected"), "").unwrap()
    })
}

#[test]
fn guard_restores_after_parent_and_listener_disappear() -> io::Result<()> {
    use std::{
        io::Write,
        net::TcpListener,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    for event in ["quit", "client-crash", "engine-crash"] {
        let dir = tempfile::tempdir()?;
        let net = Settings(dir.path());
        let device = net.primary()?;
        for secure in [false, true] {
            net.write(&device, secure, &Endpoint::default())?;
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        fs::write(dir.path().join("port"), port.to_string())?;
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "guard_process", "--nocapture"])
            .env("WX_TEST_RECOVERY_DIR", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut pipe = child.stdin.take().unwrap();
        let start = Instant::now();
        while net.read(&device, true).ok() != Some(Endpoint::local(port)) {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(20));
        }
        match event {
            "quit" => pipe.write_all(b"q")?,
            "client-crash" => drop(pipe),
            _ => drop(listener),
        }
        while child.try_wait()?.is_none() {
            assert!(start.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(
            dir.path().join("disconnected").exists(),
            event == "client-crash"
        );
        assert!(!proxy_manager::pending(dir.path()));
        for secure in [false, true] {
            assert_eq!(net.read(&device, secure)?, Endpoint::default())
        }
    }
    Ok(())
}
