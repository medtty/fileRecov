//! Names for carved files. The old name is lost, but many files say what they are: a photo
//! when and with which camera it was taken, a document its title, a song its artist.
//! Only a few small parts of the file are read.

use super::Found;
use crate::device::{read_exact_at, Source};
use crate::util::{fmt_unix, sanitize, unix_time};

/// What a file says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct About {
    /// Safe as part of a file name; empty if there is only a date.
    pub name: String,
    /// When it was taken or last saved.
    pub when: Option<i64>,
    /// `when` is UTC, not the unknown local time of a camera or program.
    pub utc: bool,
}

impl About {
    /// The file's "modified" time, if it is known exactly.
    pub fn mtime(&self) -> Option<i64> {
        self.when.filter(|_| self.utc)
    }
}

/// Characters of the file's own text that go into a name.
const MAX_NAME: usize = 60;
/// Most that is read at once.
const PART: u64 = 1 << 20;

/// File name for a carved file. The offset keeps names unique and the same on every scan.
pub fn file_name(f: &Found, about: Option<&About>) -> String {
    match about.map(|a| a.name.as_str()) {
        Some(n) if !n.is_empty() => format!("{n}_{:012x}.{}", f.offset, f.ext),
        _ => format!("{:012x}.{}", f.offset, f.ext),
    }
}

/// Look into a carved file for its date, camera, title or artist.
pub fn about(src: &dyn Source, f: &Found) -> Option<About> {
    let file = File {
        src,
        pieces: f.pieces(),
        size: f.size,
    };
    let (text, when, dated) = match f.ext {
        "jpg" => photo(jpeg_exif(&file)?),
        "tif" | "cr2" | "nef" | "arw" | "dng" | "pef" | "srw" => photo(exif(&file, 0)?),
        "heic" | "avif" => photo(heic_exif(&file)?),
        "mp4" | "mov" | "m4v" | "3gp" | "m4a" => movie(&file)?,
        "mp3" => (id3(&file)?, None, false),
        "pdf" => pdf(&file)?,
        "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "epub" => zipped(&file)?,
        "doc" | "xls" | "ppt" => ole(&file)?,
        "exe" | "dll" => (exe(&file)?, None, false),
        _ => return None,
    };
    // from the 1980s to 2100
    let when = when.filter(|t| (315_532_800..4_102_444_800).contains(t));
    let mut parts = Vec::new();
    if let Some(t) = when.filter(|_| dated) {
        parts.push(fmt_unix(t).replace(':', "-").replace(' ', "_"));
    }
    parts.extend(clean(&text));
    let name = parts.join("_");
    let utc = matches!(
        f.ext,
        "mp4" | "mov" | "m4v" | "3gp" | "m4a" | "docx" | "xlsx" | "pptx" | "doc" | "xls" | "ppt"
    );
    (!name.is_empty() || when.is_some()).then_some(About { name, when, utc })
}

/// Text from a file as part of a name, if there is something readable in it.
fn clean(text: &str) -> Option<String> {
    // also drops the invisible characters that turn the reading direction around
    let bad = |c: char| {
        matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}')
            || matches!(c, '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFFD}')
    };
    let s: String = text.chars().filter(|&c| !bad(c)).collect();
    let words: Vec<&str> = s
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect();
    let s: String = words.join(" ").chars().take(MAX_NAME).collect();
    let s = s.trim_matches(['.', ' ', '-']);
    s.chars()
        .any(char::is_alphanumeric)
        .then(|| sanitize(s).trim().to_string())
}

/// A carved file, its pieces joined.
struct File<'a> {
    src: &'a dyn Source,
    pieces: Vec<(u64, u64)>,
    size: u64,
}

impl File<'_> {
    /// Up to `len` bytes at `off`: less at the end of the file, None if unreadable.
    fn read(&self, off: u64, len: u64) -> Option<Vec<u8>> {
        let n = len.min(PART).min(self.size.checked_sub(off)?);
        let mut out = vec![0u8; n as usize];
        let (mut skip, mut at) = (off, 0);
        for &(start, len) in &self.pieces {
            if skip >= len {
                skip -= len;
                continue;
            }
            let k = ((len - skip) as usize).min(out.len() - at);
            read_exact_at(self.src, start + skip, &mut out[at..at + k]).ok()?;
            at += k;
            skip = 0;
            if at == out.len() {
                break;
            }
        }
        (at == out.len()).then_some(out)
    }

    fn exact(&self, off: u64, len: u64) -> Option<Vec<u8>> {
        self.read(off, len).filter(|b| b.len() as u64 == len)
    }
}

