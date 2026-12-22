//! Files stored in pieces: JPEGs split by other files' data (baseline, progressive,
//! in three pieces, joined with another photo, and fragmented by a real FAT
//! allocator), and camera videos whose index ended up away from their data, or whose
//! data is itself in pieces.

use frecov::carve::{self, Found, Opts};
use frecov::device::MemSource;
use std::io::Write;

/// Deterministic noise.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u8
    }
    fn fill(&mut self, b: &mut [u8]) {
        b.iter_mut().for_each(|x| *x = self.next());
    }
}

/// A real baseline JPEG, big enough to span many 4 KiB clusters.
fn photo(seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed);
    let (w, h) = (480u32, 360u32);
    let mut px = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let n = rng.next() / 4;
            px.extend([(x / 2) as u8 ^ n, (y / 2) as u8 + n, ((x + y) / 4) as u8]);
        }
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
        .encode(&px, w, h, image::ExtendedColorType::Rgb8)
        .unwrap();
    out
}

/// The same kind of picture written progressively (several scans, refined in passes).
fn progressive_photo(seed: u64) -> Vec<u8> {
    let p = photo(seed);
    let img = image::load_from_memory(&p).unwrap().to_rgb8();
    let mut out = Vec::new();
    let mut e = jpeg_encoder::Encoder::new(&mut out, 90);
    e.set_progressive(true);
    e.encode(img.as_raw(), 480, 360, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    out
}

fn scan_with(disk: Vec<u8>, opts: Opts) -> (MemSource, Vec<Found>) {
    let src = MemSource(disk);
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
    (src, got)
}

fn scan(disk: Vec<u8>, fragments: bool) -> (MemSource, Vec<Found>) {
    scan_with(
        disk,
        Opts {
            fragments,
            ..Default::default()
        },
    )
}

/// Lay `file` on a disk in the given pieces (disk offset, length).
fn lay(disk: &mut [u8], file: &[u8], pieces: &[(usize, usize)]) {
    let mut q = 0;
    for &(at, n) in pieces {
        disk[at..at + n].copy_from_slice(&file[q..q + n]);
        q += n;
    }
    assert_eq!(q, file.len());
}

fn as_pieces(f: &Found) -> Vec<(usize, usize)> {
    f.pieces()
        .iter()
        .map(|&(a, n)| (a as usize, n as usize))
        .collect()
}
fn extracted(src: &MemSource, f: &Found) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("out");
    carve::extract(src, f, &p).unwrap();
    std::fs::read(p).unwrap()
}

#[test]
fn jpeg_split_by_other_data_is_rebuilt() {
    const C: usize = 4096;
    let split = photo(1);
    let whole = photo(2);
    assert!(
        split.len() > 12 * C,
        "test photo too small: {}",
        split.len()
    );
    let mut disk = vec![0u8; 4 << 20];
    // first 9 clusters, 6 clusters of someone else's data, then the rest
    let at = 16 * C;
    let first = 9 * C;
    let gap = 6 * C;
    disk[at..at + first].copy_from_slice(&split[..first]);
    Rng(7).fill(&mut disk[at + first..at + first + gap]);
    let at2 = at + first + gap;
    disk[at2..at2 + split.len() - first].copy_from_slice(&split[first..]);
    // and an intact photo after it
    let at3 = (at2 + split.len()).div_ceil(C) * C + 8 * C;
    disk[at3..at3 + whole.len()].copy_from_slice(&whole);

    let (src, got) = scan(disk.clone(), true);
    let f = got
        .iter()
        .find(|f| f.offset == at as u64)
        .expect("split photo found");
    assert_eq!(f.ext, "jpg");
    assert_eq!(f.size, split.len() as u64);
    assert_eq!(
        f.more,
        vec![(at2 as u64, (split.len() - first) as u64)],
        "second piece"
    );
    assert_eq!(extracted(&src, f), split);
    let w = got
        .iter()
        .find(|f| f.offset == at3 as u64)
        .expect("intact photo");
    assert_eq!((w.size, w.more.len()), (whole.len() as u64, 0));
    assert_eq!(extracted(&src, w), whole);

    // without rebuilding, the split photo is never right
    let (src, old) = scan(disk, false);
    if let Some(f) = old.iter().find(|f| f.offset == at as u64) {
        assert_ne!(extracted(&src, f), split);
    }
}

