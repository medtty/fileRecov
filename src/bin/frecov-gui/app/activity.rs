//! The activity log dock at the bottom of the window.

use super::*;

impl App {
    /// Activity dock: 220 px control column, then the log in mono 11.5.
    pub(super) fn activity_dock(&mut self, ui: &mut egui::Ui) {
        let full = ui.max_rect();
        let col = Rect::from_min_size(full.min, vec2(220.0, full.height()));
        let p = ui.painter();
        p.line_segment(
            [
                pos2(full.left(), full.top() + 0.5),
                pos2(full.right(), full.top() + 0.5),
            ],
            Stroke::new(1.0, LINE),
        );
        p.line_segment(
            [
                pos2(col.right() - 0.5, col.top()),
                pos2(col.right() - 0.5, col.bottom()),
            ],
            Stroke::new(1.0, LINE),
        );
        let (warns, errs) = self.log.iter().fold((0, 0), |a, l| match l.level {
            Level::Warn => (a.0 + 1, a.1),
            Level::Error => (a.0, a.1 + 1),
            _ => a,
        });
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(col.shrink2(vec2(14.0, 10.0))),
            |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                // title row: ▪ ACTIVITY ───── ⌃
                let (tr, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(
                    Rect::from_center_size(pos2(tr.left() + 2.5, tr.center().y), vec2(5.0, 5.0)),
                    0.0,
                    WHITE,
                );
                let g = spaced(ui, "ACTIVITY", mono(10.5), DIM, 1.7);
                let gw = g.size().x;
                let gh = g.size().y;
                ui.painter()
                    .galley(pos2(tr.left() + 15.0, tr.center().y - gh / 2.0), g, DIM);
                let er =
                    Rect::from_center_size(pos2(tr.right() - 9.0, tr.center().y), vec2(18.0, 18.0));
                ui.painter().line_segment(
                    [
                        pos2(tr.left() + 15.0 + gw + 10.0, tr.center().y),
                        pos2(er.left() - 8.0, tr.center().y),
                    ],
                    Stroke::new(1.0, LINE),
                );
                let e = ui.interact(er, ui.scope_id().with("log_big"), Sense::click());
                ui.painter().text(
                    er.center(),
                    egui::Align2::CENTER_CENTER,
                    if self.log_big {
                        ic::CARET_DOWN
                    } else {
                        ic::CARET_UP
                    },
                    sans(13.0),
                    if e.hovered() { WHITE } else { DIM },
                );
                if e.on_hover_text(if self.log_big {
                    "Make the log smaller"
                } else {
                    "Make the log taller"
                })
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
                {
                    self.log_big = !self.log_big;
                }
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if widgets::small_button(ui, "Verbose", self.cfg.log_verbose)
                        .on_hover_text("Show DBG lines: ranges, rejected headers")
                        .clicked()
                    {
                        self.cfg.log_verbose = !self.cfg.log_verbose;
                    }
                    if widgets::small_button(ui, "Save…", false)
                        .on_hover_text("Save the whole log to a text file")
                        .clicked()
                    {
                        if let Some(p) = rfd::FileDialog::new()
                            .set_file_name("frecov-log.txt")
                            .save_file()
                        {
                            let text = self.log_text();
                            match std::fs::write(&p, text) {
                                Ok(()) => {
                                    self.log(Level::Ok, format!("Log saved to {}", p.display()))
                                }
                                Err(e) => self.log(Level::Error, format!("Saving log failed: {e}")),
                            }
                        }
                    }
                    if widgets::icon_button_sized(ui, ic::TRASH, false, widgets::H_SM)
                        .on_hover_text("Clear the log")
                        .clicked()
                    {
                        self.log.clear();
                        self.log_unseen = 0;
                    }
                });
                if self.log_big {
                    let mut t = vec![format!("{} lines", self.log.len())];
                    if warns > 0 {
                        t.push(format!("{warns} warnings"));
                    }
                    if errs > 0 {
                        t.push(format!("{errs} errors"));
                    }
                    ui.label(RichText::new(t.join(" · ")).font(mono(10.5)).color(DIM));
                }
            },
        );
        let row_h = 20.0;
        // whole lines only, bottom-aligned
        let fit = ((full.height() - 12.0) / row_h).floor().max(1.0) * row_h;
        let logr = Rect::from_min_max(
            pos2(col.right() + 16.0, full.bottom() - 6.0 - fit),
            pos2(full.right() - 8.0, full.bottom() - 6.0),
        );
        let verbose = self.cfg.log_verbose;
        let lines: Vec<usize> = (0..self.log.len())
            .filter(|&i| verbose || self.log[i].level != Level::Debug)
            .collect();
        let grew = lines.len().saturating_sub(self.log_seen);
        self.log_seen = lines.len();
        // Follow the newest line until the user scrolls up over the log; follow again
        // once they scroll back to the end (or click the "new" pill).
        let wheel_up =
            ui.rect_contains_pointer(logr) && ui.input(|i| i.smooth_scroll_delta.y > 0.0);
        if wheel_up {
            self.log_at_bottom = false;
        }
        if std::mem::take(&mut self.log_jump) {
            self.log_at_bottom = true;
        }
        let follow = self.log_at_bottom;
        if follow {
            self.log_unseen = 0;
        } else {
            self.log_unseen += grew;
        }
        let end = (lines.len() as f32 * row_h - logr.height()).max(0.0);
        let mut area = egui::ScrollArea::vertical()
            .id_salt("log")
            .auto_shrink([false, false]);
        if follow {
            area = area.vertical_scroll_offset(end);
        }
        let mut copy: Option<String> = None;
        let out = ui
            .scope_builder(egui::UiBuilder::new().max_rect(logr), |ui| {
                // show_rows adds the outer item spacing to each row's height
                ui.spacing_mut().item_spacing.y = 0.0;
                area.show_rows(ui, row_h, lines.len(), |ui, range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for &i in &lines[range] {
                        let l = &self.log[i];
                        let (r, resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let p = ui.painter();
                        if matches!(l.level, Level::Warn | Level::Error) {
                            p.rect_filled(r, 0.0, tint(l.level.color()).gamma_multiply(0.06));
                        } else if resp.hovered() {
                            p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.025));
                        }
                        let y = r.center().y;
                        let tg = p.layout_no_wrap(l.t.clone(), mono(11.5), DIM);
                        let tw = tg.size().x;
                        let tgh = tg.size().y;
                        p.galley(pos2(r.left(), y - tgh / 2.0), tg, DIM);
                        let lx = r.left() + tw + 12.0;
                        p.text(
                            pos2(lx, y),
                            egui::Align2::LEFT_CENTER,
                            l.level.tag().trim(),
                            mono_semi(11.5),
                            tint(l.level.color()),
                        );
                        let x = lx + 26.0 + 12.0;
                        let c = if l.level == Level::Debug { TEXT2 } else { TEXT };
                        let avail = (r.right() - x).max(50.0);
                        let mut job =
                            egui::text::LayoutJob::simple_singleline(l.text.clone(), mono(11.5), c);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(avail);
                        let g = ui.painter().layout_job(job);
                        let cut = g.size().x >= avail - 1.0;
                        let gh = g.size().y;
                        ui.painter().galley(pos2(x, y - gh / 2.0), g, c);
                        let resp = if cut {
                            resp.on_hover_text(&l.text)
                        } else {
                            resp
                        };
                        let line = format!("{} {} {}", l.t, l.level.tag().trim(), l.text);
                        resp.context_menu(|ui| {
                            if ui.button("Copy line").clicked() {
                                copy = Some(line.clone());
                                ui.close();
                            }
                            if ui.button("Copy whole log").clicked() {
                                copy = Some(String::new());
                                ui.close();
                            }
                        });
                    }
                })
            })
            .inner;
        let off = out.state.unclamped_offset().y;
        if follow {
            // dragging the scrollbar up stops following too
            if off < end - row_h && !wheel_up && ui.input(|i| i.pointer.any_down()) {
                self.log_at_bottom = false;
            }
        } else if off >= end - 1.0 && !wheel_up {
            self.log_at_bottom = true;
        }
        if let Some(t) = copy {
            let t = if t.is_empty() { self.log_text() } else { t };
            ui.ctx().copy_text(t);
        }
        // "N new" pill while reading back
        if !self.log_at_bottom && self.log_unseen > 0 {
            let g =
                ui.painter()
                    .layout_no_wrap(format!("{} new", self.log_unseen), mono(11.0), BG0);
            let pr = Rect::from_min_size(
                pos2(logr.right() - g.size().x - 50.0, logr.bottom() - 26.0),
                vec2(g.size().x + 36.0, 22.0),
            );
            let resp = ui.interact(pr, ui.scope_id().with("log_new"), Sense::click());
            ui.painter().rect_filled(
                pr,
                0.0,
                if resp.hovered() {
                    egui::Color32::WHITE
                } else {
                    WHITE
                },
            );
            ui.painter().text(
                pos2(pr.left() + 14.0, pr.center().y),
                egui::Align2::CENTER_CENTER,
                ic::ARROW_DOWN,
                sans(12.0),
                BG0,
            );
            let gh = g.size().y;
            ui.painter()
                .galley(pos2(pr.left() + 26.0, pr.center().y - gh / 2.0), g, BG0);
            if resp
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.log_jump = true;
            }
        }
    }

    pub(super) fn log_text(&self) -> String {
        self.log
            .iter()
            .map(|l| format!("{} {} {}\n", l.t, l.level.tag().trim(), l.text))
            .collect()
    }

    /// Write the log into `<save folder>/logs`, but only when that folder passes the
    /// same different-drive check as recovery.
    pub(super) fn auto_save_log(&mut self) {
        if self.output_ok().is_err() {
            self.log(
                Level::Warn,
                "Log not auto-saved: the save folder is not on a different drive",
            );
            return;
        }
        let dir = PathBuf::from(self.cfg.out_dir.trim()).join("logs");
        let name = format!("frecov-log-{}.txt", unix_now());
        let res = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(dir.join(&name), self.log_text()));
        match res {
            Ok(()) => self.log(
                Level::Debug,
                format!("Log saved to {}", dir.join(name).display()),
            ),
            Err(e) => self.log(Level::Warn, format!("Log auto-save failed: {e}")),
        }
    }
}
