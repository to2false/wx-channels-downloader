use super::{Error, GoEngine, wire};
use channels_core::{Discovery, Video, VideoSource};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

#[derive(Deserialize)]
struct Connection {
    available: bool,
}

#[derive(Deserialize)]
struct History {
    list: Option<Vec<Visit>>,
}

#[derive(Deserialize)]
struct Visit {
    platform_id: String,
    external_id: String,
    #[serde(rename = "type")]
    kind: String,
    title: String,
    url: String,
    source_url: String,
    extra_data: String,
    accounts: Option<Vec<Account>>,
}
#[derive(Deserialize, Default)]
struct Account {
    external_id: String,
    nickname: String,
}

struct Item {
    video: Video,
    // Keep playback URLs and engine metadata out of UI snapshots and logs.
    content: Value,
}

fn valid_media(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

impl Visit {
    fn into_item(self) -> Option<Item> {
        if self.platform_id != "wxchannels" || self.kind != "video" || self.external_id.is_empty() {
            return None;
        }
        let account = self
            .accounts
            .unwrap_or_default()
            .into_iter()
            .next()
            .unwrap_or_default();
        let extra: Value = serde_json::from_str(&self.extra_data).unwrap_or_default();
        let content = json!({
            "id":self.external_id, "source_url":self.source_url,
            "objectNonceId":extra["nonce_id"].as_str().unwrap_or_default(),
            "contact":{"nickname":account.nickname,"username":account.external_id},
            "objectDesc":{"mediaType":4,"description":self.title,
                "media":[{"url":self.url,"decodeKey":extra["decode_key"]}]}
        });
        Some(Item {
            video: Video {
                id: self.external_id,
                title: self.title,
                author: account.nickname,
                from_wechat: false,
                submitted: false,
                available: valid_media(&self.url),
            },
            content,
        })
    }
}

pub struct Recent(Vec<Item>);
impl Recent {
    fn parse(response: Value) -> Result<Self, Error> {
        if response["errCode"].as_i64().unwrap_or_default() != 0 {
            return Err(Error::Rejected(
                "微信未返回播放记录，请重新打开视频号再试".into(),
            ));
        }
        let objects = response["data"]["objects"]
            .as_array()
            .ok_or(Error::Invalid)?;
        let mut items = Vec::new();
        for obj in objects {
            let desc = &obj["objectDesc"];
            if desc["mediaType"] != 4 || !obj["liveInfo"].is_null() {
                continue;
            }
            let id = match &obj["id"] {
                Value::String(s) if !s.is_empty() => s.clone(),
                Value::Number(n) if n.is_u64() => n.to_string(),
                _ => continue,
            };
            items.push(Item {
                video: Video {
                    id,
                    title: desc["description"].as_str().unwrap_or_default().to_owned(),
                    author: obj["contact"]["nickname"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    available: desc["media"][0]["url"].as_str().is_some_and(valid_media),
                    from_wechat: true,
                    submitted: false,
                },
                content: obj.clone(),
            });
        }
        Ok(Self(items))
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    items: Vec<Item>,
    recent: Vec<Item>,
    pub(super) submitted: HashMap<String, u64>,
}

#[derive(Deserialize)]
struct Created {
    tasks: Vec<CreateResult>,
}
#[derive(Deserialize)]
struct CreateResult {
    code: i32,
    data: Value,
}

impl GoEngine {
    pub fn clear_discovery(&mut self) {
        self.catalog = Catalog::default()
    }

    pub async fn discover(&mut self) -> Result<Discovery, Error> {
        let history = wire::request::<History>(
            self.client
                .post(format!("{}/browse_history/list", self.base))
                .json(&json!({"platform_id":"wxchannels","page":1,"page_size":100})),
        );
        let connection =
            wire::request::<Connection>(self.client.get(format!("{}/channels/status", self.base)));
        let (history, connection) = tokio::join!(history, connection);
        self.catalog.items = history?
            .list
            .unwrap_or_default()
            .into_iter()
            .filter_map(Visit::into_item)
            .collect();
        let mut seen = HashSet::new();
        let mut videos = Vec::new();
        // Prefer playable records when the same ID occurs in both sources.
        let entries = self.catalog.items.iter().chain(&self.catalog.recent);
        for item in entries
            .clone()
            .filter(|i| i.video.available)
            .chain(entries.filter(|i| !i.video.available))
        {
            if !seen.insert(item.video.id.clone()) {
                continue;
            }
            let mut video = item.video.clone();
            video.submitted = self.catalog.submitted.contains_key(&video.id);
            videos.push(video);
        }
        self.catalog.submitted.retain(|id, _| seen.contains(id));
        let mut warning = None;
        if videos.is_empty()
            && self.child.is_some()
            && self.mode == Some(super::StartMode::Configured)
            && self.log.no_details
        {
            warning =
                Some("引擎未获取到视频详情，请切换到另一条普通视频或读取微信最近播放。".into());
        }
        if connection.is_err() {
            warning = Some("无法检测微信页面连接，请刷新重试。".into())
        }
        Ok(Discovery {
            connected: connection.is_ok_and(|c| c.available),
            videos,
            warning,
        })
    }

    // The engine may wait up to ten seconds for the page. Keep quit and stop responsive.
    pub fn recent_request(&self) -> impl Future<Output = Result<Recent, Error>> + Send + 'static {
        let request = self
            .client
            .get(format!("{}/channels/play/history", self.base))
            .timeout(Duration::from_secs(12));
        async move { Recent::parse(wire::request(request).await?) }
    }

    pub fn add_recent(&mut self, recent: Recent) -> bool {
        self.catalog.recent = recent.0;
        !self.catalog.recent.is_empty()
    }

    fn playable(&self, id: &str) -> Result<&Item, Error> {
        self.catalog
            .items
            .iter()
            .chain(&self.catalog.recent)
            .find(|i| i.video.id == id && i.video.available)
            .ok_or_else(|| Error::Rejected("所选视频已失效，请刷新后重试".into()))
    }

    pub fn video_sources(&self, ids: &[String]) -> Result<Vec<VideoSource>, Error> {
        let mut seen = HashSet::new();
        ids.iter()
            .filter(|id| seen.insert(*id))
            .map(|id| {
                let item = self.playable(id)?;
                let media = &item.content["objectDesc"]["media"][0];
                let url = format!(
                    "{}{}",
                    media["url"].as_str().unwrap_or_default(),
                    media["urlToken"].as_str().unwrap_or_default()
                );
                let key = match &media["decodeKey"] {
                    Value::Null => None,
                    Value::String(s) if s.is_empty() => None,
                    v => Some(v.as_u64().or_else(|| v.as_str()?.parse().ok()).ok_or_else(
                        || Error::Rejected("视频解码信息无效，请尝试 Go 兼容模式".into()),
                    )?),
                };
                Ok(VideoSource {
                    id: id.clone(),
                    title: item.video.title.clone(),
                    url,
                    key,
                })
            })
            .collect()
    }

    pub async fn download_videos(&mut self, ids: &[String]) -> Result<String, Error> {
        let mut selected = Vec::new();
        let mut objects = Vec::new();
        for id in ids {
            if selected.contains(&id) || self.catalog.submitted.contains_key(id) {
                continue;
            }
            let item = self.playable(id)?;
            selected.push(id);
            objects.push(
                json!({"platform":"wxchannels","content":item.content,"auto_start":true,
                "config":{"platform":"wxchannels","existing_action":"skip"}}),
            );
        }
        if objects.is_empty() {
            return Err(Error::Rejected("请选择尚未提交的视频".into()));
        }
        let result: Created = wire::request(
            self.client
                .post(format!("{}/v1/download_task/create", self.base))
                .json(&json!({"objects":objects})),
        )
        .await?;
        if result.tasks.len() != selected.len() {
            return Err(Error::Invalid);
        }
        let (mut added, mut skipped, mut failed) = (0, 0, 0);
        for (id, task) in selected.into_iter().zip(result.tasks) {
            let Some(task_id) = task.data["id"].as_u64().filter(|_| task.code == 0) else {
                failed += 1;
                continue;
            };
            if task.data["skipped"] == true {
                skipped += 1
            } else {
                added += 1
            }
            self.catalog.submitted.insert(id.clone(), task_id);
        }
        let mut result = format!("新增 {added} 项，跳过已有任务 {skipped} 项");
        if failed > 0 {
            result.push_str(&format!("，{failed} 项创建失败，请在微信重新播放后重试"))
        }
        Ok(result)
    }
}
