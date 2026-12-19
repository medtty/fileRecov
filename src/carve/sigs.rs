//! File signatures for carving. Each signature knows its header and how to find its
//! own end by walking the format's structure (not just guessing a footer), which is
//! what keeps carved files intact and avoids cutting at embedded thumbnails.

use crate::reader::Reader;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub size: u64,
    pub ext: &'static str,
}

pub struct Sig {
    /// Name used with `--types`.
    pub id: &'static str,
    /// Extensions this signature can produce (also accepted by `--types`).
    pub exts: &'static [&'static str],
    pub desc: &'static str,
    pub magic: &'static [u8],
    pub magic_off: usize,
    /// Largest file accepted.
    pub max: u64,
    /// Cheap check on the first bytes (up to 64) after the magic matched.
    pub check: fn(&[u8]) -> bool,
    /// Returns the file's size by parsing it, starting at `start`, never past `limit`.
    pub carve: fn(&mut Reader, u64, u64) -> Option<Hit>,
}

impl Sig {
    pub fn matches(&self, b: &[u8]) -> bool {
        let o = self.magic_off;
        let m = self.magic;
        b.len() >= o + m.len() && &b[o..o + m.len()] == m && (self.check)(b)
    }
}

const MB: u64 = 1 << 20;
const GB: u64 = 1 << 30;

pub static SIGS: &[Sig] = &[
    Sig {
        id: "jpg",
        exts: &["jpg"],
        desc: "JPEG image",
        magic: &[0xFF, 0xD8, 0xFF],
        magic_off: 0,
        max: 128 * MB,
        check: jpeg_check,
        carve: jpeg,
    },
    Sig {
        id: "png",
        exts: &["png"],
        desc: "PNG image",
        magic: b"\x89PNG\r\n\x1a\n",
        magic_off: 0,
        max: 256 * MB,
        check: yes,
        carve: png,
    },
    Sig {
        id: "gif",
        exts: &["gif"],
        desc: "GIF image",
        magic: b"GIF8",
        magic_off: 0,
        max: 128 * MB,
        check: gif_check,
        carve: gif,
    },
    Sig {
        id: "bmp",
        exts: &["bmp"],
        desc: "BMP image",
        magic: b"BM",
        magic_off: 0,
        max: 512 * MB,
        check: bmp_check,
        carve: bmp,
    },
    Sig {
        id: "tif",
        exts: &["tif", "cr2", "nef", "arw", "dng", "pef", "srw"],
        desc: "TIFF / camera RAW (little-endian)",
        magic: b"II*\0",
        magic_off: 0,
        max: 512 * MB,
        check: yes,
        carve: tiff,
    },
    Sig {
        id: "tif",
        exts: &["tif", "nef", "dng"],
        desc: "TIFF / camera RAW (big-endian)",
        magic: b"MM\0*",
        magic_off: 0,
        max: 512 * MB,
        check: yes,
        carve: tiff,
    },
    Sig {
        id: "pdf",
        exts: &["pdf"],
        desc: "PDF document",
        magic: b"%PDF-",
        magic_off: 0,
        max: GB,
        check: pdf_check,
        carve: pdf,
    },
    Sig {
        id: "zip",
        exts: &[
            "zip", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "jar", "apk",
        ],
        desc: "ZIP and Office/OpenDocument files",
        magic: b"PK\x03\x04",
        magic_off: 0,
        max: 8 * GB,
        check: zip_check,
        carve: zip,
    },
    Sig {
        id: "ole",
        exts: &["doc", "xls", "ppt", "msg", "vsd", "ole"],
        desc: "Legacy Office (OLE2)",
        magic: &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
        magic_off: 0,
        max: 2 * GB,
        check: yes,
        carve: ole,
    },
    Sig {
        id: "7z",
        exts: &["7z"],
        desc: "7-Zip archive",
        magic: b"7z\xBC\xAF\x27\x1C",
        magic_off: 0,
        max: 64 * GB,
        check: yes,
        carve: sevenz,
    },
    Sig {
        id: "sqlite",
        exts: &["sqlite"],
        desc: "SQLite database",
        magic: b"SQLite format 3\0",
        magic_off: 0,
        max: 64 * GB,
        check: yes,
        carve: sqlite,
    },
    Sig {
        id: "mp4",
        exts: &["mp4", "mov", "m4a", "m4v", "3gp", "heic", "avif"],
        desc: "MP4 / QuickTime / HEIC",
        magic: b"ftyp",
        magic_off: 4,
        max: 256 * GB,
        check: mp4_check,
        carve: mp4,
    },
    Sig {
        id: "riff",
        exts: &["wav", "avi", "webp"],
        desc: "WAV / AVI / WebP",
        magic: b"RIFF",
        magic_off: 0,
        max: 64 * GB,
        check: riff_check,
        carve: riff,
    },
    Sig {
        id: "mp3",
        exts: &["mp3"],
        desc: "MP3 audio (with ID3 tag)",
        magic: b"ID3",
        magic_off: 0,
        max: 512 * MB,
        check: id3_check,
        carve: mp3,
    },
    Sig {
        id: "exe",
        exts: &["exe", "dll"],
        desc: "Windows executable",
        magic: b"MZ",
        magic_off: 0,
        max: 4 * GB,
        check: pe_check,
        carve: pe,
    },
];

