//! exFAT (SDXC cards, most USB sticks over 32 GB): a deleted file keeps its whole
//! directory entry set (name, size, first cluster, times); only the in-use bit of each
//! entry type is cleared (0x85 -> 0x05, 0xC0 -> 0x40, 0xC1 -> 0x41). Which clusters are
//! in use is recorded in the allocation bitmap, not the FAT, so the bitmap decides
//! whether a deleted file's clusters have been reused.
//!
//! Files flagged NoFatChain are contiguous. Others follow the FAT; Windows leaves a
//! deleted file's FAT entries in place, so the chain is followed when it is still
//! consistent, and the data is assumed contiguous otherwise.

use super::{Extents, FoundFile, Run, Status};
use crate::device::{read_exact_at, read_tolerant, Source};
use crate::util::{extension_of, fat_to_unix};
use anyhow::{bail, Context, Result};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

const EOC: u32 = 0xFFFF_FFFF;
const BAD: u32 = 0xFFFF_FFF7;
/// FAT entries cached per block (16 KiB of FAT).
const FAT_BLOCK: u64 = 4096;

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Geo {
    cs: u64,
    fat_off: u64,
    heap_off: u64,
    clusters: u32,
    root: u32,
}

impl Geo {
    /// Where cluster 2 starts, and the cluster size.
    pub(super) fn data_area(&self) -> (u64, u64) {
        (self.heap_off, self.cs)
    }

    /// Bytes from the boot sector to the end of the last cluster.
    pub(super) fn size(&self) -> u64 {
        self.heap_off + self.clusters as u64 * self.cs
    }

    pub(super) fn parse(b: &[u8]) -> Option<Geo> {
        if b.len() < 512 || &b[3..11] != b"EXFAT   " || b[510] != 0x55 || b[511] != 0xAA {
            return None;
        }
        let bps_shift = b[108] as u32;
        let spc_shift = b[109] as u32;
        if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 {
            return None;
        }
        let bps = 1u64 << bps_shift;
        let g = Geo {
            cs: bps << spc_shift,
            fat_off: le32(b, 80) as u64 * bps,
            heap_off: le32(b, 88) as u64 * bps,
            clusters: le32(b, 92),
            root: le32(b, 96),
        };
        (g.clusters > 0 && g.fat_off > 0 && g.heap_off > g.fat_off && g.root >= 2).then_some(g)
    }
}

/// True if `b` (a boot sector) is exFAT.
pub fn probe(b: &[u8]) -> bool {
    Geo::parse(b).is_some()
}

pub struct ExFat<'a> {
    src: &'a dyn Source,
    g: Geo,
    /// Allocation bitmap: bit `c - 2` set = cluster `c` in use.
    bitmap: Vec<u8>,
    /// FAT read on demand, in blocks (directories and fragmented files only need a few).
    fat: RefCell<HashMap<u64, Vec<u32>>>,
}

pub fn open(src: &dyn Source) -> Result<ExFat<'_>> {
    let mut b = [0u8; 512];
    read_exact_at(src, 0, &mut b).context("cannot read exFAT boot sector")?;
    let Some(g) = Geo::parse(&b) else {
        bail!("not an exFAT volume");
    };
    let mut fs = ExFat {
        src,
        g,
        bitmap: Vec::new(),
        fat: RefCell::new(HashMap::new()),
    };
    // The allocation bitmap is described by a 0x81 entry in the root directory.
    let root = fs.read_chain(g.root, None);
    let bm = root
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|e| e[0] != 0)
        .find(|e| e[0] == 0x81)
        .map(|e| (le32(e, 20), le64(e, 24)));
    let Some((first, len)) = bm else {
        bail!("exFAT allocation bitmap not found in the root directory");
    };
    let need = (g.clusters as u64).div_ceil(8);
    let mut bitmap = fs.read_chain(first, Some(len));
    // Missing bytes count as "in use": never call clusters free that we could not read.
    bitmap.resize(need as usize, 0xFF);
    fs.bitmap = bitmap;
    Ok(fs)
}

