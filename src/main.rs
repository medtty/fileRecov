use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use frecov::device::{DiskSource, Source, SubSource};
use frecov::partition::{self, FsKind};
use frecov::util::{
    csv_line, extension_of, fmt_unix, human, parse_size, safe_join, set_mtime, unique, Progress,
};
use frecov::{carve, device, fs, image, safety};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "frecov",
    version,
    about = "Open-source file recovery: disk imaging, file carving, undelete for NTFS, FAT, exFAT and ext2/3/4.\n\
             Sources are only ever opened read-only.",
    after_help = "SOURCE is an image file, a volume (E:), or a whole disk (disk1 or \\\\.\\PhysicalDrive1).\n\
                  Volumes and disks need an administrator terminal.\n\
                  Always write recovered files to a DIFFERENT drive than the one you recover from."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List disks and volumes (Windows)
    Drives,
    /// Show the partitions and filesystems on a source
    Info { source: String },
    /// List the file types `carve` can find
    Types,
    /// Check recovered files (JPEG, PNG, PDF, ZIP/Office) and write repaired copies of
    /// damaged ones next to them (`name.repaired.ext`, `name.thumbnail.jpg`)
    Repair {
        /// Files or folders (folders are checked recursively)
        paths: Vec<PathBuf>,
        /// Only report, write nothing
        #[arg(long)]
        check_only: bool,
    },
    /// Save the thumbnails Windows keeps of pictures and videos shown in Explorer.
    /// They often survive after the file itself was deleted and overwritten.
    Thumbs {
        /// Folder to write the thumbnails to
        #[arg(short, long)]
        output: PathBuf,
        /// Folder with thumbcache_*.db files (default: this user's Explorer cache)
        #[arg(long)]
        from: Option<PathBuf>,
        /// Skip thumbnails smaller than this many pixels on the long side
        #[arg(long, default_value_t = 96)]
        min_px: u32,
    },
    /// Copy a source to an image file, retrying bad areas afterwards (ddrescue-style)
    Image {
        source: String,
        /// Image file to create
        output: PathBuf,
        /// Mapfile of good/bad areas (default: <output>.map)
        #[arg(long)]
        map: Option<PathBuf>,
        /// Extra read attempts per bad sector
        #[arg(long, default_value_t = 2)]
        retries: u32,
        /// Replace the output file if it exists
        #[arg(long)]
        overwrite: bool,
    },
    /// Find files by content signature (deep scan; works without a filesystem)
    Carve {
        source: String,
        /// Folder to write found files to (omit to only list them)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Only these types, e.g. jpg,png,docx (see `frecov types`)
        #[arg(short, long, value_delimiter = ',')]
        types: Vec<String>,
        /// Only scan this partition (number from `frecov info`)
        #[arg(short, long)]
        partition: Option<usize>,
        /// Start offset (bytes; accepts 0x.., K/M/G, or s for sectors)
        #[arg(long)]
        start: Option<String>,
        /// End offset
        #[arg(long)]
        end: Option<String>,
        /// Check for file headers every N bytes (512 = sector-aligned; 1 = every byte, slow)
        #[arg(long, default_value = "512")]
        stride: String,
        /// Don't jump past found files (finds embedded files, more duplicates)
        #[arg(long)]
        no_skip: bool,
        /// Only search space no existing file uses (free clusters of FAT, exFAT and
        /// ext volumes; others are searched whole). Faster and skips files that were never deleted.
        #[arg(long)]
        free_only: bool,
        /// Don't rebuild photos, camera videos and ZIP/Office files stored in pieces (and don't check
        /// JPEG photos by decoding them)
        #[arg(long)]
        whole_only: bool,
        /// Decode every JPEG photo, not only those that look damaged (slower; also finds
        /// photos joined with the middle of another photo)
        #[arg(long, conflicts_with = "whole_only")]
        decode_all: bool,
        /// Name files by their place on the disk only, not by the date, title or artist
        /// found in them
        #[arg(long)]
        plain_names: bool,
        /// Go on with a scan into the same folder that was stopped or interrupted (give the
        /// same options again)
        #[arg(long, requires = "output")]
        resume: bool,
    },
    /// Recover deleted files from NTFS, FAT, exFAT and ext2/3/4 metadata (quick scan; keeps names and folders)
    Undelete {
        source: String,
        /// Folder to write recovered files to (omit to only list them)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Only this partition (number from `frecov info`)
        #[arg(short, long)]
        partition: Option<usize>,
        /// Only these extensions, e.g. jpg,docx
        #[arg(short, long, value_delimiter = ',')]
        ext: Vec<String>,
        /// Only paths containing this text (case-insensitive)
        #[arg(short, long)]
        name: Option<String>,
        /// Skip files smaller than this (e.g. 10K)
        #[arg(long)]
        min_size: Option<String>,
        /// Search the whole disk for what is left of filesystems that were formatted over or
        /// whose partition was deleted, and list the files that were on them (slow)
        #[arg(long)]
        lost: bool,
        /// Also list/recover files that are not deleted
        #[arg(long, conflicts_with = "lost")]
        include_live: bool,
        /// Also recover files whose clusters are now used by other files (usually garbage)
        #[arg(long)]
        include_overwritten: bool,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Drives => drives(),
        Cmd::Info { source } => info(&source),
        Cmd::Types => {
            println!("{:<8} {:<34} extensions", "type", "description");
            for s in carve::SIGS {
                println!("{:<8} {:<34} {}", s.id, s.desc, s.exts.join(","));
            }
            Ok(())
        }
        Cmd::Repair { paths, check_only } => cmd_repair(&paths, check_only),
        Cmd::Thumbs {
            output,
            from,
            min_px,
        } => cmd_thumbs(&output, from, min_px),
        Cmd::Image {
            source,
            output,
            map,
            retries,
            overwrite,
        } => cmd_image(&source, &output, map, retries, overwrite),
        Cmd::Carve {
            source,
            output,
            types,
            partition,
            start,
            end,
            stride,
            no_skip,
            free_only,
            whole_only,
            decode_all,
            plain_names,
            resume,
        } => cmd_carve(
            &source,
            output,
            types,
            partition,
            start,
            end,
            &stride,
            no_skip,
            free_only,
            (!whole_only, decode_all),
            plain_names,
            resume,
        ),
        Cmd::Undelete {
            source,
            output,
            partition,
            ext,
            name,
            min_size,
            lost,
            include_live,
            include_overwritten,
        } => {
            let filter = Filter {
                ext: ext
                    .iter()
                    .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
                    .collect(),
                name: name.map(|n| n.to_lowercase()),
                min_size: min_size
                    .as_deref()
                    .map(parse_size)
                    .transpose()?
                    .unwrap_or(0),
            };
            cmd_undelete(
                &source,
                output,
                partition,
                &filter,
                lost,
                include_live,
                include_overwritten,
            )
        }
    }
}

