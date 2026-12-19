//! Signature-based carving ("deep scan"): finds files by content, with no filesystem.
//! Like PhotoRec, headers are checked at sector boundaries by default; after a file is
//! found the scan jumps past it, so thumbnails inside photos are not reported twice.
//!
//! Files stored in pieces are rebuilt where the format allows checking the joins:
//! JPEG photos by decoding the picture data (`jpegfrag`), camera videos by matching
//! a standalone index to the video data it describes and checking each frame where
//! the index puts it (`mp4pair`).

mod jpegfrag;
mod mp4pair;
pub mod sigs;

pub use sigs::{Hit, Sig, SIGS};

use crate::device::{read_checked, read_tolerant, Source};
use crate::reader::Reader;
use anyhow::{bail, Result};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Opts {
    pub start: u64,
    pub end: u64,
    /// Check for headers every `stride` bytes (power of two; 512 = sector-aligned, 1 = every byte).
    pub stride: u64,
    /// Signature ids or extensions; empty = all.
    pub types: Vec<String>,
    /// Jump past each found file.
    pub skip_found: bool,
    /// Set to true from another thread to stop the scan early.
    pub stop: Option<Arc<AtomicBool>>,
    /// Only look for file starts inside these byte ranges (e.g. free space). `None` = all of
    /// `[start, end)`. Found files may still run past a range's end.
    pub ranges: Option<Vec<(u64, u64)>>,
    /// Files smaller than this are not reported (thumbnails, icons, junk). At least 32.
    pub min_size: u64,
    /// Stop after this many unreadable bytes in a row; 0 = never stop.
    pub dead_limit: u64,
    /// Read the next chunk while the current one is searched.
    pub read_ahead: bool,
    /// Rebuild photos and camera videos stored in pieces. Photos that look damaged are
    /// checked by decoding them.
    pub fragments: bool,
    /// Decode every photo, not only those that look damaged: slower, but also finds a
    /// photo joined with the middle of another photo, which looks whole.
    pub decode_all: bool,
    /// Cluster layout of the filesystems on the source; the pieces of a file start and
    /// end on cluster boundaries. Outside these, 4 KiB clusters from offset 0 are assumed.
    pub grids: Vec<Grid>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            start: 0,
            end: u64::MAX,
            stride: 512,
            types: Vec::new(),
            skip_found: true,
            stop: None,
            ranges: None,
            min_size: 32,
            dead_limit: DEAD_LIMIT,
            read_ahead: true,
            fragments: true,
            decode_all: false,
            grids: Vec::new(),
        }
    }
}

impl Opts {
    /// The ranges that will be searched, sorted, merged and clipped to `[start, end)`.
    pub fn plan(&self, src_len: u64) -> Vec<(u64, u64)> {
        let (lo, hi) = (self.start, self.end.min(src_len));
        let mut v: Vec<(u64, u64)> = match &self.ranges {
            None => vec![(lo, hi)],
            Some(r) => r
                .iter()
                .map(|&(a, b)| (a.max(lo), b.min(hi)))
                .filter(|r| r.0 < r.1)
                .collect(),
        };
        v.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len());
        for r in v {
            match out.last_mut() {
                Some(l) if r.0 <= l.1 => l.1 = l.1.max(r.1),
                _ => out.push(r),
            }
        }
        out
    }

    /// Bytes that will be searched.
    pub fn total(&self, src_len: u64) -> u64 {
        self.plan(src_len).iter().map(|r| r.1 - r.0).sum()
    }
}

/// Live counters reported while scanning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes of the plan searched so far, out of `total`.
    pub searched: u64,
    pub total: u64,
    /// Absolute offset the scan has reached.
    pub pos: u64,
    pub found: u64,
    /// Places where a file signature matched.
    pub candidates: u64,
    /// Signature matched but the file structure was invalid, too small, or filtered out.
    pub rejected: u64,
    /// Bytes that could not be read (zero-filled).
    pub read_errors: u64,
    /// Range being searched (1-based) and how many there are.
    pub range: usize,
    pub ranges: usize,
}

/// Where the clusters of one filesystem lie: boundaries at `base + k * cluster` for
/// offsets in `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub start: u64,
    pub end: u64,
    pub base: u64,
    pub cluster: u64,
}

struct Grids<'a>(&'a [Grid]);

