//! Documents: Office/OpenDocument text and properties, plain text and RTF, old binary
//! formats, and PDF/ZIP facts.

use super::*;

/// Entries of a ZIP: (name, compression method, compressed bytes).
pub(crate) fn zip_entries(b: &[u8]) -> Vec<(String, u16, &[u8])> {
    let u16_at = |i: usize| {
        b.get(i..i + 2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]) as usize)
    };
    let u32_at = |i: usize| {
        b.get(i..i + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
    };
    let data_at = |lh: usize, csize: usize| -> Option<&[u8]> {
        if b.get(lh..lh + 4)? != b"PK\x03\x04" {
            return None;
        }
        let start = lh + 30 + u16_at(lh + 26)? + u16_at(lh + 28)?;
        b.get(start..start.checked_add(csize)?)
    };
    let mut v = Vec::new();
    let tail = b.len().saturating_sub(66_000);
    if let Some(eocd) = find_all(&b[tail..], b"PK\x05\x06").last().map(|i| i + tail) {
        if let (Some(n), Some(mut p)) = (u16_at(eocd + 10), u32_at(eocd + 16)) {
            for _ in 0..n {
                if b.get(p..p + 4) != Some(b"PK\x01\x02") {
                    break;
                }
                let (Some(m), Some(cs), Some(nl), Some(xl), Some(cl), Some(lh)) = (
                    u16_at(p + 10),
                    u32_at(p + 20),
                    u16_at(p + 28),
                    u16_at(p + 30),
                    u16_at(p + 32),
                    u32_at(p + 42),
                ) else {
                    break;
                };
                let name = b
                    .get(p + 46..p + 46 + nl)
                    .map(|s| String::from_utf8_lossy(s).into_owned());
                if let (Some(name), Some(data)) = (name, data_at(lh, cs)) {
                    v.push((name, m as u16, data));
                }
                p += 46 + nl + xl + cl;
            }
        }
    }
    if v.is_empty() {
        // no central directory (cut short): walk the local headers
        for lh in find_all(b, b"PK\x03\x04") {
            let (Some(m), Some(cs), Some(nl)) = (u16_at(lh + 8), u32_at(lh + 18), u16_at(lh + 26))
            else {
                continue;
            };
            if let (Some(name), Some(data)) = (b.get(lh + 30..lh + 30 + nl), data_at(lh, cs)) {
                v.push((String::from_utf8_lossy(name).into_owned(), m as u16, data));
            }
        }
    }
    v
}

pub(crate) fn unzip(method: u16, data: &[u8], max: usize) -> Option<Vec<u8>> {
    match method {
        0 => Some(data[..data.len().min(max)].to_vec()),
        8 => match miniz_oxide::inflate::decompress_to_vec_with_limit(data, max) {
            Ok(v) => Some(v),
            Err(e) if !e.output.is_empty() => Some(e.output),
            Err(_) => None,
        },
        _ => None,
    }
}

