//! Read-only block access to disks, volumes and image files.

use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::io;

/// A random-access, read-only byte source.
pub trait Source: Send + Sync {
    fn len(&self) -> u64;
    /// Read up to `buf.len()` bytes at `off`. Returns fewer only at the end of the source.
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize>;
    fn describe(&self) -> String;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Read exactly `buf.len()` bytes or fail.
pub fn read_exact_at(src: &dyn Source, off: u64, buf: &mut [u8]) -> io::Result<()> {
    let n = src.read_at(off, buf)?;
    if n < buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "read past end of source",
        ));
    }
    Ok(())
}

/// Read as much as possible; unreadable 4 KiB pieces are zero-filled.
/// Returns (bytes filled, bytes that could not be read).
pub fn read_tolerant(src: &dyn Source, off: u64, buf: &mut [u8]) -> (usize, usize) {
    match read_checked(src, off, buf) {
        Ok(r) => r,
        Err(_) => {
            let want = (src.len().saturating_sub(off) as usize).min(buf.len());
            buf[..want].fill(0);
            (want, want)
        }
    }
}

/// True when an error means the device itself is gone (unplugged, card reader reset,
/// volume dismounted) rather than a bad sector. Every later read fails at once, so
/// going on would only "search" zeros.
pub fn is_disconnected(e: &io::Error) -> bool {
    // ERROR_INVALID_HANDLE, ERROR_NOT_READY, ERROR_DEV_NOT_EXIST, ERROR_NO_SUCH_DEVICE,
    // ERROR_FILE_INVALID (volume dismounted), ERROR_DEVICE_NOT_CONNECTED
    #[cfg(windows)]
    const GONE: &[i32] = &[6, 21, 55, 433, 1006, 1167];
    // ENXIO, ENODEV
    #[cfg(not(windows))]
    const GONE: &[i32] = &[6, 19];
    e.raw_os_error().is_some_and(|c| GONE.contains(&c))
}

/// Like [`read_tolerant`], but fails with the error if the device is gone
/// (see [`is_disconnected`]) instead of zero-filling the rest.
pub fn read_checked(src: &dyn Source, off: u64, buf: &mut [u8]) -> io::Result<(usize, usize)> {
    match src.read_at(off, buf) {
        Ok(n) => return Ok((n, 0)),
        Err(e) if is_disconnected(&e) => return Err(e),
        Err(_) => {}
    }
    let want = (src.len().saturating_sub(off) as usize).min(buf.len());
    let mut bad = 0;
    let mut i = 0;
    while i < want {
        let n = (want - i).min(4096);
        match src.read_at(off + i as u64, &mut buf[i..i + n]) {
            Ok(m) if m == n => {}
            Err(e) if is_disconnected(&e) => return Err(e),
            _ => {
                buf[i..i + n].fill(0);
                bad += n;
            }
        }
        i += n;
    }
    Ok((want, bad))
}

/// Turn user shorthand into an openable path.
/// `C:` / `C:\` -> `\\.\C:` (volume), `disk0` / `PhysicalDrive0` -> `\\.\PhysicalDrive0`.
pub fn normalize_spec(spec: &str) -> String {
    let s = spec.trim();
    let b = s.as_bytes();
    if (b.len() == 2 || (b.len() == 3 && (b[2] == b'\\' || b[2] == b'/')))
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
    {
        return format!(r"\\.\{}:", (b[0] as char).to_ascii_uppercase());
    }
    let lower = s.to_ascii_lowercase();
    if let Some(n) = shadow_number(&lower) {
        return format!(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy{n}");
    }
    for prefix in ["physicaldrive", "disk"] {
        if let Some(num) = lower.strip_prefix(prefix) {
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                return format!(r"\\.\PhysicalDrive{num}");
            }
        }
    }
    s.to_string()
}

pub fn is_raw_device(path: &str) -> bool {
    path.starts_with(r"\\.\") || path.starts_with(r"\\?\GLOBALROOT\") || path.starts_with("/dev/")
}

/// `shadow<N>` or `shadow<N>:<letter>`: Windows shadow copy N ("Previous versions").
fn shadow_number(lower: &str) -> Option<u32> {
    let rest = lower.strip_prefix("shadow")?;
    let num = rest.split(':').next()?;
    num.parse().ok()
}

/// The drive letter a `shadow<N>:<letter>` spec was taken of.
pub fn shadow_volume_letter(spec: &str) -> Option<char> {
    let lower = spec.trim().to_ascii_lowercase();
    shadow_number(&lower)?;
    let l = lower.split(':').nth(1)?.chars().next()?;
    l.is_ascii_alphabetic().then(|| l.to_ascii_uppercase())
}

/// A Windows shadow copy (System Restore point / "Previous versions" snapshot).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowCopy {
    /// Number in `HarddiskVolumeShadowCopy<N>`.
    pub number: u32,
    /// Drive letter of the volume it is a snapshot of, if it has one.
    pub letter: Option<char>,
    /// When it was taken, local time, `YYYY-MM-DD HH:MM`.
    pub created: String,
}

