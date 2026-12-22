//! Builds the preview shown in the side panel, so a file can be looked at before it is
//! recovered: pictures (incl. HEIC and camera RAW), a frame of a video, page 1 of a PDF,
//! the text of Office documents and text files, media length, integrity and a hex dump.
//! Everything is read from the source; nothing is written.

mod docs;
mod thumbs;
mod video;

use super::*;
use docs::*;
pub(crate) use docs::{pdf_info, zip_info};
pub(crate) use thumbs::{has_thumb, make_thumb};
pub(crate) use video::video_sibling;
use video::{read_small, video_facts, video_fallback};

/// The bytes of one listed file, read from wherever they lie on the source.
pub(crate) struct FileView {
    src: Arc<DiskSource>,
    /// Absolute offset on the source (None = sparse hole, reads as zeros) and length.
    parts: Vec<(Option<u64>, u64)>,
    resident: Option<Vec<u8>>,
    packed: Option<rfs::packed::Packed>,
    size: u64,
}

impl FileView {
    pub(crate) fn new(src: Arc<DiskSource>, row: &Row) -> FileView {
        let carved = |f: &Found| {
            let parts = f.pieces().into_iter().map(|(o, n)| (Some(o), n)).collect();
            (parts, f.size)
        };
        let mut resident = None;
        let mut packed = None;
        let (parts, size) = match (&row.loc, &row.copy) {
            (_, Some(f)) => carved(f),
            (Loc::Carved(f), None) => carved(f),
            (Loc::File { start, file, .. }, None) => {
                let parts = match &file.extents {
                    rfs::Extents::None => Vec::new(),
                    rfs::Extents::Resident(d) => {
                        resident = Some(d.clone());
                        Vec::new()
                    }
                    rfs::Extents::Packed(p) => {
                        packed = Some(p.moved(*start));
                        Vec::new()
                    }
                    rfs::Extents::Runs(runs) => runs
                        .iter()
                        .map(|r| (r.off.map(|o| start + o), r.len))
                        .collect(),
                };
                (parts, file.size)
            }
        };
        FileView {
            src,
            parts,
            resident,
            packed,
            size,
        }
    }
}

impl Source for FileView {
    fn len(&self) -> u64 {
        self.size
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if off >= self.size {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - off) as usize;
        let buf = &mut buf[..want];
        if let Some(d) = &self.resident {
            let s = (off as usize).min(d.len());
            let n = want.min(d.len() - s);
            buf[..n].copy_from_slice(&d[s..s + n]);
            buf[n..].fill(0);
            return Ok(want);
        }
        if let Some(p) = &self.packed {
            p.read_at(&*self.src, off, buf);
            return Ok(want);
        }
        buf.fill(0);
        let (mut at, mut done) = (0u64, 0usize);
        for &(p, l) in &self.parts {
            if done == want {
                break;
            }
            let cur = off + done as u64;
            if cur < at + l {
                let skip = cur - at;
                let n = ((l - skip) as usize).min(want - done);
                if let Some(p) = p {
                    read_tolerant(&*self.src, p + skip, &mut buf[done..done + n]);
                }
                done += n;
            }
            at += l;
        }
        Ok(want)
    }
    fn describe(&self) -> String {
        "file".into()
    }
}