pub(super) fn entity(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let r = &rest[i..];
        let Some(j) = r.find(';').filter(|&j| j <= 10) else {
            out.push('&');
            rest = &r[1..];
            continue;
        };
        let c = match &r[1..j] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            n if n.starts_with("#x") => u32::from_str_radix(&n[2..], 16)
                .ok()
                .and_then(char::from_u32),
            n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match c {
            Some(c) => {
                out.push(c);
                rest = &r[j + 1..];
            }
            None => {
                out.push('&');
                rest = &r[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text of an Office/ODF/HTML part: tags dropped, paragraphs and rows on new lines.
pub(crate) fn xml_text(x: &str) -> String {
    let mut out = String::new();
    let mut rest = x;
    while let Some(i) = rest.find('<') {
        out.push_str(&entity(&rest[..i]));
        let Some(j) = rest[i..].find('>') else { break };
        let tag = &rest[i + 1..i + j];
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap_or("");
        let closing = tag.starts_with('/');
        match name {
            "w:p" | "a:p" | "text:p" | "text:h" | "si" | "row" | "p" | "div" | "h1" | "h2"
            | "h3" | "li" | "tr"
                if closing || tag.ends_with('/') =>
            {
                out.push('\n')
            }
            "w:br" | "a:br" | "br" | "text:line-break" => out.push('\n'),
            "w:tab" | "text:tab" if !closing => out.push('\t'),
            _ => {}
        }
        rest = &rest[i + j + 1..];
    }
    // squeeze blank lines
    let mut s = String::new();
    let mut blank = 0;
    for l in out.lines() {
        let l = l.trim_end();
        if l.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        s.push_str(l);
        s.push('\n');
    }
    s.trim().to_string()
}

pub(super) fn xml_tag(x: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let i = x.find(&open)?;
    let r = &x[i + open.len()..];
    if !r.starts_with(['>', ' ']) {
        return None;
    }
    let s = r.find('>')? + 1;
    let e = r[s..].find(&format!("</{tag}>"))?;
    let v = entity(r[s..s + e].trim());
    (!v.is_empty()).then_some(v)
}

pub(super) fn office_preview(d: &mut PreviewData, buf: &[u8]) {
    let entries = zip_entries(buf);
    if entries.is_empty() {
        d.note = Some((
            Level::Warn,
            "The document's ZIP structure is not readable: damaged or overwritten.".into(),
        ));
        return;
    }
    let get = |name: &str| {
        entries
            .iter()
            .find(|x| x.0.eq_ignore_ascii_case(name))
            .and_then(|x| unzip(x.1, x.2, 8 << 20))
            .map(|v| String::from_utf8_lossy(&v).into_owned())
    };
    for part in ["docProps/core.xml", "meta.xml"] {
        if let Some(x) = get(part) {
            for (k, t) in [
                ("Title", "dc:title"),
                ("Author", "dc:creator"),
                ("Last saved by", "cp:lastModifiedBy"),
                ("Created", "dcterms:created"),
                ("Created", "meta:creation-date"),
                ("Modified", "dcterms:modified"),
                ("Modified", "dc:date"),
            ] {
                if let Some(v) = xml_tag(&x, t) {
                    let v = if k.ends_with('d') && v.len() >= 16 && v.is_ascii() {
                        v[..16].replace('T', " ")
                    } else {
                        v
                    };
                    d.info.push((k.into(), v));
                }
            }
        }
    }
    if let Some(x) = get("docProps/app.xml") {
        for (k, t) in [
            ("Pages", "Pages"),
            ("Words", "Words"),
            ("Slides", "Slides"),
            ("Made with", "Application"),
        ] {
            if let Some(v) = xml_tag(&x, t) {
                d.info.push((k.into(), v));
            }
        }
    }
    // thumbnail saved with the document
    for t in [
        "docProps/thumbnail.jpeg",
        "docProps/thumbnail.jpg",
        "docProps/thumbnail.png",
        "Thumbnails/thumbnail.png",
    ] {
        if let Some(img) = entries
            .iter()
            .find(|x| x.0.eq_ignore_ascii_case(t))
            .and_then(|x| unzip(x.1, x.2, 16 << 20))
            .and_then(|v| image::load_from_memory(&v).ok())
        {
            d.image = Some(to_color(&img));
            break;
        }
    }
    let mut text = String::new();
    let html = |n: &str| n.ends_with(".xhtml") || n.ends_with(".html") || n.ends_with(".htm");
    if let Some(x) = get("word/document.xml") {
        text = xml_text(&x);
    } else if let Some(x) = get("content.xml") {
        text = xml_text(&x);
    } else if entries.iter().any(|e| e.0.starts_with("ppt/slides/slide")) {
        let mut slides: Vec<(u32, &str)> = entries
            .iter()
            .filter_map(|e| {
                let n = e.0.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
                Some((n.parse().ok()?, e.0.as_str()))
            })
            .collect();
        slides.sort();
        for (n, name) in slides.iter().take(60) {
            if let Some(x) = get(name) {
                text.push_str(&format!("— slide {n} —\n{}\n\n", xml_text(&x)));
            }
        }
    } else if let Some(x) = get("xl/sharedStrings.xml") {
        text = xml_text(&x);
        d.info
            .push(("Text".into(), "the workbook's text cells".into()));
    } else {
        // epub: the first chapter with some text
        for e in entries.iter().filter(|e| html(&e.0)) {
            if let Some(x) = unzip(e.1, e.2, 4 << 20) {
                let t = xml_text(&String::from_utf8_lossy(&x));
                if t.len() > 200 {
                    text = t;
                    break;
                }
            }
        }
    }
    if text.trim().is_empty() {
        if d.image.is_none() {
            d.note = Some((
                Level::Warn,
                "No text could be read from this document; parts of it may be missing.".into(),
            ));
        }
    } else {
        d.text = Some(text.chars().take(40_000).collect());
    }
}

// ---- plain text -----------------------------------------------------------------------

pub(super) fn looks_text(b: &[u8]) -> bool {
    let s = &b[..b.len().min(4096)];
    if s.len() < 16 {
        return false;
    }
    if s.starts_with(&[0xFF, 0xFE])
        || s.starts_with(&[0xFE, 0xFF])
        || s.starts_with(&[0xEF, 0xBB, 0xBF])
    {
        return true;
    }
    if s.contains(&0) {
        return false;
    }
    let ok = s
        .iter()
        .filter(|&&c| c >= 0x20 || matches!(c, b'\n' | b'\r' | b'\t'))
        .count();
    // the sample may end in the middle of a UTF-8 character
    ok * 100 >= s.len() * 97 && std::str::from_utf8(&s[..s.len() - 4]).is_ok()
}

pub(super) fn decode_text(b: &[u8]) -> String {
    let utf16 = |be: bool, s: &[u8]| {
        let u: Vec<u16> = s
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                if be {
                    u16::from_be_bytes([c[0], c[1]])
                } else {
                    u16::from_le_bytes([c[0], c[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&u)
    };
    let t = if let Some(s) = b.strip_prefix(&[0xFF, 0xFE]) {
        utf16(false, s)
    } else if let Some(s) = b.strip_prefix(&[0xFE, 0xFF]) {
        utf16(true, s)
    } else {
        let s = b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b);
        match std::str::from_utf8(s) {
            Ok(t) => t.to_string(),
            // cut mid-character at the end of what was read
            Err(e) if e.valid_up_to() + 4 >= s.len() => String::from_utf8_lossy(s).into_owned(),
            // not UTF-8: Windows-1252 / Latin-1
            Err(_) => s.iter().map(|&c| c as char).collect(),
        }
    };
    t.chars()
        .filter(|&c| c == '\n' || c == '\t' || !c.is_control())
        .take(40_000)
        .collect()
}

/// Rough RTF to text: drops control words and groups like fonts and colours.
pub(super) fn rtf_text(s: &str) -> String {
    let mut out = String::new();
    let (mut depth, mut skip_at) = (0i32, None::<i32>);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '{' => depth += 1,
            '}' => {
                if skip_at == Some(depth) {
                    skip_at = None;
                }
                depth -= 1;
            }
            '\\' => {
                let mut word = String::new();
                while let Some(&n) = it.peek() {
                    if n.is_ascii_alphabetic() {
                        word.push(n);
                        it.next();
                    } else {
                        break;
                    }
                }
                if word.is_empty() {
                    match it.next() {
                        Some('\'') => {
                            let h: String = it.by_ref().take(2).collect();
                            if skip_at.is_none() {
                                if let Ok(v) = u8::from_str_radix(&h, 16) {
                                    out.push(v as char);
                                }
                            }
                        }
                        Some('*') => {
                            skip_at.get_or_insert(depth);
                        }
                        Some(n) if skip_at.is_none() && n != '\n' && n != '\r' => out.push(n),
                        _ => {}
                    }
                    continue;
                }
                while let Some(&n) = it.peek() {
                    if n == '-' || n.is_ascii_digit() {
                        it.next();
                    } else {
                        break;
                    }
                }
                if it.peek() == Some(&' ') {
                    it.next();
                }
                match word.as_str() {
                    "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "header"
                    | "footer" => {
                        skip_at.get_or_insert(depth);
                    }
                    "par" | "line" if skip_at.is_none() => out.push('\n'),
                    "tab" if skip_at.is_none() => out.push('\t'),
                    _ => {}
                }
            }
            '\r' | '\n' => {}
            c if skip_at.is_none() => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Readable runs (UTF-16LE, else 8-bit) of at least 8 characters, like `strings`.
pub(super) fn strings(b: &[u8], max: usize) -> String {
    let mut out = String::new();
    let printable = |c: u8| (0x20..0x7f).contains(&c) || c >= 0xA0;
    let mut run = String::new();
    let mut i = 0;
    while i + 1 < b.len() && out.len() < max {
        let (lo, hi) = (b[i], b[i + 1]);
        if hi == 0 && (printable(lo) || lo == b'\r') {
            run.push(if lo == b'\r' { '\n' } else { lo as char });
            i += 2;
            continue;
        }
        if run.trim().len() >= 8 {
            out.push_str(run.trim());
            out.push('\n');
        }
        run.clear();
        i += 1;
    }
    if run.trim().len() >= 8 {
        out.push_str(run.trim());
        out.push('\n');
    }
    if out.len() < 200 {
        let mut run = String::new();
        for &c in b {
            if out.len() >= max {
                break;
            }
            if printable(c) || c == b'\t' {
                run.push(c as char);
            } else {
                if run.trim().len() >= 8 {
                    out.push_str(run.trim());
                    out.push('\n');
                }
                run.clear();
            }
        }
    }
    out
}

/// `/Key (text)` value after the last occurrence of `/Key`, if it is a plain string.
pub(crate) fn pdf_str(b: &[u8], key: &[u8]) -> Option<String> {
    let at = find_all(b, key).last()? + key.len();
    let rest = b.get(at..(at + 300).min(b.len()))?;
    let open = rest.iter().position(|&c| c == b'(')?;
    if rest[..open].iter().any(|c| !c.is_ascii_whitespace()) {
        return None;
    }
    let close = rest[open..].iter().position(|&c| c == b')')? + open;
    let s: String = String::from_utf8_lossy(&rest[open + 1..close])
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    (!s.trim().is_empty()).then_some(s)
}

pub(crate) fn pdf_info(b: &[u8]) -> Vec<(String, String)> {
    let mut v = Vec::new();
    if b.starts_with(b"%PDF-") && b.len() >= 8 {
        v.push((
            "PDF version".into(),
            String::from_utf8_lossy(&b[5..8]).into(),
        ));
    }
    let pages = find_all(b, b"/Count")
        .filter_map(|i| {
            let s: String = b[i + 6..(i + 20).min(b.len())]
                .iter()
                .map(|&c| c as char)
                .skip_while(|c| c.is_whitespace())
                .take_while(char::is_ascii_digit)
                .collect();
            s.parse::<u64>().ok()
        })
        .max();
    if let Some(p) = pages {
        v.push(("Pages".into(), p.to_string()));
    }
    for (k, key) in [
        ("Title", &b"/Title"[..]),
        ("Author", b"/Author"),
        ("Creator", b"/Creator"),
        ("Producer", b"/Producer"),
    ] {
        if let Some(s) = pdf_str(b, key) {
            v.push((k.into(), s));
        }
    }
    for (k, key) in [
        ("Created", &b"/CreationDate"[..]),
        ("Modified", b"/ModDate"),
    ] {
        if let Some(s) = pdf_str(b, key) {
            let t = s.trim_start_matches("D:");
            let d = if t.len() >= 12 && t.is_ascii() {
                format!(
                    "{}-{}-{} {}:{}",
                    &t[0..4],
                    &t[4..6],
                    &t[6..8],
                    &t[8..10],
                    &t[10..12]
                )
            } else {
                t.to_string()
            };
            v.push((k.into(), d));
        }
    }
    if find_all(b, b"/Encrypt").next().is_some() {
        v.push(("Encrypted".into(), "yes (needs a password to open)".into()));
    }
    let eofs = find_all(b, b"%%EOF").count();
    if eofs > 1 {
        v.push((
            "Revisions".into(),
            format!("{eofs} (incrementally updated)"),
        ));
    }
    v
}

pub(crate) fn zip_info(b: &[u8]) -> Vec<(String, String)> {
    let mut v = Vec::new();
    let tail = &b[b.len().saturating_sub(66_000)..];
    if let Some(i) = find_all(tail, b"PK\x05\x06").last() {
        if let Some(e) = tail.get(i + 10..i + 12) {
            v.push((
                "Entries".into(),
                u16::from_le_bytes([e[0], e[1]]).to_string(),
            ));
        }
    }
    let names: Vec<String> = find_all(b, b"PK\x03\x04")
        .take(8)
        .filter_map(|i| {
            let h = b.get(i..i + 30)?;
            let n = u16::from_le_bytes([h[26], h[27]]) as usize;
            b.get(i + 30..i + 30 + n)
                .map(|s| String::from_utf8_lossy(s).into_owned())
        })
        .collect();
    if !names.is_empty() {
        v.push(("First entries".into(), names.join("\n")));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_text_from_xml() {
        let x = r#"<w:document><w:body><w:p><w:r><w:t>Hello &amp; welcome</w:t></w:r></w:p><w:p><w:r><w:t xml:space="preserve">Line </w:t><w:tab/><w:t>two</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(xml_text(x), "Hello & welcome\nLine \ttwo");
        assert_eq!(
            xml_tag("<cp:x><dc:title>Plan</dc:title>", "dc:title").as_deref(),
            Some("Plan")
        );
    }

    #[test]
    fn reads_a_zip_with_deflate() {
        // a ZIP with one deflated entry and no central directory (cut short)
        let body = b"<w:p><w:t>hi there</w:t></w:p>".repeat(20);
        let comp = miniz_oxide::deflate::compress_to_vec(&body, 6);
        let name = b"word/document.xml";
        let mut z = Vec::new();
        z.extend_from_slice(b"PK\x03\x04\x14\x00\x00\x00\x08\x00");
        z.extend_from_slice(&[0; 8]);
        z.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        z.extend_from_slice(&(body.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&[0, 0]);
        z.extend_from_slice(name);
        z.extend_from_slice(&comp);
        let e = zip_entries(&z);
        assert_eq!(e.len(), 1);
        let v = unzip(e[0].1, e[0].2, 1 << 20).unwrap();
        assert_eq!(v, body);
        assert!(xml_text(&String::from_utf8_lossy(&v)).starts_with("hi there\nhi there"));
    }

    #[test]
    fn text_detection_and_rtf() {
        assert!(looks_text(b"name,size\nphoto.jpg,1024\nclip.mp4,99\n"));
        assert!(!looks_text(&[
            0x89, b'P', b'N', b'G', 0, 0, 0, 13, 1, 2, 3, 4, 5, 6, 7, 8, 9
        ]));
        let r = r"{\rtf1\ansi{\fonttbl{\f0 Arial;}}\f0 Hello\par W\'e9rld}";
        assert_eq!(rtf_text(r), "Hello\nWérld");
        let u: Vec<u8> = "Quarterly report draft"
            .encode_utf16()
            .flat_map(|c| c.to_le_bytes())
            .collect();
        assert!(strings(&u, 1000).contains("Quarterly report draft"));
    }
}
