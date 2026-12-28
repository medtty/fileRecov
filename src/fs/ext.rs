//! ext2, ext3 and ext4. Deleting a file wipes the block pointers in its inode, and newer
//! kernels wipe its name too. But metadata goes through the journal first, and the journal
//! is a ring: copies of the inode tables and folders as they were before the delete stay
//! in it until newer changes overwrite them. So recently deleted files come back whole,
//! with name and folder, from those copies (the idea behind extundelete and ext4magic).
//! What the journal no longer holds needs a deep scan.

use super::{push_run, Extents, FoundFile, Status};
use crate::device::{read_exact_at, read_tolerant, Source};
use crate::util::extension_of;
use anyhow::{bail, Context, Result};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const ROOT: u32 = 2;
const REGULAR: u16 = 0x8000;
const FOLDER: u16 = 0x4000;
const FL_ENCRYPTED: u32 = 0x800;
const FL_EXTENTS: u32 = 0x8_0000;
const FL_INLINE: u32 = 0x1000_0000;
/// More pieces or folder data than this is damage.
const MAX_RUNS: usize = 1 << 20;
const MAX_FOLDER: u64 = 64 << 20;

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

struct Group {
    bitmap: u64,
    table: u64,
    /// Inodes at the end of the table that were never used.
    unused: u32,
    no_inodes: bool,
    no_blocks: bool,
}

/// An inode, as it is now or as the journal remembers it.
#[derive(Clone)]
struct Inode {
    mode: u16,
    size: u64,
    mtime: u32,
    dtime: u32,
    links: u16,
    flags: u32,
    generation: u32,
    block: [u8; 60],
}

impl Inode {
    fn parse(b: &[u8]) -> Inode {
        let mut block = [0u8; 60];
        block.copy_from_slice(&b[40..100]);
        Inode {
            mode: le16(b, 0),
            size: le32(b, 4) as u64 | (le32(b, 108) as u64) << 32,
            mtime: le32(b, 16),
            dtime: le32(b, 20),
            links: le16(b, 26),
            flags: le32(b, 32),
            generation: le32(b, 100),
            block,
        }
    }
    fn is(&self, kind: u16) -> bool {
        self.mode & 0xF000 == kind
    }
    fn alive(&self) -> bool {
        self.mode != 0 && self.links > 0 && self.dtime == 0
    }
    /// Still points at its data.
    fn has_data(&self) -> bool {
        if self.size == 0 {
            false
        } else if self.flags & FL_INLINE != 0 {
            true
        } else if self.flags & FL_EXTENTS != 0 {
            extent_node(&self.block)
        } else {
            self.block.iter().any(|&b| b != 0)
        }
    }
}

/// Is `b` a block of an extent tree with something in it?
fn extent_node(b: &[u8]) -> bool {
    b.len() >= 12
        && le16(b, 0) == 0xF30A
        && le16(b, 2) > 0
        && le16(b, 2) <= le16(b, 4)
        && 12 + 12 * le16(b, 2) as usize <= b.len()
        && le16(b, 6) <= 5
}

/// One block as the journal recorded it.
#[derive(Clone, Copy)]
struct Logged {
    seq: u32,
    /// Where the copy is on the volume.
    at: u64,
    /// Its first 4 bytes were blanked because they look like a journal header.
    escaped: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Name {
    parent: u32,
    name: String,
}

/// A run of file data in blocks: (first block of the file, block on disk, count).
type Piece = (u64, Option<u64>, u64);

pub struct Ext<'a> {
    src: &'a dyn Source,
    bs: u64,
    blocks: u64,
    first_block: u64,
    inodes: u32,
    inode_size: usize,
    per_group: u32,
    blocks_per_group: u64,
    /// Blocks per allocation cluster (more than 1 only with bigalloc).
    ratio: u64,
    groups: Vec<Group>,
    /// Journal copies of each block, oldest first.
    copies: HashMap<u64, Vec<Logged>>,
    bitmaps: RefCell<HashMap<usize, Option<Rc<Vec<u8>>>>>,
}

