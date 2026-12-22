//! Build a fake disk with known files at known offsets and check carving finds each one
//! with the exact size and type.

use frecov::carve::{self, Found, Opts};
use frecov::device::MemSource;

fn jpeg() -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    // APP1/EXIF holding a thumbnail whose own FFD9 must NOT end the file.
    let thumb = [0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x02, 0xFF, 0xD9];
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&thumb);
    v.extend_from_slice(&[0xFF, 0xE1]);
    v.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(&app1);
    v.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43]);
    v.extend_from_slice(&[1u8; 0x41]);
    v.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 1, 1, 0, 0, 0x3F, 0]);
    // Scan data with stuffed bytes (FF00) and a restart marker (FFD0).
    for i in 0..3000u32 {
        v.push((i % 200) as u8 + 1);
        if i % 97 == 0 {
            v.extend_from_slice(&[0xFF, 0x00]);
        }
        if i == 1500 {
            v.extend_from_slice(&[0xFF, 0xD0]);
        }
    }
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

fn png() -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |ty: &[u8], data: &[u8]| {
        v.extend_from_slice(&(data.len() as u32).to_be_bytes());
        v.extend_from_slice(ty);
        v.extend_from_slice(data);
        v.extend_from_slice(&[0, 0, 0, 0]);
    };
    chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
    chunk(b"IDAT", &[7u8; 700]);
    chunk(b"IEND", &[]);
    v
}

fn gif() -> Vec<u8> {
    let mut v = b"GIF89a".to_vec();
    v.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]); // 1x1, global color table of 2
    v.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
    v.extend_from_slice(&[0x21, 0xF9, 4, 0, 0, 0, 0, 0]); // graphic control extension
    v.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x4C, 0x01, 0]);
    v.push(0x3B);
    v
}

fn docx() -> Vec<u8> {
    let name = b"word/document.xml";
    let data = b"<w:document>hello</w:document>";
    let mut v = Vec::new();
    v.extend_from_slice(b"PK\x03\x04");
    v.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&(name.len() as u16).to_le_bytes());
    v.extend_from_slice(&[0, 0]);
    v.extend_from_slice(name);
    v.extend_from_slice(data);
    let cd = v.len() as u32;
    v.extend_from_slice(b"PK\x01\x02");
    v.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&(name.len() as u16).to_le_bytes());
    v.extend_from_slice(&[0u8; 12]);
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(name);
    let cd_len = v.len() as u32 - cd;
    v.extend_from_slice(b"PK\x05\x06");
    v.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    v.extend_from_slice(&cd_len.to_le_bytes());
    v.extend_from_slice(&cd.to_le_bytes());
    v.extend_from_slice(&[0, 0]);
    v
}

fn pdf() -> Vec<u8> {
    let mut v =
        b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\nxref\n0 1\ntrailer\n<<>>\n%%EOF\n"
            .to_vec();
    // incremental update after the first %%EOF
    v.extend_from_slice(b"2 0 obj\n<< >>\nendobj\nxref\ntrailer\n<<>>\n%%EOF\n");
    v
}

