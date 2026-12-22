//! Partition tables (MBR with extended partitions, GPT) and filesystem detection.

use crate::device::{read_exact_at, Source};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsKind {
    Ntfs,
    Fat12,
    Fat16,
    Fat32,
    ExFat,
    Ext,
    BitLocker,
    Iso9660,
    Unknown,
}

impl FsKind {
    pub fn name(self) -> &'static str {
        match self {
            FsKind::Ntfs => "NTFS",
            FsKind::Fat12 => "FAT12",
            FsKind::Fat16 => "FAT16",
            FsKind::Fat32 => "FAT32",
            FsKind::ExFat => "exFAT",
            FsKind::Ext => "ext2/3/4",
            FsKind::BitLocker => "BitLocker",
            FsKind::Iso9660 => "ISO9660 (live/installer image)",
            FsKind::Unknown => "unknown",
        }
    }
    /// Supported by `undelete` in this version.
    pub fn undelete_supported(self) -> bool {
        matches!(
            self,
            FsKind::Ntfs
                | FsKind::Fat12
                | FsKind::Fat16
                | FsKind::Fat32
                | FsKind::ExFat
                | FsKind::Ext
        )
    }
}

#[derive(Clone, Debug)]
pub struct Partition {
    pub index: usize,
    pub start: u64,
    pub len: u64,
    pub scheme: &'static str,
    pub kind: String,
    pub name: String,
    pub fs: FsKind,
}

pub fn detect_fs(src: &dyn Source, off: u64) -> FsKind {
    let mut b = [0u8; 512];
    if read_exact_at(src, off, &mut b).is_err() {
        return FsKind::Unknown;
    }
    match &b[3..11] {
        b"NTFS    " => return FsKind::Ntfs,
        b"EXFAT   " => return FsKind::ExFat,
        b"-FVE-FS-" => return FsKind::BitLocker,
        _ => {}
    }
    if let Some(k) = crate::fs::fat::probe(&b) {
        return k;
    }
    let mut e = [0u8; 2];
    if read_exact_at(src, off + 1024 + 56, &mut e).is_ok() && e == [0x53, 0xEF] {
        return FsKind::Ext;
    }
    let mut cd = [0u8; 5];
    if read_exact_at(src, off + 0x8001, &mut cd).is_ok() && &cd == b"CD001" {
        return FsKind::Iso9660;
    }
    FsKind::Unknown
}

/// Find partitions. A source that is itself a filesystem (a volume or partition image)
/// is returned as one "whole volume" entry.
pub fn scan(src: &dyn Source) -> Vec<Partition> {
    let fs0 = detect_fs(src, 0);
    // A hybrid ISO (Ubuntu USB stick) also carries a partition table: list that instead.
    if fs0 != FsKind::Unknown && fs0 != FsKind::Iso9660 {
        return vec![Partition {
            index: 1,
            start: 0,
            len: src.len(),
            scheme: "none",
            kind: "whole volume".into(),
            name: String::new(),
            fs: fs0,
        }];
    }
    let whole = |fs| {
        vec![Partition {
            index: 1,
            start: 0,
            len: src.len(),
            scheme: "none",
            kind: "whole volume".into(),
            name: String::new(),
            fs,
        }]
    };
    let mut s0 = [0u8; 512];
    if read_exact_at(src, 0, &mut s0).is_err() || s0[510..512] != [0x55, 0xAA] {
        return if fs0 == FsKind::Iso9660 {
            whole(fs0)
        } else {
            vec![]
        };
    }
    let protective = (0..4).any(|i| s0[446 + 16 * i + 4] == 0xEE);
    if protective {
        let g = gpt(src);
        if !g.is_empty() {
            return g;
        }
    }
    let m = mbr(src, &s0);
    if m.is_empty() && fs0 == FsKind::Iso9660 {
        return whole(fs0);
    }
    m
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn mbr_type_name(t: u8) -> String {
    match t {
        0x01 => "FAT12".into(),
        0x04 | 0x06 | 0x0E => "FAT16".into(),
        0x07 => "NTFS/exFAT".into(),
        0x0B | 0x0C => "FAT32".into(),
        0x27 => "Windows recovery".into(),
        0x82 => "Linux swap".into(),
        0x83 => "Linux".into(),
        0xAF => "HFS+".into(),
        _ => format!("type 0x{t:02X}"),
    }
}

fn mbr(src: &dyn Source, s0: &[u8; 512]) -> Vec<Partition> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<Partition>, lba: u64, cnt: u64, t: u8| {
        let start = lba * 512;
        out.push(Partition {
            index: out.len() + 1,
            start,
            len: cnt * 512,
            scheme: "MBR",
            kind: mbr_type_name(t),
            name: String::new(),
            fs: detect_fs(src, start),
        });
    };
    for i in 0..4 {
        let e = &s0[446 + 16 * i..446 + 16 * (i + 1)];
        let (t, lba, cnt) = (e[4], le32(e, 8) as u64, le32(e, 12) as u64);
        if t == 0 || cnt == 0 {
            continue;
        }
        if matches!(t, 0x05 | 0x0F | 0x85) {
            let ext_start = lba;
            let mut cur = ext_start;
            for _ in 0..128 {
                let mut ebr = [0u8; 512];
                if read_exact_at(src, cur * 512, &mut ebr).is_err() || ebr[510..512] != [0x55, 0xAA]
                {
                    break;
                }
                let l = &ebr[446..462];
                if l[4] != 0 && le32(l, 12) != 0 {
                    push(&mut out, cur + le32(l, 8) as u64, le32(l, 12) as u64, l[4]);
                }
                let n = &ebr[462..478];
                if matches!(n[4], 0x05 | 0x0F | 0x85) && le32(n, 8) != 0 {
                    cur = ext_start + le32(n, 8) as u64;
                } else {
                    break;
                }
            }
        } else {
            push(&mut out, lba, cnt, t);
        }
    }
    out
}

