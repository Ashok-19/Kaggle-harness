//! A tooltip with a hover delay that draws no idle frames.
//!
//! iced 0.14's delayed tooltip keeps asking for redraws while the pointer rests on its target
//! (8 frames in 30 s measured). This one never asks for a frame to wait: on hover enter it
//! records the instant and publishes `on_arm` once; the app answers with a one-shot timer task
//! (`Task::perform(sleep(delay))`) whose message lands after the delay. Any message rebuilds and
//! redraws the UI, and on that redraw the tooltip opens if the pointer is still there. While it
//! is open and still, nothing redraws. Leaving or pressing closes it (one frame).

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{tree, Operation, Tree, Widget};
use iced::advanced::{overlay, Clipboard, Shell};
use iced::{mouse, Element, Event, Length, Point, Rectangle, Size, Vector};
use std::time::{Duration, Instant};

/// The hover delay (docs/app-restyle.md "Truncation": "a 500 ms tooltip").
pub const DELAY: Duration = Duration::from_millis(500);

/// Where the tooltip goes relative to its target (it flips to the other side, and never
/// covers the target, when there is no room).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

/// The hover state machine, separate from the widget so it can be tested without a window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hover {
    /// When the pointer entered (None: not over the target).
    pub since: Option<Instant>,
    /// Open (drawn as an overlay).
    pub shown: bool,
    /// Pressed since entering: stays closed until the pointer leaves.
    pub suppressed: bool,
}

/// What the widget must do after [`Hover::step`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// Publish the arm message (the pointer just entered).
    pub arm: bool,
    /// The overlay appeared or disappeared: relayout and redraw.
    pub changed: bool,
}

impl Hover {
    /// One event: is the pointer over the target, was a button pressed, and the time now.
    pub fn step(&mut self, over: bool, pressed: bool, now: Instant, delay: Duration) -> Step {
        let mut s = Step::default();
        let was = self.shown;
        match (self.since, over) {
            (None, true) => {
                self.since = Some(now);
                self.suppressed = false;
                s.arm = true;
            }
            (Some(_), false) => {
                *self = Hover::default();
            }
            _ => {}
        }
        if over && pressed {
            self.suppressed = true;
        }
        self.shown = over && !self.suppressed && self.since.is_some_and(|t| now.saturating_duration_since(t) >= delay);
        s.changed = was != self.shown;
        s
    }
}

thread_local! {
    /// Set during one event pass when a tooltip target under the pointer was seen inside the
    /// widget being updated: an enclosing tooltip then stays closed, so nested tooltips never
    /// open together (events are delivered depth-first on the UI thread).
    static CLAIMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub struct DelayTip<'a, M, T, R> {
    content: Element<'a, M, T, R>,
    tip: Element<'a, M, T, R>,
    side: Side,
    gap: f32,
    delay: Duration,
    on_arm: Option<M>,
}

/// `content` with `tip` shown after [`DELAY`] of hovering. `on_arm` is published on hover
/// enter; the app must answer it with a message after the delay (any message will do).
pub fn delay_tip<'a, M, T, R>(content: impl Into<Element<'a, M, T, R>>, tip: impl Into<Element<'a, M, T, R>>, side: Side, on_arm: Option<M>) -> DelayTip<'a, M, T, R> {
    DelayTip { content: content.into(), tip: tip.into(), side, gap: 6.0, delay: DELAY, on_arm }
}

impl<'a, M, T, R> DelayTip<'a, M, T, R> {
    pub fn gap(mut self, g: f32) -> Self {
        self.gap = g;
        self
    }
    pub fn delay(mut self, d: Duration) -> Self {
        self.delay = d;
        self
    }
}

