//! Integrity checks and best-effort repair for recovered files.
//!
//! Recovery copies bytes; it can't tell whether those bytes still form a working file.
//! `check` walks the file's own structure (JPEG markers, PNG chunk CRCs, ZIP entry CRCs,
//! PDF cross-reference) and says whether it is intact. `repair` builds fixed copies
//! where the format allows it. Data that was overwritten is gone; repair only makes the
//! parts that survived usable again. Inputs are never modified.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Structure checks passed.
    Ok,
    /// Structure is broken; the text says where/why.
    Damaged(String),
    /// No checker for this type.
    Unknown,
}

impl Health {
    pub fn label(&self) -> String {
        match self {
            Health::Ok => "intact".into(),
            Health::Damaged(w) => format!("damaged: {w}"),
            Health::Unknown => "not checked".into(),
        }
    }
}

/// A repaired or salvaged copy.
#[derive(Debug, Clone)]
pub struct Fixed {
    /// Short tag for the file name, e.g. "repaired" or "thumbnail".
    pub tag: &'static str,
    pub ext: &'static str,
    pub data: Vec<u8>,
    /// What was done, for logs and reports.
    pub note: String,
}

const ZIP_EXTS: &[&str] = &[
    "zip", "docx", "xlsx", "pptx", "odt", "ods", "odp", "jar", "apk", "epub",
];

/// Types `check` knows how to verify.
pub fn supported(ext: &str) -> bool {
    let e = ext.to_ascii_lowercase();
    matches!(e.as_str(), "jpg" | "jpeg" | "png" | "pdf") || ZIP_EXTS.contains(&e.as_str())
}

pub fn check(ext: &str, d: &[u8]) -> Health {
    let e = ext.to_ascii_lowercase();
    match e.as_str() {
        "jpg" | "jpeg" => match jpeg_walk(d) {
            Ok(end) => zeros_or_ok(&d[..end], jpeg_data_start(d)),
            Err((_, why)) => Health::Damaged(why),
        },
        // chunk checksums already catch zero-filled damage
        "png" => match png_walk(d) {
            Ok(_) => Health::Ok,
            Err((_, why)) => Health::Damaged(why),
        },
        "pdf" => pdf_check(d),
        x if ZIP_EXTS.contains(&x) => zip_check(d),
        _ => Health::Unknown,
    }
}

/// Repaired copies for a damaged file (empty if nothing could be done or it is intact).
/// For photos the embedded EXIF preview is returned too, since it often survives.
pub fn repair(ext: &str, d: &[u8]) -> Vec<Fixed> {
    let e = ext.to_ascii_lowercase();
    let mut out = Vec::new();
    match e.as_str() {
        "jpg" | "jpeg" => {
            if let Some(t) = jpeg_thumbnail(d) {
                out.push(t);
            }
            out.extend(jpeg_repair(d));
            // start overwritten: the camera's preview at the end may have survived
            if out.is_empty() {
                out.extend(salvage(&e, d));
            }
        }
        "png" => out.extend(png_repair(d)),
        "pdf" => {
            if let Health::Damaged(_) = pdf_check(d) {
                out.extend(pdf_repair(d));
            }
        }
        x if ZIP_EXTS.contains(&x) => {
            if let Health::Damaged(_) = zip_check(d) {
                out.extend(zip_repair(d, x));
            }
        }
        _ => {}
    }
    out
}

// ---- salvage -------------------------------------------------------------------------

/// Photo formats that carry a large JPEG preview of the picture inside the file.
/// JPEG cameras (Sony, Canon, Nikon, Fujifilm, …) append a full-screen preview after
/// the main image (MPF, "multi-picture format"); raw formats embed one too.
pub const PREVIEW_EXTS: &[&str] = &[
    "jpg", "jpeg", "arw", "srf", "sr2", "cr2", "cr3", "nef", "nrw", "dng", "raf", "orf", "rw2",
    "pef", "srw", "3fr", "iiq", "x3f", "heic",
];

/// Width and height from a JPEG's frame header.
pub fn jpeg_dims(d: &[u8]) -> Option<(u16, u16)> {
    let mut i = 2;
    while i + 9 <= d.len() && d[i] == 0xFF {
        let m = d[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if matches!(m, 0x01 | 0xD0..=0xD7) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([d[i + 5], d[i + 6]]);
            let w = u16::from_be_bytes([d[i + 7], d[i + 8]]);
            return Some((w, h));
        }
        if m == 0xDA || len < 2 {
            return None;
        }
        i += 2 + len;
    }
    None
}

