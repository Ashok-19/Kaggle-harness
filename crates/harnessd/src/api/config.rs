//! Configuration the app edits: competition settings and the source allowlist, local compute
//! limits, usage pacing, Slack settings and secrets. Files live under the service's home and
//! are written the way the CLI writes them (validated, atomically; secrets mode 0600).
//!
//! Confirmation tiers (same rule as `/hk`): raising compute limits, the usage share or cap,
//! autonomy (auto LB probes, a smaller submission reserve, a bigger cap, a bigger model or
//! effort) or the allowlist needs `confirm: true`; lowering takes one call.

use super::{bad, check_rev, confirm_tier, conv, Api, ApiErr, R};
use crate::limits::{self, Limits, LimitsCfg};
use crate::model::{AllowedSource, Comp, PublicCodePolicy, SourceKind};
use crate::usage::UsageCfg;
use hk_proto::{self as p, kinds, topics};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------- competition settings ----------

fn policy_s(p: Option<PublicCodePolicy>) -> Option<String> {
    p.map(|x| match x {
        PublicCodePolicy::IdeasOnly => "ideas_only".to_string(),
        PublicCodePolicy::EnsembleAllowed => "ensemble_allowed".to_string(),
    })
}

fn settings_of(c: &Comp) -> p::CompSettings {
    let role = |r: &crate::model::RoleCfg| p::RolePatch { model: Some(r.model.clone()), effort: Some(r.effort.clone()), max_turns: Some(r.max_turns) };
    p::CompSettings {
        target: Some(c.target.clone()),
        daily_submission_cap: Some(c.daily_submission_cap),
        submission_reserve: Some(c.autonomy.submission_reserve),
        auto_lb_probe: Some(c.autonomy.auto_lb_probe),
        max_probes_per_day: c.autonomy.max_probes_per_day,
        reserve_opens_utc_hour: c.autonomy.reserve_opens_utc_hour,
        gpu_hours_week: Some(c.gpu_hours_week),
        public_code_policy: policy_s(c.public_code_policy),
        workspace_cap_gb: Some(c.workspace_cap_gb),
        deadline: c.deadline.clone(),
        final_deadline: c.final_deadline.clone(),
        entry_deadline: c.entry_deadline.clone(),
        merger_deadline: c.merger_deadline.clone(),
        out_of_scope: Some(c.out_of_scope.clone()),
        roles: [("experimenter", role(&c.roles.experimenter)), ("strategist", role(&c.roles.strategist)), ("auditor", role(&c.roles.auditor))].into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
    }
}

