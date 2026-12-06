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

/// The per-competition roles (every role of the catalogue that is not global-only).
fn comp_roles() -> impl Iterator<Item = &'static hk_proto::models::RoleDef> {
    hk_proto::models::ROLES.iter().filter(|d| !d.global_only)
}

/// The settings as in force: roles are resolved (competition override, then global default,
/// then built-in), so the editor always shows what a worker would run with.
fn settings_of_with(c: &Comp, g: &crate::roles::Global) -> p::CompSettings {
    let role = |name: &str| {
        let r = crate::roles::resolve_with(name, Some(&c.roles), g).cfg;
        let turns = hk_proto::models::role(name).and_then(|d| d.max_turns).map(|_| r.max_turns);
        p::RolePatch { model: Some(r.model), effort: Some(r.effort), max_turns: turns, ..Default::default() }
    };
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
        roles: comp_roles().map(|d| (d.name.to_string(), role(d.name))).collect(),
        lanes: Some(c.lanes),
        smoke_rows: Some(c.smoke_rows),
        target_score: c.target_score,
        // Field by field, never a copy of the stored config: the score salt (and anything added
        // to ObjectiveCfg later) never reaches the app unless it is named here.
        objective: c.objective.as_ref().map(|o| p::ObjectiveSettings {
            verify_lanes: Some(o.verify_lanes),
            build_lanes: Some(o.build_lanes),
            max_candidates: Some(o.max_candidates),
            audit_salts: Some(o.audit_salts),
            audit_shards: Some(o.audit_shards),
            min_rel_gain: Some(o.min_rel_gain),
            smoke_gate: Some(o.smoke_gate),
            build_budget_s: Some(o.build_budget_s),
            desktop_artifact_cap_mb: Some(o.desktop_artifact_cap_mb),
            targets: Some(o.targets.clone()),
            evaluator: Some(o.evaluator.clone()),
            evaluator_sha: Some(o.evaluator_sha.chars().take(12).collect()),
            tasks: o.tasks.clone(),
        }),
        code: c.code.as_ref().map(|k| p::CodeSettings {
            hidden_rows: k.hidden_rows,
            runtime_noise_s: Some(k.runtime_noise_s),
            package_reserve_h: Some(k.package_reserve_h),
            internet: Some(k.internet),
            cpu_limit_h: Some(k.cpu_limit_h),
            gpu_limit_h: Some(k.gpu_limit_h),
            rerun_accel: Some(k.rerun_accel.clone()),
        }),
    }
}

