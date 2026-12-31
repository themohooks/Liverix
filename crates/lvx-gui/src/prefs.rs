//! Interface preferences persisted between runs
//! (`<config dir>/liverix/gui.json`).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MotionMode {
    /// Follow the OS "reduce motion" setting.
    #[default]
    System,
    On,
    Off,
}

/// Which events raise a system notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyPrefs {
    pub enabled: bool,
    /// Encoder stopped / restored, connection to the server lost.
    pub errors: bool,
    /// Items skipped or cut short (missing file, decoder failure).
    pub skipped: bool,
    /// Broadcast points (RTMP, SRT…) unreachable.
    pub outputs: bool,
    /// Little free space left on the recording disk.
    pub disk: bool,
    /// Air started / stopped, manual mode, schedule switched.
    pub air: bool,
    /// Every new programme on air (not interstitials).
    pub programs: bool,
    /// Only while the window is hidden or minimised.
    pub only_hidden: bool,
    /// Warn when the recording disk has less free space (GB).
    pub low_disk_gb: u32,
    /// The same notice is not repeated sooner (seconds).
    pub repeat_secs: u32,
    pub quiet: QuietHours,
    pub sound: SoundPrefs,
}

impl Default for NotifyPrefs {
    fn default() -> Self {
        NotifyPrefs {
            enabled: true,
            errors: true,
            skipped: true,
            outputs: true,
            disk: true,
            air: true,
            programs: false,
            only_hidden: false,
            low_disk_gb: 5,
            repeat_secs: 60,
            quiet: QuietHours::default(),
            sound: SoundPrefs::default(),
        }
    }
}

/// Hours without notification cards (e.g. at night).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuietHours {
    pub enabled: bool,
    /// Local time "HH:MM"; `to` before `from` spans midnight.
    pub from: String,
    pub to: String,
    /// Critical events (encoder stopped…) still come through.
    pub allow_critical: bool,
}

impl Default for QuietHours {
    fn default() -> Self {
        QuietHours { enabled: false, from: "23:00".into(), to: "07:00".into(), allow_critical: true }
    }
}

impl QuietHours {
    /// Whether `now` falls into the quiet period (`from` inclusive, `to`
    /// exclusive). Unreadable times or `from == to` mean never.
    pub fn active_at(&self, now: chrono::NaiveTime) -> bool {
        if !self.enabled {
            return false;
        }
        let (Some(from), Some(to)) = (parse_hhmm(&self.from), parse_hhmm(&self.to)) else { return false };
        if from == to {
            return false;
        }
        if from < to { now >= from && now < to } else { now >= from || now < to }
    }
}

/// "7:05", "07:05" → time of day.
pub fn parse_hhmm(s: &str) -> Option<chrono::NaiveTime> {
    let (h, m) = s.trim().split_once(':')?;
    chrono::NaiveTime::from_hms_opt(h.trim().parse().ok()?, m.trim().parse().ok()?, 0)
}

/// A short chime with notifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPrefs {
    pub enabled: bool,
    /// Only for critical events (encoder stopped, critical messages).
    pub critical_only: bool,
    /// 0.0 … 1.0
    pub volume: f32,
}

impl Default for SoundPrefs {
    fn default() -> Self {
        SoundPrefs { enabled: true, critical_only: true, volume: 0.6 }
    }
}

