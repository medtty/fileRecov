# Architecture

```
src/
├── lib.rs              library root (used by both binaries and the tests)
├── device.rs           read-only sources: image files, volumes (E:), disks (diskN);
│                       sector-aligned reads, tolerant reads that skip bad sectors
├── reader.rs           buffered random-access reader over a Source
├── partition.rs        MBR / GPT parsing, filesystem detection (NTFS, FAT, exFAT, ext, ISO9660 …)
├── fs/
│   ├── mod.rs          FoundFile, data runs, status (good / partial / overwritten / erased)
│   ├── ntfs.rs         MFT walk: deleted records, data runs, $Bitmap reuse check
│   ├── lost.rs         formatted or deleted volumes: one pass over the disk for boot sectors,
│                       MFT records and folders, then the readers on what was found
│   ├── packed.rs       NTFS compressed files (LZNT1)
│   ├── ext.rs          ext2/3/4: inodes, extents, folders, old copies of them in the journal
│   ├── fat.rs          FAT12/16/32 directory walk, deleted entries, contiguity guess
│   ├── relayout.rs     other cluster layouts for deleted FAT/exFAT files that don't fit
│   ├── recycle.rs      Recycle Bin $I records: original names for $R files
│   ├── shape.rs        structure checks (MP4 boxes, ZIP directory, file tails) used to
│                       pick a deleted FAT file's cluster layout
│   └── exfat.rs        exFAT entry sets (0x05/0x40/0x41), allocation bitmap, FAT chains
├── carve/
│   ├── mod.rs          deep-scan loop: 4 MiB chunks read ahead on a second thread,
│                       first-byte prefilter, header match, carve
│   ├── sigs.rs         one entry per file type: header bytes + format-aware end finder
│   ├── jpegfrag.rs     JPEG Huffman check (baseline, progressive), multi-piece rebuild
│   ├── crcfrag.rs      PNG and ZIP in pieces: places the cuts by the files' checksums
│   ├── naming.rs       names for carved files from EXIF, ID3, MP4, PDF and Office metadata
│   ├── checkpoint.rs   how far a scan got, as text; a later scan goes on from it
│   └── mp4pair.rs      joins videos with a standalone moov, follows fragmented samples
├── repair.rs           integrity check and repair for JPEG, PNG, ZIP/Office, PDF;
│                       salvage of embedded camera previews from overwritten photos
├── thumbcache.rs       reads Windows Explorer thumbnail caches (thumbcache_*.db)
├── image.rs            ddrescue-style imaging with a mapfile and retry passes
├── safety.rs           refuses output on the source volume or disk
├── util.rs             sizes, offsets, CSV, safe path joining, unique file names
├── main.rs             CLI (`frecov`), built with clap
└── bin/frecov-gui/     desktop app (`frecov-gui`), built with egui/eframe
    ├── main.rs         entry point and shared data model (rows, jobs, messages)
    ├── app/            App state (mod.rs) and one file per screen:
    │                   header, setup, results (list + grid), preview_panel, recovered,
    │                   activity; jobs.rs starts background work; demo.rs has debug hooks
    ├── scan.rs         background workers: drive list, quick, lost partition and deep scan, imaging
    ├── recover.rs      background worker: copy out, report, check and repair
    ├── preview/        what the side panel and thumbnails show, read from the source:
    │                   mod.rs routes by type; docs.rs Office/text/PDF; video.rs explains
    │                   videos that give no frame; thumbs.rs list and grid thumbnails
    ├── winpreview.rs   Windows codecs: WIC images, Windows.Data.Pdf, Media Foundation frames
    ├── settings.rs     saved preferences and the settings page
    ├── theme.rs        colours, fonts, Windows title-bar colouring, app icon
    ├── widgets.rs      buttons, fields, toggles, badges, step bar, disk map
    └── platform.rs     elevation (UAC), clock, duration formatting
tests/
├── carve.rs            fake disk with every carve type, a source that disconnects, resuming
├── ext.rs              undelete on ext3/ext4 images made by fixtures/make_ext.py
├── fragments.rs        JPEGs, PNGs, ZIPs and videos in pieces, a FAT volume fragmented by fatfs
└── stress.rs           ignored: real files cut at random (FRECOV_STRESS_DIR), with a score
assets/                 app icon (embedded into the GUI at build time)
docs/                   screenshots, design brief, this file
```

