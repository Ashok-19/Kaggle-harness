//! Key bindings: the default keymap, `~/.config/hk/keymap.toml` overrides, chords (`g o`) and
//! conflict detection (docs/app-polish.md, "Navigation").
//!
//! A binding is a sequence of combos (`ctrl+k`, `g o`). Two bindings conflict when they are
//! equal or one is a prefix of the other (the shorter one would fire before the longer one can
//! be typed). A user binding that conflicts is refused: the action keeps its default, and the
//! conflict is listed on the Keyboard settings page.
//!
//! ```toml
//! [bindings]
//! "palette.open" = ["ctrl+k"]
//! "nav.inbox" = "ctrl+i"
//! "transcript.find" = []      # unbound
//! ```

use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a chord prefix waits for its next key.
pub const CHORD_TIMEOUT: Duration = Duration::from_millis(1200);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

impl Mods {
    pub fn any_command(&self) -> bool {
        self.ctrl || self.alt || self.logo
    }
}

/// One key with modifiers. `key` is lower case: a character (`k`, `.`, `?`, `+`) or a name
/// (`left`, `enter`, `escape`, `f8`, `pageup`, `space`, `tab`, `backspace`, `delete`, `home`,
/// `end`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Combo {
    pub mods: Mods,
    pub key: String,
}

pub type Seq = Vec<Combo>;

const NAMED: &[&str] = &[
    "left", "right", "up", "down", "enter", "escape", "tab", "space", "backspace", "delete", "home", "end", "pageup", "pagedown", "insert", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
];

impl Combo {
    pub fn new(mods: Mods, key: &str) -> Combo {
        Combo { mods, key: key.to_lowercase() }
    }

    pub fn plain(key: &str) -> Combo {
        Combo::new(Mods::default(), key)
    }

    /// `ctrl+shift+.`, `alt+left`, `?`, `ctrl+plus`.
    pub fn parse(s: &str) -> Result<Combo, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("empty key".into());
        }
        let mut mods = Mods::default();
        let parts: Vec<&str> = if s == "+" { vec!["+"] } else { s.split('+').collect() };
        let (last, init) = parts.split_last().ok_or("empty key")?;
        for m in init {
            match m.trim().to_lowercase().as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "alt" => mods.alt = true,
                "shift" => mods.shift = true,
                "super" | "logo" | "meta" | "cmd" => mods.logo = true,
                "" => return Err(format!("bad key '{s}' (write plus for +)")),
                o => return Err(format!("unknown modifier '{o}' in '{s}'")),
            }
        }
        let key = match last.trim().to_lowercase().as_str() {
            "plus" => "+".to_string(),
            "minus" => "-".to_string(),
            "esc" => "escape".to_string(),
            "return" => "enter".to_string(),
            "pgup" => "pageup".to_string(),
            "pgdown" | "pgdn" => "pagedown".to_string(),
            k if k.chars().count() == 1 || NAMED.contains(&k) => k.to_string(),
            k => return Err(format!("unknown key '{k}' in '{s}'")),
        };
        Ok(Combo { mods, key })
    }

    /// For tooltips and menus: `Ctrl+Shift+.`, `G O` style is done by [`seq_label`].
    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.mods.ctrl {
            s.push_str("Ctrl+");
        }
        if self.mods.alt {
            s.push_str("Alt+");
        }
        if self.mods.shift {
            s.push_str("Shift+");
        }
        if self.mods.logo {
            s.push_str("Super+");
        }
        let k = match self.key.as_str() {
            "left" => "←".to_string(),
            "right" => "→".to_string(),
            "up" => "↑".to_string(),
            "down" => "↓".to_string(),
            "escape" => "Esc".to_string(),
            "pageup" => "PgUp".to_string(),
            "pagedown" => "PgDn".to_string(),
            k if k.len() > 1 => {
                let mut c = k.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }
            k => k.to_uppercase(),
        };
        s.push_str(&k);
        s
    }

    /// The combos a key press can match. A shifted symbol matches both `shift+/` and `?`, so
    /// `?` and `ctrl+shift+.` work whatever the layout reports.
    pub fn candidates(mods: Mods, base: &str, shifted: Option<&str>) -> Vec<Combo> {
        let mut v = vec![Combo::new(mods, base)];
        if let Some(t) = shifted {
            let t = t.to_lowercase();
            if mods.shift && t != base.to_lowercase() && t.chars().count() == 1 && !t.chars().all(|c| c.is_alphabetic()) {
                v.push(Combo { mods: Mods { shift: false, ..mods }, key: t });
            }
        }
        v
    }
}

