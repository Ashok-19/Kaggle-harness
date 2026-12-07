//! The trajectory tree (docs/app-visual.md (a), M6): the competition's goal at the top, a dotted
//! line straight down to "what we wanted", and every experiment branching off it as one row in
//! time order (an append-stable indented dendrogram, `crate::tree`). Families are labelled in
//! the left column and collapse to one row; pivots and debug rounds are small waypoints on an
//! experiment's incoming edge; each row ends in its outcome glyph. The champion's path is green.
//!
//! Hover: the row in words under the graph. Click: an experiment opens its detail; a family
//! row or label expands or collapses it. Wheel scrolls, drag pans, Ctrl+wheel zooms. Only the
//! rows in view are drawn; nothing animates (0 frames idle).

use super::*;
use crate::data::RMsg;
use crate::tree::{self, Layout, RowKind};
use hk_proto::ExpTree;
use hk_ui::viz::{self, Shape, Status, VizStyle};
use iced::advanced::layout::{self as alayout, Layout as ALayout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self as atext, Renderer as _, Text};
use iced::advanced::widget::{tree as wtree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::widget::column;
use iced::{alignment, mouse, Alignment, Border, Color, Event, Length, Pixels, Point, Rectangle, Size, Vector};
use std::sync::Arc;

const LABEL_W: f32 = 190.0;
const TOP: f32 = 12.0;

fn r(m: RMsg) -> Msg {
    Msg::R(m)
}

/// Row and column geometry at a zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub row_h: f32,
    pub indent: f32,
    pub trunk_x: f32,
    pub zoom: f32,
}

impl Geo {
    pub fn new(zoom: f32) -> Geo {
        Geo { row_h: (26.0 * zoom).round(), indent: (30.0 * zoom).round(), trunk_x: LABEL_W + 18.0, zoom }
    }
    /// A node's x (relative to the content's left).
    pub fn node_x(&self, depth: u32) -> f32 {
        self.trunk_x + (44.0 * self.zoom).round() + depth as f32 * self.indent
    }
    pub fn row_y(&self, i: usize) -> f32 {
        TOP + i as f32 * self.row_h + self.row_h / 2.0
    }
    /// The row at content y (pure).
    pub fn row_at(&self, y: f32, n: usize) -> Option<usize> {
        let i = ((y - TOP) / self.row_h).floor();
        (i >= 0.0 && (i as usize) < n).then_some(i as usize)
    }
    pub fn height(&self, n: usize) -> f32 {
        TOP * 2.0 + n as f32 * self.row_h
    }
}

/// Where waypoints sit on an incoming edge's horizontal run from `x0` to `x1` (pure): evenly,
/// at most `max` (the rest is in the hover text).
pub fn waypoint_xs(x0: f32, x1: f32, n: usize, max: usize) -> Vec<f32> {
    let n = n.min(max);
    if n == 0 || x1 - x0 < 10.0 {
        return vec![];
    }
    let step = (x1 - x0) / (n as f32 + 1.0);
    (1..=n).map(|i| x0 + step * i as f32).collect()
}

pub struct TreeView {
    t: Arc<ExpTree>,
    l: Layout,
    tk: crate::theme::Tokens,
    vs: VizStyle,
    geo: Geo,
    slug: String,
    prec: String,
}

#[derive(Default)]
struct State {
    offset: Vector,
    hover: Option<usize>,
    press: Option<Point>,
    start: Vector,
    moved: bool,
}

impl TreeView {
    fn content(&self) -> Size {
        Size::new(self.geo.node_x(self.l.max_depth) + 720.0, self.geo.height(self.l.rows.len()))
    }

    fn clamp(&self, o: Vector, b: Rectangle) -> Vector {
        let c = self.content();
        Vector::new(o.x.clamp(0.0, (c.width - b.width).max(0.0)), o.y.clamp(0.0, (c.height - b.height).max(0.0)))
    }

