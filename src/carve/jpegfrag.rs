//! JPEG check and fragmented-photo rebuilding.
//!
//! A deleted photo whose clusters were not one run carves as a single piece that runs
//! into other data at some point. Decoding the Huffman-coded picture data (only the
//! codes, no pixels) shows where: garbage gives an invalid code, a wrong restart marker,
//! a stray marker or the wrong number of blocks, usually within a few hundred bytes.
//! Baseline and progressive JPEGs are both decoded; progressive refinement scans need
//! to know which coefficients are already nonzero, so that is tracked per block.
//!
//! To rebuild a photo stored in pieces, each piece is decoded until it stops making
//! sense, cut at a cluster boundary, and the clusters around it are tried as the next
//! piece. A join is judged by the picture: the average brightness and colour of each
//! 8x8 block (its DC value) comes for free with the decoding, and in a real picture it
//! is close to that of the block above. After a wrong join it is off by a random
//! amount. The best joins are followed, with backtracking, and a rebuild is kept only
//! if the whole picture decodes and ends exactly at its end marker. This combines the
//! bifragment gap carving of Garfinkel (2007) with the sequential, content-matched
//! reassembly of Pal, Sencar and Memon (2008).

use crate::reader::Reader;
use std::rc::Rc;

struct Huff {
    /// First 9 bits of a code → `len << 8 | symbol`; 0 = longer code.
    fast: Vec<u16>,
    /// First 10 bits → `bits << 8 | symbol` when the code and the value bits after it
    /// fit in 10 bits (the common case), so both are skipped at once; 0 = slow path.
    full: Vec<u16>,
    /// DC table: the symbol is the number of value bits (AC: its low 4 bits are).
    dc: bool,
    maxcode: [i32; 17],
    valptr: [i32; 17],
    mincode: [i32; 17],
    vals: Vec<u8>,
}

impl Huff {
    fn new(counts: &[u8], vals: &[u8], dc: bool) -> Option<Huff> {
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        if total == 0 || total > 256 || vals.len() < total {
            return None;
        }
        let mut h = Huff {
            fast: vec![0; 512],
            full: vec![0; 1024],
            dc,
            maxcode: [-1; 17],
            valptr: [0; 17],
            mincode: [0; 17],
            vals: vals[..total].to_vec(),
        };
        let (mut code, mut k) = (0i32, 0i32);
        for l in 1..=16usize {
            let n = counts[l - 1] as i32;
            if n > 0 {
                h.valptr[l] = k;
                h.mincode[l] = code;
                h.maxcode[l] = code + n - 1;
                for i in 0..n {
                    let sym = h.vals[(k + i) as usize];
                    if l <= 9 {
                        let c = ((code + i) as usize) << (9 - l);
                        h.fast[c..c + (1 << (9 - l))].fill(((l as u16) << 8) | sym as u16);
                    }
                    let total = l + h.extra(sym) as usize;
                    if total <= 10 {
                        let c = ((code + i) as usize) << (10 - l);
                        h.full[c..c + (1 << (10 - l))].fill(((total as u16) << 8) | sym as u16);
                    }
                }
                code += n;
                k += n;
            }
            if code > (1 << l) {
                return None; // more codes than fit in l bits
            }
            code <<= 1;
        }
        Some(h)
    }

    /// Value bits that follow a symbol.
    fn extra(&self, sym: u8) -> u32 {
        if self.dc {
            sym as u32
        } else {
            (sym & 15) as u32
        }
    }
}

const NO_TABLE: Option<Rc<Huff>> = None;

#[derive(Clone)]
struct Tables {
    dc: [Option<Rc<Huff>>; 4],
    ac: [Option<Rc<Huff>>; 4],
}

struct Comp {
    id: u8,
    h: u32,
    v: u32,
    /// Blocks wide and high that hold picture (what a single-component scan codes).
    bw: u32,
    bh: u32,
    /// Where this component's blocks start in the coefficient map, and blocks per row.
    base: usize,
    stride: u32,
    /// Quantiser step of the DC value, and the largest DC value it allows.
    qdc: i32,
    dcmax: i32,
}

struct Frame {
    comps: Vec<Comp>,
    mcux: u32,
    progressive: bool,
    /// Blocks of all components (padded to whole MCUs).
    blocks: usize,
}

struct Scan {
    /// Component index, DC table, AC table.
    comps: Vec<(usize, usize, usize)>,
    ss: u32,
    se: u32,
    ah: u32,
    al: u32,
    /// MCUs (or blocks, for one component) in the scan.
    units: u32,
}

/// Decoder position, taken at unit (MCU) boundaries so a decode can resume from it.
#[derive(Clone)]
struct St {
    /// Next byte of the stream to load.
    pos: usize,
    bits: u64,
    n: u32,
    /// How many of the low `n` bits are padding loaded after a marker.
    pad: u32,
    /// The loader stopped at this marker; `Some(0)` = end of the data.
    marker: Option<u8>,
    unit: u32,
    /// Next restart marker number, and whether the one before `unit` was read.
    rst: u8,
    restarted: bool,
    ri: u32,
    eobrun: u32,
    /// Last DC value of each component.
    pred: [i32; 4],
    scan: Rc<Scan>,
    tables: Rc<Tables>,
    /// Lengths of `Work::log` and `Work::trail` at this point.
    log: usize,
    trail: usize,
}

/// What the decoder remembers about the picture so far.
struct Work {
    /// Progressive: which of the 64 coefficients of each block are nonzero so far.
    nz: Vec<u64>,
    /// DC value of each block (only when tracking).
    dc: Vec<i16>,
    /// Old values of changed `nz` words, to go back to an earlier `St`.
    log: Vec<(u32, u64)>,
    /// Per unit with a row above it: stream position after it, and how far its DC values
    /// are from the blocks above, in brightness levels.
    trail: Vec<(usize, u16)>,
    track: bool,
}

impl Work {
    fn new(f: &Frame, track: bool) -> Work {
        Work {
            nz: vec![0; if f.progressive { f.blocks } else { 0 }],
            dc: vec![0; if track { f.blocks } else { 0 }],
            log: Vec::new(),
            trail: Vec::new(),
            track,
        }
    }