pub fn settings_get(api: &Arc<Api>, s: p::Slug) -> R<p::SettingsView> {
    let ws = api.ws(&s.slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    Ok(p::SettingsView { slug: s.slug, settings: settings_of(&c), allowed_sources: conv(&c.allowed_sources)?, rev: super::rev_file(&ws.comp_json()) })
}

fn model_rank(m: &str) -> u8 {
    let m = m.to_lowercase();
    if m.contains("opus") || m.contains("fable") { 3 } else if m.contains("sonnet") { 2 } else if m.contains("haiku") { 1 } else { 2 }
}

fn effort_rank(e: &str) -> u8 {
    match e {
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        "xhigh" => 4,
        "max" => 5,
        _ => 2,
    }
}

/// What in this change raises spend or autonomy (empty: nothing).
pub fn settings_raises(old: &Comp, new: &Comp) -> Vec<String> {
    let mut v = vec![];
    if new.autonomy.auto_lb_probe && !old.autonomy.auto_lb_probe {
        v.push("automatic LB probes on".to_string());
    }
    let probes = |c: &Comp| c.autonomy.max_probes_per_day.unwrap_or(u32::MAX);
    if new.autonomy.auto_lb_probe && probes(new) > probes(old) {
        let s = |c: &Comp| c.autonomy.max_probes_per_day.map(|m| m.to_string()).unwrap_or_else(|| "no limit".into());
        v.push(format!("automatic probe limit {} → {}", s(old), s(new)));
    }
    let opens = |c: &Comp| c.autonomy.reserve_opens_utc_hour.unwrap_or(24);
    if new.autonomy.auto_lb_probe && opens(new) < opens(old) {
        v.push(format!("reserve opens to automatic probes from {:02}:00 UTC", opens(new)));
    }
    if new.gpu_hours_week > old.gpu_hours_week {
        v.push(format!("GPU {} → {} h/week", old.gpu_hours_week, new.gpu_hours_week));
    }
    if new.autonomy.submission_reserve < old.autonomy.submission_reserve {
        v.push(format!("submission reserve {} → {}", old.autonomy.submission_reserve, new.autonomy.submission_reserve));
    }
    if new.daily_submission_cap > old.daily_submission_cap {
        v.push(format!("daily submission cap {} → {}", old.daily_submission_cap, new.daily_submission_cap));
    }
    if new.workspace_cap_gb > old.workspace_cap_gb {
        v.push(format!("workspace cap {} → {} GB", old.workspace_cap_gb, new.workspace_cap_gb));
    }
    if old.public_code_policy != Some(PublicCodePolicy::EnsembleAllowed) && new.public_code_policy == Some(PublicCodePolicy::EnsembleAllowed) {
        v.push("public code may be ensembled".to_string());
    }
    for (name, o, n) in [("experimenter", &old.roles.experimenter, &new.roles.experimenter), ("strategist", &old.roles.strategist, &new.roles.strategist), ("auditor", &old.roles.auditor, &new.roles.auditor)] {
        if model_rank(&n.model) > model_rank(&o.model) || effort_rank(&n.effort) > effort_rank(&o.effort) || n.max_turns > o.max_turns {
            v.push(format!("{name} {}/{}/{} → {}/{}/{}", o.model, o.effort, o.max_turns, n.model, n.effort, n.max_turns));
        }
    }
    v
}

pub async fn settings_set(api: &Arc<Api>, pp: p::SettingsSetParams) -> R<p::SettingsView> {
    let _l = api.cfg_lock.lock().await;
    let ws = api.ws_mut(&pp.slug)?;
    check_rev(&pp.m, &super::rev_file(&ws.comp_json()))?;
    let old = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let mut c = old.clone();
    let s = &pp.settings;
    if let Some(v) = &s.target {
        c.target = v.clone();
    }
    if let Some(v) = s.daily_submission_cap {
        if v == 0 || v > 100 {
            return Err(bad("daily_submission_cap must be 1..100"));
        }
        c.daily_submission_cap = v;
    }
    if let Some(v) = s.submission_reserve {
        c.autonomy.submission_reserve = v;
    }
    if let Some(v) = s.auto_lb_probe {
        c.autonomy.auto_lb_probe = v;
    }
    if let Some(v) = s.max_probes_per_day {
        c.autonomy.max_probes_per_day = (v > 0).then_some(v);
    }
    if let Some(v) = s.reserve_opens_utc_hour {
        if v > 24 {
            return Err(bad("reserve_opens_utc_hour must be 0..23 (24 removes it)"));
        }
        c.autonomy.reserve_opens_utc_hour = (v < 24).then_some(v);
    }
    if let Some(v) = s.gpu_hours_week {
        if !(0.0..=100.0).contains(&v) {
            return Err(bad("gpu_hours_week must be 0..100"));
        }
        c.gpu_hours_week = v;
    }
    if let Some(v) = &s.public_code_policy {
        c.public_code_policy = Some(match v.replace('-', "_").as_str() {
            "ideas_only" => PublicCodePolicy::IdeasOnly,
            "ensemble_allowed" => PublicCodePolicy::EnsembleAllowed,
            other => return Err(bad(format!("public_code_policy: ideas_only | ensemble_allowed, not {other}"))),
        });
    }
    if let Some(v) = s.workspace_cap_gb {
        if !(v > 0.0) {
            return Err(bad("workspace_cap_gb must be positive"));
        }
        c.workspace_cap_gb = v;
    }
    for (field, val) in [(&mut c.deadline, &s.deadline), (&mut c.final_deadline, &s.final_deadline), (&mut c.entry_deadline, &s.entry_deadline), (&mut c.merger_deadline, &s.merger_deadline)] {
        if let Some(v) = val {
            if !v.is_empty() && crate::daemon::parse_deadline(v).is_none() {
                return Err(bad(format!("'{v}' is not a deadline (RFC 3339 or YYYY-MM-DD)")));
            }
            *field = (!v.is_empty()).then(|| v.clone());
        }
    }
    if let Some(v) = &s.out_of_scope {
        c.out_of_scope = v.clone();
    }
    for (name, r) in &s.roles {
        let cfg = match name.as_str() {
            "experimenter" => &mut c.roles.experimenter,
            "strategist" => &mut c.roles.strategist,
            "auditor" => &mut c.roles.auditor,
            other => return Err(bad(format!("unknown role {other}"))),
        };
        if let Some(m) = &r.model {
            cfg.model = m.clone();
        }
        if let Some(e) = &r.effort {
            if !["low", "medium", "high", "xhigh", "max"].contains(&e.as_str()) {
                return Err(bad(format!("effort: low | medium | high | xhigh | max, not {e}")));
            }
            cfg.effort = e.clone();
        }
        if let Some(t) = r.max_turns {
            cfg.max_turns = t.clamp(1, 500);
        }
    }
    let raises = settings_raises(&old, &c);
    confirm_tier(&pp.m, (!raises.is_empty()).then(|| (format!("Raise {}: {}?", ws.slug, raises.join("; ")), serde_json::to_value(settings_of(&old)).unwrap_or_default(), serde_json::to_value(settings_of(&c)).unwrap_or_default())))?;
    crate::store::save_json(&ws.comp_json(), &c).map_err(ApiErr::from)?;
    if old.approved {
        // The human-readable twin follows the contract.
        let _ = std::fs::write(ws.mission_md(), crate::ops::mission_md(&c));
    }
    let _ = crate::ops::event(&ws, "settings_changed", json!({"via": "app", "settings": pp.settings}));
    api.publish(topics::COMP, kinds::COMP_CHANGED, Some(&ws.slug), json!({"what": "settings"}));
    api.sup.wake(&ws.slug);
    settings_get(api, p::Slug { slug: pp.slug })
}

pub async fn allow(api: &Arc<Api>, pp: p::AllowParams) -> R<p::SettingsView> {
    let _l = api.cfg_lock.lock().await;
    let ws = api.ws_mut(&pp.slug)?;
    check_rev(&pp.m, &super::rev_file(&ws.comp_json()))?;
    if pp.remove {
        let mut c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
        let n = c.allowed_sources.len();
        c.allowed_sources.retain(|a| a.reference != pp.source.reference);
        if c.allowed_sources.len() == n {
            return Err(super::not_found(format!("{} is not on the allowlist", pp.source.reference)));
        }
        crate::store::save_json(&ws.comp_json(), &c).map_err(ApiErr::from)?;
        let _ = crate::ops::event(&ws, "source_disallowed", json!({"ref": pp.source.reference, "via": "app"}));
    } else {
        let kind: SourceKind = serde_json::from_value(json!(pp.source.kind)).map_err(|_| bad("kind: dataset | model | competition | kernel"))?;
        confirm_tier(&pp.m, Some((format!("Allow {} {} ({}) in {} kernels?", pp.source.kind, pp.source.reference, pp.source.licence, ws.slug), json!(null), serde_json::to_value(&pp.source).unwrap_or_default())))?;
        crate::ops::allow_source(&ws, AllowedSource { reference: pp.source.reference.clone(), kind, licence: pp.source.licence.clone(), note: pp.source.note.clone() }).map_err(|e| bad(format!("{e:#}")))?;
    }
    api.publish(topics::COMP, kinds::COMP_CHANGED, Some(&ws.slug), json!({"what": "allowed_sources"}));
    settings_get(api, p::Slug { slug: pp.slug })
}

// ---------- limits ----------

pub fn limits_path(home: &Path) -> PathBuf {
    home.join("limits.json")
}

pub fn load_limits(home: &Path) -> R<LimitsCfg> {
    let p = limits_path(home);
    if !p.exists() {
        return Ok(LimitsCfg::default());
    }
    let c: LimitsCfg = crate::store::load_json(&p).map_err(ApiErr::from)?;
    Ok(c)
}

fn save_limits(home: &Path, c: &LimitsCfg) -> R<()> {
    limits::validate(c).map_err(|e| bad(format!("{e:#}")))?;
    crate::paths::ensure_dir(home).map_err(ApiErr::from)?;
    crate::store::save_json(&limits_path(home), c).map_err(ApiErr::from)
}

fn pl(l: &Limits) -> p::Limits {
    conv(l).unwrap_or_default()
}

pub fn apply_patch(l: &mut Limits, pt: &p::LimitsPatch) {
    if let Some(v) = pt.cpus {
        l.cpus = v;
    }
    if let Some(v) = pt.memory_gb {
        l.memory_gb = v;
    }
    if let Some(v) = pt.gpu {
        l.gpu = v;
    }
    if let Some(v) = pt.gpu_mem_mb {
        l.gpu_mem_mb = v;
    }
    if let Some(v) = pt.tasks {
        l.tasks = v;
    }
    if let Some(v) = pt.work_disk_gb {
        l.work_disk_gb = v;
    }
    if let Some(v) = pt.tmp_mb {
        l.tmp_mb = v;
    }
}

fn on_battery() -> bool {
    limits::on_battery(&limits::power_supply_dir())
}

fn active(c: &LimitsCfg) -> (String, Limits) {
    limits::active_with_power(c, chrono::Utc::now(), on_battery())
}

pub fn limits_get(api: &Arc<Api>) -> R<p::LimitsView> {
    let c = load_limits(&api.home)?;
    let (name, l) = active(&c);
    Ok(p::LimitsView {
        default: pl(&c.default),
        windows: c.windows.iter().map(|w| p::LimitsWindow { name: w.name.clone(), days: w.days.clone(), start: w.start.clone(), end: w.end.clone(), limits: pl(&w.limits) }).collect(),
        override_: c.override_.as_ref().filter(|o| o.expires_at > chrono::Utc::now()).map(|o| p::LimitsOverride { profile: o.profile.clone(), limits: pl(&o.limits), expires_at: super::ts_s(&o.expires_at), set_via: o.set_via.clone() }),
        battery: (!c.battery_off).then(|| pl(&limits::battery_limits(&c))),
        battery_derived: c.battery.is_none(),
        battery_off: c.battery_off,
        on_battery: on_battery(),
        active_name: name,
        active_text: limits::describe(&l),
        active: pl(&l),
        rev: super::rev_file(&limits_path(&api.home)),
        adaptive: crate::adaptive::status(),
    })
}

/// Save `new` if the change is allowed; `before`/`after` are the limits in force now.
async fn limits_change(api: &Arc<Api>, mu: &p::Mutation, what: &str, f: impl FnOnce(&mut LimitsCfg) -> R<()>) -> R<p::LimitsView> {
    let _l = api.cfg_lock.lock().await;
    check_rev(mu, &super::rev_file(&limits_path(&api.home)))?;
    let old = load_limits(&api.home)?;
    let mut c = old.clone();
    f(&mut c)?;
    limits::validate(&c).map_err(|e| bad(format!("{e:#}")))?;
    let (bn, b) = active(&old);
    let (an, a) = active(&c);
    // A raise of what applies now, or of a profile that applies at other times.
    let raised_profile = limits::is_raise(&old.default, &c.default)
        || c.windows.iter().any(|w| old.windows.iter().find(|o| o.name == w.name).map(|o| limits::is_raise(&o.limits, &w.limits)).unwrap_or_else(|| limits::is_raise(&old.default, &w.limits)))
        || (!c.battery_off && (old.battery_off || limits::is_raise(&limits::battery_limits(&old), &limits::battery_limits(&c))))
        || c.override_.as_ref().map(|o| limits::is_raise(&b, &o.limits) && old.override_.as_ref() != Some(o)).unwrap_or(false);
    if limits::is_raise(&b, &a) || raised_profile {
        let after_txt = if limits::is_raise(&b, &a) { format!("{an}: {}", limits::describe(&a)) } else { what.to_string() };
        confirm_tier(mu, Some((format!("Raise local compute limits ({after_txt})?"), json!({"name": bn, "limits": pl(&b)}), json!({"name": an, "limits": pl(&a), "change": what}))))?;
    }
    save_limits(&api.home, &c)?;
    api.publish(topics::LIMITS, kinds::LIMITS_CHANGED, None, json!({"what": what, "active": an}));
    limits_get(api)
}

pub async fn limits_set(api: &Arc<Api>, pp: p::LimitsSetParams) -> R<p::LimitsView> {
    limits_change(api, &pp.m, "default profile", |c| {
        apply_patch(&mut c.default, &pp.limits);
        Ok(())
    })
    .await
}

pub async fn window_upsert(api: &Arc<Api>, pp: p::WindowUpsertParams) -> R<p::LimitsView> {
    let name = pp.name.trim().to_string();
    if name.is_empty() || name == "default" || name == "battery" {
        return Err(bad("a window needs a name (not default or battery)"));
    }
    limits::parse_hm(&pp.start).map_err(|e| bad(format!("{e:#}")))?;
    limits::parse_hm(&pp.end).map_err(|e| bad(format!("{e:#}")))?;
    let days = if pp.days.is_empty() { vec![] } else { limits::parse_days(&pp.days.join(",")).map_err(|e| bad(format!("{e:#}")))? };
    limits_change(api, &pp.m, &format!("window {name}"), |c| {
        let mut lim = c.windows.iter().find(|w| w.name == name).map(|w| w.limits.clone()).unwrap_or_else(|| c.default.clone());
        apply_patch(&mut lim, &pp.limits);
        let w = limits::Window { name: name.clone(), days, start: pp.start.clone(), end: pp.end.clone(), limits: lim };
        match c.windows.iter_mut().find(|x| x.name == name) {
            Some(x) => *x = w,
            None => c.windows.push(w),
        }
        Ok(())
    })
    .await
}

pub async fn window_rm(api: &Arc<Api>, pp: p::WindowRmParams) -> R<p::LimitsView> {
    limits_change(api, &pp.m, &format!("remove window {}", pp.name), |c| {
        let n = c.windows.len();
        c.windows.retain(|w| w.name != pp.name);
        if c.windows.len() == n {
            return Err(super::not_found(format!("no window {}", pp.name)));
        }
        Ok(())
    })
    .await
}

pub async fn limits_override(api: &Arc<Api>, pp: p::OverrideParams) -> R<p::LimitsView> {
    let what = if pp.clear { "end the override".to_string() } else { format!("override {}", pp.profile.as_deref().unwrap_or("custom")) };
    limits_change(api, &pp.m, &what, |c| {
        if pp.clear {
            c.override_ = None;
            return Ok(());
        }
        let now = chrono::Utc::now();
        let expires_at = match (&pp.expires_at, pp.for_s) {
            (Some(t), _) => chrono::DateTime::parse_from_rfc3339(t).map_err(|_| bad(format!("'{t}' is not an RFC 3339 time")))?.with_timezone(&chrono::Utc),
            (None, Some(s)) => now + chrono::Duration::seconds(s as i64),
            (None, None) => now + chrono::Duration::hours(crate::slackcmd::DEFAULT_OVERRIDE_H),
        };
        if expires_at <= now || expires_at > now + chrono::Duration::days(7) {
            return Err(bad("an override expires within 7 days"));
        }
        let mut l = match &pp.profile {
            Some(name) => limits::profile(c, name).ok_or_else(|| super::not_found(format!("no limits profile '{name}'")))?,
            None => active(c).1,
        };
        if let Some(pt) = &pp.limits {
            apply_patch(&mut l, pt);
        }
        c.override_ = Some(limits::Override { profile: pp.profile.clone(), limits: l, expires_at, set_via: "app".into() });
        Ok(())
    })
    .await
}

pub async fn limits_battery(api: &Arc<Api>, pp: p::BatteryParams) -> R<p::LimitsView> {
    limits_change(api, &pp.m, "battery profile", |c| {
        if pp.off {
            c.battery_off = true;
        } else if pp.derived {
            c.battery_off = false;
            c.battery = None;
        } else {
            c.battery_off = false;
            let mut b = limits::battery_limits(c);
            if let Some(pt) = &pp.limits {
                apply_patch(&mut b, pt);
            }
            c.battery = Some(b);
        }
        Ok(())
    })
    .await
}

// ---------- usage ----------

pub fn usage_path(home: &Path) -> PathBuf {
    home.join("usage.json")
}

fn load_usage(home: &Path) -> R<UsageCfg> {
    let p = usage_path(home);
    if !p.exists() {
        return Ok(UsageCfg::default());
    }
    crate::store::load_json(&p).map_err(ApiErr::from)
}

fn latest_rate(api: &Api) -> Option<crate::model::RateLimit> {
    api.slugs().iter().filter_map(|s| api.ws(s).ok()).filter_map(|ws| crate::context::load_state(&ws).ok()).filter_map(|st| st.last_rate).last()
}

pub fn usage_get(api: &Arc<Api>) -> R<p::UsageView> {
    let cfg = load_usage(&api.home)?;
    // The account-wide reading (G22) wins over a workspace's own.
    let acct = crate::usage::load_reading_in(&api.home);
    let rl = acct.as_ref().map(|r| r.rate.clone()).or_else(|| latest_rate(api));
    let decision = rl.as_ref().map(|rl| crate::usage::describe(&crate::usage::Windows::from_rate_limit(rl), &cfg, chrono::Utc::now()));
    let overage_stop = crate::store::load_json::<Value>(&api.home.join("overage_stop.json")).ok().map(|v| v["ts"].as_str().unwrap_or("?").to_string());
    Ok(p::UsageView { cfg: conv(&cfg)?, reading: rl.as_ref().map(conv).transpose()?, decision, rev: super::rev_file(&usage_path(&api.home)), reading_ts: acct.map(|r| super::ts_s(&r.ts)), overage_stop })
}

pub async fn usage_set(api: &Arc<Api>, pp: p::UsageSetParams) -> R<p::UsageView> {
    let _l = api.cfg_lock.lock().await;
    check_rev(&pp.m, &super::rev_file(&usage_path(&api.home)))?;
    let old = load_usage(&api.home)?;
    if pp.clear_overage {
        let f = api.home.join("overage_stop.json");
        if f.exists() {
            std::fs::remove_file(&f).map_err(|e| ApiErr::from(anyhow::Error::from(e)))?;
            let _ = crate::store::append_jsonl(&api.home.join("usage_events.jsonl"), &json!({"ts": chrono::Utc::now(), "kind": "overage_cleared", "data": {"via": "app"}}));
            api.sup.poke();
        }
    }
    let mut c = old.clone();
    if let Some(v) = pp.seven_day_share {
        c.seven_day_share = v;
    }
    if let Some(v) = pp.five_hour_cap {
        c.five_hour_cap = v;
    }
    crate::usage::validate(&c).map_err(|e| bad(format!("{e:#}")))?;
    let mut raises = vec![];
    if c.seven_day_share > old.seven_day_share + 1e-9 {
        raises.push(format!("seven-day share {:.0}% → {:.0}%", old.seven_day_share * 100.0, c.seven_day_share * 100.0));
    }
    if c.five_hour_cap > old.five_hour_cap + 1e-9 {
        raises.push(format!("five-hour cap {:.0}% → {:.0}%", old.five_hour_cap * 100.0, c.five_hour_cap * 100.0));
    }
    confirm_tier(&pp.m, (!raises.is_empty()).then(|| (format!("Raise the harness's Claude usage ({})?", raises.join("; ")), json!({"seven_day_share": old.seven_day_share, "five_hour_cap": old.five_hour_cap}), json!({"seven_day_share": c.seven_day_share, "five_hour_cap": c.five_hour_cap}))))?;
    crate::paths::ensure_dir(&api.home).map_err(ApiErr::from)?;
    crate::store::save_json(&usage_path(&api.home), &c).map_err(ApiErr::from)?;
    api.publish(topics::USAGE, kinds::USAGE_CHANGED, None, json!({"seven_day_share": c.seven_day_share, "five_hour_cap": c.five_hour_cap}));
    // A loop waiting on the governor sleeps up to 10 min between checks: re-check now, so a
    // raised share (or a cleared overage stop) takes effect at once.
    api.sup.wake_all();
    usage_get(api)
}

// ---------- Slack settings and secrets ----------

/// The Slack config as stored, tolerating a partial one (setup in progress).
pub fn slack_raw(home: &Path) -> crate::notify::SlackCfg {
    crate::store::load_json(&crate::notify::cfg_path_in(home)).unwrap_or_else(|_| serde_json::from_value(json!({"token": "", "channel": "", "user": ""})).expect("defaults"))
}

pub fn fingerprint(secret: &str) -> p::SecretInfo {
    if secret.trim().is_empty() {
        return p::SecretInfo::default();
    }
    let n = secret.chars().count();
    let last: String = secret.chars().skip(n.saturating_sub(4)).collect();
    p::SecretInfo { set: true, fingerprint: Some(crate::store::sha256_hex(secret.as_bytes())[..8].to_string()), last4: (n >= 12).then(|| format!("…{last}")), detail: None }
}

fn kaggle_path(api: &Api) -> PathBuf {
    api.cfg.kaggle_dir.join("kaggle.json")
}

/// What the mock server shows: fixture values only, never the real Kaggle login, Slack config
/// or keys (the app is developed against this, and screenshots of it get shared).
fn secrets_status_mock() -> p::SecretsStatus {
    let set = |last4: &str| p::SecretInfo { set: true, fingerprint: Some("mock".into()), last4: Some(last4.into()), detail: None };
    p::SecretsStatus {
        slack_bot: set("…mock"),
        slack_app: set("…mock"),
        kaggle: p::SecretInfo { detail: Some("user".into()), ..set("…mock") },
        slack: p::SlackSettings { channel: "C0MOCK000".into(), user: "U0MOCK000".into(), team_id: None, app_id: None, quiet: None, digest_time: "08:30".into(), socket_ready: true, configured: true },
        semantic_scholar: p::SecretInfo::default(),
    }
}

pub fn secrets_status(api: &Arc<Api>) -> p::SecretsStatus {
    if api.mode == super::Mode::Mock {
        return secrets_status_mock();
    }
    let c = slack_raw(&api.home);
    let kaggle = match std::fs::read_to_string(kaggle_path(api)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        Some(v) => {
            let mut i = fingerprint(v["key"].as_str().unwrap_or(""));
            i.detail = v["username"].as_str().map(String::from);
            i
        }
        None => p::SecretInfo { detail: std::env::var("KAGGLE_USERNAME").ok(), ..Default::default() },
    };
    p::SecretsStatus {
        slack_bot: fingerprint(&c.token),
        slack_app: fingerprint(c.app_token.as_deref().unwrap_or("")),
        kaggle,
        slack: p::SlackSettings {
            channel: c.channel.clone(),
            user: c.user.clone(),
            team_id: c.team_id.clone(),
            app_id: c.app_id.clone(),
            quiet: c.quiet.as_ref().map(|q| format!("{}-{}", q.start, q.end)),
            digest_time: c.digest_time.clone(),
            socket_ready: c.socket_ready(),
            configured: crate::notify::load_cfg_in(&api.home).is_some(),
        },
        semantic_scholar: fingerprint(std::fs::read_to_string(crate::research::net::s2_key_path_in(&api.home)).unwrap_or_default().trim()),
    }
}

/// Write a private file (0600, created private, atomically).
fn write_private(path: &Path, text: &str) -> R<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path.parent().ok_or_else(|| bad("no directory"))?;
    crate::paths::ensure_dir(dir).map_err(ApiErr::from)?;
    let tmp = path.with_extension("tmp-hk");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| ApiErr::from(anyhow::Error::from(e)))?;
    f.write_all(text.as_bytes()).map_err(|e| ApiErr::from(anyhow::Error::from(e)))?;
    drop(f);
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).map_err(|e| ApiErr::from(anyhow::Error::from(e)))?;
    std::fs::rename(&tmp, path).map_err(|e| ApiErr::from(anyhow::Error::from(e)))?;
    Ok(())
}