pub fn open(src: &dyn Source) -> Result<Ext<'_>> {
    let mut b = [0u8; 1024];
    read_exact_at(src, 1024, &mut b).context("cannot read ext superblock")?;
    if le16(&b, 56) != 0xEF53 {
        bail!("not an ext2/3/4 volume");
    }
    let shift = le32(&b, 24);
    if shift > 6 {
        bail!("bad ext block size");
    }
    let bs = 1024u64 << shift;
    let (incompat, ro_compat) = (le32(&b, 96), le32(&b, 100));
    let wide = incompat & 0x80 != 0;
    let high = if wide { le32(&b, 336) as u64 } else { 0 };
    let blocks = le32(&b, 4) as u64 | high << 32;
    let first_block = le32(&b, 20) as u64;
    let (bpg, ipg, inodes) = (le32(&b, 32) as u64, le32(&b, 40), le32(&b, 0));
    let inode_size = match le32(&b, 76) {
        0 => 128,
        _ => le16(&b, 88) as usize,
    };
    if bpg == 0
        || ipg == 0
        || !(128..=bs as usize).contains(&inode_size)
        || !inode_size.is_power_of_two()
        || blocks <= first_block
        || blocks > 1 << 46
        || blocks * bs / 2 > src.len()
        || inodes as u64 != (blocks - first_block).div_ceil(bpg) * ipg as u64
    {
        bail!("bad ext superblock");
    }
    let ratio = match le32(&b, 28).checked_sub(shift) {
        Some(k) if ro_compat & 0x200 != 0 && k < 16 => 1u64 << k,
        _ => 1,
    };
    let dsize = match le16(&b, 254) as usize {
        n if wide && (64..=1024).contains(&n) && n.is_power_of_two() => n,
        _ => 32,
    };
    let per_block = bs / dsize as u64;
    let meta_from = if incompat & 0x10 != 0 {
        le32(&b, 260) as u64
    } else {
        u64::MAX
    };
    // flags and counts of unused inodes only mean something with group checksums
    let sums = ro_compat & 0x410 != 0;
    let mut groups = Vec::new();
    let mut buf = vec![0u8; bs as usize];
    for k in 0..(blocks - first_block).div_ceil(bpg) {
        let (i, j) = (k / per_block, (k % per_block) as usize * dsize);
        if j == 0 {
            // the table follows the superblock, or (meta_bg) sits in the groups it describes
            let at = if i < meta_from {
                first_block + 1 + i
            } else {
                let g = i * per_block;
                let has_super = g <= 1 || [3, 5, 7].iter().any(|&p| power_of(g, p));
                first_block + g * bpg + has_super as u64
            };
            read_tolerant(src, at * bs, &mut buf);
        }
        let d = &buf[j..j + dsize];
        let hi = |o: usize| match dsize {
            32 => 0,
            _ => (le32(d, o) as u64) << 32,
        };
        let flags = le16(d, 18);
        groups.push(Group {
            bitmap: le32(d, 0) as u64 | hi(32),
            table: le32(d, 8) as u64 | hi(40),
            unused: if sums { le16(d, 28) as u32 } else { 0 },
            no_inodes: sums && flags & 1 != 0,
            no_blocks: sums && flags & 2 != 0,
        });
    }
    let mut e = Ext {
        src,
        bs,
        blocks,
        first_block,
        inodes,
        inode_size,
        per_group: ipg,
        blocks_per_group: bpg,
        ratio,
        groups,
        copies: HashMap::new(),
        bitmaps: RefCell::default(),
    };
    let journal = le32(&b, 224);
    if le32(&b, 92) & 4 != 0 && journal != 0 {
        e.read_journal(journal);
    }
    Ok(e)
}

fn power_of(mut n: u64, p: u64) -> bool {
    while n > 1 && n.is_multiple_of(p) {
        n /= p;
    }
    n == 1
}

