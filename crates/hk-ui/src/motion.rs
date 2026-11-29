//! Motion primitives for the app (docs/app-restyle.md "Motion"): at most 150 ms, ease-out, only
//! for pane open/close and chevron rotation. Nothing here asks for frames by itself; the app
//! subscribes to `window::frames()` only while an animation is in flight and passes the
//! progress / angle in on each frame.
//!
//! - [`Slide`]: draws its child shifted towards one edge and clipped (a pane sliding in or
//!   out). The child keeps its final layout the whole time, so nothing reflows per frame.
//! - [`Stroke`]: a Lucide-style outline drawn as an anti-aliased triangle mesh (feathered
//!   edges, no MSAA needed), so it can rotate: the chevron and the running spinner.

use iced::advanced::graphics::color;
use iced::advanced::graphics::mesh::{Indexed, Mesh, Renderer as MeshRenderer, SolidVertex2D};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{Operation, Tree, Widget};
use iced::advanced::{overlay, Clipboard, Shell};
use iced::{mouse, Color, Element, Event, Length, Point, Rectangle, Size, Transformation, Vector};
use std::time::Duration;

/// The longest animation (docs/app-restyle.md: "at most 150 ms").
pub const DURATION: Duration = Duration::from_millis(150);

/// Cubic ease-out on `t` in 0..=1 (clamped).
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

// ---------- Slide ----------

/// The edge a [`Slide`] moves towards as its progress falls to 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
}

/// Shows `inner` shifted towards `edge` by `(1 − progress) × width`, clipped to its bounds.
/// At progress 1 it is a plain pass-through. While moving it takes no pointer input.
pub struct Slide<'a, M, T, R> {
    inner: Element<'a, M, T, R>,
    progress: f32,
    edge: Edge,
}

pub fn slide<'a, M, T, R>(inner: impl Into<Element<'a, M, T, R>>, progress: f32, edge: Edge) -> Slide<'a, M, T, R> {
    Slide { inner: inner.into(), progress: progress.clamp(0.0, 1.0), edge }
}

impl<M, T, R> Slide<'_, M, T, R> {
    fn moving(&self) -> bool {
        self.progress < 1.0
    }

    fn offset(&self, b: Rectangle) -> Vector {
        // Whole pixels: the content does not shimmer while it moves.
        let dx = ((1.0 - self.progress) * b.width).round();
        Vector::new(if self.edge == Edge::Right { dx } else { -dx }, 0.0)
    }
}

impl<M, T, R: iced::advanced::Renderer> Widget<M, T, R> for Slide<'_, M, T, R> {
    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }
    fn size_hint(&self) -> Size<Length> {
        self.inner.as_widget().size_hint()
    }
    fn layout(&mut self, tree: &mut Tree, r: &R, limits: &layout::Limits) -> layout::Node {
        self.inner.as_widget_mut().layout(&mut tree.children[0], r, limits)
    }
    fn draw(&self, tree: &Tree, r: &mut R, t: &T, s: &renderer::Style, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle) {
        if !self.moving() {
            return self.inner.as_widget().draw(&tree.children[0], r, t, s, l, c, v);
        }
        let b = l.bounds();
        let Some(clip) = b.intersection(v) else { return };
        let off = self.offset(b);
        r.with_layer(clip, |r| {
            r.with_translation(off, |r| {
                self.inner.as_widget().draw(&tree.children[0], r, t, s, l, mouse::Cursor::Unavailable, &(*v + Vector::new(-off.x, -off.y)));
            });
        });
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.inner)]
    }
    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }
    fn operate(&mut self, tree: &mut Tree, l: Layout<'_>, r: &R, op: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(&mut tree.children[0], l, r, op);
    }
    fn update(&mut self, tree: &mut Tree, e: &Event, l: Layout<'_>, c: mouse::Cursor, r: &R, cb: &mut dyn Clipboard, sh: &mut Shell<'_, M>, v: &Rectangle) {
        if self.moving() {
            // No pointer input mid-flight (the hit boxes are not where they are drawn).
            if matches!(e, Event::Mouse(_) | Event::Touch(_)) {
                return;
            }
            return self.inner.as_widget_mut().update(&mut tree.children[0], e, l, mouse::Cursor::Unavailable, r, cb, sh, v);
        }
        self.inner.as_widget_mut().update(&mut tree.children[0], e, l, c, r, cb, sh, v);
    }
    fn mouse_interaction(&self, tree: &Tree, l: Layout<'_>, c: mouse::Cursor, v: &Rectangle, r: &R) -> mouse::Interaction {
        if self.moving() {
            return mouse::Interaction::None;
        }
        self.inner.as_widget().mouse_interaction(&tree.children[0], l, c, v, r)
    }
    fn overlay<'b>(&'b mut self, tree: &'b mut Tree, l: Layout<'b>, r: &R, v: &Rectangle, tr: Vector) -> Option<overlay::Element<'b, M, T, R>> {
        if self.moving() {
            return None;
        }
        self.inner.as_widget_mut().overlay(&mut tree.children[0], l, r, v, tr)
    }
}