fn yes(_: &[u8]) -> bool {
    true
}

fn le16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map(|x| u16::from_le_bytes([x[0], x[1]]))
        .unwrap_or(0)
}
fn le32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
        .unwrap_or(0)
}
fn be32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map(|x| u32::from_be_bytes(x.try_into().unwrap()))
        .unwrap_or(0)
}

// ---- JPEG ----------------------------------------------------------------------------

fn jpeg_check(b: &[u8]) -> bool {
    matches!(b.get(3), Some(0xE0..=0xEF | 0xDB | 0xC4 | 0xC0 | 0xFE))
}

fn jpeg(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let mut p = s + 2;
    loop {
        if p + 4 > lim {
            return None;
        }
        if r.u8(p)? != 0xFF {
            return None;
        }
        let mut m = r.u8(p + 1)?;
        while m == 0xFF {
            p += 1;
            if p + 2 > lim {
                return None;
            }
            m = r.u8(p + 1)?;
        }
        match m {
            0xD9 => {
                return Some(Hit {
                    size: p + 2 - s,
                    ext: "jpg",
                })
            }
            0xD0..=0xD7 | 0x01 => {
                p += 2;
                continue;
            }
            0x00 => return None,
            _ => {}
        }
        let len = r.u16be(p + 2)? as u64;
        if len < 2 {
            return None;
        }
        p += 2 + len;
        if m == 0xDA {
            // Entropy-coded scan data runs until a real marker.
            loop {
                let q = r.find(p, lim, &[0xFF])?;
                match r.u8(q + 1)? {
                    0x00 | 0xD0..=0xD7 => p = q + 2,
                    0xFF => p = q + 1,
                    _ => {
                        p = q;
                        break;
                    }
                }
            }
        }
    }
}

// ---- PNG / GIF / BMP -------------------------------------------------------------------

fn png(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let mut p = s + 8;
    let mut first = true;
    loop {
        let len = r.u32be(p)? as u64;
        let ty: [u8; 4] = r.arr(p + 4)?;
        if !ty.iter().all(|c| c.is_ascii_alphabetic()) || len > 0x7FFF_FFFF {
            return None;
        }
        if first && &ty != b"IHDR" {
            return None;
        }
        first = false;
        p += 12 + len;
        if p > lim {
            return None;
        }
        if &ty == b"IEND" {
            return Some(Hit {
                size: p - s,
                ext: "png",
            });
        }
    }
}

fn gif_check(b: &[u8]) -> bool {
    matches!(b.get(4..6), Some(b"7a") | Some(b"9a"))
}

fn skip_sub_blocks(r: &mut Reader, mut p: u64, lim: u64) -> Option<u64> {
    loop {
        let n = r.u8(p)? as u64;
        p += 1 + n;
        if n == 0 {
            return Some(p);
        }
        if p > lim {
            return None;
        }
    }
}

