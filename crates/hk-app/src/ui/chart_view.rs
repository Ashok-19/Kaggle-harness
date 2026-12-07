//! The CV vs LB chart widget: quads and text only (no chart library). The model, scales and
//! hit-testing are in [`crate::chart`].
//!
//! Hovering moves a crosshair and a tooltip without publishing anything (only a redraw);
//! clicking a point publishes `OpenExp` for its experiment.

use crate::app::Msg;
use crate::chart::{self, Data, Hit, Opts, Outcome, Scale};
use crate::data::RMsg;
use crate::theme::Tokens;
use hk_ui::viz::{Status, VizStyle};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self, Renderer as _, Text};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{
    alignment, mouse, Border, Color, Element, Event, Length, Pixels, Point, Rectangle, Size,
};

pub struct Chart<'a> {
    d: &'a Data,
    o: Opts,
    tk: Tokens,
    slug: String,
    now: f64,
    prec: &'a str,
    height: f32,
}

pub fn chart<'a>(
    d: &'a Data,
    o: Opts,
    tk: &Tokens,
    slug: &str,
    prec: &'a str,
    height: f32,
) -> Chart<'a> {
    Chart {
        d,
        o,
        tk: *tk,
        slug: slug.into(),
        now: chrono::Utc::now().timestamp_millis() as f64 / 1000.0,
        prec,
        height,
    }
}

#[derive(Default)]
struct State {
    cursor: Option<Point>,
}

pub fn rgb(c: [u8; 3]) -> Color {
    Color::from_rgb8(c[0], c[1], c[2])
}

fn quad(r: &mut iced::Renderer, b: Rectangle, c: Color, radius: f32, border: Option<(f32, Color)>) {
    use iced::advanced::Renderer as _;
    let (bw, bc) = border.unwrap_or((0.0, Color::TRANSPARENT));
    r.fill_quad(
        Quad {
            bounds: b,
            border: Border {
                radius: radius.into(),
                width: bw,
                color: bc,
            },
            ..Quad::default()
        },
        c,
    );
}

/// The app's status glyph for a chart outcome (docs/app-visual.md §1.1: one table everywhere).
pub fn status_of(o: Outcome) -> Status {
    match o {
        Outcome::Champion => Status::Promoted,
        Outcome::Scored => Status::NoGain,
        Outcome::Failed => Status::Failed,
    }
}

/// A marker of `o`'s glyph centred at (x, y), at least 10 px.
pub fn marker(r: &mut iced::Renderer, o: Outcome, x: f32, y: f32, vs: &VizStyle) {
    hk_ui::viz::glyph(r, status_of(o), Point::new(x, y), hk_ui::viz::GLYPH, vs);
}

/// The LB marker: the LB-probe glyph (a plus).
pub fn plus(r: &mut iced::Renderer, x: f32, y: f32, vs: &VizStyle) {
    hk_ui::viz::glyph(r, Status::Probe, Point::new(x, y), hk_ui::viz::GLYPH, vs);
}

fn label(
    r: &mut iced::Renderer,
    tk: &Tokens,
    s: String,
    p: Point,
    c: Color,
    ax: text::Alignment,
    ay: alignment::Vertical,
    clip: Rectangle,
) {
    let t = Text {
        content: s,
        bounds: Size::new(10_000.0, 20.0),
        size: Pixels(tk.label),
        line_height: text::LineHeight::Relative(1.2),
        font: tk.num_font,
        align_x: ax,
        align_y: ay,
        shaping: text::Shaping::Advanced,
        wrapping: text::Wrapping::None,
    };
    r.fill_text(t, p, c, clip);
}

impl Chart<'_> {
    pub fn plot_rect(b: Rectangle) -> (f32, f32, f32, f32) {
        (
            b.x + 58.0,
            b.y + 10.0,
            (b.width - 72.0).max(10.0),
            (b.height - 34.0).max(10.0),
        )
    }

    fn scale(&self, b: Rectangle) -> Scale {
        Scale::fit(self.d, &self.o, self.now, Self::plot_rect(b))
    }

    fn hit(&self, b: Rectangle, p: Point) -> Option<Hit> {
        let s = self.scale(b);
        chart::hit(self.d, &s, &self.o, p.x, p.y, 9.0)
    }
}