impl<'a, M: 'a, T: 'a, R: iced::advanced::Renderer + 'a> From<Slide<'a, M, T, R>> for Element<'a, M, T, R> {
    fn from(s: Slide<'a, M, T, R>) -> Self {
        Element::new(s)
    }
}

// ---------- Stroke ----------

/// What a [`Stroke`] draws, in Lucide's 24-unit box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// `chevron-right` (rotate by 90° for `chevron-down`).
    Chevron,
    /// `loader-circle`: a 288° arc.
    Loader,
}

impl Shape {
    /// The open polyline(s) in the 24-unit box, before rotation.
    pub fn points(self) -> Vec<Point> {
        match self {
            Shape::Chevron => vec![Point::new(9.0, 6.0), Point::new(15.0, 12.0), Point::new(9.0, 18.0)],
            Shape::Loader => {
                let n = 32;
                (0..=n)
                    .map(|i| {
                        let a = (i as f32 / n as f32) * 288f32.to_radians();
                        Point::new(12.0 + 9.0 * a.cos(), 12.0 + 9.0 * a.sin())
                    })
                    .collect()
            }
        }
    }
}

/// A `size`×`size` outline icon drawn as a feathered mesh, rotated by `angle` degrees
/// (clockwise) about its centre. `px` is one device pixel in logical units (1 / zoom), so the
/// anti-aliasing feather stays one device pixel wide at any zoom.
pub struct Stroke {
    shape: Shape,
    size: f32,
    angle: f32,
    color: Color,
    px: f32,
}

pub fn stroke(shape: Shape, size: f32, angle: f32, color: Color, px: f32) -> Stroke {
    Stroke { shape, size: size.round(), angle, color, px: px.max(0.25) }
}

/// The triangle mesh of an open polyline `pts` (already in local coordinates): a solid core
/// `width − feather` wide and a `feather`-wide ramp to transparent on every side, square caps.
/// Miter joins keep the strip continuous, so no triangle overlaps another (no double blending
/// at the joints).
pub fn stroke_mesh(pts: &[Point], width: f32, feather: f32, c: Color) -> Indexed<SolidVertex2D> {
    let mut vertices = vec![];
    let mut indices = vec![];
    if pts.len() < 2 {
        return Indexed { vertices, indices };
    }
    let hw = ((width - feather) / 2.0).max(feather * 0.25);
    let norm = |v: Vector| {
        let l = (v.x * v.x + v.y * v.y).sqrt().max(1e-6);
        Vector::new(v.x / l, v.y / l)
    };
    let perp = |v: Vector| Vector::new(-v.y, v.x);
    let n = pts.len();
    let dirs: Vec<Vector> = (0..n - 1).map(|i| norm(pts[i + 1] - pts[i])).collect();
    let solid = color::pack(c);
    let clear = color::pack(Color { a: 0.0, ..c });
    // Rails per station: −(hw+f), −hw, +hw, +(hw+f); alpha 0, 1, 1, 0 (all 0 on cap stations).
    let mut station = |p: Point, nrm: Vector, scale: f32, lit: bool| {
        for (k, a) in [(-(hw + feather), false), (-hw, true), (hw, true), (hw + feather, false)] {
            let o = k * scale;
            vertices.push(SolidVertex2D { position: [p.x + nrm.x * o, p.y + nrm.y * o], color: if a && lit { solid } else { clear } });
        }
    };
    // The start cap: a transparent station `feather` beyond the square cap.
    let d0 = dirs[0];
    let start = pts[0] - Vector::new(d0.x * hw, d0.y * hw);
    station(start - Vector::new(d0.x * feather, d0.y * feather), perp(d0), 1.0, false);
    station(start, perp(d0), 1.0, true);
    for i in 1..n - 1 {
        let (a, b) = (perp(dirs[i - 1]), perp(dirs[i]));
        let m = norm(a + b);
        let cos = (m.x * a.x + m.y * a.y).max(0.25);
        station(pts[i], m, 1.0 / cos, true);
    }
    let dl = dirs[n - 2];
    let end = pts[n - 1] + Vector::new(dl.x * hw, dl.y * hw);
    station(end, perp(dl), 1.0, true);
    station(end + Vector::new(dl.x * feather, dl.y * feather), perp(dl), 1.0, false);
    let stations = vertices.len() / 4;
    for s in 0..stations - 1 {
        let (a, b) = ((s * 4) as u32, ((s + 1) * 4) as u32);
        for k in 0..3u32 {
            indices.extend_from_slice(&[a + k, a + k + 1, b + k, a + k + 1, b + k + 1, b + k]);
        }
    }
    Indexed { vertices, indices }
}