/// A volume whose allocation bitmap is gone: only `used` tells which places (relative to
/// the volume) can't hold its files any more.
pub(super) fn without_bitmap<'a>(
    src: &'a dyn Source,
    g: Geo,
    used: &dyn Fn(u64) -> bool,
) -> ExFat<'a> {
    let mut bitmap = vec![0u8; (g.clusters as usize).div_ceil(8)];
    for k in 0..g.clusters as u64 {
        if used(g.heap_off + k * g.cs) {
            bitmap[(k / 8) as usize] |= 1 << (k % 8);
        }
    }
    ExFat {
        src,
        g,
        bitmap,
        fat: RefCell::default(),
    }
}

/// Does `b` start with a file's or folder's entry set?
pub(super) fn entry_head(b: &[u8]) -> bool {
    let n = match b {
        [0x05 | 0x85, n @ 2..=18, ..] => *n as usize,
        _ => return false,
    };
    b.get(..32 * (n + 1))
        .is_some_and(|s| s[32] & 0x7F == 0x40 && set_checksum(s) == le16(s, 2))
}

/// One file or folder from a directory entry set.
#[derive(Debug)]
struct Entry {
    name: String,
    dir: bool,
    deleted: bool,
    first: u32,
    size: u64,
    contiguous: bool,
    mtime: Option<i64>,
}

/// Set checksum (exFAT spec 6.3.3), over the entries with their in-use bits set, as
/// they were when it was written. Bytes 2-3 of the first entry hold the checksum.
fn set_checksum(set: &[u8]) -> u16 {
    let mut sum: u16 = 0;
    for (i, &b) in set.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        let b = if i % 32 == 0 { b | 0x80 } else { b };
        sum = (if sum & 1 != 0 { 0x8000u16 } else { 0 })
            .wrapping_add(sum >> 1)
            .wrapping_add(b as u16);
    }
    sum
}

/// exFAT timestamp (DOS layout in 32 bits) plus its UTC offset byte -> unix seconds.
fn ts_to_unix(ts: u32, utc_off: u8) -> Option<i64> {
    let t = fat_to_unix((ts >> 16) as u16, ts as u16)?;
    if utc_off & 0x80 != 0 {
        // 7-bit signed count of 15-minute steps
        let q = (((utc_off << 1) as i8) >> 1) as i64;
        return Some(t - q * 15 * 60);
    }
    Some(t)
}

/// Parse a directory's raw entries into files and folders (live and deleted).
fn parse_dir(buf: &[u8]) -> Vec<Entry> {
    let ents: Vec<&[u8]> = buf
        .as_chunks::<32>()
        .0
        .iter()
        .map(|e| e.as_slice())
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < ents.len() {
        let t = ents[i][0];
        if t == 0x00 {
            break; // end of directory: nothing valid follows
        }
        if t != 0x85 && t != 0x05 {
            i += 1;
            continue;
        }
        let deleted = t == 0x05;
        let n = ents[i][1] as usize;
        let ok_type = |k: usize, live: u8| {
            ents.get(k)
                .is_some_and(|e| e[0] == if deleted { live & 0x7F } else { live })
        };
        if !(2..=18).contains(&n) || i + n >= ents.len() || !ok_type(i + 1, 0xC0) {
            i += 1;
            continue;
        }
        let set: Vec<u8> = ents[i..=i + n].concat();
        if set_checksum(&set) != le16(ents[i], 2) {
            i += 1;
            continue;
        }
        let f = ents[i];
        let s = ents[i + 1];
        let name_len = s[3] as usize;
        let mut units: Vec<u16> = Vec::with_capacity(name_len);
        for e in &ents[i + 2..=i + n] {
            if e[0] != if deleted { 0x41 } else { 0xC1 } {
                break;
            }
            for c in e[2..32].as_chunks::<2>().0.iter() {
                if units.len() < name_len {
                    units.push(u16::from_le_bytes([c[0], c[1]]));
                }
            }
        }
        let name = String::from_utf16_lossy(&units);
        if name.is_empty() || name.contains('/') || name.contains('\0') {
            i += 1;
            continue;
        }
        out.push(Entry {
            name,
            dir: le16(f, 4) & 0x10 != 0,
            deleted,
            first: le32(s, 20),
            size: le64(s, 24),
            contiguous: s[1] & 0x02 != 0,
            mtime: ts_to_unix(le32(f, 12), f[23]),
        });
        i += n + 1;
    }
    out
}

