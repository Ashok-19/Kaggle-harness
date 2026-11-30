//! Small glanceable strips (docs/app-visual.md "glance row"): a row of status glyphs (the last
//! experiments, oldest first) and a sparkline with reference lines. Hover rings the item (its
//! own layer) and reports it, so the app can show the item as text; a click reports it too.
//! No animation, no timers: 0 frames when idle.

use super::{c, draw_shape, glyph, ring, Shape, Status, VizStyle, GLYPH};
use iced::advanced::graphics::mesh::Renderer as MeshRenderer;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{mouse, Border, Color, Element, Event, Length, Point, Rectangle, Size};

/// A row of fixed marks (shape and colour each), no interaction: a check's glyph, the salts of
/// a candidate. One item is a single dot.
pub struct Marks {
    pub items: Vec<(Shape, [u8; 3])>,
    pub style: VizStyle,
    pub size: f32,
    pub gap: f32,
}

pub fn marks(items: Vec<(Shape, [u8; 3])>, style: VizStyle) -> Marks {
    Marks { items, style, size: GLYPH, gap: 3.0 }
}

impl Marks {
    fn pitch(&self) -> f32 {
        self.size.max(GLYPH) + self.gap + 4.0
    }
}

impl<M, T, R: renderer::Renderer + MeshRenderer> Widget<M, T, R> for Marks {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.items.len().max(1) as f32 * self.pitch()), Length::Fixed(self.size.max(GLYPH) + 8.0))
    }
    fn layout(&mut self, _t: &mut Tree, _r: &R, limits: &layout::Limits) -> layout::Node {
        let s = <Self as Widget<M, T, R>>::size(self);
        layout::Node::new(limits.resolve(s.width, s.height, Size::ZERO))
    }
    fn draw(&self, _tree: &Tree, r: &mut R, _t: &T, _s: &renderer::Style, layout: Layout<'_>, _c: mouse::Cursor, _v: &Rectangle) {
        let b = layout.bounds();
        for (i, (shape, col)) in self.items.iter().enumerate() {
            let at = Point::new(b.x + i as f32 * self.pitch() + self.pitch() / 2.0, b.y + b.height / 2.0);
            draw_shape(r, *shape, c(*col), at, self.size, &self.style);
        }
    }
}

impl<'a, M: 'a, T: 'a, R: renderer::Renderer + MeshRenderer + 'a> From<Marks> for Element<'a, M, T, R> {
    fn from(m: Marks) -> Self {
        Element::new(m)
    }
}

/// Which item of `n` glyphs, `pitch` apart from `x0`, the pointer x is over (pure).
pub fn hit_index(n: usize, x0: f32, pitch: f32, size: f32, px: f32) -> Option<usize> {
    if n == 0 || pitch <= 0.0 {
        return None;
    }
    let i = ((px - x0) / pitch).floor();
    if i < 0.0 {
        return None;
    }
    let i = i as usize;
    let within = px - (x0 + i as f32 * pitch) <= size + 2.0;
    (i < n && within).then_some(i)
}

pub struct GlyphStrip<'a, M> {
    items: Vec<Status>,
    style: VizStyle,
    size: f32,
    gap: f32,
    on_hover: Option<Box<dyn Fn(Option<usize>) -> M + 'a>>,
    on_press: Option<Box<dyn Fn(usize) -> M + 'a>>,
}

pub fn glyph_strip<'a, M>(items: Vec<Status>, style: VizStyle) -> GlyphStrip<'a, M> {
    GlyphStrip { items, style, size: GLYPH, gap: 4.0, on_hover: None, on_press: None }
}

impl<'a, M> GlyphStrip<'a, M> {
    pub fn size(mut self, s: f32) -> Self {
        self.size = s.max(GLYPH);
        self
    }
    pub fn on_hover(mut self, f: impl Fn(Option<usize>) -> M + 'a) -> Self {
        self.on_hover = Some(Box::new(f));
        self
    }
    pub fn on_press(mut self, f: impl Fn(usize) -> M + 'a) -> Self {
        self.on_press = Some(Box::new(f));
        self
    }
    fn pitch(&self) -> f32 {
        self.size + self.gap + 5.0 // room for the promoted halo
    }
    fn x0(&self, b: Rectangle) -> f32 {
        b.x + 3.0
    }
}