#[test]
fn damaged_jpeg_is_kept_as_before() {
    // the rest of the photo is gone: nothing to join, it stays one piece
    let p = photo(3);
    let mut disk = vec![0u8; 2 << 20];
    let at = 8192;
    disk[at..at + p.len()].copy_from_slice(&p);
    Rng(9).fill(&mut disk[at + 5 * 4096..at + 9 * 4096]);
    let (_, got) = scan(disk, true);
    if let Some(f) = got.iter().find(|f| f.offset == at as u64) {
        assert!(f.more.is_empty());
    }
}
#[test]
fn jpeg_in_three_pieces_is_rebuilt() {
    const C: usize = 4096;
    let p = photo(21);
    let mut disk = vec![0u8; 4 << 20];
    Rng(3).fill(&mut disk[..]);
    let at = 32 * C;
    let (n1, n2) = (5 * C, 4 * C);
    let pieces = [
        (at, n1),
        (at + n1 + 3 * C, n2),
        (at + n1 + 3 * C + n2 + 7 * C, p.len() - n1 - n2),
    ];
    lay(&mut disk, &p, &pieces);
    let (src, got) = scan(disk, true);
    let f = got.iter().find(|f| f.offset == at as u64).expect("photo");
    assert_eq!(as_pieces(f), pieces);
    assert_eq!(extracted(&src, f), p);
}

#[test]
fn progressive_jpeg_split_is_rebuilt() {
    const C: usize = 4096;
    let p = progressive_photo(31);
    assert!(p.len() > 12 * C, "test photo too small: {}", p.len());
    let mut disk = vec![0u8; 4 << 20];
    let at = 16 * C;
    let pieces = [(at, 6 * C), (at + 11 * C, p.len() - 6 * C)];
    Rng(8).fill(&mut disk[at + 6 * C..at + 11 * C]);
    lay(&mut disk, &p, &pieces);
    let (src, got) = scan(disk, true);
    let f = got.iter().find(|f| f.offset == at as u64).expect("photo");
    assert_eq!(as_pieces(f), pieces);
    assert_eq!(extracted(&src, f), p);
}

#[test]
fn jpeg_joined_with_another_photo_is_found_when_decoding_all() {
    // the gap is the middle of another photo made the same way: it decodes without
    // errors, so only the brightness of the rows shows the join
    const C: usize = 4096;
    let (p, other) = (photo(41), photo(42));
    let mut disk = vec![0u8; 4 << 20];
    let at = 16 * C;
    let gap = 4 * C;
    let pieces = [(at, 6 * C), (at + 6 * C + gap, p.len() - 6 * C)];
    disk[at + 6 * C..at + 6 * C + gap].copy_from_slice(&other[3 * C..3 * C + gap]);
    lay(&mut disk, &p, &pieces);
    let (src, got) = scan_with(
        disk,
        Opts {
            decode_all: true,
            ..Default::default()
        },
    );
    let f = got.iter().find(|f| f.offset == at as u64).expect("photo");
    assert_eq!(as_pieces(f), pieces);
    assert_eq!(extracted(&src, f), p);
}