    /// The row's node position (content coordinates).
    fn node(&self, i: usize) -> Point {
        let row = &self.l.rows[i];
        let x = match row.kind {
            RowKind::Goal | RowKind::Wanted => self.geo.trunk_x,
            _ => self.geo.node_x(row.depth),
        };
        Point::new(x, self.geo.row_y(i))
    }

    /// The edges into rows `first..=last` (normal, champion path) and their waypoints, in screen
    /// coordinates (`to`). Pure geometry: the per-frame CPU work the bench measures.
    #[allow(clippy::type_complexity)]
    fn edges(&self, first: usize, last: usize, to: &dyn Fn(Point) -> Point) -> (Vec<Vec<Point>>, Vec<Vec<Point>>, Vec<(Point, [u8; 3])>) {
        let g = self.geo;
        let vs = &self.vs;
        let gx = g.trunk_x;
        let mut normal: Vec<Vec<Point>> = vec![];
        // The trunk stays dotted (goal to what we wanted, as in the reference); the champion's
        // path is green from where it leaves the trunk.
        let mut path: Vec<Vec<Point>> = vec![];
        // Edges into the rows in view (their parents may be above it).
        let radius = 6.0 * g.zoom;
        let mut waypoints: Vec<(Point, [u8; 3])> = vec![];
        for i in first..=last.min(self.l.rows.len().saturating_sub(1)) {
            let row = &self.l.rows[i];
            if matches!(row.kind, RowKind::Goal | RowKind::Wanted) {
                continue;
            }
            let me = self.node(i);
            let (sx, pts) = match row.parent_row {
                Some(pi) => {
                    let pp = self.node(pi);
                    (pp.x + radius, vec![to(Point::new(pp.x, pp.y + 6.0)), to(Point::new(pp.x, me.y - radius)), to(Point::new(pp.x + radius * 0.3, me.y - radius * 0.3)), to(Point::new(pp.x + radius, me.y)), to(Point::new(me.x - 7.0, me.y))])
                }
                None => (gx + radius, vec![to(Point::new(gx, me.y - radius)), to(Point::new(gx + radius * 0.3, me.y - radius * 0.3)), to(Point::new(gx + radius, me.y)), to(Point::new(me.x - 7.0, me.y))]),
            };
            let on = row.on_path && row.parent_row.map(|p| self.l.rows[p].on_path).unwrap_or(true);
            if on {
                path.push(pts)
            } else {
                normal.push(pts)
            }
            if let RowKind::Exp(ni) = row.kind {
                let wps = &self.t.nodes[ni].waypoints;
                for (k, x) in waypoint_xs(sx + 2.0, me.x - 12.0, wps.len(), 4).into_iter().enumerate() {
                    let col = match wps[k].kind.as_str() {
                        "refuted" => vs.violet,
                        "blocked" => vs.amber,
                        _ => vs.muted,
                    };
                    waypoints.push((to(Point::new(x, me.y)), col));
                }
            }
        }
        (normal, path, waypoints)
    }

    fn hover_key(&self, i: usize) -> Option<String> {
        match &self.l.rows.get(i)?.kind {
            RowKind::Exp(n) => Some(self.t.nodes[*n].exp.clone()),
            RowKind::Family { key, .. } => Some(format!("family:{key}")),
            _ => None,
        }
    }

    fn text(&self, r: &mut iced::Renderer, s: String, at: Point, size: f32, c: Color, font: iced::Font, clip: Rectangle) {
        let t = Text { content: s, bounds: Size::new(10_000.0, size * 1.6), size: Pixels(size), line_height: atext::LineHeight::Relative(1.3), font, align_x: atext::Alignment::Left, align_y: alignment::Vertical::Center, shaping: atext::Shaping::Advanced, wrapping: atext::Wrapping::None };
        r.fill_text(t, at, c, clip);
    }
}