impl Widget<Msg, iced::Theme, iced::Renderer> for Chart<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height))
    }

    fn layout(
        &mut self,
        _t: &mut Tree,
        _r: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fixed(self.height), Size::ZERO))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _r: &iced::Renderer,
        _c: &mut dyn Clipboard,
        shell: &mut Shell<'_, Msg>,
        _v: &Rectangle,
    ) {
        let b = layout.bounds();
        let st = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. })
            | Event::Mouse(mouse::Event::CursorLeft) => {
                let p = cursor.position_over(b);
                if p != st.cursor {
                    st.cursor = p;
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = cursor.position_over(b) {
                    let exp = match self.hit(b, p) {
                        Some(Hit::Point(i)) => self.d.points.get(i).map(|x| x.exp.clone()),
                        Some(Hit::Lb(i)) => self.d.lb.get(i).map(|x| x.exp.clone()),
                        None => None,
                    };
                    if let Some(e) = exp {
                        shell.publish(Msg::R(RMsg::OpenExp(self.slug.clone(), e)));
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _t: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _v: &Rectangle,
        _r: &iced::Renderer,
    ) -> mouse::Interaction {
        match cursor.position_over(layout.bounds()) {
            Some(p) if self.hit(layout.bounds(), p).is_some() => mouse::Interaction::Pointer,
            Some(_) => mouse::Interaction::Crosshair,
            None => mouse::Interaction::default(),
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        r: &mut iced::Renderer,
        _t: &iced::Theme,
        _s: &renderer::Style,
        layout: Layout<'_>,
        _c: mouse::Cursor,
        _v: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;
        let st = tree.state.downcast_ref::<State>();
        let b = layout.bounds();
        let tk = &self.tk;
        let pal = chart::palette(tk.dark);
        let s = self.scale(b);
        let (px, py, pw, ph) = s.plot;
        let plot = Rectangle::new(Point::new(px, py), Size::new(pw, ph));
        r.with_layer(b, |r| {
            // Grid and value ticks.
            let yt = s.y_ticks(4);
            for v in &yt {
                let y = s.y(*v);
                if y < py - 0.5 || y > py + ph + 0.5 {
                    continue;
                }
                quad(
                    r,
                    Rectangle::new(Point::new(px, y.round()), Size::new(pw, tk.hair)),
                    tk.hairline,
                    0.0,
                    None,
                );
                label(
                    r,
                    tk,
                    chart::tick_label(*v, &yt),
                    Point::new(px - 6.0, y),
                    tk.muted,
                    text::Alignment::Right,
                    alignment::Vertical::Center,
                    b,
                );
            }
            let tt = s.t_ticks(6);
            let step = tt.windows(2).map(|w| w[1] - w[0]).next().unwrap_or(86400.0);
            for t in &tt {
                let x = s.x(*t);
                quad(
                    r,
                    Rectangle::new(Point::new(x.round(), py + ph), Size::new(1.0, 4.0)),
                    tk.hairline,
                    0.0,
                    None,
                );
                label(
                    r,
                    tk,
                    chart::time_label(*t, step),
                    Point::new(x, py + ph + 7.0),
                    tk.muted,
                    text::Alignment::Center,
                    alignment::Vertical::Top,
                    b,
                );
            }
            quad(
                r,
                Rectangle::new(Point::new(px, py + ph), Size::new(pw, tk.hair)),
                tk.hairline,
                0.0,
                None,
            );
            r.with_layer(plot, |r| {
                // Paused (and suspended) spans, shaded.
                let shade = |r: &mut iced::Renderer, spans: &[(f64, Option<f64>)], c: Color| {
                    for (a, z) in spans {
                        let (x0, x1) = (s.x(*a).max(px), s.x(z.unwrap_or(self.now)).min(px + pw));
                        if x1 > x0 {
                            quad(
                                r,
                                Rectangle::new(
                                    Point::new(x0, py),
                                    Size::new((x1 - x0).max(1.0), ph),
                                ),
                                c,
                                0.0,
                                None,
                            );
                        }
                    }
                };
                let pc = rgb(pal.paused);
                shade(r, &self.d.paused, Color { a: 0.13, ..pc });
                shade(r, &self.d.suspended, Color { a: 0.07, ..pc });
                // The public frontier over time: a dashed step line (each `frontier` refresh).
                // Without history, the current top-3 as a flat dashed line (below).
                let dash_h = |r: &mut iced::Renderer, x0: f32, x1: f32, y: f32, on: f32, off: f32, c: Color| {
                    let mut x = x0.max(px);
                    while x < x1.min(px + pw) {
                        quad(r, Rectangle::new(Point::new(x, y.round()), Size::new(on.min(x1 - x), 1.0)), c, 0.0, None);
                        x += on + off;
                    }
                };
                let fc = Color { a: 0.75, ..tk.muted };
                for (i, (t, v)) in self.d.frontier.iter().enumerate() {
                    let x0 = s.x(*t);
                    let x1 = self.d.frontier.get(i + 1).map(|n| s.x(n.0)).unwrap_or(px + pw);
                    if *v >= s.y0 && *v <= s.y1 {
                        dash_h(r, x0, x1, s.y(*v), 6.0, 4.0, fc);
                    }
                }
                for (t, v) in self.d.claims.iter() {
                    if *v >= s.y0 && *v <= s.y1 && s.contains_t(*t) {
                        quad(r, Rectangle::new(Point::new(s.x(*t) - 1.5, s.y(*v) - 1.5), Size::new(3.0, 3.0)), fc, 1.5, None);
                    }
                }
                // The target ("what we wanted"): a dotted line in the promoted colour.
                if let Some(tv) = self.d.target.filter(|v| *v >= s.y0 && *v <= s.y1) {
                    let vs = crate::theme::viz_style(tk);
                    dash_h(r, px, px + pw, s.y(tv), 2.0, 3.0, hk_ui::viz::c(vs.success));
                }
                if let Some(t3) = self.d.top3.filter(|v| self.d.frontier.is_empty() && *v >= s.y0 && *v <= s.y1) {
                    let y = s.y(t3).round();
                    let mut x = px;
                    while x < px + pw {
                        quad(
                            r,
                            Rectangle::new(Point::new(x, y), Size::new(6.0, 1.0)),
                            Color { a: 0.6, ..tk.muted },
                            0.0,
                            None,
                        );
                        x += 10.0;
                    }
                }
                // Plan / phase / champion markers: dashed verticals.
                let mc = rgb(pal.marker);
                for m in self.d.marks.iter().filter(|m| s.contains_t(m.t)) {
                    let x = s.x(m.t).round();
                    let mut y = py;
                    while y < py + ph {
                        quad(
                            r,
                            Rectangle::new(Point::new(x, y), Size::new(1.0, 4.0)),
                            Color { a: 0.75, ..mc },
                            0.0,
                            None,
                        );
                        y += 7.0;
                    }
                    // The marker's Lucide icon: flag for a plan change, milestone for a phase.
                    let icon = match m.kind.as_str() {
                        "plan" => crate::icons::Icon::Flag,
                        "phase" => crate::icons::Icon::Milestone,
                        _ => crate::icons::Icon::Circle,
                    };
                    let t = Text {
                        content: icon.char().to_string(),
                        bounds: Size::new(20.0, 14.0),
                        size: Pixels(12.0),
                        line_height: text::LineHeight::Absolute(Pixels(12.0)),
                        font: crate::icons::FONT,
                        align_x: text::Alignment::Left,
                        align_y: alignment::Vertical::Top,
                        shaping: text::Shaping::Basic,
                        wrapping: text::Wrapping::None,
                    };
                    r.fill_text(t, Point::new(x + 3.0, py + 1.0), mc, plot);
                }
                // CV→LB gap band: from each LB score to its CV.
                if self.o.lb && self.o.gap {
                    let gc = rgb(pal.gap);
                    for l in self.d.lb.iter().filter(|l| s.contains_t(l.t)) {
                        if let Some(cv) = l.cv {
                            let (a, z) = (s.y(cv), s.y(l.lb));
                            let x = s.x(l.t);
                            quad(
                                r,
                                Rectangle::new(
                                    Point::new(x - 4.0, a.min(z)),
                                    Size::new(8.0, (a - z).abs().max(1.0)),
                                ),
                                Color { a: 0.22, ..gc },
                                2.0,
                                None,
                            );
                        }
                    }
                }
                // Best-so-far step line.
                let bc = rgb(pal.best);
                let path = chart::step_path(self.d, &s, self.now);
                for w in path.windows(2) {
                    let (x0, y0, x1, y1) = (s.x(w[0].0), s.y(w[0].1), s.x(w[1].0), s.y(w[1].1));
                    if (y0 - y1).abs() < 0.01 {
                        quad(
                            r,
                            Rectangle::new(
                                Point::new(x0.min(x1), y0 - 1.0),
                                Size::new((x1 - x0).abs().max(1.0), 2.0),
                            ),
                            bc,
                            0.0,
                            None,
                        );
                    } else {
                        quad(
                            r,
                            Rectangle::new(
                                Point::new(x0 - 1.0, y0.min(y1)),
                                Size::new(2.0, (y1 - y0).abs()),
                            ),
                            bc,
                            0.0,
                            None,
                        );
                    }
                }
                // Scatter: failed first (bottom edge), then scored, then champions on top.
                let vs = crate::theme::viz_style(tk);
                for pass in [Outcome::Failed, Outcome::Scored, Outcome::Champion] {
                    for p in self
                        .d
                        .points
                        .iter()
                        .filter(|p| p.outcome == pass && s.contains_t(p.t))
                    {
                        let y = p.y.map(|v| s.y(v)).unwrap_or(s.floor_y());
                        marker(r, pass, s.x(p.t), y, &vs);
                    }
                }
                if self.o.lb {
                    for l in self.d.lb.iter().filter(|l| s.contains_t(l.t)) {
                        plus(r, s.x(l.t), s.y(l.lb), &vs);
                    }
                }
            });
            // Hover: crosshair and tooltip, in a later layer so the plot's points and lines
            // (drawn in the nested plot layer) never paint over the tooltip.
            r.with_layer(b, |r| {
                if let Some(c) = st.cursor.filter(|c| plot.contains(*c)) {
                    let hit = chart::hit(self.d, &s, &self.o, c.x, c.y, 9.0);
                    let (hx, hy, text_s) = match &hit {
                        Some(Hit::Point(i)) => {
                            let p = &self.d.points[*i];
                            let y = p.y.map(|v| s.y(v)).unwrap_or(s.floor_y());
                            let v =
                                p.y.map(|v| crate::fmt::score(v, self.prec))
                                    .unwrap_or_else(|| p.status.clone());
                            (
                                s.x(p.t),
                                y,
                                format!("{} · {} · {} · click to open", p.exp, v, p.outcome.label()),
                            )
                        }
                        Some(Hit::Lb(i)) => {
                            let l = &self.d.lb[*i];
                            let gap =
                                l.cv.map(|cv| {
                                    format!(
                                        " · CV {} · gap {}",
                                        crate::fmt::score(cv, self.prec),
                                        crate::fmt::signed(l.lb - cv, 4)
                                    )
                                })
                                .unwrap_or_default();
                            (
                                s.x(l.t),
                                s.y(l.lb),
                                format!("{} · LB {}{gap}", l.exp, crate::fmt::score(l.lb, self.prec)),
                            )
                        }
                        None => {
                            let (t, v) = s.inv(c.x, c.y);
                            let best = chart::best_at(self.d, t)
                                .map(|b| format!(" · best {}", crate::fmt::score(b, self.prec)))
                                .unwrap_or_default();
                            (
                                c.x,
                                c.y,
                                format!(
                                    "{} · {}{best}",
                                    chart::time_label(t, 0.0),
                                    crate::fmt::score(v, self.prec)
                                ),
                            )
                        }
                    };
                    let cc = Color {
                        a: 0.45,
                        ..tk.muted
                    };
                    quad(
                        r,
                        Rectangle::new(Point::new(hx.round(), py), Size::new(1.0, ph)),
                        cc,
                        0.0,
                        None,
                    );
                    quad(
                        r,
                        Rectangle::new(Point::new(px, hy.round()), Size::new(pw, tk.hair)),
                        cc,
                        0.0,
                        None,
                    );
                    let w = (text_s.chars().count() as f32 * tk.label * 0.6 + 20.0).min(pw);
                    let tx = if hx + 12.0 + w > px + pw {
                        hx - 12.0 - w
                    } else {
                        hx + 12.0
                    };
                    let ty = (hy - 34.0).max(py);
                    let tip = Rectangle::new(Point::new(tx, ty), Size::new(w, 26.0));
                    quad(r, tip, tk.popover, 8.0, Some((1.0, tk.popover_line)));
                    label(
                        r,
                        tk,
                        text_s,
                        Point::new(tx + 10.0, ty + 13.0),
                        tk.text,
                        text::Alignment::Left,
                        alignment::Vertical::Center,
                        tip,
                    );
                }
            });
        });
    }
}

impl<'a> From<Chart<'a>> for Element<'a, Msg> {
    fn from(c: Chart<'a>) -> Self {
        Element::new(c)
    }
}

/// A best-so-far sparkline (overview cards): `vals` in 0..1, None before the first score.
pub struct Spark {
    vals: Vec<Option<f32>>,
    color: Color,
    base: Color,
    w: f32,
    h: f32,
}

pub fn spark(vals: Vec<Option<f32>>, color: Color, base: Color, w: f32, h: f32) -> Spark {
    Spark {
        vals,
        color,
        base,
        w,
        h,
    }
}

impl Widget<Msg, iced::Theme, iced::Renderer> for Spark {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.w), Length::Fixed(self.h))
    }

    fn layout(
        &mut self,
        _t: &mut Tree,
        _r: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fixed(self.w), Length::Fixed(self.h), Size::ZERO))
    }

    fn draw(
        &self,
        _t: &Tree,
        r: &mut iced::Renderer,
        _th: &iced::Theme,
        _s: &renderer::Style,
        layout: Layout<'_>,
        _c: mouse::Cursor,
        _v: &Rectangle,
    ) {
        let b = layout.bounds();
        quad(
            r,
            Rectangle::new(
                Point::new(b.x, b.y + b.height - 1.0),
                Size::new(b.width, 1.0),
            ),
            self.base,
            0.0,
            None,
        );
        let n = self.vals.len().max(2);
        let dx = b.width / (n - 1) as f32;
        let yof = |v: f32| b.y + 2.0 + (1.0 - v) * (b.height - 4.0);
        let mut prev: Option<(f32, f32)> = None;
        for (i, v) in self.vals.iter().enumerate() {
            let Some(v) = v else { continue };
            let (x, y) = (b.x + i as f32 * dx, yof(*v));
            if let Some((x0, y0)) = prev {
                // Step: across, then up.
                quad(
                    r,
                    Rectangle::new(Point::new(x0, y0 - 0.75), Size::new((x - x0).max(1.0), 1.5)),
                    self.color,
                    0.0,
                    None,
                );
                if (y - y0).abs() > 0.5 {
                    quad(
                        r,
                        Rectangle::new(
                            Point::new(x - 0.75, y.min(y0)),
                            Size::new(1.5, (y - y0).abs()),
                        ),
                        self.color,
                        0.0,
                        None,
                    );
                }
            }
            prev = Some((x, y));
        }
        if let Some((x, y)) = prev {
            quad(
                r,
                Rectangle::new(Point::new(x - 2.5, y - 2.5), Size::new(5.0, 5.0)),
                self.color,
                2.5,
                None,
            );
        }
    }
}

