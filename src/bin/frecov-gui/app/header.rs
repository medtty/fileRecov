//! Top bar (logo, drive picker, steps, badges) and the dashboard strips.

use super::*;

impl App {
    pub(super) fn header(&mut self, ui: &mut egui::Ui) {
        let busy = self.job.is_some();
        let full = ui.max_rect();
        let (cur, done) = self.step();
        let right_w = 300.0;
        let left_w = 340.0_f32.min(full.width() * 0.36);
        let mid = full.width() - left_w - right_w - 2.0 * S4;
        let compact = mid < widgets::stepper_width(ui, cur, false);
        let sw = widgets::stepper_width(ui, cur, compact);

        let left = Rect::from_min_size(full.min, vec2(left_w, full.height()));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(left)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = S3;
                let w = widgets::wordmark(ui, 22.0).rect.width();
                self.drive_picker(ui, left_w - w - S3, busy);
            },
        );
        if mid >= sw {
            let x = full.left() + left_w + S4 + (mid - sw) / 2.0;
            let r = Rect::from_min_size(pos2(x, full.top()), vec2(sw + 4.0, full.height()));
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(r)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                |ui| match widgets::stepper(ui, cur, done, compact) {
                    Some(0 | 1) if self.job.is_none() => self.view = View::Setup,
                    Some(2) if !self.rows.is_empty() => self.view = View::Results,
                    Some(3) if !self.saved.is_empty() || self.rec_total > 0 => {
                        self.view = View::Recovered
                    }
                    _ => {}
                },
            );
        }
        let right = Rect::from_min_max(pos2(full.right() - right_w, full.top()), full.max);
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(right)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = S2;
                let (icon, tip) = if self.show_settings {
                    (ic::X, "Close settings")
                } else {
                    (ic::GEAR_SIX, "Settings")
                };
                if widgets::icon_button(ui, icon, self.show_settings).on_hover_text(tip).clicked() {
                    self.show_settings = !self.show_settings;
                }
                if self.admin {
                    widgets::state_badge(ui, ic::SHIELD_CHECK, "Admin", MINT)
                        .on_hover_text("Running as administrator: whole disks can be opened.");
                } else {
                    let label = if self.elevating { "Asking…" } else { "Not admin" };
                    let r = widgets::state_badge(ui, ic::SHIELD, label, SAND).on_hover_text(if busy {
                        "Internal disks and whole disks need administrator rights. Stop the running job to restart as admin."
                    } else {
                        "Internal disks and whole disks need administrator rights. Click to restart as admin (Windows asks, then this window closes)."
                    });
                    if r.clicked() && !busy && !self.elevating {
                        self.elevating = true;
                        self.log(Level::Info, "Asking Windows for an administrator copy. This window closes once it starts.");
                        let (tx, ctx, src) = (self.bg_tx.clone(), self.ctx.clone(), self.source.trim().to_string());
                        std::thread::spawn(move || {
                            let _ = tx.send(Bg::Elevated(relaunch_as_admin(&src)));
                            ctx.request_repaint();
                        });
                    }
                }
                widgets::state_badge(ui, ic::LOCK_SIMPLE, "Read-only", MINT)
                    .on_hover_text("Sources are only ever opened read-only. Nothing is written to the drive being recovered.");
            },
        );
    }

    /// Header drive button and its popup: drives, partition choice, path or image file.
    pub(super) fn drive_picker(&mut self, ui: &mut egui::Ui, max_w: f32, busy: bool) {
        let label = if self.loading {
            format!("Opening {}…", self.source.trim())
        } else if let Some((_, src)) = &self.loaded {
            self.drives
                .iter()
                .find(|d| d.spec == self.source.trim())
                .map(|d| d.label.clone())
                .unwrap_or_else(|| format!("{} · {}", src.path(), human(src.len())))
        } else {
            "Choose a drive…".into()
        };
        let resp = ui
            .add_enabled_ui(!busy, |ui| widgets::drive_button(ui, &label, max_w))
            .inner
            .on_disabled_hover_text("Stop the running job first");
        let mut pick = None;
        let mut open = false;
        let mut refresh = false;
        egui::Popup::from_toggle_button_response(&resp)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(460.0)
            .show(|ui| {
                ui.set_min_width(460.0);
                ui.spacing_mut().item_spacing.y = S1;
                widgets::section(ui, "Drives");
                if self.drives.is_empty() {
                    ui.label(
                        RichText::new(if self.drives_loading {
                            "Looking for drives…"
                        } else {
                            "No drives found"
                        })
                        .color(DIM),
                    );
                }
                for d in &self.drives {
                    let sel = self.source.trim() == d.spec;
                    if ui
                        .add(
                            egui::Button::selectable(sel, RichText::new(&d.label).font(mono(12.0)))
                                .min_size(vec2(440.0, 26.0)),
                        )
                        .clicked()
                    {
                        pick = Some(d.spec.clone());
                        ui.close();
                    }
                }
                if self.loaded.is_some() && !self.parts.is_empty() {
                    ui.add_space(S2);
                    widgets::section(ui, "Scan");
                    let len = self.loaded.as_ref().map_or(0, |l| l.1.len());
                    ui.radio_value(
                        &mut self.part_sel,
                        None,
                        RichText::new(format!("whole drive · {}", human(len))).font(mono(12.0)),
                    );
                    for p in &self.parts {
                        let c = if p.fs.undelete_supported() { TEXT } else { DIM };
                        ui.radio_value(
                            &mut self.part_sel,
                            Some(p.index),
                            RichText::new(format!(
                                "P{} · {} · {} · starts at 0x{:X}",
                                p.index,
                                p.fs.name(),
                                human(p.len),
                                p.start
                            ))
                            .font(mono(12.0))
                            .color(c),
                        );
                    }
                }
                ui.add_space(S2);
                widgets::section(ui, "Other source");
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.source)
                            .font(mono(12.0))
                            .desired_width(300.0)
                            .hint_text("E:  disk1  or image path"),
                    );
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        open = true;
                    }
                    if widgets::button(ui, Kind::Secondary, ic::HARD_DRIVE, "Open", true).clicked()
                    {
                        open = true;
                    }
                });
                ui.horizontal(|ui| {
                    if widgets::button(ui, Kind::Secondary, ic::FILE, "Image file…", true).clicked()
                    {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_title("Open a disk image")
                            .pick_file()
                        {
                            pick = Some(p.display().to_string());
                        }
                    }
                    if widgets::button(ui, Kind::Ghost, ic::ARROWS_CLOCKWISE, "Refresh list", true)
                        .clicked()
                    {
                        refresh = true;
                    }
                });
                if open {
                    ui.close();
                }
            });
        if refresh {
            self.refresh_drives();
        }
        if let Some(p) = pick {
            self.source = p;
            open = true;
        }
        if open {
            self.load_source();
        }
    }

    /// Telemetry strip under the header while a job runs.
    pub(super) fn hud_strip(&mut self, ui: &mut egui::Ui) {
        let rate = self.rate();
        let speed = if self.bytes {
            format!("{}/s", human(rate as u64))
        } else {
            format!("{rate:.0}/s")
        };
        let eta = if rate > 0.0 && self.done < self.total {
            fmt_dur(Duration::from_secs_f64(
                (self.total - self.done) as f64 / rate,
            ))
        } else {
            "—".into()
        };
        let found_bytes: u64 = self.counts.values().map(|c| c.1).sum();
        let found = format!("{} · {}", self.rows.len(), human(found_bytes));
        let elapsed = self
            .job
            .as_ref()
            .map(|j| j.started.elapsed())
            .or(self.last_elapsed)
            .map_or("—".into(), fmt_dur);
        let mut items: Vec<(&str, String, bool)> = Vec::new();
        let kind = self.job_kind;
        if kind != Some(JobKind::Quick) {
            items.push(("SPEED", speed, true));
            items.push(("PEAK", format!("{:.1}", self.peak), false));
            items.push(("ETA", eta, true));
        }
        if kind == Some(JobKind::Recover) {
            items.push(("COPIED", format!("{} of {}", self.done, self.total), true));
        } else if kind != Some(JobKind::Image) {
            items.push(("FOUND", found, true));
        }
        if let Some(s) = self.stats {
            items.push((
                "SIGNATURES",
                format!("{} · {} rejected", s.candidates, s.rejected),
                false,
            ));
            let cells = self.map.as_ref().map_or(0, |m| m.error_cells());
            items.push((
                "UNREADABLE",
                format!("{} · {cells} cells", human(s.read_errors)),
                true,
            ));
        }
        items.push(("ELAPSED", elapsed, false));
        widgets::hud(ui, &items);
    }

    /// The drive map strip: what this step is about, the map, its legend.
    pub(super) fn map_strip(&mut self, ui: &mut egui::Ui) {
        let running = self.job.is_some();
        let (cur, _) = self.step();
        ui.add_space(14.0);
        // Only a deep scan searches space; quick scans keep the free / in-use map and
        // mark where the files they list start.
        let recovered_view = self.view == View::Recovered;
        let legend = match (running, self.stats.is_some()) {
            _ if recovered_view => MapLegend::Recovered,
            (true, true) => MapLegend::Scan,
            (false, true) => MapLegend::Review,
            _ => MapLegend::Idle,
        };
        // title row
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = S4;
            if let Some(e) = &self.src_err {
                ui.label(
                    RichText::new("Can't open this drive")
                        .font(semi(15.0))
                        .color(WHITE),
                );
                ui.label(RichText::new(e).font(sans(13.0)).color(tint(ROSE)));
                return;
            }
            if self.loading {
                ui.label(
                    RichText::new(format!("Opening {} read-only…", self.source.trim()))
                        .font(semi(15.0))
                        .color(WHITE),
                );
                ui.spinner();
                return;
            }
            let Some((_, src)) = &self.loaded else {
                ui.label(RichText::new("Drive map").font(semi(15.0)).color(WHITE));
                ui.label(
                    RichText::new(
                        "Pick a drive at the top left to see where deleted files can be.",
                    )
                    .font(sans(13.5))
                    .color(TEXT2),
                );
                return;
            };
            let len = src.len();
            if recovered_view && self.thumbs_mode {
                ui.label(
                    RichText::new("Thumbnails come from this PC's cache, not from the drive")
                        .font(semi(15.0))
                        .color(WHITE),
                );
            } else if recovered_view && !running {
                let n = self.saved.iter().filter(|x| x.path.is_some()).count();
                ui.label(
                    RichText::new(format!("Where your {n} files came from"))
                        .font(semi(15.0))
                        .color(WHITE),
                );
            } else if running {
                let frac = if self.total > 0 {
                    self.done as f32 / self.total as f32
                } else {
                    0.0
                };
                let pct = spaced(
                    ui,
                    &format!("{:.1}", frac * 100.0),
                    mono_med(30.0),
                    WHITE,
                    -0.6,
                );
                let (r, _) = ui.allocate_exact_size(pct.size() + vec2(16.0, 0.0), Sense::hover());
                let pw = pct.size().x;
                let ph = pct.size().y;
                ui.painter().galley(r.min, pct, WHITE);
                ui.painter().text(
                    pos2(r.left() + pw + 1.0, r.top() + ph - 4.0),
                    egui::Align2::LEFT_BOTTOM,
                    "%",
                    mono(16.0),
                    DIM,
                );
                let desc = match self.stats {
                    Some(_) if self.bytes && self.total > 0 => {
                        let rate = self.rate();
                        let left = if rate > 0.0 && self.done < self.total {
                            format!(
                                " · about {} left",
                                fmt_dur(Duration::from_secs_f64(
                                    (self.total - self.done) as f64 / rate
                                ))
                            )
                        } else {
                            String::new()
                        };
                        format!(
                            "Deep scan · {} of {} searched{left}",
                            human(self.done),
                            human(self.total)
                        )
                    }
                    _ => self.phase.clone(),
                };
                ui.label(RichText::new(desc).font(sans(13.5)).color(TEXT2));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = S2;
                    if let Some(j) = &self.job {
                        if widgets::button_sized(
                            ui,
                            Kind::Danger,
                            ic::STOP,
                            "Stop",
                            true,
                            26.0,
                            None,
                        )
                        .clicked()
                        {
                            j.stop.store(true, Ordering::Relaxed);
                            self.phase = "Stopping…".into();
                            self.log(Level::Warn, "Stop requested; finishing the current chunk");
                        }
                    }
                    widgets::state_badge(ui, ic::PULSE, "Running", ICE);
                });
            } else if cur >= 2 {
                let n = self.rows.len();
                ui.label(
                    RichText::new(format!("{n} files found"))
                        .font(semi(15.0))
                        .color(WHITE),
                );
                let mut by = [0usize; 4];
                for r in &self.rows {
                    match r.status.badge() {
                        widgets::Badge::Good | widgets::Badge::CopyFound => by[0] += 1,
                        widgets::Badge::Partial => by[1] += 1,
                        widgets::Badge::Carved => by[3] += 1,
                        _ => by[2] += 1,
                    }
                }
                let mut parts = Vec::new();
                for (k, l) in [(0, "good"), (1, "partial"), (2, "lost"), (3, "carved")] {
                    if by[k] > 0 {
                        parts.push(format!("{} {l}", by[k]));
                    }
                }
                if let Some(d) = self.last_elapsed {
                    parts.push(fmt_dur(d));
                }
                ui.label(
                    RichText::new(parts.join(" · "))
                        .font(mono(12.5))
                        .color(TEXT2),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.result_badge(ui);
                });
            } else {
                ui.label(RichText::new("Drive map").font(semi(15.0)).color(WHITE));
                let sub = match &self.free {
                    None => "Reading the cluster map…".to_string(),
                    Some(f) if f.fat > 0 => format!(
                        "Cluster map read in {:.1} s. Deleted files can only be in the free cells.",
                        f.ms as f64 / 1000.0
                    ),
                    _ => {
                        "No free-space map for this filesystem yet: a deep scan searches all of it."
                            .into()
                    }
                };
                ui.label(RichText::new(sub).font(sans(13.5)).color(TEXT2));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(f) = self.free.as_ref().filter(|f| f.fat > 0) {
                        let fb = f.free_bytes().min(len);
                        ui.label(
                            RichText::new(format!(
                                "{} free · {} in use",
                                human(fb),
                                human(len - fb)
                            ))
                            .font(mono(12.0))
                            .color(TEXT2),
                        );
                        self.resume_button(ui);
                    } else if self.run_state != RunState::Idle {
                        self.result_badge(ui);
                    }
                });
            }
        });
        ui.add_space(10.0);
        let pos = self.stats.map_or(0, |s| s.pos);
        match &self.map {
            Some(m) => {
                let shown_pos = if legend == MapLegend::Review {
                    u64::MAX
                } else {
                    pos
                };
                m.show(ui, shown_pos, running && !self.cfg.reduce_motion, legend);
                ui.add_space(S2);
                ui.horizontal(|ui| {
                    DiskMap::legend(ui, legend);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (a, b) = m.span();
                        let cell = human(m.cell_bytes());
                        let info = match (legend, self.stats) {
                            (MapLegend::Scan, Some(s)) => {
                                format!(
                                    "cursor 0x{:X} · range {} of {} · 1 cell = {cell}",
                                    s.pos, s.range, s.ranges
                                )
                            }
                            (MapLegend::Recovered, _) => format!(
                                "source untouched · 0 bytes written to {}",
                                self.source.trim()
                            ),
                            _ => format!("1 cell = {cell} · 0x{a:X} → 0x{b:X}"),
                        };
                        ui.label(RichText::new(info).font(mono(10.5)).color(DIM));
                    });
                });
            }
            None => {
                // Empty frame keeps the layout steady before a drive is open.
                let (r, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 86.0), Sense::hover());
                ui.painter().rect_filled(r, 0.0, BG1);
                ui.painter()
                    .rect_stroke(r, 0.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
                widgets::brackets(ui.painter(), r, 8.0, 1.0, LINE_STRONG);
            }
        }
        ui.add_space(14.0);
    }

    /// DONE / FAILED badge with the last result, and "Open folder" after a recovery.
    fn resume_button(&mut self, ui: &mut egui::Ui) {
        if self.can_resume()
            && widgets::button_sized(ui, Kind::Primary, ic::PLAY, "Resume scan", true, 26.0, None)
                .on_hover_text("Go on where the deep scan stopped; the files found so far stay")
                .clicked()
        {
            self.resume_scan();
        }
    }

    pub(super) fn result_badge(&mut self, ui: &mut egui::Ui) {
        self.resume_button(ui);
        if let Some(o) = self.last_out.clone() {
            if o.exists()
                && self.view != View::Recovered
                && widgets::button_sized(
                    ui,
                    Kind::Secondary,
                    ic::ARROW_SQUARE_OUT,
                    "Open folder",
                    true,
                    26.0,
                    None,
                )
                .clicked()
            {
                let _ = std::process::Command::new("explorer").arg(&o).spawn();
            }
        }
        match &self.last_result {
            Some(Ok(m)) if self.can_resume() => {
                widgets::state_badge(ui, ic::STOP, "Stopped", ICE).on_hover_text(m);
            }
            Some(Ok(m)) => {
                widgets::state_badge(ui, ic::CHECK, "Done", MINT).on_hover_text(m);
            }
            Some(Err(e)) => {
                widgets::state_badge(ui, ic::X, "Failed", ROSE).on_hover_text(e);
            }
            None => {}
        }
    }

    // ---- setup step: "What happened to your files?" ----
}
