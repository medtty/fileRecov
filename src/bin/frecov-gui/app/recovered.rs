//! Step 4: what was recovered, and where.

use super::*;

impl App {
    pub(super) fn recovered_view(&mut self, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        let aside_w = (full.width() * 0.26).clamp(280.0, 340.0);
        let gap = 40.0;
        let left = Rect::from_min_max(
            full.min + vec2(24.0, 22.0),
            pos2(full.right() - 24.0 - aside_w - gap, full.bottom() - 16.0),
        );
        let right = Rect::from_min_max(
            pos2(left.right() + gap, full.top() + 22.0),
            full.max - vec2(24.0, 16.0),
        );
        let running = self.job.is_some() && self.job_kind == Some(JobKind::Recover);
        let out = self.last_out.clone().unwrap_or_default();
        let (mut intact, mut unchecked, mut repaired, mut damaged, mut failed) = (0, 0, 0, 0, 0);
        for x in &self.saved {
            match x.outcome {
                Outcome::Intact => intact += 1,
                Outcome::NotChecked => unchecked += 1,
                Outcome::Repaired(_) => repaired += 1,
                Outcome::Damaged(_) => damaged += 1,
                Outcome::Failed(_) => failed += 1,
            }
        }
        let ok_n = self.saved.len() - failed;
        let bytes: u64 = self
            .saved
            .iter()
            .filter(|x| x.path.is_some())
            .map(|x| x.size)
            .sum();
        let mut show = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
            egui::ScrollArea::vertical()
                .id_salt("recovered")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    // heading
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
                        let (fill, icon) = match (running, &self.last_result) {
                            (true, _) => (BG3, ic::DOWNLOAD_SIMPLE),
                            (_, Some(Err(_))) => (tint(ROSE), ic::X),
                            _ if failed > 0 || damaged > 0 => (tint(SAND), ic::CHECK),
                            _ => (tint(MINT), ic::CHECK),
                        };
                        ui.painter().rect_filled(r, 0.0, fill);
                        ui.painter().text(
                            r.center(),
                            egui::Align2::CENTER_CENTER,
                            icon,
                            sans(26.0),
                            if running { TEXT } else { BG0 },
                        );
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let title = if self.thumbs_mode {
                                if running {
                                    format!("Saving thumbnails… {}", self.saved.len())
                                } else {
                                    format!("{ok_n} thumbnails saved")
                                }
                            } else if running {
                                format!(
                                    "Recovering {} of {} files…",
                                    (self.saved.len() + 1).min(self.rec_total),
                                    self.rec_total
                                )
                            } else if ok_n == 1 {
                                "1 file recovered".into()
                            } else {
                                format!("{ok_n} files recovered")
                            };
                            ui.label(RichText::new(title).font(semi(28.0)).color(WHITE));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(
                                    RichText::new(if running { "Copying to" } else { "Copied to" })
                                        .font(sans(13.5))
                                        .color(TEXT2),
                                );
                                ui.label(
                                    RichText::new(out.display().to_string())
                                        .font(mono(13.5))
                                        .color(TEXT),
                                );
                                let t = match (running, self.last_elapsed) {
                                    (false, Some(d)) => format!("in {} · {}", fmt_dur(d), human(bytes)),
                                    _ => format!("· {} so far", human(bytes)),
                                };
                                ui.label(RichText::new(t).font(sans(13.5)).color(TEXT2));
                            });
                        });
                    });
                    if running {
                        ui.add_space(14.0);
                        let frac = if self.total > 0 {
                            self.done as f32 / self.total as f32
                        } else {
                            0.0
                        };
                        let (r, _) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                        ui.painter().rect_filled(r, 0.0, BG2);
                        ui.painter().rect_filled(
                            Rect::from_min_size(r.min, vec2(r.width() * frac, 4.0)),
                            0.0,
                            WHITE,
                        );
                        ui.add_space(8.0);
                        ui.label(RichText::new(&self.phase).font(mono(11.5)).color(DIM));
                    }
                    ui.add_space(22.0);
                    // stat cards
                    let mut cards: Vec<(usize, &str, &str, Color32)> = if self.thumbs_mode {
                        vec![(
                            intact,
                            "thumbnails",
                            "largest size Windows kept of each",
                            MINT,
                        )]
                    } else {
                        vec![
                            (intact, "intact", "decoded and checked", MINT),
                            (repaired, "repaired", "copies written as *.repaired.*", ICE),
                            (damaged, "damaged", "saved as found, see below", ROSE),
                        ]
                    };
                    if unchecked > 0 {
                        cards.push((unchecked, "saved", "types frecov cannot check", TEXT2));
                    }
                    if failed > 0 {
                        cards.push((failed, "failed", "not written, see below", ROSE));
                    }
                    let n = cards.len() as f32;
                    let cw = (ui.available_width() - 16.0 * (n - 1.0)) / n;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        for (v, l, sub, c) in cards {
                            let (r, _) = ui.allocate_exact_size(vec2(cw, 104.0), Sense::hover());
                            let p = ui.painter();
                            p.rect_filled(r, 0.0, BG1);
                            p.rect_stroke(r, 0.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
                            let vc = if v > 0 && c != TEXT2 { tint(c) } else { TEXT };
                            p.text(
                                r.min + vec2(20.0, 16.0),
                                egui::Align2::LEFT_TOP,
                                v.to_string(),
                                mono_med(30.0),
                                vc,
                            );
                            p.text(r.min + vec2(20.0, 56.0), egui::Align2::LEFT_TOP, l, sans(14.0), TEXT);
                            let mut job =
                                egui::text::LayoutJob::simple_singleline(sub.into(), sans(12.0), DIM);
                            job.wrap = egui::text::TextWrapping::truncate_at_width(cw - 40.0);
                            let g = ui.painter().layout_job(job);
                            ui.painter().galley(r.min + vec2(20.0, 78.0), g, DIM);
                        }
                    });
                    ui.add_space(26.0);
                    widgets::section(ui, "Needs a look");
                    ui.add_space(10.0);
                    let look: Vec<&Saved> = self
                        .saved
                        .iter()
                        .filter(|x| {
                            !matches!(x.outcome, Outcome::Intact | Outcome::NotChecked) || x.bad > 0
                        })
                        .collect();
                    if look.is_empty() {
                        ui.label(
                            RichText::new(if running {
                                "Nothing so far."
                            } else {
                                "Nothing: every file was written, and every file frecov can check decoded cleanly."
                            })
                            .font(sans(13.0))
                            .color(DIM),
                        );
                        return;
                    }
                    let w = ui.available_width();
                    let top = ui.cursor().top();
                    let x0 = ui.cursor().left();
                    for x in look.iter().take(500) {
                        let (r, _) = ui.allocate_exact_size(vec2(w, 50.0), Sense::hover());
                        let y = r.center().y;
                        let name = x.name.rsplit('/').next().unwrap_or(&x.name);
                        let mut job =
                            egui::text::LayoutJob::simple_singleline(name.into(), mono(12.5), TEXT);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(w * 0.26);
                        let g = ui.painter().layout_job(job);
                        let gh = g.size().y;
                        ui.painter().galley(pos2(r.left() + 18.0, y - gh / 2.0), g, TEXT);
                        let (b, note) = match &x.outcome {
                            Outcome::Repaired(f) => {
                                (widgets::Badge::Repaired, format!("repaired copy written: {f}"))
                            }
                            Outcome::Damaged(why) => {
                                (widgets::Badge::Damaged, format!("{why}; saved as found"))
                            }
                            Outcome::Failed(e) => (widgets::Badge::Damaged, format!("not written: {e}")),
                            _ => (widgets::Badge::Partial, String::new()),
                        };
                        let note = if x.bad > 0 {
                            let z = format!("{} unreadable, zero-filled", human(x.bad));
                            if note.is_empty() {
                                z
                            } else {
                                format!("{note} · {z}")
                            }
                        } else {
                            note
                        };
                        let bx = r.left() + w * 0.26 + 40.0;
                        let br = widgets::paint_badge(ui, pos2(bx, y - 9.0), b);
                        let nx = br.left() + 130.0;
                        let mut job = egui::text::LayoutJob::simple_singleline(note, sans(12.5), TEXT2);
                        job.wrap =
                            egui::text::TextWrapping::truncate_at_width((r.right() - 100.0 - nx).max(40.0));
                        let g = ui.painter().layout_job(job);
                        let gh = g.size().y;
                        ui.painter().galley(pos2(nx, y - gh / 2.0), g, TEXT2);
                        if let Some(path) = &x.path {
                            let sr = Rect::from_min_size(
                                pos2(r.right() - 18.0 - 72.0, y - widgets::H_MD / 2.0),
                                vec2(72.0, widgets::H_MD),
                            );
                            let clicked = ui
                                .scope_builder(egui::UiBuilder::new().max_rect(sr), |ui| {
                                    widgets::button_sized(
                                        ui,
                                        Kind::Ghost,
                                        "",
                                        "Show",
                                        true,
                                        widgets::H_MD,
                                        Some(72.0),
                                    )
                                    .on_hover_text("Show in Explorer")
                                    .clicked()
                                })
                                .inner;
                            if clicked {
                                show = Some(path.clone());
                            }
                        }
                        ui.painter().line_segment(
                            [pos2(r.left(), r.bottom() - 0.5), pos2(r.right(), r.bottom() - 0.5)],
                            Stroke::new(1.0, LINE),
                        );
                    }
                    let tr = Rect::from_min_max(pos2(x0, top), pos2(x0 + w, ui.cursor().top()));
                    ui.painter()
                        .rect_stroke(tr, 0.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
                });
        });
        if let Some(p) = show {
            let _ = std::process::Command::new("explorer")
                .arg(format!("/select,{}", p.display()))
                .spawn();
        }
        // NEXT aside
        ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
            let w = ui.available_width();
            ui.spacing_mut().item_spacing.y = 14.0;
            ui.add_space(4.0);
            widgets::section(ui, "Next");
            let name = out
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| out.display().to_string());
            if widgets::button_sized(
                ui,
                Kind::Primary,
                ic::ARROW_SQUARE_OUT,
                &if name.chars().count() > 22 {
                    format!("Open {}…", name.chars().take(21).collect::<String>())
                } else {
                    format!("Open {name}")
                },
                !running && out.exists(),
                48.0,
                Some(w),
            )
            .clicked()
            {
                let _ = std::process::Command::new("explorer").arg(&out).spawn();
            }
            let report = out.join("recover_report.csv");
            if report.exists()
                && widgets::button_sized(
                    ui,
                    Kind::Secondary,
                    ic::FILE_CSV,
                    "recover_report.csv",
                    !running,
                    40.0,
                    Some(w),
                )
                .clicked()
            {
                let _ = std::process::Command::new("explorer").arg(&report).spawn();
            }
            if widgets::button_sized(
                ui,
                Kind::Ghost,
                ic::ARROW_LEFT,
                "Back to results",
                !running && !self.rows.is_empty(),
                40.0,
                Some(w),
            )
            .clicked()
            {
                self.view = View::Results;
            }
            ui.add(
                egui::Label::new(
                    RichText::new(if self.thumbs_mode {
                        "Windows does not store file names with its thumbnails. Look through them (large icons view) for the pictures and videos you lost; each is the largest size Windows kept."
                    } else {
                        "The report lists every file with its name, status, size, where it was saved and the integrity check. The drive you recovered from was only read."
                    })
                        .font(sans(12.5))
                        .color(DIM),
                )
                .wrap(),
            );
        });
    }
}