impl<M: Clone, T, R: iced::advanced::Renderer> Widget<M, T, R> for DelayTip<'_, M, T, R> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Hover>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Hover::default())
    }
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }
    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }
    fn layout(&mut self, tree: &mut Tree, r: &R, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], r, limits)
    }
    fn draw(&self, tree: &Tree, r: &mut R, t: &T, s: &renderer::Style, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle) {
        self.content.as_widget().draw(&tree.children[0], r, t, s, l, c, v);
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content), Tree::new(&self.tip)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&[&self.content, &self.tip]);
    }
    fn operate(&mut self, tree: &mut Tree, l: Layout<'_>, r: &R, op: &mut dyn Operation) {
        self.content.as_widget_mut().operate(&mut tree.children[0], l, r, op);
    }
    fn update(&mut self, tree: &mut Tree, e: &Event, l: Layout<'_>, c: mouse::Cursor, r: &R, cb: &mut dyn Clipboard, sh: &mut Shell<'_, M>, v: &Rectangle) {
        // Mouse events track the pointer; the redraw after the app's wake-up message opens it.
        let tracked = matches!(e, Event::Mouse(_) | Event::Window(iced::window::Event::RedrawRequested(_)));
        if !tracked {
            self.content.as_widget_mut().update(&mut tree.children[0], e, l, c, r, cb, sh, v);
            return;
        }
        // One tooltip per hover: the content goes first, and a tooltip nested inside it that
        // has the pointer claims the hover, so this outer one stays closed (the innermost
        // target wins; moving back to the outer area arms the outer one afresh).
        let outer_claim = CLAIMED.with(|k| k.replace(false));
        self.content.as_widget_mut().update(&mut tree.children[0], e, l, c, r, cb, sh, v);
        let inner = CLAIMED.with(|k| k.get());
        let over_self = c.is_over(l.bounds());
        CLAIMED.with(|k| k.set(outer_claim || inner || over_self));
        {
            let over = over_self && !inner;
            let pressed = matches!(e, Event::Mouse(mouse::Event::ButtonPressed(_)));
            let st = tree.state.downcast_mut::<Hover>();
            let step = st.step(over, pressed, Instant::now(), self.delay);
            if step.arm {
                if let Some(m) = &self.on_arm {
                    sh.publish(m.clone());
                }
            }
            if step.changed {
                sh.invalidate_layout();
                if !matches!(e, Event::Window(iced::window::Event::RedrawRequested(_))) {
                    sh.request_redraw();
                }
            }
        }
    }
    fn mouse_interaction(&self, tree: &Tree, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle, r: &R) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(&tree.children[0], l, c, v, r)
    }
    fn overlay<'b>(&'b mut self, tree: &'b mut Tree, l: Layout<'b>, r: &R, v: &Rectangle, tr: Vector) -> Option<overlay::Element<'b, M, T, R>> {
        let shown = tree.state.downcast_ref::<Hover>().shown;
        let mut children = tree.children.iter_mut();
        let content = self.content.as_widget_mut().overlay(children.next().unwrap(), l, r, v, tr);
        let tip = shown.then(|| overlay::Element::new(Box::new(TipOverlay { tip: &mut self.tip, tree: children.next().unwrap(), target: l.bounds() + tr, side: self.side, gap: self.gap })));
        match (content, tip) {
            (None, None) => None,
            (Some(c), None) => Some(c),
            (None, Some(t)) => Some(t),
            (Some(c), Some(t)) => Some(overlay::Group::with_children(vec![c, t]).overlay()),
        }
    }
}

impl<'a, M: Clone + 'a, T: 'a, R: iced::advanced::Renderer + 'a> From<DelayTip<'a, M, T, R>> for Element<'a, M, T, R> {
    fn from(d: DelayTip<'a, M, T, R>) -> Self {
        Element::new(d)
    }
}

/// Places a `size` box next to `target` on `side` within `screen`: flips to the opposite side
/// when it does not fit, then slides along the edge to stay on screen. It never covers the
/// target when either side has room.
pub fn place(target: Rectangle, size: Size, side: Side, gap: f32, screen: Size) -> Point {
    let fits = |s: Side| match s {
        Side::Top => target.y - gap - size.height >= 0.0,
        Side::Bottom => target.y + target.height + gap + size.height <= screen.height,
        Side::Left => target.x - gap - size.width >= 0.0,
        Side::Right => target.x + target.width + gap + size.width <= screen.width,
    };
    let flip = |s: Side| match s {
        Side::Top => Side::Bottom,
        Side::Bottom => Side::Top,
        Side::Left => Side::Right,
        Side::Right => Side::Left,
    };
    let side = if fits(side) || !fits(flip(side)) { side } else { flip(side) };
    let cx = target.x + (target.width - size.width) / 2.0;
    let cy = target.y + (target.height - size.height) / 2.0;
    let (x, y) = match side {
        Side::Top => (cx, target.y - gap - size.height),
        Side::Bottom => (cx, target.y + target.height + gap),
        Side::Left => (target.x - gap - size.width, cy),
        Side::Right => (target.x + target.width + gap, cy),
    };
    let clamp = |v: f32, len: f32, max: f32| v.min(max - len).max(0.0);
    // Whole pixels: crisp popover edges and text.
    Point::new(clamp(x, size.width, screen.width).round(), clamp(y, size.height, screen.height).round())
}

