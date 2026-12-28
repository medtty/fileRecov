<p align="center">
  <img src="assets/logo/icon-128.png" width="96" alt="frecov logo">
</p>

<h1 align="center">frecov</h1>

<p align="center">
  Free, open-source file recovery for Windows.<br>
  Undelete from NTFS, FAT, exFAT and ext4, carve files from raw disks, image failing drives,
  and check or repair what comes back.
</p>

<p align="center">
  <a href="https://github.com/medtty/fileRecov/actions/workflows/ci.yml"><img src="https://github.com/medtty/fileRecov/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License">
  <img src="https://img.shields.io/badge/platform-Windows-0078d4" alt="Platform">
</p>

<p align="center">
  <img src="docs/screenshots/results-grid.png" alt="Results of a quick scan shown as thumbnails" width="900">
</p>

## Lost something? Read this first

Stop using the drive. Every file saved to it, including photos the camera takes or
updates Windows installs, can land on the space your deleted files still occupy. Don't
install frecov or save recovered files to that drive.

frecov never writes to the drive it recovers from. It opens it read-only and refuses to
save recovered files anywhere on it.

## What it does

| | |
|---|---|
| **Quick scan** | Reads the filesystem's own records (NTFS MFT, FAT and exFAT directories, the ext4 journal), so deleted files come back with their names, folders and dates. Takes seconds. Files from an emptied Recycle Bin get their original names back. |
| **Lost partition scan** | For a formatted drive or a deleted partition. Searches the whole disk for what the old filesystem left behind (NTFS file records, FAT and exFAT folders, spare boot sectors and superblocks) and lists its files with names and folders. |
| **Deep scan** | Searches the raw disk for file signatures. Works when nothing is left of the filesystem. Photos are named by date and camera, documents by title, songs by artist, where the file says so. Each format is parsed to find where the file really ends. Photos, camera videos and ZIP/Office files stored in pieces are put back together. A stopped scan can go on later. |
| **Preview before recovering** | Click a file to see it, read straight from the drive: photos (also HEIC and camera RAW), a frame of a video, page 1 of a PDF, the text of Word, Excel, PowerPoint and text files. Browse everything as a grid of thumbnails. |
| **Disk image** | Copies a failing drive to an image file first: the good areas, then retries of the bad ones, with a mapfile, like GNU ddrescue. Scans then read the copy. |
| **Check and repair** | Checks recovered JPEG, PNG, PDF, ZIP and Office files and writes repaired copies of damaged ones. |
| **Help with overwritten files** | Scans Windows shadow copies, finds other copies of the same file, saves the preview a camera keeps at the end of each photo, and pulls thumbnails out of Windows' cache. |

## Download

