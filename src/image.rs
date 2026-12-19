//! ddrescue-style imaging: copy good areas fast first, then go back and retry bad
//! areas sector by sector. Unreadable sectors stay zero in the image and are listed
//! in a ddrescue-compatible mapfile.

use crate::device::Source;
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

/// Default first-pass read size.
pub const BLOCK: u64 = 1 << 20;
const SECTOR: u64 = 4096;
const MAX_SKIP: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum St {
    Good,    // '+'
    Bad,     // '-'
    Pending, // '?' : failed in pass 1, to be retried
}

impl St {
    fn ch(self) -> char {
        match self {
            St::Good => '+',
            St::Bad => '-',
            St::Pending => '?',
        }
    }
}

#[derive(Debug, Default)]
pub struct ImageStats {
    pub size: u64,
    pub good: u64,
    /// Unreadable or (if cancelled) not yet copied.
    pub bad: u64,
    pub cancelled: bool,
}

/// Progress report; `pass` 1 = fast copy, 2 = sector-by-sector retry of bad areas.
#[derive(Debug, Clone, Copy)]
pub struct ImageProgress {
    pub pass: u8,
    pub done: u64,
    pub total: u64,
    pub bad: u64,
}

/// Ok(true) read, Ok(false) bad area; Err when the device is gone.
fn read_full(src: &dyn Source, off: u64, buf: &mut [u8]) -> std::io::Result<bool> {
    match src.read_at(off, buf) {
        Ok(n) => Ok(n == buf.len()),
        Err(e) if crate::device::is_disconnected(&e) => Err(e),
        Err(_) => Ok(false),
    }
}

fn gone(pos: u64, e: std::io::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "the drive stopped responding at 0x{pos:X} ({e}); it was probably disconnected. \
         The image and mapfile hold what was copied so far"
    )
}

fn write_at(f: &File, off: u64, data: &[u8]) -> std::io::Result<()> {
    let mut done = 0;
    while done < data.len() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(f, &data[done..], off + done as u64)?;
        #[cfg(not(windows))]
        let n = std::os::unix::fs::FileExt::write_at(f, &data[done..], off + done as u64)?;
        done += n;
    }
    Ok(())
}

fn push(map: &mut Vec<(u64, u64, St)>, pos: u64, len: u64, st: St) {
    if let Some(last) = map.last_mut() {
        if last.2 == st && last.0 + last.1 == pos {
            last.1 += len;
            return;
        }
    }
    map.push((pos, len, st));
}

fn write_map(path: &Path, map: &[(u64, u64, St)], size: u64) -> Result<()> {
    let mut s = String::new();
    s.push_str(&format!(
        "# Mapfile. Created by frecov {}\n",
        env!("CARGO_PKG_VERSION")
    ));
    s.push_str("# current_pos  current_status  current_pass\n");
    s.push_str(&format!("0x{size:08X}     +               2\n"));
    s.push_str("#      pos        size  status\n");
    for (p, l, st) in map {
        s.push_str(&format!("0x{p:08X}  0x{l:08X}  {}\n", st.ch()));
    }
    std::fs::write(path, s).with_context(|| format!("cannot write mapfile {}", path.display()))
}

/// `progress` returns false to stop; the image and mapfile then cover what was copied.
pub fn image(
    src: &dyn Source,
    out: &Path,
    mapfile: &Path,
    retries: u32,
    overwrite: bool,
    progress: impl FnMut(&ImageProgress) -> bool,
) -> Result<ImageStats> {
    image_with(src, out, mapfile, retries, BLOCK, overwrite, progress)
}

