use super::{Catalog, MAX_BODY, MAX_ITEMS};
use reqwest::{Client, RequestBuilder, redirect::Policy};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

#[derive(Clone)]
pub struct Service {
    http: Client,
    base: String,
}

type Result<T> = std::result::Result<T, &'static str>;
const UNREACHABLE: &str = "本机数据服务未响应，请确认服务已启动并检查端口";
const INVALID: &str = "本机服务返回的数据格式不兼容";
const HISTORY_PAGE_SIZE: usize = 100;

fn profile_query(link: &str) -> Result<(&'static str, String)> {
    if link.is_empty() || link.len() > 16384 {
        return Err("请输入有效的视频号分享链接");
    }
    let parsed = Url::parse(link).map_err(|_| "请输入有效的视频号分享链接")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("请输入有效的视频号分享链接");
    }
    if let Some(eid) = parsed
        .query_pairs()
        .find(|(key, _)| key == "eid")
        .map(|(_, value)| value.into_owned())
        .filter(|eid| !eid.is_empty() && eid.len() <= 16384)
    {
        return Ok(("eid", eid));
    }
    if parsed
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("weixin.qq.com"))
        && parsed.path().starts_with("/sph/")
    {
        let eid = parsed
            .path()
            .trim_start_matches("/sph/")
            .trim_end_matches('/');
        if eid.is_empty() || eid.len() > 1024 || eid.contains('/') {
            return Err("无法从分享链接中识别视频编号");
        }
        return Ok(("eid", eid.to_owned()));
    }
    Ok(("url", link.to_owned()))
}

async fn data(request: RequestBuilder) -> Result<Value> {
    let mut response = request.send().await.map_err(|_| UNREACHABLE)?;
    if !response.status().is_success() {
        return Err("本机服务请求失败，请检查服务状态");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNREACHABLE)? {
        if bytes.len() + chunk.len() > MAX_BODY {
            return Err("本机服务响应过大");
        }
        bytes.extend_from_slice(&chunk);
    }
    let mut body: Value = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if body["code"] != 0 || body["data"].is_null() {
        return Err(INVALID);
    }
    Ok(body["data"].take())
}

fn append_history(batch: &mut Catalog, history: &Value) -> Result<bool> {
    let visits = match history.get("list") {
        Some(Value::Null) => &[][..],
        Some(Value::Array(list)) => list.as_slice(),
        _ => return Err(INVALID),
    };
    for visit in visits {
        if visit["platform_id"] != "wxchannels" || visit["type"] != "video" {
            continue;
        }
        let extra = match &visit["extra_data"] {
            Value::String(raw) => serde_json::from_str(raw).unwrap_or_default(),
            Value::Object(_) => visit["extra_data"].clone(),
            _ => Value::Null,
        };
        let author = visit["accounts"]
            .as_array()
            .and_then(|accounts| accounts.first())
            .and_then(|account| account["nickname"].as_str())
            .unwrap_or_default();
        batch.parse(&json!({
            "id":visit["external_id"],"objectNonceId":extra["nonce_id"],"contact":{"nickname":author},
            "objectDesc":{"description":visit["title"],"mediaType":4,
                "media":[{"url":visit["url"],"decodeKey":extra["decode_key"]}]}
        }));
    }
    Ok(visits.len() >= HISTORY_PAGE_SIZE)
}

