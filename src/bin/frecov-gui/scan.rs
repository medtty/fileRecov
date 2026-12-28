//! Background workers that read the source: drive listing, quick scan (filesystem
//! undelete), deep scan (signature carving) and disk imaging.

use super::*;

/// Disks, volumes and (as administrator, if `shadows`) Windows shadow copies.
pub(crate) fn list_drives(shadows: bool) -> (Vec<DriveEntry>, bool) {
    let mut v = Vec::new();
    let mut admin = true;
    for n in 0..32 {
        match DiskSource::open(&format!("disk{n}")) {
            Ok(d) => {
                let parts = partition::scan(&d);
                let fs: Vec<&str> = parts
                    .iter()
                    .filter(|p| p.fs != FsKind::Unknown)
                    .map(|p| p.fs.name())
                    .collect();
                v.push(DriveEntry {
                    spec: format!("disk{n}"),
                    label: format!(
                        "Disk {n} (whole) · {} · {}",
                        human(d.len()),
                        if fs.is_empty() {
                            "unknown".into()
                        } else {
                            fs.join(", ")
                        }
                    ),
                });
            }
            Err(e) => {
                if e.root_cause()
                    .downcast_ref::<std::io::Error>()
                    .map(|e| e.kind())
                    == Some(std::io::ErrorKind::PermissionDenied)
                {
                    admin = false;
                }
            }
        }
    }
    for l in b'A'..=b'Z' {
        let l = l as char;
        if !Path::new(&format!("{l}:\\")).exists() {
            continue;
        }
        let on = safety::disk_number_of_volume(l)
            .map(|n| format!(" · on disk {n}"))
            .unwrap_or_default();
        let label = match DiskSource::open(&format!("{l}:")) {
            Ok(d) => format!(
                "{l}: · {} · {}{on}",
                human(d.len()),
                partition::detect_fs(&d, 0).name()
            ),
            Err(_) => format!("{l}: · needs administrator{on}"),
        };
        v.push(DriveEntry {
            spec: format!("{l}:"),
            label,
        });
    }
    if admin && shadows {
        for s in frecov::device::list_shadow_copies() {
            let of = s.letter.map(|l| format!("{l}: ")).unwrap_or_default();
            v.push(DriveEntry {
                spec: s.spec(),
                label: format!("{of}snapshot · {} · shadow copy {}", s.created, s.number),
            });
        }
    }
    (v, admin)
}

pub(crate) fn range_of(src: &dyn Source, parts: &[Partition], sel: Option<usize>) -> (u64, u64) {
    match sel.and_then(|n| parts.iter().find(|p| p.index == n)) {
        Some(p) => (p.start, (p.start + p.len).min(src.len())),
        None => (0, src.len()),
    }
}

/// What a quick scan lists.
pub(crate) struct QuickOpts {
    pub include_live: bool,
    /// Give `$R…` files from an emptied Recycle Bin their original names.
    pub recycle_names: bool,
    /// The source is a shadow copy of this volume: list what is gone from it now.
    pub shadow_of: Option<char>,
    /// Look for files whose place holds only zeros.
    pub check_erased: bool,
}

