//! Small pictures for the results list and grid.

use super::*;

/// Longest side of a list/grid thumbnail.
pub(crate) const THUMB: u32 = 200;

/// Types that get a picture in the list and grid.
pub(crate) fn has_thumb(ext: &str) -> bool {
    let e = norm_ext(ext);
    let e = e.as_str();
    is_image(e)
        || is_raw(e)
        || WIC.contains(&e)
        || VIDEO.contains(&e)
        || e == "pdf"
        || OFFICE.contains(&e)
}

/// A small picture for one listed file, or None when there is nothing to show.
pub(crate) fn make_thumb(
    src: Arc<DiskSource>,
    row: &Row,
    aux: Option<&Row>,
    limit: u64,
) -> Option<egui::ColorImage> {
    let e = norm_ext(&row.ext);
    let e = e.as_str();
    let view = Arc::new(FileView::new(src.clone(), row));
    let size = view.len();
    let pic = |img: image::DynamicImage| to_color_max(&img, THUMB).0;
    let full = || -> Option<Vec<u8>> {
        (size > 0 && size <= limit).then(|| {
            let mut b = vec![0u8; size as usize];
            read_tolerant(&*view, 0, &mut b);
            b
        })
    };
    if e == "jpg" {
        // the EXIF thumbnail at the start is enough, and quick
        let mut head = vec![0u8; size.min(192 << 10) as usize];
        read_tolerant(&*view, 0, &mut head);
        if let Some(img) =
            repair::exif_thumbnail(&head).and_then(|t| image::load_from_memory(&t).ok())
        {
            if img.width() >= 120 {
                return Some(pic(img));
            }
        }
    }
    if is_image(e) || is_raw(e) || WIC.contains(&e) {
        let b = full()?;
        if b.iter().take(65536).all(|&x| x == 0) {
            return None;
        }
        if is_raw(e) {
            if let Some(img) =
                repair::salvage(e, &b).and_then(|x| image::load_from_memory(&x.data).ok())
            {
                return Some(pic(img));
            }
        }
        return match decode_max(&b, THUMB) {
            Ok((c, _)) => Some(c),
            Err(_) => repair::salvage(e, &b)
                .and_then(|x| image::load_from_memory(&x.data).ok())
                .map(pic),
        };
    }
    #[cfg(windows)]
    if VIDEO.contains(&e) {
        let file = row.name.rsplit('/').next().unwrap_or(&row.name).to_string();
        if let Ok((p, dims, _)) = winpreview::video_frame(view.clone(), &file, THUMB) {
            return Some(pic_color(p, dims).0);
        }
        if let Some(img) = video_facts(&view, e).cover {
            return Some(pic(img));
        }
        return aux
            .and_then(|a| read_small(src, a, 4 << 20))
            .and_then(|b| image::load_from_memory(&b).ok())
            .map(pic);
    }
    #[cfg(windows)]
    if e == "pdf" {
        let b = full()?;
        let (png, _) = winpreview::pdf_page(&b, THUMB).ok()?;
        return image::load_from_memory(&png).ok().map(pic);
    }
    if OFFICE.contains(&e) {
        let b = full()?;
        let entries = zip_entries(&b);
        return [
            "docProps/thumbnail.jpeg",
            "docProps/thumbnail.jpg",
            "docProps/thumbnail.png",
            "Thumbnails/thumbnail.png",
        ]
        .iter()
        .find_map(|t| {
            let x = entries.iter().find(|x| x.0.eq_ignore_ascii_case(t))?;
            image::load_from_memory(&unzip(x.1, x.2, 16 << 20)?).ok()
        })
        .map(pic);
    }
    None
}
