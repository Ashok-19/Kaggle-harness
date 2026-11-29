//! Views. `App::view` stacks the shell (title bar, sidebar, main router, right pane) under the
//! overlays (menus, palette, cheat sheet, dialogs, toasts) and the window-edge resize handles.

pub mod overlays;
pub mod screens;
pub mod settings_view;
pub mod shell;
pub mod wizard;
// Milestones 8–10 (results, Kaggle, compute, objective, records).
pub mod chart_view;
pub mod compute_view;
pub mod ledger_view;
pub mod objective_view;
pub mod overview;
pub mod records;
pub mod table;

use crate::app::{App, Msg};
pub use crate::icons::Icon;
use crate::theme::{self, Tokens};
use iced::widget::{button, container, mouse_area, pin, row, stack, text, tooltip, Space};
use iced::{mouse, window, Color, Element, Length, Padding};

pub type El<'a> = Element<'a, Msg>;

fn weighted(weight: iced::font::Weight, f: iced::Font) -> iced::Font {
    iced::Font { weight, ..f }
}

pub fn medium(f: iced::Font) -> iced::Font {
    weighted(iced::font::Weight::Medium, f)
}

pub fn semibold(f: iced::Font) -> iced::Font {
    weighted(iced::font::Weight::Semibold, f)
}

/// UI text (rows, inputs, menus): 14, primary.
pub fn txt<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(tk.ui).size(tk.size).color(tk.text)
}

/// Metadata: 13, muted.
pub fn small<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(tk.ui).size(tk.small).color(tk.muted)
}

/// Muted metadata text (what chips used to be): 13, muted, one line.
pub fn meta<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    small(tk, s).wrapping(text::Wrapping::None)
}

/// A status word in a colour (text only, no fill): "Stale" in warning, "Failed" in error.
pub fn tag<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>, c: Color) -> El<'a> {
    text(s).font(medium(tk.ui)).size(tk.small).color(c).wrapping(text::Wrapping::None).into()
}

/// Aligned numbers (scores, timers, counts): Inter Tab, so digits do not jitter.
pub fn num<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(tk.num_font).size(tk.size).color(tk.text).wrapping(text::Wrapping::None)
}

/// Monospace: code, diffs, raw prompts, SHAs, field keys and values only.
pub fn mono<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(tk.mono).size(tk.mono_size).color(tk.text)
}

/// Page title: 22/28, 600.
pub fn heading<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(semibold(tk.ui)).size(tk.title).line_height(text::LineHeight::Absolute((tk.title + 6.0).into())).color(tk.text)
}

/// Section, card and pane titles: 16/22, 600.
pub fn section<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(semibold(tk.ui)).size(tk.section).color(tk.text)
}

/// Labels and column headers: 12/16, 500, muted, sentence case.
pub fn label<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(medium(tk.ui)).size(tk.label).color(tk.muted)
}

/// A big metric: 20/24, 600, tabular.
pub fn metric<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(medium(tk.num_font)).size(tk.metric).color(tk.text).wrapping(text::Wrapping::None)
}

/// A Lucide icon at `size` px in `c`.
pub fn icon_c<'a>(i: Icon, size: f32, c: Color) -> text::Text<'a> {
    text(i.char()).font(crate::icons::FONT).size(size.round()).color(c).line_height(text::LineHeight::Absolute(size.round().into())).shaping(text::Shaping::Basic)
}

/// A 16 px muted icon.
pub fn icon<'a>(tk: &Tokens, i: Icon) -> text::Text<'a> {
    icon_c(i, 16.0, tk.muted)
}

/// A tooltip that shows the label and the shortcut ("Label · Ctrl+L"), popover style.
pub fn tip<'a>(tk: &Tokens, content: impl Into<El<'a>>, label: String, pos: tooltip::Position) -> El<'a> {
    if label.is_empty() {
        return content.into();
    }
    tooltip(content, container(text(label).font(tk.ui).size(tk.small).color(tk.text)).padding([5, 9]).max_width(420).style(theme::floating(tk)), pos).gap(6).into()
}

/// A 32×32 icon button (16 px icon, muted; primary when on) with a tooltip.
pub fn icon_btn<'a>(tk: &Tokens, i: Icon, tip_text: String, msg: Option<Msg>, on: bool) -> El<'a> {
    let c = if msg.is_none() { theme::alpha(tk.muted, 0.4) } else if on { tk.text } else { tk.muted };
    let enabled = msg.is_some();
    let b = button(container(icon_c(i, 16.0, c)).center(Length::Fill)).width(32).height(32).padding(0).style(theme::ghost(tk, on)).on_press_maybe(msg);
    tip(tk, not_allowed(b, enabled), tip_text, tooltip::Position::Bottom)
}

