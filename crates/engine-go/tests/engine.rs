use channels_core::{Action, DownloadEngine, Filter, Query, StartMode, Status};
use engine_go::{GoEngine, updates::Store};
use std::{fs, net::TcpListener, path::PathBuf};

#[tokio::test]
#[ignore = "需要 v261123 官方发布包，可用 scripts/test-engine 准备并运行"]
async fn isolated_engine_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let config = format!(
        r#"proxy:
  enabled: false
  system: false
  skipInstallRootCert: true
api:
  hostname: 127.0.0.1
  port: {port}
update:
  sources: []
download:
  dir: '{}'
  playDoneAudio: false
"#,
        dir.path().display()
    );
    fs::write(dir.path().join("config.yaml"), config).unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let mut owner = GoEngine::new(port, store.executable(), dir.path().into()).unwrap();
    let archive = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/wx_video_download_v261123_darwin_arm64.zip");
    let package = store.import(&archive).unwrap();
    store.activate(&mut owner, package).await.unwrap();
    let mut guest = GoEngine::new(port, store.executable(), dir.path().into()).unwrap();
    assert!(owner.status().await.is_err());
    owner.start(StartMode::DownloadOnly).await.unwrap();
    assert!(!owner.status().await.unwrap().proxy);
    assert!(
        owner
            .tasks(Query::default())
            .await
            .unwrap()
            .tasks
            .is_empty()
    );
    assert!(guest.start(StartMode::Configured).await.is_err());
    assert!(guest.stop().await.is_err());
    assert!(owner.status().await.is_ok());
    assert!(owner.apply(999999, Action::Pause).await.is_err());
    assert!(owner.create("file:///tmp/local").await.is_err());
    owner.create("http://127.0.0.1:1/test.mp4").await.unwrap();
    let page = owner.tasks(Query::default()).await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.tasks[0].name, "test.mp4");
    assert_eq!(page.tasks[0].status, Status::Waiting);
    let completed = Query {
        filter: Filter::Finished,
        page: 1,
    };
    assert_eq!(owner.tasks(completed).await.unwrap().total, 0);
    // The isolated service is also the HTTP origin, so the transfer never leaves loopback.
    owner
        .create(&format!("http://127.0.0.1:{port}/api/status"))
        .await
        .unwrap();
    let id = owner.tasks(Query::default()).await.unwrap().tasks[0].id;
    let (changed, started) = tokio::join!(
        tokio::time::timeout(std::time::Duration::from_secs(5), guest.changed()),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            owner.apply(id, Action::Start).await
        }
    );
    started.unwrap();
    changed.unwrap();
    let mut finished = owner.tasks(completed).await.unwrap();
    for _ in 0..50 {
        if finished.total > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        finished = owner.tasks(completed).await.unwrap();
    }
    assert_eq!(
        finished.total,
        1,
        "{:?}",
        owner.tasks(Query::default()).await.unwrap()
    );
    let task = &finished.tasks[0];
    assert_eq!(task.id, id);
    assert_eq!(task.progress, 100.);
    let file = task.file.as_ref().unwrap();
    assert!(
        file.canonicalize()
            .unwrap()
            .starts_with(dir.path().canonicalize().unwrap())
    );
    assert!(
        fs::read_to_string(file)
            .unwrap()
            .contains("server_statuses")
    );
    owner.stop().await.unwrap();
    assert!(guest.status().await.is_err());
    // The regular entry also respects an existing config with the proxy switched off.
    owner.start(StartMode::Configured).await.unwrap();
    assert!(!owner.status().await.unwrap().proxy);
    assert_eq!(owner.tasks(completed).await.unwrap().total, 1);
    owner.stop().await.unwrap();
}

#[test]
fn legacy_settings_are_isolated_from_the_system_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let original =
        "proxy:\n  enabled: true\n  system: true\n  port: 2999\ndownload:\n  maxRunning: 7\n";
    let path = dir.path().join("config.yaml");
    fs::write(&path, original).unwrap();
    let config = engine_go::runtime_config(dir.path(), 2022, StartMode::Configured).unwrap();
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_reader(config.reopen().unwrap()).unwrap();
    assert_eq!(value["proxy"]["system"], false);
    assert_eq!(value["proxy"]["hostname"], "127.0.0.1");
    assert_eq!(value["proxy"]["port"], 2999);
    assert_eq!(value["download"]["maxRunning"], 7);
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}
