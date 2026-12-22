//! Rejoin camera videos with their index, and follow their data across fragments.
//!
//! Cameras write a video as `ftyp`, then the picture and sound (`mdat`), and only when
//! recording stops the index (`moov`) at the end. When the clusters of a deleted video
//! were not one run, a deep scan finds the start of the file with no index after it,
//! and the index on its own somewhere else. Neither plays.
//!
//! The index lists where every sample (frame) of every track sits, as offsets from the
//! start of the file, and how big it is. The right index for a video is the one whose
//! samples start where that video's `mdat` data starts and end where it ends (within a
//! little padding).
//!
//! H.264 and HEVC samples are a chain of length-prefixed NAL units that must add up to
//! exactly the sample's size, so each video sample can be checked where the index says
//! it is. Where one does not check out, the data continues somewhere else: the next
//! sample is looked for around that place, at the same offset within a cluster that it
//! would have had. This repeats for as many pieces as the video has.
//!
//! The switch from one piece to the next can fall inside a long NAL unit, where nothing
//! marks it. It is put at the cluster boundary that best explains the clusters on both
//! sides (empty, text, a JPEG or the start of another file don't belong to the video),
//! or halfway if nothing tells them apart; that damages one frame at most.

use super::jpegfrag::{foreign_sector, Grid};
use crate::reader::Reader;

/// The start of a video whose `mdat` is not followed by an index.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Head {
    pub offset: u64,
    pub ext: &'static str,
    /// Where the `mdat` data starts and ends, from the start of the file.
    pub payload: u64,
    pub end: u64,
}

/// A `moov` box found on its own.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moov {
    pub offset: u64,
    pub size: u64,
}

const TOP: &[&[u8; 4]] = &[
    b"ftyp", b"free", b"skip", b"wide", b"uuid", b"pnot", b"junk", b"pdin",
];

/// A video at `s` (an `ftyp` box) that has an `mdat` but no index before or after it.
/// (An `mdat` of size 0, "up to the end of the file", belongs to a recording that was
/// never finished: cameras write the real size when they write the index.)
pub(crate) fn head(r: &mut Reader, s: u64, ext: &'static str) -> Option<Head> {
    if !matches!(ext, "mp4" | "mov" | "m4v" | "3gp") {
        return None;
    }
    let mut p = s;
    for _ in 0..16 {
        let sz = r.u32be(p)? as u64;
        let ty: [u8; 4] = r.arr(p + 4)?;
        let (size, hdr) = match sz {
            1 => (r.u64be(p + 8)?, 16),
            0 => return None,
            n => (n, 8),
        };
        if size < hdr {
            return None;
        }
        if &ty == b"mdat" {
            let end = p.checked_add(size)?;
            if size > r.len() || size == hdr {
                return None;
            }
            // complete files have their index right after the data
            if r.arr::<4>(end + 4) == Some(*b"moov") {
                return None;
            }
            return Some(Head {
                offset: s,
                ext,
                payload: p + hdr - s,
                end: end - s,
            });
        }
        if !TOP.contains(&&ty) {
            return None;
        }
        p = p.checked_add(size)?;
    }
    None
}

/// The size of a standalone `moov` box starting at `b`, if it looks like one.
pub(crate) fn moov_at(b: &[u8]) -> Option<u64> {
    if b.len() < 16 || &b[4..8] != b"moov" || &b[12..16] != b"mvhd" {
        return None;
    }
    let size = u32::from_be_bytes(b[..4].try_into().ok()?) as u64;
    (116..=(256 << 20)).contains(&size).then_some(size)
}

fn be32(b: &[u8], o: usize) -> Option<u64> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?) as u64)
}

