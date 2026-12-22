//! PNG and ZIP-based files (Office, OpenDocument, EPUB, APK …) stored in pieces.
//!
//! Both are chains of records that say how long they are and carry a checksum of their
//! data. The chain is followed until a record's checksum is wrong or no record starts
//! where one should. The data then continues somewhere else, moved by a whole number of
//! clusters: every such shift nearby is tried that puts the start of a record where the
//! next one is due, and the cluster boundary to switch at is the one that makes the
//! checksum right. A result is kept only if the chain reaches the end of the file.
//!
//! One checksum can place one switch: a record that is itself cut twice is not rebuilt.

use super::jpegfrag::Grid;
use super::mp4pair::Map;
use super::sigs;
use crate::reader::Reader;
use crc32fast::Hasher;
use miniz_oxide::inflate::stream::{inflate, InflateState};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};
use std::collections::HashMap;

/// How far before and after the break the next piece is looked for.
const WINDOW: (u64, u64) = (8 << 20, 32 << 20);
const MAX_PIECES: usize = 16;
/// Bytes one file may cost to unpack while looking for the right place to switch.
const BUDGET: u64 = 512 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Png,
    Zip,
}

impl Kind {
    pub(crate) fn of(sig: &str) -> Option<Kind> {
        match sig {
            "png" => Some(Kind::Png),
            "zip" => Some(Kind::Zip),
            _ => None,
        }
    }

    /// Bytes at the start of a record that tell what it is.
    fn header(self) -> u64 {
        match self {
            Kind::Png => 8,
            Kind::Zip => 30,
        }
    }

    /// Does a record of a known type start here?
    fn looks(self, b: &[u8]) -> bool {
        const CHUNKS: &[&[u8; 4]] = &[
            b"IDAT", b"IEND", b"PLTE", b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB",
            b"tEXt", b"zTXt", b"iTXt", b"bKGD", b"hIST", b"pHYs", b"sPLT", b"tIME", b"eXIf",
            b"acTL", b"fcTL", b"fdAT", b"cICP",
        ];
        match self {
            Kind::Png => {
                b.len() >= 8 && b[0] < 0x80 && CHUNKS.iter().any(|c| **c == b[4..8]) && {
                    b[4..8] != *b"IEND" || b[..4] == [0; 4]
                }
            }
            Kind::Zip => match b.get(..4) {
                Some(b"PK\x03\x04") => sigs::zip_check(b),
                Some(b"PK\x01\x02" | b"PK\x05\x06" | b"PK\x06\x06" | b"PK\x07\x08") => true,
                _ => false,
            },
        }
    }
}

enum Check {
    /// Nothing to check it by.
    None,
    /// Already found right.
    Done,
    /// A CRC-32 over `[from, to)`: the expected value, or where in the file it is.
    Crc { from: u64, to: u64, want: Want },
    /// Deflate data in `[from, to)` and the CRC-32 and size of what it unpacks to.
    Packed {
        from: u64,
        to: u64,
        crc: u32,
        size: u64,
    },
}

#[derive(Clone, Copy)]
enum Want {
    Value(u32),
    At(u64),
}

/// One PNG chunk or ZIP record; offsets are file offsets.
struct Record {
    end: u64,
    check: Check,
    last: bool,
}

struct Walk<'a, 'b> {
    r: &'a mut Reader<'b>,
    kind: Kind,
    ext: &'static str,
    /// Where the ZIP's central directory starts.
    directory: Option<u64>,
    /// What `listed` found, by the file offset of the entry.
    listed: HashMap<u64, Option<(u32, u64, u64)>>,
    budget: u64,
}

fn le16(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 2)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as u64)
}
fn le32(b: &[u8], o: usize) -> u64 {
    le16(b, o) | le16(b, o + 2) << 16
}
fn le64(b: &[u8], o: usize) -> u64 {
    le32(b, o) | le32(b, o + 4) << 32
}

/// Clones of the map with one more piece: from file offset `cut` on, the data is `delta`
/// bytes further on the disk than in the file.
fn switched(map: &Map, cut: u64, delta: i64) -> Map {
    let mut m = Map(map.0.clone());
    m.0.push((cut, (cut as i64 + delta) as u64));
    m
}

