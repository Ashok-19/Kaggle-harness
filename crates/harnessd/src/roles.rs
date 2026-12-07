//! Model, effort and turns per role (docs/app-visual.md §4 and "Revisions after review").
//!
//! Every place that starts a model goes through [`resolve`]: field by field, the competition's
//! override (`Comp.roles`), then the global default (`<hk_home>/roles.json`), then (for roles
//! that inherit, like the fresh-eyes strategist) the parent role, then the built-in default of
//! [`hk_proto::models::ROLES`]. A test below refuses model names written at call sites.
//!
//! Fast mode is locked in this release: nothing here can turn it on, and every generated worker
//! settings file says `"fastMode": false` (`engine::settings_json`).

use crate::model::{Comp, RoleCfg, RoleOverride, Roles};
use crate::paths;
use hk_proto::models::{self as cat, RoleDef};
use hk_proto::RolePatch;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// `<hk_home>/roles.json`: the global defaults.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Global {
    #[serde(default)]
    pub roles: BTreeMap<String, RoleOverride>,
}

pub fn global_path_in(home: &std::path::Path) -> PathBuf {
    home.join("roles.json")
}

pub fn load_global() -> Global {
    load_global_in(&paths::hk_home())
}

/// The global defaults (missing: none). A file that doesn't parse is ignored loudly: the
/// built-in defaults are always a safe fallback (never a model the user didn't see).
pub fn load_global_in(home: &std::path::Path) -> Global {
    let p = global_path_in(home);
    if !p.exists() {
        return Global::default();
    }
    match crate::store::load_json(&p) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("roles.json: {e:#}; using the built-in role defaults");
            Global::default()
        }
    }
}

/// A role in force, with where each field came from (comp | global | inherited:<role>:<src> |
/// builtin | fixed).
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub cfg: RoleCfg,
    pub source: BTreeMap<String, String>,
}

fn def(role: &str) -> &'static RoleDef {
    // Unknown names are a programming error at a call site; the experimenter is the safe floor.
    cat::role(role).unwrap_or_else(|| {
        debug_assert!(false, "unknown role {role}");
        cat::role("experimenter").expect("experimenter role")
    })
}

/// The role in force for `comp` (None: before a competition exists, global-only roles).
pub fn resolve(role: &str, comp: Option<&Comp>) -> Resolved {
    resolve_with(role, comp.map(|c| &c.roles), &load_global())
}

/// [`resolve`] without reading files (tests, the API's before/after).
pub fn resolve_with(role: &str, comp: Option<&Roles>, g: &Global) -> Resolved {
    let d = def(role);
    let comp_o = comp.filter(|_| !d.global_only).and_then(|r| r.0.get(role));
    let glob_o = g.roles.get(role);
    let parent = d.inherits.map(|p| resolve_with(p, comp, g));
    let mut source = BTreeMap::new();
    let mut pick = |field: &str, c: Option<String>, gl: Option<String>, inh: Option<(String, String)>, builtin: String| -> String {
        if let Some(v) = c {
            source.insert(field.to_string(), "comp".to_string());
            v
        } else if let Some(v) = gl {
            source.insert(field.to_string(), "global".to_string());
            v
        } else if let Some((v, s)) = inh {
            source.insert(field.to_string(), format!("inherited:{}:{s}", d.inherits.unwrap_or("")));
            v
        } else {
            source.insert(field.to_string(), "builtin".to_string());
            builtin
        }
    };
    let inh = |f: &str| parent.as_ref().map(|p| (match f {
        "model" => p.cfg.model.clone(),
        "effort" => p.cfg.effort.clone(),
        _ => p.cfg.max_turns.to_string(),
    }, p.source.get(f).cloned().unwrap_or_default()));
    let model = pick("model", comp_o.and_then(|o| o.model.clone()), glob_o.and_then(|o| o.model.clone()), inh("model"), d.model.to_string());
    let effort = pick("effort", comp_o.and_then(|o| o.effort.clone()), glob_o.and_then(|o| o.effort.clone()), inh("effort"), d.effort.to_string());
    let max_turns = if d.fixed_turns {
        source.insert("max_turns".into(), "fixed".into());
        d.max_turns.unwrap_or(1)
    } else {
        let t = pick(
            "max_turns",
            comp_o.and_then(|o| o.max_turns).map(|t| t.to_string()),
            glob_o.and_then(|o| o.max_turns).map(|t| t.to_string()),
            inh("max_turns"),
            d.max_turns.unwrap_or(0).to_string(),
        );
        t.parse().unwrap_or(d.max_turns.unwrap_or(0))
    };
    Resolved { cfg: RoleCfg { model, effort, max_turns }, source }
}

