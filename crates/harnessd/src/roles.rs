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
        if !(1..=2000).contains(&t) {
            return Err(format!("{} max turns: 1–2000, not {t}", d.label));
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
        assert_eq!(resolve_with("strategist", Some(&c), &g).cfg, RoleCfg { model: "opus".into(), effort: "high".into(), max_turns: 150 });
        assert_eq!(resolve_with("auditor", Some(&c), &g).cfg, RoleCfg { model: "sonnet".into(), effort: "medium".into(), max_turns: 100 });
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
        assert_eq!((s.cfg.model.as_str(), s.cfg.effort.as_str(), s.cfg.max_turns), ("claude-fable-5-2", "max", 150));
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
        assert!(validate("experimenter", &p(None, None, Some(0)), true, &cur).unwrap_err().contains("1–2000"));
        assert!(validate("experimenter", &p(None, None, Some(2001)), true, &cur).is_err());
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
