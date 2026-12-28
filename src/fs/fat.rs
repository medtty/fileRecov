//! FAT12/16/32: deleted directory entries keep the name (minus its first byte, which
//! long-file-name entries let us restore), size, start cluster and timestamp. The FAT
//! chain is cleared on delete, so data is assumed contiguous from the start cluster,
//! the same assumption TestDisk and PhotoRec make. Where the file's structure does not
//! hold together that way, other layouts are tried (see `relayout`).

use super::{push_run, relayout, Extents, FoundFile, Status};
use crate::device::{read_exact_at, read_tolerant, Source};
use crate::partition::FsKind;
use crate::util::{extension_of, fat_to_unix};
use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};

const EOC: u32 = 0x0FFF_FFFF;
const BAD: u32 = 0x0FFF_FFF7;

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Geo {
    bps: u64,
    reserved: u64,
    nfats: u64,
    root_entries: u64,
    fat_secs: u64,
    spc: u64,
    root_cluster: u32,
    kind: FsKind,
    clusters: u32,
}

impl Geo {
    /// Where cluster 2 starts, and the cluster size.
    pub(super) fn data_area(&self) -> (u64, u64) {
        let root = (self.root_entries * 32).div_ceil(self.bps);
        let start = self.reserved + self.nfats * self.fat_secs + root;
        (start * self.bps, self.bps * self.spc)
    }

    /// Bytes from the boot sector to the end of the last cluster.
    pub(super) fn size(&self) -> u64 {
        let (base, cs) = self.data_area();
        base + self.clusters as u64 * cs
    }

    pub(super) fn kind(&self) -> FsKind {
        self.kind
    }

    /// FAT32 with only the data area known.
    pub(super) fn of_data(base: u64, cs: u64, end: u64) -> Geo {
        Geo {
            bps: 512,
            reserved: base / 512,
            nfats: 0,
            root_entries: 0,
            fat_secs: 0,
            spc: cs / 512,
            root_cluster: 0,
            kind: FsKind::Fat32,
            clusters: (end.saturating_sub(base) / cs).min(BAD as u64 - 2) as u32,
        }
    }

    pub(super) fn parse(b: &[u8]) -> Option<Geo> {
        if b.len() < 512 {
            return None;
        }
        let bps = le16(b, 11);
        let spc = b[13] as u64;
        let reserved = le16(b, 14);
        let nfats = b[16] as u64;
        let root_entries = le16(b, 17);
        let total = match le16(b, 19) {
            0 => le32(b, 32),
            n => n,
        };
        let fat_secs = match le16(b, 22) {
            0 => le32(b, 36),
            n => n,
        };
        if !matches!(bps, 512 | 1024 | 2048 | 4096)
            || spc == 0
            || !spc.is_power_of_two()
            || reserved == 0
            || !(1..=4).contains(&nfats)
            || fat_secs == 0
            || total == 0
        {
            return None;
        }
        let root_secs = (root_entries * 32).div_ceil(bps);
        let data_secs = total.checked_sub(reserved + nfats * fat_secs + root_secs)?;
        let clusters = data_secs / spc;
        let kind = if clusters < 4085 {
            FsKind::Fat12
        } else if clusters < 65525 {
            FsKind::Fat16
        } else {
            FsKind::Fat32
        };
        if (kind == FsKind::Fat32) != (root_entries == 0) {
            return None;
        }
        let root_cluster = if kind == FsKind::Fat32 {
            le32(b, 44) as u32
        } else {
            0
        };
        Some(Geo {
            bps,
            reserved,
            nfats,
            root_entries,
            fat_secs,
            spc,
            root_cluster,
            kind,
            clusters: clusters as u32,
        })
    }
}

/// Filesystem type if `b` (a boot sector) is FAT.
pub fn probe(b: &[u8]) -> Option<FsKind> {
    if b.len() < 512 || b[510] != 0x55 || b[511] != 0xAA || !(b[0] == 0xEB || b[0] == 0xE9) {
        return None;
    }
    Geo::parse(b).map(|g| g.kind)
}

pub struct Fat<'a> {
    src: &'a dyn Source,
    g: Geo,
    cs: u64,
    fat: Vec<u32>,
    root_start: u64,
    root_len: u64,
    data_start: u64,
}