fn fmt_guid(g: &[u8]) -> String {
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        le32(g, 0),
        u16::from_le_bytes([g[4], g[5]]),
        u16::from_le_bytes([g[6], g[7]]),
        g[8],
        g[9],
        g[10],
        g[11],
        g[12],
        g[13],
        g[14],
        g[15]
    )
}

fn gpt_type_name(guid: &str) -> String {
    match guid {
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7" => "Basic data".into(),
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" => "EFI system".into(),
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => "Microsoft reserved".into(),
        "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC" => "Windows recovery".into(),
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4" => "Linux".into(),
        "7C3457EF-0000-11AA-AA11-00306543ECAC" => "APFS".into(),
        "48465300-0000-11AA-AA11-00306543ECAC" => "HFS+".into(),
        g => g.to_string(),
    }
}

fn gpt(src: &dyn Source) -> Vec<Partition> {
    for ss in [512u64, 4096] {
        let mut h = [0u8; 92];
        if read_exact_at(src, ss, &mut h).is_err() || &h[0..8] != b"EFI PART" {
            continue;
        }
        let ent_lba = le64(&h, 72);
        let count = le32(&h, 80).min(1024) as u64;
        let esz = le32(&h, 84) as u64;
        if !(128..=4096).contains(&esz) {
            continue;
        }
        let mut tbl = vec![0u8; (count * esz) as usize];
        if read_exact_at(src, ent_lba * ss, &mut tbl).is_err() {
            continue;
        }
        let mut out = Vec::new();
        for i in 0..count as usize {
            let e = &tbl[i * esz as usize..(i + 1) * esz as usize];
            if e[0..16].iter().all(|&b| b == 0) {
                continue;
            }
            let first = le64(e, 32);
            let last = le64(e, 40);
            if last < first {
                continue;
            }
            let name: String = char::decode_utf16(
                e[56..128]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .take_while(|&c| c != 0),
            )
            .map(|r| r.unwrap_or('?'))
            .collect();
            let start = first * ss;
            out.push(Partition {
                index: out.len() + 1,
                start,
                len: (last - first + 1) * ss,
                scheme: "GPT",
                kind: gpt_type_name(&fmt_guid(&e[0..16])),
                name,
                fs: detect_fs(src, start),
            });
        }
        return out;
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::MemSource;

    #[test]
    fn mbr_with_extended() {
        let mut d = vec![0u8; 4 << 20];
        let mut set = |sec: usize, slot: usize, t: u8, lba: u32, cnt: u32| {
            let o = sec * 512 + 446 + slot * 16;
            d[o + 4] = t;
            d[o + 8..o + 12].copy_from_slice(&lba.to_le_bytes());
            d[o + 12..o + 16].copy_from_slice(&cnt.to_le_bytes());
            d[sec * 512 + 510] = 0x55;
            d[sec * 512 + 511] = 0xAA;
        };
        set(0, 0, 0x07, 2048, 1000);
        set(0, 1, 0x0F, 4000, 4000);
        set(4000, 0, 0x83, 63, 500); // logical 1 at 4063
        set(4000, 1, 0x05, 1000, 900); // next EBR at 5000
        set(5000, 0, 0x0B, 63, 300); // logical 2 at 5063
        let p = scan(&MemSource(d));
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].start, 2048 * 512);
        assert_eq!(p[1].start, 4063 * 512);
        assert_eq!(p[2].start, 5063 * 512);
        assert_eq!(p[2].kind, "FAT32");
    }

    #[test]
    fn guid_format() {
        let g = [
            0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26,
            0x99, 0xC7,
        ];
        assert_eq!(gpt_type_name(&fmt_guid(&g)), "Basic data");
    }
}
