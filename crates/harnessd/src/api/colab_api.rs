//! `colab.status|set_enabled`: the Colab lane (docs/colab.md) as the app's Compute screen shows
//! it. The status reads files only (`colab.json`, the CU ledger, the job files, `blocked.json`);
//! it never runs `colab usage` (a network call). Turning the lane on asks for confirmation (it
//! lets the harness spend compute units); turning it off is one click. The write patches
//! `enabled` in `colab.json` and keeps every other field as it is.

use super::{bad, check_rev, confirm_tier, Api, ApiErr, R};
use crate::colab::{self, ColabCfg};
use crate::colab_job;
use hk_proto as p;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

/// Why the lane is blocked: `why` of `blocked.json`, else its text.
fn blocked(home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(colab_job::blocked_path_in(home)).ok()?;
    let why = serde_json::from_str::<Value>(&raw).ok().and_then(|v| v["why"].as_str().map(String::from));
    Some(why.unwrap_or_else(|| raw.trim().to_string()))
}

pub fn jobs(home: &Path) -> Vec<p::ColabJob> {
    let mut v: Vec<colab_job::Job> = colab_job::all_in(home).into_iter().filter(|j| j.phase.active()).collect();
    v.sort_by(|a, b| a.created.cmp(&b.created));
    v.into_iter()
        .map(|j| p::ColabJob { session: j.session, slug: j.slug, exp: j.exp, machine: j.machine.key(), phase: super::views::snake(&j.phase), reserve_cu: j.reserve_cu })
        .collect()
}

pub fn status(api: &Arc<Api>) -> R<p::ColabStatus> {
    let home = &api.home;
    let cfg: ColabCfg = colab::load_cfg_in(home);
    Ok(p::ColabStatus {
        enabled: cfg.enabled,
        monthly_cap_cu: cfg.monthly_cap_cu,
        user_reserve_cu: cfg.user_reserve_cu,
        month_used_cu: colab::month_used(&colab::load_ledger_in(home), chrono::Utc::now()),
        max_vms: cfg.max_vms,
        max_accel_vms: cfg.max_accel_vms,
        rates: cfg.rates,
        blocked: blocked(home),
        jobs: jobs(home),
        rev: super::rev_file(&colab::cfg_path_in(home)),
    })
}

pub async fn set_enabled(api: &Arc<Api>, pp: p::ColabSetParams) -> R<p::ColabStatus> {
    let _l = api.cfg_lock.lock().await;
    let path = colab::cfg_path_in(&api.home);
    check_rev(&pp.m, &super::rev_file(&path))?;
    let cur = colab::load_cfg_in(&api.home);
    let raise = (pp.enabled && !cur.enabled).then(|| {
        (format!("Turn the Colab lane on? The harness may spend up to {:.0} compute units a month and keeps {:.0} for you.", cur.monthly_cap_cu, cur.user_reserve_cu), json!({"enabled": false}), json!({"enabled": true}))
    });
    confirm_tier(&pp.m, raise)?;
    // Patch the raw file: fields this build does not know stay too.
    let mut raw: Value = crate::store::load_json(&path).unwrap_or_else(|_| json!({}));
    if !raw.is_object() {
        return Err(bad("colab.json is not a JSON object; fix or remove it"));
    }
    raw["enabled"] = json!(pp.enabled);
    crate::paths::ensure_dir(&api.home).map_err(ApiErr::from)?;
    crate::store::save_json(&path, &raw).map_err(ApiErr::from)?;
    status(api)
}