struct TipOverlay<'a, 'b, M, T, R> {
    tip: &'b mut Element<'a, M, T, R>,
    tree: &'b mut Tree,
    target: Rectangle,
    side: Side,
    gap: f32,
}

impl<M, T, R: iced::advanced::Renderer> overlay::Overlay<M, T, R> for TipOverlay<'_, '_, M, T, R> {
    fn layout(&mut self, r: &R, bounds: Size) -> layout::Node {
        let node = self.tip.as_widget_mut().layout(self.tree, r, &layout::Limits::new(Size::ZERO, bounds));
        let p = place(self.target, node.size(), self.side, self.gap, bounds);
        node.move_to(p)
    }
    fn draw(&self, r: &mut R, t: &T, s: &renderer::Style, l: Layout<'_>, c: mouse::Cursor) {
        // Its own layer: iced draws all text of a layer after all quads, so without this a
        // bubble's opaque background would not hide text of another overlay beneath it.
        // The margin keeps the drop shadow.
        let b = l.bounds();
        r.with_layer(b.expand(40.0), |r| self.tip.as_widget().draw(self.tree, r, t, s, l, c, &b));
    }
    fn mouse_interaction(&self, _l: Layout<'_>, _c: mouse::Cursor, _r: &R) -> mouse::Interaction {
        // Never steals the pointer from what is under it.
        mouse::Interaction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_after_the_delay_and_arms_once() {
        let t0 = Instant::now();
        let mut h = Hover::default();
        let s = h.step(true, false, t0, DELAY);
        assert!(s.arm && !s.changed && !h.shown);
        // Moving within the target: no re-arm, still closed before the delay.
        let s = h.step(true, false, t0 + Duration::from_millis(200), DELAY);
        assert!(!s.arm && !s.changed && !h.shown);
        // The wake-up redraw after 500 ms opens it.
        let s = h.step(true, false, t0 + DELAY, DELAY);
        assert!(!s.arm && s.changed && h.shown);
        // Open and still: further events change nothing (no redraw asked).
        let s = h.step(true, false, t0 + Duration::from_secs(30), DELAY);
        assert_eq!(s, Step::default());
        // Leaving closes it (one redraw) and resets.
        let s = h.step(false, false, t0 + Duration::from_secs(31), DELAY);
        assert!(s.changed && !h.shown && h.since.is_none());
    }

    #[test]
    fn leaving_early_cancels_and_a_press_suppresses() {
        let t0 = Instant::now();
        let mut h = Hover::default();
        h.step(true, false, t0, DELAY);
        h.step(false, false, t0 + Duration::from_millis(100), DELAY);
        // A stale wake-up from the first hover does not open it on re-entry.
        let s = h.step(true, false, t0 + Duration::from_millis(550), DELAY);
        assert!(s.arm && !h.shown);
        let s = h.step(true, true, t0 + Duration::from_millis(1100), DELAY);
        assert!(!h.shown && !s.changed, "pressing keeps it closed");
        assert!(!h.step(true, false, t0 + Duration::from_secs(5), DELAY).changed);
    }

    #[test]
    fn placement_flips_and_never_covers_the_target() {
        let screen = Size::new(1000.0, 600.0);
        let size = Size::new(120.0, 30.0);
        let t = Rectangle::new(Point::new(500.0, 580.0), Size::new(32.0, 20.0));
        let p = place(t, size, Side::Bottom, 6.0, screen);
        assert!(p.y + size.height <= t.y, "flipped above: {p:?}");
        let t = Rectangle::new(Point::new(980.0, 100.0), Size::new(20.0, 20.0));
        let p = place(t, size, Side::Bottom, 6.0, screen);
        assert!(p.x + size.width <= screen.width && p.y >= t.y + t.height);
        let t = Rectangle::new(Point::new(4.0, 100.0), Size::new(20.0, 20.0));
        let p = place(t, size, Side::Right, 6.0, screen);
        assert_eq!(p.x, 30.0);
    }
}