fn gif(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let flags = r.u8(s + 10)?;
    let mut p = s + 13;
    if flags & 0x80 != 0 {
        p += 3u64 << ((flags & 7) + 1);
    }
    loop {
        if p >= lim {
            return None;
        }
        match r.u8(p)? {
            0x3B => {
                return Some(Hit {
                    size: p + 1 - s,
                    ext: "gif",
                })
            }
            0x21 => p = skip_sub_blocks(r, p + 2, lim)?,
            0x2C => {
                let f = r.u8(p + 9)?;
                p += 10;
                if f & 0x80 != 0 {
                    p += 3u64 << ((f & 7) + 1);
                }
                p = skip_sub_blocks(r, p + 1, lim)?;
            }
            _ => return None,
        }
    }
}

fn bmp_check(b: &[u8]) -> bool {
    let size = le32(b, 2);
    let off = le32(b, 10);
    b.len() >= 18
        && size >= 26
        && b[6..10] == [0, 0, 0, 0]
        && off >= 26
        && off < size
        && matches!(le32(b, 14), 12 | 40 | 52 | 56 | 64 | 108 | 124)
}

fn bmp(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let size = r.u32le(s + 2)? as u64;
    (s + size <= lim).then_some(Hit { size, ext: "bmp" })
}

// ---- TIFF and TIFF-based camera RAW ----------------------------------------------------

fn t16(r: &mut Reader, le: bool, o: u64) -> Option<u16> {
    if le {
        r.u16le(o)
    } else {
        r.u16be(o)
    }
}
fn t32(r: &mut Reader, le: bool, o: u64) -> Option<u32> {
    if le {
        r.u32le(o)
    } else {
        r.u32be(o)
    }
}

fn tiff_values(r: &mut Reader, le: bool, tsz: u64, cnt: u64, at: u64) -> Vec<u64> {
    (0..cnt.min(65536))
        .map_while(|k| match tsz {
            2 => t16(r, le, at + 2 * k).map(u64::from),
            4 => t32(r, le, at + 4 * k).map(u64::from),
            _ => None,
        })
        .collect()
}

fn tiff(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let le = r.u8(s)? == b'I';
    let first = t32(r, le, s + 4)? as u64;
    if first < 8 || s + first >= lim {
        return None;
    }
    let mut ext = if r.get(s + 8, 2)? == b"CR" {
        "cr2"
    } else {
        "tif"
    };
    let mut end = s + 8;
    let mut stack = vec![first];
    let mut visited = 0;
    let mut make = Vec::new();
    let mut dng = false;
    while let Some(ifd) = stack.pop() {
        visited += 1;
        if visited > 64 {
            break;
        }
        let base = s + ifd;
        let n = t16(r, le, base)? as u64;
        if n == 0 || n > 1000 {
            if visited == 1 {
                return None;
            }
            continue;
        }
        end = end.max(base + 2 + 12 * n + 4);
        let (mut so, mut sc, mut to, mut tc) = (vec![], vec![], vec![], vec![]);
        let (mut jo, mut jl) = (0u64, 0u64);
        for i in 0..n {
            let e = base + 2 + 12 * i;
            let tag = t16(r, le, e)?;
            let typ = t16(r, le, e + 2)?;
            let cnt = t32(r, le, e + 4)? as u64;
            let tsz: u64 = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            let bytes = tsz.saturating_mul(cnt);
            let at = if bytes <= 4 {
                e + 8
            } else {
                let o = t32(r, le, e + 8)? as u64;
                if bytes < 64 * MB {
                    end = end.max(s + o + bytes);
                }
                s + o
            };
            match tag {
                273 => so = tiff_values(r, le, tsz, cnt, at),
                279 => sc = tiff_values(r, le, tsz, cnt, at),
                324 => to = tiff_values(r, le, tsz, cnt, at),
                325 => tc = tiff_values(r, le, tsz, cnt, at),
                513 => jo = tiff_values(r, le, tsz, 1, at).first().copied().unwrap_or(0),
                514 => jl = tiff_values(r, le, tsz, 1, at).first().copied().unwrap_or(0),
                330 | 34665 | 34853 => {
                    for v in tiff_values(r, le, tsz.max(4), cnt, at) {
                        if v >= 8 && s + v < lim {
                            stack.push(v);
                        }
                    }
                }
                50706 => dng = true,
                271 if typ == 2 => {
                    make = r
                        .get(at, cnt.min(32) as usize)
                        .map(|b| b.to_vec())
                        .unwrap_or_default()
                }
                _ => {}
            }
        }
        for (o, c) in so.iter().zip(&sc).chain(to.iter().zip(&tc)) {
            end = end.max(s + o + c);
        }
        if jo > 0 && jl > 0 {
            end = end.max(s + jo + jl);
        }
        let next = t32(r, le, base + 2 + 12 * n)? as u64;
        if next >= 8 && s + next < lim {
            stack.push(next);
        }
    }
    let make = String::from_utf8_lossy(&make).to_ascii_uppercase();
    if dng {
        ext = "dng";
    } else if make.starts_with("NIKON") {
        ext = "nef";
    } else if make.starts_with("SONY") {
        ext = "arw";
    } else if make.starts_with("PENTAX") || make.starts_with("RICOH") {
        ext = "pef";
    } else if make.starts_with("SAMSUNG") {
        ext = "srw";
    }
    let size = end - s;
    (end <= lim && size >= 256).then_some(Hit { size, ext })
}

