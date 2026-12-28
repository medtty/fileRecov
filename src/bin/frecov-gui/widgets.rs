//! Components of the "mono with faint tints" design (docs/design): sharp corners, 1 px
//! lines, white only for the next action and the selection. Everything is painted with a
//! few rectangles, lines and galleys, so it costs almost nothing per frame.

use crate::theme::*;
use eframe::egui::{
    self, pos2, text::LayoutJob, vec2, Color32, Galley, Margin, Pos2, Rect, Response, RichText,
    Sense, Shape, Stroke, StrokeKind, TextFormat, Ui,
};
use egui_phosphor::regular as ic;
use frecov::util::human;
use std::sync::Arc;

// ---- log --------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Debug,
    Info,
    Ok,
    Warn,
    Error,
}

impl Level {
    pub fn tag(self) -> &'static str {
        match self {
            Level::Debug => "DBG",
            Level::Info => "INF",
            Level::Ok => "OK ",
            Level::Warn => "WRN",
            Level::Error => "ERR",
        }
    }
    pub fn color(self) -> Color32 {
        match self {
            Level::Debug => DIM,
            Level::Info => tint(ICE),
            Level::Ok => tint(MINT),
            Level::Warn => tint(SAND),
            Level::Error => tint(ROSE),
        }
    }
}

pub struct LogLine {
    pub t: String,
    pub level: Level,
    pub text: String,
}

// ---- text helpers -----------------------------------------------------------------------

/// A one-line galley with letter spacing (labels and buttons are set in spaced caps).
pub fn spaced(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    spacing: f32,
) -> Arc<Galley> {
    let mut job = LayoutJob::default();
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: font,
            color,
            extra_letter_spacing: spacing,
            ..Default::default()
        },
    );
    ui.painter().layout_job(job)
}

// ---- shapes -----------------------------------------------------------------------------

/// Corner brackets: the selection and focus frame (8 px arms, 2 px thick).
pub fn brackets(p: &egui::Painter, r: Rect, arm: f32, width: f32, color: Color32) {
    let s = Stroke::new(width, color);
    let h = width / 2.0;
    let (l, t, rr, b) = (r.left() + h, r.top() + h, r.right() - h, r.bottom() - h);
    for (corner, dx, dy) in [
        (pos2(l, t), 1.0, 1.0),
        (pos2(rr, t), -1.0, 1.0),
        (pos2(l, b), 1.0, -1.0),
        (pos2(rr, b), -1.0, -1.0),
    ] {
        p.line_segment([corner, corner + vec2(arm * dx, 0.0)], s);
        p.line_segment([corner, corner + vec2(0.0, arm * dy)], s);
    }
}

/// Rectangle with the top-right and bottom-left corners cut (the one primary action).
fn chamfer(r: Rect, c: f32) -> Vec<Pos2> {
    vec![
        r.left_top(),
        pos2(r.right() - c, r.top()),
        pos2(r.right(), r.top() + c),
        r.right_bottom(),
        pos2(r.left() + c, r.bottom()),
        pos2(r.left(), r.bottom() - c),
    ]
}

#[derive(Clone, Copy, PartialEq)]
pub enum LineStyle {
    Solid,
    Dashed,
    Dotted,
}

fn outline(p: &egui::Painter, r: Rect, style: LineStyle, color: Color32) {
    let r = r.shrink(0.5);
    let pts = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    match style {
        LineStyle::Solid => {
            p.rect_stroke(r, 0.0, Stroke::new(1.0, color), StrokeKind::Middle);
        }
        LineStyle::Dashed => {
            p.extend(Shape::dashed_line(&pts, Stroke::new(1.0, color), 3.0, 2.0));
        }
        LineStyle::Dotted => {
            p.extend(Shape::dotted_line(&pts, color, 3.0, 0.6));
        }
    }
}

// ---- logo -------------------------------------------------------------------------------

/// The "returning corner" mark: a data block with its corner cut away and the missing
/// piece on its way back. `solid` drops the inner detail (use at 32 px and below), as the
/// app header does. Paints inside `r` (square), centred.
pub fn logo(p: &egui::Painter, r: Rect, solid: bool, piece: Color32) {
    // Geometry in units of a 272 x 270 box (body 246 square, corner piece 108).
    let k = r.width().min(r.height()) / 272.0;
    let o = r.center() - vec2(136.0, 135.0) * k + vec2(0.0, 24.0) * k;
    let q = |x: f32, y: f32| o + vec2(x, y) * k;
    let body = vec![
        q(0.0, 0.0),
        q(125.0, 0.0),
        q(246.0, 121.0),
        q(246.0, 246.0),
        q(0.0, 246.0),
    ];
    p.add(Shape::convex_polygon(body, WHITE, Stroke::NONE));
    if !solid {
        let t = 29.0;
        let inner = vec![
            q(t, t),
            q(125.0 - t * 0.41, t),
            q(246.0 - t, 121.0 + t * 0.41),
            q(246.0 - t, 246.0 - t),
            q(t, 246.0 - t),
        ];
        p.add(Shape::convex_polygon(inner, BG0, Stroke::NONE));
        p.rect_filled(
            Rect::from_min_size(q(59.0, 149.0), vec2(45.0, 45.0) * k),
            0.0,
            WHITE,
        );
    }
    p.add(Shape::convex_polygon(
        vec![q(164.0, -24.0), q(272.0, -24.0), q(272.0, 84.0)],
        piece,
        Stroke::NONE,
    ));
}