impl Grids<'_> {
    fn at(&self, a: u64) -> (u64, u64) {
        self.0
            .iter()
            .find(|g| g.cluster > 0 && a >= g.base.max(g.start) && a < g.end)
            .map_or((0, 4096), |g| (g.base, g.cluster))
    }
}

impl jpegfrag::Grid for Grids<'_> {
    fn next_boundary(&self, at: u64) -> u64 {
        let (b, c) = self.at(at);
        b + (at - b).div_ceil(c) * c
    }
    fn prev_boundary(&self, at: u64) -> u64 {
        let (b, c) = self.at(at);
        b + (at - b) / c * c
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub offset: u64,
    /// Whole file, all pieces together.
    pub size: u64,
    pub ext: &'static str,
    /// For a file rebuilt from pieces: the pieces after the first, in order, as
    /// (offset, length). The first piece is the rest of `size`, at `offset`.
    pub more: Vec<(u64, u64)>,
}

impl Found {
    /// The pieces of the file on the source, in order: (offset, length).
    pub fn pieces(&self) -> Vec<(u64, u64)> {
        let mut v = vec![(self.offset, self.first_len())];
        v.extend_from_slice(&self.more);
        v
    }

    fn first_len(&self) -> u64 {
        self.size - self.more.iter().map(|p| p.1).sum::<u64>()
    }

    /// Where the first piece ends.
    pub fn first_end(&self) -> u64 {
        self.offset + self.first_len()
    }

    /// For a file rebuilt from pieces: "3 pieces at 0x…, 0x…, 0x…".
    pub fn pieces_note(&self) -> Option<String> {
        if self.more.is_empty() {
            return None;
        }
        let at: Vec<String> = self
            .pieces()
            .iter()
            .map(|p| format!("0x{:X}", p.0))
            .collect();
        Some(format!("{} pieces at {}", at.len(), at.join(", ")))
    }
}

/// Bytes `[off, off + len)`: from the chunk in memory where it has them, else the disk.
fn span(src: &dyn Source, at: u64, chunk: &[u8], off: u64, len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    let mut done = 0;
    if off >= at && off < at + chunk.len() as u64 {
        let s = (off - at) as usize;
        done = (chunk.len() - s).min(len);
        v[..done].copy_from_slice(&chunk[s..s + done]);
    }
    if done < len {
        let (got, _) = read_tolerant(src, off + done as u64, &mut v[done..]);
        v.resize(done + got, 0);
    }
    v
}

/// Check the JPEG at `off` by decoding it, and rebuild it from pieces when its data
/// runs into something else. `hit` is the size the structure walk found. Returns the
/// size and the pieces after the first, or None to reject it.
fn jpeg_pieces(
    r: &mut Reader,
    off: u64,
    lim: u64,
    hit: Option<u64>,
    read: &dyn Fn(u64, usize) -> Vec<u8>,
    grid: &dyn jpegfrag::Grid,
    decode_all: bool,
) -> Option<(u64, Vec<(u64, u64)>)> {
    use jpegfrag::End;
    let keep = hit.map(|n| (n, Vec::new()));
    let Some(j) = jpegfrag::parse(r, off, lim) else {
        return keep;
    };
    let d = j.data;
    let whole = |n: usize| Some((d + n as u64 - off, Vec::new()));
    let mut bad = None;
    if let Some(n) = hit.filter(|&n| off + n > d) {
        let data = read(d, (off + n - d) as usize);
        // decoding is slow next to reading: only photos that look wrong are decoded
        if !decode_all && jpegfrag::looks_whole(&j, &data) {
            return keep;
        }
        match jpegfrag::check(&j, &data) {
            End::Ok(n) => return whole(n),
            End::Bad(x) => {
                // no error until the end: joined with another photo's picture data,
                // which decodes too; the join shows in the brightness values
                let near_end = x + (64 << 10) > data.len();
                let hidden = near_end.then(|| jpegfrag::hidden_join(&j, &data)).flatten();
                bad = Some(hidden.unwrap_or(x))
            }
            End::More => return keep,
        }
    }
    // how far after the picture data starts the rest of the photo is looked for
    for window in [4u64 << 20, 48 << 20] {
        let data = read(d, lim.min(d + window).saturating_sub(d) as usize);
        let at = match bad {
            Some(x) => x,
            None => match jpegfrag::check(&j, &data) {
                End::Ok(n) => return whole(n),
                End::Bad(x) => x,
                End::More => continue,
            },
        };
        let more_to_read = (data.len() as u64) < lim - d && window < 48 << 20;
        if more_to_read && at + (1 << 20) > data.len() {
            continue; // the error is near the end of what was read
        }
        return match jpegfrag::rebuild(&j, off, &data, at, grid) {
            Some(p) => Some((p.iter().map(|x| x.1).sum(), p[1..].to_vec())),
            None => keep,
        };
    }
    keep
}

