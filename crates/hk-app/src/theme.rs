//! Colour and type tokens (docs/app-design.md) and the iced styles built from them.
//!
//! Dark is sampled from the reference app; light is ours (contrast-checked: text ≥ 4.5:1,
//! UI ≥ 3:1, see the tests). `themes/<name>.toml` may override any colour token by name.

use crate::settings::{parse_hex, Settings};
use iced::widget::{button, container, scrollable, text_input};
use iced::{border, Background, Border, Color, Font, Shadow, Theme};
use std::collections::HashMap;
use std::sync::Mutex;

/// The 4 px spacing grid (docs/app-restyle.md "Spacing").
pub mod space {
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
    pub const XXL: f32 = 32.0;
    pub const XXXL: f32 = 48.0;
    /// The page column (760) and the gutters around it (24).
    pub const COLUMN: f32 = 760.0;
    pub const GUTTER: f32 = 24.0;
    /// Control heights: buttons and inputs 28, icon buttons 32, nav rows 36, title bar 52.
    pub const CONTROL: f32 = 28.0;
    pub const ICON_BTN: f32 = 32.0;
    pub const NAV_ROW: f32 = 36.0;
    pub const TITLE_BAR: f32 = 52.0;
}

/// Corner radii.
pub mod radius {
    /// kbd, inline code.
    pub const KBD: f32 = 4.0;
    /// Small buttons.
    pub const SMALL: f32 = 6.0;
    /// Buttons, inputs, rows.
    pub const BTN: f32 = 8.0;
    /// Cards, bubbles, popovers.
    pub const CARD: f32 = 12.0;
    pub const COMPOSER: f32 = 16.0;
    /// Toggles, the send button.
    pub const FULL: f32 = 999.0;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    /// bg.main
    pub bg: Color,
    pub sidebar: Color,
    /// bg.hover: row and button hover.
    pub hover: Color,
    pub selected: Color,
    /// bg.raised: bubbles, inline code.
    pub raised: Color,
    /// bg.field: the composer and inputs (no border).
    pub composer: Color,
    /// bg.popover: menus, palette, toasts, tooltips (the only elevation).
    pub popover: Color,
    pub popover_line: Color,
    pub hairline: Color,
    /// line.strong: control outlines, the selected card, scrollbar thumbs.
    pub line_strong: Color,
    /// Kept for theme files written before the restyle: the same as `line_strong`.
    pub border: Color,
    pub text: Color,
    /// text.secondary
    pub text2: Color,
    pub muted: Color,
    /// Placeholders and disabled only.
    pub faint: Color,
    /// link / info: also the "needs you" dot.
    pub link: Color,
    pub info: Color,
    /// Only for live activity, a running status, the send button when it can send, the
    /// keyboard focus ring and the current find match.
    pub accent: Color,
    pub good: Color,
    /// warning (`amber` is the older name; both are kept equal).
    pub warn: Color,
    pub amber: Color,
    pub red: Color,
    pub diff_add: Color,
    pub diff_del: Color,
    /// Text on an accent or inverted fill.
    pub on_accent: Color,
    /// The one selection colour (link at 30 % / 25 %).
    pub sel: Color,
    /// The keyboard focus ring (accent at 70 %).
    pub focus: Color,
    pub scrim: Color,
    pub shadow: Color,
    pub ui: Font,
    pub mono: Font,
    /// "Inter Tab": Inter with tabular figures baked in (aligned numbers).
    pub num_font: Font,
    /// Transcript body (16).
    pub body: f32,
    /// UI text: rows, inputs, menus (14).
    pub size: f32,
    /// Metadata (13).
    pub small: f32,
    /// Labels and column headers (12).
    pub label: f32,
    /// Page title (22), section title (16), big metric (20).
    pub title: f32,
    pub section: f32,
    pub metric: f32,
    pub mono_size: f32,
    /// Competition row pitch (44 by default; density presets change it).
    pub row: f32,
    /// One device pixel in logical units (1 / zoom): hairlines and 1 px borders stay one
    /// pixel thick at every zoom instead of snapping to 2.
    pub hair: f32,
    pub radius: f32,
}

fn hex(s: &str) -> Color {
    let (r, g, b) = parse_hex(s).unwrap_or((255, 0, 255));
    Color::from_rgb8(r, g, b)
}

