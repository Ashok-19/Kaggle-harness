//! Service control by shelling out (these cannot go over the socket): `systemctl --user` for
//! start / stop / restart, `hk service install|upgrade`, `journalctl` for logs. The unit is
//! never enabled. "Start paused" sets `HK_SERVE_HOLD=1` in the user manager just for the start
//! and unsets it straight after, whatever happened.

use crate::model::ServiceState;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

/// The unit this app controls: `hk.service`, or `hk-NAME.service` with `--instance NAME`.
pub fn unit() -> String {
    crate::paths::unit()
}

/// `hk` arguments for this instance: `--instance NAME` first when there is one.
fn hk_args<'a>(inst: &'a Option<&'static str>, args: &[&'a str]) -> Vec<&'a str> {
    let mut v = vec![];
    if let Some(i) = inst {
        v.push("--instance");
        v.push(*i);
    }
    v.extend_from_slice(args);
    v
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Start,
    StartPaused,
    Stop,
    DrainStop,
    Restart,
    Upgrade,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Install => "Install",
            Action::Start => "Start",
            Action::StartPaused => "Start paused",
            Action::Stop => "Stop",
            Action::DrainStop => "Drain and stop",
            Action::Restart => "Restart",
            Action::Upgrade => "Upgrade",
        }
    }

    /// What the pill offers in each state.
    pub fn for_state(s: ServiceState, held: bool) -> Vec<Action> {
        match s {
            ServiceState::NotInstalled => vec![Action::Install],
            ServiceState::Stopped => vec![Action::Start, Action::StartPaused],
            ServiceState::Running if held => vec![Action::Stop, Action::Restart],
            ServiceState::Running => vec![Action::DrainStop, Action::Stop, Action::Restart],
            ServiceState::Draining => vec![Action::Stop],
            ServiceState::Failed => vec![Action::Restart, Action::Stop],
            ServiceState::VersionMismatch => vec![Action::Upgrade, Action::Restart],
            ServiceState::Starting => vec![Action::Stop],
            ServiceState::Unknown | ServiceState::Unreachable => vec![],
        }
    }
}

/// Run a command with a timeout; (success, stdout + stderr).
pub async fn run(prog: &Path, args: &[&str], timeout: Duration) -> (bool, String) {
    let mut c = Command::new(prog);
    c.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(timeout, c.output()).await {
        Err(_) => (false, format!("{} {}: timed out after {}s", prog.display(), args.join(" "), timeout.as_secs())),
        Ok(Err(e)) => (false, format!("{}: {e}", prog.display())),
        Ok(Ok(o)) => {
            let mut s = String::from_utf8_lossy(&o.stdout).to_string();
            let e = String::from_utf8_lossy(&o.stderr);
            if !e.trim().is_empty() {
                if !s.is_empty() && !s.ends_with('\n') {
                    s.push('\n');
                }
                s.push_str(&e);
            }
            (o.status.success(), s)
        }
    }
}

fn systemctl() -> PathBuf {
    PathBuf::from("systemctl")
}

async fn sysctl(args: &[&str]) -> (bool, String) {
    let mut a = vec!["--user"];
    a.extend_from_slice(args);
    run(&systemctl(), &a, Duration::from_secs(120)).await
}

/// `hk` arguments for this app's instance.
pub fn hk_args_pub<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut v: Vec<&'a str> = vec![];
    if let Some(i) = crate::paths::instance() {
        v.push("--instance");
        v.push(i);
    }
    v.extend_from_slice(args);
    v
}

/// Parse `systemctl show -p LoadState -p ActiveState -p SubState -p Result`.
pub fn parse_show(text: &str) -> (ServiceState, String) {
    parse_show_for(text, &unit())
}

