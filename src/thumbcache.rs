//! Windows thumbnail caches (`thumbcache_*.db`).
//!
//! Explorer keeps a copy of the thumbnail of every picture and video it has shown,
//! in `%LOCALAPPDATA%\Microsoft\Windows\Explorer`. The copies stay after the file is
//! deleted, and even after its data on the drive is overwritten, so for an overwritten
//! photo or video they are often the only picture left (up to 2560 px on Windows 10/11).
//!
//! The caches are only read. Names are not stored in them (entries are keyed by a
//! hash), so the thumbnails come out as `<width>x<height>_<hash>.jpg|png|bmp`.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// One cached thumbnail.
#[derive(Clone, Debug)]
pub struct Thumb {
    /// Cache file it came from, e.g. `thumbcache_1280.db`.
    pub db: String,
    /// Entry hash (the same for every size of one file's thumbnail).
    pub hash: u64,
    pub width: u32,
    pub height: u32,
    pub ext: &'static str,
    pub data: Vec<u8>,
}

impl Thumb {
    pub fn file_name(&self) -> String {
        format!(
            "{}x{}_{:016x}.{}",
            self.width, self.height, self.hash, self.ext
        )
    }
}

/// Where Explorer keeps the caches for the current user.
pub fn default_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(
        PathBuf::from(base)
            .join("Microsoft")
            .join("Windows")
            .join("Explorer"),
    )
}

const SIG: &[u8; 4] = b"CMMM";
/// Entry header size on Windows 8.1, 10 and 11.
const HDR: usize = 56;

fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn kind(d: &[u8]) -> Option<&'static str> {
    if d.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if d.starts_with(b"\x89PNG") {
        Some("png")
    } else if d.starts_with(b"BM") {
        Some("bmp")
    } else {
        None
    }
}

/// Thumbnails in one cache file's bytes. Damaged entries are skipped by searching
/// for the next entry signature.
pub fn parse(db: &str, b: &[u8]) -> Vec<Thumb> {
    let mut out = Vec::new();
    if !b.starts_with(SIG) || b.len() < 24 {
        return out;
    }
    let mut i = (u32le(b, 16) as usize).clamp(24, b.len());
    while i + HDR <= b.len() {
        if &b[i..i + 4] != SIG {
            match memchr::memmem::find(&b[i + 1..], SIG) {
                Some(k) => {
                    i += 1 + k;
                    continue;
                }
                None => break,
            }
        }
        let size = u32le(b, i + 4) as usize;
        let hash = u64::from_le_bytes(b[i + 8..i + 16].try_into().unwrap());
        let id_len = u32le(b, i + 16) as usize;
        let pad = u32le(b, i + 20) as usize;
        let data_len = u32le(b, i + 24) as usize;
        let (w, h) = (u32le(b, i + 28), u32le(b, i + 32));
        let start = i + HDR + id_len + pad;
        if data_len > 0 && start + data_len <= b.len() {
            let data = &b[start..start + data_len];
            if let Some(ext) = kind(data) {
                out.push(Thumb {
                    db: db.to_string(),
                    hash,
                    width: w,
                    height: h,
                    ext,
                    data: data.to_vec(),
                });
            }
        }
        i += if size >= HDR { size } else { 4 };
    }
    out
}

/// All thumbnails in `dir`'s `thumbcache_*.db` files, one per hash (the largest),
/// biggest first. Returns the thumbnails and how many cache files were read.
pub fn read_dir(dir: &Path) -> Result<(Vec<Thumb>, usize)> {
    let mut best: HashMap<u64, Thumb> = HashMap::new();
    let mut files = 0;
    let rd = std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with("thumbcache_") || !lower.ends_with(".db") || lower.contains("idx") {
            continue;
        }
        // Explorer keeps the caches open for writing; plain read access is shared.
        let Ok(b) = std::fs::read(e.path()) else {
            continue;
        };
        files += 1;
        for t in parse(&name, &b) {
            let keep = best
                .get(&t.hash)
                .is_none_or(|o| t.width * t.height > o.width * o.height);
            if keep {
                best.insert(t.hash, t);
            }
        }
    }
    let mut v: Vec<Thumb> = best.into_values().collect();
    v.sort_by(|a, b| {
        (b.width * b.height)
            .cmp(&(a.width * a.height))
            .then(a.hash.cmp(&b.hash))
    });
    Ok((v, files))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(hash: u64, w: u32, h: u32, data: &[u8]) -> Vec<u8> {
        let id: Vec<u8> = format!("{hash:016x}")
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        let size = HDR + id.len() + data.len();
        let mut v = SIG.to_vec();
        v.extend_from_slice(&(size as u32).to_le_bytes());
        v.extend_from_slice(&hash.to_le_bytes());
        v.extend_from_slice(&(id.len() as u32).to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes()); // padding
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v.extend_from_slice(&[0; 4 + 8 + 8]);
        v.extend_from_slice(&id);
        v.extend_from_slice(data);
        v
    }

    fn db(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut v = SIG.to_vec();
        v.extend_from_slice(&[
            0x20, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 24, 0, 0, 0, 0, 0, 0, 0,
        ]);
        for e in entries {
            v.extend_from_slice(e);
        }
        v
    }

    #[test]
    fn parses_entries_and_skips_empty_and_damaged() {
        let jpg = [0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];
        let png = b"\x89PNG\r\n\x1a\nxyz";
        let mut bad = entry(3, 10, 10, &jpg);
        bad[4..8].copy_from_slice(&1u32.to_le_bytes()); // broken size: resync
        let b = db(&[
            entry(1, 0, 0, &[]),
            entry(2, 1280, 720, &jpg),
            bad,
            entry(4, 256, 256, png),
        ]);
        let t = parse("thumbcache_1280.db", &b);
        let got: Vec<(u64, &str)> = t.iter().map(|t| (t.hash, t.ext)).collect();
        assert_eq!(got, vec![(2, "jpg"), (3, "jpg"), (4, "png")]);
        assert_eq!(t[0].data, jpg);
        assert_eq!(t[0].file_name(), "1280x720_0000000000000002.jpg");
        assert!(parse("x", b"not a cache").is_empty());
    }

    #[test]
    fn read_dir_keeps_largest_per_hash() {
        let dir = std::env::temp_dir().join(format!("frecov-thumbs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = [0xFF, 0xD8, 0xFF, 0xD9];
        std::fs::write(
            dir.join("thumbcache_256.db"),
            db(&[entry(7, 256, 144, &jpg)]),
        )
        .unwrap();
        std::fs::write(
            dir.join("thumbcache_1280.db"),
            db(&[entry(7, 1280, 720, &jpg), entry(8, 96, 96, &jpg)]),
        )
        .unwrap();
        std::fs::write(dir.join("thumbcache_idx.db"), b"IMMM").unwrap();
        let (t, files) = read_dir(&dir).unwrap();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(files, 2);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].hash, t[0].width), (7, 1280));
        assert_eq!(t[1].hash, 8);
    }
}
