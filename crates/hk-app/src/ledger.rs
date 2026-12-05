//! The ledger table's view model (docs/app-polish.md "Data"): which columns, in what order and
//! width, the sort, the quick filter and the preset filters, saved per competition in
//! `layout.json` (`comps.<slug>.ledger`). Pure and tested; the table widget only draws what
//! [`Table::visible`] returns.
//!
//! The app fetches the whole ledger once (`ledger.query`, every column) and filters and sorts
//! locally, so typing in the quick filter or clicking a header never waits on the socket and the
//! exported CSV is exactly the rows and columns on screen.

use hk_proto::LedgerRow;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Num,
    Bool,
    Time,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Col {
    pub key: &'static str,
    pub label: &'static str,
    pub width: f32,
    pub kind: Kind,
}

const fn c(key: &'static str, label: &'static str, width: f32, kind: Kind) -> Col {
    Col {
        key,
        label,
        width,
        kind,
    }
}

/// Every column the table can show: the protocol's [`hk_proto::LEDGER_COLUMNS`] plus `delta`
/// (the change against the champion, computed here).
pub const COLUMNS: &[Col] = &[
    c("exp", "Exp", 70.0, Kind::Text),
    c("ts", "Time", 104.0, Kind::Time),
    c("status", "Status", 96.0, Kind::Text),
    c("holdout", "Holdout", 78.0, Kind::Num),
    c("delta", "Δ champion", 92.0, Kind::Num),
    c("lb", "LB", 72.0, Kind::Num),
    c("family", "Family", 110.0, Kind::Text),
    c("idea", "Idea", 320.0, Kind::Text),
    c("parent", "Parent", 66.0, Kind::Text),
    c("runtime_s", "Runtime", 72.0, Kind::Num),
    c("cost_usd", "Cost", 64.0, Kind::Num),
    c("output_tokens", "Output tokens", 100.0, Kind::Num),
    c("audit", "Audit", 76.0, Kind::Text),
    c("champion", "Champion", 78.0, Kind::Bool),
    c("banked", "Banked", 66.0, Kind::Bool),
    c("spot_check", "Spot check", 82.0, Kind::Bool),
    c("debug_rounds", "Debug rounds", 96.0, Kind::Num),
    c("kernel_ref", "Kernel", 160.0, Kind::Text),
    c("failure", "Failure", 200.0, Kind::Text),
    c("notes", "Notes", 260.0, Kind::Text),
    c("commit", "Commit", 80.0, Kind::Text),
];

pub const DEFAULT_COLUMNS: &[&str] = &[
    "exp", "ts", "status", "holdout", "delta", "lb", "family", "idea",
];

pub const MIN_WIDTH: f32 = 36.0;
pub const MAX_WIDTH: f32 = 900.0;

pub fn col(key: &str) -> Option<&'static Col> {
    COLUMNS.iter().find(|c| c.key == key)
}

/// The preset filters (app-polish: champions, failed, 24 h, audit-flagged, family).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "preset", content = "value")]
pub enum Preset {
    #[default]
    All,
    Champions,
    Failed,
    Last24h,
    AuditFlagged,
    Family(String),
}

impl Preset {
    pub fn label(&self) -> String {
        match self {
            Preset::All => "All".into(),
            Preset::Champions => "Champions".into(),
            Preset::Failed => "Failed".into(),
            Preset::Last24h => "Last 24 h".into(),
            Preset::AuditFlagged => "Audit-flagged".into(),
            Preset::Family(f) => format!("Family: {f}"),
        }
    }
}

/// What is saved per competition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub columns: Vec<String>,
    /// Widths that differ from the column's default.
    pub widths: BTreeMap<String, f32>,
    /// (column, descending). None: newest first.
    pub sort: Option<(String, bool)>,
    pub filter: String,
    pub preset: Preset,
}

impl Default for View {
    fn default() -> Self {
        View {
            columns: DEFAULT_COLUMNS.iter().map(|s| s.to_string()).collect(),
            widths: BTreeMap::new(),
            sort: None,
            filter: String::new(),
            preset: Preset::All,
        }
    }
}

