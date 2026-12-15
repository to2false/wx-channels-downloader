mod receiver;
mod service;
pub use receiver::Receiver;
pub use service::Service;
const MAX_BODY: usize = 4 * 1024 * 1024;

#[cfg(test)]
mod tests;

use channels_core::{Video, VideoSource};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use url::Url;

const MAX_ITEMS: usize = 200;

#[derive(Clone)]
struct Item {
    video: Video,
    nonce: Option<String>,
    media: Option<(Url, Option<u64>)>,
}

fn media(value: &Value) -> Option<(Url, Option<u64>)> {
    let raw = value["url"]
        .as_str()
        .or_else(|| value["downloadUrl"].as_str())
        .or_else(|| value["download_url"].as_str())?;
    let token = value["urlToken"]
        .as_str()
        .or_else(|| value["url_token"].as_str())
        .unwrap_or_default();
    if raw.len().checked_add(token.len())? > 16384 {
        return None;
    }
    let url = Url::parse(&format!("{raw}{token}")).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let key = match value
        .get("decodeKey")
        .filter(|value| !value.is_null())
        .or_else(|| value.get("decode_key"))
        .or_else(|| value.get("key"))
        .unwrap_or(&Value::Null)
    {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        v => Some(v.as_u64().or_else(|| v.as_str()?.parse().ok())?),
    };
    Some((url, key.filter(|k| *k != 0)))
}

fn media_type(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn short(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(240)
        .collect()
}

#[derive(Clone, Default)]
pub struct Catalog {
    items: Vec<Item>,
}

impl Catalog {
    pub fn add_mp4(&mut self, raw: &str, size: Option<u64>) {
        let Ok(url) = Url::parse(raw) else { return };
        let digest = format!("{:x}", Sha256::digest(url.as_str()));
        let id = format!("mp4-{digest}");
        if self.items.iter().any(|v| v.video.id == id) {
            return;
        }
        let mut title = format!("视频号视频 {}", &digest[..8]);
        if let Some(bytes) = size {
            title.push_str(&format!(" · {:.1} MB", bytes as f64 / 1_000_000.0));
        }
        self.items.insert(
            0,
            Item {
                video: Video {
                    id,
                    title,
                    author: String::new(),
                    available: true,
                    submitted: false,
                    can_resolve: false,
                },
                media: Some((url, None)),
                nonce: None,
            },
        );
        self.items.truncate(MAX_ITEMS);
    }

    fn parse(&mut self, node: &Value) {
        if self.items.len() >= MAX_ITEMS {
            return;
        }
        // Some versions of the local service put an object in `content` as a
        // JSON string. Parse it at the boundary so the rest of the catalog
        // only handles structured values.
        if let Some(raw) = node.as_str() {
            if raw.len() <= MAX_BODY
                && let Ok(value) = serde_json::from_str(raw)
            {
                self.parse(&value);
            }
            return;
        }
        if let Some(list) = node.as_array() {
            for entry in list {
                self.parse(entry)
            }
            return;
        }
        if !node.is_object()
            || node["platform"]
                .as_str()
                .is_some_and(|name| name != "wxchannels")
            || node["errCode"].as_i64().is_some_and(|c| c != 0)
            || node["code"].as_i64().is_some_and(|c| c != 0)
        {
            return;
        }
        let desc = &node["objectDesc"];
        if desc.is_null() {
            for name in [
                "data",
                "object",
                "objects",
                "objectList",
                "feedList",
                "feeds",
                "list",
                "content",
            ] {
                if let Some(child) = node.get(name) {
                    self.parse(child)
                }
            }
            return;
        }
        if media_type(&desc["mediaType"]) != Some(4) || !node["liveInfo"].is_null() {
            return;
        }
        let id = match &node["id"] {
            Value::String(s) if !s.trim().is_empty() && s.len() <= 128 => s.clone(),
            Value::Number(n) if n.is_u64() => n.to_string(),
            _ => return,
        };
        let media = desc["media"]
            .as_array()
            .and_then(|list| list.iter().find_map(media));
        let nonce = node["objectNonceId"]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 128)
            .map(str::to_owned);
        let item = Item {
            video: Video {
                id,
                title: short(&desc["description"]),
                author: short(&node["contact"]["nickname"]),
                available: media.is_some(),
                submitted: false,
                can_resolve: media.is_none() && nonce.is_some(),
            },
            nonce,
            media,
        };
        if let Some(previous) = self
            .items
            .iter_mut()
            .find(|entry| entry.video.id == item.video.id)
        {
            if previous.media.is_none() && item.media.is_some() {
                *previous = item
            }
        } else {
            self.items.push(item)
        }
    }

    pub fn parse_bytes(&mut self, body: &[u8]) {
        if body.len() <= MAX_BODY
            && let Ok(value) = serde_json::from_slice::<Value>(body)
        {
            let mut batch = Self::default();
            batch.parse(&value);
            if !batch.items.is_empty() {
                self.merge(batch);
            }
        }
    }

    // A fresh URL replaces an expired one. A partial visit must not hide a playable record.
    pub fn merge(&mut self, mut batch: Catalog) {
        for old in self.items.drain(..) {
            if let Some(current) = batch.items.iter_mut().find(|v| v.video.id == old.video.id) {
                if current.media.is_none() && old.media.is_some() {
                    *current = old;
                }
            } else if batch.items.len() < MAX_ITEMS {
                batch.items.push(old);
            }
        }
        *self = batch;
    }

    pub fn detail_nonce(&self, id: &str) -> Option<String> {
        self.items
            .iter()
            .find(|v| v.video.id == id && v.video.can_resolve)?
            .nonce
            .clone()
    }

    pub fn videos(&self) -> Vec<Video> {
        self.items.iter().map(|item| item.video.clone()).collect()
    }

    pub fn sources(&self, ids: &[String]) -> Result<Vec<VideoSource>, String> {
        let mut seen = HashSet::new();
        ids.iter()
            .filter(|id| seen.insert(*id))
            .map(|id| {
                let Some(Item {
                    video,
                    media: Some((url, key)),
                    ..
                }) = self.items.iter().find(|item| &item.video.id == id)
                else {
                    return Err("所选视频缺少有效的播放信息，请重新播放并刷新".into());
                };
                Ok(VideoSource {
                    id: id.clone(),
                    title: video.title.clone(),
                    url: url.to_string(),
                    key: *key,
                })
            })
            .collect()
    }
}
