//! Small pieces shared by these screens: section cards, badges, a radio row, the countdown ring
//! (dots on a circle, drawn with quads: no canvas feature), and the text-editor style.

use crate::app::Msg;
use crate::theme::{self, Tokens};
use crate::icons::Icon;
use crate::ui::{callout, icon_c, meta, small, tag, txt, El};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{Tree, Widget};
use iced::widget::{button, column, container, row, text, text_editor};
use iced::{mouse, Alignment, Background, Border, Color, Element, Length, Rectangle, Size, Theme};

/// A bordered card with an optional title row.
pub fn card<'a>(tk: &Tokens, title: Option<El<'a>>, body: El<'a>) -> El<'a> {
    let mut col = column![].spacing(12);
    if let Some(t) = title {
        col = col.push(t);
    }
    col = col.push(body);
    container(col).padding(18).width(Length::Fill).style(theme::card(tk)).into()
}

/// A callout (blocking states, warnings, a held decision): see [`callout`].
pub fn alert<'a>(tk: &Tokens, color: Color, body: El<'a>) -> El<'a> {
    callout(tk, color, body)
}

pub fn title<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    txt(tk, s).font(iced::Font { weight: iced::font::Weight::Semibold, ..tk.ui }).size(tk.size)
}

/// The source of a value, in words: muted, except "You say" in warning.
pub fn tag_badge<'a>(tk: &Tokens, t: crate::screens::kickoff_model::Tag) -> El<'a> {
    use crate::screens::kickoff_model::Tag;
    let word = crate::fmt::cap(t.word());
    match t {
        Tag::Ask => tag(tk, word, tk.warn),
        _ => meta(tk, word).into(),
    }
}

/// A word badge from a tag string as onboarding lines carry it.
pub fn tag_word<'a>(tk: &Tokens, w: &str) -> El<'a> {
    tag_badge(tk, crate::screens::kickoff_model::Tag::parse(w))
}

/// A radio option row: circle-dot / circle, the label, "Recommended" as muted text.
pub fn radio_row<'a>(tk: &Tokens, selected: bool, label_s: String, recommended: bool, msg: Msg) -> El<'a> {
    let dot = icon_c(if selected { Icon::CircleDot } else { Icon::Circle }, 16.0, if selected { tk.text } else { tk.muted });
    let mut r = row![dot, txt(tk, label_s)].spacing(10).align_y(Alignment::Center);
    if recommended {
        r = r.push(meta(tk, "Recommended"));
    }
    button(r).width(Length::Fill).padding([6, 10]).style(theme::row_style(tk, selected, false)).on_press(msg).into()
}

/// A square / square-check toggle.
pub fn tick<'a>(tk: &Tokens, on: bool, label_s: String, msg: Option<Msg>) -> El<'a> {
    let b = icon_c(if on { Icon::SquareCheck } else { Icon::Square }, 16.0, if on { tk.text } else { tk.muted });
    button(row![b, small(tk, label_s).color(if on { tk.text } else { tk.muted })].spacing(6).align_y(Alignment::Center)).padding([3, 6]).style(theme::ghost(tk, false)).on_press_maybe(msg).into()
}

/// A segmented choice (modes, classes): track in the sidebar colour, the chosen one lifted.
pub fn seg<'a>(tk: &Tokens, items: Vec<(String, bool, Msg)>) -> El<'a> {
    let mut r = row![].spacing(2);
    for (l, on, m) in items {
        r = r.push(button(text(l).font(crate::ui::medium(tk.ui)).size(tk.small).color(if on { tk.text } else { tk.muted }).wrapping(text::Wrapping::None)).padding([3, 10]).style(theme::seg_item(tk, on)).on_press(m));
    }
    container(r).padding(2).style(theme::seg_track(tk)).into()
}

pub fn editor_style(tk: &Tokens) -> impl Fn(&Theme, text_editor::Status) -> text_editor::Style {
    let (c, acc, text_c, muted, sel) = (tk.composer, tk.line_strong, tk.text, tk.faint, tk.sel);
    move |_, st| {
        let focused = matches!(st, text_editor::Status::Focused { .. });
        text_editor::Style {
            background: Background::Color(c),
            border: Border { color: if focused { acc } else { Color::TRANSPARENT }, width: 1.0, radius: theme::radius::BTN.into() },
            placeholder: muted,
            value: text_c,
            selection: sel,
        }
    }
}

// ---------- the countdown ring ----------

/// A ring of 24 dots: the lit share is the time left. Draws only quads; redraws only when the
/// app ticks (once a second while a countdown is on screen).
pub struct Ring {
    pub left: f32,
    pub size: f32,
    pub on: Color,
    pub off: Color,
}

impl<M, R: iced::advanced::Renderer> Widget<M, Theme, R> for Ring {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(self.size), Length::Fixed(self.size))
    }

    fn layout(&mut self, _t: &mut Tree, _r: &R, _l: &layout::Limits) -> layout::Node {
        layout::Node::new(Size::new(self.size, self.size))
    }

    fn draw(&self, _t: &Tree, r: &mut R, _th: &Theme, _s: &renderer::Style, l: Layout<'_>, _c: mouse::Cursor, _v: &Rectangle) {
        let b = l.bounds();
        let n = 24;
        let lit = (self.left * n as f32).ceil() as usize;
        let dot = (self.size / 7.5).max(2.5);
        let rad = self.size / 2.0 - dot / 2.0 - 0.5;
        let (cx, cy) = (b.x + b.width / 2.0, b.y + b.height / 2.0);
        for i in 0..n {
            // Clockwise from 12 o'clock; the lit dots are the time left.
            let a = std::f32::consts::TAU * i as f32 / n as f32 - std::f32::consts::FRAC_PI_2;
            let (x, y) = (cx + rad * a.cos() - dot / 2.0, cy + rad * a.sin() - dot / 2.0);
            let c = if i < lit { self.on } else { self.off };
            r.fill_quad(Quad { bounds: Rectangle { x, y, width: dot, height: dot }, border: Border { radius: (dot / 2.0).into(), ..Border::default() }, ..Quad::default() }, c);
        }
    }
}

impl<'a, M: 'a, R: iced::advanced::Renderer + 'a> From<Ring> for Element<'a, M, Theme, R> {
    fn from(r: Ring) -> Self {
        Element::new(r)
    }
}

pub fn ring<'a>(tk: &Tokens, left: f32, size: f32) -> El<'a> {
    let on = if left < 0.15 { tk.red } else { tk.text2 };
    Ring { left, size, on, off: tk.hairline }.into()
}