    /// Go back to the picture as it was at `st`. DC values need no undoing: those after
    /// `st` are written again before they are read.
    fn restore(&mut self, st: &St) {
        while self.log.len() > st.log {
            if let Some((i, old)) = self.log.pop() {
                self.nz[i as usize] = old;
            }
        }
        self.trail.truncate(st.trail);
    }
}

/// What the picture data looks like, from the headers.
pub(crate) struct Jpeg {
    frame: Frame,
    init: St,
    /// Absolute offset of the entropy-coded data.
    pub data: u64,
}

fn be16(b: &[u8], o: usize) -> Option<u32> {
    Some(u16::from_be_bytes([*b.get(o)?, *b.get(o + 1)?]) as u32)
}

fn read_frame(seg: &[u8], progressive: bool, quant: &[i32; 4]) -> Option<Frame> {
    let (y, x, n) = (be16(seg, 1)?, be16(seg, 3)?, *seg.get(5)? as usize);
    if seg[0] != 8 || x == 0 || y == 0 || n == 0 || seg.len() < 6 + 3 * n {
        return None;
    }
    if n > 4 {
        return None;
    }
    let raw: Vec<(u8, u32, u32, i32)> = (0..n)
        .map(|i| {
            let c = &seg[6 + 3 * i..];
            let q = quant[(c[2] & 3) as usize];
            (c[0], (c[1] >> 4) as u32, (c[1] & 15) as u32, q)
        })
        .collect();
    if raw
        .iter()
        .any(|c| !(1..=4).contains(&c.1) || !(1..=4).contains(&c.2))
    {
        return None;
    }
    let hmax = raw.iter().map(|c| c.1).max()?;
    let vmax = raw.iter().map(|c| c.2).max()?;
    let (mcux, mcuy) = (x.div_ceil(8 * hmax), y.div_ceil(8 * vmax));
    let mut base = 0usize;
    let comps = raw
        .into_iter()
        .map(|(id, h, v, qdc)| {
            let c = Comp {
                id,
                h,
                v,
                bw: (x * h).div_ceil(8 * hmax),
                bh: (y * v).div_ceil(8 * vmax),
                base,
                stride: mcux * h,
                qdc,
                // 8-bit samples keep the DC value within 1024 (plus rounding)
                dcmax: 1100 / qdc + 2,
            };
            base += (mcux * h * mcuy * v) as usize;
            c
        })
        .collect();
    // the maps of a huge picture would not fit sensibly
    if base > (if progressive { 8 << 20 } else { 64 << 20 }) {
        return None;
    }
    Some(Frame {
        comps,
        mcux,
        progressive,
        blocks: base,
    })
}

fn read_tables(seg: &[u8], t: &mut Tables) -> Option<()> {
    let mut q = 0;
    while q + 17 <= seg.len() {
        let (class, id) = (seg[q] >> 4, (seg[q] & 15) as usize);
        let counts = &seg[q + 1..q + 17];
        let n: usize = counts.iter().map(|&c| c as usize).sum();
        if id > 3 || class > 1 || q + 17 + n > seg.len() {
            return None;
        }
        let h = Rc::new(Huff::new(counts, &seg[q + 17..q + 17 + n], class == 0)?);
        if class == 0 {
            t.dc[id] = Some(h);
        } else {
            t.ac[id] = Some(h);
        }
        q += 17 + n;
    }
    Some(())
}

fn read_scan(seg: &[u8], f: &Frame, t: &Tables) -> Option<Scan> {
    let ns = *seg.first()? as usize;
    if ns == 0 || ns > 4 || seg.len() < 1 + 2 * ns + 3 {
        return None;
    }
    let (ss, se) = (seg[1 + 2 * ns] as u32, seg[2 + 2 * ns] as u32);
    let (ah, al) = ((seg[3 + 2 * ns] >> 4) as u32, (seg[3 + 2 * ns] & 15) as u32);
    if f.progressive {
        let dc_scan = ss == 0;
        if (dc_scan && se != 0)
            || (!dc_scan && (ns != 1 || se < ss || se > 63))
            || ah > 13
            || al > 13
        {
            return None;
        }
    } else if ss != 0 || se != 63 || ah != 0 || al != 0 {
        return None;
    }
    let mut comps = Vec::new();
    for i in 0..ns {
        let (cid, sel) = (seg[1 + 2 * i], seg[2 + 2 * i]);
        let ci = f.comps.iter().position(|c| c.id == cid)?;
        let (td, ta) = ((sel >> 4) as usize, (sel & 15) as usize);
        if td > 3 || ta > 3 {
            return None;
        }
        let need_dc = ss == 0 && ah == 0;
        let need_ac = se > 0;
        if (need_dc && t.dc[td].is_none()) || (need_ac && t.ac[ta].is_none()) {
            return None;
        }
        comps.push((ci, td, ta));
    }
    let units = if ns == 1 {
        let c = &f.comps[comps[0].0];
        c.bw * c.bh
    } else {
        f.mcux * f.comps.iter().map(|c| c.bh.div_ceil(c.v)).max()?
    };
    Some(Scan {
        comps,
        ss,
        se,
        ah,
        al,
        units,
    })
}

