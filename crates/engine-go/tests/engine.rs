use channels_core::{
    Action, ClearFinished, DownloadEngine, Filter, PAGE_SIZE, Query, StartMode, Status,
};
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
    let waiting_id = page.tasks[0].id;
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
    // The optional playback import uses the engine’s real /ws/channels bridge.
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    assert!(!owner.discover().await.unwrap().connected);
    let (mut ws, _) = connect_async(format!("ws://127.0.0.1:{port}/ws/channels"))
        .await
        .unwrap();
    assert!(owner.discover().await.unwrap().connected);
    let page = async {
        let request: Value =
            serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(request["data"]["key"], "key:channels:play_history");
        let video = json!({"id":"777","contact":{"nickname":"测试作者"},"objectDesc":{"mediaType":4,"description":"散步","media":[{"url":format!("http://127.0.0.1:{port}/api/status?video=1"), "urlToken":"&part=test", "decodeKey":"18446744073709551614"}] }});
        let response = json!({"id":request["data"]["id"],"data":{"errCode":0,"data":{"objects":[video,video,{"id":"778","objectDesc":{"mediaType":2}}]}}});
        ws.send(Message::Text(response.to_string().into()))
            .await
            .unwrap();
    };
    let (recent, ()) = tokio::time::timeout(std::time::Duration::from_secs(4), async {
        tokio::join!(owner.recent_request(), page)
    })
    .await
    .unwrap();
    // A partial local visit should not hide the complete video from playback history.
    let response:Value=reqwest::Client::builder().no_proxy().build().unwrap()
        .post(format!("http://127.0.0.1:{port}/api/browse_history/create"))
        .json(&json!({"objects":[{"platform":"wxchannels","content":{
            "id":"777","contact":{"username":"fixture"},"objectDesc":{"mediaType":4,"description":"散步"}
        }}]})).send().await.unwrap().json().await.unwrap();
    assert_eq!(response["data"]["created_count"], 1);
    assert!(!owner.discover().await.unwrap().videos[0].available);
    owner.add_recent(recent.unwrap());
    let scan = owner.discover().await.unwrap();
    assert_eq!(scan.videos.len(), 1);
    assert_eq!(scan.videos[0].title, "散步");
    assert!(scan.videos[0].available);
    assert!(scan.videos[0].from_wechat);
    let sources = owner.video_sources(&["777".into(), "777".into()]).unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].key, Some(u64::MAX - 1));
    assert_eq!(
        sources[0].url,
        format!("http://127.0.0.1:{port}/api/status?video=1&part=test")
    );
    assert!(owner.download_videos(&["unknown".into()]).await.is_err());
    assert_eq!(owner.tasks(Query::default()).await.unwrap().total, 2);
    ws.close(None).await.unwrap();
    assert!(
        owner
            .clear_finished(ClearFinished::One(waiting_id))
            .await
            .is_err()
    );
    assert!(owner.clear_finished(ClearFinished::All(2)).await.is_err());
    // A full page plus the existing completed download must be cleared without skipping page two.
    let objects: Vec<_> = (0..PAGE_SIZE)
        .map(|i| {
            json!({
                "url":format!("http://127.0.0.1:{port}/api/status?sample={i}"),
                "filename":format!("sample-{i}.json"), "auto_start":true
            })
        })
        .collect();
    let batch: Value = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!(
            "http://127.0.0.1:{port}/api/v1/download_task/create_by_url"
        ))
        .json(&json!({"objects":objects}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        batch["data"]["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["success"] == true),
        "{batch}"
    );
    let count = PAGE_SIZE + 1;
    tokio::time::timeout(std::time::Duration::from_secs(25), async {
        while owner.tasks(completed).await.unwrap().total != count {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        owner
            .clear_finished(ClearFinished::All(count))
            .await
            .unwrap(),
        count
    );
    let remaining = owner.tasks(Query::default()).await.unwrap();
    assert_eq!(remaining.total, 1);
    assert_eq!(remaining.tasks[0].status, Status::Waiting);
    assert!(file.exists());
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
