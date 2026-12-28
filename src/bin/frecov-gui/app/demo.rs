//! Debug-build hooks that drive the app for screenshots and manual tests.
//!
//! `FRECOV_DEMO_SCAN=quick|lost|deep|image` starts that scan once the source is open;
//! `FRECOV_DEMO_AFTER=preview[:name] | thumbs:<dir> | recover:<dir>` acts on the
//! results; `FRECOV_DEMO_GRID` shows the grid. Release builds ignore them all.

use super::*;

impl App {
    /// `FRECOV_DEMO_SCAN=quick|lost|deep|image`: start that scan once the source has opened.
    /// Runs once per launch.
    pub(super) fn demo_scan(&mut self) {
        if !cfg!(debug_assertions) {
            self.demo_done = true;
            return;
        }
        if self.demo_done || self.loaded.is_none() || self.job.is_some() {
            return;
        }
        let Some(m) = std::env::var_os("FRECOV_DEMO_SCAN") else {
            self.demo_done = true;
            return;
        };
        let mode = match m.to_str() {
            Some("deep") => Mode::Deep,
            Some("lost") => Mode::Lost,
            // image the source to FRECOV_DEMO_IMAGE
            Some("image") => {
                self.image_path = std::env::var("FRECOV_DEMO_IMAGE").unwrap_or_default();
                Mode::Image
            }
            _ => Mode::Quick,
        };
        // a free-space scan needs the cluster map first
        if mode == Mode::Deep && self.cfg.free_only && self.free.is_none() {
            return;
        }
        self.demo_done = true;
        self.mode = mode;
        self.start_scan();
    }

    /// Debug-build screenshot hook, after the demo scan finished:
    /// `FRECOV_DEMO_AFTER=preview` opens the first result's preview;
    /// `FRECOV_DEMO_AFTER=recover:<folder>` ticks the good files and recovers them there
    /// (the folder must be on another drive, as always; settings are not changed on disk).
    pub(super) fn demo_after(&mut self) {
        if !cfg!(debug_assertions)
            || !self.demo_done
            || self.demo_after_done
            || self.job.is_some()
            || self.rows.is_empty()
        {
            return;
        }
        self.demo_after_done = true;
        let Some(v) = std::env::var_os("FRECOV_DEMO_AFTER") else {
            return;
        };
        let v = v.to_string_lossy().into_owned();
        if std::env::var_os("FRECOV_DEMO_GRID").is_some() {
            self.cfg.grid = true;
            self.cfg_saved.grid = true;
        }
        if let Some(name) = v.strip_prefix("preview:") {
            if let Some(i) = self.rows.iter().position(|r| r.name.contains(name)) {
                self.log(
                    Level::Debug,
                    format!("demo: preview row {i} {}", self.rows[i].name),
                );
                self.load_preview(i);
            }
        } else if v == "preview" {
            self.load_preview(0);
        } else if let Some(dir) = v.strip_prefix("thumbs:") {
            self.cfg.out_dir = dir.to_string();
            self.cfg_saved.out_dir = dir.to_string();
            self.start_thumbs();
        } else if let Some(dir) = v.strip_prefix("recover:") {
            for r in &mut self.rows {
                r.selected = matches!(r.status.badge(), widgets::Badge::Good);
            }
            self.cfg.out_dir = dir.to_string();
            self.cfg_saved.out_dir = dir.to_string();
            self.out_check = None;
            if self.output_ok().is_ok() {
                self.start_recover();
            }
        }
    }
}
