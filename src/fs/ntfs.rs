//! NTFS: walk every MFT record, including ones marked free. A deleted file's record
//! usually still holds its name, parent folder, size, timestamps and data runs, so the
//! file comes back with its real name and path. $Bitmap tells whether its clusters have
//! since been reused by another file.

use super::packed::Packed;
use super::{push_run, Extents, FoundFile, Status};
use crate::device::{read_exact_at, read_tolerant, Source};
use crate::util::filetime_to_unix;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;

/// A run in clusters; `lcn: None` = sparse.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CRun {
    lcn: Option<u64>,
    len: u64,
}

pub struct Ntfs<'a> {
    src: &'a dyn Source,
    cs: u64,
    rs: u64,
    clusters: u64,
    mft: Vec<MftPiece>,
}

/// Consecutive MFT records in one place: `n` of them from record `first` on, at byte `off`
/// of the volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MftPiece {
    pub first: u64,
    pub off: u64,
    pub n: u64,
}

struct FName {
    name: String,
    parent: u64,
    pseq: u16,
    ns: u8,
    size: u64,
    mtime: u64,
}

enum RecData {
    Resident(Vec<u8>),
    /// `unit`: clusters per compression unit, 0 = not compressed.
    NonRes {
        runs: Vec<CRun>,
        size: u64,
        unit: u64,
    },
    Unsupported(&'static str),
}

struct Rec {
    seq: u16,
    flags: u16,
    base: u64,
    base_seq: u16,
    name: Option<FName>,
    data: Option<RecData>,
    /// Later parts of a run list too long for one record: (first cluster, runs).
    more: Vec<(u64, Vec<CRun>)>,
    mtime: Option<u64>,
    attr_list: bool,
}

struct Node {
    name: String,
    parent: u64,
    pseq: u16,
    seq: u16,
    deleted: bool,
}

/// The boot sector's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Geo {
    pub sector: u64,
    /// Cluster size.
    pub cs: u64,
    /// MFT record size.
    pub rs: u64,
    pub clusters: u64,
    pub sectors: u64,
    pub mft: u64,
}

impl Geo {
    pub(super) fn parse(b: &[u8]) -> Result<Geo> {
        if b.len() < 512 || &b[3..11] != b"NTFS    " {
            bail!("not an NTFS volume");
        }
        let sector = u16::from_le_bytes([b[11], b[12]]) as u64;
        if !matches!(sector, 512 | 1024 | 2048 | 4096) {
            bail!("bad NTFS sector size {sector}");
        }
        let raw = b[13];
        let spc = if raw <= 0x80 {
            raw as u64
        } else {
            1u64.checked_shl(256 - raw as u32).unwrap_or(0)
        };
        if spc == 0 || spc > 1 << 16 {
            bail!("bad NTFS cluster size");
        }
        let cs = sector * spc;
        let sectors = u64::from_le_bytes(b[40..48].try_into()?);
        let cpr = b[64] as i8;
        let rs = if cpr > 0 {
            cpr as u64 * cs
        } else {
            1u64.checked_shl(-(cpr as i32) as u32).unwrap_or(0)
        };
        if !(256..=65536).contains(&rs) || !rs.is_power_of_two() {
            bail!("bad MFT record size {rs}");
        }
        Ok(Geo {
            sector,
            cs,
            rs,
            clusters: sectors / spc,
            sectors,
            mft: u64::from_le_bytes(b[48..56].try_into()?),
        })
    }
}

fn u16at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// Undo NTFS multi-sector protection: the last 2 bytes of every 512-byte stride were
/// replaced by the update sequence number; the originals live in the update array.
fn fixup(rec: &mut [u8]) -> bool {
    let (Some(uo), Some(uc)) = (u16at(rec, 4), u16at(rec, 6)) else {
        return false;
    };
    let (uo, uc) = (uo as usize, uc as usize);
    if uc < 2 || uo + uc * 2 > rec.len() {
        return false;
    }
    let usn = [rec[uo], rec[uo + 1]];
    for i in 1..uc {
        let p = i * 512 - 2;
        if p + 2 > rec.len() || rec[p..p + 2] != usn {
            return false;
        }
        rec[p] = rec[uo + 2 * i];
        rec[p + 1] = rec[uo + 2 * i + 1];
    }
    true
}

