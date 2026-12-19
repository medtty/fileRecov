//! JPEG check and fragmented-photo rebuilding.
//!
//! A deleted photo whose clusters were not one run carves as a single piece that runs
//! into other data at some point. Decoding the Huffman-coded picture data (only the
//! codes, no pixels) shows where: garbage gives an invalid code, a wrong restart marker,
//! a stray marker or the wrong number of blocks, usually within a few hundred bytes.
//! Baseline and progressive JPEGs are both decoded; progressive refinement scans need
//! to know which coefficients are already nonzero, so that is tracked per block.
//!
//! To rebuild a photo stored in pieces, the first piece is cut at a cluster boundary
//! shortly before the error and the next piece is looked for at the cluster boundaries
//! after it: a start is followed further when the picture decodes on from it for at
//! least a cluster, and the search goes on from that piece's own error (with
//! backtracking). A rebuild is kept only if the whole picture decodes and ends exactly
//! at its end marker. With two pieces this is the bifragment gap carving of Garfinkel
//! (2007); more pieces follow the same idea, like the sequential hypothesis testing of
//! Pal, Sencar and Memon (2008).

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
    /// DC of the first component's last block (for locating hidden joins).
    pred: i32,
    scan: Rc<Scan>,
    tables: Rc<Tables>,
    /// Progressive: which of the 64 coefficients of each block are nonzero so far.
    nz: Option<Rc<Vec<u64>>>,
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