fn be32(b: &[u8], o: usize) -> Option<u64> {
    let b = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_be_bytes(b.try_into().ok()?) as u64)
}

fn le32(b: &[u8], o: usize) -> Option<u64> {
    let b = b.get(o..o.checked_add(4)?)?;
    Some(u32::from_le_bytes(b.try_into().ok()?) as u64)
}

fn le16(b: &[u8], o: usize) -> Option<u64> {
    let b = b.get(o..o.checked_add(2)?)?;
    Some(u16::from_le_bytes(b.try_into().ok()?) as u64)
}

fn utf16(b: &[u8], big: bool) -> String {
    let unit = |c: &[u8; 2]| match big {
        true => u16::from_be_bytes(*c),
        false => u16::from_le_bytes(*c),
    };
    let u: Vec<u16> = b.as_chunks::<2>().0.iter().map(unit).collect();
    String::from_utf16_lossy(&u)
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// `2024:07:14 18:32:05`, `2024-07-14T18:32:05Z`, `20240714183205+02'00'`.
fn date(s: &str) -> Option<i64> {
    let d: Vec<u32> = s
        .chars()
        .filter(|c| !matches!(c, ':' | '-' | ' ' | 'T'))
        .map_while(|c| c.to_digit(10))
        .take(14)
        .collect();
    if d.len() < 8 {
        return None;
    }
    let two = |i: usize| d.get(i..i + 2).map_or(0, |d| d[0] * 10 + d[1]);
    let year = (two(0) * 100 + two(2)) as i64;
    unix_time(year, two(4), two(6), two(8), two(10), two(12))
}

/// Text for the name, date, and whether the date goes into the name too.
type Parts = (String, Option<i64>, bool);

// ---- photos ---------------------------------------------------------------------------

#[derive(Default)]
struct Exif {
    make: String,
    model: String,
    when: Option<i64>,
}

fn photo(e: Exif) -> Parts {
    let model = e.model.trim();
    let brand = e.make.split_whitespace().next().unwrap_or("");
    // "Canon" "Canon EOS R6", but "samsung" "SM-S911B"
    let named = model.to_lowercase().contains(&brand.to_lowercase());
    let text = if named || model.is_empty() {
        model.to_string()
    } else {
        format!("{brand} {model}")
    };
    (text, e.when, true)
}

/// The TIFF structure at `base`; the places in it count from there.
fn exif(f: &File, base: u64) -> Option<Exif> {
    let head = f.exact(base, 8)?;
    let big = match &head[..4] {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => return None,
    };
    let num = |b: &[u8]| -> u64 {
        let add = |n: u64, &c: &u8| n << 8 | c as u64;
        match big {
            true => b.iter().fold(0, add),
            false => b.iter().rev().fold(0, add),
        }
    };
    // tag, text, and the number in place of it
    let fields = |at: u64| -> Option<Vec<(u64, u64, String)>> {
        let n = num(&f.exact(base + at, 2)?).min(512);
        let b = f.read(base + at + 2, n * 12)?;
        let field = |e: &[u8; 12]| {
            let (count, value) = (num(&e[4..8]), num(&e[8..12]));
            let mut text = String::new();
            if num(&e[2..4]) == 2 && count <= 256 {
                let b = match count {
                    0..=4 => Some(e[8..8 + count as usize].to_vec()),
                    _ => f.exact(base + value, count),
                };
                let b = b.unwrap_or_default();
                let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                text = String::from_utf8_lossy(&b[..end]).trim().to_string();
            }
            (num(&e[..2]), value, text)
        };
        Some(b.as_chunks::<12>().0.iter().map(field).collect())
    };
    let mut e = Exif::default();
    let mut more = None;
    for (tag, value, text) in fields(num(&head[4..8]))? {
        match tag {
            0x10F => e.make = text,
            0x110 => e.model = text,
            0x132 => e.when = date(&text),
            0x8769 => more = Some(value),
            _ => {}
        }
    }
    for (tag, _, text) in more.and_then(fields).unwrap_or_default() {
        if tag == 0x9003 {
            e.when = date(&text).or(e.when);
        }
    }
    Some(e)
}

fn jpeg_exif(f: &File) -> Option<Exif> {
    let mut at = 2;
    // the EXIF data is the first or second segment
    for _ in 0..8 {
        let h = f.exact(at, 10)?;
        if h[0] != 0xFF || matches!(h[1], 0xDA | 0xD9) {
            return None;
        }
        if h[1] == 0xE1 && &h[4..] == b"Exif\0\0" {
            return exif(f, at + 10);
        }
        at += 2 + u16::from_be_bytes([h[2], h[3]]) as u64;
    }
    None
}

fn heic_exif(f: &File) -> Option<Exif> {
    // not worth following the item tables: there is only one such place
    let b = f.read(0, PART)?;
    memchr::memmem::find_iter(&b, b"Exif\0\0")
        .filter(|&i| matches!(b.get(i + 6..i + 10), Some(b"MM\0*" | b"II*\0")))
        .find_map(|i| exif(f, i as u64 + 6))
}

// ---- video and music ------------------------------------------------------------------

/// The box of this type in `[at, end)`: where its content starts and ends.
fn mp4_box(f: &File, mut at: u64, end: u64, want: &[u8; 4]) -> Option<(u64, u64)> {
    for _ in 0..512 {
        let h = f.exact(at, 8).filter(|_| at + 8 <= end)?;
        let (head, len) = match be32(&h, 0)? {
            0 => (8, end - at),
            1 => {
                let long = f.exact(at + 8, 8)?;
                (16, be32(&long, 0)? << 32 | be32(&long, 4)?)
            }
            n => (8, n),
        };
        let next = at.checked_add(len).filter(|&n| len >= head && n <= end)?;
        if &h[4..8] == want {
            return Some((at + head, next));
        }
        at = next;
    }
    None
}

fn movie(f: &File) -> Option<Parts> {
    let (moov, end) = mp4_box(f, 0, f.size, b"moov")?;
    let when = mp4_box(f, moov, end, b"mvhd").and_then(|(at, _)| {
        let b = f.exact(at, 12)?;
        let secs = match b[0] {
            0 => be32(&b, 4)?,
            _ => be32(&b, 4)? << 32 | be32(&b, 8)?,
        };
        // counted from 1904; often left at zero, which is no date
        i64::try_from(secs).ok()?.checked_sub(2_082_844_800)
    });
    let tag = |name: &[u8; 4]| -> Option<String> {
        let (udta, end) = mp4_box(f, moov, end, b"udta")?;
        let (meta, end) = mp4_box(f, udta, end, b"meta")?;
        let (ilst, end) = mp4_box(f, meta + 4, end, b"ilst")?;
        let (item, end) = mp4_box(f, ilst, end, name)?;
        let (data, end) = mp4_box(f, item, end, b"data")?;
        let b = f.read(data + 8, end.checked_sub(data + 8)?.min(1024))?;
        Some(String::from_utf8_lossy(&b).into_owned())
    };
    let title = song(tag(b"\xA9ART"), tag(b"\xA9nam"));
    // the date of a song is only when it was converted
    let dated = title.is_empty();
    Some((title, when, dated))
}

fn song(artist: Option<String>, title: Option<String>) -> String {
    let some = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
    match (some(artist), some(title)) {
        (Some(a), Some(t)) => format!("{} - {}", a.trim(), t.trim()),
        (a, t) => a.or(t).unwrap_or_default(),
    }
}

/// Artist and title from an ID3v2 tag.
fn id3(f: &File) -> Option<String> {
    let h = f.exact(0, 10)?;
    let syncsafe = |b: &[u8]| b.iter().fold(0u64, |n, &c| n << 7 | (c & 0x7F) as u64);
    let version = h[3];
    // the text comes before the pictures
    let b = f.read(10, syncsafe(&h[6..10]).min(256 << 10))?;
    let (id, head) = if version == 2 { (3, 6) } else { (4, 10) };
    let (mut artist, mut title) = (None, None);
    let mut at = 0;
    while let Some(e) = b.get(at..at + head).filter(|e| e[0] != 0) {
        let len = match version {
            2 => (e[3] as u64) << 16 | (e[4] as u64) << 8 | e[5] as u64,
            4 => syncsafe(&e[4..8]),
            _ => be32(e, 4)?,
        } as usize;
        let Some(text) = b.get(at + head..at + head + len) else {
            break;
        };
        match &e[..id] {
            b"TPE1" | b"TP1" => artist = id3_text(text),
            b"TIT2" | b"TT2" => title = id3_text(text),
            _ => {}
        }
        at += head + len;
    }
    Some(song(artist, title))
}

fn id3_text(b: &[u8]) -> Option<String> {
    let (&enc, b) = b.split_first()?;
    let s = match (enc, b) {
        (1, [0xFF, 0xFE, b @ ..]) => utf16(b, false),
        (1, [0xFE, 0xFF, b @ ..]) | (2, b) => utf16(b, true),
        (3, b) => String::from_utf8_lossy(b).into_owned(),
        (_, b) => latin1(b),
    };
    // several values are separated by zeros
    s.split('\0').next().map(str::to_string)
}

// ---- documents ------------------------------------------------------------------------

/// A title that says something, without what programs add to it.
fn title(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix("Microsoft Word - ").unwrap_or(s);
    let s = s.strip_prefix("Microsoft PowerPoint - ").unwrap_or(s);
    let dull = ["untitled", "powerpoint presentation", "document", "title"];
    if dull.contains(&s.to_lowercase().as_str()) {
        return String::new();
    }
    // often the file's old name
    match s.rsplit_once('.') {
        Some((stem, e)) if crate::carve::SIGS.iter().any(|s| s.exts.contains(&e)) => stem.into(),
        _ => s.into(),
    }
}

/// The date goes into the name only without a title.
fn document(text: &str, when: Option<i64>) -> Parts {
    let t = title(text);
    let dated = clean(&t).is_none();
    (t, when, dated)
}

/// The document information is near the start or the end, unless it is packed.
fn pdf(f: &File) -> Option<Parts> {
    const LOOK: u64 = 256 << 10;
    let tail = f.read(f.size.saturating_sub(LOOK), LOOK)?;
    if memchr::memmem::find(&tail, b"/Encrypt").is_some() {
        return None;
    }
    let head = match f.size > LOOK {
        true => f.read(0, LOOK)?,
        false => Vec::new(),
    };
    // the newest version of it is the last
    for b in [&tail, &head] {
        for key in [&b"/Title"[..], b"/CreationDate"] {
            for i in memchr::memmem::rfind_iter(b, key).take(64) {
                if let Some((t, d)) = pdf_info(b, i) {
                    return Some(document(&t, d));
                }
            }
        }
    }
    let xmp = [&tail, &head]
        .into_iter()
        .find_map(|b| xml_text(&String::from_utf8_lossy(b), "dc:title"));
    Some(document(&xmp?, None))
}

/// Title and date of the dictionary around `i`, if it is the document information (and not
/// a bookmark).
fn pdf_info(b: &[u8], i: usize) -> Option<(String, Option<i64>)> {
    let from = memchr::memmem::rfind(&b[..i], b"<<")?;
    let end = memchr::memmem::find(&b[i..], b"endobj")? + i;
    let d = b.get(from..end).filter(|d| d.len() < 16 << 10)?;
    let has = |k: &[u8]| memchr::memmem::find(d, k).is_some();
    if !(has(b"/Producer") || has(b"/Creator") || has(b"/CreationDate")) || has(b"/Parent") {
        return None;
    }
    let text = |k: &[u8]| {
        let at = memchr::memmem::find(d, k)? + k.len();
        pdf_string(d.get(at..)?.trim_ascii_start())
    };
    let when = text(b"/ModDate").or_else(|| text(b"/CreationDate"));
    let when = when.and_then(|s| date(s.trim_start_matches("D:")));
    Some((text(b"/Title").unwrap_or_default(), when))
}

fn pdf_string(b: &[u8]) -> Option<String> {
    let mut v = Vec::new();
    if b.first() == Some(&b'<') {
        let hex = b[1..].iter().take_while(|&&c| c != b'>');
        let hex: Vec<u8> = hex
            .filter_map(|&c| (c as char).to_digit(16))
            .map(|d| d as u8)
            .collect();
        v.extend(hex.as_chunks::<2>().0.iter().map(|d| d[0] << 4 | d[1]));
    } else {
        let mut it = b.strip_prefix(b"(")?.iter().copied().peekable();
        let mut open = 0;
        loop {
            match it.next()? {
                b')' if open == 0 => break,
                b'\\' => match it.next()? {
                    c @ b'0'..=b'7' => {
                        let mut n = (c - b'0') as u32;
                        for _ in 0..2 {
                            if let Some(c) = it.next_if(|c| (b'0'..=b'7').contains(c)) {
                                n = n * 8 + (c - b'0') as u32;
                            }
                        }
                        v.push(n as u8);
                    }
                    b'n' | b'r' | b't' | b'\n' => v.push(b' '),
                    c => v.push(c),
                },
                c => {
                    open += (c == b'(') as i32 - (c == b')') as i32;
                    v.push(c);
                }
            }
        }
    }
    Some(match v.as_slice() {
        [0xFE, 0xFF, s @ ..] => utf16(s, true),
        [0xEF, 0xBB, 0xBF, s @ ..] => String::from_utf8_lossy(s).into_owned(),
        s => latin1(s),
    })
}

/// Text inside the first `<tag …>`, without the tags in it.
fn xml_text(x: &str, tag: &str) -> Option<String> {
    let mut rest = x;
    let body = loop {
        let at = rest.find(&format!("<{tag}"))? + tag.len() + 1;
        rest = &rest[at..];
        if rest.starts_with([' ', '>', '\n', '\r', '\t']) {
            break &rest[rest.find('>')? + 1..];
        }
    };
    let body = &body[..body.find(&format!("</{tag}>"))?];
    let mut out = String::new();
    for (k, s) in body.split('<').enumerate() {
        out.push_str(if k == 0 { s } else { s.split_once('>')?.1 });
    }
    for (a, b) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&amp;", "&"),
    ] {
        out = out.replace(a, b);
    }
    Some(out).filter(|s| !s.trim().is_empty())
}

