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
