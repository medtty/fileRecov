//! Fragmentation stress test with files from real encoders. Not run by default: point
//! `FRECOV_STRESS_DIR` at a folder of .jpg/.mp4/.mov files and run
//!
//! `cargo test --release --test stress -- --ignored --nocapture`
//!
//! Every file is cut at random cluster boundaries and its pieces laid out with gaps of
//! noise, zeros, text or the middle of the other files. `FRECOV_STRESS_ROUNDS` sets the
//! number of layouts per file (default 6).
//! `FRECOV_STRESS_SHUFFLE` puts the pieces in random order, `FRECOV_STRESS_DECODE_ALL`
//! decodes every photo. "near" is a video with all its pieces where less than 5% of the
//! bytes differ.

use frecov::carve::{self, Grid, Opts};
use frecov::device::MemSource;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 11
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn gap(rng: &mut Rng, n: usize, others: &[&Vec<u8>]) -> (&'static str, Vec<u8>) {
    match rng.below(5) {
        0 => ("zeros", vec![0; n]),
        1 => ("noise", (0..n).map(|_| rng.next() as u8).collect()),
        2 => {
            let text = b"the quick brown fox jumps over the lazy dog, line after line.\r\n";
            ("text", text.iter().copied().cycle().take(n).collect())
        }
        _ => {
            let o = others[rng.below(others.len())];
            let at = rng.below(o.len() / 2) / 4096 * 4096 + 4096;
            ("file", o.iter().copied().cycle().skip(at).take(n).collect())
        }
    }
}

#[test]
#[ignore]
fn random_fragmentation() {
    let dir = std::env::var("FRECOV_STRESS_DIR").expect("set FRECOV_STRESS_DIR");
    let rounds: u64 = std::env::var("FRECOV_STRESS_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(6);
    let decode_all = std::env::var_os("FRECOV_STRESS_DECODE_ALL").is_some();
    let shuffled = std::env::var_os("FRECOV_STRESS_SHUFFLE").is_some();
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            let ext = p.extension()?.to_str()?.to_string();
            ["jpg", "mp4", "mov", "png", "zip", "docx"]
                .contains(&ext.as_str())
                .then(|| {
                    let name = p.file_name().unwrap().to_str().unwrap().to_string();
                    (name, std::fs::read(&p).unwrap())
                })
        })
        .collect();
    files.sort();
    // name -> exact, near, not rebuilt, wrong; and the longest scan
    type Score = BTreeMap<String, [u32; 4]>;
    let out: Mutex<(Score, (u128, String))> = Mutex::default();
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some((k, (name, file))) = {
            let k = next.fetch_add(1, Ordering::Relaxed);
            files.get(k).map(|f| (k, f))
        } {
            let others: Vec<&Vec<u8>> = files
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != k)
                .map(|(_, f)| &f.1)
                .collect();
            for round in 0..rounds {
                let mut rng = Rng(0x9E37_79B9 ^ ((k as u64 + 1) << 32) ^ ((round + 1) * 7919));
                let c = [4096usize, 8192, 32768][rng.below(3)];
                let total = file.len().div_ceil(c);
                let n = 2 + rng.below(4);
                let mut cuts: Vec<usize> = (1..n).map(|_| (1 + rng.below(total - 1)) * c).collect();
                cuts.sort();
                cuts.dedup();
                cuts.insert(0, 0);
                cuts.push(file.len());
                let parts: Vec<&[u8]> = cuts.windows(2).map(|w| &file[w[0]..w[1]]).collect();
                let mut order: Vec<usize> = (0..parts.len()).collect();
                if shuffled {
                    for i in (1..order.len()).rev() {
                        order.swap(i, rng.below(i + 1));
                    }
                }
                let mut disk = vec![0u8; 16 * c];
                let mut want = vec![(0u64, 0u64); parts.len()];
                let mut kinds = Vec::new();
                for &p in &order {
                    want[p] = (disk.len() as u64, parts[p].len() as u64);
                    disk.extend_from_slice(parts[p]);
                    disk.resize(disk.len().div_ceil(c) * c, 0);
                    let len = (1 + rng.below(24)) * c;
                    let (kind, g) = gap(&mut rng, len, &others);
                    kinds.push(kind);
                    disk.extend(g);
                }
                disk.resize(disk.len() + (1 << 20), 0);
                let grid = Grid {
                    start: 0,
                    end: disk.len() as u64,
                    base: 0,
                    cluster: c as u64,
                };
                let src = MemSource(disk);
                let opts = Opts {
                    grids: vec![grid],
                    decode_all,
                    ..Default::default()
                };
                let mut got = Vec::new();
                let t = std::time::Instant::now();
                let found = |f: &carve::Found| {
                    got.push(f.clone());
                    Ok(())
                };
                carve::scan(&src, &opts, found, |_| {}).unwrap();
                let ms = t.elapsed().as_millis();
                let f = got.iter().find(|f| f.offset == want[0].0);
                let bytes = |f: &carve::Found| {
                    f.pieces()
                        .iter()
                        .flat_map(|&(a, n)| src.0[a as usize..(a + n) as usize].iter().copied())
                        .collect::<Vec<u8>>()
                };
                // a cut inside a video frame can't always be placed exactly
                let near = |b: &[u8]| {
                    let off = b.iter().zip(file).filter(|(a, b)| a != b).count();
                    (name.ends_with("mp4") || name.ends_with("mov"))
                        && b.len() == file.len()
                        && off < file.len() / 20
                };
                let r = match f {
                    Some(f) if &bytes(f) == file => 0,
                    Some(f) if near(&bytes(f)) => 1,
                    Some(f) if !f.more.is_empty() => 3,
                    _ => 2,
                };
                let mut o = out.lock().unwrap();
                o.0.entry(name.clone()).or_default()[r] += 1;
                if ms > o.1 .0 {
                    o.1 = (ms, format!("{name} round {round}"));
                }
                if r != 0 {
                    println!(
                    "{} {name} round {round} ({c}, {ms} ms) gaps {kinds:?}\n    want {want:?}\n    got  {:?}",
                    ["", "NEAR  ", "MISSED", "WRONG "][r],
                    f.map(|f| f.pieces())
                );
                }
            }
        }
    };
    let workers = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1));
    std::thread::scope(|t| {
        for _ in 0..workers {
            t.spawn(work);
        }
    });
    let (score, slowest) = out.into_inner().unwrap();
    println!("\n{:<16} exact near missed wrong", "file");
    for (n, s) in &score {
        println!("{n:<16} {:>5} {:>4} {:>6} {:>5}", s[0], s[1], s[2], s[3]);
    }
    println!("slowest: {} ms, {}", slowest.0, slowest.1);
}
