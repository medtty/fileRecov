//! Saved preferences and the settings page: a side list of sections, one page each.

use crate::theme::*;
use crate::widgets::{self, Kind, H_MD};
use eframe::egui::{self, pos2, vec2, Rect, Sense, Shape, Stroke, StrokeKind};
use egui_phosphor::regular as ic;
use std::path::PathBuf;

#[derive(Clone, PartialEq)]
pub struct Settings {
    // appearance
    pub ui_scale: f32,
    pub status_tints: bool,
    pub reduce_motion: bool,
    pub refresh_ms: u64,
    // quick scan
    pub include_live: bool,
    /// Give emptied-Recycle-Bin files (`$R…`) their original names.
    pub recycle_names: bool,
    /// List Windows shadow copies (snapshots) as sources when running as administrator.
    pub show_shadows: bool,
    // deep scan
    pub free_only: bool,
    pub skip_found: bool,
    pub stride: u64,
    /// Deep scan: files smaller than this are not listed (KiB; 0 = keep all).
    pub min_kib: u64,
    /// Deep scan: rebuild photos, camera videos and ZIP/Office files stored in pieces.
    pub rebuild_pieces: bool,
    /// Deep scan: decode every photo, not only those that look damaged.
    pub decode_all: bool,
    /// Deep scan: name files by the date, title or artist found in them.
    pub content_names: bool,
    // recovery
    pub out_dir: String,
    pub write_report: bool,
    pub repair: bool,
    pub open_after_recover: bool,
    /// Overwritten photos: save the camera preview that survived (`name.preview.jpg`).
    pub salvage: bool,
    /// Windows thumbnails smaller than this (long side, px) are skipped.
    pub thumbs_min_px: u32,
    // imaging
    pub image_retries: u32,
    pub image_block_kib: u64,
    /// When an image is done, open it as the source and go on to scanning.
    pub scan_image_after: bool,
    // preview and results
    pub preview_mib: u64,
    pub hex_bytes: usize,
    /// Results shown as a grid of thumbnails instead of a list.
    pub grid: bool,
    /// Small pictures in the results list and grid.
    pub thumbs: bool,
    // activity log
    pub log_verbose: bool,
    pub log_max: usize,
    pub auto_save_log: bool,
    // advanced
    /// Deep scan reads the next chunk while it searches the current one.
    pub read_ahead: bool,
    /// Stop a deep scan after this much unreadable data in a row (MiB; 0 = never).
    pub dead_mib: u64,
    /// Threads making thumbnails.
    pub thumb_workers: usize,
    /// Thumbnails kept in memory.
    pub thumb_cache: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            ui_scale: 1.0,
            status_tints: true,
            reduce_motion: false,
            refresh_ms: 100,
            include_live: false,
            recycle_names: true,
            show_shadows: true,
            free_only: true,
            skip_found: true,
            stride: 512,
            min_kib: 0,
            rebuild_pieces: true,
            decode_all: false,
            content_names: true,
            out_dir: std::env::current_dir()
                .unwrap_or_default()
                .join("recovered")
                .display()
                .to_string(),
            write_report: true,
            repair: true,
            open_after_recover: false,
            salvage: true,
            thumbs_min_px: 96,
            image_retries: 2,
            image_block_kib: 1024,
            scan_image_after: true,
            preview_mib: 64,
            hex_bytes: 512,
            grid: false,
            thumbs: true,
            log_verbose: true,
            log_max: 5000,
            auto_save_log: false,
            read_ahead: true,
            dead_mib: 256,
            thumb_workers: 3,
            thumb_cache: 600,
        }
    }
}

pub enum Action {
    None,
    Close,
}

/// Which page of the settings is shown.
#[derive(Default)]
pub struct Nav {
    pub current: usize,
}