fn read_frame(seg: &[u8], progressive: bool) -> Option<Frame> {
    let (y, x, n) = (be16(seg, 1)?, be16(seg, 3)?, *seg.get(5)? as usize);
    if seg[0] != 8 || x == 0 || y == 0 || n == 0 || seg.len() < 6 + 3 * n {
        return None;
    }
    let raw: Vec<(u8, u32, u32)> = (0..n)
        .map(|i| {
            let c = &seg[6 + 3 * i..];
            (c[0], (c[1] >> 4) as u32, (c[1] & 15) as u32)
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
        .map(|(id, h, v)| {
            let c = Comp {
                id,
                h,
                v,
                bw: (x * h).div_ceil(8 * hmax),
                bh: (y * v).div_ceil(8 * vmax),
                base,
                stride: mcux * h,
            };
            base += (mcux * h * mcuy * v) as usize;
            c
        })
        .collect();
    // the coefficient map of a huge progressive picture would not fit sensibly
    if progressive && base > 8 << 20 {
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
            0xC0..=0xC2 => frame = Some(read_frame(&seg, m == 0xC2)?),
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xC4 => read_tables(&seg, &mut tables)?,
            0xDD => ri = be16(&seg, 0)?,
            0xDA => {
                let frame = frame?;
                let scan = read_scan(&seg, &frame, &tables)?;
                let nz = frame.progressive.then(|| Rc::new(vec![0u64; frame.blocks]));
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
                        pred: 0,
                        scan: Rc::new(scan),
                        tables: Rc::new(tables),
                        nz,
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

    fn table(&self, dc: bool, i: usize) -> Option<Rc<Huff>> {
        if dc {
            self.tables.dc[i].clone()
        } else {
            self.tables.ac[i].clone()
        }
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

/// One block of a sequential (baseline) scan.
fn seq_block(st: &mut St, s: &Stream, dc: &Huff, ac: &Huff, track: bool) -> Option<()> {
    if track {
        if st.n < 32 {
            st.refill(s);
        }
        let t = st.decode(dc)? as u32;
        if t > 11 {
            return None;
        }
        st.pred += extend(st.take(s, t), t);
    } else if st.symbol(s, dc)? > 11 {
        return None;
    }
    let mut k = 1u32;
    while k < 64 {
        let rs = st.symbol(s, ac)?;
        let (r, size) = ((rs >> 4) as u32, (rs & 15) as u32);
        if size == 0 {
            if r != 15 {
                break; // end of block
            }
            k += 16;
            continue;
        }
        k += r;
        if k > 63 || size > 10 {
            return None;
        }
        k += 1;
    }
    (k <= 64).then_some(())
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

fn block(j: &Jpeg, st: &mut St, s: &Stream, part: (usize, usize, usize), idx: usize) -> Option<()> {
    let (ci, td, ta) = part;
    let sc = st.scan.clone();
    if !j.frame.progressive {
        let (dc, ac) = (st.table(true, td)?, st.table(false, ta)?);
        return seq_block(st, s, &dc, &ac, ci == 0);
    }
    if sc.ss == 0 {
        if sc.ah == 0 {
            let dc = st.table(true, td)?;
            if st.symbol(s, &dc)? > 11 {
                return None;
            }
        } else {
            st.take(s, 1);
        }
        return Some(());
    }
    let ac = st.table(false, ta)?;
    let old = st.nz.as_ref()?.get(idx).copied()?;
    let word = if sc.ah == 0 {
        old | ac_first(st, s, &ac, &sc)?
    } else {
        ac_refine(st, s, &ac, &sc, old)?
    };
    if word != old {
        Rc::make_mut(st.nz.as_mut()?)[idx] = word;
    }
    Some(())
}

fn unit(j: &Jpeg, st: &mut St, s: &Stream) -> Option<()> {
    let sc = st.scan.clone();
    let f = &j.frame;
    let u = st.unit;
    if let [part] = sc.comps[..] {
        let c = &f.comps[part.0];
        let idx = c.base + ((u / c.bw) * c.stride + u % c.bw) as usize;
        return block(j, st, s, part, idx);
    }
    let (mx, my) = (u % f.mcux, u / f.mcux);
    for &part in &sc.comps {
        let c = &f.comps[part.0];
        for by in 0..c.v {
            for bx in 0..c.h {
                let idx = c.base + ((my * c.v + by) * c.stride + mx * c.h + bx) as usize;
                block(j, st, s, part, idx)?;
            }
        }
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
                    st.pred = 0;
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
/// boundary (for resuming later).
fn run(j: &Jpeg, s: &Stream, st: &mut St, mut on_unit: impl FnMut(&St)) -> End {
    let fail = |st: &St| match st.marker {
        Some(0) => End::More,
        _ => End::Bad(st.pos),
    };
    loop {
        if st.unit == st.scan.units {
            if !st.byte_aligned() || !st.reach_marker(s) {
                return End::Bad(st.pos);
            }
            match between_scans(j, s, st) {
                Next::Scan => continue,
                Next::End(e) => return e,
            }
        }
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
            st.pred = 0;
        }
        on_unit(st);
        if unit(j, st, s).is_none() || st.n < st.pad {
            return fail(st);
        }
        st.unit += 1;
        st.restarted = false;
    }
}

/// Decode the picture data in `data` (starting at the entropy-coded data).
pub(crate) fn check(j: &Jpeg, data: &[u8]) -> End {
    run(j, &Stream { a: data, b: &[] }, &mut j.init.clone(), |_| {})
}

/// Quick test, without decoding, that the picture data in `data` (from the start of
/// the entropy-coded data to just past the end marker) is one piece: no marker that
/// can't occur there, restart markers in order, and no empty (all-zero) sector. Data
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
    body.get(first..).is_none_or(|b| {
        b.as_chunks::<512>()
            .0
            .iter()
            .all(|s| s.iter().any(|&x| x != 0))
    })
}

/// Where in `data` a join to another JPEG's picture data probably is, when `data`
/// decodes without errors but has the wrong number of blocks. Such data decodes with
/// the same tables, but its brightness (DC) values no longer match the row above: the
/// join is where that mismatch jumps up and stays.
pub(crate) fn hidden_join(j: &Jpeg, data: &[u8]) -> Option<usize> {
    if j.frame.progressive || j.init.scan.comps.first()?.0 != 0 {
        return None;
    }
    let w = if j.init.scan.comps.len() == 1 {
        j.frame.comps[0].bw
    } else {
        j.frame.mcux
    } as usize;
    let mut at: Vec<(usize, i32)> = Vec::new();
    let mut st = j.init.clone();
    run(j, &Stream { a: data, b: &[] }, &mut st, |u| {
        if u.unit as usize == at.len() {
            at.push((u.pos, u.pred));
        }
    });
    if at.len() < 4 * w || w == 0 {
        return None;
    }
    let jump: Vec<i64> = (w..at.len())
        .map(|i| (at[i].1 - at[i - w].1).unsigned_abs() as i64)
        .collect();
    // compare the mean jump over a row before and after each point
    let mut pre: Vec<i64> = vec![0; jump.len() + 1];
    for (i, v) in jump.iter().enumerate() {
        pre[i + 1] = pre[i] + v;
    }
    let mut best = (0i64, 0usize);
    for i in w..jump.len().saturating_sub(w) {
        let before = pre[i] - pre[i - w];
        let after = pre[i + w] - pre[i];
        if after - 3 * before > best.0 {
            best = (after - 3 * before, i);
        }
    }
    (best.0 > 0).then(|| at[best.1 + w].0)
}

/// Cluster boundaries around an absolute offset.
pub(crate) trait Grid {
    /// The first boundary at or after `at`.
    fn next_boundary(&self, at: u64) -> u64;
    /// The last boundary at or before `at`.
    fn prev_boundary(&self, at: u64) -> u64;
}

/// The search for the pieces of one photo.
struct Search<'a> {
    j: &'a Jpeg,
    data: &'a [u8],
    grid: &'a dyn Grid,
    spent: usize,
    budget: usize,
}

const MAX_PIECES: usize = 8;
/// Cluster boundaries tried as the start of the next piece.
const MAX_STARTS: usize = 4096;
/// Bytes of decoding a dead end may cost: this many times what decoded before the
/// first error, within limits.
const BUDGET: (usize, usize, usize) = (24, 4 << 20, 160 << 20);
/// Resume points are kept this far apart in the stream.
const MARK_EVERY: usize = 256 << 10;

fn add_mark(marks: &mut Vec<St>, u: &St) {
    if u.marker.is_none() && marks.last().is_none_or(|m| u.pos >= m.pos + MARK_EVERY) {
        marks.push(u.clone());
    }
}

impl Search<'_> {
    fn abs(&self, i: usize) -> u64 {
        self.j.data + i as u64
    }
    fn idx(&self, a: u64) -> usize {
        (a - self.j.data) as usize
    }

    /// Decoder state at the last unit boundary inside `joined`.
    fn resume(&mut self, joined: &[u8], marks: &[St]) -> St {
        let fits = |m: &St| m.marker.is_none() && m.pos + 2 <= joined.len();
        let mut st = marks
            .iter()
            .rev()
            .find(|m| fits(m))
            .cloned()
            .unwrap_or_else(|| self.j.init.clone());
        let mut best = st.clone();
        let from = st.pos;
        run(self.j, &Stream { a: joined, b: &[] }, &mut st, |u| {
            if fits(u) {
                best = u.clone();
            }
        });
        self.spent += st.pos.saturating_sub(from);
        best
    }

    /// Pieces from `cur` on, given the assembled bytes before it (`prefix`), the
    /// earlier pieces, and where decoding the current piece failed (`bad`).
    fn search(
        &mut self,
        prefix: &[u8],
        pieces: &[(usize, usize)],
        cur: usize,
        bad: usize,
        marks: &[St],
    ) -> Option<Vec<(usize, usize)>> {
        if pieces.len() + 1 >= MAX_PIECES {
            return None;
        }
        let mut cuts = Vec::new();
        let mut b = self.grid.prev_boundary(self.abs(bad.min(self.data.len())));
        while b > self.abs(cur) && cuts.len() < 8 {
            cuts.push(self.idx(b));
            b = self.grid.prev_boundary(b - 1);
        }
        for cut in cuts {
            let mut joined = prefix.to_vec();
            joined.extend_from_slice(&self.data[cur..cut]);
            let st0 = self.resume(&joined, marks);
            let mut done = pieces.to_vec();
            done.push((cur, cut));
            // every start is tried first for a piece that ends the photo; starts that
            // decode on for a while but fail later are followed afterwards
            let mut later: Vec<(usize, usize, Vec<St>)> = Vec::new();
            let mut tried = 0;
            let mut next = self.grid.next_boundary(self.abs(cut) + 1);
            while self.idx(next) < self.data.len() && tried < MAX_STARTS {
                let i2 = self.idx(next);
                let cluster = (self.grid.next_boundary(next + 1) - next) as usize;
                next += cluster as u64;
                let head = &self.data[i2..(i2 + 512).min(self.data.len())];
                if head.iter().all(|&x| x == 0) || head.starts_with(&[0xFF, 0xD8, 0xFF]) {
                    continue; // empty space or another file's start
                }
                tried += 1;
                let s = Stream {
                    a: &joined,
                    b: &self.data[i2..],
                };
                let mut st = st0.clone();
                let mut new_marks = Vec::new();
                let r = run(self.j, &s, &mut st, |u| {
                    if u.pos > joined.len() {
                        add_mark(&mut new_marks, u)
                    }
                });
                self.spent += st.pos.saturating_sub(st0.pos);
                match r {
                    End::Ok(n) => {
                        done.push((i2, i2 + n - joined.len()));
                        return Some(done);
                    }
                    End::Bad(x) if x >= joined.len() + cluster && later.len() < 8 => {
                        later.push((i2, i2 + (x - joined.len()), new_marks));
                    }
                    _ => {}
                }
                if self.spent > self.budget {
                    return None;
                }
            }
            for (i2, bad2, new_marks) in later {
                let mut m2: Vec<St> = marks
                    .iter()
                    .filter(|m| m.pos + 2 <= joined.len())
                    .cloned()
                    .collect();
                m2.extend(new_marks);
                if let Some(p) = self.search(&joined, &done, i2, bad2, &m2) {
                    return Some(p);
                }
                if self.spent > self.budget {
                    return None;
                }
            }
        }
        None
    }
}

/// Look for the pieces of the JPEG at `start`. `data` holds the disk from `j.data` on;
/// decoding it straight through failed at `bad`. Returns the pieces as absolute
/// (offset, length), the first one starting at `start`.
pub(crate) fn rebuild(
    j: &Jpeg,
    start: u64,
    data: &[u8],
    bad: usize,
    grid: &dyn Grid,
) -> Option<Vec<(u64, u64)>> {
    let bad = bad.min(data.len());
    let mut marks = Vec::new();
    let mut st = j.init.clone();
    run(
        j,
        &Stream {
            a: &data[..bad],
            b: &[],
        },
        &mut st,
        |u| add_mark(&mut marks, u),
    );
    let mut s = Search {
        j,
        data,
        grid,
        spent: st.pos,
        budget: (bad * BUDGET.0).clamp(BUDGET.1, BUDGET.2),
    };
    let pieces = s.search(&[], &[], 0, bad, &marks)?;
    Some(
        pieces
            .iter()
            .enumerate()
            .map(|(k, &(a, b))| {
                if k == 0 {
                    (start, j.data + b as u64 - start)
                } else {
                    (j.data + a as u64, (b - a) as u64)
                }
            })
            .collect(),
    )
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