// ---- PDF -----------------------------------------------------------------------------

fn pdf_check(b: &[u8]) -> bool {
    matches!(b.get(5), Some(b'1' | b'2'))
}

fn pdf(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let mut p = s + 8;
    let mut last = None;
    while let Some(e) = r.find(p, lim, b"%%EOF") {
        let mut end = e + 5;
        for _ in 0..2 {
            match r.u8(end) {
                Some(b'\r' | b'\n') if end < lim => end += 1,
                _ => break,
            }
        }
        last = Some(end);
        // Incremental updates append more objects after %%EOF; keep going if so.
        let look = (end + 65536).min(lim);
        if r.find(end, look, b"%PDF-").is_some() {
            break;
        }
        if r.find(end, look, b" obj").is_some() || r.find(end, look, b"xref").is_some() {
            p = end;
            continue;
        }
        break;
    }
    last.map(|e| Hit {
        size: e - s,
        ext: "pdf",
    })
}

// ---- ZIP family ----------------------------------------------------------------------

fn zip_check(b: &[u8]) -> bool {
    b.len() >= 30
        && le16(b, 4) <= 63
        && matches!(
            le16(b, 8),
            0 | 1 | 6 | 8 | 9 | 12 | 14 | 19 | 93 | 95 | 96 | 97 | 98 | 99
        )
        && (1..=1024).contains(&le16(b, 26))
}

fn zip_classify(name: &[u8], ext: &mut &'static str) {
    if *ext != "zip" && *ext != "jar" {
        return;
    }
    *ext = if name.starts_with(b"word/") {
        "docx"
    } else if name.starts_with(b"xl/") {
        "xlsx"
    } else if name.starts_with(b"ppt/") {
        "pptx"
    } else if name == b"AndroidManifest.xml" {
        "apk"
    } else if name == b"META-INF/MANIFEST.MF" {
        "jar"
    } else {
        ext
    };
}