impl Service {
    pub fn new(port: u16) -> Result<Self> {
        let http = channels_http::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|_| "无法初始化本机服务连接")?;
        Ok(Self {
            http,
            base: format!("http://127.0.0.1:{port}/api"),
        })
    }

    pub async fn history(&self) -> Result<(Catalog, bool)> {
        let status = data(self.http.get(format!("{}/channels/status", self.base)));
        let first_page = data(
            self.http
                .post(format!("{}/browse_history/list", self.base))
                .header("content-type", "application/json")
                .body(
                    json!({"platform_id":"wxchannels","page":1,"page_size":HISTORY_PAGE_SIZE})
                        .to_string(),
                ),
        );
        let (status, first_page) = tokio::join!(status, first_page);
        let connected = status?["available"].as_bool().ok_or(INVALID)?;
        let mut batch = Catalog::default();
        let mut more = append_history(&mut batch, &first_page?)?;
        for page in 2..=3 {
            if !more || batch.items.len() >= MAX_ITEMS {
                break;
            }
            let history = data(
                self.http
                    .post(format!("{}/browse_history/list", self.base))
                    .header("content-type", "application/json")
                    .body(
                        json!({"platform_id":"wxchannels","page":page,"page_size":HISTORY_PAGE_SIZE})
                            .to_string(),
                    ),
            )
            .await?;
            more = append_history(&mut batch, &history)?;
        }
        Ok((batch, connected))
    }

    pub async fn detail(&self, id: &str, nonce: &str) -> Result<Catalog> {
        let response = data(
            self.http
                .get(format!("{}/channels/feed/profile", self.base))
                .query(&[("oid", id), ("nid", nonce)])
                .timeout(Duration::from_secs(12)),
        )
        .await?;
        let mut batch = Catalog::default();
        batch.parse(&response);
        batch
            .items
            .retain(|v| v.video.id == id && v.video.available);
        if batch.items.is_empty() {
            return Err("视频详情中没有匹配的播放信息，请重新播放后刷新");
        }
        Ok(batch)
    }

    pub async fn detail_link(&self, link: &str) -> Result<Catalog> {
        let mut request = self
            .http
            .get(format!("{}/channels/feed/profile", self.base));
        let (key, value) = profile_query(link.trim())?;
        request = request.query(&[(key, value)]);
        let response = data(request.timeout(Duration::from_secs(15))).await?;
        let mut batch = Catalog::default();
        batch.parse(&response);
        batch.items.retain(|v| v.video.available);
        if batch.items.is_empty() {
            return Err("视频详情中没有可下载的视频，请确认链接有效且页面已连接");
        }
        Ok(batch)
    }

    pub async fn recent(&self) -> Result<Catalog> {
        let response = data(
            self.http
                .get(format!("{}/channels/play/history", self.base))
                .timeout(Duration::from_secs(12)),
        )
        .await?;
        if response["errCode"].as_i64().is_some_and(|n| n != 0)
            || !response["data"]["objects"].is_array()
        {
            return Err("未获得最近播放，请检查视频号页面是否已连接");
        }
        let mut batch = Catalog::default();
        batch.parse(&response);
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::profile_query;

    #[tokio::test]
    async fn share_link_requires_playable_media() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let service = super::Service::new(listener.local_addr().unwrap().port()).unwrap();
        let origin = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /api/channels/feed/profile?eid=sample "));
            while line != "\r\n" {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            }
            let body = r#"{"code":0,"data":{"id":"1","objectDesc":{"mediaType":4,"media":[]}}}"#;
            reader
                .get_mut()
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let result = service
            .detail_link("https://weixin.qq.com/sph/sample")
            .await;
        origin.await.unwrap();
        assert!(matches!(
            result,
            Err("视频详情中没有可下载的视频，请确认链接有效且页面已连接")
        ));
    }

    #[test]
    fn profile_query_extracts_eid_from_share_link_variants() {
        assert_eq!(
            profile_query("https://channels.weixin.qq.com/web/pages/feed?eid=short%2Fvalue")
                .unwrap(),
            ("eid", "short/value".to_owned())
        );
        assert_eq!(
            profile_query("https://weixin.qq.com/sph/AI7ZDceho").unwrap(),
            ("eid", "AI7ZDceho".to_owned())
        );
    }

    #[test]
    fn profile_query_preserves_full_url_for_other_supported_links() {
        assert_eq!(
            profile_query("https://example.org/video?id=1").unwrap(),
            ("url", "https://example.org/video?id=1".to_owned())
        );
        assert!(profile_query("file:///tmp/video").is_err());
    }
}