/// A FAT volume where the filesystem's own allocator split a photo: files are written
/// until the volume is full, three of them are deleted, and the photo is written into
/// the holes they left, then deleted too.
#[test]
fn jpeg_fragmented_by_fat_allocator_is_rebuilt() {
    const C: usize = 4096;
    let p = photo(51);
    let mut img = std::io::Cursor::new(vec![0u8; 32 << 20]);
    fatfs::format_volume(
        &mut img,
        fatfs::FormatVolumeOptions::new()
            .bytes_per_cluster(C as u32)
            .fat_type(fatfs::FatType::Fat16),
    )
    .unwrap();
    {
        let fs = fatfs::FileSystem::new(&mut img, fatfs::FsOptions::new()).unwrap();
        let root = fs.root_dir();
        let noise = |seed, n| {
            let mut v = vec![0u8; n];
            Rng(seed).fill(&mut v);
            v
        };
        let hole = p.len().div_ceil(C) / 3 + 1;
        for (k, n) in [3, hole, 2, hole, 3, hole].into_iter().enumerate() {
            let mut f = root.create_file(&format!("f{k}.bin")).unwrap();
            f.write_all(&noise(60 + k as u64, n * C)).unwrap();
        }
        let mut fill = root.create_file("fill.bin").unwrap();
        let chunk = noise(70, C);
        while fill.write_all(&chunk).is_ok() {}
        drop(fill);
        for k in [1, 3, 5] {
            root.remove(&format!("f{k}.bin")).unwrap();
        }
        root.create_file("photo.jpg")
            .unwrap()
            .write_all(&p)
            .unwrap();
        root.remove("photo.jpg").unwrap();
        drop(root);
        fs.unmount().unwrap();
    }
    let disk = img.into_inner();
    let start = disk
        .windows(64)
        .position(|w| w == &p[..64])
        .expect("photo on the volume");
    assert!(
        disk.get(start..start + p.len()) != Some(&p[..]),
        "the allocator did not fragment the photo"
    );
    let src = MemSource(disk.clone());
    let grids = frecov::fs::cluster_grids(&src, &frecov::partition::scan(&src));
    assert!(!grids.is_empty(), "cluster layout read from the volume");
    let (src, got) = scan_with(
        disk,
        Opts {
            grids,
            ..Default::default()
        },
    );
    let f = got
        .iter()
        .find(|f| f.offset == start as u64)
        .expect("photo");
    assert_eq!(f.pieces().len(), 3, "{:?}", f.pieces());
    assert_eq!(extracted(&src, f), p);
}

fn mp4_box(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(ty);
    v.extend_from_slice(body);
    v
}

fn full_box(ty: &[u8; 4], words: &[u32]) -> Vec<u8> {
    let mut body = vec![0u8; 4]; // version and flags
    for w in words {
        body.extend_from_slice(&w.to_be_bytes());
    }
    mp4_box(ty, &body)
}

/// A camera clip: `ftyp` + `mdat`, and its `moov` separately.
fn clip() -> (Vec<u8>, Vec<u8>) {
    let mut ftyp_body = b"isom".to_vec();
    ftyp_body.extend_from_slice(&0x200u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"isommp41");
    let ftyp = mp4_box(b"ftyp", &ftyp_body);
    let mut payload = vec![0u8; 60_000];
    Rng(11).fill(&mut payload);
    let mut head = ftyp.clone();
    head.extend(mp4_box(b"mdat", &payload));
    let start = (ftyp.len() + 8) as u32;
    // 6 chunks of 2 samples of 5000 bytes
    let mut stco = vec![6u32];
    stco.extend((0..6).map(|k| start + k * 10_000));
    let stbl = [
        full_box(b"stsc", &[1, 1, 2, 1]),
        full_box(b"stsz", &[5000, 12]),
        full_box(b"stco", &stco),
    ]
    .concat();
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
    let trak = mp4_box(b"trak", &mp4_box(b"mdia", &minf));
    let moov = mp4_box(b"moov", &[mp4_box(b"mvhd", &[0u8; 100]), trak].concat());
    (head, moov)
}

