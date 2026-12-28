# Changelog

## 0.1.0 (unreleased)

First public version.

- Quick scan (undelete) for NTFS, FAT12/16/32, exFAT and ext2/3/4 with names, folders and
  dates. On ext, inodes, extent blocks and folders are read from old copies in the journal
- Lost partition scan (`undelete --lost`): searches the disk for leftover MFT records, FAT and
  exFAT folders, boot sectors, superblocks and their copies, and lists the files of formatted
  or deleted volumes with names and folders
- SSDs with TRIM: a warning when one is opened, and files whose place reads as zeros are
  marked `erased` instead of `good`
- Deep scan names files by what is in them: date and camera, document title, artist and
  title, program name. `--plain-names` and a setting turn it off
- NTFS: compressed files (LZNT1), and files whose run list is spread over several records
- Deep scan (carving) for 14 format families (40+ extensions) with format-aware end detection
- Disk imaging with bad-sector retries and a mapfile
- Integrity check and repair for JPEG, PNG, ZIP/Office and PDF
- Partly overwritten files are saved with the reused clusters zeroed, with "% intact"
- "Find lost copies" for overwritten files
- Salvage of overwritten photos: the camera's embedded preview is saved as `name.preview.jpg`
  (CLI `undelete`/`repair`, GUI recovery and preview panel)
- Windows thumbnail cache extraction: `frecov thumbs` and the "Windows thumbnails" button
- After imaging, the GUI opens the image as the source so scans read the copy
- Settings: separate Disk image, Preview, Activity log and About sections; imaging read size
- Preview before recovering: photos (incl. HEIC and camera RAW), a frame of a video, page 1 of
  a PDF, the text of Word/Excel/PowerPoint/OpenDocument and text files, audio length; "Open"
  copies any file to a temp folder on another drive and opens it in its own app
- Thumbnails in the results list, and a grid view to browse pictures, videos and documents
- Videos that give no frame say why (index missing at an offset, HEVC codec, no video track)
  and show the camera's own thumbnail file (Sony `C0001T01.JPG`, `.THM`) or a cover picture
- FAT32: a deleted file that was written around a file still on the disk is rebuilt from
  the free clusters when its structure (MP4 boxes, ZIP directory, JPEG/PNG/PDF end) checks
  out that way, instead of being zero-filled where the other file sits
- FAT and exFAT: a deleted file whose straight run doesn't fit its structure is also tried
  around other deleted files, and JPEG, PNG and ZIP/Office by searching the free clusters
- Deep scan: PNG and ZIP/Office files stored in pieces are rebuilt by their checksums
- A deep scan can go on after it was stopped: "Resume scan" in the GUI, `carve --resume`
  on the command line (also after a crash)
- A deep scan stops when the drive disconnects or nothing can be read for 256 MiB, instead
  of searching zeros; imaging stops on a disconnect and keeps its mapfile
- Desktop GUI with live dashboard, disk map, preview, settings and activity log
- Windows shadow copies as sources (administrator): `frecov drives` lists them, `shadow3`
  opens one, and a quick scan of it lists files gone from the live volume
- Deep scan rebuilds files stored in pieces, in any order on the disk. JPEG photos,
  baseline and progressive, are decoded (Huffman data only) and put back from up to 16
  pieces: cut points on cluster boundaries, joins judged by how well the brightness and
  colour continue from the row above, backtracking, a decode budget. Videos are joined
  with a `moov` index found at any byte; for H.264/HEVC every frame's NAL chain is
  checked and the data is followed across pieces, including videos whose boxes look
  whole. A cheap check keeps the cost low. `--whole-only` and a setting turn it off;
  `--decode-all` and "Decode every photo" also find a photo joined with the middle of
  another photo
- Recycle Bin: `$R…` files get their original names and folders from their `$I` records
- Deep scan: a first-byte prefilter and a read-ahead thread (stride 1 went from 129 s to
  3.9 s on a 2 GiB test image; sector stride 812 → 594 ms); smallest-file and
  unreadable-stretch limits are settings
- Settings: one page per topic (General, Scanning, Recovery, Disk image, Preview, Activity
  log, Advanced, About) with "Reset this page"; new advanced options for read-ahead,
  thumbnail threads and cache size
- CLI: `drives`, `info`, `undelete`, `carve`, `image`, `repair`, `thumbs`, `types`