/// The experimenter after a worker looped (`step.rs`): the configured escalation, but never
/// below the experimenter's own model tier or effort, and never fast (fast mode is locked).
pub fn escalate(base: &RoleCfg, comp: &Comp) -> RoleCfg {
    escalate_with(base, Some(&comp.roles), &load_global())
}

pub fn escalate_with(base: &RoleCfg, comp: Option<&Roles>, g: &Global) -> RoleCfg {
    let e = resolve_with("experimenter_escalation", comp, g).cfg;
    let model = if cat::tier(&e.model) >= cat::tier(&base.model) { e.model } else { base.model.clone() };
    let effort = if cat::effort_rank(&e.effort) >= cat::effort_rank(&base.effort) { e.effort } else { base.effort.clone() };
    RoleCfg { effort: cat::clamp_effort(&model, &effort), model, max_turns: base.max_turns }
}

/// The role a kickoff run label maps to (the interviewer, or the classifier and extractor).
pub fn kickoff_role(label: &str) -> &'static str {
    if label == "interviewer" { "interviewer" } else { "kickoff_helper" }
}

/// Largest max-turns a user setting may take (the built-in defaults go up to 3000).
pub const MAX_TURNS_SETTING: u32 = 10_000;

/// Check one role patch for a scope (`comp`: a competition's override, else the global
/// defaults). `current` is the role in force, used to check an effort against the model.
pub fn validate(role: &str, p: &RolePatch, comp: bool, current: &RoleCfg) -> Result<(), String> {
    let Some(d) = cat::role(role) else {
        return Err(format!("unknown role {role} (roles: {})", cat::ROLES.iter().map(|r| r.name).collect::<Vec<_>>().join(", ")));
    };
    if comp && d.global_only {
        return Err(format!("{} runs before a competition exists: set it in the global defaults", d.label));
    }
    if p.fast == Some(true) {
        return Err(format!("fast mode is {}", cat::FAST_LOCKED));
    }
    if let Some(m) = &p.model {
        if cat::lookup(m).is_none() {
            return Err(format!("{}: unknown model {m} (models: {})", d.label, cat::MODELS.iter().map(|x| x.id).collect::<Vec<_>>().join(", ")));
        }
        if p.effort.is_none() && !p.inherit && !cat::effort_ok(m, &current.effort) {
            return Err(format!("{}: {} doesn't take effort {}; choose an effort with it", d.label, cat::display(m), current.effort));
        }
    }
    if let Some(e) = &p.effort {
        if !cat::EFFORTS.contains(&e.as_str()) {
            return Err(format!("{} effort: {}, not {e}", d.label, cat::EFFORTS.join(" | ")));
        }
        let model = p.model.as_deref().unwrap_or(&current.model);
        if !cat::effort_ok(model, e) {
            return Err(format!("{}: {} doesn't take effort {e}", d.label, cat::display(model)));
        }
    }
    if let Some(t) = p.max_turns {
        if d.fixed_turns {
            return Err(format!("{}: its turn count is fixed ({})", d.label, d.max_turns.unwrap_or(0)));
        }
        if d.max_turns.is_none() {
            return Err(format!("{} has no turn setting", d.label));
        }
        if !(1..=MAX_TURNS_SETTING).contains(&t) {
            return Err(format!("{} max turns: 1–{MAX_TURNS_SETTING}, not {t}", d.label));
        }
    }
    Ok(())
}

