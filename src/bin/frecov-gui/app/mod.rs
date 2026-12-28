//! The application state, message handling and the frame layout. Each screen lives
//! in its own file below.

mod activity;
mod demo;
mod header;
mod jobs;
mod preview_panel;
mod recovered;
mod results;
mod setup;

use super::*;
use eframe::egui::{pos2, Rect, Sense, Stroke};
use widgets::{spaced, Kind, MapLegend};

pub(crate) struct App {
    ctx: egui::Context,
    bg_tx: Sender<Bg>,
    bg_rx: Receiver<Bg>,
    admin: bool,
    drives: Vec<DriveEntry>,
    drives_loading: bool,

    source: String,
    loaded: Option<(String, Arc<DiskSource>)>,
    parts: Vec<Partition>,
    src_err: Option<String>,
    loading: bool,
    part_sel: Option<usize>,

    mode: Mode,
    image_path: String,
    out_check: Option<(String, String, Result<(), String>)>,
    types: Vec<(&'static str, &'static str, bool)>,

    job: Option<Job>,
    job_kind: Option<JobKind>,
    run_state: RunState,
    last_elapsed: Option<Duration>,
    phase: String,
    done: u64,
    total: u64,
    bytes: bool,
    samples: VecDeque<(Instant, u64)>,
    hist: VecDeque<f32>,
    hist_t: Instant,
    peak: f32,
    stats: Option<Stats>,
    map: Option<DiskMap>,
    /// When each row arrived (for the NEW tag while streaming).
    row_t: Vec<Instant>,
    view: View,
    demo_done: bool,
    demo_after_done: bool,
    /// The recover screen shows a Windows-thumbnails job, not a recovery.
    thumbs_mode: bool,
    /// Log lines shown last frame (to follow new ones).
    log_seen: usize,
    /// Free-space map of the open source, read when it opens.
    free: Option<FreeMap>,
    last_result: Option<Result<String, String>>,
    last_out: Option<PathBuf>,

    rows: Vec<Row>,
    counts: BTreeMap<String, (u64, u64)>,
    filtered: Vec<usize>,
    filter_dirty: bool,
    search: String,
    type_filter: String,
    status_filter: StatusFilter,
    current: Option<usize>,

    preview_id: u64,
    preview: PreviewState,
    /// List/grid thumbnails by row index, for the current scan (`thumb_gen`).
    thumbs: HashMap<usize, ThumbState>,
    /// Ready thumbnails, oldest first, so GPU memory stays bounded.
    thumb_order: VecDeque<usize>,
    thumb_gen: Arc<std::sync::atomic::AtomicU64>,
    thumb_q: Arc<std::sync::Mutex<Vec<ThumbJob>>>,
    thumb_busy: Arc<std::sync::atomic::AtomicUsize>,
    log: VecDeque<LogLine>,
    cfg: Settings,
    cfg_saved: Settings,
    /// Where the settings were last saved, or why they could not be.
    cfg_status: Result<PathBuf, String>,
    settings_nav: settings::Nav,
    show_settings: bool,
    /// Files of the current/last recovery, as they were written.
    saved: Vec<Saved>,
    /// How many files the current/last recovery was asked for.
    rec_total: usize,
    /// Folder filter of the review list ("" = all, CARVED_KEY = carved files).
    folder_filter: String,
    /// Folder tree of the results: (path, depth, file count); rebuilt when rows change.
    folders: Vec<(String, usize, usize)>,
    folders_n: usize,
    /// Activity dock: tall instead of two lines.
    log_big: bool,
    /// The log was scrolled to its end last frame (so new lines are followed).
    log_at_bottom: bool,
    /// Lines added while the log was scrolled back, and a pending jump to the end.
    log_unseen: usize,
    log_jump: bool,
    elevating: bool,
    /// Carved files from deep scans of the current source, by (type, size).
    copies: std::collections::HashMap<(String, u64), Vec<Found>>,
    /// The running deep scan only looks for copies of lost entries (rows stay).
    copy_hunt: bool,
    /// The last deep scan, while it has not run to its end.
    paused: Option<Paused>,
}

/// A deep scan that can go on where it stopped.
struct Paused {
    spec: String,
    len: u64,
    free_only: bool,
    /// Holds the checkpoint.
    opts: carve::Opts,
}

