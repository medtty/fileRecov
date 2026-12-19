# Architecture

```
src/
├── lib.rs              library root (used by both binaries and the tests)
├── device.rs           read-only sources: image files, volumes (E:), disks (diskN);
│                       sector-aligned reads, tolerant reads that skip bad sectors
├── reader.rs           buffered random-access reader over a Source
├── partition.rs        MBR / GPT parsing, filesystem detection (NTFS, FAT, exFAT, ISO9660 …)
├── fs/
│   ├── mod.rs          FoundFile, data runs, status (good / partial / overwritten)
│   ├── ntfs.rs         MFT walk: deleted records, data runs, $Bitmap reuse check
│   ├── fat.rs          FAT12/16/32 directory walk, deleted entries, contiguity guess
│   ├── recycle.rs      Recycle Bin $I records: original names for $R files
│   ├── shape.rs        structure checks (MP4 boxes, ZIP directory, file tails) used to
│                       pick a deleted FAT file's cluster layout
│   └── exfat.rs        exFAT entry sets (0x05/0x40/0x41), allocation bitmap, FAT chains
├── carve/
│   ├── mod.rs          deep-scan loop: 4 MiB chunks read ahead on a second thread,
│                       first-byte prefilter, header match, carve
│   ├── sigs.rs         one entry per file type: header bytes + format-aware end finder
│   ├── jpegfrag.rs     JPEG Huffman check (baseline, progressive), multi-piece rebuild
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
    ├── scan.rs         background workers: drive list, quick scan, deep scan, imaging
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
├── carve.rs            fake disk with every carve type, a source that disconnects
└── fragments.rs        JPEGs and videos in pieces, a FAT volume fragmented by fatfs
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
3. **Deep scan** reads the range sequentially in 4 MiB chunks, the next one on a second
   thread while the current one is searched. A 256-entry table of possible first bytes
   rejects most offsets with one lookup; the rest are checked against all signatures, and on a match lets that type's end finder walk the format's
   own structure (JPEG markers, PNG chunks, MP4 boxes, ZIP central directory …) to find
   the exact length. The chunk already in memory is reused, so walking a file costs no
   extra disk reads. On FAT, clusters in use can be skipped (free space only).
4. **Recover** copies each selected file to the output folder (never on the source
   drive), writes `recover_report.csv`, then runs `repair::check` and, for damaged files,
   writes `name.repaired.ext` / `name.thumbnail.jpg` next to the original.
   Files in pieces: a JPEG whose picture data shows a stray marker, restart markers
   out of order or an empty sector (or every JPEG, with `decode_all`) is decoded
   (Huffman codes only; progressive refinement scans track which coefficients are
   nonzero). If the decode fails, the piece is cut at one of the cluster boundaries
   before the error (from `fs::cluster_grids`) and the next piece's start is tried at
   every following boundary: a start that ends the photo wins at once, starts that
   decode on for a cluster or more are followed afterwards, recursively, up to 8
   pieces and a decode budget. Decoder states saved every 256 KiB let each attempt
   resume instead of decoding from the start. When the data decodes to the end but
   has the wrong number of blocks, `hidden_join` finds the join by a jump in the DC
   values between rows. A camera video (`ftyp` + `mdat` with no `moov` after it) is
   kept aside, and so is every `moov` box found on its own; after the scan each video
   is matched with an index whose samples start at its `mdat` data and end within
   1 MiB of its end. For H.264/HEVC tracks each sample's NAL length chain is checked
   where the index puts it; where it fails, the next samples are searched for at
   cluster-aligned shifts further on and the file is cut over at a boundary.
   `Found::more` holds the pieces after the first.
   Shadow copies open like volumes (`\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN`);
   their quick scan keeps files that are deleted in the snapshot or missing from the live
   volume (`fs::keep_gone_from`). `$R` files from an emptied Recycle Bin are renamed from
   their `$I` records (`fs::recycle`).
5. **Find lost copies** matches overwritten files against deep-scan results by type and
   exact size, and recovers the carved copy under the original name.

The GUI runs every step on a background thread that sends `Msg` values over a channel;
the UI thread only drains the channel and draws, so it stays responsive during scans.