/// Apply a validated patch to one scope's overrides.
pub fn apply(map: &mut BTreeMap<String, RoleOverride>, role: &str, p: &RolePatch) {
    if p.inherit {
        map.remove(role);
    }
    let o = map.entry(role.to_string()).or_default();
    if let Some(m) = &p.model {
        o.model = Some(m.trim().to_string());
    }
    if let Some(e) = &p.effort {
        o.effort = Some(e.clone());
    }
    if let Some(t) = p.max_turns {
        o.max_turns = Some(t);
    }
    if o.is_empty() {
        map.remove(role);
    }
}

/// Does `new` raise spend over `old` (a higher model tier, effort or turn count)?
pub fn raises(old: &RoleCfg, new: &RoleCfg) -> bool {
    cat::tier(&new.model) > cat::tier(&old.model) || cat::effort_rank(&new.effort) > cat::effort_rank(&old.effort) || new.max_turns > old.max_turns
}

/// What `roles.get` / `comp.settings.get` show for one role.
pub fn row(role: &str, r: &Resolved) -> cat::RoleRow {
    let d = def(role);
    cat::RoleRow {
        role: role.to_string(),
        label: d.label.to_string(),
        model: r.cfg.model.clone(),
        effort: r.cfg.effort.clone(),
        max_turns: d.max_turns.map(|_| r.cfg.max_turns),
        fast: false,
        source: r.source.clone(),
        global_only: d.global_only,
        fixed_turns: d.fixed_turns,
        help: d.help.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Task-tiered model routing (wave 2, T6a): built switched off
// ---------------------------------------------------------------------------------------------

/// One tier's benchmark record (`hk tiers record`): paired runs of the tier arm against the
/// base arm, as direction-adjusted differences (tier − base, positive = the tier is better).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct TierBench {
    #[serde(default)]
    pub deltas: Vec<f64>,
    /// Which benches the pairs come from (live_bench_kaggle, live_bench_schema leak/timeseries).
    #[serde(default)]
    pub benches: Vec<String>,
    #[serde(default)]
    pub base_model: String,
    #[serde(default)]
    pub tier_model: String,
    #[serde(default)]
    pub recorded: Option<chrono::DateTime<chrono::Utc>>,
}

/// `<hk_home>/tiers.json`. Missing = routing off, no records.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Tiers {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub bench: BTreeMap<String, TierBench>,
}

pub fn tiers_path_in(home: &std::path::Path) -> PathBuf {
    home.join("tiers.json")
}

pub fn load_tiers_in(home: &std::path::Path) -> Tiers {
    crate::store::load_json(&tiers_path_in(home)).unwrap_or_default()
}

/// Does a benchmark record pass? At least `TIER_MIN_PAIRS` pairs, and the lower 90% bound of
/// the mean difference (mean − 1.645·sd/√n) at or above −`TIER_PASS_MARGIN` (a fixed margin).
/// Returns (passes, why). Pure.
pub fn bench_passes(b: &TierBench) -> (bool, String) {
    let n = b.deltas.len();
    if n < cat::TIER_MIN_PAIRS {
        return (false, format!("{n} pairs, need at least {}", cat::TIER_MIN_PAIRS));
    }
    if b.deltas.iter().any(|d| !d.is_finite()) {
        return (false, "a non-finite difference".into());
    }
    let mean = b.deltas.iter().sum::<f64>() / n as f64;
    let var = b.deltas.iter().map(|d| (d - mean).powi(2)).sum::<f64>() / (n - 1) as f64;
    let lo = mean - 1.645 * (var / n as f64).sqrt();
    let ok = lo >= -cat::TIER_PASS_MARGIN;
    (ok, format!("{n} pairs, mean {mean:+.4}, lower 90% bound {lo:+.4} {} −{}", if ok { "≥" } else { "<" }, cat::TIER_PASS_MARGIN))
}

