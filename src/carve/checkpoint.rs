//! How far a deep scan got, and what it has to remember to go on from there.

use super::{mp4pair, Taken, SIGS};
use anyhow::{Context, Result};
use std::fmt::Write;

const HEADER: &str = "frecov scan state 1";

#[derive(Clone, Debug, Default)]
pub struct Checkpoint {
    /// Everything before this offset has been searched and reported.
    pub pos: u64,
    /// Files reported so far.
    pub found: u64,
    /// The scan ran to its end; the next one starts from the beginning.
    pub done: bool,
    /// End of the last found file: no starts are looked for inside it.
    pub(super) skip_to: u64,
    // camera videos in two pieces are put together after everything has been searched
    pub(super) heads: Vec<mp4pair::Head>,
    pub(super) moovs: Vec<mp4pair::Moov>,
    pub(super) videos: Vec<(u64, u64)>,
    pub(super) taken: Taken,
}

impl Checkpoint {
    pub fn to_text(&self) -> String {
        let mut s = format!(
            "{HEADER}\npos {}\nfound {}\nskip {}\n",
            self.pos, self.found, self.skip_to
        );
        for h in &self.heads {
            let _ = writeln!(s, "head {} {} {} {}", h.offset, h.payload, h.end, h.ext);
        }
        for m in &self.moovs {
            let _ = writeln!(s, "moov {} {}", m.offset, m.size);
        }
        for v in &self.videos {
            let _ = writeln!(s, "video {} {}", v.0, v.1);
        }
        for t in &self.taken.0 {
            let _ = writeln!(s, "taken {} {}", t.0, t.1);
        }
        s.push_str("end\n");
        s
    }

    pub fn from_text(s: &str) -> Result<Checkpoint> {
        let mut lines = s.lines();
        if lines.next() != Some(HEADER) {
            anyhow::bail!("not a scan state of this version");
        }
        let mut c = Checkpoint::default();
        for line in lines {
            if line == "end" {
                return Ok(c);
            }
            c.read_line(line)
                .with_context(|| format!("bad line in the scan state: {line}"))?;
        }
        anyhow::bail!("the scan state is cut off")
    }

    fn read_line(&mut self, line: &str) -> Option<()> {
        let mut words = line.split(' ');
        let kind = words.next()?;
        let mut num = || words.next()?.parse::<u64>().ok();
        match kind {
            "pos" => self.pos = num()?,
            "found" => self.found = num()?,
            "skip" => self.skip_to = num()?,
            "head" => {
                let (offset, payload, end) = (num()?, num()?, num()?);
                let ext = words.next()?;
                self.heads.push(mp4pair::Head {
                    offset,
                    payload,
                    end,
                    ext: SIGS
                        .iter()
                        .flat_map(|s| s.exts)
                        .copied()
                        .find(|e| *e == ext)?,
                });
            }
            "moov" => self.moovs.push(mp4pair::Moov {
                offset: num()?,
                size: num()?,
            }),
            "video" => self.videos.push((num()?, num()?)),
            "taken" => {
                self.taken.0.insert(num()?, num()?);
            }
            _ => return None,
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip() {
        let mut c = Checkpoint {
            pos: 1 << 40,
            found: 3,
            skip_to: 77,
            videos: vec![(5, 9)],
            moovs: vec![mp4pair::Moov {
                offset: 4096,
                size: 100,
            }],
            heads: vec![mp4pair::Head {
                offset: 512,
                ext: "mov",
                payload: 48,
                end: 9000,
            }],
            ..Default::default()
        };
        c.taken.0.insert(10, 20);
        let text = c.to_text();
        assert_eq!(Checkpoint::from_text(&text).unwrap().to_text(), text);
        assert!(Checkpoint::from_text(&text[..text.len() - 10]).is_err());
        assert!(Checkpoint::from_text("something else").is_err());
    }
}