/// Search the disk (or one partition of it) for filesystems that were formatted over or
/// whose partition is gone, and list their files.
pub(crate) fn lost_scan(
    src: &dyn Source,
    parts: &[Partition],
    sel: Option<usize>,
    q: &QuickOpts,
    o: &Out,
    stop: &AtomicBool,
) -> Result<String, String> {
    use rfs::lost;
    let range = range_of(src, parts, sel);
    o.log(
        Level::Info,
        format!(
            "Searching {} for MFT records, folders and boot sectors of earlier filesystems",
            human(range.1 - range.0)
        ),
    );
    let in_use = lost::InUse::read(src, parts);
    let mut th = Throttle::new(100);
    let found = lost::find(src, parts, &in_use, range, &mut |p| {
        if th.ready() {
            o.send(Msg::Progress {
                phase: format!("Lost partition scan · {} traces found", p.traces),
                done: p.done,
                total: p.total,
                bytes: true,
            });
        }
        !stop.load(Ordering::Relaxed)
    })
    .map_err(|e| format!("{e:#}"))?;
    if found.is_empty() {
        o.log(
            Level::Warn,
            "Nothing is left of an earlier filesystem here. Deep scan finds files by their content.",
        );
    }
    let mut total = 0;
    for l in &found {
        let p = &l.part;
        o.log(
            Level::Ok,
            format!(
                "Lost volume {}: {} at 0x{:X}, {} · {}",
                p.index,
                p.fs.name(),
                p.start,
                human(p.len),
                p.kind
            ),
        );
        let mut th = Throttle::new(100);
        let files = l.files(src, &in_use, &mut |i, t| {
            if th.ready() {
                o.send(Msg::Progress {
                    phase: format!("Lost volume {} ({}) · reading files", p.index, p.fs.name()),
                    done: i,
                    total: t,
                    bytes: false,
                });
            }
            !stop.load(Ordering::Relaxed)
        });
        match files {
            Ok(files) => total += list_files(src, p, files, q, o, stop),
            Err(_) if stop.load(Ordering::Relaxed) => return Err("cancelled".into()),
            Err(e) => o.log(Level::Warn, format!("Lost volume {}: {e:#}", p.index)),
        }
    }
    Ok(format!("{total} files found"))
}

pub(crate) fn quick_scan(
    src: &dyn Source,
    parts: &[Partition],
    sel: Option<usize>,
    q: &QuickOpts,
    o: &Out,
    stop: &AtomicBool,
) -> Result<String, String> {
    let include_live = q.include_live || q.shadow_of.is_some();
    let targets: Vec<&Partition> = match sel {
        Some(n) => parts.iter().filter(|p| p.index == n).collect(),
        None => parts.iter().filter(|p| p.fs.undelete_supported()).collect(),
    };
    if targets.is_empty() || targets.iter().all(|p| !p.fs.undelete_supported()) {
        return Err(
            "No NTFS, FAT, exFAT or ext filesystem selected. Use Lost partition scan or Deep scan for this drive.".into(),
        );
    }
    let mut total = 0;
    for p in targets {
        if !p.fs.undelete_supported() {
            o.log(
                Level::Warn,
                format!(
                    "Partition {} is {}: skipped (quick scan supports NTFS, FAT, exFAT and ext2/3/4)",
                    p.index,
                    p.fs.name()
                ),
            );
            continue;
        }
        let sub = SubSource::new(src, p.start, p.len);
        let phase = format!("Quick scan · partition {} ({})", p.index, p.fs.name());
        o.log(
            Level::Info,
            format!(
                "Partition {}: {} at 0x{:X}, {}",
                p.index,
                p.fs.name(),
                p.start,
                human(p.len)
            ),
        );
        let t0 = Instant::now();
        let files = match p.fs {
            FsKind::Ntfs => {
                let n = rfs::ntfs::open(&sub).map_err(|e| format!("{e:#}"))?;
                o.log(
                    Level::Debug,
                    format!(
                        "NTFS: cluster size {}, {} MFT records",
                        human(n.cluster_size()),
                        n.record_count()
                    ),
                );
                let mut th = Throttle::new(100);
                n.scan(include_live, |i, t| {
                    if th.ready() {
                        o.send(Msg::Progress {
                            phase: format!("{phase} · reading MFT records"),
                            done: i,
                            total: t,
                            bytes: false,
                        });
                    }
                    !stop.load(Ordering::Relaxed)
                })
                .map_err(|e| format!("{e:#}"))?
            }
            FsKind::Ext => {
                let f = rfs::ext::open(&sub).map_err(|e| format!("{e:#}"))?;
                o.log(
                    Level::Debug,
                    format!(
                        "ext: block size {}, {} inodes · old inodes and folders from the journal",
                        human(f.block_size()),
                        f.inode_count()
                    ),
                );
                let mut th = Throttle::new(100);
                f.scan(include_live, |i, t| {
                    if th.ready() {
                        o.send(Msg::Progress {
                            phase: format!("{phase} · reading inodes"),
                            done: i,
                            total: t,
                            bytes: false,
                        });
                    }
                    !stop.load(Ordering::Relaxed)
                })
                .map_err(|e| format!("{e:#}"))?
            }
            FsKind::ExFat => {
                o.send(Msg::Progress {
                    phase: format!("{phase} · reading exFAT directories"),
                    done: 0,
                    total: 0,
                    bytes: false,
                });
                let f = rfs::exfat::open(&sub).map_err(|e| format!("{e:#}"))?;
                o.log(
                    Level::Debug,
                    format!(
                        "exFAT: cluster size {}, {} clusters · walking directories, deleted entry sets (0x05)",
                        human(f.cluster_size()),
                        f.cluster_count()
                    ),
                );
                f.scan(include_live).map_err(|e| format!("{e:#}"))?
            }
            _ => {
                o.send(Msg::Progress {
                    phase: format!("{phase} · reading FAT and directories"),
                    done: 0,
                    total: 0,
                    bytes: false,
                });
                let f = rfs::fat::open(&sub).map_err(|e| format!("{e:#}"))?;
                o.log(
                    Level::Debug,
                    format!(
                        "{}: walking directories, deleted entries (0xE5) and lost long names",
                        f.kind().name()
                    ),
                );
                f.scan(include_live).map_err(|e| format!("{e:#}"))?
            }
        };
        o.log(
            Level::Debug,
            format!("read in {:.1} s", t0.elapsed().as_secs_f64()),
        );
        total += list_files(src, p, files, q, o, stop);
        o.send(Msg::Progress {
            phase: phase.clone(),
            done: 1,
            total: 1,
            bytes: false,
        });
    }
    Ok(format!("{total} files found"))
}