impl View {
    /// A view with the default columns from the settings (`data.ledger_columns`).
    pub fn with_columns(list: &str) -> View {
        let mut v = View::default();
        let cols: Vec<String> = list
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| col(s).is_some())
            .collect();
        if !cols.is_empty() {
            v.columns = cols;
        }
        v.normalise();
        v
    }

    /// From layout.json (anything unreadable gives `fallback`).
    pub fn from_json(v: &serde_json::Value, fallback: &View) -> View {
        if v.is_null() {
            return fallback.clone();
        }
        match serde_json::from_value::<View>(v.clone()) {
            Ok(mut x) => {
                x.normalise();
                x
            }
            Err(_) => fallback.clone(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }

    /// Unknown columns dropped, `exp` always first, widths clamped.
    pub fn normalise(&mut self) {
        let mut seen = std::collections::BTreeSet::new();
        self.columns
            .retain(|c| col(c).is_some() && seen.insert(c.clone()));
        self.columns.retain(|c| c != "exp");
        self.columns.insert(0, "exp".into());
        self.widths.retain(|k, _| col(k).is_some());
        for w in self.widths.values_mut() {
            *w = w.clamp(MIN_WIDTH, MAX_WIDTH);
        }
        if let Some((k, _)) = &self.sort {
            if col(k).is_none() {
                self.sort = None;
            }
        }
    }

    pub fn width(&self, key: &str) -> f32 {
        self.widths
            .get(key)
            .copied()
            .unwrap_or_else(|| col(key).map(|c| c.width).unwrap_or(80.0))
    }

    /// True when the user never resized this column (its width is the built-in default).
    pub fn default_width(&self, key: &str) -> bool {
        !self.widths.contains_key(key)
    }

    pub fn shown(&self, key: &str) -> bool {
        self.columns.iter().any(|c| c == key)
    }

    /// Show or hide a column (`exp` always stays).
    pub fn toggle(&mut self, key: &str) {
        if key == "exp" || col(key).is_none() {
            return;
        }
        if self.shown(key) {
            self.columns.retain(|c| c != key);
        } else {
            self.columns.push(key.into());
        }
    }

    /// Move a column left (-1) or right (+1); `exp` stays first.
    pub fn move_col(&mut self, key: &str, dir: i32) {
        let Some(i) = self.columns.iter().position(|c| c == key) else {
            return;
        };
        let j = i as i64 + dir as i64;
        if i == 0 || j < 1 || j as usize >= self.columns.len() {
            return;
        }
        self.columns.swap(i, j as usize);
    }

    pub fn resize(&mut self, key: &str, w: f32) {
        if col(key).is_some() {
            self.widths
                .insert(key.into(), w.clamp(MIN_WIDTH, MAX_WIDTH));
        }
    }

    /// Clicking a header: first descending for numbers and times (best/newest first in a
    /// max competition), ascending for text; clicking again flips; a third click on a
    /// flipped column goes back to the default order.
    pub fn click_sort(&mut self, key: &str) {
        let first_desc = matches!(
            col(key).map(|c| c.kind),
            Some(Kind::Num | Kind::Time | Kind::Bool)
        );
        self.sort = match &self.sort {
            Some((k, d)) if k == key && *d == first_desc => Some((key.into(), !first_desc)),
            Some((k, _)) if k == key => None,
            _ => Some((key.into(), first_desc)),
        };
    }

    /// The column at x (relative to the table's left edge), and whether x is on its right edge
    /// (a resize handle, ±4 px).
    pub fn hit_col(&self, x: f32) -> Option<(usize, bool)> {
        let mut left = 0.0;
        for (i, k) in self.columns.iter().enumerate() {
            let w = self.width(k);
            if x >= left && x < left + w + 4.0 {
                let edge = (x - (left + w)).abs() <= 4.0;
                if x < left + w - 4.0 || edge {
                    return Some((i, edge));
                }
            }
            left += w;
        }
        None
    }

    pub fn total_width(&self) -> f32 {
        self.columns.iter().map(|k| self.width(k)).sum()
    }
}

/// A fetched ledger, ready to filter: the rows plus a lowercase haystack per row.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub rows: Arc<Vec<LedgerRow>>,
    hay: Arc<Vec<String>>,
    pub direction: String,
    pub champion: Option<hk_proto::ChampionView>,
    pub rev: String,
    /// Families seen, most frequent first (for the family preset).
    pub families: Vec<String>,
}