fn zip(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let mut p = s;
    let mut ext: &'static str = "zip";
    let mut first = true;
    loop {
        if p + 4 > lim {
            return None;
        }
        match r.u32le(p)? {
            0x0403_4b50 => {
                let flags = r.u16le(p + 6)?;
                let csize = r.u32le(p + 18)? as u64;
                let nlen = r.u16le(p + 26)? as u64;
                let xlen = r.u16le(p + 28)? as u64;
                let data = p + 30 + nlen + xlen;
                if first {
                    first = false;
                    let name = r.get(p + 30, nlen.min(64) as usize)?.to_vec();
                    if name == b"mimetype" {
                        let m = r
                            .get(data, csize.min(64) as usize)
                            .map(|b| b.to_vec())
                            .unwrap_or_default();
                        let m = String::from_utf8_lossy(&m);
                        ext = if m.starts_with("application/vnd.oasis.opendocument.text") {
                            "odt"
                        } else if m.starts_with("application/vnd.oasis.opendocument.spreadsheet") {
                            "ods"
                        } else if m.starts_with("application/vnd.oasis.opendocument.presentation") {
                            "odp"
                        } else if m.starts_with("application/epub+zip") {
                            "epub"
                        } else {
                            "zip"
                        };
                    }
                }
                if flags & 8 != 0 || csize == 0xFFFF_FFFF {
                    // Size unknown here (data descriptor): find the next header.
                    let mut q = data;
                    loop {
                        let k = r.find(q, lim, b"PK")?;
                        let t = r.u16le(k + 2)?;
                        if t == 0x0403 || t == 0x0201 {
                            p = k;
                            break;
                        }
                        q = k + 1;
                    }
                } else {
                    p = data + csize;
                }
            }
            0x0807_4b50 => p += 16,
            0x0201_4b50 => {
                let n = r.u16le(p + 28)? as u64;
                let x = r.u16le(p + 30)? as u64;
                let c = r.u16le(p + 32)? as u64;
                let name = r.get(p + 46, n.min(64) as usize)?.to_vec();
                zip_classify(&name, &mut ext);
                p += 46 + n + x + c;
            }
            0x0606_4b50 => p += 12 + r.u64le(p + 4)?,
            0x0706_4b50 => p += 20,
            0x0605_4b50 => {
                let end = p + 22 + r.u16le(p + 20)? as u64;
                return (end <= lim).then_some(Hit { size: end - s, ext });
            }
            _ => return None,
        }
    }
}

// ---- OLE2 (legacy Office) ------------------------------------------------------------

fn ole(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let shift = r.u16le(s + 30)?;
    if shift != 9 && shift != 12 {
        return None;
    }
    let ss = 1u64 << shift;
    let nfat = r.u32le(s + 44)? as u64;
    if nfat == 0 || nfat > (1 << 20) {
        return None;
    }
    let first_dir = r.u32le(s + 48)?;
    let mut fat_secs = Vec::new();
    for i in 0..nfat.min(109) {
        fat_secs.push(r.u32le(s + 76 + 4 * i)?);
    }
    let mut difat = r.u32le(s + 68)?;
    let mut guard = 0;
    while (fat_secs.len() as u64) < nfat && difat < 0xFFFF_FFFA && guard < 10_000 {
        guard += 1;
        let base = s + (difat as u64 + 1) * ss;
        for k in 0..(ss / 4 - 1) {
            if fat_secs.len() as u64 >= nfat {
                break;
            }
            fat_secs.push(r.u32le(base + 4 * k)?);
        }
        difat = r.u32le(base + ss - 4)?;
    }
    let per = ss / 4;
    let mut fat: Vec<u32> = Vec::new();
    for &fs in &fat_secs {
        let base = s + (fs as u64 + 1) * ss;
        if base + ss > lim {
            return None;
        }
        for k in 0..per {
            fat.push(r.u32le(base + 4 * k)?);
        }
    }
    let last = fat.iter().rposition(|&e| e != 0xFFFF_FFFF)? as u64;
    let size = (last + 2) * ss;
    if s + size > lim {
        return None;
    }
    // Name the type from directory entries.
    let mut ext = "ole";
    let mut d = first_dir;
    let mut hops = 0;
    'dir: while (d as usize) < fat.len() && hops < 32 {
        hops += 1;
        let base = s + (d as u64 + 1) * ss;
        for e in 0..(ss / 128) {
            let off = base + e * 128;
            let nl = (r.u16le(off + 64)? as usize).min(64);
            let raw = r.get(off, nl)?.to_vec();
            let name: String = char::decode_utf16(
                raw.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]])),
            )
            .map(|c| c.unwrap_or('?'))
            .collect::<String>()
            .trim_end_matches('\0')
            .to_string();
            let found = match name.as_str() {
                "WordDocument" => "doc",
                "Workbook" | "Book" => "xls",
                "PowerPoint Document" => "ppt",
                "VisioDocument" => "vsd",
                n if n.starts_with("__substg1.0_") => "msg",
                _ => "",
            };
            if !found.is_empty() {
                ext = found;
                break 'dir;
            }
        }
        d = fat[d as usize];
    }
    Some(Hit { size, ext })
}