/// `c` at alpha `a`.
pub fn alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

/// The modal scrim: black that dims what is under it by `perceived` (0.40 = "40 % black" as a
/// CSS/sRGB blend would show it).
///
/// iced's wgpu renderer blends on an sRGB surface, i.e. in linear light, so a plain
/// `alpha(BLACK, 0.4)` only takes white to 83 % sRGB instead of 60 %: the old 0.35/0.55
/// scrims barely showed. Darkening by black is multiplicative (`out = (1 − a)·in` in linear),
/// and sRGB ≈ linear^(1/2.2), so a linear alpha of `1 − (1 − p)^2.2` reads as `p` in sRGB.
pub fn scrim(perceived: f32) -> Color {
    Color { a: 1.0 - (1.0 - perceived.clamp(0.0, 1.0)).powf(2.2), ..Color::BLACK }
}

/// `Font::with_name` needs `&'static str`: each family name is leaked once.
pub fn family(name: &str) -> &'static str {
    static NAMES: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
    let mut g = NAMES.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if let Some(s) = m.get(name) {
        return s;
    }
    let s: &'static str = Box::leak(name.to_string().into_boxed_str());
    m.insert(name.to_string(), s);
    s
}

/// The bundled fonts (assets/fonts, see SOURCES.md there): loaded at startup by `main`.
pub const FONTS: [&[u8]; 7] = [
    include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    include_bytes!("../assets/fonts/Inter-Medium.ttf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    include_bytes!("../assets/fonts/InterTab-Regular.ttf"),
    include_bytes!("../assets/fonts/InterTab-Medium.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/lucide.ttf"),
];

pub const UI_FONT: &str = "Inter";
pub const NUM_FONT: &str = "Inter Tab";
pub const MONO_FONT: &str = "JetBrains Mono";

impl Tokens {
    pub fn dark() -> Tokens {
        let link = hex("#6f9ef5");
        let accent = hex("#e17051");
        Tokens {
            dark: true,
            bg: hex("#191919"),
            sidebar: hex("#1f1f1f"),
            hover: hex("#2a2a2a"),
            selected: hex("#404040"),
            raised: hex("#252525"),
            composer: hex("#303030"),
            popover: hex("#262626"),
            popover_line: hex("#3a3a3a"),
            hairline: hex("#302f30"),
            line_strong: hex("#4a4a4a"),
            border: hex("#4a4a4a"),
            text: hex("#efefef"),
            text2: hex("#c3c3c3"),
            muted: hex("#9c9c9c"),
            faint: hex("#737373"),
            link,
            info: link,
            accent,
            good: hex("#6fbf86"),
            warn: hex("#d6a645"),
            amber: hex("#d6a645"),
            red: hex("#e36a5f"),
            diff_add: hex("#00ec3f"),
            diff_del: hex("#e36a5f"),
            on_accent: hex("#191919"),
            sel: alpha(link, 0.30),
            focus: alpha(accent, 0.70),
            scrim: scrim(0.40),
            shadow: Color { a: 0.35, ..Color::BLACK },
            ui: Font::with_name(UI_FONT),
            mono: Font::with_name(MONO_FONT),
            num_font: Font::with_name(NUM_FONT),
            body: 16.0,
            size: 14.0,
            small: 13.0,
            label: 12.0,
            title: 22.0,
            section: 16.0,
            metric: 20.0,
            mono_size: 13.0,
            row: 44.0,
            hair: 1.0,
            radius: 12.0,
        }
    }

    pub fn light() -> Tokens {
        let link = hex("#2563c9");
        let accent = hex("#c25a3a");
        Tokens {
            dark: false,
            bg: hex("#ffffff"),
            sidebar: hex("#f7f7f6"),
            hover: hex("#f0f0ee"),
            selected: hex("#e8e8e6"),
            raised: hex("#f2f2f1"),
            composer: hex("#f0f0ee"),
            popover: hex("#ffffff"),
            popover_line: hex("#e2e2de"),
            hairline: hex("#e6e6e3"),
            line_strong: hex("#d4d4d0"),
            border: hex("#d4d4d0"),
            text: hex("#1a1a19"),
            text2: hex("#3d3d3a"),
            muted: hex("#6b6b67"),
            faint: hex("#8f8f8a"),
            link,
            info: link,
            accent,
            good: hex("#2e7d4f"),
            warn: hex("#8a5d00"),
            amber: hex("#8a5d00"),
            red: hex("#c2362b"),
            diff_add: hex("#1a7f37"),
            diff_del: hex("#c2362b"),
            on_accent: hex("#ffffff"),
            sel: alpha(link, 0.25),
            focus: alpha(accent, 0.70),
            scrim: scrim(0.20),
            shadow: Color { a: 0.12, ..Color::BLACK },
            ..Tokens::dark()
        }
    }

    /// Tokens for the settings (`system_dark`: what the desktop prefers, for "system").
    pub fn from_settings(s: &Settings, system_dark: bool) -> Tokens {
        let a = &s.appearance;
        let dark = match a.theme.as_str() {
            "light" => false,
            "system" => system_dark,
            _ => true,
        };
        let mut t = if dark { Tokens::dark() } else { Tokens::light() };
        if parse_hex(&a.accent).is_some() && a.accent.to_lowercase() != "#e17051" {
            t.accent = hex(&a.accent);
            t.focus = alpha(t.accent, 0.70);
        }
        if a.high_contrast {
            t.muted = t.text2;
            t.text2 = t.text;
            t.hairline = t.line_strong;
            t.line_strong = t.muted;
            t.border = t.line_strong;
        }
        t.ui = Font::with_name(family(&a.ui_font));
        t.mono = Font::with_name(family(&a.mono_font));
        // The type scale follows the text size (16 by default): UI 14, meta 13, labels 12,
        // section 16, metric 20, page title 22.
        let b = a.ui_size as f32;
        t.body = b;
        t.size = (b - 2.0).max(11.0);
        t.small = (b - 3.0).max(11.0);
        t.label = (b - 4.0).max(10.0);
        t.section = b;
        t.metric = b + 4.0;
        t.title = b + 6.0;
        t.mono_size = a.mono_size as f32;
        t.row = s.row_height();
        t.hair = 1.0 / s.zoom().max(0.5);
        set_zoom(s.zoom());
        let dir = if s.themes_dir.is_empty() { crate::paths::themes_dir() } else { std::path::PathBuf::from(&s.themes_dir) };
        if let Ok(text) = std::fs::read_to_string(dir.join(format!("{}.toml", a.theme))) {
            t.apply_overrides(&text);
        }
        t
    }

    /// `name = "#rrggbb"` lines (a custom theme file).
    pub fn apply_overrides(&mut self, text: &str) {
        let Ok(v) = text.parse::<toml::Table>() else { return };
        for (k, val) in v {
            let Some(c) = val.as_str().filter(|s| parse_hex(s).is_some()).map(hex) else { continue };
            match k.as_str() {
                "bg" => self.bg = c,
                "sidebar" => self.sidebar = c,
                "hover" => self.hover = c,
                "selected" => self.selected = c,
                "raised" => self.raised = c,
                "composer" | "field" => self.composer = c,
                "popover" => self.popover = c,
                "popover_line" => self.popover_line = c,
                "hairline" => self.hairline = c,
                "border" | "line_strong" => {
                    self.border = c;
                    self.line_strong = c;
                }
                "text" => self.text = c,
                "text2" => self.text2 = c,
                "muted" => self.muted = c,
                "faint" => self.faint = c,
                "link" | "info" => {
                    self.link = c;
                    self.info = c;
                    self.sel = alpha(c, if self.dark { 0.30 } else { 0.25 });
                }
                "accent" => {
                    self.accent = c;
                    self.focus = alpha(c, 0.70);
                }
                "good" | "success" => self.good = c,
                "amber" | "warn" | "warning" => {
                    self.amber = c;
                    self.warn = c;
                }
                "red" | "error" => self.red = c,
                "diff_add" => self.diff_add = c,
                "diff_del" => self.diff_del = c,
                _ => {}
            }
        }
    }

    pub fn iced_theme(&self) -> Theme {
        Theme::custom(
            if self.dark { "hk-dark" } else { "hk-light" }.to_string(),
            iced::theme::Palette { background: self.bg, text: self.text, primary: self.text, success: self.good, warning: self.warn, danger: self.red },
        )
    }

    /// The hk-ui transcript style for these tokens.
    pub fn transcript_style(&self, s: &Settings) -> hk_ui::Style {
        let mut st = hk_ui::Style::dark();
        st.body_font = self.ui;
        st.mono_font = self.mono;
        st.num_font = self.num_font;
        st.body_size = self.body;
        st.body_line = (self.body * 1.75).round();
        st.code_size = self.mono_size;
        st.code_line = (self.mono_size * 1.54).round();
        st.small_size = self.small;
        st.column_width = s.transcript_column();
        st.background = self.bg;
        st.text = self.text;
        st.muted = self.muted;
        st.link = self.link;
        st.accent = self.accent;
        st.good = self.good;
        st.bad = self.red;
        st.bubble = self.raised;
        st.pill_bg = self.popover;
        st.hairline = self.hairline;
        st.card_border = Color::TRANSPARENT;
        st.code_bg = self.raised;
        // Inline code: neutral text on raised.
        st.inline_code = self.text;
        st.inline_code_bg = self.raised;
        st.selection = self.sel;
        st.find_match = alpha(self.warn, 0.30);
        st.find_current = alpha(self.accent, 0.70);
        st.scrollbar = alpha(self.line_strong, 0.35);
        st.scrollbar_hover = alpha(self.line_strong, 0.70);
        st.radius = radius::CARD;
        if !self.dark {
            st.syntax.plain = self.text;
            st.syntax.keyword = hex("#8250df");
            st.syntax.string = hex("#0a3069");
            st.syntax.comment = hex("#6e7781");
            st.syntax.number = hex("#0550ae");
            st.syntax.function = hex("#6639ba");
            st.syntax.ty = hex("#116329");
        }
        st.id_prefixes = vec!["exp-", "E-", "e0"];
        st
    }
}

static ZOOM_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000); // 1.0

