//! Cheap structure checks that tell whether a guessed cluster layout gives back the real
//! file. They read only a few small pieces (box headers, the last KiB), so they can run
//! for every deleted file while listing.
//!
//! The answer is `Some(true)` (the layout holds together), `Some(false)` (it does not)
//! or `None` (no check for this type).

use super::Run;
use crate::device::{read_tolerant, Source};

/// Read `buf.len()` bytes at file offset `off` through `runs` (holes read as zeros).
pub fn read_runs(src: &dyn Source, runs: &[Run], off: u64, buf: &mut [u8]) {
    buf.fill(0);
    let (mut at, mut done) = (0u64, 0usize);
    for r in runs {
        if done == buf.len() {
            break;
        }
        let cur = off + done as u64;
        if cur < at + r.len {
            let skip = cur - at;
            let n = ((r.len - skip) as usize).min(buf.len() - done);
            if let Some(p) = r.off {
                read_tolerant(src, p + skip, &mut buf[done..done + n]);
            }
            done += n;
        }
        at += r.len;
    }
}

const MP4: &[&str] = &[
    "mp4", "m4v", "mov", "3gp", "3g2", "m4a", "qt", "heic", "avif",
];
const ZIP: &[&str] = &[
    "zip", "docx", "docm", "xlsx", "xlsm", "pptx", "pptm", "odt", "ods", "odp", "epub", "jar",
    "apk",
];

/// Top-level ISO-BMFF box types (MP4, MOV, 3GP, HEIC).
const BOXES: &[&[u8; 4]] = &[
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"meta", b"pdin", b"moof",
    b"mfra", b"sidx", b"styp", b"pnot", b"prfl", b"junk", b"PICT", b"udta",
];

/// Walk of an MP4's top-level boxes: where it ends, whether the index (`moov`) was seen,
/// and the offset where a box header made no sense, if any.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Mp4Walk {
    pub boxes: Vec<([u8; 4], u64, u64)>,
    pub moov: Option<(u64, u64)>,
    pub broken_at: Option<u64>,
}

pub fn mp4_walk(read: &mut dyn FnMut(u64, &mut [u8]), size: u64) -> Mp4Walk {
    let mut w = Mp4Walk::default();
    let mut pos = 0u64;
    for _ in 0..10_000 {
        if pos + 8 > size {
            if pos < size {
                w.broken_at = Some(pos);
            }
            break;
        }
        let mut h = [0u8; 16];
        read(pos, &mut h);
        let mut len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let t = [h[4], h[5], h[6], h[7]];
        if len == 1 {
            len = u64::from_be_bytes(h[8..16].try_into().unwrap());
        } else if len == 0 {
            len = size - pos;
        }
        if !BOXES.contains(&&t) || len < 8 {
            w.broken_at = Some(pos);
            break;
        }
        if t == *b"moov" {
            w.moov = Some((pos, len));
        }
        w.boxes.push((t, pos, len));
        pos += len;
        if pos > size {
            // the last box claims more bytes than the file has: cut short
            w.broken_at = Some(size);
            break;
        }
    }
    w
}

/// Does the file data read through `read` look complete for type `ext`?
pub fn check(ext: &str, size: u64, read: &mut dyn FnMut(u64, &mut [u8])) -> Option<bool> {
    let e = ext.to_ascii_lowercase();
    let e = e.as_str();
    if size < 16 {
        return None;
    }
    let tail = |read: &mut dyn FnMut(u64, &mut [u8]), n: u64| {
        let n = n.min(size);
        let mut b = vec![0u8; n as usize];
        read(size - n, &mut b);
        b
    };
    if MP4.contains(&e) {
        let w = mp4_walk(read, size);
        return Some(w.broken_at.is_none() && w.moov.is_some());
    }
    if ZIP.contains(&e) {
        let t = tail(read, 66_000);
        let base = size - t.len() as u64;
        let Some(i) = memchr::memmem::rfind(&t, b"PK\x05\x06") else {
            return Some(false);
        };
        let Some(cd) = t.get(i + 16..i + 20) else {
            return Some(false);
        };
        let cd = u32::from_le_bytes(cd.try_into().unwrap()) as u64;
        if cd + 4 > size {
            return Some(false);
        }
        let mut h = [0u8; 4];
        if cd >= base {
            let k = (cd - base) as usize;
            h.copy_from_slice(&t[k..k + 4]);
        } else {
            read(cd, &mut h);
        }
        return Some(&h == b"PK\x01\x02");
    }
    match e {
        "jpg" | "jpeg" | "jpe" | "jfif" => {
            let t = tail(read, 2048);
            Some(
                memchr::memmem::rfind(&t, &[0xFF, 0xD9])
                    .is_some_and(|i| t[i + 2..].iter().all(|&b| b == 0 || b == 0xFF)),
            )
        }
        "png" => Some(memchr::memmem::find(&tail(read, 16), b"IEND").is_some()),
        "pdf" => Some(memchr::memmem::find(&tail(read, 1024), b"%%EOF").is_some()),
        "gif" => Some(tail(read, 1)[0] == 0x3B),
        _ => None,
    }
}

/// [`check`] for data laid out as `runs` on `src`.
pub fn check_runs(src: &dyn Source, runs: &[Run], ext: &str, size: u64) -> Option<bool> {
    check(ext, size, &mut |o, b| read_runs(src, runs, o, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader(f: &[u8]) -> impl FnMut(u64, &mut [u8]) + '_ {
        move |o, b| {
            let s = o as usize;
            let n = b.len().min(f.len().saturating_sub(s));
            b.fill(0);
            b[..n].copy_from_slice(&f[s..s + n]);
        }
    }

    fn bx(t: &[u8; 4], body: usize) -> Vec<u8> {
        let mut v = ((body + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(t);
        v.resize(body + 8, 7);
        v
    }

    #[test]
    fn mp4_walk_finds_breaks() {
        let mut f = bx(b"ftyp", 16);
        f.extend(bx(b"mdat", 5000));
        f.extend(bx(b"moov", 300));
        assert_eq!(check("mp4", f.len() as u64, &mut reader(&f)), Some(true));
        // the moov's place now holds other data
        let at = 24 + 5008;
        f[at..at + 8].copy_from_slice(b"\x12\x34\x56\x78garb");
        let w = mp4_walk(&mut reader(&f), f.len() as u64);
        assert_eq!(w.broken_at, Some(at as u64));
        assert!(w.moov.is_none());
        assert_eq!(check("mp4", f.len() as u64, &mut reader(&f)), Some(false));
    }

    #[test]
    fn tails() {
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xE0];
        j.resize(4000, 3);
        j.extend_from_slice(&[0xFF, 0xD9, 0, 0]);
        assert_eq!(check("JPG", j.len() as u64, &mut reader(&j)), Some(true));
        let mut z = vec![9u8; 100];
        z.extend_from_slice(b"PK\x01\x02");
        z.extend_from_slice(&[0; 20]);
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0; 12]);
        z.extend_from_slice(&100u32.to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        assert_eq!(check("docx", z.len() as u64, &mut reader(&z)), Some(true));
        z[100] = b'X';
        assert_eq!(check("docx", z.len() as u64, &mut reader(&z)), Some(false));
        assert_eq!(check("bin", 100, &mut |_, _| {}), None);
    }
}