enum Loc {
    Root16,
    Chain(u32),
    Contig(u32),
}

struct Raw {
    name: String,
    attr: u8,
    lo: u16,
    hi: u16,
    size: u32,
    deleted: bool,
    date: u16,
    time: u16,
}

pub fn open(src: &dyn Source) -> Result<Fat<'_>> {
    let mut b = [0u8; 512];
    read_exact_at(src, 0, &mut b).context("cannot read FAT boot sector")?;
    if probe(&b).is_none() {
        bail!("not a FAT volume");
    }
    let g = Geo::parse(&b).context("bad FAT geometry")?;
    let fat_start = g.reserved * g.bps;
    let fat_bytes = g.fat_secs * g.bps;
    let mut raw = vec![0u8; fat_bytes as usize];
    read_tolerant(src, fat_start, &mut raw);
    let n = (g.clusters as usize + 2).min(match g.kind {
        FsKind::Fat12 => raw.len() * 2 / 3,
        FsKind::Fat16 => raw.len() / 2,
        _ => raw.len() / 4,
    });
    let fat: Vec<u32> = (0..n)
        .map(|i| match g.kind {
            FsKind::Fat12 => {
                let o = i * 3 / 2;
                let v = u16::from_le_bytes([raw[o], *raw.get(o + 1).unwrap_or(&0)]) as u32;
                match if i & 1 == 1 { v >> 4 } else { v & 0xFFF } {
                    x if x >= 0xFF8 => EOC,
                    0xFF7 => BAD,
                    x => x,
                }
            }
            FsKind::Fat16 => match u16::from_le_bytes([raw[2 * i], raw[2 * i + 1]]) as u32 {
                x if x >= 0xFFF8 => EOC,
                0xFFF7 => BAD,
                x => x,
            },
            _ => u32::from_le_bytes(raw[4 * i..4 * i + 4].try_into().unwrap()) & 0x0FFF_FFFF,
        })
        .collect();
    let root_start = fat_start + g.nfats * fat_bytes;
    let root_len = (g.root_entries * 32).div_ceil(g.bps) * g.bps;
    Ok(Fat {
        src,
        g,
        cs: g.bps * g.spc,
        fat,
        root_start,
        root_len,
        data_start: root_start + root_len,
    })
}

/// A volume whose allocation table is gone: only `used` tells which places (relative to
/// the volume) can't hold its files any more.
pub(super) fn without_table<'a>(
    src: &'a dyn Source,
    g: Geo,
    used: &dyn Fn(u64) -> bool,
) -> Fat<'a> {
    let (data_start, cs) = g.data_area();
    let n = g
        .clusters
        .min(((src.len().saturating_sub(data_start)) / cs) as u32);
    Fat {
        src,
        g,
        cs,
        fat: (0..n as u64 + 2)
            .map(|c| match c.checked_sub(2) {
                Some(k) if !used(data_start + k * cs) => 0,
                _ => EOC,
            })
            .collect(),
        root_start: 0,
        root_len: 0,
        data_start,
    }
}

/// (own cluster, parent's cluster) if a folder starts here: its first two entries are
/// `.` and `..`. The parent is 0 for folders in the root.
pub(super) fn folder_head(b: &[u8]) -> Option<(u32, u32)> {
    let ok = b.len() >= 64
        && b.starts_with(b".          ")
        && b[32..].starts_with(b"..         ")
        && b[11] & 0x18 == 0x10
        && b[43] & 0x18 == 0x10;
    let first = |o: usize| (le16(b, o + 20) << 16 | le16(b, o + 26)) as u32;
    (ok && first(0) >= 2).then(|| (first(0), first(32)))
}

/// Could this cluster be part of a folder, after its first one?
fn folder_goes_on(b: &[u8]) -> bool {
    let e = b.as_chunks::<32>().0;
    folder_head(b).is_none()
        && e.iter().take_while(|e| e[0] != 0).all(|e| {
            let long = e[11] == 0x0F && e[12] == 0 && e[26..28] == [0, 0];
            long || (e[11] & 0xC8 == 0 && (e[0] >= 0x20 || e[0] == 5))
        })
}

