//! Filesystems that are no longer there: a drive that was formatted, a partition that was
//! deleted or whose first sectors are damaged. The files' names, folders and places are
//! mostly still on the disk, because a quick format writes little. The whole disk is read
//! once, looking for what filesystems leave behind:
//!
//! - boot sectors and superblocks, and the copies kept of them further on;
//! - NTFS: MFT records, each of which knows its own number;
//! - FAT: folders, whose first two entries name their own and their parent's cluster;
//! - exFAT: folder entries, which carry a checksum.
//!
//! A volume that still opens is listed whole. Otherwise its files are listed from the MFT
//! records or folders that are left; where the clusters were comes from a boot sector, from
//! the numbers in the folders, or by trying which layout puts the files' headers in place.
//! Space that today's filesystems use is left out: nothing old can be in it.

use super::{exfat, ext, fat, ntfs, Extents, FoundFile, Run, Status};
use crate::carve::DEAD_LIMIT;
use crate::device::{read_checked, read_exact_at, Source, SubSource};
use crate::partition::{FsKind, Partition};
use crate::util::extension_of;
use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

const CHUNK: usize = 4 << 20;
/// The longest thing that is looked for: an MFT record on a disk with 4 KiB sectors.
const LONGEST: usize = 4096;
/// Boot sectors and superblocks looked at more closely, at most.
const MAX_BOOTS: usize = 1 << 14;
/// Where partitions usually start.
const USUAL_STARTS: [u64; 3] = [0, 63 * 512, 1 << 20];

/// Sectors to replace in memory: (offset, bytes).
type Patches = Vec<(u64, Vec<u8>)>;

/// A filesystem found by [`find`].
pub struct Lost {
    /// Where it was. `kind` says what is left of it.
    pub part: Partition,
    what: What,
    /// It opens like any other volume, with these sectors put back. None: only pieces of
    /// it are left.
    whole: Option<Patches>,
}

enum What {
    Ntfs(ntfs::Geo, Vec<ntfs::MftPiece>),
    /// Folders as (own cluster, parent's cluster).
    Fat(fat::Geo, Vec<(u32, u32)>),
    /// Clusters with folder entries.
    ExFat(exfat::Geo, Vec<u32>),
    Ext,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    /// Traces of filesystems seen so far.
    pub traces: u64,
    pub unreadable: u64,
}

/// Space that the filesystems on the disk use today.
pub struct InUse {
    /// Sorted, merged, in bytes of the disk.
    ranges: Vec<(u64, u64)>,
    /// Start and type of the volumes that open.
    volumes: Vec<(u64, FsKind)>,
}

impl InUse {
    pub fn read(src: &dyn Source, parts: &[Partition]) -> InUse {
        let mut ranges = Vec::new();
        let mut volumes = Vec::new();
        for p in parts {
            let sub = SubSource::new(src, p.start, p.len);
            let Some(used) = used_ranges(&sub, p.fs) else {
                continue;
            };
            volumes.push((p.start, p.fs));
            ranges.extend(used.iter().map(|r| (p.start + r.0, p.start + r.1)));
        }
        ranges.sort_unstable();
        ranges.dedup_by(|b, a| {
            let joined = b.0 <= a.1;
            if joined {
                a.1 = a.1.max(b.1);
            }
            joined
        });
        InUse { ranges, volumes }
    }

    /// The first used range that ends after `at`.
    fn next(&self, at: u64) -> Option<(u64, u64)> {
        let k = self.ranges.partition_point(|r| r.1 <= at);
        self.ranges.get(k).copied()
    }

    fn has(&self, at: u64) -> bool {
        self.next(at).is_some_and(|r| r.0 <= at)
    }
}

fn used_ranges(sub: &dyn Source, fs: FsKind) -> Option<Vec<(u64, u64)>> {
    let (free, end) = match fs {
        FsKind::Ntfs => return ntfs::open(sub).ok()?.used_ranges(),
        FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => {
            let f = fat::open(sub).ok()?;
            (f.free_ranges(), f.size())
        }
        FsKind::ExFat => {
            let f = exfat::open(sub).ok()?;
            let (base, cluster) = f.data_area();
            (f.free_ranges(), base + f.cluster_count() as u64 * cluster)
        }
        FsKind::Ext => {
            let f = ext::open(sub).ok()?;
            (f.free_ranges(), f.size())
        }
        _ => return None,
    };
    let (mut used, mut at) = (Vec::new(), 0);
    for (a, b) in free {
        if a > at {
            used.push((at, a));
        }
        at = at.max(b);
    }
    if at < end {
        used.push((at, end));
    }
    Some(used)
}

/// What one pass over the disk turned up, by offset on the disk.
#[derive(Default)]
struct Traces {
    boots: Vec<(u64, Vec<u8>)>,
    supers: Vec<(u64, Vec<u8>)>,
    records: Vec<Records>,
    /// (offset, own cluster, parent's cluster)
    folders: Vec<(u64, u32, u32)>,
    entries: Vec<u64>,
}

/// MFT records that follow each other: `n` from number `first` on.
#[derive(Clone, Copy, Debug)]
struct Records {
    off: u64,
    first: u64,
    n: u64,
    size: u64,
}

impl Records {
    fn end(&self) -> u64 {
        self.first + self.n
    }
}

impl Traces {
    fn count(&self) -> u64 {
        let few = self.boots.len() + self.supers.len() + self.folders.len() + self.entries.len();
        few as u64 + self.records.iter().map(|r| r.n).sum::<u64>()
    }