fn opt_num(r: &LedgerRow, key: &str) -> Option<f64> {
    match key {
        "holdout" => r.holdout,
        "lb" => r.lb,
        "runtime_s" => r.runtime_s,
        "cost_usd" => r.cost_usd,
        "output_tokens" => r.output_tokens.map(|x| x as f64),
        "debug_rounds" => r.debug_rounds.map(|x| x as f64),
        _ => None,
    }
}

fn opt_bool(r: &LedgerRow, key: &str) -> Option<bool> {
    match key {
        "champion" => r.champion,
        "banked" => r.banked,
        "spot_check" => r.spot_check,
        _ => None,
    }
}

fn opt_text<'a>(r: &'a LedgerRow, key: &str) -> Option<&'a str> {
    match key {
        "exp" => Some(r.exp.as_str()),
        "ts" => r.ts.as_deref(),
        "idea" => r.idea.as_deref(),
        "parent" => r.parent.as_deref(),
        "status" => r.status.as_deref(),
        "kernel_ref" => r.kernel_ref.as_deref(),
        "failure" => r.failure.as_deref(),
        "notes" => r.notes.as_deref(),
        "family" => r.family.as_deref(),
        "audit" => r.audit.as_deref(),
        "commit" => r.commit.as_deref(),
        _ => None,
    }
}

/// Is the row a failure (anything but scored)?
pub fn is_failed(r: &LedgerRow) -> bool {
    !matches!(r.status.as_deref(), Some("scored") | None)
}

/// Did the auditor flag it (a verdict other than ok)?
pub fn is_flagged(r: &LedgerRow) -> bool {
    match r.audit.as_deref() {
        None | Some("") | Some("ok") | Some("pass") | Some("clean") => false,
        Some(_) => true,
    }
}

