//! Filesystem-metadata recovery ("quick scan"): deleted entries keep names, folders
//! and timestamps, unlike carving.

pub mod exfat;
pub mod ext;
pub mod fat;
pub mod lost;
pub mod ntfs;
pub mod packed;
pub mod recycle;
mod relayout;
pub mod shape;

use crate::device::{read_tolerant, Source, SubSource};
use crate::partition::{FsKind, Partition};
use std::io::{self, Write};
use std::path::Path;

/// How likely the recovered content is intact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Deleted; none of its clusters are in use by other files.
    Good,
    /// Deleted; some clusters are now used by other files.
    Partial,
    /// Deleted; all clusters are now used by other files.
    Overwritten,
    /// Deleted, and its place on the disk holds nothing but zeros (an SSD with TRIM).
    Erased,
    /// Nothing to recover (empty file, no data pointer).
    NoData,
    /// Data layout this version cannot read.
    Unsupported(&'static str),
    /// Not deleted (listed with --include-live).
    Live,
}

impl Status {
    pub fn label(self) -> String {
        match self {
            Status::Good => "good".into(),
            Status::Partial => "partial".into(),
            Status::Overwritten => "overwritten".into(),
            Status::Erased => "erased".into(),
            Status::NoData => "no-data".into(),
            Status::Unsupported(why) => format!("unsupported ({why})"),
            Status::Live => "live".into(),
        }
    }

    pub fn recoverable(self, include_overwritten: bool) -> bool {
        match self {
            Status::Good | Status::Partial | Status::Live => true,
            Status::Overwritten => include_overwritten,
            Status::Erased | Status::NoData | Status::Unsupported(_) => false,
        }
    }
}

/// A byte range of the source; `off: None` means a sparse (all-zero) range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub off: Option<u64>,
    pub len: u64,
}

#[derive(Clone, Debug)]
pub enum Extents {
    None,
    Resident(Vec<u8>),
    Runs(Vec<Run>),
    /// Compressed by NTFS.
    Packed(packed::Packed),
}

#[derive(Clone, Debug)]
pub struct FoundFile {
    /// MFT record number (NTFS), inode number (ext) or first cluster (FAT, exFAT).
    pub id: u64,
    /// `/`-separated path inside the filesystem.
    pub path: String,
    pub size: u64,
    pub deleted: bool,
    pub status: Status,
    pub mtime: Option<i64>,
    pub extents: Extents,
}

/// For a scan of a shadow copy of volume `letter`: keep the files that are gone from
/// the volume now, i.e. deleted in the snapshot, or present in it but missing today.
/// Files that still exist are dropped (they need no recovery). Returns how many are left.
pub fn keep_gone_from(files: &mut Vec<FoundFile>, letter: char) -> usize {
    files.retain(|f| {
        if f.deleted {
            return true;
        }
        let now = format!("{letter}:\\{}", f.path.replace('/', "\\"));
        !Path::new(&now).exists()
    });
    for f in files.iter_mut() {
        // the snapshot holds a consistent copy: nothing in it has been reused since
        if !f.deleted && f.status == Status::Live {
            f.status = Status::Good;
            f.deleted = true;
        }
    }
    files.len()
}

/// Mark the files whose place on the disk reads as zeros, as on an SSD that was told they
/// are deleted. Looks at the start of each file, and at more of it if that is zero.
/// `progress(done, total)` returns false to stop. Returns how many there are.
pub fn mark_erased(
    src: &dyn Source,
    files: &mut [FoundFile],
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> usize {
    const PLACES: u64 = 16;
    let mut order: Vec<(u64, usize)> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| matches!(f.status, Status::Good | Status::Partial))
        .filter_map(|(k, f)| Some((data_runs(f).first()?.0, k)))
        .collect();
    order.sort_unstable();
    let total = order.len() as u64;
    let mut buf = [0u8; 4096];
    let mut n = 0;
    for (done, (_, k)) in order.into_iter().enumerate() {
        if !progress(done as u64, total) {
            break;
        }
        let runs = data_runs(&files[k]);
        let size: u64 = runs.iter().map(|r| r.1).sum();
        let step = (size / PLACES).max(4096);
        // unreadable is not erased
        let mut zero = |at: u64| {
            let mut skip = at;
            for &(off, len) in &runs {
                if skip < len {
                    let n = (len - skip).min(4096) as usize;
                    return crate::device::read_exact_at(src, off + skip, &mut buf[..n]).is_ok()
                        && buf[..n].iter().all(|&b| b == 0);
                }
                skip -= len;
            }
            true
        };
        if (0..size).step_by(step as usize).all(&mut zero) {
            files[k].status = Status::Erased;
            n += 1;
        }
    }
    n
}

/// Where the file's bytes are on the disk: (offset, length), without holes and slack.
fn data_runs(f: &FoundFile) -> Vec<(u64, u64)> {
    let (runs, mut left) = match &f.extents {
        Extents::Runs(r) => (r, f.size),
        Extents::Packed(p) => (&p.runs, u64::MAX),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for r in runs {
        let n = r.len.min(left);
        left -= n;
        if let Some(off) = r.off.filter(|_| n > 0) {
            out.push((off, n));
        }
    }
    out
}

/// Merge consecutive runs.
pub fn push_run(runs: &mut Vec<Run>, off: Option<u64>, len: u64) {
    if let Some(last) = runs.last_mut() {
        match (last.off, off) {
            (Some(a), Some(b)) if a + last.len == b => {
                last.len += len;
                return;
            }
            (None, None) => {
                last.len += len;
                return;
            }
            _ => {}
        }
    }
    runs.push(Run { off, len });
}

/// Write the file's content to `dest`. Returns bytes that could not be read (zero-filled).
pub fn recover(src: &dyn Source, f: &FoundFile, dest: &Path) -> io::Result<u64> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut out = io::BufWriter::with_capacity(1 << 20, std::fs::File::create(dest)?);
    let bad = write_content(src, f, &mut out)?;
    out.flush()?;
    drop(out);
    crate::util::set_mtime(dest, f.mtime);
    Ok(bad)
}

