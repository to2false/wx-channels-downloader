use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn merged_cache_filters_non_videos_and_keeps_playback_secrets_private() {
    let home = tempfile::tempdir().unwrap();
    let profiles = home.path().join("profiles");
    let cache = profiles.join("profile/Cache/Cache_Data");
    fs::create_dir_all(&cache).unwrap();
    let mut bytes = vec![0; 24];
    bytes[..8].copy_from_slice(&0xfcfb6d1ba7725c30u64.to_le_bytes());
    bytes[8] = 5;
    let key = b"1/0/https://channels.weixin.qq.com/feed";
    bytes[12] = key.len() as u8;
    bytes.extend(key);
    bytes.extend(br#"{"data":{"objects":[
        {"id":"1","objectDesc":{"mediaType":4,"media":[]}},
        {"id":"1","objectDesc":{"mediaType":4,"description":"Movie","media":[{"url":"https://finder.video.qq.com/v?x=1","urlToken":"&token=private","decodeKey":"123"}]}},
        {"id":"2","objectDesc":{"mediaType":2}},
        {"id":"3","liveInfo":{},"objectDesc":{"mediaType":4}},
        {"id":"4","objectDesc":{"mediaType":4,"media":[{"url":"file:///test"}]}},
        {"id":"5","objectDesc":{"mediaType":4,"media":[{"url":"https://example.org/","decodeKey":"bad"}]}}
    ]}}"#);
    bytes.extend([0; 48]);
    let path = cache.join("0000000000000001_0");
    fs::write(&path, &bytes).unwrap();
    let result = scan(&profiles).unwrap();
    assert_eq!(result.items.len(), 3);
    assert_eq!(result.items.iter().filter(|i| i.video.available).count(), 1);
    let sources = result.sources(&["1".into(), "1".into()]).unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(
        sources[0].url,
        "https://finder.video.qq.com/v?x=1&token=private"
    );
    assert_eq!(sources[0].key, Some(123));
    assert!(result.sources(&["4".into()]).is_err());
    assert!(result.sources(&["6".into()]).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
    let outside = home.path().join("other");
    fs::write(&outside, bytes).unwrap();
    symlink(&outside, cache.join("0000000000000002_0")).unwrap();
    fs::write(cache.join("0000000000000001_0"), b"partial").unwrap();
    assert!(scan(&profiles).unwrap().items.is_empty());
}

#[test]
fn blockfile_entry_uses_stream_one_and_stops_on_cyclic_index() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("p/Cache/Cache_Data");
    fs::create_dir_all(&dir).unwrap();
    fn put(buf: &mut [u8], pos: usize, value: u32) {
        buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut index = vec![0; 372];
    put(&mut index, 0, 0xc103cac3);
    put(&mut index, 4, 0x30000);
    put(&mut index, 28, 1);
    put(&mut index, 368, 0xa0010000);
    fs::write(dir.join("index"), index).unwrap();
    let mut data = vec![0; 8192 + 256];
    put(&mut data, 0, 0xc104cac3);
    put(&mut data, 4, 0x20000);
    put(&mut data, 8, 1);
    put(&mut data, 12, 256);
    let key = b"https://liteapp.weixin.qq.com/feed";
    let body=br#"{"data":{"data":{"object":{"id":9223372036854775809,"objectDesc":{"mediaType":4,"media":[{"url":"https://finder.video.qq.com/movie"}]}}}}}"#;
    put(&mut data, 8192 + 4, 0xa0010000);
    put(&mut data, 8192 + 32, key.len() as u32);
    put(&mut data, 8192 + 44, body.len() as u32);
    put(&mut data, 8192 + 60, 0x80000001);
    data[8192 + 96..8192 + 96 + key.len()].copy_from_slice(key);
    fs::write(dir.join("data_1"), data).unwrap();
    fs::write(dir.join("f_000001"), body).unwrap();
    let result = scan(root.path()).unwrap();
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].video.id, "9223372036854775809");
}
#[test]
fn probe_distinguishes_missing_denied_recovered_and_invalid_directory() {
    let temp = tempfile::tempdir().unwrap();
    let profiles = temp.path().join("profiles");
    assert_eq!(probe(&profiles), CacheAccess::Missing);
    fs::write(&profiles, []).unwrap();
    assert_eq!(probe(&profiles), CacheAccess::Failed);
    fs::remove_file(&profiles).unwrap();
    fs::create_dir(&profiles).unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = probe(&profiles);
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(denied, CacheAccess::Denied);
    assert_eq!(probe(&profiles), CacheAccess::Readable);
    assert_eq!(fs::read_dir(profiles).unwrap().count(), 0);
}

#[test]
fn direct_media_requires_an_mp4_header_and_does_not_expose_the_url() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("p/Cache/Cache_Data");
    fs::create_dir_all(&dir).unwrap();
    for (i, host, prefix) in [
        (1, "finder.video.qq.com", b"\0\0\0\x10ftyp"),
        (2, "finder.video.qq.com", b"notvideo"),
        (3, "example.org", b"\0\0\0\x10ftyp"),
    ] {
        let mut entry = vec![0; 24];
        entry[..8].copy_from_slice(&0xfcfb6d1ba7725c30u64.to_le_bytes());
        entry[8] = 5;
        let key = format!("1/0/https://{host}/movie/{i}?token=private");
        entry[12] = key.len() as u8;
        entry.extend(key.as_bytes());
        entry.extend(prefix);
        fs::write(dir.join(format!("{i:016x}_0")), entry).unwrap();
    }
    let catalog = scan(root.path()).unwrap();
    let videos = catalog.videos();
    assert_eq!(videos.len(), 1);
    assert!(videos[0].available);
    assert!(!format!("{videos:?}").contains("private"));
    assert!(
        catalog.sources(&[videos[0].id.clone()]).unwrap()[0]
            .url
            .contains("token=private")
    );
}
