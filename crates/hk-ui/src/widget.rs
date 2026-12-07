//! [`TranscriptView`]: the iced widget that draws a [`Transcript`].
//!
//! One widget owns the whole virtual list, so scrolling, hit-testing and selection work across
//! items without any per-item widgets, and a wheel event or drag only redraws: it publishes no
//! message, so iced does not rebuild the view or re-run layout.

use crate::doc::Link;
use crate::layout::{measure, Deco};
use crate::selection::{next_char, prev_char, word_at, CopyFormat, Pos, Selection};
use crate::transcript::{Drag, Inner, Pending, Transcript};
use iced::advanced::clipboard::{self, Clipboard};
use iced::advanced::graphics::text::{Raw, Renderer as RawRenderer};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::Shell;
use iced::keyboard::{self, key::Named, Key};
use iced::advanced::mouse::click;
use iced::mouse;
use iced::{window, Border, Color, Element, Event, Length, Point, Rectangle, Size};
use std::sync::Arc;
use std::time::Instant;

const WHEEL_LINE: f32 = 60.0;

/// The transcript widget. Create it in `view` with [`transcript_view`].
pub struct TranscriptView<'a, Message> {
    t: &'a Transcript,
    on_link: Option<Box<dyn Fn(Link) -> Message + 'a>>,
    width: Length,
    height: Length,
}

/// A view of `t` that fills the available space.
pub fn transcript_view<Message>(t: &Transcript) -> TranscriptView<'_, Message> {
    TranscriptView { t, on_link: None, width: Length::Fill, height: Length::Fill }
}

impl<'a, Message> TranscriptView<'a, Message> {
    /// Message for a clicked link (URL or id link such as `exp-0042`).
    pub fn on_link(mut self, f: impl Fn(Link) -> Message + 'a) -> Self {
        self.on_link = Some(Box::new(f));
        self
    }

    pub fn width(mut self, w: impl Into<Length>) -> Self {
        self.width = w.into();
        self
    }

    pub fn height(mut self, h: impl Into<Length>) -> Self {
        self.height = h.into();
        self
    }
}

#[derive(Default)]
struct State {
    press: Option<Point>,
}

fn column_x(inner: &Inner, b: Rectangle) -> f32 {
    (b.x + (b.width - inner.width) / 2.0).floor()
}

fn to_content(inner: &Inner, b: Rectangle, p: Point) -> Point {
    Point::new(p.x - column_x(inner, b), (inner.top() + (p.y - b.y) as f64) as f32)
}

fn scrollbar(inner: &Inner, b: Rectangle) -> Option<(Rectangle, Rectangle)> {
    let g = inner.geo();
    let ch = g.content_height(&inner.heights) as f32;
    if ch <= b.height + 1.0 {
        return None;
    }
    // 6 px thumb with a 2 px margin; the rail (hit area) stays 12 px wide.
    let rail = Rectangle::new(Point::new(b.x + b.width - 12.0, b.y), Size::new(12.0, b.height));
    let th = (b.height * b.height / ch).max(28.0);
    let max_top = g.max_top(&inner.heights).max(1.0);
    let ty = b.y + (b.height - th) * (inner.top() / max_top).clamp(0.0, 1.0) as f32;
    Some((rail, Rectangle::new(Point::new(b.x + b.width - 8.0, ty), Size::new(6.0, th))))
}

fn pill(inner: &mut Inner, b: Rectangle) -> Option<(Rectangle, Arc<iced::advanced::graphics::text::cosmic_text::Buffer>)> {
    if inner.follow || inner.new_below == 0 {
        return None;
    }
    let label = inner.label(&format!("{} new ↓", inner.new_below), false, 14.0);
    let m = measure(&label);
    let s = &inner.style;
    let (w, h) = (m.width + s.px(28.0), m.height + s.px(12.0));
    let r = Rectangle::new(Point::new((b.x + (b.width - w) / 2.0).round(), b.y + b.height - h - s.px(16.0)), Size::new(w, h));
    Some((r, label))
}

fn copy_button(r: Rectangle, zoom: f32) -> Rectangle {
    Rectangle::new(Point::new(r.x + r.width - 70.0 * zoom, r.y + 6.0 * zoom), Size::new(62.0 * zoom, 24.0 * zoom))
}