/// What the harness knows about a run before it picks its model (T6a). Decided in code before
/// tier resolution: a champion candidate or a flagged run always gets the role's own (strong)
/// model, and a resumed session keeps its model (another model misses the cache for the whole
/// transcript).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TierCtx {
    pub resumed: bool,
    /// An auditor run on a row that wants the champion, or an experimenter run whose smoke
    /// score beats the champion's smoke.
    pub champion_candidate: bool,
    /// A loop escalation, a failed audit, a near public twin, or a leakage or direction flag.
    pub flagged: bool,
}

/// The role in force for a run of `tier`: the tier's model only when routing is enabled, the
/// tier has a passing benchmark record, the run is not a champion candidate, flagged or
/// resumed, and the tier's model is below the role's. Otherwise the role as [`resolve_with`]
/// gives it. Pure over its inputs.
pub fn resolve_tier_with(role: &str, tier: &str, comp: Option<&Roles>, g: &Global, t: &Tiers, cx: &TierCtx) -> Resolved {
    let base = resolve_with(role, comp, g);
    if cx.champion_candidate || cx.flagged || cx.resumed || !t.enabled {
        return base;
    }
    let Some(d) = cat::task_tier(tier).filter(|d| d.role == role) else { return base };
    let Some(model) = d.model else { return base };
    if !t.bench.get(tier).is_some_and(|b| bench_passes(b).0) {
        return base;
    }
    if cat::tier(model) >= cat::tier(&base.cfg.model) {
        return base;
    }
    let effort = d.effort.filter(|e| cat::effort_rank(e) < cat::effort_rank(&base.cfg.effort)).unwrap_or(&base.cfg.effort);
    let mut source = base.source.clone();
    source.insert("model".into(), format!("tier:{tier}"));
    source.insert("effort".into(), format!("tier:{tier}"));
    Resolved { cfg: RoleCfg { effort: cat::clamp_effort(model, effort), model: model.to_string(), max_turns: base.cfg.max_turns }, source }
}

/// [`resolve_tier_with`] from the files (`roles.json`, `tiers.json`).
pub fn resolve_tier(role: &str, tier: &str, comp: Option<&Comp>, cx: &TierCtx) -> Resolved {
    let home = paths::hk_home();
    resolve_tier_with(role, tier, comp.map(|c| &c.roles), &load_global_in(&home), &load_tiers_in(&home), cx)
}

/// `hk tiers enable`: refused unless at least one tier has a passing benchmark record.
pub fn tiers_enable_in(home: &std::path::Path) -> anyhow::Result<String> {
    let p = tiers_path_in(home);
    let _l = crate::store::lock_exclusive(&p)?;
    let mut t = load_tiers_in(home);
    let passing: Vec<String> = t.bench.iter().filter(|(_, b)| bench_passes(b).0).map(|(k, _)| k.clone()).collect();
    if passing.is_empty() {
        let why: Vec<String> = cat::TIERS.iter().filter(|d| d.model.is_some()).map(|d| format!("{}: {}", d.name, t.bench.get(d.name).map(|b| bench_passes(b).1).unwrap_or_else(|| "no benchmark record".into()))).collect();
        anyhow::bail!("tiered routing stays off: no tier has a passing benchmark record ({})", why.join("; "));
    }
    t.enabled = true;
    crate::store::save_json(&p, &t)?;
    Ok(format!("tiered routing on for {}; tiers without a passing record keep the role's model", passing.join(", ")))
}

pub fn tiers_disable_in(home: &std::path::Path) -> anyhow::Result<()> {
    let p = tiers_path_in(home);
    let _l = crate::store::lock_exclusive(&p)?;
    let mut t = load_tiers_in(home);
    t.enabled = false;
    crate::store::save_json(&p, &t)
}