fn lfn_checksum(short: &[u8; 11]) -> u8 {
    short
        .iter()
        .fold(0u8, |s, &c| s.rotate_right(1).wrapping_add(c))
}

fn parse_dir(buf: &[u8]) -> Vec<Raw> {
    let mut out = Vec::new();
    let mut lfn: Vec<(u8, Vec<u16>)> = Vec::new();
    for e in buf.as_chunks::<32>().0.iter() {
        if e[0] == 0 {
            break;
        }
        let deleted = e[0] == 0xE5;
        if e[11] == 0x0F {
            if !deleted && e[0] & 0x40 != 0 {
                lfn.clear(); // first physical entry of a new long name
            }
            let mut u = Vec::with_capacity(13);
            for (a, b) in [(1, 11), (14, 26), (28, 32)] {
                for k in (a..b).step_by(2) {
                    u.push(u16::from_le_bytes([e[k], e[k + 1]]));
                }
            }
            lfn.push((e[13], u));
            continue;
        }
        let parts = std::mem::take(&mut lfn);
        if e[11] & 0x08 != 0 && e[11] & 0x10 == 0 {
            continue; // volume label
        }
        let mut short = [0u8; 11];
        short.copy_from_slice(&e[0..11]);
        if short[0] == 0x05 {
            short[0] = 0xE5;
        }

        let mut long = None;
        let mut first_ok = !deleted;
        if !parts.is_empty() && parts.iter().all(|p| p.0 == parts[0].0) {
            let sum = parts[0].0;
            let mut units: Vec<u16> = parts
                .iter()
                .rev()
                .flat_map(|p| p.1.iter().copied())
                .collect();
            if let Some(z) = units.iter().position(|&u| u == 0) {
                units.truncate(z);
            }
            let name: String = char::decode_utf16(units)
                .map(|c| c.unwrap_or('_'))
                .collect();
            if deleted {
                // The first byte was overwritten with 0xE5: find the byte that makes the
                // checksum match, trying the long name's own first letter first.
                let guess = name
                    .chars()
                    .next()
                    .filter(char::is_ascii)
                    .map(|c| c.to_ascii_uppercase() as u8);
                for c in guess.into_iter().chain(0x20u8..0x7F) {
                    let mut s = short;
                    s[0] = c;
                    if lfn_checksum(&s) == sum {
                        short = s;
                        first_ok = true;
                        long = Some(name);
                        break;
                    }
                }
            } else if lfn_checksum(&short) == sum {
                long = Some(name);
            }
        }
        let name = long.unwrap_or_else(|| {
            let latin = |b: &[u8]| -> String {
                b.iter()
                    .map(|&c| c as char)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            };
            let mut base = latin(&short[0..8]);
            let mut ext = latin(&short[8..11]);
            if !first_ok && !base.is_empty() {
                base.replace_range(0..base.chars().next().unwrap().len_utf8(), "_");
            }
            if e[12] & 0x08 != 0 {
                base = base.to_lowercase();
            }
            if e[12] & 0x10 != 0 {
                ext = ext.to_lowercase();
            }
            if ext.is_empty() {
                base
            } else {
                format!("{base}.{ext}")
            }
        });
        out.push(Raw {
            name,
            attr: e[11],
            lo: u16::from_le_bytes([e[26], e[27]]),
            hi: u16::from_le_bytes([e[20], e[21]]),
            size: u32::from_le_bytes(e[28..32].try_into().unwrap()),
            deleted,
            date: u16::from_le_bytes([e[24], e[25]]),
            time: u16::from_le_bytes([e[22], e[23]]),
        });
    }
    out
}

