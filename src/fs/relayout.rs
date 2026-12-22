//! Deleted files whose guessed clusters don't hold together. FAT forgets where the pieces
//! of a deleted file were, so its clusters are first taken to be one straight run. When
//! the file's structure says that is wrong, other layouts are tried: around the clusters
//! of files that still exist, around those of other deleted files too, and (for JPEG, PNG
//! and ZIP-based files) a search of the clusters nearby like the one a deep scan does.

use super::{push_run, shape, Extents, FoundFile, Run, Status};
use crate::carve;
use crate::device::Source;
use crate::util::extension_of;
use std::time::{Duration, Instant};

/// The searches read tens of MiB per file; a listing stops doing them after this long.
const SEARCH_TIME: Duration = Duration::from_secs(20);

/// The data area of a volume. Clusters are numbered from 2.
pub(super) struct Space<'a> {
    pub src: &'a dyn Source,
    pub base: u64,
    pub cluster: u64,
    /// One past the last cluster.
    pub end: u32,
    pub used: &'a dyn Fn(u32) -> bool,
}

impl Space<'_> {
    fn offset(&self, c: u32) -> u64 {
        self.base + (c as u64 - 2) * self.cluster
    }

    fn clusters(&self, off: u64, len: u64) -> std::ops::Range<u32> {
        let a = off.saturating_sub(self.base) / self.cluster + 2;
        let b = (off + len).saturating_sub(self.base).div_ceil(self.cluster) + 2;
        a.min(self.end as u64) as u32..b.min(self.end as u64) as u32
    }

    /// `n` clusters from `first` on, leaving out those `skip` says are not the file's.
    fn around(&self, first: u32, n: u64, skip: impl Fn(u32) -> bool) -> Option<Vec<Run>> {
        let (mut runs, mut got) = (Vec::new(), 0);
        for c in first..self.end {
            if got == n {
                break;
            }
            if c == first || !skip(c) {
                push_run(&mut runs, Some(self.offset(c)), self.cluster);
                got += 1;
            }
        }
        (got == n).then_some(runs)
    }

    fn mark(&self, runs: &[Run], taken: &mut [bool]) {
        for r in runs {
            if let Some(o) = r.off {
                for c in self.clusters(o, r.len) {
                    taken[c as usize] = true;
                }
            }
        }
    }
}

/// Correct the layouts of the deleted files in `files` (whose `id` is the first cluster)
/// where another one fits the file's structure and the straight run does not.
pub(super) fn fix(sp: &Space, files: &mut [FoundFile]) {
    let mut bad: Vec<usize> = Vec::new();
    // clusters of deleted files that do hold together
    let mut taken = vec![false; sp.end as usize];
    for (i, f) in files.iter().enumerate() {
        let Extents::Runs(r) = &f.extents else {
            continue;
        };
        let free = f.id >= 2 && f.id < sp.end as u64 && !(sp.used)(f.id as u32);
        if !f.deleted || !free || !matches!(f.status, Status::Good | Status::Partial) {
            continue;
        }
        match shape::check_runs(sp.src, r, &extension_of(&f.path), f.size) {
            Some(false) => bad.push(i),
            Some(true) if f.status == Status::Good => sp.mark(r, &mut taken),
            _ => {}
        }
    }
    let t0 = Instant::now();
    for i in bad {
        let f = &files[i];
        let (first, n) = (f.id as u32, f.size.div_ceil(sp.cluster));
        let ext = extension_of(&f.path);
        let fits = |r: &Vec<Run>| shape::check_runs(sp.src, r, &ext, f.size) == Some(true);
        let runs = sp
            .around(first, n, |c| (sp.used)(c))
            .filter(fits)
            .or_else(|| {
                sp.around(first, n, |c| (sp.used)(c) || taken[c as usize])
                    .filter(fits)
            })
            .or_else(|| {
                (t0.elapsed() < SEARCH_TIME)
                    .then(|| search(sp, first, f.size, &ext))
                    .flatten()
            });
        if let Some(runs) = runs {
            sp.mark(&runs, &mut taken);
            files[i].extents = Extents::Runs(runs);
            files[i].status = Status::Good;
        }
    }
}

/// Put the file back together by its content, from free clusters only.
fn search(sp: &Space, first: u32, size: u64, ext: &str) -> Option<Vec<Run>> {
    let grid = carve::Grid {
        start: 0,
        end: sp.src.len(),
        base: sp.base,
        cluster: sp.cluster,
    };
    let f = carve::rebuild_at(sp.src, sp.offset(first), ext, grid)?;
    let pieces = f.pieces();
    let free = |&(o, n): &(u64, u64)| o >= sp.base && !sp.clusters(o, n).any(|c| (sp.used)(c));
    (f.size == size && pieces.iter().all(free)).then(|| {
        pieces
            .into_iter()
            .map(|(o, len)| Run { off: Some(o), len })
            .collect()
    })
}
