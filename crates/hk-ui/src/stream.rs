//! Where a streaming markdown message can be frozen.
//!
//! A streamed message is split into a *frozen* prefix, parsed and shaped once, and a small
//! *tail* (the paragraph being written), which is the only part re-parsed and re-shaped on each
//! frame. A boundary is safe after a blank line outside a fenced code block, or right after a
//! closing fence: markdown blocks never continue across such a point (except loose-list
//! continuations and reference definitions, which render the same either way here).

/// Given `src` whose prefix `src[..from]` is already frozen (and `from` is a safe boundary),
/// return the furthest safe boundary `b >= from` such that `src[from..b]` is complete.
/// Returns `from` when the tail has no complete block yet.
pub fn freeze_point(src: &str, from: usize) -> usize {
    let mut best = from;
    let mut fence: Option<(u8, usize)> = None; // (fence char, fence length)
    let mut pos = from;
    let mut prev_blank = false;
    let mut seen_content = false;
    while pos < src.len() {
        let line_end = src[pos..].find('\n').map(|n| pos + n);
        let Some(le) = line_end else { break }; // last line is unterminated: still being written
        let line = &src[pos..le];
        let next = le + 1;
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        match fence {
            Some((ch, n)) => {
                let t = trimmed.trim_end();
                if indent < 4 && t.len() >= n && t.bytes().all(|b| b == ch) {
                    fence = None;
                    best = next; // a closed fence ends a block
                    seen_content = false;
                }
            }
            None => {
                let fb = trimmed.as_bytes();
                if indent < 4 && fb.len() >= 3 && (fb[0] == b'`' || fb[0] == b'~') {
                    let ch = fb[0];
                    let n = fb.iter().take_while(|b| **b == ch).count();
                    if n >= 3 {
                        if seen_content && !prev_blank {
                            // the fence interrupts a paragraph: that paragraph is complete
                            best = pos;
                        }
                        fence = Some((ch, n));
                        prev_blank = false;
                        pos = next;
                        continue;
                    }
                }
                let blank = trimmed.is_empty();
                if blank && seen_content {
                    // a blank line after content: everything before the next line is complete,
                    // unless the next text continues a list item (indented) - keep it simple and
                    // freeze; indented continuations still render as list continuations.
                    best = next;
                    seen_content = false;
                } else if !blank {
                    seen_content = true;
                }
                prev_blank = blank;
            }
        }
        pos = next;
    }
    best
}

/// Coalesces streamed text at the source (the socket reader / subscription), so the UI gets
/// at most one message, and so one frame, per `interval`, however fast chunks arrive. Each
/// message and frame in iced 0.14 costs a full-window redraw (about 1-2 ms of CPU on the target
/// laptop even for an empty window), so this is what keeps the per-chunk cost low.
///
/// Data-driven: with nothing pending there is no deadline and nothing to wake up for.
#[derive(Debug)]
pub struct StreamBatcher {
    interval: std::time::Duration,
    pending: String,
    last: Option<std::time::Instant>,
}

impl StreamBatcher {
    pub fn new(interval: std::time::Duration) -> Self {
        StreamBatcher { interval, pending: String::new(), last: None }
    }

    /// Add a chunk. Returns the text to deliver now, or `None` if it was buffered (deliver it
    /// at [`Self::deadline`]).
    pub fn push(&mut self, text: &str, now: std::time::Instant) -> Option<String> {
        self.pending.push_str(text);
        match self.last {
            Some(t) if now.duration_since(t) < self.interval => None,
            _ => self.flush(now),
        }
    }

    /// When buffered text must be delivered.
    pub fn deadline(&self) -> Option<std::time::Instant> {
        if self.pending.is_empty() {
            return None;
        }
        Some(self.last.map_or_else(std::time::Instant::now, |t| t + self.interval))
    }

    /// Deliver whatever is buffered.
    pub fn flush(&mut self, now: std::time::Instant) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.pending))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn batcher_coalesces() {
        let mut b = StreamBatcher::new(Duration::from_millis(100));
        let t0 = Instant::now();
        assert_eq!(b.push("a", t0).as_deref(), Some("a"), "first chunk goes out at once");
        assert_eq!(b.deadline(), None);
        assert_eq!(b.push("b", t0 + Duration::from_millis(30)), None);
        assert_eq!(b.push("c", t0 + Duration::from_millis(60)), None);
        assert_eq!(b.deadline(), Some(t0 + Duration::from_millis(100)));
        assert_eq!(b.push("d", t0 + Duration::from_millis(110)).as_deref(), Some("bcd"));
        assert_eq!(b.flush(t0 + Duration::from_millis(120)), None);
    }

    #[test]
    fn paragraphs_freeze_at_blank_lines() {
        let s = "one\n\ntwo still";
        assert_eq!(freeze_point(s, 0), 5);
        assert_eq!(&s[5..], "two still");
        assert_eq!(freeze_point("one", 0), 0);
        assert_eq!(freeze_point("one\n", 0), 0);
        let s = "a\n\nb\n\nc";
        assert_eq!(freeze_point(s, 0), 6);
        assert_eq!(freeze_point(s, 3), 6);
    }

    #[test]
    fn never_inside_fence() {
        let s = "intro\n\n```py\nx = 1\n\ny = 2\n";
        assert_eq!(freeze_point(s, 0), 7, "the open fence stays in the tail");
        let s2 = format!("{s}```\nafter");
        assert_eq!(&s2[freeze_point(&s2, 0)..], "after");
        let s3 = "text\n```\ncode\n";
        assert_eq!(&s3[freeze_point(s3, 0)..], "```\ncode\n");
    }

    #[test]
    fn spike_stream_pattern() {
        // the bench appends "\n\nStreamed line N: ..." to a finished message
        let mut s = String::from("Done.");
        s.push_str("\n\nStreamed line 0: a b.");
        let f = freeze_point(&s, 0);
        assert_eq!(&s[f..], "Streamed line 0: a b.");
        s.push_str("\n\nStreamed line 1: c.");
        let f2 = freeze_point(&s, f);
        assert_eq!(&s[f2..], "Streamed line 1: c.");
    }
}