fn be64(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// The contents of each child box of type `ty`.
fn children<'a>(b: &'a [u8], ty: &'a [u8; 4]) -> impl Iterator<Item = &'a [u8]> + 'a {
    let mut p = 0usize;
    std::iter::from_fn(move || {
        while p + 8 <= b.len() {
            let (size, hdr) = match be32(b, p)? as usize {
                1 => (be64(b, p + 8)? as usize, 16),
                0 => (b.len() - p, 8),
                n => (n, 8),
            };
            if size < hdr || size > b.len() - p {
                return None;
            }
            let at = p;
            p += size;
            if &b[at + 4..at + 8] == ty {
                return Some(&b[at + hdr..at + size]);
            }
        }
        None
    })
}

fn child<'a>(b: &'a [u8], ty: &'a [u8; 4]) -> Option<&'a [u8]> {
    children(b, ty).next()
}

fn stbls(moov: &[u8]) -> impl Iterator<Item = &[u8]> {
    children(moov.get(8..).unwrap_or(&[]), b"trak").filter_map(|t| {
        child(t, b"mdia")
            .and_then(|m| child(m, b"minf"))
            .and_then(|m| child(m, b"stbl"))
    })
}

/// Every sample of a track: (offset in the file, size). Tracks whose samples all have
/// one size (uncompressed sound: millions of samples) give one entry per chunk.
fn samples(stbl: &[u8]) -> Option<Vec<(u64, u64)>> {
    let offsets: Vec<u64> = if let Some(t) = child(stbl, b"stco") {
        (0..be32(t, 4)? as usize)
            .map(|i| be32(t, 8 + 4 * i))
            .collect::<Option<_>>()?
    } else {
        let t = child(stbl, b"co64")?;
        (0..be32(t, 4)? as usize)
            .map(|i| be64(t, 8 + 8 * i))
            .collect::<Option<_>>()?
    };
    let stsc = child(stbl, b"stsc")?;
    let runs: Vec<(u64, u64)> = (0..be32(stsc, 4)? as usize)
        .map(|i| Some((be32(stsc, 8 + 12 * i)?, be32(stsc, 12 + 12 * i)?)))
        .collect::<Option<_>>()?;
    let stsz = child(stbl, b"stsz")?;
    let (fixed, count) = (be32(stsz, 4)?, be32(stsz, 8)?);
    let mut out = Vec::new();
    let (mut run, mut seen) = (0usize, 0u64);
    for (c, &off) in offsets.iter().enumerate() {
        let chunk = c as u64 + 1;
        while run + 1 < runs.len() && runs[run + 1].0 <= chunk {
            run += 1;
        }
        let per = runs.get(run).map_or(0, |r| r.1).min(count - seen);
        if fixed != 0 {
            if per > 0 {
                off.checked_add(per * fixed)?;
                out.push((off, per * fixed));
            }
        } else {
            let mut at = off;
            for i in seen..seen + per {
                let size = be32(stsz, 12 + 4 * i as usize)?;
                out.push((at, size));
                at = at.checked_add(size)?;
            }
        }
        seen += per;
    }
    Some(out)
}

/// Where the samples of all tracks start and end, from the start of the file.
pub(crate) fn span(moov: &[u8]) -> Option<(u64, u64)> {
    let (mut first, mut last) = (u64::MAX, 0u64);
    for stbl in stbls(moov) {
        for (at, n) in samples(stbl).unwrap_or_default() {
            first = first.min(at);
            last = last.max(at + n);
        }
    }
    (first < last).then_some((first, last))
}

/// The H.264 or HEVC track of a video: its samples in file order and how its NAL units
/// are framed.
pub(crate) struct Video {
    samples: Vec<(u64, u64)>,
    len_size: u64,
    hevc: bool,
}