/// Apply the exact-objective and code-competition fields of a settings patch, checked. The
/// ranges are the service's (the app's pre-checks only mirror them).
fn apply_contract_fields(c: &mut Comp, s: &p::CompSettings, cpu_sessions: u32) -> R<()> {
    if let Some(v) = s.lanes {
        if !(1..=4).contains(&v) || v + 1 > cpu_sessions {
            return Err(bad(format!("lanes: 1–{} (one Kaggle CPU session stays for harness jobs), not {v}", 4.min(cpu_sessions.saturating_sub(1)))));
        }
        c.lanes = v;
    }
    if let Some(v) = s.smoke_rows {
        if !(100..=200_000).contains(&v) {
            return Err(bad(format!("smoke_rows: 100–200000, not {v}")));
        }
        c.smoke_rows = v;
    }
    if s.target_score.is_some() {
        return Err(bad("target_score is display-only in this release"));
    }
    if let Some(os) = &s.objective {
        let Some(o) = c.objective.as_mut() else { return Err(bad("not an exact-objective competition")) };
        if os.evaluator.is_some() || os.evaluator_sha.is_some() || !os.tasks.is_empty() {
            return Err(bad("the evaluator and tasks are pinned at onboarding"));
        }
        let range = |name: &str, v: u32, lo: u32, hi: u32| if (lo..=hi).contains(&v) { Ok(v) } else { Err(bad(format!("objective.{name}: {lo}–{hi}, not {v}"))) };
        if let Some(v) = os.verify_lanes {
            o.verify_lanes = range("verify_lanes", v, 1, 4)?;
        }
        if let Some(v) = os.build_lanes {
            o.build_lanes = range("build_lanes", v, 1, 4)?;
        }
        if o.verify_lanes + o.build_lanes > cpu_sessions {
            return Err(bad(format!("verify_lanes + build_lanes must fit the {cpu_sessions} Kaggle CPU sessions")));
        }
        if let Some(v) = os.max_candidates {
            o.max_candidates = range("max_candidates", v, 1, 8)?;
        }
        if let Some(v) = os.audit_salts {
            o.audit_salts = range("audit_salts", v, 8, 32)?;
        }
        if let Some(v) = os.audit_shards {
            o.audit_shards = v;
        }
        if o.audit_shards > o.audit_salts {
            return Err(bad(format!("objective.audit_shards: 0–{} (at most one shard per salt)", o.audit_salts)));
        }
        if let Some(v) = os.min_rel_gain {
            if !(v > 0.0 && v <= 0.01) {
                return Err(bad(format!("objective.min_rel_gain: more than 0, at most 0.01; not {v}")));
            }
            o.min_rel_gain = v;
        }
        if let Some(v) = os.smoke_gate {
            if !(1.0..=1.5).contains(&v) {
                return Err(bad(format!("objective.smoke_gate: 1.0–1.5, not {v}")));
            }
            o.smoke_gate = v;
        }
        if let Some(v) = os.build_budget_s {
            if !(600..=43_200).contains(&v) {
                return Err(bad(format!("objective.build_budget_s: 600–43200 (Kaggle's 12 h), not {v}")));
            }
            o.build_budget_s = v;
        }
        if let Some(v) = os.desktop_artifact_cap_mb {
            let lim = crate::limits::load().map(|l| l.local.artifact_mb).unwrap_or(100).max(1);
            if !(1..=lim).contains(&v) {
                return Err(bad(format!("objective.desktop_artifact_cap_mb: 1–{lim} (limits.json local.artifact_mb), not {v}")));
            }
            o.desktop_artifact_cap_mb = v;
        }
        if let Some(t) = &os.targets {
            for (task, v) in t {
                if !o.tasks.contains(task) {
                    return Err(bad(format!("objective.targets: {task} is not a task of this competition")));
                }
                if !(v.is_finite() && *v > 0.0) {
                    return Err(bad(format!("objective.targets.{task}: a positive cost, not {v}")));
                }
            }
            o.targets = t.clone();
        }
    }
    if let Some(cs) = &s.code {
        let Some(k) = c.code.as_mut() else { return Err(bad("not a code competition")) };
        if cs.internet.is_some() || cs.cpu_limit_h.is_some() || cs.gpu_limit_h.is_some() || cs.rerun_accel.is_some() {
            return Err(bad("internet, runtime limits and rerun hardware come from the Code Requirements page and are not editable (internet stays off)"));
        }
        if let Some(v) = cs.hidden_rows {
            if v == 0 {
                return Err(bad("code.hidden_rows: more than 0"));
            }
            k.hidden_rows = Some(v);
        }
        if let Some(v) = cs.runtime_noise_s {
            if !(0.0..=3600.0).contains(&v) {
                return Err(bad(format!("code.runtime_noise_s: 0–3600, not {v}")));
            }
            k.runtime_noise_s = v;
        }
        if let Some(v) = cs.package_reserve_h {
            if !(0.0..=9.0).contains(&v) {
                return Err(bad(format!("code.package_reserve_h: 0–9, not {v}")));
            }
            k.package_reserve_h = v;
        }
    }
    Ok(())
}

