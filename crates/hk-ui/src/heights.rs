//! Item heights (a Fenwick tree) and anchored scroll math.
//!
//! The viewport is stored as an [`Anchor`]: the item at the top of the viewport and how far the
//! viewport top is below that item's top. Correcting the height of any item *above* the anchor
//! (an estimate replaced by a measured height) changes absolute offsets but not the anchor, so
//! the content on screen never moves. Absolute offsets are only used transiently, to apply a
//! scroll delta or a scrollbar drag.

/// Heights with O(log n) prefix sums, point updates and offset lookup.
#[derive(Debug, Clone)]
pub struct Heights {
    h: Vec<f32>,
    tree: Vec<f64>,
}

impl Default for Heights {
    fn default() -> Self {
        Heights { h: Vec::new(), tree: vec![0.0] }
    }
}

impl Heights {
    pub fn new(values: &[f32]) -> Self {
        let mut s = Heights { h: values.to_vec(), tree: Vec::new() };
        s.rebuild();
        s
    }

    fn rebuild(&mut self) {
        let n = self.h.len();
        self.tree = vec![0.0; n + 1];
        for i in 0..n {
            let k = i + 1;
            self.tree[k] += self.h[i] as f64;
            let p = k + (k & k.wrapping_neg());
            if p <= n {
                self.tree[p] += self.tree[k];
            }
        }
    }

    pub fn len(&self) -> usize {
        self.h.len()
    }

    pub fn is_empty(&self) -> bool {
        self.h.is_empty()
    }

    pub fn get(&self, i: usize) -> f32 {
        self.h[i]
    }

    /// Set item `i`'s height; returns the change.
    pub fn set(&mut self, i: usize, v: f32) -> f32 {
        let d = v - self.h[i];
        if d == 0.0 {
            return 0.0;
        }
        self.h[i] = v;
        let mut k = i + 1;
        while k < self.tree.len() {
            self.tree[k] += d as f64;
            k += k & k.wrapping_neg();
        }
        d
    }

    pub fn push(&mut self, v: f32) {
        self.h.push(v);
        let n = self.h.len();
        // tree[n] covers (n - lowbit(n), n]
        let low = n & n.wrapping_neg();
        let sum = self.prefix(n - 1) - self.prefix(n - low) + v as f64;
        self.tree.push(sum);
    }

    pub fn insert(&mut self, i: usize, v: f32) {
        self.h.insert(i, v);
        self.rebuild();
    }

    pub fn remove(&mut self, i: usize) {
        self.h.remove(i);
        self.rebuild();
    }

    /// Sum of heights of items `0..i`.
    pub fn prefix(&self, i: usize) -> f64 {
        let mut k = i.min(self.h.len());
        let mut s = 0.0;
        while k > 0 {
            s += self.tree[k];
            k &= k - 1;
        }
        s
    }

    pub fn total(&self) -> f64 {
        self.prefix(self.h.len())
    }

    /// The item containing offset `y` (>= 0) and the offset into it. Past the end, the last item.
    pub fn locate(&self, y: f64) -> (usize, f32) {
        let n = self.h.len();
        if n == 0 {
            return (0, 0.0);
        }
        // largest k with prefix(k) <= y
        let mut pos = 0usize;
        let mut rem = y.max(0.0);
        let mut step = n.next_power_of_two();
        while step > 0 {
            let nx = pos + step;
            if nx <= n && self.tree[nx] <= rem {
                pos = nx;
                rem -= self.tree[nx];
            }
            step >>= 1;
        }
        if pos >= n {
            // y at or past the end: last item, offset = its height (or beyond)
            let last = n - 1;
            return (last, (y - self.prefix(last)) as f32);
        }
        // skip zero-height (hidden) items is not needed: pos is the first item whose end > y
        (pos, rem as f32)
    }
}

/// The viewport position: `offset` px below the top of item `item`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Anchor {
    pub item: usize,
    pub offset: f32,
}

/// Content geometry: items stacked after `pad_top`, followed by `pad_bottom`.
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub pad_top: f32,
    pub pad_bottom: f32,
    pub viewport: f32,
}

impl Geometry {
    pub fn content_height(&self, h: &Heights) -> f64 {
        self.pad_top as f64 + h.total() + self.pad_bottom as f64
    }

    pub fn max_top(&self, h: &Heights) -> f64 {
        (self.content_height(h) - self.viewport as f64).max(0.0)
    }

    /// Absolute content offset of the viewport top for an anchor.
    pub fn top_of(&self, h: &Heights, a: Anchor) -> f64 {
        if h.is_empty() {
            return 0.0;
        }
        self.pad_top as f64 + h.prefix(a.item.min(h.len() - 1)) + a.offset as f64
    }

    /// The anchor for an absolute content offset (clamped to the scroll range).
    pub fn anchor_at(&self, h: &Heights, top: f64) -> Anchor {
        let top = top.clamp(0.0, self.max_top(h));
        if h.is_empty() {
            return Anchor::default();
        }
        let y = top - self.pad_top as f64;
        if y < 0.0 {
            return Anchor { item: 0, offset: y as f32 };
        }
        let (item, offset) = h.locate(y);
        Anchor { item, offset }
    }