Get `frecov-…-windows-x64.zip` from the [Releases](https://github.com/medtty/fileRecov/releases)
page and unzip it on a drive other than the one you are recovering from. There is no
installer. The zip holds two programs:

- `frecov-gui.exe`, the desktop app
- `frecov.exe`, the command-line tool

Memory cards and USB sticks usually open without admin rights. Internal disks and whole
physical disks need them; the app has a **Restart as admin** button.

## Using the app

1. **Pick the drive** at the top, or an image file.
2. **Say what happened.** Deleted files get a quick scan. A formatted drive or a missing
   partition gets a lost partition scan. Files neither finds get a deep scan. A drive that
   clicks, disconnects or reads slowly gets imaged first.
3. **Choose where to save**, on another drive.
4. **Start.** Results arrive as they are found. Click one to preview it, tick what you
   want and press **Recover**.

<p align="center">
  <img src="docs/screenshots/deep-scan-results.png" alt="Files found by a deep scan" width="860">
</p>

While a scan runs you see its speed, time left, how many signatures matched, and a map of
the disk showing what was searched and where files were found. If the drive stops
responding, the scan stops and says so instead of carrying on through unreadable space.
A deep scan that was stopped goes on with **Resume scan**, as long as the window stays
open. On the command line, `frecov carve -o <folder>` saves how far it got every few
seconds; the same command with `--resume` goes on from there, also after a crash or a
restart.
The activity log at the bottom shows what happens underneath and can be saved.

Each result has a status:

| Status | Meaning |
|---|---|
| `good` | None of the file's space has been reused. It should come back intact. |
| `partial · N% intact` | Some of its space now belongs to other files. Those parts are saved as zeros, never as another file's data. |
| `overwritten` | All of its space was reused. See [Overwritten files](#overwritten-files). |
| `erased` | Its place on the disk holds only zeros. See [SSDs](#ssds). |
| `carved` | Found by a deep scan. The old name is lost: it is named by what is in the file (`2024-07-14_18-32-05_Canon EOS R6_00012a4000.jpg`), or only by its position on the disk. |
| `copy found` | An overwritten file for which **Find lost copies** found an intact copy. |

<p align="center">
  <img src="docs/screenshots/preview-pdf.png" alt="Preview of a deleted PDF before recovery" width="860">
</p>

The gear button opens the settings, one page per topic: general, scanning, recovery, disk
image, preview, activity log and advanced (read-ahead, thumbnail threads, when to give up
on unreadable stretches).

## SSDs

When a file on an SSD is deleted, Windows usually tells the drive so (TRIM), and the drive
soon returns zeros in its place. Formatting does the same for the whole partition. No
software can bring that data back. frecov says so when you open such a drive, and marks
files that read as zeros `erased`, so you don't recover empty files. What can still help is
a shadow copy, the Windows thumbnail cache, or a backup. Memory cards, USB sticks and hard
disks mostly don't do this.

## Overwritten files

When new data was written over a file, those bytes are gone, and no tool can bring them
back. These are the things that still help:

- **Shadow copies.** Windows keeps snapshots of the system drive for System Restore and
  Previous versions, often for weeks. A file deleted and overwritten since then is still
  whole inside the snapshot. Run frecov as administrator and the snapshots show up in the
  source list (`shadow3` on the command line); a quick scan of one lists the files that
  are deleted in it or gone from the drive today. Save them to another drive: filling the
  snapshot's own drive makes Windows delete old snapshots.
- **Partly overwritten files** are saved with the lost parts as zeros. Photos and videos
  often still open, and the repair step trims them to what survived.
- **Find lost copies** deep-scans for a file of the same type and exact size. It catches
  copies made before the delete: an older save, a moved file, a photo that was also
  exported.
- **Camera previews.** Most cameras store a screen-sized copy of each photo (around
  1600×1080) at the end of the file. When only the start was overwritten, frecov saves it
  as `name.preview.jpg`.
- **Windows thumbnails.** Explorer keeps a thumbnail of every picture and video it has
  shown, in `%LOCALAPPDATA%\Microsoft\Windows\Explorer\thumbcache_*.db`, and they stay
  there after the file is gone. If you ever opened the folder in Explorer, a small copy
  is probably still on your PC. The cache has no file names, so they are saved as
  `<width>x<height>_<id>.jpg`.
- **Files in pieces.** A deep scan normally assumes a file is stored in one run, but a
  file written into the gaps between other files is split. For JPEG photos (baseline
  and progressive, with or without restart markers), frecov decodes the picture data;
  where it stops making sense, the cut is moved to a cluster boundary and the clusters
  around it, before and after, are tried as the next piece (up to 16). A piece fits if
  the brightness and colour carry on from the row above, and the result is kept only if
  the whole picture decodes and ends exactly where it should. For H.264 and HEVC video,
  frecov finds the index (`moov`), checks every frame where the index says it is, and
  where the frames stop making sense looks for the rest elsewhere on the disk. Rebuilt
  files are marked with the offset of every piece. PNG, ZIP and Office files carry
  checksums: where one is wrong, the clusters nearby that would continue the file are
  tried until it is right. Turn it all off in Settings › Scanning
  or with `frecov carve --whole-only`.

  What it can't do: a photo joined with the middle of another photo can look whole, so
  it is only found with **Decode every photo** (Settings › Scanning, `--decode-all`),
  which decodes at about 70 MB/s. A cut inside a video frame can't always be placed
  exactly, and a frame that lost a whole piece can't be repaired: a few frames may show
  damage. A video whose index is gone, itself split, or never written because recording
  stopped abruptly can't be put back together this way. In a PNG or ZIP, one part (a
  PNG chunk, a file inside the ZIP) that was itself cut in more than one place can't be
  either: a ZIP holding one big file rarely comes back, a document with many parts often
  does. Tested with photos and videos
  from common encoders cut at random (`tests/stress.rs`) and a FAT volume fragmented by
  a real allocator, but no real fragmented card yet.
- **Videos without an index.** A video recovered without its end usually can't play,
  because players need the index stored there. The preview tells you when that is the
  case. The frames before the break are still in the file, and
  [untrunc](https://github.com/anthwlock/untrunc) can rebuild the index from a working
  clip recorded by the same camera.

After every recovery the files are checked. The recovered file is never changed; repaired
versions are written next to it:

| Type | Check | Repair |
|---|---|---|
| JPEG | markers up to the end-of-image marker; blocks of zeros in the picture | a copy cut at the damage so viewers show the intact part; the small EXIF thumbnail |
| PNG | checksum of every chunk | a copy cut after the last good chunk |
| ZIP, DOCX, XLSX, PPTX, ODT, EPUB | checksum of every entry | a copy rebuilt from the entries that still match |
| PDF | end marker and cross-reference table | the cross-reference rebuilt from the objects that survived |

## Command line

```powershell
frecov drives                                  # list disks and volumes
frecov info E:                                 # partitions and filesystems
frecov undelete E: -o F:\rescue\undeleted      # quick scan
frecov undelete disk1 --lost -o F:\rescue\lost # after a format or a deleted partition
frecov carve E: -o F:\rescue\carved -t jpg,pdf # deep scan, only some types
frecov image disk1 F:\rescue\card.img          # image a failing drive
frecov repair F:\rescue                        # check and repair recovered files
frecov thumbs -o F:\rescue\thumbs              # save Windows' cached thumbnails
frecov types                                   # file types the deep scan knows
```

A source is a volume (`E:`), a whole disk (`disk1`) or an image file. Without `-o`,
`undelete` and `carve` only list what they find. `frecov help <command>` shows every
option.

For a failing or important drive, image it once and scan the image as often as you like:

```powershell
frecov image disk1 F:\rescue\card.img
frecov undelete F:\rescue\card.img -o F:\rescue\undeleted
frecov carve F:\rescue\card.img -o F:\rescue\carved
```

## Supported

**Quick scan:** NTFS (also compressed files), FAT12, FAT16, FAT32 and exFAT (SD cards
over 32 GB, most cameras), ext3 and ext4 (Linux). ext2 is read too, but has no journal,
so little is found there.

**Lost partition scan:** the same filesystems. ext2/3/4 only while its first folder and one
superblock survive, so not after a format.

**Deep scan:**

| Family | Extensions |
|---|---|
| Images | jpg, png, gif, bmp, tif, webp, heic, avif |
| Camera RAW | cr2, nef, arw, dng, pef, srw |
| Documents | pdf, docx, xlsx, pptx, odt, ods, odp, epub, doc, xls, ppt, msg, vsd |
| Archives | zip, 7z, jar, apk |
| Audio and video | mp4, mov, m4a, m4v, 3gp, mp3, wav, avi |
| Other | sqlite, exe, dll |

**Known limits**

- Apart from JPEG, PNG, ZIP/Office and H.264/HEVC videos, a deep scan reads each file as
  one continuous piece. Others that were stored in fragments come out damaged; the
  repair step saves what it can.
- On FAT, deleting a file erases the map of where its pieces were. frecov first assumes
  one run; if the file's own structure (MP4, ZIP/Office, JPEG, PNG, PDF) says that is
  wrong, it tries skipping over files that are still there, then over other deleted
  files, then (JPEG, PNG, ZIP/Office) searches the free clusters nearby. For other types
  nothing tells whether the guess is right.
- After a format, a lost partition scan finds what the new filesystem has not written over.
  Without the old file table, a FAT or exFAT folder that was stored in pieces comes back
  only in part, and so does a file in pieces. exFAT folders don't say where they are, so
  they can only be read if the drive was formatted with the same cluster size again, or a
  copy of the old boot sector is left. The folder names above a found folder may be lost
  (`$Orphan/folder_…`). Tested on volumes the tests build, not yet on a real formatted
  drive.
- On ext4, deleting a file erases where it was. The names and places come from old copies
  in the journal, which newer changes overwrite, so only recent deletes come back with
  their names. Stop using the drive at once; for the rest there is the deep scan. Tested
  on volumes made with e2fsprogs, not yet on a disk from daily use.
- Files encrypted by Windows (EFS) or ext4 can't be read without the owner's key.
- macOS filesystems (APFS, HFS+) can only be deep-scanned.
- Some previews need free codecs from the Microsoft Store: HEIF Image Extensions for
  HEIC, HEVC Video Extensions for many phone videos, Raw Image Extension for RAW files
  without an embedded preview.

## Building from source

You need [Rust](https://rustup.rs) (stable).

```powershell
git clone https://github.com/medtty/fileRecov
cd fileRecov
cargo build --release
cargo test
```

The programs end up in `target\release\`. The library and the command-line tool also
build on Linux: `cargo build --release --no-default-features`.

The tests build their own disks: NTFS volumes byte by byte, formatted and deleted ones, FAT12/16/32 images with
deleted and fragmented files, exFAT volumes, ext3 and ext4 volumes with wiped inodes
(`tests/fixtures/make_ext.py`), a fake disk holding every deep-scan type, a
drive with bad sectors and one that disconnects, and intact, cut-short and corrupted
samples of every format the repair step handles.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how the code is laid out and
[CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request.

## Credits

The interface is built with [egui](https://github.com/emilk/egui), with
[Phosphor](https://phosphoricons.com) icons via `egui-phosphor`. Fonts are
[Inter Tight](https://github.com/rsms/inter-tight) and
[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono), both under the SIL Open
Font License (copies in `assets/fonts/`). The approach owes a lot to TestDisk, PhotoRec
and GNU ddrescue.

## License

MIT or Apache-2.0, at your option: [LICENSE-MIT](LICENSE-MIT),
[LICENSE-APACHE](LICENSE-APACHE).
