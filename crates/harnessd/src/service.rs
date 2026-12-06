//! The systemd user unit around `hk serve`, which never starts on its own.
//!
//! `hk service install` installs the binary as `~/.local/lib/hk/hk-<ver>-<sha>`, points the
//! `~/.local/bin/hk` symlink at it, and writes `hk.service` plus `hk-alert.service`. Neither has
//! an `[Install]` section and neither is ever enabled: after a reboot nothing runs until the
//! user types `hk start`; then it stays up (restart on crash) until `hk stop`.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The default instance's units (an instance `e2e` has `hk-e2e.service`, see `paths::unit_name`).
#[allow(dead_code)]
pub const UNIT: &str = "hk.service";
#[allow(dead_code)]
pub const ALERT_UNIT: &str = "hk-alert.service";
/// Old builds kept next to the current one.
pub const KEEP_OLD: usize = 3;

pub fn unit_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| crate::paths::home_dir().join(".config"));
    base.join("systemd/user")
}

pub fn lib_dir() -> PathBuf {
    crate::paths::home_dir().join(".local/lib/hk")
}

pub fn bin_link() -> PathBuf {
    crate::paths::home_dir().join(".local/bin/hk")
}

/// An instance's own binary copy and link (G50): installing or upgrading `e2e` never repoints
/// the real `~/.local/bin/hk` that `hk.service` runs.
pub fn lib_dir_for(instance: Option<&str>) -> PathBuf {
    match instance {
        Some(i) => lib_dir().join(format!("inst-{i}")),
        None => lib_dir(),
    }
}

pub fn bin_link_for(instance: Option<&str>) -> PathBuf {
    match instance {
        Some(i) => crate::paths::home_dir().join(format!(".local/bin/hk-{i}")),
        None => bin_link(),
    }
}

pub struct UnitParams {
    /// ExecStart binary: the `~/.local/bin/hk` symlink (upgrades repoint it).
    pub exe: PathBuf,
    /// Absolute PATH resolved at install time (user units get a minimal one).
    pub path_env: String,
    /// HK_HOME, when the installing shell had one.
    pub hk_home: Option<String>,
    pub systemctl: String,
    /// The instance (G50): None for `hk.service`.
    pub instance: Option<String>,
    /// More `Environment=` lines (an instance's HK_KAGGLE_BIN, HK_NO_SUBMIT …).
    pub extra_env: Vec<(String, String)>,
}

impl UnitParams {
    fn unit(&self) -> String {
        match &self.instance {
            Some(i) => format!("hk-{i}.service"),
            None => "hk.service".into(),
        }
    }
    fn alert(&self) -> String {
        match &self.instance {
            Some(i) => format!("hk-{i}-alert.service"),
            None => "hk-alert.service".into(),
        }
    }
    fn scope_glob(&self) -> String {
        match &self.instance {
            Some(i) => format!("hkx-{i}-*.scope"),
            None => "hk-*.scope".into(),
        }
    }
    fn env(&self) -> String {
        let mut env = env_line("PATH", &self.path_env);
        if let Some(h) = &self.hk_home {
            env.push_str(&env_line("HK_HOME", h));
        }
        if let Some(i) = &self.instance {
            env.push_str(&env_line("HK_INSTANCE", i));
        }
        for (k, v) in &self.extra_env {
            env.push_str(&env_line(k, v));
        }
        env
    }
}

/// Quote one word for a unit file command line or assignment (and escape `%` specifiers).
pub fn sd_quote(s: &str) -> String {
    let s = s.replace('%', "%%");
    if !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || "\"'\\;$".contains(c)) {
        return s;
    }
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "$$"))
}

fn env_line(k: &str, v: &str) -> String {
    format!("Environment={}\n", sd_quote(&format!("{k}={v}")))
}