impl<'a> ExFat<'a> {
    pub fn cluster_size(&self) -> u64 {
        self.g.cs
    }

    /// Where cluster 2 starts (relative to the volume) and the cluster size.
    pub fn data_area(&self) -> (u64, u64) {
        (self.g.heap_off, self.g.cs)
    }

    pub fn cluster_count(&self) -> u32 {
        self.g.clusters
    }

    fn valid(&self, c: u32) -> bool {
        c >= 2 && c < self.g.clusters.saturating_add(2)
    }

    fn used(&self, c: u32) -> bool {
        let i = (c - 2) as usize;
        self.bitmap
            .get(i / 8)
            .is_none_or(|b| (b >> (i % 8)) & 1 == 1)
    }

    fn coff(&self, c: u32) -> u64 {
        self.g.heap_off + (c as u64 - 2) * self.g.cs
    }

    fn fat_entry(&self, c: u32) -> u32 {
        let blk = c as u64 / FAT_BLOCK;
        let mut cache = self.fat.borrow_mut();
        let v = cache.entry(blk).or_insert_with(|| {
            let mut raw = vec![0u8; (FAT_BLOCK * 4) as usize];
            read_tolerant(self.src, self.g.fat_off + blk * FAT_BLOCK * 4, &mut raw);
            raw.as_chunks::<4>()
                .0
                .iter()
                .map(|x| u32::from_le_bytes(*x))
                .collect()
        });
        v[(c as u64 % FAT_BLOCK) as usize]
    }

    /// Clusters of a FAT chain, at most `max`.
    fn chain(&self, start: u32, max: usize) -> Vec<u32> {
        let mut v = Vec::new();
        let mut c = start;
        let mut seen = HashSet::new();
        while self.valid(c) && v.len() < max && seen.insert(c) {
            v.push(c);
            let nx = self.fat_entry(c);
            if nx == EOC || !(2..BAD).contains(&nx) {
                break;
            }
            c = nx;
        }
        v
    }

    /// Bytes of a chained stream (root directory, bitmap): `len` if known.
    fn read_chain(&self, start: u32, len: Option<u64>) -> Vec<u8> {
        let max = len.map_or(4096, |l| l.div_ceil(self.g.cs) as usize);
        let mut buf = Vec::new();
        for c in self.chain(start, max) {
            let s = buf.len();
            buf.resize(s + self.g.cs as usize, 0);
            read_tolerant(self.src, self.coff(c), &mut buf[s..]);
        }
        if let Some(l) = len {
            buf.truncate(l as usize);
        }
        buf
    }

    /// The clusters a file or folder occupies (or occupied, if deleted).
    fn clusters(&self, e: &Entry) -> Option<Vec<u32>> {
        let n = e.size.div_ceil(self.g.cs) as usize;
        if n == 0 || !self.valid(e.first) {
            return None;
        }
        if !e.contiguous {
            let ch = self.chain(e.first, n);
            // Live files have a consistent chain. A deleted one's FAT entries usually
            // survive; use them only when the chain is complete and none of its
            // clusters went to another file since.
            if !e.deleted || (ch.len() == n && ch.iter().all(|&c| !self.used(c))) {
                return Some(ch);
            }
        }
        let last = e.first.checked_add(n as u32 - 1)?;
        self.valid(last).then(|| (e.first..=last).collect())
    }