/// Parse the headers of the JPEG at `s` up to its first scan's data. None for
/// lossless, hierarchical and arithmetic-coded JPEGs, which can't be checked.
pub(crate) fn parse(r: &mut Reader, s: u64, lim: u64) -> Option<Jpeg> {
    let mut tables = Tables {
        dc: [NO_TABLE; 4],
        ac: [NO_TABLE; 4],
    };
    let mut frame: Option<Frame> = None;
    let mut ri = 0u32;
    // DC quantiser steps; 1 (no limit worth checking) until a table says otherwise
    let mut quant = [1i32; 4];
    let mut p = s + 2;
    loop {
        if p + 4 > lim || r.u8(p)? != 0xFF {
            return None;
        }
        let m = r.u8(p + 1)?;
        if m == 0xFF {
            p += 1;
            continue;
        }
        let len = r.u16be(p + 2)? as usize;
        if len < 2 {
            return None;
        }
        let seg = r.get(p + 4, len - 2)?.to_vec();
        match m {
            0xC0..=0xC2 => frame = Some(read_frame(&seg, m == 0xC2, &quant)?),
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xC4 => read_tables(&seg, &mut tables)?,
            0xDB => {
                let mut q = 0;
                while q < seg.len() {
                    let (wide, id) = (seg[q] >> 4 != 0, (seg[q] & 3) as usize);
                    let v = if wide {
                        be16(&seg, q + 1)?
                    } else {
                        *seg.get(q + 1)? as u32
                    };
                    quant[id] = (v as i32).max(1);
                    q += if wide { 129 } else { 65 };
                }
            }
            0xDD => ri = be16(&seg, 0)?,
            0xDA => {
                let frame = frame?;
                let scan = read_scan(&seg, &frame, &tables)?;
                return Some(Jpeg {
                    init: St {
                        pos: 0,
                        bits: 0,
                        n: 0,
                        pad: 0,
                        marker: None,
                        unit: 0,
                        rst: 0,
                        restarted: false,
                        ri,
                        eobrun: 0,
                        pred: [0; 4],
                        scan: Rc::new(scan),
                        tables: Rc::new(tables),
                        log: 0,
                        trail: 0,
                    },
                    frame,
                    data: p + 2 + len as u64,
                });
            }
            0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7 => return None,
            _ => {}
        }
        p += 2 + len as u64;
    }
}

/// The picture data as one stream made of two pieces.
struct Stream<'a> {
    a: &'a [u8],
    b: &'a [u8],
}

impl Stream<'_> {
    fn get(&self, i: usize) -> Option<u8> {
        match self.a.get(i) {
            Some(&x) => Some(x),
            None => self.b.get(i - self.a.len()).copied(),
        }
    }
}

impl St {
    fn push(&mut self, b: u8) {
        self.bits = (self.bits << 8) | b as u64;
        self.n += 8;
    }

    fn load(&mut self, s: &Stream) {
        while self.marker.is_none() {
            match s.get(self.pos) {
                None => self.marker = Some(0),
                Some(0xFF) => match s.get(self.pos + 1) {
                    Some(0x00) => {
                        self.push(0xFF);
                        self.pos += 2;
                        return;
                    }
                    Some(0xFF) => self.pos += 1, // fill byte
                    Some(m) => self.marker = Some(m),
                    None => self.marker = Some(0),
                },
                Some(b) => {
                    self.push(b);
                    self.pos += 1;
                    return;
                }
            }
        }
        self.push(0xFF); // padding: ones, as encoders write
        self.pad += 8;
    }

    /// Load whole bytes until more than 48 bits are buffered.
    fn refill(&mut self, s: &Stream) {
        while self.n <= 48 {
            if self.marker.is_none() {
                if let Some(b) = s.get(self.pos).filter(|&b| b != 0xFF) {
                    self.push(b);
                    self.pos += 1;
                    continue;
                }
            }
            self.load(s);
        }
    }

    /// The next `k` bits (up to 16) as a number.
    fn take(&mut self, s: &Stream, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        if self.n < k {
            self.refill(s);
        }
        self.n -= k;
        ((self.bits >> self.n) & ((1u64 << k) - 1)) as u32
    }

    /// Decode one symbol and skip the value bits after it.
    fn symbol(&mut self, s: &Stream, h: &Huff) -> Option<u8> {
        if self.n < 32 {
            self.refill(s);
        }
        let e = h.full[((self.bits >> (self.n - 10)) & 1023) as usize];
        if e != 0 {
            self.n -= (e >> 8) as u32;
            return Some(e as u8);
        }
        let sym = self.decode(h)?;
        let extra = h.extra(sym);
        if extra > 15 || self.n < extra {
            return None;
        }
        self.n -= extra;
        Some(sym)
    }

    /// Decode one Huffman code; at least 16 bits must be buffered.
    fn decode(&mut self, h: &Huff) -> Option<u8> {
        let e = h.fast[((self.bits >> (self.n - 9)) & 511) as usize];
        if e != 0 {
            self.n -= (e >> 8) as u32;
            return Some(e as u8);
        }
        let mut code = 0i32;
        for l in 1..=16u32 {
            code = (code << 1) | ((self.bits >> (self.n - l)) & 1) as i32;
            if code <= h.maxcode[l as usize] {
                self.n -= l;
                let i = h.valptr[l as usize] + code - h.mincode[l as usize];
                return h.vals.get(i as usize).copied();
            }
        }
        None
    }

    /// Real (not padding) bits left over are fewer than 8 and all ones.
    fn byte_aligned(&self) -> bool {
        if self.n < self.pad {
            return false;
        }
        let real = self.n - self.pad;
        let mask = (1u64 << real) - 1;
        real < 8 && (self.bits >> self.pad) & mask == mask
    }

    /// Load up to the next marker; false if real data comes first.
    fn reach_marker(&mut self, s: &Stream) -> bool {
        while self.marker.is_none() {
            let pad = self.pad;
            self.load(s);
            if self.pad == pad {
                return false;
            }
        }
        true
    }

