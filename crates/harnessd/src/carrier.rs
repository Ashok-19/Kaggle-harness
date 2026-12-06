//! The champion carrier (docs/champion-access.md "Carrier"): one PRIVATE Kaggle dataset per
//! exact-objective workspace, `<user>/hk-<slug>-champions`. It holds every current task champion
//! whose bytes no allowed source on Kaggle serves: public rows (the author can delete or replace
//! the notebook, and our ingest kernels hold audit salts in their scripts, so they are never a
//! source of agent-code kernels), local-only rows and rows whose path is dead. Champions held in
//! one of our build kernels' outputs stay there.
//!
//! Contents, flat (no directories): `<task>-<sha16>.hkz` per champion (the exact bytes of the
//! local per-task zip; not named `.zip`, which Kaggle may unpack on upload) and `manifest.json`
//! = `{kind: "carrier", workspace, competition, entries: [{task, sha256, zip, zip_sha256,
//! zip_bytes, source, licence, attribution, derived_from, cost_score}]}`. No salt, salt id or
//! harness path is ever written.
//!
//! Built only from local zips that already exist (`artifacts/<task>/<sha>.zip` or a local bank
//! path): nothing is downloaded to build it. Files are staged by hardlink (a copy through the
//! local download gate when a link is impossible) in `objective/.carrier-stage-*`, removed
//! after the upload.
//!
//! Sync: `mark_dirty` at every promotion and at serve start; `kick` (serve start, every
//! objective tick) runs `sync` in a background task after a debounce, so one dataset version
//! carries a batch of promotions. Failures are `carrier_sync_failed` events, retried with
//! backoff; the loop never waits on it. A version is used (attached to kernels, written on bank
//! rows) only once Kaggle reports it ready and the read-back says private. A read-back that is
//! not private disables the carrier (`safety`) until the user fixes it on kaggle.com; each due
//! sync re-checks and turns it back on once the dataset is private again.
//!
//! State: `objective/carrier.json` (`CarrierState`), the source of truth for what the latest
//! ready version holds; bank rows record it in `carrier`.

use crate::kjobs::{self, Kaggle};
use crate::model::*;
use crate::objective as obj;
use crate::ops;
use crate::paths::{self, Ws};
use crate::store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Promotions within this window go into one dataset version.
const DEBOUNCE_S: i64 = 90;
/// Retry delays after failed syncs (the last repeats).
const BACKOFF_S: &[i64] = &[60, 300, 900, 3600, 3 * 3600];
pub const MANIFEST: &str = "manifest.json";
/// Bank-row prefix of a carried artifact: `kaggle-dataset:<owner>/<slug>:<file>`.
pub const PATH_PREFIX: &str = "kaggle-dataset:";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CarrierEntry {
    pub task: String,
    /// The task sha256 as the bank defines it (layout files, evaluator `sha_files`).
    pub sha256: String,
    pub zip: String,
    pub zip_sha256: String,
    pub zip_bytes: u64,
    pub source: String,
    pub licence: String,
    #[serde(default)]
    pub attribution: Value,
    #[serde(default)]
    pub derived_from: Value,
    #[serde(default)]
    pub cost_score: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CarrierState {
    pub dataset: Option<String>,
    pub version: Option<u64>,
    /// When the current version was seen ready and private (None = never).
    pub ready_at: Option<DateTime<Utc>>,
    /// What the current ready version holds.
    pub entries: Vec<CarrierEntry>,
    pub dirty_since: Option<DateTime<Utc>>,
    pub dirty_why: Vec<String>,
    pub failures: u32,
    pub next_try: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// Champions that need the carrier but are not in it, and why (no local copy, licence).
    pub not_carried: BTreeMap<String, String>,
    /// Set when a read-back said the dataset is not private: nothing is pushed or used until a
    /// re-check (hourly) reads it private again.
    pub safety: Option<String>,
    /// When privacy was last checked while `safety` is set.
    pub safety_checked: Option<DateTime<Utc>>,
    pub versions_pushed: u32,
}

/// What a carried champion looks like to a kernel.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub dataset: String,
    pub zip: String,
    pub zip_sha256: String,
    pub zip_bytes: u64,
    /// When the version holding it was seen ready.
    pub since: DateTime<Utc>,
}

impl Held {
    pub fn path(&self) -> String {
        format!("{PATH_PREFIX}{}:{}", self.dataset, self.zip)
    }
    pub fn owner_slug(&self) -> (String, String) {
        let (o, s) = self.dataset.split_once('/').unwrap_or(("", &self.dataset));
        (o.to_string(), s.to_string())
    }
}

pub fn state_path(ws: &Ws) -> PathBuf {
    obj::obj_dir(ws).join("carrier.json")
}

pub fn load(ws: &Ws) -> Result<CarrierState> {
    let p = state_path(ws);
    if !p.exists() {
        return Ok(CarrierState::default());
    }
    store::load_json(&p)
}

/// Read-modify-write of the state under its lock (promotions and the sync task both write it).
pub fn update<T>(ws: &Ws, f: impl FnOnce(&mut CarrierState) -> T) -> Result<T> {
    paths::ensure_dir(&obj::obj_dir(ws))?;
    let _l = store::lock_exclusive(&state_path(ws))?;
    let mut st = load(ws)?;
    let r = f(&mut st);
    store::save_json(&state_path(ws), &st)?;
    Ok(r)
}

