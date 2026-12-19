# Changelog

## 0.1.0 (unreleased)

First public version.

- Quick scan (undelete) for NTFS, FAT12/16/32 and exFAT with names, folders and dates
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
- A deep scan stops when the drive disconnects or nothing can be read for 256 MiB, instead
  of searching zeros; imaging stops on a disconnect and keeps its mapfile
- Desktop GUI with live dashboard, disk map, preview, settings and activity log
- Windows shadow copies as sources (administrator): `frecov drives` lists them, `shadow3`
  opens one, and a quick scan of it lists files gone from the live volume
- Deep scan rebuilds files stored in pieces. JPEG photos, baseline and progressive,
  with or without restart markers, are validated by decoding the Huffman data and put
  back from up to 8 pieces (cut points on cluster boundaries, backtracking, a decode
  budget that grows with the photo). Camera videos are joined with a `moov` index found
  elsewhere; for H.264/HEVC every sample's NAL chain is checked and the data is followed
  across fragments. A cheap check keeps the cost low (256 MiB of photos: 0.20 s
  without, 0.29 s with). `--whole-only` and a setting turn it off; `--decode-all` and
  "Decode every photo" also find a photo joined with the middle of another photo
- Recycle Bin: `$R…` files get their original names and folders from their `$I` records
- Deep scan: a first-byte prefilter and a read-ahead thread (stride 1 went from 129 s to
  3.9 s on a 2 GiB test image; sector stride 812 → 594 ms); smallest-file and
  unreadable-stretch limits are settings
- Settings: one page per topic (General, Scanning, Recovery, Disk image, Preview, Activity
  log, Advanced, About) with "Reset this page"; new advanced options for read-ahead,
  thumbnail threads and cache size
- CLI: `drives`, `info`, `undelete`, `carve`, `image`, `repair`, `thumbs`, `types`
