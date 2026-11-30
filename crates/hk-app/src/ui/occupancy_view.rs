//! Live occupancy on the Compute screen (docs/app-visual.md (d), M8): one lane per Claude slot,
//! Kaggle CPU and GPU session and Colab VM, over the last two hours with now at the right. A
//! hold is a bar labelled with its competition's two-letter monogram on a neutral fill (the
//! second competition hatched, real line geometry, never a status colour). Hover: the hold in
//! words. The history is built in the app from `since_rev` deltas (`crate::occupancy`).

use super::*;
use crate::data::RMsg;
use crate::occupancy::{History, Seg, WINDOW_S};
use hk_ui::viz::{self, monogram, VizStyle};
use iced::advanced::layout::{self as alayout, Layout as ALayout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self as atext, Renderer as _, Text};
use iced::advanced::widget::{tree as wtree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{alignment, mouse, Border, Color, Event, Length, Pixels, Point, Rectangle, Size};

const LABEL_W: f32 = 170.0;
const ROW_H: f32 = 20.0;
const HEAD_H: f32 = 22.0;

/// One drawn row: a resource heading, or a lane.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Head { label: String, waiting: Vec<String> },
    Lane { label: String, segs: Vec<Seg> },
}

/// The rows to draw (pure): every resource's heading then one lane per slot (cap, or more if
/// something holds a higher slot).
pub fn lines(h: &History) -> Vec<Line> {
    let mut out = vec![];
    for r in &h.last.resources {
        out.push(Line::Head { label: r.label.clone(), waiting: r.wanting.clone() });
        let top = h.lanes.keys().filter(|(k, _)| *k == r.kind).map(|(_, s)| s + 1).max().unwrap_or(0).max(r.cap);
        for slot in 0..top {
            let segs = h.lanes.get(&(r.kind.clone(), slot)).cloned().unwrap_or_default();
            out.push(Line::Lane { label: format!("{} {}", short(&r.kind), slot + 1), segs });
        }
    }
    out
}

fn short(kind: &str) -> &'static str {
    match kind {
        "claude" => "Claude",
        "kaggle_cpu" => "Kaggle CPU",
        "kaggle_gpu" => "Kaggle GPU",
        _ => "Colab VM",
    }
}

/// A hold in words (the hover line).
pub fn words(s: &Seg, now: f64) -> String {
    let who = if s.slug.is_empty() { "an older build's worker".to_string() } else { s.slug.clone() };
    let mut w = format!("{who} · {}", s.what);
    if let Some(e) = &s.exp {
        w.push_str(&format!(" · {e}"));
    }
    let end = s.end.unwrap_or(now);
    w.push_str(&format!(" · {}{}", crate::fmt::span((end - s.start).max(0.0) as i64), if s.end.is_none() { " so far" } else { "" }));
    w
}

pub struct Lanes {
    lines: Vec<Line>,
    comps: Vec<String>,
    tk: crate::theme::Tokens,
    vs: VizStyle,
    now: f64,
}

#[derive(Default)]
struct State {
    hover: Option<(usize, usize)>,
}

impl Lanes {
    fn row_top(&self, i: usize) -> f32 {
        self.lines[..i].iter().map(|l| if matches!(l, Line::Head { .. }) { HEAD_H } else { ROW_H }).sum::<f32>() + 18.0
    }
    fn height(&self) -> f32 {
        self.row_top(self.lines.len()) + 4.0
    }
    fn x(&self, b: Rectangle, t: f64) -> f32 {
        let w = b.width - LABEL_W - 8.0;
        b.x + LABEL_W + ((t - (self.now - WINDOW_S)) / WINDOW_S).clamp(0.0, 1.0) as f32 * w
    }
    fn hit(&self, b: Rectangle, p: Point) -> Option<(usize, usize)> {
        for (i, l) in self.lines.iter().enumerate() {
            let top = b.y + self.row_top(i);
            if let Line::Lane { segs, .. } = l {
                if p.y >= top && p.y < top + ROW_H {
                    return segs.iter().position(|s| p.x >= self.x(b, s.start) - 2.0 && p.x <= self.x(b, s.end.unwrap_or(self.now)) + 2.0).map(|j| (i, j));
                }
            }
        }
        None
    }
    fn text(&self, r: &mut iced::Renderer, s: String, at: Point, c: Color, align: atext::Alignment, clip: Rectangle) {
        let t = Text { content: s, bounds: Size::new(400.0, 16.0), size: Pixels(self.tk.label), line_height: atext::LineHeight::Relative(1.2), font: self.tk.ui, align_x: align, align_y: alignment::Vertical::Center, shaping: atext::Shaping::Advanced, wrapping: atext::Wrapping::None };
        r.fill_text(t, at, c, clip);
    }
}