const VIDEO: &[&str] = &[
    "mp4", "m4v", "mov", "3gp", "3g2", "avi", "wmv", "asf", "mkv", "webm", "mts", "m2ts", "mpg",
    "mpeg", "ts", "vob", "flv",
];
const AUDIO: &[&str] = &[
    "mp3", "wav", "m4a", "aac", "flac", "wma", "ogg", "opus", "amr", "aif", "aiff",
];
/// Image formats the `image` crate does not read; Windows codecs may.
const WIC: &[&str] = &[
    "heic", "heif", "hif", "avif", "jxr", "wdp", "hdp", "ico", "cur", "dds", "jfif",
];
const OFFICE: &[&str] = &[
    "docx", "docm", "dotx", "xlsx", "xlsm", "pptx", "pptm", "ppsx", "odt", "ods", "odp", "epub",
];
const TEXT: &[&str] = &[
    "txt", "text", "csv", "tsv", "log", "json", "xml", "html", "htm", "xhtml", "md", "markdown",
    "ini", "cfg", "conf", "yaml", "yml", "toml", "srt", "vtt", "sub", "rtf", "eml", "nfo", "inf",
    "reg", "bat", "cmd", "ps1", "sh", "py", "rs", "js", "jsx", "tsx", "css", "scss", "c", "h",
    "cpp", "hpp", "cc", "cs", "java", "kt", "go", "php", "rb", "pl", "lua", "sql", "swift", "vb",
    "vbs", "tex", "bib", "svg", "gpx", "kml", "m3u", "pls", "cue", "url", "desktop",
];
/// Old binary Office and similar formats: only readable text is pulled out.
const LEGACY_DOC: &[&str] = &[
    "doc", "dot", "xls", "ppt", "pps", "wps", "msg", "pub", "vsd",
];

fn is_raw(e: &str) -> bool {
    repair::PREVIEW_EXTS.contains(&e) && !matches!(e, "jpg" | "jpeg" | "heic")
}

fn to_color(img: &image::DynamicImage) -> (egui::ColorImage, [u32; 2]) {
    to_color_max(img, 720)
}

fn to_color_max(img: &image::DynamicImage, max: u32) -> (egui::ColorImage, [u32; 2]) {
    let dims = [img.width(), img.height()];
    let t = img.thumbnail(max, max).to_rgba8();
    let size = [t.width() as usize, t.height() as usize];
    (
        egui::ColorImage::from_rgba_unmultiplied(size, t.as_raw()),
        dims,
    )
}

#[cfg(windows)]
fn pic_color(p: winpreview::Pic, dims: [u32; 2]) -> (egui::ColorImage, [u32; 2]) {
    (
        egui::ColorImage::from_rgba_unmultiplied([p.w as usize, p.h as usize], &p.px),
        dims,
    )
}

/// Decode with the `image` crate, then any installed Windows codec.
fn decode_any(buf: &[u8]) -> Result<(egui::ColorImage, [u32; 2]), String> {
    decode_max(buf, 720)
}

fn decode_max(buf: &[u8], max: u32) -> Result<(egui::ColorImage, [u32; 2]), String> {
    match image::load_from_memory(buf) {
        Ok(img) => Ok(to_color_max(&img, max)),
        Err(e) => {
            #[cfg(windows)]
            if let Ok((p, dims)) = winpreview::wic_decode(buf, max) {
                return Ok(pic_color(p, dims));
            }
            Err(e.to_string())
        }
    }
}

