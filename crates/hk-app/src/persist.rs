//! Debounced file writes (layout.json, app.toml): the latest contents per path are written once
//! changes settle, so dragging a pane edge does not write a file per pixel.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const SETTLE: Duration = Duration::from_millis(500);

#[derive(Debug, Default)]
pub struct Debouncer {
    pending: BTreeMap<PathBuf, (String, Instant)>,
}

impl Debouncer {
    pub fn put(&mut self, path: PathBuf, contents: String, now: Instant) {
        self.pending.insert(path, (contents, now + SETTLE));
    }

    /// The earliest due write.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending.values().map(|(_, t)| *t).min()
    }

    /// Take the writes due at `now` (all of them with `force`).
    pub fn due(&mut self, now: Instant, force: bool) -> Vec<(PathBuf, String)> {
        let keys: Vec<PathBuf> = self.pending.iter().filter(|(_, (_, t))| force || *t <= now).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| self.pending.remove(&k).map(|(c, _)| (k, c))).collect()
    }

    pub fn write_due(&mut self, now: Instant, force: bool) -> Vec<String> {
        let mut errs = vec![];
        for (p, c) in self.due(now, force) {
            if let Err(e) = crate::paths::write_atomic(&p, c.as_bytes()) {
                errs.push(format!("{}: {e}", p.display()));
            }
        }
        errs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settles() {
        let mut d = Debouncer::default();
        let t = Instant::now();
        d.put("/x/a".into(), "1".into(), t);
        d.put("/x/a".into(), "2".into(), t + Duration::from_millis(100));
        assert!(d.due(t + Duration::from_millis(550), false).is_empty(), "restarted by the second put");
        let w = d.due(t + Duration::from_millis(700), false);
        assert_eq!(w, vec![(PathBuf::from("/x/a"), "2".to_string())]);
        assert!(d.deadline().is_none());
        d.put("/x/b".into(), "3".into(), t);
        assert_eq!(d.due(t, true).len(), 1);
    }
}
