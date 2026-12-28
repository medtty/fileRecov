//! Undelete on ext4 and ext3 volumes made by `fixtures/make_ext.py`: the deleted files'
//! inodes, index blocks and names are wiped, and only the journal still has them.

use frecov::device::{MemSource, SubSource};
use frecov::fs::{self, ext, lost, FoundFile, Status};
use frecov::partition::{self, FsKind};

fn volume(z: &[u8]) -> MemSource {
    MemSource(miniz_oxide::inflate::decompress_to_vec_zlib(z).unwrap())
}

fn volumes() -> [MemSource; 2] {
    [
        volume(include_bytes!("fixtures/ext4.img.z")),
        volume(include_bytes!("fixtures/ext3.img.z")),
    ]
}

fn content(name: &str, size: usize) -> Vec<u8> {
    let mut v = Vec::new();
    if name.ends_with(".jpg") {
        v.extend_from_slice(b"\xff\xd8\xff\xe0");
    }
    for i in 0..size / 8 {
        v.extend_from_slice(format!("{name} {i:06}\n").as_bytes());
    }
    v.resize(size, 0);
    v
}

fn recovered(src: &MemSource, f: &FoundFile) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("x");
    fs::recover(src, f, &out).unwrap();
    std::fs::read(out).unwrap()
}

#[test]
fn deleted_files_come_back_from_the_journal() {
    for src in volumes() {
        let files = ext::open(&src).unwrap().scan(false, |_, _| true).unwrap();
        let get = |p: &str| {
            files
                .iter()
                .find(|f| f.path == p)
                .unwrap_or_else(|| panic!("{p} missing: {files:#?}"))
        };
        assert_eq!(files.len(), 4, "{files:#?}");
        for (name, size) in [("Docs/report.txt", 9000), ("Docs/Trip/beach.jpg", 30000)] {
            let f = get(name);
            assert_eq!((f.status, f.deleted), (Status::Good, true));
            assert!(recovered(&src, f) == content(name, size), "{name}");
        }

        // blocks 20..=24, 60..=64 … are holes
        let mut want = content("Docs/big.bin", 400_000);
        for k in (20..380).step_by(40) {
            want[k * 1024..(k + 5) * 1024].fill(0);
        }
        let big = get("Docs/big.bin");
        assert_eq!(big.status, Status::Good);
        assert!(recovered(&src, big) == want, "{:?}", big.extents);

        // two of its blocks are in use again: they are not taken for the file's
        let mut want = content("Docs/lost.bin", 5000);
        want[1024..3072].fill(0);
        let lost = get("Docs/lost.bin");
        assert_eq!(lost.status, Status::Partial);
        assert!(recovered(&src, lost) == want);
    }
}

/// The volumes really are wiped: without the journal nothing is left to go by.
#[test]
fn nothing_without_the_journal() {
    for mut src in volumes() {
        let magic = [0xC0, 0x3B, 0x39, 0x98];
        while let Some(k) = src.0.windows(4).position(|w| w == magic) {
            src.0[k] = 0;
        }
        let files = ext::open(&src).unwrap().scan(false, |_, _| true).unwrap();
        assert!(files.is_empty(), "{files:#?}");
    }
}

#[test]
fn live_files_and_free_space() {
    for src in volumes() {
        let parts = partition::scan(&src);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].fs, FsKind::Ext);
        let all = ext::open(&src).unwrap().scan(true, |_, _| true).unwrap();
        let live: Vec<_> = all.iter().filter(|f| !f.deleted).collect();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].path, "keep.txt");
        assert_eq!(live[0].status, Status::Live);
        assert!(recovered(&src, live[0]) == content("keep.txt", 500));

        let (free, trimmed) = fs::unallocated(&src, &parts);
        assert_eq!(trimmed, 1);
        let is_free = |text: &[u8]| {
            let at = src.0.windows(text.len()).position(|w| w == text).unwrap() as u64;
            free.iter().any(|r| r.0 <= at && at < r.1)
        };
        assert!(is_free(b"Docs/report.txt 000000"));
        assert!(!is_free(b"keep.txt 000000"));
        assert_eq!(fs::cluster_grids(&src, &parts)[0].cluster, 1024);
    }
}

/// Damage anywhere in the metadata must not crash or hang the reader.
#[test]
fn damaged_volumes_do_not_panic() {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as usize
    };
    for src in volumes() {
        for round in 0..150 {
            let mut d = src.0.clone();
            for _ in 0..1 + round % 40 {
                // mostly where the metadata is
                let at = match next() % 4 {
                    0 => 1024 + next() % 1024,
                    1 => 2048 + next() % 1024,
                    _ => next() % (2 << 20),
                };
                d[at] = next() as u8;
            }
            let src = MemSource(d);
            if let Ok(e) = ext::open(&src) {
                for f in e.scan(true, |_, _| true).unwrap_or_default() {
                    if f.size < 1 << 24 {
                        let _ = fs::write_content(&src, &f, &mut std::io::sink());
                    }
                }
                e.free_ranges();
            }
        }
    }
}

/// The partition table and the first superblock are gone: the copies lead to the volume.
#[test]
fn deleted_partition() {
    const AT: usize = 1 << 20;
    for (k, MemSource(volume)) in volumes().into_iter().enumerate() {
        for gone in [0, 4096] {
            let mut d = vec![0u8; AT + volume.len() + 4096];
            d[AT..AT + volume.len()].copy_from_slice(&volume);
            d[AT..AT + gone].fill(0);
            let src = MemSource(d);
            let in_use = lost::InUse::read(&src, &[]);
            let all = (0, src.0.len() as u64);
            let found = lost::find(&src, &[], &in_use, all, &mut |_| true).unwrap();
            assert_eq!(found.len(), 1, "volume {k}, {gone}");
            let p = &found[0].part;
            assert_eq!((p.fs, p.start), (FsKind::Ext, AT as u64));
            let files = found[0].files(&src, &in_use, &mut |_, _| true).unwrap();
            let f = files.iter().find(|f| f.path == "Docs/report.txt").unwrap();
            assert_eq!(f.status, Status::Good);
            let sub = SubSource::new(&src, p.start, p.len);
            let mut got = Vec::new();
            fs::write_content(&sub, f, &mut got).unwrap();
            assert!(got == content("Docs/report.txt", 9000));
        }
    }
}