impl ShadowCopy {
    /// Source spec that opens this snapshot (and tells the safety check its volume).
    pub fn spec(&self) -> String {
        match self.letter {
            Some(l) => format!("shadow{}:{l}", self.number),
            None => format!("shadow{}", self.number),
        }
    }
}

/// Shadow copies on this PC, oldest first. Listing them needs administrator rights;
/// without them (or off Windows) the list is empty.
pub fn list_shadow_copies() -> Vec<ShadowCopy> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = "$v=@{}; Get-CimInstance Win32_Volume | ForEach-Object { $v[$_.DeviceID]=$_.DriveLetter }; \
            Get-CimInstance Win32_ShadowCopy | Sort-Object InstallDate | ForEach-Object { \
            '{0}|{1}|{2}' -f $_.DeviceObject, $v[$_.VolumeName], $_.InstallDate.ToString('yyyy-MM-dd HH:mm') }";
        let Ok(out) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return Vec::new();
        };
        parse_shadow_list(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(windows))]
    Vec::new()
}

/// Lines of `<device object>|<drive letter>|<time>`.
fn parse_shadow_list(text: &str) -> Vec<ShadowCopy> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.trim().split('|');
            let dev = it.next()?;
            let number = dev
                .rsplit("HarddiskVolumeShadowCopy")
                .next()
                .filter(|_| dev.contains("HarddiskVolumeShadowCopy"))?
                .parse()
                .ok()?;
            let letter = it
                .next()
                .and_then(|d| d.chars().next())
                .filter(|c| c.is_ascii_alphabetic());
            Some(ShadowCopy {
                number,
                letter,
                created: it.next().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// A disk, volume, or image file opened read-only.
/// Is this a disk or volume that erases deleted files by itself (an SSD with TRIM)?
/// False where that can't be told, and for shadow copies, whose data is kept.
pub fn erases_deleted(spec: &str) -> bool {
    let path = normalize_spec(spec);
    is_raw_device(&path)
        && shadow_volume_letter(spec).is_none()
        && !path.contains("ShadowCopy")
        && platform::trims(&path).unwrap_or(false)
}

/// Can files on this source have been erased behind the filesystem's back? Also true for
/// images, which may be of such a drive.
pub fn may_be_erased(spec: &str) -> bool {
    !is_raw_device(&normalize_spec(spec)) || erases_deleted(spec)
}

/// What to tell someone who scans such a drive.
pub const ERASES_NOTE: &str = "this is an SSD that erases deleted files by itself (TRIM), often \
    within seconds. Expect little from what was deleted; files that already read as zeros are \
    marked \"erased\". Older copies may be in a shadow copy, the thumbnail cache or a backup";

pub struct DiskSource {
    file: File,
    len: u64,
    raw: bool,
    path: String,
}

const ALIGN: u64 = 4096;

impl DiskSource {
    pub fn open(spec: &str) -> Result<Self> {
        let path = normalize_spec(spec);
        let raw = cfg!(windows) && is_raw_device(&path);
        let file = open_readonly(&path).with_context(|| {
            if is_raw_device(&path) {
                format!("cannot open {path} (raw disk access needs an administrator terminal)")
            } else {
                format!("cannot open {path}")
            }
        })?;
        let len = if raw {
            platform::device_length(&file).with_context(|| format!("cannot get size of {path}"))?
        } else {
            let m = file.metadata()?.len();
            if m == 0 {
                use std::io::{Seek, SeekFrom};
                (&file).seek(SeekFrom::End(0)).unwrap_or(0)
            } else {
                m
            }
        };
        Ok(Self {
            file,
            len,
            raw,
            path,
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }
}

fn open_readonly(path: &str) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE: mounted volumes stay usable by the OS.
        o.share_mode(0x1 | 0x2);
    }
    o.open(path)
}

impl Source for DiskSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.len - off) as usize;
        if !self.raw {
            return pread_full(&self.file, off, &mut buf[..want]);
        }
        // Raw Windows devices require sector-aligned offsets and lengths.
        let a_start = off / ALIGN * ALIGN;
        let a_end = ((off + want as u64).div_ceil(ALIGN) * ALIGN).min(self.len);
        if a_start == off && a_end == off + want as u64 {
            return pread_full(&self.file, off, &mut buf[..want]);
        }
        let mut tmp = vec![0u8; (a_end - a_start) as usize];
        let n = pread_full(&self.file, a_start, &mut tmp)?;
        let skip = (off - a_start) as usize;
        let got = n.saturating_sub(skip).min(want);
        buf[..got].copy_from_slice(&tmp[skip..skip + got]);
        Ok(got)
    }

    fn describe(&self) -> String {
        self.path.clone()
    }
}

fn pread_full(f: &File, off: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        let n = platform::pread(f, off + done as u64, &mut buf[done..])?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

/// A window into another source (e.g. one partition of a disk).
pub struct SubSource<'a> {
    inner: &'a dyn Source,
    start: u64,
    len: u64,
}

impl<'a> SubSource<'a> {
    pub fn new(inner: &'a dyn Source, start: u64, len: u64) -> Self {
        let len = len.min(inner.len().saturating_sub(start));
        Self { inner, start, len }
    }
}