/// The pages: side-list label, icon, and the line under the page title.
const PAGES: [(&str, &str, &str); 8] = [
    (
        "General",
        ic::SLIDERS_HORIZONTAL,
        "How frecov looks and how results are shown.",
    ),
    (
        "Scanning",
        ic::SCAN,
        "What quick and deep scans look for, and where.",
    ),
    (
        "Recovery",
        ic::DOWNLOAD_SIMPLE,
        "Where files go and what happens after they are copied.",
    ),
    (
        "Disk image",
        ic::STACK,
        "Copying a failing drive before scanning it.",
    ),
    (
        "Preview",
        ic::IMAGE,
        "What the side panel reads from the drive.",
    ),
    (
        "Activity log",
        ic::TERMINAL_WINDOW,
        "What the log at the bottom keeps.",
    ),
    (
        "Advanced",
        ic::WRENCH,
        "Speed and failing-drive limits. The defaults suit most drives.",
    ),
    (
        "About",
        ic::INFO,
        "Version, what is supported, and the licence.",
    ),
];

/// Facts the About page shows.
pub struct AboutInfo {
    pub admin: bool,
}

impl Nav {
    /// Show page `k` of the side list.
    pub fn go(&mut self, k: usize) {
        if k < PAGES.len() {
            self.current = k;
        }
    }
}

impl Settings {
    pub fn path() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_default()
            .join("frecov-settings.txt")
    }

    pub fn load() -> Self {
        let mut s = Settings::default();
        let Ok(text) = std::fs::read_to_string(Self::path()) else {
            return s;
        };
        let one_of = |v: &str, ok: &[u64], def: u64| -> u64 {
            v.parse().ok().filter(|n| ok.contains(n)).unwrap_or(def)
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            let b = v == "true";
            match k {
                "ui_scale" => s.ui_scale = v.parse().unwrap_or(s.ui_scale).clamp(0.7, 2.0),
                "status_tints" => s.status_tints = b,
                "reduce_motion" => s.reduce_motion = b,
                "refresh_ms" => s.refresh_ms = v.parse().unwrap_or(s.refresh_ms).clamp(16, 1000),
                "include_live" => s.include_live = b,
                "recycle_names" => s.recycle_names = b,
                "show_shadows" => s.show_shadows = b,
                "free_only" => s.free_only = b,
                "skip_found" => s.skip_found = b,
                "stride" => s.stride = one_of(v, &[1, 512, 4096], 512),
                "min_kib" => s.min_kib = one_of(v, &[0, 4, 16, 64, 256], 0),
                "rebuild_pieces" => s.rebuild_pieces = b,
                "decode_all" => s.decode_all = b,
                "content_names" => s.content_names = b,
                "out_dir" if !v.is_empty() => s.out_dir = v.to_string(),
                "write_report" => s.write_report = b,
                "repair" => s.repair = b,
                "open_after_recover" => s.open_after_recover = b,
                "salvage" => s.salvage = b,
                "thumbs_min_px" => s.thumbs_min_px = v.parse().unwrap_or(96).min(4096),
                "image_retries" => s.image_retries = v.parse().unwrap_or(2).min(10),
                "image_block_kib" => s.image_block_kib = one_of(v, &[64, 256, 1024, 4096], 1024),
                "scan_image_after" => s.scan_image_after = b,
                "preview_mib" => s.preview_mib = v.parse().unwrap_or(64).clamp(1, 1024),
                "hex_bytes" => s.hex_bytes = v.parse().unwrap_or(512).clamp(64, 4096),
                "results_grid" => s.grid = b,
                "thumbs" => s.thumbs = b,
                "log_verbose" => s.log_verbose = b,
                "log_max" => s.log_max = v.parse().unwrap_or(5000).clamp(500, 200_000),
                "auto_save_log" => s.auto_save_log = b,
                "read_ahead" => s.read_ahead = b,
                "dead_mib" => s.dead_mib = one_of(v, &[0, 64, 256, 1024], 256),
                "thumb_workers" => s.thumb_workers = v.parse().unwrap_or(3).clamp(1, 8),
                "thumb_cache" => s.thumb_cache = v.parse().unwrap_or(600).clamp(100, 5000),
                _ => {}
            }
        }
        s
    }

    pub fn save(&self) -> std::io::Result<()> {
        let lines = [
            ("ui_scale", self.ui_scale.to_string()),
            ("status_tints", self.status_tints.to_string()),
            ("reduce_motion", self.reduce_motion.to_string()),
            ("refresh_ms", self.refresh_ms.to_string()),
            ("include_live", self.include_live.to_string()),
            ("recycle_names", self.recycle_names.to_string()),
            ("show_shadows", self.show_shadows.to_string()),
            ("free_only", self.free_only.to_string()),
            ("skip_found", self.skip_found.to_string()),
            ("stride", self.stride.to_string()),
            ("min_kib", self.min_kib.to_string()),
            ("rebuild_pieces", self.rebuild_pieces.to_string()),
            ("decode_all", self.decode_all.to_string()),
            ("content_names", self.content_names.to_string()),
            ("out_dir", self.out_dir.clone()),
            ("write_report", self.write_report.to_string()),
            ("repair", self.repair.to_string()),
            ("open_after_recover", self.open_after_recover.to_string()),
            ("salvage", self.salvage.to_string()),
            ("thumbs_min_px", self.thumbs_min_px.to_string()),
            ("image_retries", self.image_retries.to_string()),
            ("image_block_kib", self.image_block_kib.to_string()),
            ("scan_image_after", self.scan_image_after.to_string()),
            ("preview_mib", self.preview_mib.to_string()),
            ("hex_bytes", self.hex_bytes.to_string()),
            ("results_grid", self.grid.to_string()),
            ("thumbs", self.thumbs.to_string()),
            ("log_verbose", self.log_verbose.to_string()),
            ("log_max", self.log_max.to_string()),
            ("auto_save_log", self.auto_save_log.to_string()),
            ("read_ahead", self.read_ahead.to_string()),
            ("dead_mib", self.dead_mib.to_string()),
            ("thumb_workers", self.thumb_workers.to_string()),
            ("thumb_cache", self.thumb_cache.to_string()),
        ];
        let mut text = String::from("# frecov settings\n");
        for (k, v) in lines {
            text.push_str(&format!("{k} = {v}\n"));
        }
        std::fs::write(Self::path(), text)
    }
}