/// What can still be rescued from a photo whose start (or more) was overwritten:
/// a complete JPEG preview embedded in the bytes that survived.
///
/// `d` is the file's content as recovered, with reused areas zero-filled. A preview
/// is only taken when it is complete (walks from start to end marker) and at least
/// 320 px wide. For JPEG files it must also end in the last 256 KiB of the file,
/// where cameras put it, so a picture left behind by some other deleted file in a
/// reused area is not mistaken for this one. The largest such preview is returned.
pub fn salvage(ext: &str, d: &[u8]) -> Option<Fixed> {
    let e = ext.to_ascii_lowercase();
    if !PREVIEW_EXTS.contains(&e.as_str()) {
        return None;
    }
    let jpeg = matches!(e.as_str(), "jpg" | "jpeg");
    let tail_from = d.len().saturating_sub(256 << 10);
    let mut best: Option<(usize, usize, u16, u16)> = None;
    for at in memchr::memmem::find_iter(d, &[0xFF, 0xD8, 0xFF]) {
        if at == 0 {
            continue; // the file's own start: checked and repaired elsewhere
        }
        let Ok(len) = jpeg_walk(&d[at..]) else {
            continue;
        };
        let Some((w, h)) = jpeg_dims(&d[at..at + len]) else {
            continue;
        };
        if w < 320 || h < 200 || (jpeg && at + len < tail_from) {
            continue;
        }
        if best.is_none_or(|b| len > b.1) {
            best = Some((at, len, w, h));
        }
    }
    let (at, len, w, h) = best?;
    Some(Fixed {
        tag: "preview",
        ext: "jpg",
        data: d[at..at + len].to_vec(),
        note: format!(
            "camera preview {w}×{h} ({} KiB) found at +{at:#x}; the full-size picture is overwritten",
            len / 1024
        ),
    })
}

// ---- shared ---------------------------------------------------------------------------

/// First 4 KiB-aligned all-zero block at or after `from`, and the total zero-block bytes.
/// Compressed image data never contains 4 KiB of zeros, so these mark unreadable or
/// overwritten areas. (Metadata can be zero-padded, hence `from`.)
fn zero_blocks(d: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut first = None;
    let mut total = 0;
    for (i, b) in d.as_chunks::<4096>().0.iter().enumerate() {
        if i * 4096 >= from && b.iter().all(|&x| x == 0) {
            first.get_or_insert(i * 4096);
            total += 4096;
        }
    }
    first.map(|f| (f, total))
}

fn zeros_or_ok(d: &[u8], from: usize) -> Health {
    match zero_blocks(d, from) {
        Some((at, n)) => Health::Damaged(format!(
            "{} KiB of zeros from +{at:#x} (unreadable or overwritten)",
            n / 1024
        )),
        None => Health::Ok,
    }
}

fn u16le(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(i..i + 2)?.try_into().ok()?))
}
fn u32le(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(i..i + 4)?.try_into().ok()?))
}
fn u32be(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(i..i + 4)?.try_into().ok()?))
}

// ---- JPEG -----------------------------------------------------------------------------

/// Walk markers to EOI. Ok(end after EOI); Err((last good offset, reason)).
/// The good offset is where the image data can be cut for a repair.
fn jpeg_walk(d: &[u8]) -> Result<usize, (usize, String)> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return Err((0, "not a JPEG (no start marker)".into()));
    }
    let mut i = 2;
    let mut in_scan = false;
    while i + 1 < d.len() {
        if d[i] != 0xFF {
            return Err((i, format!("broken marker at +{i:#x}")));
        }
        while i + 1 < d.len() && d[i + 1] == 0xFF {
            i += 1;
        }
        if i + 1 >= d.len() {
            break;
        }
        let m = d[i + 1];
        let at = i;
        i += 2;
        match m {
            0xD9 => return Ok(i),
            0x01 | 0xD0..=0xD7 => continue,
            0xD8 | 0x00 => return Err((at, format!("unexpected marker at +{at:#x}"))),
            _ => {}
        }
        let Some(len) = d
            .get(i..i + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
        else {
            break;
        };
        if len < 2 || i + len > d.len() {
            let why = if in_scan {
                "truncated inside the image data"
            } else {
                "truncated before the image data"
            };
            return Err((at, why.into()));
        }
        i += len;
        if m == 0xDA {
            in_scan = true;
            // entropy-coded data: runs to the next real marker
            loop {
                if i + 1 >= d.len() {
                    return Err((
                        d.len(),
                        "truncated: image data ends without an end marker".into(),
                    ));
                }
                if d[i] == 0xFF && d[i + 1] != 0 && !(0xD0..=0xD7).contains(&d[i + 1]) {
                    break;
                }
                i += 1;
            }
        }
    }
    Err((d.len(), "truncated: no end marker".into()))
}

/// Where the compressed picture data starts (after the first SOS header).
fn jpeg_data_start(d: &[u8]) -> usize {
    let mut i = 2;
    while i + 4 <= d.len() && d[i] == 0xFF {
        let m = d[i + 1];
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if matches!(m, 0x01 | 0xD0..=0xD7) {
            i += 2;
            continue;
        }
        i += 2 + len;
        if m == 0xDA || len < 2 {
            return i.min(d.len());
        }
    }
    d.len()
}

/// The small JPEG a camera stores in the EXIF block at the start of a photo.
pub fn exif_thumbnail(d: &[u8]) -> Option<Vec<u8>> {
    jpeg_thumbnail(d).map(|f| f.data)
}