impl Walk<'_, '_> {
    /// Pass file bytes `[from, to)` to `f`, in blocks, until it returns false.
    fn each(
        &mut self,
        map: &Map,
        from: u64,
        to: u64,
        mut f: impl FnMut(&[u8]) -> bool,
    ) -> Option<()> {
        let mut at = from;
        while at < to {
            let next = map.0.iter().map(|s| s.0).find(|&s| s > at).unwrap_or(to);
            let n = (next.min(to) - at).min(64 << 10);
            if !f(self.r.get(map.disk(at), n as usize)?) {
                break;
            }
            at += n;
        }
        Some(())
    }

    fn bytes(&mut self, map: &Map, from: u64, n: u64) -> Option<Vec<u8>> {
        let mut v = Vec::with_capacity(n as usize);
        self.each(map, from, from.checked_add(n)?, |b| {
            v.extend_from_slice(b);
            true
        })?;
        Some(v)
    }

    fn crc(&mut self, map: &Map, from: u64, to: u64) -> Option<Hasher> {
        let mut h = Hasher::new();
        self.each(map, from, to, |b| {
            h.update(b);
            true
        })?;
        Some(h)
    }

    /// Unpack deflate data in `[from, to)`. Ok: bytes used, CRC-32 and size of the result.
    /// Err: about how far in the data stopped making sense.
    fn unpack(&mut self, map: &Map, from: u64, to: u64) -> Result<(u64, u32, u64), u64> {
        let mut state = InflateState::new_boxed(DataFormat::Raw);
        let mut out = vec![0u8; 64 << 10];
        let (mut used, mut size) = (0u64, 0u64);
        let mut crc = Hasher::new();
        let mut end = None;
        let left = self.budget;
        let read = self.each(map, from, to, |mut b| loop {
            let res = inflate(&mut state, b, &mut out, MZFlush::None);
            used += res.bytes_consumed as u64;
            size += res.bytes_written as u64;
            crc.update(&out[..res.bytes_written]);
            b = &b[res.bytes_consumed..];
            match res.status {
                Ok(MZStatus::StreamEnd) => {
                    end = Some(true);
                    return false;
                }
                // wants more input
                Ok(_) if b.is_empty() && res.bytes_written < out.len() => return used < left,
                Err(MZError::Buf) if b.is_empty() => return used < left,
                Ok(_) => {}
                Err(_) => {
                    end = Some(false);
                    return false;
                }
            }
        });
        if let (Some(()), Some(true)) = (read, end) {
            return Ok((used, crc.finalize(), size));
        }
        self.budget = self.budget.saturating_sub(used);
        Err(used)
    }

    /// The record at file offset `at`.
    fn record(&mut self, map: &Map, at: u64) -> Option<Record> {
        match self.kind {
            Kind::Png => self.chunk(map, at),
            Kind::Zip => self.entry(map, at),
        }
    }

    fn chunk(&mut self, map: &Map, at: u64) -> Option<Record> {
        let h = self.bytes(map, at, 8)?;
        let len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        // chunk types this program doesn't know are allowed; their third letter is a capital
        if len > 0x7FFF_FFFF
            || !h[4..].iter().all(|c| c.is_ascii_alphabetic())
            || !h[6].is_ascii_uppercase()
        {
            return None;
        }
        let end = at + 12 + len;
        Some(Record {
            end,
            check: Check::Crc {
                from: at + 4,
                to: end - 4,
                want: Want::At(end - 4),
            },
            last: h[4..] == *b"IEND",
        })
    }