/// Update checks (see `crate::update`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatePrefs {
    /// Look for a new version quietly once a day.
    pub auto: bool,
    /// A version the operator chose to skip (no mark in the app bar).
    pub skipped: String,
    /// Unix time of the last successful check.
    pub last_check: Option<i64>,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        UpdatePrefs { auto: true, skipped: String::new(), last_check: None }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    pub theme: ThemeMode,
    /// UI scale on top of the system DPI (1.0 = 100 %).
    pub scale: f32,
    /// Client preview refresh rate; divisor 1/2/4 follows the active monitor.
    pub preview_fps: f64,
    pub preview_monitor_divisor: u8,
    pub compact: bool,
    pub motion: MotionMode,
    pub nav_expanded: bool,
    /// Last opened section (stable id, see the navigation model).
    pub section: String,
    /// Splitter positions by id.
    pub panels: HashMap<String, f32>,
    /// Tabs and folded groups of sheets and dialogs by id
    /// (`media.tab` = 2, `media.sound` = 1).
    pub sheets: HashMap<String, i32>,
    pub library_grid: bool,
    /// The close button hides the window into the notification area
    /// (playout keeps running); quit from the tray menu.
    pub close_to_tray: bool,
    /// The start-with-the-system entry opens the program hidden in the tray.
    pub start_minimized: bool,
    /// Ask before stopping the air and before quitting while this program
    /// broadcasts.
    pub confirm_exit: bool,
    /// Shortcut changes: action id → key ("" = none), see `keymap`.
    pub keys: std::collections::BTreeMap<String, String>,
    /// Air shortcuts work system-wide.
    pub global_keys: bool,
    /// System notifications (Windows / Linux / macOS).
    pub notify: NotifyPrefs,
    /// Plate designs saved by the user ("my styles").
    pub plate_styles: Vec<lvx_core::graphics::PlateStyle>,
    /// Ask before deleting a graphic element (cleared by "don't remind").
    pub confirm_graphic_delete: bool,
    /// Templates of the "add graphics" dialog added lately (newest first).
    pub recent_graphics: Vec<String>,
    pub updates: UpdatePrefs,
    /// Volume of listening to the air (0.0 … 1.0).
    pub listen_volume: f32,
    /// Volume of the library's viewer (0.0 … 1.0).
    pub preview_volume: f32,
    /// Written to disk on change (off for headless tools).
    #[serde(skip)]
    pub persist: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        UiPrefs {
            theme: ThemeMode::System,
            scale: 1.0,
            preview_fps: 15.0,
            preview_monitor_divisor: 0,
            compact: false,
            motion: MotionMode::System,
            nav_expanded: true,
            section: "air".into(),
            panels: HashMap::new(),
            sheets: HashMap::new(),
            library_grid: false,
            close_to_tray: true,
            start_minimized: true,
            confirm_exit: true,
            keys: Default::default(),
            global_keys: false,
            notify: NotifyPrefs::default(),
            plate_styles: Vec::new(),
            confirm_graphic_delete: true,
            recent_graphics: Vec::new(),
            updates: UpdatePrefs::default(),
            listen_volume: 0.8,
            preview_volume: 0.8,
            // tests never touch the preferences of the user
            persist: !cfg!(test),
        }
    }
}