/// The EXIF preview: a small complete JPEG inside the APP1 segment.
fn jpeg_thumbnail(d: &[u8]) -> Option<Fixed> {
    let mut i = 2;
    while i + 4 <= d.len() && d[i] == 0xFF {
        let m = d[i + 1];
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if m == 0xDA || len < 2 {
            break;
        }
        let seg = d.get(i + 4..(i + 2 + len).min(d.len()))?;
        if m == 0xE1 && seg.starts_with(b"Exif\0\0") {
            let a = memchr::memmem::find(&seg[6..], &[0xFF, 0xD8, 0xFF])? + 6;
            let b = memchr::memmem::rfind(&seg[a..], &[0xFF, 0xD9])? + a + 2;
            let t = &seg[a..b];
            if t.len() > 256 && jpeg_walk(t).is_ok() {
                return Some(Fixed {
                    tag: "thumbnail",
                    ext: "jpg",
                    data: t.to_vec(),
                    note: format!("embedded EXIF preview ({} KiB)", t.len() / 1024),
                });
            }
        }
        i += 2 + len;
    }
    None
}

fn jpeg_repair(d: &[u8]) -> Option<Fixed> {
    let walk = jpeg_walk(d);
    let zero = zero_blocks(
        match walk {
            Ok(end) => &d[..end],
            Err(_) => d,
        },
        jpeg_data_start(d),
    )
    .map(|z| z.0);
    let cut = match (walk, zero) {
        (Ok(_), None) => return None,
        (Ok(_), Some(z)) => z,
        (Err((good, _)), z) => z.map_or(good, |z| z.min(good)),
    };
    let sos = memchr::memmem::find(d, &[0xFF, 0xDA])?;
    if cut <= sos + 4 {
        return None; // damage is in the headers; nothing decodable survives
    }
    let mut v = d[..cut].to_vec();
    while v.last() == Some(&0xFF) {
        v.pop();
    }
    v.extend_from_slice(&[0xFF, 0xD9]);
    let note = if cut >= d.len() {
        format!(
            "the file ends early: kept all {} KiB that survived and closed the image; the missing part shows as gray",
            cut / 1024
        )
    } else {
        format!(
            "cut at the damage (+{cut:#x}) and closed the image: about {}% of the picture data is kept; the rest shows as gray",
            (cut - sos) * 100 / (d.len() - sos).max(1)
        )
    };
    Some(Fixed {
        tag: "repaired",
        ext: "jpg",
        data: v,
        note,
    })
}

// ---- PNG ------------------------------------------------------------------------------

const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Walk chunks to IEND checking CRCs. Err((end of last good chunk, reason)).
fn png_walk(d: &[u8]) -> Result<usize, (usize, String)> {
    if !d.starts_with(PNG_SIG) {
        return Err((0, "not a PNG".into()));
    }
    let mut i = 8;
    loop {
        let Some(len) = u32be(d, i).map(|l| l as usize) else {
            return Err((i, "truncated: no IEND chunk".into()));
        };
        let end = i.saturating_add(12).saturating_add(len);
        if end > d.len() {
            return Err((i, format!("truncated inside a chunk at +{i:#x}")));
        }
        let ty = &d[i + 4..i + 8];
        let crc = u32be(d, i + 8 + len).unwrap_or(0);
        if crc32fast::hash(&d[i + 4..i + 8 + len]) != crc {
            let name = String::from_utf8_lossy(ty);
            return Err((
                i,
                format!("{name} chunk at +{i:#x} is corrupt (checksum mismatch)"),
            ));
        }
        if ty == b"IEND" {
            return Ok(end);
        }
        i = end;
    }
}

fn png_repair(d: &[u8]) -> Option<Fixed> {
    let (good, _) = png_walk(d).err()?;
    let head = &d[..good];
    memchr::memmem::find(head, b"IDAT")?;
    let mut v = head.to_vec();
    v.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
    Some(Fixed {
        tag: "repaired",
        ext: "png",
        data: v,
        note: format!(
            "kept the {} KiB before the damage and closed the image; the lower part is missing",
            good / 1024
        ),
    })
}

// ---- ZIP / Office ---------------------------------------------------------------------

struct ZEntry {
    name: String,
    method: u16,
    crc: u32,
    csize: usize,
    usize_: usize,
    local: usize,
}

fn zip_central(d: &[u8]) -> Option<Vec<ZEntry>> {
    let tail = d.len().saturating_sub(65_557);
    let e = memchr::memmem::rfind(&d[tail..], b"PK\x05\x06")? + tail;
    let count = u16le(d, e + 10)? as usize;
    let mut p = u32le(d, e + 16)? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if d.get(p..p + 4)? != b"PK\x01\x02" {
            return None;
        }
        let n = u16le(d, p + 28)? as usize;
        let x = u16le(d, p + 30)? as usize;
        let c = u16le(d, p + 32)? as usize;
        out.push(ZEntry {
            method: u16le(d, p + 10)?,
            crc: u32le(d, p + 16)?,
            csize: u32le(d, p + 20)? as usize,
            usize_: u32le(d, p + 24)? as usize,
            local: u32le(d, p + 42)? as usize,
            name: String::from_utf8_lossy(d.get(p + 46..p + 46 + n)?).into_owned(),
        });
        p += 46 + n + x + c;
    }
    Some(out)
}