    /// Look at the sector at the start of `b`, which holds what follows it too.
    fn look(&mut self, off: u64, b: &[u8]) {
        if let Some((no, size)) = ntfs::record_head(b) {
            if let Some(r) = self.records.last_mut() {
                // a few unreadable records don't make it another piece
                let near = r.size == size && no >= r.end() && no - r.end() < 64;
                if near && off - r.off == (no - r.first) * size {
                    r.n = no - r.first + 1;
                    return;
                }
            }
            self.records.push(Records {
                off,
                first: no,
                n: 1,
                size,
            });
        } else if let Some((own, up)) = fat::folder_head(b) {
            self.folders.push((off, own, up));
        } else if exfat::entry_head(b) {
            self.entries.push(off);
        } else if b.len() >= 512 && b[510..512] == [0x55, 0xAA] {
            let known = matches!(&b[3..11], b"NTFS    " | b"EXFAT   ") || fat::probe(b).is_some();
            if known && self.boots.len() < MAX_BOOTS {
                self.boots.push((off, b[..512].to_vec()));
            }
        } else if b.len() >= 1024
            && b[56..58] == [0x53, 0xEF]
            && b[24] <= 6
            && b[25..28] == [0; 3]
            && self.supers.len() < MAX_BOOTS
        {
            self.supers.push((off, b[..1024].to_vec()));
        }
    }
}

/// Read `[start, end)` of the disk. `progress` returns false to stop.
fn read_traces(
    src: &dyn Source,
    in_use: &InUse,
    (start, end): (u64, u64),
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<Traces> {
    let end = end.min(src.len());
    let mut t = Traces::default();
    let mut st = Progress {
        total: end.saturating_sub(start),
        ..Progress::default()
    };
    let mut buf = vec![0u8; CHUNK + LONGEST];
    let mut pos = start.next_multiple_of(512);
    let mut dead = 0;
    while pos < end {
        if let Some((a, b)) = in_use.next(pos) {
            if a <= pos && b - pos >= CHUNK as u64 {
                pos += (b - pos) / 512 * 512;
                continue;
            }
        }
        let want = buf.len().min((src.len() - pos) as usize);
        let (n, bad) = read_checked(src, pos, &mut buf[..want]).map_err(|e| {
            anyhow!(
                "the drive stopped responding at 0x{pos:X} ({e}). It was probably disconnected; \
                 reconnect it and scan again"
            )
        })?;
        st.unreadable += bad as u64;
        dead = if bad > 0 && bad >= n {
            dead + bad as u64
        } else {
            0
        };
        if dead >= DEAD_LIMIT {
            bail!(
                "nothing could be read for {} MiB in a row (up to 0x{pos:X}). Make a disk image \
                 first; it skips dead areas and retries them later",
                dead >> 20
            );
        }
        let step = CHUNK.min((end - pos) as usize).min(n.max(512));
        let mut used = in_use.next(pos);
        for at in (0..step.min(n)).step_by(512) {
            let off = pos + at as u64;
            if used.is_some_and(|r| r.1 <= off) {
                used = in_use.next(off);
            }
            if used.is_none_or(|r| r.0 > off) {
                t.look(off, &buf[at..n.min(at + LONGEST)]);
            }
        }
        pos += step as u64;
        st.done = pos.min(end) - start;
        st.traces = t.count();
        if !progress(&st) {
            bail!("cancelled");
        }
    }
    Ok(t)
}

/// A volume with some bytes replaced, in memory only.
struct Patched<'a> {
    src: SubSource<'a>,
    patches: &'a Patches,
}

impl Source for Patched<'_> {
    fn len(&self) -> u64 {
        self.src.len()
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.src.read_at(off, buf)?;
        for (at, p) in self.patches {
            let (a, b) = (off.max(*at), (off + n as u64).min(at + p.len() as u64));
            if a < b {
                let (to, from) = ((a - off) as usize, (a - at) as usize);
                let len = (b - a) as usize;
                buf[to..to + len].copy_from_slice(&p[from..from + len]);
            }
        }
        Ok(n)
    }
    fn describe(&self) -> String {
        self.src.describe()
    }
}

/// Look for lost filesystems in `range` of the disk. `parts` are the partitions it has
/// now; `progress` returns false to stop. Reads everything that is not in use.
pub fn find(
    src: &dyn Source,
    parts: &[Partition],
    in_use: &InUse,
    range: (u64, u64),
    progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<Vec<Lost>> {
    let traces = read_traces(src, in_use, range, progress)?;
    let mut f = Finder {
        src,
        parts,
        in_use,
        lost: Vec::new(),
        ntfs: Vec::new(),
        fat: Vec::new(),
        exfat: Vec::new(),
        mfts: Vec::new(),
    };
    // Today's layouts first: a disk is often formatted the same way again.
    for p in parts {
        let mut b = [0u8; 512];
        if read_exact_at(src, p.start, &mut b).is_ok() {
            f.layout(p.start, &b);
        }
    }
    for (off, b) in &traces.boots {
        f.boot(*off, b);
    }
    for (off, b) in &traces.supers {
        f.superblock(*off, b);
    }
    f.solve_records(&traces.records);
    f.left_records(&traces.records);
    f.left_folders(&traces.folders);
    f.left_entries(&traces.entries);
    f.lost.sort_by_key(|l| l.part.start);
    let next = parts.iter().map(|p| p.index).max().unwrap_or(0) + 1;
    for (k, l) in f.lost.iter_mut().enumerate() {
        l.part.index = next + k;
    }
    Ok(f.lost)
}

struct Finder<'a> {
    src: &'a dyn Source,
    parts: &'a [Partition],
    in_use: &'a InUse,
    lost: Vec<Lost>,
    /// Layouts seen in boot sectors, by volume start, also of volumes that don't open.
    ntfs: Vec<(u64, ntfs::Geo)>,
    fat: Vec<(u64, fat::Geo)>,
    exfat: Vec<(u64, exfat::Geo)>,
    /// Places on the disk that belong to the MFT of a volume that opens.
    mfts: Vec<(u64, u64)>,
}

