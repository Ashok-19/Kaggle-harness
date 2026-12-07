//! The Claude model catalogue and the harness roles that call a model (docs/app-visual.md §4 and
//! "Revisions after review"). Shared by the service (validation, resolution) and the app (the
//! picker), so both always agree on the list.
//!
//! Facts about `claude -p` this encodes:
//! - `--model` takes the aliases `opus`, `sonnet`, `haiku`, `fable` and full ids;
//! - `--effort` takes low | medium | high | xhigh | max; Opus 4.6 and Sonnet 4.6 have no xhigh
//!   (the CLI silently downgrades it, so the service's refusal is for clarity, not safety);
//! - fast mode exists only on Fable 5.2, Opus 5.5 and Opus 5, and bills usage credits (extra
//!   spend). The harness ships it LOCKED: every worker gets `"fastMode": false`.

use serde::{Deserialize, Serialize};

pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const ALL: &[&str] = &EFFORTS;
const NO_XHIGH: &[&str] = &["low", "medium", "high", "max"];

/// Why the fast-mode switch is locked in this release.
pub const FAST_LOCKED: &str = "not allowed: zero extra spend";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub label: &'static str,
    /// The CLI alias that resolves to this model today.
    pub alias: Option<&'static str>,
    /// Shown at the top of the picker (the rest under "More models").
    pub featured: bool,
    pub efforts: &'static [&'static str],
    /// The CLI supports fast mode on it (the harness never turns it on).
    pub fast: bool,
    /// Spend tier for "does this raise spend": haiku 1, sonnet 2, opus 3, fable 4.
    pub tier: u8,
}

const fn m(id: &'static str, label: &'static str, alias: Option<&'static str>, featured: bool, efforts: &'static [&'static str], fast: bool, tier: u8) -> Model {
    Model { id, label, alias, featured, efforts, fast, tier }
}

/// Featured first, in Claude Code's picker order.
pub const MODELS: &[Model] = &[
    m("claude-opus-5-5", "Opus 5.5", Some("opus"), true, ALL, true, 3),
    m("claude-fable-5-2", "Fable 5.2", Some("fable"), true, ALL, true, 4),
    m("claude-sonnet-5-5", "Sonnet 5.5", Some("sonnet"), true, ALL, false, 2),
    m("claude-haiku-5-5", "Haiku 5.5", Some("haiku"), true, ALL, false, 1),
    m("claude-fable-5-1", "Fable 5.1", None, false, ALL, false, 4),
    m("claude-haiku-4-5", "Haiku 4.5", None, false, ALL, false, 1),
    m("claude-sonnet-5", "Sonnet 5", None, false, ALL, false, 2),
    m("claude-opus-5", "Opus 5", None, false, ALL, true, 3),
    m("claude-fable-5", "Fable 5", None, false, ALL, false, 4),
    m("claude-opus-4-8", "Opus 4.8", None, false, ALL, false, 3),
    m("claude-opus-4-7", "Opus 4.7", None, false, ALL, false, 3),
    m("claude-opus-4-6", "Opus 4.6", None, false, NO_XHIGH, false, 3),
    m("claude-sonnet-4-6", "Sonnet 4.6", None, false, NO_XHIGH, false, 2),
];

/// A full id or an alias, matched exactly (after trimming and lower-casing).
pub fn lookup(name: &str) -> Option<&'static Model> {
    let n = name.trim().to_ascii_lowercase();
    MODELS.iter().find(|x| x.id == n || x.alias == Some(n.as_str()))
}

/// Spend tier; 0 for a name the catalogue doesn't know.
pub fn tier(name: &str) -> u8 {
    lookup(name).map_or(0, |x| x.tier)
}

/// The label to show: "Opus 5.5" for an id, "Opus 5.5 (opus)" for an alias, the raw name else.
pub fn display(name: &str) -> String {
    match lookup(name) {
        Some(x) if x.id == name.trim().to_ascii_lowercase() => x.label.to_string(),
        Some(x) => format!("{} ({})", x.label, name.trim()),
        None => name.to_string(),
    }
}

pub fn effort_rank(e: &str) -> u8 {
    EFFORTS.iter().position(|x| *x == e).map_or(0, |i| i as u8 + 1)
}

/// The model takes this effort (unknown models: any known effort).
pub fn effort_ok(model: &str, effort: &str) -> bool {
    match lookup(model) {
        Some(x) => x.efforts.contains(&effort),
        None => EFFORTS.contains(&effort),
    }
}