impl Stroke {
    /// The mesh in local coordinates (0..size).
    pub fn mesh(&self) -> Indexed<SolidVertex2D> {
        let s = self.size / 24.0;
        let (sin, cos) = self.angle.to_radians().sin_cos();
        let pts: Vec<Point> = self
            .shape
            .points()
            .into_iter()
            .map(|p| {
                let (x, y) = (p.x - 12.0, p.y - 12.0);
                Point::new((12.0 + x * cos - y * sin) * s, (12.0 + x * sin + y * cos) * s)
            })
            .collect();
        // Lucide strokes are 2 units wide; never thinner than one device pixel plus the feather.
        let width = (2.0 * s).max(self.px) + self.px;
        stroke_mesh(&pts, width, self.px, self.color)
    }
}

impl<M, T, R: iced::advanced::Renderer + MeshRenderer> Widget<M, T, R> for Stroke {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.size), Length::Fixed(self.size))
    }
    fn layout(&mut self, _tree: &mut Tree, _r: &R, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fixed(self.size), Length::Fixed(self.size), Size::ZERO))
    }
    fn draw(&self, _tree: &Tree, r: &mut R, _t: &T, _s: &renderer::Style, l: Layout<'_>, _c: mouse::Cursor, v: &Rectangle) {
        let b = l.bounds();
        if b.intersection(v).is_none() {
            return;
        }
        let buffers = self.mesh();
        if buffers.indices.is_empty() {
            return;
        }
        // Snap the box to whole pixels; the clip has room for the caps and the feather.
        let origin = Point::new(b.x.round(), b.y.round());
        let m = 2.0;
        r.draw_mesh(Mesh::Solid { buffers, transformation: Transformation::translate(origin.x, origin.y), clip_bounds: Rectangle::new(Point::new(-m, -m), Size::new(b.width + 2.0 * m, b.height + 2.0 * m)) });
    }
}

impl<'a, M: 'a, T: 'a, R: iced::advanced::Renderer + MeshRenderer + 'a> From<Stroke> for Element<'a, M, T, R> {
    fn from(s: Stroke) -> Self {
        Element::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_is_monotone_and_ends_at_one() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert_eq!(ease_out(2.0), 1.0);
        let mut last = 0.0;
        for i in 1..=20 {
            let v = ease_out(i as f32 / 20.0);
            assert!(v > last);
            last = v;
        }
        // Ease-out: more than half the way at a third of the time.
        assert!(ease_out(1.0 / 3.0) > 0.6);
    }

    #[test]
    fn stroke_mesh_is_a_valid_strip() {
        let m = stroke_mesh(&Shape::Chevron.points(), 2.0, 1.0, Color::WHITE);
        // 3 points + 2 cap stations each side = 5 stations of 4 rails; 3 strips per gap.
        assert_eq!(m.vertices.len(), 5 * 4);
        assert_eq!(m.indices.len(), 4 * 3 * 6);
        assert!(m.indices.iter().all(|i| (*i as usize) < m.vertices.len()));
        // The outer rails are transparent, the cap stations entirely so.
        assert!(m.vertices.iter().step_by(4).all(|v| v.color.components()[3] == 0.0));
        assert!(m.vertices[..4].iter().all(|v| v.color.components()[3] == 0.0));
        assert!(m.vertices[5].color.components()[3] > 0.99);
    }

    #[test]
    fn rotation_turns_right_into_down() {
        let right = stroke(Shape::Chevron, 24.0, 0.0, Color::WHITE, 1.0).mesh();
        let down = stroke(Shape::Chevron, 24.0, 90.0, Color::WHITE, 1.0).mesh();
        // The apex (middle station, centre rails) points right at 0° and down at 90°.
        let apex = |m: &Indexed<SolidVertex2D>| {
            let v = &m.vertices[2 * 4 + 1..2 * 4 + 3];
            ((v[0].position[0] + v[1].position[0]) / 2.0, (v[0].position[1] + v[1].position[1]) / 2.0)
        };
        let (ax, ay) = apex(&right);
        assert!((ax - 15.0).abs() < 0.01 && (ay - 12.0).abs() < 0.01, "{ax},{ay}");
        let (bx, by) = apex(&down);
        assert!((bx - 12.0).abs() < 0.01 && (by - 15.0).abs() < 0.01, "{bx},{by}");
    }
}