impl Source for SubSource<'_> {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.len {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(self.len - off) as usize;
        self.inner.read_at(self.start + off, &mut buf[..n])
    }
    fn describe(&self) -> String {
        format!("{} @ {}+{}", self.inner.describe(), self.start, self.len)
    }
}

/// In-memory source (tests, small images).
pub struct MemSource(pub Vec<u8>);

impl Source for MemSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        if off >= self.0.len() as u64 {
            return Ok(0);
        }
        let s = off as usize;
        let n = buf.len().min(self.0.len() - s);
        buf[..n].copy_from_slice(&self.0[s..s + n]);
        Ok(n)
    }
    fn describe(&self) -> String {
        "memory".into()
    }
}

#[cfg(windows)]
pub(crate) mod platform {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::fs::FileExt;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h: *mut c_void,
            code: u32,
            inbuf: *const c_void,
            insize: u32,
            outbuf: *mut c_void,
            outsize: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    pub const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
    pub const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x002D_1080;
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    const DEVICE_TRIM_PROPERTY: u32 = 8;

    /// Does Windows tell this disk or volume which space is free? Needs no rights to its
    /// contents.
    pub fn trims(path: &str) -> io::Result<bool> {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(0x1 | 0x2)
            .open(path)?;
        let mut query = [0u8; 12];
        query[..4].copy_from_slice(&DEVICE_TRIM_PROPERTY.to_le_bytes());
        // version, size, TrimEnabled
        let mut out = [0u8; 12];
        let n = ioctl(&f, IOCTL_STORAGE_QUERY_PROPERTY, &query, &mut out)?;
        Ok(n > 8 && out[8] != 0)
    }

    pub fn ioctl_out(f: &File, code: u32, out: &mut [u8]) -> io::Result<usize> {
        ioctl(f, code, &[], out)
    }

    fn ioctl(f: &File, code: u32, arg: &[u8], out: &mut [u8]) -> io::Result<usize> {
        let mut ret = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                f.as_raw_handle(),
                code,
                arg.as_ptr() as *const c_void,
                arg.len() as u32,
                out.as_mut_ptr() as *mut c_void,
                out.len() as u32,
                &mut ret,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(ret as usize)
        }
    }

    pub fn device_length(f: &File) -> io::Result<u64> {
        let mut out = [0u8; 8];
        ioctl_out(f, IOCTL_DISK_GET_LENGTH_INFO, &mut out)?;
        Ok(u64::from_le_bytes(out))
    }

    pub fn pread(f: &File, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        f.seek_read(buf, off)
    }
}

#[cfg(not(windows))]
pub(crate) mod platform {
    use std::fs::File;
    use std::io;
    use std::os::unix::fs::FileExt;

    pub fn device_length(_f: &File) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not used on this platform",
        ))
    }

    pub fn pread(f: &File, off: u64, buf: &mut [u8]) -> io::Result<usize> {
        f.read_at(buf, off)
    }

    pub fn trims(_path: &str) -> io::Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_copy_specs() {
        assert_eq!(
            normalize_spec("shadow7:C"),
            r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy7"
        );
        assert!(is_raw_device(&normalize_spec("shadow7")));
        assert_eq!(shadow_volume_letter("shadow7:c"), Some('C'));
        assert_eq!(shadow_volume_letter("shadow7"), None);
        assert_eq!(shadow_volume_letter("E:"), None);
        let list = parse_shadow_list(
            "\\\\?\\GLOBALROOT\\Device\\HarddiskVolumeShadowCopy3|C:|2026-12-10 14:02\r\n\
             garbage line\n\
             \\\\?\\GLOBALROOT\\Device\\HarddiskVolumeShadowCopy12||2026-12-11 09:00\n",
        );
        assert_eq!(
            list,
            vec![
                ShadowCopy {
                    number: 3,
                    letter: Some('C'),
                    created: "2026-12-10 14:02".into()
                },
                ShadowCopy {
                    number: 12,
                    letter: None,
                    created: "2026-12-11 09:00".into()
                },
            ]
        );
        assert_eq!(list[0].spec(), "shadow3:C");
    }

    #[test]
    fn spec_shorthands() {
        assert_eq!(normalize_spec("c:"), r"\\.\C:");
        assert_eq!(normalize_spec(r"D:\"), r"\\.\D:");
        assert_eq!(normalize_spec("disk2"), r"\\.\PhysicalDrive2");
        assert_eq!(normalize_spec("PhysicalDrive0"), r"\\.\PhysicalDrive0");
        assert_eq!(normalize_spec("image.dd"), "image.dd");
        assert_eq!(normalize_spec("diskette.img"), "diskette.img");
    }

    #[test]
    fn subsource_window() {
        let m = MemSource((0u8..=255).collect());
        let s = SubSource::new(&m, 10, 20);
        let mut b = [0u8; 30];
        assert_eq!(s.read_at(15, &mut b).unwrap(), 5);
        assert_eq!(&b[..5], &[25, 26, 27, 28, 29]);
    }
}