/// Header bytes (offset, magic) a file of this extension starts with, if known. Used to
/// find FAT32 files whose start-cluster high word was cleared on delete.
pub(crate) fn magic_for(ext: &str) -> Option<(usize, &'static [u8])> {
    Some(match ext {
        "jpg" | "jpeg" => (0, &[0xFF, 0xD8, 0xFF]),
        "png" => (0, b"\x89PNG"),
        "gif" => (0, b"GIF8"),
        "bmp" => (0, b"BM"),
        "pdf" => (0, b"%PDF"),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" | "epub" | "jar" | "apk" => {
            (0, b"PK\x03\x04")
        }
        "doc" | "xls" | "ppt" | "msg" => (0, &[0xD0, 0xCF, 0x11, 0xE0]),
        "7z" => (0, b"7z\xBC\xAF"),
        "exe" | "dll" => (0, b"MZ"),
        "mp3" => (0, b"ID3"),
        "wav" | "avi" | "webp" => (0, b"RIFF"),
        "mp4" | "mov" | "m4a" | "m4v" | "3gp" | "heic" => (4, b"ftyp"),
        _ => return None,
    })
}

impl<'a> Fat<'a> {
    /// Where cluster 2 starts (relative to the volume) and the cluster size.
    pub fn data_area(&self) -> (u64, u64) {
        (self.data_start, self.cs)
    }

    pub fn kind(&self) -> FsKind {
        self.g.kind
    }

    /// Bytes from the start of the volume to the end of its last cluster.
    pub(super) fn size(&self) -> u64 {
        self.data_start + (self.fat.len() as u64 - 2) * self.cs
    }

    /// Does the allocation table start the way every one does? (Formatting clears the rest
    /// of it, but a boot sector left behind usually has no table at all.)
    pub(super) fn has_table(&self) -> bool {
        self.fat.first().is_some_and(|&f| f & 0xF0 == 0xF0)
    }