#[derive(Default)]
struct State {
    hover: Option<usize>,
}

impl<M, T, R: renderer::Renderer + MeshRenderer> Widget<M, T, R> for GlyphStrip<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.items.len() as f32 * self.pitch() + 6.0), Length::Fixed(self.size + 8.0))
    }
    fn layout(&mut self, _t: &mut Tree, _r: &R, limits: &layout::Limits) -> layout::Node {
        let s = <Self as Widget<M, T, R>>::size(self);
        layout::Node::new(limits.resolve(s.width, s.height, Size::ZERO))
    }
    fn update(&mut self, tree: &mut Tree, event: &Event, layout: Layout<'_>, cursor: mouse::Cursor, _r: &R, _c: &mut dyn Clipboard, shell: &mut Shell<'_, M>, _v: &Rectangle) {
        let b = layout.bounds();
        let st = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) | Event::Mouse(mouse::Event::CursorLeft) => {
                let h = cursor.position_over(b).and_then(|p| hit_index(self.items.len(), self.x0(b), self.pitch(), self.size + 5.0, p.x));
                if h != st.hover {
                    st.hover = h;
                    if let Some(f) = &self.on_hover {
                        shell.publish(f(h));
                    }
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let (Some(i), Some(f)) = (st.hover, &self.on_press) {
                    if cursor.is_over(b) {
                        shell.publish(f(i));
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }
    fn mouse_interaction(&self, tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, _v: &Rectangle, _r: &R) -> mouse::Interaction {
        let st = tree.state.downcast_ref::<State>();
        if st.hover.is_some() && self.on_press.is_some() && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
    fn draw(&self, tree: &Tree, r: &mut R, _t: &T, _s: &renderer::Style, layout: Layout<'_>, _c: mouse::Cursor, _v: &Rectangle) {
        let b = layout.bounds();
        let st = tree.state.downcast_ref::<State>();
        let cy = b.y + b.height / 2.0;
        for (i, s) in self.items.iter().enumerate() {
            let cx = self.x0(b) + i as f32 * self.pitch() + (self.size + 5.0) / 2.0;
            glyph(r, *s, Point::new(cx, cy), self.size, &self.style);
            if st.hover == Some(i) {
                ring(r, Point::new(cx, cy), self.size, c(self.style.text));
            }
        }
    }
}

impl<'a, M: 'a, T: 'a, R: renderer::Renderer + MeshRenderer + 'a> From<GlyphStrip<'a, M>> for Element<'a, M, T, R> {
    fn from(s: GlyphStrip<'a, M>) -> Self {
        Element::new(s)
    }
}

/// A sparkline: values over time (None: a gap), with dashed horizontal reference lines (the
/// target, the frontier) and an optional emphasised last point. Pure scaling lives in
/// [`spark_points`]; the widget only draws.
pub struct Spark {
    pub values: Vec<(f64, f64)>,
    pub refs: Vec<(f64, [u8; 3])>,
    pub style: VizStyle,
    pub color: [u8; 3],
    pub width: f32,
    pub height: f32,
    /// Lower is better (the y axis is flipped so "up" is always better).
    pub minimize: bool,
}

/// (t, v) points scaled into a w×h box (up = better), and each reference's y. Pure.
pub fn spark_points(values: &[(f64, f64)], refs: &[f64], w: f32, h: f32, minimize: bool) -> (Vec<Point>, Vec<f32>) {
    if values.is_empty() {
        return (vec![], vec![]);
    }
    let (t0, t1) = values.iter().fold((f64::MAX, f64::MIN), |(a, b), (t, _)| (a.min(*t), b.max(*t)));
    let all = values.iter().map(|x| x.1).chain(refs.iter().copied()).filter(|v| v.is_finite());
    let (v0, v1) = all.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)));
    let span_t = (t1 - t0).max(1e-9);
    let span_v = (v1 - v0).max(1e-12);
    let pad = 2.0;
    let y = |v: f64| {
        let f = ((v - v0) / span_v) as f32;
        let f = if minimize { f } else { 1.0 - f };
        pad + f * (h - 2.0 * pad)
    };
    let pts = values.iter().map(|(t, v)| Point::new(if values.len() == 1 { w / 2.0 } else { pad + ((t - t0) / span_t) as f32 * (w - 2.0 * pad) }, y(*v))).collect();
    (pts, refs.iter().map(|r| y(*r)).collect())
}