pub fn hk_unit(p: &UnitParams) -> String {
    let exe = sd_quote(&p.exe.to_string_lossy());
    let env = p.env();
    let alert = p.alert();
    let desc = match &p.instance {
        Some(i) => format!("Kaggle harness supervisor (hk serve, instance {i})"),
        None => "Kaggle harness supervisor (hk serve)".into(),
    };
    let glob = p.scope_glob();
    format!(
        "# Written by `hk service install`. Never enabled: start it with `hk start`, stop with `hk stop`.
[Unit]
Description={desc}
Documentation=man:systemd.service(5)
OnFailure={alert}
StartLimitIntervalSec=1h
StartLimitBurst=8

[Service]
Type=notify
NotifyAccess=main
ExecStart={exe} serve
WatchdogSec=120s
TimeoutStartSec=5min
Restart=on-failure
RestartSec=10s
RestartSteps=5
RestartMaxDelaySec=15min
# 78 = configuration error: alert, no restart loop.
RestartPreventExitStatus=78
SuccessExitStatus=0
KillMode=mixed
KillSignal=SIGTERM
TimeoutStopSec=90s
ExecStopPost=-{systemctl} --user stop '{glob}'
ExecStopPost=-{exe} alert --stop-post
{env}",
        systemctl = sd_quote(&p.systemctl),
    )
}

pub fn alert_unit(p: &UnitParams) -> String {
    let exe = sd_quote(&p.exe.to_string_lossy());
    let env = p.env();
    let unit = p.unit();
    format!(
        "# Written by `hk service install`: runs when {unit} fails or hits its start limit.
[Unit]
Description=Alert: the Kaggle harness supervisor failed

[Service]
Type=oneshot
ExecStart={exe} alert --supervisor-failed
TimeoutStartSec=2min
{env}"
    )
}

fn which(name: &str, path: &str) -> Option<PathBuf> {
    path.split(':').map(|d| Path::new(d).join(name)).find(|p| p.is_file())
}

fn params() -> UnitParams {
    params_for(crate::paths::instance())
}

/// Unit parameters for an instance. An instance other than the default always pins its own
/// HK_HOME (never the real harness home) and `HK_NO_SUBMIT=1` unless the installing shell set
/// `HK_NO_SUBMIT=0`; `HK_KAGGLE_BIN` is passed through when set.
pub fn params_for(instance: Option<String>) -> UnitParams {
    unit_params(instance, std::env::var("HK_HOME").ok().filter(|h| !h.is_empty()), std::env::var("HK_NO_SUBMIT").ok(), std::env::var("HK_KAGGLE_BIN").ok())
}

/// `params_for` with the installing shell's HK_HOME / HK_NO_SUBMIT / HK_KAGGLE_BIN given.
pub fn unit_params(instance: Option<String>, env_home: Option<String>, no_submit: Option<String>, kaggle_bin: Option<String>) -> UnitParams {
    let path_env = std::env::var("PATH").unwrap_or_default();
    // Absolute entries only, ~/.local/bin first (claude, kaggle, hk live there).
    let local = crate::paths::home_dir().join(".local/bin").to_string_lossy().to_string();
    let mut parts: Vec<String> = vec![local];
    for d in path_env.split(':') {
        if d.starts_with('/') && !parts.iter().any(|p| p == d) {
            parts.push(d.to_string());
        }
    }
    for d in ["/usr/local/bin", "/usr/bin", "/bin"] {
        if !parts.iter().any(|p| p == d) {
            parts.push(d.to_string());
        }
    }
    let path_env = parts.join(":");
    let mut extra_env = vec![];
    let mut hk_home = env_home;
    if let Some(i) = &instance {
        let real = crate::paths::instance_home(&crate::paths::home_dir(), None);
        let mine = crate::paths::instance_home(&crate::paths::home_dir(), Some(i));
        if hk_home.as_deref().map(|h| Path::new(h) == real.as_path()).unwrap_or(true) {
            hk_home = Some(mine.to_string_lossy().to_string());
        }
        if no_submit.as_deref().map(|v| v != "0").unwrap_or(true) {
            extra_env.push(("HK_NO_SUBMIT".to_string(), "1".to_string()));
        }
        if let Some(k) = kaggle_bin {
            extra_env.push(("HK_KAGGLE_BIN".to_string(), k));
        }
    }
    UnitParams {
        exe: bin_link_for(instance.as_deref()),
        systemctl: which("systemctl", &path_env).map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|| "/usr/bin/systemctl".into()),
        path_env,
        hk_home,
        instance,
        extra_env,
    }
}

fn unit() -> String {
    crate::paths::unit_name()
}

fn alert() -> String {
    crate::paths::alert_unit_name()
}

