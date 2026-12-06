//! `~/.config/hk/app.toml`: the settings schema from docs/app-polish.md ("Settings").
//!
//! The file is the source of truth; the Settings screen edits it through [`Settings::set`]
//! (dotted keys such as `appearance.theme`), which validates against [`SCHEMA`], and every
//! change is applied live. Settings marked "file only" in the polish doc have no row.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// last | overview
    pub on_launch: String,
    /// The competition tab a first visit opens: progress | ideas | live | more (`CompTab`).
    pub default_view: String,
    pub follow_tail: bool,
    pub collapse_tools: bool,
    /// 24h | 12h
    pub clock: String,
}

impl Default for General {
    fn default() -> Self {
        General { on_launch: "last".into(), default_view: "progress".into(), follow_tail: true, collapse_tools: true, clock: "24h".into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    /// dark | light | system
    pub theme: String,
    pub accent: String,
    pub ui_font: String,
    pub ui_size: u32,
    pub mono_font: String,
    pub mono_size: u32,
    /// compact | default | comfortable
    pub density: String,
    /// Percent, 80..=200.
    pub zoom: u32,
    /// narrow | default | wide
    pub transcript_width: String,
    /// auto | on | off
    pub reduce_motion: String,
    pub high_contrast: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance {
            theme: "dark".into(),
            accent: "#e17051".into(),
            ui_font: crate::theme::UI_FONT.into(),
            ui_size: 16,
            mono_font: crate::theme::MONO_FONT.into(),
            mono_size: 13,
            density: "default".into(),
            zoom: 100,
            transcript_width: "default".into(),
            reduce_motion: "auto".into(),
            high_contrast: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notifications {
    /// Unused: the level is the service's (`notify.settings`). Kept so old app.toml files load.
    #[serde(skip_serializing)]
    pub desktop: String,
    pub only_unfocused: bool,
    /// Unused: the sound is the service's (`notify.settings`).
    #[serde(skip_serializing)]
    pub sound: String,
}

impl Default for Notifications {
    fn default() -> Self {
        Notifications { desktop: "pings".into(), only_unfocused: true, sound: "off".into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keyboard {
    /// default | vim-lists
    pub preset: String,
}

impl Default for Keyboard {
    fn default() -> Self {
        Keyboard { preset: "default".into() }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    /// auto | 0..=8
    pub score_precision: String,
    /// 24h | 7d | all
    pub chart_range: String,
    // ---- chart and ledger defaults (owned by the results screens, M8) ----
    /// Log y axis on the CV vs LB chart.
    pub chart_log: bool,
    /// LB dots on the chart.
    pub chart_lb: bool,
    /// The CV→LB gap band.
    pub chart_gap: bool,
    /// Default ledger columns for a competition without its own saved view (comma list).
    pub ledger_columns: String,
    /// Where "Export CSV" writes (`~` is the home directory).
    pub export_dir: String,
}

impl Default for Data {
    fn default() -> Self {
        Data { score_precision: "auto".into(), chart_range: "7d".into(), chart_log: false, chart_lb: true, chart_gap: true, ledger_columns: crate::ledger::DEFAULT_COLUMNS.join(","), export_dir: "~/Downloads".into() }
    }
}

/// The whole file. The top-level scalars are the "file only" settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub general: General,
    pub appearance: Appearance,
    pub notifications: Notifications,
    pub keyboard: Keyboard,
    pub data: Data,
    // ---- file only ----
    /// Custom themes (`<name>.toml` with token overrides). Empty: `~/.config/hk/themes`.
    pub themes_dir: String,
    /// Redraws per second while the window is unfocused.
    pub unfocused_hz: u32,
    /// Frame-rate cap on battery (0 = none).
    pub battery_fps_cap: u32,
    pub transcript_mem_items: usize,
    pub scroll_speed: f32,
    pub smooth_scroll: bool,
    pub font_features: Vec<String>,
    pub perf_hud: bool,
    pub log_level: String,
    /// The control socket (empty: `$XDG_RUNTIME_DIR/hk/ctl.sock`). `--socket` overrides it.
    pub socket_path: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            general: General::default(),
            appearance: Appearance::default(),
            notifications: Notifications::default(),
            keyboard: Keyboard::default(),
            data: Data::default(),
            themes_dir: String::new(),
            unfocused_hz: 1,
            battery_fps_cap: 60,
            transcript_mem_items: 5000,
            scroll_speed: 1.0,
            smooth_scroll: true,
            font_features: vec!["tnum".into()],
            perf_hud: false,
            log_level: "warn".into(),
            socket_path: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Choice(&'static [&'static str]),
    Bool,
    /// min, max, step
    Int(i64, i64, i64),
    Text,
    /// `#rrggbb`
    Color,
    /// Kept by the service (shared with Slack); edited through the socket, not app.toml.
    Service,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub page: &'static str,
    /// Dotted key into [`Settings`] (or `service.*` for service-kept rows).
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: Kind,
}

pub const PAGES: &[&str] = &["General", "Appearance", "Notifications", "Models", "Compute", "Keyboard", "Data", "Service", "Setup"];

const fn r(page: &'static str, key: &'static str, label: &'static str, help: &'static str, kind: Kind) -> Row {
    Row { page, key, label, help, kind }
}

/// Every settings row (the palette and the settings search share this index).
pub const SCHEMA: &[Row] = &[
    r("General", "general.on_launch", "On launch", "Open the last place you were, or the overview", Kind::Choice(&["last", "overview"])),
    r("General", "general.default_view", "Default competition tab", "The tab a competition opens on the first time (after that, the tab you left it on)", Kind::Choice(&["progress", "ideas", "live", "more"])),
    r("General", "general.follow_tail", "Follow new output", "The transcript follows new output until you scroll up", Kind::Bool),
    r("General", "general.collapse_tools", "Collapse tool lines", "Tool calls show as one muted line", Kind::Bool),
    r("General", "general.clock", "Clock", "24-hour or 12-hour times", Kind::Choice(&["24h", "12h"])),
    r("Appearance", "appearance.theme", "Theme", "Dark, light, or follow the system", Kind::Choice(&["dark", "light", "system"])),
    r("Appearance", "appearance.accent", "Accent colour", "Used only for live activity and focus", Kind::Color),
    r("Appearance", "appearance.ui_font", "UI font", "Font family for the interface", Kind::Text),
    r("Appearance", "appearance.ui_size", "UI font size", "Body text size in pixels", Kind::Int(12, 24, 1)),
    r("Appearance", "appearance.mono_font", "Code font", "Font family for code, scores and timers", Kind::Text),
    r("Appearance", "appearance.mono_size", "Code font size", "Code text size in pixels", Kind::Int(10, 22, 1)),
    r("Appearance", "appearance.density", "Density", "Row spacing", Kind::Choice(&["compact", "default", "comfortable"])),
    r("Appearance", "appearance.zoom", "Zoom", "Whole-app zoom (Ctrl+= / Ctrl+- / Ctrl+0)", Kind::Int(80, 200, 10)),
    r("Appearance", "appearance.transcript_width", "Transcript width", "Width of the transcript column", Kind::Choice(&["narrow", "default", "wide"])),
    r("Appearance", "appearance.reduce_motion", "Reduce motion", "Auto turns animations off while on battery", Kind::Choice(&["auto", "on", "off"])),
    r("Appearance", "appearance.high_contrast", "High contrast", "Stronger text and borders", Kind::Bool),
    r("Notifications", "service.notify_desktop", "Desktop notifications", "Sent by the service, app open or not (kept by the service)", Kind::Service),
    r("Notifications", "notifications.only_unfocused", "Only when unfocused", "Skip desktop notifications while the app has focus", Kind::Bool),
    r("Notifications", "service.notify_sound", "Sound", "A soft sound with desktop notifications (kept by the service)", Kind::Service),
    r("Notifications", "service.notify_away_only", "Send Slack only when I'm away from the app", "Non-urgent posts wait while you use the app; pings always go (kept by the service)", Kind::Service),
    r("Notifications", "service.quiet_hours", "Quiet hours", "Shared with Slack, e.g. 22:00-07:00 (kept by the service)", Kind::Service),
    r("Keyboard", "keyboard.preset", "Preset", "Default, or vim-style list keys (gg / G / Ctrl+D / Ctrl+U)", Kind::Choice(&["default", "vim-lists"])),
    r("Data", "data.score_precision", "Score precision", "Digits for scores (auto: the metric's precision)", Kind::Choice(&["auto", "3", "4", "5", "6"])),
    r("Data", "data.chart_range", "Chart range", "Default range of the CV vs LB chart", Kind::Choice(&["24h", "7d", "all"])),
    r("Data", "data.chart_log", "Chart log axis", "Log scale for the score axis (when every score is positive)", Kind::Bool),
    r("Data", "data.chart_lb", "Chart LB dots", "Show public LB scores on the chart", Kind::Bool),
    r("Data", "data.chart_gap", "Chart CV→LB gap band", "Shade the gap between each LB score and its CV", Kind::Bool),
    r("Data", "data.ledger_columns", "Ledger columns", "Default columns for a new competition's ledger, comma separated (each competition saves its own)", Kind::Text),
    r("Data", "data.export_dir", "Export folder", "Where Export CSV writes (~ is your home folder)", Kind::Text),
];

pub fn row(key: &str) -> Option<&'static Row> {
    SCHEMA.iter().find(|r| r.key == key)
}

fn get_path<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(v, |v, k| v.get(k))
}

impl Settings {
    /// Load the file; a missing file gives the defaults and `first_run = true`. A broken file
    /// gives the defaults and the parse error (the file is left alone).
    pub fn load(path: &std::path::Path) -> (Settings, bool, Option<String>) {
        match std::fs::read_to_string(path) {
            Err(_) => (Settings::default(), true, None),
            Ok(t) => match Self::parse(&t) {
                Ok(s) => (s, false, None),
                Err(e) => (Settings::default(), false, Some(format!("{}: {e}", path.display()))),
            },
        }
    }

    pub fn parse(text: &str) -> Result<Settings, String> {
        let mut s: Settings = toml::from_str(text).map_err(|e| e.to_string())?;
        s.clamp();
        Ok(s)
    }

    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).unwrap_or_default();
        format!("# hk-app settings (docs/app-polish.md). Edited by the Settings screen; changes apply live.\n{body}")
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        crate::paths::write_atomic(path, self.to_toml().as_bytes())
    }

    fn clamp(&mut self) {
        let a = &mut self.appearance;
        // The defaults before the bundled fonts (they were written out with every save): move
        // them to the bundled Inter / JetBrains Mono. Any other family is the user's choice.
        if a.ui_font == "Noto Sans" {
            a.ui_font = crate::theme::UI_FONT.into();
        }
        if a.mono_font == "DejaVu Sans Mono" {
            a.mono_font = crate::theme::MONO_FONT.into();
        }
        a.zoom = a.zoom.clamp(80, 200);
        a.ui_size = a.ui_size.clamp(12, 24);
        a.mono_size = a.mono_size.clamp(10, 22);
        // Old views (transcript | overview | ledger) from before the competition tabs.
        if crate::app::CompTab::parse(&self.general.default_view).is_none() {
            self.general.default_view = "progress".into();
        }
        if self.unfocused_hz == 0 {
            self.unfocused_hz = 1;
        }
    }

    /// The value of a dotted key as display text.
    pub fn get(&self, key: &str) -> Option<String> {
        let v = serde_json::to_value(self).ok()?;
        match get_path(&v, key)? {
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        }
    }

    /// Set a dotted key from text, validated against the schema row.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let row = row(key).ok_or_else(|| format!("unknown setting {key}"))?;
        let new: Value = match row.kind {
            Kind::Choice(opts) => {
                if !opts.contains(&value) {
                    return Err(format!("{} must be one of {}", row.label, opts.join(", ")));
                }
                Value::String(value.into())
            }
            Kind::Bool => Value::Bool(matches!(value, "true" | "on" | "1" | "yes")),
            Kind::Int(lo, hi, _) => {
                let n: i64 = value.trim().trim_end_matches('%').parse().map_err(|_| format!("{} must be a number", row.label))?;
                if n < lo || n > hi {
                    return Err(format!("{} must be between {lo} and {hi}", row.label));
                }
                Value::from(n)
            }
            Kind::Color => {
                parse_hex(value).ok_or_else(|| format!("{} must look like #e17051", row.label))?;
                Value::String(value.trim().to_lowercase())
            }
            Kind::Text => {
                if value.trim().is_empty() {
                    return Err(format!("{} cannot be empty", row.label));
                }
                Value::String(value.trim().into())
            }
            Kind::Service => return Err("kept by the service".into()),
        };
        let mut v = serde_json::to_value(&*self).map_err(|e| e.to_string())?;
        let (parent, leaf) = key.rsplit_once('.').ok_or("bad key")?;
        let obj = parent.split('.').try_fold(&mut v, |v, k| v.get_mut(k)).and_then(|o| o.as_object_mut()).ok_or("bad key")?;
        obj.insert(leaf.into(), new);
        *self = serde_json::from_value(v).map_err(|e| e.to_string())?;
        self.clamp();
        Ok(())
    }

    pub fn zoom(&self) -> f32 {
        self.appearance.zoom as f32 / 100.0
    }

    /// Sidebar row pitch for the density (45 px by default, app-design.md).
    pub fn row_height(&self) -> f32 {
        match self.appearance.density.as_str() {
            "compact" => 36.0,
            "comfortable" => 52.0,
            _ => 44.0,
        }
    }

    pub fn transcript_column(&self) -> f32 {
        match self.appearance.transcript_width.as_str() {
            "narrow" => 720.0,
            "wide" => 1140.0,
            _ => 890.0,
        }
    }

    /// Zoom steps for Ctrl+= / Ctrl+-.
    pub fn zoom_step(&mut self, dir: i32) {
        const STEPS: &[u32] = &[80, 90, 100, 110, 125, 150, 175, 200];
        let z = self.appearance.zoom;
        self.appearance.zoom = match dir {
            0 => 100,
            d if d > 0 => STEPS.iter().copied().find(|s| *s > z).unwrap_or(200),
            _ => STEPS.iter().rev().copied().find(|s| *s < z).unwrap_or(80),
        };
    }
}

/// `#rrggbb` → (r, g, b).
pub fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip() {
        let s = Settings::default();
        let t = s.to_toml();
        assert_eq!(Settings::parse(&t).unwrap(), s);
        assert!(t.contains("[appearance]"));
    }