// ---- archives / databases ------------------------------------------------------------

fn sevenz(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    if r.u8(s + 6)? != 0 {
        return None;
    }
    let off = r.u64le(s + 12)?;
    let len = r.u64le(s + 20)?;
    if len == 0 {
        return None;
    }
    let size = 32u64.checked_add(off)?.checked_add(len)?;
    (s.checked_add(size)? <= lim).then_some(Hit { size, ext: "7z" })
}

fn sqlite(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let ps = r.u16be(s + 16)?;
    let page = if ps == 1 { 65536 } else { ps as u64 };
    if page < 512 || !page.is_power_of_two() {
        return None;
    }
    let count = r.u32be(s + 28)? as u64;
    // The page count is only trustworthy when "version-valid-for" matches the change counter.
    if count == 0 || r.u32be(s + 24)? != r.u32be(s + 92)? {
        return None;
    }
    let size = page * count;
    (s + size <= lim).then_some(Hit {
        size,
        ext: "sqlite",
    })
}

// ---- MP4 / QuickTime / HEIC ------------------------------------------------------------

fn mp4_check(b: &[u8]) -> bool {
    b.len() >= 12
        && (8..=512).contains(&be32(b, 0))
        && b[8..12]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b' ')
}

const MP4_TOP: &[&[u8; 4]] = &[
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"uuid", b"pnot", b"meta", b"moof",
    b"mfra", b"styp", b"sidx", b"pdin", b"prft", b"emsg", b"ssix", b"junk", b"idat", b"iinf",
];

fn mp4(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let brand: [u8; 4] = r.arr(s + 8)?;
    let mut p = s;
    let (mut moov, mut meta, mut mdat) = (false, false, false);
    while p + 8 <= lim {
        let sz = r.u32be(p)? as u64;
        let ty: [u8; 4] = r.arr(p + 4)?;
        if !MP4_TOP.contains(&&ty) {
            break;
        }
        let size = match sz {
            1 => r.u64be(p + 8)?,
            0 => return None, // "extends to end of file": size unknown
            n => n,
        };
        if size < 8 {
            break;
        }
        match &ty {
            b"moov" | b"moof" => moov = true,
            b"meta" => meta = true,
            b"mdat" => mdat = true,
            _ => {}
        }
        p = p.checked_add(size)?;
    }
    let ext = mp4_ext(&brand);
    let complete = moov || (meta && mdat);
    (p <= lim && complete && p - s > 16).then_some(Hit { size: p - s, ext })
}

/// File extension for an `ftyp` major brand.
pub(crate) fn mp4_ext(brand: &[u8; 4]) -> &'static str {
    match brand {
        b"qt  " => "mov",
        b"heic" | b"heix" | b"mif1" | b"msf1" | b"hevc" => "heic",
        b"avif" | b"avis" => "avif",
        b"M4A " | b"M4B " => "m4a",
        b"M4V " => "m4v",
        [b'3', b'g', ..] => "3gp",
        _ => "mp4",
    }
}

// ---- RIFF ----------------------------------------------------------------------------

fn riff_check(b: &[u8]) -> bool {
    matches!(b.get(8..12), Some(b"WAVE") | Some(b"AVI ") | Some(b"WEBP"))
}

fn riff(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let form: [u8; 4] = r.arr(s + 8)?;
    let ext = match &form {
        b"WAVE" => "wav",
        b"AVI " => "avi",
        b"WEBP" => "webp",
        _ => return None,
    };
    let mut end = s + 8 + r.u32le(s + 4)? as u64;
    if end - s <= 12 || end > lim {
        return None;
    }
    // OpenDML AVI larger than 1 GiB continues in "RIFF....AVIX" chunks.
    while ext == "avi" && r.get(end, 4) == Some(b"RIFF") && r.get(end + 8, 4) == Some(b"AVIX") {
        let next = end + 8 + r.u32le(end + 4)? as u64;
        if next > lim {
            break;
        }
        end = next;
    }
    Some(Hit { size: end - s, ext })
}