pub fn parse_seq(s: &str) -> Result<Seq, String> {
    let v: Result<Seq, String> = s.split_whitespace().map(Combo::parse).collect();
    let v = v?;
    if v.is_empty() {
        return Err("empty binding".into());
    }
    Ok(v)
}

pub fn seq_label(s: &Seq) -> String {
    s.iter().map(|c| c.label()).collect::<Vec<_>>().join(" ")
}

/// Every bindable action: id, label, group (the cheat sheet's sections).
pub const ACTIONS: &[(&str, &str, &str)] = &[
    ("palette.open", "Command palette", "Navigation"),
    ("goto.experiment", "Go to experiment", "Navigation"),
    ("nav.back", "Back", "Navigation"),
    ("nav.forward", "Forward", "Navigation"),
    ("nav.overview", "Overview", "Navigation"),
    ("nav.inbox", "Needs you", "Navigation"),
    ("nav.ideas", "Ideas & Plan", "Navigation"),
    ("nav.compute", "Activity (live usage)", "Navigation"),
    ("settings.compute", "Compute limits and schedules", "Navigation"),
    ("nav.settings", "Settings", "Navigation"),
    ("nav.ledger", "Progress: ledger and chart", "Navigation"),
    ("progress.tree", "Progress: trajectories", "Navigation"),
    ("comp.tab.live", "Live", "Navigation"),
    ("comp.tab.more", "More: jobs and records", "Navigation"),
    ("comp.tab.next", "Next competition tab", "Navigation"),
    ("comp.tab.prev", "Previous competition tab", "Navigation"),
    ("focus.region", "Next region", "Navigation"),
    ("records.open", "More: records and digest", "Navigation"),
    ("ledger.export", "Export the ledger view as CSV", "Results"),
    ("inspect.prompt", "Inspect the experimenter's prompt", "Results"),
    ("comp.1", "Competition 1", "Competitions"),
    ("comp.2", "Competition 2", "Competitions"),
    ("comp.3", "Competition 3", "Competitions"),
    ("comp.4", "Competition 4", "Competitions"),
    ("comp.5", "Competition 5", "Competitions"),
    ("comp.6", "Competition 6", "Competitions"),
    ("comp.7", "Competition 7", "Competitions"),
    ("comp.8", "Competition 8", "Competitions"),
    ("comp.9", "Competition 9", "Competitions"),
    ("comp.pause", "Pause or resume this competition", "Competitions"),
    ("pause.all", "Pause all", "Competitions"),
    ("comp.move_up", "Move competition up", "Competitions"),
    ("comp.move_down", "Move competition down", "Competitions"),
    ("comp.rename", "Rename competition", "Competitions"),
    ("list.next", "Next item", "Lists"),
    ("list.prev", "Previous item", "Lists"),
    ("list.open", "Open item", "Lists"),
    ("list.first", "First item", "Lists"),
    ("list.last", "Last item", "Lists"),
    ("list.page_down", "Page down", "Lists"),
    ("list.page_up", "Page up", "Lists"),
    ("sidebar.toggle", "Show or hide the sidebar", "Layout"),
    ("pane.expand", "Widen the experiment drawer", "Layout"),
    ("pane.close", "Close the drawer or the Activity sheet", "Layout"),
    ("zoom.in", "Zoom in", "Layout"),
    ("zoom.out", "Zoom out", "Layout"),
    ("zoom.reset", "Reset zoom", "Layout"),
    ("transcript.find", "Find in transcript", "Transcript"),
    ("transcript.next", "Next experiment, gate or error", "Transcript"),
    ("undo", "Undo the last action", "Safety"),
    ("help.keys", "Keyboard shortcuts", "Help"),
];

pub fn action_label(id: &str) -> &'static str {
    ACTIONS.iter().find(|a| a.0 == id).map(|a| a.1).unwrap_or("?")
}