impl App {
    pub(crate) fn new(ctx: &egui::Context) -> Self {
        let (bg_tx, bg_rx) = channel();
        let mut types: Vec<(&'static str, &'static str, bool)> = Vec::new();
        for s in SIGS {
            if !types.iter().any(|t| t.0 == s.id) {
                types.push((s.id, s.desc, true));
            }
        }
        let cfg = Settings::load();
        ctx.set_zoom_factor(cfg.ui_scale);
        theme::set_tints(cfg.status_tints);
        let mut app = App {
            ctx: ctx.clone(),
            bg_tx,
            bg_rx,
            admin: false,
            drives: Vec::new(),
            drives_loading: false,
            source: String::new(),
            loaded: None,
            parts: Vec::new(),
            src_err: None,
            loading: false,
            part_sel: None,
            mode: Mode::Quick,
            image_path: String::new(),
            out_check: None,
            types,
            job: None,
            job_kind: None,
            run_state: RunState::Idle,
            last_elapsed: None,
            phase: "Idle".into(),
            done: 0,
            total: 0,
            bytes: true,
            samples: VecDeque::new(),
            hist: VecDeque::new(),
            hist_t: Instant::now(),
            peak: 0.0,
            stats: None,
            map: None,
            row_t: Vec::new(),
            view: View::Setup,
            demo_done: false,
            demo_after_done: false,
            thumbs_mode: false,
            log_seen: 0,
            free: None,
            last_result: None,
            last_out: None,
            rows: Vec::new(),
            counts: BTreeMap::new(),
            filtered: Vec::new(),
            thumbs: HashMap::new(),
            thumb_order: VecDeque::new(),
            thumb_gen: Default::default(),
            thumb_q: Default::default(),
            thumb_busy: Default::default(),
            filter_dirty: true,
            search: String::new(),
            type_filter: String::new(),
            status_filter: StatusFilter::All,
            current: None,
            preview_id: 0,
            preview: PreviewState::None,
            log: VecDeque::new(),
            cfg_saved: cfg.clone(),
            cfg_status: Ok(Settings::path()),
            // debug builds: FRECOV_OPEN_SETTINGS=<n> also picks the page (1 = Scanning)
            settings_nav: settings::Nav {
                current: std::env::var("FRECOV_OPEN_SETTINGS")
                    .ok()
                    .filter(|_| cfg!(debug_assertions))
                    .and_then(|v| v.parse().ok())
                    .filter(|&n: &usize| n < 8)
                    .unwrap_or(0),
            },
            saved: Vec::new(),
            rec_total: 0,
            folder_filter: String::new(),
            folders: Vec::new(),
            folders_n: usize::MAX,
            log_big: false,
            log_at_bottom: true,
            log_unseen: 0,
            log_jump: false,
            cfg,
            // debug builds: FRECOV_OPEN_SETTINGS=1 opens straight on the settings page
            show_settings: cfg!(debug_assertions)
                && std::env::var_os("FRECOV_OPEN_SETTINGS").is_some(),
            elevating: false,
            copies: Default::default(),
            copy_hunt: false,
            paused: None,
        };
        // debug builds: FRECOV_OPEN_SETTINGS=<n> opens on section n of the side list
        if let Some(k) = std::env::var("FRECOV_OPEN_SETTINGS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|_| cfg!(debug_assertions))
        {
            app.settings_nav.go(k);
        }
        app.log(Level::Info, "frecov started. Sources are opened read-only; recover to a folder on a DIFFERENT drive.");
        app.refresh_drives();
        // `frecov-gui <source>` opens that source right away (used by Restart as admin).
        if let Some(spec) = std::env::args().nth(1).filter(|a| !a.trim().is_empty()) {
            app.source = spec;
            app.load_source();
        }
        app
    }

    /// Deleted entries whose data is (partly) reused and that have no copy yet.
    fn lost_count(&self) -> usize {
        self.rows.iter().filter(|r| r.status.lost()).count()
    }

    /// Save settings once a change settles (not mid-drag), and apply the UI scale then.
    fn persist_settings(&mut self, ctx: &egui::Context) {
        if self.cfg == self.cfg_saved || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        if self.cfg.ui_scale != self.cfg_saved.ui_scale {
            ctx.set_zoom_factor(self.cfg.ui_scale);
        }
        if self.cfg.out_dir != self.cfg_saved.out_dir {
            self.out_check = None;
        }
        theme::set_tints(self.cfg.status_tints);
        self.cfg_status = match self.cfg.save() {
            Ok(()) => {
                let c = &self.cfg;
                let line = format!(
                    "settings saved · refresh_fps={} · ui_scale={:.2} · status_tints={}",
                    1000 / c.refresh_ms.max(1),
                    c.ui_scale,
                    if c.status_tints { "on" } else { "off" }
                );
                self.log(Level::Debug, line);
                Ok(Settings::path())
            }
            Err(e) => Err(format!("Could not save: {e}")),
        };
        self.cfg_saved = self.cfg.clone();
    }

    fn log(&mut self, level: Level, s: impl Into<String>) {
        self.log.push_back(LogLine {
            t: clock(),
            level,
            text: s.into(),
        });
        while self.log.len() > self.cfg.log_max.max(500) {
            self.log.pop_front();
        }
    }

    // ---- background tasks ----

    fn refresh_drives(&mut self) {
        self.drives_loading = true;
        self.log(Level::Debug, "Looking for drives (disk0…disk31, A:…Z:)");
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        let shadows = self.cfg.show_shadows;
        std::thread::spawn(move || {
            let (list, admin) = list_drives(shadows);
            let _ = tx.send(Bg::Drives(list, admin));
            ctx.request_repaint();
        });
    }

    fn load_source(&mut self) {
        let spec = self.source.trim().to_string();
        if spec.is_empty() {
            return;
        }
        self.loading = true;
        self.loaded = None;
        self.copies.clear();
        self.parts.clear();
        self.free = None;
        self.map = None;
        self.view = View::Setup;
        self.src_err = None;
        self.out_check = None;
        self.log(Level::Info, format!("Opening {spec} read-only"));
        let (tx, ctx) = (self.bg_tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let res = DiskSource::open(&spec)
                .map_err(|e| format!("{e:#}"))
                .map(|d| {
                    let parts = partition::scan(&d);
                    (Arc::new(d), parts)
                });
            let next = res.as_ref().ok().cloned();
            let _ = tx.send(Bg::Source(spec.clone(), res));
            ctx.request_repaint();
            // Windows serves raw reads of a mounted FAT's table slowly (about 1 MB/s),
            // so the map is read after the drive is usable.
            if let Some((d, parts)) = next {
                let t = Instant::now();
                let (ranges, fat) = rfs::unallocated(d.as_ref(), &parts);
                let ms = t.elapsed().as_millis();
                let _ = tx.send(Bg::Free(spec, FreeMap { ranges, fat, ms }));
                ctx.request_repaint();
            }
        });
    }