impl Ext<'_> {
    pub fn block_size(&self) -> u64 {
        self.bs
    }

    /// Bytes from the start of the volume to its last block.
    pub(super) fn size(&self) -> u64 {
        self.blocks * self.bs
    }

    /// Is there a root folder? (A copy of a superblock elsewhere on a disk has none.)
    pub(super) fn has_root(&self) -> bool {
        self.inode(ROOT).is_some_and(|i| i.is(FOLDER))
    }

    pub fn inode_count(&self) -> u64 {
        self.inodes as u64
    }

    fn block(&self, b: u64) -> Vec<u8> {
        let mut v = vec![0u8; self.bs as usize];
        if b < self.blocks {
            read_tolerant(self.src, b * self.bs, &mut v);
        }
        v
    }

    fn logged(&self, c: &Logged) -> Vec<u8> {
        let mut v = vec![0u8; self.bs as usize];
        read_tolerant(self.src, c.at, &mut v);
        if c.escaped {
            v[..4].copy_from_slice(&[0xC0, 0x3B, 0x39, 0x98]);
        }
        v
    }

    /// The newest version of a block, the one on the volume first, that passes `ok`.
    fn version(&self, b: u64, ok: impl Fn(&Vec<u8>) -> bool) -> Option<Vec<u8>> {
        Some(self.block(b)).filter(&ok).or_else(|| {
            let c = self.copies.get(&b)?;
            c.iter().rev().map(|c| self.logged(c)).find(&ok)
        })
    }

    /// Where every block recorded in the journal has its copies. The whole ring is read,
    /// not only the part waiting to be replayed: what we want is the old rest.
    fn read_journal(&mut self, ino: u32) {
        const MAGIC: u32 = 0xC03B_3998;
        let Some(j) = self.inode(ino) else { return };
        let mut ring: Vec<u64> = Vec::new();
        for (_, at, n) in self.map(&j).unwrap_or_default() {
            let Some(at) = at else { return };
            ring.extend(at..at + n);
        }
        let Some(&first) = ring.first() else { return };
        let sb = self.block(first);
        if be32(&sb, 0) != MAGIC || be32(&sb, 12) as u64 != self.bs {
            return;
        }
        let len = ring.len().min(be32(&sb, 16) as usize);
        let ring = &ring[..len];
        let start = (be32(&sb, 20) as usize).max(1);
        let feat = if be32(&sb, 4) == 4 { be32(&sb, 40) } else { 0 };
        let (wide, v2, v3) = (feat & 2 != 0, feat & 8 != 0, feat & 16 != 0);
        let tag = match (v3, wide) {
            (true, _) => 16,
            (_, true) => 12 + 2 * v2 as usize,
            _ => 8 + 2 * v2 as usize,
        };
        let end = self.bs as usize - if v2 || v3 { 4 } else { 0 };
        let mut all: Vec<(u64, Logged)> = Vec::new();
        for i in start..ring.len() {
            let d = self.block(ring[i]);
            if be32(&d, 0) != MAGIC || be32(&d, 4) != 1 {
                continue;
            }
            let (mut p, mut at) = (12, i);
            while p + tag <= end {
                let flags = be32(&d, p + 4) & if v3 { u32::MAX } else { 0xFFFF };
                let hi = if wide { be32(&d, p + 8) as u64 } else { 0 };
                at += 1;
                if at >= ring.len() {
                    at = start;
                }
                let copy = Logged {
                    seq: be32(&d, 8),
                    at: ring[at] * self.bs,
                    escaped: flags & 1 != 0,
                };
                all.push((be32(&d, p) as u64 | hi << 32, copy));
                p += tag + if flags & 2 == 0 { 16 } else { 0 };
                if flags & 8 != 0 {
                    break;
                }
            }
        }
        all.sort_by_key(|c| c.1.seq);
        for (b, c) in all {
            self.copies.entry(b).or_default().push(c);
        }
    }

    fn inode(&self, ino: u32) -> Option<Inode> {
        let i = ino.checked_sub(1).filter(|_| ino <= self.inodes)?;
        let g = self.groups.get((i / self.per_group) as usize)?;
        let off = (i % self.per_group) as u64 * self.inode_size as u64;
        if g.table >= self.blocks {
            return None;
        }
        let mut v = [0u8; 128];
        read_exact_at(self.src, g.table * self.bs + off, &mut v).ok()?;
        Some(Inode::parse(&v))
    }

    /// Where an inode's data is. None if its pointers lead nowhere sensible.
    fn map(&self, ino: &Inode) -> Option<Vec<Piece>> {
        let mut out = Vec::new();
        if ino.flags & FL_EXTENTS != 0 {
            if !extent_node(&ino.block) {
                return None;
            }
            self.extents(&ino.block, le16(&ino.block, 6), &mut out)?;
            out.sort_unstable();
            return Some(out);
        }
        let need = ino.size.div_ceil(self.bs);
        let mut at = 0u64;
        for k in 0..15 {
            if at >= need {
                break;
            }
            let depth = (k as u32).saturating_sub(11);
            self.pointers(le32(&ino.block, 4 * k), depth, need, &mut at, &mut out)?;
        }
        Some(out)
    }

    /// Deleting a file empties the blocks of its extent tree too: `version` finds those
    /// in the journal.
    fn extents(&self, node: &[u8], depth: u16, out: &mut Vec<Piece>) -> Option<()> {
        for k in 0..le16(node, 2) as usize {
            let e = &node[12 + 12 * k..24 + 12 * k];
            if depth > 0 {
                let b = le32(e, 4) as u64 | (le16(e, 8) as u64) << 32;
                let child = self.version(b, |v| extent_node(v) && le16(v, 6) == depth - 1)?;
                self.extents(&child, depth - 1, out)?;
                continue;
            }
            let at = le32(e, 8) as u64 | (le16(e, 6) as u64) << 32;
            let len = le16(e, 4) as u64;
            // allocated but never written: reads as zeros
            let (len, at) = match len {
                0..=32768 => (len, Some(at)),
                _ => (len - 32768, None),
            };
            if len == 0 || at.is_some_and(|a| a + len > self.blocks) || out.len() > MAX_RUNS {
                return None;
            }
            out.push((le32(e, 0) as u64, at, len));
        }
        Some(())
    }

    /// ext2 and ext3: a data block (`depth` 0) or a block of pointers to more.
    fn pointers(
        &self,
        b: u32,
        depth: u32,
        need: u64,
        at: &mut u64,
        out: &mut Vec<Piece>,
    ) -> Option<()> {
        let per = self.bs / 4;
        if b == 0 {
            *at += per.pow(depth);
            return Some(());
        }
        let b = b as u64;
        if b >= self.blocks || out.len() > MAX_RUNS {
            return None;
        }
        if depth == 0 {
            match out.last_mut() {
                Some((f, Some(d), n)) if *f + *n == *at && *d + *n == b => *n += 1,
                _ => out.push((*at, Some(b), 1)),
            }
            *at += 1;
            return Some(());
        }
        let v = self.version(b, |v| v.iter().any(|&x| x != 0))?;
        for k in 0..per as usize {
            if *at >= need {
                break;
            }
            self.pointers(le32(&v, 4 * k), depth - 1, need, at, out)?;
        }
        Some(())
    }

    /// Block bitmap of a group; None if it has none yet (nothing in it is in use).
    fn bitmap(&self, g: usize) -> Option<Rc<Vec<u8>>> {
        let mut maps = self.bitmaps.borrow_mut();
        maps.entry(g)
            .or_insert_with(|| {
                let g = &self.groups[g];
                (!g.no_blocks).then(|| Rc::new(self.block(g.bitmap)))
            })
            .clone()
    }

    fn used(&self, b: u64) -> bool {
        let Some(i) = b.checked_sub(self.first_block) else {
            return true;
        };
        let g = (i / self.blocks_per_group) as usize;
        if g >= self.groups.len() {
            return true;
        }
        let bit = i % self.blocks_per_group / self.ratio;
        self.bitmap(g).is_some_and(|m| {
            m.get(bit as usize / 8)
                .is_none_or(|x| x >> (bit % 8) & 1 == 1)
        })
    }

    /// Byte ranges (volume-relative, merged) of blocks no file uses.
    pub fn free_ranges(&self) -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = Vec::new();
        for b in self.first_block..self.blocks {
            if self.used(b) {
                continue;
            }
            let (o, e) = (b * self.bs, ((b + 1) * self.bs).min(self.src.len()));
            match v.last_mut() {
                _ if o >= e => {}
                Some(l) if l.1 == o => l.1 = e,
                _ => v.push((o, e)),
            }
        }
        v
    }

    /// The disk blocks of a folder.
    fn folder_blocks(&self, i: &Inode) -> Vec<u64> {
        if i.flags & FL_INLINE != 0 {
            return Vec::new();
        }
        let max = (MAX_FOLDER / self.bs) as usize;
        let m = self.map(i).unwrap_or_default();
        m.into_iter()
            .filter_map(|(_, at, n)| at.map(|a| a..a + n))
            .flatten()
            .take(max)
            .collect()
    }

    /// The live folders: their blocks, and every name in them (also names in the unused
    /// room after an entry, where older kernels leave deleted ones).
    fn walk(&self, names: &mut Names, mut go_on: impl FnMut() -> bool) -> Result<()> {
        let mut todo = vec![ROOT];
        let mut seen = HashSet::from([ROOT]);
        while let Some(dir) = todo.pop() {
            if !go_on() {
                bail!("cancelled");
            }
            let Some(ino) = self.inode(dir).filter(|i| i.is(FOLDER) && i.alive()) else {
                continue;
            };
            names.live_dirs.insert(dir);
            for b in self.folder_blocks(&ino) {
                names.owner.insert(b, dir);
                for e in entries(&self.block(b)).0 {
                    let name = Name {
                        parent: dir,
                        name: e.name,
                    };
                    if !e.live {
                        names.old.entry(e.ino).or_default().push((0, name));
                        continue;
                    }
                    let sub = name.name != "." && name.name != "..";
                    if sub && e.folder && seen.insert(e.ino) {
                        todo.push(e.ino);
                    }
                    names.live.entry(e.ino).or_default().push(name);
                }
            }
        }
        Ok(())
    }

    /// The inodes in the journal's copies of the inode tables: of each, the newest version
    /// that still had its data. Also adds the names in its copies of folders.
    fn journal_inodes(&self, names: &mut Names) -> HashMap<(u32, u32), Inode> {
        // block of an inode table -> its first inode
        let mut table: HashMap<u64, u32> = HashMap::new();
        let per_block = (self.bs / self.inode_size as u64) as u32;
        for (g, x) in self.groups.iter().enumerate() {
            for k in 0..self.per_group.div_ceil(per_block) {
                let b = x.table + k as u64;
                if self.copies.contains_key(&b) {
                    table.insert(b, g as u32 * self.per_group + k * per_block + 1);
                }
            }
        }
        let mut old: HashMap<(u32, u32), Inode> = HashMap::new();
        for (b, &first) in &table {
            for c in &self.copies[b] {
                let v = self.logged(c);
                for (k, i) in v.chunks_exact(self.inode_size).enumerate() {
                    let i = Inode::parse(i);
                    if (i.is(REGULAR) || i.is(FOLDER)) && i.alive() && i.has_data() {
                        old.insert((first + k as u32, i.generation), i);
                    }
                }
            }
        }
        for ((ino, _), i) in old.iter().filter(|(_, i)| i.is(FOLDER)) {
            for b in self.folder_blocks(i) {
                names.owner.entry(b).or_insert(*ino);
            }
        }
        for (b, copies) in self.copies.iter().filter(|(b, _)| !table.contains_key(b)) {
            for c in copies {
                let (found, whole) = entries(&self.logged(c));
                if !whole {
                    continue; // not a folder
                }
                let own = found.iter().find(|e| e.name == ".").map(|e| e.ino);
                let Some(dir) = own.or_else(|| names.owner.get(b).copied()) else {
                    continue;
                };
                for e in found {
                    let name = Name {
                        parent: dir,
                        name: e.name,
                    };
                    names.old.entry(e.ino).or_default().push((c.seq, name));
                }
            }
        }
        old
    }

    /// List deleted files (and live ones too if `include_live`).
    /// `progress(inodes_done, total)` returns false to cancel.
    pub fn scan(
        &self,
        include_live: bool,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<Vec<FoundFile>> {
        let total = self.inodes as u64;
        let mut names = Names::default();
        self.walk(&mut names, || progress(0, total))?;
        let mut old = self.journal_inodes(&mut names);

        let mut out = Vec::new();
        // inodes on the volume: live ones, and deleted ones that kept their pointers
        let mut buf = vec![0u8; 1 << 20];
        let step = (buf.len() / self.inode_size) as u32;
        for (g, x) in self.groups.iter().enumerate() {
            let n = if x.no_inodes || x.table >= self.blocks {
                0
            } else {
                self.per_group.saturating_sub(x.unused)
            };
            let first = g as u32 * self.per_group + 1;
            let mut k = 0;
            while k < n {
                let m = step.min(n - k);
                let part = &mut buf[..m as usize * self.inode_size];
                let at = x.table * self.bs + k as u64 * self.inode_size as u64;
                read_tolerant(self.src, at, part);
                for (i, b) in part.chunks_exact(self.inode_size).enumerate() {
                    let (ino, i) = (first + k + i as u32, Inode::parse(b));
                    // the first inodes are the filesystem's own
                    if ino < 11 || !i.is(REGULAR) {
                        continue;
                    }
                    if i.alive() {
                        old.remove(&(ino, i.generation));
                        if include_live && names.live.contains_key(&ino) {
                            out.push(self.file(ino, &i, false, &names));
                        }
                    } else if i.has_data() {
                        old.entry((ino, i.generation)).or_insert(i);
                    }
                }
                k += m;
                if !progress((first - 1 + k) as u64, total) {
                    bail!("cancelled");
                }
            }
        }
        let mut gone: Vec<_> = old
            .into_iter()
            .filter(|((ino, _), i)| *ino >= 11 && i.is(REGULAR))
            .collect();
        gone.sort_by_key(|(k, _)| *k);
        for ((ino, _), i) in &gone {
            out.push(self.file(*ino, i, true, &names));
        }
        Ok(out)
    }

    fn file(&self, ino: u32, i: &Inode, deleted: bool, names: &Names) -> FoundFile {
        let mut path = names.path(ino, deleted);
        let (extents, status) = if i.flags & FL_ENCRYPTED != 0 {
            (Extents::None, Status::Unsupported("encrypted"))
        } else if i.flags & FL_INLINE != 0 {
            // small files are kept in the inode; past 60 bytes the rest is in an attribute
            if i.size <= 60 {
                let d = i.block[..i.size as usize].to_vec();
                (Extents::Resident(d), Status::Good)
            } else {
                (Extents::None, Status::Unsupported("inline data"))
            }
        } else {
            match self.map(i) {
                Some(m) => self.runs(&m, i.size, deleted, &path),
                None => (Extents::None, Status::Unsupported("block map is gone")),
            }
        };
        let status = match status {
            _ if i.size == 0 => Status::NoData,
            Status::Good | Status::Partial | Status::Overwritten if !deleted => Status::Live,
            s => s,
        };
        if let (Extents::Runs(r), None) = (&extents, names.name(ino, deleted)) {
            path.push_str(&self.guess_ext(r));
        }
        FoundFile {
            id: ino as u64,
            path,
            size: i.size,
            deleted,
            status,
            mtime: Some(i.mtime as i32 as i64),
            extents,
        }
    }

    fn runs(&self, m: &[Piece], size: u64, deleted: bool, path: &str) -> (Extents, Status) {
        let need = size.div_ceil(self.bs);
        let mut v = Vec::new();
        let (mut at, mut lost, mut held) = (0u64, 0u64, 0u64);
        for &(f, d, n) in m {
            if f < at {
                continue; // overlapping pieces: damage
            }
            if f >= need {
                break;
            }
            push_hole(&mut v, (f - at) * self.bs);
            let n = n.min(need - f);
            match d {
                None => push_hole(&mut v, n * self.bs),
                Some(d) if !deleted => push_run(&mut v, Some(d * self.bs), n * self.bs),
                Some(d) => {
                    for b in d..d + n {
                        // blocks other files own by now are written as zeros
                        let gone = self.used(b);
                        lost += gone as u64;
                        held += 1;
                        push_run(&mut v, (!gone).then_some(b * self.bs), self.bs);
                    }
                }
            }
            at = f + n;
        }
        push_hole(&mut v, (need - at) * self.bs);
        let status = if held > 0 && lost == held {
            Status::Overwritten
        } else if lost > 0 {
            Status::Partial
        } else if deleted && !self.header_ok(&v, path) {
            // reused by a file that was deleted later
            Status::Overwritten
        } else {
            Status::Good
        };
        (Extents::Runs(v), status)
    }

    fn header_ok(&self, runs: &[super::Run], path: &str) -> bool {
        let Some((off, magic)) = super::fat::magic_for(&extension_of(path)) else {
            return true;
        };
        let mut b = [0u8; 16];
        super::shape::read_runs(self.src, runs, 0, &mut b);
        b[off..].starts_with(magic)
    }

    /// An extension for a file whose name is lost, from its first bytes.
    fn guess_ext(&self, runs: &[super::Run]) -> String {
        let mut b = [0u8; 64];
        super::shape::read_runs(self.src, runs, 0, &mut b);
        crate::carve::SIGS
            .iter()
            .find(|s| s.magic.len() > 2 && s.matches(&b))
            .map_or(String::new(), |s| format!(".{}", s.exts[0]))
    }
}