// ---------- binaries ----------

pub fn build_name(bytes: &[u8]) -> String {
    format!("hk-{}-{}", env!("CARGO_PKG_VERSION"), &crate::store::sha256_hex(bytes)[..10])
}

/// Copy `src` to `<lib>/hk-<ver>-<sha>`, repoint `link` at it atomically, keep `KEEP_OLD` old
/// builds. Returns the installed path.
pub fn install_binary_into(src: &Path, lib: &Path, link: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let bytes = std::fs::read(src).with_context(|| format!("read {}", src.display()))?;
    crate::paths::ensure_dir(lib)?;
    let dest = lib.join(build_name(&bytes));
    if !dest.exists() {
        let tmp = lib.join(format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&tmp, &bytes)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        std::fs::rename(&tmp, &dest)?;
    }
    if let Some(d) = link.parent() {
        crate::paths::ensure_dir(d)?;
    }
    if link.exists() && !link.is_symlink() {
        bail!("{} is a regular file, not the harness symlink; move it away first", link.display());
    }
    let tmp = link.with_file_name(format!(".hk-link-{}", uuid::Uuid::new_v4().simple()));
    std::os::unix::fs::symlink(&dest, &tmp)?;
    std::fs::rename(&tmp, link)?;
    prune_builds(lib, &dest, KEEP_OLD)?;
    Ok(dest)
}

/// Delete all but the current build and the `keep` newest others.
pub fn prune_builds(lib: &Path, current: &Path, keep: usize) -> Result<Vec<PathBuf>> {
    let mut old: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(lib)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.file_name().map(|n| n.to_string_lossy().starts_with("hk-")).unwrap_or(false) && p != current)
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .collect();
    old.sort();
    old.reverse();
    let mut gone = vec![];
    for (_, p) in old.into_iter().skip(keep) {
        if std::fs::remove_file(&p).is_ok() {
            gone.push(p);
        }
    }
    Ok(gone)
}

// ---------- systemctl ----------

async fn sysctl(args: &[&str]) -> Result<(bool, String)> {
    let o = tokio::process::Command::new("systemctl").arg("--user").args(args).output().await.context("systemctl --user")?;
    Ok((o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)).trim().to_string()))
}

async fn show(props: &[&str]) -> std::collections::HashMap<String, String> {
    let u = unit();
    let mut a = vec!["show", u.as_str()];
    for p in props {
        a.push("-p");
        a.push(p);
    }
    sysctl(&a).await.map(|(_, s)| s.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect()).unwrap_or_default()
}

pub async fn is_active() -> bool {
    sysctl(&["is-active", "--quiet", &unit()]).await.map(|r| r.0).unwrap_or(false)
}

fn installed() -> bool {
    unit_dir().join(unit()).exists()
}

/// Write both units; returns whether anything changed.
fn write_units(p: &UnitParams) -> Result<bool> {
    let dir = unit_dir();
    crate::paths::ensure_dir(&dir)?;
    let mut changed = false;
    for (name, body) in [(p.unit(), hk_unit(p)), (p.alert(), alert_unit(p))] {
        let f = dir.join(name);
        if std::fs::read_to_string(&f).ok().as_deref() != Some(body.as_str()) {
            crate::store::write_atomic(&f, body.as_bytes())?;
            changed = true;
        }
    }
    Ok(changed)
}

pub async fn install() -> Result<()> {
    let src = std::env::current_exe()?;
    let p = params();
    let inst = p.instance.clone();
    let dest = install_binary_into(&src, &lib_dir_for(inst.as_deref()), &bin_link_for(inst.as_deref()))?;
    println!("binary {} -> {}", bin_link_for(inst.as_deref()).display(), dest.display());
    write_units(&p)?;
    sysctl(&["daemon-reload"]).await?;
    let (u, a) = (p.unit(), p.alert());
    println!("units {} and {} written (not enabled: nothing starts at login or boot)", unit_dir().join(&u).display(), unit_dir().join(&a).display());
    if let Some(h) = &p.hk_home {
        println!("harness home {h}");
    }
    if let Ok((_, s)) = sysctl(&["is-enabled", &u]).await {
        if s.trim() == "enabled" {
            println!("warning: {u} is enabled somewhere; the harness never enables it (`systemctl --user disable {u}`)");
        }
    }
    match &p.instance {
        Some(i) => println!("start it with `hk --instance {i} start`, stop it with `hk --instance {i} stop`"),
        None => println!("start it with `hk start`, stop it with `hk stop`"),
    }
    Ok(())
}