/// A smaller (24×24) icon button for rows and toolbars.
pub fn icon_btn_sm<'a>(tk: &Tokens, i: Icon, tip_text: String, msg: Option<Msg>) -> El<'a> {
    let c = if msg.is_none() { theme::alpha(tk.muted, 0.4) } else { tk.muted };
    let enabled = msg.is_some();
    let b = button(container(icon_c(i, 14.0, c)).center(Length::Fill)).width(24).height(24).padding(0).style(theme::ghost(tk, false)).on_press_maybe(msg);
    tip(tk, not_allowed(b, enabled), tip_text, tooltip::Position::Bottom)
}

fn btn_label<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> text::Text<'a> {
    text(s).font(medium(tk.ui)).size(tk.size).wrapping(text::Wrapping::None)
}

/// The neutral primary button (inverted fill), 28 high. Disabled at 40 %.
pub fn primary_btn<'a>(tk: &Tokens, label_s: impl text::IntoFragment<'a>, msg: Option<Msg>) -> El<'a> {
    let enabled = msg.is_some();
    not_allowed(button(container(btn_label(tk, label_s)).center_y(Length::Fill)).height(theme::space::CONTROL + 2.0).padding([0, 12]).style(theme::primary(tk)).on_press_maybe(msg), enabled)
}

/// The not-allowed cursor over a disabled control.
pub fn not_allowed<'a>(e: impl Into<El<'a>>, enabled: bool) -> El<'a> {
    if enabled {
        e.into()
    } else {
        mouse_area(e).interaction(mouse::Interaction::NotAllowed).into()
    }
}

/// The ghost secondary button (hairline outline), 28 high.
pub fn secondary_btn<'a>(tk: &Tokens, label_s: impl text::IntoFragment<'a>, msg: Option<Msg>) -> El<'a> {
    let enabled = msg.is_some();
    not_allowed(button(container(btn_label(tk, label_s)).center_y(Length::Fill)).height(theme::space::CONTROL + 2.0).padding([0, 12]).style(theme::secondary(tk)).on_press_maybe(msg), enabled)
}

/// A text-only button (no outline): toolbar actions such as "Detail ›".
pub fn text_btn<'a>(tk: &Tokens, label_s: impl text::IntoFragment<'a>, msg: Option<Msg>) -> El<'a> {
    let c = if msg.is_some() { tk.muted } else { theme::alpha(tk.muted, 0.4) };
    button(text(label_s).font(tk.ui).size(tk.small).color(c).wrapping(text::Wrapping::None)).padding([4, 8]).style(theme::ghost(tk, false)).on_press_maybe(msg).into()
}

/// A link: link colour, a pointer cursor.
pub fn link<'a>(tk: &Tokens, label_s: impl text::IntoFragment<'a>, msg: Option<Msg>) -> El<'a> {
    let b = button(text(label_s).font(tk.ui).size(tk.small).color(tk.link).wrapping(text::Wrapping::None)).padding([2, 0]).style(theme::link_btn(tk)).on_press_maybe(msg);
    mouse_area(b).interaction(mouse::Interaction::Pointer).into()
}

/// A status or kind word in sentence case and a colour (no fill, no box): what chips were.
pub fn word<'a>(tk: &Tokens, s: impl AsRef<str>, c: Color) -> El<'a> {
    text(crate::fmt::cap(s.as_ref())).font(tk.ui).size(tk.small).color(c).wrapping(text::Wrapping::None).into()
}

/// A keycap: sans, 1 px strong line, radius 4.
pub fn kbd<'a>(tk: &Tokens, s: impl text::IntoFragment<'a>) -> El<'a> {
    container(text(s).font(tk.ui).size(tk.label).color(tk.text2).wrapping(text::Wrapping::None)).padding([1, 6]).style(theme::panel(Color::TRANSPARENT, tk.line_strong, theme::radius::KBD)).into()
}

/// Keys as keycaps: "Ctrl+K · G" → [Ctrl+K] or [G].
pub fn keys<'a>(tk: &Tokens, s: &str) -> El<'a> {
    let mut r = row![].spacing(4).align_y(iced::Alignment::Center);
    for (i, k) in s.split(" · ").enumerate() {
        if i > 0 {
            r = r.push(small(tk, "or"));
        }
        r = r.push(kbd(tk, k.to_string()));
    }
    r.into()
}