/// Defaults added with the competition tabs (docs/ui-ia-plan.md §R.2 #13). They yield to the
/// user's own bindings: one that conflicts with a user binding is dropped, so an existing
/// keymap.toml that already uses, say, `g t` keeps working unchanged.
pub const SOFT: &[(&str, &str)] = &[
    ("nav.inbox", "g n"),
    ("nav.ledger", "g p"),
    ("progress.tree", "g t"),
    ("comp.tab.live", "g l"),
    ("comp.tab.more", "g m"),
    ("comp.tab.next", "ctrl+tab"),
    ("comp.tab.prev", "ctrl+shift+tab"),
];

fn is_soft(seq: &Seq, action: &str) -> bool {
    SOFT.iter().any(|(a, k)| *a == action && parse_seq(k).ok().as_ref() == Some(seq))
}

fn defaults(preset: &str) -> Vec<(&'static str, &'static str)> {
    let mut v = vec![
        ("palette.open", "ctrl+k"),
        ("focus.region", "f6"),
        ("goto.experiment", "ctrl+g"),
        ("nav.back", "alt+left"),
        ("nav.forward", "alt+right"),
        ("nav.overview", "g o"),
        ("nav.inbox", "ctrl+i"),
        ("nav.inbox", "g i"),
        ("nav.ideas", "g d"),
        ("nav.compute", "g c"),
        ("nav.settings", "ctrl+,"),
        ("nav.settings", "g s"),
        ("nav.ledger", "ctrl+l"),
        ("comp.1", "ctrl+1"),
        ("comp.2", "ctrl+2"),
        ("comp.3", "ctrl+3"),
        ("comp.4", "ctrl+4"),
        ("comp.5", "ctrl+5"),
        ("comp.6", "ctrl+6"),
        ("comp.7", "ctrl+7"),
        ("comp.8", "ctrl+8"),
        ("comp.9", "ctrl+9"),
        ("comp.pause", "ctrl+."),
        ("pause.all", "ctrl+shift+."),
        ("comp.move_up", "alt+up"),
        ("comp.move_down", "alt+down"),
        ("comp.rename", "f2"),
        ("list.next", "j"),
        ("list.next", "down"),
        ("list.prev", "k"),
        ("list.prev", "up"),
        ("list.open", "enter"),
        ("sidebar.toggle", "ctrl+b"),
        ("pane.expand", "ctrl+shift+e"),
        ("pane.close", "ctrl+w"),
        ("zoom.in", "ctrl+="),
        ("zoom.in", "ctrl+plus"),
        ("zoom.in", "ctrl+shift+="),
        ("zoom.out", "ctrl+-"),
        ("zoom.reset", "ctrl+0"),
        ("transcript.find", "ctrl+f"),
        ("transcript.next", "f8"),
        ("undo", "ctrl+z"),
        ("help.keys", "?"),
        ("help.keys", "f1"),
    ];
    v.extend(SOFT.iter().copied());
    if preset == "vim-lists" {
        v.extend([("list.first", "g g"), ("list.last", "shift+g"), ("list.page_down", "ctrl+d"), ("list.page_up", "ctrl+u")]);
    }
    v
}

#[derive(Deserialize, Default)]
struct File {
    #[serde(default)]
    bindings: BTreeMap<String, OneOrMany>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Clone, Debug, Default)]
pub struct Keymap {
    /// (sequence, action), in priority order.
    pub bindings: Vec<(Seq, String)>,
    /// Problems found while loading (unknown actions, bad keys, refused conflicts).
    pub problems: Vec<String>,
}

pub enum Feed {
    Action(String),
    /// A chord prefix: wait for the next key.
    Pending,
    None,
}

/// The chord typed so far (kept by the app between key presses).
#[derive(Clone, Debug, Default)]
pub struct Chord {
    pub keys: Seq,
    pub at: Option<Instant>,
}

fn conflicts(a: &Seq, b: &Seq) -> bool {
    let n = a.len().min(b.len());
    a[..n] == b[..n]
}

impl Keymap {
    pub fn defaults(preset: &str) -> Keymap {
        let bindings = defaults(preset).into_iter().map(|(a, k)| (parse_seq(k).expect("default binding parses"), a.to_string())).collect();
        Keymap { bindings, problems: vec![] }
    }