/// Header lockup: solid white mark (22 px) and `frecov_` in JetBrains Mono 600 17 px,
/// the underscore in the label grey.
pub fn wordmark(ui: &mut Ui, size: f32) -> Response {
    let mark = size;
    let fs = size * 17.0 / 22.0;
    let g1 = spaced(ui, "frecov", mono_semi(fs), WHITE, fs * 0.02);
    let g2 = ui.painter().layout_no_wrap("_".into(), mono_semi(fs), DIM);
    let gap = 12.0;
    let w = mark + gap + g1.size().x + g2.size().x;
    let h = mark.max(g1.size().y);
    let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let p = ui.painter();
    logo(
        p,
        Rect::from_center_size(pos2(r.left() + mark / 2.0, r.center().y), vec2(mark, mark)),
        true,
        WHITE,
    );
    let tx = r.left() + mark + gap;
    let ty = r.center().y - g1.size().y / 2.0;
    let w1 = g1.size().x;
    p.galley(pos2(tx, ty), g1, WHITE);
    p.galley(pos2(tx + w1, ty), g2, DIM);
    resp
}

// ---- section ----------------------------------------------------------------------------

/// "■ TITLE ———": small square, spaced mono caps, then a 1 px rule to the edge.
pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(S1);
    let g = spaced(ui, &title.to_uppercase(), mono(10.5), DIM, 1.7);
    let h = g.size().y.max(18.0);
    // In a row the rule stays short, so widgets after the title keep their place.
    let w = if ui.layout().is_horizontal() {
        14.0 + g.size().x + S3 + 32.0
    } else {
        ui.available_width()
    };
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let p = ui.painter();
    let sq = Rect::from_center_size(pos2(r.left() + 2.5, r.center().y), vec2(5.0, 5.0));
    p.rect_filled(sq, 0.0, WHITE);
    let tx = r.left() + 15.0;
    let tw = g.size().x;
    p.galley(pos2(tx, r.center().y - g.size().y / 2.0), g, DIM);
    let lx = tx + tw + 10.0;
    if lx < r.right() {
        p.line_segment(
            [pos2(lx, r.center().y), pos2(r.right(), r.center().y)],
            Stroke::new(1.0, LINE),
        );
    }
}

// ---- buttons ----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// White, chamfered, spaced mono caps. One per screen: the next thing to do.
    Primary,
    /// Raised fill, strong border.
    Secondary,
    /// No fill, faint border.
    Ghost,
    /// Rose tint, mono caps.
    Danger,
}

/// Control heights: every button, field and badge uses one of these.
pub const H_SM: f32 = 24.0;
pub const H_MD: f32 = 28.0;
pub const H_LG: f32 = 32.0;
/// The one primary action of a screen.
pub const H_XL: f32 = 44.0;

/// A button in one of the four kinds, at its standard height (primary 44, others 32).
/// Disabled buttons are dim and outlined only.
pub fn button(ui: &mut Ui, kind: Kind, icon: &str, text: &str, enabled: bool) -> Response {
    let h = if kind == Kind::Primary { H_XL } else { H_LG };
    button_sized(ui, kind, icon, text, enabled, h, None)
}

/// A button `h` px high; `width` fixes the width (full-width actions), else it fits.
pub fn button_sized(
    ui: &mut Ui,
    kind: Kind,
    icon: &str,
    text: &str,
    enabled: bool,
    h: f32,
    width: Option<f32>,
) -> Response {
    let caps = matches!(kind, Kind::Primary | Kind::Danger);
    let label = if caps {
        text.to_uppercase()
    } else {
        text.to_string()
    };
    let label = if icon.is_empty() {
        label
    } else {
        format!("{icon}  {label}")
    };
    let small = h <= H_MD;
    let (font, spacing) = match (caps, small) {
        (true, false) => (mono_semi(if h >= H_XL { 13.0 } else { 11.5 }), 2.0),
        (true, true) => (mono_semi(10.5), 1.3),
        (false, false) => (sans(12.5), 0.0),
        (false, true) => (sans(11.5), 0.0),
    };
    let fg = match (kind, enabled) {
        (_, false) => DIM,
        (Kind::Primary, _) => BG0,
        (Kind::Danger, _) => tint(ROSE),
        (Kind::Secondary, _) => TEXT,
        (Kind::Ghost, _) => TEXT2,
    };
    let g = spaced(ui, &label, font, fg, spacing);
    let pad = if kind == Kind::Primary && !small {
        22.0
    } else if small {
        10.0
    } else {
        14.0
    };
    let size = vec2(width.unwrap_or(g.size().x + pad * 2.0), h);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (r, resp) = ui.allocate_exact_size(size, sense);
    let hov = enabled && resp.hovered();
    let p = ui.painter();
    if !enabled {
        p.rect_filled(r, 0.0, BG1);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, LINE_STRONG), StrokeKind::Inside);
    } else {
        match kind {
            Kind::Primary => {
                let fill = if hov { Color32::WHITE } else { WHITE };
                let cut = if small { 6.0 } else { 10.0 };
                p.add(Shape::convex_polygon(chamfer(r, cut), fill, Stroke::NONE));
            }
            Kind::Secondary => {
                p.rect_filled(
                    r,
                    0.0,
                    if hov {
                        Color32::from_rgb(0x1A, 0x1F, 0x26)
                    } else {
                        BG3
                    },
                );
                p.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, if hov { DIM } else { LINE_STRONG }),
                    StrokeKind::Inside,
                );
            }
            Kind::Ghost => {
                if hov {
                    p.rect_filled(r, 0.0, BG2);
                }
                p.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, if hov { LINE_STRONG } else { LINE }),
                    StrokeKind::Inside,
                );
            }
            Kind::Danger => {
                p.rect_filled(
                    r,
                    0.0,
                    tint_fill(ROSE).gamma_multiply(if hov { 1.8 } else { 1.0 }),
                );
                p.rect_stroke(
                    r,
                    0.0,
                    Stroke::new(1.0, tint_line(ROSE)),
                    StrokeKind::Inside,
                );
            }
        }
    }
    let gp = r.center() - g.size() / 2.0;
    p.galley(gp, g, fg);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Single-line text field, `h` px high: dark fill, strong 1 px border, mono text.
