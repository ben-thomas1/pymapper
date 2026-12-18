//! A site snapshot avoids re-opening METADATA and RECORD for every installed
//! package on a warm invocation. Re-list the site and stat each input on every
//! load. Unusual installs, editables and diagnostics always use the live path.
//! No raw metadata, direct URLs, package contents or executable code are cached.

use std::hash::Hasher;
use std::os::unix::fs::MetadataExt;

use super::*;
use crate::cache::{Cache, Reader, Writer, write_atomic_with};
use crate::intern::{FxHashMap, FxHasher};

const KIND: u32 = 0x44495354;
const VERSION: u64 = 1;
const MAX_BYTES: usize = 64 << 20;

/// Bind the cached row to a specific directory and file identity. ctime
/// catches in-place updates even if a tool restores the previous mtime.
fn stamp(site: &Path, info: &[u8]) -> Option<u64> {
    if !info.ends_with(b".dist-info") {
        return None;
    }
    let mut h = FxHasher::default();
    h.write(info);
    let mut path = site.join(bytes_path(info));
    for name in ["METADATA", "RECORD", "top_level.txt", "direct_url.json"] {
        path.push(name);
        let meta = fs::metadata(&path);
        path.pop();
        let m = match meta {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound && matches!(name, "top_level.txt" | "direct_url.json") => continue,
            Err(_) => return None,
        };
        if name == "direct_url.json" || !m.is_file() || (m.mtime_nsec() == 0 && m.ctime_nsec() == 0) {
            return None;
        }
        h.write_u64(m.dev());
        h.write_u64(m.ino());
        h.write_u64(m.len());
        h.write_i64(m.mtime());
        h.write_i64(m.mtime_nsec());
        h.write_i64(m.ctime());
        h.write_i64(m.ctime_nsec());
    }
    Some(h.finish())
}

/// Length-prefixed slices, independent of memory layout. The normal cache
/// container validates the entire payload and supplies atomic replacement.
fn put(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s);
}

fn encode(raw: &RawDist, key: u64, out: &mut Vec<u8>) {
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&raw.record_hash.to_le_bytes());
    out.push(raw.flags);
    put(out, raw.get(raw.name));
    put(out, raw.get(raw.version));
    for items in [&raw.py, &raw.pth, &raw.tops, &raw.claimed] {
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for &item in items {
            put(out, raw.get(item));
        }
    }
}

fn word(input: &mut &[u8]) -> Option<usize> {
    Some(u32::from_le_bytes(input.split_off(..4)?.try_into().ok()?) as usize)
}

fn take<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = word(input)?;
    input.split_off(..n)
}

fn decode(mut input: &[u8], key: u64, site: u8, info: &[u8]) -> Option<RawDist> {
    if u64::from_le_bytes(input.split_off(..8)?.try_into().ok()?) != key {
        return None;
    }
    let record_hash = u64::from_le_bytes(input.split_off(..8)?.try_into().ok()?);
    let flags = *input.split_off_first()?;
    if flags & HAS_RECORD == 0 || flags & !(HAS_RECORD | HAS_TOP_LEVEL) != 0 {
        return None;
    }
    let mut raw = RawDist { site, info: info.into(), record_hash, flags, ..RawDist::default() };
    raw.name = raw.push_str(take(&mut input)?);
    raw.version = raw.push_str(take(&mut input)?);
    for group in 0..4 {
        let n = word(&mut input)?;
        if n > input.len() / 4 { return None; }
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            let item = take(&mut input)?;
            // Paths loaded from the cache must still be local to this site.
            if item.is_empty() || item.contains(&0) || item.split(|&b| b == b'/').any(|p| p.is_empty() || p == b".." || p == b"__pycache__") {
                return None;
            }
            match group {
                0 if !crate::walk::is_python(item) => return None,
                1 if item.contains(&b'/') || !item.ends_with(b".pth") => return None,
                2 if !is_identifier(item) => return None,
                3 if item.contains(&b'/') => return None,
                _ => items.push(raw.push_str(item)),
            }
        }
        match group {
            0 => raw.py = items,
            1 => raw.pth = items,
            2 => raw.tops = items,
            _ => raw.claimed = items,
        }
    }
    input.is_empty().then_some(raw)
}

pub(super) fn load(site: &Path, id: u8, infos: &[Box<[u8]>], cache: Option<&Cache>) -> (Vec<RawDist>, usize) {
    let bytes = site.as_os_str().as_bytes();
    let key = hash_bytes(bytes);
    let cache = cache.filter(|_| !infos.is_empty());
    let file = cache.map(|c| c.dir().join(format!("site-{key:016x}.pmc")));
    let old = file.as_ref()
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() <= (MAX_BYTES + 128) as u64))
        .and_then(|path| Reader::open(path, KIND, VERSION, key).ok());
    let mut rows = old.as_ref().map_or(&[][..], |r| r.bytes(0));
    let mut saved = FxHashMap::default();
    if rows.len() <= MAX_BYTES {
        for _ in 0..infos.len() {
            let Some(name) = take(&mut rows) else { break };
            let Some(data) = take(&mut rows) else { break };
            saved.insert(name, data);
        }
    }
    let mut keys = vec![None; infos.len()];
    let raw: Vec<_> = infos.par_iter().zip(&mut keys)
        .map_init(|| (Vec::new(), Vec::new()), |(buf, scratch), (info, slot)| {
            let before = cache.and_then(|_| stamp(site, info));
            if let Some(k) = before && let Some(data) = saved.get(info.as_ref())
                && let Some(raw) = decode(data, k, id, info)
            {
                *slot = Some((k, true));
                return raw;
            }
            let raw = parse_info(bytes, id, info, buf, scratch);
            if let Some(k) = before && raw.diags.is_empty() && stamp(site, info) == before {
                *slot = Some((k, false));
            }
            raw
        }).collect();
    let hits = keys.iter().filter(|v| matches!(v, Some((_, true)))).count();
    let dirty = hits != saved.len() || !rows.is_empty() || keys.iter().any(|v| matches!(v, Some((_, false))));
    drop(saved);
    drop(old);
    if dirty && let (Some(cache), Some(file)) = (cache, file) && cache.ensure_dir().is_ok() {
        let _ = write_atomic_with(&file, |out| {
            let mut writer = Writer::new(out);
            writer.put_with(0, |dst| {
                for (r, k) in raw.iter().zip(&keys) {
                    let Some((key, _)) = k else { continue };
                    let count = r.py.len() + r.pth.len() + r.tops.len() + r.claimed.len();
                    if dst.len() + r.strs.len() + r.info.len() + count * 4 + 64 > MAX_BYTES { break; }
                    put(dst, &r.info);
                    let at = dst.len();
                    dst.extend_from_slice(&[0; 4]);
                    encode(r, *key, dst);
                    let len = (dst.len() - at - 4) as u32;
                    dst[at..at + 4].copy_from_slice(&len.to_le_bytes());
                }
            });
            writer.finish(KIND, VERSION, key)
        });
    }
    (raw, hits)
}