    /// The defaults for `preset` with the user's file applied.
    pub fn load(preset: &str, text: Option<&str>) -> Keymap {
        let mut km = Keymap::defaults(preset);
        let Some(text) = text else { return km };
        let file: File = match toml::from_str(text) {
            Ok(f) => f,
            Err(e) => {
                km.problems.push(format!("keymap.toml: {e}"));
                return km;
            }
        };
        // Parse every user entry first, so the result does not depend on the file's order.
        let mut user: BTreeMap<String, Vec<Seq>> = BTreeMap::new();
        for (action, keys) in file.bindings {
            if !ACTIONS.iter().any(|a| a.0 == action) {
                km.problems.push(format!("unknown action '{action}'"));
                continue;
            }
            let keys = match keys {
                OneOrMany::One(s) => vec![s],
                OneOrMany::Many(v) => v,
            };
            let parsed: Result<Vec<Seq>, String> = keys.iter().map(|k| parse_seq(k)).collect();
            match parsed {
                Ok(seqs) => {
                    let overlap = seqs.iter().enumerate().any(|(i, a)| seqs[i + 1..].iter().any(|b| a != b && conflicts(a, b)));
                    if overlap {
                        km.problems.push(format!("{action}: its own bindings overlap; kept the default"));
                    } else {
                        user.insert(action, seqs);
                    }
                }
                Err(e) => km.problems.push(format!("{action}: {e}")),
            }
        }
        let defaults = km.bindings.clone();
        let build = |user: &BTreeMap<String, Vec<Seq>>| -> Vec<(Seq, String)> {
            let mut b: Vec<(Seq, String)> = defaults
                .iter()
                .filter(|(_, a)| !user.contains_key(a))
                // A soft default gives way to any user binding it would shadow or be shadowed by.
                .filter(|(sq, a)| !(is_soft(sq, a) && user.values().flatten().any(|u| conflicts(u, sq))))
                .cloned()
                .collect();
            for (a, seqs) in user {
                b.extend(seqs.iter().map(|s| (s.clone(), a.clone())));
            }
            b
        };
        // Refuse user actions that conflict, until none do (defaults never conflict).
        loop {
            let b = build(&user);
            let mut refuse: Option<(String, String)> = None;
            'outer: for (i, (sa, aa)) in b.iter().enumerate() {
                for (sb, ab) in &b[i + 1..] {
                    if aa != ab && conflicts(sa, sb) {
                        let culprit = if user.contains_key(aa) { aa } else { ab };
                        let other = if culprit == aa { (sb, ab) } else { (sa, aa) };
                        let mine = if culprit == aa { sa } else { sb };
                        refuse = Some((culprit.clone(), format!("{culprit}: {} conflicts with {} ({}); kept the default", seq_label(mine), seq_label(other.0), other.1)));
                        break 'outer;
                    }
                }
            }
            match refuse {
                Some((a, why)) => {
                    user.remove(&a);
                    km.problems.push(why);
                }
                None => {
                    km.bindings = b;
                    break;
                }
            }
        }
        km
    }

    /// Pairs of bindings that conflict (should be empty for the defaults).
    pub fn conflicts(&self) -> Vec<String> {
        let mut v = vec![];
        for (i, (a, aa)) in self.bindings.iter().enumerate() {
            for (b, ba) in &self.bindings[i + 1..] {
                if aa != ba && conflicts(a, b) {
                    v.push(format!("{} ({aa}) vs {} ({ba})", seq_label(a), seq_label(b)));
                }
            }
        }
        v
    }

    pub fn keys_for(&self, action: &str) -> Vec<String> {
        self.bindings.iter().filter(|(_, a)| a == action).map(|(s, _)| seq_label(s)).collect()
    }

    /// The first binding, for tooltips and menus.
    pub fn hint(&self, action: &str) -> Option<String> {
        self.keys_for(action).into_iter().next()
    }

    /// `label (Ctrl+K)`.
    pub fn tip(&self, label: &str, action: &str) -> String {
        match self.hint(action) {
            Some(k) => format!("{label} · {k}"),
            None => label.to_string(),
        }
    }

    /// Feed one key press (its candidate combos). `typing`: a text field has focus, so only
    /// combos with Ctrl/Alt/Super (or function keys) may act.
    pub fn feed(&self, chord: &mut Chord, cands: &[Combo], now: Instant, typing: bool) -> Feed {
        if chord.at.is_some_and(|t| now.duration_since(t) > CHORD_TIMEOUT) {
            chord.keys.clear();
        }
        let usable = |c: &Combo| !typing || c.mods.any_command() || c.key.starts_with('f') && c.key.len() > 1;
        for c in cands.iter().filter(|c| usable(c)) {
            let mut seq = chord.keys.clone();
            seq.push(c.clone());
            if let Some((_, a)) = self.bindings.iter().find(|(s, _)| *s == seq) {
                chord.keys.clear();
                chord.at = None;
                return Feed::Action(a.clone());
            }
            if self.bindings.iter().any(|(s, _)| s.len() > seq.len() && s[..seq.len()] == seq[..]) {
                chord.keys = seq;
                chord.at = Some(now);
                return Feed::Pending;
            }
        }
        chord.keys.clear();
        chord.at = None;
        Feed::None
    }

    /// The commented template written on first run.
    pub fn template() -> String {
        let mut s = String::from("# hk-app key bindings. Uncomment to override a default; [] unbinds.\n# Chords are space-separated (\"g o\"). Conflicting bindings are refused (see Settings > Keyboard).\n[bindings]\n");
        let km = Keymap::defaults("default");
        for (id, label, _) in ACTIONS {
            let keys = km.bindings.iter().filter(|(_, a)| a == id).map(|(s, _)| format!("\"{}\"", seq_text(s))).collect::<Vec<_>>();
            s.push_str(&format!("# \"{id}\" = [{}]   # {label}\n", keys.join(", ")));
        }
        s
    }
}