fn wav() -> Vec<u8> {
    let body = 1000u32;
    let mut v = b"RIFF".to_vec();
    v.extend_from_slice(&(body + 4).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(&vec![3u8; body as usize]);
    v
}

fn mp4() -> Vec<u8> {
    let mut v = Vec::new();
    let mut boxed = |ty: &[u8], data: &[u8]| {
        v.extend_from_slice(&((data.len() + 8) as u32).to_be_bytes());
        v.extend_from_slice(ty);
        v.extend_from_slice(data);
    };
    boxed(b"ftyp", b"qt  \0\0\0\0qt  ");
    boxed(b"moov", &[9u8; 100]);
    boxed(b"mdat", &[5u8; 2000]);
    v
}

fn sqlite() -> Vec<u8> {
    let mut v = vec![0u8; 512 * 3];
    v[..16].copy_from_slice(b"SQLite format 3\0");
    v[16..18].copy_from_slice(&512u16.to_be_bytes());
    v[24..28].copy_from_slice(&7u32.to_be_bytes());
    v[28..32].copy_from_slice(&3u32.to_be_bytes());
    v[92..96].copy_from_slice(&7u32.to_be_bytes());
    v
}

#[test]
fn carves_every_type_with_exact_size() {
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("jpg", jpeg()),
        ("png", png()),
        ("gif", gif()),
        ("docx", docx()),
        ("pdf", pdf()),
        ("wav", wav()),
        ("mov", mp4()),
        ("sqlite", sqlite()),
    ];
    let mut disk = vec![0u8; 1 << 20];
    let mut expect = Vec::new();
    let mut off = 4096usize;
    for (ext, data) in &files {
        disk[off..off + data.len()].copy_from_slice(data);
        // trailing junk that must not be included
        disk[off + data.len()..off + data.len() + 16].fill(0xAB);
        expect.push(Found {
            offset: off as u64,
            size: data.len() as u64,
            ext,
            more: Vec::new(),
        });
        off = (off + data.len() + 16).div_ceil(4096) * 4096 + 512;
    }
    let src = MemSource(disk);
    let opts = Opts {
        start: 0,
        end: u64::MAX,
        stride: 512,
        types: vec![],
        skip_found: true,
        stop: None,
        ranges: None,
        ..Default::default()
    };
    let mut got = Vec::new();
    carve::scan(
        &src,
        &opts,
        |f| {
            got.push(f.clone());
            Ok(())
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(got, expect);

    // Extracted bytes match the originals.
    let dir = tempfile::tempdir().unwrap();
    for (f, (_, data)) in got.iter().zip(&files) {
        let p = dir.path().join(format!("{}.{}", f.offset, f.ext));
        carve::extract(&src, f, &p).unwrap();
        assert_eq!(&std::fs::read(&p).unwrap(), data);
    }
}

#[test]
fn type_filter_and_unaligned_stride() {
    let mut disk = vec![0u8; 64 * 1024];
    let j = jpeg();
    disk[1001..1001 + j.len()].copy_from_slice(&j); // not sector aligned
    let p = png();
    disk[20480..20480 + p.len()].copy_from_slice(&p);
    let src = MemSource(disk);

    let run = |stride, types: Vec<String>| {
        let mut got = Vec::new();
        let opts = Opts {
            start: 0,
            end: u64::MAX,
            stride,
            types,
            skip_found: true,
            stop: None,
            ranges: None,
            ..Default::default()
        };
        carve::scan(
            &src,
            &opts,
            |f| {
                got.push((f.offset, f.ext));
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        got
    };
    assert_eq!(run(512, vec![]), vec![(20480, "png")]);
    assert_eq!(run(1, vec![]), vec![(1001, "jpg"), (20480, "png")]);
    assert_eq!(run(1, vec!["png".into()]), vec![(20480, "png")]);
}

#[test]
fn ranges_limit_where_files_start() {
    let mut disk = vec![0u8; 64 * 1024];
    let j = jpeg();
    disk[4096..4096 + j.len()].copy_from_slice(&j);
    let p = png();
    disk[32768..32768 + p.len()].copy_from_slice(&p);
    let src = MemSource(disk);
    let run = |ranges: Option<Vec<(u64, u64)>>| {
        let opts = Opts {
            start: 0,
            end: u64::MAX,
            stride: 512,
            types: vec![],
            skip_found: true,
            stop: None,
            ranges,
            ..Default::default()
        };
        let mut got = Vec::new();
        let mut last = 0;
        carve::scan(
            &src,
            &opts,
            |f| {
                got.push((f.offset, f.ext));
                Ok(())
            },
            |s| last = s.searched,
        )
        .unwrap();
        (got, last, opts.total(src.0.len() as u64))
    };
    // Only the PNG's area: the JPEG is "in use" and skipped.
    let (got, last, total) = run(Some(vec![(30000, 40000), (50000, 60000)]));
    assert_eq!(got, vec![(32768, "png")]);
    assert_eq!(total, 20000);
    assert_eq!(last, total);
    // Overlapping and unsorted ranges are merged.
    let (got, _, total) = run(Some(vec![(8192, 40000), (0, 10000)]));
    assert_eq!(got, vec![(4096, "jpg"), (32768, "png")]);
    assert_eq!(total, 40000);
}

/// A source that fails every read: with `gone`, as an unplugged device; otherwise as
/// unreadable media.
struct Broken {
    len: u64,
    ok_until: u64,
    gone: bool,
}

impl frecov::device::Source for Broken {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if off + buf.len() as u64 <= self.ok_until {
            buf.fill(0);
            return Ok(buf.len());
        }
        Err(if self.gone {
            std::io::Error::from_raw_os_error(if cfg!(windows) { 21 } else { 19 })
        } else {
            std::io::Error::other("bad sector")
        })
    }
    fn describe(&self) -> String {
        "broken".into()
    }
}

fn scan_err(src: &Broken) -> String {
    let opts = Opts {
        start: 0,
        end: u64::MAX,
        stride: 512,
        types: vec![],
        skip_found: true,
        stop: None,
        ranges: None,
        ..Default::default()
    };
    carve::scan(src, &opts, |_| Ok(()), |_| {})
        .unwrap_err()
        .to_string()
}

#[test]
fn deep_scan_stops_when_the_drive_disappears() {
    let e = scan_err(&Broken {
        len: 1 << 30,
        ok_until: 8 << 20,
        gone: true,
    });
    assert!(e.contains("stopped responding at 0x400000"), "{e}");
}

#[test]
fn deep_scan_stops_after_a_long_dead_stretch() {
    let e = scan_err(&Broken {
        len: 1 << 30,
        ok_until: 4 << 20,
        gone: false,
    });
    assert!(e.contains("nothing could be read for 256 MiB"), "{e}");
}

#[test]
fn read_ahead_and_min_size_across_chunks() {
    // 13 MiB: files on both sides of the 4 MiB chunk edges, one straddling an edge
    let mut disk = vec![0u8; 13 << 20];
    let (j, p) = (jpeg(), png());
    let places = [
        4096usize,
        (4 << 20) - 1024,
        (4 << 20) + 8192,
        (8 << 20) - 512,
        (12 << 20) + 4096,
    ];
    for (k, &at) in places.iter().enumerate() {
        let d = if k % 2 == 0 { &j } else { &p };
        disk[at..at + d.len()].copy_from_slice(d);
    }
    let src = MemSource(disk);
    let run = |read_ahead, stride, min_size| {
        let mut got = Vec::new();
        let opts = Opts {
            stride,
            read_ahead,
            min_size,
            ..Default::default()
        };
        carve::scan(
            &src,
            &opts,
            |f| {
                got.push((f.offset, f.ext));
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        got
    };
    let want: Vec<(u64, &str)> = places
        .iter()
        .enumerate()
        .map(|(k, &at)| (at as u64, if k % 2 == 0 { "jpg" } else { "png" }))
        .collect();
    assert_eq!(run(false, 512, 32), want);
    assert_eq!(run(true, 512, 32), want);
    assert_eq!(run(true, 1, 32), want);
    // nothing in this disk is as big as 1 MiB
    assert!(run(true, 512, 1 << 20).is_empty());
}

/// Stopping a scan at any chunk and going on from its checkpoint (also after a trip
/// through a file) finds exactly what one scan finds, in the same order.
#[test]
fn stopped_scan_goes_on() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let mut disk = vec![0u8; 21 << 20];
    let files = [jpeg(), png(), gif(), docx(), pdf(), wav(), mp4(), sqlite()];
    let mut at = 512;
    for k in 0.. {
        let f = &files[k % files.len()];
        if at + f.len() > disk.len() {
            break;
        }
        disk[at..at + f.len()].copy_from_slice(f);
        at = (at + f.len()).next_multiple_of(512) + 300 * 1024;
    }
    // one file across the edge of the first chunk
    let long = [jpeg(), vec![0; 100]].concat();
    disk[(4 << 20) - 1024..][..long.len()].copy_from_slice(&long);
    let src = MemSource(disk);
    let whole = {
        let mut v = Vec::new();
        let take = |f: &Found| {
            v.push(f.clone());
            Ok(())
        };
        carve::scan(&src, &Opts::default(), take, |_| {}).unwrap();
        v
    };
    assert!(whole.len() > 40);
    let mut state = carve::Checkpoint::default().to_text();
    let mut got = Vec::new();
    let mut runs = 0;
    loop {
        runs += 1;
        let cp = Arc::new(Mutex::new(carve::Checkpoint::from_text(&state).unwrap()));
        let stop = Arc::new(AtomicBool::new(false));
        let opts = Opts {
            stop: Some(stop.clone()),
            checkpoint: Some(cp.clone()),
            ..Default::default()
        };
        let take = |f: &Found| {
            got.push(f.clone());
            Ok(())
        };
        let n = carve::scan(&src, &opts, take, |_| stop.store(true, Ordering::Relaxed)).unwrap();
        assert_eq!(n, got.len() as u64);
        let cp = cp.lock().unwrap();
        if cp.pos >= src.0.len() as u64 {
            break;
        }
        assert!(!cp.done);
        state = cp.to_text();
    }
    assert!(runs >= 5, "{runs}");
    let key = |v: &[Found]| -> Vec<_> {
        v.iter()
            .map(|f| (f.offset, f.size, f.ext, f.more.clone()))
            .collect()
    };
    assert_eq!(key(&got), key(&whole));
}