impl<'a> Finder<'a> {
    fn sub(&self, start: u64, len: u64) -> SubSource<'a> {
        SubSource::new(self.src, start, len)
    }

    /// The lost volume of this type at `start` that opens.
    fn opened(&mut self, start: u64, fs: FsKind) -> Option<&mut Lost> {
        self.lost
            .iter_mut()
            .find(|l| l.part.start == start && l.part.fs == fs && l.whole.is_some())
    }

    /// Is there a volume of this type at `start`, today's or one found already?
    fn known(&mut self, start: u64, fs: FsKind) -> bool {
        self.in_use.volumes.contains(&(start, fs)) || self.opened(start, fs).is_some()
    }

    fn add(&mut self, start: u64, len: u64, fs: FsKind, what: What, whole: Option<Patches>) {
        let kind = match (&what, &whole) {
            (_, Some(_)) if self.parts.iter().any(|p| p.start == start) => "earlier volume",
            (_, Some(_)) => "lost partition",
            (What::Ntfs(..), None) => "left MFT records",
            _ => "left folders",
        };
        self.lost.push(Lost {
            part: Partition {
                index: 0,
                start,
                len: len.min(self.src.len().saturating_sub(start)),
                scheme: "lost",
                kind: kind.into(),
                name: String::new(),
                fs,
            },
            what,
            whole,
        });
    }

    fn layout(&mut self, start: u64, b: &[u8]) {
        if let Ok(g) = ntfs::Geo::parse(b) {
            if !self.ntfs.contains(&(start, g)) {
                self.ntfs.push((start, g));
            }
        } else if let Some(g) = exfat::Geo::parse(b) {
            self.exfat.push((start, g));
        } else if let Some(g) = fat::Geo::parse(b).filter(|_| fat::probe(b).is_some()) {
            self.fat.push((start, g));
        }
    }

    /// A boot sector at `off`: the volume's first, or the copy it keeps.
    fn boot(&mut self, off: u64, b: &[u8]) {
        let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
        let copy = if let Ok(g) = ntfs::Geo::parse(b) {
            g.sectors.saturating_mul(g.sector)
        } else if exfat::probe(b) {
            12 << b[108]
        } else if fat::probe(b) == Some(FsKind::Fat32) {
            le16(50) * le16(11)
        } else {
            0
        };
        let from_copy = off.checked_sub(copy).filter(|_| copy > 0);
        let mut starts = [from_copy, Some(off)];
        // exFAT keeps the start of its partition
        if exfat::probe(b) && b[64..72] == (off >> b[108]).to_le_bytes() {
            starts.reverse();
        }
        for start in starts.into_iter().flatten() {
            self.layout(start, b);
            if self.open_boot(start, b) {
                return;
            }
        }
    }

    /// Add the volume at `start` if it opens with this boot sector, or did already.
    fn open_boot(&mut self, start: u64, b: &[u8]) -> bool {
        let patches = vec![(0u64, b.to_vec())];
        let sub = |len| Patched {
            src: SubSource::new(self.src, start, len),
            patches: &patches,
        };
        if let Ok(g) = ntfs::Geo::parse(b) {
            if !self.known(start, FsKind::Ntfs) {
                let len = g.sectors.saturating_add(1).saturating_mul(g.sector);
                self.open_ntfs(start, len, g);
            }
        } else if let Some(g) = exfat::Geo::parse(b) {
            if exfat::open(&sub(g.size())).is_ok() && !self.known(start, FsKind::ExFat) {
                let what = What::ExFat(g, Vec::new());
                self.add(start, g.size(), FsKind::ExFat, what, Some(patches));
            }
        } else if let Some(g) = fat::Geo::parse(b) {
            let table = start + g.data_area().0 - 1;
            let opens =
                !self.in_use.has(table) && fat::open(&sub(g.size())).is_ok_and(|f| f.has_table());
            if opens && !self.known(start, g.kind()) {
                let what = What::Fat(g, Vec::new());
                self.add(start, g.size(), g.kind(), what, Some(patches));
            }
        }

        let kind = partition_kind(b);
        kind.is_some_and(|k| self.known(start, k))
    }

    fn open_ntfs(&mut self, start: u64, len: u64, g: ntfs::Geo) {
        let sub = self.sub(start, len);
        let Ok(n) = ntfs::open_with(&sub, &g) else {
            return;
        };
        let mft = n.mft_pieces().to_vec();
        // the first record says where the MFT is: at the place it was read from
        let right = mft.first().is_some_and(|p| p.off == g.mft * g.cs);
        if !right || self.in_use.has(start + g.mft * g.cs) {
            return;
        }
        let at = |p: &ntfs::MftPiece| (start + p.off, start + p.off + p.n * g.rs);
        self.mfts.extend(mft.iter().map(at));
        self.add(start, len, FsKind::Ntfs, What::Ntfs(g, mft), Some(vec![]));
    }

    /// An ext superblock at `off`: the first, or one of the copies in later block groups.
    fn superblock(&mut self, off: u64, b: &[u8]) {
        let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
        let bs = 1024u64 << b[24];
        let group = u16::from_le_bytes([b[90], b[91]]) as u64;
        let mut patches = Vec::new();
        let start = if group == 0 {
            off.checked_sub(1024)
        } else {
            let back = (group * le32(32) + le32(20)).checked_mul(bs);
            back.and_then(|n| off.checked_sub(n))
        };
        let Some(start) = start else { return };
        if self.known(start, FsKind::Ext) {
            return;
        }
        if group > 0 {
            // the group descriptors follow the superblock, and so do their copies
            let groups = le32(4).div_ceil(le32(32).max(1));
            let size = if le32(96) & 0x80 != 0 { 64 } else { 32 };
            let mut table = vec![0u8; (groups * size).min(16 << 20) as usize];
            if read_exact_at(self.src, off + bs, &mut table).is_err() {
                return;
            }
            patches.push((1024, b.to_vec()));
            patches.push(((le32(20) + 1) * bs, table));
        }
        let sub = Patched {
            src: self.sub(start, u64::MAX),
            patches: &patches,
        };
        let size = match ext::open(&sub) {
            Ok(e) if e.has_root() => e.size(),
            _ => return,
        };
        self.add(start, size, FsKind::Ext, What::Ext, Some(patches));
    }

    /// NTFS volumes whose boot sectors are both gone. Record 0 of the MFT names the first
    /// cluster of the MFT, record 1 that of the copy of the first records. With both
    /// places found on the disk, only one start and cluster size fit.
    fn solve_records(&mut self, records: &[Records]) {
        for r in records.iter().filter(|r| r.first == 0 && r.n >= 2) {
            let size = r.size as usize;
            let mut b = vec![0u8; 2 * size];
            if read_exact_at(self.src, r.off, &mut b).is_err() {
                continue;
            }
            let at = [&b[..size], &b[size..]].map(ntfs::first_cluster);
            let [Some(mft), Some(copy)] = at else {
                continue;
            };
            if mft == copy {
                continue;
            }
            for cs in (9..=21).map(|k| 1u64 << k) {
                for (here, there) in [(mft, copy), (copy, mft)] {
                    self.solve(r, (here, there), mft, cs);
                }
            }
        }
    }

    /// Records `r` are at cluster `here`; a second copy has to be at cluster `there`.
    fn solve(&mut self, r: &Records, (here, there): (u64, u64), mft: u64, cs: u64) {
        let bytes = |c: u64| c.checked_mul(cs);
        let Some(start) = bytes(here).and_then(|n| r.off.checked_sub(n)) else {
            return;
        };
        let mut other = vec![0u8; LONGEST];
        let ok = bytes(there)
            .and_then(|n| n.checked_add(start))
            .is_some_and(|o| read_exact_at(self.src, o, &mut other).is_ok())
            && ntfs::record_head(&other) == Some((0, r.size));
        if !ok || self.known(start, FsKind::Ntfs) {
            return;
        }
        let len = self.src.len() - start;
        let mut g = ntfs::Geo {
            sector: 512,
            cs,
            rs: r.size,
            clusters: len / cs,
            sectors: len / 512,
            mft,
        };
        let sub = self.sub(start, len);
        let count = ntfs::open_with(&sub, &g)
            .ok()
            .and_then(|n| n.count_clusters());
        if let Some(c) = count {
            // $Bitmap is rounded up to 8 bytes
            g.clusters = g.clusters.min(c);
            g.sectors = g.clusters * (cs / 512);
        }
        self.ntfs.push((start, g));
        self.open_ntfs(start, (g.sectors + 1) * 512, g);
    }

    /// The partition `off` lies in, or the space between two: (start, end).
    fn region(&self, off: u64) -> (u64, u64) {
        let (mut a, mut b) = (0, self.src.len());
        for p in self.parts {
            let (start, end) = (p.start, p.start + p.len);
            if (start..end).contains(&off) {
                return (start, end.min(self.src.len()));
            }
            if end <= off {
                a = a.max(end);
            } else {
                b = b.min(start);
            }
        }
        (a, b)
    }

    /// MFT records that belong to no volume that opens.
    fn left_records(&mut self, records: &[Records]) {
        let mut regions: BTreeMap<(u64, u64, u64), Vec<Records>> = BTreeMap::new();
        for r in records {
            let of_mft = self.mfts.iter().any(|m| (m.0..m.1).contains(&r.off));
            // the first 16 are the filesystem's own files
            if !of_mft && r.end() > 16 {
                let (a, b) = self.region(r.off);
                regions.entry((a, b, r.size)).or_default().push(*r);
            }
        }
        for ((start, end, size), mut all) in regions {
            // The same record number twice means two filesystems, one after the other.
            all.sort_by_key(|r| std::cmp::Reverse(r.n));
            let mut sets: Vec<Vec<Records>> = Vec::new();
            for r in all {
                let apart = |x: &Records| r.end() <= x.first || x.end() <= r.first;
                match sets.iter().position(|s| s.iter().all(apart)) {
                    Some(k) => sets[k].push(r),
                    None if sets.len() < 8 => sets.push(vec![r]),
                    None => {}
                }
            }
            for set in sets {
                self.record_set(&set, (start, end), size);
            }
        }
    }

    fn record_set(&mut self, set: &[Records], region: (u64, u64), size: u64) {
        let pieces = |start: u64| -> Vec<ntfs::MftPiece> {
            let piece = |r: &Records| ntfs::MftPiece {
                first: r.first,
                off: r.off - start,
                n: r.n,
            };
            set.iter().map(piece).collect()
        };
        let blank = ntfs::Geo {
            sector: 512,
            cs: 4096,
            rs: size,
            clusters: 0,
            sectors: 0,
            mft: 0,
        };
        // Files that show whether a layout is right: their header has to be where the
        // record says.
        let disk = self.sub(0, u64::MAX);
        let files = ntfs::Ntfs::from_pieces(&disk, &blank, pieces(0))
            .samples(64, &|name| header_of(name).is_some());
        let fits = |start: u64, cs: u64| {
            let hit = |(name, cluster): &&(String, u64)| {
                let at = cluster.checked_mul(cs).and_then(|n| n.checked_add(start));
                at.is_some_and(|at| starts_right(self.src, at, name) == Some(true))
            };
            files.iter().filter(hit).count()
        };
        let first = set.iter().map(|r| r.off).min().unwrap_or(0);
        let last = set.iter().map(|r| r.off + r.n * r.size).max().unwrap_or(0);
        let mut best: Option<(usize, u64, ntfs::Geo)> = None;
        for &(start, g) in &self.ntfs {
            if g.rs == size && start >= region.0 && start <= first {
                let n = fits(start, g.cs);
                if best.is_none_or(|b| n > b.0) {
                    best = Some((n, start, g));
                }
            }
        }
        if best.is_none_or(|b| b.0 < 3) {
            for start in USUAL_STARTS.into_iter().chain([region.0]) {
                if start > first {
                    continue;
                }
                for cs in (9..=16).map(|k| 1u64 << k) {
                    let n = fits(start, cs);
                    if n >= 3 && best.is_none_or(|b| n > b.0) {
                        let len = region.1 - start;
                        let g = ntfs::Geo {
                            cs,
                            clusters: len / cs,
                            sectors: len / 512,
                            ..blank
                        };
                        best = Some((n, start, g));
                    }
                }
            }
        }
        // Without any sign of the layout only the files inside the records can be had.
        let (start, g) = best.map_or((region.0, blank), |b| (b.1, b.2));
        let len = g.sectors.saturating_mul(g.sector).max(last - start);
        self.add(start, len, FsKind::Ntfs, What::Ntfs(g, pieces(start)), None);
    }

    /// FAT folders. A folder names its own cluster, so any two of them give the cluster
    /// size and where the clusters start.
    fn left_folders(&mut self, folders: &[(u64, u32, u32)]) {
        let mut left = folders.to_vec();
        let mut layouts = self.fat.clone();
        layouts.sort_by_key(|l| self.opened(l.0, l.1.kind()).is_none());
        for (start, g) in layouts {
            self.folder_set(&mut left, start, g);
        }
        while left.len() >= 2 {
            let mut votes: HashMap<(u64, u64), usize> = HashMap::new();
            for (i, a) in left.iter().enumerate() {
                for b in left[i + 1..].iter().take(8) {
                    if let Some(l) = layout_of(a, b) {
                        *votes.entry(l).or_default() += 1;
                    }
                }
            }
            let Some((&(base, cs), _)) = votes.iter().max_by_key(|v| (*v.1, *v.0)) else {
                break;
            };
            let (start, end) = self.region(base);
            let g = fat::Geo::of_data(base - start, cs, end - start);
            if !self.folder_set(&mut left, start, g) {
                break;
            }
        }
    }

    /// Take the folders out of `left` that lie where this layout says they are.
    fn folder_set(&mut self, left: &mut Vec<(u64, u32, u32)>, start: u64, g: fat::Geo) -> bool {
        let (base, cs) = g.data_area();
        let mut mine = Vec::new();
        left.retain(|&(off, own, up)| {
            let here = start + base + (own as u64 - 2) * cs == off;
            if here {
                mine.push((own, up));
            }
            !here
        });
        if mine.is_empty() {
            return false;
        }
        match self.opened(start, g.kind()).map(|l| &mut l.what) {
            Some(What::Fat(_, list)) => list.extend(mine),
            _ => self.add(start, g.size(), g.kind(), What::Fat(g, mine), None),
        }
        true
    }

    /// exFAT folder entries. They don't say where they are, so a boot sector is needed:
    /// today's, if the card was formatted the same way as before.
    fn left_entries(&mut self, entries: &[u64]) {
        let mut layouts = self.exfat.clone();
        layouts.sort_by_key(|l| self.opened(l.0, FsKind::ExFat).is_none());
        let mut done: HashSet<u64> = HashSet::new();
        for (start, g) in layouts {
            let (base, cs) = g.data_area();
            let mut clusters: Vec<u32> = Vec::new();
            for &off in entries {
                let inside = off >= start + base && off < start + g.size();
                if inside && done.insert(off) {
                    clusters.push(((off - start - base) / cs) as u32 + 2);
                }
            }
            clusters.sort_unstable();
            clusters.dedup();
            if clusters.is_empty() {
                continue;
            }
            match self.opened(start, FsKind::ExFat).map(|l| &mut l.what) {
                Some(What::ExFat(_, list)) => list.extend(clusters),
                _ => {
                    let what = What::ExFat(g, clusters);
                    self.add(start, g.size(), FsKind::ExFat, what, None);
                }
            }
        }
    }
}