/// What in an objective or code change spends more Kaggle time, or loosens acceptance (both ask
/// to confirm, like a raise).
fn contract_raises(old: &Comp, new: &Comp) -> Vec<String> {
    let mut v = vec![];
    if new.lanes > old.lanes {
        v.push(format!("lanes {} → {}", old.lanes, new.lanes));
    }
    if new.smoke_rows > old.smoke_rows {
        v.push(format!("smoke rows {} → {}", old.smoke_rows, new.smoke_rows));
    }
    if let (Some(o), Some(n)) = (&old.objective, &new.objective) {
        for (name, a, b) in [("verify lanes", o.verify_lanes, n.verify_lanes), ("build lanes", o.build_lanes, n.build_lanes), ("candidates", o.max_candidates, n.max_candidates)] {
            if b > a {
                v.push(format!("{name} {a} → {b}"));
            }
        }
        if n.build_budget_s > o.build_budget_s {
            v.push(format!("build budget {} → {} s", o.build_budget_s, n.build_budget_s));
        }
        if n.audit_salts > o.audit_salts {
            v.push(format!("audit salts {} → {} (Kaggle time)", o.audit_salts, n.audit_salts));
        }
        // Loosening acceptance: a weaker audit or a lower bar.
        if n.audit_salts < o.audit_salts {
            v.push(format!("loosens acceptance: audit salts {} → {}", o.audit_salts, n.audit_salts));
        }
        if n.min_rel_gain < o.min_rel_gain {
            v.push(format!("loosens acceptance: minimum relative gain {:e} → {:e}", o.min_rel_gain, n.min_rel_gain));
        }
        if n.smoke_gate > o.smoke_gate {
            v.push(format!("loosens acceptance: smoke gate {} → {}", o.smoke_gate, n.smoke_gate));
        }
    }
    if let (Some(o), Some(n)) = (&old.code, &new.code) {
        if n.package_reserve_h > o.package_reserve_h {
            v.push(format!("package reserve {} → {} h/week", o.package_reserve_h, n.package_reserve_h));
        }
    }
    v
}

fn role_rows(c: &Comp, g: &crate::roles::Global) -> Vec<hk_proto::models::RoleRow> {
    comp_roles().map(|d| crate::roles::row(d.name, &crate::roles::resolve_with(d.name, Some(&c.roles), g))).collect()
}

pub fn settings_get(api: &Arc<Api>, s: p::Slug) -> R<p::SettingsView> {
    let ws = api.ws(&s.slug)?;
    let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
    let g = crate::roles::load_global_in(&api.home);
    Ok(p::SettingsView { slug: s.slug, settings: settings_of_with(&c, &g), role_rows: role_rows(&c, &g), allowed_sources: conv(&c.allowed_sources)?, rev: super::rev_file(&ws.comp_json()) })
}

/// Raised roles between two override sets, as "name old → new" lines (models compared by the
/// catalogue's spend tier, exactly: `roles::raises`).
fn roles_raised(old: Option<&crate::model::Roles>, new: Option<&crate::model::Roles>, g_old: &crate::roles::Global, g_new: &crate::roles::Global) -> Vec<String> {
    let mut v = vec![];
    for d in hk_proto::models::ROLES {
        let (o, n) = (crate::roles::resolve_with(d.name, old, g_old).cfg, crate::roles::resolve_with(d.name, new, g_new).cfg);
        if crate::roles::raises(&o, &n) {
            v.push(format!("{} {}/{}/{} → {}/{}/{}", d.label, o.model, o.effort, o.max_turns, n.model, n.effort, n.max_turns));
        }
    }
    v
}

