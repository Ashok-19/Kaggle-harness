//! The virtual ledger table: one widget that draws only the rows in view.
//!
//! Like `hk_ui::TranscriptView`, scrolling (wheel, scrollbar drag, keys) and hovering are
//! handled inside the widget and only redraw: no message is published, so iced does not rebuild
//! the view or run layout while scrolling a 10k-row ledger. Messages go out for what changes
//! state: a header click (sort), a column resize (on release), a row click (select, again to
//! open), Ctrl+C on the selected row (copy as TSV).

use crate::app::Msg;
use crate::data::RMsg;
use crate::ledger::{self, Kind, Table, View};
use crate::theme::Tokens;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::text::{self, Renderer as _, Text};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::Renderer as _;
use iced::advanced::{Clipboard, Shell};
use iced::keyboard::{self, key::Named, Key};
use iced::{
    alignment, mouse, Border, Color, Element, Event, Length, Pixels, Point, Rectangle, Size,
};

pub const ROW_H: f32 = 30.0;
pub const HEAD_H: f32 = 32.0;
const PAD: f32 = 8.0;
const BAR: f32 = 10.0;

pub struct LedgerTable<'a> {
    table: &'a Table,
    view: &'a View,
    vis: &'a [u32],
    selected: Option<&'a str>,
    tk: Tokens,
    prec: &'a str,
    now: chrono::DateTime<chrono::Utc>,
    /// Bench: scroll by itself (HK_BENCH=scroll).
    autoscroll: bool,
}

pub fn ledger_table<'a>(
    table: &'a Table,
    view: &'a View,
    vis: &'a [u32],
    selected: Option<&'a str>,
    tk: &Tokens,
    prec: &'a str,
    now: chrono::DateTime<chrono::Utc>,
) -> LedgerTable<'a> {
    LedgerTable {
        table,
        view,
        vis,
        selected,
        tk: *tk,
        prec,
        now,
        autoscroll: false,
    }
}

impl LedgerTable<'_> {
    pub fn autoscroll(mut self, on: bool) -> Self {
        self.autoscroll = on;
        self
    }
}

#[derive(Default)]
struct State {
    y: f32,
    x: f32,
    hover: Option<usize>,
    /// (column index, cursor x at press, width at press, current width)
    resize: Option<(usize, f32, f32, f32)>,
    /// Scrollbar drag: cursor y at press, offset at press.
    bar: Option<(f32, f32)>,
    focused: bool,
    /// Bench autoscroll direction.
    dir: f32,
    rows_seen: usize,
}

fn quad(r: &mut impl iced::advanced::Renderer, b: Rectangle, c: Color, radius: f32) {
    r.fill_quad(
        Quad {
            bounds: b,
            border: Border {
                radius: radius.into(),
                ..Border::default()
            },
            ..Quad::default()
        },
        c,
    );
}

impl LedgerTable<'_> {
    fn content_h(&self) -> f32 {
        self.vis.len() as f32 * ROW_H
    }

    fn max_y(&self, b: Rectangle) -> f32 {
        (self.content_h() - (b.height - HEAD_H)).max(0.0)
    }

    fn max_x(&self, b: Rectangle) -> f32 {
        (self.view.total_width() + 2.0 * PAD - (b.width - BAR)).max(0.0)
    }

    fn bar_rects(&self, b: Rectangle, y: f32) -> Option<(Rectangle, Rectangle)> {
        let body_h = b.height - HEAD_H;
        let ch = self.content_h();
        if ch <= body_h + 0.5 {
            return None;
        }
        let rail = Rectangle::new(
            Point::new(b.x + b.width - BAR, b.y + HEAD_H),
            Size::new(BAR, body_h),
        );
        let th = (body_h * body_h / ch).max(28.0);
        let ty = rail.y + (body_h - th) * (y / self.max_y(b).max(1.0)).clamp(0.0, 1.0);
        Some((
            rail,
            Rectangle::new(Point::new(rail.x + 2.0, ty), Size::new(BAR - 4.0, th)),
        ))
    }

    fn row_at(&self, b: Rectangle, st: &State, p: Point) -> Option<usize> {
        if p.y < b.y + HEAD_H || p.y > b.y + b.height || p.x > b.x + b.width - BAR {
            return None;
        }
        let i = ((p.y - b.y - HEAD_H + st.y) / ROW_H).floor() as usize;
        (i < self.vis.len()).then_some(i)
    }

    fn exp_at(&self, i: usize) -> Option<&str> {
        self.vis
            .get(i)
            .map(|r| self.table.rows[*r as usize].exp.as_str())
    }
}