    /// Continue right after a marker segment or restart marker ending before `pos`.
    fn reset_bits(&mut self, pos: usize) {
        self.pos = pos;
        self.bits = 0;
        self.n = 0;
        self.pad = 0;
        self.marker = None;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Decoded the whole picture and the end-of-image marker follows: stream length to
    /// its end.
    Ok(usize),
    /// Invalid data, detected around this stream position.
    Bad(usize),
    /// The data ran out first.
    More,
    /// The caller asked to stop.
    Stop,
}

fn extend(v: u32, t: u32) -> i32 {
    if t == 0 {
        0
    } else if v < 1 << (t - 1) {
        v as i32 - (1 << t) + 1
    } else {
        v as i32
    }
}

/// One DC value (sequential, or the first pass of a progressive picture).
fn dc_value(st: &mut St, s: &Stream, h: &Huff, c: &Comp, ci: usize, al: u32) -> Option<()> {
    if st.n < 32 {
        st.refill(s);
    }
    let t = st.decode(h)? as u32;
    if t > 11 {
        return None;
    }
    st.pred[ci] += extend(st.take(s, t), t);
    ((st.pred[ci] << al).abs() <= c.dcmax + (1 << al)).then_some(())
}

/// The AC values of one block of a sequential (baseline) scan. Encoders end a block
/// right after its last nonzero value, so a run of 16 zeros is never the last thing in
/// it; data that has one is not picture data.
fn seq_ac(st: &mut St, s: &Stream, ac: &Huff) -> Option<()> {
    let (mut k, mut zeros) = (1u32, false);
    while k < 64 {
        let rs = st.symbol(s, ac)?;
        let (r, size) = ((rs >> 4) as u32, (rs & 15) as u32);
        if size == 0 {
            match r {
                0 if !zeros => return Some(()), // end of block
                15 => {
                    zeros = true;
                    k += 16;
                    continue;
                }
                _ => return None,
            }
        }
        k += r;
        if k > 63 || size > 10 {
            return None;
        }
        zeros = false;
        k += 1;
    }
    (!zeros).then_some(())
}

/// First pass over a band of AC coefficients (progressive).
fn ac_first(st: &mut St, s: &Stream, ac: &Huff, sc: &Scan) -> Option<u64> {
    if st.eobrun > 0 {
        st.eobrun -= 1;
        return Some(0);
    }
    let (mut k, mut word) = (sc.ss, 0u64);
    while k <= sc.se {
        let rs = st.symbol(s, ac)?;
        let (r, size) = ((rs >> 4) as u32, (rs & 15) as u32);
        if size == 0 {
            if r < 15 {
                st.eobrun = (1 << r) - 1 + st.take(s, r);
                break;
            }
            k += 16;
            continue;
        }
        k += r;
        if k > sc.se || size > 14 {
            return None;
        }
        word |= 1 << k;
        k += 1;
    }
    Some(word)
}

/// Refinement pass over a band (progressive): one correction bit for each coefficient
/// already nonzero, and new coefficients of magnitude 1.
fn ac_refine(st: &mut St, s: &Stream, ac: &Huff, sc: &Scan, mut word: u64) -> Option<u64> {
    let mut k = sc.ss;
    if st.eobrun == 0 {
        while k <= sc.se {
            let rs = st.symbol(s, ac)?;
            let (mut r, size) = ((rs >> 4) as u32, (rs & 15) as u32);
            if size > 1 {
                return None;
            }
            if size == 0 && r < 15 {
                st.eobrun = (1 << r) + st.take(s, r);
                break;
            }
            while k <= sc.se {
                if word >> k & 1 == 1 {
                    st.take(s, 1);
                } else {
                    if r == 0 {
                        break;
                    }
                    r -= 1;
                }
                k += 1;
            }
            if size == 1 {
                if k > sc.se {
                    return None;
                }
                word |= 1 << k;
            }
            k += 1;
        }
    }
    if st.eobrun > 0 {
        while k <= sc.se {
            if word >> k & 1 == 1 {
                st.take(s, 1);
            }
            k += 1;
        }
        st.eobrun -= 1;
    }
    Some(word)
}

#[allow(clippy::too_many_arguments)]
fn block(
    st: &mut St,
    s: &Stream,
    w: &mut Work,
    at: (&Comp, usize),
    sc: &Scan,
    (dc, ac): (Option<&Huff>, Option<&Huff>),
    idx: usize,
    progressive: bool,
) -> Option<()> {
    if sc.ss == 0 {
        if sc.ah > 0 {
            st.take(s, 1);
            return Some(());
        }
        dc_value(st, s, dc?, at.0, at.1, sc.al)?;
        if w.track {
            w.dc[idx] = (st.pred[at.1] << sc.al) as i16;
        }
        return if progressive {
            Some(())
        } else {
            seq_ac(st, s, ac?)
        };
    }
    let old = *w.nz.get(idx)?;
    let word = if sc.ah == 0 {
        old | ac_first(st, s, ac?, sc)?
    } else {
        ac_refine(st, s, ac?, sc, old)?
    };
    if word != old {
        if w.track {
            w.log.push((idx as u32, old));
            st.log = w.log.len();
        }
        w.nz[idx] = word;
    }
    // a run of empty blocks can't go past the scan or the next restart marker
    let left = match st.ri {
        0 => sc.units - st.unit,
        ri => (sc.units - st.unit).min(ri - st.unit % ri),
    };
    (st.eobrun < left).then_some(())
}

fn unit(j: &Jpeg, sc: &Scan, t: &Tables, st: &mut St, s: &Stream, w: &mut Work) -> Option<()> {
    let f = &j.frame;
    let u = st.unit;
    let single = sc.comps.len() == 1;
    let (mut off, mut count) = (0u32, 0u32);
    for &(ci, td, ta) in &sc.comps {
        let c = &f.comps[ci];
        let huff = (t.dc[td].as_deref(), t.ac[ta].as_deref());
        let (h, v) = if single { (1, 1) } else { (c.h, c.v) };
        let (ux, uy) = if single {
            (u % c.bw, u / c.bw)
        } else {
            (u % f.mcux, u / f.mcux)
        };
        for by in 0..v {
            for bx in 0..h {
                let idx = c.base + ((uy * v + by) * c.stride + ux * h + bx) as usize;
                block(st, s, w, (c, ci), sc, huff, idx, f.progressive)?;
                if w.track && by == 0 && uy > 0 {
                    let d = w.dc[idx] as i32 - w.dc[idx - c.stride as usize] as i32;
                    off += d.unsigned_abs() * c.qdc as u32;
                    count += 1;
                }
            }
        }
    }
    if count > 0 && sc.ss == 0 && sc.ah == 0 {
        w.trail.push((st.pos, (off / (8 * count)).min(9999) as u16));
        st.trail = w.trail.len();
    }
    Some(())
}

enum Next {
    Scan,
    End(End),
}

/// Between scans: marker segments up to the next scan or the end of the image.
fn between_scans(j: &Jpeg, s: &Stream, st: &mut St) -> Next {
    loop {
        let m = match st.marker {
            Some(0) => return Next::End(End::More),
            Some(0xD9) => return Next::End(End::Ok(st.pos + 2)),
            Some(m) => m,
            None => return Next::End(End::Bad(st.pos)),
        };
        let at = st.pos;
        let (Some(a), Some(b)) = (s.get(at + 2), s.get(at + 3)) else {
            return Next::End(End::More);
        };
        let len = u16::from_be_bytes([a, b]) as usize;
        if len < 2 {
            return Next::End(End::Bad(at));
        }
        let Some(seg) = (at + 4..at + 2 + len)
            .map(|i| s.get(i))
            .collect::<Option<Vec<u8>>>()
        else {
            return Next::End(End::More);
        };
        let ok = match m {
            0xC4 => read_tables(&seg, Rc::make_mut(&mut st.tables)).is_some(),
            0xDD => be16(&seg, 0).map(|ri| st.ri = ri).is_some(),
            0xDA => match read_scan(&seg, &j.frame, &st.tables) {
                Some(sc) => {
                    st.scan = Rc::new(sc);
                    st.unit = 0;
                    st.rst = 0;
                    st.restarted = false;
                    st.eobrun = 0;
                    st.pred = [0; 4];
                    st.reset_bits(at + 2 + len);
                    return Next::Scan;
                }
                None => false,
            },
            0xDB | 0xE0..=0xEF | 0xFE => true,
            _ => false,
        };
        if !ok {
            return Next::End(End::Bad(at));
        }
        // the next marker follows straight after the segment
        let mut p = at + 2 + len;
        while s.get(p) == Some(0xFF) && s.get(p + 1) == Some(0xFF) {
            p += 1;
        }
        st.reset_bits(p);
        st.marker = match (s.get(p), s.get(p + 1)) {
            (Some(0xFF), Some(m)) => Some(m),
            (None, _) | (Some(0xFF), None) => Some(0),
            _ => return Next::End(End::Bad(p)),
        };
    }
}

/// Decode from `st` to the end of the picture. `on_unit` sees the state at every unit
/// boundary (for resuming later); decoding stops when it returns true.
fn run(
    j: &Jpeg,
    s: &Stream,
    st: &mut St,
    w: &mut Work,
    mut on_unit: impl FnMut(&St) -> bool,
) -> End {
    let fail = |st: &St| match st.marker {
        Some(0) => End::More,
        _ => End::Bad(st.pos),
    };
    loop {
        let (scan, tables) = (st.scan.clone(), st.tables.clone());
        while st.unit < scan.units {
            if st.ri > 0 && st.unit > 0 && st.unit.is_multiple_of(st.ri) && !st.restarted {
                if !st.byte_aligned() || !st.reach_marker(s) {
                    return End::Bad(st.pos);
                }
                if st.marker != Some(0xD0 + st.rst) {
                    return fail(st);
                }
                st.reset_bits(st.pos + 2);
                st.rst = (st.rst + 1) & 7;
                st.restarted = true;
                st.eobrun = 0;
                st.pred = [0; 4];
            }
            if on_unit(st) {
                return End::Stop;
            }
            if unit(j, &scan, &tables, st, s, w).is_none() || st.n < st.pad {
                return fail(st);
            }
            st.unit += 1;
            st.restarted = false;
        }
        if !st.byte_aligned() || !st.reach_marker(s) {
            return End::Bad(st.pos);
        }
        match between_scans(j, s, st) {
            Next::Scan => {}
            Next::End(e) => return e,
        }
    }
}

/// Decode the picture data in `data` (starting at the entropy-coded data).
pub(crate) fn check(j: &Jpeg, data: &[u8]) -> End {
    let mut w = Work::new(&j.frame, false);
    let s = Stream { a: data, b: &[] };
    run(j, &s, &mut j.init.clone(), &mut w, |_| false)
}

/// A sector that can't be picture data: one byte repeated, or plain text.
pub(crate) fn foreign_sector(s: &[u8]) -> bool {
    if s.iter().all(|&b| b == s[0]) {
        return true;
    }
    let text = |b: &&u8| matches!(**b, b' '..=b'~' | b'\t' | b'\r' | b'\n');
    s.iter().all(|&b| b < 0x80) && s.iter().filter(text).count() * 20 >= s.len() * 19
}

/// The first marker in `d` that this picture's data can't contain. Stops at an end
/// marker: what follows it is not part of the picture.
fn stray_marker(j: &Jpeg, d: &[u8]) -> Option<usize> {
    for i in memchr::memchr_iter(0xFF, d) {
        match d.get(i + 1) {
            Some(0x00 | 0xFF) | None => {}
            Some(0xD9) => return None,
            Some(0xD0..=0xD7) if j.init.ri > 0 || j.frame.progressive => {}
            Some(0xC4 | 0xDA | 0xDD | 0xDB | 0xFE) if j.frame.progressive => {}
            Some(_) => return Some(i),
        }
    }
    None
}

/// Quick test, without decoding, that the picture data in `data` (from the start of
/// the entropy-coded data to just past the end marker) is one piece: no marker that
/// can't occur there, restart markers in order, and no empty or text sector. Data
/// from another file almost always fails it within a few hundred bytes; the one case
/// it misses is the middle of another JPEG's picture data. Progressive JPEGs have
/// markers between their scans, so they always fail it and get decoded.
pub(crate) fn looks_whole(j: &Jpeg, data: &[u8]) -> bool {
    if j.frame.progressive {
        return false;
    }
    let body = &data[..data.len().saturating_sub(2)];
    let mut rst = 0u8;
    for i in memchr::memchr_iter(0xFF, body) {
        match body.get(i + 1) {
            Some(0x00 | 0xFF) | None => {}
            Some(&m @ 0xD0..=0xD7) => {
                if j.init.ri == 0 || m != 0xD0 + rst {
                    return false;
                }
                rst = (rst + 1) & 7;
            }
            Some(_) => return false,
        }
    }
    let first = (j.data.next_multiple_of(512) - j.data) as usize;
    body.get(first..)
        .is_none_or(|b| !b.as_chunks::<512>().0.iter().any(|s| foreign_sector(s)))
}

/// Cluster boundaries around an absolute offset.
pub(crate) trait Grid {
    /// The first boundary at or after `at`.
    fn next_boundary(&self, at: u64) -> u64;
}

/// The part of the disk a photo's pieces are looked for in.
pub(crate) struct Window<'a> {
    pub data: &'a [u8],
    /// Absolute offset of `data`.
    pub base: u64,
    pub grid: &'a dyn Grid,
    /// Whether a cluster may belong to this photo (it is not part of a file already
    /// found whole).
    pub free: &'a dyn Fn(u64) -> bool,
}