// ---- page ---------------------------------------------------------------------------------

/// Left column of the settings page: the list of pages. A save error shows at the bottom.
pub fn nav(ui: &mut egui::Ui, nav: &mut Nav, status: &Result<PathBuf, String>) {
    let w = ui.available_width();
    ui.add_space(14.0);
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.vertical(|ui| {
            ui.set_width(w - 24.0);
            widgets::section(ui, "Settings");
        });
    });
    ui.add_space(8.0);
    for (k, (label, icon, _)) in PAGES.iter().enumerate() {
        if widgets::list_item(ui, w, icon, label, "", nav.current == k).clicked() {
            nav.current = k;
        }
    }
    let Err(e) = status else { return };
    let g = ui.painter().layout(
        format!("Settings could not be saved: {e}"),
        sans(11.5),
        TEXT2,
        w - 48.0,
    );
    let h = g.size().y + 24.0;
    let bottom = ui.max_rect().bottom() - 14.0;
    let r = Rect::from_min_max(
        pos2(ui.max_rect().left() + 12.0, bottom - h),
        pos2(ui.max_rect().right() - 12.0, bottom),
    );
    if r.top() > ui.cursor().top() + 12.0 {
        let p = ui.painter();
        p.rect_stroke(r, 0.0, Stroke::new(1.0, tint(ROSE)), StrokeKind::Inside);
        p.galley(r.min + vec2(12.0, 12.0), g, TEXT2);
    }
}

/// One card: a 36 px titled header, then rows divided by 1 px lines.
fn card(
    ui: &mut egui::Ui,
    icon: &str,
    color: egui::Color32,
    title: &str,
    body: impl FnOnce(&mut egui::Ui),
) -> Rect {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let w = ui.available_width();
        let bg = ui.painter().add(Shape::Noop);
        let top = ui.cursor().min;
        let (hr, _) = ui.allocate_exact_size(vec2(w, 36.0), Sense::hover());
        {
            let p = ui.painter();
            p.text(
                pos2(hr.left() + 16.0 + 7.0, hr.center().y),
                egui::Align2::CENTER_CENTER,
                icon,
                sans(14.0),
                tint(color),
            );
            let g = widgets::spaced(ui, &title.to_uppercase(), mono(10.5), TEXT, 1.68);
            let gh = g.size().y;
            ui.painter()
                .galley(pos2(hr.left() + 40.0, hr.center().y - gh / 2.0), g, TEXT);
            ui.painter().line_segment(
                [
                    pos2(hr.left(), hr.bottom() - 0.5),
                    pos2(hr.right(), hr.bottom() - 0.5),
                ],
                Stroke::new(1.0, LINE),
            );
        }
        body(ui);
        let r = Rect::from_min_max(top, pos2(top.x + w, ui.cursor().top()));
        ui.painter().set(bg, Shape::rect_filled(r, 0.0, BG1));
        ui.painter()
            .rect_stroke(r, 0.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
        r
    })
    .inner
}