/// `secrets.set`. The value is never echoed, logged or put in an error message.
pub async fn secret_set(api: &Arc<Api>, pp: p::SecretSetParams) -> R<p::SecretsStatus> {
    let _l = api.cfg_lock.lock().await;
    let v = pp.value.trim();
    match pp.name.as_str() {
        p::secret_names::SLACK_BOT => {
            if !v.starts_with("xoxb-") || v.len() < 12 || v.contains(char::is_whitespace) {
                return Err(bad("that does not look like a bot token (expected xoxb-...)"));
            }
            let mut c = slack_raw(&api.home);
            c.token = v.to_string();
            crate::notify::save_cfg_in(&api.home, &c).map_err(|_| ApiErr::new(hk_proto::codes::FAILED, "could not save the Slack config"))?;
        }
        p::secret_names::SLACK_APP => {
            if !v.is_empty() && (!v.starts_with("xapp-") || v.len() < 12 || v.contains(char::is_whitespace)) {
                return Err(bad("that does not look like an app-level token (expected xapp-...)"));
            }
            let mut c = slack_raw(&api.home);
            c.app_token = (!v.is_empty()).then(|| v.to_string());
            crate::notify::save_cfg_in(&api.home, &c).map_err(|_| ApiErr::new(hk_proto::codes::FAILED, "could not save the Slack config"))?;
        }
        p::secret_names::KAGGLE_JSON => {
            let parsed: Option<Value> = serde_json::from_str(v).ok();
            let ok = parsed.as_ref().map(|j| j["username"].as_str().map(|u| !u.is_empty()).unwrap_or(false) && j["key"].as_str().map(|k| k.len() >= 8).unwrap_or(false)).unwrap_or(false);
            if !ok {
                return Err(bad("kaggle_json must be the contents of kaggle.json: {\"username\": ..., \"key\": ...}"));
            }
            let j = parsed.unwrap();
            let clean = json!({"username": j["username"], "key": j["key"]});
            write_private(&kaggle_path(api), &(clean.to_string() + "\n")).map_err(|_| ApiErr::new(hk_proto::codes::FAILED, "could not write kaggle.json"))?;
        }
        p::secret_names::SEMANTIC_SCHOLAR => {
            let path = crate::research::net::s2_key_path_in(&api.home);
            if v.is_empty() {
                let _ = std::fs::remove_file(&path);
            } else {
                if v.len() < 20 || v.len() > 200 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
                    return Err(bad("that does not look like a Semantic Scholar API key"));
                }
                write_private(&path, v).map_err(|_| ApiErr::new(hk_proto::codes::FAILED, "could not save the Semantic Scholar key"))?;
            }
        }
        other => return Err(bad(format!("unknown secret '{other}' (slack_bot | slack_app | kaggle_json | semantic_scholar)"))),
    }
    api.publish(topics::SECRETS, kinds::SECRETS_CHANGED, None, json!({"name": pp.name}));
    Ok(secrets_status(api))
}