fn decode_runlist(d: &[u8]) -> Option<Vec<CRun>> {
    let mut i = 0;
    let mut lcn: i64 = 0;
    let mut out = Vec::new();
    while i < d.len() {
        let h = d[i];
        if h == 0 {
            break;
        }
        let ln = (h & 0xF) as usize;
        let lo = (h >> 4) as usize;
        i += 1;
        if ln == 0 || ln > 8 || lo > 8 || i + ln + lo > d.len() {
            return None;
        }
        let mut len = 0u64;
        for k in (0..ln).rev() {
            len = (len << 8) | d[i + k] as u64;
        }
        i += ln;
        if lo == 0 {
            out.push(CRun { lcn: None, len });
        } else {
            let mut x: i64 = 0;
            for k in (0..lo).rev() {
                x = (x << 8) | d[i + k] as i64;
            }
            let shift = 64 - 8 * lo as u32;
            if shift < 64 {
                x = (x << shift) >> shift;
            }
            i += lo;
            lcn = lcn.checked_add(x)?;
            if lcn < 0 {
                return None;
            }
            out.push(CRun {
                lcn: Some(lcn as u64),
                len,
            });
        }
    }
    Some(out)
}

fn parse_record(rec: &mut [u8]) -> Option<Rec> {
    if rec.get(0..4)? != b"FILE" || !fixup(rec) {
        return None;
    }
    let rec: &[u8] = rec;
    let mut r = Rec {
        seq: u16at(rec, 16)?,
        flags: u16at(rec, 22)?,
        base: u64at(rec, 32)? & 0xFFFF_FFFF_FFFF,
        base_seq: u16at(rec, 38)?,
        name: None,
        data: None,
        more: Vec::new(),
        mtime: None,
        attr_list: false,
    };
    let used = (u32at(rec, 24)? as usize).min(rec.len());
    let mut off = u16at(rec, 20)? as usize;
    while off + 16 <= used {
        let ty = u32at(rec, off)?;
        if ty == 0xFFFF_FFFF {
            break;
        }
        let len = u32at(rec, off + 4)? as usize;
        if len < 16 || off + len > used {
            break;
        }
        let a = &rec[off..off + len];
        let nonres = a[8] != 0;
        let name_len = a[9];
        match ty {
            0x10 if !nonres => {
                let vo = u16at(a, 20)? as usize;
                r.mtime = u64at(a, vo + 8);
            }
            0x20 => r.attr_list = true,
            0x30 if !nonres => {
                let vo = u16at(a, 20)? as usize;
                let v = a.get(vo..)?;
                let pref = u64at(v, 0)?;
                let nl = *v.get(64)? as usize;
                let ns = *v.get(65)?;
                let units: Vec<u16> = v
                    .get(66..66 + nl * 2)?
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let fname = FName {
                    name: char::decode_utf16(units)
                        .map(|c| c.unwrap_or('\u{FFFD}'))
                        .collect(),
                    parent: pref & 0xFFFF_FFFF_FFFF,
                    pseq: (pref >> 48) as u16,
                    ns,
                    size: u64at(v, 48)?,
                    mtime: u64at(v, 16)?,
                };
                // Prefer the long (Win32/POSIX) name over the 8.3 DOS alias.
                if r.name.as_ref().is_none_or(|n| n.ns == 2 && ns != 2) {
                    r.name = Some(fname);
                }
            }
            0x80 if name_len == 0 => {
                let aflags = u16at(a, 12)?;
                if !nonres {
                    let vl = u32at(a, 16)? as usize;
                    let vo = u16at(a, 20)? as usize;
                    r.data = Some(RecData::Resident(a.get(vo..vo + vl)?.to_vec()));
                } else if u64at(a, 16)? == 0 {
                    let shift = u16at(a, 34)?;
                    r.data = Some(if aflags & 0x4000 != 0 {
                        RecData::Unsupported("encrypted")
                    } else {
                        let ro = u16at(a, 32)? as usize;
                        RecData::NonRes {
                            runs: decode_runlist(a.get(ro..)?)?,
                            size: u64at(a, 48)?,
                            unit: if aflags & 0x00FF != 0 && (1..=8).contains(&shift) {
                                1 << shift
                            } else {
                                0
                            },
                        }
                    });
                } else {
                    let ro = u16at(a, 32)? as usize;
                    r.more.push((u64at(a, 16)?, decode_runlist(a.get(ro..)?)?));
                }
            }
            _ => {}
        }
        off += len;
    }
    Some(r)
}

pub fn open(src: &dyn Source) -> Result<Ntfs<'_>> {
    let mut b = [0u8; 512];
    read_exact_at(src, 0, &mut b).context("cannot read NTFS boot sector")?;
    open_with(src, &Geo::parse(&b)?)
}