pub(crate) fn video(moov: &[u8]) -> Option<Video> {
    for stbl in stbls(moov) {
        let Some(entry) = child(stbl, b"stsd").and_then(|d| d.get(8..)) else {
            continue;
        };
        let hevc = match entry.get(4..8) {
            Some(b"avc1" | b"avc3") => false,
            Some(b"hvc1" | b"hev1") => true,
            _ => continue,
        };
        // codec configuration after the 78-byte visual sample entry
        let inner = entry.get(86..be32(entry, 0)? as usize)?;
        let len_size = if hevc {
            child(inner, b"hvcC")?.get(21)? & 3
        } else {
            child(inner, b"avcC")?.get(4)? & 3
        } as u64
            + 1;
        let fixed = child(stbl, b"stsz").and_then(|t| be32(t, 4)) != Some(0);
        let mut samples = samples(stbl)?;
        if fixed || samples.is_empty() {
            continue;
        }
        samples.sort_unstable();
        return Some(Video {
            samples,
            len_size,
            hevc,
        });
    }
    None
}

fn nal_ok(b0: u8, b1: u8, hevc: bool) -> bool {
    if b0 & 0x80 != 0 {
        return false;
    }
    if hevc {
        // type, layer 0, temporal id at least 1
        (b0 >> 1) & 63 <= 40 && b0 & 1 == 0 && b1 >> 3 == 0 && b1 & 7 != 0
    } else {
        (1..=23).contains(&(b0 & 31))
    }
}

/// File offset → disk offset, piece by piece: (file start, disk start).
pub(super) struct Map(pub(super) Vec<(u64, u64)>);

impl Map {
    pub(super) fn disk(&self, fo: u64) -> u64 {
        let k = self.0.partition_point(|s| s.0 <= fo).max(1) - 1;
        self.0[k].1 + fo - self.0[k].0
    }
}

/// Check one sample's NAL chain. Ok: where the last NAL header ends. Err: the
/// offset of the NAL that failed, and where the last good header in the sample ends.
fn check(r: &mut Reader, map: &Map, v: &Video, fo: u64, size: u64) -> Result<u64, (u64, u64)> {
    let (mut q, mut good) = (0u64, 0u64);
    while q < size {
        let at = fo + q;
        let field = (0..v.len_size + 2)
            .map(|k| r.u8(map.disk(at + k)))
            .collect::<Option<Vec<u8>>>()
            .ok_or((at, good))?;
        let ls = v.len_size as usize;
        let len = field[..ls].iter().fold(0u64, |a, &b| a << 8 | b as u64);
        if len < 2 || q + v.len_size + len > size || !nal_ok(field[ls], field[ls + 1], v.hevc) {
            return Err((at, good));
        }
        good = at + v.len_size + 2;
        q += v.len_size + len;
    }
    Ok(good)
}

/// Could a NAL unit of the sample at the start of `b` be here? Cheap first look.
fn nal_start(b: &[u8], v: &Video, size: u64) -> bool {
    let ls = v.len_size as usize;
    let len = b[..ls].iter().fold(0u64, |a, &b| a << 8 | b as u64);
    len >= 2 && v.len_size + len <= size && nal_ok(b[ls], b[ls + 1], v.hevc)
}

/// Whether the cluster at `at` holds something other than video: nothing, text, the
/// start of a file, JPEG picture data, or a byte sequence a NAL unit can't contain
/// (checked only when it would lie `inside` one).
fn alien(r: &mut Reader, at: u64, cluster: u64, inside: bool) -> bool {
    let Some(b) = r.get(at, cluster.min(64 << 10) as usize) else {
        return false;
    };
    if b.as_chunks::<512>().0.iter().any(|s| foreign_sector(s))
        || super::SIGS
            .iter()
            .any(|s| s.magic.len() > 2 && s.matches(b))
    {
        return true;
    }
    let (mut ff, mut stuffed) = (0, 0);
    for i in memchr::memchr_iter(0xFF, b) {
        ff += 1;
        stuffed += matches!(b.get(i + 1), None | Some(0 | 0xD0..=0xD9)) as u32;
    }
    (ff >= 4 && ff == stuffed) || inside && b.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] < 3)
}

