//! The competition settings editor's model (G15): what `comp.settings.get` shows, the text the
//! user types per field, and the patch `comp.settings.set` gets: only the fields that changed,
//! parsed and range-checked like the service does. Pure, so it is tested without a window.

use hk_proto as p;
use serde_json::Value;
use std::collections::BTreeMap;

pub const ROLES: [&str; 3] = ["experimenter", "strategist", "auditor"];
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub const POLICIES: [&str; 2] = ["ideas_only", "ensemble_allowed"];
/// Models offered in the role pickers (the current one is always offered too).
pub const MODELS: [&str; 3] = ["opus", "sonnet", "haiku"];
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
        k => match k.split_once('.') {
            Some((role, f)) => {
                let r = s.roles.get(role);
                match f {
                    "model" => r.and_then(|r| r.model.clone()).unwrap_or_default(),
                    "effort" => r.and_then(|r| r.effort.clone()).unwrap_or_default(),
                    "max_turns" => r.and_then(|r| r.max_turns).map(|t| t.to_string()).unwrap_or_default(),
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
            k => {
                let Some((role, f)) = k.split_once('.').filter(|(r, _)| ROLES.contains(r)) else {
                    return Err(format!("unknown setting {k}"));
                };
                let rp = out.roles.entry(role.to_string()).or_default();
                match f {
                    "model" if !v.trim().is_empty() => rp.model = Some(v.trim().to_string()),
                    "effort" => {
                        if !EFFORTS.contains(&v.as_str()) {
                            return Err(format!("{role} effort: {}", EFFORTS.join(" | ")));
                        }
                        rp.effort = Some(v.clone());
                    }
                    "max_turns" => rp.max_turns = Some(int(k, v, 1, 500)?),
                    _ => return Err(format!("unknown setting {k}")),
                }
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
        k => DEADLINES.iter().find(|d| d.0 == k).map(|d| d.1.to_string()).unwrap_or_else(|| match k.split_once('.') {
            Some((r, "max_turns")) => format!("{} max turns", crate::fmt::cap(r)),
            Some((r, f)) => format!("{} {f}", crate::fmt::cap(r)),
            None => k.to_string(),
        }),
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