fn video_disk(head: &[u8], moov: &[u8]) -> Vec<u8> {
    let mut disk = vec![0u8; 2 << 20];
    let at = 64 << 10;
    disk[at..at + head.len()].copy_from_slice(head);
    Rng(5).fill(&mut disk[at + head.len()..at + head.len() + 4096]);
    disk[1 << 20..(1 << 20) + moov.len()].copy_from_slice(moov);
    disk
}

#[test]
fn video_is_joined_with_its_index() {
    let (head, moov) = clip();
    let disk = video_disk(&head, &moov);
    let (src, got) = scan(disk.clone(), true);
    let f = got
        .iter()
        .find(|f| f.offset == 64 << 10)
        .expect("video found");
    assert_eq!(f.ext, "mp4");
    assert_eq!(f.more, vec![(1 << 20, moov.len() as u64)]);
    assert_eq!(extracted(&src, f), [head, moov].concat());

    let (_, old) = scan(disk, false);
    assert!(old.iter().all(|f| f.offset != 64 << 10));
}

#[test]
fn index_of_another_clip_is_not_used() {
    let (head, mut moov) = clip();
    // an index whose last chunk is one sample short: it describes a different clip
    let pos = moov.windows(4).position(|w| w == b"stsz").expect("stsz");
    moov[pos + 12..pos + 16].copy_from_slice(&11u32.to_be_bytes());
    let (_, got) = scan(video_disk(&head, &moov), true);
    assert!(got.iter().all(|f| f.offset != 64 << 10));
}

