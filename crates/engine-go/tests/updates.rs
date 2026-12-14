use channels_core::{DownloadEngine, StartMode};
use engine_go::{GoEngine, updates::Store};
use std::{fs, net::TcpListener, os::unix::fs::PermissionsExt, path::PathBuf};

#[tokio::test]
#[ignore = "需要本地缓存的 v261106 和 v261123 官方发布包"]
async fn install_upgrade_recover_and_reopen() {
    let archives = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let archive = |tag| archives.join(format!("wx_video_download_v{tag}_darwin_arm64.zip"));
    let home = tempfile::tempdir().unwrap();
    let dir = home.path();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = format!(
        "api:\n  hostname: 127.0.0.1\n  port: {port}\nproxy:\n  enabled: false\n  system: false\n  skipInstallRootCert: true\nupdate:\n  sources: []\ndownload:\n  dir: '{}'\n",
        dir.display()
    );
    fs::write(dir.join("config.yaml"), &config).unwrap();

    let mut store = Store::open(dir).unwrap();
    assert!(store.info().installed.is_none());
    assert!(store.check_due());
    let mut engine = GoEngine::new(port, store.executable(), dir.into()).unwrap();
    let older = store.import(&archive(261106)).unwrap();
    store.activate(&mut engine, older).await.unwrap();
    assert!(!engine.owned());
    engine.start(StartMode::DownloadOnly).await.unwrap();
    assert_eq!(
        engine
            .status()
            .await
            .unwrap()
            .version
            .trim_start_matches('v'),
        "261106"
    );

    let bad = dir.join("wx_video_download_v261123_darwin_arm64.zip");
    fs::write(&bad, b"PK damaged package").unwrap();
    assert!(store.import(&bad).is_err());
    assert!(engine.owned());

    let newer = store.import(&archive(261123)).unwrap();
    store.activate(&mut engine, newer).await.unwrap();
    assert_eq!(
        engine
            .status()
            .await
            .unwrap()
            .version
            .trim_start_matches('v'),
        "261123"
    );
    assert_eq!(store.info().previous.as_deref(), Some("v261106"));

    // Force a real spawn failure after shutdown. The prior service must come back.
    let old = dir.join("engines/v261106/wx_video_download");
    fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.rollback(&mut engine).await.is_err());
    assert_eq!(
        engine
            .status()
            .await
            .unwrap()
            .version
            .trim_start_matches('v'),
        "261123"
    );
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    store.rollback(&mut engine).await.unwrap();
    assert_eq!(
        engine
            .status()
            .await
            .unwrap()
            .version
            .trim_start_matches('v'),
        "261106"
    );
    engine.stop().await.unwrap();
    store.set_automatic(false).unwrap();
    let reopened = Store::open(dir).unwrap();
    assert_eq!(reopened.info().installed.as_deref(), Some("v261106"));
    assert!(!reopened.info().automatic);
    assert!(!reopened.check_due());
    let mut offline = GoEngine::new(port, reopened.executable(), dir.into()).unwrap();
    offline.start(StartMode::DownloadOnly).await.unwrap();
    assert!(!offline.status().await.unwrap().proxy);
    offline.stop().await.unwrap();
    assert_eq!(fs::read_to_string(dir.join("config.yaml")).unwrap(), config);
}