impl UiPrefs {
    pub fn path() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("liverix").join("gui.json"))
    }

    /// Load saved preferences; anything missing or unreadable falls back to defaults.
    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<UiPrefs>(&b).ok())
            .unwrap_or_default()
            .sanitized()
    }

    /// Save atomically (temp file + rename). Errors are ignored: preferences are not critical.
    pub fn save(&self) {
        if !self.persist {
            return;
        }
        let Some(path) = Self::path() else { return };
        let Ok(json) = serde_json::to_vec_pretty(self) else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    fn sanitized(mut self) -> Self {
        if !self.scale.is_finite() {
            self.scale = 1.0;
        }
        self.scale = self.scale.clamp(0.8, 2.0);
        if !self.preview_fps.is_finite() {
            self.preview_fps = 15.0;
        }
        self.preview_fps = self.preview_fps.clamp(10.0, 360.0);
        if !matches!(self.preview_monitor_divisor, 0 | 1 | 2 | 4) {
            self.preview_monitor_divisor = 0;
        }
        self.listen_volume = if self.listen_volume.is_finite() { self.listen_volume.clamp(0.0, 1.0) } else { 0.8 };
        self.preview_volume = if self.preview_volume.is_finite() { self.preview_volume.clamp(0.0, 1.0) } else { 0.8 };
        let n = &mut self.notify;
        n.low_disk_gb = n.low_disk_gb.clamp(1, 10_000);
        n.repeat_secs = n.repeat_secs.clamp(5, 86_400);
        n.sound.volume = if n.sound.volume.is_finite() { n.sound.volume.clamp(0.0, 1.0) } else { 0.6 };
        crate::keymap::sanitize(&mut self.keys);
        self
    }

    pub fn effective_preview_fps(&self, monitor_hz: f64) -> f64 {
        let hz = if monitor_hz.is_finite() && monitor_hz > 0.0 { monitor_hz } else { 60.0 };
        let fps = if self.preview_monitor_divisor > 0 { hz / f64::from(self.preview_monitor_divisor) } else { self.preview_fps };
        if fps.is_finite() { fps.clamp(10.0, 360.0) } else { 15.0 }
    }

    /// Whether decorative animations should play.
    pub fn animations(&self) -> bool {
        match self.motion {
            MotionMode::On => true,
            MotionMode::Off => false,
            MotionMode::System => !crate::sysprefs::reduce_motion(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_json_fills_defaults() {
        let p: UiPrefs = serde_json::from_str(r#"{"theme":"dark","scale":9}"#).unwrap();
        let p = p.sanitized();
        assert_eq!(p.theme, ThemeMode::Dark);
        assert_eq!(p.scale, 2.0);
        assert!(p.nav_expanded);
        assert_eq!(p.section, "air");
        assert!(p.close_to_tray);
        assert!(p.start_minimized && p.confirm_exit);
        assert!(p.updates.auto);
        assert_eq!(p.preview_fps, 15.0);
        assert_eq!(p.preview_monitor_divisor, 0);
        assert_eq!(p.notify.low_disk_gb, 5);
        assert_eq!(p.notify.repeat_secs, 60);
        assert!(!p.notify.quiet.enabled);
        assert!(p.notify.sound.enabled && p.notify.sound.critical_only);
    }

    #[test]
    fn notify_thresholds_are_clamped() {
        let p: UiPrefs = serde_json::from_str(r#"{"notify":{"low_disk_gb":0,"repeat_secs":1,"sound":{"volume":3}}}"#).unwrap();
        let p = p.sanitized();
        assert_eq!(p.notify.low_disk_gb, 1);
        assert_eq!(p.notify.repeat_secs, 5);
        assert_eq!(p.notify.sound.volume, 1.0);
        assert!(p.notify.errors, "untouched fields keep their defaults");
    }

    #[test]
    fn quiet_hours_span_midnight() {
        let t = |h, m| chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap();
        let mut q = QuietHours { enabled: true, ..Default::default() };
        assert!(q.active_at(t(23, 0)));
        assert!(q.active_at(t(3, 30)));
        assert!(!q.active_at(t(7, 0)));
        assert!(!q.active_at(t(12, 0)));
        q.from = "9:00".into();
        q.to = "18:00".into();
        assert!(q.active_at(t(9, 0)) && q.active_at(t(17, 59)));
        assert!(!q.active_at(t(18, 0)) && !q.active_at(t(8, 59)));
        q.to = "9:00".into();
        assert!(!q.active_at(t(9, 0)), "empty period");
        q.to = "25:00".into();
        assert!(!q.active_at(t(9, 30)), "unreadable time");
        q.enabled = false;
        q.to = "18:00".into();
        assert!(!q.active_at(t(10, 0)));
        assert_eq!(parse_hhmm(" 7:05 "), chrono::NaiveTime::from_hms_opt(7, 5, 0));
        assert_eq!(parse_hhmm("7"), None);
    }

    #[test]
    fn preview_cadence_follows_monitor_and_rejects_invalid_preferences() {
        let mut p = UiPrefs { preview_fps: 29.97, ..Default::default() };
        assert_eq!(p.effective_preview_fps(144.0), 29.97);
        p.preview_monitor_divisor = 1;
        assert_eq!(p.effective_preview_fps(143.856), 143.856);
        p.preview_monitor_divisor = 2;
        assert_eq!(p.effective_preview_fps(144.0), 72.0);
        p.preview_monitor_divisor = 4;
        assert_eq!(p.effective_preview_fps(30.0), 10.0);
        assert_eq!(p.effective_preview_fps(f64::NAN), 15.0);
        p.preview_fps = f64::NAN;
        p.preview_monitor_divisor = 9;
        p = p.sanitized();
        assert_eq!(p.preview_fps, 15.0);
        assert_eq!(p.preview_monitor_divisor, 0);
    }
}