pub fn hairline<'a>(tk: &Tokens) -> El<'a> {
    container(Space::new()).width(Length::Fill).height(1).style(theme::bg(tk.hairline)).into()
}

pub fn vline<'a>(tk: &Tokens) -> El<'a> {
    container(Space::new()).width(1).height(Length::Fill).style(theme::bg(tk.hairline)).into()
}

/// A tinted background for a colour `c` (diff lines, the settings-hit fade).
pub fn tint(c: Color, tk: &Tokens) -> Color {
    Color { a: if tk.dark { 0.14 } else { 0.10 }, ..c }
}

/// A styled vertical scrollable (6 px thumb, transparent rail).
pub fn scroll<'a>(tk: &Tokens, content: impl Into<El<'a>>) -> iced::widget::Scrollable<'a, Msg> {
    iced::widget::scrollable(content).direction(iced::widget::scrollable::Direction::Vertical(theme::scrollbar())).style(theme::scroll(tk))
}

/// The page column: content capped at 760 px, centred, 24 px gutters.
pub fn column_page<'a>(tk: &Tokens, content: impl Into<El<'a>>) -> El<'a> {
    scroll(tk, container(container(content).max_width(theme::space::COLUMN)).padding(pad(32.0, theme::space::GUTTER, 48.0, theme::space::GUTTER)).center_x(Length::Fill)).height(Length::Fill).into()
}

/// An empty state: a 24 px muted icon, one sentence, one action.
pub fn empty_state<'a>(tk: &Tokens, i: Icon, sentence: impl text::IntoFragment<'a>, action: Option<(&'a str, Msg)>) -> El<'a> {
    let mut c = iced::widget::column![icon_c(i, 24.0, tk.muted), txt(tk, sentence).color(tk.text2)].spacing(10).align_x(iced::Alignment::Center);
    if let Some((a, m)) = action {
        c = c.push(vgap(4.0));
        c = c.push(secondary_btn(tk, a, Some(m)));
    }
    container(c).padding(40).center_x(Length::Fill).into()
}

/// Three static skeleton rows (after 300 ms with no data).
pub fn skeleton<'a>(tk: &Tokens) -> El<'a> {
    let bar = |w: f32| -> El<'a> { container(Space::new()).width(Length::FillPortion((w * 100.0) as u16)).height(12).style(theme::panel(tk.hover, tk.hover, 4.0)).into() };
    let line = |a: f32| -> El<'a> { row![bar(a), Space::new().width(Length::FillPortion(((1.0 - a) * 100.0) as u16))].into() };
    iced::widget::column![line(0.62), line(0.84), line(0.45)].spacing(14).padding([16, 0]).into()
}

/// The live-activity dots: three accent dots; the bright one moves with the clock's 1 s tick
/// (no extra frames). Static (all lit) with reduce-motion.
pub fn live_dots<'a>(tk: &Tokens, phase: u32, motion: bool) -> El<'a> {
    let mut r = row![].spacing(3).align_y(iced::Alignment::Center);
    for i in 0..3u32 {
        let on = !motion || phase % 3 == i;
        r = r.push(container(Space::new()).width(5).height(5).style(theme::panel(theme::alpha(tk.accent, if on { 1.0 } else { 0.35 }), Color::TRANSPARENT, 3.0)));
    }
    r.into()
}

/// A dropdown (a pick list): ghost field with a hairline, a chevron handle, a popover menu.
/// `on` receives the chosen option's text.
pub fn dropdown<'a>(tk: &Tokens, options: Vec<String>, selected: Option<String>, placeholder: &str, width: impl Into<Length>, on: impl Fn(String) -> Msg + 'a) -> El<'a> {
    use iced::widget::{overlay, pick_list};
    let (text_c, muted, hair, strong, hover, sel, pop, pop_line, shadow) = (tk.text, tk.muted, tk.hairline, tk.line_strong, tk.hover, tk.selected, tk.popover, tk.popover_line, tk.shadow);
    let handle = pick_list::Handle::Static(pick_list::Icon { font: crate::icons::FONT, code_point: Icon::ChevronDown.char(), size: Some(12.0.into()), line_height: text::LineHeight::default(), shaping: text::Shaping::Basic });
    pick_list(options, selected, on)
        .placeholder(placeholder)
        .width(width)
        .padding([4, 10])
        .text_size(tk.size)
        .font(tk.ui)
        .handle(handle)
        .style(move |_, st| {
            let hot = !matches!(st, pick_list::Status::Active);
            pick_list::Style {
                text_color: text_c,
                placeholder_color: muted,
                handle_color: muted,
                background: iced::Background::Color(if hot { hover } else { Color::TRANSPARENT }),
                border: iced::Border { color: if hot { strong } else { hair }, width: 1.0, radius: theme::radius::BTN.into() },
            }
        })
        .menu_style(move |_| overlay::menu::Style {
            background: iced::Background::Color(pop),
            border: iced::Border { color: pop_line, width: 1.0, radius: theme::radius::CARD.into() },
            text_color: text_c,
            selected_text_color: text_c,
            selected_background: iced::Background::Color(sel),
            shadow: iced::Shadow { color: shadow, offset: iced::Vector::new(0.0, 8.0), blur_radius: 24.0 },
        })
        .into()
}