fn push_hole(v: &mut Vec<super::Run>, len: u64) {
    if len > 0 {
        push_run(v, None, len);
    }
}

#[derive(Default)]
struct Names {
    live: HashMap<u32, Vec<Name>>,
    /// Names of deleted entries, with the journal sequence they were seen in.
    old: HashMap<u32, Vec<(u32, Name)>>,
    /// Which folder a folder block belongs to.
    owner: HashMap<u64, u32>,
    live_dirs: HashSet<u32>,
}

impl Names {
    /// The name an inode had: for a live one its name now, for a deleted one the newest
    /// old name that doesn't belong to whoever has the inode number today.
    fn name(&self, ino: u32, deleted: bool) -> Option<&Name> {
        let plain = |n: &Name| n.name != "." && n.name != "..";
        let live = self.live.get(&ino).map_or(&[][..], |v| v);
        if !deleted {
            return live.iter().find(|n| plain(n));
        }
        let old = self.old.get(&ino)?;
        old.iter()
            .filter(|(_, n)| plain(n) && !live.contains(n))
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, n)| n)
    }

    fn path(&self, ino: u32, deleted: bool) -> String {
        let Some(n) = self.name(ino, deleted) else {
            return format!("$Orphan/inode_{ino}");
        };
        let mut parts = vec![n.name.as_str()];
        let mut dir = n.parent;
        while dir != ROOT {
            let up = self.name(dir, !self.live_dirs.contains(&dir));
            match up.filter(|_| parts.len() < 64) {
                Some(n) => {
                    parts.push(&n.name);
                    dir = n.parent;
                }
                None => {
                    parts.push("$Orphan");
                    break;
                }
            }
        }
        parts.reverse();
        parts.join("/")
    }
}