/// What in this change raises spend or autonomy (empty: nothing).
pub fn settings_raises(old: &Comp, new: &Comp, g: &crate::roles::Global) -> Vec<String> {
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
    v.extend(contract_raises(old, new));
    v.extend(roles_raised(Some(&old.roles), Some(&new.roles), &g, &g));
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
    apply_contract_fields(&mut c, s, crate::concurrency::load_in(&api.home).kaggle_cpu_sessions)?;
    // Roles: checked against the catalogue (exact ids and aliases; effort per model; max turns
    // 1–2000 refused, never clamped; fast mode locked), then stored as this competition's
    // overrides (roles.rs).
    let g = crate::roles::load_global_in(&api.home);
    for (name, r) in &s.roles {
        let cur = crate::roles::resolve_with(name, Some(&c.roles), &g).cfg;
        crate::roles::validate(name, r, true, &cur).map_err(bad)?;
        crate::roles::apply(&mut c.roles.0, name, r);
    }
    let raises = settings_raises(&old, &c, &g);
    confirm_tier(&pp.m, (!raises.is_empty()).then(|| (format!("Raise {}: {}?", ws.slug, raises.join("; ")), serde_json::to_value(settings_of_with(&old, &g)).unwrap_or_default(), serde_json::to_value(settings_of_with(&c, &g)).unwrap_or_default())))?;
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

// ---------- roles: model, effort and turns (docs/app-visual.md §4) ----------

/// `roles.get`: the global defaults (no slug; every role) or one competition's roles.
pub fn roles_get(api: &Arc<Api>, pp: hk_proto::models::RolesGetParams) -> R<hk_proto::models::RolesView> {
    use hk_proto::models as cat;
    let g = crate::roles::load_global_in(&api.home);
    let fast_locked = cat::FAST_LOCKED.to_string();
    match &pp.slug {
        Some(slug) => {
            let ws = api.ws(slug)?;
            let c = crate::ops::load_comp(&ws).map_err(ApiErr::from)?;
            Ok(cat::RolesView { slug: Some(slug.clone()), roles: role_rows(&c, &g), rev: super::rev_file(&ws.comp_json()), fast_locked })
        }
        None => Ok(cat::RolesView { slug: None, roles: cat::ROLES.iter().map(|d| crate::roles::row(d.name, &crate::roles::resolve_with(d.name, None, &g))).collect(), rev: super::rev_file(&crate::roles::global_path_in(&api.home)), fast_locked }),
    }
}

/// `roles.set`: a competition's overrides (the same path and checks as `comp.settings.set`),
/// or the global defaults in `<hk_home>/roles.json`. Raising a model tier, effort or turns asks
/// to confirm; lowering doesn't. Fast mode is refused (locked in this release).
pub async fn roles_set(api: &Arc<Api>, pp: hk_proto::models::RolesSetParams) -> R<hk_proto::models::RolesView> {
    if let Some(slug) = pp.slug.clone() {
        let settings = p::CompSettings { roles: pp.roles, ..Default::default() };
        settings_set(api, p::SettingsSetParams { slug: slug.clone(), settings, m: pp.m }).await?;
        return roles_get(api, hk_proto::models::RolesGetParams { slug: Some(slug) });
    }
    {
        let _l = api.cfg_lock.lock().await;
        let path = crate::roles::global_path_in(&api.home);
        check_rev(&pp.m, &super::rev_file(&path))?;
        let old = crate::roles::load_global_in(&api.home);
        let mut g = old.clone();
        for (name, r) in &pp.roles {
            let cur = crate::roles::resolve_with(name, None, &g).cfg;
            crate::roles::validate(name, r, false, &cur).map_err(bad)?;
            crate::roles::apply(&mut g.roles, name, r);
        }
        let raises = roles_raised(None, None, &old, &g);
        let view = |g: &crate::roles::Global| serde_json::to_value(&g.roles).unwrap_or_default();
        confirm_tier(&pp.m, (!raises.is_empty()).then(|| (format!("Raise the global role defaults (every competition that doesn't override them): {}?", raises.join("; ")), view(&old), view(&g))))?;
        if let Some(dir) = path.parent() {
            crate::paths::ensure_dir(dir).map_err(ApiErr::from)?;
        }
        crate::store::save_json(&path, &g).map_err(ApiErr::from)?;
        api.publish(topics::COMP, kinds::COMP_CHANGED, None, json!({"what": "roles"}));
    }
    roles_get(api, hk_proto::models::RolesGetParams { slug: None })
}

// ---------- concurrency (Claude slots, Kaggle sessions) ----------

fn concurrency_view(api: &Arc<Api>) -> p::ConcurrencyView {
    use crate::concurrency as cc;
    let c = cc::load_in(&api.home);
    let now = cc::current();
    p::ConcurrencyView {
        claude_slots: c.claude_slots,
        kaggle_cpu_sessions: c.kaggle_cpu_sessions,
        kaggle_gpu_sessions: c.kaggle_gpu_sessions,
        in_force: [now.claude_slots, now.kaggle_cpu_sessions, now.kaggle_gpu_sessions],
        ranges: [cc::CLAUDE, cc::KAGGLE_CPU, cc::KAGGLE_GPU],
        rev: super::rev_file(&cc::path_in(&api.home)),
    }
}

pub fn concurrency_get(api: &Arc<Api>, _: Value) -> R<p::ConcurrencyView> {
    Ok(concurrency_view(api))
}

/// `concurrency.set`: refused outside the ranges (floors 2 Claude slots, 2 Kaggle CPU sessions);
/// raising asks to confirm. Applies at the next service start.
pub async fn concurrency_set(api: &Arc<Api>, pp: p::ConcurrencySetParams) -> R<p::ConcurrencyView> {
    let _l = api.cfg_lock.lock().await;
    let path = crate::concurrency::path_in(&api.home);
    check_rev(&pp.m, &super::rev_file(&path))?;
    let old = crate::concurrency::load_in(&api.home);
    let mut c = old;
    if let Some(v) = pp.claude_slots {
        c.claude_slots = v;
    }
    if let Some(v) = pp.kaggle_cpu_sessions {
        c.kaggle_cpu_sessions = v;
    }
    if let Some(v) = pp.kaggle_gpu_sessions {
        c.kaggle_gpu_sessions = v;
    }
    c.validate().map_err(bad)?;
    let raised: Vec<String> = [("Claude slots", old.claude_slots, c.claude_slots), ("Kaggle CPU sessions", old.kaggle_cpu_sessions, c.kaggle_cpu_sessions), ("Kaggle GPU sessions", old.kaggle_gpu_sessions, c.kaggle_gpu_sessions)]
        .iter()
        .filter(|(_, a, b)| b > a)
        .map(|(n, a, b)| format!("{n} {a} → {b}"))
        .collect();
    confirm_tier(&pp.m, (!raised.is_empty()).then(|| (format!("Raise concurrency: {}? (applies at the next service start)", raised.join("; ")), serde_json::to_value(old).unwrap_or_default(), serde_json::to_value(c).unwrap_or_default())))?;
    crate::paths::ensure_dir(&api.home).map_err(ApiErr::from)?;
    crate::store::save_json(&path, &c).map_err(ApiErr::from)?;
    api.publish(topics::LIMITS, kinds::LIMITS_CHANGED, None, json!({"what": "concurrency"}));
    Ok(concurrency_view(api))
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
    let now = chrono::Utc::now();
    let stale = rl.as_ref().is_some_and(|r| crate::usage::reading_stale(r, now));
    if api.mode == super::Mode::Live {
        crate::usage::refresher().mark_watched();
    }
    Ok(p::UsageView {
        cfg: conv(&cfg)?,
        reading: rl.as_ref().map(conv).transpose()?,
        decision,
        rev: super::rev_file(&usage_path(&api.home)),
        reading_ts: acct.as_ref().map(|r| super::ts_s(&r.ts)),
        overage_stop,
        stale,
        source: acct.map(|r| r.source),
        refresh_error: crate::usage::refresher().last_error(),
    })
}

/// `usage.refresh`: a live check through `claude` now (shared with the service's loop; at most
/// one a minute), then the same view as `usage.get`. A failure is an error; the old reading stays.
pub async fn usage_refresh(api: &Arc<Api>) -> R<p::UsageView> {
    if api.mode == super::Mode::Live {
        crate::usage::refresher().refresh().await.map_err(|e| bad(format!("usage check failed: {e:#}")))?;
        api.sup.wake_all();
    }
    usage_get(api)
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