/// Does this entry's data decompress to its recorded CRC?
fn zip_data_ok(data: &[u8], method: u16, crc: u32, usize_: usize) -> Option<bool> {
    match method {
        0 => Some(crc32fast::hash(data) == crc),
        8 => Some(
            miniz_oxide::inflate::decompress_to_vec_with_limit(data, usize_.max(1) + 1024)
                .is_ok_and(|v| crc32fast::hash(&v) == crc),
        ),
        _ => None, // other methods: can't verify
    }
}

fn zip_check(d: &[u8]) -> Health {
    let Some(entries) = zip_central(d) else {
        return Health::Damaged("no central directory (truncated or overwritten end)".into());
    };
    let mut bad = Vec::new();
    for e in &entries {
        let ok = (|| {
            let l = e.local;
            if d.get(l..l + 4)? != b"PK\x03\x04" {
                return Some(false);
            }
            let s = l + 30 + u16le(d, l + 26)? as usize + u16le(d, l + 28)? as usize;
            let data = d.get(s..s.checked_add(e.csize)?)?;
            zip_data_ok(data, e.method, e.crc, e.usize_).or(Some(true))
        })()
        .unwrap_or(false);
        if !ok {
            bad.push(e.name.clone());
        }
    }
    if bad.is_empty() {
        Health::Ok
    } else {
        let mut list = bad.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        if bad.len() > 3 {
            list.push_str(", …");
        }
        Health::Damaged(format!(
            "{} of {} entries broken: {list}",
            bad.len(),
            entries.len()
        ))
    }
}

