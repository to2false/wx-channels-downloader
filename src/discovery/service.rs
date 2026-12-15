use super::{Catalog, MAX_BODY};
use reqwest::{Client, RequestBuilder, redirect::Policy};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct Service {
    http: Client,
    base: String,
}

type Result<T> = std::result::Result<T, &'static str>;
const UNREACHABLE: &str = "本机数据服务未响应，请确认服务已启动并检查端口";
const INVALID: &str = "本机服务返回的数据格式不兼容";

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
        let history = data(
            self.http
                .post(format!("{}/browse_history/list", self.base))
                .header("content-type", "application/json")
                .body(r#"{"platform_id":"wxchannels","page":1,"page_size":100}"#),
        );
        let (status, history) = tokio::join!(status, history);
        let connected = status?["available"].as_bool().ok_or(INVALID)?;
        let history = history?;
        let visits = match history.get("list") {
            Some(Value::Null) => &[][..],
            Some(Value::Array(list)) => list.as_slice(),
            _ => return Err(INVALID),
        };
        let mut batch = Catalog::default();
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
