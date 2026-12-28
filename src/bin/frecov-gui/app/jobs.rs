//! Background work: scans, recovery, copy hunts, previews and thumbnails.

use super::*;

impl App {
    /// Give lost entries a carved copy with the same type and exact size.
    pub(super) fn match_copies(&mut self) -> usize {
        let mut n = 0;
        let mut used: std::collections::HashSet<u64> = self
            .rows
            .iter()
            .filter_map(|r| r.copy.as_ref().map(|c| c.offset))
            .collect();
        for r in &mut self.rows {
            if !r.status.lost() {
                continue;
            }
            let key = (norm_ext(&r.ext), r.size);
            let Some(c) = self
                .copies
                .get(&key)
                .and_then(|v| v.iter().find(|f| !used.contains(&f.offset)))
                .cloned()
            else {
                continue;
            };
            used.insert(c.offset);
            r.place = format!("copy at 0x{:X}", c.offset);
            r.copy = Some(c);
            r.status = RowStatus::Copy;
            n += 1;
        }
        if n > 0 {
            self.filter_dirty = true;
            self.counts.clear();
            for r in &self.rows {
                let c = self.counts.entry(type_key(&r.ext).to_string()).or_default();
                c.0 += 1;
                c.1 += r.size;
            }
        }
        n
    }

    /// Deep-scan for the types of lost entries; matches are attached when it finishes.
    pub(super) fn start_copy_hunt(&mut self) {
        let Some((_, src)) = self.loaded.clone() else {
            return;
        };
        let mut types: Vec<String> = self
            .rows
            .iter()
            .filter(|r| r.status.lost())
            .map(|r| norm_ext(&r.ext))
            .filter(|t| carve::validate_types(std::slice::from_ref(t)).is_ok())
            .collect();
        types.sort();
        types.dedup();
        if types.is_empty() {
            self.log(
                Level::Warn,
                "None of the lost files has a type the deep scan can recognise (e.g. jpg, png, pdf, docx, zip, mp4), so there is nothing to search for.",
            );
            return;
        }
        self.log(
            Level::Info,
            format!("Searching for lost copies of: {}", types.join(", ")),
        );
        self.view = View::Results;
        let parts = self.parts.clone();
        let (start, end) = range_of(&*src, &parts, self.part_sel);
        let opts = self.deep_opts(start, end, types);
        let (free, names) = (self.cfg.free_only, self.cfg.content_names);
        self.copy_hunt = true;
        self.start_job(JobKind::Deep, "Find lost copies", move |o, stop| {
            deep_scan(&*src, &parts, opts, free, names, o, stop)
        });
    }

    /// Deep-scan options from the settings, for `[start, end)` and these types.
    fn deep_opts(&self, start: u64, end: u64, types: Vec<String>) -> carve::Opts {
        carve::Opts {
            start,
            end,
            stride: self.cfg.stride,
            types,
            skip_found: self.cfg.skip_found,
            min_size: self.cfg.min_kib << 10,
            dead_limit: self.cfg.dead_mib << 20,
            read_ahead: self.cfg.read_ahead,
            fragments: self.cfg.rebuild_pieces,
            decode_all: self.cfg.decode_all,
            ..Default::default()
        }
    }