    #[test]
    fn old_general_keys_still_load() {
        // time_format is gone (it did nothing); the old views map to the Progress tab.
        let s = Settings::parse("[general]\ntime_format = \"absolute\"\ndefault_view = \"transcript\"\nclock = \"12h\"\n").unwrap();
        assert_eq!((s.general.default_view.as_str(), s.general.clock.as_str()), ("progress", "12h"));
        let s = Settings::parse("[general]\ndefault_view = \"live\"\n").unwrap();
        assert_eq!(crate::app::CompTab::parse(&s.general.default_view), Some(crate::app::CompTab::Live));
        assert!(row("general.time_format").is_none());
    }

    #[test]
    fn every_row_reads() {
        let s = Settings::default();
        for r in SCHEMA {
            if r.kind != Kind::Service {
                assert!(s.get(r.key).is_some(), "{}", r.key);
            }
            assert!(PAGES.contains(&r.page));
        }
        assert_eq!(s.get("appearance.zoom").as_deref(), Some("100"));
        assert_eq!(s.get("general.follow_tail").as_deref(), Some("true"));
    }

    #[test]
    fn set_validates() {
        let mut s = Settings::default();
        s.set("appearance.theme", "light").unwrap();
        assert_eq!(s.appearance.theme, "light");
        assert!(s.set("appearance.theme", "pink").is_err());
        s.set("appearance.zoom", "150").unwrap();
        assert_eq!(s.zoom(), 1.5);
        assert!(s.set("appearance.zoom", "500").is_err());
        assert!(s.set("appearance.accent", "red").is_err());
        s.set("appearance.accent", "#00AAFF").unwrap();
        assert_eq!(s.appearance.accent, "#00aaff");
        s.set("general.follow_tail", "false").unwrap();
        assert!(!s.general.follow_tail);
        assert!(s.set("service.quiet_hours", "x").is_err());
        assert!(s.set("service.notify_desktop", "off").is_err(), "kept by the service");
        assert!(s.set("nope.nope", "x").is_err());
    }

    #[test]
    fn partial_file_keeps_defaults() {
        let s = Settings::parse("[appearance]\nzoom = 999\n").unwrap();
        assert_eq!(s.appearance.zoom, 200, "clamped");
        assert_eq!(s.appearance.theme, "dark");
        assert_eq!(s.battery_fps_cap, 60);
    }

    #[test]
    fn zoom_steps() {
        let mut s = Settings::default();
        s.zoom_step(1);
        assert_eq!(s.appearance.zoom, 110);
        s.zoom_step(-1);
        s.zoom_step(-1);
        assert_eq!(s.appearance.zoom, 90);
        s.zoom_step(0);
        assert_eq!(s.appearance.zoom, 100);
        for _ in 0..20 {
            s.zoom_step(1);
        }
        assert_eq!(s.appearance.zoom, 200);
    }
}