pub fn text_field(ui: &mut Ui, text: &mut String, width: f32, h: f32, hint: &str) -> Response {
    let font = mono(if h > H_MD { 13.0 } else { 12.0 });
    let fh = ui.fonts_mut(|f| f.row_height(&font));
    let vpad = ((h - fh) / 2.0).max(0.0);
    ui.scope(|ui| {
        let v = &mut ui.visuals_mut().widgets;
        for w in [&mut v.inactive, &mut v.hovered] {
            w.bg_stroke = Stroke::new(1.0, LINE_STRONG);
            w.corner_radius = 0.into();
        }
        v.active.corner_radius = 0.into();
        ui.visuals_mut().selection.stroke = Stroke::new(1.0, TEXT2);
        ui.add(
            egui::TextEdit::singleline(text)
                .font(font)
                .text_color(TEXT)
                .background_color(BG0)
                .margin(Margin::symmetric(10, vpad as i8))
                .desired_width(width - 20.0)
                .min_size(vec2(width, h))
                .hint_text(RichText::new(hint).color(DIM)),
        )
    })
    .inner
}

/// Square icon-only button (refresh, settings, close).
pub fn icon_button(ui: &mut Ui, icon: &str, active: bool) -> Response {
    icon_button_sized(ui, icon, active, H_MD)
}

/// Square icon-only button `h` px wide and high.
pub fn icon_button_sized(ui: &mut Ui, icon: &str, active: bool, h: f32) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(h, h), Sense::click());
    let hov = resp.hovered();
    let p = ui.painter();
    p.rect_filled(
        r,
        0.0,
        if active {
            BG3
        } else if hov {
            BG2
        } else {
            BG1
        },
    );
    p.rect_stroke(
        r,
        0.0,
        Stroke::new(
            1.0,
            if active {
                WHITE
            } else if hov {
                DIM
            } else {
                LINE_STRONG
            },
        ),
        StrokeKind::Inside,
    );
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        icon,
        sans(if h <= H_SM { 13.0 } else { 15.0 }),
        if hov || active { WHITE } else { TEXT2 },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---- badges -----------------------------------------------------------------------------

/// Result status, drawn the same everywhere: own line style, icon and word, faint tint.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Badge {
    Good,
    Partial,
    Overwritten,
    /// Nothing but zeros left (an SSD with TRIM).
    Erased,
    Carved,
    CopyFound,
    Repaired,
    Damaged,
    /// Not deleted (listed with "also list existing files").
    Exists,
    /// Nothing to recover: empty file or no data pointer.
    Empty,
    /// Data layout this version cannot read.
    Unsupported,
}

impl Badge {
    pub fn parts(self) -> (&'static str, &'static str, Color32, LineStyle, f32) {
        // icon, word, tint, line style, fill strength
        match self {
            Badge::Good => (ic::CHECK, "GOOD", MINT, LineStyle::Solid, 1.0),
            Badge::Partial => (ic::SQUARE_HALF, "PARTIAL", SAND, LineStyle::Solid, 1.0),
            Badge::Overwritten => (ic::X, "OVERWRITTEN", ROSE, LineStyle::Dashed, 0.0),
            Badge::Erased => (ic::X, "ERASED", ROSE, LineStyle::Dashed, 0.0),
            Badge::Carved => (ic::SELECTION, "CARVED", ICE, LineStyle::Dotted, 0.0),
            Badge::CopyFound => (ic::COPY, "COPY FOUND", MINT, LineStyle::Solid, 0.4),
            Badge::Repaired => (ic::WRENCH, "REPAIRED", ICE, LineStyle::Solid, 1.0),
            Badge::Damaged => (ic::X, "DAMAGED", ROSE, LineStyle::Dashed, 0.0),
            Badge::Exists => (ic::FILE, "EXISTS", TEXT2, LineStyle::Solid, 0.0),
            Badge::Empty => (ic::MINUS, "EMPTY", DIM, LineStyle::Dotted, 0.0),
            Badge::Unsupported => (ic::QUESTION, "UNSUPPORTED", DIM, LineStyle::Dashed, 0.0),
        }
    }
}

pub fn badge(ui: &mut Ui, b: Badge) -> Response {
    let size = badge_size(ui, b);
    let (r, resp) = ui.allocate_exact_size(size, Sense::hover());
    paint_badge(ui, r.min, b);
    resp
}

/// Status badge per the design CSS: 18 px high, padding 0 7, mono 9.5 semibold, caps.
fn badge_galley(ui: &Ui, b: Badge) -> (Arc<Galley>, Color32) {
    let (icon, word, c, _, _) = b.parts();
    let c = tint(c);
    (
        spaced(
            ui,
            &format!("{icon} {}", word.to_uppercase()),
            mono_semi(9.5),
            c,
            0.76,
        ),
        c,
    )
}

pub fn badge_size(ui: &Ui, b: Badge) -> egui::Vec2 {
    vec2(badge_galley(ui, b).0.size().x + 14.0, 18.0)
}

