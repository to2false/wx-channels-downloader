use super::*;
use serde_json::json;

#[test]
fn repeated_media_requests_remain_one_selectable_video_without_exposing_the_url() {
    let mut catalog = Catalog::default();
    let raw = "http://finder.video.qq.com/sample.mp4?part=private";
    for _ in 0..2 {
        catalog.add_mp4(raw, Some(2097152));
    }
    let videos = catalog.videos();
    assert_eq!(videos.len(), 1);
    assert!(videos[0].available && !videos[0].submitted);
    assert!(!format!("{videos:?}").contains("private"));
    let source = catalog.sources(&[videos[0].id.clone()]).unwrap();
    assert_eq!(source[0].url, raw);
    assert!(source[0].key.is_none());
}

#[test]
fn page_records_filter_non_videos_and_keep_playback_secrets_private() {
    let mut result = Catalog::default();
    result.parse(&json!({"data":{"objects":[
        {"id":"1","objectDesc":{"mediaType":4,"media":[]}},
        {"id":"1","objectDesc":{"mediaType":4,"description":"Movie","media":[{"url":"https://finder.video.qq.com/v?x=1","urlToken":"&token=private","decodeKey":"123"}]}},
        {"id":"2","objectDesc":{"mediaType":2}},
        {"id":"3","liveInfo":{},"objectDesc":{"mediaType":4}},
        {"id":"4","objectDesc":{"mediaType":4,"media":[{"url":"file:///test"}]}},
        {"id":"5","objectDesc":{"mediaType":4,"media":[{"url":"https://example.org/","decodeKey":"bad"}]}},
        {"platform":"other","content":{"id":"6","objectDesc":{"mediaType":4}}}
    ]}}));
    let videos = result.videos();
    assert_eq!(videos.len(), 3);
    assert_eq!(videos.iter().filter(|i| i.available).count(), 1);
    assert!(!format!("{videos:?}").contains("private"));
    let sources = result.sources(&["1".into(), "1".into()]).unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(
        sources[0].url,
        "https://finder.video.qq.com/v?x=1&token=private"
    );
    assert_eq!(sources[0].key, Some(123));
    assert!(result.sources(&["4".into()]).is_err());
    assert!(result.sources(&["6".into()]).is_err());
}

#[test]
fn media_fields_accept_string_types_and_snake_case_names() {
    let mut catalog = Catalog::default();
    catalog.parse(&json!({
        "id": "alternate-fields",
        "contact": {"nickname": "作者"},
        "objectDesc": {
            "mediaType": "4",
            "description": "兼容字段",
            "media": [{
                "download_url": "https://example.org/video.mp4",
                "url_token": "",
                "decode_key": "123"
            }]
        }
    }));
    let videos = catalog.videos();
    assert_eq!(videos.len(), 1);
    assert!(videos[0].available);
    let source = catalog.sources(&["alternate-fields".into()]).unwrap();
    assert_eq!(source[0].url, "https://example.org/video.mp4");
    assert_eq!(source[0].key, Some(123));
}

#[test]
fn fresh_playback_data_replaces_expired_urls_without_losing_a_complete_record() {
    let mut old = Catalog::default();
    old.parse(&json!({"id":"9223372036854775809","objectDesc":{"mediaType":4,"media":[{"url":"https://example.org/old"}]}}));
    old.parse_bytes(json!({"data":{"data":{"object":{"id":9223372036854775809u64,"contact":{"nickname":"作者"},"objectDesc":{"mediaType":4,"media":[{"url":"https://example.org/new","decodeKey":"18446744073709551614"}]}}}}}).to_string().as_bytes());
    let mut partial = Catalog::default();
    partial.parse(&json!({"id":"9223372036854775809","objectDesc":{"mediaType":4}}));
    old.merge(partial);
    let videos = old.videos();
    assert_eq!(videos.len(), 1);
    assert_eq!(videos[0].author, "作者");
    let sources = old.sources(&[videos[0].id.clone()]).unwrap();
    assert_eq!(sources[0].key, Some(u64::MAX - 1));
    assert_eq!(sources[0].url, "https://example.org/new");
}

#[test]
fn proxy_keeps_new_videos_after_reaching_capacity() {
    let mut catalog = Catalog::default();
    let records: Vec<_> = (0..MAX_ITEMS)
        .map(|id| json!({"id":id, "objectDesc":{"mediaType":4}}))
        .collect();
    catalog.parse_bytes(json!(records).to_string().as_bytes());
    catalog.parse_bytes(br#"{"id":"latest","objectDesc":{"mediaType":4}}"#);
    assert_eq!(catalog.items.len(), MAX_ITEMS);
    assert_eq!(catalog.items[0].video.id, "latest");
}

#[tokio::test]
async fn reject_untrusted_or_invalid_reports_and_release_listener() {
    use tokio::time::{Duration, timeout};
    let mut server = Receiver::bind(0).await.unwrap();
    let client = channels_http::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{}/api/browse_history/create", server.port);
    let send = || client.post(&url).header("content-type", "application/json");
    assert_eq!(
        send()
            .header("origin", "https://example.org")
            .body("{}")
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(send().body("not-json").send().await.unwrap().status(), 400);
    assert_eq!(
        send()
            .body(r#"{"objects":[]}"#)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        send()
            .body(vec![0; MAX_BODY + 1])
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    let data = json!({"objects":[{"platform":"wxchannels","content":{"id":"8","objectDesc":{"mediaType":4,"description":"Test","media":[{"url":"https://example.org/movie"}]}}}]});
    let response = send().body(data.to_string()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let batch = timeout(Duration::from_secs(2), server.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.videos()[0].title, "Test");
    let serialized = json!({"id":"serialized","contact":{"nickname":"作者"},
        "objectDesc":{"mediaType":4,"description":"序列化内容","media":[{"url":"https://example.org/video.mp4"}]}}).to_string();
    let report = json!({"objects":[
        {"platform":"wxchannels","content":serialized},
        {"platform":"wxchannels","content":"invalid"},
        {"platform":"other","content":serialized}
    ]});
    let response = send().body(report.to_string()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let result: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(result["data"]["created_count"], 1);
    assert_eq!(result["data"]["skipped_count"], 2);
    let batch = timeout(Duration::from_secs(2), server.recv())
        .await
        .unwrap()
        .unwrap();
    let videos = batch.videos();
    assert_eq!(videos.len(), 1);
    assert_eq!(videos[0].title, "序列化内容");
    assert_eq!(videos[0].author, "作者");
    assert!(videos[0].available);
    server.stop().await;
    assert!(send().body("{}").send().await.is_err());
}

#[test]
fn only_missing_video_with_nonce_can_request_details() {
    let mut catalog = Catalog::default();
    catalog.parse(&json!({"objects":[
        {"id":"11","objectNonceId":"12","objectDesc":{"mediaType":4}},
        {"id":"22","objectDesc":{"mediaType":4}},
        {"id":"33","objectNonceId":"34","objectDesc":{"mediaType":4,"media":[{"url":"https://example.org/a"}]}}
    ]}));
    assert_eq!(catalog.detail_nonce("11").as_deref(), Some("12"));
    assert!(catalog.detail_nonce("22").is_none());
    assert!(catalog.detail_nonce("33").is_none());
    assert!(catalog.detail_nonce("44").is_none());
}
