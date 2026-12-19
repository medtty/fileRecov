//! Step 3: the results, as a list or a grid, with the type filter and the
//! bottom bar that starts recovery.

use super::*;

impl App {
    /// Left aside: folders (review), BY TYPE and the status filter.
    pub(super) fn by_type(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        let scanning = self.job.is_some() && self.job_kind != Some(JobKind::Recover);
        ui.add_space(14.0);
        let mut pick_type: Option<String> = None;
        let mut pick_status: Option<StatusFilter> = None;
        let mut pick_folder: Option<String> = None;
        let section = |ui: &mut egui::Ui, t: &str| {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(w - 24.0);
                    widgets::section(ui, t);
                });
            });
            ui.add_space(8.0);
        };
        ui.spacing_mut().item_spacing.y = 0.0;
        let total = self.rows.len();
        // folders, once the list stops changing
        if !scanning {
            if self.folders_n != self.rows.len() {
                self.folders = folder_tree(&self.rows);
                self.folders_n = self.rows.len();
            }
            let carved = self
                .rows
                .iter()
                .filter(|r| matches!(r.loc, Loc::Carved(_)))
                .count();
            let files = total - carved;
            if !self.folders.is_empty() {
                section(ui, "Folders");
                let src = self.source.trim().to_string();
                let fs = self
                    .parts
                    .iter()
                    .filter(|p| p.fs.undelete_supported())
                    .map(|p| format!("P{} {}", p.index, p.fs.name()))
                    .collect::<Vec<_>>()
                    .join(", ");
                let root = if fs.is_empty() {
                    src
                } else {
                    format!("{src} ({fs})")
                };
                if widgets::list_item(
                    ui,
                    w,
                    ic::HARD_DRIVE,
                    &root,
                    &files.to_string(),
                    self.folder_filter.is_empty(),
                )
                .clicked()
                {
                    pick_folder = Some(String::new());
                }
                for (path, depth, n) in self.folders.iter().take(400) {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    let sel = self.folder_filter == *path;
                    let icon = if sel { ic::FOLDER_OPEN } else { ic::FOLDER };
                    let indent = 18.0 * (*depth as f32 + 1.0).min(6.0);
                    if widgets::list_item_indent(ui, w, icon, name, &n.to_string(), sel, indent)
                        .on_hover_text(path)
                        .clicked()
                    {
                        pick_folder = Some(path.clone());
                    }
                }
                if carved > 0
                    && widgets::list_item(
                        ui,
                        w,
                        ic::SCAN,
                        "carved · no name",
                        &carved.to_string(),
                        self.folder_filter == CARVED_KEY,
                    )
                    .clicked()
                {
                    pick_folder = Some(CARVED_KEY.to_string());
                }
                ui.add_space(18.0);
            }
        }
        section(ui, "By type");
        if widgets::list_item(
            ui,
            w,
            ic::STACK,
            "all",
            &total.to_string(),
            self.type_filter.is_empty(),
        )
        .clicked()
        {
            pick_type = Some(String::new());
        }
        let mut kinds: Vec<(String, u64)> =
            self.counts.iter().map(|(k, v)| (k.clone(), v.0)).collect();
        kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (k, n) in kinds {
            let icon = if k == "other" {
                ic::FILE
            } else {
                widgets::type_icon(&k)
            };
            if widgets::list_item(ui, w, icon, &k, &n.to_string(), self.type_filter == k).clicked()
            {
                pick_type = Some(k);
            }
        }
        ui.add_space(18.0);
        section(ui, "Status");
        let count = |f: StatusFilter| self.rows.iter().filter(|r| status_matches(f, r)).count();
        for (f, icon, label) in [
            (StatusFilter::All, ic::STACK, "everything"),
            (
                StatusFilter::Recoverable,
                ic::DOWNLOAD_SIMPLE,
                "recoverable",
            ),
            (StatusFilter::Good, ic::CHECK, "good"),
            (StatusFilter::Partial, ic::SQUARE_HALF, "partial"),
            (StatusFilter::Lost, ic::X, "overwritten"),
            (StatusFilter::Carved, ic::SCAN, "carved"),
        ] {
            let n = count(f);
            if n == 0 && !matches!(f, StatusFilter::All) && self.status_filter != f {
                continue;
            }
            if widgets::list_item(ui, w, icon, label, &n.to_string(), self.status_filter == f)
                .clicked()
            {
                pick_status = Some(f);
            }
        }
        if let Some(t) = pick_type {
            self.type_filter = t;
            self.filter_dirty = true;
        }
        if let Some(f) = pick_status {
            self.status_filter = f;
            self.filter_dirty = true;
        }
        if let Some(f) = pick_folder {
            self.folder_filter = f;
            self.filter_dirty = true;
        }
    }

    /// RESULTS bar + table, as in the deep-scan and review screens.
    pub(super) fn results_view(&mut self, ui: &mut egui::Ui) {
        if self.filter_dirty {
            self.refilter();
        }
        let busy = self.job.is_some();
        let scanning = busy && self.job_kind != Some(JobKind::Recover);
        let (n_sel, sz_sel) = self
            .rows
            .iter()
            .filter(|r| r.selected)
            .fold((0usize, 0u64), |a, r| (a.0 + 1, a.1 + r.size));
        // ---- bar (40 px) ----
        let full = ui.available_rect_before_wrap();
        let bar = Rect::from_min_size(full.min, vec2(full.width(), 40.0));
        ui.painter().line_segment(
            [
                pos2(bar.left(), bar.bottom() - 0.5),
                pos2(bar.right(), bar.bottom() - 0.5),
            ],
            Stroke::new(1.0, LINE),
        );
        let mut hunt = false;
        let mut thumbs = false;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(bar.shrink2(vec2(16.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let g = spaced(ui, "RESULTS", mono(10.5), TEXT2, 1.68);
                let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(r.min, g, TEXT2);
                let sub = if scanning {
                    "streaming · newest first · you can select while it runs".to_string()
                } else if self.rows.is_empty() {
                    String::new()
                } else {
                    "click a row to preview · tick rows to recover".to_string()
                };
                let right_w = 520.0;
                if ui.available_width() > right_w + 200.0 {
                    ui.label(RichText::new(sub).font(mono(11.0)).color(DIM));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if scanning {
                        // Recovering waits for the scan; the bottom bar takes over after.
                        let label = if n_sel > 0 { format!("Recover {n_sel} · {}", human(sz_sel)) } else { "Recover 0".into() };
                        widgets::bar_button(ui, ic::DOWNLOAD_SIMPLE, &label, false)
                            .on_hover_text("Recover becomes available when the scan finishes. Tick rows now; they stay ticked.");
                    }
                    ui.label(
                        RichText::new(format!("{} shown · {n_sel} selected", self.filtered.len()))
                            .font(mono(11.0))
                            .color(DIM),
                    );
                    let lost = self.lost_count();
                    if lost > 0 && self.loaded.is_some() && !busy {
                        let r = widgets::bar_button(ui, ic::COPY, &format!("Find lost copies · {lost}"), true)
                            .on_hover_text(
                                "Overwritten or partial files: their old place on the disk is reused, so those bytes are gone. \
                                 The file may still exist elsewhere (fragmented, copied or moved before deletion). \
                                 This deep-scans for these types and attaches any file with the same type and exact size, \
                                 so it is recovered under its original name.",
                            );
                        if r.clicked() {
                            hunt = true;
                        }
                        let r = widgets::button_sized(ui, Kind::Secondary, ic::IMAGES, "Windows thumbnails", true, widgets::H_MD, None)
                            .on_hover_text(
                                "Explorer keeps a thumbnail of every picture and video it has shown, \
                                 even after the file is deleted and overwritten. This saves this PC's \
                                 cached thumbnails (largest size of each) into the save folder.",
                            );
                        if r.clicked() {
                            thumbs = true;
                        }
                    }
                    let r = widgets::text_field(ui, &mut self.search, 190.0, widgets::H_MD, &format!("{}  name contains", ic::MAGNIFYING_GLASS));
                    if r.changed() {
                        self.filter_dirty = true;
                    }
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if widgets::icon_button(ui, ic::SQUARES_FOUR, self.cfg.grid).on_hover_text("Grid: thumbnails").clicked() {
                        self.cfg.grid = true;
                    }
                    if widgets::icon_button(ui, ic::LIST_BULLETS, !self.cfg.grid).on_hover_text("List: details").clicked() {
                        self.cfg.grid = false;
                    }
                });
            },
        );
        ui.advance_cursor_after_rect(bar);
        ui.spacing_mut().item_spacing.y = 0.0;
        if hunt {
            self.start_copy_hunt();
        }
        if thumbs {
            self.start_thumbs();
        }

        if self.cfg.grid && !self.filtered.is_empty() {
            self.results_grid(ui, scanning);
            return;
        }
        // ---- table ----
        let has_when = self.rows.iter().any(|r| !r.when.is_empty());
        let w = ui.available_width();
        // column x positions (fractions of the width, as in the design's table)
        let fr: &[f32] = if has_when {
            &[0.04, 0.38, 0.07, 0.10, 0.16, 0.12]
        } else {
            &[0.04, 0.44, 0.07, 0.11, 0.16]
        };
        let mut xs = vec![0.0f32];
        for f in fr {
            xs.push(xs.last().unwrap() + f * w);
        }
        let cols = |i: usize| xs[i];
        let head = Rect::from_min_size(ui.cursor().min, vec2(w, 32.0));
        let shown = self.filtered.len();
        let all_on = shown > 0 && self.filtered.iter().all(|&i| self.rows[i].selected);
        {
            let p = ui.painter();
            p.rect_filled(head, 0.0, BG1);
            p.line_segment(
                [
                    pos2(head.left(), head.bottom() - 0.5),
                    pos2(head.right(), head.bottom() - 0.5),
                ],
                Stroke::new(1.0, LINE),
            );
            let mut labels = vec![
                ("", 0usize, false),
                ("NAME", 1, false),
                ("TYPE", 2, false),
                ("SIZE", 3, true),
                ("STATUS", 4, false),
            ];
            if has_when {
                labels.push(("MODIFIED", 5, false));
                labels.push(("LOCATION", 6, false));
            } else {
                labels.push(("LOCATION", 5, false));
            }
            for (t, c, right) in labels {
                if t.is_empty() {
                    continue;
                }
                let g = spaced(ui, t, mono_med(9.5), DIM, 1.52);
                let x = if right {
                    head.left() + cols(c + 1) - 10.0 - g.size().x
                } else {
                    head.left() + cols(c) + 10.0
                };
                p.galley(pos2(x, head.center().y - g.size().y / 2.0), g, DIM);
            }
        }
        let cb_head = Rect::from_center_size(
            pos2(head.left() + cols(1) / 2.0, head.center().y),
            vec2(14.0, 14.0),
        );
        let hr = ui.interact(
            cb_head.expand(6.0),
            ui.scope_id().with("cb_all"),
            Sense::click(),
        );
        widgets::paint_cb(ui.painter(), cb_head, all_on, hr.hovered());
        if hr.clicked() {
            let v = !all_on;
            for &i in &self.filtered {
                self.rows[i].selected = v;
            }
        }
        ui.advance_cursor_after_rect(head);
        ui.spacing_mut().item_spacing.y = 0.0;

        if shown == 0 {
            ui.add_space(40.0);
            if let (true, Some(Err(e))) = (self.rows.is_empty() && !busy, self.last_result.clone())
            {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("The scan stopped")
                            .font(semi(15.0))
                            .color(WHITE),
                    );
                    ui.add_space(S2);
                    ui.label(RichText::new(e).font(sans(13.0)).color(tint(ROSE)));
                    ui.add_space(S4);
                    if widgets::button(
                        ui,
                        Kind::Secondary,
                        ic::ARROW_LEFT,
                        "Back to scan options",
                        true,
                    )
                    .clicked()
                    {
                        self.view = View::Setup;
                    }
                });
                return;
            }
            ui.vertical_centered(|ui| {
                let t = if scanning {
                    "Searching. Files appear here as they are found."
                } else if self.rows.is_empty() {
                    "No files found."
                } else {
                    "No files match these filters."
                };
                ui.label(RichText::new(t).font(sans(13.0)).color(DIM));
            });
            return;
        }
        let row_h = 34.0;
        let mut clicked = None;
        let current = self.current;
        let now = Instant::now();
        let newest_first = scanning;
        egui::ScrollArea::vertical()
            .id_salt("results")
            .auto_shrink([false, false])
            .show_rows(ui, row_h, shown, |ui, range| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for k in range {
                    let i = if newest_first { self.filtered[shown - 1 - k] } else { self.filtered[k] };
                    let tex = self.thumb(i);
                    let (r, resp) = ui.allocate_exact_size(vec2(w, row_h), Sense::click());
                    let cb = Rect::from_center_size(pos2(r.left() + cols(1) / 2.0, r.center().y), vec2(14.0, 14.0));
                    let cr = ui.interact(cb.expand(8.0), ui.scope_id().with(("cb", i)), Sense::click());
                    if cr.clicked() {
                        self.rows[i].selected = !self.rows[i].selected;
                    }
                    let row = &self.rows[i];
                    let is_cur = current == Some(i);
                    let p = ui.painter();
                    if is_cur {
                        p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.05));
                        p.rect_filled(Rect::from_min_size(r.min, vec2(2.0, r.height())), 0.0, WHITE);
                    } else if resp.hovered() || cr.hovered() {
                        p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.025));
                    }
                    p.line_segment(
                        [pos2(r.left(), r.bottom() - 0.5), pos2(r.right(), r.bottom() - 0.5)],
                        Stroke::new(1.0, LINE),
                    );
                    widgets::paint_cb(p, cb, row.selected, cr.hovered());
                    let y = r.center().y;
                    let cell = |c: usize| (r.left() + cols(c) + 10.0, cols(c + 1) - cols(c) - 20.0);
                    let text = |x: f32, maxw: f32, s: &str, font: egui::FontId, c: Color32| -> f32 {
                        let mut job = egui::text::LayoutJob::simple_singleline(s.to_string(), font, c);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(maxw.max(10.0));
                        let g = ui.painter().layout_job(job);
                        let gw = g.size().x;
                        ui.painter().galley(pos2(x, y - g.size().y / 2.0), g, c);
                        gw
                    };
                    // name (+ NEW tag while streaming)
                    let (x, mw) = cell(1);
                    let fresh = scanning && self.row_t.get(i).is_some_and(|t| now.duration_since(*t).as_secs_f32() < 4.0);
                    let shown_name = match (&row.loc, self.folder_filter.is_empty()) {
                        (Loc::File { .. }, false) => row.name.get(self.folder_filter.len() + 1..).unwrap_or(&row.name),
                        _ => row.name.as_str(),
                    };
                    let (x, mw) = if self.cfg.thumbs && has_thumb(&row.ext) {
                        let tr = Rect::from_center_size(pos2(x + 13.0, y), vec2(26.0, 26.0));
                        ui.painter().rect_filled(tr, 0.0, BG1);
                        if let Some(t) = &tex {
                            let s = t.resolution_vec2();
                            let k = (26.0 / s.x.max(s.y)).min(1.0);
                            let ir = Rect::from_center_size(tr.center(), s * k);
                            ui.painter().image(t.id(), ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                        }
                        (x + 36.0, mw - 36.0)
                    } else {
                        (x, mw)
                    };
                    let nw = text(x, mw - if fresh { 44.0 } else { 0.0 }, shown_name, mono(12.0), TEXT);
                    if fresh {
                        let g = spaced(ui, "NEW", mono(9.0), WHITE, 1.26);
                        let tr = Rect::from_min_size(pos2(x + nw + 8.0, y - 8.0), vec2(g.size().x + 8.0, 16.0));
                        ui.painter().rect_stroke(tr, 0.0, Stroke::new(1.0, LINE_STRONG), egui::StrokeKind::Inside);
                        ui.painter().galley(pos2(tr.left() + 4.0, tr.center().y - g.size().y / 2.0), g, WHITE);
                    }
                    let (x, mw) = cell(2);
                    text(x, mw, type_key(&row.ext), mono(11.5), TEXT2);
                    // size, right-aligned
                    let g = ui.painter().layout_no_wrap(human(row.size), mono(11.5), TEXT);
                    let sx = r.left() + cols(4) - 10.0 - g.size().x;
                    ui.painter().galley(pos2(sx, y - g.size().y / 2.0), g, TEXT);
                    let (x, _) = cell(4);
                    let br = widgets::paint_badge(ui, pos2(x, y - 9.0), row.status.badge());
                    if has_when {
                        let (x, mw) = cell(5);
                        text(x, mw, &row.when, mono(11.0), DIM);
                    }
                    let lc = if has_when { 6 } else { 5 };
                    let x = r.left() + cols(lc) + 10.0;
                    let place = row.place.strip_prefix("offset ").unwrap_or(&row.place);
                    text(x, r.right() - x - 10.0, place, mono(11.0), DIM);
                    if let (Some(pct), Some(h)) = (row.intact, resp.hover_pos()) {
                        if br.expand(4.0).contains(h) {
                            resp.show_tooltip_ui(|ui| {
                                widgets::tip(ui, &format!("partial · {pct}% intact"), "Some clusters were reused by newer files. frecov fills them with zeros so the rest still opens.");
                            });
                        }
                    }
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                }
            });
        if let Some(i) = clicked {
            self.load_preview(i);
        }
    }

    /// Results as a grid of thumbnails: click a tile to preview, tick its box to recover.
    pub(super) fn results_grid(&mut self, ui: &mut egui::Ui, scanning: bool) {
        let w = ui.available_width();
        let shown = self.filtered.len();
        // header: select all shown
        let head = Rect::from_min_size(ui.cursor().min, vec2(w, 32.0));
        let all_on = self.filtered.iter().all(|&i| self.rows[i].selected);
        ui.painter().rect_filled(head, 0.0, BG1);
        ui.painter().line_segment(
            [
                pos2(head.left(), head.bottom() - 0.5),
                pos2(head.right(), head.bottom() - 0.5),
            ],
            Stroke::new(1.0, LINE),
        );
        let cb =
            Rect::from_center_size(pos2(head.left() + 26.0, head.center().y), vec2(14.0, 14.0));
        let hr = ui.interact(
            cb.expand(6.0),
            ui.scope_id().with("gcb_all"),
            Sense::click(),
        );
        widgets::paint_cb(ui.painter(), cb, all_on, hr.hovered());
        let g = spaced(ui, "SELECT ALL SHOWN", mono_med(9.5), DIM, 1.52);
        ui.painter().galley(
            pos2(cb.right() + 12.0, head.center().y - g.size().y / 2.0),
            g,
            DIM,
        );
        if hr.clicked() {
            let v = !all_on;
            for &i in &self.filtered {
                self.rows[i].selected = v;
            }
        }
        ui.advance_cursor_after_rect(head);

        let (pad, gap, cap_h) = (16.0, 12.0, 46.0);
        let ncol = (((w - 2.0 * pad + gap) / (176.0 + gap)).floor() as usize).max(1);
        let tw = ((w - 2.0 * pad + gap) / ncol as f32 - gap).floor();
        let img_h = (tw * 0.75).round();
        let th = img_h + cap_h;
        let nrows = shown.div_ceil(ncol);
        let current = self.current;
        let mut clicked = None;
        egui::ScrollArea::vertical()
            .id_salt("results_grid")
            .auto_shrink([false, false])
            .show_rows(ui, th + gap, nrows, |ui, range| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                for gr in range {
                    let (band, _) = ui.allocate_exact_size(vec2(w, th + gap), Sense::hover());
                    for c in 0..ncol {
                        let k = gr * ncol + c;
                        if k >= shown {
                            break;
                        }
                        let i = if scanning {
                            self.filtered[shown - 1 - k]
                        } else {
                            self.filtered[k]
                        };
                        let tex = self.thumb(i);
                        let tile = Rect::from_min_size(
                            pos2(band.left() + pad + c as f32 * (tw + gap), band.top() + gap),
                            vec2(tw, th),
                        );
                        let resp =
                            ui.interact(tile, ui.scope_id().with(("tile", i)), Sense::click());
                        let cbr = Rect::from_min_size(tile.min + vec2(8.0, 8.0), vec2(16.0, 16.0));
                        let cr = ui.interact(
                            cbr.expand(6.0),
                            ui.scope_id().with(("gcb", i)),
                            Sense::click(),
                        );
                        if cr.clicked() {
                            self.rows[i].selected = !self.rows[i].selected;
                        } else if resp.clicked() {
                            clicked = Some(i);
                        }
                        let pending = matches!(self.thumbs.get(&i), Some(ThumbState::Pending));
                        let row = &self.rows[i];
                        let p = ui.painter();
                        let img = Rect::from_min_size(tile.min, vec2(tw, img_h));
                        p.rect_filled(tile, 0.0, BG1);
                        match &tex {
                            Some(t) => {
                                let s = t.resolution_vec2();
                                let k = (tw / s.x).min(img_h / s.y);
                                let ir = Rect::from_center_size(img.center(), s * k);
                                p.image(
                                    t.id(),
                                    ir,
                                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            }
                            None => {
                                p.text(
                                    img.center(),
                                    egui::Align2::CENTER_CENTER,
                                    widgets::type_icon(&row.ext),
                                    egui::FontId::proportional(34.0),
                                    if pending { LINE_STRONG } else { DIM },
                                );
                            }
                        }
                        p.line_segment(
                            [
                                pos2(img.left(), img.bottom()),
                                pos2(img.right(), img.bottom()),
                            ],
                            Stroke::new(1.0, LINE),
                        );
                        // caption: name, then size and status
                        let name = row.name.rsplit('/').next().unwrap_or(&row.name);
                        let mut job = egui::text::LayoutJob::simple_singleline(
                            name.to_string(),
                            mono(11.5),
                            TEXT,
                        );
                        job.wrap = egui::text::TextWrapping::truncate_at_width(tw - 16.0);
                        let gname = p.layout_job(job);
                        p.galley(pos2(tile.left() + 8.0, img.bottom() + 7.0), gname, TEXT);
                        let gs = p.layout_no_wrap(human(row.size), mono(10.5), DIM);
                        let sy = img.bottom() + 25.0;
                        let gsw = gs.size().x;
                        p.galley(pos2(tile.left() + 8.0, sy + 2.0), gs, DIM);
                        let badge = row.status.badge();
                        let selected = row.selected;
                        widgets::paint_badge(ui, pos2(tile.left() + 16.0 + gsw, sy), badge);
                        let p = ui.painter();
                        if selected {
                            p.rect_filled(img, 0.0, WHITE.gamma_multiply(0.06));
                        }
                        p.rect_filled(cbr, 0.0, BG.gamma_multiply(0.85));
                        widgets::paint_cb(p, cbr, selected, cr.hovered());
                        let border = if current == Some(i) {
                            Stroke::new(1.5, WHITE)
                        } else if resp.hovered() || cr.hovered() {
                            Stroke::new(1.0, LINE_STRONG)
                        } else {
                            Stroke::new(1.0, LINE)
                        };
                        p.rect_stroke(tile, 0.0, border, egui::StrokeKind::Inside);
                    }
                }
            });
        if let Some(i) = clicked {
            self.load_preview(i);
        }
    }

    /// Bottom bar of the review step: selection, where it goes, Recover.
    pub(super) fn review_bar(&mut self, ui: &mut egui::Ui) {
        let (n_sel, sz_sel) = self
            .rows
            .iter()
            .filter(|r| r.selected)
            .fold((0usize, 0u64), |a, r| (a.0 + 1, a.1 + r.size));
        let full = ui.max_rect();
        ui.painter().line_segment(
            [
                pos2(full.left(), full.top() + 0.5),
                pos2(full.right(), full.top() + 0.5),
            ],
            Stroke::new(1.0, LINE),
        );
        let ok = self.output_ok();
        let mut recover = false;
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(full.shrink2(vec2(24.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.label(
                    RichText::new(format!("{n_sel} selected · {}", human(sz_sel)))
                        .font(mono_semi(15.0))
                        .color(if n_sel > 0 { TEXT } else { DIM }),
                );
                let (d, _) = ui.allocate_exact_size(vec2(1.0, 24.0), Sense::hover());
                ui.painter().rect_filled(d, 0.0, LINE);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    let can = n_sel > 0 && self.job.is_none() && ok.is_ok();
                    let label = if n_sel == 1 {
                        "Recover 1 file".to_string()
                    } else {
                        format!("Recover {n_sel} files")
                    };
                    let r = widgets::button_sized(
                        ui,
                        Kind::Primary,
                        ic::DOWNLOAD_SIMPLE,
                        &label,
                        can,
                        widgets::H_XL,
                        None,
                    );
                    let r = match (&ok, n_sel) {
                        (Err(e), _) => r.on_hover_text(e),
                        (_, 0) => r.on_hover_text("Tick the files you want back."),
                        _ => r,
                    };
                    if r.clicked() {
                        recover = true;
                    }
                    if widgets::button_sized(
                        ui,
                        Kind::Ghost,
                        "",
                        "Select all good",
                        true,
                        widgets::H_XL,
                        None,
                    )
                    .on_hover_text("Tick every good file in the current list")
                    .clicked()
                    {
                        for &i in &self.filtered {
                            let r = &mut self.rows[i];
                            if matches!(
                                r.status.badge(),
                                widgets::Badge::Good | widgets::Badge::CopyFound
                            ) {
                                r.selected = true;
                            }
                        }
                    }
                    // where the files go (fills the space left)
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        match &ok {
                            Ok(()) => {
                                ui.label(
                                    RichText::new(ic::CHECK).font(sans(14.0)).color(tint(MINT)),
                                );
                                ui.label(RichText::new("to").font(sans(13.0)).color(TEXT2));
                                let r = ui.add(
                                    egui::Label::new(
                                        RichText::new(self.cfg.out_dir.trim())
                                            .font(mono(13.0))
                                            .color(TEXT),
                                    )
                                    .truncate()
                                    .sense(Sense::click()),
                                );
                                if r.on_hover_text("Click to choose another folder")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .set_title("Folder for recovered files")
                                        .pick_folder()
                                    {
                                        self.cfg.out_dir = p.display().to_string();
                                        self.out_check = None;
                                    }
                                }
                                ui.label(
                                    RichText::new("· different drive")
                                        .font(sans(13.0))
                                        .color(DIM),
                                );
                            }
                            Err(e) => {
                                ui.label(RichText::new(ic::X).font(sans(14.0)).color(tint(ROSE)));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(e).font(sans(13.0)).color(tint(ROSE)),
                                    )
                                    .truncate(),
                                );
                                if widgets::button_sized(
                                    ui,
                                    Kind::Secondary,
                                    ic::FOLDER,
                                    "Choose…",
                                    true,
                                    widgets::H_MD,
                                    None,
                                )
                                .clicked()
                                {
                                    if let Some(p) = rfd::FileDialog::new()
                                        .set_title("Folder for recovered files")
                                        .pick_folder()
                                    {
                                        self.cfg.out_dir = p.display().to_string();
                                        self.out_check = None;
                                    }
                                }
                            }
                        }
                    });
                });
            },
        );
        if recover {
            self.start_recover();
        }
    }

    // ---- recover step: summary ----
}
