//! Videos that give no frame: what the file's own structure says, and a stand-in
//! picture (a cover image, or the camera's separate thumbnail file).

use super::*;

/// What the file's own structure says about a video.
#[derive(Default)]
pub(super) struct VideoFacts {
    walk: Option<frecov::fs::shape::Mp4Walk>,
    codec: Option<&'static str>,
    video_track: bool,
    /// A picture stored inside the index (some cameras and phones keep a cover image).
    pub(super) cover: Option<image::DynamicImage>,
}

pub(super) fn video_facts(view: &FileView, e: &str) -> VideoFacts {
    let mut f = VideoFacts::default();
    if !matches!(e, "mp4" | "m4v" | "mov" | "3gp" | "3g2" | "qt") {
        return f;
    }
    let walk = frecov::fs::shape::mp4_walk(
        &mut |o, b| {
            read_tolerant(view, o, b);
        },
        view.len(),
    );
    if let Some((at, len)) = walk.moov.filter(|m| m.1 <= 64 << 20) {
        let mut m = vec![0u8; len as usize];
        read_tolerant(view, at, &mut m);
        f.video_track = find_all(&m, b"hdlr").any(|i| m.get(i + 12..i + 16) == Some(b"vide"));
        for (cc, name) in [
            (&b"avc1"[..], "H.264"),
            (b"avc3", "H.264"),
            (b"hvc1", "HEVC (H.265)"),
            (b"hev1", "HEVC (H.265)"),
            (b"av01", "AV1"),
            (b"vp09", "VP9"),
            (b"apch", "ProRes"),
            (b"apcn", "ProRes"),
            (b"apcs", "ProRes"),
            (b"ap4h", "ProRes"),
            (b"mp4v", "MPEG-4"),
            (b"mjpa", "Motion JPEG"),
        ] {
            if find_all(&m, cc).next().is_some() {
                f.codec = Some(name);
                break;
            }
        }
        f.cover = find_all(&m, &[0xFF, 0xD8, 0xFF])
            .take(8)
            .find_map(|i| image::load_from_memory(&m[i..]).ok())
            .filter(|i| i.width() >= 64);
    }
    f.walk = Some(walk);
    f
}

/// The camera's separate thumbnail for a video: Sony `THMBNL/C0001T01.JPG`, Canon and
/// GoPro `.THM`, or a same-named JPEG.
pub(crate) fn video_sibling(rows: &[Row], row: &Row) -> Option<Row> {
    let e = norm_ext(&row.ext);
    if !VIDEO.contains(&e.as_str()) {
        return None;
    }
    let base = row
        .name
        .rsplit('/')
        .next()
        .unwrap_or(&row.name)
        .to_ascii_lowercase();
    let stem = base.rsplit_once('.').map_or(base.as_str(), |s| s.0);
    let want = [
        format!("{stem}t01.jpg"),
        format!("{stem}.thm"),
        format!("{stem}.jpg"),
    ];
    rows.iter()
        .find(|r| {
            let b = r
                .name
                .rsplit('/')
                .next()
                .unwrap_or(&r.name)
                .to_ascii_lowercase();
            want.contains(&b)
        })
        .cloned()
}

pub(super) fn read_small(src: Arc<DiskSource>, row: &Row, max: u64) -> Option<Vec<u8>> {
    let v = FileView::new(src, row);
    if v.len() == 0 || v.len() > max {
        return None;
    }
    let mut b = vec![0u8; v.len() as usize];
    read_tolerant(&v, 0, &mut b);
    Some(b)
}

/// Explain why a video gave no frame, and show a stand-in picture when there is one.
pub(super) fn video_fallback(
    d: &mut PreviewData,
    view: &FileView,
    e: &str,
    aux: Option<(Arc<DiskSource>, &Row)>,
) {
    let err = match &d.note {
        Some((_, n)) => n
            .trim_start_matches("No frame: ")
            .trim_end_matches('.')
            .to_string(),
        None => String::new(),
    };
    let f = video_facts(view, e);
    let size = view.len();
    let why = match &f.walk {
        Some(w) if w.moov.is_none() => {
            let at = w.broken_at.unwrap_or(size);
            let mdat = w.boxes.iter().any(|b| &b.0 == b"mdat");
            format!(
                "This video's index (the \"moov\" part players need) is not in the recovered data: \
                 the file's structure {} at {} of {}, where the disk now holds other data \
                 (overwritten, or the file was stored in pieces and this part is elsewhere).{}",
                if w.broken_at.is_some() { "breaks" } else { "ends" },
                human(at),
                human(size),
                if mdat {
                    " The video frames before that point are probably intact: the free tool \
                     \"untrunc\" can rebuild the index from a working clip recorded by the same \
                     camera with the same settings."
                } else {
                    ""
                }
            )
        }
        Some(_) if !f.video_track => {
            "The index has no video track: it is damaged, or this is an audio-only file.".into()
        }
        Some(_) if f.codec == Some("HEVC (H.265)") => {
            "HEVC (H.265) video: Windows needs the \"HEVC Video Extensions\" from the Microsoft \
             Store to show its frames. The file's structure is complete, so it should recover fine."
                .into()
        }
        Some(_) => {
            format!(
            "The index is there ({}) but no frame decoded{}. The picture data may be overwritten \
             or stored elsewhere.",
            f.codec.unwrap_or("unknown codec"),
            if err.is_empty() { String::new() } else { format!(" ({err})") }
        )
        }
        None => format!("No frame: {err}."),
    };
    d.note = Some((Level::Warn, why));
    d.info
        .push(("Integrity".into(), "does not play as recovered".into()));
    if let Some(c) = f.codec {
        d.info.push(("Codec".into(), c.into()));
    }
    if let Some(img) = f.cover {
        d.image = Some(to_color(&img));
        d.info.push((
            "Shown".into(),
            "the cover picture stored in the video".into(),
        ));
    } else if let Some((src, a)) = aux {
        if let Some(img) =
            read_small(src, a, 4 << 20).and_then(|b| image::load_from_memory(&b).ok())
        {
            d.image = Some(to_color(&img));
            d.info.push((
                "Shown".into(),
                format!("the camera's thumbnail file {}", a.name),
            ));
        }
    }
}
