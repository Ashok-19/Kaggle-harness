//! A hand-rolled `sd_notify(3)`: one datagram per message to `$NOTIFY_SOCKET` (a path, or an
//! abstract socket when it starts with `@`). `take_env` reads the variables once and removes
//! them, so no child (kaggle, git, curl, workers) ever inherits `NOTIFY_SOCKET` or `WATCHDOG_*`.

use std::os::unix::net::UnixDatagram;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notifier {
    /// None: not running under systemd (every send is a no-op).
    pub socket: Option<String>,
    /// `WATCHDOG_USEC`, when the watchdog is for this pid.
    pub watchdog: Option<Duration>,
}

static GLOBAL: OnceLock<Notifier> = OnceLock::new();

impl Notifier {
    /// From explicit values (tests, and `take_env`).
    pub fn from_vars(socket: Option<String>, usec: Option<String>, wpid: Option<String>, me: u32) -> Notifier {
        let socket = socket.filter(|s| !s.is_empty());
        let for_me = wpid.as_deref().map(|p| p.trim().parse::<u32>().ok() == Some(me)).unwrap_or(true);
        let watchdog = usec.and_then(|u| u.trim().parse::<u64>().ok()).filter(|u| *u > 0 && for_me).map(Duration::from_micros);
        Notifier { socket, watchdog }
    }

    pub fn send(&self, msg: &str) -> std::io::Result<()> {
        let Some(s) = &self.socket else { return Ok(()) };
        let sock = UnixDatagram::unbound()?;
        if let Some(name) = s.strip_prefix('@') {
            use std::os::linux::net::SocketAddrExt;
            let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes())?;
            sock.send_to_addr(msg.as_bytes(), &addr)?;
        } else {
            sock.send_to(msg.as_bytes(), PathBuf::from(s))?;
        }
        Ok(())
    }
}

/// Read and clear `NOTIFY_SOCKET`, `WATCHDOG_USEC`, `WATCHDOG_PID` (first call wins).
pub fn take_env() -> &'static Notifier {
    GLOBAL.get_or_init(|| {
        let n = Notifier::from_vars(
            std::env::var("NOTIFY_SOCKET").ok(),
            std::env::var("WATCHDOG_USEC").ok(),
            std::env::var("WATCHDOG_PID").ok(),
            std::process::id(),
        );
        for k in ["NOTIFY_SOCKET", "WATCHDOG_USEC", "WATCHDOG_PID"] {
            std::env::remove_var(k);
        }
        n
    })
}

fn global() -> &'static Notifier {
    take_env()
}

pub fn ready(status: &str) {
    let _ = global().send(&format!("READY=1\nSTATUS={status}"));
}

pub fn status(s: &str) {
    let _ = global().send(&format!("STATUS={s}"));
}

pub fn watchdog() {
    let _ = global().send("WATCHDOG=1");
}

pub fn stopping() {
    let _ = global().send("STOPPING=1");
}

pub fn under_systemd() -> bool {
    global().socket.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vars_parsing() {
        let n = Notifier::from_vars(Some("/run/x".into()), Some("120000000".into()), None, 7);
        assert_eq!(n.socket.as_deref(), Some("/run/x"));
        assert_eq!(n.watchdog, Some(Duration::from_secs(120)));
        // The watchdog belongs to another pid: ignore it.
        let n = Notifier::from_vars(Some("/run/x".into()), Some("120000000".into()), Some("8".into()), 7);
        assert_eq!(n.watchdog, None);
        assert_eq!(Notifier::from_vars(Some("".into()), None, None, 1).socket, None);
    }

    #[test]
    fn datagrams_reach_a_test_socket() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("notify.sock");
        let rx = UnixDatagram::bind(&p).unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let n = Notifier { socket: Some(p.to_string_lossy().into()), watchdog: None };
        n.send("READY=1\nSTATUS=ok").unwrap();
        n.send("WATCHDOG=1").unwrap();
        let mut buf = [0u8; 256];
        let k = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..k], b"READY=1\nSTATUS=ok");
        let k = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..k], b"WATCHDOG=1");
        // No socket: a no-op, not an error.
        Notifier::default().send("READY=1").unwrap();
    }

    #[test]
    fn abstract_socket() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("hk-test-{}", uuid::Uuid::new_v4().simple());
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let rx = UnixDatagram::bind_addr(&addr).unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        Notifier { socket: Some(format!("@{name}")), watchdog: None }.send("STOPPING=1").unwrap();
        let mut buf = [0u8; 64];
        let k = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..k], b"STOPPING=1");
    }
}