/// The filesystem this boot sector belongs to.
fn partition_kind(b: &[u8]) -> Option<FsKind> {
    if ntfs::Geo::parse(b).is_ok() {
        Some(FsKind::Ntfs)
    } else if exfat::probe(b) {
        Some(FsKind::ExFat)
    } else {
        fat::probe(b)
    }
}

/// Where the clusters start and how big they are, if both folders are on one FAT volume.
fn layout_of(a: &(u64, u32, u32), b: &(u64, u32, u32)) -> Option<(u64, u64)> {
    let (a, b) = if a.1 < b.1 { (a, b) } else { (b, a) };
    let (apart, n) = (b.0.checked_sub(a.0)?, (b.1 - a.1) as u64);
    if n == 0 || !apart.is_multiple_of(n) {
        return None;
    }
    let cs = apart / n;
    let ok = cs.is_power_of_two() && (512..=1 << 18).contains(&cs);
    let base = ok.then(|| a.0.checked_sub((a.1 as u64 - 2) * cs))??;
    Some((base, cs))
}

/// The header a file with this name starts with, for types where it always does.
fn header_of(name: &str) -> Option<(usize, &'static [u8])> {
    match extension_of(name).as_str() {
        // also seen without a tag, as RTF, or with other boxes first
        "mp3" | "doc" | "mov" => None,
        e => fat::magic_for(e),
    }
}

