//! The side panel that previews the selected file.

use super::*;

impl App {
    pub(super) fn preview_panel(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.current.filter(|&i| i < self.rows.len()) else {
            return;
        };
        let w = ui.available_width();
        let r = self.rows[i].clone();
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(14.0);
        // name, status, close
        let mut close = false;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::icon_button(ui, ic::X, false)
                    .on_hover_text("Close preview (Esc)")
                    .clicked()
                {
                    close = true;
                }
                widgets::badge(ui, r.status.badge());
                let name = r.name.rsplit('/').next().unwrap_or(&r.name);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(name).font(mono_semi(13.0)).color(WHITE))
                            .truncate(),
                    )
                    .on_hover_text(&r.name);
                });
            });
        });
        if close {
            self.current = None;
            self.preview = PreviewState::None;
            return;
        }
        ui.add_space(12.0);
        let mut kv: Vec<(String, String)> = Vec::new();
        match &r.loc {
            Loc::Carved(f) => {
                kv.push(("start".into(), format!("0x{:010X}", f.offset)));
                kv.push(("end".into(), format!("0x{:010X}", f.first_end())));
                for (k, &(at, n)) in f.more.iter().enumerate() {
                    let at_end = format!("0x{:010X} – 0x{:010X}", at, at + n);
                    kv.push((format!("piece {}", k + 2), at_end));
                }
                kv.push(("length from".into(), carve_method(f.ext).into()));
            }
            Loc::File { file, .. } => {
                if let Some(off) = r.first_offset() {
                    kv.push(("start".into(), format!("0x{off:010X}")));
                }
                kv.push(("record".into(), r.place.clone()));
                if !r.when.is_empty() {
                    kv.push(("modified".into(), format!("{} UTC", r.when)));
                }
                kv.push((
                    "deleted".into(),
                    if file.deleted { "yes" } else { "no" }.into(),
                ));
                kv.push(("status".into(), r.status_text()));
            }
        }
        kv.push((
            "size".into(),
            format!("{} ({} bytes)", human(r.size), r.size),
        ));
        match &self.preview {
            PreviewState::None => {}
            PreviewState::Loading => {
                let (b, _) = ui.allocate_exact_size(vec2(w, 160.0), Sense::hover());
                ui.painter().rect_filled(b, 0.0, BG1);
                widgets::brackets(ui.painter(), b, 10.0, 1.5, TEXT2);
                ui.put(
                    Rect::from_center_size(b.center(), vec2(20.0, 20.0)),
                    egui::Spinner::new(),
                );
                ui.add_space(14.0);
            }
            PreviewState::Error(e) => {
                ui.add(
                    egui::Label::new(RichText::new(e).font(sans(12.5)).color(tint(SAND))).wrap(),
                );
                ui.add_space(12.0);
            }
            PreviewState::Ready {
                tex,
                info,
                note,
                text,
                ..
            } => {
                if let Some((t, dims)) = tex {
                    let ar = dims[1] as f32 / dims[0].max(1) as f32;
                    let h = (w * ar).min(420.0);
                    let (b, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                    ui.painter().rect_filled(b, 0.0, BG1);
                    let iw = (h / ar).min(w);
                    let ir = Rect::from_center_size(b.center(), vec2(iw, iw * ar));
                    egui::Image::new(t).paint_at(ui, ir);
                    widgets::brackets(ui.painter(), b.expand(3.0), 10.0, 1.5, TEXT2);
                    ui.add_space(14.0);
                    if !info.iter().any(|(k, _)| k == "Integrity") {
                        kv.push((
                            "integrity".into(),
                            format!("decodes · {}×{}", dims[0], dims[1]),
                        ));
                    }
                }
                if let Some(t) = text {
                    let top = ui.cursor().min;
                    let r = egui::Frame::new()
                        .fill(BG1)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(w - 20.0);
                            egui::ScrollArea::vertical()
                                .id_salt("ptext")
                                .max_height(300.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(t.as_str()).font(mono(11.5)).color(TEXT),
                                        )
                                        .wrap()
                                        .selectable(true),
                                    );
                                });
                        });
                    let br = Rect::from_min_max(top, r.response.rect.max);
                    widgets::brackets(ui.painter(), br.expand(3.0), 10.0, 1.5, TEXT2);
                    ui.add_space(14.0);
                }
                if let Some((l, n)) = note {
                    ui.add(
                        egui::Label::new(RichText::new(n).font(sans(12.5)).color(l.color())).wrap(),
                    );
                    ui.add_space(10.0);
                }
                kv.extend(info.iter().cloned());
            }
        }
        if matches!(
            self.preview,
            PreviewState::Ready { .. } | PreviewState::Error(_)
        ) {
            let open = widgets::button_sized(
                ui,
                Kind::Secondary,
                ic::ARROW_SQUARE_OUT,
                "Open",
                true,
                widgets::H_MD,
                None,
            )
            .on_hover_text(
                "Copy this file to a temporary folder and open it in its own app, \
                 to watch, listen or read it before recovering",
            )
            .clicked();
            if open {
                self.open_external(i);
            }
            ui.add_space(14.0);
        }
        for (k, v) in &kv {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let (kr, _) = ui.allocate_exact_size(vec2(112.0, 22.0), Sense::hover());
                ui.painter().text(
                    kr.left_center(),
                    egui::Align2::LEFT_CENTER,
                    k,
                    mono(11.5),
                    DIM,
                );
                let c = if k == "integrity" { tint(MINT) } else { TEXT };
                ui.add(egui::Label::new(RichText::new(v).font(mono(11.5)).color(c)).wrap());
            });
        }
        if r.status.lost() && self.job.is_none() {
            ui.add_space(16.0);
            widgets::section(ui, "What can still help");
            ui.add_space(8.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "{} A copy may still exist: elsewhere on this drive, or as the thumbnail Windows kept when the file was shown in Explorer.",
                        if r.status == RowStatus::Fs(Status::Erased) {
                            "This file's old place on the disk holds nothing but zeros: the SSD erased it after it was deleted (TRIM)."
                        } else {
                            "Parts of this file's old place on the disk now hold other data, and those bytes cannot come back."
                        }
                    ))
                    .font(sans(12.0))
                    .color(TEXT2),
                )
                .wrap(),
            );
            ui.add_space(10.0);
            let (mut hunt, mut thumbs) = (false, false);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                hunt = widgets::button_sized(
                    ui,
                    Kind::Secondary,
                    ic::COPY,
                    "Find copies",
                    true,
                    widgets::H_MD,
                    None,
                )
                .on_hover_text("Deep-scan this drive for files of the same type and exact size")
                .clicked();
                thumbs = widgets::button_sized(
                    ui,
                    Kind::Secondary,
                    ic::IMAGES,
                    "Windows thumbnails",
                    true,
                    widgets::H_MD,
                    None,
                )
                .on_hover_text("Save the thumbnails Windows cached on this PC into the save folder")
                .clicked();
            });
            if hunt {
                self.start_copy_hunt();
            }
            if thumbs {
                self.start_thumbs();
            }
        }
        if let PreviewState::Ready { hex, .. } = &self.preview {
            ui.add_space(16.0);
            widgets::section(ui, "First bytes");
            ui.add_space(8.0);
            egui::ScrollArea::horizontal()
                .id_salt("hex")
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(hex).font(mono(10.5)).color(TEXT2)).extend(),
                    );
                });
        }
    }
}