/// A row: title and help on the left, a control `cw` px wide on the right.
fn row(ui: &mut egui::Ui, title: &str, help: &str, cw: f32, control: impl FnOnce(&mut egui::Ui)) {
    let w = ui.available_width();
    let tw = (w - 32.0 - cw - 20.0).max(120.0);
    let tg = ui.painter().layout(title.to_string(), sans(13.0), TEXT, tw);
    let hg = ui.painter().layout(help.to_string(), sans(11.5), DIM, tw);
    let h = (12.0 + tg.size().y + 3.0 + hg.size().y + 12.0).max(52.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let th = tg.size().y + 3.0 + hg.size().y;
    let y0 = r.center().y - th / 2.0;
    let tgh = tg.size().y;
    ui.painter().galley(pos2(r.left() + 16.0, y0), tg, TEXT);
    ui.painter()
        .galley(pos2(r.left() + 16.0, y0 + tgh + 3.0), hg, DIM);
    ui.painter().line_segment(
        [
            pos2(r.left(), r.bottom() - 0.5),
            pos2(r.right(), r.bottom() - 0.5),
        ],
        Stroke::new(1.0, LINE),
    );
    let cr = Rect::from_min_max(
        pos2(r.right() - 16.0 - cw, r.top()),
        pos2(r.right() - 16.0, r.bottom()),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(cr)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            control(ui);
        },
    );
}

/// Width of a segmented control with these labels.
fn seg_w(ui: &egui::Ui, labels: &[&str]) -> f32 {
    labels
        .iter()
        .map(|l| {
            let g = ui
                .painter()
                .layout_no_wrap(l.to_string(), mono(11.0), TEXT2);
            (g.size().x + 18.0).max(26.0)
        })
        .sum()
}

/// The interface-scale slider: 140 px track, 8 × 16 thumb, value in mono.
fn scale_slider(ui: &mut egui::Ui, v: &mut f32) {
    let (lo, hi) = (0.75f32, 1.75f32);
    let g = ui
        .painter()
        .layout_no_wrap(format!("{:.0}%", *v * 100.0), mono(12.0), TEXT);
    let (vr, _) = ui.allocate_exact_size(vec2(40.0, 20.0), Sense::hover());
    let gs = g.size();
    ui.painter()
        .galley(pos2(vr.right() - gs.x, vr.center().y - gs.y / 2.0), g, TEXT);
    let (r, resp) = ui.allocate_exact_size(vec2(140.0, 20.0), Sense::click_and_drag());
    if let Some(p) = resp.interact_pointer_pos() {
        let t = ((p.x - r.left()) / r.width()).clamp(0.0, 1.0);
        *v = ((lo + t * (hi - lo)) / 0.05).round() * 0.05;
    }
    let t = ((*v - lo) / (hi - lo)).clamp(0.0, 1.0);
    let y = r.center().y;
    let p = ui.painter();
    p.rect_filled(
        Rect::from_min_max(pos2(r.left(), y - 1.0), pos2(r.right(), y + 1.0)),
        0.0,
        LINE_STRONG,
    );
    let x = r.left() + t * r.width();
    p.rect_filled(
        Rect::from_min_max(pos2(r.left(), y - 1.0), pos2(x, y + 1.0)),
        0.0,
        tint(ICE),
    );
    let thumb = if resp.hovered() || resp.dragged() {
        egui::Color32::WHITE
    } else {
        WHITE
    };
    p.rect_filled(
        Rect::from_center_size(pos2(x, y), vec2(8.0, 16.0)),
        0.0,
        thumb,
    );
    resp.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
}

fn toggle_row(ui: &mut egui::Ui, title: &str, help: &str, v: &mut bool) {
    row(ui, title, help, 36.0, |ui| {
        widgets::toggle(ui, v);
    });
}