## How a scan flows

1. **Open** a source read-only (`DiskSource::open`), read the partition table, detect each
   filesystem.
2. **Quick scan** asks the filesystem reader for deleted entries. Each `FoundFile` has a
   name, path, dates and a list of data runs. Runs whose clusters are now used by other
   files are marked as zero runs, which gives the `partial` / `overwritten` status and
   the "N% intact" figure.
   **Lost partition scan** (`fs::lost`) reads everything today's filesystems don't use.
   A boot sector (or its copy), or the first two MFT records with the place of
   `$MFTMirr`, gives a volume that opens and is read whole. MFT records of no such volume
   are grouped by record number; the volume start and cluster size are those that put the
   headers of files where the records say. Two FAT folders give both, since each names its
   own cluster. Space used today is then taken out of every file, and a file whose first
   bytes don't fit its type is `overwritten`.
3. **Deep scan** reads the range sequentially in 4 MiB chunks, the next one on a second
   thread while the current one is searched. A 256-entry table of possible first bytes
   rejects most offsets with one lookup; the rest are checked against all signatures, and on a match lets that type's end finder walk the format's
   own structure (JPEG markers, PNG chunks, MP4 boxes, ZIP central directory …) to find
   the exact length. The chunk already in memory is reused, so walking a file costs no
   extra disk reads. On FAT, exFAT and ext, clusters in use can be skipped (free space
   only). After each chunk the state goes into `Opts::checkpoint`: the offset, and what is
   kept for later (video starts and indexes, space of files found whole).
4. **Recover** copies each selected file to the output folder (never on the source
   drive), writes `recover_report.csv`, then runs `repair::check` and, for damaged files,
   writes `name.repaired.ext` / `name.thumbnail.jpg` next to the original.
   Files in pieces: a JPEG whose picture data shows a stray marker, restart markers
   out of order or an empty or text sector (or every JPEG, with `decode_all`) is
   decoded (Huffman codes only; progressive refinement scans track which coefficients
   are nonzero). If that fails, `jpegfrag::rebuild` searches a window around the photo,
   a small one first: the piece is cut at a cluster boundary (from `fs::cluster_grids`)
   and every cluster in the window that is not part of a sound photo is tried as the
   next piece. A join is scored by the DC values after it: their distance from the
   blocks above, compared with that of the two rows before the join. Good joins are
   followed at once, at most one weak one is allowed, and a result made mostly of
   single clusters is thrown away as chance. Saved decoder states and an undo log let
   each attempt resume instead of decoding from the start.
   For videos, every `moov` box is noted, at any byte offset. A `ftyp` + `mdat` with no
   index after it is matched after the scan with an index whose samples start and end
   within 1 MiB of its data. Each H.264/HEVC sample's NAL length chain is checked where
   the index puts it; where it fails, the next samples are searched for at the same
   place within a cluster, forward and then backward, and the file is cut over at the
   boundary that best explains the clusters on both sides. A frame that can't be made
   whole is given up, a few per video at most. Videos whose boxes are in place get a
   sparse check of their frames (`mp4pair::recheck`).
   PNG chunks and ZIP entries carry a CRC. `crcfrag::rebuild` follows them until one is
   wrong, tries every cluster shift nearby that puts a plausible header where the next
   record is due, and finds the cut by combining the CRCs of the old and new sides (or by
   unpacking, for deflated entries). The size of an entry that doesn't state it is looked
   up in the ZIP directory.
   `Found::more` holds the pieces after the first.
   Shadow copies open like volumes (`\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`);
   their quick scan keeps files that are deleted in the snapshot or missing from the live
   volume (`fs::keep_gone_from`). `$R` files from an emptied Recycle Bin are renamed from
   their `$I` records (`fs::recycle`).
5. **Find lost copies** matches overwritten files against deep-scan results by type and
   exact size, and recovers the carved copy under the original name.

The GUI runs every step on a background thread that sends `Msg` values over a channel;
the UI thread only drains the channel and draws, so it stays responsive during scans.