/// Office, OpenDocument and EPUB files: ZIP archives with a small file about the document.
fn zipped(f: &File) -> Option<Parts> {
    let from = f.size.saturating_sub(66_000);
    let tail = f.read(from, 66_000)?;
    let e = memchr::memmem::rfind(&tail, b"PK\x05\x06")?;
    let list = f.read(le32(&tail, e + 16)?, le32(&tail, e + 12)?)?;
    let mut at = 0;
    while list.get(at..at + 4)? == b"PK\x01\x02" {
        let len = |o: usize| le16(&list, at + o).map(|n| n as usize);
        let name = list.get(at + 46..at + 46 + len(28)?)?;
        if matches!(name, b"docProps/core.xml" | b"meta.xml") || name.ends_with(b".opf") {
            let (size, local) = (le32(&list, at + 20)?, le32(&list, at + 42)?);
            let h = f.exact(local, 30)?;
            let skip = 30 + le16(&h, 26)? + le16(&h, 28)?;
            let data = f.exact(local + skip, size)?;
            let xml = match len(10)? {
                0 => data,
                _ => {
                    miniz_oxide::inflate::decompress_to_vec_with_limit(&data, PART as usize).ok()?
                }
            };
            let xml = String::from_utf8_lossy(&xml);
            let get = |tags: &[&str]| tags.iter().find_map(|t| xml_text(&xml, t));
            let when = get(&["dcterms:modified", "dc:date", "dcterms:created"]);
            let t = get(&["dc:title"]).unwrap_or_default();
            return Some(document(&t, when.and_then(|s| date(s.trim()))));
        }
        at += 46 + len(28)? + len(30)? + len(32)?;
    }
    None
}