/// Rebuild an archive from the entries whose data still checks out.
fn zip_repair(d: &[u8], ext: &str) -> Option<Fixed> {
    let central: BTreeMap<usize, (u32, usize, usize)> = zip_central(d)
        .unwrap_or_default()
        .into_iter()
        .map(|e| (e.local, (e.crc, e.csize, e.usize_)))
        .collect();
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    let (mut kept, mut dropped) = (0u16, Vec::new());
    let mut i = memchr::memmem::find(d, b"PK\x03\x04")?;
    while i + 30 <= d.len() && kept < u16::MAX {
        let flags = u16le(d, i + 6)?;
        let method = u16le(d, i + 8)?;
        let (time, date) = (u16le(d, i + 10)?, u16le(d, i + 12)?);
        let (mut crc, mut cs, mut us) = (
            u32le(d, i + 14)?,
            u32le(d, i + 18)? as usize,
            u32le(d, i + 22)? as usize,
        );
        let (n, x) = (u16le(d, i + 26)? as usize, u16le(d, i + 28)? as usize);
        let name = d.get(i + 30..i + 30 + n).unwrap_or_default().to_vec();
        let start = i + 30 + n + x;
        if let Some(&(c, s, u)) = central.get(&i) {
            (crc, cs, us) = (c, s, u);
        } else if flags & 8 != 0 && cs == 0 {
            // sizes are in a data descriptor after the data
            let rest = d.get(start..).unwrap_or_default();
            if let Some(k) = memchr::memmem::find(rest, b"PK\x07\x08") {
                (crc, cs, us) = (
                    u32le(rest, k + 4)?,
                    u32le(rest, k + 8)? as usize,
                    u32le(rest, k + 12)? as usize,
                );
            }
        }
        let end = start.saturating_add(cs);
        let good = cs != 0xFFFF_FFFF
            && end <= d.len()
            && zip_data_ok(&d[start..end], method, crc, us).unwrap_or(false);
        if good {
            let off = out.len() as u32;
            out.extend_from_slice(b"PK\x03\x04\x14\x00");
            out.extend_from_slice(&(flags & !8).to_le_bytes());
            for v in [method, time, date] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for v in [crc, cs as u32, us as u32] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&(n as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&name);
            out.extend_from_slice(&d[start..end]);
            dir.extend_from_slice(b"PK\x01\x02\x14\x00\x14\x00");
            dir.extend_from_slice(&(flags & !8).to_le_bytes());
            for v in [method, time, date] {
                dir.extend_from_slice(&v.to_le_bytes());
            }
            for v in [crc, cs as u32, us as u32] {
                dir.extend_from_slice(&v.to_le_bytes());
            }
            dir.extend_from_slice(&(n as u16).to_le_bytes());
            dir.extend_from_slice(&[0; 12]); // extra, comment, disk, attrs
            dir.extend_from_slice(&off.to_le_bytes());
            dir.extend_from_slice(&name);
            kept += 1;
        } else {
            dropped.push(String::from_utf8_lossy(&name).into_owned());
        }
        // next local header (resync past damage)
        let from = if good { end } else { start };
        match d
            .get(from..)
            .and_then(|r| memchr::memmem::find(r, b"PK\x03\x04"))
        {
            Some(k) => i = from + k,
            None => break,
        }
    }
    if kept == 0 || dropped.is_empty() && !central.is_empty() {
        return None;
    }
    let dir_off = out.len() as u32;
    out.extend_from_slice(&dir);
    out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    out.extend_from_slice(&kept.to_le_bytes());
    out.extend_from_slice(&kept.to_le_bytes());
    out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
    out.extend_from_slice(&dir_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let mut note = format!("rebuilt with {kept} intact entries");
    if !dropped.is_empty() {
        let mut l = dropped
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if dropped.len() > 4 {
            l.push_str(", …");
        }
        note.push_str(&format!("; dropped {} broken: {l}", dropped.len()));
    }
    if ext != "zip" && dropped.iter().any(|n| n == "[Content_Types].xml") {
        note.push_str(" (the Office index part is gone, so Office may refuse it)");
    }
    let ext = ZIP_EXTS
        .iter()
        .copied()
        .find(|e| *e == ext)
        .unwrap_or("zip");
    Some(Fixed {
        tag: "repaired",
        ext,
        data: out,
        note,
    })
}

// ---- PDF ------------------------------------------------------------------------------

fn pdf_check(d: &[u8]) -> Health {
    if !d.starts_with(b"%PDF-") {
        return Health::Damaged("not a PDF".into());
    }
    let tail = &d[d.len().saturating_sub(2048)..];
    if memchr::memmem::rfind(tail, b"%%EOF").is_none() {
        return Health::Damaged("truncated: no %%EOF end marker".into());
    }
    let Some(sx) = memchr::memmem::rfind(d, b"startxref") else {
        return Health::Damaged("no startxref pointer".into());
    };
    let num: String = d[sx + 9..]
        .iter()
        .skip_while(|c| c.is_ascii_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .map(|&c| c as char)
        .collect();
    let ok = num
        .parse::<usize>()
        .ok()
        .and_then(|o| d.get(o..))
        .is_some_and(|r| r.starts_with(b"xref") || obj_header_len(r).is_some());
    if !ok {
        return Health::Damaged("cross-reference pointer is wrong".into());
    }
    Health::Ok
}

/// "12 0 obj" at the start of `r`: returns the object number.
fn obj_header_len(r: &[u8]) -> Option<u32> {
    let a = r.iter().take_while(|c| c.is_ascii_digit()).count();
    let r2 = r.get(a..)?;
    let s1 = r2.iter().take_while(|&&c| c == b' ').count();
    let b = r2
        .get(s1..)?
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    let r3 = r2.get(s1 + b..)?;
    let s2 = r3.iter().take_while(|&&c| c == b' ').count();
    (a > 0 && s1 > 0 && b > 0 && s2 > 0 && r3.get(s2..)?.starts_with(b"obj"))
        .then(|| std::str::from_utf8(&r[..a]).ok()?.parse().ok())
        .flatten()
}

/// "N G obj" headers in file order: (object number, offset).
fn pdf_obj_headers(d: &[u8]) -> Vec<(u32, usize)> {
    let mut out = Vec::new();
    for p in memchr::memmem::find_iter(d, b" obj") {
        // walk back over "N G"
        let mut s = p;
        let mut spaces = 0;
        while s > 0 && (d[s - 1].is_ascii_digit() || d[s - 1] == b' ') {
            if d[s - 1] == b' ' && (s < 2 || d[s - 2] != b' ') {
                spaces += 1;
            }
            s -= 1;
        }
        while s < p && d[s] == b' ' {
            s += 1;
        }
        if spaces != 1 || (s > 0 && !d[s - 1].is_ascii_whitespace()) {
            continue;
        }
        if let Some(n) = obj_header_len(&d[s..]) {
            if n < 2_000_000 {
                out.push((n, s));
            }
        }
    }
    out
}

/// Integer value of `/Key 123` in a dictionary.
fn dict_int(dict: &[u8], key: &[u8]) -> Option<usize> {
    let at = memchr::memmem::find(dict, key)? + key.len();
    let digits: String = dict[at..]
        .iter()
        .skip_while(|c| c.is_ascii_whitespace())
        .take_while(|c| c.is_ascii_digit())
        .map(|&c| c as char)
        .collect();
    digits.parse().ok()
}

/// Objects packed in a compressed object stream (PDF 1.5+): (number, content).
fn pdf_unpack_objstm(obj: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let Some(st) = memchr::memmem::find(obj, b"stream") else {
        return Vec::new();
    };
    let dict = &obj[..st];
    if memchr::memmem::find(dict, b"/ObjStm").is_none()
        || memchr::memmem::find(dict, b"/DecodeParms").is_some()
    {
        return Vec::new();
    }
    let (Some(n), Some(first)) = (dict_int(dict, b"/N"), dict_int(dict, b"/First")) else {
        return Vec::new();
    };
    let mut a = st + 6;
    if obj.get(a) == Some(&b'\r') {
        a += 1;
    }
    if obj.get(a) == Some(&b'\n') {
        a += 1;
    }
    let e = memchr::memmem::rfind(obj, b"endstream")
        .unwrap_or(obj.len())
        .max(a);
    let raw = &obj[a..e];
    let data = if memchr::memmem::find(dict, b"/FlateDecode").is_some() {
        match miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, 64 << 20) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        }
    } else if memchr::memmem::find(dict, b"/Filter").is_some() {
        return Vec::new(); // other filters: not supported
    } else {
        raw.to_vec()
    };
    let head = String::from_utf8_lossy(&data[..first.min(data.len())]).into_owned();
    let nums: Vec<usize> = head
        .split_ascii_whitespace()
        .filter_map(|t| t.parse().ok())
        .collect();
    let mut out = Vec::new();
    for i in 0..n.min(nums.len() / 2) {
        let (num, off) = (nums[2 * i], nums[2 * i + 1]);
        let end = nums.get(2 * i + 3).map_or(data.len(), |o| first + o);
        if let Some(c) = data.get(first + off..end.min(data.len())) {
            out.push((num as u32, c.to_vec()));
        }
    }
    out
}

