//! The competition settings editor's model (G15): what `comp.settings.get` shows, the text the
//! user types per field, and the patch `comp.settings.set` gets: only the fields that changed,
//! parsed and range-checked like the service does. Pure, so it is tested without a window.

use hk_proto as p;
use serde_json::Value;
use std::collections::BTreeMap;

use hk_proto::models as cat;

pub const EFFORTS: [&str; 5] = cat::EFFORTS;
pub const POLICIES: [&str; 2] = ["ideas_only", "ensemble_allowed"];

/// The roles a competition can override (global-only roles live in Settings › Models).
pub fn comp_roles() -> impl Iterator<Item = &'static str> {
    cat::ROLES.iter().filter(|d| !d.global_only).map(|d| d.name)
}

/// Every role (the global defaults page).
pub fn all_roles() -> impl Iterator<Item = &'static str> {
    cat::ROLES.iter().map(|d| d.name)
}
pub const DEADLINES: [(&str, &str); 4] = [("deadline", "Deadline"), ("final_deadline", "Final submission deadline"), ("entry_deadline", "Entry deadline"), ("merger_deadline", "Team merger deadline")];

/// A field's text as the editor shows it before any edit.
pub fn current(s: &p::CompSettings, key: &str) -> String {
    let opt = |v: &Option<String>| v.clone().unwrap_or_default();
    match key {
        "target" => opt(&s.target),
        "daily_submission_cap" => s.daily_submission_cap.map(|v| v.to_string()).unwrap_or_default(),
        "submission_reserve" => s.submission_reserve.map(|v| v.to_string()).unwrap_or_default(),
        "auto_lb_probe" => s.auto_lb_probe.unwrap_or(false).to_string(),
        "max_probes_per_day" => s.max_probes_per_day.map(|v| v.to_string()).unwrap_or_default(),
        "reserve_opens_utc_hour" => s.reserve_opens_utc_hour.map(|v| v.to_string()).unwrap_or_default(),
        "gpu_hours_week" => s.gpu_hours_week.map(fmt_gb).unwrap_or_default(),
        "public_code_policy" => opt(&s.public_code_policy),
        "workspace_cap_gb" => s.workspace_cap_gb.map(fmt_gb).unwrap_or_default(),
        "deadline" => opt(&s.deadline),
        "final_deadline" => opt(&s.final_deadline),
        "entry_deadline" => opt(&s.entry_deadline),
        "merger_deadline" => opt(&s.merger_deadline),
        "out_of_scope" => s.out_of_scope.clone().unwrap_or_default().join(", "),
        "lanes" => s.lanes.map(|v| v.to_string()).unwrap_or_default(),
        "smoke_rows" => s.smoke_rows.map(|v| v.to_string()).unwrap_or_default(),
        "target_score" => s.target_score.map(|v| v.to_string()).unwrap_or_default(),
        k if k.starts_with("objective.") => {
            let Some(o) = &s.objective else { return String::new() };
            let n = |v: Option<u32>| v.map(|v| v.to_string()).unwrap_or_default();
            match &k["objective.".len()..] {
                "verify_lanes" => n(o.verify_lanes),
                "build_lanes" => n(o.build_lanes),
                "max_candidates" => n(o.max_candidates),
                "audit_salts" => n(o.audit_salts),
                "audit_shards" => n(o.audit_shards),
                "min_rel_gain" => o.min_rel_gain.map(|v| format!("{v:e}")).unwrap_or_default(),
                "smoke_gate" => o.smoke_gate.map(|v| v.to_string()).unwrap_or_default(),
                "build_budget_s" => o.build_budget_s.map(|v| v.to_string()).unwrap_or_default(),
                "desktop_artifact_cap_mb" => o.desktop_artifact_cap_mb.map(|v| v.to_string()).unwrap_or_default(),
                f => match f.strip_prefix("targets.") {
                    Some(task) => o.targets.as_ref().and_then(|t| t.get(task)).map(|v| v.to_string()).unwrap_or_default(),
                    None => String::new(),
                },
            }
        }
        k if k.starts_with("code.") => {
            let Some(c) = &s.code else { return String::new() };
            match &k["code.".len()..] {
                "hidden_rows" => c.hidden_rows.map(|v| v.to_string()).unwrap_or_default(),
                "runtime_noise_s" => c.runtime_noise_s.map(|v| v.to_string()).unwrap_or_default(),
                "package_reserve_h" => c.package_reserve_h.map(fmt_gb).unwrap_or_default(),
                _ => String::new(),
            }
        }
        k => match k.split_once('.') {
            Some((role, f)) => {
                let r = s.roles.get(role);
                match f {
                    "model" => r.and_then(|r| r.model.clone()).unwrap_or_default(),
                    "effort" => r.and_then(|r| r.effort.clone()).unwrap_or_default(),
                    "max_turns" => r.and_then(|r| r.max_turns).map(|t| t.to_string()).unwrap_or_default(),
                    // "true" once the user asked to drop this scope's override.
                    "inherit" => "false".into(),
                    _ => String::new(),
                }
            }
            None => String::new(),
        },
    }
}