pub fn parse_show_for(text: &str, unit: &str) -> (ServiceState, String) {
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).unwrap_or("").trim().to_string();
    let (load, active, sub, result) = (get("LoadState"), get("ActiveState"), get("SubState"), get("Result"));
    let state = match (load.as_str(), active.as_str()) {
        ("not-found", _) | ("", "") => ServiceState::NotInstalled,
        (_, "active") | (_, "reloading") => ServiceState::Starting, // active but the socket does not answer yet
        (_, "activating") => ServiceState::Starting,
        (_, "deactivating") => ServiceState::Draining,
        (_, "failed") => ServiceState::Failed,
        _ if result != "success" && !result.is_empty() && sub == "failed" => ServiceState::Failed,
        _ => ServiceState::Stopped,
    };
    let detail = match state {
        ServiceState::NotInstalled => format!("{unit} is not installed"),
        ServiceState::Failed => format!("{unit} failed ({result})"),
        _ => format!("{active} ({sub})"),
    };
    (state, detail)
}

/// What systemd says about the unit (used while the socket does not answer).
pub async fn probe() -> (ServiceState, String, Vec<String>) {
    let u = unit();
    let (ok, out) = sysctl(&["show", &u, "-p", "LoadState", "-p", "ActiveState", "-p", "SubState", "-p", "Result"]).await;
    if !ok {
        return (ServiceState::Unknown, format!("systemctl: {}", out.trim()), vec![]);
    }
    let (state, detail) = parse_show(&out);
    let tail = if state == ServiceState::Failed { log_lines(5).await } else { vec![] };
    (state, detail, tail)
}

pub async fn log_lines(n: usize) -> Vec<String> {
    let (ns, u) = (n.to_string(), unit());
    let (_, out) = run(Path::new("journalctl"), &["--user", "-u", &u, "-n", &ns, "--no-pager", "-o", "cat"], Duration::from_secs(20)).await;
    out.lines().map(String::from).filter(|l| !l.trim().is_empty()).collect()
}

/// The journal for the Logs dialog.
pub async fn logs(n: usize) -> String {
    let (ns, u) = (n.to_string(), unit());
    let (_, out) = run(Path::new("journalctl"), &["--user", "-u", &u, "-n", &ns, "--no-pager", "-o", "short-iso"], Duration::from_secs(20)).await;
    if out.trim().is_empty() {
        format!("(no journal lines for {u})")
    } else {
        out
    }
}

/// Run a service action. Ok(text) / Err(text) for the toast.
pub async fn act(a: Action, ctl: &Path) -> Result<String, String> {
    let hk = crate::paths::hk_bin();
    let inst = crate::paths::instance();
    let u = unit();
    let res = match a {
        Action::Install => run(&hk, &hk_args(&inst, &["service", "install"]), Duration::from_secs(120)).await,
        Action::Start => sysctl(&["start", &u]).await,
        Action::StartPaused => {
            let (ok, out) = sysctl(&["set-environment", "HK_SERVE_HOLD=1"]).await;
            if !ok {
                return Err(format!("could not set HK_SERVE_HOLD: {}", out.trim()));
            }
            let r = sysctl(&["start", &u]).await;
            // Restore the user manager's environment whatever happened.
            let (uok, uout) = sysctl(&["unset-environment", "HK_SERVE_HOLD"]).await;
            if !uok {
                return Err(format!("started, but could not unset HK_SERVE_HOLD: {}", uout.trim()));
            }
            r
        }
        Action::Stop => sysctl(&["stop", &u]).await,
        Action::DrainStop => {
            // The drain itself is a tracked long op in the backend (G42): this is only reached
            // once it finished, to stop the unit.
            let _ = ctl;
            sysctl(&["stop", &u]).await
        }
        Action::Restart => sysctl(&["restart", &u]).await,
        Action::Upgrade => run(&hk, &hk_args(&inst, &["service", "upgrade"]), Duration::from_secs(1800)).await,
    };
    match res {
        (true, out) => Ok(last_line(&out).unwrap_or_else(|| format!("{} done", a.label()))),
        (false, out) => Err(format!("{} failed: {}", a.label(), last_line(&out).unwrap_or_default())),
    }
}