impl Widget<Msg, iced::Theme, iced::Renderer> for TreeView {
    fn tag(&self) -> wtree::Tag {
        wtree::Tag::of::<State>()
    }
    fn state(&self) -> wtree::State {
        wtree::State::new(State::default())
    }
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }
    fn layout(&mut self, _t: &mut Tree, _r: &iced::Renderer, limits: &alayout::Limits) -> alayout::Node {
        alayout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn update(&mut self, tree: &mut Tree, event: &Event, layout: ALayout<'_>, cursor: mouse::Cursor, _r: &iced::Renderer, _c: &mut dyn Clipboard, shell: &mut Shell<'_, Msg>, _v: &Rectangle) {
        let b = layout.bounds();
        let st = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) | Event::Mouse(mouse::Event::CursorLeft) => {
                let p = cursor.position_over(b);
                if let (Some(start), Some(p)) = (st.press, p) {
                    let d = Vector::new(p.x - start.x, p.y - start.y);
                    if st.moved || d.x.abs() + d.y.abs() > 4.0 {
                        st.moved = true;
                        st.offset = self.clamp(Vector::new(st.start.x - d.x, st.start.y - d.y), b);
                        shell.request_redraw();
                        return;
                    }
                }
                let h = p.and_then(|p| self.geo.row_at(p.y - b.y + st.offset.y, self.l.rows.len()));
                if h != st.hover {
                    st.hover = h;
                    shell.publish(r(RMsg::TreeHover(self.slug.clone(), h.and_then(|i| self.hover_key(i)))));
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = cursor.position_over(b) {
                    st.press = Some(p);
                    st.start = st.offset;
                    st.moved = false;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let was = st.press.take();
                if was.is_some() && !st.moved {
                    if let Some(p) = cursor.position_over(b) {
                        if let Some(i) = self.geo.row_at(p.y - b.y + st.offset.y, self.l.rows.len()) {
                            let row = &self.l.rows[i];
                            let in_label = p.x - b.x + st.offset.x < LABEL_W;
                            let msg = match &row.kind {
                                RowKind::Family { key, .. } => Some(RMsg::TreeToggle(self.slug.clone(), key.clone(), true)),
                                RowKind::Exp(_) if in_label && row.family_first => Some(RMsg::TreeToggle(self.slug.clone(), row.family.clone(), false)),
                                RowKind::Exp(n) => Some(RMsg::OpenExp(self.slug.clone(), self.t.nodes[*n].exp.clone())),
                                _ => None,
                            };
                            if let Some(m) = msg {
                                shell.publish(r(m));
                                shell.capture_event();
                            }
                        }
                    }
                }
                st.moved = false;
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if cursor.position_over(b).is_none() {
                    return;
                }
                let (dx, dy) = match delta {
                    mouse::ScrollDelta::Lines { x, y } => (x * 40.0, y * 40.0),
                    mouse::ScrollDelta::Pixels { x, y } => (*x, *y),
                };
                if self.ctrl_held(shell) {
                    let z = (self.geo.zoom * if dy > 0.0 { 1.1 } else { 1.0 / 1.1 }).clamp(0.6, 2.0);
                    shell.publish(r(RMsg::TreeZoom(self.slug.clone(), z)));
                } else {
                    st.offset = self.clamp(Vector::new(st.offset.x - dx, st.offset.y - dy), b);
                    shell.request_redraw();
                }
                shell.capture_event();
            }
            Event::Keyboard(iced::keyboard::Event::ModifiersChanged(m)) => {
                CTRL.store(m.control(), std::sync::atomic::Ordering::Relaxed);
            }
            _ => {}
        }
    }

    fn mouse_interaction(&self, tree: &Tree, layout: ALayout<'_>, cursor: mouse::Cursor, _v: &Rectangle, _r: &iced::Renderer) -> mouse::Interaction {
        let st = tree.state.downcast_ref::<State>();
        if st.moved {
            return mouse::Interaction::Grabbing;
        }
        match (cursor.position_over(layout.bounds()), st.hover.and_then(|i| self.l.rows.get(i))) {
            (Some(_), Some(row)) if matches!(row.kind, RowKind::Exp(_) | RowKind::Family { .. }) => mouse::Interaction::Pointer,
            (Some(_), _) => mouse::Interaction::Grab,
            _ => mouse::Interaction::default(),
        }
    }

    fn draw(&self, tree: &Tree, r: &mut iced::Renderer, _t: &iced::Theme, _s: &renderer::Style, layout: ALayout<'_>, _c: mouse::Cursor, _v: &Rectangle) {
        use iced::advanced::Renderer as _;
        let b = layout.bounds();
        let st = tree.state.downcast_ref::<State>();
        let tk = &self.tk;
        let vs = &self.vs;
        let g = self.geo;
        let n = self.l.rows.len();
        if n == 0 {
            return;
        }
        let o = self.clamp(st.offset, b);
        let to = |p: Point| Point::new(b.x + p.x - o.x, b.y + p.y - o.y);
        let first = g.row_at(o.y, n).unwrap_or(0).saturating_sub(1);
        let last = g.row_at(o.y + b.height, n).unwrap_or(n - 1).min(n - 1);
        let muted = viz::c(vs.muted);
        let green = viz::c(vs.success);
        let edge = Color { a: 0.7, ..tk.line_strong };
        r.with_layer(b, |r| {
            // Hover band.
            if let Some(h) = st.hover.filter(|h| *h >= first && *h <= last) {
                let y = to(Point::new(0.0, g.row_y(h) - g.row_h / 2.0)).y;
                r.fill_quad(Quad { bounds: Rectangle::new(Point::new(b.x, y), Size::new(b.width, g.row_h)), border: Border::default(), ..Quad::default() }, viz::c(vs.band));
            }
            // The trunk: dotted from the goal to "what we wanted"; green down to the champion's
            // first path row.
            let (gx, gy0, gy1) = (g.trunk_x, g.row_y(0), g.row_y(n - 1));
            let mut y = gy0.max(o.y - 4.0);
            while y < gy1.min(o.y + b.height + 4.0) {
                let p = to(Point::new(gx - 0.75, y));
                r.fill_quad(Quad { bounds: Rectangle::new(p, Size::new(1.5, 2.0)), border: Border::default(), ..Quad::default() }, muted);
                y += 5.0;
            }
            let (normal, path, waypoints) = self.edges(first, last, &to);
            viz::draw_lines(r, b, &normal, 1.25, vs.px, edge);
            viz::draw_lines(r, b, &path, 2.0, vs.px, green);
            for (p, col) in waypoints {
                r.fill_quad(Quad { bounds: Rectangle::new(Point::new((p.x - 3.5).round(), (p.y - 3.5).round()), Size::new(7.0, 7.0)), border: Border { radius: 1.0.into(), width: 1.25, color: viz::c(col) }, ..Quad::default() }, tk.bg);
            }
        });
        // Nodes and text above the edges.
        r.with_layer(b, |r| {
            let ts = tk.small * g.zoom.clamp(0.85, 1.3);
            for i in first..=last {
                let row = &self.l.rows[i];
                let me = self.node(i);
                let p = to(me);
                // The family label on its first row.
                if row.family_first && !row.family.is_empty() {
                    let collapsed = self.l.collapsed.contains(&row.family);
                    let lab = format!("{} {}", if collapsed { "▸" } else { "▾" }, tree::family_name(&row.family));
                    let clip = Rectangle::new(Point::new(b.x, p.y - g.row_h / 2.0), Size::new((LABEL_W - 10.0 - o.x).max(0.0), g.row_h));
                    self.text(r, lab, Point::new(b.x + 8.0 - o.x, p.y), ts, tk.text2, tk.ui, clip);
                }
                let tx = p.x + 14.0 * g.zoom.max(0.8);
                match &row.kind {
                    RowKind::Goal => {
                        let w = 18.0;
                        r.fill_quad(Quad { bounds: Rectangle::new(Point::new(p.x - w / 2.0, p.y - 7.0), Size::new(w, 14.0)), border: Border { radius: 4.0.into(), width: 1.0, color: tk.line_strong }, ..Quad::default() }, tk.raised);
                        let goal = if self.t.goal.is_empty() { "the competition's goal".to_string() } else { self.t.goal.clone() };
                        self.text(r, format!("Goal: {goal}"), Point::new(tx, p.y), ts, tk.text, tk.ui, b);
                    }
                    RowKind::Wanted => {
                        viz::glyph(r, Status::Promoted, p, viz::HUB, vs);
                        let what = match self.t.target {
                            Some(t) => format!("What we wanted: {} {}", self.t.metric, crate::fmt::score(t, &self.prec)),
                            None if !self.t.goal.is_empty() => format!("What we wanted: {}", self.t.goal),
                            None => "What we wanted".to_string(),
                        };
                        self.text(r, what, Point::new(tx + 4.0, p.y), ts, green, tk.ui, b);
                    }
                    RowKind::Exp(ni) => {
                        let nd = &self.t.nodes[*ni];
                        let s = crate::ui::overview::status_of(&nd.outcome);
                        viz::glyph(r, s, p, viz::GLYPH, vs);
                        let fg = if row.on_path { green } else { tk.text };
                        self.text(r, nd.exp.clone(), Point::new(tx, p.y), ts, fg, tk.num_font, b);
                        self.text(r, s.word().to_string(), Point::new(tx + 62.0, p.y), ts, tk.text2, tk.ui, b);
                        if let Some(h) = nd.holdout {
                            self.text(r, crate::fmt::score(h, &self.prec), Point::new(tx + 140.0, p.y), ts, tk.text2, tk.num_font, b);
                        }
                        let idea_x = tx + 210.0;
                        let clip = Rectangle::new(Point::new(idea_x, p.y - g.row_h / 2.0), Size::new((b.x + b.width - idea_x - 8.0).max(0.0), g.row_h));
                        self.text(r, nd.idea.clone(), Point::new(idea_x, p.y), ts, tk.muted, tk.ui, clip);
                    }
                    RowKind::Family { count, outcomes, .. } => {
                        // A stack: two offset hollow squares.
                        viz::draw_shape(r, Shape::HollowSquare, muted, Point::new(p.x + 3.0, p.y - 3.0), viz::GLYPH, vs);
                        viz::draw_shape(r, Shape::HollowSquare, tk.text2, p, viz::GLYPH, vs);
                        self.text(r, format!("{count} {}, collapsed", if *count == 1 { "run" } else { "runs" }), Point::new(tx, p.y), ts, tk.text2, tk.ui, b);
                        let mut x = tx + 120.0;
                        for oc in outcomes.iter().rev().take(24).rev() {
                            viz::glyph(r, crate::ui::overview::status_of(oc), Point::new(x, p.y), viz::GLYPH, vs);
                            x += 15.0;
                        }
                    }
                }
            }
            // The hovered node's ring, above everything.
            if let Some(h) = st.hover.filter(|h| *h >= first && *h <= last && matches!(self.l.rows[*h].kind, RowKind::Exp(_))) {
                viz::ring(r, to(self.node(h)), viz::GLYPH, tk.text);
            }
        });
    }
}

