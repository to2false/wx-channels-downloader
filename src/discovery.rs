mod chromium;
#[cfg(test)]
mod tests;

use channels_core::{CacheAccess, Video, VideoSource};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use url::Url;

const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_ITEMS: usize = 200;

pub fn wechat_profiles(home: &Path) -> PathBuf {
    home.join(
        "Library/Containers/com.tencent.xinWeChat/Data/Documents/app_data/radium/web/profiles",
    )
}

fn access_error(e: io::Error) -> CacheAccess {
    match e.kind() {
        io::ErrorKind::NotFound => CacheAccess::Missing,
        io::ErrorKind::PermissionDenied => CacheAccess::Denied,
        _ => CacheAccess::Failed,
    }
}

pub fn probe(path: &Path) -> CacheAccess {
    match fs::read_dir(path) {
        Ok(_) => CacheAccess::Readable,
        Err(e) => access_error(e),
    }
}

struct Item {
    video: Video,
    media: Option<(Url, Option<u64>)>,
}

fn media(value: &Value) -> Option<(Url, Option<u64>)> {
    let raw = value["url"].as_str()?;
    let token = value["urlToken"].as_str().unwrap_or_default();
    if raw.len() + token.len() > 16384 {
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
    let key = match &value["decodeKey"] {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        v => Some(v.as_u64().or_else(|| v.as_str()?.parse().ok())?),
    };
    Some((url, key.filter(|k| *k != 0)))
}

#[derive(Default)]
pub struct Catalog {
    items: Vec<Item>,
    direct: Vec<Url>,
}

impl Catalog {
    fn add_direct_media(&mut self) {
        use sha2::{Digest, Sha256};
        let mut known: HashSet<Url> = self
            .items
            .iter()
            .filter_map(|item| item.media.as_ref().map(|(url, _)| url.clone()))
            .collect();
        for url in self.direct.drain(..) {
            if self.items.len() >= MAX_ITEMS {
                break;
            }
            if !known.insert(url.clone()) {
                continue;
            }
            // Stable local identity without copying query parameters into task names.
            let digest = format!("{:x}", Sha256::digest(url.as_str().as_bytes()));
            self.items.push(Item {
                video: Video {
                    id: format!("media-{digest}"),
                    title: format!("缓存视频 {}", &digest[..8]),
                    author: String::new(),
                    available: true,
                    submitted: false,
                },
                media: Some((url, None)),
            });
        }
    }

    fn parse(&mut self, node: &Value) {
        if self.items.len() >= MAX_ITEMS {
            return;
        }
        if let Some(list) = node.as_array() {
            for entry in list {
                self.parse(entry)
            }
            return;
        }
        if !node.is_object() || node["errCode"].as_i64().is_some_and(|c| c != 0) {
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
        if desc["mediaType"] != 4 || !node["liveInfo"].is_null() {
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
        let short = |value: &Value| {
            value
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(240)
                .collect()
        };
        let item = Item {
            video: Video {
                id,
                title: short(&desc["description"]),
                author: short(&node["contact"]["nickname"]),
                available: media.is_some(),
                submitted: false,
            },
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

    fn ingest(&mut self, body: &[u8]) {
        let json = if body.starts_with(&[0x1f, 0x8b]) {
            decoded(flate2::read::GzDecoder::new(body))
        } else if matches!(
            body.iter().find(|b| !b.is_ascii_whitespace()),
            Some(b'{' | b'[')
        ) {
            parse_body(body)
        } else {
            decoded(brotli_decompressor::Decompressor::new(body, 4096))
        };
        if let Some(node) = json {
            self.parse(&node)
        }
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

// The response body in a Simple Cache entry is followed by Chromium metadata.
fn parse_body(bytes: &[u8]) -> Option<Value> {
    serde_json::Deserializer::from_slice(bytes)
        .into_iter()
        .next()?
        .ok()
}

fn decoded(input: impl Read) -> Option<Value> {
    let mut bytes = Vec::new();
    input
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_BODY {
        return None;
    }
    parse_body(&bytes)
}

pub fn scan(profiles: &Path) -> Result<Catalog, CacheAccess> {
    chromium::scan(profiles).map_err(access_error)
}