/// Open a volume whose boot sector is known from elsewhere.
pub(super) fn open_with<'a>(src: &'a dyn Source, g: &Geo) -> Result<Ntfs<'a>> {
    let mut rec = vec![0u8; g.rs as usize];
    let at = g.mft.checked_mul(g.cs).context("bad $MFT place")?;
    read_exact_at(src, at, &mut rec).context("cannot read $MFT")?;
    let r0 = parse_record(&mut rec).context("MFT record 0 is damaged (try `carve`)")?;
    let runs = match r0.data {
        Some(RecData::NonRes { runs, .. }) if !runs.is_empty() => runs,
        _ => bail!("cannot locate the $MFT data runs"),
    };
    let (mut mft, mut first) = (Vec::new(), 0);
    for r in runs {
        let n = r.len.saturating_mul(g.cs) / g.rs;
        if let Some(l) = r.lcn {
            let off = l * g.cs;
            mft.push(MftPiece { first, off, n });
        }
        first += n;
    }
    Ok(Ntfs::from_pieces(src, g, mft))
}

/// Number and size of the MFT record at the start of `b`, if there is an intact one.
/// (Windows before XP didn't store the number.)
pub(super) fn record_head(b: &[u8]) -> Option<(u64, u64)> {
    if b.get(..4)? != b"FILE" || u16at(b, 4)? < 48 {
        return None;
    }
    let rs = u32at(b, 28)? as usize;
    if !matches!(rs, 1024 | 2048 | 4096) || u32at(b, 24)? as usize > rs {
        return None;
    }
    let mut rec = b.get(..rs)?.to_vec();
    (u16at(b, 6)? as usize == rs / 512 + 1 && fixup(&mut rec))
        .then_some((u32at(b, 44)? as u64, rs as u64))
}

/// First cluster of the data of the record at the start of `b`.
pub(super) fn first_cluster(b: &[u8]) -> Option<u64> {
    match parse_record(&mut b.to_vec())?.data? {
        RecData::NonRes { runs, .. } => runs.first()?.lcn,
        _ => None,
    }
}

impl<'a> Ntfs<'a> {
    /// A volume whose MFT, or what is left of it, is in these places. Record numbers must
    /// not overlap.
    pub(super) fn from_pieces(src: &'a dyn Source, g: &Geo, mut mft: Vec<MftPiece>) -> Self {
        mft.sort_by_key(|p| p.first);
        Ntfs {
            src,
            cs: g.cs,
            rs: g.rs,
            clusters: g.clusters,
            mft,
        }
    }

    pub(super) fn mft_pieces(&self) -> &[MftPiece] {
        &self.mft
    }

    pub fn cluster_size(&self) -> u64 {
        self.cs
    }

    pub fn record_count(&self) -> u64 {
        self.mft.iter().map(|p| p.n).sum()
    }

    /// `$Bitmap`: its size, and its content unless it is larger than the volume needs.
    fn bitmap(&self, read: bool) -> Option<(u64, Vec<u8>)> {
        let p = self
            .mft
            .iter()
            .find(|p| (p.first..p.first + p.n).contains(&6))?;
        let mut rec = vec![0u8; self.rs as usize];
        read_exact_at(self.src, p.off + (6 - p.first) * self.rs, &mut rec).ok()?;
        match parse_record(&mut rec)?.data? {
            RecData::Resident(d) => Some((d.len() as u64, d)),
            RecData::NonRes { runs, size, .. } => {
                let n = if read {
                    size.min(self.clusters.div_ceil(8))
                } else {
                    0
                };
                Some((size, self.read_runs(&runs, n)))
            }
            RecData::Unsupported(_) => None,
        }
    }

    /// How many clusters the volume has, going by the size of `$Bitmap`.
    pub(super) fn count_clusters(&self) -> Option<u64> {
        self.bitmap(false).map(|b| b.0 * 8)
    }