fn wanted(types: &[String], sig: &Sig) -> bool {
    types.is_empty()
        || types
            .iter()
            .any(|t| t == sig.id || sig.exts.contains(&t.as_str()))
}

fn keep(types: &[String], sig: &Sig, ext: &str) -> bool {
    types.is_empty() || types.iter().any(|t| t == sig.id || t == ext)
}

pub fn validate_types(types: &[String]) -> Result<()> {
    for t in types {
        if !SIGS
            .iter()
            .any(|s| s.id == t || s.exts.contains(&t.as_str()))
        {
            bail!("unknown type '{t}' (see `frecov types`)");
        }
    }
    Ok(())
}

/// A deep scan stops after this much unreadable data in a row, by default.
pub const DEAD_LIMIT: u64 = 256 << 20;

/// First magic byte of every wanted signature, by the offset it sits at. Almost every
/// position fails these one or two lookups, so the full signature checks run rarely.
struct Prefilter {
    groups: Vec<(usize, [bool; 256])>,
}

impl Prefilter {
    fn new(sigs: &[&Sig]) -> Self {
        let mut groups: Vec<(usize, [bool; 256])> = Vec::new();
        for s in sigs {
            let Some(&b) = s.magic.first() else { continue };
            match groups.iter_mut().find(|g| g.0 == s.magic_off) {
                Some(g) => g.1[b as usize] = true,
                None => {
                    let mut t = [false; 256];
                    t[b as usize] = true;
                    groups.push((s.magic_off, t));
                }
            }
        }
        Prefilter { groups }
    }

    fn maybe(&self, head: &[u8]) -> bool {
        self.groups
            .iter()
            .any(|(o, t)| head.get(*o).is_some_and(|&b| t[b as usize]))
    }
}

type ReadResult = io::Result<(usize, usize)>;