/// The video `h` checked sample by sample against its index `m`; returns its pieces on
/// the disk (offset, length) in file order, without the index, or None if some sample
/// can't be found.
pub(crate) fn assemble(
    r: &mut Reader,
    h: &Head,
    v: &Video,
    index: Option<u64>,
    grid: &dyn Grid,
    window: u64,
) -> Option<Vec<(u64, u64)>> {
    let mut map = Map(vec![(0, h.offset)]);
    // the data is known to be in place up to here (the end of the last NAL header read)
    let mut good = h.payload;
    // frames that hold a whole piece of their own can't be put back: a few may be lost
    let most_lost = 1 + v.samples.len() / 50;
    let mut lost = 0;
    // a piece was just added and no frame has checked out in it yet
    let mut fresh = false;
    let mut i = 0;
    while i < v.samples.len() {
        let (fo, size) = v.samples[i];
        if fo + size > h.end {
            return None;
        }
        match check(r, &map, v, fo, size) {
            Ok(g) => {
                good = good.max(g);
                fresh = false;
                i += 1;
            }
            Err((fail, g)) => {
                if map.0.len() >= 1024 {
                    return None;
                }
                good = good.max(g);
                // the new piece fits from the next frame on: only this one is damaged
                if fresh && lost < most_lost {
                    if let Some(&(fo, size)) = v.samples.get(i + 1) {
                        if check(r, &map, v, fo, size).is_ok() {
                            lost += 1;
                            i += 1;
                            continue;
                        }
                    }
                }
                let delta = find_next(r, &map, v, i, good, fail, grid, window)?;
                let seg = match switch(r, &map, v, i, (good, fail), delta, grid, true) {
                    Some(seg) => seg,
                    None => {
                        lost += 1;
                        if lost > most_lost {
                            return None;
                        }
                        i += 1;
                        switch(r, &map, v, i - 1, (good, fo + size), delta, grid, false)?
                    }
                };
                map.0.push(seg);
                fresh = true;
            }
        }
    }
    // the index follows the data: if it isn't where the last piece would put it, there
    // is one more piece after the last frame's start
    if let Some(m) = index {
        let delta = m as i64 - h.end as i64;
        let here = map.disk(h.end) as i64 - h.end as i64;
        let cluster = cluster_at(grid, m) as i64;
        if delta != here && (delta - here) % cluster == 0 {
            let last = v.samples.len() - 1;
            if let Some(seg) = switch(r, &map, v, last, (good, h.end), delta, grid, true) {
                map.0.push(seg);
            }
        }
    }
    let segs = &map.0;
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (k, &(f, d)) in segs.iter().enumerate() {
        let n = segs.get(k + 1).map_or(h.end, |s| s.0).checked_sub(f)?;
        if n > 0 {
            out.push((d, n));
        }
    }
    out.iter().all(|p| p.0 + p.1 <= r.len()).then_some(out)
}

fn cluster_at(grid: &dyn Grid, at: u64) -> u64 {
    let b = grid.next_boundary(at);
    grid.next_boundary(b + 1) - b
}