    /// Up to `max` files with data outside their record: (path, first cluster).
    pub(super) fn samples(&self, max: usize, want: &dyn Fn(&str) -> bool) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        const AT_ONCE: u64 = 256;
        // enough to tell, also on a disk full of files of other types
        let mut left = 1 << 18;
        let rs = self.rs as usize;
        let mut buf = vec![0u8; AT_ONCE as usize * rs];
        for p in &self.mft {
            for k in (0..p.n).step_by(AT_ONCE as usize) {
                let n = AT_ONCE.min(p.n - k) as usize;
                if out.len() >= max || left < n {
                    return out;
                }
                left -= n;
                read_tolerant(self.src, p.off + k * self.rs, &mut buf[..n * rs]);
                for rec in buf[..n * rs].chunks_exact_mut(rs) {
                    let Some(r) = parse_record(rec) else { continue };
                    let (Some(n), Some(RecData::NonRes { runs, unit: 0, .. })) = (r.name, r.data)
                    else {
                        continue;
                    };
                    match runs.first().and_then(|r| r.lcn) {
                        Some(l) if out.len() < max && want(&n.name) => out.push((n.name, l)),
                        _ => {}
                    }
                }
            }
        }
        out
    }

    /// Byte ranges (relative to the volume, merged) of clusters `$Bitmap` marks in use.
    /// None if it can't be read.
    pub(super) fn used_ranges(&self) -> Option<Vec<(u64, u64)>> {
        let bits = self.bitmap(true)?.1;
        let mut v: Vec<(u64, u64)> = Vec::new();
        for c in 0..self.clusters {
            if bits.get((c / 8) as usize)? >> (c % 8) & 1 == 0 {
                continue;
            }
            match v.last_mut() {
                Some(l) if l.1 == c * self.cs => l.1 += self.cs,
                _ => v.push((c * self.cs, (c + 1) * self.cs)),
            }
        }
        Some(v)
    }

    fn read_runs(&self, runs: &[CRun], size: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(size.min(1 << 30) as usize);
        for r in runs {
            if out.len() as u64 >= size {
                break;
            }
            let n = (r.len * self.cs).min(size - out.len() as u64) as usize;
            let start = out.len();
            out.resize(start + n, 0);
            if let Some(l) = r.lcn {
                read_tolerant(self.src, l * self.cs, &mut out[start..]);
            }
        }
        out
    }

    fn assess(&self, runs: &[CRun], size: u64, bm: Option<&[u8]>) -> Status {
        let need = size.div_ceil(self.cs);
        let (mut covered, mut total, mut used) = (0u64, 0u64, 0u64);
        for r in runs {
            let take = r.len.min(need.saturating_sub(covered));
            covered += take;
            if let Some(l) = r.lcn {
                for c in l..l + take {
                    total += 1;
                    let in_use = c >= self.clusters
                        || bm.is_some_and(|b| {
                            b.get((c / 8) as usize)
                                .is_none_or(|x| x >> (c % 8) & 1 == 1)
                        });
                    used += in_use as u64;
                }
            }
        }
        if covered < need {
            Status::Partial
        } else if used == 0 {
            Status::Good
        } else if used == total {
            Status::Overwritten
        } else {
            Status::Partial
        }
    }

    /// List deleted files (and live ones too if `include_live`).
    /// `progress(records_done, total)` returns false to cancel.
    pub fn scan(
        &self,
        include_live: bool,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<Vec<FoundFile>> {
        let total = self.record_count();
        let rs = self.rs as usize;
        let mut nodes: Vec<Option<Node>> = Vec::with_capacity(total.min(1 << 26) as usize);
        let mut cands: Vec<(u64, Rec)> = Vec::new();
        // records that hold what didn't fit in a file's own, by that file's record number
        let mut extra: HashMap<u64, Vec<Rec>> = HashMap::new();
        let mut bitmap_data: Option<RecData> = None;
        let mut buf = vec![0u8; (1usize << 20).max(rs)];
        let mut read = 0u64;

        for piece in &self.mft {
            let bytes = piece.n * self.rs;
            let mut idx = piece.first;
            let mut done = 0u64;
            while done < bytes {
                let n = ((bytes - done) as usize).min(buf.len());
                read_tolerant(self.src, piece.off + done, &mut buf[..n]);
                for k in 0..n / rs {
                    let node = parse_record(&mut buf[k * rs..(k + 1) * rs]).and_then(|rec| {
                        if rec.base != 0 {
                            if rec.data.is_some() || !rec.more.is_empty() || rec.name.is_some() {
                                extra.entry(rec.base).or_default().push(rec);
                            }
                            return None;
                        }
                        if idx == 6 {
                            bitmap_data = rec.data.as_ref().map(|d| match d {
                                RecData::Resident(v) => RecData::Resident(v.clone()),
                                RecData::NonRes { runs, size, unit } => RecData::NonRes {
                                    runs: runs.clone(),
                                    size: *size,
                                    unit: *unit,
                                },
                                RecData::Unsupported(w) => RecData::Unsupported(w),
                            });
                        }
                        let fname = rec.name.as_ref()?;
                        let node = Node {
                            name: fname.name.clone(),
                            parent: fname.parent,
                            pseq: fname.pseq,
                            seq: rec.seq,
                            deleted: rec.flags & 1 == 0,
                        };
                        let is_dir = rec.flags & 2 != 0;
                        if !is_dir && idx >= 16 && (node.deleted || include_live) {
                            cands.push((idx, rec));
                        }
                        Some(node)
                    });
                    nodes.push(node);
                    idx += 1;
                    read += 1;
                }
                done += n as u64;
                if !progress(read, total) {
                    bail!("cancelled");
                }
            }
        }

        let bitmap = match bitmap_data {
            Some(RecData::NonRes { runs, size, .. }) => Some(self.read_runs(&runs, size)),
            Some(RecData::Resident(d)) => Some(d),
            _ => None,
        };

        // `nodes` holds the records of all pieces one after the other
        let mut starts = Vec::with_capacity(self.mft.len());
        let mut at = 0;
        for p in &self.mft {
            starts.push(at);
            at += p.n;
        }
        let node = |rec: u64| {
            let k = self
                .mft
                .partition_point(|p| p.first <= rec)
                .checked_sub(1)?;
            let (p, i) = (&self.mft[k], rec - self.mft[k].first);
            nodes
                .get((starts[k] + i) as usize)?
                .as_ref()
                .filter(|_| i < p.n)
        };

        let mut out = Vec::with_capacity(cands.len());
        for (idx, mut rec) in cands {
            if rec.attr_list {
                // deleting a file adds one to the sequence number of its record
                let seqs = [rec.seq, rec.seq.wrapping_sub(1)];
                for x in extra.remove(&idx).unwrap_or_default() {
                    if seqs.contains(&x.base_seq) {
                        rec.join(x);
                    }
                }
            }
            let whole = rec.join_runs();
            let Some(fname) = rec.name else { continue };
            let deleted = rec.flags & 1 == 0;
            let mtime = filetime_to_unix(rec.mtime.unwrap_or(fname.mtime));
            let (size, extents, status) = match rec.data {
                None if rec.attr_list => (
                    fname.size,
                    Extents::None,
                    Status::Unsupported("attribute list"),
                ),
                None => (0, Extents::None, Status::NoData),
                Some(RecData::Unsupported(w)) => {
                    (fname.size, Extents::None, Status::Unsupported(w))
                }
                Some(RecData::Resident(d)) => (d.len() as u64, Extents::Resident(d), Status::Good),
                Some(RecData::NonRes {
                    mut runs,
                    size,
                    unit,
                }) => {
                    let st = match self.assess(&runs, size, bitmap.as_deref()) {
                        Status::Good if !whole => Status::Partial,
                        st => st,
                    };
                    let mut v = Vec::new();
                    let in_use = |c: u64| {
                        c >= self.clusters
                            || bitmap.as_deref().is_some_and(|b| {
                                b.get((c / 8) as usize)
                                    .is_none_or(|x| x >> (c % 8) & 1 == 1)
                            })
                    };
                    if unit > 0 && deleted && st == Status::Partial {
                        drop_lost_units(&mut runs, unit, &in_use);
                    }
                    for r in &runs {
                        match r.lcn {
                            // Deleted and partly reused: zero the clusters other files own.
                            Some(l) if deleted && unit == 0 && st == Status::Partial => {
                                for c in l..l + r.len {
                                    let off = (!in_use(c)).then_some(c * self.cs);
                                    push_run(&mut v, off, self.cs);
                                }
                            }
                            _ => push_run(&mut v, r.lcn.map(|l| l * self.cs), r.len * self.cs),
                        }
                    }
                    let ext = if unit > 0 {
                        Extents::Packed(Packed::new(v, unit * self.cs))
                    } else {
                        Extents::Runs(v)
                    };
                    (size, ext, st)
                }
            };
            let status = match status {
                _ if size == 0 => Status::NoData,
                Status::Good | Status::Partial | Status::Overwritten if !deleted => Status::Live,
                s => s,
            };
            out.push(FoundFile {
                id: idx,
                path: path_of(&node, idx),
                size,
                deleted,
                status,
                mtime,
                extents,
            });
        }
        Ok(out)
    }
}