impl<M, T, R: renderer::Renderer + MeshRenderer> Widget<M, T, R> for Spark {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.width), Length::Fixed(self.height))
    }
    fn layout(&mut self, _t: &mut Tree, _r: &R, limits: &layout::Limits) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fixed(self.width), Length::Fixed(self.height), Size::ZERO))
    }
    fn draw(&self, _tree: &Tree, r: &mut R, _t: &T, _s: &renderer::Style, layout: Layout<'_>, _c: mouse::Cursor, _v: &Rectangle) {
        let b = layout.bounds();
        let refs: Vec<f64> = self.refs.iter().map(|x| x.0).collect();
        let (pts, ry) = spark_points(&self.values, &refs, b.width, b.height, self.minimize);
        // Reference lines: dashed (4 on, 3 off) hairlines.
        for (y, (_, col)) in ry.iter().zip(&self.refs) {
            let mut x = 0.0;
            while x < b.width {
                let w = 4.0f32.min(b.width - x);
                r.fill_quad(Quad { bounds: Rectangle::new(Point::new(b.x + x, (b.y + y).round()), Size::new(w, 1.0)), border: Border::default(), ..Quad::default() }, c(*col));
                x += 7.0;
            }
        }
        if pts.is_empty() {
            return;
        }
        // The best-so-far step line: horizontal then vertical between points.
        let mut line = vec![];
        for (i, p) in pts.iter().enumerate() {
            let p = Point::new(b.x + p.x, b.y + p.y);
            if i > 0 {
                let prev: Point = *line.last().unwrap();
                line.push(Point::new(p.x, prev.y));
            }
            line.push(p);
        }
        super::draw_lines(r, Rectangle::new(Point::new(b.x - 2.0, b.y - 2.0), Size::new(b.width + 4.0, b.height + 4.0)), &[line.clone()], 1.5, self.style.px, c(self.color));
        let last = *line.last().unwrap();
        r.fill_quad(Quad { bounds: Rectangle::new(Point::new(last.x - 2.5, last.y - 2.5), Size::new(5.0, 5.0)), border: Border { radius: 1.0.into(), ..Border::default() }, ..Quad::default() }, c(self.color));
        let _ = Color::TRANSPARENT;
    }
}

impl<'a, M: 'a, T: 'a, R: renderer::Renderer + MeshRenderer + 'a> From<Spark> for Element<'a, M, T, R> {
    fn from(s: Spark) -> Self {
        Element::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits() {
        assert_eq!(hit_index(5, 0.0, 19.0, 15.0, 0.5), Some(0));
        assert_eq!(hit_index(5, 0.0, 19.0, 15.0, 19.5), Some(1));
        assert_eq!(hit_index(5, 0.0, 19.0, 15.0, 18.0), None, "in the gap");
        assert_eq!(hit_index(5, 0.0, 19.0, 15.0, 200.0), None);
        assert_eq!(hit_index(0, 0.0, 19.0, 15.0, 1.0), None);
        assert_eq!(hit_index(5, 10.0, 19.0, 15.0, 5.0), None);
    }

    #[test]
    fn spark_scales_up_is_better() {
        let (p, r) = spark_points(&[(0.0, 0.5), (1.0, 0.8)], &[0.9], 100.0, 20.0, false);
        assert!(p[1].y < p[0].y, "a higher score is higher on screen");
        assert!(r[0] < p[1].y, "the target above the best");
        let (p, _) = spark_points(&[(0.0, 5.0), (1.0, 3.0)], &[], 100.0, 20.0, true);
        assert!(p[1].y < p[0].y, "for a min metric a lower score is higher on screen");
        assert_eq!(spark_points(&[], &[1.0], 10.0, 10.0, false).0.len(), 0);
        let (p, _) = spark_points(&[(5.0, 1.0)], &[], 100.0, 20.0, false);
        assert_eq!(p[0].x, 50.0);
    }
}