/// A promotion (or serve start) may have changed what the carrier must hold.
pub fn mark_dirty(ws: &Ws, why: &str) -> Result<()> {
    update(ws, |st| {
        st.dirty_since.get_or_insert_with(Utc::now);
        if st.dirty_why.len() < 20 {
            st.dirty_why.push(why.to_string());
        }
    })
}

/// Seconds until a sync is due (0 = now), None when nothing is to do.
pub const SAFETY_RECHECK_S: i64 = 3600;

pub fn due_in(st: &CarrierState, now: DateTime<Utc>) -> Option<i64> {
    if st.safety.is_some() {
        // Only the privacy re-check is due, hourly.
        let at = st.safety_checked.map_or(now, |t| t + chrono::Duration::seconds(SAFETY_RECHECK_S));
        return Some((at - now).num_seconds().max(0));
    }
    let d = st.dirty_since?;
    let at = (d + chrono::Duration::seconds(DEBOUNCE_S)).max(st.next_try.unwrap_or(d));
    Some((at - now).num_seconds().max(0))
}

/// The carrier holds these exact bytes in a ready, private version.
pub fn held(ws: &Ws, task: &str, sha: &str) -> Option<Held> {
    let st = load(ws).ok()?;
    if st.safety.is_some() {
        return None;
    }
    let (dataset, since) = (st.dataset.clone()?, st.ready_at?);
    st.entries.iter().find(|e| e.task == task && e.sha256 == sha).map(|e| Held { dataset, zip: e.zip.clone(), zip_sha256: e.zip_sha256.clone(), zip_bytes: e.zip_bytes, since })
}

/// Is this bank row served by one of our build kernels' outputs (no carrier needed)?
fn served_by_own_build(ws: &Ws, rec: &TaskBankRec) -> bool {
    if rec.source.kind != "exp" || rec.local_only || rec.path_dead.is_some() {
        return false;
    }
    let path = if rec.path.starts_with("kaggle:") { Some(rec.path.clone()) } else { obj::kaggle_origin(ws, rec) };
    path.as_deref().and_then(|p| p.strip_prefix("kaggle:")).and_then(|p| p.rsplit_once(':')).map(|(k, f)| obj::is_build_kref(ws, k) && f.starts_with("hk_artifacts/")).unwrap_or(false)
}

/// The local per-task zip of a bank row (never fetched).
fn local_zip(ws: &Ws, rec: &TaskBankRec) -> Option<PathBuf> {
    let stored = obj::artifact_store(ws, &rec.task, &rec.sha256);
    if stored.is_file() {
        return Some(stored);
    }
    (!rec.path.starts_with("kaggle:") && Path::new(&rec.path).is_file()).then(|| PathBuf::from(&rec.path))
}

