//! Where the app keeps its files (XDG). Settings: `~/.config/hk/app.toml`, `keymap.toml`,
//! `themes/`. Layout: `~/.local/state/hk/layout.json`. Runtime: `$XDG_RUNTIME_DIR/hk/`.
//!
//! An instance (`--instance NAME` or `HK_INSTANCE=NAME`, the service's G50 naming) uses `hk-NAME`
//! for all three directories, so its socket (`$XDG_RUNTIME_DIR/hk-NAME/ctl.sock`), app files
//! and single-instance socket never touch the default ones; its unit is `hk-NAME.service`.

use std::path::PathBuf;
use std::sync::OnceLock;

static INSTANCE: OnceLock<Option<String>> = OnceLock::new();

/// The same rule as the service (`harnessd::paths::valid_instance`).
pub fn valid_instance(v: &str) -> bool {
    !v.is_empty() && v.len() <= 20 && v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) && v != "alert"
}

/// Pick the instance once, at startup: `--instance`, else `HK_INSTANCE`; "default" or empty is
/// the default instance. Err for a name the service would refuse.
pub fn set_instance(arg: Option<&str>) -> Result<Option<String>, String> {
    let v = arg.map(String::from).or_else(|| std::env::var("HK_INSTANCE").ok()).map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v != "default");
    if let Some(i) = &v {
        if !valid_instance(i) {
            return Err(format!("invalid instance name '{i}' (lowercase letters and digits, at most 20)"));
        }
    }
    let _ = INSTANCE.set(v.clone());
    Ok(instance().map(String::from))
}

/// The instance this app runs for (None: the default `hk.service`).
pub fn instance() -> Option<&'static str> {
    INSTANCE.get_or_init(|| std::env::var("HK_INSTANCE").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty() && v != "default" && valid_instance(v))).as_deref()
}

/// `hk` or `hk-NAME`.
fn dir_name() -> String {
    match instance() {
        Some(i) => format!("hk-{i}"),
        None => "hk".into(),
    }
}

/// The systemd user unit: `hk.service`, or `hk-NAME.service` for an instance.
pub fn unit() -> String {
    format!("{}.service", dir_name())
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join(dir_name())
}

pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join(dir_name())
}

/// `$HK_RUNTIME_DIR` (as the service), else `$XDG_RUNTIME_DIR/hk[-NAME]`.
pub fn runtime_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("HK_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    runtime_dir_named(&dir_name())
}

fn runtime_dir_named(name: &str) -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join(name),
        _ => std::env::temp_dir().join(format!("{name}-{}", unsafe { libc::getuid() })),
    }
}

/// The default instance's control socket (`hk.service`), whatever instance this app runs for:
/// the e2e hook refuses to drive it.
pub fn default_ctl_socket() -> PathBuf {
    runtime_dir_named("hk").join("ctl.sock")
}

pub fn settings_file() -> PathBuf {
    config_dir().join("app.toml")
}

pub fn keymap_file() -> PathBuf {
    config_dir().join("keymap.toml")
}

pub fn themes_dir() -> PathBuf {
    config_dir().join("themes")
}

pub fn layout_file() -> PathBuf {
    state_dir().join("layout.json")
}

/// The service's control socket.
pub fn ctl_socket() -> PathBuf {
    runtime_dir().join("ctl.sock")
}

/// The single-instance socket.
pub fn app_socket() -> PathBuf {
    runtime_dir().join("app.sock")
}

/// The `hk` CLI: `$HK_BIN`, then `~/.local/bin/hk` (what `hk service install` links), then PATH.
/// For an instance, its own link `~/.local/bin/hk-NAME` first (what `hk --instance NAME
/// service install` writes).
pub fn hk_bin() -> PathBuf {
    if let Some(b) = std::env::var_os("HK_BIN") {
        return PathBuf::from(b);
    }
    if let Some(i) = instance() {
        let own = home().join(format!(".local/bin/hk-{i}"));
        if own.exists() {
            return own;
        }
    }
    let local = home().join(".local/bin/hk");
    if local.exists() {
        return local;
    }
    PathBuf::from("hk")
}

/// Write a file atomically (temp file in the same directory, then rename).
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}