fn seq_text(s: &Seq) -> String {
    s.iter()
        .map(|c| {
            let mut p = vec![];
            if c.mods.ctrl {
                p.push("ctrl".to_string());
            }
            if c.mods.alt {
                p.push("alt".to_string());
            }
            if c.mods.shift {
                p.push("shift".to_string());
            }
            if c.mods.logo {
                p.push("super".to_string());
            }
            p.push(if c.key == "+" { "plus".into() } else { c.key.clone() });
            p.join("+")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctrl() -> Mods {
        Mods { ctrl: true, ..Default::default() }
    }

    #[test]
    fn parse_and_label() {
        let c = Combo::parse("ctrl+shift+.").unwrap();
        assert!(c.mods.ctrl && c.mods.shift);
        assert_eq!(c.key, ".");
        assert_eq!(c.label(), "Ctrl+Shift+.");
        assert_eq!(Combo::parse("ctrl+plus").unwrap().key, "+");
        assert_eq!(Combo::parse("ctrl+-").unwrap().key, "-");
        assert_eq!(Combo::parse("alt+left").unwrap().label(), "Alt+←");
        assert!(Combo::parse("hyper+k").is_err());
        assert!(Combo::parse("ctrl+banana").is_err());
        assert_eq!(seq_label(&parse_seq("g o").unwrap()), "G O");
    }

    #[test]
    fn defaults_have_no_conflicts() {
        for p in ["default", "vim-lists"] {
            let km = Keymap::defaults(p);
            assert!(km.conflicts().is_empty(), "{p}: {:?}", km.conflicts());
            for (_, a) in &km.bindings {
                assert!(ACTIONS.iter().any(|x| x.0 == a), "{a}");
            }
        }
        assert_eq!(Keymap::defaults("default").hint("palette.open").as_deref(), Some("Ctrl+K"));
    }

    #[test]
    fn chords() {
        let km = Keymap::defaults("default");
        let mut ch = Chord::default();
        let t = Instant::now();
        assert!(matches!(km.feed(&mut ch, &[Combo::plain("g")], t, false), Feed::Pending));
        assert!(matches!(km.feed(&mut ch, &[Combo::plain("o")], t, false), Feed::Action(a) if a == "nav.overview"));
        // Timeout drops the prefix.
        assert!(matches!(km.feed(&mut ch, &[Combo::plain("g")], t, false), Feed::Pending));
        assert!(matches!(km.feed(&mut ch, &[Combo::plain("o")], t + Duration::from_secs(3), false), Feed::None));
        // Typing: bare keys never act, ctrl ones do.
        assert!(matches!(km.feed(&mut ch, &[Combo::plain("j")], t, true), Feed::None));
        assert!(matches!(km.feed(&mut ch, &[Combo::new(ctrl(), "k")], t, true), Feed::Action(a) if a == "palette.open"));
    }

    #[test]
    fn shifted_symbols() {
        let km = Keymap::defaults("default");
        let mut ch = Chord::default();
        let t = Instant::now();
        let shift = Mods { shift: true, ..Default::default() };
        assert!(matches!(km.feed(&mut ch, &Combo::candidates(shift, "/", Some("?")), t, false), Feed::Action(a) if a == "help.keys"));
        let cs = Mods { ctrl: true, shift: true, ..Default::default() };
        assert!(matches!(km.feed(&mut ch, &Combo::candidates(cs, ".", Some(">")), t, false), Feed::Action(a) if a == "pause.all"));
        assert!(matches!(km.feed(&mut ch, &Combo::candidates(ctrl(), ".", Some(".")), t, false), Feed::Action(a) if a == "comp.pause"));
    }

    #[test]
    fn user_overrides_and_conflicts() {
        let km = Keymap::load("default", Some("[bindings]\n\"palette.open\" = [\"ctrl+p\"]\n\"nav.inbox\" = \"ctrl+k\"\n\"bogus\" = \"x\"\n\"nav.ideas\" = \"g\"\n\"transcript.find\" = []\n"));
        assert_eq!(km.hint("palette.open").as_deref(), Some("Ctrl+P"));
        // ctrl+k is free now (palette moved), so inbox may take it.
        assert_eq!(km.keys_for("nav.inbox"), vec!["Ctrl+K"]);
        // "g" alone would shadow "g o": refused.
        assert_eq!(km.keys_for("nav.ideas"), vec!["G D"]);
        assert!(km.problems.iter().any(|p| p.contains("bogus")));
        assert!(km.problems.iter().any(|p| p.contains("nav.ideas")));
        assert!(km.keys_for("transcript.find").is_empty());
        assert!(km.conflicts().is_empty());
        let bad = Keymap::load("default", Some("not toml ["));
        assert!(!bad.problems.is_empty());
        assert_eq!(bad.hint("palette.open").as_deref(), Some("Ctrl+K"));
    }

    #[test]
    fn new_defaults_yield_to_user_bindings() {
        // A keymap.toml written before the tabs existed, binding "g t" and "g l".
        let km = Keymap::load("default", Some("[bindings]\n\"transcript.find\" = \"g t\"\n\"undo\" = \"g l\"\n"));
        assert!(km.problems.is_empty(), "{:?}", km.problems);
        assert_eq!(km.keys_for("transcript.find"), vec!["G T"]);
        assert_eq!(km.keys_for("undo"), vec!["G L"]);
        assert!(km.keys_for("progress.tree").is_empty() && km.keys_for("comp.tab.live").is_empty(), "the new defaults stepped aside");
        assert_eq!(km.keys_for("comp.tab.more"), vec!["G M"], "the others stay");
        assert!(km.conflicts().is_empty());
        // Every action id of the previous version still resolves (old keymap files stay valid).
        for id in ["nav.inbox", "nav.ideas", "nav.compute", "nav.ledger", "records.open", "pane.expand", "pane.close", "goto.experiment"] {
            assert!(ACTIONS.iter().any(|a| a.0 == id), "{id}");
        }
    }

    #[test]
    fn template_parses() {
        let t = Keymap::template();
        let km = Keymap::load("default", Some(&t));
        assert!(km.problems.is_empty(), "{:?}", km.problems);
        // Uncommenting the template gives back the defaults.
        let un: String = t.lines().map(|l| l.strip_prefix("# \"").map(|r| format!("\"{r}")).unwrap_or(l.to_string()) + "\n").collect();
        let un: String = un.lines().map(|l| l.split("   #").next().unwrap().to_string() + "\n").collect();
        let km2 = Keymap::load("default", Some(&un));
        assert!(km2.problems.is_empty(), "{:?}", km2.problems);
        assert_eq!(km2.bindings.len(), Keymap::defaults("default").bindings.len());
    }
}