/// Log what was found on a volume and send it to the results. Returns how many files.
fn list_files(
    src: &dyn Source,
    p: &Partition,
    mut files: Vec<FoundFile>,
    q: &QuickOpts,
    o: &Out,
    stop: &AtomicBool,
) -> usize {
    let sub = SubSource::new(src, p.start, p.len);
    if let Some(l) = q.shadow_of {
        let n = rfs::keep_gone_from(&mut files, l);
        o.log(
            Level::Info,
            format!("Shadow copy of {l}: {n} file(s) in it are deleted or no longer on {l}: today"),
        );
    }
    if q.recycle_names {
        let n = rfs::recycle::restore_names(&sub, &mut files);
        if n > 0 {
            o.log(
                Level::Ok,
                format!("Recycle Bin: {n} file(s) got their original names and folders back"),
            );
        }
    }
    if q.check_erased {
        let mut th = Throttle::new(100);
        let n = rfs::mark_erased(&sub, &mut files, &mut |i, t| {
            if th.ready() {
                o.send(Msg::Progress {
                    phase: format!("Partition {} · looking for erased files", p.index),
                    done: i,
                    total: t,
                    bytes: false,
                });
            }
            !stop.load(Ordering::Relaxed)
        });
        if n > 0 {
            o.log(
                Level::Warn,
                format!("{n} file(s) hold nothing but zeros: the drive erased them (TRIM)"),
            );
        }
    }
    let mut by: BTreeMap<String, usize> = BTreeMap::new();
    for f in &files {
        *by.entry(f.status.label()).or_default() += 1;
    }
    let summary: Vec<String> = by.iter().map(|(k, v)| format!("{v} {k}")).collect();
    o.log(
        Level::Ok,
        format!(
            "Partition {}: {} files ({})",
            p.index,
            files.len(),
            summary.join(", ")
        ),
    );
    for f in files.iter().take(500) {
        o.log(
            Level::Debug,
            format!("  {} · {} · {}", f.status.label(), human(f.size), f.path),
        );
    }
    let n = files.len();
    let rows: Vec<Row> = files.into_iter().map(|f| Row::file(p, f)).collect();
    for chunk in rows.chunks(2000) {
        o.send(Msg::Rows(chunk.to_vec()));
    }
    n
}