/// `hk tiers record <tier> <file>`: store a benchmark record (a JSON [`TierBench`]).
pub fn tiers_record_in(home: &std::path::Path, tier: &str, b: TierBench) -> anyhow::Result<String> {
    let d = cat::task_tier(tier).ok_or_else(|| anyhow::anyhow!("unknown tier {tier}"))?;
    anyhow::ensure!(d.model.is_some(), "{tier} uses the role's own model: nothing to benchmark");
    let p = tiers_path_in(home);
    let _l = crate::store::lock_exclusive(&p)?;
    let mut t = load_tiers_in(home);
    let why = bench_passes(&b).1;
    let ok = bench_passes(&b).0;
    t.bench.insert(tier.to_string(), TierBench { recorded: Some(chrono::Utc::now()), ..b });
    crate::store::save_json(&p, &t)?;
    Ok(format!("{tier}: {} ({why})", if ok { "passes" } else { "does not pass" }))
}

/// `hk tiers status`.
pub fn tiers_status_in(home: &std::path::Path) -> String {
    let t = load_tiers_in(home);
    let mut s = format!("tiered routing: {}\n", if t.enabled { "ON" } else { "off" });
    for d in cat::TIERS {
        let rec = match (d.model, t.bench.get(d.name)) {
            (None, _) => "role's own model".to_string(),
            (Some(_), None) => "no benchmark record".to_string(),
            (Some(_), Some(b)) => {
                let (ok, why) = bench_passes(b);
                format!("{} ({why})", if ok { "passes" } else { "fails" })
            }
        };
        s.push_str(&format!("- {} [{}] {} → {}: {rec}\n", d.name, d.role, d.runs, d.model.unwrap_or("-")));
    }
    s.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ov(m: Option<&str>, e: Option<&str>, t: Option<u32>) -> RoleOverride {
        RoleOverride { model: m.map(String::from), effort: e.map(String::from), max_turns: t }
    }

    /// comp.json from before 0.1.18 loads as full overrides and resolves to exactly what it
    /// said; a missing strategist/auditor gets the old serde defaults (now the built-ins).
    #[test]
    fn old_comp_json_runs_unchanged() {
        let c: Roles = serde_json::from_value(serde_json::json!({"experimenter": {"model": "sonnet", "effort": "high", "max_turns": 60}})).unwrap();
        let g = Global::default();
        assert_eq!(resolve_with("experimenter", Some(&c), &g).cfg, RoleCfg { model: "sonnet".into(), effort: "high".into(), max_turns: 60 });
        assert_eq!(resolve_with("strategist", Some(&c), &g).cfg, RoleCfg { model: "opus".into(), effort: "high".into(), max_turns: 1500 });
        assert_eq!(resolve_with("auditor", Some(&c), &g).cfg, RoleCfg { model: "sonnet".into(), effort: "medium".into(), max_turns: 1500 });
        // It serializes back in the same shape.
        assert_eq!(serde_json::to_value(&c).unwrap(), serde_json::json!({"experimenter": {"model": "sonnet", "effort": "high", "max_turns": 60}}));
        // The hard-coded values of 0.1.17 are the built-ins.
        assert_eq!(resolve_with("digester", None, &g).cfg, RoleCfg { model: "haiku".into(), effort: "low".into(), max_turns: 3 });
        assert_eq!(resolve_with("interviewer", None, &g).cfg.model, "opus");
        assert_eq!(resolve_with("kickoff_helper", None, &g).cfg.effort, "low");
        assert_eq!((resolve_with("researcher_light", None, &g).cfg.model.as_str(), resolve_with("researcher", None, &g).cfg.model.as_str()), ("sonnet", "opus"));
    }

    #[test]
    fn comp_then_global_then_inherited_then_builtin() {
        let mut g = Global::default();
        g.roles.insert("strategist".into(), ov(Some("claude-fable-5-2"), None, None));
        g.roles.insert("auditor".into(), ov(None, Some("high"), None));
        let mut c = Roles::default();
        c.0.insert("strategist".into(), ov(None, Some("max"), None));
        let s = resolve_with("strategist", Some(&c), &g);
        assert_eq!((s.cfg.model.as_str(), s.cfg.effort.as_str(), s.cfg.max_turns), ("claude-fable-5-2", "max", 1500));
        assert_eq!((s.source["model"].as_str(), s.source["effort"].as_str(), s.source["max_turns"].as_str()), ("global", "comp", "builtin"));
        // The fresh-eyes strategist and the adapter author follow the strategist when unset.
        let f = resolve_with("strategist_fresh", Some(&c), &g);
        assert_eq!(f.cfg, s.cfg);
        assert_eq!(f.source["model"], "inherited:strategist:global");
        assert_eq!(resolve_with("adapter_author", Some(&c), &g).cfg, s.cfg);
        // Their own override wins.
        c.0.insert("strategist_fresh".into(), ov(Some("sonnet"), None, None));
        assert_eq!(resolve_with("strategist_fresh", Some(&c), &g).cfg.model, "sonnet");
        assert_eq!(resolve_with("auditor", Some(&c), &g).cfg.effort, "high");
        // Global-only roles ignore a competition override.
        c.0.insert("interviewer".into(), ov(Some("haiku"), None, None));
        assert_eq!(resolve_with("interviewer", Some(&c), &g).cfg.model, "opus");
        // A fixed turn count is not a setting.
        c.0.insert("digester".into(), ov(None, None, Some(50)));
        assert_eq!(resolve_with("digester", Some(&c), &g).cfg.max_turns, 3);
    }

    #[test]
    fn escalation_never_lowers_and_follows_the_config() {
        let mut c = Comp::default();
        let base = RoleCfg { model: "sonnet".into(), effort: "medium".into(), max_turns: 40 };
        // Default: opus / medium, as the hard-coded escalation did.
        let e = resolve_with("experimenter_escalation", Some(&c.roles), &Global::default()).cfg;
        assert_eq!((e.model.as_str(), e.effort.as_str()), ("opus", "medium"));
        // A configured level wins when it is at least the base ...
        c.roles.0.insert("experimenter_escalation".into(), ov(Some("claude-fable-5-2"), Some("high"), None));
        let g = Global::default();
        let esc = |c: &Comp, b: &RoleCfg| escalate_with(b, Some(&c.roles), &g);
        assert_eq!(esc(&c, &base), RoleCfg { model: "claude-fable-5-2".into(), effort: "high".into(), max_turns: 40 });
        // ... and never below the experimenter's own model or effort.
        c.roles.0.insert("experimenter_escalation".into(), ov(Some("haiku"), Some("low"), None));
        let strong = RoleCfg { model: "opus".into(), effort: "max".into(), max_turns: 60 };
        assert_eq!(esc(&c, &strong), strong);
    }

    #[test]
    fn validation() {
        let cur = RoleCfg { model: "claude-opus-4-6".into(), effort: "high".into(), max_turns: 40 };
        let p = |m: Option<&str>, e: Option<&str>, t: Option<u32>| RolePatch { model: m.map(String::from), effort: e.map(String::from), max_turns: t, ..Default::default() };
        assert!(validate("experimenter", &p(Some("claude-sonnet-5-5"), Some("xhigh"), Some(60)), true, &cur).is_ok());
        assert!(validate("experimenter", &p(Some("gpt-5"), None, None), true, &cur).unwrap_err().contains("unknown model"));
        assert!(validate("experimenter", &p(Some("opus-ish"), None, None), true, &cur).is_err(), "no substring matches");
        assert!(validate("experimenter", &p(None, Some("xhigh"), None), true, &cur).unwrap_err().contains("doesn't take effort xhigh"));
        assert!(validate("experimenter", &p(None, None, Some(0)), true, &cur).unwrap_err().contains("1–10000"));
        assert!(validate("experimenter", &p(None, None, Some(10_001)), true, &cur).is_err());
        assert!(validate("digester", &p(None, None, Some(5)), true, &cur).unwrap_err().contains("fixed"));
        assert!(validate("interviewer", &p(Some("haiku"), None, None), true, &cur).unwrap_err().contains("global"));
        assert!(validate("interviewer", &p(Some("haiku"), None, None), false, &cur).is_ok());
        assert!(validate("nobody", &p(None, None, None), false, &cur).is_err());
        let fast = RolePatch { fast: Some(true), ..Default::default() };
        assert!(validate("strategist", &fast, false, &cur).unwrap_err().contains("zero extra spend"));
        let mut m = BTreeMap::new();
        apply(&mut m, "auditor", &p(Some("haiku"), None, None));
        apply(&mut m, "auditor", &RolePatch { inherit: true, ..Default::default() });
        assert!(m.is_empty(), "inherit clears the override");
        assert!(raises(&RoleCfg { model: "sonnet".into(), effort: "low".into(), max_turns: 5 }, &RoleCfg { model: "claude-fable-5-2".into(), effort: "low".into(), max_turns: 5 }));
        assert!(!raises(&RoleCfg { model: "opus".into(), effort: "high".into(), max_turns: 40 }, &RoleCfg { model: "claude-opus-4-6".into(), effort: "medium".into(), max_turns: 40 }));
    }

    fn passing_bench() -> TierBench {
        TierBench { deltas: vec![0.001, -0.002, 0.0, 0.003, -0.001, 0.002, 0.0, -0.001, 0.001, 0.0], ..Default::default() }
    }

    /// T6a: routing is off without tiers.json; enabling it needs a passing record.
    #[test]
    fn tier_off_by_default() {
        let d = tempfile::tempdir().unwrap();
        let g = Global::default();
        let t = load_tiers_in(d.path());
        assert!(!t.enabled);
        for x in cat::TIERS {
            let r = resolve_tier_with(x.role, x.name, None, &g, &t, &TierCtx::default());
            assert_eq!(r, resolve_with(x.role, None, &g), "{}", x.name);
        }
        // A record alone does not turn it on.
        let t = Tiers { enabled: false, bench: [("audit_routine".to_string(), passing_bench())].into() };
        assert_eq!(resolve_tier_with("auditor", "audit_routine", None, &g, &t, &TierCtx::default()).cfg.model, "sonnet");
    }

    #[test]
    fn enable_refused_without_bench() {
        let d = tempfile::tempdir().unwrap();
        let e = tiers_enable_in(d.path()).unwrap_err().to_string();
        assert!(e.contains("no tier has a passing benchmark record") && e.contains("audit_routine: no benchmark record"), "{e}");
        assert!(!load_tiers_in(d.path()).enabled);
        // Too few pairs: still refused (at least 10).
        let few = TierBench { deltas: vec![0.01; 9], ..Default::default() };
        assert!(tiers_record_in(d.path(), "audit_routine", few).unwrap().contains("does not pass"));
        assert!(tiers_enable_in(d.path()).unwrap_err().to_string().contains("9 pairs, need at least 10"));
        // A clear loss beyond the fixed margin: refused.
        let worse = TierBench { deltas: vec![-0.02, -0.03, -0.01, -0.02, -0.025, -0.02, -0.015, -0.02, -0.03, -0.02], ..Default::default() };
        assert!(!bench_passes(&worse).0);
        tiers_record_in(d.path(), "audit_routine", worse).unwrap();
        assert!(tiers_enable_in(d.path()).is_err());
        assert!(tiers_record_in(d.path(), "first_draft", passing_bench()).is_err(), "nothing to benchmark");
        assert!(tiers_record_in(d.path(), "nope", passing_bench()).is_err());
        // A passing record: enabled, and only that tier routes.
        assert!(tiers_record_in(d.path(), "audit_routine", passing_bench()).unwrap().contains("passes"));
        assert!(tiers_enable_in(d.path()).unwrap().contains("audit_routine"));
        let t = load_tiers_in(d.path());
        let g = Global::default();
        let r = resolve_tier_with("auditor", "audit_routine", None, &g, &t, &TierCtx::default());
        assert_eq!((r.cfg.model.as_str(), r.source["model"].as_str()), ("haiku", "tier:audit_routine"));
        assert_eq!(resolve_tier_with("strategist", "strategist_routine", None, &g, &t, &TierCtx::default()).cfg.model, "opus", "no record for it");
        assert_eq!(resolve_tier_with("experimenter", "audit_routine", None, &g, &t, &TierCtx::default()).cfg.model, "sonnet", "a tier of another role");
        assert!(tiers_status_in(d.path()).starts_with("tiered routing: ON"));
        tiers_disable_in(d.path()).unwrap();
        assert_eq!(resolve_tier_with("auditor", "audit_routine", None, &g, &load_tiers_in(d.path()), &TierCtx::default()).cfg.model, "sonnet");
    }

    /// Champion candidates, flagged runs and resumed sessions keep the strong model, and a
    /// tier never routes up.
    #[test]
    fn champion_candidate_forces_strong() {
        let g = Global::default();
        let t = Tiers { enabled: true, bench: [("audit_routine".to_string(), passing_bench()), ("debug_fix".to_string(), passing_bench())].into() };
        let routed = |role: &str, tier: &str, cx: TierCtx| resolve_tier_with(role, tier, None, &g, &t, &cx).cfg.model;
        assert_eq!(routed("auditor", "audit_routine", TierCtx::default()), "haiku");
        assert_eq!(routed("auditor", "audit_routine", TierCtx { champion_candidate: true, ..Default::default() }), "sonnet");
        assert_eq!(routed("auditor", "audit_routine", TierCtx { flagged: true, ..Default::default() }), "sonnet");
        assert_eq!(routed("experimenter", "debug_fix", TierCtx::default()), "haiku");
        assert_eq!(routed("experimenter", "debug_fix", TierCtx { resumed: true, ..Default::default() }), "sonnet", "no model switch on a resumed session");
        assert_eq!(routed("experimenter", "debug_fix", TierCtx { champion_candidate: true, ..Default::default() }), "sonnet");
        // The user set the auditor to haiku already: the tier changes nothing.
        let mut c = Roles::default();
        c.0.insert("auditor".into(), ov(Some("haiku"), Some("low"), None));
        let r = resolve_tier_with("auditor", "audit_routine", Some(&c), &g, &t, &TierCtx::default());
        assert_eq!((r.cfg.model.as_str(), r.source["model"].as_str()), ("haiku", "comp"));
    }

    /// Every model call site goes through `resolve`: no model name may be written in non-test
    /// code of this crate (the catalogue and role defaults live in hk-proto). charge.rs only
    /// names model *classes* for its token weights.
    #[test]
    fn no_model_literals_at_call_sites() {
        let re = regex::Regex::new(r#""(opus|sonnet|haiku|fable)""#).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut bad = vec![];
        let mut stack = vec![src.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let name = p.file_name().unwrap().to_string_lossy().to_string();
                if !name.ends_with(".rs") || name.contains("tests") || ["charge.rs", "roles.rs"].contains(&name.as_str()) {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                // Stop at the test module (`#[cfg(test)]` followed by `mod`).
                let lines: Vec<&str> = text.lines().collect();
                let mut end = lines.len();
                for i in 0..lines.len().saturating_sub(1) {
                    if lines[i].trim() == "#[cfg(test)]" && lines[i + 1].trim_start().starts_with("mod ") {
                        end = i;
                        break;
                    }
                }
                for (i, l) in lines[..end].iter().enumerate() {
                    if l.trim_start().starts_with("//") {
                        continue;
                    }
                    if re.is_match(l) {
                        bad.push(format!("{}:{}: {}", p.strip_prefix(&src).unwrap().display(), i + 1, l.trim()));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "model names at call sites (use roles::resolve):\n{}", bad.join("\n"));
    }
}