    fn file(&self, e: &Entry, path: String, deleted: bool) -> FoundFile {
        let mut runs: Vec<Run> = Vec::new();
        let status = match self.clusters(e) {
            _ if e.size == 0 => Status::NoData,
            None => Status::Unsupported("first cluster out of range"),
            Some(cl) => {
                let covered = cl.len() as u64 * self.g.cs;
                let reused = if deleted {
                    cl.iter().filter(|&&c| self.used(c)).count()
                } else {
                    0
                };
                for &c in &cl {
                    // Clusters now owned by another file are written as zeros, so a
                    // partial file never silently contains another file's data.
                    let off = (!deleted || !self.used(c)).then(|| self.coff(c));
                    super::push_run(&mut runs, off, self.g.cs);
                }
                if !deleted {
                    if covered < e.size {
                        Status::Partial
                    } else {
                        Status::Live
                    }
                } else if !self.header_ok(e, cl[0]) {
                    // The bitmap says free, but the first cluster holds something else:
                    // it was reused by a file that was itself deleted later.
                    Status::Overwritten
                } else if reused == 0 {
                    Status::Good
                } else if reused == cl.len() {
                    Status::Overwritten
                } else {
                    Status::Partial
                }
            }
        };
        FoundFile {
            id: e.first as u64,
            path,
            size: e.size,
            deleted,
            status,
            mtime: e.mtime,
            extents: if runs.is_empty() {
                Extents::None
            } else {
                Extents::Runs(runs)
            },
        }
    }

    /// False if the file type has a known header and its first cluster lacks it.
    fn header_ok(&self, e: &Entry, first: u32) -> bool {
        let Some((off, magic)) = super::fat::magic_for(&extension_of(&e.name)) else {
            return true;
        };
        if self.used(first) {
            return true; // zero-filled anyway; the reuse count decides
        }
        let mut b = [0u8; 16];
        read_exact_at(self.src, self.coff(first), &mut b).is_err() || b[off..].starts_with(magic)
    }

    fn read_dir(&self, e: &Entry) -> Vec<u8> {
        let mut buf = Vec::new();
        let Some(cl) = self.clusters(e) else {
            return buf;
        };
        for c in cl.into_iter().take(4096) {
            let s = buf.len();
            buf.resize(s + self.g.cs as usize, 0);
            read_tolerant(self.src, self.coff(c), &mut buf[s..]);
        }
        buf.truncate(e.size as usize);
        buf
    }

    /// List deleted files (and live ones too if `include_live`).
    pub fn scan(&self, include_live: bool) -> Result<Vec<FoundFile>> {
        let root = self.read_chain(self.g.root, None);
        let mut out = Vec::new();
        let start = (root, String::new(), false);
        self.walk(start, include_live, &mut HashSet::new(), &mut out);
        self.relayout(&mut out);
        Ok(out)
    }

    /// Files of a volume that was formatted or deleted: those its root folder leads to (if
    /// it still has one), and those in `clusters`, where [`entry_head`] found entries.
    pub(super) fn scan_lost(&self, root: bool, clusters: &[u32]) -> Vec<FoundFile> {
        let mut out = Vec::new();
        // clusters of the folders read so far
        let mut seen = HashSet::new();
        if root {
            let start = (self.read_chain(self.g.root, None), String::new(), false);
            seen.extend(self.chain(self.g.root, 4096));
            self.walk(start, true, &mut seen, &mut out);
        }
        // folders that others lead to come with those
        let mut below = HashSet::new();
        for &c in clusters.iter().filter(|c| !seen.contains(*c)) {
            let subs = parse_dir(&self.cluster(c)).into_iter().filter(|e| e.dir);
            for cl in subs.filter_map(|e| self.clusters(&e)) {
                below.extend(cl.into_iter().filter(|&x| x != c));
            }
        }
        let (tops, rest): (Vec<u32>, Vec<u32>) = clusters.iter().partition(|c| !below.contains(c));
        for c in tops.into_iter().chain(rest) {
            if !self.valid(c) || self.used(c) || !seen.insert(c) {
                continue;
            }
            let start = (self.cluster(c), format!("$Orphan/folder_{c}"), true);
            self.walk(start, true, &mut seen, &mut out);
        }
        self.relayout(&mut out);
        out
    }