impl Widget<Msg, iced::Theme, iced::Renderer> for Lanes {
    fn tag(&self) -> wtree::Tag {
        wtree::Tag::of::<State>()
    }
    fn state(&self) -> wtree::State {
        wtree::State::new(State::default())
    }
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height()))
    }
    fn layout(&mut self, _t: &mut Tree, _r: &iced::Renderer, limits: &alayout::Limits) -> alayout::Node {
        alayout::Node::new(limits.resolve(Length::Fill, Length::Fixed(self.height()), Size::ZERO))
    }
    fn update(&mut self, tree: &mut Tree, event: &Event, layout: ALayout<'_>, cursor: mouse::Cursor, _r: &iced::Renderer, _c: &mut dyn Clipboard, shell: &mut Shell<'_, Msg>, _v: &Rectangle) {
        if let Event::Mouse(mouse::Event::CursorMoved { .. } | mouse::Event::CursorLeft) = event {
            let b = layout.bounds();
            let st = tree.state.downcast_mut::<State>();
            let h = cursor.position_over(b).and_then(|p| self.hit(b, p));
            if h != st.hover {
                st.hover = h;
                let w = h.and_then(|(i, j)| match &self.lines[i] {
                    Line::Lane { label, segs } => segs.get(j).map(|s| format!("{label}: {}", words(s, self.now))),
                    _ => None,
                });
                shell.publish(Msg::R(RMsg::OccHover(w)));
                shell.request_redraw();
            }
        }
    }
    fn draw(&self, tree: &Tree, r: &mut iced::Renderer, _t: &iced::Theme, _s: &renderer::Style, layout: ALayout<'_>, _c: mouse::Cursor, _v: &Rectangle) {
        use iced::advanced::Renderer as _;
        let b = layout.bounds();
        let st = tree.state.downcast_ref::<State>();
        let tk = &self.tk;
        let vs = &self.vs;
        // Time ticks: two hours ago, one hour ago, now.
        for (t, l) in [(self.now - WINDOW_S, "−2 h"), (self.now - WINDOW_S / 2.0, "−1 h"), (self.now, "now")] {
            let x = self.x(b, t);
            self.text(r, l.into(), Point::new(x, b.y + 8.0), tk.muted, if l == "now" { atext::Alignment::Right } else { atext::Alignment::Center }, b);
            r.fill_quad(Quad { bounds: Rectangle::new(Point::new(x.round(), b.y + 16.0), Size::new(1.0, self.height() - 16.0)), border: Border::default(), ..Quad::default() }, tk.hairline);
        }
        let fill = Color { a: 0.55, ..tk.line_strong };
        let edge = tk.text2;
        for (i, l) in self.lines.iter().enumerate() {
            let top = b.y + self.row_top(i);
            match l {
                Line::Head { label, waiting } => {
                    let mut s = label.clone();
                    if !waiting.is_empty() {
                        s.push_str(&format!(" · waiting: {}", waiting.join(", ")));
                    }
                    self.text(r, s, Point::new(b.x, top + HEAD_H / 2.0 + 2.0), tk.text, atext::Alignment::Left, b);
                }
                Line::Lane { label, segs } => {
                    self.text(r, label.clone(), Point::new(b.x + 12.0, top + ROW_H / 2.0), tk.muted, atext::Alignment::Left, b);
                    // The lane's track.
                    r.fill_quad(Quad { bounds: Rectangle::new(Point::new(b.x + LABEL_W, top + ROW_H / 2.0), Size::new(b.width - LABEL_W - 8.0, 1.0)), border: Border::default(), ..Quad::default() }, tk.hairline);
                    for (j, s) in segs.iter().enumerate() {
                        let (x0, x1) = (self.x(b, s.start), self.x(b, s.end.unwrap_or(self.now)));
                        let w = (x1 - x0).max(3.0);
                        let rect = Rectangle::new(Point::new(x0.round(), top + 3.0), Size::new(w.round(), ROW_H - 6.0));
                        let hovered = st.hover == Some((i, j));
                        r.fill_quad(Quad { bounds: rect, border: Border { radius: 3.0.into(), width: 1.0, color: if hovered { tk.text } else { edge } }, ..Quad::default() }, fill);
                        let idx = self.comps.iter().position(|c| *c == s.slug).unwrap_or(0);
                        if viz::comp_hatched(idx) {
                            viz::hatch(r, Rectangle::new(Point::new(rect.x + 1.0, rect.y + 1.0), Size::new((rect.width - 2.0).max(0.0), rect.height - 2.0)), 4.0, vs.px, Color { a: 0.8, ..tk.text2 });
                        }
                        if w >= 22.0 {
                            let m = if s.slug.is_empty() { "?".to_string() } else { monogram(&s.slug) };
                            if viz::comp_hatched(idx) {
                                // A plain patch under the monogram so it reads over the hatching.
                                r.fill_quad(Quad { bounds: Rectangle::new(Point::new(rect.x + 2.0, rect.y + 2.0), Size::new(19.0, rect.height - 4.0)), border: Border { radius: 2.0.into(), ..Border::default() }, ..Quad::default() }, tk.raised);
                            }
                            let clip = rect;
                            self.text(r, m, Point::new(rect.x + 5.0, rect.y + rect.height / 2.0), tk.text, atext::Alignment::Left, clip);
                        }
                    }
                }
            }
        }
    }
}

