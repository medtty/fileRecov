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
//! samples are looked for further on the disk, at the same offset within a cluster
//! that they would have had, and the video is cut over to the new place at a cluster
//! boundary. This repeats for as many pieces as the video has.

use super::jpegfrag::Grid;
use crate::reader::Reader;

/// The start of a video whose `mdat` is not followed by an index.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Head {
    pub offset: u64,
    pub ext: &'static str,
    /// Where the `mdat` data starts and ends, from the start of the file.
    pub payload: u64,
    pub end: u64,
}

/// A `moov` box found on its own.
#[derive(Debug, Clone, Copy)]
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
            if end > r.len() || size == hdr {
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
            if size < hdr || p + size > b.len() {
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

/// Every sample of a track: (offset in the file, size).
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
    let (fixed, count) = (be32(stsz, 4)?, be32(stsz, 8)? as usize);
    let mut out = Vec::with_capacity(count.min(1 << 22));
    let mut run = 0usize;
    for (c, &off) in offsets.iter().enumerate() {
        let chunk = c as u64 + 1;
        while run + 1 < runs.len() && runs[run + 1].0 <= chunk {
            run += 1;
        }
        let per = runs.get(run).map_or(0, |r| r.1) as usize;
        let mut at = off;
        for _ in 0..per.min(count - out.len().min(count)) {
            let size = if fixed != 0 {
                fixed
            } else {
                be32(stsz, 12 + 4 * out.len())?
            };
            out.push((at, size));
            at += size;
        }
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
        let mut samples = samples(stbl)?;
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
struct Map(Vec<(u64, u64)>);

impl Map {
    fn disk(&self, fo: u64) -> u64 {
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

/// Does data that looks like the start of a different file, or nothing, begin here?
fn foreign(r: &mut Reader, at: u64) -> bool {
    let Some(b) = r.get(at, 64) else {
        return false;
    };
    b.iter().all(|&x| x == 0) || super::SIGS.iter().any(|s| s.matches(b))
}

/// The video `h` checked sample by sample against its index; returns its pieces on the
/// disk (offset, length) in file order, or None if some sample can't be found.
pub(crate) fn assemble(
    r: &mut Reader,
    h: &Head,
    v: &Video,
    grid: &dyn Grid,
    window: u64,
) -> Option<Vec<(u64, u64)>> {
    let mut map = Map(vec![(0, h.offset)]);
    // the data is known to be in place up to here (the end of the last NAL header read)
    let mut good = h.payload;
    let mut i = 0;
    while i < v.samples.len() {
        let (fo, size) = v.samples[i];
        if fo + size > h.end {
            return None;
        }
        match check(r, &map, v, fo, size) {
            Ok(g) => {
                good = good.max(g);
                i += 1;
            }
            Err((fail, g)) => {
                if map.0.len() >= 256 {
                    return None;
                }
                let lo = good.max(g).max(map.0.last()?.0);
                let seg = relocate(r, &map, v, i, lo, fail, grid, window)?;
                map.0.push(seg);
            }
        }
    }
    let segs = &map.0;
    Some(
        segs.iter()
            .enumerate()
            .map(|(k, &(f, d))| (d, segs.get(k + 1).map_or(h.end, |s| s.0) - f))
            .collect(),
    )
}

/// Where the data continues after a sample failed at file offset `fail`, the data
/// having checked out up to `lo`: a new piece (file offset, disk offset).
#[allow(clippy::too_many_arguments)]
fn relocate(
    r: &mut Reader,
    map: &Map,
    v: &Video,
    i: usize,
    lo: u64,
    fail: u64,
    grid: &dyn Grid,
    window: u64,
) -> Option<(u64, u64)> {
    let &(cf, cd) = map.0.last()?;
    let file_of = |d: u64| cf + d - cd;
    // the piece ends at a cluster boundary between what checked out and the failure
    let (dlo, dfail) = (map.disk(lo), map.disk(fail));
    let mut cuts = Vec::new();
    let mut b = grid.next_boundary(dlo);
    while b <= dfail && cuts.len() < 512 {
        if b > cd {
            cuts.push(b);
        }
        b = grid.next_boundary(b + 1);
    }
    let &first_cut = cuts.first()?;
    // anchor on the first sample wholly after the failure
    let j = (i..v.samples.len()).find(|&j| v.samples[j].0 >= fail)?;
    let (fa, _) = v.samples[j];
    let follow = &v.samples[j..(j + 3).min(v.samples.len())];
    // with the data shifted by `delta`, the anchor sits at fa + delta; trying every
    // cluster-aligned start for the first cut covers every cut
    let cluster = grid.next_boundary(first_cut + 1) - first_cut;
    let mut s = grid.next_boundary(first_cut + 1);
    let stop = (dfail + window).min(r.len());
    while s + (fa - file_of(first_cut)) < stop {
        let delta = s - file_of(first_cut);
        s += cluster;
        let trial = Map(vec![(0, delta)]);
        if follow
            .iter()
            .any(|&(fo, n)| check(r, &trial, v, fo, n).is_err())
        {
            continue;
        }
        // which cut: the failing sample must check out across it; prefer a cut where
        // the old place continues with empty space or another file, else the latest
        let fits = |r: &mut Reader, c: u64| {
            let mut m = Map(map.0.clone());
            m.0.push((file_of(c), file_of(c) + delta));
            let (fo, n) = v.samples[i];
            fo >= fail || check(r, &m, v, fo, n).is_ok()
        };
        let mut pick = None;
        for &c in &cuts {
            if fits(r, c) {
                pick = Some(c);
                if foreign(r, c) {
                    break;
                }
            }
        }
        if let Some(c) = pick {
            return Some((file_of(c), file_of(c) + delta));
        }
    }
    None
}

/// Indexes that may belong to a head: their samples start where its data starts and
/// end where it ends, within a little padding. Best first.
pub(crate) fn candidates(h: &Head, moovs: &[(Moov, Option<(u64, u64)>)]) -> Vec<usize> {
    let mut c: Vec<usize> = (0..moovs.len())
        .filter(|&i| {
            moovs[i].1.is_some_and(|(first, last)| {
                first == h.payload && last <= h.end && h.end - last <= 1 << 20
            })
        })
        .collect();
    c.sort_by_key(|&i| {
        let exact = moovs[i].1.map(|s| s.1) == Some(h.end);
        // the index is written last, usually soon after the data on the disk
        (!exact, moovs[i].0.offset.abs_diff(h.offset + h.end))
    });
    c
}
