//! "Mono with faint tints" theme (see docs/design): near-black surfaces in four steps,
//! 1 px lines, square corners, white reserved for the next action and the selection,
//! faint tints only on statuses. Inter Tight for text, JetBrains Mono for anything you
//! might compare or copy (sizes, offsets, times, paths).

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontFamily, FontId, Shadow, Stroke, TextStyle, Vec2,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

// ---- tokens -------------------------------------------------------------------------------

pub const BG0: Color32 = Color32::from_rgb(0x05, 0x07, 0x0A); // window, inputs
pub const BG1: Color32 = Color32::from_rgb(0x09, 0x0C, 0x10); // panels, map frame
pub const BG2: Color32 = Color32::from_rgb(0x0D, 0x10, 0x13); // group headers, cards
pub const BG3: Color32 = Color32::from_rgb(0x14, 0x18, 0x1D); // buttons
pub const LINE: Color32 = Color32::from_rgb(0x1D, 0x24, 0x2D); // 1 px dividers
pub const LINE_STRONG: Color32 = Color32::from_rgb(0x2B, 0x35, 0x41); // control borders
pub const WHITE: Color32 = Color32::from_rgb(0xF2, 0xF5, 0xF7); // primary action, selection
pub const TEXT: Color32 = Color32::from_rgb(0xE3, 0xE9, 0xEF); // body
pub const TEXT2: Color32 = Color32::from_rgb(0xA5, 0xB0, 0xBC); // secondary
pub const DIM: Color32 = Color32::from_rgb(0x7C, 0x88, 0x96); // labels
pub const MAP_SEARCHED: Color32 = Color32::from_rgb(0x3A, 0x44, 0x50);
pub const MAP_PENDING: Color32 = Color32::from_rgb(0x15, 0x1A, 0x21);
pub const MINT: Color32 = Color32::from_rgb(0x9F, 0xDD, 0xBF); // good, found, safe
pub const SAND: Color32 = Color32::from_rgb(0xE3, 0xCC, 0x9A); // partial, not admin
pub const ROSE: Color32 = Color32::from_rgb(0xE5, 0xA3, 0xAC); // overwritten, errors
pub const ICE: Color32 = Color32::from_rgb(0x9C, 0xCF, 0xE0); // now, info, carved

// Older names, still used by screens not yet moved to the new layout.
pub const BG: Color32 = BG0;
/// Spacing scale (4 px base).
pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
static TINTS: AtomicBool = AtomicBool::new(true);

/// Settings › Status tints. Off gives pure monochrome; icons, words and line styles stay.
pub fn set_tints(on: bool) {
    TINTS.store(on, Ordering::Relaxed);
}

/// A status colour, or its grey when tints are off.
pub fn tint(c: Color32) -> Color32 {
    if TINTS.load(Ordering::Relaxed) || c == WHITE || c == TEXT || c == TEXT2 || c == DIM {
        c
    } else {
        TEXT2
    }
}

/// Tinted fill (8%) and line (50%) for badges, as in the design's CSS.
pub fn tint_fill(c: Color32) -> Color32 {
    tint(c).gamma_multiply(0.08)
}
pub fn tint_line(c: Color32) -> Color32 {
    tint(c).gamma_multiply(0.5)
}

// ---- fonts --------------------------------------------------------------------------------

pub const SANS_SEMI: &str = "sans-semi";
pub const MONO_MED: &str = "mono-med";
pub const MONO_SEMI: &str = "mono-semi";

/// Inter Tight 400.
pub fn sans(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
/// Inter Tight 600 (headings, names).
pub fn semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SANS_SEMI.into()))
}
/// JetBrains Mono 400 (data).
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}
/// JetBrains Mono 500 (labels).
pub fn mono_med(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MONO_MED.into()))
}
/// JetBrains Mono 600 (HUD values, buttons, badges).
pub fn mono_semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MONO_SEMI.into()))
}