/// The search for the pieces of one photo. Positions are indexes into `win.data`.
struct Search<'a> {
    j: &'a Jpeg,
    win: &'a Window<'a>,
    /// Cluster starts that could continue the photo.
    starts: Vec<usize>,
    /// The picture data put together so far, without the piece being decoded.
    asm: Vec<u8>,
    w: Work,
    /// States to resume from, in stream order. The first is the start of the picture.
    marks: Vec<St>,
    pieces: Vec<(usize, usize)>,
    /// Joins followed so far that were not clearly right.
    weak: usize,
    spent: usize,
    budget: usize,
}

const MAX_PIECES: usize = 16;
/// Bytes of decoding a search may cost: this many times the picture data decoded before
/// the first error, within limits.
const BUDGET: (usize, usize, usize) = (64, 32 << 20, 256 << 20);
/// Resume points are kept this far apart in the stream.
const MARK_EVERY: usize = 64 << 10;
/// Joins scoring below `SURE` are followed at once, above `LIMIT` never. 1 = the blocks
/// after the join match the row above as well as those before it.
const SURE: f32 = 1.8;
const LIMIT: f32 = 6.0;
/// More weak joins than this in one photo and it is made up, not found.
const MAX_WEAK: usize = 1;

/// A possible join: the current piece ends at `cut`, the next one starts at `start`.
struct Join {
    score: f32,
    cut: usize,
    start: usize,
}