/// Old Office files: the summary is a small stream of its own. Streams are followed only
/// as far as they lie in one piece, as this one nearly always does.
fn ole(f: &File) -> Option<Parts> {
    let h = f.exact(0, 512)?;
    let ss = 1u64 << le16(&h, 30)?.clamp(9, 12);
    let place = |sector: u64| (sector + 1) * ss;
    let dir = f.read(place(le32(&h, 48)?), 16 << 10)?;
    let entry = |name: &str| {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let is = |e: &&[u8; 128]| e.starts_with(&name) && e[name.len()..][..2] == [0, 0];
        dir.as_chunks::<128>().0.iter().find(is)
    };
    let e = entry("\u{5}SummaryInformation")?;
    let (start, size) = (le32(e, 116)?, le32(e, 120)?);
    let at = if size >= 4096 {
        place(start)
    } else {
        place(le32(entry("Root Entry")?, 116)?) + start * 64
    };
    let b = f.read(at, size.min(64 << 10))?;
    let guid = b"\xE0\x85\x9F\xF2\xF9\x4F\x68\x10\xAB\x91\x08\x00\x2B\x27\xB3\xD9";
    if b.get(28..44)? != guid {
        return None;
    }
    let set = b.get(le32(&b, 44)? as usize..)?;
    let (mut text, mut when) = (String::new(), None);
    for k in 0..le32(set, 4)?.min(64) as usize {
        let (id, at) = (le32(set, 8 + 8 * k)?, le32(set, 12 + 8 * k)? as usize);
        match (id, le32(set, at)) {
            // title, in the system's code page
            (2, Some(30)) => {
                let len = le32(set, at + 4)? as usize;
                let s = set.get(at + 8..at + 8 + len).unwrap_or_default();
                let s = s.split(|&c| c == 0).next().unwrap_or_default();
                text = String::from_utf8(s.to_vec()).unwrap_or_else(|_| latin1(s));
            }
            // last saved
            (13, Some(64)) => {
                let t = le32(set, at + 4)? | le32(set, at + 8)? << 32;
                when = crate::util::filetime_to_unix(t);
            }
            _ => {}
        }
    }
    Some(document(&text, when))
}