fn fonts() -> egui::FontDefinitions {
    let mut f = egui::FontDefinitions::default();
    let defaults_prop = f.families[&FontFamily::Proportional].clone();
    let defaults_mono = f.families[&FontFamily::Monospace].clone();
    for (name, bytes) in [
        (
            "InterTight",
            &include_bytes!("../../../assets/fonts/InterTight-Regular.ttf")[..],
        ),
        (
            "InterTight-Semi",
            &include_bytes!("../../../assets/fonts/InterTight-SemiBold.ttf")[..],
        ),
        (
            "JBMono",
            &include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf")[..],
        ),
        (
            "JBMono-Med",
            &include_bytes!("../../../assets/fonts/JetBrainsMono-Medium.ttf")[..],
        ),
        (
            "JBMono-Semi",
            &include_bytes!("../../../assets/fonts/JetBrainsMono-SemiBold.ttf")[..],
        ),
    ] {
        f.font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    // Each family: its own face first, then JetBrains Mono (arrows, check marks, box
    // drawing that Inter's Latin subset lacks), then egui's defaults.
    let chain = |first: &str, rest: &[String]| {
        let mut v = vec![first.to_string(), "JBMono".to_string()];
        v.extend(rest.iter().cloned());
        v
    };
    let fams = [
        (
            FontFamily::Proportional,
            chain("InterTight", &defaults_prop),
        ),
        (
            FontFamily::Name(SANS_SEMI.into()),
            chain("InterTight-Semi", &defaults_prop),
        ),
        (FontFamily::Monospace, chain("JBMono", &defaults_mono)),
        (
            FontFamily::Name(MONO_MED.into()),
            chain("JBMono-Med", &defaults_mono),
        ),
        (
            FontFamily::Name(MONO_SEMI.into()),
            chain("JBMono-Semi", &defaults_mono),
        ),
    ];
    for (fam, list) in fams {
        f.families.insert(fam, list);
    }
    // Phosphor icons as a fallback in every family, so icons sit inside any label.
    egui_phosphor::add_to_fonts(&mut f, egui_phosphor::Variant::Regular);
    let ph: Vec<String> = f.families[&FontFamily::Proportional]
        .iter()
        .filter(|n| n.contains("phosphor"))
        .cloned()
        .collect();
    for name in [SANS_SEMI, MONO_MED, MONO_SEMI] {
        if let Some(v) = f.families.get_mut(&FontFamily::Name(name.into())) {
            v.extend(ph.iter().cloned());
        }
    }
    f
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.all_styles_mut(|s| {
        s.text_styles.insert(TextStyle::Heading, semi(15.0));
        s.text_styles.insert(TextStyle::Body, sans(13.0));
        s.text_styles.insert(TextStyle::Button, sans(13.0));
        s.text_styles.insert(TextStyle::Small, sans(11.5));
        s.text_styles.insert(TextStyle::Monospace, mono(12.0));
        s.spacing.item_spacing = Vec2::new(S2, 6.0);
        s.spacing.button_padding = Vec2::new(S3, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.spacing.icon_width = 14.0;
        s.spacing.icon_width_inner = 8.0;

        let v = &mut s.visuals;
        v.dark_mode = true;
        v.panel_fill = BG1;
        v.window_fill = BG2;
        v.window_stroke = Stroke::new(1.0, LINE_STRONG);
        v.extreme_bg_color = BG0;
        v.faint_bg_color = BG2;
        v.text_edit_bg_color = Some(BG0);
        v.selection.bg_fill = WHITE.gamma_multiply(0.16);
        v.selection.stroke = Stroke::new(1.0, WHITE);
        v.hyperlink_color = ICE;
        v.warn_fg_color = SAND;
        v.error_fg_color = ROSE;
        v.window_corner_radius = CornerRadius::ZERO;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.window_shadow = Shadow::NONE;
        v.popup_shadow = Shadow::NONE;
        v.slider_trailing_fill = true;

        let w = &mut v.widgets;
        let set =
            |wv: &mut egui::style::WidgetVisuals, fill: Color32, stroke: Color32, fg: Color32| {
                wv.bg_fill = fill;
                wv.weak_bg_fill = fill;
                wv.bg_stroke = Stroke::new(1.0, stroke);
                wv.fg_stroke = Stroke::new(1.0, fg);
                wv.corner_radius = CornerRadius::ZERO;
                wv.expansion = 0.0;
            };
        set(&mut w.noninteractive, BG2, LINE, TEXT);
        set(&mut w.inactive, BG3, LINE_STRONG, TEXT);
        set(
            &mut w.hovered,
            Color32::from_rgb(0x1A, 0x1F, 0x26),
            DIM,
            WHITE,
        );
        set(
            &mut w.active,
            Color32::from_rgb(0x20, 0x26, 0x2E),
            WHITE,
            WHITE,
        );
        set(&mut w.open, Color32::from_rgb(0x1A, 0x1F, 0x26), DIM, WHITE);
    });
}

/// Windows 11: paint the native title bar in the app's colours (dark mode, caption,
/// text and border). Older Windows just gets the dark title bar.
#[cfg(windows)]
pub fn style_titlebar(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const u32, size: u32) -> i32;
    }
    let Ok(h) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(w) = h.as_raw() else {
        return;
    };
    let hwnd = w.hwnd.get();
    let colorref = |c: Color32| c.r() as u32 | (c.g() as u32) << 8 | (c.b() as u32) << 16;
    for (attr, v) in [
        (20, 1),              // DWMWA_USE_IMMERSIVE_DARK_MODE
        (35, colorref(BG1)),  // DWMWA_CAPTION_COLOR
        (36, colorref(TEXT)), // DWMWA_TEXT_COLOR
        (34, colorref(LINE)), // DWMWA_BORDER_COLOR
    ] {
        // SAFETY: valid HWND owned by this process; value points to a live u32.
        unsafe { DwmSetWindowAttribute(hwnd, attr, &v, 4) };
    }
}

#[cfg(not(windows))]
pub fn style_titlebar(_cc: &eframe::CreationContext<'_>) {}

pub const ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

/// Decode the app icon (RGBA, straight alpha).
pub fn icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(ICON_PNG).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((img.into_raw(), w, h))
}
