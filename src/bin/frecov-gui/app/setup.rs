//! Step 1-2: choosing what happened and how to scan.

use super::*;

impl App {
    /// Can a quick scan read anything here (an NTFS/FAT/exFAT/ext partition in scope)?
    pub(super) fn quick_ok(&self) -> bool {
        self.parts
            .iter()
            .any(|p| p.fs.undelete_supported() && self.part_sel.is_none_or(|s| s == p.index))
    }

    pub(super) fn can_start(&mut self) -> bool {
        let ok = self.output_ok().is_ok();
        self.loaded.is_some()
            && self.job.is_none()
            && match self.mode {
                Mode::Quick => self.quick_ok(),
                Mode::Lost => true,
                Mode::Deep => self.types.iter().any(|t| t.2),
                Mode::Image => ok,
            }
    }

    pub(super) fn setup_view(&mut self, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        let aside_w = (full.width() * 0.3).clamp(300.0, 380.0);
        let gap = 48.0;
        let left = Rect::from_min_max(
            full.min + vec2(24.0, 22.0),
            pos2(full.right() - 24.0 - aside_w - gap, full.bottom()),
        );
        let right = Rect::from_min_max(
            pos2(left.right() + gap, full.top() + 22.0),
            full.max - vec2(24.0, 20.0),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("setup")
                .auto_shrink([false, false])
                .show(ui, |ui| self.situations(ui));
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
            self.setup_aside(ui)
        });
    }

    /// Heading, the situation table, and the chosen mode's options.
    pub(super) fn situations(&mut self, ui: &mut egui::Ui) {
        let busy = self.job.is_some();
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.label(
            RichText::new("What happened to your files?")
                .font(semi(28.0))
                .color(WHITE),
        );
        ui.add_space(8.0);
        ui.label(
            RichText::new("Pick the closest match. You can always run another scan on the same drive afterwards.")
                .font(sans(13.5))
                .color(TEXT2),
        );
        ui.add_space(22.0);
        let w = ui.available_width() - 2.0;
        let wide = w >= 720.0;
        let back_x = w - 185.0;
        let takes_x = w - 345.0;
        // header
        let (hr, _) = ui.allocate_exact_size(vec2(w, 38.0), Sense::hover());
        {
            let p = ui.painter();
            p.rect_filled(hr, 0.0, BG1);
            let mut cols = vec![("SITUATION", 114.0)];
            if wide {
                cols.push(("TAKES", takes_x));
                cols.push(("YOU GET BACK", back_x));
            }
            for (t, x) in cols {
                let g = spaced(ui, t, mono_med(9.5), DIM, 1.52);
                let gh = g.size().y;
                ui.painter()
                    .galley(pos2(hr.left() + x, hr.center().y - gh / 2.0), g, DIM);
            }
        }
        let quick_ok = self.quick_ok();
        let rows: [(Mode, &str, &str, &str, &str, &str); 4] = [
            (
                Mode::Quick,
                ic::LIGHTNING,
                "I deleted them, or emptied the Recycle Bin",
                "Quick scan",
                "seconds",
                "names + folders",
            ),
            (
                Mode::Lost,
                ic::HARD_DRIVE,
                "The drive was formatted, needs formatting, or a partition is gone",
                "Lost partition scan",
                "minutes – hours",
                "names + folders",
            ),
            (
                Mode::Deep,
                ic::SCAN,
                "The other scans did not find them",
                "Deep scan",
                "minutes – hours",
                "contents, new names",
            ),
            (
                Mode::Image,
                ic::STACK,
                "The drive is failing: clicking, very slow, read errors",
                "Image scan",
                "as long as the drive",
                "a safe copy first",
            ),
        ];
        let mut pick = None;
        for (m, icon, title, label, takes, back) in rows {
            let off = m == Mode::Quick && self.loaded.is_some() && !quick_ok;
            let (r, resp) = ui.allocate_exact_size(vec2(w, 66.0), Sense::click());
            let sel = self.mode == m;
            let hov = resp.hovered() && !busy;
            let p = ui.painter();
            if sel {
                p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.04));
            } else if hov {
                p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.02));
            }
            p.line_segment(
                [
                    pos2(r.left(), r.top() + 0.5),
                    pos2(r.right(), r.top() + 0.5),
                ],
                Stroke::new(1.0, LINE),
            );
            let y = r.center().y;
            widgets::paint_cb(
                p,
                Rect::from_center_size(pos2(r.left() + 32.0, y), vec2(18.0, 18.0)),
                sel,
                hov,
            );
            let fg = if off {
                DIM
            } else if sel {
                WHITE
            } else {
                TEXT
            };
            p.text(
                pos2(r.left() + 80.0, y),
                egui::Align2::CENTER_CENTER,
                icon,
                sans(18.0),
                if sel { WHITE } else { TEXT2 },
            );
            let tw = if wide {
                takes_x - 114.0 - 16.0
            } else {
                w - 114.0 - 16.0
            };
            let mut job = egui::text::LayoutJob::simple_singleline(title.into(), semi(14.5), fg);
            job.wrap = egui::text::TextWrapping::truncate_at_width(tw);
            let tg = ui.painter().layout_job(job);
            let sub = if off {
                format!("{label} · not for this filesystem")
            } else {
                label.to_string()
            };
            let lg = spaced(ui, &sub.to_uppercase(), mono(10.5), DIM, 1.7);
            let th = tg.size().y + 4.0 + lg.size().y;
            let ty = y - th / 2.0;
            let tgh = tg.size().y;
            ui.painter().galley(pos2(r.left() + 114.0, ty), tg, fg);
            ui.painter()
                .galley(pos2(r.left() + 114.0, ty + tgh + 4.0), lg, DIM);
            if wide {
                for (x, t, maxw) in [
                    (takes_x, takes, back_x - takes_x - 20.0),
                    (back_x, back, 200.0),
                ] {
                    let g = ui.painter().layout(t.to_string(), mono(12.0), TEXT2, maxw);
                    let gh = g.size().y;
                    ui.painter()
                        .galley(pos2(r.left() + x, y - gh / 2.0), g, TEXT2);
                }
            }
            if sel {
                widgets::brackets(ui.painter(), r.shrink(1.0), 10.0, 1.5, WHITE);
            }
            if resp.clicked() && !busy {
                pick = Some(m);
            }
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if off {
                resp.on_hover_text(
                    "Quick scan reads NTFS, FAT, exFAT and ext2/3/4. Use one of the scans below for this drive.",
                );
            }
        }
        // table border
        let tr = Rect::from_min_max(hr.min, pos2(hr.right(), ui.cursor().top()));
        ui.painter()
            .rect_stroke(tr, 0.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
        if let Some(m) = pick {
            self.mode = m;
            self.out_check = None;
        }
        ui.add_space(20.0);
        ui.spacing_mut().item_spacing.y = S2;
        ui.add_enabled_ui(!busy, |ui| match self.mode {
            Mode::Quick => {
                widgets::check(ui, &mut self.cfg.include_live, "Quick scan: also list files that were not deleted");
            }
            Mode::Lost => {
                ui.label(
                    RichText::new("Searches the whole drive for what earlier filesystems left behind: NTFS file records, FAT and exFAT folders, and the spare copies of boot sectors. Files saved after the drive was formatted may have replaced some of the old ones. To search one partition only, pick it at the top.")
                        .font(sans(13.0))
                        .color(TEXT2),
                );
            }
            Mode::Deep => {
                ui.horizontal(|ui| {
                    widgets::section(ui, "File types");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if widgets::small_button(ui, "none", false).clicked() {
                            self.types.iter_mut().for_each(|t| t.2 = false);
                        }
                        if widgets::small_button(ui, "all", false).clicked() {
                            self.types.iter_mut().for_each(|t| t.2 = true);
                        }
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 8.0);
                    for t in self.types.iter_mut() {
                        ui.allocate_ui(vec2(110.0, 20.0), |ui| {
                            ui.set_width(110.0);
                            widgets::check(ui, &mut t.2, t.0).on_hover_text(t.1);
                        });
                    }
                });
                ui.add_space(S2);
                widgets::section(ui, "Options");
                widgets::check(ui, &mut self.cfg.free_only, "Only free space (skip files that still exist)").on_hover_text(
                    "Reads the allocation map of FAT, exFAT and ext volumes to skip clusters used by existing files: faster, and only deleted data is found. Other filesystems are searched whole.",
                );
                widgets::check(ui, &mut self.cfg.skip_found, "Skip past found files");
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Header check").font(sans(13.0)).color(TEXT));
                    ui.add_space(S2);
                    widgets::segmented(ui, &mut self.cfg.stride, &[(512, "sector"), (4096, "4 KiB"), (1, "byte")])
                        .on_hover_text("Where file signatures are looked for. Files almost always start on a sector.");
                });
            }
            Mode::Image => {
                ui.label(
                    RichText::new("Copies every readable sector to an image file first, then retries the unreadable areas. Scan the image afterwards instead of the failing drive. Needs free space equal to the drive size; a .map file lists the areas that stayed unreadable.")
                        .font(sans(13.0))
                        .color(TEXT2),
                );
            }
        });
    }

    /// Right column of the setup step: where to save, the start button, safety notes.
    pub(super) fn setup_aside(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        let busy = self.job.is_some();
        let image = self.mode == Mode::Image;
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(6.0);
        widgets::section(
            ui,
            if image {
                "→ Save the image file to"
            } else {
                "→ Save recovered files to"
            },
        );
        ui.add_space(14.0);
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let bw = 108.0;
                let field = if image {
                    &mut self.image_path
                } else {
                    &mut self.cfg.out_dir
                };
                let hint = if image {
                    "F:\\drive.img"
                } else {
                    "folder on another drive"
                };
                if widgets::text_field(ui, field, w - bw - 8.0, widgets::H_LG, hint).changed() {
                    self.out_check = None;
                }
                if widgets::button_sized(
                    ui,
                    Kind::Secondary,
                    ic::FOLDER,
                    "Browse…",
                    true,
                    widgets::H_LG,
                    Some(bw),
                )
                .clicked()
                {
                    if image {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_file_name("drive.img")
                            .save_file()
                        {
                            self.image_path = p.display().to_string();
                        }
                    } else if let Some(p) = rfd::FileDialog::new()
                        .set_title("Folder for recovered files")
                        .pick_folder()
                    {
                        self.cfg.out_dir = p.display().to_string();
                    }
                    self.out_check = None;
                }
            });
        });
        ui.add_space(12.0);
        let ok = self.output_ok();
        let (icon, text, c) = match &ok {
            Ok(()) if self.loaded.is_some() => (
                ic::CHECK,
                "Different drive from the source".to_string(),
                MINT,
            ),
            Ok(()) => (
                ic::INFO,
                "Must be on another drive than the one you scan.".to_string(),
                DIM,
            ),
            Err(e) => (ic::X, e.clone(), ROSE),
        };
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(RichText::new(icon).font(sans(14.0)).color(tint(c)));
            ui.add(egui::Label::new(RichText::new(text).font(sans(12.5)).color(tint(c))).wrap());
        });
        ui.add_space(22.0);
        let can = self.can_start();
        let label = match self.mode {
            Mode::Quick => "Start quick scan",
            Mode::Lost => "Start lost partition scan",
            Mode::Deep => "Start deep scan",
            Mode::Image => "Start imaging",
        };
        let r = widgets::button_sized(ui, Kind::Primary, ic::PLAY, label, can, 52.0, Some(w));
        let r = if !can {
            r.on_hover_text(if self.loaded.is_none() {
                "Pick a drive at the top left first."
            } else if busy {
                "A job is running."
            } else if self.mode == Mode::Quick {
                "Quick scan reads NTFS, FAT, exFAT and ext2/3/4; use another scan here."
            } else if self.mode == Mode::Deep {
                "Pick at least one file type."
            } else {
                "Choose where to save the image (on another drive)."
            })
        } else {
            r
        };
        if r.clicked() {
            self.start_scan();
        }
        ui.add_space(14.0);
        let help = match self.mode {
            Mode::Quick => "Takes a few seconds. Nothing is copied until you pick the files you want back.",
            Mode::Lost => "Reads the drive once. The files are listed at the end; nothing is copied until you pick the ones you want back.",
            Mode::Deep => "Reads the drive looking for file signatures. Results stream in while it runs; you can stop at any time.",
            Mode::Image => "Reads every sector once, then goes back for the unreadable areas. You can stop and still keep what was read.",
        };
        ui.add(egui::Label::new(RichText::new(help).font(sans(12.5)).color(DIM)).wrap());
        if !self.rows.is_empty() && !busy {
            ui.add_space(18.0);
            let n = self.rows.len();
            if widgets::button_sized(
                ui,
                Kind::Ghost,
                ic::ARROW_RIGHT,
                &format!("Back to the {n} results"),
                true,
                40.0,
                Some(w),
            )
            .clicked()
            {
                self.view = View::Results;
            }
        }
        // safety notes, pinned to the bottom
        let src = self.source.trim().to_string();
        let notes = [
            (
                ic::LOCK_SIMPLE,
                if src.is_empty() {
                    "Drives are opened read-only. Nothing is written to them.".to_string()
                } else {
                    format!("{src} is opened read-only. Nothing is written to it.")
                },
            ),
            (
                ic::HARD_DRIVE,
                "Recovered files must go to another drive.".to_string(),
            ),
            (
                ic::TERMINAL_WINDOW,
                "Every step is written to the activity log.".to_string(),
            ),
        ];
        let h = 20.0 + notes.len() as f32 * 32.0;
        let max = ui.max_rect();
        let r = Rect::from_min_max(pos2(max.left(), max.bottom() - h), max.max);
        if r.top() > ui.cursor().top() + 24.0 {
            let p = ui.painter();
            p.rect_stroke(r, 0.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
            for (k, (icon, t)) in notes.iter().enumerate() {
                let y = r.top() + 10.0 + 16.0 + k as f32 * 32.0;
                p.text(
                    pos2(r.left() + 26.0, y),
                    egui::Align2::CENTER_CENTER,
                    icon,
                    sans(14.0),
                    TEXT2,
                );
                let mut job =
                    egui::text::LayoutJob::simple_singleline(t.clone(), sans(12.5), TEXT2);
                job.wrap = egui::text::TextWrapping::truncate_at_width(r.width() - 64.0);
                let g = ui.painter().layout_job(job);
                let gh = g.size().y;
                ui.painter()
                    .galley(pos2(r.left() + 48.0, y - gh / 2.0), g, TEXT2);
            }
        }
    }

    // ---- results view (scan running / review) ----
}