fn last_line(s: &str) -> Option<String> {
    s.lines().rev().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_string())
}

/// Open a terminal running `cmd` (the Claude login).
pub fn open_terminal(cmd: &str) -> Result<(), String> {
    for (term, flag) in [("x-terminal-emulator", "-e"), ("xfce4-terminal", "-x"), ("gnome-terminal", "--"), ("xterm", "-e")] {
        if std::process::Command::new(term).arg(flag).arg(cmd).stdin(std::process::Stdio::null()).spawn().is_ok() {
            return Ok(());
        }
    }
    Err("no terminal emulator found (x-terminal-emulator, xfce4-terminal, gnome-terminal, xterm)".into())
}

/// A file picker (zenity, then yad, then kdialog). None: cancelled or no picker.
pub async fn pick_file(title: &str, filter: &str) -> Result<Option<PathBuf>, String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let start = format!("{home}/Downloads/");
    let tries: [(&str, Vec<String>); 3] = [
        ("zenity", vec!["--file-selection".into(), format!("--title={title}"), format!("--file-filter={filter}"), format!("--filename={start}")]),
        ("yad", vec!["--file".into(), format!("--title={title}"), format!("--file-filter={filter}")]),
        ("kdialog", vec!["--getopenfilename".into(), start.clone(), filter.into()]),
    ];
    for (prog, args) in tries {
        let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let mut c = Command::new(prog);
        c.args(&a).stdin(std::process::Stdio::null());
        match c.output().await {
            Err(_) => continue,
            Ok(o) => {
                let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                return Ok((o.status.success() && !p.is_empty()).then(|| PathBuf::from(p)));
            }
        }
    }
    Err("no file picker found (install zenity)".into())
}

pub fn xdg_open(target: &str) {
    let _ = std::process::Command::new("xdg-open").arg(target).stdin(std::process::Stdio::null()).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_parsing() {
        let s = |t: &str| parse_show(t).0;
        assert_eq!(s("LoadState=not-found\nActiveState=inactive\nSubState=dead\nResult=success\n"), ServiceState::NotInstalled);
        assert_eq!(s("LoadState=loaded\nActiveState=inactive\nSubState=dead\nResult=success\n"), ServiceState::Stopped);
        assert_eq!(s("LoadState=loaded\nActiveState=activating\nSubState=start\nResult=success\n"), ServiceState::Starting);
        assert_eq!(s("LoadState=loaded\nActiveState=failed\nSubState=failed\nResult=exit-code\n"), ServiceState::Failed);
        assert_eq!(s("LoadState=loaded\nActiveState=deactivating\nSubState=stop-sigterm\nResult=success\n"), ServiceState::Draining);
        assert_eq!(parse_show_for("LoadState=loaded\nActiveState=failed\nSubState=failed\nResult=exit-code\n", "hk.service").1, "hk.service failed (exit-code)");
        assert_eq!(parse_show_for("LoadState=not-found\n", "hk-e2e.service").1, "hk-e2e.service is not installed");
    }

    #[test]
    fn instance_args() {
        assert_eq!(hk_args(&None, &["service", "install"]), vec!["service", "install"]);
        assert_eq!(hk_args(&Some("e2e"), &["service", "install"]), vec!["--instance", "e2e", "service", "install"]);
    }

    #[test]
    fn pill_actions() {
        assert_eq!(Action::for_state(ServiceState::NotInstalled, false), vec![Action::Install]);
        assert!(Action::for_state(ServiceState::Stopped, false).contains(&Action::StartPaused));
        assert!(Action::for_state(ServiceState::VersionMismatch, false).contains(&Action::Upgrade));
        assert!(!Action::for_state(ServiceState::Running, true).contains(&Action::DrainStop));
    }
}