// ---- MP3 -----------------------------------------------------------------------------

fn id3_check(b: &[u8]) -> bool {
    b.len() >= 10
        && (2..=4).contains(&b[3])
        && b[5] & 0x0F == 0
        && b[6..10].iter().all(|x| x & 0x80 == 0)
}

fn mp3_frame_len(h: u32) -> Option<u64> {
    if h >> 21 != 0x7FF {
        return None;
    }
    let ver = (h >> 19) & 3;
    let layer = (h >> 17) & 3;
    let br = ((h >> 12) & 15) as usize;
    let sr = ((h >> 10) & 3) as usize;
    let pad = ((h >> 9) & 1) as u64;
    if ver == 1 || layer != 1 || br == 0 || br == 15 || sr == 3 {
        return None;
    }
    const B1: [u64; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const B2: [u64; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    const SR: [[u64; 3]; 4] = [
        [11025, 12000, 8000],
        [0, 0, 0],
        [22050, 24000, 16000],
        [44100, 48000, 32000],
    ];
    let rate = SR[ver as usize][sr];
    let (kbps, coef) = if ver == 3 {
        (B1[br], 144)
    } else {
        (B2[br], 72)
    };
    Some(coef * kbps * 1000 / rate + pad)
}

fn mp3(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let h: [u8; 10] = r.arr(s)?;
    let tag = ((h[6] as u64) << 21) | ((h[7] as u64) << 14) | ((h[8] as u64) << 7) | h[9] as u64;
    let mut p = s + 10 + tag + if h[5] & 0x10 != 0 { 10 } else { 0 };
    let mut zeros = 0;
    while zeros < 4096 && r.u8(p)? == 0 {
        p += 1;
        zeros += 1;
    }
    let mut frames = 0u32;
    while p + 4 <= lim {
        match mp3_frame_len(r.u32be(p)?) {
            Some(n) if p + n <= lim => {
                p += n;
                frames += 1;
            }
            _ => break,
        }
    }
    if frames < 4 {
        return None;
    }
    if p + 128 <= lim && r.get(p, 3) == Some(b"TAG") {
        p += 128;
    }
    Some(Hit {
        size: p - s,
        ext: "mp3",
    })
}

// ---- PE executables ------------------------------------------------------------------

fn pe_check(b: &[u8]) -> bool {
    b.len() >= 64 && (0x40..0x1000).contains(&le32(b, 0x3C))
}

fn pe(r: &mut Reader, s: u64, lim: u64) -> Option<Hit> {
    let pe = s + r.u32le(s + 0x3C)? as u64;
    if r.get(pe, 4)? != b"PE\0\0" {
        return None;
    }
    let nsec = r.u16le(pe + 6)? as u64;
    let optsz = r.u16le(pe + 20)? as u64;
    let chars = r.u16le(pe + 22)?;
    if nsec == 0 || nsec > 96 || optsz < 96 {
        return None;
    }
    let opt = pe + 24;
    let dd = match r.u16le(opt)? {
        0x10b => opt + 96,
        0x20b => opt + 112,
        _ => return None,
    };
    let nrva = r.u32le(dd - 4)? as u64;
    let mut end = r.u32le(opt + 60)? as u64; // SizeOfHeaders
    let st = opt + optsz;
    for i in 0..nsec {
        let e = st + 40 * i;
        let raw_size = r.u32le(e + 16)? as u64;
        let raw_ptr = r.u32le(e + 20)? as u64;
        if raw_size > 0 {
            end = end.max(raw_ptr + raw_size);
        }
    }
    // Authenticode signature sits after the last section; its offset is a file offset.
    if nrva > 4 {
        let co = r.u32le(dd + 32)? as u64;
        let cs = r.u32le(dd + 36)? as u64;
        if co > 0 && cs > 0 && cs < 16 * MB {
            end = end.max(co + cs);
        }
    }
    if end < 512 || s + end > lim {
        return None;
    }
    Some(Hit {
        size: end,
        ext: if chars & 0x2000 != 0 { "dll" } else { "exe" },
    })
}