    fn entry(&mut self, map: &Map, at: u64) -> Option<Record> {
        let sig = self.bytes(map, at, 4)?;
        let record = |end, check| {
            Some(Record {
                end,
                check,
                last: false,
            })
        };
        match &sig[..] {
            b"PK\x03\x04" => {
                let h = self.bytes(map, at, 30)?;
                if !sigs::zip_check(&h) {
                    return None;
                }
                let (flags, method, crc) = (le16(&h, 6), le16(&h, 8), le32(&h, 14) as u32);
                let (mut csize, mut size) = (le32(&h, 18), le32(&h, 22));
                let (nlen, xlen) = (le16(&h, 26), le16(&h, 28));
                let from = at + 30 + nlen + xlen;
                let names = self.bytes(map, at + 30, nlen + xlen)?;
                if csize == 0xFFFF_FFFF || size == 0xFFFF_FFFF {
                    // ZIP64: the sizes are in an extra field
                    let mut x = &names[nlen as usize..];
                    while x.len() >= 4 {
                        let n = le16(x, 2) as usize;
                        if le16(x, 0) == 1 && n >= 16 && x.len() >= 20 {
                            (size, csize) = (le64(x, 4), le64(x, 12));
                        }
                        x = x.get(4 + n..).unwrap_or(&[]);
                    }
                }
                if at == 0 && names[..nlen as usize] == *b"mimetype" {
                    let m = self.bytes(map, from, csize.min(64))?;
                    self.ext = sigs::zip_mimetype(&m);
                }
                if flags & 8 != 0 && csize == 0 {
                    // the size follows the data: unpack it to see where it ends
                    if method != 8 {
                        return None;
                    }
                    if let Ok((used, crc, size)) = self.unpack(map, from, u64::MAX) {
                        let to = from + used;
                        let d = self.bytes(map, to, 24)?;
                        let sig = if d.starts_with(b"PK\x07\x08") { 4 } else { 0 };
                        if le32(&d, sig) as u32 == crc {
                            let small = (le32(&d, sig + 4), le32(&d, sig + 8)) == (used, size);
                            let wide = le64(&d, sig + 4) == used;
                            let n = if small { 12 } else { 20 };
                            if small || wide {
                                return record(to + sig as u64 + n, Check::Done);
                            }
                        }
                    }
                    let known = self.listed(map, at, &names[..nlen as usize])?;
                    let (crc, csize, size) = known;
                    let to = from.checked_add(csize)?;
                    let check = Check::Packed {
                        from,
                        to,
                        crc,
                        size,
                    };
                    return record(to, check);
                }
                let to = from.checked_add(csize)?;
                let check = match method {
                    _ if flags & 1 != 0 => Check::None, // encrypted
                    0 => Check::Crc {
                        from,
                        to,
                        want: Want::Value(crc),
                    },
                    8 => Check::Packed {
                        from,
                        to,
                        crc,
                        size,
                    },
                    _ => Check::None,
                };
                record(to, check)
            }
            b"PK\x01\x02" => {
                let h = self.bytes(map, at, 46)?;
                let n = le16(&h, 28);
                let name = self.bytes(map, at + 46, n.min(64))?;
                sigs::zip_classify(&name, &mut self.ext);
                self.directory.get_or_insert(at);
                record(at + 46 + n + le16(&h, 30) + le16(&h, 32), Check::None)
            }
            b"PK\x07\x08" => record(at + 16, Check::None),
            b"PK\x06\x06" => {
                let h = self.bytes(map, at, 12)?;
                record(at.checked_add(12)?.checked_add(le64(&h, 4))?, Check::None)
            }
            b"PK\x06\x07" => record(at + 20, Check::None),
            b"PK\x05\x06" => {
                let h = self.bytes(map, at, 22)?;
                let dir = le32(&h, 16);
                // the end names the place of the directory: it must be the one seen
                if self.directory? != dir && dir != 0xFFFF_FFFF {
                    return None;
                }
                Some(Record {
                    end: at + 22 + le16(&h, 20),
                    check: Check::None,
                    last: true,
                })
            }
            _ => None,
        }
    }

    /// CRC, packed and unpacked size of the entry at file offset `at`, from the file's
    /// directory, wherever on the disk nearby that is.
    fn listed(&mut self, map: &Map, at: u64, name: &[u8]) -> Option<(u32, u64, u64)> {
        if let Some(known) = self.listed.get(&at) {
            return *known;
        }
        let here = map.disk(at);
        let end = here + WINDOW.1;
        let mut p = here.saturating_sub(WINDOW.0);
        let mut found = None;
        while let Some(o) = self.r.find(p, end, b"PK\x01\x02") {
            p = o + 4;
            let Some(b) = self.r.get(o, 46 + name.len()) else {
                break;
            };
            let sizes = (le32(b, 16) as u32, le32(b, 20), le32(b, 24));
            if le32(b, 42) == at && le16(b, 28) == name.len() as u64 && b[46..] == *name {
                found = Some(sizes);
                break;
            }
        }
        self.listed.insert(at, found);
        found
    }

