//! Cached random-access reader over a `Source`, for parsing structures that span
//! many small reads (file headers, box/chunk walks, signature searches).

use crate::device::Source;

pub struct Reader<'a> {
    src: &'a dyn Source,
    buf: Vec<u8>,
    off: u64,
    n: usize,
}

impl<'a> Reader<'a> {
    pub const WIN: usize = 1 << 20;
    /// Largest request `get` accepts.
    pub const MAX_GET: usize = Self::WIN / 2;

    pub fn new(src: &'a dyn Source) -> Self {
        Self {
            src,
            buf: vec![0; Self::WIN],
            off: 0,
            n: 0,
        }
    }

    /// Adopt bytes the caller already read at `off`, so structure walks inside them
    /// don't go back to the disk.
    pub fn preload(&mut self, off: u64, data: &[u8]) {
        if self.buf.len() < data.len() {
            self.buf.resize(data.len(), 0);
        }
        self.buf[..data.len()].copy_from_slice(data);
        self.off = off;
        self.n = data.len();
    }

    pub fn len(&self) -> u64 {
        self.src.len()
    }

    pub fn is_empty(&self) -> bool {
        self.src.len() == 0
    }

    /// `len` bytes at `off`, or None if out of range or unreadable.
    pub fn get(&mut self, off: u64, len: usize) -> Option<&[u8]> {
        debug_assert!(len <= Self::MAX_GET);
        let end = off.checked_add(len as u64)?;
        if end > self.src.len() {
            return None;
        }
        if !(off >= self.off && end <= self.off + self.n as u64) {
            let start = off & !4095;
            self.n = match self.src.read_at(start, &mut self.buf) {
                Ok(n) => n,
                Err(_) => {
                    // Bad area: fall back to just the 4K-aligned span we need.
                    let need = ((end - start).div_ceil(4096) * 4096) as usize;
                    let need = need.min(self.buf.len());
                    self.src.read_at(start, &mut self.buf[..need]).ok()?
                }
            };
            self.off = start;
            if end > start + self.n as u64 {
                return None;
            }
        }
        let s = (off - self.off) as usize;
        Some(&self.buf[s..s + len])
    }

    pub fn u8(&mut self, o: u64) -> Option<u8> {
        self.get(o, 1).map(|b| b[0])
    }
    pub fn u16le(&mut self, o: u64) -> Option<u16> {
        Some(u16::from_le_bytes(self.get(o, 2)?.try_into().ok()?))
    }
    pub fn u16be(&mut self, o: u64) -> Option<u16> {
        Some(u16::from_be_bytes(self.get(o, 2)?.try_into().ok()?))
    }
    pub fn u32le(&mut self, o: u64) -> Option<u32> {
        Some(u32::from_le_bytes(self.get(o, 4)?.try_into().ok()?))
    }
    pub fn u32be(&mut self, o: u64) -> Option<u32> {
        Some(u32::from_be_bytes(self.get(o, 4)?.try_into().ok()?))
    }
    pub fn u64le(&mut self, o: u64) -> Option<u64> {
        Some(u64::from_le_bytes(self.get(o, 8)?.try_into().ok()?))
    }
    pub fn u64be(&mut self, o: u64) -> Option<u64> {
        Some(u64::from_be_bytes(self.get(o, 8)?.try_into().ok()?))
    }
    pub fn arr<const N: usize>(&mut self, o: u64) -> Option<[u8; N]> {
        self.get(o, N)?.try_into().ok()
    }

    /// First occurrence of `pat` starting in `[from, end)`.
    pub fn find(&mut self, from: u64, end: u64, pat: &[u8]) -> Option<u64> {
        let end = end.min(self.src.len());
        let plen = pat.len() as u64;
        let mut pos = from;
        while pos + plen <= end {
            let take = ((end - pos) as usize).min(Self::MAX_GET);
            let chunk = self.get(pos, take)?;
            if let Some(i) = memchr::memmem::find(chunk, pat) {
                return Some(pos + i as u64);
            }
            if (take as u64) < plen || pos + take as u64 >= end {
                return None;
            }
            pos += take as u64 - plen + 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;

    #[test]
    fn find_across_windows() {
        let mut v = vec![0u8; 3 << 20];
        let at = (1 << 20) + (1 << 19) - 2; // straddles a MAX_GET boundary
        v[at..at + 4].copy_from_slice(b"ABCD");
        let m = MemSource(v);
        let mut r = Reader::new(&m);
        assert_eq!(r.find(0, m.0.len() as u64, b"ABCD"), Some(at as u64));
        assert_eq!(r.find(at as u64 + 1, m.0.len() as u64, b"ABCD"), None);
        assert_eq!(r.u32be(at as u64), Some(0x41424344));
    }
}