/// The app's zoom, for sizes that must land on whole device pixels (icons).
pub fn zoom() -> f32 {
    f32::from_bits(ZOOM_BITS.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn set_zoom(z: f32) {
    ZOOM_BITS.store(z.clamp(0.5, 4.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// `v` logical pixels rounded so that `v × zoom` is a whole number of device pixels.
pub fn device_round(v: f32) -> f32 {
    let z = zoom();
    (v * z).round() / z
}

fn bytes(c: Color) -> [u8; 3] {
    [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
}

/// The visual language's colours (docs/app-visual.md §1.1): the theme's own neutrals, success
/// and accent tokens (so theme files and the accent setting carry over), plus the status hues of
/// [`hk_ui::viz::VizStyle::new`]. Bands are `bg.raised` at full strength.
pub fn viz_style(tk: &Tokens) -> hk_ui::viz::VizStyle {
    let base = hk_ui::viz::VizStyle::new(tk.dark);
    hk_ui::viz::VizStyle { bg: bytes(tk.bg), band: bytes(tk.raised), hairline: bytes(tk.hairline), text: bytes(tk.text), muted: bytes(tk.muted), faint: bytes(tk.faint), success: bytes(tk.good), accent: bytes(tk.accent), ..base }
}

/// WCAG relative luminance contrast ratio.
pub fn contrast(a: Color, b: Color) -> f32 {
    fn lum(c: Color) -> f32 {
        let f = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    }
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

// ---------- styles ----------

pub fn bg(c: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { background: Some(Background::Color(c)), ..Default::default() }
}

pub fn panel(bgc: Color, border_c: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { background: Some(Background::Color(bgc)), border: Border { color: border_c, width: 1.0, radius: radius.into() }, ..Default::default() }
}

/// A flat card: hairline border, radius 12, no fill.
pub fn card(t: &Tokens) -> impl Fn(&Theme) -> container::Style {
    let (h, w) = (t.hairline, t.hair);
    move |_| container::Style { border: Border { color: h, width: w, radius: radius::CARD.into() }, ..Default::default() }
}

/// A callout: hairline-like border in `c` at 40 %, no fill (warnings, blocking states).
pub fn callout(c: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { border: Border { color: alpha(c, 0.40), width: 1.0, radius: radius::CARD.into() }, ..Default::default() }
}

/// A band of a visual (docs/app-visual.md: `bg.raised` at full strength plus hairline edges, so
/// it still shows on the light theme's white).
pub fn band(t: &Tokens) -> impl Fn(&Theme) -> container::Style {
    let (b, h, w) = (t.raised, t.hairline, t.hair);
    move |_| container::Style { background: Some(Background::Color(b)), border: Border { color: h, width: w, radius: radius::BTN.into() }, ..Default::default() }
}

/// A 1 px line (a path between two nodes).
pub fn rule(t: &Tokens) -> impl Fn(&Theme) -> container::Style {
    let c = t.line_strong;
    move |_| container::Style { background: Some(Background::Color(c)), ..Default::default() }
}

/// The highlighted node of a visual: a 1.5 px outline in its status colour.
pub fn outlined(t: &Tokens, c: Color) -> impl Fn(&Theme) -> container::Style {
    let bg = t.bg;
    move |_| container::Style { background: Some(Background::Color(bg)), border: Border { color: c, width: 1.5, radius: radius::BTN.into() }, ..Default::default() }
}

/// The one elevation: menus, palette, dialogs, toasts, tooltips.
pub fn floating(t: &Tokens) -> impl Fn(&Theme) -> container::Style {
    let (b, h, sh, fg, w) = (t.popover, t.popover_line, t.shadow, t.text, t.hair);
    move |_| container::Style {
        background: Some(Background::Color(b)),
        text_color: Some(fg),
        border: Border { color: h, width: w, radius: radius::CARD.into() },
        shadow: Shadow { color: sh, offset: iced::Vector::new(0.0, 8.0), blur_radius: 24.0 },
        ..Default::default()
    }
}

/// Flat icon / text button: transparent, hover fill, optional "on" fill; disabled at 40 %.
pub fn ghost(t: &Tokens, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (text, hover, sel) = (t.text, t.hover, t.selected);
    move |_, st| {
        let bgc = match (on, st) {
            (true, _) => Some(sel),
            (_, button::Status::Hovered) => Some(hover),
            (_, button::Status::Pressed) => Some(sel),
            _ => None,
        };
        let fg = if matches!(st, button::Status::Disabled) { alpha(text, 0.4) } else { text };
        button::Style { background: bgc.map(Background::Color), text_color: fg, border: border::rounded(radius::BTN), ..Default::default() }
    }
}

/// A text link: no fill; the caller underlines on hover through `ui::link`.
pub fn link_btn(t: &Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let l = t.link;
    move |_, st| button::Style { text_color: if matches!(st, button::Status::Disabled) { alpha(l, 0.4) } else { l }, ..Default::default() }
}

/// A sidebar / list row. `cursor`: the keyboard cursor (the focus ring).
pub fn row_style(t: &Tokens, selected: bool, cursor: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (text, hover, sel, ring) = (t.text, t.hover, t.selected, t.focus);
    move |_, st| {
        let bgc = if selected {
            Some(sel)
        } else if matches!(st, button::Status::Hovered | button::Status::Pressed) {
            Some(hover)
        } else {
            None
        };
        button::Style {
            background: bgc.map(Background::Color),
            text_color: text,
            border: Border { color: if cursor { ring } else { Color::TRANSPARENT }, width: if cursor { 2.0 } else { 0.0 }, radius: radius::BTN.into() },
            ..Default::default()
        }
    }
}

/// The neutral primary button: inverted (text-colour fill). The accent is not used here.
pub fn primary(t: &Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (a, fg) = (t.text, t.bg);
    move |_, st| {
        let (bgc, f) = match st {
            button::Status::Disabled => (alpha(a, 0.4), alpha(fg, 0.9)),
            button::Status::Hovered => (alpha(a, 0.86), fg),
            button::Status::Pressed => (alpha(a, 0.76), fg),
            _ => (a, fg),
        };
        button::Style { background: Some(Background::Color(bgc)), text_color: f, border: border::rounded(radius::BTN), ..Default::default() }
    }
}

/// The ghost secondary button: a strong-line outline, hover fill.
pub fn secondary(t: &Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (h, p, text, b, w) = (t.hover, t.selected, t.text, t.line_strong, t.hair);
    move |_, st| {
        let (bgc, fg, bc) = match st {
            button::Status::Disabled => (None, alpha(text, 0.4), alpha(b, 0.4)),
            button::Status::Hovered => (Some(h), text, b),
            button::Status::Pressed => (Some(p), text, b),
            _ => (None, text, b),
        };
        button::Style { background: bgc.map(Background::Color), text_color: fg, border: Border { color: bc, width: w, radius: radius::BTN.into() }, ..Default::default() }
    }
}

pub fn danger(t: &Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (r, fg) = (t.red, Color::WHITE);
    move |_, st| {
        let bgc = match st {
            button::Status::Disabled => alpha(r, 0.4),
            button::Status::Hovered => alpha(r, 0.88),
            button::Status::Pressed => alpha(r, 0.78),
            _ => r,
        };
        button::Style { background: Some(Background::Color(bgc)), text_color: fg, border: border::rounded(radius::BTN), ..Default::default() }
    }
}

/// The window close button: an error fill on hover.
pub fn close_btn(t: &Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (r, text) = (t.red, t.text);
    move |_, st| {
        let hot = matches!(st, button::Status::Hovered | button::Status::Pressed);
        button::Style { background: hot.then_some(Background::Color(r)), text_color: if hot { Color::WHITE } else { text }, border: border::rounded(radius::BTN), ..Default::default() }
    }
}

/// The composer's round send button: accent when it can send, faint otherwise.
pub fn send(t: &Tokens) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (a, faint, fg) = (t.accent, t.selected, t.on_accent);
    move |_, st| {
        let bgc = match st {
            button::Status::Disabled => faint,
            button::Status::Hovered => alpha(a, 0.88),
            button::Status::Pressed => alpha(a, 0.78),
            _ => a,
        };
        button::Style { background: Some(Background::Color(bgc)), text_color: fg, border: border::rounded(radius::FULL), ..Default::default() }
    }
}

/// A segmented control's track (sidebar colour, radius 8).
pub fn seg_track(t: &Tokens) -> impl Fn(&Theme) -> container::Style {
    let s = t.sidebar;
    let h = t.hairline;
    let (dark, w) = (t.dark, t.hair);
    move |_| container::Style { background: Some(Background::Color(s)), border: Border { color: if dark { Color::TRANSPARENT } else { h }, width: w, radius: radius::BTN.into() }, ..Default::default() }
}

/// A segment: the selected one is lifted (bg.main in light, selected in dark).
pub fn seg_item(t: &Tokens, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let (text, hover, lift, line, dark, w) = (t.text, t.hover, if t.dark { t.selected } else { t.bg }, t.hairline, t.dark, t.hair);
    move |_, st| {
        let bgc = if on {
            Some(lift)
        } else if matches!(st, button::Status::Hovered | button::Status::Pressed) {
            Some(hover)
        } else {
            None
        };
        let border = Border { color: if on && !dark { line } else { Color::TRANSPARENT }, width: w, radius: radius::SMALL.into() };
        button::Style { background: bgc.map(Background::Color), text_color: text, border, ..Default::default() }
    }
}

/// Text fields: field fill, no border; a strong line while focused (no accent: the ring is
/// for keyboard focus of rows and buttons).
pub fn input(t: &Tokens) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    let (c, b, text, faint, sel, w) = (t.composer, t.line_strong, t.text, t.faint, t.sel, t.hair);
    move |_, st| {
        let focused = matches!(st, text_input::Status::Focused { .. });
        let disabled = matches!(st, text_input::Status::Disabled);
        text_input::Style {
            background: Background::Color(if disabled { alpha(c, 0.4) } else { c }),
            border: Border { color: if focused { b } else { Color::TRANSPARENT }, width: w, radius: radius::BTN.into() },
            icon: faint,
            placeholder: faint,
            value: if disabled { alpha(text, 0.4) } else { text },
            selection: sel,
        }
    }
}

/// The composer's field: like `input` but borderless even when focused (the composer's own
/// container carries the fill and radius 16).
pub fn bare_input(t: &Tokens) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    let (text, faint, sel) = (t.text, t.faint, t.sel);
    move |_, _| text_input::Style { background: Background::Color(Color::TRANSPARENT), border: Border::default(), icon: faint, placeholder: faint, value: text, selection: sel }
}

/// Scrollbars: 6 px, 2 px margin, transparent rail; the thumb is the strong line at 35 %,
/// 70 % on hover or drag.
pub fn scroll(t: &Tokens) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    let l = t.line_strong;
    let pop = t.popover;
    move |_, st| {
        let (hv, hh) = match st {
            scrollable::Status::Hovered { is_vertical_scrollbar_hovered: v, is_horizontal_scrollbar_hovered: h, .. } => (v, h),
            scrollable::Status::Dragged { is_vertical_scrollbar_dragged: v, is_horizontal_scrollbar_dragged: h, .. } => (v, h),
            _ => (false, false),
        };
        let rail = |hot: bool| scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller { background: Background::Color(alpha(l, if hot { 0.70 } else { 0.35 })), border: border::rounded(3.0) },
        };
        scrollable::Style {
            container: container::Style::default(),
            vertical_rail: rail(hv),
            horizontal_rail: rail(hh),
            gap: None,
            auto_scroll: scrollable::AutoScroll { background: Background::Color(pop), border: border::rounded(radius::FULL).width(1.0).color(l), shadow: Shadow::default(), icon: l },
        }
    }
}

/// The scrollbar geometry that goes with [`scroll`].
pub fn scrollbar() -> scrollable::Scrollbar {
    scrollable::Scrollbar::new().width(6).scroller_width(6).margin(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scrim dims white to ~80 % (light) / ~60 % (dark) once blended in linear light, the
    /// way the wgpu renderer does it on an sRGB surface.
    #[test]
    fn scrim_is_perceptual() {
        let to_lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        let to_srgb = |v: f32| if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        let over_white = |c: Color| to_srgb((1.0 - c.a) * to_lin(1.0));
        let (d, l) = (Tokens::dark().scrim, Tokens::light().scrim);
        assert!((over_white(d) - 0.60).abs() < 0.03, "dark {}", over_white(d));
        assert!((over_white(l) - 0.80).abs() < 0.03, "light {}", over_white(l));
        // Mid grey too (the dark surfaces are near the knee of the curve).
        let g = 0.5;
        let dimmed = to_srgb((1.0 - d.a) * to_lin(g));
        assert!((dimmed / g - 0.60).abs() < 0.05, "{dimmed}");
    }

    /// The visual language on the app's own tokens: every status mark 3:1 on the background,
    /// bands visible, and the colour-blind distances of `hk_ui::viz` still hold with the theme's
    /// success and accent colours.
    #[test]
    fn viz_style_on_the_theme_tokens() {
        use hk_ui::viz::color::{contrast as wcag, delta_e, simulate, CVDS};
        use hk_ui::viz::Status;
        for t in [Tokens::dark(), Tokens::light()] {
            let v = viz_style(&t);
            for s in Status::ALL {
                assert!(wcag(v.rgb(s), v.bg) >= 3.0, "{s:?} on {} bg", if t.dark { "dark" } else { "light" });
            }
            assert!(wcag(v.band, v.bg) >= 1.08, "bands vanish");
            for (a, b) in [(Status::Promoted, Status::Failed), (Status::Refuted, Status::Failed), (Status::Failed, Status::Running), (Status::Blocked, Status::Failed)] {
                for k in CVDS {
                    assert!(delta_e(simulate(v.rgb(a), k), simulate(v.rgb(b), k)) >= 10.0, "{a:?}/{b:?} {k:?}");
                }
            }
        }
    }

    #[test]
    fn contrast_checked() {
        for t in [Tokens::dark(), Tokens::light()] {
            let th = if t.dark { "dark" } else { "light" };
            // Text: 4.5:1 on every surface it sits on.
            for (name, fg, bgc) in [
                ("text/bg", t.text, t.bg),
                ("text/sidebar", t.text, t.sidebar),
                ("text/selected", t.text, t.selected),
                ("text/popover", t.text, t.popover),
                ("text/field", t.text, t.composer),
                ("text2/bg", t.text2, t.bg),
                ("text2/sidebar", t.text2, t.sidebar),
                ("muted/bg", t.muted, t.bg),
                ("muted/sidebar", t.muted, t.sidebar),
                ("muted/hover", t.muted, t.hover),
                ("muted/popover", t.muted, t.popover),
                ("link/bg", t.link, t.bg),
                ("info/sidebar", t.info, t.sidebar),
                ("inverted button", t.bg, t.text),
            ] {
                assert!(contrast(fg, bgc) >= 4.5, "{th} {name}: {:.2}", contrast(fg, bgc));
            }
            // UI colours (icons, status words, the focus ring, placeholders): 3:1.
            for (name, fg, bgc) in [
                ("accent/bg", t.accent, t.bg),
                ("accent/sidebar", t.accent, t.sidebar),
                ("good/bg", t.good, t.bg),
                ("red/bg", t.red, t.bg),
                ("warn/bg", t.warn, t.bg),
                ("warn/sidebar", t.warn, t.sidebar),
                ("faint/bg", t.faint, t.bg),
                ("diff_add/bg", t.diff_add, t.bg),
                ("on_accent/accent", t.on_accent, t.accent),
            ] {
                assert!(contrast(fg, bgc) >= 3.0, "{th} {name}: {:.2}", contrast(fg, bgc));
            }
            // Text hierarchy: primary > secondary > muted > faint.
            assert!(contrast(t.text, t.bg) > contrast(t.text2, t.bg));
            assert!(contrast(t.text2, t.bg) > contrast(t.muted, t.bg));
            assert!(contrast(t.muted, t.bg) > contrast(t.faint, t.bg));
            // Surfaces are distinguishable from the main background.
            for (name, c) in [("hover", t.hover), ("selected", t.selected), ("hairline", t.hairline), ("line_strong", t.line_strong)] {
                assert!(contrast(c, t.bg) > 1.1, "{th} {name} vs bg: {:.2}", contrast(c, t.bg));
            }
            assert!(contrast(t.line_strong, t.bg) > contrast(t.hairline, t.bg));
            // Selection and focus derive from link and accent.
            assert_eq!(Color { a: 1.0, ..t.sel }, t.link);
            assert_eq!(Color { a: 1.0, ..t.focus }, t.accent);
        }
    }

    #[test]
    fn overrides_and_settings() {
        let mut t = Tokens::dark();
        t.apply_overrides("accent = \"#00ff00\"\nbogus = \"#ffffff\"\ntext = \"nope\"\nwarning = \"#112233\"\nline_strong = \"#445566\"\n");
        assert_eq!(t.accent, Color::from_rgb8(0, 255, 0));
        assert_eq!(t.focus, alpha(Color::from_rgb8(0, 255, 0), 0.70));
        assert_eq!(t.text, Tokens::dark().text);
        assert_eq!((t.warn, t.amber), (Color::from_rgb8(0x11, 0x22, 0x33), Color::from_rgb8(0x11, 0x22, 0x33)));
        assert_eq!((t.line_strong, t.border), (Color::from_rgb8(0x44, 0x55, 0x66), Color::from_rgb8(0x44, 0x55, 0x66)));
        let mut s = Settings::default();
        s.appearance.theme = "light".into();
        s.appearance.density = "compact".into();
        let t = Tokens::from_settings(&s, true);
        assert!(!t.dark);
        assert_eq!(t.row, 36.0);
        // The type scale from the default text size.
        assert_eq!((t.body, t.size, t.small, t.label, t.section, t.metric, t.title), (16.0, 14.0, 13.0, 12.0, 16.0, 20.0, 22.0));
        assert_eq!(t.num_font, Font::with_name(NUM_FONT));
        s.appearance.theme = "system".into();
        s.appearance.density = "default".into();
        let t = Tokens::from_settings(&s, true);
        assert!(t.dark);
        assert_eq!(t.row, 44.0);
        assert_eq!(family("Inter"), family("Inter"));
        // Font overrides keep working.
        s.appearance.ui_font = "Noto Serif".into();
        s.appearance.mono_font = "Fira Code".into();
        let t = Tokens::from_settings(&s, true);
        assert_eq!((t.ui, t.mono), (Font::with_name("Noto Serif"), Font::with_name("Fira Code")));
    }

    #[test]
    fn transcript_style_maps_tokens() {
        let s = Settings::default();
        for t in [Tokens::dark(), Tokens::light()] {
            let st = t.transcript_style(&s);
            assert_eq!((st.body_font, st.num_font, st.mono_font), (t.ui, t.num_font, t.mono));
            assert_eq!(st.selection, t.sel);
            assert_eq!(st.inline_code, t.text, "inline code is neutral");
            assert_eq!(st.inline_code_bg, t.raised);
            assert_eq!(st.card_border, Color::TRANSPARENT, "result cards are boxless");
            assert_eq!(Color { a: 1.0, ..st.find_current }, t.accent);
            assert_eq!(st.column_width, 890.0);
        }
    }

    #[test]
    fn bundled_fonts_are_present() {
        for f in FONTS {
            assert!(f.len() > 10_000 && &f[..4] == b"\0\x01\0\0", "a TrueType font");
        }
    }
}