fn quad(r: &mut impl iced::advanced::Renderer, bounds: Rectangle, color: Color, radius: f32, border: Option<(f32, Color)>) {
    let (bw, bc) = border.unwrap_or((0.0, Color::TRANSPARENT));
    r.fill_quad(
        Quad { bounds, border: Border { color: bc, width: bw, radius: radius.into() }, ..Quad::default() },
        color,
    );
}

impl<'a, Message, Theme, R> Widget<Message, Theme, R> for TranscriptView<'a, Message>
where
    R: iced::advanced::Renderer + RawRenderer,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(&mut self, _tree: &mut Tree, _r: &R, limits: &layout::Limits) -> layout::Node {
        let size = limits.resolve(self.width, self.height, Size::ZERO);
        self.t.inner.borrow_mut().set_bounds(size.width, size.height, &self.t.shared);
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _r: &R,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let b = layout.bounds();
        let state = tree.state.downcast_mut::<State>();
        let shared = &self.t.shared;
        let mut inner = self.t.inner.borrow_mut();
        let inner = &mut *inner;
        let redraw = |inner: &Inner, shell: &mut Shell<'_, Message>| {
            let now = Instant::now();
            match inner.power.next_frame(inner.last_frame, now) {
                Some(at) => shell.request_redraw_at(window::RedrawRequest::At(at)),
                None => shell.request_redraw(),
            }
        };
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                inner.last_frame = Some(*now);
                if inner.anim.is_some() {
                    shell.request_redraw();
                }
                // drag-select past the edge: autoscroll
                if inner.drag == Drag::Select {
                    if let Some(p) = cursor.position() {
                        let over = if p.y < b.y { p.y - b.y } else if p.y > b.y + b.height { p.y - b.y - b.height } else { 0.0 };
                        if over != 0.0 {
                            inner.scroll_by((over * 0.35).clamp(-60.0, 60.0) as f64);
                            let cp = to_content(inner, b, Point::new(p.x, p.y.clamp(b.y + 1.0, b.y + b.height - 1.0)));
                            if let (Some(sel), Some(pos)) = (inner.selection.as_mut().copied(), inner.hit(cp, shared)) {
                                inner.selection = Some(Selection { focus: pos, ..sel });
                            }
                            shell.request_redraw();
                        }
                    }
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if cursor.is_over(b) {
                    let dy = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -y * WHEEL_LINE,
                        mouse::ScrollDelta::Pixels { y, .. } => -y,
                    };
                    inner.scroll_by(dy as f64);
                    redraw(inner, shell);
                    shell.capture_event();
                }
            }
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => inner.mods = *m,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(p) = cursor.position_over(b) else {
                    inner.focused = false;
                    return;
                };
                inner.focused = true;
                state.press = Some(p);
                shell.capture_event();
                if let Some((r, _)) = pill(inner, b) {
                    if r.contains(p) {
                        inner.jump_to_bottom();
                        shell.request_redraw();
                        return;
                    }
                }
                if let Some((rail, thumb)) = scrollbar(inner, b) {
                    if rail.contains(p) {
                        let grab = if thumb.contains(p) { p.y - thumb.y } else { thumb.height / 2.0 };
                        inner.drag = Drag::Scrollbar { grab };
                        drag_scrollbar(inner, b, p.y, grab);
                        shell.request_redraw();
                        return;
                    }
                }
                let cp = to_content(inner, b, p);
                inner.pending = None;
                if let Some((idx, ip)) = inner.locate(cp) {
                    if let Some(s) = inner.shaped(idx, shared) {
                        let z = inner.style.zoom;
                        for (bi, r) in s.code_blocks() {
                            if copy_button(*r, z).contains(ip) {
                                if let Some(blk) = s.block(*bi as usize) {
                                    clipboard.write(clipboard::Kind::Standard, blk.text.clone());
                                }
                                inner.copied = Some((inner.items[idx].id, *bi));
                                shell.request_redraw();
                                return;
                            }
                        }
                        if s.toggle().is_some_and(|t| t.contains(ip)) {
                            inner.pending = Some((Pending::Toggle(idx), p));
                        } else if let Some((bi, run)) = s.run_at(ip) {
                            if let Some(blk) = s.block(bi as usize) {
                                if let Some(l) = blk.runs.get(run).and_then(|r| r.style.link).and_then(|l| blk.links.get(l as usize)) {
                                    inner.pending = Some((Pending::Link(l.clone()), p));
                                }
                            }
                        }
                    }
                }
                let click = click::Click::new(p, mouse::Button::Left, inner.last_click);
                inner.last_click = Some(click);
                if let Some(pos) = inner.hit(cp, shared) {
                    let sel = match click.kind() {
                        click::Kind::Single => match inner.selection {
                            Some(s) if inner.mods.shift() => Selection { focus: pos, ..s },
                            _ => Selection::caret(pos),
                        },
                        click::Kind::Double => {
                            let r = inner.blocks_of(pos.item).map(|bl| word_at(&bl.block(pos.block as usize).text, pos.offset as usize));
                            let r = r.unwrap_or(0..0);
                            Selection { anchor: Pos { offset: r.start as u32, ..pos }, focus: Pos { offset: r.end as u32, ..pos } }
                        }
                        click::Kind::Triple => {
                            let len = inner.blocks_of(pos.item).map_or(0, |bl| bl.block(pos.block as usize).text.len());
                            Selection { anchor: Pos { offset: 0, ..pos }, focus: Pos { offset: len as u32, ..pos } }
                        }
                    };
                    inner.selection = Some(sel);
                    inner.drag = Drag::Select;
                }
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let p = *position;
                match inner.drag {
                    Drag::Select => {
                        if let Some(press) = state.press {
                            if press.distance(p) > 4.0 {
                                inner.pending = None;
                            }
                        }
                        let cp = to_content(inner, b, Point::new(p.x, p.y.clamp(b.y, b.y + b.height - 1.0)));
                        if let (Some(sel), Some(pos)) = (inner.selection, inner.hit(cp, shared)) {
                            if sel.focus != pos {
                                inner.selection = Some(Selection { focus: pos, ..sel });
                                redraw(inner, shell);
                            }
                        }
                        if p.y < b.y || p.y > b.y + b.height {
                            shell.request_redraw();
                        }
                    }
                    Drag::Scrollbar { grab } => {
                        drag_scrollbar(inner, b, p.y, grab);
                        redraw(inner, shell);
                    }
                    Drag::None => {
                        // hover: only redraw when what is hovered changes
                        let mut hover = None;
                        if b.contains(p) {
                            let cp = to_content(inner, b, p);
                            if let Some((idx, ip)) = inner.locate(cp) {
                                if let Some(v) = inner.visible.iter().find(|v| v.idx == idx) {
                                    hover = v.item.code_blocks().find(|(_, r)| r.contains(ip)).map(|(bi, _)| (idx, *bi));
                                }
                            }
                        }
                        let sb = scrollbar(inner, b).is_some_and(|(rail, _)| rail.contains(p));
                        if hover != inner.hover_code || sb != inner.hover_scrollbar {
                            if hover != inner.hover_code {
                                inner.copied = None;
                            }
                            inner.hover_code = hover;
                            inner.hover_scrollbar = sb;
                            shell.request_redraw();
                        }
                    }
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let was = inner.drag;
                inner.drag = Drag::None;
                if was == Drag::None {
                    return;
                }
                if let Some((pend, at)) = inner.pending.take() {
                    if cursor.position().is_some_and(|p| p.distance(at) <= 4.0) {
                        match pend {
                            Pending::Link(l) => {
                                if let Some(f) = &self.on_link {
                                    shell.publish(f(l));
                                }
                            }
                            Pending::Toggle(idx) => {
                                let e = inner.items.get(idx).is_some_and(|i| i.expanded);
                                inner.set_expanded(idx, !e);
                            }
                        }
                        if inner.selection.is_some_and(|s| s.is_empty()) {
                            inner.selection = None;
                        }
                    }
                }
                // X11 primary selection, for modest selections
                if let Some(s) = inner.selection.filter(|s| !s.is_empty()) {
                    let (a, z) = s.ordered();
                    if z.item - a.item < 200 {
                        if let Some(t) = inner.selected_text(CopyFormat::Plain) {
                            clipboard.write(clipboard::Kind::Primary, t);
                        }
                    }
                }
                state.press = None;
                shell.request_redraw();
            }
            Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) if inner.focused => {
                inner.mods = *modifiers;
                let cmd = modifiers.command();
                let shift = modifiers.shift();
                let mut handled = true;
                match key.as_ref() {
                    Key::Character("c") if cmd => {
                        let fmt = if shift { CopyFormat::Markdown } else { CopyFormat::Plain };
                        match inner.selected_text(fmt) {
                            Some(t) => clipboard.write(clipboard::Kind::Standard, t),
                            None => handled = false,
                        }
                    }
                    Key::Character("a") if cmd => inner.select_all(),
                    Key::Named(Named::Escape) => {
                        if inner.selection.take().is_none() {
                            handled = false;
                        }
                    }
                    Key::Named(n @ (Named::ArrowLeft | Named::ArrowRight | Named::ArrowUp | Named::ArrowDown | Named::Home | Named::End)) if shift => {
                        move_focus(inner, n, cmd, shared);
                    }
                    Key::Named(Named::ArrowUp) => inner.scroll_by(-WHEEL_LINE as f64),
                    Key::Named(Named::ArrowDown) => inner.scroll_by(WHEEL_LINE as f64),
                    Key::Named(Named::PageUp) => inner.scroll_by(-(b.height * 0.9) as f64),
                    Key::Named(Named::PageDown) | Key::Named(Named::Space) => inner.scroll_by((b.height * 0.9) as f64),
                    Key::Named(Named::Home) if cmd => inner.scroll_to_top(0.0, true),
                    Key::Named(Named::End) if cmd => inner.jump_to_bottom(),
                    _ => handled = false,
                }
                if handled {
                    shell.capture_event();
                    redraw(inner, shell);
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(&self, _tree: &Tree, layout: Layout<'_>, cursor: mouse::Cursor, _v: &Rectangle, _r: &R) -> mouse::Interaction {
        let b = layout.bounds();
        let Some(p) = cursor.position_over(b) else { return mouse::Interaction::None };
        let Ok(mut inner) = self.t.inner.try_borrow_mut() else { return mouse::Interaction::Idle };
        let inner = &mut *inner;
        if inner.drag == Drag::Select {
            return mouse::Interaction::Text;
        }
        if pill(inner, b).is_some_and(|(r, _)| r.contains(p)) {
            return mouse::Interaction::Pointer;
        }
        if scrollbar(inner, b).is_some_and(|(rail, _)| rail.contains(p)) {
            return mouse::Interaction::Idle;
        }
        let cp = to_content(inner, b, p);
        let Some((idx, ip)) = inner.locate(cp) else { return mouse::Interaction::Idle };
        let Some(v) = inner.visible.iter().find(|v| v.idx == idx) else { return mouse::Interaction::Idle };
        let s = &v.item;
        let z = inner.style.zoom;
        if s.code_blocks().any(|(_, r)| copy_button(*r, z).contains(ip)) || s.toggle().is_some_and(|t| t.contains(ip)) {
            return mouse::Interaction::Pointer;
        }
        if let Some((bi, run)) = s.run_at(ip) {
            let link = s.block(bi as usize).and_then(|blk| blk.runs.get(run)).and_then(|r| r.style.link);
            return if link.is_some() { mouse::Interaction::Pointer } else { mouse::Interaction::Text };
        }
        mouse::Interaction::Idle
    }

    fn draw(&self, _tree: &Tree, r: &mut R, _theme: &Theme, _style: &renderer::Style, layout: Layout<'_>, _cursor: mouse::Cursor, _viewport: &Rectangle) {
        let b = layout.bounds();
        let mut inner = self.t.inner.borrow_mut();
        let inner = &mut *inner;
        inner.prepare(&self.t.shared, Instant::now());
        let top = inner.top();
        let cx = column_x(inner, b);
        let st = inner.style.clone();
        let sel = inner.selection.filter(|s| !s.is_empty());
        let mut rects = Vec::new();
        let pill = pill(inner, b);
        let sbar = scrollbar(inner, b);
        let copy_lbl = inner.label("Copy", false, 12.0);
        let copied_lbl = inner.label("Copied", false, 12.0);
        let inner = &*inner;
        r.with_layer(b, |r| {
            for v in &inner.visible {
                let oy = (b.y as f64 + (v.top - top)) as f32;
                let o = Point::new(cx, oy);
                let on_screen = |y0: f32, y1: f32| o.y + y1 >= b.y && o.y + y0 <= b.y + b.height;
                // backgrounds
                for seg in &v.item.segs {
                    if !on_screen(seg.y0, seg.y1) {
                        continue;
                    }
                    for d in &seg.decos {
                        if let Deco::Rect { bounds, color, radius, border } = d {
                            if on_screen(bounds.y, bounds.y + bounds.height) {
                                quad(r, *bounds + iced::Vector::new(o.x, o.y), *color, *radius, *border);
                            }
                        }
                    }
                }
                // find matches and selection
                let (_, matches) = inner.find.in_item(v.idx);
                let cur = inner.find.current_match();
                for m in matches {
                    rects.clear();
                    v.item.range_rects(m.block as usize, m.start as usize..m.end as usize, false, &mut rects);
                    let c = if Some(*m) == cur { st.find_current } else { st.find_match };
                    for rr in &rects {
                        quad(r, *rr + iced::Vector::new(o.x, o.y), c, 3.0, None);
                    }
                }
                if let Some(s) = sel.filter(|s| s.touches_item(v.idx)) {
                    let (_, end) = s.ordered();
                    for bi in 0..v.item.block_count() {
                        let Some(blk) = v.item.block(bi) else { continue };
                        if let Some(range) = s.block_range(v.idx, bi as u32, blk.text.len()) {
                            let eol = end > Pos::new(v.idx, bi as u32, blk.text.len() as u32);
                            rects.clear();
                            v.item.range_rects(bi, range, eol, &mut rects);
                            for rr in &rects {
                                quad(r, *rr + iced::Vector::new(o.x, o.y), st.selection, 0.0, None);
                            }
                        }
                    }
                }
                // text
                for seg in &v.item.segs {
                    if !on_screen(seg.y0, seg.y1) {
                        continue;
                    }
                    for sb in &seg.shaped {
                        let Some(buf) = &sb.buffer else { continue };
                        if !on_screen(sb.origin.y, sb.origin.y + sb.size.height) {
                            continue;
                        }
                        r.fill_raw(Raw { buffer: Arc::downgrade(buf), position: sb.origin + iced::Vector::new(o.x, o.y), color: sb.color, clip_bounds: b });
                    }
                    for d in &seg.decos {
                        if let Deco::Text { buffer, origin, color } = d {
                            r.fill_raw(Raw { buffer: Arc::downgrade(buffer), position: *origin + iced::Vector::new(o.x, o.y), color: *color, clip_bounds: b });
                        }
                    }
                }
                // copy button on the hovered code block
                if let Some((hidx, hbi)) = inner.hover_code {
                    if hidx == v.idx {
                        if let Some((_, cr)) = v.item.code_blocks().find(|(bi, _)| *bi == hbi) {
                            let br = copy_button(*cr, st.zoom) + iced::Vector::new(o.x, o.y);
                            let done = inner.copied == Some((inner.items[v.idx].id, hbi));
                            // Own layer: a layer's text is drawn after all its quads, so the
                            // button would sit under the code text in the transcript layer.
                            r.with_layer(b, |r| {
                                quad(r, br, st.pill_bg, 6.0, None);
                                let lbl = if done { &copied_lbl } else { &copy_lbl };
                                let m = measure(lbl);
                                let lp = Point::new(br.x + (br.width - m.width) / 2.0, br.y + (br.height - m.height) / 2.0);
                                r.fill_raw(Raw { buffer: Arc::downgrade(lbl), position: lp, color: st.muted, clip_bounds: b });
                            });
                        }
                    }
                }
            }
            if let Some((rail, thumb)) = sbar {
                let _ = rail;
                let c = if inner.hover_scrollbar || matches!(inner.drag, Drag::Scrollbar { .. }) { st.scrollbar_hover } else { st.scrollbar };
                quad(r, thumb, c, 3.0, None);
            }
            if let Some((pr, lbl)) = &pill {
                // Own layer, above the transcript text (see the copy button).
                r.with_layer(b, |r| {
                    quad(r, *pr, st.pill_bg, pr.height / 2.0, Some((1.0, st.hairline)));
                    let m = measure(lbl);
                    let lp = Point::new(pr.x + (pr.width - m.width) / 2.0, pr.y + (pr.height - m.height) / 2.0);
                    r.fill_raw(Raw { buffer: Arc::downgrade(lbl), position: lp, color: st.text, clip_bounds: b });
                });
            }
        });
    }
}

fn drag_scrollbar(inner: &mut Inner, b: Rectangle, y: f32, grab: f32) {
    let Some((_, thumb)) = scrollbar(inner, b) else { return };
    let g = inner.geo();
    let span = (b.height - thumb.height).max(1.0);
    let frac = ((y - grab - b.y) / span).clamp(0.0, 1.0) as f64;
    let top = frac * g.max_top(&inner.heights);
    let from = inner.top();
    inner.anim = None;
    inner.anchor = g.anchor_at(&inner.heights, top);
    inner.scroll_dir = if top >= from { 1 } else { -1 };
    inner.follow = g.at_bottom(&inner.heights, inner.anchor);
    if inner.follow {
        inner.new_below = 0;
    }
}

/// Keyboard selection extension (Shift+arrows, Shift+Home/End).
fn move_focus(inner: &mut Inner, key: Named, cmd: bool, shared: &crate::worker::Shared) {
    let Some(sel) = inner.selection else { return };
    let f = sel.focus;
    let Some(blocks) = inner.blocks_of(f.item) else { return };
    let text_len = |bl: &dyn crate::selection::BlockSource, i: usize| bl.block(i).text.len() as u32;
    let n_items = inner.items.len();
    let new = match key {
        Named::ArrowLeft => {
            let t = &blocks.block(f.block as usize).text;
            if f.offset > 0 {
                Some(Pos { offset: prev_char(t, f.offset as usize) as u32, ..f })
            } else if f.block > 0 {
                Some(Pos::new(f.item, f.block - 1, text_len(&*blocks, f.block as usize - 1)))
            } else {
                (0..f.item).rev().find(|i| !inner.items[*i].hidden).and_then(|i| {
                    let bl = inner.blocks_of(i)?;
                    let n = bl.count().checked_sub(1)?;
                    Some(Pos::new(i, n as u32, text_len(&*bl, n)))
                })
            }
        }
        Named::ArrowRight => {
            let t = &blocks.block(f.block as usize).text;
            if (f.offset as usize) < t.len() {
                Some(Pos { offset: next_char(t, f.offset as usize) as u32, ..f })
            } else if (f.block as usize) + 1 < blocks.count() {
                Some(Pos::new(f.item, f.block + 1, 0))
            } else {
                (f.item + 1..n_items).find(|i| !inner.items[*i].hidden).map(|i| Pos::new(i, 0, 0))
            }
        }
        Named::Home if cmd => Some(Pos::new(0, 0, 0)),
        Named::Home => Some(Pos { offset: 0, ..f }),
        Named::End => Some(Pos { offset: text_len(&*blocks, f.block as usize), ..f }),
        Named::ArrowUp | Named::ArrowDown => {
            let s = inner.shaped(f.item, shared);
            s.and_then(|s| {
                let (cp, lh) = s.caret(f.block as usize, f.offset as usize)?;
                let top = inner.item_top(f.item) as f32;
                let y = if key == Named::ArrowUp { top + cp.y - 2.0 } else { top + cp.y + lh + 2.0 };
                inner.hit(Point::new(cp.x + 0.5, y.max(0.0)), shared)
            })
        }
        _ => None,
    };
    if let Some(p) = new {
        inner.selection = Some(Selection { focus: p, ..sel });
        // keep the focus visible
        if let Some(s) = inner.shaped(p.item, shared) {
            if let Some((cp, lh)) = s.caret(p.block as usize, p.offset as usize) {
                let y = inner.item_top(p.item) + cp.y as f64;
                let top = inner.top();
                let vp = inner.viewport as f64;
                if y < top {
                    inner.scroll_by(y - top - 8.0);
                } else if y + lh as f64 > top + vp {
                    inner.scroll_by(y + lh as f64 - top - vp + 8.0);
                }
            }
        }
    }
}

impl<'a, Message: 'a, Theme: 'a, R> From<TranscriptView<'a, Message>> for Element<'a, Message, Theme, R>
where
    R: iced::advanced::Renderer + RawRenderer + 'a,
{
    fn from(v: TranscriptView<'a, Message>) -> Self {
        Element::new(v)
    }
}