/// "22:00-07:00" (or "", "none", "off" for no quiet hours).
pub fn parse_quiet(q: &str) -> R<Option<crate::notify::Quiet>> {
    match q.trim() {
        "" | "none" | "off" => Ok(None),
        q => {
            let (a, b) = q.split_once('-').ok_or_else(|| bad("quiet hours look like 22:00-07:00"))?;
            for x in [a, b] {
                chrono::NaiveTime::parse_from_str(x.trim(), "%H:%M").map_err(|_| bad(format!("'{x}' is not HH:MM")))?;
            }
            Ok(Some(crate::notify::Quiet { start: a.trim().into(), end: b.trim().into() }))
        }
    }
}

pub async fn slack_config_set(api: &Arc<Api>, pp: p::SlackConfigParams) -> R<p::SecretsStatus> {
    let _l = api.cfg_lock.lock().await;
    let mut c = slack_raw(&api.home);
    let id_ok = |s: &str, pre: &[char]| s.len() >= 5 && s.len() <= 20 && s.starts_with(pre) && s.chars().all(|ch| ch.is_ascii_alphanumeric());
    if let Some(v) = &pp.channel {
        if !id_ok(v, &['C', 'G', 'D']) {
            return Err(bad("channel: a Slack channel id (C…, G… or D…)"));
        }
        c.channel = v.clone();
    }
    if let Some(v) = &pp.user {
        if !id_ok(v, &['U', 'W']) {
            return Err(bad("user: your Slack member id (U…)"));
        }
        c.user = v.clone();
    }
    if let Some(v) = &pp.team_id {
        c.team_id = (!v.is_empty()).then(|| v.clone());
    }
    if let Some(v) = &pp.app_id {
        c.app_id = (!v.is_empty()).then(|| v.clone());
    }
    if let Some(q) = &pp.quiet {
        c.quiet = parse_quiet(q)?;
    }
    if let Some(d) = &pp.digest_time {
        chrono::NaiveTime::parse_from_str(d, "%H:%M").map_err(|_| bad("digest_time must be HH:MM"))?;
        c.digest_time = d.clone();
    }
    crate::notify::save_cfg_in(&api.home, &c).map_err(ApiErr::from)?;
    api.publish(topics::SECRETS, kinds::SECRETS_CHANGED, None, json!({"name": "slack_settings"}));
    Ok(secrets_status(api))
}