/// A segmented control in a row, sized to its labels.
fn seg_row<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    title: &str,
    help: &str,
    v: &mut T,
    opts: &[(T, &str)],
) {
    let labels: Vec<&str> = opts.iter().map(|o| o.1).collect();
    let w = seg_w(ui, &labels);
    row(ui, title, help, w, |ui| {
        widgets::segmented(ui, v, opts);
    });
}

fn general(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::EYE, ICE, "Appearance", |ui| {
        row(
            ui,
            "Interface scale",
            "75–175%. Applied when you release the slider.",
            192.0,
            |ui| scale_slider(ui, &mut s.ui_scale),
        );
        row(
            ui,
            "Status tints",
            "Faint color on statuses, map and log. Off = pure monochrome; icons and words stay.",
            114.0,
            |ui| {
                widgets::toggle(ui, &mut s.status_tints);
                ui.add_space(4.0);
                for c in [ICE, ROSE, SAND, MINT] {
                    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                    ui.painter()
                        .rect_filled(r, 0.0, if s.status_tints { c } else { TEXT2 });
                }
            },
        );
        toggle_row(
            ui,
            "Reduce motion",
            "No blinking scan cursor on the disk map.",
            &mut s.reduce_motion,
        );
        seg_row(
            ui,
            "Refresh while scanning",
            "Dashboard redraws per second. The scan is not affected.",
            &mut s.refresh_ms,
            &[(500, "2"), (250, "4"), (100, "10"), (66, "15"), (33, "30")],
        );
    });
    card(ui, ic::SQUARES_FOUR, ICE, "Results", |ui| {
        seg_row(
            ui,
            "Show results as",
            "A grid of big thumbnails to browse photos and videos, or a list with details.",
            &mut s.grid,
            &[(false, "list"), (true, "grid")],
        );
        toggle_row(
            ui,
            "Thumbnails",
            "Small pictures of photos, videos, PDFs and Office files, read from the drive.",
            &mut s.thumbs,
        );
    });
}

fn scanning(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::LIGHTNING, MINT, "Quick scan", |ui| {
        toggle_row(
            ui,
            "Also list files that were not deleted",
            "To copy files off a failing drive too.",
            &mut s.include_live,
        );
        toggle_row(
            ui,
            "Original names for Recycle Bin files",
            "An emptied bin leaves files named like $RAB12CD.jpg. Their small $I companions \
             usually survive and hold the original folder and name.",
            &mut s.recycle_names,
        );
        toggle_row(
            ui,
            "List shadow copies as sources",
            "Snapshots Windows keeps for System Restore and Previous versions. Scanning one \
             lists the files that are gone from the drive since. Needs administrator rights.",
            &mut s.show_shadows,
        );
    });
    card(ui, ic::SCAN, ICE, "Deep scan", |ui| {
        toggle_row(
            ui,
            "Only free space",
            "Skips clusters used by existing files (FAT, exFAT, ext). Faster, fewer duplicates.",
            &mut s.free_only,
        );
        toggle_row(
            ui,
            "Skip past found files",
            "Continue after a file’s end, not inside it, so pictures embedded in other files \
             are not listed twice.",
            &mut s.skip_found,
        );
        seg_row(
            ui,
            "Header check",
            "Files almost always start on a sector. Every byte also finds files inside \
             archives and disk images.",
            &mut s.stride,
            &[(512, "sector"), (4096, "4 KiB"), (1, "byte")],
        );
        seg_row(
            ui,
            "Smallest file listed",
            "Hides icons, web images and other tiny files.",
            &mut s.min_kib,
            &[
                (0, "all"),
                (4, "4K"),
                (16, "16K"),
                (64, "64K"),
                (256, "256K"),
            ],
        );
        toggle_row(
            ui,
            "Rebuild files stored in pieces",
            "Photos that look damaged are checked by decoding them; when one runs into other \
             data, the rest is looked for around it. Camera videos are joined with an index \
             found on its own, and their frames are followed across the disk. PNG and ZIP/Office files \
             are put together by their checksums.",
            &mut s.rebuild_pieces,
        );
        ui.add_enabled_ui(s.rebuild_pieces, |ui| {
            toggle_row(
                ui,
                "Decode every photo",
                "Slower. Also finds photos joined with the middle of another photo, which look \
                 whole without decoding.",
                &mut s.decode_all,
            );
        });
        toggle_row(
            ui,
            "Name files by their contents",
            "The old names are lost, but photos hold their date and camera, documents a title \
             and songs an artist. Off: names are only the place on the disk.",
            &mut s.content_names,
        );
    });
}