    /// Byte ranges (relative to the volume, merged) of data clusters the FAT marks free.
    /// Deleted files live here; everything else belongs to files that still exist.
    pub fn free_ranges(&self) -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = Vec::new();
        for c in 2..self.fat.len() as u32 {
            if self.fat[c as usize] != 0 {
                continue;
            }
            let o = self.coff(c);
            let e = (o + self.cs).min(self.src.len());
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

    fn valid(&self, c: u32) -> bool {
        c >= 2 && (c as usize) < self.fat.len()
    }

    fn free(&self, c: u32) -> bool {
        self.fat.get(c as usize) == Some(&0)
    }

    fn coff(&self, c: u32) -> u64 {
        self.data_start + (c as u64 - 2) * self.cs
    }

    fn chain(&self, start: u32) -> Vec<u32> {
        let mut v = Vec::new();
        let mut c = start;
        while self.valid(c) && v.len() < self.fat.len() {
            v.push(c);
            let nx = self.fat[c as usize];
            if !(2..BAD).contains(&nx) {
                break;
            }
            c = nx;
        }
        v
    }

    fn read_cluster(&self, c: u32, out: &mut Vec<u8>) {
        let s = out.len();
        out.resize(s + self.cs as usize, 0);
        read_tolerant(self.src, self.coff(c), &mut out[s..]);
    }

    fn read_dir(&self, loc: &Loc) -> Vec<u8> {
        let mut buf = Vec::new();
        match *loc {
            Loc::Root16 => {
                buf.resize(self.root_len as usize, 0);
                read_tolerant(self.src, self.root_start, &mut buf);
            }
            Loc::Chain(c) => {
                for cl in self.chain(c).into_iter().take(65536) {
                    self.read_cluster(cl, &mut buf);
                }
            }
            Loc::Contig(c) => {
                // Deleted folder: its chain is gone; follow free clusters while the
                // directory looks like it continues.
                let mut cl = c;
                while self.valid(cl) && buf.len() < 64 * self.cs as usize {
                    let at = buf.len();
                    self.read_cluster(cl, &mut buf);
                    if at > 0 && !folder_goes_on(&buf[at..]) {
                        buf.truncate(at);
                        break;
                    }
                    if buf[buf.len() - 32] == 0 {
                        break;
                    }
                    cl += 1;
                    if !self.free(cl) {
                        break;
                    }
                }
            }
        }
        buf
    }

    fn contig_status(&self, c: u32, n: u32) -> Option<Status> {
        let last = c.checked_add(n.max(1) - 1)?;
        if !self.valid(c) || !self.valid(last) {
            return None;
        }
        let used = (c..=last).filter(|&x| !self.free(x)).count() as u32;
        Some(if used == 0 {
            Status::Good
        } else if used == n {
            Status::Overwritten
        } else {
            Status::Partial
        })
    }

    fn starts_with(&self, c: u32, (off, magic): (usize, &[u8])) -> bool {
        let mut b = [0u8; 16];
        self.valid(c)
            && read_exact_at(self.src, self.coff(c), &mut b).is_ok()
            && b[off..].starts_with(magic)
    }

    fn file(&self, e: &Raw, path: String, deleted: bool) -> FoundFile {
        let fat32 = self.g.kind == FsKind::Fat32;
        let mut c = self.first(e);
        let size = e.size as u64;
        let mut runs = Vec::new();
        let status = if size == 0 || c == 0 {
            Status::NoData
        } else if !deleted {
            let mut covered = 0;
            for cl in self.chain(c) {
                if covered >= size {
                    break;
                }
                push_run(&mut runs, Some(self.coff(cl)), self.cs);
                covered += self.cs;
            }
            if covered < size {
                Status::Partial
            } else {
                Status::Live
            }
        } else {
            let n = size.div_ceil(self.cs).min(u32::MAX as u64) as u32;
            if fat32 && e.hi == 0 {
                if let Some(m) = magic_for(&extension_of(&e.name)) {
                    if !self.starts_with(c, m) {
                        let max_hi = (self.fat.len() as u32) >> 16;
                        if let Some(cand) =
                            (1..=max_hi).map(|hi| hi << 16 | e.lo as u32).find(|&k| {
                                self.contig_status(k, n) == Some(Status::Good)
                                    && self.starts_with(k, m)
                            })
                        {
                            c = cand;
                        }
                    }
                }
            }
            match self.contig_status(c, n) {
                Some(st) => {
                    // Clusters that now belong to other files are written as zeros, so a
                    // partial file never silently contains another file's data.
                    let mut k = c;
                    while k < c + n {
                        let free = self.free(k);
                        let mut j = k + 1;
                        while j < c + n && self.free(j) == free {
                            j += 1;
                        }
                        runs.push(super::Run {
                            off: free.then(|| self.coff(k)),
                            len: (j - k) as u64 * self.cs,
                        });
                        k = j;
                    }
                    st
                }
                None => Status::Unsupported("start cluster out of range"),
            }
        };
        FoundFile {
            id: c as u64,
            path,
            size,
            deleted,
            status,
            mtime: fat_to_unix(e.date, e.time),
            extents: if runs.is_empty() {
                Extents::None
            } else {
                Extents::Runs(runs)
            },
        }
    }

    /// List deleted files (and live ones too if `include_live`).
    pub fn scan(&self, include_live: bool) -> Result<Vec<FoundFile>> {
        let mut seen = HashSet::new();
        let mut out = self.walk(include_live, &mut seen);
        self.relayout(&mut out);
        Ok(out)
    }

    /// Files of a volume that was formatted or deleted: those its root folder leads to (if
    /// it still has one), and those in `folders`, found on the disk by [`folder_head`].
    pub(super) fn scan_lost(&self, root: bool, folders: &[(u32, u32)]) -> Vec<FoundFile> {
        let mut seen = HashSet::new();
        let mut out = if root {
            self.walk(true, &mut seen)
        } else {
            Vec::new()
        };
        let left: Vec<(u32, u32, Vec<Raw>)> = folders
            .iter()
            .filter(|f| self.valid(f.0) && seen.insert(f.0))
            .map(|&(c, up)| (c, up, parse_dir(&self.read_dir(&Loc::Contig(c)))))
            .collect();
        // a folder's name is in the one above it
        let mut names: HashMap<u32, (&str, u32)> = HashMap::new();
        for (c, _, entries) in &left {
            for e in entries.iter().filter(|e| e.attr & 0x10 != 0) {
                if e.name != "." && e.name != ".." {
                    names.entry(self.first(e)).or_insert((&e.name, *c));
                }
            }
        }
        let above: HashMap<u32, u32> = left.iter().map(|f| (f.0, f.1)).collect();
        for (c, _, entries) in &left {
            let mut path = Vec::new();
            let mut at = *c;
            loop {
                let up = above.get(&at).copied().unwrap_or(0);
                match names.get(&at).filter(|n| n.1 == up) {
                    Some(&(name, _)) if path.len() < 64 => path.push(name.to_string()),
                    _ => {
                        path.push(format!("$Orphan/folder_{at}"));
                        break;
                    }
                }
                at = up;
            }
            path.reverse();
            let path = path.join("/");
            for e in entries.iter().filter(|e| e.attr & 0x10 == 0) {
                out.push(self.file(e, format!("{path}/{}", e.name), true));
            }
        }
        self.relayout(&mut out);
        out
    }

    fn first(&self, e: &Raw) -> u32 {
        if self.g.kind == FsKind::Fat32 {
            (e.hi as u32) << 16 | e.lo as u32
        } else {
            e.lo as u32
        }
    }

    /// The files the root folder leads to. `seen` gets the clusters of the folders.
    fn walk(&self, include_live: bool, seen: &mut HashSet<u32>) -> Vec<FoundFile> {
        let root = if self.g.kind == FsKind::Fat32 {
            Loc::Chain(self.g.root_cluster)
        } else {
            Loc::Root16
        };
        let mut stack = vec![(root, String::new(), false)];
        let mut out = Vec::new();
        while let Some((loc, path, parent_deleted)) = stack.pop() {
            let buf = self.read_dir(&loc);
            if matches!(loc, Loc::Contig(_)) {
                // A folder starts with its "." entry (possibly after LFN entries); if not,
                // the deleted folder's cluster was reused.
                let first = buf.as_chunks::<32>().0.iter().find(|e| e[11] != 0x0F);
                if !first.is_some_and(|e| e.starts_with(b".          ")) {
                    continue;
                }
            }
            for e in parse_dir(&buf) {
                if e.name == "." || e.name == ".." {
                    continue;
                }
                let deleted = e.deleted || parent_deleted;
                let full = if path.is_empty() {
                    e.name.clone()
                } else {
                    format!("{path}/{}", e.name)
                };
                if e.attr & 0x10 != 0 {
                    let c = self.first(&e);
                    if self.valid(c) && seen.insert(c) {
                        stack.push((
                            if deleted {
                                Loc::Contig(c)
                            } else {
                                Loc::Chain(c)
                            },
                            full,
                            deleted,
                        ));
                    }
                    continue;
                }
                if deleted || include_live {
                    out.push(self.file(&e, full, deleted));
                }
            }
        }
        out
    }

    fn relayout(&self, files: &mut [FoundFile]) {
        let space = relayout::Space {
            src: self.src,
            base: self.data_start,
            cluster: self.cs,
            end: self.fat.len() as u32,
            used: &|c| !self.free(c),
        };
        relayout::fix(&space, files);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;
    use std::io::{Cursor, Write};

    fn pattern(n: usize, seed: u8) -> Vec<u8> {
        (0..n)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    fn make(fat_type: fatfs::FatType, size: usize) -> Vec<u8> {
        let mut disk = Cursor::new(vec![0u8; size]);
        let mut opts = fatfs::FormatVolumeOptions::new().fat_type(fat_type);
        if fat_type == fatfs::FatType::Fat32 {
            opts = opts.bytes_per_cluster(512);
        }
        fatfs::format_volume(&mut disk, opts).unwrap();
        {
            let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
            let root = fs.root_dir();
            root.create_dir("Docs").unwrap();
            let mut jpg = pattern(3000, 1);
            jpg[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
            let files: [(&str, Vec<u8>); 4] = [
                ("Docs/Quarterly Report.pdf", pattern(9000, 2)),
                ("A long file name.jpg", jpg),
                ("keep.txt", b"live file".to_vec()),
                ("Docs/Notes about things.txt", b"deleted note".to_vec()),
            ];
            for (name, data) in &files {
                root.create_file(name).unwrap().write_all(data).unwrap();
            }
            root.remove("Docs/Quarterly Report.pdf").unwrap();
            root.remove("Docs/Notes about things.txt").unwrap();
            root.remove("Docs").unwrap();
            root.remove("A long file name.jpg").unwrap();
        }
        disk.into_inner()
    }

    fn check(kind: fatfs::FatType, size: usize, expect: FsKind) {
        let src = MemSource(make(kind, size));
        assert_eq!(crate::partition::detect_fs(&src, 0), expect);
        let fs = open(&src).unwrap();
        let files = fs.scan(false).unwrap();
        let get = |p: &str| {
            files
                .iter()
                .find(|f| f.path == p)
                .unwrap_or_else(|| panic!("{p} missing: {:#?}", files))
        };
        assert!(!files.iter().any(|f| f.path == "keep.txt"));

        let dir = tempfile::tempdir().unwrap();
        for (p, want) in [
            ("Docs/Quarterly Report.pdf", pattern(9000, 2)),
            ("Docs/Notes about things.txt", b"deleted note".to_vec()),
        ] {
            let f = get(p);
            assert_eq!(f.status, Status::Good, "{p}");
            let out = dir.path().join("x");
            crate::fs::recover(&src, f, &out).unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), want, "{p}");
        }
        let j = get("A long file name.jpg");
        assert_eq!(j.size, 3000);
        assert!(j.mtime.is_some());

        let all = fs.scan(true).unwrap();
        let keep = all.iter().find(|f| f.path == "keep.txt").unwrap();
        assert_eq!(keep.status, Status::Live);

        // Free space covers every deleted file's data and none of the live file's.
        let free = fs.free_ranges();
        let first = |f: &FoundFile| match &f.extents {
            Extents::Runs(r) => r[0].off.unwrap(),
            _ => panic!("no runs for {}", f.path),
        };
        let inside = |o: u64| free.iter().any(|&(a, b)| a <= o && o < b);
        for p in [
            "Docs/Quarterly Report.pdf",
            "Docs/Notes about things.txt",
            "A long file name.jpg",
        ] {
            assert!(inside(first(get(p))), "{p} not in free space");
        }
        assert!(!inside(first(keep)), "live file in free space");
        assert!(
            free.windows(2).all(|w| w[0].1 < w[1].0),
            "ranges not merged/sorted"
        );
    }

    #[test]
    fn fat16_undelete() {
        check(fatfs::FatType::Fat16, 16 << 20, FsKind::Fat16);
    }

    #[test]
    fn fat32_undelete() {
        check(fatfs::FatType::Fat32, 40 << 20, FsKind::Fat32);
    }

    #[test]
    fn fat12_undelete() {
        check(fatfs::FatType::Fat12, 1440 * 1024, FsKind::Fat12);
    }

    /// A video written around a file that still exists: the straight run would put the
    /// live file's clusters in the middle; skipping them gives the real video back.
    #[test]
    fn fragmented_around_a_live_file() {
        let mut disk = Cursor::new(vec![0u8; 40 << 20]);
        let opts = fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(512);
        fatfs::format_volume(&mut disk, opts).unwrap();
        let mut video = Vec::new();
        for (t, body) in [(b"ftyp", 16usize), (b"mdat", 4000), (b"moov", 600)] {
            video.extend_from_slice(&((body + 8) as u32).to_be_bytes());
            video.extend_from_slice(t);
            video.extend(pattern(body, body as u8));
        }
        {
            let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
            let root = fs.root_dir();
            root.create_file("a.bin")
                .unwrap()
                .write_all(&pattern(1500, 1))
                .unwrap();
            root.create_file("gap.bin")
                .unwrap()
                .write_all(&pattern(1500, 2))
                .unwrap();
            root.create_file("b.bin")
                .unwrap()
                .write_all(&pattern(1500, 3))
                .unwrap();
            root.remove("gap.bin").unwrap();
        }
        // forget the next-free hint so the new file fills the gap first, as cameras do
        let mut img = disk.into_inner();
        let fsinfo = u16::from_le_bytes([img[48], img[49]]) as usize * 512;
        img[fsinfo + 492..fsinfo + 496].copy_from_slice(&[0xFF; 4]);
        let mut disk = Cursor::new(img);
        {
            let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
            fs.root_dir()
                .create_file("clip.mp4")
                .unwrap()
                .write_all(&video)
                .unwrap();
        }
        let img = disk.into_inner();
        // fatfs must have put the video in the gap and after b.bin
        let src = MemSource(img.clone());
        let live = open(&src).unwrap().scan(true).unwrap();
        let v = live.iter().find(|f| f.path == "clip.mp4").unwrap();
        assert!(
            matches!(&v.extents, Extents::Runs(r) if r.len() > 1),
            "{v:?}"
        );
        let mut disk = Cursor::new(img);
        {
            let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
            fs.root_dir().remove("clip.mp4").unwrap();
        }
        let src = MemSource(disk.into_inner());
        let files = open(&src).unwrap().scan(false).unwrap();
        let f = files.iter().find(|f| f.path == "clip.mp4").unwrap();
        assert_eq!(f.status, Status::Good);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("x");
        crate::fs::recover(&src, f, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), video);
    }

    fn png(seed: u8, chunks: usize) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut add = |ty: &[u8], data: &[u8]| {
            v.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let body = [ty, data].concat();
            v.extend_from_slice(&body);
            v.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
        };
        add(b"IHDR", &[0, 0, 0, 9, 0, 0, 0, 9, 8, 2, 0, 0, 0]);
        for k in 0..chunks {
            add(b"IDAT", &pattern(900, seed + k as u8));
        }
        add(b"IEND", &[]);
        v
    }