/// Paints a status badge with its top-left at `at`; returns its rect.
pub fn paint_badge(ui: &Ui, at: Pos2, b: Badge) -> Rect {
    let (_, _, _, style, fill) = b.parts();
    let (g, c) = badge_galley(ui, b);
    let r = Rect::from_min_size(at, vec2(g.size().x + 14.0, 18.0));
    let p = ui.painter();
    if fill > 0.0 {
        p.rect_filled(r, 0.0, c.gamma_multiply(0.12 * fill));
    }
    let line = if b == Badge::CopyFound {
        c.gamma_multiply(0.35)
    } else {
        c.gamma_multiply(0.7)
    };
    outline(p, r, style, line);
    p.galley(pos2(r.left() + 7.0, r.center().y - g.size().y / 2.0), g, c);
    r
}

/// The 14 px checkbox of the design (`.cb`): dark box, white when checked with a dark inset.
pub fn paint_cb(p: &egui::Painter, r: Rect, on: bool, hov: bool) {
    if on {
        p.rect_filled(r, 0.0, WHITE);
        p.rect_filled(r.shrink(3.0), 0.0, BG0);
        p.rect_filled(r.shrink(4.5), 0.0, WHITE);
    } else {
        p.rect_filled(r, 0.0, BG0);
        p.rect_stroke(
            r,
            0.0,
            Stroke::new(1.0, if hov { DIM } else { LINE_STRONG }),
            StrokeKind::Inside,
        );
    }
}

/// Icon for a file type in lists.
pub fn type_icon(ext: &str) -> &'static str {
    match ext {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" | "cr2"
        | "nef" | "dng" | "arw" | "ico" | "psd" => ic::IMAGE,
        "mp4" | "mov" | "avi" | "mkv" | "m4v" | "3gp" | "wmv" | "mts" | "webm" => ic::FILM_STRIP,
        "mp3" | "wav" | "flac" | "m4a" | "ogg" | "aac" | "wma" | "riff" => ic::MUSIC_NOTE,
        "pdf" => ic::FILE_PDF,
        "doc" | "docx" | "odt" | "rtf" | "ole" => ic::FILE_DOC,
        "xls" | "xlsx" | "ods" | "csv" => ic::FILE_XLS,
        "ppt" | "pptx" | "odp" => ic::FILE_PPT,
        "zip" | "7z" | "rar" | "gz" | "tar" | "bz2" | "xz" => ic::ARCHIVE,
        "txt" | "md" | "log" | "ini" | "json" | "xml" | "html" | "htm" => ic::FILE_TEXT,
        "sqlite" | "db" => ic::DATABASE,
        "exe" | "dll" | "msi" => ic::APP_WINDOW,
        "" => ic::STACK,
        _ => ic::FILE,
    }
}

/// One 27 px row of a side list (by type, folders, settings sections): icon, mono label,
/// count on the right. Selected = faint white fill and a 2 px white bar on the left.
pub fn list_item(ui: &mut Ui, w: f32, icon: &str, label: &str, count: &str, sel: bool) -> Response {
    list_item_indent(ui, w, icon, label, count, sel, 0.0)
}

/// [`list_item`] indented by `indent` px (folder trees).
pub fn list_item_indent(
    ui: &mut Ui,
    w: f32,
    icon: &str,
    label: &str,
    count: &str,
    sel: bool,
    indent: f32,
) -> Response {
    let (r, resp) = ui.allocate_exact_size(vec2(w, 27.0), Sense::click());
    let p = ui.painter();
    if sel {
        p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.07));
        p.rect_filled(
            Rect::from_min_size(r.min, vec2(2.0, r.height())),
            0.0,
            WHITE,
        );
    } else if resp.hovered() {
        p.rect_filled(r, 0.0, WHITE.gamma_multiply(0.03));
    }
    let fg = if sel { WHITE } else { TEXT2 };
    let y = r.center().y;
    let x = r.left() + indent;
    p.text(
        pos2(x + 18.0, y),
        egui::Align2::CENTER_CENTER,
        icon,
        sans(13.0),
        fg,
    );
    let cg = p.layout_no_wrap(count.to_string(), mono(11.5), DIM);
    let cw = cg.size().x;
    p.galley(pos2(r.right() - 14.0 - cw, y - cg.size().y / 2.0), cg, DIM);
    let mut job = LayoutJob::simple_singleline(label.to_string(), mono(11.5), fg);
    job.wrap =
        egui::text::TextWrapping::truncate_at_width((r.right() - 24.0 - cw - x - 33.0).max(20.0));
    let g = ui.painter().layout_job(job);
    let gh = g.size().y;
    ui.painter().galley(pos2(x + 33.0, y - gh / 2.0), g, fg);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 28 px header button (RESULTS bar): white when `active`, quiet dark otherwise.