fn recovery(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::DOWNLOAD_SIMPLE, MINT, "Saving", |ui| {
        row(
            ui,
            "Save recovered files to",
            "Must be on another drive than the source.",
            220.0,
            |ui| {
                if widgets::icon_button(ui, ic::FOLDER, false)
                    .on_hover_text("Browse…")
                    .clicked()
                {
                    if let Some(p) = rfd::FileDialog::new()
                        .set_title("Folder for recovered files")
                        .pick_folder()
                    {
                        s.out_dir = p.display().to_string();
                    }
                }
                widgets::text_field(ui, &mut s.out_dir, 186.0, H_MD, "folder on another drive");
            },
        );
        toggle_row(
            ui,
            "Write recover_report.csv",
            "Name, status, size, saved path and integrity per file.",
            &mut s.write_report,
        );
        toggle_row(
            ui,
            "Open the folder when done",
            "Opens Explorer on the save folder after a recovery.",
            &mut s.open_after_recover,
        );
    });
    card(
        ui,
        ic::FIRST_AID,
        SAND,
        "Damaged and overwritten files",
        |ui| {
            toggle_row(
                ui,
                "Check and repair",
                "Writes name.repaired.ext next to damaged files. The recovered file itself is \
             never changed.",
                &mut s.repair,
            );
            toggle_row(
                ui,
                "Salvage overwritten photos",
                "Cameras keep a full-screen preview at the end of each photo. When the start is \
             overwritten, it is saved as name.preview.jpg.",
                &mut s.salvage,
            );
            seg_row(
                ui,
                "Windows thumbnails: smallest kept",
                "Thumbnails Explorer cached on this PC, saved with “Windows thumbnails”.",
                &mut s.thumbs_min_px,
                &[(48, "48"), (96, "96"), (256, "256"), (768, "768 px")],
            );
        },
    );
}

fn disk_image(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::STACK, SAND, "Disk image", |ui| {
        seg_row(
            ui,
            "Retry passes for bad sectors",
            "More passes, more data, more time.",
            &mut s.image_retries,
            &[(0, "0"), (1, "1"), (3, "3"), (5, "5")],
        );
        seg_row(
            ui,
            "Read size (first pass)",
            "Smaller reads skip less around a bad spot; bigger ones are faster on healthy \
             areas.",
            &mut s.image_block_kib,
            &[(64, "64K"), (256, "256K"), (1024, "1M"), (4096, "4M")],
        );
        toggle_row(
            ui,
            "Scan the image when done",
            "Opens the finished image as the source, so the scans read the copy instead of \
             the failing drive.",
            &mut s.scan_image_after,
        );
    });
}

fn preview(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::IMAGE, ICE, "Preview", |ui| {
        seg_row(
            ui,
            "Largest file to preview",
            "Bigger files show their first bytes only.",
            &mut s.preview_mib,
            &[(16, "16"), (64, "64"), (256, "256 MiB")],
        );
        seg_row(
            ui,
            "First bytes shown",
            "Size of the hex dump under the preview.",
            &mut s.hex_bytes,
            &[(256, "256"), (512, "512"), (1024, "1024 B")],
        );
    });
}

fn activity(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::TERMINAL_WINDOW, TEXT2, "Activity log", |ui| {
        toggle_row(
            ui,
            "Verbose log",
            "Show DBG lines: ranges, rejected headers.",
            &mut s.log_verbose,
        );
        seg_row(
            ui,
            "Log lines kept",
            "Older lines are dropped past this.",
            &mut s.log_max,
            &[
                (1000, "1k"),
                (5000, "5k"),
                (20_000, "20k"),
                (100_000, "100k"),
            ],
        );
        toggle_row(
            ui,
            "Save the log after each job",
            "Into a logs folder inside the save folder (only on another drive).",
            &mut s.auto_save_log,
        );
    });
}

