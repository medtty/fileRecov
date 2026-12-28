//! Small helpers: sizes, names, dates, progress, CSV.

use anyhow::{bail, Result};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub fn human(n: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Parse `1234`, `0x4d2`, `4K`, `10M`, `2G`, `1T`, `2048s` (sectors of 512).
pub fn parse_size(s: &str) -> Result<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return Ok(u64::from_str_radix(h, 16)?);
    }
    let (num, mul) = match s.chars().last().map(|c| c.to_ascii_uppercase()) {
        Some('K') => (&s[..s.len() - 1], 1u64 << 10),
        Some('M') => (&s[..s.len() - 1], 1u64 << 20),
        Some('G') => (&s[..s.len() - 1], 1u64 << 30),
        Some('T') => (&s[..s.len() - 1], 1u64 << 40),
        Some('S') => (&s[..s.len() - 1], 512),
        _ => (s, 1),
    };
    match num.trim().parse::<u64>()?.checked_mul(mul) {
        Some(v) => Ok(v),
        None => bail!("size too large: {s}"),
    }
}

/// Make a single path component safe for Windows and Unix filesystems.
pub fn sanitize(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 => '_',
            c => c,
        })
        .collect();
    while s.ends_with('.') || s.ends_with(' ') {
        s.pop();
    }
    if s.is_empty() {
        return "_".into();
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem.as_str()) {
        s.insert(0, '_');
    }
    s
}

/// Join a `/`-separated recovered path onto `base`, sanitizing each component.
pub fn safe_join(base: &std::path::Path, rel: &str) -> PathBuf {
    let mut p = base.to_path_buf();
    for part in rel
        .split('/')
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
    {
        p.push(sanitize(part));
    }
    p
}

/// If `path` exists, return `name (1).ext`, `name (2).ext`, ...
pub fn unique(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for i in 1.. {
        let cand = parent.join(format!("{stem} ({i}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

pub fn extension_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.contains('/') => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

// ---- dates -------------------------------------------------------------------------

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = (if z >= 0 { z } else { z - 146096 }) / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Unix seconds of a date and time, None if there is no such date.
pub fn unix_time(y: i64, m: u32, d: u32, hour: u32, min: u32, sec: u32) -> Option<i64> {
    let days = days_from_civil(y, m.clamp(1, 12), d);
    let real = civil_from_days(days) == (y, m, d) && hour < 24 && min < 60 && sec < 61;
    real.then_some(days * 86400 + (hour * 3600 + min * 60 + sec) as i64)
}

/// `YYYY-MM-DD HH:MM:SS` (UTC).
pub fn fmt_unix(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// Windows FILETIME (100 ns ticks since 1601) to Unix seconds.
pub fn filetime_to_unix(ft: u64) -> Option<i64> {
    if ft == 0 {
        return None;
    }
    Some((ft / 10_000_000) as i64 - 11_644_473_600)
}

/// FAT date/time (local time, stored as-is) to Unix seconds.
pub fn fat_to_unix(date: u16, time: u16) -> Option<i64> {
    if date == 0 {
        return None;
    }
    let y = 1980 + (date >> 9) as i64;
    let m = ((date >> 5) & 15) as u32;
    let d = (date & 31) as u32;
    if !(1..=12).contains(&m) || d == 0 {
        return None;
    }
    let secs = (time >> 11) as i64 * 3600 + ((time >> 5) & 63) as i64 * 60 + (time & 31) as i64 * 2;
    Some(days_from_civil(y, m, d) * 86400 + secs)
}

pub fn set_mtime(path: &std::path::Path, unix: Option<i64>) {
    if let Some(t) = unix.filter(|t| *t > 0) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
            let _ = f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(t as u64));
        }
    }
}

// ---- progress ----------------------------------------------------------------------

pub struct Progress {
    label: &'static str,
    total: u64,
    start: Instant,
    last: Instant,
    bytes: bool,
    /// Done before this run: not part of the speed.
    before: u64,
}

impl Progress {
    pub fn new(label: &'static str, total: u64, bytes: bool) -> Self {
        let now = Instant::now();
        Self {
            label,
            total,
            start: now,
            last: now - Duration::from_secs(1),
            bytes,
            before: 0,
        }
    }

    /// Go on from `done`.
    pub fn from(mut self, done: u64) -> Self {
        self.before = done;
        self
    }

    pub fn update(&mut self, done: u64, extra: &str) {
        if self.last.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.last = Instant::now();
        self.draw(done, extra);
    }

    pub fn finish(&mut self, done: u64, extra: &str) {
        self.draw(done, extra);
        eprintln!();
    }

    fn draw(&self, done: u64, extra: &str) {
        let pct = if self.total == 0 {
            100.0
        } else {
            done as f64 * 100.0 / self.total as f64
        };
        let secs = self.start.elapsed().as_secs_f64().max(0.001);
        let rate = done.saturating_sub(self.before) as f64 / secs;
        let eta = if rate > 0.0 && done < self.total {
            let s = ((self.total - done) as f64 / rate) as u64;
            format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        } else {
            "-".into()
        };
        let (d, r) = if self.bytes {
            (human(done), format!("{}/s", human(rate as u64)))
        } else {
            (done.to_string(), format!("{rate:.0}/s"))
        };
        eprint!(
            "\r{} {pct:5.1}%  {d}  {r}  ETA {eta}  {extra}    ",
            self.label
        );
    }
}

// ---- csv ---------------------------------------------------------------------------

pub fn csv_line(fields: &[&str]) -> String {
    let mut s = String::new();
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        if f.contains([',', '"', '\n', '\r']) {
            s.push('"');
            s.push_str(&f.replace('"', "\"\""));
            s.push('"');
        } else {
            s.push_str(f);
        }
    }
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("4K").unwrap(), 4096);
        assert_eq!(parse_size("0x10").unwrap(), 16);
        assert_eq!(parse_size("2s").unwrap(), 1024);
        assert_eq!(human(1536), "1.5 KiB");
    }

    #[test]
    fn dates() {
        assert_eq!(fmt_unix(0), "1970-01-01 00:00:00");
        assert_eq!(fmt_unix(1_700_000_000), "2023-11-14 22:13:20");
        // 2020-02-29 12:34:56
        let d = ((2020 - 1980) << 9) | (2 << 5) | 29;
        let t = (12 << 11) | (34 << 5) | 28;
        assert_eq!(fmt_unix(fat_to_unix(d, t).unwrap()), "2020-02-29 12:34:56");
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), Some(0));
    }

    #[test]
    fn names() {
        assert_eq!(sanitize("a:b?.txt"), "a_b_.txt");
        assert_eq!(sanitize("CON.txt"), "_CON.txt");
        assert_eq!(sanitize("x. "), "x");
        assert_eq!(extension_of("photo.JPG"), "jpg");
        assert_eq!(extension_of(".bashrc"), "");
        assert_eq!(csv_line(&["a", "b,c", "d\"e"]), "a,\"b,c\",\"d\"\"e\"\n");
    }
}