impl From<Spark> for Element<'_, Msg> {
    fn from(s: Spark) -> Self {
        Element::new(s)
    }
}

/// The legend: each outcome's marker with its label (shape and colour).
pub struct Legend {
    tk: Tokens,
    lb: bool,
}

pub fn legend(tk: &Tokens, lb: bool) -> Legend {
    Legend { tk: *tk, lb }
}

impl Legend {
    /// One item's width: the mark, a gap and its label at the small size (it grows with the
    /// UI font size, so the items never run into each other at 150 %).
    fn advance(tk: &Tokens, s: &str) -> f32 {
        22.0 + s.chars().count() as f32 * tk.small * 0.62
    }

    fn labels(&self) -> Vec<&'static str> {
        let mut v = vec!["best CV", "promoted", "scored", "failed"];
        if self.lb {
            v.push("LB probe");
        }
        v.push("paused");
        v
    }

    fn width(&self) -> f32 {
        8.0 + self.labels().iter().map(|s| Legend::advance(&self.tk, s)).sum::<f32>()
    }

    fn height(&self) -> f32 {
        (self.tk.small + 6.0).max(18.0)
    }
}

impl Widget<Msg, iced::Theme, iced::Renderer> for Legend {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.width()), Length::Fixed(self.height()))
    }

    fn layout(
        &mut self,
        _t: &mut Tree,
        _r: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fixed(self.width()), Length::Fixed(self.height()), Size::ZERO))
    }

    fn draw(
        &self,
        _t: &Tree,
        r: &mut iced::Renderer,
        _th: &iced::Theme,
        _s: &renderer::Style,
        layout: Layout<'_>,
        _c: mouse::Cursor,
        _v: &Rectangle,
    ) {
        let b = layout.bounds();
        let tk = &self.tk;
        let pal = chart::palette(tk.dark);
        let vs = crate::theme::viz_style(tk);
        let cy = b.y + b.height / 2.0;
        let mut x = b.x + 8.0;
        let mut item =
            |r: &mut iced::Renderer, draw: &dyn Fn(&mut iced::Renderer, f32), s: &str| {
                draw(r, x);
                label(
                    r,
                    tk,
                    s.to_string(),
                    Point::new(x + 11.0, cy),
                    tk.muted,
                    text::Alignment::Left,
                    alignment::Vertical::Center,
                    b,
                );
                x += Legend::advance(tk, s);
            };
        let bc = rgb(pal.best);
        item(
            r,
            &|r, x| {
                quad(
                    r,
                    Rectangle::new(Point::new(x - 6.0, cy - 1.0), Size::new(12.0, 2.0)),
                    bc,
                    0.0,
                    None,
                )
            },
            "best CV",
        );
        item(
            r,
            &|r, x| marker(r, Outcome::Champion, x, cy, &vs),
            "promoted",
        );
        item(
            r,
            &|r, x| marker(r, Outcome::Scored, x, cy, &vs),
            "scored",
        );
        item(
            r,
            &|r, x| marker(r, Outcome::Failed, x, cy, &vs),
            "failed",
        );
        if self.lb {
            item(r, &|r, x| plus(r, x, cy, &vs), "LB probe");
        }
        let pc = rgb(pal.paused);
        item(
            r,
            &|r, x| {
                quad(
                    r,
                    Rectangle::new(Point::new(x - 6.0, cy - 6.0), Size::new(12.0, 12.0)),
                    Color { a: 0.25, ..pc },
                    2.0,
                    None,
                )
            },
            "paused",
        );
    }
}

impl From<Legend> for Element<'_, Msg> {
    fn from(l: Legend) -> Self {
        Element::new(l)
    }
}