impl Widget<Msg, iced::Theme, iced::Renderer> for LedgerTable<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            dir: 1.0,
            ..State::default()
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _t: &mut Tree,
        _r: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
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
        // A different number of rows (filter, new data): keep the offset in range.
        if st.rows_seen != self.vis.len() {
            st.rows_seen = self.vis.len();
            st.y = st.y.min(self.max_y(b));
        }
        match event {
            Event::Window(iced::window::Event::RedrawRequested(_)) if self.autoscroll => {
                let max = self.max_y(b);
                st.y += st.dir * 23.0;
                if st.y >= max || st.y <= 0.0 {
                    st.dir = -st.dir;
                    st.y = st.y.clamp(0.0, max);
                }
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(b) => {
                let (dx, dy) = match delta {
                    mouse::ScrollDelta::Lines { x, y } => (-x * 3.0 * ROW_H, -y * 3.0 * ROW_H),
                    mouse::ScrollDelta::Pixels { x, y } => (-x, -y),
                };
                let (ox, oy) = (st.x, st.y);
                st.y = (st.y + dy).clamp(0.0, self.max_y(b));
                st.x = (st.x + dx).clamp(0.0, self.max_x(b));
                if (ox, oy) != (st.x, st.y) {
                    // The hovered row moves under a still cursor.
                    st.hover = cursor.position().and_then(|p| self.row_at(b, st, p));
                    shell.request_redraw();
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some((ci, x0, w0, _)) = st.resize {
                    let w = (w0 + position.x - x0).clamp(ledger::MIN_WIDTH, ledger::MAX_WIDTH);
                    st.resize = Some((ci, x0, w0, w));
                    shell.request_redraw();
                    return;
                }
                if let Some((py0, y0)) = st.bar {
                    let body_h = b.height - HEAD_H;
                    let ch = self.content_h();
                    let th = (body_h * body_h / ch.max(1.0)).max(28.0);
                    let per = self.max_y(b) / (body_h - th).max(1.0);
                    st.y = (y0 + (position.y - py0) * per).clamp(0.0, self.max_y(b));
                    shell.request_redraw();
                    return;
                }
                let h = if cursor.is_over(b) {
                    self.row_at(b, st, *position)
                } else {
                    None
                };
                if h != st.hover {
                    st.hover = h;
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                if st.hover.take().is_some() {
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(p) = cursor.position_over(b) else {
                    st.focused = false;
                    return;
                };
                st.focused = true;
                if let Some((rail, thumb)) = self.bar_rects(b, st.y) {
                    if rail.contains(p) {
                        if !thumb.contains(p) {
                            // Jump so the thumb centres on the click.
                            let f = ((p.y - rail.y) / rail.height).clamp(0.0, 1.0);
                            st.y = f * self.max_y(b);
                        }
                        st.bar = Some((p.y, st.y));
                        shell.request_redraw();
                        shell.capture_event();
                        return;
                    }
                }
                if p.y < b.y + HEAD_H {
                    let x = p.x - b.x - PAD + st.x;
                    if let Some((ci, edge)) = self.view.hit_col(x) {
                        let key = &self.view.columns[ci];
                        if edge {
                            let w = self.view.width(key);
                            st.resize = Some((ci, p.x, w, w));
                        } else {
                            shell.publish(Msg::R(RMsg::Sort(key.clone())));
                        }
                        shell.capture_event();
                    }
                    return;
                }
                if let Some(i) = self.row_at(b, st, p) {
                    if let Some(e) = self.exp_at(i) {
                        shell.publish(Msg::R(RMsg::Select(e.to_string())));
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some((ci, _, w0, w)) = st.resize.take() {
                    if (w - w0).abs() >= 1.0 {
                        if let Some(k) = self.view.columns.get(ci) {
                            shell.publish(Msg::R(RMsg::ColResize(k.clone(), w)));
                        }
                    }
                    shell.request_redraw();
                }
                if st.bar.take().is_some() {
                    shell.request_redraw();
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) if st.focused => {
                let page = ((b.height - HEAD_H) / ROW_H).floor().max(1.0) * ROW_H;
                let dy = match key.as_ref() {
                    Key::Named(Named::PageDown) => page,
                    Key::Named(Named::PageUp) => -page,
                    Key::Named(Named::Home) if modifiers.control() => -f32::INFINITY,
                    Key::Named(Named::End) if modifiers.control() => f32::INFINITY,
                    Key::Character(c) if modifiers.control() && c.eq_ignore_ascii_case("c") => {
                        if let Some(e) = self.selected {
                            shell.publish(Msg::R(RMsg::CopyRow(e.to_string())));
                            shell.capture_event();
                        }
                        return;
                    }
                    _ => return,
                };
                st.y = (st.y + dy).clamp(0.0, self.max_y(b));
                shell.request_redraw();
                shell.capture_event();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _v: &Rectangle,
        _r: &iced::Renderer,
    ) -> mouse::Interaction {
        let st = tree.state.downcast_ref::<State>();
        let b = layout.bounds();
        if st.resize.is_some() {
            return mouse::Interaction::ResizingHorizontally;
        }
        let Some(p) = cursor.position_over(b) else {
            return mouse::Interaction::default();
        };
        if p.y < b.y + HEAD_H {
            return match self.view.hit_col(p.x - b.x - PAD + st.x) {
                Some((_, true)) => mouse::Interaction::ResizingHorizontally,
                Some(_) => mouse::Interaction::Pointer,
                None => mouse::Interaction::default(),
            };
        }
        if self.row_at(b, st, p).is_some() {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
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
        let st = tree.state.downcast_ref::<State>();
        let b = layout.bounds();
        let tk = &self.tk;
        let y = st.y.min(self.max_y(b));
        let x0 = b.x + PAD - st.x.min(self.max_x(b));
        // Widths, with a live resize applied.
        let widths: Vec<f32> = self
            .view
            .columns
            .iter()
            .enumerate()
            .map(|(i, k)| match st.resize {
                Some((ci, _, _, w)) if ci == i => w,
                _ => self.view.width(k),
            })
            .collect();
        let kinds: Vec<Kind> = self
            .view
            .columns
            .iter()
            .map(|k| ledger::col(k).map(|c| c.kind).unwrap_or(Kind::Text))
            .collect();
        let size = Pixels(tk.small);
        let cell = |content: String, font: iced::Font, _w: f32, right: bool| Text {
            content,
            // Cached text ignores `wrapping` and wraps at the bounds: give it room, clip instead.
            bounds: Size::new(10_000.0, ROW_H),
            size,
            line_height: text::LineHeight::Relative(1.3),
            font,
            align_x: if right {
                text::Alignment::Right
            } else {
                text::Alignment::Left
            },
            align_y: alignment::Vertical::Center,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::None,
        };
        r.with_layer(b, |r| {
            let body = Rectangle::new(
                Point::new(b.x, b.y + HEAD_H),
                Size::new(b.width - BAR, b.height - HEAD_H),
            );
            // Rows in view.
            let first = (y / ROW_H).floor() as usize;
            let n = ((body.height / ROW_H).ceil() as usize + 1)
                .min(self.vis.len().saturating_sub(first));
            let champ = self.table.champion.as_ref().map(|c| c.exp.as_str());
            // Rows in their own layer, clipped to the body: iced draws a layer's text after its
            // quads, so the header must be a later layer to cover rows scrolled under it.
            r.with_layer(body, |r| {
                for k in 0..n {
                    let i = first + k;
                    let row = &self.table.rows[self.vis[i] as usize];
                    let ry = body.y + i as f32 * ROW_H - y;
                    let rect = Rectangle::new(Point::new(body.x, ry), Size::new(body.width, ROW_H));
                    let sel = self.selected == Some(row.exp.as_str());
                    // Hover and selected fills, hairline rules, no zebra stripes.
                    if sel {
                        quad(r, rect, tk.selected, 0.0);
                    } else if st.hover == Some(i) {
                        quad(r, rect, tk.hover, 0.0);
                    }
                    quad(
                        r,
                        Rectangle::new(Point::new(body.x, ry + ROW_H - 1.0), Size::new(body.width, 1.0)),
                        tk.hairline,
                        0.0,
                    );
                    let failed = ledger::is_failed(row);
                    let mut cx = x0;
                    for (ci, key) in self.view.columns.iter().enumerate() {
                        let w = widths[ci];
                        if cx + w >= body.x && cx <= body.x + body.width {
                            let s = self.table.cell(row, key, self.prec, self.now);
                            let right = kinds[ci] == Kind::Num;
                            let mut color = if failed && key != "exp" {
                                tk.muted
                            } else {
                                tk.text
                            };
                            let mut font = tk.num_font;
                            let is_champ = champ == Some(row.exp.as_str());
                            match key.as_str() {
                                "delta" => {
                                    // Signed: better in success colour, otherwise secondary.
                                    let up = s.starts_with('+');
                                    let down = s.starts_with('\u{2212}');
                                    let better = if self.table.direction == "min" { down } else { up };
                                    color = if better {
                                        tk.good
                                    } else if up || down {
                                        tk.text2
                                    } else {
                                        tk.muted
                                    };
                                }
                                "status" if failed => color = tk.red,
                                "status" if row.status.as_deref() == Some("running") => color = tk.accent,
                                "idea" | "notes" | "failure" | "family" => font = tk.ui,
                                "audit" if ledger::is_flagged(row) => color = tk.warn,
                                _ => {}
                            }
                            if key == "exp" && is_champ {
                                // The champion: a muted crown after the id.
                                let w_id = s.chars().count() as f32 * tk.small * 0.62;
                                let ic = Text {
                                    content: crate::icons::Icon::Crown.char().to_string(),
                                    bounds: Size::new(20.0, ROW_H),
                                    size: Pixels(12.0),
                                    line_height: text::LineHeight::Relative(1.3),
                                    font: crate::icons::FONT,
                                    align_x: text::Alignment::Left,
                                    align_y: alignment::Vertical::Center,
                                    shaping: text::Shaping::Basic,
                                    wrapping: text::Wrapping::None,
                                };
                                let clip = Rectangle::new(Point::new(cx.max(body.x), ry), Size::new(w.max(0.0), ROW_H));
                                r.fill_text(ic, Point::new(cx + PAD + w_id + 5.0, ry + ROW_H / 2.0), tk.muted, clip);
                            }
                            let pos = if right {
                                Point::new(cx + w - PAD, ry + ROW_H / 2.0)
                            } else {
                                Point::new(cx + PAD, ry + ROW_H / 2.0)
                            };
                            let (c0, c1) = (cx.max(body.x), (cx + w).min(body.x + body.width));
                            let clip = Rectangle::new(
                                Point::new(c0, ry),
                                Size::new((c1 - c0).max(0.0), ROW_H),
                            );
                            let txt = cell(s, font, w, right);
                            r.fill_text(txt, pos, color, clip);
                        }
                        cx += w;
                    }
                }
            });
            // Header, scrollbar and the empty state (a later layer: over the rows).
            r.with_layer(b, |r| {
                let head = Rectangle::new(b.position(), Size::new(b.width, HEAD_H));
                quad(r, head, tk.bg, 0.0);
                quad(
                    r,
                    Rectangle::new(Point::new(b.x, b.y + HEAD_H - 1.0), Size::new(b.width, 1.0)),
                    tk.hairline,
                    0.0,
                );
                let mut cx = x0;
                for (ci, key) in self.view.columns.iter().enumerate() {
                    let w = widths[ci];
                    let c = ledger::col(key);
                    let mut label = c.map(|c| c.label).unwrap_or(key).to_string();
                    let right = kinds[ci] == Kind::Num;
                    if let Some((k, desc)) = &self.view.sort {
                        if k == key {
                            let arrow = if *desc { "↓" } else { "↑" };
                            label = if right { format!("{arrow} {label}") } else { format!("{label} {arrow}") };
                        }
                    }
                    let pos = if right {
                        Point::new(cx + w - PAD, b.y + HEAD_H / 2.0)
                    } else {
                        Point::new(cx + PAD, b.y + HEAD_H / 2.0)
                    };
                    let clip =
                        Rectangle::new(Point::new(cx.max(b.x), b.y), Size::new(w.max(0.0), HEAD_H));
                    let mut t = cell(
                        label,
                        iced::Font {
                            weight: iced::font::Weight::Medium,
                            ..tk.ui
                        },
                        w,
                        right,
                    );
                    t.size = Pixels(tk.label);
                    r.fill_text(t, pos, tk.muted, clip);
                    // Column edge (resize handle).
                    if ci > 0 || w > 0.0 {
                        let edge_c = if st.resize.map(|r| r.0) == Some(ci) {
                            tk.line_strong
                        } else {
                            tk.hairline
                        };
                        quad(
                            r,
                            Rectangle::new(
                                Point::new(cx + w - 1.0, b.y + 8.0),
                                Size::new(1.0, HEAD_H - 16.0),
                            ),
                            edge_c,
                            0.0,
                        );
                    }
                    cx += w;
                }
                // Scrollbar.
                if let Some((rail, thumb)) = self.bar_rects(b, y) {
                    let _ = rail;
                    quad(
                        r,
                        thumb,
                        if st.bar.is_some() {
                            Color { a: 0.70, ..tk.line_strong }
                        } else {
                            Color { a: 0.35, ..tk.line_strong }
                        },
                        3.0,
                    );
                }
                if self.vis.is_empty() {
                    let t = Text {
                        content: if self.table.is_empty() {
                            "No experiments yet".to_string()
                        } else {
                            "No rows match the filter".to_string()
                        },
                        bounds: Size::new(b.width, 40.0),
                        size: Pixels(tk.size),
                        line_height: text::LineHeight::Relative(1.3),
                        font: tk.ui,
                        align_x: text::Alignment::Center,
                        align_y: alignment::Vertical::Center,
                        shaping: text::Shaping::Advanced,
                        wrapping: text::Wrapping::None,
                    };
                    r.fill_text(
                        t,
                        Point::new(b.x + b.width / 2.0, b.y + HEAD_H + 40.0),
                        tk.muted,
                        b,
                    );
                }
            });
        });
    }
}

impl<'a> From<LedgerTable<'a>> for Element<'a, Msg> {
    fn from(t: LedgerTable<'a>) -> Self {
        Element::new(t)
    }
}