fn prepare_output(source: &str, dir: &Path) -> Result<()> {
    // Check first: never create anything on the source.
    safety::check_output(source, dir)?;
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))
}

fn print_partitions(parts: &[partition::Partition]) {
    println!(
        "  {:>2}  {:<5} {:>16} {:>10}  {:<20} {:<10} name",
        "#", "table", "start", "size", "type", "filesystem"
    );
    for p in parts {
        println!(
            "  {:>2}  {:<5} {:>16} {:>10}  {:<20} {:<10} {}",
            p.index,
            p.scheme,
            p.start,
            human(p.len),
            p.kind,
            p.fs.name(),
            p.name
        );
    }
}

fn warn_erasing(source: &str) {
    if device::erases_deleted(source) {
        eprintln!("warning: {}.", device::ERASES_NOTE);
    }
}

fn info(source: &str) -> Result<()> {
    let d = DiskSource::open(source)?;
    println!("{}  {}", d.path(), human(d.len()));
    warn_erasing(source);
    let parts = partition::scan(&d);
    if parts.is_empty() {
        println!("  no partition table or known filesystem found (`carve` still works)");
    } else {
        print_partitions(&parts);
    }
    Ok(())
}

fn drives() -> Result<()> {
    if !cfg!(windows) {
        bail!("`drives` is Windows-only; on Linux use lsblk and pass /dev/sdX as SOURCE");
    }
    println!("Disks:");
    let mut denied = false;
    for n in 0..32 {
        match DiskSource::open(&format!("disk{n}")) {
            Ok(d) => {
                let parts = partition::scan(&d);
                let fss: Vec<String> = parts
                    .iter()
                    .filter(|p| p.fs != FsKind::Unknown)
                    .map(|p| format!("{}:{}", p.index, p.fs.name()))
                    .collect();
                println!(
                    "  disk{n:<3} {:>10}  {} partitions  {}",
                    human(d.len()),
                    parts.len(),
                    fss.join(" ")
                );
            }
            Err(e) => {
                if e.root_cause()
                    .downcast_ref::<std::io::Error>()
                    .map(|e| e.kind())
                    == Some(std::io::ErrorKind::PermissionDenied)
                {
                    denied = true;
                }
            }
        }
    }
    if denied {
        println!("  (some disks need an administrator terminal to open)");
    } else {
        let shadows = frecov::device::list_shadow_copies();
        if !shadows.is_empty() {
            println!("Shadow copies (snapshots Windows kept; scan one to get older files back):");
            for s in shadows {
                let of = s.letter.map(|l| format!("of {l}:")).unwrap_or_default();
                println!("  {:<12} {:<6} taken {}", s.spec(), of, s.created);
            }
        }
    }
    println!("Volumes:");
    for l in b'A'..=b'Z' {
        let l = l as char;
        if !Path::new(&format!("{l}:\\")).exists() {
            continue;
        }
        let disk = safety::disk_number_of_volume(l)
            .map(|n| format!("disk{n}"))
            .unwrap_or_else(|| "-".into());
        let (size, fs) = match DiskSource::open(&format!("{l}:")) {
            Ok(d) => (
                human(d.len()),
                partition::detect_fs(&d, 0).name().to_string(),
            ),
            Err(_) => ("?".into(), "(admin needed)".into()),
        };
        let trim = if device::erases_deleted(&format!("{l}:")) {
            "  (SSD: erases deleted files)"
        } else {
            ""
        };
        println!("  {l}:  {size:>10}  {fs:<14} on {disk}{trim}");
    }
    Ok(())
}