/// Disk minus file offset of the data that continues the video after sample `i` failed
/// at file offset `fail`. Looks for one of the next samples after the failure, forward
/// first, then backward.
#[allow(clippy::too_many_arguments)]
fn find_next(
    r: &mut Reader,
    map: &Map,
    v: &Video,
    i: usize,
    good: u64,
    fail: u64,
    grid: &dyn Grid,
    window: u64,
) -> Option<i64> {
    const STEP: u64 = 256 << 10;
    let first = (i..v.samples.len()).find(|&j| v.samples[j].0 >= fail)?;
    // the first sample may itself be cut by the next switch: a few more are tried
    let anchors: Vec<(u64, u64)> = v.samples[first..].iter().take(4).copied().collect();
    let here = map.disk(fail);
    let shift = here as i64 - fail as i64;
    let cluster = cluster_at(grid, map.disk(good));
    let mut best: Option<(usize, i64)> = None;
    let fwd = (here.saturating_sub(cluster), (here + window).min(r.len()));
    let back = (here.saturating_sub(window), here);
    for (from, to) in [fwd, back] {
        let mut at = from;
        while at < to {
            let n = (STEP + 8).min(r.len() - at) as usize;
            let block = r.get(at, n).map(|b| b.to_vec());
            for (k, &(fa, size)) in anchors.iter().enumerate() {
                if best.is_some_and(|b| b.0 <= k) {
                    break;
                }
                let Some(block) = &block else { break };
                // same place within a cluster as before the switch
                let phase = (fa as i64 + shift).rem_euclid(cluster as i64) as u64;
                let mut x = (phase + cluster - at % cluster) % cluster;
                while x < STEP && x + 8 <= n as u64 {
                    let delta = (at + x) as i64 - fa as i64;
                    if delta != shift && nal_start(&block[x as usize..], v, size) {
                        let trial = Map(vec![(fa, at + x)]);
                        if check(r, &trial, v, fa, size).is_ok() {
                            best = Some((k, delta));
                            break;
                        }
                    }
                    x += cluster;
                }
            }
            if best.is_some_and(|b| b.0 == 0) {
                return best.map(|b| b.1);
            }
            at += STEP;
        }
        if best.is_some() {
            break;
        }
    }
    best.map(|b| b.1)
}

/// Where the current piece ends, given that the data after it sits at `delta`: the new
/// piece as (file offset, disk offset). `span` is the part of the file the switch is in.
/// With `exact`, sample `i` has to check out afterwards.
#[allow(clippy::too_many_arguments)]
fn switch(
    r: &mut Reader,
    map: &Map,
    v: &Video,
    i: usize,
    span: (u64, u64),
    delta: i64,
    grid: &dyn Grid,
    exact: bool,
) -> Option<(u64, u64)> {
    let &(cf, cd) = map.0.last()?;
    let lo = span.0.max(cf);
    let cluster = cluster_at(grid, cd + lo - cf);
    let moved = |f: u64| (f as i64 + delta) as u64;
    let (fo, size) = v.samples[i];
    // the NAL unit the switch may be inside of, up to where the next one starts
    let nal_end = if fo < span.1 && span.1 <= fo + size {
        span.1
    } else {
        lo
    };
    let mut cuts: Vec<u64> = Vec::new();
    let mut b = grid.next_boundary(cd + lo - cf);
    while cf + b - cd <= span.1 && cuts.len() < 8192 {
        let f = cf + b - cd;
        if f > cf && f as i64 + delta >= 0 {
            let mut m = Map(map.0.clone());
            m.0.push((f, moved(f)));
            if !exact || fo >= span.1 || check(r, &m, v, fo, size).is_ok() {
                cuts.push(f);
            }
        }
        b = grid.next_boundary(b + 1);
    }
    if cuts.len() < 2 {
        return cuts.first().map(|&f| (f, moved(f)));
    }
    // score each cut by the clusters it puts in and leaves out
    let mut here = Vec::new();
    let mut there = Vec::new();
    for &f in &cuts {
        let inside = f > lo && f + cluster <= nal_end;
        here.push(alien(r, cd + f - cf, cluster, inside) as i64);
        there.push(alien(r, moved(f), cluster, inside) as i64);
    }
    // cut k keeps `here` clusters before k and takes `there` clusters from k on
    let mut cost: i64 = there.iter().sum();
    let mut costs = Vec::with_capacity(cuts.len());
    for k in 0..cuts.len() {
        costs.push(cost);
        cost += here[k] - there[k];
    }
    // ... and a good one has an alien cluster right after it here, or right before there
    let edge = |k: usize| here[k] + if k > 0 { there[k - 1] } else { 0 };
    let best = (0..cuts.len()).map(|k| (costs[k], -edge(k))).min()?;
    let ties: Vec<usize> = (0..cuts.len())
        .filter(|&k| (costs[k], -edge(k)) == best)
        .collect();
    // right before the first alien cluster, right after the last one, or halfway
    let k = if here[ties[ties.len() - 1]] > 0 {
        ties[ties.len() - 1]
    } else if ties[0] > 0 && there[ties[0] - 1] > 0 {
        ties[0]
    } else {
        ties[ties.len() / 2]
    };
    Some((cuts[k], moved(cuts[k])))
}