fn fmt_gb(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

/// The text a field shows: the edit if there is one, else the current value.
pub fn shown(s: &p::CompSettings, edits: &BTreeMap<String, String>, key: &str) -> String {
    edits.get(key).cloned().unwrap_or_else(|| current(s, key))
}

fn int(key: &str, v: &str, lo: u32, hi: u32) -> Result<u32, String> {
    let n: u32 = v.trim().parse().map_err(|_| format!("{}: a whole number", label(key)))?;
    if n < lo || n > hi {
        return Err(format!("{}: {lo}–{hi}", label(key)));
    }
    Ok(n)
}

/// A deadline as typed: empty clears it; RFC 3339 or YYYY-MM-DD otherwise.
fn deadline(key: &str, v: &str) -> Result<String, String> {
    let v = v.trim();
    if v.is_empty() || chrono::DateTime::parse_from_rfc3339(v).is_ok() || chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok() {
        return Ok(v.to_string());
    }
    Err(format!("{}: RFC 3339 (2026-12-31T23:59:00Z) or YYYY-MM-DD, or empty to clear", label(key)))
}

/// The `settings` object for `comp.settings.set`: the fields whose text differs from the
/// current value, parsed. Empty when nothing changed.
pub fn patch(s: &p::CompSettings, edits: &BTreeMap<String, String>) -> Result<p::CompSettings, String> {
    let mut out = p::CompSettings::default();
    for (k, v) in edits {
        if v.trim() == current(s, k).trim() {
            continue;
        }
        match k.as_str() {
            "target" => out.target = Some(v.trim().to_string()),
            "daily_submission_cap" => out.daily_submission_cap = Some(int(k, v, 1, 100)?),
            "submission_reserve" => out.submission_reserve = Some(int(k, v, 0, 100)?),
            "auto_lb_probe" => out.auto_lb_probe = Some(v == "true"),
            // Empty or 0: no limit (the service takes 0 as "remove the limit").
            "max_probes_per_day" => out.max_probes_per_day = Some(if v.trim().is_empty() { 0 } else { int(k, v, 0, 100)? }),
            "public_code_policy" => {
                if !POLICIES.contains(&v.as_str()) {
                    return Err(format!("public code policy: {}", POLICIES.join(" | ")));
                }
                out.public_code_policy = Some(v.clone());
            }
            // Empty: the reserve stays yours all day (the service takes 24 as "remove").
            "reserve_opens_utc_hour" => out.reserve_opens_utc_hour = Some(if v.trim().is_empty() { 24 } else { int(k, v, 0, 23)? }),
            "gpu_hours_week" => {
                let g: f64 = if v.trim().is_empty() { 0.0 } else { v.trim().parse().map_err(|_| "GPU hours a week: a number".to_string())? };
                if !(0.0..=100.0).contains(&g) {
                    return Err("GPU hours a week: 0–100".into());
                }
                out.gpu_hours_week = Some(g);
            }
            "workspace_cap_gb" => {
                let g: f64 = v.trim().parse().map_err(|_| "workspace disk cap: a number of GB".to_string())?;
                if !(g > 0.0) {
                    return Err("workspace disk cap: more than 0 GB".into());
                }
                out.workspace_cap_gb = Some(g);
            }
            "deadline" => out.deadline = Some(deadline(k, v)?),
            "final_deadline" => out.final_deadline = Some(deadline(k, v)?),
            "entry_deadline" => out.entry_deadline = Some(deadline(k, v)?),
            "merger_deadline" => out.merger_deadline = Some(deadline(k, v)?),
            "out_of_scope" => out.out_of_scope = Some(v.split([',', '\n']).map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()),
            // The service checks every range again (and the ones that need its state: lanes
            // against the Kaggle sessions, verify + build lanes, the artifact cap).
            "lanes" => out.lanes = Some(int(k, v, 1, 4)?),
            "smoke_rows" => out.smoke_rows = Some(int(k, v, 100, 200_000)?),
            "target_score" => return Err("Target score: display-only for now".into()),
            k if k.starts_with("objective.") => {
                let o = out.objective.get_or_insert_with(Default::default);
                let f = |lo: f64, hi: f64, open_lo: bool| -> Result<f64, String> {
                    let x: f64 = v.trim().parse().map_err(|_| format!("{}: a number", label(k)))?;
                    let ok = if open_lo { x > lo && x <= hi } else { (lo..=hi).contains(&x) };
                    if !ok || !x.is_finite() {
                        return Err(format!("{}: {}{lo}–{hi}", label(k), if open_lo { "more than " } else { "" }));
                    }
                    Ok(x)
                };
                match &k["objective.".len()..] {
                    "verify_lanes" => o.verify_lanes = Some(int(k, v, 1, 4)?),
                    "build_lanes" => o.build_lanes = Some(int(k, v, 1, 4)?),
                    "max_candidates" => o.max_candidates = Some(int(k, v, 1, 8)?),
                    "audit_salts" => o.audit_salts = Some(int(k, v, 8, 32)?),
                    "audit_shards" => o.audit_shards = Some(int(k, v, 0, 32)?),
                    "min_rel_gain" => o.min_rel_gain = Some(f(0.0, 0.01, true)?),
                    "smoke_gate" => o.smoke_gate = Some(f(1.0, 1.5, false)?),
                    "build_budget_s" => o.build_budget_s = Some(int(k, v, 600, 43_200)? as u64),
                    "desktop_artifact_cap_mb" => o.desktop_artifact_cap_mb = Some(int(k, v, 1, 100_000)? as u64),
                    t => match t.strip_prefix("targets.") {
                        Some(task) => {
                            let x = f(0.0, f64::MAX, true)?;
                            // Targets go as one map: the current ones plus this edit.
                            let mut all = s.objective.as_ref().and_then(|o| o.targets.clone()).unwrap_or_default();
                            if let Some(prev) = &o.targets {
                                all.extend(prev.clone());
                            }
                            all.insert(task.to_string(), x);
                            o.targets = Some(all);
                        }
                        None => return Err(format!("unknown setting {k}")),
                    },
                }
            }
            k if k.starts_with("code.") => {
                let c = out.code.get_or_insert_with(Default::default);
                match &k["code.".len()..] {
                    "hidden_rows" => c.hidden_rows = Some(v.trim().parse().ok().filter(|n: &u64| *n > 0).ok_or_else(|| format!("{}: a whole number above 0", label(k)))?),
                    "runtime_noise_s" => {
                        let x: f64 = v.trim().parse().map_err(|_| format!("{}: a number of seconds", label(k)))?;
                        if !(0.0..=3600.0).contains(&x) {
                            return Err(format!("{}: 0–3600", label(k)));
                        }
                        c.runtime_noise_s = Some(x);
                    }
                    "package_reserve_h" => {
                        let x: f64 = v.trim().parse().map_err(|_| format!("{}: a number of hours", label(k)))?;
                        if !(0.0..=9.0).contains(&x) {
                            return Err(format!("{}: 0–9", label(k)));
                        }
                        c.package_reserve_h = Some(x);
                    }
                    _ => return Err(format!("{}: not editable", label(k))),
                }
            }
            k => {
                let Some((role, f)) = k.split_once('.').filter(|(r, _)| cat::role(r).is_some()) else {
                    return Err(format!("unknown setting {k}"));
                };
                let d = cat::role(role).expect("checked");
                let rp = out.roles.entry(role.to_string()).or_default();
                match f {
                    "model" if !v.trim().is_empty() => {
                        if cat::lookup(v).is_none() {
                            return Err(format!("{} model: {} is not a known model", d.label, v.trim()));
                        }
                        rp.model = Some(v.trim().to_string());
                    }
                    "effort" => {
                        if !EFFORTS.contains(&v.as_str()) {
                            return Err(format!("{} effort: {}", d.label, EFFORTS.join(" | ")));
                        }
                        rp.effort = Some(v.clone());
                    }
                    "max_turns" if d.max_turns.is_some() && !d.fixed_turns => rp.max_turns = Some(int(k, v, 1, 10_000)?),
                    "inherit" => rp.inherit = v == "true",
                    _ => return Err(format!("unknown setting {k}")),
                }
            }
        }
    }
    // An effort must suit the model it will run with (the edited one, else the current one).
    for (role, rp) in &out.roles {
        if let Some(e) = &rp.effort {
            let model = rp.model.clone().unwrap_or_else(|| current(s, &format!("{role}.model")));
            if !cat::effort_ok(&model, e) {
                return Err(format!("{}: {} doesn't take effort {e}", cat::role(role).map_or(role.as_str(), |d| d.label), cat::display(&model)));
            }
        }
    }
    out.roles.retain(|_, r| r != &p::RolePatch::default());
    Ok(out)
}

pub fn is_empty(c: &p::CompSettings) -> bool {
    c == &p::CompSettings::default()
}

/// Automatic LB probes turn on with this patch: how many the harness may then submit a day
/// on its own (the daily cap minus the reserve, after the patch).
pub fn probes_turned_on(s: &p::CompSettings, patch: &p::CompSettings) -> Option<u32> {
    let on_before = s.auto_lb_probe.unwrap_or(false);
    if on_before || patch.auto_lb_probe != Some(true) {
        return None;
    }
    let cap = patch.daily_submission_cap.or(s.daily_submission_cap).unwrap_or(0);
    let reserve = patch.submission_reserve.or(s.submission_reserve).unwrap_or(0);
    let budget = cap.saturating_sub(reserve);
    Some(match patch.max_probes_per_day.or(s.max_probes_per_day).filter(|&m| m > 0) {
        Some(m) => budget.min(m),
        None => budget,
    })
}

/// Before/after of the changed fields, for the confirmation dialog.
pub fn before_after(s: &p::CompSettings, patch: &p::CompSettings) -> (Value, Value) {
    let after = serde_json::to_value(patch).unwrap_or_default();
    let before_all = serde_json::to_value(s).unwrap_or_default();
    let mut before = serde_json::Map::new();
    if let Value::Object(o) = &after {
        for (k, v) in o {
            if k == "objective" || k == "code" {
                let mut f = serde_json::Map::new();
                if let Value::Object(fo) = v {
                    for fk in fo.keys() {
                        f.insert(fk.clone(), before_all[k][fk].clone());
                    }
                }
                before.insert(k.clone(), Value::Object(f));
                continue;
            }
            if k == "roles" {
                let mut roles = serde_json::Map::new();
                if let Value::Object(ro) = v {
                    for (role, fields) in ro {
                        let mut f = serde_json::Map::new();
                        if let Value::Object(fo) = fields {
                            for fk in fo.keys() {
                                f.insert(fk.clone(), before_all["roles"][role][fk].clone());
                            }
                        }
                        roles.insert(role.clone(), Value::Object(f));
                    }
                }
                before.insert(k.clone(), Value::Object(roles));
            } else {
                before.insert(k.clone(), before_all.get(k).cloned().unwrap_or(Value::Null));
            }
        }
    }
    (Value::Object(before), after)
}

pub fn label(key: &str) -> String {
    match key {
        "target" => "Target".into(),
        "daily_submission_cap" => "Daily submission cap".into(),
        "submission_reserve" => "Submission reserve".into(),
        "auto_lb_probe" => "Automatic LB probes".into(),
        "max_probes_per_day" => "Probe limit per day".into(),
        "reserve_opens_utc_hour" => "Reserve opens at (UTC)".into(),
        "gpu_hours_week" => "Kaggle GPU hours a week".into(),
        "public_code_policy" => "Public code".into(),
        "workspace_cap_gb" => "Workspace disk cap".into(),
        "out_of_scope" => "Out of scope".into(),
        "lanes" => "Experiment lanes".into(),
        "smoke_rows" => "Smoke rows".into(),
        "target_score" => "Target score".into(),
        "objective.verify_lanes" => "Verify lanes".into(),
        "objective.build_lanes" => "Build lanes".into(),
        "objective.max_candidates" => "Candidates per build".into(),
        "objective.audit_salts" => "Audit salts".into(),
        "objective.audit_shards" => "Audit shards".into(),
        "objective.min_rel_gain" => "Minimum relative gain".into(),
        "objective.smoke_gate" => "Smoke gate".into(),
        "objective.build_budget_s" => "Build budget".into(),
        "objective.desktop_artifact_cap_mb" => "Largest artifact download".into(),
        "code.hidden_rows" => "Hidden test rows".into(),
        "code.runtime_noise_s" => "Runtime noise".into(),
        "code.package_reserve_h" => "Package reserve".into(),
        k if k.starts_with("objective.targets.") => format!("Target cost: {}", &k["objective.targets.".len()..]),
        k => DEADLINES.iter().find(|d| d.0 == k).map(|d| d.1.to_string()).unwrap_or_else(|| match k.split_once('.') {
            Some((r, "max_turns")) => format!("{} max turns", role_label(r)),
            Some((r, "inherit")) => format!("{} reset to the default", role_label(r)),
            Some((r, f)) => format!("{} {f}", role_label(r)),
            None => k.to_string(),
        }),
    }
}

pub fn role_label(r: &str) -> String {
    cat::role(r).map(|d| d.label.to_string()).unwrap_or_else(|| crate::fmt::cap(r))
}

/// The edits one picker choice makes for `role`: a model (plus, when the effort shown doesn't
/// suit it, the nearest effort it takes, as the CLI would silently do), or an effort.
pub fn pick_edits(role: &str, shown_effort: &str, model: Option<&str>, effort: Option<&str>) -> Vec<(String, String)> {
    let mut v = vec![];
    if let Some(m) = model {
        v.push((format!("{role}.model"), m.to_string()));
        if effort.is_none() && !shown_effort.is_empty() && !cat::effort_ok(m, shown_effort) {
            v.push((format!("{role}.effort"), cat::clamp_effort(m, shown_effort)));
        }
    }
    if let Some(e) = effort {
        v.push((format!("{role}.effort"), e.to_string()));
    }
    if !v.is_empty() {
        v.push((format!("{role}.inherit"), "false".into()));
    }
    v
}

/// Where a role's value comes from, in words (the picker's source tag).
pub fn source_word(src: &str) -> String {
    match src.split(':').collect::<Vec<_>>().as_slice() {
        ["comp"] => "This competition".into(),
        ["global"] => "Global default".into(),
        ["builtin"] => "Built-in".into(),
        ["fixed"] => "Fixed".into(),
        ["inherited", parent, ..] => format!("As {}", role_label(parent).to_lowercase()),
        _ => src.to_string(),
    }
}

/// A view of the global defaults as [`p::CompSettings`], so the global page reuses
/// [`patch`] and [`shown`].
pub fn settings_of_roles(rows: &[cat::RoleRow]) -> p::CompSettings {
    p::CompSettings {
        roles: rows.iter().map(|r| (r.role.clone(), p::RolePatch { model: Some(r.model.clone()), effort: Some(r.effort.clone()), max_turns: r.max_turns, ..Default::default() })).collect(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view() -> p::CompSettings {
        serde_json::from_value(json!({"target": "top 10%", "daily_submission_cap": 10, "submission_reserve": 1, "auto_lb_probe": false, "public_code_policy": "ideas_only", "workspace_cap_gb": 20.0, "deadline": "2026-12-31", "out_of_scope": ["external data"],
            "roles": {"experimenter": {"model": "sonnet", "effort": "high", "max_turns": 60}, "strategist": {"model": "opus", "effort": "high", "max_turns": 30}, "auditor": {"model": "sonnet", "effort": "medium", "max_turns": 20}}})).unwrap()
    }

    fn ed(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// The late window and the GPU budget: typed values, empty meaning "never" / CPU only.
    #[test]
    fn late_window_and_gpu_fields() {
        let s = p::CompSettings { reserve_opens_utc_hour: Some(20), gpu_hours_week: Some(0.0), ..Default::default() };
        assert_eq!(current(&s, "reserve_opens_utc_hour"), "20");
        let pt = patch(&s, &ed(&[("reserve_opens_utc_hour", ""), ("gpu_hours_week", "20")])).unwrap();
        assert_eq!((pt.reserve_opens_utc_hour, pt.gpu_hours_week), (Some(24), Some(20.0)), "empty removes the window");
        assert!(patch(&s, &ed(&[("reserve_opens_utc_hour", "25")])).is_err());
        assert!(patch(&s, &ed(&[("gpu_hours_week", "-1")])).is_err());
    }

    #[test]
    fn only_changed_fields_are_sent() {
        let s = view();
        assert!(is_empty(&patch(&s, &ed(&[("daily_submission_cap", "10"), ("workspace_cap_gb", "20"), ("experimenter.model", "sonnet")])).unwrap()));
        let pt = patch(&s, &ed(&[("daily_submission_cap", "5"), ("experimenter.effort", "max"), ("auditor.max_turns", "20"), ("deadline", "")])).unwrap();
        let v = serde_json::to_value(&pt).unwrap();
        assert_eq!(v, json!({"daily_submission_cap": 5, "deadline": "", "roles": {"experimenter": {"effort": "max"}}}));
    }

    #[test]
    fn values_are_checked_before_sending() {
        let s = view();
        assert!(patch(&s, &ed(&[("daily_submission_cap", "0")])).unwrap_err().contains("1–100"));
        assert!(patch(&s, &ed(&[("submission_reserve", "two")])).is_err());
        assert!(patch(&s, &ed(&[("workspace_cap_gb", "-1")])).is_err());
        assert!(patch(&s, &ed(&[("deadline", "next friday")])).unwrap_err().contains("RFC 3339"));
        assert!(patch(&s, &ed(&[("strategist.effort", "huge")])).is_err());
        assert!(patch(&s, &ed(&[("public_code_policy", "anything")])).is_err());
        assert_eq!(patch(&s, &ed(&[("final_deadline", "2026-12-24T23:59:00Z")])).unwrap().final_deadline.as_deref(), Some("2026-12-24T23:59:00Z"));
        assert_eq!(patch(&s, &ed(&[("out_of_scope", "external data, pseudo-labels\nleaks")])).unwrap().out_of_scope.unwrap(), vec!["external data", "pseudo-labels", "leaks"]);
    }

    #[test]
    fn probes_on_counts_cap_minus_reserve() {
        let s = view();
        let pt = patch(&s, &ed(&[("auto_lb_probe", "true")])).unwrap();
        assert_eq!(probes_turned_on(&s, &pt), Some(9));
        let pt = patch(&s, &ed(&[("auto_lb_probe", "true"), ("daily_submission_cap", "5"), ("submission_reserve", "2")])).unwrap();
        assert_eq!(probes_turned_on(&s, &pt), Some(3));
        // Turning it off, or leaving it, is not an increase.
        assert_eq!(probes_turned_on(&s, &patch(&s, &ed(&[("daily_submission_cap", "4")])).unwrap()), None);
        let mut on = s.clone();
        on.auto_lb_probe = Some(true);
        assert_eq!(probes_turned_on(&on, &patch(&on, &ed(&[("auto_lb_probe", "false")])).unwrap()), None);
    }

    /// Contract fields: the same ranges as the service, sent nested, the pinned ones refused.
    #[test]
    fn contract_fields_are_checked() {
        let mut s = view();
        s.lanes = Some(2);
        s.objective = Some(p::ObjectiveSettings { audit_salts: Some(8), min_rel_gain: Some(1e-9), smoke_gate: Some(1.02), targets: Some([("a".to_string(), 40.0)].into()), tasks: vec!["a".into(), "b".into()], ..Default::default() });
        s.code = Some(p::CodeSettings { package_reserve_h: Some(1.5), internet: Some(false), ..Default::default() });
        assert_eq!(current(&s, "objective.min_rel_gain"), "1e-9");
        assert!(patch(&s, &ed(&[("lanes", "5")])).unwrap_err().contains("1–4"));
        assert!(patch(&s, &ed(&[("smoke_rows", "10")])).is_err());
        assert!(patch(&s, &ed(&[("objective.audit_salts", "7")])).unwrap_err().contains("8–32"));
        assert!(patch(&s, &ed(&[("objective.min_rel_gain", "0")])).unwrap_err().contains("more than"));
        assert!(patch(&s, &ed(&[("objective.smoke_gate", "1.6")])).is_err());
        assert!(patch(&s, &ed(&[("code.internet", "true")])).unwrap_err().contains("not editable"));
        assert!(patch(&s, &ed(&[("target_score", "0.9")])).unwrap_err().contains("display-only"));
        let pt = patch(&s, &ed(&[("objective.smoke_gate", "1.05"), ("objective.targets.b", "12.5"), ("code.package_reserve_h", "2")])).unwrap();
        assert_eq!(serde_json::to_value(&pt).unwrap(), json!({"objective": {"smoke_gate": 1.05, "targets": {"a": 40.0, "b": 12.5}}, "code": {"package_reserve_h": 2.0}}));
        let (b, a) = before_after(&s, &pt);
        assert_eq!(b["objective"]["smoke_gate"], json!(1.02));
        assert_eq!(a["code"]["package_reserve_h"], json!(2.0));
        assert_eq!(label("objective.targets.b"), "Target cost: b");
    }

    /// The picker's choices become edits; the patch checks them against the catalogue.
    #[test]
    fn picker_edits_and_role_checks() {
        let s = view();
        // Choosing Opus 4.6 while the effort shown is xhigh also moves the effort to high.
        let e = pick_edits("experimenter", "xhigh", Some("claude-opus-4-6"), None);
        assert_eq!(e[..2], [("experimenter.model".to_string(), "claude-opus-4-6".to_string()), ("experimenter.effort".to_string(), "high".to_string())]);
        let mut sx = s.clone();
        sx.roles.get_mut("experimenter").unwrap().effort = Some("xhigh".into());
        let pt = patch(&sx, &e.into_iter().collect()).unwrap();
        assert_eq!(serde_json::to_value(&pt).unwrap(), json!({"roles": {"experimenter": {"model": "claude-opus-4-6", "effort": "high"}}}));
        // An effort the model (edited or current) doesn't take is refused before sending.
        assert!(patch(&s, &ed(&[("experimenter.model", "claude-sonnet-4-6"), ("experimenter.effort", "xhigh")])).unwrap_err().contains("doesn't take effort xhigh"));
        assert!(patch(&s, &ed(&[("strategist.model", "opus-ish")])).unwrap_err().contains("not a known model"));
        // New roles, inherit, and the fixed digester turns.
        assert_eq!(patch(&s, &ed(&[("researcher_light.model", "claude-haiku-4-5")])).unwrap().roles["researcher_light"].model.as_deref(), Some("claude-haiku-4-5"));
        assert!(patch(&s, &ed(&[("auditor.inherit", "true")])).unwrap().roles["auditor"].inherit);
        assert!(patch(&s, &ed(&[("digester.max_turns", "9")])).is_err());
        assert!(comp_roles().all(|r| r != "interviewer") && all_roles().any(|r| r == "interviewer"));
        assert_eq!(source_word("inherited:strategist:global"), "As strategist");
        assert_eq!(label("strategist_fresh.model"), "Fresh-eyes strategist model");
    }

    #[test]
    fn before_after_rows_cover_the_change() {
        let s = view();
        let pt = patch(&s, &ed(&[("auto_lb_probe", "true"), ("strategist.model", "haiku")])).unwrap();
        let (b, a) = before_after(&s, &pt);
        assert_eq!(b, json!({"auto_lb_probe": false, "roles": {"strategist": {"model": "opus"}}}));
        assert_eq!(a, json!({"auto_lb_probe": true, "roles": {"strategist": {"model": "haiku"}}}));
        assert_eq!(shown(&s, &ed(&[("target", "top 5%")]), "target"), "top 5%");
        assert_eq!(shown(&s, &BTreeMap::new(), "experimenter.max_turns"), "60");
        assert_eq!(label("final_deadline"), "Final submission deadline");
        assert_eq!(label("auditor.max_turns"), "Auditor max turns");
    }
}