fn advanced(ui: &mut egui::Ui, s: &mut Settings) {
    card(ui, ic::GAUGE, ICE, "Speed", |ui| {
        toggle_row(
            ui,
            "Read ahead during deep scans",
            "Reads the next 4 MiB while the current block is searched, so the drive never \
             waits. Turn off only to rule it out when a card reader misbehaves.",
            &mut s.read_ahead,
        );
        seg_row(
            ui,
            "Thumbnail threads",
            "More make thumbnails appear sooner on fast drives; on a slow card they compete \
             with the scan.",
            &mut s.thumb_workers,
            &[(1, "1"), (2, "2"), (3, "3"), (4, "4")],
        );
        seg_row(
            ui,
            "Thumbnails kept in memory",
            "Scrolling back to ones already made is instant up to this many.",
            &mut s.thumb_cache,
            &[(200, "200"), (600, "600"), (2000, "2000")],
        );
    });
    card(ui, ic::WARNING, ROSE, "Failing drives", |ui| {
        seg_row(
            ui,
            "Stop a deep scan after unreadable",
            "A long stretch that cannot be read usually means the drive dropped out. Never \
             keeps going through it, which can take hours on a dying drive.",
            &mut s.dead_mib,
            &[(64, "64M"), (256, "256M"), (1024, "1G"), (0, "never")],
        );
    });
}

/// The About card: version, promise, where things are, what is supported.
fn about_card(ui: &mut egui::Ui, info: &AboutInfo) -> Rect {
    card(ui, ic::INFO, TEXT2, "About", |ui| {
        let w = ui.available_width();
        // logo + version + promise + read-only badge
        let (hr, _) = ui.allocate_exact_size(vec2(w, 58.0), Sense::hover());
        widgets::logo(
            ui.painter(),
            Rect::from_center_size(pos2(hr.left() + 28.0, hr.center().y), vec2(22.0, 22.0)),
            true,
            WHITE,
        );
        let g = ui.painter().layout_no_wrap(
            format!("frecov {}", env!("CARGO_PKG_VERSION")),
            mono(13.0),
            WHITE,
        );
        let (gw, gh) = (g.size().x, g.size().y);
        ui.painter()
            .galley(pos2(hr.left() + 54.0, hr.center().y - gh / 2.0), g, WHITE);
        let mut job = egui::text::LayoutJob::simple_singleline(
            "Sources are always opened read-only. frecov never writes to the drive it recovers from."
                .into(),
            sans(12.0),
            TEXT2,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((w - gw - 230.0).max(60.0));
        let t = ui.painter().layout_job(job);
        let th = t.size().y;
        ui.painter().galley(
            pos2(hr.left() + 54.0 + gw + 16.0, hr.center().y - th / 2.0),
            t,
            TEXT2,
        );
        let br = Rect::from_min_max(hr.min, hr.max - vec2(16.0, 0.0));
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(br)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
            |ui| {
                widgets::state_badge(ui, ic::LOCK_SIMPLE, "Read-only", MINT);
            },
        );
        ui.painter().line_segment(
            [
                pos2(hr.left(), hr.bottom() - 0.5),
                pos2(hr.right(), hr.bottom() - 0.5),
            ],
            Stroke::new(1.0, LINE),
        );
        ui.add_space(8.0);
        let facts: [(&str, String); 5] = [
            (
                "running as",
                if info.admin {
                    "administrator: whole disks can be opened".into()
                } else {
                    "standard user: drives that need admin show a Restart button".into()
                },
            ),
            (
                "quick scan",
                "NTFS · FAT12/16/32 · exFAT · ext2/3/4 (names and folders kept)".into(),
            ),
            (
                "deep scan",
                format!(
                    "{} file types by content signature",
                    frecov::carve::SIGS.len()
                ),
            ),
            (
                "overwritten",
                "shadow copies · camera previews · Windows thumbnail cache · copies elsewhere"
                    .into(),
            ),
            ("licence", "open source · MIT OR Apache-2.0".into()),
        ];
        for (k, v) in facts {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(16.0);
                let (kr, _) = ui.allocate_exact_size(vec2(120.0, 26.0), Sense::hover());
                ui.painter().text(
                    kr.left_center(),
                    egui::Align2::LEFT_CENTER,
                    k,
                    mono(11.5),
                    DIM,
                );
                ui.add(
                    egui::Label::new(egui::RichText::new(v).font(mono(11.5)).color(TEXT))
                        .truncate(),
                );
            });
        }
        ui.add_space(14.0);
    })
}