impl Rec {
    /// Take over what another record holds for this file.
    fn join(&mut self, x: Rec) {
        if x.name.is_some() && self.name.as_ref().is_none_or(|n| n.ns == 2) {
            self.name = x.name;
        }
        if self.data.is_none() {
            self.data = x.data;
        }
        self.more.extend(x.more);
    }

    /// Append the later parts of the run list. False if some are missing.
    fn join_runs(&mut self) -> bool {
        let Some(RecData::NonRes { runs, .. }) = &mut self.data else {
            return true;
        };
        self.more.sort_by_key(|m| m.0);
        let mut at: u64 = runs.iter().map(|r| r.len).sum();
        let mut whole = true;
        for (vcn, part) in self.more.drain(..) {
            if vcn < at {
                continue;
            }
            if vcn > at {
                whole = false;
                runs.push(CRun {
                    lcn: None,
                    len: vcn - at,
                });
            }
            at = vcn + part.iter().map(|r| r.len).sum::<u64>();
            runs.extend(part);
        }
        whole
    }
}

/// A compression unit can't be unpacked without all of its clusters: turn units that lost
/// some to other files into holes (which read as zeros).
fn drop_lost_units(runs: &mut Vec<CRun>, unit: u64, in_use: &dyn Fn(u64) -> bool) {
    let lost = |r: &CRun| r.lcn.is_some_and(|l| (l..l + r.len).any(in_use));
    let mut out: Vec<CRun> = Vec::new();
    let mut cur: Vec<CRun> = Vec::new();
    let mut room = unit;
    for r in runs.iter() {
        let (mut lcn, mut left) = (r.lcn, r.len);
        if lcn.is_none() && room == unit {
            // whole units of hole at once
            let len = left / unit * unit;
            out.push(CRun { lcn, len });
            left -= len;
        }
        while left > 0 {
            let len = left.min(room);
            cur.push(CRun { lcn, len });
            (left, room) = (left - len, room - len);
            lcn = lcn.map(|l| l + len);
            if room == 0 {
                if cur.iter().any(lost) {
                    cur = vec![CRun {
                        lcn: None,
                        len: unit,
                    }];
                }
                out.append(&mut cur);
                room = unit;
            }
        }
    }
    out.append(&mut cur);
    *runs = out;
}