/// Rebuild the cross-reference table from the objects that survived. Objects packed in
/// compressed object streams are unpacked and appended as plain objects, so the classic
/// table can point at them. Objects cut off by truncation are left out.
fn pdf_repair(d: &[u8]) -> Option<Fixed> {
    let heads = pdf_obj_headers(d);
    let mut objs: BTreeMap<u32, (usize, usize)> = BTreeMap::new(); // num -> (start, end)
    let mut incomplete = 0;
    for (k, &(n, s)) in heads.iter().enumerate() {
        let next = heads.get(k + 1).map_or(d.len(), |h| h.1);
        match memchr::memmem::find(&d[s..next], b"endobj") {
            Some(e) => {
                objs.insert(n, (s, s + e + 6)); // later definitions win (incremental updates)
            }
            None => incomplete += 1,
        }
    }
    let mut v = d.to_vec();
    if !v.ends_with(b"\n") {
        v.push(b'\n');
    }
    let mut packed = 0;
    let containers: Vec<(usize, usize)> = objs.values().copied().collect();
    for (s, e) in containers {
        for (n, content) in pdf_unpack_objstm(&d[s..e]) {
            if objs.contains_key(&n) {
                continue; // a plain definition exists; it wins
            }
            let off = v.len();
            v.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
            v.extend_from_slice(&content);
            v.extend_from_slice(b"\nendobj\n");
            objs.insert(n, (off, v.len()));
            packed += 1;
        }
    }
    let is_catalog = |b: &[u8]| {
        memchr::memmem::find(b, b"/Type /Catalog").is_some()
            || memchr::memmem::find(b, b"/Type/Catalog").is_some()
    };
    let mut max = *objs.keys().next_back()?;
    let mut rebuilt_pages = 0;
    let root = match objs
        .iter()
        .filter(|(_, &(s, e))| is_catalog(&v[s..e]))
        .max_by_key(|(_, &(s, _))| s)
        .map(|(&n, _)| n)
    {
        Some(r) => r,
        None => {
            // The catalog was lost (often it sits at the very end). Build a new one with a
            // page list of every page object that survived, in object-number order.
            let is_page = |b: &[u8]| {
                [&b"/Type /Page"[..], b"/Type/Page"].iter().any(|pat| {
                    memchr::memmem::find_iter(b, pat)
                        .any(|i| b.get(i + pat.len()).is_none_or(|c| *c != b's'))
                })
            };
            let pages: Vec<u32> = objs
                .iter()
                .filter(|(_, &(s, e))| is_page(&v[s..e]))
                .map(|(&n, _)| n)
                .collect();
            if pages.is_empty() {
                return None;
            }
            let (pn, cn) = (max + 1, max + 2);
            let kids: Vec<String> = pages.iter().map(|n| format!("{n} 0 R")).collect();
            let off = v.len();
            v.extend_from_slice(
                format!(
                    "{pn} 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
                    kids.join(" "),
                    pages.len()
                )
                .as_bytes(),
            );
            objs.insert(pn, (off, v.len()));
            let off = v.len();
            v.extend_from_slice(
                format!("{cn} 0 obj\n<< /Type /Catalog /Pages {pn} 0 R >>\nendobj\n").as_bytes(),
            );
            objs.insert(cn, (off, v.len()));
            max = cn;
            rebuilt_pages = pages.len();
            cn
        }
    };
    let xref = v.len();
    v.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", max + 1).as_bytes());
    for n in 1..=max {
        let line = match objs.get(&n) {
            Some((o, _)) => format!("{o:010} 00000 n \n"),
            None => "0000000000 65535 f \n".to_string(),
        };
        v.extend_from_slice(line.as_bytes());
    }
    v.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {root} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            max + 1
        )
        .as_bytes(),
    );
    let mut note = format!("rebuilt the cross-reference table ({} objects", objs.len());
    if packed > 0 {
        note.push_str(&format!(", {packed} unpacked from compressed streams"));
    }
    note.push(')');
    if rebuilt_pages > 0 {
        note.push_str(&format!(
            "; the document catalog was lost, so a new page list was built from the {rebuilt_pages} surviving pages"
        ));
    }
    if incomplete > 0 {
        note.push_str(&format!(
            "; {incomplete} object(s) cut off by the damage are missing, so some pages or images may be blank"
        ));
    }
    if memchr::memmem::find(d, b"/Encrypt").is_some() {
        note.push_str("; the PDF is encrypted, which this repair cannot restore");
    }
    Some(Fixed {
        tag: "repaired",
        ext: "pdf",
        data: v,
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(scan: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 4, 1, 2, 0xFF, 0xDA, 0, 4, 1, 2];
        v.extend_from_slice(scan);
        v.extend_from_slice(&[0xFF, 0xD9]);
        v
    }

    #[test]
    fn jpeg_intact_truncated_and_zeroed() {
        let good = jpeg(&[0x11; 9000]);
        assert_eq!(check("jpg", &good), Health::Ok);
        assert!(repair("jpg", &good).is_empty());

        let cut = &good[..6000];
        assert!(matches!(check("jpg", cut), Health::Damaged(_)));
        let r = repair("jpg", cut);
        assert_eq!(r.len(), 1);
        assert!(r[0].data.ends_with(&[0xFF, 0xD9]));
        assert_eq!(check("jpg", &r[0].data), Health::Ok);

        let mut z = jpeg(&[0x22; 20000]);
        z[8192..12288].fill(0);
        assert!(matches!(check("jpg", &z), Health::Damaged(w) if w.contains("zeros")));
        let r = repair("jpg", &z);
        assert_eq!(r[0].data.len(), 8192 + 2);
    }

    #[test]
    fn jpeg_zero_padded_metadata_is_fine() {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE6, 0xFF, 0x80];
        v.extend_from_slice(&[0; 0xFF7E]); // big zero-padded APP6, like many phones write
        v.extend_from_slice(&[0xFF, 0xDA, 0, 4, 1, 2]);
        v.extend_from_slice(&[0x55; 20000]);
        v.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(check("jpg", &v), Health::Ok);
    }

    /// A JPEG with a frame header of the given size.
    fn jpeg_sized(w: u16, h: u16, scan: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8];
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&[1, 1, 0x11, 0]);
        v.extend_from_slice(&[0xFF, 0xDA, 0, 4, 1, 2]);
        v.extend_from_slice(scan);
        v.extend_from_slice(&[0xFF, 0xD9]);
        v
    }

    #[test]
    fn salvage_finds_camera_preview_at_the_end() {
        // start overwritten (zero-filled), main image data, then the MPF preview
        let preview = jpeg_sized(640, 480, &[0x55; 30_000]);
        let mut d = vec![0u8; 64 << 10];
        d.extend_from_slice(&[0x66; 500_000]);
        d.extend_from_slice(&preview);
        let f = salvage("JPG", &d).expect("preview");
        assert_eq!(f.data, preview);
        assert_eq!(f.tag, "preview");
        assert!(f.note.contains("640×480"));
        // a small thumbnail is not a useful preview
        let mut d2 = vec![0u8; 4096];
        d2.extend_from_slice(&jpeg_sized(160, 120, &[0x55; 3000]));
        assert!(salvage("jpg", &d2).is_none());
        // a complete picture far from the end of a JPEG is someone else's leftover
        let mut d3 = vec![0u8; 4096];
        d3.extend_from_slice(&preview);
        d3.extend_from_slice(&[0x66; 1 << 20]);
        assert!(salvage("jpg", &d3).is_none());
        // raw files keep their preview anywhere
        assert!(salvage("arw", &d3).is_some());
        // types without previews
        assert!(salvage("mp4", &d).is_none());
    }

    #[test]
    fn jpeg_exif_thumbnail() {
        let thumb = jpeg(&[0x33; 600]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&[0; 20]);
        app1.extend_from_slice(&thumb);
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE1];
        v.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        v.extend_from_slice(&app1);
        v.extend_from_slice(&[0xFF, 0xDA, 0, 4, 1, 2]);
        v.extend_from_slice(&[0x44; 5000]); // truncated main image
        let r = repair("jpg", &v);
        let t = r.iter().find(|f| f.tag == "thumbnail").expect("thumbnail");
        assert_eq!(t.data, thumb);
    }

    fn chunk(ty: &[u8], data: &[u8]) -> Vec<u8> {
        let mut v = (data.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(data);
        let mut c = ty.to_vec();
        c.extend_from_slice(data);
        v.extend_from_slice(&crc32fast::hash(&c).to_be_bytes());
        v
    }

    #[test]
    fn png_crc_and_repair() {
        let mut p = PNG_SIG.to_vec();
        p.extend(chunk(b"IHDR", &[0; 13]));
        p.extend(chunk(b"IDAT", &[1; 100]));
        let keep = p.len();
        p.extend(chunk(b"IDAT", &[2; 100]));
        p.extend(chunk(b"IEND", &[]));
        assert_eq!(check("png", &p), Health::Ok);
        p[keep + 20] ^= 0xFF; // corrupt second IDAT
        assert!(matches!(check("png", &p), Health::Damaged(w) if w.contains("IDAT")));
        let r = repair("png", &p);
        assert_eq!(r[0].data.len(), keep + 12);
        assert_eq!(check("png", &r[0].data), Health::Ok);
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, data) in files {
            let off = out.len() as u32;
            let crc = crc32fast::hash(data);
            let mut h = b"PK\x03\x04\x14\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
            for v in [crc, data.len() as u32, data.len() as u32] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            h.extend_from_slice(&(name.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes());
            h.extend_from_slice(name.as_bytes());
            out.extend(h);
            out.extend_from_slice(data);
            let mut c = b"PK\x01\x02\x14\x00\x14\x00\x00\x00\x00\x00\x00\x00\x00\x00".to_vec();
            for v in [crc, data.len() as u32, data.len() as u32] {
                c.extend_from_slice(&v.to_le_bytes());
            }
            c.extend_from_slice(&(name.len() as u16).to_le_bytes());
            c.extend_from_slice(&[0; 12]);
            c.extend_from_slice(&off.to_le_bytes());
            c.extend_from_slice(name.as_bytes());
            dir.extend(c);
        }
        let doff = out.len() as u32;
        out.extend_from_slice(&dir);
        out.extend_from_slice(b"PK\x05\x06\0\0\0\0");
        let n = files.len() as u16;
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&doff.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_rebuild_drops_broken_entry() {
        let z = zip_of(&[
            ("a.txt", b"hello hello"),
            ("b.txt", b"broken soon"),
            ("c.txt", b"third"),
        ]);
        assert_eq!(check("zip", &z), Health::Ok);
        let mut bad = z.clone();
        let at = memchr::memmem::find(&bad, b"broken").unwrap();
        bad[at] = b'X';
        assert!(matches!(check("zip", &bad), Health::Damaged(w) if w.contains("b.txt")));
        let r = repair("docx", &bad);
        assert_eq!(r[0].ext, "docx");
        assert!(r[0].note.contains("2 intact"));
        assert_eq!(check("zip", &r[0].data), Health::Ok);
        // central directory gone (truncated): entries are still found by local headers
        let cut = &z[..memchr::memmem::find(&z, b"PK\x01\x02").unwrap()];
        assert!(matches!(check("zip", cut), Health::Damaged(_)));
        let r = repair("zip", cut);
        assert!(r[0].note.contains("3 intact"));
    }

    #[test]
    fn pdf_objstm_unpacked() {
        let inner =
            b"1 0 2 47 << /Type /Catalog /Pages 2 0 R >>     << /Type /Pages /Kids [] /Count 0 >>";
        let first = 9; // "1 0 2 47 " length
        let z = miniz_oxide::deflate::compress_to_vec_zlib(inner, 6);
        let mut d = b"%PDF-1.5\n5 0 obj\n".to_vec();
        d.extend_from_slice(
            format!(
                "<< /Type /ObjStm /N 2 /First {first} /Length {} /Filter /FlateDecode >>\nstream\n",
                z.len()
            )
            .as_bytes(),
        );
        d.extend_from_slice(&z);
        d.extend_from_slice(
            b"\nendstream\nendobj\n6 0 obj\n<< /Length 999 >>\nstream\ncut off her",
        );
        assert!(matches!(check("pdf", &d), Health::Damaged(_)));
        let r = repair("pdf", &d);
        assert_eq!(r.len(), 1, "repair produced nothing");
        let s = String::from_utf8_lossy(&r[0].data);
        assert!(s.contains("/Root 1 0 R"), "{}", r[0].note);
        assert!(r[0].note.contains("2 unpacked"));
        assert!(r[0].note.contains("1 object(s) cut off"));
        assert_eq!(check("pdf", &r[0].data), Health::Ok);
        // every xref entry points at the right object header
        let x = s.rfind("xref\n").unwrap();
        for (i, line) in s[x..].lines().skip(3).take(6).enumerate() {
            if line.ends_with(" n ") {
                let off: usize = line[..10].parse().unwrap();
                assert!(
                    s[off..].starts_with(&format!("{} 0 obj", i + 1)),
                    "entry {}",
                    i + 1
                );
            }
        }
    }

    #[test]
    fn pdf_lost_catalog_gets_new_page_tree() {
        let d = b"%PDF-1.7\n3 0 obj\n<< /Type /Page /MediaBox [0 0 10 10] >>\nendobj\n4 0 obj\n<< /Type /Page /MediaBox [0 0 10 10] >>\nendobj\n9 0 obj\n<< /Type /Cat";
        let r = repair("pdf", d);
        assert_eq!(r.len(), 1);
        let s = String::from_utf8_lossy(&r[0].data);
        assert!(s.contains("/Kids [3 0 R 4 0 R] /Count 2"), "{s}");
        assert!(s.contains("/Root 6 0 R"), "{s}");
        assert!(r[0].note.contains("2 surviving pages"));
        assert_eq!(check("pdf", &r[0].data), Health::Ok);
    }

    #[test]
    fn pdf_xref_rebuild() {
        let body = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n";
        let mut good = body.to_vec();
        let x = good.len();
        good.extend_from_slice(
            format!("xref\n0 3\ntrailer\n<< /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes(),
        );
        assert_eq!(check("pdf", &good), Health::Ok);
        let trunc = &good[..x];
        assert!(matches!(check("pdf", trunc), Health::Damaged(_)));
        let r = repair("pdf", trunc);
        assert!(r[0].note.contains("2 objects"));
        assert_eq!(check("pdf", &r[0].data), Health::Ok);
        let s = String::from_utf8_lossy(&r[0].data);
        assert!(s.contains("/Root 1 0 R"));
        assert!(s.contains(&format!("{:010} 00000 n", 9)));
    }
}