    fn cluster(&self, c: u32) -> Vec<u8> {
        let mut b = vec![0u8; self.g.cs as usize];
        read_tolerant(self.src, self.coff(c), &mut b);
        b
    }

    /// The files in a folder (its entries, path, whether it was deleted) and below it.
    /// `seen` gets the clusters of the folders below.
    fn walk(
        &self,
        start: (Vec<u8>, String, bool),
        include_live: bool,
        seen: &mut HashSet<u32>,
        out: &mut Vec<FoundFile>,
    ) {
        let mut stack = vec![start];
        while let Some((buf, path, parent_deleted)) = stack.pop() {
            for e in parse_dir(&buf) {
                let deleted = e.deleted || parent_deleted;
                let full = if path.is_empty() {
                    e.name.clone()
                } else {
                    format!("{path}/{}", e.name)
                };
                if e.dir {
                    // A deleted folder whose first cluster is in use again was reused;
                    // its entries now belong to someone else.
                    if !self.valid(e.first) || (deleted && self.used(e.first)) {
                        continue;
                    }
                    if seen.insert(e.first) {
                        seen.extend(self.clusters(&e).unwrap_or_default());
                        let b = self.read_dir(&e);
                        stack.push((b, full, deleted));
                    }
                    continue;
                }
                if deleted || include_live {
                    out.push(self.file(&e, full, deleted));
                }
            }
        }
    }

    fn relayout(&self, files: &mut [FoundFile]) {
        let space = super::relayout::Space {
            src: self.src,
            base: self.data_area().0,
            cluster: self.g.cs,
            end: self.g.clusters + 2,
            used: &|c| self.used(c),
        };
        super::relayout::fix(&space, files);
    }

    /// Byte ranges (volume-relative, merged) of clusters the bitmap marks free.
    pub fn free_ranges(&self) -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = Vec::new();
        let end = self.src.len();
        for c in 2..self.g.clusters + 2 {
            if self.used(c) {
                continue;
            }
            let o = self.coff(c);
            let e = (o + self.g.cs).min(end);
            if o >= e {
                continue;
            }
            match v.last_mut() {
                Some(l) if l.1 == o => l.1 = e,
                _ => v.push((o, e)),
            }
        }
        v
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::device::MemSource;

    const BPS: usize = 512;
    const CS: usize = 4096;
    const FAT_SEC: usize = 24;
    const HEAP_SEC: usize = 64;
    const CLUSTERS: usize = 256;

