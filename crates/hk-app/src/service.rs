//! Service control by shelling out (these cannot go over the socket): `systemctl --user` for
//! start / stop / restart, `hk service install|upgrade`, `journalctl` for logs. The unit is
//! never enabled. "Start paused" sets `HK_SERVE_HOLD=1` in the user manager just for the start
//! and unsets it straight after, whatever happened.

use crate::model::ServiceState;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

pub const UNIT: &str = "hk.service";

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

/// Parse `systemctl show -p LoadState -p ActiveState -p SubState -p Result`.
pub fn parse_show(text: &str) -> (ServiceState, String) {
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
        ServiceState::NotInstalled => "hk.service is not installed".to_string(),
        ServiceState::Failed => format!("hk.service failed ({result})"),
        _ => format!("{active} ({sub})"),
    };
    (state, detail)
}

/// What systemd says about the unit (used while the socket does not answer).
pub async fn probe() -> (ServiceState, String, Vec<String>) {
    let (ok, out) = sysctl(&["show", UNIT, "-p", "LoadState", "-p", "ActiveState", "-p", "SubState", "-p", "Result"]).await;
    if !ok {
        return (ServiceState::Unknown, format!("systemctl: {}", out.trim()), vec![]);
    }
    let (state, detail) = parse_show(&out);
    let tail = if state == ServiceState::Failed { log_lines(5).await } else { vec![] };
    (state, detail, tail)
}

pub async fn log_lines(n: usize) -> Vec<String> {
    let ns = n.to_string();
    let (_, out) = run(Path::new("journalctl"), &["--user", "-u", UNIT, "-n", &ns, "--no-pager", "-o", "cat"], Duration::from_secs(20)).await;
    out.lines().map(String::from).filter(|l| !l.trim().is_empty()).collect()
}

/// The journal for the Logs dialog.
pub async fn logs(n: usize) -> String {
    let ns = n.to_string();
    let (_, out) = run(Path::new("journalctl"), &["--user", "-u", UNIT, "-n", &ns, "--no-pager", "-o", "short-iso"], Duration::from_secs(20)).await;
    if out.trim().is_empty() {
        "(no journal lines for hk.service)".into()
    } else {
        out
    }
}

/// Run a service action. Ok(text) / Err(text) for the toast.
pub async fn act(a: Action, ctl: &Path) -> Result<String, String> {
    let hk = crate::paths::hk_bin();
    let res = match a {
        Action::Install => run(&hk, &["service", "install"], Duration::from_secs(120)).await,
        Action::Start => sysctl(&["start", UNIT]).await,
        Action::StartPaused => {
            let (ok, out) = sysctl(&["set-environment", "HK_SERVE_HOLD=1"]).await;
            if !ok {
                return Err(format!("could not set HK_SERVE_HOLD: {}", out.trim()));
            }
            let r = sysctl(&["start", UNIT]).await;
            // Restore the user manager's environment whatever happened.
            let (uok, uout) = sysctl(&["unset-environment", "HK_SERVE_HOLD"]).await;
            if !uok {
                return Err(format!("started, but could not unset HK_SERVE_HOLD: {}", uout.trim()));
            }
            r
        }
        Action::Stop => sysctl(&["stop", UNIT]).await,
        Action::DrainStop => {
            // drain blocks until in-flight work finishes (10 min grace), then stop.
            match crate::client::call_once(ctl, hk_proto::methods::DRAIN, serde_json::json!({"grace_s": 600}), Duration::from_secs(700)).await {
                Ok(_) | Err(_) => {}
            }
            sysctl(&["stop", UNIT]).await
        }
        Action::Restart => sysctl(&["restart", UNIT]).await,
        Action::Upgrade => run(&hk, &["service", "upgrade"], Duration::from_secs(1800)).await,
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
        assert_eq!(parse_show("LoadState=loaded\nActiveState=failed\nSubState=failed\nResult=exit-code\n").1, "hk.service failed (exit-code)");
    }

    #[test]
    fn pill_actions() {
        assert_eq!(Action::for_state(ServiceState::NotInstalled, false), vec![Action::Install]);
        assert!(Action::for_state(ServiceState::Stopped, false).contains(&Action::StartPaused));
        assert!(Action::for_state(ServiceState::VersionMismatch, false).contains(&Action::Upgrade));
        assert!(!Action::for_state(ServiceState::Running, true).contains(&Action::DrainStop));
    }
}