impl<'a> From<Lanes> for El<'a> {
    fn from(l: Lanes) -> Self {
        iced::Element::new(l)
    }
}

/// The Compute section: the lanes, the key of monograms, and the hovered hold in words.
pub fn section_body(app: &App) -> El<'_> {
    let tk = &app.tk;
    let h = &app.r.occ;
    if h.last.resources.is_empty() {
        return small(tk, "Live occupancy: not read yet.").into();
    }
    let comps = h.comps();
    let lanes = Lanes { lines: lines(h), comps: comps.clone(), tk: *tk, vs: theme::viz_style(tk), now: app.now.timestamp() as f64 };
    let key = if comps.is_empty() {
        "Nothing is held right now.".to_string()
    } else {
        comps.iter().enumerate().map(|(i, c)| format!("{} {c}{}", monogram(c), if viz::comp_hatched(i) { " (hatched)" } else { "" })).collect::<Vec<_>>().join(" · ")
    };
    let foot = match &app.r.occ_hover {
        Some(w) => small(tk, w.clone()).color(tk.text),
        None => small(tk, key),
    };
    iced::widget::column![El::from(lanes), foot].spacing(6).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hk_proto::{OccHold, OccResource, Occupancy};

    #[test]
    fn lanes_and_words() {
        let mut h = History::default();
        let o = Occupancy { rev: "a".into(), unchanged: false, resources: vec![OccResource { kind: "claude".into(), label: "Claude slots".into(), cap: 3, holds: vec![OccHold { slot: 1, slug: "titanic".into(), what: "Claude worker".into(), ..Default::default() }], wanting: vec!["gq".into()] }] };
        h.apply(&o, 1000.0);
        let l = lines(&h);
        assert_eq!(l.len(), 4, "a heading and three lanes");
        assert_eq!(l[0], Line::Head { label: "Claude slots".into(), waiting: vec!["gq".into()] });
        if let Line::Lane { label, segs } = &l[2] {
            assert_eq!((label.as_str(), segs.len()), ("Claude 2", 1));
            assert_eq!(words(&segs[0], 1000.0 + 754.0), "titanic · Claude worker · 12m so far");
        } else {
            panic!("lane");
        }
    }
}