fn median(v: impl Iterator<Item = u16>) -> Option<f32> {
    let mut v: Vec<u16> = v.collect();
    if v.len() < 6 {
        return None;
    }
    let m = v.len() / 2;
    Some(*v.select_nth_unstable(m).1 as f32)
}

fn add_mark(marks: &mut Vec<St>, u: &St) {
    if u.marker.is_none() && marks.last().is_none_or(|m| u.pos >= m.pos + MARK_EVERY) {
        marks.push(u.clone());
    }
}

impl Search<'_> {
    fn cluster(&self, i: usize) -> usize {
        let a = self.win.base + i as u64;
        (self.win.grid.next_boundary(a + 1) - a) as usize
    }

    /// Forget resume points past stream position `len`.
    fn trim_marks(&mut self, len: usize) {
        while self.marks.len() > 1 && self.marks.last().is_some_and(|m| m.pos + 2 > len) {
            self.marks.pop();
        }
    }

    /// The decoder at the last unit that ends inside `asm`.
    fn seek(&mut self) -> St {
        let len = self.asm.len();
        self.trim_marks(len);
        let mut st = self.marks[self.marks.len() - 1].clone();
        self.w.restore(&st);
        let mut best = st.clone();
        let from = st.pos;
        let s = Stream {
            a: &self.asm,
            b: &[],
        };
        let marks = &mut self.marks;
        run(self.j, &s, &mut st, &mut self.w, |u| {
            if u.marker.is_none() && u.pos + 2 <= len {
                best = u.clone();
                add_mark(marks, u);
            }
            false
        });
        self.spent += st.pos.saturating_sub(from);
        self.w.restore(&best);
        best
    }

    /// How well the picture continues after stream position `pos`: the typical distance
    /// to the row above in the units after it, against the two rows before it. None when
    /// this scan has no DC values or there is too little to compare.
    fn score(&self, from: usize, pos: usize, end: usize, row: usize) -> Option<f32> {
        let t = &self.w.trail;
        let after = t
            .get(from..)?
            .iter()
            .filter(|u| u.0 > pos + 8)
            .take_while(|u| u.0 <= end)
            .take(row);
        let before = &t[from.saturating_sub(2 * row)..from];
        let a = median(after.map(|u| u.1))?;
        let b = median(before.iter().map(|u| u.1))?;
        Some((a + 2.0) / (b + 2.0))
    }

    fn row(&self, sc: &Scan) -> usize {
        match sc.comps[..] {
            [(ci, ..)] => self.j.frame.comps[ci].bw as usize,
            _ => self.j.frame.mcux as usize,
        }
    }

    /// Whether an earlier piece of the photo holds this place.
    fn used(&self, i: usize) -> bool {
        self.pieces.iter().any(|p| (p.0..p.1).contains(&i))
    }

    /// Where the piece from `at` may end, likeliest first, after decoding it failed
    /// at `bad`.
    fn cuts(&self, at: usize, bad: usize, row: Option<usize>) -> Vec<usize> {
        let mut bounds = Vec::new();
        let mut b = at + self.cluster(at);
        let mut foreign = None;
        while b <= bad && b < self.win.data.len() {
            bounds.push(b);
            if self.used(b) {
                foreign = Some(b);
                break;
            }
            let e = (b + self.cluster(b)).min(self.win.data.len());
            let c = &self.win.data[b..e];
            if stray_marker(self.j, c).is_some()
                || c.chunks(512).any(|s| s.len() == 512 && foreign_sector(s))
            {
                foreign = Some(b);
                break;
            }
            b = e;
        }
        let mut spikes: Vec<(f32, usize)> = Vec::new();
        if let Some(row) = row {
            for &b in &bounds {
                let p = self.asm.len() + b - at;
                let from = self.w.trail.partition_point(|u| u.0 <= p);
                let end = p + self.cluster(b);
                if let Some(x) = self.score(from, p, end, row).filter(|&x| x > 2.0) {
                    spikes.push((x, b));
                }
            }
            spikes.sort_by(|a, b| b.0.total_cmp(&a.0));
        }
        let mut order: Vec<usize> = Vec::new();
        order.extend(spikes.iter().take(1).filter(|s| s.0 > 4.0).map(|s| s.1));
        order.extend(foreign);
        order.extend(bounds.iter().rev().take(2));
        order.extend(spikes.iter().take(4).map(|s| s.1));
        order.extend(bounds.iter().rev().take(10));
        let mut out: Vec<usize> = Vec::new();
        for c in order {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    /// The best next pieces for the photo as assembled in `asm`, which ends at `cut`.
    fn joins(&mut self, at: usize, cut: usize) -> Vec<Join> {
        let st0 = self.seek();
        let len = self.asm.len();
        let dc = st0.scan.ss == 0 && st0.scan.ah == 0;
        let row = self.row(&st0.scan);
        let mut found = Vec::new();
        for k in 0..self.starts.len() {
            let start = self.starts[k];
            if (at..=cut).contains(&start) || self.used(start) {
                continue;
            }
            let cluster = self.cluster(start);
            let want = if dc { cluster.min(8192) } else { 64 << 10 };
            let s = Stream {
                a: &self.asm,
                b: &self.win.data[start..],
            };
            let mut st = st0.clone();
            let r = run(self.j, &s, &mut st, &mut self.w, |u| u.pos >= len + want);
            self.spent += st.pos.saturating_sub(st0.pos);
            let reach = st.pos.saturating_sub(len);
            let whole = matches!(r, End::Ok(_));
            let mut score = None;
            if whole || reach >= cluster.min(want) {
                score = match self.score(st0.trail, len, len + want, row) {
                    Some(x) => Some(x),
                    None if whole => Some(1.0),
                    // nothing to compare: rank by how far it decodes
                    None => Some(5.0 - 4.0 * (reach.min(want) as f32 / want as f32)),
                };
            }
            self.w.restore(&st0);
            if let Some(score) = score.filter(|&x| x < LIMIT) {
                found.push(Join { score, cut, start });
            }
            if self.spent > self.budget {
                break;
            }
        }
        found.sort_by(|a, b| a.score.total_cmp(&b.score));
        found.truncate(4);
        found
    }

    /// Follow a join from the piece that starts at `at`. On failure `asm` and `pieces`
    /// are as they were.
    fn follow(&mut self, at: usize, j: &Join) -> bool {
        let len = self.asm.len();
        self.asm.extend_from_slice(&self.win.data[at..j.cut]);
        self.pieces.push((at, j.cut));
        let weak = (j.score >= SURE) as usize;
        self.weak += weak;
        let ok = self.weak <= MAX_WEAK && self.solve(j.start);
        if !ok {
            self.weak -= weak;
            // resume points past the cut belong to the piece that didn't fit
            self.trim_marks(self.asm.len());
            self.pieces.pop();
            self.asm.truncate(len);
        }
        ok
    }

    /// Find the rest of the photo, the next piece of which starts at `at`.
    fn solve(&mut self, at: usize) -> bool {
        if self.pieces.len() >= MAX_PIECES || self.spent > self.budget {
            return false;
        }
        let mut st = self.seek();
        let from = st.pos;
        let len = self.asm.len();
        let s = Stream {
            a: &self.asm,
            b: &self.win.data[at..],
        };
        let marks = &mut self.marks;
        let r = run(self.j, &s, &mut st, &mut self.w, |u| {
            add_mark(marks, u);
            false
        });
        self.spent += st.pos.saturating_sub(from);
        let bad = match r {
            End::Ok(n)
                if n > len
                    && !self
                        .pieces
                        .iter()
                        .any(|p| (at..at + n - len).contains(&p.0)) =>
            {
                self.pieces.push((at, at + n - len));
                return true;
            }
            End::Bad(x) => at + x.saturating_sub(len),
            _ => self.win.data.len(),
        };
        let dc = st.scan.ss == 0 && st.scan.ah == 0;
        let row = dc.then(|| self.row(&st.scan));
        let mut unsure: Vec<Join> = Vec::new();
        for cut in self.cuts(at, bad, row) {
            self.asm.extend_from_slice(&self.win.data[at..cut]);
            let joins = self.joins(at, cut);
            self.asm.truncate(len);
            for j in joins {
                if j.score < SURE {
                    if self.follow(at, &j) {
                        return true;
                    }
                } else {
                    unsure.push(j);
                }
            }
            if self.spent > self.budget {
                return false;
            }
        }
        unsure.sort_by(|a, b| a.score.total_cmp(&b.score));
        unsure.iter().take(6).any(|j| self.follow(at, j))
    }
}

/// Put the JPEG at `start` back together from its pieces in `win`. Returns them as
/// absolute (offset, length), the first one starting at `start`.
pub(crate) fn rebuild(j: &Jpeg, start: u64, win: &Window) -> Option<Vec<(u64, u64)>> {
    let first = j.data.checked_sub(win.base)? as usize;
    let bad = match check(j, win.data.get(first..)?) {
        End::Bad(x) => x,
        _ => win.data.len() - first,
    };
    let mut starts = Vec::new();
    let mut a = win.grid.next_boundary(win.base);
    while a < win.base + win.data.len() as u64 {
        let next = win.grid.next_boundary(a + 1);
        let i = (a - win.base) as usize;
        let c = &win.data[i..win.data.len().min((next - win.base) as usize)];
        let head = &c[..c.len().min(512)];
        if (win.free)(a)
            && !foreign_sector(head)
            && !super::SIGS
                .iter()
                .any(|s| s.magic.len() > 2 && s.matches(head))
            && stray_marker(j, &c[..c.len().min(8192)]).is_none()
        {
            starts.push(i);
        }
        a = next;
    }
    let mut s = Search {
        j,
        win,
        starts,
        asm: Vec::new(),
        w: Work::new(&j.frame, true),
        marks: vec![j.init.clone()],
        pieces: Vec::new(),
        weak: 0,
        spent: 0,
        budget: bad.saturating_mul(BUDGET.0).clamp(BUDGET.1, BUDGET.2),
    };
    if !s.solve(first) {
        return None;
    }
    // files are not stored in crumbs: many one-cluster pieces are chance matches
    let crumbs = s.pieces[1..s.pieces.len().max(2) - 1]
        .iter()
        .filter(|p| p.1 - p.0 <= s.cluster(p.0))
        .count();
    if crumbs > 1 && crumbs * 3 > s.pieces.len() {
        return None;
    }
    let abs = |i: usize| win.base + i as u64;
    let mut out: Vec<(u64, u64)> = s
        .pieces
        .iter()
        .map(|&(a, b)| (abs(a), (b - a) as u64))
        .collect();
    out[0] = (start, abs(s.pieces[0].1) - start);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;

    fn noise(w: u32, h: u32) -> Vec<u8> {
        let mut x = 1u64;
        (0..w * h * 3)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                ((i % 251) as u8).wrapping_add((x >> 58) as u8)
            })
            .collect()
    }

    fn encode(progressive: bool, restart: u16) -> Vec<u8> {
        let (w, h) = (480u16, 360u16);
        let mut out = Vec::new();
        let mut e = jpeg_encoder::Encoder::new(&mut out, 90);
        e.set_progressive(progressive);
        if restart > 0 {
            e.set_restart_interval(restart);
        }
        e.encode(
            &noise(w as u32, h as u32),
            w,
            h,
            jpeg_encoder::ColorType::Rgb,
        )
        .unwrap();
        out
    }

    fn parsed(p: &[u8]) -> Jpeg {
        let src = MemSource(p.to_vec());
        parse(&mut Reader::new(&src), 0, p.len() as u64).expect("jpeg")
    }

    fn kinds() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("baseline", encode(false, 0)),
            ("restart", encode(false, 3)),
            ("progressive", encode(true, 0)),
            ("progressive+restart", encode(true, 5)),
            // made with libjpeg (Pillow): refinement scans, 4:2:0 sampling
            (
                "libjpeg progressive",
                include_bytes!("../../tests/fixtures/progressive.jpg").to_vec(),
            ),
            (
                "libjpeg 4:2:0 restart",
                include_bytes!("../../tests/fixtures/baseline-420-restart.jpg").to_vec(),
            ),
        ]
    }

    /// SOF type, restart interval, scans and refinement scans (Ah > 0).
    fn layout(p: &[u8]) -> (u8, u32, usize, usize) {
        let (mut sof, mut ri, mut scans, mut refine) = (0, 0, 0, 0);
        let mut i = 2;
        while i + 4 < p.len() && p[i] == 0xFF {
            let m = p[i + 1];
            let len = u16::from_be_bytes([p[i + 2], p[i + 3]]) as usize;
            match m {
                0xC0..=0xC2 => sof = m,
                0xDD => ri = u16::from_be_bytes([p[i + 4], p[i + 5]]) as u32,
                0xDA => {
                    scans += 1;
                    let ns = p[i + 4] as usize;
                    if p[i + 4 + 1 + 2 * ns + 2] >> 4 > 0 {
                        refine += 1;
                    }
                    // skip the scan data to the next marker
                    let mut q = i + 2 + len;
                    while q + 1 < p.len()
                        && (p[q] != 0xFF || matches!(p[q + 1], 0x00 | 0xD0..=0xD7))
                    {
                        q += 1;
                    }
                    i = q;
                    continue;
                }
                0xD9 => break,
                _ => {}
            }
            i += 2 + len;
        }
        (sof, ri, scans, refine)
    }

    #[test]
    fn test_files_use_what_they_test() {
        let k = kinds();
        assert_eq!(layout(&k[0].1), (0xC0, 0, 1, 0));
        assert_eq!(layout(&k[1].1).1, 3);
        let (sof, _, scans, _) = layout(&k[2].1);
        assert!(sof == 0xC2 && scans > 4);
        assert_eq!(layout(&k[3].1).1, 5);
        let (sof, ri, scans, refine) = layout(&k[4].1);
        assert!(
            sof == 0xC2 && ri > 0 && scans > 4 && refine > 0,
            "{sof:x} {ri} {scans} {refine}"
        );
        let (sof, ri, _, _) = layout(&k[5].1);
        assert!(sof == 0xC0 && ri > 0);
    }

    #[test]
    fn intact_decodes_to_its_end() {
        for (kind, p) in kinds() {
            let j = parsed(&p);
            let d = j.data as usize;
            assert_eq!(check(&j, &p[d..]), End::Ok(p.len() - d), "{kind}");
            assert_eq!(
                check(&j, &p[d..p.len() - 100]),
                End::More,
                "{kind} cut short"
            );
            let mut q = p.clone();
            q.extend_from_slice(&[0xAB; 64]);
            assert_eq!(check(&j, &q[d..]), End::Ok(p.len() - d), "{kind} + junk");
        }
    }

    #[test]
    fn garbage_is_caught_soon() {
        for (kind, p) in kinds() {
            let j = parsed(&p);
            let d = j.data as usize;
            let mut q = p.clone();
            let at = d + 20_000;
            let mut x = 99u64;
            for b in &mut q[at..at + 4096] {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = (x >> 30) as u8;
            }
            match check(&j, &q[d..]) {
                End::Bad(e) => assert!(
                    e >= at - d && e < at - d + 4096,
                    "{kind}: found at {e}, garbage at {}",
                    at - d
                ),
                r => panic!("{kind}: not caught: {r:?}"),
            }
        }
    }

    #[test]
    #[ignore]
    fn decode_speed() {
        for (kind, p) in kinds() {
            let j = parsed(&p);
            let d = j.data as usize;
            let t = std::time::Instant::now();
            let n = 200;
            for _ in 0..n {
                assert!(matches!(check(&j, &p[d..]), End::Ok(_)));
            }
            let mib = (p.len() * n) as f64 / (1 << 20) as f64;
            println!("{kind}: {:.0} MiB/s", mib / t.elapsed().as_secs_f64());
        }
    }
}
