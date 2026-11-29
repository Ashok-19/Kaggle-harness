//! Whole-transcript find: a per-item text index and incremental search.
//!
//! The index holds each item's block texts joined by `'\n'`, ASCII-case-folded (so byte offsets
//! are unchanged) plus the block start offsets. It is filled in the background by the shaping
//! worker and on demand. Matching is case-insensitive for ASCII and exact otherwise. When the
//! query grows by appending characters, only items that matched before are searched again; a
//! changed item (an append, a streamed tick) is re-searched alone.

/// One item's searchable text.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemText {
    pub folded: String,
    pub block_starts: Vec<u32>,
}

impl ItemText {
    pub fn new(joined: &str, block_starts: Vec<u32>) -> Self {
        ItemText { folded: joined.to_ascii_lowercase(), block_starts }
    }

    fn locate(&self, at: usize) -> (u32, u32) {
        let b = self.block_starts.partition_point(|s| (*s as usize) <= at).saturating_sub(1);
        (b as u32, at as u32 - self.block_starts.get(b).copied().unwrap_or(0))
    }
}

/// A match inside one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Match {
    pub item: usize,
    pub block: u32,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Default)]
pub struct Find {
    query: String,
    matches: Vec<Match>,
    current: Option<usize>,
}

/// Search one item's text, appending matches (in order) to `out`.
pub fn search_item(item: usize, t: &ItemText, q: &str, out: &mut Vec<Match>) {
    if q.is_empty() {
        return;
    }
    let mut from = 0;
    while let Some(p) = t.folded[from..].find(q) {
        let s = from + p;
        let e = s + q.len();
        let (bs, os) = t.locate(s);
        // the block ends before the '\n' that separates it from the next one
        let bend = t.block_starts.get(bs as usize + 1).map_or(t.folded.len(), |n| *n as usize - 1);
        if e <= bend {
            out.push(Match { item, block: bs, start: os, end: os + q.len() as u32 });
        }
        from = s + q[..].chars().next().map_or(1, |c| c.len_utf8());
    }
}

impl Find {
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn matches(&self) -> &[Match] {
        &self.matches
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    pub fn current_match(&self) -> Option<Match> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }

    pub fn is_active(&self) -> bool {
        !self.query.is_empty()
    }

