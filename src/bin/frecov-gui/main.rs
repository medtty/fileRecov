//! frecov desktop GUI: pick a drive, run a quick or deep scan, watch live telemetry
//! (speed graph, disk map, counters, activity log), preview results and recover them to
//! another drive. All disk work runs on background threads that stream messages here.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod platform;
mod preview;
mod recover;
mod scan;
mod settings;
mod theme;
mod widgets;
#[cfg(windows)]
mod winpreview;

use eframe::egui::{self, vec2, Color32, RichText};
use egui_phosphor::regular as ic;
use frecov::carve::{self, naming::About, Found, Stats, SIGS};
use frecov::device::{read_tolerant, DiskSource, Source, SubSource};
use frecov::fs::{self as rfs, FoundFile, Status};
use frecov::partition::{self, FsKind, Partition};
use frecov::util::{csv_line, extension_of, fmt_unix, human, safe_join, unique};
use frecov::{image as fimage, repair, safety};
use settings::Settings;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use theme::*;
use widgets::{DiskMap, Level, LogLine};

use app::App;
use platform::*;
use preview::*;
use recover::*;
use scan::*;

const HIST: usize = 120; // speed graph samples (one per 0.5 s = last minute)

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 900.0])
            .with_min_inner_size([1040.0, 640.0])
            .with_title("frecov - file recovery"),
        // OpenGL: the wgpu/DX12 swapchain left unpainted black areas after maximize
        // and panicked on oversized surfaces while the window was being resized.
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    let mut options = options;
    if let Some((rgba, width, height)) = theme::icon_rgba() {
        options.viewport = options.viewport.with_icon(egui::IconData {
            rgba,
            width,
            height,
        });
    }
    eframe::run_native(
        "frecov",
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            theme::style_titlebar(cc);
            Ok(Box::new(App::new(&cc.egui_ctx)))
        }),
    )
}

// ---- data -------------------------------------------------------------------------------