fn cmd_image(
    source: &str,
    output: &Path,
    map: Option<PathBuf>,
    retries: u32,
    overwrite: bool,
) -> Result<()> {
    let d = DiskSource::open(source)?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    prepare_output(source, parent)?;
    let map = map.unwrap_or_else(|| {
        let mut s = output.as_os_str().to_owned();
        s.push(".map");
        PathBuf::from(s)
    });
    eprintln!(
        "imaging {} ({}) -> {}",
        d.path(),
        human(d.len()),
        output.display()
    );
    let mut p1 = Progress::new("pass 1 (copy)", d.len(), true);
    let mut p2: Option<Progress> = None;
    let st = image::image(&d, output, &map, retries, overwrite, |p| {
        if p.pass == 1 {
            p1.update(p.done, &format!("errors {}", human(p.bad)));
        } else {
            p2.get_or_insert_with(|| {
                p1.finish(d.len(), "");
                Progress::new("pass 2 (retry bad areas)", p.total, true)
            })
            .update(p.done, &format!("unreadable {}", human(p.bad)));
        }
        true
    })?;
    eprintln!();
    println!(
        "done: {} copied, {} unreadable (zero-filled in the image). Map: {}",
        human(st.good),
        human(st.bad),
        map.display()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_carve(
    source: &str,
    output: Option<PathBuf>,
    types: Vec<String>,
    part: Option<usize>,
    start: Option<String>,
    end: Option<String>,
    stride: &str,
    no_skip: bool,
    free_only: bool,
    (fragments, decode_all): (bool, bool),
    plain_names: bool,
    resume: bool,
) -> Result<()> {
    let types: Vec<String> = types
        .iter()
        .map(|t| t.trim_start_matches('.').to_ascii_lowercase())
        .collect();
    carve::validate_types(&types)?;
    let d = DiskSource::open(source)?;
    warn_erasing(source);
    let (mut lo, mut hi) = (0, d.len());
    if let Some(n) = part {
        let parts = partition::scan(&d);
        let p = parts
            .iter()
            .find(|p| p.index == n)
            .with_context(|| format!("no partition {n} (see `frecov info`)"))?;
        (lo, hi) = (p.start, p.start + p.len);
    }
    if let Some(s) = start {
        lo = parse_size(&s)?;
    }
    if let Some(e) = end {
        hi = parse_size(&e)?;
    }
    if lo >= hi {
        bail!("empty range: start {lo} >= end {hi}");
    }
    if let Some(o) = &output {
        prepare_output(source, o)?;
    }
    let mut opts = carve::Opts {
        start: lo,
        end: hi,
        stride: parse_size(stride)?,
        types,
        skip_found: !no_skip,
        stop: None,
        ranges: if free_only {
            let (r, n) = fs::unallocated(&d, &partition::scan(&d));
            eprintln!("free space only: {n} volume(s) trimmed to their free clusters");
            Some(r)
        } else {
            None
        },
        fragments,
        decode_all,
        grids: fs::cluster_grids(&d, &partition::scan(&d)),
        ..Default::default()
    };
    let total = opts.total(d.len());
    eprintln!(
        "carving {} bytes {lo}..{hi}: searching {}",
        d.path(),
        human(total)
    );
    // what makes this the same scan as an earlier one
    let key = format!(
        "{} bytes, {lo}..{hi}, stride {}, types {}, skip {}, free {free_only}, pieces {}, decode {}",
        d.len(),
        opts.stride,
        opts.types.join(","),
        opts.skip_found,
        opts.fragments,
        opts.decode_all
    );
    let mut log = match &output {
        Some(o) => Some(CarveLog::open(o, key, resume)?),
        None => None,
    };
    opts.checkpoint = log.as_ref().map(|l| l.checkpoint.clone());
    let mut stats: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (ext, size) in log.iter().flat_map(|l| &l.earlier) {
        let e = stats.entry(ext.clone()).or_default();
        *e = (e.0 + 1, e.1 + size);
    }
    let pos = log.as_ref().map_or(0, |l| l.checkpoint.lock().unwrap().pos);
    let plan = opts.plan(d.len()).into_iter();
    let before = plan.map(|r| pos.clamp(r.0, r.1) - r.0);
    let mut prog = Progress::new("carving", total, true).from(before.sum());
    let log_cell = std::cell::RefCell::new(&mut log);
    let count = carve::scan(
        &d,
        &opts,
        |f| {
            let e = stats.entry(f.ext.to_string()).or_default();
            e.0 += 1;
            e.1 += f.size;
            match (&output, log_cell.borrow_mut().as_mut()) {
                (Some(o), Some(log)) => {
                    let about = match plain_names {
                        true => None,
                        false => carve::naming::about(&d, f),
                    };
                    let name = carve::naming::file_name(f, about.as_ref());
                    let rel = format!("{}/{name}", f.ext);
                    let dest = o.join(&rel);
                    carve::extract(&d, f, &dest).with_context(|| format!("writing {rel}"))?;
                    set_mtime(&dest, about.and_then(|a| a.mtime()));
                    log.add(&csv_line(&[
                        &format!("0x{:X}", f.offset),
                        &f.size.to_string(),
                        f.ext,
                        &rel,
                    ]))?;
                }
                _ => {
                    eprint!("\r{:100}\r", "");
                    let joined = f
                        .pieces_note()
                        .map(|n| format!("  ({n})"))
                        .unwrap_or_default();
                    println!(
                        "0x{:012X}  {:>10}  {}{joined}",
                        f.offset,
                        human(f.size),
                        f.ext
                    );
                }
            }
            Ok(())
        },
        |s| {
            if let Some(l) = log_cell.borrow_mut().as_mut() {
                l.save_now_and_then();
            }
            prog.update(
                s.searched,
                &format!(
                    "found {}  checked {}  rejected {}{}",
                    s.found,
                    s.candidates,
                    s.rejected,
                    if s.read_errors > 0 {
                        format!("  unreadable {}", human(s.read_errors))
                    } else {
                        String::new()
                    }
                ),
            )
        },
    );
    if let Some(l) = log.as_mut() {
        l.finish(count.is_ok())?;
    }
    let count = count.inspect_err(|_| {
        if output.is_some() {
            eprintln!("\nrun the same command with --resume to go on from here");
        }
    })?;
    prog.finish(total, &format!("found {count}"));
    println!("\n{:<6} {:>7} {:>11}", "type", "files", "total");
    for (ext, (n, b)) in &stats {
        println!("{ext:<6} {n:>7} {:>11}", human(*b));
    }
    match &output {
        Some(o) => println!(
            "{count} files written to {} (list in report.csv)",
            o.display()
        ),
        None => println!("{count} files found. Add -o <folder on another drive> to recover them."),
    }
    Ok(())
}

/// What `carve -o` keeps next to the files: the list of them, and while the scan runs a
/// file that says how far it got.
struct CarveLog {
    report: std::io::BufWriter<std::fs::File>,
    state: PathBuf,
    key: String,
    checkpoint: Arc<Mutex<carve::Checkpoint>>,
    saved: Instant,
    /// Type and size of the files found before the scan was interrupted.
    earlier: Vec<(String, u64)>,
}

impl CarveLog {
    const EVERY: Duration = Duration::from_secs(10);

    fn open(dir: &Path, key: String, resume: bool) -> Result<CarveLog> {
        let (list, state) = (dir.join("report.csv"), dir.join("scan.state"));
        let mut text = csv_line(&["offset", "size", "type", "path"]);
        let mut checkpoint = carve::Checkpoint::default();
        let mut earlier = Vec::new();
        if resume {
            let s = std::fs::read_to_string(&state)
                .with_context(|| format!("no unfinished scan in {} (scan.state)", dir.display()))?;
            let (old, rest) = s.split_once('\n').unwrap_or((&s, ""));
            if old != key {
                bail!("the unfinished scan in this folder was of another source or had other options:\n  then: {old}\n  now:  {key}");
            }
            checkpoint = carve::Checkpoint::from_text(rest)?;
            // files after the checkpoint will be found again
            let rows = std::fs::read_to_string(&list).context("reading report.csv")?;
            for row in rows.lines().skip(1) {
                let mut col = row.split(',');
                let mut next = || col.next().unwrap_or("");
                let at = u64::from_str_radix(next().trim_start_matches("0x"), 16);
                let (size, ext) = (next().parse(), next().to_string());
                if let (Ok(at), Ok(size)) = (at, size) {
                    if at < checkpoint.pos {
                        text.push_str(row);
                        text.push('\n');
                        earlier.push((ext, size));
                    }
                }
            }
            checkpoint.found = earlier.len() as u64;
            eprintln!(
                "going on from 0x{:X}: {} files found before",
                checkpoint.pos,
                earlier.len()
            );
        } else if state.exists() {
            eprintln!("starting over; the unfinished scan in this folder is forgotten");
        }
        let mut report = std::io::BufWriter::new(std::fs::File::create(list)?);
        report.write_all(text.as_bytes())?;
        let mut log = CarveLog {
            report,
            state,
            key,
            checkpoint: Arc::new(Mutex::new(checkpoint)),
            saved: Instant::now(),
            earlier,
        };
        log.save()?;
        Ok(log)
    }

    fn add(&mut self, row: &str) -> std::io::Result<()> {
        self.report.write_all(row.as_bytes())
    }

    fn save(&mut self) -> std::io::Result<()> {
        let text = format!(
            "{}\n{}",
            self.key,
            self.checkpoint.lock().unwrap().to_text()
        );
        // the list first: the state must not be ahead of it
        self.report.flush()?;
        let new = self.state.with_extension("new");
        std::fs::write(&new, text)?;
        std::fs::rename(&new, &self.state)?;
        self.saved = Instant::now();
        Ok(())
    }

    fn save_now_and_then(&mut self) {
        if self.saved.elapsed() > Self::EVERY {
            // a failure shows when the next file is written
            let _ = self.save();
        }
    }

    fn finish(&mut self, whole: bool) -> std::io::Result<()> {
        if !whole {
            return self.save();
        }
        self.report.flush()?;
        std::fs::remove_file(&self.state)
    }
}

struct Filter {
    ext: Vec<String>,
    name: Option<String>,
    min_size: u64,
}

impl Filter {
    fn keep(&self, f: &fs::FoundFile) -> bool {
        (self.ext.is_empty() || self.ext.contains(&extension_of(&f.path)))
            && self
                .name
                .as_ref()
                .is_none_or(|n| f.path.to_lowercase().contains(n))
            && f.size >= self.min_size
    }
}

fn cmd_undelete(
    source: &str,
    output: Option<PathBuf>,
    part: Option<usize>,
    filter: &Filter,
    lost: bool,
    include_live: bool,
    include_overwritten: bool,
) -> Result<()> {
    let d = DiskSource::open(source)?;
    warn_erasing(source);
    // a shadow copy: list what is gone from the live volume, deleted or not
    let shadow_of = frecov::device::shadow_volume_letter(source);
    let parts = partition::scan(&d);
    if let Some(n) = part.filter(|n| !parts.iter().any(|p| p.index == *n)) {
        bail!("no partition {n} (see `frecov info`)");
    }
    let targets: Vec<&partition::Partition> = match part {
        Some(n) => parts.iter().filter(|p| p.index == n).collect(),
        None => parts.iter().filter(|p| p.fs.undelete_supported()).collect(),
    };
    if targets.is_empty() && !lost {
        if !parts.is_empty() {
            print_partitions(&parts);
        }
        bail!("no NTFS, FAT, exFAT or ext filesystem found here. Use `frecov undelete --lost` to look for what is left of one, or `frecov carve` to search by file content.");
    }
    if let Some(o) = &output {
        prepare_output(source, o)?;
    }
    let mut report = match &output {
        Some(o) => {
            let mut f =
                std::io::BufWriter::new(std::fs::File::create(o.join("undelete_report.csv"))?);
            f.write_all(
                csv_line(&[
                    "partition",
                    "fs",
                    "id",
                    "path",
                    "size",
                    "status",
                    "modified",
                    "recovered_to",
                ])
                .as_bytes(),
            )?;
            Some(f)
        }
        None => None,
    };

    let volumes = if lost {
        find_lost(&d, &parts, part)?
    } else {
        targets.into_iter().map(|p| (p.clone(), None)).collect()
    };
    let (mut listed, mut written, mut skipped) = (0u64, 0u64, 0u64);
    for (p, lost_files) in volumes {
        if !p.fs.undelete_supported() {
            bail!(
                "partition {} is {}; undelete supports NTFS, FAT12/16/32, exFAT and ext2/3/4 (use `carve`)",
                p.index,
                p.fs.name()
            );
        }
        let sub = SubSource::new(&d, p.start, p.len);
        eprintln!("partition {} ({}, {})", p.index, p.fs.name(), human(p.len));
        let mut files = match (lost_files, p.fs) {
            (Some(files), _) => files,
            (_, FsKind::Ntfs) => {
                let n = fs::ntfs::open(&sub)?;
                let mut prog = Progress::new("reading MFT", n.record_count(), false);
                let r = n.scan(shadow_of.is_some() || include_live, |i, _| {
                    prog.update(i, "records");
                    true
                })?;
                prog.finish(n.record_count(), "records");
                r
            }
            (_, FsKind::Ext) => {
                let e = fs::ext::open(&sub)?;
                let mut prog = Progress::new("reading inodes", e.inode_count(), false);
                let r = e.scan(include_live, |i, _| {
                    prog.update(i, "inodes");
                    true
                })?;
                prog.finish(e.inode_count(), "inodes");
                r
            }
            (_, FsKind::ExFat) => {
                fs::exfat::open(&sub)?.scan(shadow_of.is_some() || include_live)?
            }
            _ => fs::fat::open(&sub)?.scan(shadow_of.is_some() || include_live)?,
        };
        if let Some(l) = shadow_of {
            fs::keep_gone_from(&mut files, l);
        }
        let named = fs::recycle::restore_names(&sub, &mut files);
        if named > 0 {
            eprintln!("{named} file(s) from the Recycle Bin got their original names back");
        }
        files.retain(|f| filter.keep(f));
        if device::may_be_erased(source) {
            fs::mark_erased(&sub, &mut files, &mut |_, _| true);
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));

        let sub_dir = format!("p{}_{}", p.index, p.fs.name().to_ascii_lowercase());
        println!("{:<13} {:>10}  {:<19}  path", "status", "size", "modified");
        for f in &files {
            listed += 1;
            let when = f.mtime.map(fmt_unix).unwrap_or_default();
            println!(
                "{:<13} {:>10}  {:<19}  {}",
                f.status.label(),
                human(f.size),
                when,
                f.path
            );
            let mut dest_s = String::new();
            if let (Some(o), Some(_)) = (&output, report.as_ref()) {
                if f.status.recoverable(include_overwritten) {
                    let dest = unique(safe_join(&o.join(&sub_dir), &f.path));
                    match fs::recover(&sub, f, &dest) {
                        Ok(bad) => {
                            written += 1;
                            if bad > 0 {
                                eprintln!(
                                    "  warning: {} unreadable bytes zero-filled in {}",
                                    bad, f.path
                                );
                            }
                            dest_s = dest.strip_prefix(o).unwrap_or(&dest).display().to_string();
                        }
                        Err(e) => eprintln!("  failed to write {}: {e}", dest.display()),
                    }
                } else if f.status == fs::Status::Overwritten {
                    match salvage_preview(&sub, f, o, &sub_dir) {
                        Some(rel) => {
                            written += 1;
                            dest_s = rel;
                        }
                        None => skipped += 1,
                    }
                } else {
                    skipped += 1;
                }
            }
            if let Some(r) = report.as_mut() {
                r.write_all(
                    csv_line(&[
                        &p.index.to_string(),
                        p.fs.name(),
                        &f.id.to_string(),
                        &f.path,
                        &f.size.to_string(),
                        &f.status.label(),
                        &f.mtime.map(fmt_unix).unwrap_or_default(),
                        &dest_s,
                    ])
                    .as_bytes(),
                )?;
            }
        }
    }
    if let Some(mut r) = report {
        r.flush()?;
    }
    match &output {
        Some(o) => println!(
            "\n{listed} files found, {written} recovered to {}, {skipped} skipped (overwritten, erased or no data). See undelete_report.csv.",
            o.display()
        ),
        None => println!("\n{listed} files found. Add -o <folder on another drive> to recover them."),
    }
    Ok(())
}

type Volume = (partition::Partition, Option<Vec<fs::FoundFile>>);

/// Search the disk (or one partition of it) for filesystems that are no longer there.
fn find_lost(
    d: &DiskSource,
    parts: &[partition::Partition],
    part: Option<usize>,
) -> Result<Vec<Volume>> {
    let range = match part.and_then(|n| parts.iter().find(|p| p.index == n)) {
        Some(p) => (p.start, p.start + p.len),
        None => (0, d.len()),
    };
    let in_use = fs::lost::InUse::read(d, parts);
    let mut prog = Progress::new("searching", range.1 - range.0, true);
    let found = fs::lost::find(d, parts, &in_use, range, &mut |p| {
        prog.update(p.done, &format!("traces {}", p.traces));
        true
    })?;
    prog.finish(range.1 - range.0, "");
    if found.is_empty() {
        println!("Nothing is left of an earlier filesystem here. `frecov carve` finds files by their content.");
        return Ok(Vec::new());
    }
    let list: Vec<partition::Partition> = found.iter().map(|l| l.part.clone()).collect();
    print_partitions(&list);
    let mut out = Vec::new();
    for l in found {
        match l.files(d, &in_use, &mut |_, _| true) {
            Ok(files) => out.push((l.part, Some(files))),
            Err(e) => eprintln!("volume {} could not be read: {e:#}", l.part.index),
        }
    }
    Ok(out)
}

/// For an overwritten photo, write the camera preview that survived in its old place
/// (`name.preview.jpg`). Returns the saved path relative to `out`.
fn salvage_preview(
    src: &dyn Source,
    f: &fs::FoundFile,
    out: &Path,
    sub_dir: &str,
) -> Option<String> {
    let ext = frecov::util::extension_of(&f.path);
    if !frecov::repair::PREVIEW_EXTS.contains(&ext.as_str()) || f.size > 512 << 20 {
        return None;
    }
    let mut data = Vec::with_capacity(f.size as usize);
    fs::write_content(src, f, &mut data).ok()?;
    let x = frecov::repair::salvage(&ext, &data)?;
    let stem = f.path.rsplit_once('.').map_or(f.path.as_str(), |s| s.0);
    let dest = unique(safe_join(
        &out.join(sub_dir),
        &format!("{stem}.{}.{}", x.tag, x.ext),
    ));
    std::fs::create_dir_all(dest.parent()?).ok()?;
    std::fs::write(&dest, &x.data).ok()?;
    println!("  -> {}  {}", dest.display(), x.note);
    Some(
        dest.strip_prefix(out)
            .unwrap_or(&dest)
            .display()
            .to_string(),
    )
}

fn cmd_thumbs(output: &Path, from: Option<PathBuf>, min_px: u32) -> Result<()> {
    let dir = match from {
        Some(d) => d,
        None => frecov::thumbcache::default_dir()
            .context("LOCALAPPDATA is not set; pass --from <folder with thumbcache_*.db>")?,
    };
    let (thumbs, files) = frecov::thumbcache::read_dir(&dir)?;
    std::fs::create_dir_all(output)
        .with_context(|| format!("cannot create {}", output.display()))?;
    let mut n = 0;
    for t in thumbs.iter().filter(|t| t.width.max(t.height) >= min_px) {
        let p = unique(output.join(t.file_name()));
        std::fs::write(&p, &t.data).with_context(|| format!("writing {}", p.display()))?;
        n += 1;
    }
    println!(
        "{n} thumbnails saved to {} (from {files} cache files in {}; {} smaller than {min_px} px skipped)",
        output.display(),
        dir.display(),
        thumbs.len() - n
    );
    println!("Names are not stored in the cache: look through them for the pictures you lost.");
    Ok(())
}

fn cmd_repair(paths: &[PathBuf], check_only: bool) -> Result<()> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = paths.to_vec();
    while let Some(p) = stack.pop() {
        if p.is_dir() {
            for e in std::fs::read_dir(&p).with_context(|| format!("reading {}", p.display()))? {
                stack.push(e?.path());
            }
        } else {
            files.push(p);
        }
    }
    files.sort();
    let (mut ok, mut bad, mut fixed, mut skipped) = (0, 0, 0, 0);
    for f in &files {
        let ext = f
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        // our own output from an earlier run
        if name.contains(".repaired.") || name.contains(".thumbnail.") || name.contains(".preview.")
        {
            continue;
        }
        if !frecov::repair::supported(&ext) {
            skipped += 1;
            continue;
        }
        let data = std::fs::read(f).with_context(|| format!("reading {}", f.display()))?;
        match frecov::repair::check(&ext, &data) {
            frecov::repair::Health::Damaged(why) => {
                bad += 1;
                println!("DAMAGED  {}  ({why})", f.display());
                if check_only {
                    continue;
                }
                let stem = f
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                for x in frecov::repair::repair(&ext, &data) {
                    let out = unique(f.with_file_name(format!("{stem}.{}.{}", x.tag, x.ext)));
                    std::fs::write(&out, &x.data)
                        .with_context(|| format!("writing {}", out.display()))?;
                    fixed += 1;
                    println!("  -> {}  {}", out.display(), x.note);
                }
            }
            _ => {
                ok += 1;
                println!("ok       {}", f.display());
            }
        }
    }
    println!(
        "{ok} intact, {bad} damaged, {fixed} repaired copies written, {skipped} of other types not checked"
    );
    Ok(())
}