    /// Set the query. `texts(i)` gives item i's text (None = item not indexable).
    /// `near` is the item at the viewport top, used to choose the first current match.
    pub fn set_query<'a>(&mut self, q: &str, n_items: usize, near: usize, mut texts: impl FnMut(usize) -> Option<&'a ItemText>) {
        let folded = q.to_ascii_lowercase();
        if folded == self.query {
            return;
        }
        let refine = !self.query.is_empty() && folded.starts_with(&self.query);
        let mut out = Vec::new();
        if refine {
            let mut last_item = usize::MAX;
            for m in &self.matches {
                if m.item != last_item {
                    last_item = m.item;
                    if let Some(t) = texts(m.item) {
                        search_item(m.item, t, &folded, &mut out);
                    }
                }
            }
        } else if !folded.is_empty() {
            for i in 0..n_items {
                if let Some(t) = texts(i) {
                    search_item(i, t, &folded, &mut out);
                }
            }
        }
        self.query = folded;
        self.matches = out;
        self.current = if self.matches.is_empty() {
            None
        } else {
            Some(self.matches.partition_point(|m| m.item < near).min(self.matches.len() - 1))
        };
    }

    /// Re-search one item after its text changed.
    pub fn update_item(&mut self, item: usize, t: Option<&ItemText>) {
        if self.query.is_empty() {
            return;
        }
        let a = self.matches.partition_point(|m| m.item < item);
        let b = self.matches.partition_point(|m| m.item <= item);
        let mut fresh = Vec::new();
        if let Some(t) = t {
            search_item(item, t, &self.query, &mut fresh);
        }
        let cur = self.current_match();
        let removed = b - a;
        let added = fresh.len();
        self.matches.splice(a..b, fresh);
        if let (Some(ci), Some(cm)) = (self.current, cur) {
            if cm.item > item {
                self.current = Some((ci + added).saturating_sub(removed));
            } else if cm.item == item {
                self.current = self.matches.iter().position(|m| *m >= cm).or(Some(a)).map(|c| c.min(self.matches.len().saturating_sub(1)));
            }
        } else if !self.matches.is_empty() && self.current.is_none() {
            self.current = Some(0);
        }
        if self.matches.is_empty() {
            self.current = None;
        }
    }

    /// Item indices shifted by an insert at `at`.
    pub fn shift_items(&mut self, at: usize, delta: isize) {
        for m in &mut self.matches {
            if m.item >= at {
                m.item = (m.item as isize + delta).max(0) as usize;
            }
        }
    }

    pub fn next_match(&mut self) -> Option<Match> {
        if self.matches.is_empty() {
            return None;
        }
        self.current = Some(self.current.map_or(0, |c| (c + 1) % self.matches.len()));
        self.current_match()
    }

    pub fn prev_match(&mut self) -> Option<Match> {
        if self.matches.is_empty() {
            return None;
        }
        let n = self.matches.len();
        self.current = Some(self.current.map_or(n - 1, |c| (c + n - 1) % n));
        self.current_match()
    }

    pub fn clear(&mut self) {
        *self = Find::default();
    }

    /// Matches inside one item: index of the first and the slice.
    pub fn in_item(&self, item: usize) -> (usize, &[Match]) {
        let a = self.matches.partition_point(|m| m.item < item);
        let b = self.matches.partition_point(|m| m.item <= item);
        (a, &self.matches[a..b])
    }

    /// Matches inside one block (for highlighting): index of the first and the slice.
    pub fn in_block(&self, item: usize, block: u32) -> (usize, &[Match]) {
        let a = self.matches.partition_point(|m| (m.item, m.block) < (item, block));
        let b = self.matches.partition_point(|m| (m.item, m.block) <= (item, block));
        (a, &self.matches[a..b])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(blocks: &[&str]) -> ItemText {
        let mut s = String::new();
        let mut st = Vec::new();
        for (i, b) in blocks.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            st.push(s.len() as u32);
            s.push_str(b);
        }
        ItemText::new(&s, st)
    }

    #[test]
    fn search_count_and_refine() {
        let texts = [idx(&["Fold one", "fold two FOLD"]), idx(&["nothing"]), idx(&["folds"])];
        let mut f = Find::default();
        f.set_query("fold", 3, 0, |i| texts.get(i));
        assert_eq!(f.matches().len(), 4);
        assert_eq!(f.matches()[1], Match { item: 0, block: 1, start: 0, end: 4 });
        assert_eq!(f.matches()[2], Match { item: 0, block: 1, start: 9, end: 13 });
        f.set_query("folds", 3, 0, |i| texts.get(i));
        assert_eq!(f.matches(), &[Match { item: 2, block: 0, start: 0, end: 5 }]);
        f.set_query("o", 3, 2, |i| texts.get(i));
        assert_eq!(f.current_match().unwrap().item, 2, "first match at or after the viewport");
    }

    #[test]
    fn no_match_across_blocks() {
        let t = [idx(&["ab", "cd"])];
        let mut f = Find::default();
        f.set_query("b\nc", 1, 0, |i| t.get(i));
        assert!(f.matches().is_empty());
    }

    #[test]
    fn next_prev_wrap_and_update() {
        let mut texts = vec![idx(&["x x"]), idx(&["y"]), idx(&["x"])];
        let mut f = Find::default();
        f.set_query("x", 3, 0, |i| texts.get(i));
        assert_eq!(f.matches().len(), 3);
        assert_eq!(f.next_match().unwrap().item, 0);
        assert_eq!(f.next_match().unwrap().item, 2);
        assert_eq!(f.next_match().unwrap().start, 0);
        assert_eq!(f.prev_match().unwrap().item, 2);
        // item 1 gains a match (streaming): current stays on item 2's match
        texts[1] = idx(&["y x"]);
        f.update_item(1, texts.get(1));
        assert_eq!(f.matches().len(), 4);
        assert_eq!(f.current_match().unwrap().item, 2);
        let (first, m) = f.in_block(0, 0);
        assert_eq!((first, m.len()), (0, 2));
    }
}