/// Scan `[opts.start, opts.end)` (or `opts.ranges`). `on_found` is called for each file;
/// `progress(&stats)` after each chunk (about every 4 MiB) and once at the end.
pub fn scan(
    src: &dyn Source,
    opts: &Opts,
    mut on_found: impl FnMut(&Found) -> Result<()>,
    mut progress: impl FnMut(&Stats),
) -> Result<u64> {
    const CHUNK: usize = 4 << 20;
    const PAD: usize = 64;
    let stride = opts.stride.max(1);
    if !stride.is_power_of_two() || stride > CHUNK as u64 {
        bail!("stride must be a power of two up to 4M");
    }
    let sigs: Vec<&Sig> = SIGS.iter().filter(|s| wanted(&opts.types, s)).collect();
    let pre = Prefilter::new(&sigs);
    let min_size = opts.min_size.max(32);
    let dead_limit = if opts.dead_limit == 0 {
        u64::MAX
    } else {
        opts.dead_limit
    };
    let mut buf = vec![0u8; CHUNK + PAD];
    // The next chunk is read on another thread while this one is searched.
    let mut spare = opts.read_ahead.then(|| vec![0u8; CHUNK + PAD]);
    let mut reader = Reader::new(src);
    let plan = opts.plan(src.len());
    let mut st = Stats {
        total: plan.iter().map(|r| r.1 - r.0).sum(),
        ranges: plan.len(),
        pos: plan.first().map_or(0, |r| r.0),
        ..Stats::default()
    };
    // End of the last found file: later ranges don't look for starts inside it.
    let mut skip_to = 0u64;
    // Bytes in a row that could not be read at all.
    let mut dead = 0u64;
    let grids = Grids(&opts.grids);
    // two-piece camera videos: starts without an index, and indexes on their own
    let pair_videos = opts.fragments && sigs.iter().any(|s| s.id == "mp4");
    let mut heads: Vec<mp4pair::Head> = Vec::new();
    let mut moovs: Vec<mp4pair::Moov> = Vec::new();
    let mut videos: Vec<(u64, u64)> = Vec::new();

    std::thread::scope(|scope| -> Result<()> {
        type Pending<'s> = (
            u64,
            usize,
            std::thread::ScopedJoinHandle<'s, (Vec<u8>, ReadResult)>,
        );
        let mut pending: Option<Pending> = None;
        'ranges: for (ri, &(rstart, end)) in plan.iter().enumerate() {
            st.range = ri + 1;
            let base = st.searched;
            // Header checks stay on one grid anchored at opts.start, whatever the ranges.
            let align = |x: u64| opts.start + (x - opts.start).div_ceil(stride) * stride;
            // Read only as far as this range needs (plus header look-ahead): free ranges
            // between used clusters can be a few KiB, and reading a whole chunk of used
            // space around each one made free-space scans crawl.
            let want_at = |p: u64| {
                ((src.len() - p) as usize)
                    .min(CHUNK + PAD)
                    .min((end - p) as usize + PAD)
            };
            let mut pos = align(rstart);
            if opts.skip_found && skip_to > pos {
                pos = align(skip_to);
            }
            while pos < end {
                if opts
                    .stop
                    .as_ref()
                    .is_some_and(|s| s.load(Ordering::Relaxed))
                {
                    break 'ranges;
                }
                let want = want_at(pos);
                let got = match pending.take() {
                    Some((p, w, h)) => {
                        let (b, r) = h.join().expect("read-ahead thread");
                        if p == pos && w == want {
                            spare = Some(std::mem::replace(&mut buf, b));
                            r
                        } else {
                            spare = Some(b);
                            read_checked(src, pos, &mut buf[..want])
                        }
                    }
                    None => read_checked(src, pos, &mut buf[..want]),
                };
                let (nraw, bad) = got.map_err(|e| {
                    anyhow::anyhow!(
                        "the drive stopped responding at 0x{pos:X} ({e}). It was probably \
                         disconnected or the card reader reset; reconnect it and scan again"
                    )
                })?;
                st.read_errors += bad as u64;
                dead = if bad > 0 && bad >= nraw {
                    dead + bad as u64
                } else {
                    0
                };
                if dead >= dead_limit {
                    progress(&st);
                    bail!(
                        "nothing could be read for {} MiB in a row (up to 0x{:X}): the drive is \
                         not responding or is failing badly. Make a disk image first; it retries \
                         bad areas and skips dead ones",
                        dead >> 20,
                        pos + nraw as u64
                    );
                }
                let n = nraw;
                // keep PAD bytes of look-ahead for header checks, except at the very end
                let usable = if pos + n as u64 >= src.len() {
                    n
                } else {
                    n.saturating_sub(PAD)
                };
                let limit = (usable.min(CHUNK) as u64).min(end - pos);
                if limit == 0 {
                    break;
                }
                // start reading where the scan will most likely go next
                let guess = pos + limit;
                if guess < end {
                    if let Some(mut b) = spare.take() {
                        let w = want_at(guess);
                        pending = Some((
                            guess,
                            w,
                            scope.spawn(move || {
                                let r = read_checked(src, guess, &mut b[..w]);
                                (b, r)
                            }),
                        ));
                    }
                }
                let data = &buf[..n];
                let mut next = pos + limit;
                let mut i = 0u64;
                let mut preloaded = false;
                'chunk: while i < limit {
                    let at = i as usize;
                    let head = &data[at..(at + PAD).min(n)];
                    if pair_videos {
                        if let Some(size) = mp4pair::moov_at(head) {
                            moovs.push(mp4pair::Moov {
                                offset: pos + i,
                                size,
                            });
                        }
                    }
                    if !pre.maybe(head) {
                        i += stride;
                        continue;
                    }
                    let mut jumped = false;
                    for sig in &sigs {
                        if !sig.matches(head) {
                            continue;
                        }
                        let off = pos + i;
                        let lim = off.saturating_add(sig.max).min(src.len());
                        st.candidates += 1;
                        if !preloaded {
                            reader.preload(pos, data);
                            preloaded = true;
                        }
                        let hit = (sig.carve)(&mut reader, off, lim);
                        let got = if opts.fragments && sig.id == "jpg" {
                            let read = |o: u64, k: usize| span(src, pos, data, o, k);
                            jpeg_pieces(
                                &mut reader,
                                off,
                                lim,
                                hit.map(|h| h.size),
                                &read,
                                &grids,
                                opts.decode_all,
                            )
                            .map(|(size, more)| (size, "jpg", more))
                        } else {
                            hit.map(|h| (h.size, h.ext, Vec::new()))
                        };
                        let Some((size, ext, more)) = got else {
                            if pair_videos && sig.id == "mp4" {
                                if let Some(brand) = reader.arr::<4>(off + 8) {
                                    let ext = sigs::mp4_ext(&brand);
                                    heads.extend(mp4pair::head(&mut reader, off, ext));
                                }
                            }
                            st.rejected += 1;
                            continue;
                        };
                        if size < min_size || !keep(&opts.types, sig, ext) {
                            st.rejected += 1;
                            continue;
                        }
                        let f = Found {
                            offset: off,
                            size,
                            ext,
                            more,
                        };
                        on_found(&f)?;
                        st.found += 1;
                        if sig.id == "mp4" {
                            videos.push((off, off + size));
                        }
                        if opts.skip_found {
                            // a gap between two pieces may hold other files
                            let e = f.first_end();
                            skip_to = skip_to.max(e);
                            let aligned = align(e);
                            if aligned >= pos + limit {
                                next = aligned;
                                break 'chunk;
                            }
                            i = aligned - pos;
                            jumped = true;
                        }
                        break;
                    }
                    if !jumped {
                        i += stride;
                    }
                }
                pos = next;
                st.pos = pos.min(end);
                st.searched = base + (pos.clamp(rstart, end) - rstart);
                progress(&st);
            }
            st.searched = base + (end - rstart);
            st.pos = end;
        }
        Ok(())
    })?;
    let stopped = opts
        .stop
        .as_ref()
        .is_some_and(|s| s.load(Ordering::Relaxed));
    if !stopped && !heads.is_empty() {
        // indexes inside complete videos belong to those
        moovs.retain(|m| !videos.iter().any(|v| (v.0..v.1).contains(&m.offset)));
        let read = |m: &mp4pair::Moov| {
            let mut b = vec![0u8; m.size as usize];
            let (got, bad) = read_tolerant(src, m.offset, &mut b);
            (got == b.len() && bad == 0).then_some(b)
        };
        let indexes: Vec<(mp4pair::Moov, Option<Vec<u8>>)> =
            moovs.iter().map(|m| (*m, read(m))).collect();
        let spans: Vec<_> = indexes
            .iter()
            .map(|(m, b)| (*m, b.as_deref().and_then(mp4pair::span)))
            .collect();
        let grids = Grids(&opts.grids);
        let mut r = Reader::new(src);
        let mut used = vec![false; indexes.len()];
        for h in &heads {
            if !(opts.types.is_empty() || opts.types.iter().any(|t| t == "mp4" || t == h.ext)) {
                continue;
            }
            for i in mp4pair::candidates(h, &spans) {
                if used[i] {
                    continue;
                }
                let (m, Some(b)) = &indexes[i] else { continue };
                // video samples can be checked where they are and followed across
                // fragments; without a video track only an exact match is trusted
                let mut pieces = match mp4pair::video(b) {
                    Some(v) => match mp4pair::assemble(&mut r, h, &v, &grids, 256 << 20) {
                        Some(p) => p,
                        None => continue,
                    },
                    None if spans[i].1.map(|s| s.1) == Some(h.end) => vec![(h.offset, h.end)],
                    None => continue,
                };
                pieces.push((m.offset, m.size));
                used[i] = true;
                on_found(&Found {
                    offset: h.offset,
                    size: pieces.iter().map(|p| p.1).sum(),
                    ext: h.ext,
                    more: pieces[1..].to_vec(),
                })?;
                st.found += 1;
                break;
            }
        }
    }
    progress(&st);
    Ok(st.found)
}

/// Copy a found file out of the source.
pub fn extract(src: &dyn Source, f: &Found, dest: &Path) -> io::Result<u64> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut out = io::BufWriter::with_capacity(1 << 20, std::fs::File::create(dest)?);
    let mut buf = vec![0u8; 1 << 20];
    let mut bad = 0u64;
    for (at, len) in f.pieces() {
        let mut done = 0u64;
        while done < len {
            let k = ((len - done) as usize).min(buf.len());
            let (got, b) = read_tolerant(src, at + done, &mut buf[..k]);
            buf[got..k].fill(0);
            bad += b as u64;
            out.write_all(&buf[..k])?;
            done += k as u64;
        }
    }
    out.flush()?;
    Ok(bad)
}