    /// Anchor that shows the end of the content.
    pub fn bottom(&self, h: &Heights) -> Anchor {
        self.anchor_at(h, self.max_top(h))
    }

    pub fn at_bottom(&self, h: &Heights, a: Anchor) -> bool {
        self.top_of(h, a) >= self.max_top(h) - 1.0
    }

    /// Scroll by `dy` px (positive = towards the end).
    pub fn scroll(&self, h: &Heights, a: Anchor, dy: f64) -> Anchor {
        self.anchor_at(h, self.top_of(h, a) + dy)
    }

    /// Re-clamp an anchor after heights changed, without moving it unless it is out of range.
    pub fn clamp(&self, h: &Heights, a: Anchor) -> Anchor {
        if h.is_empty() {
            return Anchor::default();
        }
        let a = Anchor { item: a.item.min(h.len() - 1), ..a };
        let top = self.top_of(h, a);
        if top > self.max_top(h) + 0.5 || top < -0.5 {
            self.anchor_at(h, top)
        } else {
            a
        }
    }

    /// Items intersecting `[top - before, top + viewport + after)`.
    pub fn range(&self, h: &Heights, a: Anchor, before: f32, after: f32) -> std::ops::Range<usize> {
        if h.is_empty() {
            return 0..0;
        }
        let top = self.top_of(h, a) - self.pad_top as f64;
        let (first, _) = h.locate((top - before as f64).max(0.0));
        let (last, _) = h.locate((top + (self.viewport + after) as f64).max(0.0));
        first..(last + 1).min(h.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(vp: f32) -> Geometry {
        Geometry { pad_top: 10.0, pad_bottom: 10.0, viewport: vp }
    }

    #[test]
    fn fenwick_basic() {
        let mut e = Heights::default();
        e.push(3.0);
        e.push(4.0);
        assert_eq!(e.total(), 7.0);
        let mut h = Heights::new(&[10.0, 20.0, 30.0]);
        assert_eq!(h.total(), 60.0);
        assert_eq!(h.prefix(2), 30.0);
        h.set(1, 5.0);
        assert_eq!(h.total(), 45.0);
        for i in 0..50 {
            h.push(i as f32);
        }
        let brute: f64 = h.h.iter().map(|v| *v as f64).sum();
        assert_eq!(h.total(), brute);
        for i in 0..h.len() {
            let b: f64 = h.h[..i].iter().map(|v| *v as f64).sum();
            assert_eq!(h.prefix(i), b);
        }
        h.insert(3, 100.0);
        assert_eq!(h.total(), brute + 100.0);
    }

    #[test]
    fn locate() {
        let h = Heights::new(&[10.0, 0.0, 20.0, 30.0]);
        assert_eq!(h.locate(0.0), (0, 0.0));
        assert_eq!(h.locate(9.0), (0, 9.0));
        assert_eq!(h.locate(10.0), (2, 0.0)); // zero-height item 1 skipped
        assert_eq!(h.locate(35.0), (3, 5.0));
        assert_eq!(h.locate(100.0).0, 3);
    }

    #[test]
    fn correction_above_anchor_does_not_move_view() {
        let mut h = Heights::new(&[100.0; 100]);
        let geo = g(300.0);
        let a = geo.scroll(&h, Anchor::default(), 5_000.0);
        let first_visible = geo.range(&h, a, 0.0, 0.0).start;
        // measured heights of earlier items differ from the estimates
        for i in 0..a.item {
            h.set(i, 37.0 + i as f32);
        }
        let a2 = geo.clamp(&h, a);
        assert_eq!(a2, a, "anchor unchanged");
        assert_eq!(geo.range(&h, a2, 0.0, 0.0).start, first_visible);
    }

    #[test]
    fn scroll_clamps_and_bottom() {
        let h = Heights::new(&[50.0; 10]);
        let geo = g(200.0);
        let top = geo.scroll(&h, Anchor::default(), -100.0);
        assert_eq!(geo.top_of(&h, top), 0.0);
        let b = geo.scroll(&h, Anchor::default(), 1e9);
        assert!(geo.at_bottom(&h, b));
        assert_eq!(geo.top_of(&h, b), geo.max_top(&h));
        assert_eq!(geo.max_top(&h), 10.0 + 500.0 + 10.0 - 200.0);
        let r = geo.range(&h, b, 0.0, 0.0);
        assert_eq!(r.end, 10);
        // short content: no scrolling
        let s = Heights::new(&[10.0]);
        assert_eq!(geo.max_top(&s), 0.0);
        assert!(geo.at_bottom(&s, Anchor::default()));
    }

    #[test]
    fn range_with_overscan() {
        let h = Heights::new(&[100.0; 100]);
        let geo = Geometry { pad_top: 0.0, pad_bottom: 0.0, viewport: 250.0 };
        let a = Anchor { item: 10, offset: 50.0 };
        assert_eq!(geo.range(&h, a, 0.0, 0.0), 10..14);
        assert_eq!(geo.range(&h, a, 200.0, 300.0), 8..17);
    }
}