/// `opts` comes without `ranges` and `stop`; they are filled in here.
pub(crate) fn deep_scan(
    src: &dyn Source,
    parts: &[Partition],
    mut opts: carve::Opts,
    free_only: bool,
    names: bool,
    o: &Out,
    stop: &AtomicBool,
) -> Result<String, String> {
    let ranges = if free_only {
        o.log(
            Level::Info,
            "Reading the allocation maps to find free space…",
        );
        let (r, n) = rfs::unallocated(src, parts);
        if n > 0 {
            o.log(
                Level::Info,
                format!(
                    "Free space only: skipping clusters used by existing files on {n} volume(s)"
                ),
            );
        } else {
            o.log(
                Level::Info,
                "Free space only: no FAT, exFAT or ext volume here, so everything is searched",
            );
        }
        Some(r)
    } else {
        None
    };
    // carve::Opts wants an Arc flag; mirror the job's flag into one.
    let flag = Arc::new(AtomicBool::new(false));
    opts.stop = Some(flag.clone());
    opts.ranges = ranges;
    if opts.fragments {
        opts.grids = rfs::cluster_grids(src, parts);
    }
    let (start, end) = (opts.start, opts.end);
    let plan = opts.plan(src.len());
    let total = opts.total(src.len());
    o.send(Msg::Plan {
        span: (start, end),
        ranges: plan.clone(),
    });
    let nsig = SIGS
        .iter()
        .filter(|s| opts.types.is_empty() || opts.types.iter().any(|t| t == s.id))
        .count();
    o.log(
        Level::Info,
        format!(
            "Searching {} of {} in {} range(s) · {} signatures · header check every {} B",
            human(total),
            human(end - start),
            plan.len(),
            nsig,
            opts.stride
        ),
    );
    if plan.len() <= 40 {
        for (i, (a, b)) in plan.iter().enumerate() {
            o.log(
                Level::Debug,
                format!("  range {}: 0x{a:X} – 0x{b:X} ({})", i + 1, human(b - a)),
            );
        }
    }
    let mut batch = Vec::new();
    let mut th_rows = Throttle::new(150);
    let mut th_prog = Throttle::new(100);
    let mut th_err = Throttle::new(1000);
    let mut last = Stats::default();
    let mut last_errs = 0u64;
    let mut last_range = 0usize;
    let n = carve::scan(
        src,
        &opts,
        |f| {
            o.log(
                Level::Debug,
                match f.pieces_note() {
                    Some(n) => format!("found {} · {} rebuilt from {n}", f.ext, human(f.size)),
                    None => format!("found {} · {} at 0x{:X}", f.ext, human(f.size), f.offset),
                },
            );
            let about = names.then(|| carve::naming::about(src, f)).flatten();
            batch.push(Row::carved(f.clone(), about.as_ref()));
            if th_rows.ready() {
                o.send(Msg::Rows(std::mem::take(&mut batch)));
            }
            Ok(())
        },
        |s| {
            last = *s;
            if stop.load(Ordering::Relaxed) {
                flag.store(true, Ordering::Relaxed);
            }
            if s.range != last_range && plan.len() <= 40 {
                last_range = s.range;
                o.log(
                    Level::Debug,
                    format!("entering range {} of {}", s.range, s.ranges),
                );
            }
            if s.read_errors > last_errs && th_err.ready() {
                o.log(
                    Level::Warn,
                    format!(
                        "unreadable sectors near 0x{:X} ({} so far, zero-filled)",
                        s.pos,
                        human(s.read_errors)
                    ),
                );
                last_errs = s.read_errors;
            }
            if th_prog.ready() {
                o.send(Msg::Stats(*s));
            }
        },
    );
    // whatever happened: a scan that goes on later doesn't find these again
    if !batch.is_empty() {
        o.send(Msg::Rows(batch));
    }
    let n = n.map_err(|e| format!("{e:#}"))?;
    o.send(Msg::Stats(last));
    o.log(
        Level::Info,
        format!(
            "{} signature hits checked, {} rejected (not a valid file structure)",
            last.candidates, last.rejected
        ),
    );
    if flag.load(Ordering::Relaxed) {
        Ok(format!(
            "stopped at {} of {}: {n} files found",
            human(last.searched),
            human(total)
        ))
    } else {
        Ok(format!("{n} files found in {} searched", human(total)))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_image(
    src: &dyn Source,
    spec: &str,
    start: u64,
    end: u64,
    out: &Path,
    retries: u32,
    block: u64,
    o: &Out,
    stop: &AtomicBool,
) -> Result<String, String> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    safety::check_output(spec, parent).map_err(|e| format!("{e:#}"))?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let sub = SubSource::new(src, start, end - start);
    let mut map = out.as_os_str().to_owned();
    map.push(".map");
    o.log(
        Level::Info,
        format!(
            "Imaging {} → {} (map: {})",
            human(end - start),
            out.display(),
            Path::new(&map).display()
        ),
    );
    let mut th = Throttle::new(100);
    let mut pass = 1;
    let st = fimage::image_with(&sub, out, Path::new(&map), retries, block, false, |p| {
        if p.pass != pass {
            pass = p.pass;
            o.log(
                Level::Warn,
                format!(
                    "Pass 2: retrying {} of bad areas sector by sector",
                    human(p.total)
                ),
            );
        }
        if th.ready() {
            let phase = if p.pass == 1 {
                format!(
                    "Imaging · pass 1 (copy) · {} unreadable so far",
                    human(p.bad)
                )
            } else {
                format!("Imaging · pass 2 (retry) · {} unreadable", human(p.bad))
            };
            o.send(Msg::Progress {
                phase,
                done: p.done,
                total: p.total,
                bytes: true,
            });
        }
        !stop.load(Ordering::Relaxed)
    })
    .map_err(|e| format!("{e:#}"))?;
    let msg = format!(
        "{} copied, {} unreadable/not copied → {}",
        human(st.good),
        human(st.bad),
        out.display()
    );
    Ok(if st.cancelled {
        format!("stopped: {msg}")
    } else {
        msg
    })
}

/// Copy the thumbnails Windows keeps of pictures and videos shown in Explorer into
/// `out`. They come from this PC's own cache, not from the source; `spec` is only
/// used to keep the output off the drive being recovered.
pub(crate) fn save_thumbs(
    spec: Option<String>,
    out: &Path,
    min_px: u32,
    o: &Out,
    stop: &AtomicBool,
) -> Result<String, String> {
    if let Some(spec) = &spec {
        safety::check_output(spec, out).map_err(|e| format!("{e:#}"))?;
    }
    let dir = frecov::thumbcache::default_dir().ok_or("LOCALAPPDATA is not set")?;
    o.log(
        Level::Info,
        format!("Reading Windows thumbnail caches in {}", dir.display()),
    );
    let (thumbs, files) = frecov::thumbcache::read_dir(&dir).map_err(|e| format!("{e:#}"))?;
    let keep: Vec<_> = thumbs
        .iter()
        .filter(|t| t.width.max(t.height) >= min_px)
        .collect();
    o.log(
        Level::Debug,
        format!(
            "{files} cache files · {} thumbnails · {} of at least {min_px} px",
            thumbs.len(),
            keep.len()
        ),
    );
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let total: u64 = keep.iter().map(|t| t.data.len() as u64).sum();
    let mut done = 0u64;
    let mut n = 0;
    for t in keep {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let p = unique(out.join(t.file_name()));
        let size = t.data.len() as u64;
        let r = std::fs::write(&p, &t.data);
        done += size;
        o.send(Msg::Progress {
            phase: format!("Saving thumbnails · {}", t.file_name()),
            done,
            total,
            bytes: true,
        });
        o.send(Msg::Saved(Saved {
            name: format!("{} ({}×{}, {})", t.file_name(), t.width, t.height, t.db),
            path: r.is_ok().then(|| p.clone()),
            size,
            bad: 0,
            outcome: match r {
                Ok(()) => Outcome::Intact,
                Err(e) => Outcome::Failed(e.to_string()),
            },
        }));
        n += 1;
    }
    Ok(format!(
        "{n} thumbnails saved to {} (names are not kept in the cache; look through them for your lost pictures)",
        out.display()
    ))
}