struct Entry {
    ino: u32,
    name: String,
    folder: bool,
    live: bool,
}

/// The entry at `p` of folder block `b`: with the room its name takes, and the room up to
/// the next entry.
fn entry(b: &[u8], p: usize, live: bool) -> Option<(Entry, usize, usize)> {
    let h = b.get(p..p + 8)?;
    let (rec, len, kind) = (le16(h, 4) as usize, h[6] as usize, h[7]);
    let name = b.get(p + 8..p + 8 + len)?;
    let takes = (8 + len).next_multiple_of(4);
    let ok = rec >= takes.max(12)
        && rec.is_multiple_of(4)
        && p + rec <= b.len()
        // 0xDE marks the checksum at the end of the block
        && (kind <= 7 || kind == 0xDE)
        && !name.iter().any(|&c| c == 0 || c == b'/');
    let e = Entry {
        ino: le32(h, 0),
        name: String::from_utf8_lossy(name).into_owned(),
        folder: kind == 2,
        live,
    };
    ok.then_some((e, takes, rec))
}

/// The entries of a folder block, with deleted ones left in the unused room after an
/// entry, and whether the block is a folder block from start to end.
fn entries(b: &[u8]) -> (Vec<Entry>, bool) {
    let mut all = Vec::new();
    let mut p = 0;
    while p < b.len() {
        let Some((e, takes, rec)) = entry(b, p, true) else {
            return (all, false);
        };
        let mut q = p + takes;
        if e.ino != 0 && !e.name.is_empty() {
            all.push(e);
        }
        while q + 12 <= p + rec {
            match entry(&b[..p + rec], q, false) {
                Some((d, takes, _)) if d.ino != 0 && !d.name.is_empty() => {
                    q += takes;
                    all.push(d);
                }
                _ => q += 4,
            }
        }
        p += rec;
    }
    let whole = !all.is_empty();
    (all, whole)
}
