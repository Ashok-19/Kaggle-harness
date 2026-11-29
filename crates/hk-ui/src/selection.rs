//! Selection positions and the pure parts of selection logic.
//!
//! A [`Pos`] addresses a byte offset inside one block of one item. Positions order
//! lexicographically, which is document order, so a selection is any two positions and can
//! span items, paragraphs, list items and code blocks.

use crate::doc::{block_markdown, block_plain, block_separator, Block};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Pos {
    pub item: usize,
    pub block: u32,
    pub offset: u32,
}

impl Pos {
    pub const fn new(item: usize, block: u32, offset: u32) -> Self {
        Pos { item, block, offset }
    }
}

/// Anchor (where the drag started) and focus (where it is now).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Pos,
    pub focus: Pos,
}

impl Selection {
    pub fn caret(p: Pos) -> Self {
        Selection { anchor: p, focus: p }
    }

    pub fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.focus
    }

    pub fn touches_item(&self, item: usize) -> bool {
        let (a, b) = self.ordered();
        !self.is_empty() && a.item <= item && item <= b.item
    }

    /// The selected byte range inside block `(item, block)` whose text is `len` bytes long.
    pub fn block_range(&self, item: usize, block: u32, len: usize) -> Option<Range<usize>> {
        if self.is_empty() {
            return None;
        }
        let (a, b) = self.ordered();
        let here = Pos::new(item, block, 0);
        let end_here = Pos::new(item, block, u32::MAX);
        if b < here || a > end_here {
            return None;
        }
        let s = if a.item == item && a.block == block { a.offset as usize } else { 0 };
        let e = if b.item == item && b.block == block { b.offset as usize } else { len };
        let (s, e) = (s.min(len), e.min(len));
        // a selection that continues past this block covers its end, even when empty
        let continues = b > Pos::new(item, block, len as u32);
        (s < e || continues && s == e && (s == len)).then_some(s..e)
    }

    /// Shift item indices after an insert at `at` (`delta` = +1) or removal (`delta` = -1).
    pub fn shift_items(&mut self, at: usize, delta: isize) {
        for p in [&mut self.anchor, &mut self.focus] {
            if p.item >= at {
                p.item = (p.item as isize + delta).max(0) as usize;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

/// The word (or run of spaces / punctuation) around `offset`, for double-click.
pub fn word_at(text: &str, offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let mut o = offset.min(text.len());
    while !text.is_char_boundary(o) {
        o -= 1;
    }
    // prefer the char right of the caret; at the end, the char to its left
    let (pivot, c) = match text[o..].chars().next() {
        Some(c) => (o, c),
        None => {
            let c = text[..o].chars().next_back().unwrap();
            (o - c.len_utf8(), c)
        }
    };
    let k = class(c);
    let mut s = pivot;
    for (i, ch) in text[..pivot].char_indices().rev() {
        if class(ch) != k {
            break;
        }
        s = i;
    }
    let mut e = pivot + c.len_utf8();
    for (i, ch) in text[e..].char_indices() {
        if class(ch) != k {
            e += i;
            return s..e;
        }
    }
    e = text.len();
    s..e
}

/// The previous char boundary (or 0).
pub fn prev_char(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].char_indices().next_back().map_or(0, |(i, _)| i)
}

/// The next char boundary (or `len`).
pub fn next_char(text: &str, offset: usize) -> usize {
    let o = offset.min(text.len());
    text[o..].chars().next().map_or(text.len(), |c| o + c.len_utf8())
}

/// Copy format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Plain,
    Markdown,
}

/// Anything that holds an item's blocks (a parsed `Vec<Block>` or a shaped item).
pub trait BlockSource {
    fn count(&self) -> usize;
    fn block(&self, i: usize) -> &Block;
}

impl BlockSource for Vec<Block> {
    fn count(&self) -> usize {
        self.len()
    }
    fn block(&self, i: usize) -> &Block {
        &self[i]
    }
}

impl BlockSource for crate::layout::ShapedItem {
    fn count(&self) -> usize {
        self.block_count()
    }
    fn block(&self, i: usize) -> &Block {
        crate::layout::ShapedItem::block(self, i).expect("block index")
    }
}

/// Build the copied text for `(start, end)` given a block lookup per item.
/// `blocks(item)` returns that item's blocks (parsed on demand by the caller), or `None` to
/// skip the item (hidden by a filter).
pub fn extract(
    start: Pos,
    end: Pos,
    fmt: CopyFormat,
    mut blocks: impl FnMut(usize) -> Option<std::sync::Arc<dyn BlockSource>>,
) -> String {
    let mut out = String::new();
    let single_block = start.item == end.item && start.block == end.block;
    for item in start.item..=end.item {
        let Some(bl) = blocks(item) else { continue };
        let n = bl.count();
        if n == 0 {
            continue;
        }
        let first = if item == start.item { start.block as usize } else { 0 };
        let last = if item == end.item { (end.block as usize).min(n - 1) } else { n - 1 };
        if first > last || first >= n {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        for bi in first..=last {
            let b = bl.block(bi);
            let s = if item == start.item && bi == start.block as usize { start.offset as usize } else { 0 };
            let e = if item == end.item && bi == end.block as usize { end.offset as usize } else { b.text.len() };
            if bi > first {
                out.push_str(block_separator(&bl.block(bi - 1).kind, &b.kind));
            }
            match fmt {
                CopyFormat::Plain => out.push_str(&block_plain(b, s..e)),
                CopyFormat::Markdown => out.push_str(&block_markdown(b, s..e, !single_block)),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{parse_markdown, ParseOptions};
    use std::sync::Arc;

    #[test]
    fn ordering_and_ranges() {
        let s = Selection { anchor: Pos::new(3, 1, 5), focus: Pos::new(1, 0, 2) };
        assert_eq!(s.ordered().0, Pos::new(1, 0, 2));
        assert_eq!(s.block_range(1, 0, 10), Some(2..10));
        assert_eq!(s.block_range(2, 4, 7), Some(0..7));
        assert_eq!(s.block_range(3, 1, 9), Some(0..5));
        assert_eq!(s.block_range(3, 2, 9), None);
        assert_eq!(s.block_range(0, 0, 9), None);
        assert!(s.touches_item(2));
        assert!(Selection::caret(Pos::new(1, 0, 0)).block_range(1, 0, 5).is_none());
    }

    #[test]
    fn words() {
        let t = "fold cv_score=0.81, done";
        assert_eq!(&t[word_at(t, 6)], "cv_score");
        assert_eq!(&t[word_at(t, 0)], "fold");
        assert_eq!(&t[word_at(t, 4)], " ");
        assert_eq!(&t[word_at(t, t.len())], "done");
        let u = "héllo wörld";
        assert_eq!(&u[word_at(u, 8)], "wörld");
        assert_eq!(next_char(u, 1), 3);
        assert_eq!(prev_char(u, 3), 1);
    }

    #[test]
    fn extract_across_items_and_code() {
        let items: Vec<Arc<dyn BlockSource>> = vec![
            Arc::new(parse_markdown("First para.\n\n- a\n- b", &ParseOptions::default())),
            Arc::new(parse_markdown("Intro **x**\n\n```py\nprint(1)\nprint(2)\n```", &ParseOptions::default())),
        ];
        let get = |i: usize| items.get(i).cloned();
        let plain = extract(Pos::new(0, 0, 6), Pos::new(1, 1, 8), CopyFormat::Plain, get);
        assert_eq!(plain, "para.\n\n- a\n- b\n\nIntro x\n\nprint(1)");
        let md = extract(Pos::new(0, 2, 0), Pos::new(1, 1, 17), CopyFormat::Markdown, get);
        assert_eq!(md, "- b\n\nIntro **x**\n\n```py\nprint(1)\nprint(2)\n```");
        // inside one code block: raw code, no fences
        let inner = extract(Pos::new(1, 1, 0), Pos::new(1, 1, 8), CopyFormat::Markdown, get);
        assert_eq!(inner, "print(1)");
    }

    #[test]
    fn shift() {
        let mut s = Selection { anchor: Pos::new(2, 0, 0), focus: Pos::new(5, 0, 1) };
        s.shift_items(3, 1);
        assert_eq!((s.anchor.item, s.focus.item), (2, 6));
    }
}
