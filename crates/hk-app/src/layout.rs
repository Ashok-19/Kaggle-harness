//! `~/.local/state/hk/layout.json`: where you were. Window geometry, pane widths, the route,
//! per-competition view state, composer drafts, palette recents. Written by the backend with a
//! debounce ([`crate::persist`]) and read once at start, so the first frame is already right.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub width: f32,
    pub height: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub maximized: bool,
}

impl Default for Window {
    fn default() -> Self {
        Window { width: 1600.0, height: 960.0, x: None, y: None, maximized: false }
    }
}

/// Per competition: the last pane, the scroll position (only when not following), the ledger
/// view (columns, sort, filter; owned by the ledger screen).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompView {
    /// The side pane of older versions: read (and ignored) so old files load, never written.
    #[serde(skip_serializing)]
    pub pane: Option<String>,
    /// The tab last shown (`progress`, `ideas`, `live`, `more`). Plain text on purpose: an
    /// unknown value falls back to Progress instead of failing the whole file (which would
    /// lose the drafts with it).
    pub tab: Option<String>,
    /// The Progress tab's mode (`ledger`, `tree`, `objective`), leniently like `tab`.
    pub progress: Option<String>,
    /// Live's "Recent results" rail was open (before 0.1.30; read for nothing now).
    pub rail: bool,
    /// Live's run panel (usage, recent results) was closed: it is open by default.
    #[serde(default)]
    pub panel_closed: bool,
    /// The gap to the top 3 (or the target) when you last left it: the Overview's arrow.
    pub gap_seen: Option<f64>,
    /// Ideas & Plan's list filter (`queued`, `running`, `done`, `rejected`, `dead_ends`),
    /// leniently like `tab`.
    pub ideas_filter: Option<String>,
    /// (item index, offset in px) when the transcript was not following the tail.
    pub scroll: Option<(usize, f32)>,
    pub ledger: serde_json::Value,
    /// When you last left it (RFC 3339): the "since you last looked" divider goes before the
    /// first transcript item written after it.
    pub seen_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub window: Window,
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    /// The side pane of older versions: read so old files load, never written (side panes are
    /// competition tabs now).
    #[serde(skip_serializing)]
    pub right_pane: Option<String>,
    /// The route as text (`overview`, `inbox`, `comp:titanic`, ...).
    pub route: String,
    pub comps: BTreeMap<String, CompView>,
    /// Composer drafts by key (`idea:titanic`, `kickoff`, ...).
    pub drafts: BTreeMap<String, String>,
    /// Palette picks, most recent first (ids, at most 50).
    pub recent: Vec<String>,
    /// The setup wizard was finished or skipped.
    pub setup_done: bool,
    /// Collapsed sidebar groups.
    pub collapsed: Vec<String>,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            window: Window::default(),
            sidebar_visible: true,
            sidebar_width: 320.0,
            right_pane: None,
            route: "overview".into(),
            comps: BTreeMap::new(),
            drafts: BTreeMap::new(),
            recent: vec![],
            setup_done: false,
            collapsed: vec!["Archived".into()],
        }
    }
}

impl Layout {
    pub fn load(path: &std::path::Path) -> Layout {
        std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).map(Layout::clamped).unwrap_or_default()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    fn clamped(mut self) -> Layout {
        self.sidebar_width = self.sidebar_width.clamp(220.0, 520.0);
        self.window.width = self.window.width.clamp(800.0, 7680.0);
        self.window.height = self.window.height.clamp(560.0, 4320.0);
        self.recent.truncate(50);
        self
    }

    /// Record a palette pick (most recent first, no duplicates).
    pub fn touch_recent(&mut self, id: &str) {
        self.recent.retain(|r| r != id);
        self.recent.insert(0, id.to_string());
        self.recent.truncate(50);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_clamp() {
        let mut l = Layout::default();
        l.touch_recent("comp:titanic");
        l.touch_recent("action:pause");
        l.touch_recent("comp:titanic");
        assert_eq!(l.recent, vec!["comp:titanic", "action:pause"]);
        l.sidebar_width = 5000.0;
        let d = std::env::temp_dir().join(format!("hk-app-layout-{}", std::process::id()));
        let f = d.join("layout.json");
        crate::paths::write_atomic(&f, l.to_json().as_bytes()).unwrap();
        let back = Layout::load(&f);
        assert_eq!(back.sidebar_width, 520.0);
        assert_eq!(back.recent, l.recent);
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(Layout::load(std::path::Path::new("/nonexistent/x.json")), Layout::default());
    }

    #[test]
    fn unknown_tab_values_keep_the_rest_of_the_file() {
        let d = std::env::temp_dir().join(format!("hk-app-layout-tab-{}", std::process::id()));
        let f = d.join("layout.json");
        let text = r#"{"route": "comp:titanic", "right_pane": "ledger", "drafts": {"idea:titanic": "try knn"},
            "comps": {"titanic": {"pane": "map", "tab": "nonsense", "progress": "sideways", "rail": true, "ideas_filter": "upside-down"}}}"#;
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&f, text).unwrap();
        let l = Layout::load(&f);
        assert_eq!(l.drafts.get("idea:titanic").map(String::as_str), Some("try knn"), "drafts survive");
        let cv = &l.comps["titanic"];
        assert_eq!(crate::app::CompTab::parse(cv.tab.as_deref().unwrap()), None, "an unknown tab falls back");
        assert!(cv.rail);
        assert_eq!(cv.ideas_filter.as_deref().and_then(crate::screens::ideas_model::IdeaFilter::parse), None, "an unknown filter falls back to Queued");
        // The old per-competition pane is read but never written back.
        assert_eq!(cv.pane.as_deref(), Some("map"));
        assert!(!l.to_json().contains("\"pane\"") && !l.to_json().contains("right_pane"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
