//! Single instance via `$XDG_RUNTIME_DIR/hk/app.sock`: a second launch asks the first to come
//! forward and exits. (v1.1 `hk://` deep links will ride the same socket: one line per request.)

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

pub enum Claim {
    /// This is the only instance: serve the socket.
    Primary(UnixListener),
    /// Another instance answered and was asked to focus.
    Secondary,
}

pub fn claim(path: &Path) -> std::io::Result<Claim> {
    if let Ok(mut s) = UnixStream::connect(path) {
        let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
        if s.write_all(b"focus\n").is_ok() {
            return Ok(Claim::Secondary);
        }
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
        let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
    }
    let _ = std::fs::remove_file(path); // stale: nothing answered
    let l = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Claim::Primary(l))
}

/// Accept requests on a thread; `on_focus` runs for each "focus" line.
pub fn serve(l: UnixListener, on_focus: impl Fn() + Send + 'static) {
    std::thread::Builder::new()
        .name("hk-instance".into())
        .spawn(move || {
            for s in l.incoming().flatten() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                if BufReader::new(&s).read_line(&mut line).is_ok() && line.trim() == "focus" {
                    on_focus();
                }
            }
        })
        .expect("instance thread");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn second_launch_focuses_first() {
        let d = std::env::temp_dir().join(format!("hk-app-inst-{}", std::process::id()));
        let p = d.join("app.sock");
        let Claim::Primary(l) = claim(&p).unwrap() else { panic!("first claim must be primary") };
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        serve(l, move || {
            n2.fetch_add(1, Ordering::SeqCst);
        });
        assert!(matches!(claim(&p).unwrap(), Claim::Secondary));
        for _ in 0..100 {
            if n.load(Ordering::SeqCst) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_socket_is_replaced() {
        let d = std::env::temp_dir().join(format!("hk-app-stale-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("app.sock");
        drop(UnixListener::bind(&p).unwrap()); // file left behind, nobody listening
        assert!(matches!(claim(&p).unwrap(), Claim::Primary(_)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