/// A callout: transparent fill, a 1 px border in `c` at 40 %, an icon in `c`, primary text.
pub fn callout<'a>(tk: &Tokens, c: Color, body: impl Into<El<'a>>) -> El<'a> {
    let i = if c == tk.red || c == tk.warn { Icon::Alert } else if c == tk.good { Icon::CircleCheck } else { Icon::Info };
    container(row![icon_c(i, 16.0, c), container(body.into()).width(Length::Fill)].spacing(10)).padding(pad(12.0, 16.0, 12.0, 14.0)).width(Length::Fill).style(theme::callout(c)).into()
}

/// "1 gate" / "3 gates".
pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl App {
    pub fn view(&self) -> El<'_> {
        let tk = &self.tk;
        let shell = shell::shell(self);
        let mut layers: Vec<El<'_>> = vec![shell];
        layers.extend(records::drawer(self));
        layers.extend(overlays::layers(self));
        layers.push(edges(tk));
        let root = container(stack(layers)).width(Length::Fill).height(Length::Fill).style(theme::bg(tk.bg));
        crate::bench::Probe::new(root).into()
    }
}

/// Invisible strips on the window edges for resizing (the window is frameless).
fn edges<'a>(_tk: &Tokens) -> El<'a> {
    use window::Direction as D;
    let e = 5.0;
    let strip = |d: D, w: Length, h: Length, cur: mouse::Interaction| -> El<'a> { mouse_area(Space::new().width(w).height(h)).on_press(Msg::ResizeWindow(d)).interaction(cur).into() };
    let ns = mouse::Interaction::ResizingVertically;
    let ew = mouse::Interaction::ResizingHorizontally;
    let d1 = mouse::Interaction::ResizingDiagonallyDown;
    let d2 = mouse::Interaction::ResizingDiagonallyUp;
    stack([
        pin(strip(D::North, Length::Fill, Length::Fixed(e), ns)).into(),
        container(strip(D::South, Length::Fill, Length::Fixed(e), ns)).align_bottom(Length::Fill).into(),
        pin(strip(D::West, Length::Fixed(e), Length::Fill, ew)).into(),
        container(strip(D::East, Length::Fixed(e), Length::Fill, ew)).align_right(Length::Fill).into(),
        pin(strip(D::NorthWest, Length::Fixed(10.0), Length::Fixed(10.0), d1)).into(),
        container(strip(D::SouthEast, Length::Fixed(10.0), Length::Fixed(10.0), d1)).align_right(Length::Fill).align_bottom(Length::Fill).into(),
        container(strip(D::NorthEast, Length::Fixed(10.0), Length::Fixed(10.0), d2)).align_right(Length::Fill).into(),
        container(strip(D::SouthWest, Length::Fixed(10.0), Length::Fixed(10.0), d2)).align_bottom(Length::Fill).into(),
    ])
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

pub fn pad(t: f32, r: f32, b: f32, l: f32) -> Padding {
    Padding { top: t, right: r, bottom: b, left: l }
}

pub fn spacer<'a>() -> El<'a> {
    Space::new().width(Length::Fill).into()
}

pub fn gap<'a>(w: f32) -> El<'a> {
    Space::new().width(w).into()
}

pub fn vgap<'a>(h: f32) -> El<'a> {
    Space::new().height(h).into()
}

pub fn row_of<'a>(items: Vec<El<'a>>) -> iced::widget::Row<'a, Msg> {
    row(items).align_y(iced::Alignment::Center)
}
