//! Refuse to write recovered data onto the volume or disk being recovered.

use crate::device::normalize_spec;
use anyhow::{bail, Context, Result};
use std::path::Path;

fn volume_letter(src: &str) -> Option<char> {
    let rest = src.strip_prefix(r"\\.\")?;
    let b = rest.as_bytes();
    (b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
        .then(|| (b[0] as char).to_ascii_uppercase())
}

fn physical_number(src: &str) -> Option<u32> {
    src.strip_prefix(r"\\.\")?
        .to_ascii_lowercase()
        .strip_prefix("physicaldrive")?
        .parse()
        .ok()
}

fn drive_letter_of(abs: &str) -> Option<char> {
    let s = abs.strip_prefix(r"\\?\").unwrap_or(abs);
    let b = s.as_bytes();
    (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic())
        .then(|| (b[0] as char).to_ascii_uppercase())
}

/// Physical disk number holding volume `letter` (Windows only).
pub fn disk_number_of_volume(letter: char) -> Option<u32> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(0x1 | 0x2)
            .open(format!(r"\\.\{letter}:"))
            .ok()?;
        let mut out = [0u8; 12];
        crate::device::platform::ioctl_out(
            &f,
            crate::device::platform::IOCTL_STORAGE_GET_DEVICE_NUMBER,
            &mut out,
        )
        .ok()?;
        Some(u32::from_le_bytes(out[4..8].try_into().ok()?))
    }
    #[cfg(not(windows))]
    {
        let _ = letter;
        None
    }
}

/// Errors if `out_dir` sits on the source volume or disk. Call this BEFORE creating
/// `out_dir`: it resolves the nearest existing ancestor, so nothing is written first.
pub fn check_output(src_spec: &str, out_dir: &Path) -> Result<()> {
    let src = normalize_spec(src_spec);
    let full = std::path::absolute(out_dir)
        .with_context(|| format!("cannot resolve output folder {}", out_dir.display()))?;
    let existing = full
        .ancestors()
        .find(|p| p.exists())
        .with_context(|| format!("no existing parent for {}", full.display()))?;
    let abs = std::fs::canonicalize(existing)
        .with_context(|| format!("cannot resolve output folder {}", out_dir.display()))?;
    let abs_s = abs.to_string_lossy();
    let out_letter = drive_letter_of(&abs_s);

    // A shadow copy is read-only, but filling its volume can make Windows delete the
    // oldest snapshots to make room, so the volume it belongs to counts as the source.
    let vol = volume_letter(&src).or_else(|| crate::device::shadow_volume_letter(src_spec));
    if let (Some(v), Some(o)) = (vol, out_letter) {
        if v == o {
            bail!(
                "output folder {} is on volume {v}:, the same volume being recovered. \
                 Writing there can overwrite the deleted data. Pick a folder on another drive.",
                abs_s
            );
        }
    }
    if let Some(n) = physical_number(&src) {
        match out_letter.and_then(disk_number_of_volume) {
            Some(d) if d == n => bail!(
                "output folder {} is on PhysicalDrive{n}, the same disk being recovered. \
                 Writing there can overwrite the deleted data. Pick a folder on another disk.",
                abs_s
            ),
            Some(_) => {}
            None => eprintln!(
                "warning: could not confirm that {abs_s} is on a different disk than {src}. \
                 Make sure it is."
            ),
        }
    }
    if src.starts_with("/dev/") {
        eprintln!("warning: make sure {} is not on {src}.", abs_s);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing() {
        assert_eq!(volume_letter(r"\\.\e:"), Some('E'));
        assert_eq!(volume_letter(r"\\.\PhysicalDrive1"), None);
        assert_eq!(physical_number(r"\\.\PhysicalDrive12"), Some(12));
        assert_eq!(drive_letter_of(r"\\?\D:\out"), Some('D'));
    }

    #[test]
    fn same_volume_refused() {
        let dir = tempfile::tempdir().unwrap();
        let abs = std::fs::canonicalize(dir.path()).unwrap();
        if let Some(l) = drive_letter_of(&abs.to_string_lossy()) {
            let err = check_output(&format!("{l}:"), dir.path()).unwrap_err();
            assert!(err.to_string().contains("same volume"));
            // A not-yet-existing folder is judged by its parent, and is not created.
            let missing = dir.path().join("a").join("b");
            assert!(check_output(&format!("{l}:"), &missing).is_err());
            assert!(!missing.exists());
        }
    }
}