/// Like [`image()`], reading `block` bytes at a time in the first pass (rounded to
/// whole 4 KiB sectors, at least one).
pub fn image_with(
    src: &dyn Source,
    out: &Path,
    mapfile: &Path,
    retries: u32,
    block: u64,
    overwrite: bool,
    mut progress: impl FnMut(&ImageProgress) -> bool,
) -> Result<ImageStats> {
    let block = (block / SECTOR).max(1) * SECTOR;
    let size = src.len();
    let mut o = OpenOptions::new();
    o.write(true);
    if overwrite {
        o.create(true).truncate(true);
    } else {
        o.create_new(true);
    }
    let f = o.open(out).with_context(|| {
        format!(
            "cannot create {} (use --overwrite to replace)",
            out.display()
        )
    })?;
    f.set_len(size)?;

    let mut map: Vec<(u64, u64, St)> = Vec::new();
    let mut buf = vec![0u8; block as usize];

    // Pass 1: big blocks, skip ahead (growing) after errors.
    let mut pos = 0u64;
    let mut cancelled = false;
    let mut skip = 0u64;
    let mut pending = 0u64;
    while pos < size {
        let n = block.min(size - pos);
        let ok = match read_full(src, pos, &mut buf[..n as usize]) {
            Ok(ok) => ok,
            Err(e) => {
                push(&mut map, pos, size - pos, St::Pending);
                write_map(mapfile, &map, size)?;
                return Err(gone(pos, e));
            }
        };
        if ok {
            write_at(&f, pos, &buf[..n as usize])?;
            push(&mut map, pos, n, St::Good);
            skip = 0;
            pos += n;
        } else {
            let len = (n + skip).min(size - pos);
            push(&mut map, pos, len, St::Pending);
            pending += len;
            pos += len;
            skip = if skip == 0 {
                block
            } else {
                (skip * 2).min(MAX_SKIP)
            };
        }
        if !progress(&ImageProgress {
            pass: 1,
            done: pos,
            total: size,
            bad: pending,
        }) {
            cancelled = true;
            if pos < size {
                push(&mut map, pos, size - pos, St::Pending);
            }
            break;
        }
    }
    write_map(mapfile, &map, size)?;

    // Pass 2: retry pending areas one sector at a time.
    if pending > 0 && !cancelled {
        let mut done = 0u64;
        let mut bad = 0u64;
        let mut new_map = Vec::new();
        for (mi, &(p, l, st)) in map.iter().enumerate() {
            if st != St::Pending {
                push(&mut new_map, p, l, st);
                continue;
            }
            let mut q = p;
            while q < p + l {
                let n = SECTOR.min(p + l - q);
                let mut ok = false;
                for _ in 0..=retries {
                    match read_full(src, q, &mut buf[..n as usize]) {
                        Ok(true) => {
                            ok = true;
                            break;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            // keep what is known: the rest of this area stays pending
                            push(&mut new_map, q, p + l - q, St::Pending);
                            for &(p2, l2, s2) in &map[mi + 1..] {
                                push(&mut new_map, p2, l2, s2);
                            }
                            write_map(mapfile, &new_map, size)?;
                            return Err(gone(q, e));
                        }
                    }
                }
                if ok {
                    write_at(&f, q, &buf[..n as usize])?;
                    push(&mut new_map, q, n, St::Good);
                } else {
                    push(&mut new_map, q, n, St::Bad);
                    bad += n;
                }
                q += n;
                done += n;
                if !cancelled
                    && !progress(&ImageProgress {
                        pass: 2,
                        done,
                        total: pending,
                        bad,
                    })
                {
                    cancelled = true;
                }
                if cancelled {
                    push(&mut new_map, q, p + l - q, St::Pending);
                    break;
                }
            }
        }
        map = new_map;
        write_map(mapfile, &map, size)?;
    }

    (&f).flush()?;
    f.sync_all()?;
    let bad: u64 = map.iter().filter(|m| m.2 != St::Good).map(|m| m.1).sum();
    Ok(ImageStats {
        size,
        good: size - bad,
        bad,
        cancelled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    /// Source whose bytes in `bad` ranges always fail to read.
    struct Flaky {
        data: Vec<u8>,
        bad: (u64, u64),
    }
    impl Source for Flaky {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
            let end = off + buf.len() as u64;
            if off < self.bad.1 && end > self.bad.0 {
                return Err(io::Error::other("bad sector"));
            }
            let n = buf.len().min(self.data.len().saturating_sub(off as usize));
            buf[..n].copy_from_slice(&self.data[off as usize..off as usize + n]);
            Ok(n)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }

    /// Source that disappears (device gone) for reads reaching past `at`.
    struct Unplugged {
        data: Vec<u8>,
        at: u64,
    }
    impl Source for Unplugged {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
            if off + buf.len() as u64 > self.at {
                return Err(io::Error::from_raw_os_error(if cfg!(windows) {
                    21
                } else {
                    19
                }));
            }
            buf.copy_from_slice(&self.data[off as usize..off as usize + buf.len()]);
            Ok(buf.len())
        }
        fn describe(&self) -> String {
            "unplugged".into()
        }
    }

    #[test]
    fn stops_when_the_drive_disappears() {
        let src = Unplugged {
            data: vec![7u8; 8 << 20],
            at: 3 << 20,
        };
        let dir = tempfile::tempdir().unwrap();
        let (img, map) = (dir.path().join("x.img"), dir.path().join("x.map"));
        let e = image(&src, &img, &map, 1, false, |_| true).unwrap_err();
        assert!(
            e.to_string().contains("stopped responding at 0x300000"),
            "{e}"
        );
        // the mapfile records what was copied and leaves the rest to do
        let m = std::fs::read_to_string(&map).unwrap();
        assert!(m.contains("0x00000000  0x00300000  +"), "{m}");
        assert!(m.contains("0x00300000  0x00500000  ?"), "{m}");
    }

    #[test]
    fn images_around_bad_sectors() {
        let data: Vec<u8> = (0..(5u64 << 20)).map(|i| (i % 251) as u8).collect();
        let bad = ((2 << 20) + 8192, (2 << 20) + 12288); // one 4K sector
        let src = Flaky {
            data: data.clone(),
            bad,
        };
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("x.img");
        let map = dir.path().join("x.map");
        let st = image(&src, &img, &map, 1, false, |_| true).unwrap();
        assert_eq!(st.bad, 4096);
        let got = std::fs::read(&img).unwrap();
        assert_eq!(got.len(), data.len());
        assert!(got[bad.0 as usize..bad.1 as usize].iter().all(|&b| b == 0));
        assert_eq!(&got[..bad.0 as usize], &data[..bad.0 as usize]);
        assert_eq!(&got[bad.1 as usize..], &data[bad.1 as usize..]);
        let m = std::fs::read_to_string(&map).unwrap();
        assert!(
            m.contains(&format!("0x{:08X}  0x00001000  -", bad.0)),
            "{m}"
        );
    }
}