/// Stream the file's content into `out`. Returns bytes that could not be read (zero-filled).
pub fn write_content(src: &dyn Source, f: &FoundFile, out: &mut impl Write) -> io::Result<u64> {
    let mut bad = 0u64;
    match &f.extents {
        Extents::None => {}
        Extents::Resident(d) => out.write_all(&d[..d.len().min(f.size as usize)])?,
        Extents::Packed(p) => {
            let mut buf = vec![0u8; 1 << 20];
            let mut at = 0;
            while at < f.size {
                let n = (f.size - at).min(buf.len() as u64) as usize;
                bad += p.read_at(src, at, &mut buf[..n]);
                out.write_all(&buf[..n])?;
                at += n as u64;
            }
        }
        Extents::Runs(runs) => {
            let mut left = f.size;
            let mut buf = vec![0u8; 1 << 20];
            for r in runs {
                if left == 0 {
                    break;
                }
                let mut n = r.len.min(left);
                left -= n;
                let mut pos = r.off;
                while n > 0 {
                    let k = (n as usize).min(buf.len());
                    match pos {
                        None => buf[..k].fill(0),
                        Some(p) => {
                            let (got, b) = read_tolerant(src, p, &mut buf[..k]);
                            buf[got..k].fill(0);
                            bad += b as u64 + (k - got) as u64;
                        }
                    }
                    out.write_all(&buf[..k])?;
                    n -= k as u64;
                    pos = pos.map(|p| p + k as u64);
                }
            }
        }
    }
    Ok(bad)
}

/// Cluster layout of each FAT, exFAT, NTFS and ext volume, for rebuilding files stored in
/// pieces (which start and end on cluster boundaries).
pub fn cluster_grids(src: &dyn Source, parts: &[Partition]) -> Vec<crate::carve::Grid> {
    parts
        .iter()
        .filter_map(|p| {
            let end = (p.start + p.len).min(src.len());
            let sub = SubSource::new(src, p.start, end.saturating_sub(p.start));
            let (base, cluster) = match p.fs {
                FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => fat::open(&sub).ok()?.data_area(),
                FsKind::ExFat => exfat::open(&sub).ok()?.data_area(),
                FsKind::Ntfs => (0, ntfs::open(&sub).ok()?.cluster_size()),
                FsKind::Ext => (0, ext::open(&sub).ok()?.block_size()),
                _ => return None,
            };
            Some(crate::carve::Grid {
                start: p.start,
                end,
                base: p.start + base,
                cluster,
            })
        })
        .collect()
}

/// Areas of `src` that can still hold deleted data: the free clusters of FAT, exFAT and
/// ext partitions, all of any other partition (the free-space map of NTFS is not read
/// yet), and disk space outside every partition. Returns the ranges and how many volumes
/// were trimmed.
pub fn unallocated(src: &dyn Source, parts: &[Partition]) -> (Vec<(u64, u64)>, usize) {
    let mut out = Vec::new();
    let mut trimmed = 0;
    let mut ps: Vec<&Partition> = parts.iter().collect();
    ps.sort_by_key(|p| p.start);
    let mut cursor = 0u64;
    for p in ps {
        if p.start > cursor {
            out.push((cursor, p.start));
        }
        let end = (p.start + p.len).min(src.len());
        let sub = SubSource::new(src, p.start, end.saturating_sub(p.start));
        let free = match p.fs {
            FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => {
                fat::open(&sub).ok().map(|f| f.free_ranges())
            }
            FsKind::ExFat => exfat::open(&sub).ok().map(|f| f.free_ranges()),
            FsKind::Ext => ext::open(&sub).ok().map(|f| f.free_ranges()),
            _ => None,
        };
        match free {
            Some(f) => {
                trimmed += 1;
                out.extend(f.into_iter().map(|(a, b)| (p.start + a, p.start + b)));
            }
            None => out.push((p.start, end)),
        }
        cursor = cursor.max(end);
    }
    if cursor < src.len() {
        out.push((cursor, src.len()));
    }
    (out, trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;

    #[test]
    fn erased_files() {
        let mut d = vec![0u8; 1 << 20];
        d[100_000] = 1; // inside b, away from its start
        d[300_000] = 1; // just behind c
        let file = |path: &str, runs: &[(Option<u64>, u64)], size| FoundFile {
            id: 0,
            path: path.into(),
            size,
            deleted: true,
            status: Status::Good,
            mtime: None,
            extents: Extents::Runs(runs.iter().map(|&(off, len)| Run { off, len }).collect()),
        };
        let mut files = [
            file("a", &[(Some(0), 8192), (Some(16384), 4096)], 10_000),
            file("b", &[(Some(98_304), 4096)], 4000),
            file("c", &[(Some(299_008), 4096)], 992),
            file("hole", &[(None, 4096)], 4096),
            file("beyond", &[(Some(2 << 20), 4096)], 4096),
        ];
        assert_eq!(mark_erased(&MemSource(d), &mut files, &mut |_, _| true), 2);
        let erased = files.iter().filter(|f| f.status == Status::Erased);
        assert_eq!(erased.map(|f| &f.path).collect::<Vec<_>>(), ["a", "c"]);
    }
}