    /// Err: about where the record goes wrong.
    fn verify(&mut self, map: &Map, rec: &Record) -> Result<(), u64> {
        match rec.check {
            Check::None | Check::Done => Ok(()),
            Check::Crc { from, to, want } => {
                let ok = self.crc(map, from, to).map(Hasher::finalize) == self.want(map, want);
                ok.then_some(()).ok_or(rec.end)
            }
            Check::Packed {
                from,
                to,
                crc,
                size,
            } => match self.unpack(map, from, to) {
                Ok(got) if got == (to - from, crc, size) => Ok(()),
                Ok(_) => Err(rec.end),
                Err(n) => Err(from + n),
            },
        }
    }

    fn want(&mut self, map: &Map, w: Want) -> Option<u32> {
        match w {
            Want::Value(v) => Some(v),
            Want::At(at) => {
                let b = self.bytes(map, at, 4)?;
                Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
            }
        }
    }

    /// Shifts (disk minus file offset) other than the current one that put the start of a
    /// record at file offset `at`. `old`: header bytes that still come before the switch.
    fn shifts(&mut self, at: u64, old: &[u8], shift: i64, cluster: u64, ahead: bool) -> Vec<i64> {
        let from = at + old.len() as u64;
        let need = (self.kind.header() as usize - old.len()).max(4);
        let here = from as i64 + shift;
        let (mut p, end) = if ahead {
            (here + cluster as i64, here + WINDOW.1 as i64)
        } else {
            let k = (WINDOW.0.min(here.max(0) as u64) / cluster) as i64;
            (here - k * cluster as i64, here)
        };
        let mut out = Vec::new();
        let mut h = old.to_vec();
        while p < end && (p as u64) < self.r.len() {
            let n = need.min((self.r.len() - p as u64) as usize);
            if let Some(b) = self.r.get(p as u64, n) {
                h.extend_from_slice(b);
                if self.kind.looks(&h) {
                    out.push(p - from as i64);
                }
                h.resize(old.len(), 0);
            }
            p += cluster as i64;
        }
        if !ahead {
            out.reverse(); // nearest first
        }
        out
    }

    /// The record at `at` is not right as `map` has it: find the piece that continues the
    /// file there.
    fn next_piece(
        &mut self,
        map: &Map,
        at: u64,
        rec: Option<(Record, u64)>,
        grid: &dyn Grid,
    ) -> Option<Map> {
        let disk = map.disk(at);
        let shift = disk as i64 - at as i64;
        let first = grid.next_boundary(disk);
        let cluster = grid.next_boundary(first + 1) - first;
        let first = at + (first - disk);
        for ahead in [true, false] {
            // the record starts before the switch and ends after it
            if let Some((rec, wrong)) = rec.as_ref().filter(|(r, _)| !r.last) {
                let cuts: Vec<u64> = (0..)
                    .map(|k| first + k * cluster)
                    .skip_while(|&c| c == at)
                    .take_while(|&c| c <= rec.end)
                    .take(1 << 18)
                    .collect();
                if !cuts.is_empty() {
                    for delta in self.shifts(rec.end, &[], shift, cluster, ahead) {
                        if let Some(c) = self.cut(map, rec, *wrong, &cuts, delta) {
                            return Some(switched(map, c, delta));
                        }
                    }
                }
            }
        }
        // the switch is right before the record, or inside its header
        if first >= at + self.kind.header() {
            return None;
        }
        let old = self.bytes(map, at, first - at)?;
        let mut likely = None;
        for ahead in [true, false] {
            for delta in self.shifts(at, &old, shift, cluster, ahead) {
                let m = switched(map, first, delta);
                let Some(rec) = self.record(&m, at) else {
                    continue;
                };
                if self.verify(&m, &rec).is_ok() {
                    return Some(m);
                }
                // right place, but cut once more further on?
                likely.get_or_insert(m);
            }
        }
        likely
    }