fn path_of<'n>(node: &dyn Fn(u64) -> Option<&'n Node>, rec: u64) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut cur = rec;
    for depth in 0.. {
        let Some(n) = node(cur) else {
            parts.push("$Orphan");
            break;
        };
        parts.push(&n.name);
        if n.parent == 5 {
            break;
        }
        if depth > 64 {
            parts.push("$Deep");
            break;
        }
        // Parent must still be the same folder: sequence matches (a deleted folder's
        // sequence is bumped by one when it is freed).
        match node(n.parent) {
            Some(p) if p.seq == n.pseq || (p.deleted && p.seq == n.pseq.wrapping_add(1)) => {
                cur = n.parent
            }
            _ => {
                parts.push("$Orphan");
                break;
            }
        }
    }
    parts.reverse();
    parts.join("/")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::device::MemSource;

    const CS: usize = 4096;
    const RS: usize = 1024;

    pub fn put(b: &mut [u8], o: usize, v: &[u8]) {
        b[o..o + v.len()].copy_from_slice(v);
    }

    pub fn attr_res(ty: u32, value: &[u8]) -> Vec<u8> {
        let len = (24 + value.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; len];
        put(&mut a, 0, &ty.to_le_bytes());
        put(&mut a, 4, &(len as u32).to_le_bytes());
        put(&mut a, 10, &24u16.to_le_bytes());
        put(&mut a, 16, &(value.len() as u32).to_le_bytes());
        put(&mut a, 20, &24u16.to_le_bytes());
        put(&mut a, 24, value);
        a
    }

    pub fn attr_nonres(ty: u32, runlist: &[u8], size: u64, clusters: u64) -> Vec<u8> {
        let len = (64 + runlist.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; len];
        put(&mut a, 0, &ty.to_le_bytes());
        put(&mut a, 4, &(len as u32).to_le_bytes());
        a[8] = 1;
        put(&mut a, 10, &64u16.to_le_bytes());
        put(&mut a, 24, &(clusters - 1).to_le_bytes());
        put(&mut a, 32, &64u16.to_le_bytes());
        put(&mut a, 40, &(clusters * CS as u64).to_le_bytes());
        put(&mut a, 48, &size.to_le_bytes());
        put(&mut a, 56, &size.to_le_bytes());
        put(&mut a, 64, runlist);
        a
    }

    pub fn fname(parent: u64, pseq: u16, name: &str) -> Vec<u8> {
        let u: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 66 + u.len() * 2];
        put(&mut v, 0, &(parent | (pseq as u64) << 48).to_le_bytes());
        put(&mut v, 16, &133_000_000_000_000_000u64.to_le_bytes()); // 2022-06-18 04:26:40
        v[64] = u.len() as u8;
        v[65] = 1;
        for (i, c) in u.iter().enumerate() {
            put(&mut v, 66 + 2 * i, &c.to_le_bytes());
        }
        attr_res(0x30, &v)
    }

    pub fn record(flags: u16, seq: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; RS];
        put(&mut r, 0, b"FILE");
        put(&mut r, 4, &48u16.to_le_bytes());
        put(&mut r, 6, &3u16.to_le_bytes());
        put(&mut r, 16, &seq.to_le_bytes());
        put(&mut r, 20, &56u16.to_le_bytes());
        put(&mut r, 22, &flags.to_le_bytes());
        put(&mut r, 28, &(RS as u32).to_le_bytes());
        let mut off = 56;
        for a in attrs {
            put(&mut r, off, a);
            off += a.len();
        }
        put(&mut r, off, &0xFFFF_FFFFu32.to_le_bytes());
        put(&mut r, 24, &((off + 8) as u32).to_le_bytes());
        put(&mut r, 48, &[1, 0]);
        for i in 1..3 {
            let p = i * 512 - 2;
            let (a, b) = (r[p], r[p + 1]);
            r[48 + 2 * i] = a;
            r[49 + 2 * i] = b;
            r[p] = 1;
            r[p + 1] = 0;
        }
        r
    }

    pub fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    /// 64-cluster NTFS volume with a handful of deleted and live files.
    pub fn build_image() -> Vec<u8> {
        let mut d = vec![0u8; 64 * CS];
        put(&mut d, 3, b"NTFS    ");
        put(&mut d, 11, &512u16.to_le_bytes());
        d[13] = 8;
        put(&mut d, 40, &512u64.to_le_bytes());
        put(&mut d, 48, &4u64.to_le_bytes());
        d[64] = 0xF6; // 2^10 = 1024-byte records
        d[510] = 0x55;
        d[511] = 0xAA;

        let mft = 4 * CS;
        let mut set = |n: usize, r: Vec<u8>| put(&mut d, mft + n * RS, &r);
        set(
            0,
            record(
                1,
                1,
                &[
                    fname(5, 5, "$MFT"),
                    attr_nonres(0x80, &[0x11, 6, 4, 0], 6 * CS as u64, 6),
                ],
            ),
        );
        set(5, record(3, 5, &[fname(5, 5, ".")]));
        set(
            6,
            record(
                1,
                6,
                &[
                    fname(5, 5, "$Bitmap"),
                    attr_nonres(0x80, &[0x11, 1, 11, 0], 8, 1),
                ],
            ),
        );
        set(16, record(2, 3, &[fname(5, 5, "Photos")])); // deleted folder, seq bumped 2 -> 3
        set(
            17,
            record(
                0,
                2,
                &[
                    fname(16, 2, "a.jpg"),
                    attr_nonres(0x80, &[0x11, 2, 12, 0], 5000, 2),
                ],
            ),
        );
        set(
            18,
            record(
                0,
                2,
                &[fname(5, 5, "note.txt"), attr_res(0x80, b"hello ntfs")],
            ),
        );
        set(
            19,
            record(
                1,
                1,
                &[fname(5, 5, "live.txt"), attr_res(0x80, b"still here")],
            ),
        );
        set(
            20,
            record(
                0,
                2,
                &[
                    fname(5, 5, "gone.bin"),
                    attr_nonres(0x80, &[0x11, 1, 20, 0], 100, 1),
                ],
            ),
        );
        set(
            21,
            record(0, 2, &[fname(16, 9, "lost.txt"), attr_res(0x80, b"orphan")]),
        );

        // $Bitmap: clusters 0..=11 and 20 in use.
        put(&mut d, 11 * CS, &[0xFF, 0x0F, 0x10, 0, 0, 0, 0, 0]);
        put(&mut d, 12 * CS, &pattern(5000));
        d
    }

    #[test]
    fn runlist_decoding() {
        // 0x21: 1-byte length, 2-byte offset; second run goes backwards (negative delta).
        let r =
            decode_runlist(&[0x21, 0x10, 0x00, 0x01, 0x11, 0x08, 0x80, 0x01, 0x05, 0x00]).unwrap();
        assert_eq!(
            r[0],
            CRun {
                lcn: Some(256),
                len: 16
            }
        );
        assert_eq!(
            r[1],
            CRun {
                lcn: Some(128),
                len: 8
            }
        );
        assert_eq!(r[2], CRun { lcn: None, len: 5 });
    }

    #[test]
    fn finds_and_recovers_deleted_files() {
        let src = MemSource(build_image());
        let fs = open(&src).unwrap();
        let files = fs.scan(false, |_, _| true).unwrap();
        let get = |p: &str| {
            files
                .iter()
                .find(|f| f.path == p)
                .unwrap_or_else(|| panic!("{p} missing: {files:#?}"))
        };

        assert!(!files.iter().any(|f| f.path == "live.txt"));
        let a = get("Photos/a.jpg");
        assert_eq!((a.size, a.status, a.deleted), (5000, Status::Good, true));
        assert_eq!(
            a.mtime.map(crate::util::fmt_unix).unwrap(),
            "2022-06-18 04:26:40"
        );
        assert_eq!(get("note.txt").status, Status::Good);
        assert_eq!(get("gone.bin").status, Status::Overwritten);
        assert_eq!(get("$Orphan/lost.txt").size, 6);

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("a.jpg");
        super::super::recover(&src, a, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), pattern(5000));
        let out = dir.path().join("note.txt");
        super::super::recover(&src, get("note.txt"), &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"hello ntfs");

        let all = fs.scan(true, |_, _| true).unwrap();
        assert_eq!(
            all.iter().find(|f| f.path == "live.txt").unwrap().status,
            Status::Live
        );
    }

    fn recovered(src: &MemSource, path: &str) -> (Status, Vec<u8>) {
        let files = open(src).unwrap().scan(false, |_, _| true).unwrap();
        let f = files.iter().find(|f| f.path == path);
        let f = f.unwrap_or_else(|| panic!("{path} missing: {files:#?}"));
        let dir = tempfile::tempdir().unwrap();
        super::super::recover(src, f, &dir.path().join("x")).unwrap();
        (f.status, std::fs::read(dir.path().join("x")).unwrap())
    }

    /// A compressed file: one unit packed into a single cluster, one stored as it is.
    #[test]
    fn compressed_file() {
        let mut d = build_image();
        let size = 2 * CS + 5000;
        let mut data = attr_nonres(0x80, &[0x11, 1, 30, 0x01, 1, 0x11, 2, 2, 0], size as u64, 4);
        put(&mut data, 12, &1u16.to_le_bytes());
        put(&mut data, 34, &1u16.to_le_bytes()); // units of 2 clusters
        let rec = record(0, 2, &[fname(5, 5, "packed.txt"), data]);
        put(&mut d, 4 * CS + 22 * RS, &rec);
        // 'A' 4096 times, twice
        for k in 0..2 {
            put(
                &mut d,
                30 * CS + 6 * k,
                &[0x03, 0xB0, 0x02, b'A', 0xFC, 0x0F],
            );
        }
        put(&mut d, 32 * CS, &pattern(5000));
        let want = [vec![b'A'; 2 * CS], pattern(5000)].concat();
        let (st, got) = recovered(&MemSource(d.clone()), "packed.txt");
        assert_eq!(st, Status::Good);
        assert!(got == want);

        // the packed cluster belongs to another file now: its whole unit is lost
        d[11 * CS + 30 / 8] |= 1 << (30 % 8);
        let (st, got) = recovered(&MemSource(d), "packed.txt");
        assert_eq!(st, Status::Partial);
        assert!(got == [vec![0; 2 * CS], pattern(5000)].concat());
    }

    /// A file in so many pieces that its run list is spread over other records.
    #[test]
    fn run_list_in_other_records() {
        let mut d = build_image();
        let mut set = |n: usize, r: Vec<u8>| put(&mut d, 4 * CS + n * RS, &r);
        let list = attr_res(0x20, &[0; 32]);
        set(22, record(0, 8, &[list, fname(5, 5, "pieces.bin")]));
        let mut part = |n: usize, first: u64, clusters: u64, runs: &[u8]| {
            let mut a = attr_nonres(0x80, runs, 5 * CS as u64 - 100, clusters);
            put(&mut a, 16, &first.to_le_bytes());
            put(&mut a, 24, &(first + clusters - 1).to_le_bytes());
            let mut r = record(0, 3, &[a]);
            put(&mut r, 32, &(22u64 | 7 << 48).to_le_bytes());
            set(n, r);
        };
        part(23, 2, 3, &[0x11, 1, 40, 0x11, 2, 5, 0]);
        part(21, 0, 2, &[0x11, 2, 30, 0]);
        let data = pattern(5 * CS - 100);
        put(&mut d, 30 * CS, &data[..2 * CS]);
        put(&mut d, 40 * CS, &data[2 * CS..3 * CS]);
        put(&mut d, 45 * CS, &data[3 * CS..]);
        let (st, got) = recovered(&MemSource(d.clone()), "pieces.bin");
        assert_eq!(st, Status::Good);
        assert!(got == data);

        // one of the records was reused: that part is missing
        let other = record(0, 9, &[fname(5, 5, "x")]);
        put(&mut d, 4 * CS + 21 * RS, &other);
        let files = open(&MemSource(d)).unwrap().scan(false, |_, _| true);
        let files = files.unwrap();
        let f = files.iter().find(|f| f.path == "pieces.bin").unwrap();
        assert_ne!(f.status, Status::Good);
    }

    #[test]
    fn detects_volume() {
        let src = MemSource(build_image());
        let p = crate::partition::scan(&src);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].fs, crate::partition::FsKind::Ntfs);
    }
}