#[derive(Clone)]
struct DriveEntry {
    spec: String,
    label: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Quick,
    /// Files of filesystems that were formatted over or deleted.
    Lost,
    Deep,
    Image,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JobKind {
    Quick,
    Deep,
    Image,
    Recover,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunState {
    Idle,
    Running,
    Done,
    Failed,
}

#[derive(Clone)]
enum Loc {
    Carved(Found),
    File {
        part: usize,
        fs: &'static str,
        start: u64,
        len: u64,
        file: FoundFile,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStatus {
    Fs(Status),
    Carved,
    /// Deleted entry whose own clusters are reused, but a deep scan found a file with the
    /// same type and exact size elsewhere: almost certainly the same file.
    Copy,
}

impl RowStatus {
    /// Its own place on the disk no longer holds all of it.
    fn lost(self) -> bool {
        use Status::{Erased, Overwritten, Partial};
        matches!(self, RowStatus::Fs(Overwritten | Partial | Erased))
    }
    fn label(self) -> String {
        match self {
            RowStatus::Fs(s) => s.label(),
            RowStatus::Carved => "carved".into(),
            RowStatus::Copy => "copy found".into(),
        }
    }
    /// Badge for the status column.
    fn badge(self) -> widgets::Badge {
        use widgets::Badge;
        match self {
            RowStatus::Fs(Status::Good) => Badge::Good,
            RowStatus::Fs(Status::Partial) => Badge::Partial,
            RowStatus::Carved => Badge::Carved,
            RowStatus::Copy => Badge::CopyFound,
            RowStatus::Fs(Status::Overwritten) => Badge::Overwritten,
            RowStatus::Fs(Status::Erased) => Badge::Erased,
            RowStatus::Fs(Status::Live) => Badge::Exists,
            RowStatus::Fs(Status::NoData) => Badge::Empty,
            RowStatus::Fs(Status::Unsupported(_)) => Badge::Unsupported,
        }
    }
    fn recoverable(self) -> bool {
        match self {
            RowStatus::Fs(s) => s.recoverable(false),
            RowStatus::Carved | RowStatus::Copy => true,
        }
    }
}

/// Extension as the carver names it, so "JPEG" on disk matches a carved "jpg".
fn norm_ext(e: &str) -> String {
    match e.to_ascii_lowercase().as_str() {
        "jpeg" | "jpe" => "jpg".into(),
        "tiff" => "tif".into(),
        x => x.into(),
    }
}

#[derive(Clone)]
struct Row {
    loc: Loc,
    name: String,
    ext: String,
    size: u64,
    status: RowStatus,
    when: String,
    /// For a carved file: the date in it, if exact enough to set.
    mtime: Option<i64>,
    place: String,
    selected: bool,
    /// For partly reused files: share of the bytes still intact (the rest is zero-filled).
    intact: Option<u8>,
    /// A carved copy found for a lost entry (see RowStatus::Copy).
    copy: Option<Found>,
}

/// Group key for the type list: the extension when it looks like a file type
/// (1-5 letters/digits with at least one letter), else "other". Keeps names like
/// `log.1`, `msg.336` or `README` from each getting their own entry.
fn type_key(ext: &str) -> &str {
    let ok = (1..=5).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic());
    if ok {
        ext
    } else {
        "other"
    }
}

impl Row {
    /// Disk offset where the file's data starts (for the drive map).
    fn first_offset(&self) -> Option<u64> {
        match &self.loc {
            Loc::Carved(f) => Some(f.offset),
            Loc::File { start, file, .. } => match &file.extents {
                rfs::Extents::Packed(p) => p.runs.iter().find_map(|x| x.off).map(|o| start + o),
                rfs::Extents::Runs(r) => r.iter().find_map(|x| x.off).map(|o| start + o),
                _ => None,
            },
        }
    }

    fn carved(f: Found, about: Option<&About>) -> Row {
        Row {
            name: carve::naming::file_name(&f, about),
            ext: f.ext.to_string(),
            size: f.size,
            status: RowStatus::Carved,
            when: about.and_then(|a| a.when).map(fmt_unix).unwrap_or_default(),
            mtime: about.and_then(|a| a.mtime()),
            place: match f.more.len() {
                0 => format!("offset 0x{:X}", f.offset),
                n => format!("offset 0x{:X} + {n} more piece(s)", f.offset),
            },
            selected: false,
            intact: None,
            copy: None,
            loc: Loc::Carved(f),
        }
    }

    fn file(p: &Partition, file: FoundFile) -> Row {
        let id = match p.fs {
            FsKind::Ntfs => format!("MFT #{}", file.id),
            FsKind::Ext => format!("inode {}", file.id),
            _ => format!("cluster {}", file.id),
        };
        Row {
            name: file.path.clone(),
            ext: extension_of(&file.path),
            size: file.size,
            status: RowStatus::Fs(file.status),
            when: file.mtime.map(fmt_unix).unwrap_or_default(),
            mtime: None,
            place: format!("p{} {} · {id}", p.index, p.fs.name()),
            selected: false,
            intact: intact_pct(&file),
            copy: None,
            loc: Loc::File {
                part: p.index,
                fs: p.fs.name(),
                start: p.start,
                len: p.len,
                file,
            },
        }
    }
}

impl Row {
    fn status_text(&self) -> String {
        match (self.status, self.intact) {
            (RowStatus::Fs(Status::Partial), Some(p)) => format!("partial · {p}% intact"),
            _ => self.status.label(),
        }
    }
}

/// Share of a partial file's bytes that are still its own (reused clusters read as zeros).
fn intact_pct(f: &FoundFile) -> Option<u8> {
    if f.status != Status::Partial || f.size == 0 {
        return None;
    }
    let rfs::Extents::Runs(runs) = &f.extents else {
        return None;
    };
    let (mut left, mut good) = (f.size, 0u64);
    for r in runs {
        let take = r.len.min(left);
        if r.off.is_some() {
            good += take;
        }
        left -= take;
    }
    Some((good * 100 / f.size) as u8)
}

/// Messages from a running job.
enum Msg {
    Log(Level, String),
    Progress {
        phase: String,
        done: u64,
        total: u64,
        bytes: bool,
    },
    Plan {
        span: (u64, u64),
        ranges: Vec<(u64, u64)>,
    },
    Stats(Stats),
    Rows(Vec<Row>),
    /// One file of a recovery was written (or failed).
    Saved(Saved),
    Done(Result<String, String>),
}

/// What happened to one recovered file.
#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    /// Its structure checks passed.
    Intact,
    /// Saved; frecov has no checker for this type.
    NotChecked,
    /// Damaged; repaired copies were written next to it (their file names).
    Repaired(String),
    /// Damaged and no automatic repair was possible (why).
    Damaged(String),
    /// Could not be written (error).
    Failed(String),
}

#[derive(Clone, Debug)]
struct Saved {
    name: String,
    /// Where it was written (None if it failed).
    path: Option<PathBuf>,
    size: u64,
    /// Bytes that could not be read and were zero-filled.
    bad: u64,
    outcome: Outcome,
}

struct PreviewData {
    image: Option<(egui::ColorImage, [u32; 2])>,
    info: Vec<(String, String)>,
    hex: String,
    note: Option<(Level, String)>,
    /// Readable text (text files, Office documents).
    text: Option<String>,
}

/// Messages from short background tasks.
/// Where deleted files can be: FAT free clusters (or everything, where the filesystem
/// has no allocation map this version reads). Read once when a source opens.
struct FreeMap {
    ranges: Vec<(u64, u64)>,
    /// FAT volumes whose allocation map was read.
    fat: usize,
    ms: u128,
}

impl FreeMap {
    fn free_bytes(&self) -> u64 {
        self.ranges.iter().map(|(a, b)| b - a).sum()
    }
}

enum Bg {
    Drives(Vec<DriveEntry>, bool),
    Source(String, Result<(Arc<DiskSource>, Vec<Partition>), String>),
    /// Free-space map for the source, read after it opened (the FAT can be slow).
    Free(String, FreeMap),
    Preview(u64, Result<PreviewData, String>),
    Elevated(Result<(), String>),
    /// A line for the activity log from a background task.
    Log(Level, String),
    /// A list/grid thumbnail: (generation, row index, picture or nothing to show).
    Thumb(u64, usize, Option<egui::ColorImage>),
}

enum ThumbState {
    Pending,
    Ready(egui::TextureHandle),
    Missing,
}

/// One thumbnail to make: generation, row index, the row and its video sibling.
type ThumbJob = (u64, usize, Row, Option<Row>);

enum PreviewState {
    None,
    Loading,
    Ready {
        tex: Option<(egui::TextureHandle, [u32; 2])>,
        info: Vec<(String, String)>,
        hex: String,
        note: Option<(Level, String)>,
        text: Option<String>,
    },
    Error(String),
}

/// What the body shows: scan setup, or the results list (streaming or review).
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Setup,
    Results,
    /// Summary of the last recovery (step 4).
    Recovered,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    All,
    Recoverable,
    Good,
    Partial,
    Lost,
    Carved,
}

struct Job {
    stop: Arc<AtomicBool>,
    rx: Receiver<Msg>,
    started: Instant,
    title: String,
}

/// Rate-limits messages from worker threads.
struct Throttle(Instant, Duration);
impl Throttle {
    fn new(ms: u64) -> Self {
        Throttle(
            Instant::now() - Duration::from_secs(10),
            Duration::from_millis(ms),
        )
    }
    fn ready(&mut self) -> bool {
        if self.0.elapsed() >= self.1 {
            self.0 = Instant::now();
            true
        } else {
            false
        }
    }
}

/// Sends log lines from worker threads.
struct Out<'a>(&'a Sender<Msg>);
impl Out<'_> {
    fn log(&self, l: Level, s: impl Into<String>) {
        let _ = self.0.send(Msg::Log(l, s.into()));
    }
    fn send(&self, m: Msg) {
        let _ = self.0.send(m);
    }
}