    /// A picture that was written around another file, both deleted since. `between`: the
    /// other file's name and data.
    fn around_a_deleted_file(between: &str, data: &[u8]) {
        let mut disk = Cursor::new(vec![0u8; 40 << 20]);
        let opts = fatfs::FormatVolumeOptions::new()
            .fat_type(fatfs::FatType::Fat32)
            .bytes_per_cluster(512);
        fatfs::format_volume(&mut disk, opts).unwrap();
        let write = |img: Vec<u8>, files: &[(&str, &[u8])], remove: &[&str]| {
            let mut disk = Cursor::new(img);
            {
                let fs = fatfs::FileSystem::new(&mut disk, fatfs::FsOptions::new()).unwrap();
                let root = fs.root_dir();
                for (name, data) in files {
                    root.create_file(name).unwrap().write_all(data).unwrap();
                }
                for name in remove {
                    root.remove(name).unwrap();
                }
            }
            let mut img = disk.into_inner();
            // forget the next-free hint so new files fill the gaps first
            let fsinfo = u16::from_le_bytes([img[48], img[49]]) as usize * 512;
            img[fsinfo + 492..fsinfo + 496].copy_from_slice(&[0xFF; 4]);
            img
        };
        let gap = pattern(2500, 2);
        let img = write(
            disk.into_inner(),
            &[("gap.bin", &gap), (between, data)],
            &["gap.bin"],
        );
        let pic = png(40, 9);
        let img = write(img, &[("pic.png", &pic)], &[]);
        let live = open(&MemSource(img.clone())).unwrap().scan(true).unwrap();
        let split = live.iter().find(|f| f.path == "pic.png").unwrap();
        assert!(matches!(&split.extents, Extents::Runs(r) if r.len() == 2));
        let src = MemSource(write(img, &[], &["pic.png", between]));
        let files = open(&src).unwrap().scan(false).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for (name, want) in [("pic.png", &pic[..]), (between, data)] {
            let f = files.iter().find(|f| f.path == name).unwrap();
            assert_eq!(f.status, Status::Good, "{name}");
            let out = dir.path().join("x");
            crate::fs::recover(&src, f, &out).unwrap();
            assert!(
                std::fs::read(&out).unwrap() == want,
                "{name}: {:?}",
                f.extents
            );
        }
    }

    #[test]
    fn fragmented_around_a_deleted_picture() {
        around_a_deleted_file("other.png", &png(1, 5));
    }

    /// Nothing says how far the other file reaches: found by the picture's checksums.
    #[test]
    fn fragmented_around_an_unknown_deleted_file() {
        around_a_deleted_file("other.bin", &pattern(4000, 9));
    }

    #[test]
    fn checksum() {
        let mut s = *b"ABCDEFGHTXT";
        let a = lfn_checksum(&s);
        s[0] = b'Z';
        assert_ne!(a, lfn_checksum(&s));
    }
}
