use super::{Catalog, MAX_BODY, MAX_ITEMS};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::FileExt,
    path::Path,
};
use url::Url;

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn related(key: &[u8]) -> bool {
    let Ok(key) = std::str::from_utf8(key) else {
        return false;
    };
    let Some(start) = key.find("https://") else {
        return false;
    };
    Url::parse(&key[start..]).is_ok_and(|url| {
        matches!(
            url.host_str(),
            Some("channels.weixin.qq.com" | "liteapp.weixin.qq.com")
        )
    })
}

fn regular(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    File::open(path)
}

fn simple(path: &Path, catalog: &mut Catalog) -> io::Result<()> {
    let mut input = regular(path)?;
    let mut header = [0; 24];
    input.read_exact(&mut header)?;
    let len = u32_at(&header, 12) as usize;
    if header[..8] != 0xfcfb6d1ba7725c30u64.to_le_bytes()
        || u32_at(&header, 8) != 5
        || !(1..=16384).contains(&len)
    {
        return Ok(());
    }
    let mut key = vec![0; len];
    input.read_exact(&mut key)?;
    if related(&key) {
        let mut body = Vec::new();
        input.take(MAX_BODY as u64 + 1).read_to_end(&mut body)?;
        if body.len() <= MAX_BODY {
            catalog.ingest(&body)
        }
    }
    Ok(())
}

struct Blocks<'a> {
    root: &'a Path,
    files: HashMap<u8, File>,
}
impl Blocks<'_> {
    fn read(&mut self, addr: u32, len: usize) -> io::Result<Vec<u8>> {
        let kind = (addr >> 28) & 7;
        let invalid = io::ErrorKind::InvalidData;
        if addr >> 31 != 1 || len > MAX_BODY {
            return Err(invalid.into());
        }
        let mut bytes = vec![0; len];
        if kind == 0 {
            let name = format!("f_{:06x}", addr & 0x0fff_ffff);
            regular(&self.root.join(name))?.read_exact(&mut bytes)?;
            return Ok(bytes);
        }
        let size = match kind {
            2 => 256,
            3 => 1024,
            4 => 4096,
            _ => return Err(invalid.into()),
        };
        if len > size * (1 + ((addr >> 24) & 3) as usize) || addr & 0x0c00_0000 != 0 {
            return Err(invalid.into());
        }
        let id = (addr >> 16) as u8;
        if let std::collections::hash_map::Entry::Vacant(slot) = self.files.entry(id) {
            let file = regular(&self.root.join(format!("data_{id}")))?;
            let mut header = [0; 16];
            file.read_exact_at(&mut header, 0)?;
            if u32_at(&header, 0) != 0xc104cac3
                || u32_at(&header, 4) != 0x20000
                || u32_at(&header, 8) & 0xffff != id as u32
                || u32_at(&header, 12) != size as u32
            {
                return Err(invalid.into());
            }
            slot.insert(file);
        }
        self.files[&id].read_exact_at(&mut bytes, 8192 + (addr & 0xffff) as u64 * size as u64)?;
        Ok(bytes)
    }

    fn item(&mut self, entry: &[u8], catalog: &mut Catalog) -> io::Result<()> {
        let len = u32_at(entry, 32) as usize;
        let body_len = u32_at(entry, 44) as usize;
        if u32_at(entry, 20) != 0
            || !(1..=16384).contains(&len)
            || !(1..=MAX_BODY).contains(&body_len)
        {
            return Ok(());
        }
        let long = u32_at(entry, 36);
        let key = if long == 0 {
            let Some(key) = entry.get(96..96 + len) else {
                return Ok(());
            };
            key.to_vec()
        } else {
            self.read(long, len)?
        };
        if related(&key) {
            catalog.ingest(&self.read(u32_at(entry, 60), body_len)?)
        }
        Ok(())
    }

    fn scan(&mut self, catalog: &mut Catalog) -> io::Result<()> {
        let mut index = regular(&self.root.join("index"))?;
        let mut header = [0; 368];
        index.read_exact(&mut header)?;
        if u32_at(&header, 0) != 0xc103cac3
            || !matches!(u32_at(&header, 4), 0x20000 | 0x20001 | 0x30000)
        {
            return Ok(());
        }
        let count = match u32_at(&header, 28) {
            0 => 65536,
            n if n <= 1 << 20 => n,
            _ => return Ok(()),
        };
        let mut slots = vec![0; count as usize * 4];
        index.read_exact(&mut slots)?;
        let mut seen = HashSet::new();
        for slot in slots.as_chunks::<4>().0 {
            let mut addr = u32_at(slot, 0);
            while addr >> 28 == 10 && seen.insert(addr) {
                if seen.len() > 65536 || catalog.items.len() >= MAX_ITEMS {
                    return Ok(());
                }
                let Ok(entry) = self.read(addr, 256 * (1 + ((addr >> 24) & 3) as usize)) else {
                    break;
                };
                addr = u32_at(&entry, 4);
                tolerate_stale(self.item(&entry, catalog))?;
            }
        }
        Ok(())
    }
}

fn tolerate_stale(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(())
        }
        other => other,
    }
}

fn directory(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(meta.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn scan(profiles: &Path) -> io::Result<Catalog> {
    let mut catalog = Catalog::default();
    if profiles.symlink_metadata()?.is_symlink() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut files = Vec::new();
    for profile in fs::read_dir(profiles)? {
        let profile = profile?;
        let cache = profile.path().join("Cache");
        let root = cache.join("Cache_Data");
        if !profile.file_type()?.is_dir() || !directory(&cache)? || !directory(&root)? {
            continue;
        }
        let mut blocks = Blocks {
            root: &root,
            files: HashMap::new(),
        };
        tolerate_stale(blocks.scan(&mut catalog))?;
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(hex) = name.to_str().and_then(|s| s.strip_suffix("_0")) else {
                continue;
            };
            if hex.len() == 16
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                && entry.file_type()?.is_file()
            {
                files.push((
                    entry.metadata().and_then(|m| m.modified()).ok(),
                    entry.path(),
                ));
            }
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    for (_, file) in files.into_iter().take(4096) {
        if catalog.items.len() >= MAX_ITEMS {
            break;
        }
        tolerate_stale(simple(&file, &mut catalog))?;
    }
    Ok(catalog)
}