pub fn page(ui: &mut egui::Ui, s: &mut Settings, nav: &mut Nav, info: &AboutInfo) -> Action {
    let mut action = Action::None;
    let k = nav.current.min(PAGES.len() - 1);
    let (title, _, sub) = PAGES[k];
    let full = ui.available_rect_before_wrap();
    // title row
    let head = Rect::from_min_size(full.min + vec2(24.0, 20.0), vec2(full.width() - 48.0, 48.0));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(head)
            .layout(egui::Layout::left_to_right(egui::Align::Max)),
        |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(egui::RichText::new(title).font(semi(24.0)).color(WHITE));
                ui.label(egui::RichText::new(sub).font(sans(12.5)).color(TEXT2));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Max), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if widgets::button(ui, Kind::Secondary, ic::ARROW_LEFT, "Back to scan", true)
                    .clicked()
                {
                    action = Action::Close;
                }
                if k != PAGES.len() - 1
                    && widgets::button(
                        ui,
                        Kind::Ghost,
                        ic::ARROW_COUNTER_CLOCKWISE,
                        "Reset this page",
                        true,
                    )
                    .clicked()
                {
                    reset_page(s, k);
                }
            });
        },
    );
    let body = Rect::from_min_max(pos2(full.left(), head.bottom() + 16.0), full.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
        egui::ScrollArea::vertical()
            .id_salt(("settings_page", k))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let w = (ui.available_width() - 48.0).min(860.0);
                let r = Rect::from_min_size(ui.cursor().min + vec2(24.0, 0.0), vec2(w, 100_000.0));
                let used = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
                        ui.spacing_mut().item_spacing.y = 16.0;
                        match k {
                            0 => general(ui, s),
                            1 => scanning(ui, s),
                            2 => recovery(ui, s),
                            3 => disk_image(ui, s),
                            4 => preview(ui, s),
                            5 => activity(ui, s),
                            6 => advanced(ui, s),
                            _ => {
                                about_card(ui, info);
                            }
                        }
                    })
                    .response
                    .rect;
                ui.advance_cursor_after_rect(used.expand2(vec2(0.0, 12.0)));
            });
    });
    action
}

/// Put the settings shown on page `k` back to their defaults.
fn reset_page(s: &mut Settings, k: usize) {
    let d = Settings::default();
    match k {
        0 => {
            s.ui_scale = d.ui_scale;
            s.status_tints = d.status_tints;
            s.reduce_motion = d.reduce_motion;
            s.refresh_ms = d.refresh_ms;
            s.grid = d.grid;
            s.thumbs = d.thumbs;
        }
        1 => {
            s.include_live = d.include_live;
            s.recycle_names = d.recycle_names;
            s.show_shadows = d.show_shadows;
            s.free_only = d.free_only;
            s.skip_found = d.skip_found;
            s.stride = d.stride;
            s.min_kib = d.min_kib;
            s.rebuild_pieces = d.rebuild_pieces;
            s.decode_all = d.decode_all;
            s.content_names = d.content_names;
        }
        2 => {
            // the save folder is the user's choice and stays
            s.write_report = d.write_report;
            s.open_after_recover = d.open_after_recover;
            s.repair = d.repair;
            s.salvage = d.salvage;
            s.thumbs_min_px = d.thumbs_min_px;
        }
        3 => {
            s.image_retries = d.image_retries;
            s.image_block_kib = d.image_block_kib;
            s.scan_image_after = d.scan_image_after;
        }
        4 => {
            s.preview_mib = d.preview_mib;
            s.hex_bytes = d.hex_bytes;
        }
        5 => {
            s.log_verbose = d.log_verbose;
            s.log_max = d.log_max;
            s.auto_save_log = d.auto_save_log;
        }
        6 => {
            s.read_ahead = d.read_ahead;
            s.dead_mib = d.dead_mib;
            s.thumb_workers = d.thumb_workers;
            s.thumb_cache = d.thumb_cache;
        }
        _ => {}
    }
}