    fn pattern(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(29).wrapping_add(seed))
            .collect()
    }

    /// A tiny exFAT volume built by hand: boot sector, FAT, bitmap at cluster 2,
    /// root directory at cluster 3.
    pub struct Img {
        d: Vec<u8>,
        root: Vec<u8>,
    }

    impl Img {
        pub fn new() -> Img {
            let mut d = vec![0u8; HEAP_SEC * BPS + CLUSTERS * CS];
            let b = &mut d[..512];
            b[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
            b[3..11].copy_from_slice(b"EXFAT   ");
            let total = ((HEAP_SEC * BPS + CLUSTERS * CS) / BPS) as u64;
            b[72..80].copy_from_slice(&total.to_le_bytes());
            b[80..84].copy_from_slice(&(FAT_SEC as u32).to_le_bytes());
            b[84..88].copy_from_slice(&8u32.to_le_bytes());
            b[88..92].copy_from_slice(&(HEAP_SEC as u32).to_le_bytes());
            b[92..96].copy_from_slice(&(CLUSTERS as u32).to_le_bytes());
            b[96..100].copy_from_slice(&3u32.to_le_bytes());
            b[108] = 9; // 512-byte sectors
            b[109] = 3; // 8 sectors per cluster
            b[110] = 1;
            b[510] = 0x55;
            b[511] = 0xAA;
            let mut img = Img {
                d,
                root: Vec::new(),
            };
            img.fat(2, EOC);
            img.fat(3, EOC);
            img.alloc(2);
            img.alloc(3);
            // allocation bitmap entry
            let mut e = [0u8; 32];
            e[0] = 0x81;
            e[20..24].copy_from_slice(&2u32.to_le_bytes());
            e[24..32].copy_from_slice(&((CLUSTERS / 8) as u64).to_le_bytes());
            img.root.extend_from_slice(&e);
            img
        }
        pub fn coff(c: u32) -> usize {
            HEAP_SEC * BPS + (c as usize - 2) * CS
        }
        fn fat(&mut self, c: u32, v: u32) {
            let o = FAT_SEC * BPS + c as usize * 4;
            self.d[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn alloc(&mut self, c: u32) {
            let i = c as usize - 2;
            self.d[Img::coff(2) + i / 8] |= 1 << (i % 8);
        }
        pub fn write(&mut self, clusters: &[u32], data: &[u8]) {
            for (k, ch) in data.chunks(CS).enumerate() {
                let o = Img::coff(clusters[k]);
                self.d[o..o + ch.len()].copy_from_slice(ch);
            }
        }
        /// Entry set for a file; `deleted` clears the in-use bits after the checksum,
        /// as Windows does.
        pub fn set(
            name: &str,
            dir: bool,
            first: u32,
            size: u64,
            contiguous: bool,
            deleted: bool,
        ) -> Vec<u8> {
            let units: Vec<u16> = name.encode_utf16().collect();
            let names = units.len().div_ceil(15);
            let mut s = vec![0u8; 32 * (2 + names)];
            s[0] = 0x85;
            s[1] = (1 + names) as u8;
            s[4] = if dir { 0x10 } else { 0x20 };
            // 2021-06-15 10:20:30 local time, UTC+2 (8 quarter hours)
            let ts: u32 = (41 << 25) | (6 << 21) | (15 << 16) | (10 << 11) | (20 << 5) | 15;
            s[12..16].copy_from_slice(&ts.to_le_bytes());
            s[23] = 0x80 | 8;
            s[32] = 0xC0;
            s[33] = 0x01 | if contiguous { 0x02 } else { 0 };
            s[35] = units.len() as u8;
            s[40..48].copy_from_slice(&size.to_le_bytes());
            s[52..56].copy_from_slice(&first.to_le_bytes());
            s[56..64].copy_from_slice(&size.to_le_bytes());
            for (k, ch) in units.chunks(15).enumerate() {
                let o = 64 + 32 * k;
                s[o] = 0xC1;
                for (j, u) in ch.iter().enumerate() {
                    s[o + 2 + 2 * j..o + 4 + 2 * j].copy_from_slice(&u.to_le_bytes());
                }
            }
            let sum = set_checksum(&s);
            s[2..4].copy_from_slice(&sum.to_le_bytes());
            if deleted {
                for e in s.as_chunks_mut::<32>().0.iter_mut() {
                    e[0] &= 0x7F;
                }
            }
            s
        }
        /// A live folder of one cluster in the root.
        pub fn root_set(&mut self, name: &str, first: u32) {
            let s = Img::set(name, true, first, CS as u64, true, false);
            self.root.extend(s);
        }
        pub fn finish(mut self) -> Vec<u8> {
            let o = Img::coff(3);
            let root = std::mem::take(&mut self.root);
            self.d[o..o + root.len()].copy_from_slice(&root);
            self.d
        }
    }

    #[test]
    fn exfat_undelete() {
        let mut img = Img::new();
        // live file, contiguous, clusters 10-11
        let keep = pattern(5000, 1);
        img.write(&[10, 11], &keep);
        img.alloc(10);
        img.alloc(11);
        img.root
            .extend(Img::set("keep.txt", false, 10, 5000, true, false));
        // deleted contiguous file with a long Unicode name (two name entries)
        let mut photo = pattern(9000, 2);
        photo[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        img.write(&[20, 21, 22], &photo);
        let long = "Ürlaub am Strand 2021.jpg";
        img.root.extend(Img::set(long, false, 20, 9000, true, true));
        // deleted fragmented file: its FAT chain 30 -> 31 -> 40 survives
        let frag = pattern(10000, 3);
        img.write(&[30, 31, 40], &frag);
        img.fat(30, 31);
        img.fat(31, 40);
        img.fat(40, EOC);
        img.root
            .extend(Img::set("frag.bin", false, 30, 10000, false, true));
        // deleted JPEG whose free cluster now holds another (also deleted) file's data
        img.write(&[80], &pattern(4096, 6));
        img.root
            .extend(Img::set("stale.jpg", false, 80, 3000, true, true));
        // deleted file whose second cluster now belongs to another file
        let part = pattern(8192, 4);
        img.write(&[50, 51], &part);
        img.alloc(51);
        img.root
            .extend(Img::set("partial.dat", false, 50, 8192, true, true));
        // deleted folder with a file inside (its entries keep the in-use type)
        let inner = pattern(3000, 5);
        img.write(&[70], &inner);
        let mut sub = Img::set("inner.txt", false, 70, 3000, true, false);
        sub.resize(CS, 0);
        img.write(&[60], &sub);
        img.root
            .extend(Img::set("Old", true, 60, CS as u64, true, true));
        let src = MemSource(img.finish());

        assert_eq!(
            crate::partition::detect_fs(&src, 0),
            crate::partition::FsKind::ExFat
        );
        let fs = open(&src).unwrap();
        let files = fs.scan(false).unwrap();
        let get = |p: &str| {
            files
                .iter()
                .find(|f| f.path == p)
                .unwrap_or_else(|| panic!("{p} missing: {files:#?}"))
        };
        assert!(!files.iter().any(|f| f.path == "keep.txt"));
        let dir = tempfile::tempdir().unwrap();
        for (p, want) in [
            (long, &photo),
            ("frag.bin", &frag),
            ("Old/inner.txt", &inner),
        ] {
            let f = get(p);
            assert_eq!(f.status, Status::Good, "{p}");
            assert!(f.deleted);
            let out = dir.path().join("x");
            crate::fs::recover(&src, f, &out).unwrap();
            assert_eq!(&std::fs::read(&out).unwrap(), want, "{p}");
        }
        assert_eq!(get("stale.jpg").status, Status::Overwritten);
        // partial: first cluster intact, the reused one zero-filled
        let p = get("partial.dat");
        assert_eq!(p.status, Status::Partial);
        let out = dir.path().join("p");
        crate::fs::recover(&src, p, &out).unwrap();
        let got = std::fs::read(&out).unwrap();
        assert_eq!(&got[..CS], &part[..CS]);
        assert!(got[CS..].iter().all(|&b| b == 0));
        // 10:20:30 at UTC+2 is 08:20:30 UTC
        assert_eq!(
            crate::util::fmt_unix(get(long).mtime.unwrap()),
            "2021-06-15 08:20:30"
        );

        let all = fs.scan(true).unwrap();
        let k = all.iter().find(|f| f.path == "keep.txt").unwrap();
        assert_eq!(k.status, Status::Live);

        // free space: deleted data inside; live data, bitmap and root outside
        let free = fs.free_ranges();
        let inside = |o: usize| free.iter().any(|&(a, b)| a <= o as u64 && (o as u64) < b);
        for c in [20, 30, 40, 50, 60, 70] {
            assert!(inside(Img::coff(c)), "cluster {c} should be free");
        }
        for c in [2, 3, 10, 11, 51] {
            assert!(!inside(Img::coff(c)), "cluster {c} should be in use");
        }
    }

    #[test]
    fn rejects_bad_checksum() {
        let mut s = Img::set("a.txt", false, 5, 10, true, false);
        s[56] ^= 1; // corrupt the size after the checksum was written
        assert!(parse_dir(&s).is_empty());
        let ok = Img::set("a.txt", false, 5, 10, true, true);
        assert_eq!(
            parse_dir(&ok).len(),
            1,
            "deleted sets verify with their bits restored"
        );
    }
}