/// A video whose boxes are all in place (`size` bytes at `s`): None if its frames are
/// too, or can't be checked; else its pieces, if they can be found.
pub(crate) fn recheck(
    r: &mut Reader,
    s: u64,
    size: u64,
    ext: &'static str,
    grid: &dyn Grid,
    window: u64,
) -> Option<Vec<(u64, u64)>> {
    if !matches!(ext, "mp4" | "mov" | "m4v" | "3gp") {
        return None;
    }
    let mut p = s;
    let (mut moov, mut mdat) = (None, None);
    while p + 8 <= s + size {
        let ty: [u8; 4] = r.arr(p + 4)?;
        let (n, hdr) = match r.u32be(p)? as u64 {
            1 => (r.u64be(p + 8)?, 16),
            n => (n, 8),
        };
        if n < hdr {
            return None;
        }
        match &ty {
            b"moov" => moov = Some((p, n)),
            b"mdat" if mdat.is_none() => mdat = Some(p + hdr - s),
            _ => {}
        }
        p = p.checked_add(n)?;
    }
    let ((at, n), payload) = (moov?, mdat?);
    let v = video(&read_index(r, at, n)?)?;
    let whole = Map(vec![(0, s)]);
    let step = (v.samples.len() / 24).max(1);
    let last = v.samples.last().copied();
    let some = v.samples.iter().step_by(step).copied().chain(last);
    let mut bad = false;
    for (fo, n) in some {
        bad |= fo + n > size || check(r, &whole, &v, fo, n).is_err();
    }
    if !bad {
        return None;
    }
    let h = Head {
        offset: s,
        ext,
        payload,
        end: size,
    };
    // the index itself must stay where it is
    let pieces = assemble(r, &h, &v, None, grid, window)?;
    (pieces.len() > 1
        && (at < s + payload || pieces.iter().any(|p| at >= p.0 && at + n <= p.0 + p.1)))
    .then_some(pieces)
}

/// The largest index worth reading: hours of video.
const MAX_INDEX: u64 = 64 << 20;

/// An index box, or None if it is too big or unreadable.
pub(crate) fn read_index(r: &mut Reader, at: u64, size: u64) -> Option<Vec<u8>> {
    if size > MAX_INDEX || at.checked_add(size)? > r.len() {
        return None;
    }
    let mut b = Vec::with_capacity(size as usize);
    while (b.len() as u64) < size {
        let n = (size - b.len() as u64).min(Reader::MAX_GET as u64) as usize;
        b.extend_from_slice(r.get(at + b.len() as u64, n)?);
    }
    Some(b)
}

/// Indexes that may belong to a head: their samples start where its data starts and
/// end where it ends, within a little padding. Best first.
pub(crate) fn candidates(
    h: &Head,
    moovs: &[(Moov, Option<(u64, u64)>)],
    grid: &dyn Grid,
) -> Vec<usize> {
    const SLACK: u64 = 1 << 20;
    let mut c: Vec<(bool, u64, u64, usize)> = Vec::new();
    for (i, (m, span)) in moovs.iter().enumerate() {
        let Some((first, last)) = *span else { continue };
        if first < h.payload || last > h.end {
            continue;
        }
        let slack = (first - h.payload) + (h.end - last);
        if slack > SLACK {
            continue;
        }
        // in the file it came from, the index sits at the same place within a cluster
        // as the end of the data
        let end = h.offset + h.end;
        let off = m.offset.abs_diff(end);
        c.push((off % cluster_at(grid, end) != 0, slack, off, i));
    }
    c.sort_unstable();
    c.into_iter().map(|c| c.3).collect()
}