static CTRL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl TreeView {
    fn ctrl_held(&self, _s: &Shell<'_, Msg>) -> bool {
        CTRL.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl<'a> From<TreeView> for El<'a> {
    fn from(t: TreeView) -> Self {
        iced::Element::new(t)
    }
}

/// The legend: every outcome glyph with its word, and the two lines.
fn legend<'a>(app: &'a App) -> El<'a> {
    let tk = &app.tk;
    let vs = theme::viz_style(tk);
    let mut row_ = row![].spacing(12).align_y(Alignment::Center);
    for s in [Status::Promoted, Status::Banked, Status::NoGain, Status::Refuted, Status::Blocked, Status::Failed, Status::Polish, Status::Running] {
        row_ = row_.push(row![viz::strip::marks(vec![(s.shape(), vs.rgb(s))], vs), small(tk, s.word())].spacing(2).align_y(Alignment::Center));
    }
    row_ = row_.push(small(tk, "··· goal to what we wanted").color(tk.muted));
    row_ = row_.push(small(tk, "— champion path").color(viz::c(vs.success)));
    row_ = row_.push(small(tk, "▫ pivot / debug round").color(tk.muted));
    row_.wrap().into()
}

/// The same tree as text: one line per experiment (Table view).
fn table<'a>(app: &'a App, t: &ExpTree) -> El<'a> {
    let tk = &app.tk;
    let prec = app.settings.data.score_precision.as_str();
    let h = |s: &'static str, w: f32| label(tk, s).width(w);
    let mut col = column![row![h("Exp", 64.0), h("When", 110.0), h("Family", 200.0), h("From", 64.0), h("Outcome", 90.0), h("Holdout", 80.0), h("Waypoints", 90.0), label(tk, "Idea")].spacing(8)].spacing(4);
    for n in &t.nodes {
        let wp = n.waypoints.len();
        col = col.push(
            row![
                num(tk, n.exp.clone()).width(64),
                small(tk, crate::ledger::short_time(&n.ts, app.now)).width(110),
                small(tk, tree::family_name(&n.family)).width(200),
                small(tk, n.parent.clone().unwrap_or_else(|| "—".into())).width(64),
                small(tk, crate::ui::overview::status_of(&n.outcome).word()).color(tk.text).width(90),
                num(tk, n.holdout.map(|v| crate::fmt::score(v, prec)).unwrap_or_else(|| "—".into())).width(80),
                small(tk, if wp == 0 { "—".to_string() } else { wp.to_string() }).width(90),
                container(small(tk, n.idea.clone())).clip(true),
            ]
            .spacing(8),
        );
    }
    scroll(tk, col).height(Length::Fill).into()
}