/// The name a program had when it was built, from its version resource.
fn exe(f: &File) -> Option<String> {
    let pe = le32(&f.exact(0, 64)?, 60)?;
    let h = f.exact(pe, 24)?;
    let (n, opt) = (le16(&h, 6)?.min(96), le16(&h, 20)?);
    let table = f.exact(pe + 24 + opt, n * 40)?;
    let s = table.as_chunks::<40>().0;
    let s = s.iter().find(|s| s.starts_with(b".rsrc\0"))?;
    let b = f.read(le32(s, 20)?, le32(s, 16)?)?;
    let key = "OriginalFilename\0".encode_utf16();
    let key: Vec<u8> = key.flat_map(u16::to_le_bytes).collect();
    let at = memchr::memmem::find(&b, &key)? + key.len();
    let s = utf16(b.get(at..b.len().min(at + 256))?, false);
    let name = s.trim_start_matches('\0').split('\0').next()?;
    Some(name.rsplit_once('.').map_or(name, |n| n.0).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;

    /// Name and date of a file that starts at 512, cut in two with junk in between.
    fn look(ext: &'static str, data: &[u8]) -> Option<(String, String)> {
        let cut = data.len() / 2;
        let mut d = vec![0xAA; 512];
        d.extend_from_slice(&data[..cut]);
        d.extend_from_slice(&[0xBB; 700]);
        d.extend_from_slice(&data[cut..]);
        let f = Found {
            offset: 512,
            size: data.len() as u64,
            ext,
            more: vec![((512 + cut + 700) as u64, (data.len() - cut) as u64)],
        };
        let a = about(&MemSource(d), &f)?;
        Some((a.name, a.when.map(fmt_unix).unwrap_or_default()))
    }

    fn named(name: &str, when: &str) -> Option<(String, String)> {
        Some((name.into(), when.into()))
    }

    fn tiff(big: bool, make: &str, model: &str, when: &str) -> Vec<u8> {
        let n16 = |v: u16| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let n32 = |v: u32| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let mut v = if big {
            b"MM\0*".to_vec()
        } else {
            b"II*\0".to_vec()
        };
        v.extend(n32(8));
        let text_at = 8 + 2 + 3 * 12 + 4 + 2 + 12 + 4;
        let mut texts = Vec::new();
        let mut field = |v: &mut Vec<u8>, tag: u16, s: &str| {
            v.extend(n16(tag));
            v.extend(n16(2));
            v.extend(n32(s.len() as u32 + 1));
            v.extend(n32((text_at + texts.len()) as u32));
            texts.extend_from_slice(s.as_bytes());
            texts.push(0);
        };
        v.extend(n16(3));
        field(&mut v, 0x10F, make);
        field(&mut v, 0x110, model);
        v.extend(n16(0x8769));
        v.extend(n16(4));
        v.extend(n32(1));
        v.extend(n32(8 + 2 + 3 * 12 + 4));
        v.extend(n32(0));
        v.extend(n16(1));
        field(&mut v, 0x9003, when);
        v.extend(n32(0));
        v.extend(texts);
        v
    }

    #[test]
    fn photos() {
        let t = tiff(true, "Canon", "Canon EOS R6", "2024:07:14 18:32:05");
        let want = named("2024-07-14_18-32-05_Canon EOS R6", "2024-07-14 18:32:05");
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 1, 0xFF, 0xE1];
        jpg.extend(((t.len() + 8) as u16).to_be_bytes());
        jpg.extend_from_slice(b"Exif\0\0");
        jpg.extend_from_slice(&t);
        jpg.extend_from_slice(&[0xFF, 0xDA, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(look("jpg", &jpg), want);
        assert_eq!(look("cr2", &t), want);
        let heic = [&[0; 90], &b"Exif\0\0"[..], &t].concat();
        assert_eq!(look("heic", &heic), want);

        let t = tiff(false, "samsung", "SM-S911B", "0000:00:00 00:00:00");
        assert_eq!(look("dng", &t), named("samsung SM-S911B", ""));
        let bare = [0xFF, 0xD8, 0xFF, 0xDA, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(look("jpg", &bare), None);
    }

    fn bx(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u32 + 8).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn videos_and_songs() {
        let mut mvhd = vec![0u8; 100];
        mvhd[4..8].copy_from_slice(&(1_720_981_925u32 + 2_082_844_800).to_be_bytes());
        let mvhd = bx(b"mvhd", &mvhd);
        let file = |moov: &[u8]| {
            let data = [bx(b"ftyp", b"isom"), bx(b"mdat", &[1; 900])].concat();
            [data, bx(b"moov", moov)].concat()
        };
        let want = named("2024-07-14_18-32-05", "2024-07-14 18:32:05");
        assert_eq!(look("mp4", &file(&mvhd)), want);
        assert_eq!(look("mp4", &file(&bx(b"mvhd", &[0; 100]))), None);

        let tag = |t: &[u8; 4], s: &str| {
            let data = [&[0, 0, 0, 1, 0, 0, 0, 0], s.as_bytes()].concat();
            bx(t, &bx(b"data", &data))
        };
        let ilst = [tag(b"\xA9nam", "Blue"), tag(b"\xA9ART", "The Band")].concat();
        let meta = [vec![0; 4], bx(b"ilst", &ilst)].concat();
        let udta = bx(b"udta", &bx(b"meta", &meta));
        let song = look("m4a", &file(&[mvhd, udta].concat()));
        assert_eq!(song.unwrap().0, "The Band - Blue");

        let frame = |id: &str, enc: u8, s: &[u8]| {
            let mut v = id.as_bytes().to_vec();
            v.extend((s.len() as u32 + 1).to_be_bytes());
            v.extend([0, 0, enc]);
            v.extend_from_slice(s);
            v
        };
        let title: Vec<u8> = "\u{FEFF}Déjà vu?"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let frames = [frame("TIT2", 1, &title), frame("TPE1", 0, b"AC/DC\0")].concat();
        let mut mp3 = b"ID3\x03\0\0\0\0".to_vec();
        mp3.extend([(frames.len() >> 7) as u8, (frames.len() & 0x7F) as u8]);
        mp3.extend(&frames);
        mp3.extend([0xFF; 200]);
        assert_eq!(look("mp3", &mp3), named("AC_DC - Déjà vu_", ""));
    }

    #[test]
    fn pdfs() {
        let pdf = |info: &str| {
            format!(
                "%PDF-1.4\n5 0 obj\n<</Title(Chapter one)/Parent 4 0 R>>\nendobj\n\
                 9 0 obj\n<<{info}/Producer(x)/ModDate(D:20230102030405+01'00')>>\nendobj\n\
                 trailer\n<</Info 9 0 R>>\n%%EOF"
            )
        };
        let day = "2023-01-02 03:04:05";
        let got = look("pdf", pdf(r"/Title(Rent \(flat\) M\374ller)").as_bytes());
        assert_eq!(got, named("Rent (flat) Müller", day));
        let got = look("pdf", pdf("/Title<FEFF004F006B>").as_bytes());
        assert_eq!(got, named("Ok", day));
        let got = look(
            "pdf",
            pdf("/Title(Microsoft Word - v1.2 offer.docx)").as_bytes(),
        );
        assert_eq!(got, named("v1.2 offer", day));
        let got = look("pdf", pdf("/Title()").as_bytes());
        assert_eq!(got, named("2023-01-02_03-04-05", day));
        let locked = pdf("/Title(x)").replace("/Info", "/Encrypt 1 0 R/Info");
        assert_eq!(look("pdf", locked.as_bytes()), None);
        let xmp = "%PDF-1.5 <dc:title><rdf:Alt><rdf:li xml:lang=\"x\">Q&amp;A</rdf:li>\
                   </rdf:Alt></dc:title> %%EOF";
        assert_eq!(look("pdf", xmp.as_bytes()), named("Q&A", ""));
    }

    fn zip(name: &str, body: &[u8]) -> Vec<u8> {
        let packed = miniz_oxide::deflate::compress_to_vec(body, 6);
        let mut v = b"PK\x03\x04".to_vec();
        v.extend([0; 22]);
        v.extend((name.len() as u16).to_le_bytes());
        v.extend([0, 0]);
        v.extend_from_slice(name.as_bytes());
        v.extend(&packed);
        let at = v.len() as u32;
        v.extend_from_slice(b"PK\x01\x02\0\0\0\0\0\0\x08\0\0\0\0\0\0\0\0\0");
        v.extend((packed.len() as u32).to_le_bytes());
        v.extend((body.len() as u32).to_le_bytes());
        v.extend((name.len() as u16).to_le_bytes());
        v.extend([0; 16]);
        v.extend_from_slice(name.as_bytes());
        let size = v.len() as u32 - at;
        v.extend_from_slice(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        v.extend(size.to_le_bytes());
        v.extend(at.to_le_bytes());
        v.extend([0, 0]);
        v
    }

    #[test]
    fn office_files() {
        let core = "<cp:coreProperties><dc:title>Budget: 2024</dc:title>\
            <dcterms:modified xsi:type=\"x\">2024-03-01T10:20:30Z</dcterms:modified>";
        let got = look("xlsx", &zip("docProps/core.xml", core.as_bytes()));
        assert_eq!(got, named("Budget_ 2024", "2024-03-01 10:20:30"));
        let book = zip("OEBPS/book.opf", b"<dc:title id=\"t\">Moby Dick</dc:title>");
        assert_eq!(look("epub", &book), named("Moby Dick", ""));
        assert_eq!(look("docx", &zip("word/document.xml", b"<w/>")), None);

        // an old one: header, folder, and the summary in the small streams
        let mut d = vec![0u8; 512 * 4];
        d[30] = 9;
        let entry = |d: &mut [u8], k: usize, name: &str, start: u32, size: u32| {
            let e = &mut d[512 + 128 * k..];
            for (i, c) in name.encode_utf16().enumerate() {
                e[2 * i..2 * i + 2].copy_from_slice(&c.to_le_bytes());
            }
            e[116..120].copy_from_slice(&start.to_le_bytes());
            e[120..124].copy_from_slice(&size.to_le_bytes());
        };
        entry(&mut d, 0, "Root Entry", 1, 512);
        entry(&mut d, 1, "\u{5}SummaryInformation", 1, 200);
        let s = &mut d[1024 + 64..];
        let guid = b"\xE0\x85\x9F\xF2\xF9\x4F\x68\x10\xAB\x91\x08\x00\x2B\x27\xB3\xD9";
        s[28..44].copy_from_slice(guid);
        s[44] = 48;
        let set = &mut s[48..];
        for (at, v) in [(4, 1), (8, 2), (12, 16), (16, 30), (20, 8)] {
            set[at] = v;
        }
        set[24..32].copy_from_slice(b"Minutes\0");
        assert_eq!(look("doc", &d), named("Minutes", ""));
    }

    #[test]
    fn programs() {
        let mut d = vec![0u8; 1024];
        d[60] = 64;
        d[64 + 6] = 1;
        d[88..94].copy_from_slice(b".rsrc\0");
        d[88 + 16..88 + 20].copy_from_slice(&512u32.to_le_bytes());
        d[88 + 20..88 + 24].copy_from_slice(&512u32.to_le_bytes());
        let text: Vec<u8> = "OriginalFilename\0\0setup.exe\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        d[600..600 + text.len()].copy_from_slice(&text);
        assert_eq!(look("exe", &d), named("setup", ""));
    }

    #[test]
    fn names_are_safe() {
        let turned = clean("  a\r\n b\u{202E}gpj.exe\0 ");
        assert_eq!(turned, Some("a bgpj.exe".into()));
        assert_eq!(clean("..\\..\\x"), Some("_.._x".into()));
        assert_eq!(clean(" -- "), None);
        assert_eq!(clean(&"é".repeat(300)).unwrap().chars().count(), MAX_NAME);
        // damaged files must not trip it
        for ext in [
            "jpg", "tif", "heic", "mp4", "mp3", "pdf", "docx", "doc", "exe",
        ] {
            for n in [0, 1, 9, 64, 600] {
                look(ext, &vec![0xFF; n]);
                look(ext, &vec![0; n]);
            }
        }
    }
}