    /// Which of `cuts` makes the checksum of `rec` right when the data after it is
    /// shifted by `delta`.
    fn cut(
        &mut self,
        map: &Map,
        rec: &Record,
        wrong: u64,
        cuts: &[u64],
        delta: i64,
    ) -> Option<u64> {
        // cuts whose new place would be before the start of the disk
        let cuts = &cuts[cuts.partition_point(|&c| c as i64 + delta < 0)..];
        if cuts.is_empty() {
            return None;
        }
        match rec.check {
            Check::None => (cuts.len() == 1).then(|| cuts[0]),
            Check::Done => None,
            Check::Crc { from, to, want } => {
                // the CRC up to each cut in the old place joined with the one from there
                // on in the new place
                let moved = Map(vec![(0, 0), (cuts[0], (cuts[0] as i64 + delta) as u64)]);
                let clip = |c: u64| c.clamp(from, to);
                let mut after = vec![Hasher::new(); cuts.len()];
                let mut tail = Hasher::new();
                for (k, &c) in cuts.iter().enumerate().rev() {
                    let end = cuts.get(k + 1).map_or(to, |&n| clip(n));
                    let mut h = self.crc(&moved, clip(c), end)?;
                    h.combine(&tail);
                    tail = h;
                    after[k] = tail.clone();
                }
                let (mut before, mut at) = (Hasher::new(), from);
                for (k, &c) in cuts.iter().enumerate() {
                    before.combine(&self.crc(map, at, clip(c))?);
                    at = clip(c);
                    let mut h = before.clone();
                    h.combine(&after[k]);
                    if Some(h.finalize()) == self.want(&switched(map, c, delta), want) {
                        return Some(c);
                    }
                }
                None
            }
            Check::Packed { .. } => {
                // damaged data is noticed soon after the damage: try the last cuts first
                let near = cuts.partition_point(|&c| c <= wrong);
                for &c in cuts[..near].iter().rev() {
                    if self.budget == 0 {
                        return None;
                    }
                    if self.verify(&switched(map, c, delta), rec).is_ok() {
                        return Some(c);
                    }
                }
                None
            }
        }
    }
}

/// Is the directory of the ZIP file in `[s, s + size)` not where the end of the file says
/// it is? Entries that don't tell their size can hide other data in the middle.
pub(crate) fn zip_shifted(r: &mut Reader, s: u64, size: u64) -> bool {
    let n = size.min(22 + 0xFFFF);
    let Some(tail) = r.get(s + size - n, n as usize) else {
        return false;
    };
    let Some(k) = memchr::memmem::rfind(tail, b"PK\x05\x06") else {
        return false;
    };
    let (len, at) = (le32(tail, k + 12), le32(tail, k + 16));
    let wide = k >= 20 && tail[k - 20..].starts_with(b"PK\x06\x07");
    !wide && at + len != size - n + k as u64
}

/// Put the PNG or ZIP at `s` back together. Returns its pieces (offset, length) in order
/// and its extension.
pub(crate) fn rebuild(
    r: &mut Reader,
    kind: Kind,
    s: u64,
    max: u64,
    grid: &dyn Grid,
) -> Option<(Vec<(u64, u64)>, &'static str)> {
    let mut w = Walk {
        r,
        kind,
        ext: if kind == Kind::Png { "png" } else { "zip" },
        directory: None,
        listed: HashMap::new(),
        budget: BUDGET,
    };
    let mut map = Map(vec![(0, s)]);
    let mut at = if kind == Kind::Png { 8 } else { 0 };
    let end = loop {
        let rec = w.record(&map, at).filter(|r| r.end <= max);
        let wrong = match rec {
            Some(rec) => match w.verify(&map, &rec) {
                Ok(()) if rec.last => break rec.end,
                Ok(()) => {
                    at = rec.end;
                    continue;
                }
                Err(p) => Some((rec, p)),
            },
            None => None,
        };
        if map.0.len() >= MAX_PIECES || w.budget == 0 {
            return None;
        }
        map = w.next_piece(&map, at, wrong, grid)?;
    };
    let segs = &map.0;
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (k, &(f, d)) in segs.iter().enumerate() {
        let n = segs.get(k + 1).map_or(end, |s| s.0).checked_sub(f)?;
        out.push((d, n));
    }
    out.retain(|p| p.1 > 0);
    // no part of the disk can be in the file twice
    let mut sorted = out.clone();
    sorted.sort_unstable();
    let apart = sorted.windows(2).all(|p| p[0].0 + p[0].1 <= p[1].0);
    (apart && out.len() > 1).then_some((out, w.ext))
}
