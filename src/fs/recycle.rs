//! Original names for files that went through the Recycle Bin.
//!
//! Windows moves a deleted file to `$Recycle.Bin\<user SID>\$R<id>.<ext>` and writes a
//! small `$I<id>.<ext>` next to it holding the original path. Emptying the bin deletes
//! both, so a quick scan finds `$RQ3X9ZK.jpg`. The `$I` file is a few hundred bytes (on
//! NTFS it lives inside its MFT record), so it usually survives and gives the name back.
//!
//! `$I` layout, little-endian: version (8 bytes, 1 on Vista to 8.1, 2 since Windows 10),
//! original size (8), deletion time as FILETIME (8), then the path in UTF-16: 260
//! characters fixed in version 1, or a character count (4) and the path in version 2.

use super::{write_content, FoundFile, Status};
use crate::device::Source;
use std::collections::HashMap;

/// What a `$I` file says about the file it describes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleInfo {
    /// The path the file had before it was deleted, e.g. `C:\Users\Ann\Pictures\cat.jpg`.
    pub original: String,
    pub size: u64,
    /// Deletion time, Unix seconds.
    pub deleted_at: Option<i64>,
}

/// Parse a `$I` file.
pub fn parse_info(b: &[u8]) -> Option<RecycleInfo> {
    let u64_at = |o: usize| Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?));
    let version = u64_at(0)?;
    let size = u64_at(8)?;
    let ft = u64_at(16)?;
    let utf16 = |s: &[u8]| -> Vec<u16> {
        s.as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect()
    };
    let units = match version {
        1 => utf16(b.get(24..24 + 520)?),
        2 => {
            let n = u32::from_le_bytes(b.get(24..28)?.try_into().ok()?) as usize;
            if n == 0 || n > 32_768 {
                return None;
            }
            utf16(b.get(28..28 + n * 2)?)
        }
        _ => return None,
    };
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let original = String::from_utf16(&units[..end]).ok()?;
    // a real path: "X:\..." or "\\server\..."
    let ok = original.len() >= 3 && (original.as_bytes()[1] == b':' || original.starts_with(r"\\"));
    if !ok {
        return None;
    }
    // FILETIME: 100 ns ticks since 1601
    let deleted_at = (ft > 0).then(|| (ft / 10_000_000) as i64 - 11_644_473_600);
    Some(RecycleInfo {
        original,
        size,
        deleted_at,
    })
}

/// For a `$R…` (`kind` = b'R') or `$I…` (b'I') name, the id after the prefix.
/// FAT can lose the first character of a deleted name, so `_` counts as `$` there.
fn bin_id(name: &str, kind: u8) -> Option<String> {
    let b = name.as_bytes();
    let ok = b.len() > 2 && (b[0] == b'$' || b[0] == b'_') && b[1].to_ascii_uppercase() == kind;
    ok.then(|| name[2..].to_ascii_lowercase())
}

/// Give `$R…` files (and files inside `$R…` folders) the path they had before they were
/// deleted, under `Recycle Bin/<drive>/…`. Returns how many were renamed.
pub fn restore_names(src: &dyn Source, files: &mut [FoundFile]) -> usize {
    // (folder, id) -> original path, from every readable $I file
    let mut info: HashMap<(String, String), String> = HashMap::new();
    for f in files.iter() {
        if f.size > 64 * 1024 || matches!(f.status, Status::Overwritten | Status::NoData) {
            continue;
        }
        let (dir, name) = f.path.rsplit_once('/').unwrap_or(("", &f.path));
        let Some(id) = bin_id(name, b'I') else {
            continue;
        };
        let mut data = Vec::new();
        if write_content(src, f, &mut data).is_err() {
            continue;
        }
        if let Some(i) = parse_info(&data) {
            info.insert((dir.to_ascii_lowercase(), id), i.original);
        }
    }
    if info.is_empty() {
        return 0;
    }
    let mut renamed = 0;
    for f in files.iter_mut() {
        let parts: Vec<&str> = f.path.split('/').collect();
        let hit = parts.iter().enumerate().find_map(|(k, p)| {
            let id = bin_id(p, b'R')?;
            let dir = parts[..k].join("/").to_ascii_lowercase();
            info.get(&(dir, id)).map(|orig| (k, orig))
        });
        let Some((k, orig)) = hit else { continue };
        // C:\Users\Ann\cat.jpg -> Recycle Bin/C/Users/Ann/cat.jpg
        let mut p = String::from("Recycle Bin/");
        p.push_str(
            &orig
                .trim_start_matches(r"\\")
                .replacen(":\\", "/", 1)
                .replace('\\', "/"),
        );
        for rest in &parts[k + 1..] {
            p.push('/');
            p.push_str(rest);
        }
        f.path = p;
        renamed += 1;
    }
    renamed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::Extents;

    fn info_v2(path: &str) -> Vec<u8> {
        let units: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut b = Vec::new();
        b.extend(2u64.to_le_bytes());
        b.extend(1234u64.to_le_bytes());
        // 2026-01-01 00:00:00 UTC as FILETIME
        b.extend(((1_767_225_600u64 + 11_644_473_600) * 10_000_000).to_le_bytes());
        b.extend((units.len() as u32).to_le_bytes());
        for u in units {
            b.extend(u.to_le_bytes());
        }
        b
    }

    fn file(path: &str, data: Vec<u8>) -> FoundFile {
        FoundFile {
            id: 0,
            path: path.into(),
            size: data.len() as u64,
            deleted: true,
            status: Status::Good,
            mtime: None,
            extents: Extents::Resident(data),
        }
    }

    struct Empty;
    impl Source for Empty {
        fn len(&self) -> u64 {
            0
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
        fn describe(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn parses_both_versions() {
        let i = parse_info(&info_v2(r"C:\Users\Ann\cat.jpg")).unwrap();
        assert_eq!(i.original, r"C:\Users\Ann\cat.jpg");
        assert_eq!(i.size, 1234);
        assert_eq!(i.deleted_at, Some(1_767_225_600));

        let mut v1 = Vec::new();
        v1.extend(1u64.to_le_bytes());
        v1.extend(5u64.to_le_bytes());
        v1.extend(0u64.to_le_bytes());
        let mut name: Vec<u16> = r"D:\a.txt".encode_utf16().collect();
        name.resize(260, 0);
        for u in name {
            v1.extend(u.to_le_bytes());
        }
        assert_eq!(parse_info(&v1).unwrap().original, r"D:\a.txt");
        assert!(parse_info(b"not an info file at all, just text....").is_none());
    }

    #[test]
    fn renames_files_and_folders() {
        let bin = "$Recycle.Bin/S-1-5-21-1";
        let mut files = vec![
            file(
                &format!("{bin}/$IAB12CD.jpg"),
                info_v2(r"C:\Users\Ann\cat.jpg"),
            ),
            file(&format!("{bin}/$RAB12CD.jpg"), vec![1; 10]),
            file(&format!("{bin}/$IZZ99XX"), info_v2(r"C:\Users\Ann\Trip")),
            file(&format!("{bin}/$RZZ99XX/day1/a.jpg"), vec![2; 10]),
            file(&format!("{bin}/$RNOINFO.png"), vec![3; 10]),
        ];
        assert_eq!(restore_names(&Empty, &mut files), 2);
        assert_eq!(files[1].path, "Recycle Bin/C/Users/Ann/cat.jpg");
        assert_eq!(files[3].path, "Recycle Bin/C/Users/Ann/Trip/day1/a.jpg");
        assert_eq!(files[4].path, format!("{bin}/$RNOINFO.png"));
    }
}
