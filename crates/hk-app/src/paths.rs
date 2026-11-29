//! Where the app keeps its files (XDG). Settings: `~/.config/hk/app.toml`, `keymap.toml`,
//! `themes/`. Layout: `~/.local/state/hk/layout.json`. Runtime: `$XDG_RUNTIME_DIR/hk/`.

use std::path::PathBuf;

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
    xdg("XDG_CONFIG_HOME", ".config").join("hk")
}

pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("hk")
}

pub fn runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d).join("hk"),
        _ => std::env::temp_dir().join(format!("hk-{}", unsafe { libc::getuid() })),
    }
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
pub fn hk_bin() -> PathBuf {
    if let Some(b) = std::env::var_os("HK_BIN") {
        return PathBuf::from(b);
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