/// Does the data at `at` start the way a file of this name does? None: can't tell.
fn starts_right(src: &dyn Source, at: u64, name: &str) -> Option<bool> {
    let (off, magic) = header_of(name)?;
    let mut b = [0u8; 16];
    read_exact_at(src, at, &mut b).ok()?;
    Some(b[off..].starts_with(magic))
}

impl Lost {
    /// The files that were on it. Their places are relative to `part.start`. Files that
    /// were not deleted then are listed like the deleted ones: all of them are gone now.
    /// `progress(done, total)` returns false to stop.
    pub fn files(
        &self,
        src: &dyn Source,
        in_use: &InUse,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Vec<FoundFile>> {
        let start = self.part.start;
        let used = |at: u64| in_use.has(start + at);
        let none = Vec::new();
        let sub = Patched {
            src: SubSource::new(src, start, self.part.len),
            patches: self.whole.as_ref().unwrap_or(&none),
        };
        let whole = self.whole.is_some();
        let mut files = match &self.what {
            What::Ext => ext::open(&sub)?.scan(true, progress)?,
            What::Ntfs(g, mft) => {
                ntfs::Ntfs::from_pieces(&sub, g, mft.clone()).scan(true, progress)?
            }
            What::Fat(_, folders) if whole => fat::open(&sub)?.scan_lost(true, folders),
            What::Fat(g, folders) => fat::without_table(&sub, *g, &used).scan_lost(false, folders),
            What::ExFat(_, clusters) if whole => exfat::open(&sub)?.scan_lost(true, clusters),
            What::ExFat(g, clusters) => {
                exfat::without_bitmap(&sub, *g, &used).scan_lost(false, clusters)
            }
        };
        let no_layout = matches!(&self.what, What::Ntfs(g, _) if g.clusters == 0);
        for f in &mut files {
            if f.status == Status::Live {
                f.status = Status::Good;
            }
            f.deleted = true;
            if no_layout && !matches!(f.extents, Extents::None | Extents::Resident(_)) {
                f.extents = Extents::None;
                f.status = Status::Unsupported("cluster size unknown");
            }
            settle(f, src, start, in_use);
        }
        Ok(files)
    }
}

/// Take today's use of the space into account.
fn settle(f: &mut FoundFile, src: &dyn Source, start: u64, in_use: &InUse) {
    if !matches!(f.status, Status::Good | Status::Partial) {
        return;
    }
    let touched = |runs: &[Run]| {
        runs.iter().any(|r| {
            r.off.is_some_and(|o| {
                let next = in_use.next(start + o);
                next.is_some_and(|u| u.0 < start + o + r.len)
            })
        })
    };
    let first = match &mut f.extents {
        Extents::Packed(p) => {
            // one lost cluster spoils a whole unit of them
            if touched(&p.runs) {
                f.status = Status::Overwritten;
            }
            return;
        }
        Extents::Runs(runs) => {
            let first = runs.first().and_then(|r| r.off);
            if touched(runs) {
                *runs = without_used(runs, start, in_use);
                f.status = if runs.iter().all(|r| r.off.is_none()) {
                    Status::Overwritten
                } else {
                    Status::Partial
                };
            }
            first
        }
        _ => return,
    };
    // Free today, but a file that came after this one may have been there.
    if let Some(at) = first.map(|o| start + o).filter(|&a| !in_use.has(a)) {
        if starts_right(src, at, &f.path) == Some(false) {
            f.status = Status::Overwritten;
        }
    }
}

/// The same runs, with holes where today's files are.
fn without_used(runs: &[Run], start: u64, in_use: &InUse) -> Vec<Run> {
    let mut out = Vec::new();
    for r in runs {
        let Some(off) = r.off else {
            super::push_run(&mut out, None, r.len);
            continue;
        };
        let (mut at, end) = (start + off, start + off + r.len);
        while at < end {
            let (a, b) = in_use.next(at).unwrap_or((end, end));
            let (till, keep) = if a > at { (a, true) } else { (b, false) };
            let n = till.min(end) - at;
            super::push_run(&mut out, keep.then_some(at - start), n);
            at += n;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::exfat::tests::Img;
    use super::ntfs::tests::{attr_nonres, attr_res, fname, put, record};
    use super::*;
    use crate::device::MemSource;
    use std::io::{Cursor, Write};

    const CS: usize = 4096;
    const AT: usize = 1 << 20;
    /// Clusters and MFT records of the NTFS test volume.
    const CLUSTERS: usize = 1024;
    const MFT: usize = 4;
    const COPY: usize = 512;

    fn jpeg(n: usize, seed: u8) -> Vec<u8> {
        let mut v: Vec<u8> = (0..n).map(|i| (i as u8).wrapping_mul(37) ^ seed).collect();
        v[..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        v
    }

    fn photo(i: usize) -> Vec<u8> {
        jpeg(5000 + i, i as u8)
    }

    /// A volume with `records` MFT records: a folder `Photos` in record 40 and photos in
    /// records 41 and up, photo `i` in clusters 100 + 2 i.
    fn ntfs_volume(records: usize, photos: std::ops::Range<usize>) -> Vec<u8> {
        let mut d = vec![0u8; (CLUSTERS + 1) * CS];
        let sectors = CLUSTERS * 8;
        put(&mut d, 3, b"NTFS    ");
        put(&mut d, 11, &512u16.to_le_bytes());
        d[13] = 8;
        put(&mut d, 40, &(sectors as u64).to_le_bytes());
        put(&mut d, 48, &(MFT as u64).to_le_bytes());
        d[64] = 0xF6;
        put(&mut d, 510, &[0x55, 0xAA]);
        d.copy_within(0..512, sectors * 512);

        let mut bits = vec![0u8; CLUSTERS / 8];
        let mut take = |c: std::ops::Range<usize>| c.for_each(|c| bits[c / 8] |= 1 << (c % 8));
        let mft_clusters = records / 4;
        take(0..1);
        take(MFT..MFT + mft_clusters);
        take(COPY..COPY + 2);
        let run = |n: usize, at: usize| [0x21, n as u8, at as u8, (at >> 8) as u8, 0];
        let data = |n: usize, at: usize, size: usize| {
            attr_nonres(0x80, &run(n, at), size as u64, n as u64)
        };
        let set = |d: &mut Vec<u8>, no: usize, mut r: Vec<u8>| {
            r[44..48].copy_from_slice(&(no as u32).to_le_bytes());
            put(d, MFT * CS + no * 1024, &r);
        };
        let root = |name: &str| fname(5, 5, name);
        let mft = data(mft_clusters, MFT, records * 1024);
        set(&mut d, 0, record(1, 1, &[root("$MFT"), mft]));
        let copy = data(1, COPY, CS);
        set(&mut d, 1, record(1, 1, &[root("$MFTMirr"), copy]));
        set(&mut d, 5, record(3, 5, &[root(".")]));
        let bitmap = data(1, COPY + 1, CLUSTERS / 8);
        set(&mut d, 6, record(1, 6, &[root("$Bitmap"), bitmap]));
        if !photos.is_empty() {
            set(&mut d, 40, record(3, 1, &[root("Photos")]));
        }
        for i in photos {
            let (at, name) = (100 + 2 * i, format!("photo {i}.jpg"));
            take(at..at + 2);
            let attrs = [fname(40, 1, &name), data(2, at, 5000 + i)];
            set(&mut d, 41 + i, record(1, 1, &attrs));
            put(&mut d, at * CS, &photo(i));
        }
        set(
            &mut d,
            20,
            record(1, 1, &[root("note.txt"), attr_res(0x80, b"inside")]),
        );
        put(&mut d, (COPY + 1) * CS, &bits);
        d.copy_within(MFT * CS..(MFT + 1) * CS, COPY * CS);
        d
    }

    fn disk_with(volume: &[u8]) -> Vec<u8> {
        let mut d = vec![0u8; AT + volume.len() + (1 << 20)];
        d[AT..AT + volume.len()].copy_from_slice(volume);
        d
    }

    fn part(d: &[u8], len: usize) -> Vec<Partition> {
        vec![Partition {
            index: 1,
            start: AT as u64,
            len: len as u64,
            scheme: "MBR",
            kind: String::new(),
            name: String::new(),
            fs: crate::partition::detect_fs(&MemSource(d.to_vec()), AT as u64),
        }]
    }

    type Listing = Vec<(Partition, Vec<FoundFile>)>;

    fn search(src: &MemSource, parts: &[Partition]) -> Listing {
        let in_use = InUse::read(src, parts);
        let all = (0, src.len());
        let lost = find(src, parts, &in_use, all, &mut |_| true).unwrap();
        lost.iter()
            .map(|l| {
                let files = l.files(src, &in_use, &mut |_, _| true).unwrap();
                (l.part.clone(), files)
            })
            .collect()
    }

    fn content(src: &MemSource, p: &Partition, f: &FoundFile) -> Vec<u8> {
        let mut v = Vec::new();
        let sub = SubSource::new(src, p.start, p.len);
        super::super::write_content(&sub, f, &mut v).unwrap();
        v
    }

    fn file<'l>(l: &'l Listing, path: &str) -> (&'l Partition, &'l FoundFile) {
        l.iter()
            .find_map(|(p, v)| v.iter().find(|f| f.path == path).map(|f| (p, f)))
            .unwrap_or_else(|| panic!("{path} missing: {l:#?}"))
    }

    fn check_photos(src: &MemSource, l: &Listing, dir: &str, photos: std::ops::Range<usize>) {
        for i in photos {
            let (p, f) = file(l, &format!("{dir}/photo {i}.jpg"));
            assert_eq!((f.status, f.deleted), (Status::Good, true), "photo {i}");
            assert!(content(src, p, f) == photo(i), "photo {i} differs");
        }
    }

    #[test]
    fn deleted_ntfs_partition() {
        let volume = ntfs_volume(64, 0..8);
        let whole = disk_with(&volume);
        let boot = AT..AT + 512;
        let backup = AT + CLUSTERS * CS..AT + CLUSTERS * CS + 512;
        // both boot sectors, only the copy, none
        for gone in [vec![], vec![boot.clone()], vec![boot, backup]] {
            let mut d = whole.clone();
            for r in gone {
                d[r].fill(0);
            }
            let src = MemSource(d);
            let l = search(&src, &[]);
            assert_eq!(l.len(), 1, "{l:#?}");
            assert_eq!(l[0].0.start, AT as u64);
            assert_eq!(
                (l[0].0.fs, l[0].0.kind.as_str()),
                (FsKind::Ntfs, "lost partition")
            );
            check_photos(&src, &l, "Photos", 0..8);
            let (p, note) = file(&l, "note.txt");
            assert_eq!(content(&src, p, note), b"inside");
        }
    }

    #[test]
    fn formatted_ntfs() {
        let mut d = disk_with(&ntfs_volume(64, 0..8));
        // the new volume has a shorter MFT, and a file where photo 3 was
        let mut new = ntfs_volume(32, 0..0);
        new[(COPY + 1) * CS + 106 / 8] |= 1 << (106 % 8);
        let new_mft = MFT * CS..MFT * CS + 32 * 1024;
        for r in [0..CS, new_mft, COPY * CS..(COPY + 2) * CS] {
            d[AT + r.start..AT + r.end].copy_from_slice(&new[r]);
        }
        let parts = part(&d, new.len());
        let src = MemSource(d);
        let l = search(&src, &parts);
        assert_eq!(l.len(), 1, "{l:#?}");
        assert_eq!(
            (l[0].0.index, l[0].0.kind.as_str()),
            (2, "left MFT records")
        );
        check_photos(&src, &l, "Photos", 0..3);
        check_photos(&src, &l, "Photos", 4..8);
        let (p, f) = file(&l, "Photos/photo 3.jpg");
        assert_eq!(f.status, Status::Partial);
        let got = content(&src, p, f);
        assert!(got[..CS].iter().all(|&b| b == 0) && got[CS..] == photo(3)[CS..]);
    }

    /// Nothing but some MFT records: the files' headers tell the cluster size.
    #[test]
    fn mft_records_alone() {
        let mut d = disk_with(&ntfs_volume(64, 0..8));
        d[AT..AT + CS].fill(0);
        d[AT + MFT * CS..AT + MFT * CS + 32 * 1024].fill(0);
        d[AT + COPY * CS..AT + (COPY + 1) * CS].fill(0);
        d[AT + CLUSTERS * CS..].fill(0);
        let src = MemSource(d);
        let l = search(&src, &[]);
        assert_eq!(l.len(), 1, "{l:#?}");
        check_photos(&src, &l, "Photos", 0..8);

        // and without any header to go by, no file is offered with a guessed content
        let mut d = src.0;
        for i in 0..8 {
            d[AT + (100 + 2 * i) * CS] = 0;
        }
        let src = MemSource(d);
        for (_, files) in search(&src, &[]) {
            assert!(
                files.iter().all(|f| !f.status.recoverable(false)),
                "{files:#?}"
            );
        }
    }

    /// Its folders fit in one cluster each, so they survive losing the table.
    fn fat_volume(size: usize) -> Vec<u8> {
        let mut v = Cursor::new(vec![0u8; size]);
        format_fat(&mut v);
        let fs = fatfs::FileSystem::new(&mut v, fatfs::FsOptions::new()).unwrap();
        let root = fs.root_dir();
        root.create_dir("DCIM").unwrap();
        root.create_dir("DCIM/Summer holiday").unwrap();
        for i in 0..6 {
            let name = format!("DCIM/Summer holiday/photo {i}.jpg");
            root.create_file(&name)
                .unwrap()
                .write_all(&photo(i))
                .unwrap();
        }
        root.create_file("top.jpg")
            .unwrap()
            .write_all(&photo(9))
            .unwrap();
        drop(root);
        fs.unmount().unwrap();
        let mut v = v.into_inner();
        // fatfs gives `.` and `..` long names, which nobody else does: put them first
        for b in v.as_chunks_mut::<512>().0 {
            if b[32..].starts_with(b".          ") && b[96..].starts_with(b"..         ") {
                b.copy_within(32..64, 0);
                b.copy_within(96..128, 32);
                b[64] = 0xE5;
                b[96] = 0xE5;
            }
        }
        v
    }

    fn format_fat(v: &mut Cursor<Vec<u8>>) {
        let opts = fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(512);
        fatfs::format_volume(v, opts).unwrap();
    }

    fn folder_of(l: &Listing, name: &str) -> String {
        let mut all = l.iter().flat_map(|(_, v)| v);
        let f = all.find(|f| f.path.ends_with(name));
        let f = f.unwrap_or_else(|| panic!("{name} missing: {l:#?}"));
        f.path.rsplit_once('/').unwrap().0.to_string()
    }

    #[test]
    fn deleted_fat_partition() {
        let src = MemSource(disk_with(&fat_volume(40 << 20)));
        let l = search(&src, &[]);
        assert_eq!(l.len(), 1, "{l:#?}");
        assert_eq!((l[0].0.fs, l[0].0.start), (FsKind::Fat32, AT as u64));
        check_photos(&src, &l, "DCIM/Summer holiday", 0..6);
        file(&l, "top.jpg");
        assert_eq!(l[0].1.len(), 7, "listed twice: {l:#?}");

        // the first sector is damaged, but there is a copy
        let mut d = src.0;
        assert!(d[AT..AT + 512] == d[AT + 6 * 512..AT + 7 * 512]);
        d[AT..AT + 512].fill(0);
        let l = search(&MemSource(d), &[]);
        assert_eq!((l.len(), l[0].0.start, l[0].1.len()), (1, AT as u64, 7));
    }

    #[test]
    fn formatted_fat() {
        let old = fat_volume(40 << 20);
        // fatfs expects a blank disk; clear what other systems clear: tables and root folder
        let (base, cs) = fat::Geo::parse(&old).unwrap().data_area();
        let mut v = old;
        v[..(base + cs) as usize].fill(0);
        let mut v = Cursor::new(v);
        format_fat(&mut v);
        let new = v.into_inner();
        let d = disk_with(&new);
        let parts = part(&d, new.len());
        assert_eq!(parts[0].fs, FsKind::Fat32);
        let src = MemSource(d);
        let l = search(&src, &parts);
        let dir = folder_of(&l, "photo 0.jpg");
        assert!(
            dir.starts_with("$Orphan/folder_") && dir.ends_with("/Summer holiday"),
            "{dir}"
        );
        check_photos(&src, &l, &dir, 0..6);

        // and with nothing at all left of the old or new volume but the data area
        let mut d = disk_with(&new);
        d[..AT + base as usize].fill(0);
        let src = MemSource(d);
        let l = search(&src, &[]);
        check_photos(&src, &l, &folder_of(&l, "photo 0.jpg"), 0..6);
    }

    #[test]
    fn formatted_exfat() {
        let blank = Img::new().finish();
        let mut img = Img::new();
        let mut inner = Vec::new();
        for i in 0..8 {
            let c = 40 + 2 * i as u32;
            img.write(&[c, c + 1], &photo(i));
            let (name, size) = (format!("photo {i}.jpg"), 5000 + i as u64);
            inner.extend(Img::set(&name, false, c, size, true, false));
        }
        inner.resize(CS, 0);
        img.write(&[21], &inner);
        let mut top = Img::set("Summer holiday", true, 21, CS as u64, true, false);
        top.resize(CS, 0);
        img.write(&[20], &top);
        img.root_set("DCIM", 20);
        let mut d = img.finish();
        // boot sector, FAT, bitmap and root folder as new
        let end = Img::coff(4);
        d[..end].copy_from_slice(&blank[..end]);
        let len = d.len();
        let d = disk_with(&d);
        let parts = part(&d, len);
        assert_eq!(parts[0].fs, FsKind::ExFat);
        let src = MemSource(d);
        let l = search(&src, &parts);
        check_photos(&src, &l, "$Orphan/folder_20/Summer holiday", 0..8);
        assert_eq!(l.iter().map(|x| x.1.len()).sum::<usize>(), 8, "{l:#?}");

        // the boot sector survives only as the copy, and nothing opens any more
        let mut d = src.0;
        d.copy_within(AT..AT + 512, AT + 12 * 512);
        d[AT..AT + 512].fill(0);
        d[AT + Img::coff(2)..AT + end].fill(0);
        let src = MemSource(d);
        let l = search(&src, &[]);
        check_photos(&src, &l, "$Orphan/folder_20/Summer holiday", 0..8);
    }

    #[test]
    fn nothing_lost_on_a_healthy_disk() {
        for volume in [ntfs_volume(64, 0..8), fat_volume(40 << 20)] {
            let d = disk_with(&volume);
            let parts = part(&d, volume.len());
            let l = search(&MemSource(d), &parts);
            assert!(l.iter().all(|x| x.1.is_empty()), "{l:#?}");
        }
    }
}