pub fn pane<'a>(app: &'a App, slug: &str) -> El<'a> {
    let tk = &app.tk;
    let Some(t) = app.r.tree(slug).cloned() else {
        return super::ledger_view::status_line(tk, app.r.status(&crate::data::Key::Tree(slug.into())), "the trajectory tree").unwrap_or_else(|| small(tk, "Reading the trajectory tree…").into());
    };
    let ui = app.r.tree_ui.get(slug).cloned().unwrap_or_default();
    let l = tree::layout(&t, &ui.user, tree::AUTO_COLLAPSE);
    let summary = tree::summary(&t, &l);
    let s = slug.to_string();
    let toggle = super::shell::segmented(tk, vec![("Graph".into(), !ui.table, Some(r(RMsg::TreeTable(s.clone(), false)))), ("Table".into(), ui.table, Some(r(RMsg::TreeTable(s.clone(), true))))]);
    let zoom = row![
        icon_btn(tk, Icon::Minus, "Zoom out · Ctrl+wheel".into(), Some(r(RMsg::TreeZoom(s.clone(), ui.zoom / 1.2))), false),
        num(tk, format!("{:.0}%", ui.zoom * 100.0)).size(tk.small).color(tk.muted),
        icon_btn(tk, Icon::Plus, "Zoom in · Ctrl+wheel".into(), Some(r(RMsg::TreeZoom(s.clone(), ui.zoom * 1.2))), false),
    ]
    .spacing(4)
    .align_y(Alignment::Center);
    let head = row![section(tk, "Trajectories").size(tk.size), small(tk, summary), spacer(), zoom, toggle].spacing(10).align_y(Alignment::Center);
    let prec = app.settings.data.score_precision.clone();
    let hover = ui.hover.as_deref().and_then(|h| match h.strip_prefix("family:") {
        Some(k) => {
            let f = t.families.iter().find(|f| f.key == k);
            let n = t.nodes.iter().filter(|n| n.family == k).count();
            Some(format!("{} · {n} runs{} · click to {}", tree::family_name(k), f.map(|f| format!(" · {} informative · {} promoted{}", f.informative, f.promotions, if f.dead { " · dead family" } else { "" })).unwrap_or_default(), if l.collapsed.contains(k) { "expand" } else { "collapse" }))
        }
        None => t.nodes.iter().find(|n| n.exp == h).map(|n| tree::describe(n, &prec)),
    });
    // Below the graph: the hover line and the legend differ in height, and above the graph
    // the swap moved the graph under the pointer (hover flicker). One line, clipped.
    let foot: El<'a> = match hover {
        Some(h) => container(meta(tk, h).color(tk.text)).width(Length::Fill).clip(true).into(),
        None => legend(app),
    };
    let body: El<'a> = if ui.table {
        table(app, &t)
    } else if t.nodes.is_empty() {
        empty_state(tk, Icon::GitBranch, "No experiments yet: the tree grows from the goal as they run.", None)
    } else {
        TreeView { t: t.clone(), l, tk: *tk, vs: theme::viz_style(tk), geo: Geo::new(ui.zoom), slug: s, prec }.into()
    };
    // Panes scroll their content, so the graph gets a fixed viewport (it pans inside itself).
    let h = (app.size.height - 230.0).max(360.0);
    column![head, container(body).height(h).width(Length::Fill), foot].spacing(8).padding([8, 16]).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry() {
        let g = Geo::new(1.0);
        assert_eq!(g.row_at(TOP + 0.5, 10), Some(0));
        assert_eq!(g.row_at(TOP + g.row_h * 3.5, 10), Some(3));
        assert_eq!(g.row_at(TOP - 1.0, 10), None);
        assert_eq!(g.row_at(TOP + g.row_h * 10.0 + 1.0, 10), None);
        assert!(g.node_x(2) - g.node_x(1) == g.indent);
        assert!(Geo::new(2.0).row_h > g.row_h);
        assert_eq!(waypoint_xs(0.0, 100.0, 3, 4), vec![25.0, 50.0, 75.0]);
        assert_eq!(waypoint_xs(0.0, 100.0, 9, 4).len(), 4, "at most four drawn");
        assert!(waypoint_xs(0.0, 5.0, 2, 4).is_empty());
    }

    /// The frame bench: 150 experiments, all expanded, every row in view (the worst frame): the
    /// edge geometry plus the feathered meshes the renderer gets, well inside a 6.9 ms frame.
    #[test]
    fn frame_bench_150() {
        let t = Arc::new(crate::tree::tests::synthetic(150, 9));
        let l = tree::layout(&t, &(0..9).map(|f| (format!("fam {f}"), true)).collect(), tree::AUTO_COLLAPSE);
        assert_eq!(l.rows.len(), 152, "all 150 rows expanded");
        let v = TreeView { t: t.clone(), l, tk: crate::theme::Tokens::dark(), vs: VizStyle::new(true), geo: Geo::new(1.0), slug: "t".into(), prec: "auto".into() };
        let id = |p: Point| p;
        let runs = 50;
        let t0 = std::time::Instant::now();
        let mut verts = 0;
        for _ in 0..runs {
            let (normal, path, wps) = v.edges(0, v.l.rows.len() - 1, &id);
            for line in normal.iter().chain(&path) {
                verts += hk_ui::motion::stroke_mesh(line, 1.25, 1.0, Color::WHITE).vertices.len();
            }
            std::hint::black_box(wps);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / runs as f64;
        println!("tree frame geometry: 150 experiments in {ms:.3} ms ({} vertices)", verts / runs);
        assert!(ms < 6.9, "{ms:.2} ms per frame (debug build)");
    }
}