pub async fn uninstall() -> Result<()> {
    if is_active().await {
        stop().await?;
    }
    for n in [unit(), alert()] {
        let _ = std::fs::remove_file(unit_dir().join(n));
    }
    sysctl(&["daemon-reload"]).await?;
    let _ = sysctl(&["reset-failed", &unit(), &alert()]).await;
    println!("units removed; binaries stay in {} (and {})", lib_dir().display(), bin_link().display());
    Ok(())
}

pub async fn start() -> Result<()> {
    if !installed() {
        bail!("the service is not installed: run `hk service install` first");
    }
    if is_active().await {
        println!("already running");
    } else {
        let u = unit();
        println!("starting {u} (doctor checks run first) …");
        let (ok, out) = sysctl(&["start", &u]).await?;
        if !ok {
            bail!("systemctl --user start {u} failed: {out}\nsee `hk service logs`");
        }
    }
    let mut last = None;
    for _ in 0..50 {
        match crate::ctl::hello_at(&crate::ctl::socket_path()).await {
            Ok((v, warn)) => {
                println!("supervisor {} running (pid {})", v["version"].as_str().unwrap_or("?"), v["pid"]);
                if let Some(w) = warn {
                    println!("warning: {w}");
                }
                if let Ok(st) = crate::ctl::call("status", json!({})).await {
                    println!("{}", render_status(&st));
                }
                return Ok(());
            }
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("started, but the control socket does not answer: {:#}", last.unwrap())
}

pub async fn stop() -> Result<()> {
    if !is_active().await {
        println!("not running");
    } else {
        let u = unit();
        println!("stopping {u} (loops finish their step, workers are interrupted) …");
        let (ok, out) = sysctl(&["stop", &u]).await?;
        if !ok {
            bail!("systemctl --user stop {u} failed: {out}");
        }
    }
    let scopes = sysctl(&["list-units", "--type=scope", "--no-legend", "--plain", &crate::paths::scope_glob()]).await.map(|r| r.1).unwrap_or_default();
    let n = scopes.lines().filter(|l| !l.trim().is_empty()).count();
    let sup = crate::serve::supervisor_pid();
    match (n, sup) {
        (0, None) => println!("stopped: no supervisor, no worker scopes"),
        (n, s) => println!("warning: still running: {n} worker scope(s), supervisor pid {s:?}"),
    }
    Ok(())
}

pub fn render_status(st: &Value) -> String {
    let mut l = vec![];
    l.push(format!(
        "pid {} since {} · claude slots {}/{} · kaggle GPU {}/{} CPU {}/{} · slack {}{}{}",
        st["pid"],
        st["started"].as_str().unwrap_or("?"),
        st["claude_slots"]["in_use"],
        st["claude_slots"]["cap"],
        st["kaggle_sessions"]["gpu"],
        st["kaggle_sessions"]["gpu_cap"],
        st["kaggle_sessions"]["cpu"],
        st["kaggle_sessions"]["cpu_cap"],
        st["slack_mode"].as_str().unwrap_or("off"),
        if st["slack_owner"] == true { " (owner)" } else { "" },
        if st["draining"] == true { " · DRAINING" } else { "" },
    ));
    if let Some(c) = st["comps"].as_object() {
        for (slug, a) in c {
            let lp = st["loops"].as_array().and_then(|v| v.iter().find(|x| x["slug"] == slug.as_str()).cloned());
            let extra = match lp {
                Some(x) => format!(
                    " · loop {}{}{}",
                    x["state"].as_str().unwrap_or("?"),
                    x["panics"].as_u64().filter(|n| *n > 0).map(|n| format!(", {n} panic(s)")).unwrap_or_default(),
                    x["last_error"].as_str().map(|e| format!(", last error: {}", crate::store::tail(e, 120))).unwrap_or_default()
                ),
                None => String::new(),
            };
            l.push(format!("  {slug}: {}{extra}", a.as_str().map(String::from).unwrap_or_else(|| a.to_string())));
        }
    }
    let s = &st["suspended"];
    if s["count"].as_u64().unwrap_or(0) > 0 {
        l.push(format!("  slept {} time(s), {:.1} h", s["count"], s["secs"].as_f64().unwrap_or(0.0) / 3600.0));
    }
    if let Some(d) = st["doctor"].as_array().filter(|d| !d.is_empty()) {
        for c in d {
            l.push(format!("  doctor {}: {} {}", c["name"].as_str().unwrap_or(""), c["level"].as_str().unwrap_or(""), c["detail"].as_str().unwrap_or("")));
        }
    }
    l.join("\n")
}

pub async fn status() -> Result<()> {
    if !installed() {
        println!("not installed (`hk service install`)");
        return Ok(());
    }
    let m = show(&["ActiveState", "SubState", "NRestarts", "ActiveEnterTimestamp", "Result", "MainPID", "UnitFileState"]).await;
    let g = |k: &str| m.get(k).cloned().unwrap_or_default();
    println!("{}: {} ({}), result {}, restarts {}, since {}, unit file {}", unit(), g("ActiveState"), g("SubState"), g("Result"), g("NRestarts"), g("ActiveEnterTimestamp"), g("UnitFileState"));
    if g("ActiveState") == "active" {
        match crate::ctl::hello_at(&crate::ctl::socket_path()).await {
            Ok((_, warn)) => {
                if let Some(w) = warn {
                    println!("warning: {w}");
                }
                println!("{}", render_status(&crate::ctl::call("status", json!({})).await?));
            }
            Err(e) => println!("control socket: {e:#}"),
        }
    }
    Ok(())
}

/// The journal of the service; with a slug only that competition's tagged lines.
pub async fn logs(slug: Option<String>, follow: bool, lines: usize) -> Result<()> {
    use tokio::io::AsyncBufReadExt;
    let mut c = tokio::process::Command::new("journalctl");
    let u = unit();
    c.args(["--user-unit", u.as_str(), "-o", "cat", "--no-pager"]);
    if follow {
        c.arg("-f");
    }
    if slug.is_none() {
        c.arg("-n").arg(lines.to_string());
    }
    let mut child = c.stdout(std::process::Stdio::piped()).spawn().context("journalctl")?;
    let out = child.stdout.take().unwrap();
    let mut r = tokio::io::BufReader::new(out).lines();
    let tag = slug.map(|s| format!("[{s}]"));
    let mut keep: std::collections::VecDeque<String> = Default::default();
    while let Some(l) = r.next_line().await? {
        if tag.as_ref().map(|t| l.contains(t.as_str())).unwrap_or(true) {
            if follow || tag.is_none() {
                println!("{l}");
            } else {
                keep.push_back(l);
                if keep.len() > lines {
                    keep.pop_front();
                }
            }
        }
    }
    for l in keep {
        println!("{l}");
    }
    let _ = child.wait().await;
    Ok(())
}

/// The source checkout `upgrade` builds from: `$HK_SRC`, else (a source build) the checkout it
/// was built in. A packaged build (.deb, `--cfg hk_packaged`) embeds no build path: it is
/// upgraded by installing the newer package, or from a checkout named by `$HK_SRC`.
fn source_dir() -> Result<PathBuf> {
    if let Some(s) = std::env::var_os("HK_SRC") {
        return Ok(PathBuf::from(s));
    }
    #[cfg(hk_packaged)]
    {
        bail!("this hk was installed from the .deb: install the newer kaggle-harness package (or set HK_SRC to a source checkout)")
    }
    #[cfg(not(hk_packaged))]
    {
        Ok(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
    }
}

/// Where the app's builds live (a separate dir: `prune_builds` keeps per-dir counts).
pub fn app_lib_dir() -> PathBuf {
    lib_dir().join("app")
}

pub fn app_link() -> PathBuf {
    crate::paths::home_dir().join(".local/bin/hk-app")
}

/// Build hk and hk-app, install both, drain the running supervisor (10 min grace), restart it
/// (G13). The app picks up its new binary on its next start; `hello.build` tells it the
/// service changed.
pub async fn upgrade(grace_s: u64) -> Result<()> {
    let src = source_dir()?;
    println!("building hk and hk-app in {} …", src.display());
    let st = tokio::process::Command::new("cargo").args(["build", "--release", "-p", "harnessd", "-p", "hk-app"]).current_dir(&src).status().await.context("cargo build")?;
    if !st.success() {
        bail!("build failed; nothing changed");
    }
    let inst = crate::paths::instance();
    let dest = install_binary_into(&src.join("target/release/hk"), &lib_dir_for(inst.as_deref()), &bin_link_for(inst.as_deref()))?;
    println!("installed {} (link {})", dest.display(), bin_link_for(inst.as_deref()).display());
    let app = src.join("target/release/hk-app");
    if inst.is_some() {
        println!("instance {}: the app binary is shared; run it from target/release/hk-app", inst.as_deref().unwrap_or(""));
    } else if app.exists() {
        let d = install_binary_into(&app, &app_lib_dir(), &app_link())?;
        println!("installed {} (link {}); restart the app to use it", d.display(), app_link().display());
    } else {
        println!("warning: no target/release/hk-app after the build; the app was not installed");
    }
    if write_units(&params())? {
        sysctl(&["daemon-reload"]).await?;
        println!("units updated");
    }
    if !is_active().await {
        println!("the service is not running; `hk start` uses the new build");
        return Ok(());
    }
    println!("draining: no new workers, up to {grace_s} s for running steps …");
    match crate::ctl::call("drain", json!({"grace_s": grace_s})).await {
        Ok(v) => {
            if let Some(a) = v["aborted"].as_array().filter(|a| !a.is_empty()) {
                println!("checkpoint-stopped mid-step (reconciled after the restart): {a:?}");
            }
        }
        Err(e) => println!("drain failed ({e:#}); restarting anyway"),
    }
    let (ok, out) = sysctl(&["restart", &unit()]).await?;
    if !ok {
        bail!("restart failed: {out}");
    }
    for _ in 0..50 {
        if let Ok((v, _)) = crate::ctl::hello_at(&crate::ctl::socket_path()).await {
            println!("supervisor restarted on {}", v["exe"].as_str().unwrap_or("?"));
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("restarted, but the control socket does not answer")
}

// ---------- alerts ----------

/// `hk alert --supervisor-failed` (hk-alert.service, via OnFailure=).
pub async fn alert_failed() -> Result<()> {
    let m = show(&["Result", "NRestarts", "ExecMainStatus", "ActiveState"]).await;
    let g = |k: &str| m.get(k).cloned().unwrap_or_default();
    let why = match g("Result").as_str() {
        "start-limit-hit" => "it crashed 8 times within an hour and systemd gave up".to_string(),
        "watchdog" => "the watchdog killed it (the runtime stopped responding)".to_string(),
        "exit-code" if g("ExecMainStatus") == "78" => "configuration error (exit 78): it will not restart by itself".to_string(),
        r => format!("result {r}, exit status {}", g("ExecMainStatus")),
    };
    let tail = tokio::process::Command::new("journalctl").args(["--user-unit", &unit(), "-n", "8", "-o", "cat", "--no-pager"]).output().await.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    crate::ops::notify_level(crate::slackfmt::Level::Ping, "hk: supervisor failed", &format!("{why}. Nothing runs until it is started again: the app shows it as failed, with Logs and Start under Settings › Service.\n{}", crate::store::tail(tail.trim(), 900)));
    Ok(())
}

/// `hk alert --stop-post` (ExecStopPost=): a watchdog kill pings at once (systemd restarts it).
pub async fn alert_stop_post() -> Result<()> {
    let result = std::env::var("SERVICE_RESULT").unwrap_or_default();
    if result == "watchdog" {
        crate::ops::notify_level(crate::slackfmt::Level::Ping, "hk: supervisor killed by the watchdog", "The runtime stopped pinging for 120 s; systemd restarts it by itself. The app's Settings › Service › Logs shows the last lines.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> UnitParams {
        UnitParams { exe: "/home/u/.local/bin/hk".into(), path_env: "/home/u/.local/bin:/usr/bin:/bin".into(), hk_home: Some("/home/u/hk home".into()), systemctl: "/usr/bin/systemctl".into(), instance: None, extra_env: vec![] }
    }

    #[test]
    fn unit_never_autostarts_and_has_the_settings() {
        let u = hk_unit(&p());
        assert!(!u.contains("[Install]") && !u.contains("WantedBy") && !u.contains("Alias="), "{u}");
        for want in [
            "Type=notify",
            "ExecStart=/home/u/.local/bin/hk serve",
            "WatchdogSec=120s",
            "Restart=on-failure",
            "RestartSec=10s",
            "RestartSteps=5",
            "RestartMaxDelaySec=15min",
            "StartLimitIntervalSec=1h",
            "StartLimitBurst=8",
            "OnFailure=hk-alert.service",
            "RestartPreventExitStatus=78",
            "KillMode=mixed",
            "TimeoutStopSec=90s",
            "ExecStopPost=-/usr/bin/systemctl --user stop 'hk-*.scope'",
            "ExecStopPost=-/home/u/.local/bin/hk alert --stop-post",
            "Environment=PATH=/home/u/.local/bin:/usr/bin:/bin",
            "Environment=\"HK_HOME=/home/u/hk home\"",
        ] {
            assert!(u.contains(want), "missing {want}:\n{u}");
        }
        // StartLimit* belong to [Unit] in current systemd.
        let unit_sec = &u[u.find("[Unit]").unwrap()..u.find("[Service]").unwrap()];
        assert!(unit_sec.contains("StartLimitBurst=8") && unit_sec.contains("OnFailure="));
        let a = alert_unit(&p());
        assert!(!a.contains("[Install]") && a.contains("Type=oneshot") && a.contains("ExecStart=/home/u/.local/bin/hk alert --supervisor-failed"));
    }

    #[test]
    fn quoting() {
        assert_eq!(sd_quote("/usr/bin/hk"), "/usr/bin/hk");
        assert_eq!(sd_quote("a b"), "\"a b\"");
        assert_eq!(sd_quote("50%"), "50%%");
        assert_eq!(sd_quote("x\"$y"), "\"x\\\"$$y\"");
    }

    #[test]
    fn binary_install_repoints_and_keeps_three_old_builds() {
        let d = tempfile::tempdir().unwrap();
        let lib = d.path().join("lib/hk");
        let link = d.path().join("bin/hk");
        let mut installed = vec![];
        for i in 0..6 {
            let src = d.path().join(format!("build{i}"));
            std::fs::write(&src, format!("binary {i}")).unwrap();
            let dest = install_binary_into(&src, &lib, &link).unwrap();
            assert_eq!(std::fs::read_link(&link).unwrap(), dest);
            assert!(dest.file_name().unwrap().to_string_lossy().starts_with(&format!("hk-{}-", env!("CARGO_PKG_VERSION"))));
            installed.push(dest);
            std::thread::sleep(Duration::from_millis(20));
        }
        let left: Vec<_> = std::fs::read_dir(&lib).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(left.len(), 1 + KEEP_OLD, "{left:?}");
        for p in &installed[2..] {
            assert!(p.exists(), "{p:?} should be kept");
        }
        assert!(!installed[0].exists() && !installed[1].exists());
        // Re-installing the same bytes reuses the build.
        let again = install_binary_into(&d.path().join("build5"), &lib, &link).unwrap();
        assert_eq!(again, installed[5]);
        // A regular file in place of the link is never overwritten.
        let other = d.path().join("bin2/hk");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "user's own").unwrap();
        assert!(install_binary_into(&d.path().join("build5"), &lib, &other).is_err());
    }

    #[test]
    fn status_rendering() {
        let st = json!({"pid": 9, "started": "t", "claude_slots": {"in_use": 1, "cap": 3}, "kaggle_sessions": {"gpu": 0, "gpu_cap": 2, "cpu": 1, "cpu_cap": 4}, "slack_mode": "socket", "slack_owner": true, "draining": false,
            "comps": {"gq": "paused", "titanic": "active"}, "loops": [{"slug": "titanic", "state": "running", "panics": 1, "last_error": null}], "suspended": {"count": 1, "secs": 7200}, "doctor": []});
        let r = render_status(&st);
        assert!(r.contains("slack socket (owner)") && r.contains("gq: paused") && r.contains("titanic: active · loop running, 1 panic(s)") && r.contains("slept 1 time(s), 2.0 h"), "{r}");
    }
}