    pub(super) fn load_preview(&mut self, idx: usize) {
        self.current = Some(idx);
        self.preview_id += 1;
        let Some((_, src)) = &self.loaded else { return };
        let (src, row, id, tx, ctx) = (
            src.clone(),
            self.rows[idx].clone(),
            self.preview_id,
            self.bg_tx.clone(),
            self.ctx.clone(),
        );
        self.preview = PreviewState::Loading;
        let aux = video_sibling(&self.rows, &self.rows[idx]);
        let (limit, hex) = (self.cfg.preview_mib << 20, self.cfg.hex_bytes);
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                make_preview(src, &row, aux.as_ref(), limit, hex)
            }))
            .unwrap_or_else(|_| Err("preview failed".into()));
            let _ = tx.send(Bg::Preview(id, res));
            ctx.request_repaint();
        });
    }

    pub(super) fn reset_thumbs(&mut self) {
        self.thumb_gen.fetch_add(1, Ordering::Relaxed);
        self.thumb_q.lock().unwrap().clear();
        self.thumbs.clear();
        self.thumb_order.clear();
    }

    /// The thumbnail for row `i`; asks for it (made in the background) the first time.
    pub(super) fn thumb(&mut self, i: usize) -> Option<egui::TextureHandle> {
        if !self.cfg.thumbs {
            return None;
        }
        match self.thumbs.get(&i) {
            Some(ThumbState::Ready(t)) => return Some(t.clone()),
            Some(_) => return None,
            None => {}
        }
        let (_, src) = self.loaded.as_ref()?;
        if !has_thumb(&self.rows[i].ext)
            || matches!(
                self.rows[i].status,
                RowStatus::Fs(Status::Overwritten | Status::Erased)
            )
        {
            self.thumbs.insert(i, ThumbState::Missing);
            return None;
        }
        self.thumbs.insert(i, ThumbState::Pending);
        let gen = self.thumb_gen.load(Ordering::Relaxed);
        let aux = video_sibling(&self.rows, &self.rows[i]);
        let mut q = self.thumb_q.lock().unwrap();
        q.push((gen, i, self.rows[i].clone(), aux));
        // a few workers (settings); the newest request (what is on screen now) goes first
        if self.thumb_busy.load(Ordering::Relaxed) < self.cfg.thumb_workers {
            self.thumb_busy.fetch_add(1, Ordering::Relaxed);
            let (q, busy, cur) = (
                self.thumb_q.clone(),
                self.thumb_busy.clone(),
                self.thumb_gen.clone(),
            );
            let (src, tx, ctx) = (src.clone(), self.bg_tx.clone(), self.ctx.clone());
            let limit = (self.cfg.preview_mib << 20).min(64 << 20);
            std::thread::spawn(move || loop {
                let (gen, i, row, aux) = {
                    let mut q = q.lock().unwrap();
                    match q.pop() {
                        Some(j) => j,
                        None => {
                            busy.fetch_sub(1, Ordering::Relaxed);
                            return;
                        }
                    }
                };
                if gen != cur.load(Ordering::Relaxed) {
                    continue;
                }
                let img = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    make_thumb(src.clone(), &row, aux.as_ref(), limit)
                }))
                .ok()
                .flatten();
                let _ = tx.send(Bg::Thumb(gen, i, img));
                ctx.request_repaint();
            });
        }
        None
    }

    /// Copy a listed file to %TEMP%\frecov-preview and open it with its default app.
    pub(super) fn open_external(&mut self, idx: usize) {
        let Some((spec, src)) = &self.loaded else {
            return;
        };
        let dir = std::env::temp_dir().join("frecov-preview");
        if let Err(e) = safety::check_output(spec, &dir) {
            self.log(
                Level::Warn,
                format!(
                    "Open: the temporary folder is on the drive being recovered, so the copy \
                     could overwrite lost data ({e}). Recover the file to another drive instead."
                ),
            );
            return;
        }
        let row = self.rows[idx].clone();
        let (src, tx, ctx) = (src.clone(), self.bg_tx.clone(), self.ctx.clone());
        let base = row.name.rsplit('/').next().unwrap_or(&row.name).to_string();
        self.log(
            Level::Info,
            format!("Opening {base} ({})…", human(row.size)),
        );
        std::thread::spawn(move || {
            let res = (|| -> std::io::Result<PathBuf> {
                std::fs::create_dir_all(&dir)?;
                let safe: String = base
                    .chars()
                    .map(|c| {
                        if "<>:\"/\\|?*".contains(c) || c.is_control() {
                            '_'
                        } else {
                            c
                        }
                    })
                    .collect();
                let name = if safe.is_empty() {
                    "file".to_string()
                } else {
                    safe
                };
                let path = unique(dir.join(name));
                let view = FileView::new(src, &row);
                let mut f = std::io::BufWriter::new(std::fs::File::create(&path)?);
                let mut buf = vec![0u8; 1 << 20];
                let mut off = 0u64;
                while off < view.len() {
                    let n = ((view.len() - off) as usize).min(buf.len());
                    read_tolerant(&view, off, &mut buf[..n]);
                    f.write_all(&buf[..n])?;
                    off += n as u64;
                }
                f.flush()?;
                drop(f);
                std::process::Command::new("explorer").arg(&path).spawn()?;
                Ok(path)
            })();
            let msg = match res {
                Ok(p) => (
                    Level::Ok,
                    format!("Opened a temporary copy: {}", p.display()),
                ),
                Err(e) => (Level::Error, format!("Could not open {base}: {e}")),
            };
            let _ = tx.send(Bg::Log(msg.0, msg.1));
            ctx.request_repaint();
        });
    }

    pub(super) fn start_scan(&mut self) {
        let Some((spec, src)) = self.loaded.clone() else {
            return;
        };
        self.paused = None;
        self.rows.clear();
        self.row_t.clear();
        self.counts.clear();
        self.reset_thumbs();
        self.filter_dirty = true;
        self.current = None;
        self.preview = PreviewState::None;
        if self.mode != Mode::Image {
            self.view = View::Results;
        }
        let parts = self.parts.clone();
        let sel = self.part_sel;
        match self.mode {
            Mode::Quick => {
                let q = QuickOpts {
                    include_live: self.cfg.include_live,
                    recycle_names: self.cfg.recycle_names,
                    shadow_of: frecov::device::shadow_volume_letter(&spec),
                    check_erased: frecov::device::may_be_erased(&spec),
                };
                self.start_job(JobKind::Quick, "Quick scan", move |o, stop| {
                    quick_scan(&*src, &parts, sel, &q, o, stop)
                });
            }
            Mode::Lost => {
                let q = QuickOpts {
                    include_live: true,
                    recycle_names: self.cfg.recycle_names,
                    shadow_of: None,
                    check_erased: frecov::device::may_be_erased(&spec),
                };
                self.start_job(JobKind::Quick, "Lost partition scan", move |o, stop| {
                    lost_scan(&*src, &parts, sel, &q, o, stop)
                });
            }
            Mode::Deep => {
                let (start, end) = range_of(&*src, &parts, sel);
                let types: Vec<String> = if self.types.iter().all(|t| t.2) {
                    vec![]
                } else {
                    self.types
                        .iter()
                        .filter(|t| t.2)
                        .map(|t| t.0.to_string())
                        .collect()
                };
                let mut opts = self.deep_opts(start, end, types);
                opts.checkpoint = Some(Arc::default());
                let (free, names) = (self.cfg.free_only, self.cfg.content_names);
                self.paused = Some(Paused {
                    spec,
                    len: src.len(),
                    free_only: free,
                    opts: opts.clone(),
                });
                self.start_job(JobKind::Deep, "Deep scan", move |o, stop| {
                    deep_scan(&*src, &parts, opts, free, names, o, stop)
                });
            }
            Mode::Image => {
                let out = PathBuf::from(self.image_path.trim());
                let (start, end) = range_of(&*src, &parts, sel);
                self.last_out = out.parent().map(Path::to_path_buf);
                let (retries, block) = (self.cfg.image_retries, self.cfg.image_block_kib << 10);
                self.start_job(JobKind::Image, "Imaging", move |o, stop| {
                    make_image(&*src, &spec, start, end, &out, retries, block, o, stop)
                });
            }
        }
    }

    /// Is there an unfinished deep scan of the open source?
    pub(super) fn can_resume(&self) -> bool {
        self.job.is_none()
            && match (&self.paused, &self.loaded) {
                (Some(p), Some((spec, src))) => p.spec == *spec && p.len == src.len(),
                _ => false,
            }
    }

    /// Go on with the deep scan that was stopped; its results stay in the list.
    pub(super) fn resume_scan(&mut self) {
        let (Some(p), Some((_, src))) = (&self.paused, self.loaded.clone()) else {
            return;
        };
        let (opts, free, names) = (p.opts.clone(), p.free_only, self.cfg.content_names);
        let parts = self.parts.clone();
        self.view = View::Results;
        self.start_job(JobKind::Deep, "Deep scan", move |o, stop| {
            deep_scan(&*src, &parts, opts, free, names, o, stop)
        });
        if let Some(m) = &mut self.map {
            for off in self.rows.iter().filter_map(|r| r.first_offset()) {
                m.add_found(off);
            }
        }
    }

    /// Save this PC's cached Explorer thumbnails into the save folder.
    pub(super) fn start_thumbs(&mut self) {
        let base = PathBuf::from(self.cfg.out_dir.trim());
        if self.cfg.out_dir.trim().is_empty() {
            self.log(
                Level::Error,
                "Choose a folder to save to first (on another drive).",
            );
            return;
        }
        let out = base.join("windows-thumbnails");
        self.last_out = Some(out.clone());
        self.saved.clear();
        self.rec_total = 0;
        self.thumbs_mode = true;
        self.view = View::Recovered;
        self.current = None;
        let spec = self.loaded.as_ref().map(|l| l.0.clone());
        let min_px = self.cfg.thumbs_min_px;
        self.start_job(JobKind::Recover, "Windows thumbnails", move |o, stop| {
            save_thumbs(spec, &out, min_px, o, stop)
        });
    }

    pub(super) fn start_recover(&mut self) {
        let Some((spec, src)) = self.loaded.clone() else {
            return;
        };
        let rows: Vec<Row> = self.rows.iter().filter(|r| r.selected).cloned().collect();
        let out = PathBuf::from(self.cfg.out_dir.trim());
        self.thumbs_mode = false;
        self.last_out = Some(out.clone());
        self.saved.clear();
        self.rec_total = rows.len();
        self.view = View::Recovered;
        self.current = None;
        // The map shows where the recovered files came from.
        self.map = self.idle_map();
        if let Some(m) = &mut self.map {
            for off in rows.iter().filter_map(|r| r.first_offset()) {
                m.add_found(off);
            }
        }
        let (report, repair_on, salvage_on) =
            (self.cfg.write_report, self.cfg.repair, self.cfg.salvage);
        self.start_job(JobKind::Recover, "Recover", move |o, stop| {
            recover(
                &*src, &spec, rows, &out, report, repair_on, salvage_on, o, stop,
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(app: &mut App) {
        let t = Instant::now();
        while app.job.is_some() {
            assert!(t.elapsed() < Duration::from_secs(30), "the scan hangs");
            app.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The texts drawn by the strip above the results.
    fn drawn(app: &mut App, ctx: &egui::Context) -> Vec<String> {
        fn texts(s: &egui::Shape, out: &mut Vec<String>) {
            match s {
                egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for _ in 0..2 {
            out.clear();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0));
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut frame = ctx.run_ui(input, |ui| app.map_strip(ui));
            frame.textures_delta.clear();
            frame.shapes.iter().for_each(|s| texts(&s.shape, &mut out));
        }
        out
    }

    fn offsets(app: &App) -> Vec<Option<u64>> {
        app.rows.iter().map(|r| r.first_offset()).collect()
    }

    #[test]
    fn lost_partition_is_listed() {
        let z = include_bytes!("../../../../tests/fixtures/ext4.img.z");
        let volume = miniz_oxide::inflate::decompress_to_vec_zlib(z).unwrap();
        let mut disk = vec![0u8; 3 << 20];
        disk.extend_from_slice(&volume);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.bin");
        std::fs::write(&path, &disk).unwrap();

        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut app = App::new(&ctx);
        app.cfg = Settings::default();
        let spec = path.to_str().unwrap().to_string();
        let src = Arc::new(DiskSource::open(&spec).unwrap());
        app.loaded = Some((spec, src));
        app.mode = Mode::Lost;
        app.start_scan();
        wait(&mut app);
        let row = app.rows.iter().find(|r| r.name == "Docs/report.txt");
        let row = row.expect("not listed");
        assert!(row.status == RowStatus::Fs(Status::Good));
        assert!(row.first_offset().unwrap() > 3 << 20);
    }

    #[test]
    fn stopped_deep_scan_goes_on() {
        // a small GIF every 700 KiB
        let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
        gif.extend_from_slice(
            b"\x21\xf9\x04\0\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x4c\x01\0;",
        );
        let mut disk = vec![0u8; 24 << 20];
        for at in (0..disk.len() - 4096).step_by(700 << 10) {
            disk[at..at + gif.len()].copy_from_slice(&gif);
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disk.bin");
        std::fs::write(&path, &disk).unwrap();

        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut app = App::new(&ctx);
        app.cfg = Settings::default();
        let spec = path.to_str().unwrap().to_string();
        let src = Arc::new(DiskSource::open(&spec).unwrap());
        app.loaded = Some((spec, src));
        app.mode = Mode::Deep;
        app.start_scan();
        wait(&mut app);
        let whole = offsets(&app);
        assert_eq!(whole.len(), (disk.len() - 4096).div_ceil(700 << 10));
        assert!(!app.can_resume());
        assert!(!drawn(&mut app, &ctx).iter().any(|t| t.contains("RESUME")));

        app.start_scan();
        app.job
            .as_ref()
            .unwrap()
            .stop
            .store(true, Ordering::Relaxed);
        wait(&mut app);
        assert!(!app.rows.is_empty() && app.rows.len() < whole.len());
        assert!(app.can_resume());
        let texts = drawn(&mut app, &ctx);
        assert!(texts.iter().any(|t| t.contains("RESUME")), "{texts:?}");

        app.resume_scan();
        wait(&mut app);
        assert_eq!(offsets(&app), whole);
        assert!(!app.can_resume());
    }
}