impl Table {
    pub fn new(page: hk_proto::LedgerPage) -> Table {
        let hay = page
            .rows
            .iter()
            .map(|r| {
                let mut s = String::with_capacity(
                    r.exp.len() + r.idea.as_ref().map_or(0, |x| x.len()) + 16,
                );
                for t in [
                    Some(r.exp.as_str()),
                    r.idea.as_deref(),
                    r.notes.as_deref(),
                    r.failure.as_deref(),
                    r.family.as_deref(),
                    r.status.as_deref(),
                    r.commit.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    s.push_str(&t.to_lowercase());
                    s.push('\u{1}');
                }
                s
            })
            .collect();
        let mut fam: BTreeMap<String, usize> = BTreeMap::new();
        for r in &page.rows {
            if let Some(f) = r.family.as_ref().filter(|f| !f.is_empty()) {
                *fam.entry(f.clone()).or_default() += 1;
            }
        }
        let mut families: Vec<(String, usize)> = fam.into_iter().collect();
        families.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Table {
            rows: Arc::new(page.rows),
            hay: Arc::new(hay),
            direction: page.direction,
            champion: page.champion,
            rev: page.rev,
            families: families.into_iter().map(|f| f.0).collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn find(&self, exp: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.exp == exp)
    }

    fn champ_score(&self) -> Option<f64> {
        self.champion.as_ref().map(|c| c.holdout)
    }

    /// The change against the champion, signed so that positive is better.
    pub fn gain(&self, r: &LedgerRow) -> Option<f64> {
        let (h, c) = (r.holdout?, self.champ_score()?);
        Some(if self.direction == "min" {
            c - h
        } else {
            h - c
        })
    }

    fn passes(&self, i: usize, v: &View, needle: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
        let r = &self.rows[i];
        let preset = match &v.preset {
            Preset::All => true,
            Preset::Champions => r.champion == Some(true),
            Preset::Failed => is_failed(r),
            Preset::AuditFlagged => is_flagged(r),
            Preset::Family(f) => r.family.as_deref() == Some(f.as_str()),
            Preset::Last24h => {
                r.ts.as_deref()
                    .and_then(crate::fmt::parse_ts)
                    .is_some_and(|t| (now - t).num_seconds() <= 86400)
            }
        };
        preset && (needle.is_empty() || self.hay[i].contains(needle))
    }

    /// Row indices after the preset, the quick filter and the sort.
    pub fn visible(&self, v: &View, now: chrono::DateTime<chrono::Utc>) -> Vec<u32> {
        let needle = v.filter.trim().to_lowercase();
        let mut idx: Vec<u32> = (0..self.rows.len())
            .filter(|&i| self.passes(i, v, &needle, now))
            .map(|i| i as u32)
            .collect();
        let rows = &self.rows;
        match &v.sort {
            None => idx.sort_by(|a, b| {
                let (ra, rb) = (&rows[*a as usize], &rows[*b as usize]);
                rb.ts.cmp(&ra.ts).then(rb.exp.cmp(&ra.exp))
            }),
            Some((key, desc)) => {
                let desc = *desc;
                let kind = col(key).map(|c| c.kind).unwrap_or(Kind::Text);
                let key = key.as_str();
                let ord = |a: &u32, b: &u32| -> std::cmp::Ordering {
                    use std::cmp::Ordering as O;
                    let (ra, rb) = (&rows[*a as usize], &rows[*b as usize]);
                    // Missing values sort last in both directions.
                    let o = match kind {
                        Kind::Num => {
                            let (x, y) = if key == "delta" {
                                (self.gain(ra), self.gain(rb))
                            } else {
                                (opt_num(ra, key), opt_num(rb, key))
                            };
                            match (x, y) {
                                (Some(x), Some(y)) => {
                                    let o = x.partial_cmp(&y).unwrap_or(O::Equal);
                                    if desc {
                                        o.reverse()
                                    } else {
                                        o
                                    }
                                }
                                (Some(_), None) => O::Less,
                                (None, Some(_)) => O::Greater,
                                (None, None) => O::Equal,
                            }
                        }
                        Kind::Bool => {
                            let (x, y) = (
                                opt_bool(ra, key).unwrap_or(false),
                                opt_bool(rb, key).unwrap_or(false),
                            );
                            if desc {
                                y.cmp(&x)
                            } else {
                                x.cmp(&y)
                            }
                        }
                        Kind::Text | Kind::Time => match (opt_text(ra, key), opt_text(rb, key)) {
                            (Some(x), Some(y)) => {
                                let o = if kind == Kind::Text {
                                    x.to_lowercase().cmp(&y.to_lowercase())
                                } else {
                                    x.cmp(y)
                                };
                                if desc {
                                    o.reverse()
                                } else {
                                    o
                                }
                            }
                            (Some(_), None) => O::Less,
                            (None, Some(_)) => O::Greater,
                            (None, None) => O::Equal,
                        },
                    };
                    o.then(rb.exp.cmp(&ra.exp))
                };
                idx.sort_by(ord);
            }
        }
        idx
    }

    /// A cell as display text (`prec`: the score precision setting).
    pub fn cell(
        &self,
        r: &LedgerRow,
        key: &str,
        prec: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> String {
        match key {
            "holdout" | "lb" => opt_num(r, key)
                .map(|v| crate::fmt::score(v, prec))
                .unwrap_or_else(|| "—".into()),
            "delta" => match (r.holdout, self.champ_score()) {
                (Some(h), Some(c)) if r.champion != Some(true) || h != c => {
                    crate::fmt::delta(h, c, prec)
                }
                (Some(_), Some(_)) => "Champion".into(),
                _ => "—".into(),
            },
            "runtime_s" => r
                .runtime_s
                .map(|s| crate::fmt::span(s.round() as i64))
                .unwrap_or_else(|| "—".into()),
            "cost_usd" => r
                .cost_usd
                .map(|c| format!("${c:.3}"))
                .unwrap_or_else(|| "—".into()),
            "output_tokens" => r
                .output_tokens
                .map(|t| {
                    if t >= 10_000 {
                        format!("{:.1}k", t as f64 / 1000.0)
                    } else {
                        t.to_string()
                    }
                })
                .unwrap_or_else(|| "—".into()),
            "debug_rounds" => r
                .debug_rounds
                .map(|x| x.to_string())
                .unwrap_or_else(|| "—".into()),
            "champion" | "banked" | "spot_check" => match opt_bool(r, key) {
                Some(true) => "Yes".into(),
                Some(false) => "No".into(),
                None => "—".into(),
            },
            "ts" => {
                r.ts.as_deref()
                    .map(|t| short_time(t, now))
                    .unwrap_or_else(|| "—".into())
            }
            "commit" => r
                .commit
                .as_deref()
                .map(|c| c.chars().take(8).collect())
                .unwrap_or_else(|| "—".into()),
            // Status and audit verdicts as words in sentence case.
            "status" | "audit" => opt_text(r, key)
                .filter(|t| !t.is_empty())
                .map(crate::fmt::cap)
                .unwrap_or_else(|| "—".into()),
            "idea" | "notes" | "failure" => opt_text(r, key)
                .map(|t| one_line(t, 240))
                .unwrap_or_default(),
            k => opt_text(r, k)
                .map(String::from)
                .unwrap_or_else(|| "—".into()),
        }
    }

    /// A cell at full precision, for copy and export.
    pub fn raw(&self, r: &LedgerRow, key: &str) -> String {
        match key {
            "delta" => self.gain(r).map(|g| format!("{g}")).unwrap_or_default(),
            k if col(k).map(|c| c.kind) == Some(Kind::Num) => {
                opt_num(r, k).map(|v| format!("{v}")).unwrap_or_default()
            }
            k if col(k).map(|c| c.kind) == Some(Kind::Bool) => {
                opt_bool(r, k).map(|b| b.to_string()).unwrap_or_default()
            }
            k => opt_text(r, k).unwrap_or_default().to_string(),
        }
    }

    /// One row as TSV in the view's columns (tabs and newlines in cells become spaces).
    pub fn tsv_row(&self, i: usize, v: &View) -> String {
        let r = &self.rows[i];
        v.columns
            .iter()
            .map(|k| self.raw(r, k).replace(['\t', '\n', '\r'], " "))
            .collect::<Vec<_>>()
            .join("\t")
    }

    /// Header + rows as TSV.
    pub fn tsv(&self, idx: &[u32], v: &View) -> String {
        let mut s = v.columns.join("\t");
        s.push('\n');
        for i in idx {
            s.push_str(&self.tsv_row(*i as usize, v));
            s.push('\n');
        }
        s
    }

    /// Header + rows as RFC 4180 CSV (quoted when needed; CRLF line ends are not required by
    /// pandas or spreadsheets, so `\n`).
    pub fn csv(&self, idx: &[u32], v: &View) -> String {
        fn q(s: &str) -> String {
            if s.contains([',', '"', '\n', '\r']) || s.starts_with(' ') || s.ends_with(' ') {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        }
        let mut out = v.columns.iter().map(|k| q(k)).collect::<Vec<_>>().join(",");
        out.push('\n');
        for i in idx {
            let r = &self.rows[*i as usize];
            out.push_str(
                &v.columns
                    .iter()
                    .map(|k| q(&self.raw(r, k)))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            out.push('\n');
        }
        out
    }

    /// "E-142 · lgbm+te · 0.81234" (app-polish detail 4: Ctrl+C on a row).
    pub fn short_line(&self, i: usize) -> String {
        let r = &self.rows[i];
        let mut parts = vec![r.exp.clone()];
        if let Some(f) = r.family.as_ref().filter(|f| !f.is_empty()) {
            parts.push(f.clone());
        } else if let Some(idea) = &r.idea {
            parts.push(one_line(idea, 48));
        }
        match r.holdout {
            Some(h) => parts.push(format!("{h}")),
            None => parts.push(r.status.clone().unwrap_or_default()),
        }
        parts.join(" · ")
    }
}

/// The first line of `t`, at most `n` characters.
pub fn one_line(t: &str, n: usize) -> String {
    let line = t.lines().next().unwrap_or("").trim();
    if line.chars().count() > n {
        let mut s: String = line.chars().take(n.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        line.to_string()
    }
}

/// "14:02" today, "Mon 14:02" this week, "28 Nov" before.
pub fn short_time(ts: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    let Some(t) = crate::fmt::parse_ts(ts) else {
        return ts.chars().take(16).collect();
    };
    let l = t.with_timezone(&chrono::Local);
    let n = now.with_timezone(&chrono::Local);
    if l.date_naive() == n.date_naive() {
        l.format("%H:%M").to_string()
    } else if (n - l).num_days() < 6 && l <= n {
        l.format("%a %H:%M").to_string()
    } else {
        l.format("%-d %b %H:%M").to_string()
    }
}

/// The file name for an export: `<slug>-ledger-<yyyymmdd-hhmm>.csv`.
pub fn export_name(slug: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    format!(
        "{slug}-ledger-{}.csv",
        now.with_timezone(&chrono::Local).format("%Y%m%d-%H%M")
    )
}

/// `~/x` → `$HOME/x`.
pub fn expand_home(p: &str) -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/tmp".into());
    match p.trim() {
        "" | "~" => home,
        s if s.starts_with("~/") => home.join(&s[2..]),
        s => std::path::PathBuf::from(s),
    }
}

/// A synthetic ledger of `n` rows (the scroll bench and tests).
pub fn synthetic(n: usize) -> hk_proto::LedgerPage {
    let base = chrono::Utc::now() - chrono::Duration::hours(n as i64 / 4 + 1);
    let fams = [
        "gbdt/lgbm",
        "gbdt/xgb",
        "linear/ridge",
        "nn/mlp",
        "rules/wcg",
        "knn",
    ];
    let statuses = [
        "scored",
        "scored",
        "scored",
        "scored",
        "lint_failed",
        "smoke_failed",
        "scored",
        "timeout",
    ];
    let mut best = 0.70f64;
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let st = statuses[(i * 7 + i / 3) % statuses.len()];
        let noise = (((i as f64) * 12.9898).sin() * 43758.5453).fract().abs();
        let h = (0.70
            + 0.12 * (1.0 - (-(i as f64) / (n as f64 / 3.0 + 1.0)).exp())
            + (noise - 0.5) * 0.03)
            .min(0.95);
        let scored = st == "scored";
        let champ = scored && h > best;
        if champ {
            best = h;
        }
        rows.push(LedgerRow {
            exp: format!("e{:04}", i + 1),
            ts: Some(
                (base + chrono::Duration::minutes(i as i64 * 15))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            ),
            idea: Some(format!(
                "Idea {i}: {} with {} folds and target encoding on cabin deck × fare bucket",
                fams[i % fams.len()],
                3 + i % 7
            )),
            parent: (i > 0).then(|| format!("e{:04}", i)),
            status: Some(st.into()),
            holdout: scored.then_some(h),
            lb: (scored && i % 17 == 0).then_some(h - 0.02 - noise * 0.02),
            runtime_s: Some(30.0 + (i % 50) as f64 * 7.0),
            family: Some(fams[(i / 2) % fams.len()].into()),
            cost_usd: Some(0.02 + (i % 9) as f64 * 0.011),
            output_tokens: Some(1500 + (i % 40) as u64 * 97),
            champion: Some(champ),
            banked: Some(scored),
            audit: (i % 23 == 0).then(|| {
                if i % 46 == 0 {
                    "suspect".to_string()
                } else {
                    "ok".to_string()
                }
            }),
            ..Default::default()
        });
    }
    hk_proto::LedgerPage {
        total: rows.len(),
        columns: vec![],
        direction: "max".into(),
        champion: rows
            .iter()
            .rev()
            .find(|r| r.champion == Some(true))
            .map(|r| hk_proto::ChampionView {
                exp: r.exp.clone(),
                holdout: r.holdout.unwrap_or_default(),
                lb: r.lb,
            }),
        rev: "synthetic".into(),
        next_cursor: None,
        rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn row(exp: &str, ts: &str, status: &str, h: Option<f64>, fam: Option<&str>) -> LedgerRow {
        LedgerRow {
            exp: exp.into(),
            ts: Some(ts.into()),
            status: Some(status.into()),
            holdout: h,
            family: fam.map(String::from),
            idea: Some(format!("idea for {exp}")),
            ..Default::default()
        }
    }

    fn table() -> Table {
        let mut rows = vec![
            row(
                "e0001",
                "2026-11-28T05:00:00Z",
                "scored",
                Some(0.79),
                Some("gbdt"),
            ),
            row("e0002", "2026-11-28T06:00:00Z", "lint_failed", None, None),
            row(
                "e0003",
                "2026-11-28T07:00:00Z",
                "scored",
                Some(0.84),
                Some("rules"),
            ),
            row(
                "e0004",
                "2026-11-29T01:00:00Z",
                "scored",
                Some(0.81),
                Some("gbdt"),
            ),
        ];
        rows[2].champion = Some(true);
        rows[3].audit = Some("suspect".into());
        rows[0].idea = Some("Target encoding, with \"quotes\"\nsecond line".into());
        Table::new(hk_proto::LedgerPage {
            rows,
            total: 4,
            direction: "max".into(),
            champion: Some(hk_proto::ChampionView {
                exp: "e0003".into(),
                holdout: 0.84,
                lb: None,
            }),
            ..Default::default()
        })
    }

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 29, 6, 30, 0).unwrap()
    }

    fn exps(t: &Table, idx: &[u32]) -> Vec<String> {
        idx.iter()
            .map(|i| t.rows[*i as usize].exp.clone())
            .collect()
    }

    #[test]
    fn default_order_is_newest_first() {
        let t = table();
        assert_eq!(
            exps(&t, &t.visible(&View::default(), now())),
            ["e0004", "e0003", "e0002", "e0001"]
        );
    }

    #[test]
    fn presets_and_quick_filter() {
        let t = table();
        let mut v = View::default();
        v.preset = Preset::Champions;
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0003"]);
        v.preset = Preset::Failed;
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0002"]);
        v.preset = Preset::AuditFlagged;
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0004"]);
        v.preset = Preset::Last24h;
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0004", "e0003"]);
        v.preset = Preset::Family("gbdt".into());
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0004", "e0001"]);
        // The quick filter is case-insensitive over exp, idea, notes, failure, family.
        v.preset = Preset::All;
        v.filter = "  TARGET ".into();
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0001"]);
        v.filter = "rules".into();
        assert_eq!(exps(&t, &t.visible(&v, now())), ["e0003"]);
        v.filter = "nothing-matches".into();
        assert!(t.visible(&v, now()).is_empty());
        assert_eq!(t.families, ["gbdt", "rules"]);
    }

    #[test]
    fn sorting_missing_last_and_header_clicks() {
        let t = table();
        let mut v = View::default();
        v.click_sort("holdout");
        assert_eq!(v.sort, Some(("holdout".into(), true)));
        assert_eq!(
            exps(&t, &t.visible(&v, now())),
            ["e0003", "e0004", "e0001", "e0002"]
        );
        v.click_sort("holdout");
        assert_eq!(v.sort, Some(("holdout".into(), false)));
        // Ascending still puts the row without a score last.
        assert_eq!(
            exps(&t, &t.visible(&v, now())),
            ["e0001", "e0004", "e0003", "e0002"]
        );
        v.click_sort("holdout");
        assert_eq!(v.sort, None);
        v.click_sort("status");
        assert_eq!(v.sort, Some(("status".into(), false)));
        assert_eq!(exps(&t, &t.visible(&v, now()))[0], "e0002");
        // Δ champion sorts by gain (direction-aware).
        v.sort = Some(("delta".into(), true));
        assert_eq!(
            exps(&t, &t.visible(&v, now()))[..3],
            ["e0003", "e0004", "e0001"]
        );
        let mut tmin = table();
        tmin.direction = "min".into();
        assert_eq!(
            exps(&tmin, &tmin.visible(&v, now()))[..3],
            ["e0001", "e0004", "e0003"]
        );
    }

    #[test]
    fn columns_choose_reorder_resize_and_persist() {
        let mut v = View::with_columns("holdout, bogus, idea");
        assert_eq!(v.columns, ["exp", "holdout", "idea"]);
        v.toggle("lb");
        v.toggle("exp");
        assert_eq!(v.columns, ["exp", "holdout", "idea", "lb"]);
        v.move_col("lb", -1);
        assert_eq!(v.columns, ["exp", "holdout", "lb", "idea"]);
        v.move_col("holdout", -1);
        assert_eq!(v.columns[..2], ["exp", "holdout"], "exp stays first");
        v.resize("idea", 5000.0);
        assert_eq!(v.width("idea"), MAX_WIDTH);
        v.resize("lb", 1.0);
        assert_eq!(v.width("lb"), MIN_WIDTH);
        v.toggle("idea");
        assert!(!v.shown("idea"));
        let back = View::from_json(&v.to_json(), &View::default());
        assert_eq!(back, v);
        assert_eq!(
            View::from_json(&serde_json::Value::Null, &View::default()),
            View::default()
        );
        assert_eq!(
            View::from_json(&serde_json::json!({"columns": "garbage"}), &View::default()),
            View::default()
        );
        let mut p = View::default();
        p.preset = Preset::Family("gbdt".into());
        assert_eq!(
            View::from_json(&p.to_json(), &View::default()).preset,
            Preset::Family("gbdt".into())
        );
    }

    #[test]
    fn header_hit_testing() {
        let mut v = View::default();
        v.columns = vec!["exp".into(), "holdout".into()];
        // exp is 70 wide, holdout 78.
        assert_eq!(v.hit_col(10.0), Some((0, false)));
        assert_eq!(v.hit_col(70.0), Some((0, true)));
        assert_eq!(v.hit_col(100.0), Some((1, false)));
        assert_eq!(v.hit_col(147.0), Some((1, true)));
        assert_eq!(v.hit_col(400.0), None);
    }

    #[test]
    fn copy_and_export() {
        let t = table();
        let mut v = View::default();
        v.columns = vec![
            "exp".into(),
            "holdout".into(),
            "idea".into(),
            "delta".into(),
        ];
        let idx = t.visible(&v, now());
        let tsv = t.tsv(&idx, &v);
        let lines: Vec<&str> = tsv.lines().collect();
        assert_eq!(lines[0], "exp\tholdout\tidea\tdelta");
        assert_eq!(lines.len(), 5);
        assert!(lines[4].starts_with("e0001\t0.79\tTarget encoding, with \"quotes\" second line\t"));
        let csv = t.csv(&idx, &v);
        assert!(csv.starts_with("exp,holdout,idea,delta\n"));
        assert!(
            csv.contains("\"Target encoding, with \"\"quotes\"\"\nsecond line\""),
            "{csv}"
        );
        assert!(csv.lines().any(|l| l == "e0002,,idea for e0002,"));
        assert_eq!(t.short_line(0), "e0001 · gbdt · 0.79");
        assert_eq!(t.short_line(1), "e0002 · idea for e0002 · lint_failed");
        assert!(export_name("titanic", now()).starts_with("titanic-ledger-2026112"));
    }

    #[test]
    fn cells_format() {
        let t = table();
        assert_eq!(t.cell(&t.rows[0], "holdout", "4", now()), "0.7900");
        assert_eq!(t.cell(&t.rows[0], "delta", "4", now()), "−0.0500");
        assert_eq!(t.cell(&t.rows[2], "delta", "4", now()), "Champion");
        assert_eq!(t.cell(&t.rows[1], "holdout", "4", now()), "—");
        assert_eq!(
            t.cell(&t.rows[0], "idea", "4", now()),
            "Target encoding, with \"quotes\""
        );
        assert_eq!(one_line("abcdef", 4), "abc…");
    }

    #[test]
    fn ten_thousand_rows_filter_fast() {
        let t = Table::new(synthetic(10_000));
        let mut v = View::default();
        let t0 = std::time::Instant::now();
        v.filter = "xgb".into();
        let n = t.visible(&v, Utc::now()).len();
        v.sort = Some(("holdout".into(), true));
        let m = t.visible(&v, Utc::now()).len();
        assert!(n > 0 && m == n);
        // Generous for debug builds; release is a few ms.
        assert!(t0.elapsed().as_millis() < 1500, "{:?}", t0.elapsed());
    }
}