fn file_sha(p: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(p).with_context(|| format!("open {}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// One champion to carry and its local zip.
#[derive(Clone, Debug)]
pub struct Want {
    pub entry: CarrierEntry,
    pub src: PathBuf,
}

/// What the carrier must hold now: every task champion (verified, or void during a data-drift
/// re-verify) whose bytes may be exposed and that no build kernel of ours serves, from its local
/// zip. Returns the wants and, per task, why a champion that needs the carrier is not in it.
pub fn plan(ws: &Ws, comp: &Comp) -> Result<(Vec<Want>, BTreeMap<String, String>)> {
    let o = obj::cfg(comp)?;
    let mut wants = vec![];
    let mut not = BTreeMap::new();
    for t in &o.tasks {
        let Some(rec) = obj::champion(ws, t)? else { continue };
        if served_by_own_build(ws, &rec) {
            continue;
        }
        if let Err(why) = obj::exposable(comp, &rec) {
            // Everything in the carrier is readable by build kernels (agent code).
            not.insert(t.clone(), why);
            continue;
        }
        let Some(src) = local_zip(ws, &rec) else {
            not.insert(t.clone(), "no local copy of the champion zip (nothing is downloaded to build the carrier)".into());
            continue;
        };
        if obj::zip_uncompressed_size(&src).is_none() {
            not.insert(t.clone(), format!("{} is not a readable zip", src.display()));
            continue;
        }
        let meta = std::fs::metadata(&src)?;
        let entry = CarrierEntry {
            task: t.clone(),
            sha256: rec.sha256.clone(),
            zip: format!("{t}-{}.hkz", &rec.sha256[..16.min(rec.sha256.len())]),
            zip_sha256: file_sha(&src)?,
            zip_bytes: meta.len(),
            source: rec.source.label(),
            licence: rec.licence.clone(),
            attribution: rec.attribution.as_ref().map(obj::clean_attr).unwrap_or(Value::Null),
            derived_from: json!(obj::derived_chain(&rec)),
            cost_score: rec.cost_score,
        };
        wants.push(Want { entry, src });
    }
    Ok((wants, not))
}

/// The manifest uploaded with the zips.
pub fn manifest(ws: &Ws, comp: &Comp, entries: &[CarrierEntry]) -> Value {
    json!({"kind": "carrier", "schema": 1, "workspace": ws.slug, "competition": comp.competition, "entries": entries})
}

/// `dataset-metadata.json` of the carrier. No visibility field: `datasets create` without the
/// public flag makes it private; versions keep the visibility.
pub fn dataset_metadata(ws: &Ws, dref: &str) -> Value {
    let mut title = format!("hk {} champions", ws.slug);
    title.truncate(50);
    json!({"id": dref, "title": title, "licenses": [{"name": "other"}],
        "description": format!("Private carrier of verified per-task champion artifacts for the Kaggle harness workspace `{}`. Per-entry source, licence and attribution are in manifest.json.", ws.slug)})
}

/// The upload dir: removed when dropped.
struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stage(ws: &Ws, comp: &Comp, dref: &str, wants: &[Want]) -> Result<Stage> {
    let od = obj::obj_dir(ws);
    paths::ensure_dir(&od)?;
    // Leftovers of an interrupted sync (the caller holds the sync lock).
    for e in std::fs::read_dir(&od).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(".carrier-stage-") {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
    let dir = od.join(format!(".carrier-stage-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&dir)?;
    let st = Stage(dir.clone());
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    for w in wants {
        let dst = dir.join(&w.entry.zip);
        if std::fs::hard_link(&w.src, &dst).is_err() {
            // A copy costs disk: the same gate as a download (cap, free-disk floor, home cap).
            kjobs::local_download("carrier_stage", Some(w.entry.zip_bytes), &dir)?;
            std::fs::copy(&w.src, &dst)?;
        }
        if std::fs::metadata(&dst)?.len() != w.entry.zip_bytes {
            bail!("staged {} changed size while staging", w.entry.zip);
        }
    }
    let entries: Vec<CarrierEntry> = wants.iter().map(|w| w.entry.clone()).collect();
    std::fs::write(dir.join(MANIFEST), serde_json::to_string_pretty(&manifest(ws, comp, &entries))?)?;
    std::fs::write(dir.join("dataset-metadata.json"), serde_json::to_string_pretty(&dataset_metadata(ws, dref))?)?;
    Ok(st)
}

/// Poll schedule and deadline of `sync`'s wait for a ready version.
#[derive(Clone, Debug)]
pub struct SyncOpts {
    pub poll: Vec<Duration>,
    pub timeout: Duration,
}

impl SyncOpts {
    pub fn real() -> Self {
        SyncOpts { poll: [10, 20, 30, 60].iter().map(|s| Duration::from_secs(*s)).collect(), timeout: Duration::from_secs(45 * 60) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Synced {
    /// No champion needs the carrier and none exists.
    Nothing(String),
    /// The ready version already holds exactly the wanted champions.
    Unchanged,
    Pushed { created: bool, version: Option<u64>, entries: Vec<String> },
}

/// Wait until our dataset's version after `v0` is ready.
async fn wait_ready(kg: &Kaggle, dref: &str, v0: Option<u64>, opts: &SyncOpts) -> Result<Option<u64>> {
    let t0 = std::time::Instant::now();
    let mut i = 0usize;
    loop {
        match kg.dataset_status(dref).await {
            Ok(Some((st, v))) => {
                let newer = match (v0, v) {
                    (Some(a), Some(b)) => b > a,
                    _ => true,
                };
                if st == "ready" && newer {
                    return Ok(v);
                }
                if st == "error" || st == "failed" {
                    bail!("{dref}: Kaggle reports the new version as {st}");
                }
            }
            Ok(None) => {} // a new dataset may take a moment to appear
            Err(e) if kjobs::is_transient_err(&e) => {}
            Err(e) => return Err(e),
        }
        if t0.elapsed() >= opts.timeout {
            bail!("{dref}: the new version is not ready after {:?}", opts.timeout);
        }
        let step = opts.poll[i.min(opts.poll.len().saturating_sub(1))];
        i += 1;
        tokio::time::sleep(step.min(opts.timeout.saturating_sub(t0.elapsed()))).await;
    }
}

fn disable(ws: &Ws, dref: &str, why: &str) -> anyhow::Error {
    let msg = format!("SAFETY: {dref} is not private ({why}); the carrier is off until you make it private on kaggle.com (the harness re-checks and turns it back on by itself)");
    let _ = update(ws, |st| {
        st.safety = Some(msg.clone());
        st.safety_checked = Some(Utc::now());
    });
    let _ = ops::event(ws, "carrier_not_private", json!({"dataset": dref, "why": why}));
    ops::notify(&format!("hk {}: champion carrier is NOT private", ws.slug), &msg);
    anyhow::anyhow!(msg)
}

/// Bank rows follow the carrier: carried rows get `carrier` (and are no longer local-only);
/// rows the carrier no longer holds lose it. Idempotent.
pub fn record_bank(ws: &Ws) -> Result<Vec<String>> {
    let st = load(ws)?;
    let mut changed = vec![];
    for r in obj::bank_latest(ws)? {
        let want = held(ws, &r.task, &r.sha256).map(|h| h.path());
        if r.carrier == want && !(want.is_some() && r.local_only) {
            continue;
        }
        let mut n = r.clone();
        n.ts = Utc::now();
        n.note = Some(match &want {
            Some(p) => format!("carried in {p} (version {})", st.version.map(|v| v.to_string()).unwrap_or("?".into())),
            None => "no longer in the champion carrier".into(),
        });
        if want.is_some() {
            n.local_only = false;
        }
        n.carrier = want;
        changed.push(format!("{}:{} {}", n.task, obj::short(&n.sha256), n.carrier.as_deref().unwrap_or("-")));
        store::append_jsonl(&obj::bank_path(ws), &n)?;
    }
    Ok(changed)
}

/// Make the carrier hold exactly the champions `plan` wants: create the private dataset or push
/// one new version, wait until it is ready, check it is private and holds every file, then
/// record it (state, bank rows, event). Unchanged contents push nothing.
pub async fn sync(ws: &Ws, comp: &Comp, kg: &Kaggle, opts: &SyncOpts) -> Result<Synced> {
    let st0 = load(ws)?;
    let dref = kjobs::carrier_ref(kg.username(), &ws.slug);
    if let Some(s) = &st0.safety {
        // Re-checked on each due sync: once the user made it private again, the carrier is back.
        if kg.dataset_is_private(&dref).await.unwrap_or(false) {
            update(ws, |st| {
                st.safety = None;
                st.safety_checked = None;
            })?;
            ops::event(ws, "carrier_private_again", json!({"dataset": dref}))?;
            ops::notify(&format!("hk {}: champion carrier is private again", ws.slug), "The carrier is back on.");
        } else {
            update(ws, |st| st.safety_checked = Some(Utc::now()))?;
            bail!("{s}");
        }
    }
    let (wants, not) = plan(ws, comp)?;
    update(ws, |st| st.not_carried = not.clone())?;
    let keys = |v: Vec<(String, String)>| {
        let mut v = v;
        v.sort();
        v
    };
    let have = keys(st0.entries.iter().map(|e| (e.task.clone(), e.sha256.clone())).collect());
    let want = keys(wants.iter().map(|w| (w.entry.task.clone(), w.entry.sha256.clone())).collect());
    let clear = |ws: &Ws| update(ws, |st| {
        if st.dirty_since == st0.dirty_since {
            st.dirty_since = None;
            st.dirty_why.clear();
        }
        st.failures = 0;
        st.next_try = None;
        st.last_error = None;
    });
    if st0.dataset.as_deref() == Some(dref.as_str()) && st0.ready_at.is_some() && have == want {
        record_bank(ws)?;
        clear(ws)?;
        return Ok(Synced::Unchanged);
    }
    if wants.is_empty() && st0.dataset.is_none() {
        clear(ws)?;
        return Ok(Synced::Nothing("no champion needs the carrier".into()));
    }
    let stage = stage(ws, comp, &dref, &wants)?;
    let (created, v0) = match kg.dataset_status(&dref).await? {
        None => {
            kg.dataset_create_private(&stage.0, &dref).await?;
            (true, None)
        }
        Some((_, v0)) => {
            // Never upload into a dataset that is not private.
            if !kg.dataset_is_private(&dref).await? {
                return Err(disable(ws, &dref, "read-back before a new version"));
            }
            let notes = format!("champions: {}", want.iter().map(|(t, s)| format!("{t} {}", obj::short(s))).collect::<Vec<_>>().join(", "));
            kg.dataset_version(&stage.0, &dref, &notes).await?;
            (false, v0)
        }
    };
    drop(stage);
    let version = wait_ready(kg, &dref, v0, opts).await?;
    if !kg.dataset_is_private(&dref).await? {
        return Err(disable(ws, &dref, if created { "read-back after create" } else { "read-back after a new version" }));
    }
    let files: Vec<String> = kg.dataset_files(&dref).await?.into_iter().map(|f| f.rsplit('/').next().unwrap_or(&f).to_string()).collect();
    let missing: Vec<&str> = std::iter::once(MANIFEST).chain(wants.iter().map(|w| w.entry.zip.as_str())).filter(|n| !files.iter().any(|f| f == n)).collect();
    if !missing.is_empty() {
        bail!("{dref} is ready but lacks {missing:?} (files: {files:?})");
    }
    let entries: Vec<CarrierEntry> = wants.iter().map(|w| w.entry.clone()).collect();
    update(ws, |st| {
        st.dataset = Some(dref.clone());
        st.version = version;
        st.ready_at = Some(Utc::now());
        st.entries = entries.clone();
        st.versions_pushed += 1;
    })?;
    clear(ws)?;
    let rows = record_bank(ws)?;
    let names: Vec<String> = want.iter().map(|(t, s)| format!("{t}:{}", obj::short(s))).collect();
    ops::event(ws, "carrier_synced", json!({"dataset": dref, "created": created, "version": version, "entries": names, "bank_rows": rows, "not_carried": not}))?;
    Ok(Synced::Pushed { created, version, entries: names })
}

/// A failed sync: backoff, last error, one event.
pub fn record_failure(ws: &Ws, e: &anyhow::Error) -> Result<()> {
    let msg = store::tail(&format!("{e:#}"), 800);
    let (n, next) = update(ws, |st| {
        st.failures += 1;
        let d = BACKOFF_S[(st.failures as usize - 1).min(BACKOFF_S.len() - 1)];
        st.next_try = Some(Utc::now() + chrono::Duration::seconds(d));
        st.last_error = Some(msg.clone());
        (st.failures, st.next_try)
    })?;
    ops::event(ws, "carrier_sync_failed", json!({"error": msg, "failures": n, "next_try": next}))
}

fn running() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static R: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> = std::sync::OnceLock::new();
    R.get_or_init(Default::default)
}

/// The cross-process sync lock (`hk objective carrier --sync` against the service).
pub fn try_lock(ws: &Ws) -> Result<Option<std::fs::File>> {
    paths::ensure_dir(&obj::obj_dir(ws))?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(obj::obj_dir(ws).join("carrier.sync.lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// One sync now (the background loop and the CLI): lock, sync, record a failure.
pub async fn sync_once(ws: &Ws, opts: &SyncOpts) -> Result<Synced> {
    let comp = ops::load_comp(ws)?;
    if !obj::is_objective(&comp) {
        bail!("{} is not an exact_objective competition", ws.slug);
    }
    let Some(_lock) = try_lock(ws)? else { bail!("another carrier sync of {} is running", ws.slug) };
    let r = match Kaggle::new() {
        Ok(kg) => sync(ws, &comp, &kg, opts).await,
        Err(e) => Err(e),
    };
    if let Err(e) = &r {
        record_failure(ws, e)?;
    }
    r
}

/// Run due syncs in the background until the carrier is clean (or disabled). Never blocks the
/// caller; at most one task per workspace in this process. A no-op in unit tests (they call
/// `sync` with a fake CLI).
pub fn kick(ws: &Ws) {
    if cfg!(test) {
        return;
    }
    let Ok(st) = load(ws) else { return };
    if due_in(&st, Utc::now()).is_none() {
        return;
    }
    if !running().lock().unwrap_or_else(|e| e.into_inner()).insert(ws.root.clone()) {
        return;
    }
    let ws = ws.clone();
    tokio::spawn(async move {
        loop {
            let Some(wait) = load(&ws).ok().and_then(|st| due_in(&st, Utc::now())) else { break };
            if wait > 0 {
                tokio::time::sleep(Duration::from_secs(wait.min(60) as u64)).await;
                continue;
            }
            match sync_once(&ws, &SyncOpts::real()).await {
                Ok(r) => crate::serve::log("INFO", Some(&ws.slug), &format!("champion carrier: {r:?}")),
                Err(e) => {
                    crate::serve::log("WARN", Some(&ws.slug), &format!("champion carrier sync failed (retried with backoff): {e:#}"));
                    if e.to_string().contains("another carrier sync") {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                }
            }
        }
        running().lock().unwrap_or_else(|e| e.into_inner()).remove(&ws.root);
    });
}

/// `hk objective carrier <slug>`: the state in a few lines, and what a sync would upload now
/// (a dry run: reads local files only, nothing reaches Kaggle).
pub fn describe(ws: &Ws, comp: &Comp) -> Result<String> {
    let st = load(ws)?;
    let mut out = vec![format!(
        "dataset: {} (version {}, ready {})",
        st.dataset.as_deref().unwrap_or("none yet"),
        st.version.map(|v| v.to_string()).unwrap_or("?".into()),
        st.ready_at.map(|t| t.to_rfc3339()).unwrap_or("never".into())
    )];
    for e in &st.entries {
        out.push(format!("  {} {} {} ({} bytes, {})", e.task, obj::short(&e.sha256), e.zip, e.zip_bytes, e.source));
    }
    for (t, why) in &st.not_carried {
        out.push(format!("  not carried: {t}: {why}"));
    }
    if let Some(d) = st.dirty_since {
        out.push(format!("pending sync since {} ({})", d.to_rfc3339(), st.dirty_why.join("; ")));
    }
    if let Some(e) = &st.last_error {
        out.push(format!("last error ({} failure(s), next try {}): {e}", st.failures, st.next_try.map(|t| t.to_rfc3339()).unwrap_or_default()));
    }
    if let Some(s) = &st.safety {
        out.push(s.clone());
    }
    let (wants, not) = plan(ws, comp)?;
    let same = wants.len() == st.entries.len() && wants.iter().all(|w| st.entries.iter().any(|e| e.task == w.entry.task && e.sha256 == w.entry.sha256));
    out.push(format!("a sync now would {}:", if same && st.ready_at.is_some() { "change nothing" } else if st.dataset.is_some() { "push a new version" } else { "create the private dataset" }));
    for w in &wants {
        out.push(format!("  carry {} {} as {} ({} bytes, zip sha {}) from {}", w.entry.task, obj::short(&w.entry.sha256), w.entry.zip, w.entry.zip_bytes, obj::short(&w.entry.zip_sha256), w.src.display()));
    }
    for (t, why) in &not {
        out.push(format!("  cannot carry {t}: {why}"));
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::objective::tests::{rec, ws_with};
    use crate::model::Event;
    use std::os::unix::fs::PermissionsExt;

    /// Fake kaggle CLI for datasets: `fx/ds/VERSION` is the current version (absent = 404),
    /// `fx/ds/v<N>/` its files, `fx/ds/PUBLIC` makes the metadata read-back public; every call
    /// is appended to `fx/calls`. Kernel pushes go to `fx/pushes` / `fx/meta-<slug>.json`.
    pub(crate) fn fake_cli(dir: &Path) -> PathBuf {
        let fx = dir.join("fx");
        std::fs::create_dir_all(fx.join("ds")).unwrap();
        let script = dir.join("fake-kaggle");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
F={fx}
echo "$*" >> "$F/calls"
case "$1 $2" in
"datasets status")
  if [ -f "$F/ds/VERSION" ]; then echo "{{\"status\": \"ready\", \"current_version_number\": $(cat "$F/ds/VERSION")}}"
  else echo "403 Client Error: Forbidden for url: https://api.kaggle.com/v1/datasets.DatasetApiService/GetDatasetStatus" >&2; exit 1; fi ;;
"datasets list")
  if [ -f "$F/ds/VERSION" ]; then printf 'ref,title\n%s,x\n' "u/hk-gq-champions"; else echo "No datasets found"; fi ;;
"datasets create")
  echo 1 > "$F/ds/VERSION"; cp -r "$4" "$F/ds/v1"; rm -f "$F/ds/v1/dataset-metadata.json"
  echo "Your private Dataset is being created. Please check progress at https://www.kaggle.com/datasets/$3" ;;
"datasets version")
  v=$(( $(cat "$F/ds/VERSION") + 1 )); cp -r "$4" "$F/ds/v$v"; rm -f "$F/ds/v$v/dataset-metadata.json"; echo $v > "$F/ds/VERSION"
  echo "Dataset version is being created. Please check progress at https://www.kaggle.com/datasets/x" ;;
"datasets metadata")
  if [ -f "$F/ds/PUBLIC" ]; then echo '{{"info": {{"title": "x"}}}}' > "$5/dataset-metadata.json"
  else echo '{{"info": {{"isPrivate": true, "title": "x"}}}}' > "$5/dataset-metadata.json"; fi ;;
"datasets files")
  python3 -c "import json,os,sys;print(json.dumps([{{'name': n}} for n in sorted(os.listdir(sys.argv[1]))]))" "$F/ds/v$(cat "$F/ds/VERSION")" ;;
"datasets download")
  cp "$F/ds/v$(cat "$F/ds/VERSION")/$5" "$7/" ;;
"kernels push")
  s=$(python3 -c "import json,sys;print(json.load(open(sys.argv[1]))['id'].split('/')[1])" "$4/kernel-metadata.json")
  echo "$s" >> "$F/pushes"; cp "$4/kernel-metadata.json" "$F/meta-$s.json"; cp "$4/main.py" "$F/main-$s.py"
  echo "Kernel version 1 successfully pushed." ;;
"kernels pull") echo '{{"is_private": true}}' > "$6/kernel-metadata.json" ;;
*) echo "unexpected: $*" >&2; exit 1 ;;
esac
"#,
                fx = fx.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    pub(crate) fn test_kaggle(dir: &Path) -> Kaggle {
        let gov: &'static crate::sessions::Governor = Box::leak(Box::new(crate::sessions::Governor::new_in(dir.join("sessions"), 2, 4)));
        Kaggle::with_bin("u", fake_cli(dir).to_str().unwrap()).with_governor(gov)
    }

    pub(crate) fn fast() -> SyncOpts {
        SyncOpts { poll: vec![Duration::from_millis(10)], timeout: Duration::from_secs(10) }
    }

    fn zip_of(p: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let st = std::process::Command::new("python3")
            .args(["-c", "import sys, zipfile\nz = zipfile.ZipFile(sys.argv[1], 'w')\nz.writestr(sys.argv[2], sys.argv[3])\nz.close()"])
            .arg(p)
            .arg(name)
            .arg(body)
            .status()
            .unwrap();
        assert!(st.success());
    }

    /// A public champion of `task` whose notebook is gone, its zip only in `artifacts/`.
    pub(crate) fn public_champion(ws: &Ws, task: &str, sha: &str, body: &str, path: &str) -> TaskBankRec {
        let mut r = rec(task, sha, 25.0, Some(25.0), "public");
        r.source = TaskSource { kind: "public".into(), public_ref: Some("ozertuu/sota-apex".into()), ..Default::default() };
        r.licence = obj::DEFAULT_LICENCE.into();
        r.path = path.into();
        r.attribution = Some(json!({"ref": "ozertuu/sota-apex", "licence": obj::DEFAULT_LICENCE, "code_snapshot": "/home/x/public/code.txt"}));
        let z = obj::artifact_store(ws, task, sha);
        std::fs::create_dir_all(z.parent().unwrap()).unwrap();
        zip_of(&z, &format!("{task}.txt"), body);
        obj::bank_add(ws, &r).unwrap();
        obj::promote(ws, &r, "t").unwrap();
        r
    }

    fn calls(d: &Path) -> Vec<String> {
        std::fs::read_to_string(d.join("fx/calls")).unwrap_or_default().lines().map(String::from).collect()
    }

    /// gq's situation at serve start: every champion is public, its notebook gone (404), its zip
    /// only local. The sync creates ONE private dataset (never the public flag) holding exactly
    /// those zips plus a carrier manifest, waits until it is ready and private, then records it
    /// on the bank rows, which are attached as a dataset from then on. An own-build champion
    /// stays in its build kernel output. Unchanged contents push nothing; a promotion pushes one
    /// new version; a public read-back disables the carrier.
    #[tokio::test]
    async fn serve_start_sync_creates_a_private_carrier_and_versions_on_change() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(&d.path().join("ws"));
        let (sa, sb) = ("a".repeat(64), "b".repeat(64));
        let a = public_champion(&ws, "a", &sa, "37", "kaggle:ozertuu/sota-apex:@extract");
        public_champion(&ws, "b", &sb, "480", "kaggle:u/hk-gq-ing-051c0617:hk_artifacts/pdc7338ef/b.zip");
        let mut own = rec("c", &"c".repeat(64), 5.0, Some(5.0), "exp");
        own.path = "kaggle:u/hk-gq-e0001-build:hk_artifacts/c-c0.zip".into();
        obj::bank_add(&ws, &own).unwrap();
        obj::promote(&ws, &own, "t").unwrap();
        mark_dirty(&ws, "serve start").unwrap();
        assert_eq!(due_in(&load(&ws).unwrap(), Utc::now() + chrono::Duration::seconds(DEBOUNCE_S + 1)), Some(0));
        let kg = test_kaggle(d.path());
        let r = sync(&ws, &comp, &kg, &fast()).await.unwrap();
        assert!(matches!(&r, Synced::Pushed { created: true, version: Some(1), entries } if entries.len() == 2), "{r:?}");
        let c = calls(d.path());
        let create: Vec<&String> = c.iter().filter(|l| l.starts_with("datasets create")).collect();
        assert_eq!(create.len(), 1, "{c:?}");
        assert!(!create[0].split_whitespace().any(|w| w == "-u" || w.starts_with("--public")), "never public: {}", create[0]);
        assert!(c.iter().any(|l| l.starts_with("datasets metadata u/hk-gq-champions")), "privacy read back: {c:?}");
        // The dataset: two .hkz zips (byte-identical to the local ones) and the manifest.
        let v1 = d.path().join("fx/ds/v1");
        let mut names: Vec<String> = std::fs::read_dir(&v1).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, vec![format!("a-{}.hkz", &sa[..16]), format!("b-{}.hkz", &sb[..16]), MANIFEST.to_string()]);
        let man: Value = serde_json::from_str(&std::fs::read_to_string(v1.join(MANIFEST)).unwrap()).unwrap();
        assert_eq!(man["kind"], "carrier");
        let ea = man["entries"].as_array().unwrap().iter().find(|e| e["task"] == "a").unwrap().clone();
        assert_eq!(ea["sha256"], json!(sa));
        let zbytes = std::fs::read(v1.join(ea["zip"].as_str().unwrap())).unwrap();
        assert_eq!(zbytes, std::fs::read(obj::artifact_store(&ws, "a", &sa)).unwrap());
        assert_eq!(ea["zip_sha256"], json!(store::sha256_hex(&zbytes)));
        assert_eq!((ea["licence"].as_str(), ea["source"].as_str()), (Some(obj::DEFAULT_LICENCE), Some("public:ozertuu/sota-apex")));
        assert_eq!(ea["derived_from"][0]["ref"], "ozertuu/sota-apex");
        let ms = man.to_string();
        assert!(!ms.contains("code_snapshot") && !ms.contains("salt") && !ms.contains("/home/"), "{ms}");
        assert!(!std::fs::read_dir(obj::obj_dir(&ws)).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".carrier-stage-")), "stage removed");
        // State, bank rows, attach.
        let st = load(&ws).unwrap();
        assert_eq!((st.dataset.as_deref(), st.version, st.entries.len(), st.dirty_since), (Some("u/hk-gq-champions"), Some(1), 2, None));
        let ra = obj::champion(&ws, "a").unwrap().unwrap();
        assert_eq!(ra.carrier.as_deref(), Some(format!("kaggle-dataset:u/hk-gq-champions:a-{}.hkz", &sa[..16]).as_str()));
        assert_eq!(obj::champion(&ws, "c").unwrap().unwrap().carrier, None, "own build output: not carried");
        let at = obj::champion_access(&ws, &comp, "a").unwrap().unwrap().attach.unwrap();
        assert!(at.dataset && !at.public && at.kref() == "u/hk-gq-champions" && at.file == format!("a-{}.hkz", &sa[..16]), "{at:?}");
        let atc = obj::champion_access(&ws, &comp, "c").unwrap().unwrap().attach.unwrap();
        assert!(!atc.dataset && atc.kref() == "u/hk-gq-e0001-build");
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "carrier_synced"));
        // Unchanged: nothing is created or versioned.
        mark_dirty(&ws, "serve start").unwrap();
        assert_eq!(sync(&ws, &comp, &kg, &fast()).await.unwrap(), Synced::Unchanged);
        assert!(!calls(d.path()).iter().any(|l| l.starts_with("datasets version")));
        assert!(load(&ws).unwrap().dirty_since.is_none());
        // A promotion marks a sync; one new version carries it.
        let sa2 = "d".repeat(64);
        let mut a2 = a.clone();
        a2.sha256 = sa2.clone();
        a2.cost_score = 20.0;
        let z = obj::artifact_store(&ws, "a", &sa2);
        zip_of(&z, "a.txt", "30");
        obj::bank_add(&ws, &a2).unwrap();
        obj::promote(&ws, &a2, "better").unwrap();
        assert!(load(&ws).unwrap().dirty_since.is_some(), "promotion marks the carrier");
        let r = sync(&ws, &comp, &kg, &fast()).await.unwrap();
        assert!(matches!(&r, Synced::Pushed { created: false, version: Some(2), .. }), "{r:?}");
        let c = calls(d.path());
        assert_eq!(c.iter().filter(|l| l.starts_with("datasets version")).count(), 1);
        assert_eq!(c.iter().filter(|l| l.starts_with("datasets create")).count(), 1);
        assert!(d.path().join("fx/ds/v2").join(format!("a-{}.hkz", &sa2[..16])).exists());
        assert!(held(&ws, "a", &sa).is_none() && held(&ws, "a", &sa2).is_some());
        assert_eq!(obj::bank_find(&ws, "a", &sa).unwrap().unwrap().carrier, None, "the old champion is no longer carried");
        // A public read-back: the carrier is disabled, nothing is attached from it.
        std::fs::write(d.path().join("fx/ds/PUBLIC"), "").unwrap();
        mark_dirty(&ws, "test").unwrap();
        let mut a3 = a2.clone();
        a3.sha256 = "e".repeat(64);
        zip_of(&obj::artifact_store(&ws, "a", &a3.sha256), "a.txt", "29");
        obj::bank_add(&ws, &a3).unwrap();
        obj::promote(&ws, &a3, "better").unwrap();
        let e = sync(&ws, &comp, &kg, &fast()).await.unwrap_err();
        assert!(e.to_string().contains("SAFETY"), "{e:#}");
        assert_eq!(calls(d.path()).iter().filter(|l| l.starts_with("datasets version")).count(), 1, "no upload into a public dataset");
        assert!(load(&ws).unwrap().safety.is_some() && held(&ws, "b", &sb).is_none());
        assert!(due_in(&load(&ws).unwrap(), Utc::now()).unwrap() > SAFETY_RECHECK_S - 60, "only an hourly privacy re-check is due");
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "carrier_not_private"));
        // Still public on the re-check: stays off, nothing uploaded.
        assert!(sync(&ws, &comp, &kg, &fast()).await.unwrap_err().to_string().contains("SAFETY"));
        assert_eq!(calls(d.path()).iter().filter(|l| l.starts_with("datasets version")).count(), 1);
        // Made private again: the carrier turns itself back on.
        std::fs::remove_file(d.path().join("fx/ds/PUBLIC")).unwrap();
        sync(&ws, &comp, &kg, &fast()).await.unwrap();
        assert!(load(&ws).unwrap().safety.is_none());
        assert!(crate::events::read_all::<Event>(&ws).iter().any(|e| e.kind == "carrier_private_again"));
    }

    /// What may not be exposed is never carried (build kernels read the whole carrier), a
    /// champion without a local zip is reported, not fetched; a local-only row held by the
    /// carrier is no longer local-only; failures back off.
    #[tokio::test]
    async fn plan_gates_licence_and_local_copies() {
        let d = tempfile::tempdir().unwrap();
        let (ws, comp) = ws_with(&d.path().join("ws"));
        let mut mit = public_champion(&ws, "a", &"a".repeat(64), "37", "kaggle:ozertuu/sota-apex:@extract");
        mit.licence = "MIT".into();
        obj::bank_add(&ws, &mit).unwrap();
        let mut gone = rec("b", &"b".repeat(64), 400.0, Some(400.0), "exp");
        gone.path = "kaggle:u/hk-gq-e0002-build:hk_artifacts/b-c0.zip".into();
        gone.local_only = true;
        obj::bank_add(&ws, &gone).unwrap();
        obj::promote(&ws, &gone, "t").unwrap();
        let (wants, not) = plan(&ws, &comp).unwrap();
        assert!(wants.is_empty(), "{wants:?}");
        assert!(not["a"].contains("MIT"), "{not:?}");
        assert!(not["b"].contains("no local copy"), "{not:?}");
        zip_of(&obj::artifact_store(&ws, "b", &gone.sha256), "b.txt", "400");
        let kg = test_kaggle(d.path());
        assert!(matches!(sync(&ws, &comp, &kg, &fast()).await.unwrap(), Synced::Pushed { created: true, .. }));
        let rb = obj::champion(&ws, "b").unwrap().unwrap();
        assert!(!rb.local_only && rb.carrier.is_some(), "{rb:?}");
        record_failure(&ws, &anyhow::anyhow!("boom")).unwrap();
        record_failure(&ws, &anyhow::anyhow!("boom")).unwrap();
        mark_dirty(&ws, "t").unwrap();
        let st = load(&ws).unwrap();
        assert_eq!(st.failures, 2);
        assert!(due_in(&st, Utc::now()).unwrap() > 200, "second failure: 5 min backoff");
    }
}