/// A clip with an H.264 track: each sample is a chain of length-prefixed NAL units.
fn h264_clip() -> (Vec<u8>, Vec<u8>) {
    let mut ftyp_body = b"isom".to_vec();
    ftyp_body.extend_from_slice(&0x200u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"isomavc1");
    let ftyp = mp4_box(b"ftyp", &ftyp_body);
    let mut rng = Rng(77);
    let (mut payload, mut sizes) = (Vec::new(), Vec::new());
    for k in 0..40u32 {
        let start = payload.len();
        for n in 0..(1 + k % 3) {
            let len = 1500 + ((k * 7919 + n * 131) % 3000) as usize;
            payload.extend_from_slice(&(len as u32).to_be_bytes());
            payload.push(if k % 10 == 0 { 0x65 } else { 0x41 });
            let mut body = vec![0u8; len - 1];
            rng.fill(&mut body);
            payload.extend_from_slice(&body);
        }
        sizes.push((payload.len() - start) as u32);
    }
    let mut head = ftyp.clone();
    head.extend(mp4_box(b"mdat", &payload));
    let start = (ftyp.len() + 8) as u32;
    // one chunk of 40 samples
    let mut stsz = vec![0u32, sizes.len() as u32];
    stsz.extend(&sizes);
    let avcc = [1u8, 0x64, 0, 0x28, 0xFF, 0xE0, 0];
    let mut entry = vec![0u8; 78];
    entry[7] = 1; // data reference index
    entry.extend(mp4_box(b"avcC", &avcc));
    let mut stsd = vec![0u8, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend(mp4_box(b"avc1", &entry));
    let stbl = [
        mp4_box(b"stsd", &stsd),
        full_box(b"stsc", &[1, 1, 40, 1]),
        full_box(b"stsz", &stsz),
        full_box(b"stco", &[1, start]),
    ]
    .concat();
    let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
    let trak = mp4_box(b"trak", &mp4_box(b"mdia", &minf));
    let moov = mp4_box(b"moov", &[mp4_box(b"mvhd", &[0u8; 100]), trak].concat());
    (head, moov)
}

#[test]
fn video_data_in_pieces_is_followed() {
    const C: usize = 4096;
    let (head, moov) = h264_clip();
    assert!(head.len() > 20 * C, "clip too small: {}", head.len());
    let mut disk = vec![0u8; 4 << 20];
    Rng(13).fill(&mut disk[..]);
    let at = 16 * C;
    let (n1, n2) = (7 * C, 9 * C);
    let pieces = [
        (at, n1),
        (at + n1 + 5 * C, n2),
        (at + n1 + 5 * C + n2 + 11 * C, head.len() - n1 - n2),
    ];
    lay(&mut disk, &head, &pieces);
    let mat = 2 << 20;
    disk[mat..mat + moov.len()].copy_from_slice(&moov);
    let (src, got) = scan(disk, true);
    let f = got.iter().find(|f| f.offset == at as u64).expect("video");
    let mut want = pieces.to_vec();
    want.push((mat, moov.len()));
    assert_eq!(as_pieces(f), want);
    assert_eq!(extracted(&src, f), [head, moov].concat());
}

/// `cargo test --release --test fragments -- --ignored --nocapture`
#[test]
fn jpeg_piece_before_the_first_one_is_found() {
    const C: usize = 4096;
    let p = photo(81);
    let mut disk = vec![0u8; 4 << 20];
    Rng(82).fill(&mut disk[..]);
    // the middle of the photo sits before its start
    let pieces = [(60 * C, 5 * C), (20 * C, 6 * C), (90 * C, p.len() - 11 * C)];
    lay(&mut disk, &p, &pieces);
    let (src, got) = scan(disk, true);
    let f = got.iter().find(|f| f.offset == 60 * C as u64);
    let f = f.expect("photo");
    assert_eq!(as_pieces(f), pieces);
    assert_eq!(extracted(&src, f), p);
}

#[test]
fn video_in_pieces_out_of_order_with_its_index_attached() {
    // the usual layout: the index follows the last frame at any byte, not on a cluster
    const C: usize = 4096;
    let (head, moov) = h264_clip();
    let clip = [head, moov].concat();
    let mut disk = vec![0u8; 4 << 20];
    let (n1, n2) = (7 * C, 9 * C);
    let pieces = [
        (200 * C, n1),
        (100 * C, n2),
        (300 * C, clip.len() - n1 - n2),
    ];
    lay(&mut disk, &clip, &pieces);
    let (src, got) = scan(disk, true);
    let f = got.iter().find(|f| f.offset == 200 * C as u64);
    let f = f.expect("video");
    assert_eq!(as_pieces(f), pieces);
    assert_eq!(extracted(&src, f), clip);
}

/// Scan a split `file` with random wrong bytes in it: any result will do, as long as
/// it stays on the disk.
fn scan_corrupted(file: &[u8], seed: u64) {
    const C: usize = 4096;
    let mut rng = Rng(seed);
    let mut below = |n: usize| (0..4).fold(0, |a, _| a << 8 | rng.next() as usize) % n;
    for round in 0..20 {
        let mut disk = vec![0u8; 1 << 20];
        let mut f = file.to_vec();
        // headers and the index are where wrong values do the most harm
        for _ in 0..1 + below(6) {
            let at = match below(3) {
                0 => below(700),
                1 => f.len() - 1 - below(700),
                _ => below(f.len()),
            };
            f[at] = [0, 0xFF, 0x7F, below(256) as u8][below(4)];
        }
        let n = (1 + below(8)) * C;
        let pieces = [(16 * C, n), (16 * C + n + 3 * C, f.len() - n)];
        lay(&mut disk, &f, &pieces);
        let decode_all = round % 2 == 0;
        let (src, got) = scan_with(
            disk,
            Opts {
                decode_all,
                ..Default::default()
            },
        );
        for f in &got {
            for (at, n) in f.pieces() {
                assert!(at + n <= src.0.len() as u64, "round {round}: {f:?}");
            }
        }
    }
}

#[test]
fn corrupt_jpeg_does_not_panic() {
    scan_corrupted(&photo(91), 93);
}

#[test]
fn corrupt_progressive_jpeg_does_not_panic() {
    scan_corrupted(&progressive_photo(92), 94);
}

#[test]
fn corrupt_video_does_not_panic() {
    let (head, moov) = h264_clip();
    scan_corrupted(&[head, moov].concat(), 95);
}

#[test]
#[ignore]
fn speed_of_checking_photos() {
    let photos: Vec<Vec<u8>> = (0..8).map(|i| photo(100 + i)).collect();
    let mut disk = Vec::new();
    while disk.len() < 256 << 20 {
        for p in &photos {
            disk.extend_from_slice(p);
            disk.resize(disk.len().div_ceil(4096) * 4096, 0);
        }
    }
    for (fragments, decode_all) in [(false, false), (true, false), (true, true)] {
        let src = MemSource(disk.clone());
        let opts = Opts {
            fragments,
            decode_all,
            ..Default::default()
        };
        let mut found = 0;
        let t = std::time::Instant::now();
        let count = |_: &carve::Found| {
            found += 1;
            Ok(())
        };
        carve::scan(&src, &opts, count, |_| {}).unwrap();
        println!(
            "fragments {fragments}, decode all {decode_all}: {found} photos, {} MiB in {:?}",
            disk.len() >> 20,
            t.elapsed()
        );
    }
}

/// A PNG picture with one long IDAT chunk or many short ones.
fn picture(seed: u64, chunk: usize) -> Vec<u8> {
    let mut px = vec![0u8; 200 * 150 * 3];
    Rng(seed).fill(&mut px);
    let mut raw = Vec::new();
    for row in px.chunks(200 * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let data = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut add = |ty: &[u8; 4], data: &[u8]| {
        v.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let body = [ty, data].concat();
        v.extend_from_slice(&body);
        v.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
    };
    add(b"IHDR", &[0, 0, 0, 200, 0, 0, 0, 150, 8, 2, 0, 0, 0]);
    for d in data.chunks(chunk) {
        add(b"IDAT", d);
    }
    add(b"IEND", &[]);
    v
}

/// A Word document: deflated entries, one stored picture, and one entry whose size comes
/// after its data.
fn document(seed: u64) -> Vec<u8> {
    let mut text = String::new();
    let mut rng = Rng(seed);
    for _ in 0..60_000 {
        text.push((b'a' + rng.next() % 26) as char);
    }
    let picture = picture(seed + 1, 8192);
    let files: [(&str, &[u8], bool, bool); 4] = [
        ("[Content_Types].xml", b"<Types></Types>", true, false),
        ("word/document.xml", text.as_bytes(), true, false),
        ("word/media/image1.png", &picture, false, false),
        ("word/styles.xml", &text.as_bytes()[..30_000], true, true),
    ];
    let (mut v, mut dir) = (Vec::new(), Vec::new());
    for (name, data, packed, later) in files {
        let at = v.len() as u32;
        let body = match packed {
            true => miniz_oxide::deflate::compress_to_vec(data, 6),
            false => data.to_vec(),
        };
        let crc = crc32fast::hash(data);
        let sizes = [crc, body.len() as u32, data.len() as u32].map(u32::to_le_bytes);
        let sizes = sizes.concat();
        let mut h = vec![20, 0, if later { 8 } else { 0 }, 0];
        h.extend_from_slice(&[if packed { 8 } else { 0 }, 0, 0, 0, 0x21, 0x58]);
        v.extend_from_slice(b"PK\x03\x04");
        v.extend_from_slice(&h);
        v.extend_from_slice(if later { &[0; 12] } else { &sizes });
        v.extend_from_slice(&[name.len() as u8, 0, 0, 0]);
        v.extend_from_slice(name.as_bytes());
        v.extend_from_slice(&body);
        if later {
            v.extend_from_slice(b"PK\x07\x08");
            v.extend_from_slice(&sizes);
        }
        dir.extend_from_slice(b"PK\x01\x02\x14\0");
        dir.extend_from_slice(&h);
        dir.extend_from_slice(&sizes);
        dir.extend_from_slice(&[name.len() as u8, 0]);
        dir.extend_from_slice(&[0; 12]);
        dir.extend_from_slice(&at.to_le_bytes());
        dir.extend_from_slice(name.as_bytes());
    }
    let at = v.len() as u32;
    v.extend_from_slice(&dir);
    v.extend_from_slice(b"PK\x05\x06\0\0\0\0\x04\0\x04\0");
    v.extend_from_slice(&(dir.len() as u32).to_le_bytes());
    v.extend_from_slice(&at.to_le_bytes());
    v.extend_from_slice(&[0, 0]);
    v
}

/// Every place `file` can be cut in two, and a few layouts of three pieces or out of
/// order, whose first two are `three` clusters long. What is between the pieces is noise or a part of `other`.
fn check_pieces(file: &[u8], ext: &str, other: &[u8], three: Option<(usize, usize)>) {
    const C: usize = 4096;
    let clusters = file.len().div_ceil(C);
    let at = 64 * C;
    let mut layouts: Vec<Vec<(usize, usize)>> = (1..clusters)
        .map(|k| vec![(at, k * C), (at + (k + 5) * C, file.len() - k * C)])
        .collect();
    let (a, b) = three.map_or((C, C), |t| (t.0 * C, t.1 * C));
    let rest = file.len() - a - b;
    layouts.push(vec![
        (at, a),
        (at + a + 9 * C, b),
        (at + a + b + 20 * C, rest),
    ]);
    layouts.push(vec![(at, a), (at + a + 60 * C, b), (at + a + 3 * C, rest)]);
    layouts.push(vec![(at, a + b), (at - 60 * C, rest)]);
    let n = if three.is_some() {
        layouts.len()
    } else {
        clusters - 1
    };
    for (i, pieces) in layouts.iter().take(n).enumerate() {
        let mut disk = vec![0u8; 2 << 20];
        if i % 2 == 0 {
            Rng(i as u64 + 5).fill(&mut disk);
        } else {
            let n = other.len() / C * C - 2 * C;
            for k in 0..(disk.len() / n) {
                disk[k * n..(k + 1) * n].copy_from_slice(&other[2 * C..2 * C + n]);
            }
        }
        if pieces
            .windows(2)
            .any(|p| p[0].0 + p[0].1 > p[1].0 && p[1].0 + p[1].1 > p[0].0)
        {
            continue; // the pieces of this layout would overlap
        }
        lay(&mut disk, file, pieces);
        let (src, got) = scan(disk, true);
        let f = got
            .iter()
            .find(|f| f.offset == at as u64)
            .unwrap_or_else(|| panic!("{ext} in {pieces:?} not found"));
        assert_eq!(f.ext, ext, "{pieces:?}");
        assert!(extracted(&src, f) == file, "{pieces:?}: {:?}", f.pieces());
    }
}

#[test]
fn png_in_pieces_is_rebuilt() {
    check_pieces(&picture(5, 8192), "png", &picture(6, 8192), Some((7, 5)));
    // one chunk with all the data: only one switch can be placed in it
    check_pieces(&picture(5, 1 << 20), "png", &picture(6, 8192), None);
}

#[test]
fn document_in_pieces_is_rebuilt() {
    check_pieces(&document(7), "docx", &document(9), Some((5, 12)));
}

#[test]
fn damaged_png_and_document_are_not_made_up() {
    for file in [picture(5, 8192), document(7)] {
        let mut disk = vec![0u8; 4 << 20];
        disk[8192..8192 + file.len()].copy_from_slice(&file);
        Rng(9).fill(&mut disk[8192 + 5 * 4096..8192 + 9 * 4096]);
        let (_, got) = scan(disk, true);
        assert!(got.iter().all(|f| f.more.is_empty()));
    }
}

#[test]
fn corrupt_png_and_document_do_not_panic() {
    scan_corrupted(&picture(5, 8192), 77);
    scan_corrupted(&document(7), 78);
}