/// The nearest effort the model takes, at or below `effort` (xhigh → high on Opus 4.6).
pub fn clamp_effort(model: &str, effort: &str) -> String {
    if effort_ok(model, effort) {
        return effort.to_string();
    }
    let r = effort_rank(effort);
    EFFORTS.iter().rev().find(|e| effort_rank(e) <= r && effort_ok(model, e)).unwrap_or(&"medium").to_string()
}

/// A harness role that calls a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoleDef {
    pub name: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// Built-in defaults (the values every release before 0.1.18 hard-coded).
    pub model: &'static str,
    pub effort: &'static str,
    /// None: the role has no turn setting of its own.
    pub max_turns: Option<u32>,
    /// The turn count is fixed in code (not a setting).
    pub fixed_turns: bool,
    /// Runs before a competition exists: global defaults only.
    pub global_only: bool,
    /// Unset fields take this role's values (before the built-in defaults).
    pub inherits: Option<&'static str>,
}

const fn r(name: &'static str, label: &'static str, help: &'static str, model: &'static str, effort: &'static str, max_turns: Option<u32>, fixed_turns: bool, global_only: bool, inherits: Option<&'static str>) -> RoleDef {
    RoleDef { name, label, help, model, effort, max_turns, fixed_turns, global_only, inherits }
}

pub const ROLES: &[RoleDef] = &[
    r("experimenter", "Experimenter", "Writes and debugs each experiment", "sonnet", "medium", Some(3000), false, false, None),
    r("experimenter_escalation", "Experimenter, escalated", "After a worker loops, its next round runs at least at this level (never below the experimenter's own)", "opus", "medium", None, false, false, None),
    r("strategist", "Strategist", "Plans: proposes ideas and plan changes", "opus", "high", Some(1500), false, false, None),
    r("strategist_fresh", "Fresh-eyes strategist", "A strategist that sees only the mission and dead ends (unset: as the strategist)", "opus", "high", Some(1500), false, false, Some("strategist")),
    r("auditor", "Auditor", "Checks champions for leakage and false claims", "sonnet", "medium", Some(1500), false, false, None),
    r("adapter_author", "Adapter author", "Writes a non-tabular competition's adapter (unset: as the strategist)", "opus", "high", Some(3000), false, false, Some("strategist")),
    r("prior_reader", "Prior-work reader", "Distils your earlier work on a competition into checked claims (unset: as the strategist)", "opus", "high", Some(3000), false, false, Some("strategist")),
    r("researcher", "Researcher", "Answers research questions (papers, write-ups)", "opus", "medium", Some(1500), false, false, None),
    r("researcher_light", "Researcher, light", "Onboarding and sweep research runs", "sonnet", "medium", Some(1500), false, false, None),
    r("digester", "Discussion digester", "Turns new forum posts into claims (3 turns, no tools)", "haiku", "low", Some(3), true, false, None),
    r("interviewer", "Kickoff interviewer", "Interviews you when a competition starts", "opus", "medium", Some(2), true, true, None),
    r("kickoff_helper", "Kickoff helpers", "Classify answers and extract facts during kickoff", "sonnet", "low", Some(2), true, true, None),
];

pub fn role(name: &str) -> Option<&'static RoleDef> {
    ROLES.iter().find(|x| x.name == name)
}

/// A task tier for model routing (wave 2, T6a). Routing is built switched off: the service uses
/// a tier's model only when `<hk_home>/tiers.json` is enabled and the tier has a passing
/// benchmark record (`hk tiers`). A tier only ever routes *down* from the role's model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TierDef {
    pub name: &'static str,
    /// The role whose runs the tier covers.
    pub role: &'static str,
    /// Which runs fall in the tier.
    pub runs: &'static str,
    /// Candidate model; None = the role's own (the tier exists for accounting only).
    pub model: Option<&'static str>,
    /// Candidate effort; None = the role's own.
    pub effort: Option<&'static str>,
}

const fn t(name: &'static str, role: &'static str, runs: &'static str, model: Option<&'static str>, effort: Option<&'static str>) -> TierDef {
    TierDef { name, role, runs, model, effort }
}

pub const TIERS: &[TierDef] = &[
    // Fresh sessions only: a resumed session keeps its model (another model misses the prompt
    // cache for the whole transcript), so this applies to checkpoint restarts of a debug round.
    t("debug_fix", "experimenter", "a debug round after a kernel failure, in a fresh session (never a resumed one)", Some("haiku"), None),
    t("tune_child", "experimenter", "parent in the champion family, idea tagged tune/seed/params", Some("sonnet"), Some("low")),
    t("first_draft", "experimenter", "every other experimenter run", None, None),
    t("strategist_routine", "strategist", "a queue-low wake", Some("sonnet"), None),
    t("audit_routine", "auditor", "a non-champion row that carries no flag", Some("haiku"), None),
];