pub fn bar_button(ui: &mut Ui, icon: &str, text: &str, active: bool) -> Response {
    let fg = if active { BG0 } else { DIM };
    let g = spaced(ui, &text.to_uppercase(), mono_semi(11.0), fg, 1.32);
    let w = 14.0 + 15.0 + 8.0 + g.size().x + 14.0;
    let (r, resp) = ui.allocate_exact_size(
        vec2(w, 28.0),
        if active {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let p = ui.painter();
    if active {
        p.rect_filled(
            r,
            0.0,
            if resp.hovered() {
                Color32::WHITE
            } else {
                WHITE
            },
        );
    } else {
        p.rect_filled(r, 0.0, BG2);
        p.rect_stroke(r, 0.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
    }
    p.text(
        pos2(r.left() + 14.0 + 7.5, r.center().y),
        egui::Align2::CENTER_CENTER,
        icon,
        sans(15.0),
        fg,
    );
    p.galley(
        pos2(r.left() + 37.0, r.center().y - g.size().y / 2.0),
        g,
        fg,
    );
    if active {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Header badges and job state: READ-ONLY, NOT ADMIN, IDLE, RUNNING, FAILED.
/// 26 px high, spaced mono caps, tinted line and fill. Clickable (NOT ADMIN restarts).
pub fn state_badge(ui: &mut Ui, icon: &str, text: &str, color: Color32) -> Response {
    let c = tint(color);
    let g = spaced(
        ui,
        &format!("{icon}  {}", text.to_uppercase()),
        mono_semi(10.5),
        c,
        1.26,
    );
    let size = vec2(g.size().x + 18.0, 26.0);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    if color != DIM {
        p.rect_filled(
            r,
            0.0,
            c.gamma_multiply(if resp.hovered() { 0.16 } else { 0.08 }),
        );
    }
    p.rect_stroke(
        r,
        0.0,
        Stroke::new(1.0, c.gamma_multiply(0.5)),
        StrokeKind::Inside,
    );
    p.galley(r.center() - g.size() / 2.0, g, c);
    resp
}

/// Small button of the activity dock and filters: 24 px, Inter 11. `on` = raised.
pub fn small_button(ui: &mut Ui, text: &str, on: bool) -> Response {
    let g =
        ui.painter()
            .layout_no_wrap(text.to_string(), sans(11.5), if on { TEXT } else { TEXT2 });
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 28.0, 24.0), Sense::click());
    let hov = resp.hovered();
    let p = ui.painter();
    if on {
        p.rect_filled(r, 0.0, BG3);
    } else if hov {
        p.rect_filled(r, 0.0, BG2);
    }
    let line = if on || hov { LINE_STRONG } else { LINE };
    p.rect_stroke(r, 0.0, Stroke::new(1.0, line), StrokeKind::Inside);
    p.galley(r.center() - g.size() / 2.0, g, TEXT);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The drive picker in the header: 28 px box, drive icon, mono label, caret.
pub fn drive_button(ui: &mut Ui, label: &str, max_w: f32) -> Response {
    let font = mono(11.0);
    let mut job = LayoutJob::simple_singleline(label.to_string(), font, TEXT2);
    job.wrap = egui::text::TextWrapping::truncate_at_width((max_w - 64.0).max(40.0));
    let g = ui.painter().layout_job(job);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 64.0, 28.0), Sense::click());
    let hov = resp.hovered();
    let p = ui.painter();
    p.rect_filled(r, 0.0, if hov { BG2 } else { BG1 });
    p.rect_stroke(
        r,
        0.0,
        Stroke::new(1.0, if hov { DIM } else { LINE_STRONG }),
        StrokeKind::Inside,
    );
    p.text(
        pos2(r.left() + 17.0, r.center().y),
        egui::Align2::CENTER_CENTER,
        ic::HARD_DRIVE,
        sans(14.0),
        TEXT2,
    );
    p.galley(
        pos2(r.left() + 31.0, r.center().y - g.size().y / 2.0),
        g,
        TEXT2,
    );
    p.text(
        pos2(r.right() - 15.0, r.center().y),
        egui::Align2::CENTER_CENTER,
        ic::CARET_DOWN,
        sans(12.0),
        DIM,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---- stepper ----------------------------------------------------------------------------

pub const STEPS: [&str; 4] = ["SOURCE", "SCAN", "REVIEW", "RECOVER"];

const STEP_BOX: f32 = 22.0;
const STEP_GAP: f32 = 14.0;

fn step_label(ui: &Ui, i: usize, color: Color32) -> Arc<Galley> {
    spaced(ui, STEPS[i], mono(11.0), color, 1.76)
}

/// Width the stepper needs. `compact` keeps only the current step's label.
pub fn stepper_width(ui: &Ui, current: usize, compact: bool) -> f32 {
    let link = if compact { 20.0 } else { 44.0 };
    let mut w = 3.0 * (link + 2.0 * STEP_GAP);
    for i in 0..4 {
        w += STEP_BOX;
        if !compact || i == current {
            w += 10.0 + step_label(ui, i, TEXT).size().x;
        }
    }
    w
}

/// SOURCE ——— SCAN ——— REVIEW ——— RECOVER. Done steps: white outline and a check;
/// current: white box with its number; later steps: dim outline. Returns the clicked
/// step (only done steps are clickable).
pub fn stepper(ui: &mut Ui, current: usize, done: [bool; 4], compact: bool) -> Option<usize> {
    let mut clicked = None;
    let link = if compact { 20.0 } else { 44.0 };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = STEP_GAP;
        for (i, &was_done) in done.iter().enumerate() {
            let is_cur = i == current;
            let is_done = was_done && !is_cur;
            let fg = if is_cur {
                TEXT
            } else if is_done {
                TEXT2
            } else {
                DIM
            };
            let g = (!compact || is_cur).then(|| step_label(ui, i, fg));
            let w = STEP_BOX + g.as_ref().map_or(0.0, |g| 10.0 + g.size().x);
            let (r, resp) = ui.allocate_exact_size(
                vec2(w, STEP_BOX),
                if is_done {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            let p = ui.painter();
            let b = Rect::from_min_size(r.min, vec2(STEP_BOX, STEP_BOX));
            let num = format!("{:02}", i + 1);
            if is_cur {
                p.rect_filled(b, 0.0, WHITE);
                p.text(
                    b.center(),
                    egui::Align2::CENTER_CENTER,
                    num,
                    mono_semi(11.0),
                    BG0,
                );
            } else if is_done {
                let c = if resp.hovered() {
                    Color32::WHITE
                } else {
                    WHITE
                };
                p.rect_stroke(b, 0.0, Stroke::new(1.0, c), StrokeKind::Inside);
                p.text(
                    b.center(),
                    egui::Align2::CENTER_CENTER,
                    ic::CHECK,
                    sans(13.0),
                    c,
                );
            } else {
                p.rect_stroke(b, 0.0, Stroke::new(1.0, LINE_STRONG), StrokeKind::Inside);
                p.text(
                    b.center(),
                    egui::Align2::CENTER_CENTER,
                    num,
                    mono(11.0),
                    DIM,
                );
            }
            if let Some(g) = g {
                p.galley(
                    pos2(b.right() + 10.0, r.center().y - g.size().y / 2.0),
                    g,
                    fg,
                );
            }
            if resp.clicked() {
                clicked = Some(i);
            }
            if is_done {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
            if i < 3 {
                let (l, _) = ui.allocate_exact_size(vec2(link, STEP_BOX), Sense::hover());
                let c = if was_done && i < current {
                    WHITE
                } else {
                    LINE_STRONG
                };
                ui.painter().line_segment(
                    [pos2(l.left(), l.center().y), pos2(l.right(), l.center().y)],
                    Stroke::new(1.0, c),
                );
            }
        }
    });
    clicked
}

// ---- HUD --------------------------------------------------------------------------------

/// The telemetry strip: `SPEED 15.7 MiB/s │ PEAK 16.1 │ ETA 40m 12s │ …`. Strong values
/// are white semibold; the others secondary grey.
pub fn hud(ui: &mut Ui, items: &[(&str, String, bool)]) {
    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(6.0);
        for (label, value, strong) in items {
            let lg = spaced(ui, label, mono(9.5), DIM, 1.52);
            let (font, col) = if *strong {
                (mono_semi(13.0), WHITE)
            } else {
                (mono(13.0), TEXT2)
            };
            let vg = ui.painter().layout_no_wrap(value.clone(), font, col);
            let w = 18.0 + lg.size().x + 8.0 + vg.size().x + 18.0;
            let (r, _) = ui.allocate_exact_size(vec2(w, 34.0), Sense::hover());
            let p = ui.painter();
            let base = r.center().y + vg.size().y * 0.25;
            p.galley(
                pos2(r.left() + 18.0, base - lg.size().y * 0.78),
                lg.clone(),
                DIM,
            );
            p.galley(
                pos2(
                    r.left() + 18.0 + lg.size().x + 8.0,
                    base - vg.size().y * 0.78,
                ),
                vg,
                col,
            );
            p.line_segment(
                [
                    pos2(r.right() - 0.5, r.top() + 8.0),
                    pos2(r.right() - 0.5, r.bottom() - 8.0),
                ],
                Stroke::new(1.0, LINE),
            );
        }
    });
}

// ---- inputs -----------------------------------------------------------------------------

/// Square checkbox: a white inner square when checked (no tick mark).
pub fn check(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_string(), sans(13.0), TEXT);
    let bw = 16.0;
    let w = bw
        + if label.is_empty() {
            0.0
        } else {
            10.0 + g.size().x
        };
    let (r, mut resp) = ui.allocate_exact_size(vec2(w, bw.max(g.size().y)), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let hov = resp.hovered();
    let p = ui.painter();
    let b = Rect::from_min_size(pos2(r.left(), r.center().y - bw / 2.0), vec2(bw, bw));
    p.rect_filled(b, 0.0, BG0);
    p.rect_stroke(
        b,
        0.0,
        Stroke::new(1.0, if *on || hov { TEXT2 } else { LINE_STRONG }),
        StrokeKind::Inside,
    );
    if *on {
        p.rect_filled(b.shrink(4.0), 0.0, WHITE);
    }
    if !label.is_empty() {
        p.galley(
            pos2(b.right() + 10.0, r.center().y - g.size().y / 2.0),
            g,
            TEXT,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Square toggle, 36 × 20: on = white with a dark knob on the right; off = dark with a
/// grey knob.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let (r, mut resp) = ui.allocate_exact_size(vec2(36.0, 20.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let hov = resp.hovered();
    let p = ui.painter();
    if *on {
        p.rect_filled(r, 0.0, if hov { Color32::WHITE } else { WHITE });
        let k = Rect::from_min_size(pos2(r.right() - 16.0, r.top() + 4.0), vec2(12.0, 12.0));
        p.rect_filled(k, 0.0, BG0);
    } else {
        p.rect_filled(r, 0.0, BG0);
        p.rect_stroke(
            r,
            0.0,
            Stroke::new(1.0, if hov { DIM } else { LINE_STRONG }),
            StrokeKind::Inside,
        );
        let k = Rect::from_min_size(pos2(r.left() + 3.0, r.top() + 4.0), vec2(12.0, 12.0));
        p.rect_filled(k, 0.0, if hov { TEXT2 } else { DIM });
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Segmented control, 26 px: joined boxes with shared borders, the chosen one white.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    value: &mut T,
    options: &[(T, &str)],
) -> Response {
    let font = mono(11.0);
    let gs: Vec<Arc<Galley>> = options
        .iter()
        .map(|(_, l)| {
            ui.painter()
                .layout_no_wrap(l.to_string(), font.clone(), TEXT2)
        })
        .collect();
    let widths: Vec<f32> = gs.iter().map(|g| (g.size().x + 18.0).max(26.0)).collect();
    let (all, mut out) = ui.allocate_exact_size(vec2(widths.iter().sum(), 26.0), Sense::hover());
    let mut x = all.left();
    for (k, (v, _)) in options.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, all.top()), vec2(widths[k], 26.0));
        x += widths[k];
        let sel = *value == *v;
        let mut resp = ui
            .interact(r, out.id.with(k), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.clicked() && !sel {
            *value = *v;
            resp.mark_changed();
        }
        let p = ui.painter();
        if sel {
            p.rect_filled(r, 0.0, WHITE);
        } else if resp.hovered() {
            p.rect_filled(r, 0.0, BG3);
        }
        let c = if sel { BG0 } else { TEXT2 };
        p.galley_with_override_text_color(r.center() - gs[k].size() / 2.0, gs[k].clone(), c);
        if k + 1 < options.len() {
            p.line_segment(
                [
                    pos2(r.right() - 0.5, r.top()),
                    pos2(r.right() - 0.5, r.bottom()),
                ],
                Stroke::new(1.0, LINE_STRONG),
            );
        }
        out |= resp;
    }
    ui.painter()
        .rect_stroke(all, 0.0, Stroke::new(1.0, LINE_STRONG), StrokeKind::Inside);
    out
}

/// Bracketed tooltip body: title in spaced caps, then a sentence.
pub fn tip(ui: &mut Ui, title: &str, body: &str) {
    let g = spaced(ui, &title.to_uppercase(), mono_semi(10.5), TEXT2, 1.6);
    let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
    ui.painter().galley(r.min, g, TEXT2);
    ui.label(RichText::new(body).font(sans(12.5)).color(TEXT));
}

// ---- dashboard pieces (still used by the current layout) ---------------------------------

// ---- disk map -----------------------------------------------------------------------------

const COLS: usize = 160;
const ROWS: usize = 8;
const CELLS: usize = COLS * ROWS;

/// Overview of the scanned area: each cell is 1/1024 of it.
pub struct DiskMap {
    start: u64,
    len: u64,
    in_plan: Vec<bool>,
    found: Vec<u32>,
    errors: Vec<bool>,
}

impl DiskMap {
    pub fn new(span: (u64, u64), ranges: &[(u64, u64)]) -> Self {
        let mut m = DiskMap {
            start: span.0,
            len: span.1.saturating_sub(span.0).max(1),
            in_plan: vec![false; CELLS],
            found: vec![0; CELLS],
            errors: vec![false; CELLS],
        };
        for &(a, b) in ranges {
            if b <= a {
                continue;
            }
            if let (Some(i), Some(j)) = (m.cell(a), m.cell(b - 1)) {
                m.in_plan[i..=j].iter_mut().for_each(|c| *c = true);
            }
        }
        m
    }

    fn cell(&self, off: u64) -> Option<usize> {
        let rel = off.checked_sub(self.start)?;
        (rel < self.len)
            .then(|| ((rel as u128 * CELLS as u128 / self.len as u128) as usize).min(CELLS - 1))
    }

    fn cell_range(&self, i: usize) -> (u64, u64) {
        let a = self.start + (self.len as u128 * i as u128 / CELLS as u128) as u64;
        let b = self.start + (self.len as u128 * (i + 1) as u128 / CELLS as u128) as u64;
        (a, b)
    }

    pub fn add_found(&mut self, off: u64) {
        if let Some(i) = self.cell(off) {
            self.found[i] += 1;
        }
    }

    pub fn error_cells(&self) -> usize {
        self.errors.iter().filter(|e| **e).count()
    }

    pub fn add_error(&mut self, off: u64) {
        if let Some(i) = self.cell(off) {
            self.errors[i] = true;
        }
    }

    /// Number of bytes one cell stands for.
    pub fn cell_bytes(&self) -> u64 {
        self.len / CELLS as u64
    }

    pub fn span(&self) -> (u64, u64) {
        (self.start, self.start + self.len)
    }

    pub fn show(&self, ui: &mut Ui, pos: u64, running: bool, legend: MapLegend) {
        let pad = 10.0;
        let width = ui.available_width();
        // Columns stretch to the width; rows stay short (design: 8.25 px) and shrink on
        // low windows so the map never pushes the results off screen.
        let px = ((width - 2.0 * pad) / COLS as f32).max(2.0);
        let screen_h = ui.ctx().content_rect().height();
        let py = px.min(8.25).min((screen_h * 0.075 / ROWS as f32).max(4.0));
        let (cw, ch) = ((px * 0.78).max(1.5), (py * 0.78).max(1.5));
        let size = vec2(width, ROWS as f32 * py + 2.0 * pad);
        let (resp, p) = ui.allocate_painter(size, Sense::hover());
        p.rect_filled(resp.rect, 0.0, BG1);
        p.rect_stroke(resp.rect, 0.0, Stroke::new(1.0, LINE), StrokeKind::Inside);
        brackets(&p, resp.rect, 8.0, 1.0, TEXT2);
        let o = resp.rect.min + vec2(pad, pad);
        let cur = self.cell(pos);
        let blink = (ui.input(|i| i.time) * 2.0).fract() < 0.5;
        let skipped = Color32::from_rgb(0x0A, 0x0D, 0x11);
        for i in 0..CELLS {
            let (x, y) = ((i % COLS) as f32, (i / COLS) as f32);
            let rect = Rect::from_min_size(o + vec2(x * px, y * py), vec2(cw, ch));
            let (a, _) = self.cell_range(i);
            if self.errors[i] {
                p.rect_filled(rect, 0.0, skipped);
                let c = tint(ROSE);
                let r = rect.shrink(ch * 0.12);
                p.line_segment([r.left_top(), r.right_bottom()], Stroke::new(1.0, c));
                p.line_segment([r.right_top(), r.left_bottom()], Stroke::new(1.0, c));
            } else if self.found[i] > 0 {
                p.rect_filled(rect, 0.0, tint(MINT));
            } else if running && cur == Some(i) {
                p.rect_filled(
                    rect,
                    0.0,
                    if blink {
                        tint(ICE)
                    } else {
                        tint(ICE).gamma_multiply(0.45)
                    },
                );
            } else if !self.in_plan[i] {
                p.rect_filled(rect, 0.0, skipped);
            } else if legend != MapLegend::Idle && a < pos {
                p.rect_filled(rect, 0.0, MAP_SEARCHED);
            } else {
                p.rect_filled(rect, 0.0, MAP_PENDING);
            }
        }
        if let Some(h) = resp.hover_pos() {
            let rel = h - o;
            let (cx, cy) = ((rel.x / px) as usize, (rel.y / py) as usize);
            if rel.x >= 0.0 && rel.y >= 0.0 && cx < COLS && cy < ROWS {
                let i = cy * COLS + cx;
                let (a, b) = self.cell_range(i);
                let state = if self.errors[i] {
                    "unreadable sectors here"
                } else if !self.in_plan[i] {
                    "in use by existing files"
                } else if legend == MapLegend::Idle {
                    "free: deleted files can be here"
                } else if a < pos {
                    "searched"
                } else {
                    "not searched yet"
                };
                let found = self.found[i];
                resp.on_hover_ui_at_pointer(|ui| {
                    ui.label(RichText::new(format!("0x{a:X} – 0x{b:X}")).font(mono(11.5)));
                    ui.label(format!("{} · {state}", human(b - a)));
                    if found > 0 {
                        ui.label(
                            RichText::new(format!("{found} file(s) start here")).color(tint(MINT)),
                        );
                    }
                });
            }
        }
    }

    /// The legend row under the map: swatches in mono 10.5, gap 20.
    pub fn legend(ui: &mut Ui, legend: MapLegend) {
        let items: &[(Swatch, &str)] = match legend {
            MapLegend::Idle => &[
                (Swatch::Todo, "free · deleted files can be here"),
                (Swatch::Skipped, "in use by existing files"),
                (Swatch::Found, "listed files start here"),
            ],
            MapLegend::Scan => &[
                (Swatch::Todo, "to search"),
                (Swatch::Searched, "searched"),
                (Swatch::Now, "now"),
                (Swatch::Found, "files found"),
                (Swatch::Skipped, "in use · skipped"),
                (Swatch::Bad, "unreadable"),
            ],
            MapLegend::Recovered => &[
                (Swatch::Found, "recovered"),
                (Swatch::Todo, "free"),
                (Swatch::Skipped, "in use"),
                (Swatch::Bad, "unreadable"),
            ],
            MapLegend::Review => &[
                (Swatch::Searched, "searched"),
                (Swatch::Found, "files found"),
                (Swatch::Skipped, "in use"),
                (Swatch::Bad, "unreadable"),
            ],
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.0;
            for (sw, l) in items {
                let (r, _) = ui.allocate_exact_size(vec2(9.0, 9.0), Sense::hover());
                let p = ui.painter();
                let skipped = Color32::from_rgb(0x0A, 0x0D, 0x11);
                match sw {
                    Swatch::Todo => {
                        p.rect_filled(r, 0.0, MAP_PENDING);
                    }
                    Swatch::Searched => {
                        p.rect_filled(r, 0.0, MAP_SEARCHED);
                    }
                    Swatch::Now => {
                        p.rect_filled(r, 0.0, tint(ICE));
                        p.rect_stroke(
                            r.expand(1.0),
                            0.0,
                            Stroke::new(1.0, tint(ICE)),
                            StrokeKind::Inside,
                        );
                    }
                    Swatch::Found => {
                        p.rect_filled(r, 0.0, tint(MINT));
                    }
                    Swatch::Skipped => {
                        p.rect_filled(r, 0.0, skipped);
                        p.rect_stroke(
                            r.expand(1.0),
                            0.0,
                            Stroke::new(1.0, LINE_STRONG),
                            StrokeKind::Inside,
                        );
                    }
                    Swatch::Bad => {
                        let c = tint(ROSE);
                        p.rect_filled(r, 0.0, skipped);
                        p.rect_stroke(r.expand(1.0), 0.0, Stroke::new(1.0, c), StrokeKind::Inside);
                        let q = r.shrink(1.5);
                        p.line_segment([q.left_top(), q.right_bottom()], Stroke::new(1.0, c));
                        p.line_segment([q.right_top(), q.left_bottom()], Stroke::new(1.0, c));
                    }
                }
                ui.label(RichText::new(*l).font(mono(10.5)).color(DIM));
                ui.add_space(13.0);
            }
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MapLegend {
    /// Drive opened, nothing scanned: free vs in use.
    Idle,
    /// A deep scan is running.
    Scan,
    /// Results are in.
    Review,
    /// After a recovery: where the recovered files came from.
    Recovered,
}

enum Swatch {
    Todo,
    Searched,
    Now,
    Found,
    Skipped,
    Bad,
}
