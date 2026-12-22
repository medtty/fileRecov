//! NTFS compressed files. The data is split into units of (usually) 16 clusters, each
//! compressed on its own with LZNT1. A unit that got smaller takes fewer clusters, and
//! the run list has a hole for the rest; a unit without a hole is stored as it is, and
//! one that is all hole is all zeros.

use super::Run;
use crate::device::{read_tolerant, Source};

/// A compressed file's runs, holes included, and the size of a compression unit in bytes.
#[derive(Clone, Debug)]
pub struct Packed {
    pub runs: Vec<Run>,
    pub unit: u64,
    /// Where each run starts in the (padded) file.
    starts: Vec<u64>,
}

impl Packed {
    pub fn new(runs: Vec<Run>, unit: u64) -> Packed {
        let mut at = 0u64;
        let starts = runs
            .iter()
            .map(|r| {
                let s = at;
                at = at.saturating_add(r.len);
                s
            })
            .collect();
        Packed { runs, unit, starts }
    }

    /// The same file with its runs moved by `by` bytes (volume to disk offsets).
    pub fn moved(&self, by: u64) -> Packed {
        let mut p = self.clone();
        for r in &mut p.runs {
            r.off = r.off.map(|o| o + by);
        }
        p
    }

    /// Fill `buf` with the unpacked file from offset `off`. Returns unreadable bytes.
    pub fn read_at(&self, src: &dyn Source, off: u64, buf: &mut [u8]) -> u64 {
        let (mut done, mut bad) = (0usize, 0u64);
        while done < buf.len() {
            let at = off + done as u64;
            let (data, b) = self.unit_at(src, at / self.unit * self.unit);
            bad += b;
            let skip = (at % self.unit) as usize;
            let n = (data.len() - skip).min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&data[skip..skip + n]);
            done += n;
        }
        bad
    }

    fn unit_at(&self, src: &dyn Source, from: u64) -> (Vec<u8>, u64) {
        let end = from + self.unit;
        let mut raw = Vec::with_capacity(self.unit as usize);
        let mut bad = 0u64;
        let first = self.starts.partition_point(|&s| s <= from).max(1) - 1;
        for (r, &s) in self.runs.iter().zip(&self.starts).skip(first) {
            if s >= end {
                break;
            }
            let (a, b) = (s.max(from), (s + r.len).min(end));
            if let (Some(o), true) = (r.off, a < b) {
                let k = raw.len();
                raw.resize(k + (b - a) as usize, 0);
                bad += read_tolerant(src, o + a - s, &mut raw[k..]).1 as u64;
            }
        }
        if raw.len() as u64 == self.unit {
            return (raw, bad);
        }
        let mut out = unpack(&raw, self.unit as usize);
        out.resize(self.unit as usize, 0);
        (out, bad)
    }
}

/// Undo LZNT1, up to `max` bytes. Stops at the end mark or where the data is damaged.
pub fn unpack(d: &[u8], max: usize) -> Vec<u8> {
    const CHUNK: usize = 4096;
    let mut out: Vec<u8> = Vec::with_capacity(max);
    let mut p = 0;
    while p + 2 <= d.len() && out.len() < max {
        let h = u16::from_le_bytes([d[p], d[p + 1]]);
        if h == 0 {
            break;
        }
        let end = p + 3 + (h & 0xFFF) as usize;
        let Some(body) = d.get(p + 2..end) else { break };
        // every chunk stands for 4 KiB, whatever its own data adds up to
        let start = out.len();
        if h & 0x8000 == 0 {
            out.extend_from_slice(body);
        } else {
            unpack_chunk(body, &mut out, start);
        }
        out.resize(start + CHUNK, 0);
        p = end;
    }
    out.resize(out.len().min(max), 0);
    out
}

fn unpack_chunk(b: &[u8], out: &mut Vec<u8>, start: usize) {
    let mut i = 0;
    while i < b.len() {
        let flags = b[i];
        i += 1;
        for bit in 0..8 {
            if i >= b.len() || out.len() - start >= 4096 {
                return;
            }
            if flags >> bit & 1 == 0 {
                out.push(b[i]);
                i += 1;
                continue;
            }
            let Some(&hi) = b.get(i + 1) else { return };
            let t = u16::from_le_bytes([b[i], hi]) as usize;
            i += 2;
            // the further into the chunk, the more bits the distance takes
            let at = out.len() - start;
            let mut len_bits = 12;
            while len_bits > 4 && at > 1 << (16 - len_bits) {
                len_bits -= 1;
            }
            let (dist, len) = ((t >> len_bits) + 1, (t & ((1 << len_bits) - 1)) + 3);
            if dist > at {
                return;
            }
            for _ in 0..len {
                out.push(out[out.len() - dist]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;

    /// The example from the LZNT1 specification ([MS-XCA] 3.2).
    #[test]
    fn unpacks_the_example_of_the_specification() {
        let packed = [
            0x38, 0xb0, 0x88, 0x46, 0x23, 0x20, 0x00, 0x20, 0x47, 0x20, 0x41, 0x00, 0x10, 0xa2,
            0x47, 0x01, 0xa0, 0x45, 0x20, 0x44, 0x00, 0x08, 0x45, 0x01, 0x50, 0x79, 0x00, 0xc0,
            0x45, 0x20, 0x05, 0x24, 0x13, 0x88, 0x05, 0xb4, 0x02, 0x4a, 0x44, 0xef, 0x03, 0x58,
            0x02, 0x8c, 0x09, 0x16, 0x01, 0x48, 0x45, 0x00, 0xbe, 0x00, 0x9e, 0x00, 0x04, 0x01,
            0x18, 0x90, 0x00,
        ];
        let text = b"F# F# G A A G F# E D D E F# F# E E F# F# G A A G F# E D D E F# E D D E E \
                     F# D E F# G F# D E F# G F# E D E A F# F# G A A G F# E D D E F# E D D\0";
        assert_eq!(&unpack(&packed, 65536)[..text.len()], text);
    }

    #[test]
    fn units_packed_plain_and_empty() {
        // three units of 8 KiB: packed in one 4 KiB cluster, stored as it is, a hole
        let mut disk = vec![0u8; 16384];
        // 'A', then copy 4095 bytes from one byte back
        disk[4096..4102].copy_from_slice(&[0x03, 0xB0, 0x02, b'A', 0xFC, 0x0F]);
        for (i, b) in disk[8192..].iter_mut().enumerate() {
            *b = i as u8;
        }
        let run = |off, len| Run { off, len };
        let p = Packed::new(
            vec![
                run(Some(4096), 4096),
                run(None, 4096),
                run(Some(8192), 8192),
                run(None, 8192),
            ],
            8192,
        );
        let src = MemSource(disk.clone());
        let mut all = vec![1u8; 24576];
        p.read_at(&src, 0, &mut all);
        assert!(all[..4096].iter().all(|&b| b == b'A'));
        assert!(all[4096..8192].iter().all(|&b| b == 0));
        assert_eq!(all[8192..16384], disk[8192..16384]);
        assert!(all[16384..].iter().all(|&b| b == 0));
        let mut part = vec![0u8; 5000];
        p.read_at(&src, 6000, &mut part);
        assert_eq!(part, all[6000..11000]);
    }
}