/// Benchmark rule for a tier (T6a, with the critique's fixed margin): at least this many
/// paired runs (tier arm vs base arm) ...
pub const TIER_MIN_PAIRS: usize = 10;
/// ... and the lower 90% bound of mean(tier − base), direction-adjusted (positive = the tier
/// is better), at or above −this. Fixed: it does not grow with the base arm's noise.
pub const TIER_PASS_MARGIN: f64 = 0.005;

pub fn task_tier(name: &str) -> Option<&'static TierDef> {
    TIERS.iter().find(|x| x.name == name)
}

/// One role as `roles.get` and `comp.settings.get` show it: the values in force and where each
/// came from (comp | global | inherited:<role> | builtin | fixed).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RoleRow {
    pub role: String,
    pub label: String,
    pub model: String,
    pub effort: String,
    #[serde(default)]
    pub max_turns: Option<u32>,
    /// Always false in this release (fast mode is locked).
    #[serde(default)]
    pub fast: bool,
    #[serde(default)]
    pub source: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub global_only: bool,
    #[serde(default)]
    pub fixed_turns: bool,
    #[serde(default)]
    pub help: String,
}

/// `roles.get`: global defaults (no slug) or one competition's roles.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolesView {
    #[serde(default)]
    pub slug: Option<String>,
    pub roles: Vec<RoleRow>,
    /// Revision of roles.json (global) or comp.json (a competition).
    pub rev: String,
    /// Why fast mode can't be turned on (it never can in this release).
    #[serde(default)]
    pub fast_locked: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolesGetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// `roles.set`: change roles of the global defaults (no slug) or of one competition. Each role
/// patch sets the given fields; `inherit: true` clears that scope's override of the role first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RolesSetParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub roles: std::collections::BTreeMap<String, crate::RolePatch>,
    #[serde(flatten)]
    pub m: crate::Mutation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_lookup_and_rules() {
        assert_eq!(lookup("opus").unwrap().id, "claude-opus-5-5");
        assert_eq!(lookup(" Claude-Fable-5-2 ").unwrap().label, "Fable 5.2");
        assert!(lookup("opus-ish").is_none(), "exact match only, never a substring");
        assert_eq!(tier("claude-haiku-4-5"), 1);
        assert_eq!(tier("fable"), 4);
        assert_eq!(tier("gpt"), 0);
        assert!(!effort_ok("claude-opus-4-6", "xhigh") && !effort_ok("claude-sonnet-4-6", "xhigh"));
        assert!(effort_ok("claude-opus-4-7", "xhigh"));
        assert_eq!(clamp_effort("claude-opus-4-6", "xhigh"), "high");
        assert_eq!(clamp_effort("sonnet", "max"), "max");
        let fast: Vec<&str> = MODELS.iter().filter(|x| x.fast).map(|x| x.id).collect();
        assert_eq!(fast, ["claude-opus-5-5", "claude-fable-5-2", "claude-opus-5"]);
        assert_eq!(MODELS.iter().filter(|x| x.featured).count(), 4);
        assert_eq!(display("opus"), "Opus 5.5 (opus)");
        assert_eq!(display("claude-opus-5-5"), "Opus 5.5");
    }

    #[test]
    fn roles_are_consistent() {
        for d in ROLES {
            assert!(lookup(d.model).is_some(), "{}: default model {} not in the catalogue", d.name, d.model);
            assert!(effort_ok(d.model, d.effort), "{}", d.name);
            if let Some(p) = d.inherits {
                assert!(role(p).is_some_and(|x| x.inherits.is_none()), "{}: inherits one level only", d.name);
            }
        }
        assert!(role("interviewer").unwrap().global_only);
        assert_eq!(role("digester").unwrap().max_turns, Some(3));
    }

    #[test]
    fn tiers_are_consistent() {
        for x in TIERS {
            let r = role(x.role).unwrap_or_else(|| panic!("{}: unknown role {}", x.name, x.role));
            if let Some(m) = x.model {
                assert!(lookup(m).is_some(), "{}", x.name);
                assert!(tier(m) <= tier(r.model), "{}: a tier only routes down", x.name);
            }
        }
        assert!(task_tier("debug_fix").is_some() && task_tier("nope").is_none());
        assert!(TIER_MIN_PAIRS >= 10);
    }
}