    fn start_job(
        &mut self,
        kind: JobKind,
        title: &str,
        f: impl FnOnce(&Out, &AtomicBool) -> Result<String, String> + Send + 'static,
    ) {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, ctx) = (stop.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let out = Out(&tx);
            let r = std::panic::catch_unwind(AssertUnwindSafe(|| f(&out, &stop2)))
                .unwrap_or_else(|_| Err("internal error (panic) - please report".into()));
            out.send(Msg::Done(r));
            ctx.request_repaint();
        });
        self.job = Some(Job {
            stop,
            rx,
            started: Instant::now(),
            title: title.to_string(),
        });
        self.job_kind = Some(kind);
        self.run_state = RunState::Running;
        self.phase = format!("{title}: starting…");
        (self.done, self.total) = (0, 0);
        self.samples.clear();
        self.hist.clear();
        self.peak = 0.0;
        self.last_result = None;
        if kind != JobKind::Recover {
            self.stats = None;
            self.map = self.idle_map();
        }
        self.log(Level::Info, format!("{title} started"));
    }

    fn poll(&mut self) {
        while let Ok(m) = self.bg_rx.try_recv() {
            match m {
                Bg::Log(l, s) => self.log(l, s),
                Bg::Thumb(gen, i, img) => {
                    if gen != self.thumb_gen.load(Ordering::Relaxed) {
                        continue;
                    }
                    let st = match img {
                        Some(c) => {
                            self.thumb_order.push_back(i);
                            ThumbState::Ready(self.ctx.load_texture(
                                format!("thumb{i}"),
                                c,
                                egui::TextureOptions::LINEAR,
                            ))
                        }
                        None => ThumbState::Missing,
                    };
                    self.thumbs.insert(i, st);
                    while self.thumb_order.len() > self.cfg.thumb_cache {
                        if let Some(old) = self.thumb_order.pop_front() {
                            self.thumbs.remove(&old);
                        }
                    }
                }
                Bg::Elevated(r) => {
                    self.elevating = false;
                    match r {
                        Ok(()) => {
                            self.log(Level::Ok, "Administrator copy started; closing this one");
                            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        Err(e) => self.log(Level::Warn, format!("Not restarted as admin: {e}")),
                    }
                }
                Bg::Drives(d, admin) => {
                    self.log(
                        Level::Debug,
                        format!("Found {} drive entries (administrator: {admin})", d.len()),
                    );
                    self.drives = d;
                    self.admin = admin;
                    self.drives_loading = false;
                }
                Bg::Source(spec, res) => {
                    if spec != self.source.trim() {
                        continue;
                    }
                    self.loading = false;
                    match res {
                        Ok((src, parts)) => {
                            self.log(
                                Level::Ok,
                                format!(
                                    "Opened {} · {} · {} partition(s)",
                                    src.path(),
                                    human(src.len()),
                                    parts.len()
                                ),
                            );
                            for p in &parts {
                                self.log(
                                    Level::Debug,
                                    format!(
                                        "  partition {} · {} · start 0x{:X} · {} · {}",
                                        p.index,
                                        p.fs.name(),
                                        p.start,
                                        human(p.len),
                                        p.kind
                                    ),
                                );
                            }
                            if parts.iter().any(|p| p.fs == FsKind::Iso9660) {
                                self.log(Level::Warn, "This looks like a live/installer image (ISO9660): use Deep scan.");
                            }
                            if frecov::device::erases_deleted(&spec) {
                                self.log(
                                    Level::Warn,
                                    format!("{spec}: {}.", frecov::device::ERASES_NOTE),
                                );
                            }
                            self.part_sel = None;
                            if self.mode == Mode::Quick
                                && !parts.iter().any(|p| p.fs.undelete_supported())
                            {
                                self.mode = Mode::Lost;
                                self.log(
                                    Level::Info,
                                    "No NTFS, FAT, exFAT or ext filesystem here: Lost partition scan selected. If it finds nothing, use Deep scan.",
                                );
                            }
                            self.parts = parts;
                            self.loaded = Some((spec, src));
                        }
                        Err(e) => {
                            self.log(Level::Error, format!("Cannot open {spec}: {e}"));
                            self.src_err = Some(e);
                        }
                    }
                }
                Bg::Free(spec, free) => {
                    if self.loaded.as_ref().map(|l| l.0.as_str()) != Some(spec.as_str()) {
                        continue;
                    }
                    if free.fat > 0 {
                        self.log(
                            Level::Debug,
                            format!(
                                "cluster map read in {:.1} s · {} free",
                                free.ms as f64 / 1000.0,
                                human(free.free_bytes())
                            ),
                        );
                    }
                    self.free = Some(free);
                    // Don't replace the map of a scan that already started, but give one
                    // that began before the map was read (no map yet) its found files.
                    if self.job.is_none() && self.rows.is_empty() {
                        self.map = self.idle_map();
                    } else if self.map.is_none() && self.job_kind != Some(JobKind::Recover) {
                        self.map = self.idle_map();
                        if let Some(m) = &mut self.map {
                            for off in self.rows.iter().filter_map(|r| r.first_offset()) {
                                m.add_found(off);
                            }
                        }
                    }
                }
                Bg::Preview(id, res) => {
                    if id != self.preview_id {
                        continue;
                    }
                    self.preview = match res {
                        Ok(d) => PreviewState::Ready {
                            tex: d.image.map(|(img, dims)| {
                                (
                                    self.ctx.load_texture("preview", img, Default::default()),
                                    dims,
                                )
                            }),
                            info: d.info,
                            hex: d.hex,
                            note: d.note,
                            text: d.text,
                        },
                        Err(e) => PreviewState::Error(e),
                    };
                }
            }
        }

        let Some(job) = &self.job else { return };
        let msgs: Vec<Msg> = job.rx.try_iter().collect();
        let title = job.title.clone();
        let elapsed = job.started.elapsed();
        let mut finished = None;
        for m in msgs {
            match m {
                Msg::Log(l, s) => self.log(l, s),
                Msg::Progress {
                    phase,
                    done,
                    total,
                    bytes,
                } => {
                    self.phase = phase;
                    (self.done, self.total, self.bytes) = (done, total, bytes);
                    self.sample(done);
                }
                Msg::Plan { span, ranges } => self.map = Some(DiskMap::new(span, &ranges)),
                Msg::Stats(s) => {
                    let prev = self.stats.map_or(0, |p| p.read_errors);
                    if s.read_errors > prev {
                        if let Some(m) = &mut self.map {
                            m.add_error(s.pos);
                        }
                    }
                    (self.done, self.total, self.bytes) = (s.searched, s.total, true);
                    self.phase = format!(
                        "Deep scan · range {}/{} · {} files found",
                        s.range, s.ranges, s.found
                    );
                    self.stats = Some(s);
                    self.sample(s.searched);
                }
                Msg::Rows(rows) => {
                    for r in &rows {
                        if let Loc::Carved(f) = &r.loc {
                            self.copies
                                .entry((norm_ext(f.ext), f.size))
                                .or_default()
                                .push(f.clone());
                        }
                    }
                    if self.copy_hunt {
                        if let Some(m) = &mut self.map {
                            for r in &rows {
                                if let Loc::Carved(f) = &r.loc {
                                    m.add_found(f.offset);
                                }
                            }
                        }
                        continue;
                    }
                    for r in &rows {
                        let c = self.counts.entry(type_key(&r.ext).to_string()).or_default();
                        c.0 += 1;
                        c.1 += r.size;
                        if let (Some(off), Some(m)) = (r.first_offset(), &mut self.map) {
                            m.add_found(off);
                        }
                    }
                    let quick = rows.iter().any(|r| matches!(r.loc, Loc::File { .. }));
                    let now = Instant::now();
                    self.row_t.extend(std::iter::repeat_n(now, rows.len()));
                    self.rows.extend(rows);
                    self.filter_dirty = true;
                    if quick && !self.copies.is_empty() {
                        self.match_copies();
                    }
                }
                Msg::Saved(x) => self.saved.push(x),
                Msg::Done(r) => finished = Some(r),
            }
        }
        if self.hist_t.elapsed() >= Duration::from_millis(500) {
            self.hist_t = Instant::now();
            let r = self.rate() as f32 / if self.bytes { 1048576.0 } else { 1.0 };
            self.peak = self.peak.max(r);
            self.hist.push_back(r);
            while self.hist.len() > HIST {
                self.hist.pop_front();
            }
        }
        if let Some(r) = finished {
            self.job = None;
            self.last_elapsed = Some(elapsed);
            match &r {
                Ok(s) => {
                    self.log(
                        Level::Ok,
                        format!("{title} finished in {}: {s}", fmt_dur(elapsed)),
                    );
                    self.run_state = RunState::Done;
                }
                Err(e) => {
                    self.log(Level::Error, format!("{title} failed: {e}"));
                    self.run_state = RunState::Failed;
                }
            }
            self.phase = format!("{title} finished");
            if self
                .paused
                .as_ref()
                .and_then(|p| p.opts.checkpoint.as_ref())
                .is_some_and(|c| c.lock().unwrap().done)
            {
                self.paused = None;
            }
            if std::mem::take(&mut self.copy_hunt) {
                let n = self.match_copies();
                let left = self.lost_count();
                self.log(
                    if n > 0 { Level::Ok } else { Level::Warn },
                    format!("Lost copies: {n} found by exact type + size match; {left} lost file(s) still without a copy"),
                );
            }
            if r.is_ok() && self.job_kind == Some(JobKind::Recover) && self.cfg.open_after_recover {
                if let Some(o) = &self.last_out {
                    let _ = std::process::Command::new("explorer").arg(o).spawn();
                }
            }
            let imaged = r.is_ok() && self.job_kind == Some(JobKind::Image);
            self.last_result = Some(r);
            if imaged && self.cfg.scan_image_after {
                let img = self.image_path.trim().to_string();
                if Path::new(&img).is_file() {
                    self.log(
                        Level::Info,
                        format!("Opening the image {img} as the source: scans now read the copy, not the drive."),
                    );
                    self.source = img;
                    self.image_path.clear();
                    self.mode = Mode::Quick;
                    self.view = View::Setup;
                    self.load_source();
                }
            }
            if self.cfg.auto_save_log {
                self.auto_save_log();
            }
        }
    }

    fn sample(&mut self, done: u64) {
        let now = Instant::now();
        self.samples.push_back((now, done));
        while self
            .samples
            .front()
            .is_some_and(|s| now - s.0 > Duration::from_secs(3))
        {
            self.samples.pop_front();
        }
    }

    fn rate(&self) -> f64 {
        match (self.samples.front(), self.samples.back()) {
            (Some(a), Some(b)) if b.0 > a.0 && self.job.is_some() => {
                b.1.saturating_sub(a.1) as f64 / (b.0 - a.0).as_secs_f64()
            }
            _ => 0.0,
        }
    }

    fn refilter(&mut self) {
        let q = self.search.to_lowercase();
        self.filtered = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (q.is_empty() || r.name.to_lowercase().contains(&q))
                    && (self.type_filter.is_empty() || type_key(&r.ext) == self.type_filter)
                    && status_matches(self.status_filter, r)
                    && folder_matches(&self.folder_filter, r)
            })
            .map(|(i, _)| i)
            .collect();
        self.filter_dirty = false;
    }

    /// Cached safety check for the output folder (or image file's folder).
    fn output_ok(&mut self) -> Result<(), String> {
        let src = self
            .loaded
            .as_ref()
            .map(|l| l.0.clone())
            .unwrap_or_default();
        let target = if self.mode == Mode::Image {
            let p = PathBuf::from(self.image_path.trim());
            if self.image_path.trim().is_empty() {
                return Err("Choose where to save the image file.".into());
            }
            if p.exists() {
                return Err("That image file already exists; pick a new name.".into());
            }
            p.parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        } else {
            self.cfg.out_dir.trim().to_string()
        };
        if let Some((s, t, r)) = &self.out_check {
            if *s == src && *t == target {
                return r.clone();
            }
        }
        let r = if target.is_empty() {
            Err("Choose an output folder.".into())
        } else if src.is_empty() {
            Ok(())
        } else {
            safety::check_output(&src, Path::new(&target)).map_err(|e| format!("{e:#}"))
        };
        self.out_check = Some((src, target, r.clone()));
        r
    }

    // ---- ui ----

    // ---- frame: header, HUD, drive map, activity dock ----

    /// Free-space map of the open source (all of it "to search" where there is no FAT).
    fn idle_map(&self) -> Option<DiskMap> {
        let (_, src) = self.loaded.as_ref()?;
        let free = self.free.as_ref()?;
        Some(DiskMap::new((0, src.len()), &free.ranges))
    }

    /// Current step (0 source, 1 scan, 2 review, 3 recover) and which are done.
    fn step(&self) -> (usize, [bool; 4]) {
        let scanning = self.job.is_some() && self.job_kind != Some(JobKind::Recover);
        let cur = if self.loaded.is_none() {
            0
        } else if self.view == View::Recovered {
            3
        } else if self.view == View::Setup || scanning || self.rows.is_empty() {
            1
        } else {
            2
        };
        let reviewed = !self.rows.is_empty() && !scanning;
        let recovered = !self.saved.is_empty() && self.job.is_none();
        (
            cur,
            [
                self.loaded.is_some(),
                reviewed,
                reviewed && (cur == 3 || recovered),
                recovered && cur == 3,
            ],
        )
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll();
        self.demo_scan();
        self.demo_after();
        let bar = |fill| egui::Frame::NONE.fill(fill);
        egui::Panel::top("header")
            .exact_size(60.0)
            .frame(bar(BG1).inner_margin(egui::Margin::symmetric(24, 0)))
            .show(ui, |ui| self.header(ui));
        if self.job.is_some() && !self.show_settings {
            egui::Panel::top("hud")
                .exact_size(34.0)
                .frame(bar(BG1))
                .show(ui, |ui| self.hud_strip(ui));
        }
        egui::Panel::bottom("activity")
            .exact_size(if self.log_big { 260.0 } else { 74.0 })
            .resizable(false)
            .show_separator_line(false)
            .frame(bar(BG0))
            .show(ui, |ui| self.activity_dock(ui));
        if self.show_settings {
            egui::Panel::left("settings_nav")
                .exact_size(236.0)
                .resizable(false)
                .frame(bar(BG1))
                .show(ui, |ui| {
                    settings::nav(ui, &mut self.settings_nav, &self.cfg_status)
                });
            egui::CentralPanel::default()
                .frame(bar(BG0))
                .show(ui, |ui| {
                    if let settings::Action::Close = settings::page(
                        ui,
                        &mut self.cfg,
                        &mut self.settings_nav,
                        &settings::AboutInfo { admin: self.admin },
                    ) {
                        self.show_settings = false;
                    }
                });
            self.persist_settings(ui.ctx());
            self.repaint(ui.ctx());
            return;
        }
        egui::Panel::top("map")
            .frame(bar(BG0).inner_margin(egui::Margin::symmetric(24, 0)))
            .show(ui, |ui| self.map_strip(ui));
        match self.view {
            View::Setup => {
                egui::CentralPanel::default()
                    .frame(bar(BG0))
                    .show(ui, |ui| self.setup_view(ui));
            }
            View::Recovered => {
                egui::CentralPanel::default()
                    .frame(bar(BG0))
                    .show(ui, |ui| self.recovered_view(ui));
            }
            View::Results => {
                let scanning = self.job.is_some() && self.job_kind != Some(JobKind::Recover);
                if !scanning && !self.rows.is_empty() {
                    egui::Panel::bottom("review_bar")
                        .exact_size(64.0)
                        .resizable(false)
                        .show_separator_line(false)
                        .frame(bar(BG1))
                        .show(ui, |ui| self.review_bar(ui));
                }
                egui::Panel::left("bytype")
                    .exact_size(220.0)
                    .resizable(false)
                    .frame(bar(BG1))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("bytype")
                            .show(ui, |ui| self.by_type(ui));
                    });
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    self.current = None;
                    self.preview = PreviewState::None;
                }
                if self.current.is_some_and(|i| i < self.rows.len()) {
                    egui::Panel::right("preview")
                        .resizable(true)
                        .default_size(400.0)
                        .min_size(280.0)
                        .max_size(680.0)
                        .frame(bar(BG0).inner_margin(egui::Margin::symmetric(20, 0)))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("preview_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| self.preview_panel(ui));
                        });
                }
                egui::CentralPanel::default()
                    .frame(bar(BG0))
                    .show(ui, |ui| self.results_view(ui));
            }
        }
        self.repaint(ui.ctx());
        self.persist_settings(ui.ctx());
    }
}