fn fmt_secs(s: f64) -> String {
    let t = s.round() as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

pub(crate) fn make_preview(
    src: Arc<DiskSource>,
    row: &Row,
    aux: Option<&Row>,
    limit: u64,
    hex_bytes: usize,
) -> Result<PreviewData, String> {
    let e = norm_ext(&row.ext);
    let e = e.as_str();
    let view = Arc::new(FileView::new(src.clone(), row));
    let size = view.len();
    let media = VIDEO.contains(&e) || AUDIO.contains(&e);
    let whole = is_image(e)
        || is_raw(e)
        || WIC.contains(&e)
        || e == "pdf"
        || is_zip(e)
        || OFFICE.contains(&e)
        || LEGACY_DOC.contains(&e);
    let full = whole && size <= limit;
    let head = 4096.max(hex_bytes as u64);
    let want = if full {
        size
    } else if TEXT.contains(&e) {
        size.min(256 << 10)
    } else {
        size.min(head)
    };
    let mut buf = vec![0u8; want as usize];
    read_tolerant(&*view, 0, &mut buf);
    let mut d = PreviewData {
        image: None,
        info: Vec::new(),
        hex: hex_dump(&buf[..buf.len().min(hex_bytes)]),
        note: None,
        text: None,
    };
    if !buf.is_empty() && buf.iter().all(|&b| b == 0) {
        d.note = Some((
            Level::Warn,
            "All bytes read are zero: the data was probably wiped or overwritten.".into(),
        ));
        return Ok(d);
    }
    if full && repair::supported(e) {
        let h = repair::check(e, &buf);
        d.info.push(("Integrity".into(), h.label()));
        if let repair::Health::Damaged(_) = h {
            let fixes = repair::repair(e, &buf);
            let what = if fixes.is_empty() {
                "no automatic repair for this damage".to_string()
            } else {
                fixes.iter().map(|f| f.tag).collect::<Vec<_>>().join(" + ") + " copy on recover"
            };
            d.info.push(("Repair".into(), what));
        }
    }
    if whole && !full {
        d.note = Some((
            Level::Debug,
            format!(
                "Larger than the preview limit ({}): only the first bytes were read. \
                 Raise it in Settings → Preview, or use Open.",
                human(limit)
            ),
        ));
    } else if is_image(e) {
        image_preview(&mut d, e, &buf);
    } else if is_raw(e) {
        raw_preview(&mut d, e, &buf);
    } else if WIC.contains(&e) {
        if let Ok(x) = decode_any(&buf) {
            d.image = Some(x);
        } else {
            d.note = Some((
                Level::Warn,
                if matches!(e, "heic" | "heif" | "hif" | "avif") {
                    "Windows cannot decode this picture. HEIC/AVIF need the free \
                     \"HEIF Image Extensions\" (or AV1) from the Microsoft Store; \
                     or the data is damaged."
                        .into()
                } else {
                    "The picture does not decode: likely damaged or overwritten.".into()
                },
            ))
        }
    } else if e == "pdf" {
        d.info.extend(pdf_info(&buf));
        pdf_preview(&mut d, &buf);
    } else if OFFICE.contains(&e) {
        office_preview(&mut d, &buf);
    } else if is_zip(e) {
        d.info.extend(zip_info(&buf));
    } else if media {
        media_preview(&mut d, view.clone(), e, &row.name);
        if VIDEO.contains(&e) && d.image.is_none() {
            video_fallback(&mut d, &view, e, aux.map(|a| (src, a)));
        }
    } else if LEGACY_DOC.contains(&e) {
        let t = strings(&buf, 12_000);
        if t.trim().is_empty() {
            d.note = Some((Level::Warn, "No readable text found.".into()));
        } else {
            d.info.push((
                "Text".into(),
                "readable runs only (old binary format)".into(),
            ));
            d.text = Some(t);
        }
    } else if TEXT.contains(&e) || looks_text(&buf) {
        let t = decode_text(&buf);
        d.text = Some(if e == "rtf" { rtf_text(&t) } else { t });
        if size > want {
            d.info
                .push(("Text".into(), format!("first {} shown", human(want))));
        }
    } else {
        d.note = Some((
            Level::Debug,
            "No built-in preview for this type. Use Open to view it in its own app.".into(),
        ));
    }
    Ok(d)
}

fn image_preview(d: &mut PreviewData, e: &str, buf: &[u8]) {
    match decode_any(buf) {
        Ok(x) => d.image = Some(x),
        Err(err) => {
            // the start is overwritten: show the camera preview that survived
            let salvaged =
                repair::salvage(e, buf).and_then(|x| image::load_from_memory(&x.data).ok());
            match salvaged {
                Some(img) => {
                    let (c, dims) = to_color(&img);
                    d.image = Some((c, dims));
                    d.info.push(("Salvaged".into(), "camera preview".into()));
                    d.note = Some((
                        Level::Ok,
                        format!(
                            "The start of this photo is overwritten, so the full-size picture is gone. \
                             This is the camera's own {}×{} preview, which survived at the end of the file; \
                             recovering saves it as name.preview.jpg.",
                            dims[0], dims[1]
                        ),
                    ));
                }
                None => {
                    d.note = Some((
                        Level::Warn,
                        format!("Image does not decode: {err}. Likely damaged or fragmented."),
                    ))
                }
            }
        }
    }
}

/// Camera RAW: show the largest JPEG the camera embedded; else a Windows RAW codec.
fn raw_preview(d: &mut PreviewData, e: &str, buf: &[u8]) {
    if let Some(img) = repair::salvage(e, buf).and_then(|x| image::load_from_memory(&x.data).ok()) {
        d.image = Some(to_color(&img));
        d.info
            .push(("Shown".into(), "the camera's embedded JPEG preview".into()));
        return;
    }
    match decode_any(buf) {
        Ok(x) => d.image = Some(x),
        Err(_) => {
            d.note = Some((
                Level::Warn,
                "No embedded preview found and Windows has no codec for this RAW format \
                 (install \"Raw Image Extension\" from the Microsoft Store), or the data is damaged."
                    .into(),
            ))
        }
    }
}

#[cfg(windows)]
fn pdf_preview(d: &mut PreviewData, buf: &[u8]) {
    match winpreview::pdf_page(buf, 720) {
        Ok((png, pages)) => {
            if !d.info.iter().any(|(k, _)| k == "Pages") {
                d.info.push(("Pages".into(), pages.to_string()));
            }
            match image::load_from_memory(&png) {
                Ok(img) => {
                    d.image = Some(to_color(&img));
                    d.info.push(("Shown".into(), "page 1".into()));
                }
                Err(e) => d.note = Some((Level::Warn, format!("Page did not render: {e}"))),
            }
        }
        Err(e) => d.note = Some((Level::Warn, format!("{}.", capital(&e)))),
    }
}

#[cfg(not(windows))]
fn pdf_preview(_: &mut PreviewData, _: &[u8]) {}

#[cfg(windows)]
fn media_preview(d: &mut PreviewData, view: Arc<FileView>, e: &str, name: &str) {
    let file = name.rsplit('/').next().unwrap_or(name).to_string();
    if VIDEO.contains(&e) {
        match winpreview::video_frame(view, &file, 720) {
            Ok((p, dims, dur)) => {
                d.image = Some(pic_color(p, dims));
                if let Some(s) = dur {
                    d.info.push(("Duration".into(), fmt_secs(s)));
                }
                d.info
                    .push(("Shown".into(), "one frame from the video".into()));
            }
            Err(err) => d.note = Some((Level::Warn, format!("No frame: {err}."))),
        }
    } else {
        match winpreview::media_duration(view, &file) {
            Ok(Some(s)) => {
                d.info.push(("Duration".into(), fmt_secs(s)));
                d.note = Some((
                    Level::Debug,
                    "Audio reads correctly. Use Open to listen before recovering.".into(),
                ));
            }
            Ok(None) => {}
            Err(err) => d.note = Some((Level::Warn, format!("{}.", capital(&err)))),
        }
    }
}

#[cfg(not(windows))]
fn media_preview(_: &mut PreviewData, _: Arc<FileView>, _: &str, _: &str) {}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

pub(crate) fn find_all<'a>(hay: &'a [u8], pat: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    memchr::memmem::find_iter(hay, pat)
}

pub(crate) fn hex_dump(b: &[u8]) -> String {
    let mut s = String::new();
    for (i, c) in b.chunks(16).enumerate() {
        s.push_str(&format!("{:04x}  ", i * 16));
        for x in c {
            s.push_str(&format!("{x:02x} "));
        }
        for _ in c.len()..16 {
            s.push_str("   ");
        }
        s.push(' ');
        s.extend(c.iter().map(|&x| {
            if (0x20..0x7f).contains(&x) {
                x as char
            } else {
                '.'
            }
        }));
        s.push('\n');
    }
    s
}