impl App {
    fn repaint(&self, ctx: &egui::Context) {
        if self.job.is_some()
            || self.loading
            || self.drives_loading
            || matches!(self.preview, PreviewState::Loading)
        {
            ctx.request_repaint_after(Duration::from_millis(self.cfg.refresh_ms));
        }
    }
}

/// Folder-list key for carved files (which have no folder).
const CARVED_KEY: &str = "\u{0}carved";

fn status_matches(f: StatusFilter, r: &Row) -> bool {
    match f {
        StatusFilter::All => true,
        StatusFilter::Recoverable => r.status.recoverable(),
        StatusFilter::Good => matches!(
            r.status.badge(),
            widgets::Badge::Good | widgets::Badge::CopyFound
        ),
        StatusFilter::Partial => r.status.badge() == widgets::Badge::Partial,
        StatusFilter::Lost => matches!(
            r.status.badge(),
            widgets::Badge::Overwritten
                | widgets::Badge::Erased
                | widgets::Badge::Empty
                | widgets::Badge::Unsupported
        ),
        StatusFilter::Carved => r.status.badge() == widgets::Badge::Carved,
    }
}

fn folder_matches(folder: &str, r: &Row) -> bool {
    if folder.is_empty() {
        return true;
    }
    match &r.loc {
        Loc::Carved(_) => folder == CARVED_KEY,
        Loc::File { file, .. } => {
            file.path.len() > folder.len()
                && file.path.starts_with(folder)
                && file.path.as_bytes()[folder.len()] == b'/'
        }
    }
}

/// Folder tree of the results: every folder that holds found files, in tree order,
/// with its depth and the number of files under it.
fn folder_tree(rows: &[Row]) -> Vec<(String, usize, usize)> {
    let mut m: BTreeMap<String, usize> = BTreeMap::new();
    for r in rows {
        if let Loc::File { file, .. } = &r.loc {
            let mut end = 0;
            while let Some(k) = file.path[end..].find('/') {
                end += k;
                *m.entry(file.path[..end].to_string()).or_default() += 1;
                end += 1;
            }
        }
    }
    let mut v: Vec<(String, usize, usize)> = m
        .into_iter()
        .map(|(k, n)| {
            let d = k.matches('/').count();
            (k, d, n)
        })
        .collect();
    // '/' sorts after ' ' and other punctuation; order by components so children follow
    // their parent.
    v.sort_by(|a, b| a.0.split('/').cmp(b.0.split('/')));
    v
}
