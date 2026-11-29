//! Visual tokens for the transcript (docs/app-design.md, dark theme).
//!
//! All sizes are logical pixels at 100 % zoom; [`Style::px`] applies the zoom. Changing any
//! field through [`crate::Transcript::set_style`] invalidates every shaped item (the cache key
//! carries a style generation), so colours baked into glyph attributes stay correct.

use iced::{color, Color, Font};

/// Colours used by code highlighting ([`crate::highlight`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxColors {
    pub plain: Color,
    pub keyword: Color,
    pub string: Color,
    pub comment: Color,
    pub number: Color,
    pub function: Color,
    pub ty: Color,
}

/// Everything the transcript needs to lay out and paint items.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub body_font: Font,
    pub mono_font: Font,
    /// Aligned numbers in result cards (a tabular-figures face; `tnum` is also requested).
    pub num_font: Font,
    /// Body text size and line pitch (17 px on a 28 px line by default).
    pub body_size: f32,
    pub body_line: f32,
    pub code_size: f32,
    pub code_line: f32,
    pub small_size: f32,
    pub h_sizes: [f32; 3],
    pub zoom: f32,

    pub background: Color,
    pub text: Color,
    pub muted: Color,
    pub link: Color,
    pub accent: Color,
    pub good: Color,
    pub bad: Color,
    pub inline_code: Color,
    pub inline_code_bg: Color,
    pub code_bg: Color,
    pub bubble: Color,
    pub card_border: Color,
    pub hairline: Color,
    pub selection: Color,
    pub find_match: Color,
    pub find_current: Color,
    pub pill_bg: Color,
    pub scrollbar: Color,
    /// The scrollbar thumb while hovered or dragged.
    pub scrollbar_hover: Color,
    pub syntax: SyntaxColors,

    /// Maximum text column width (890 px in the design).
    pub column_width: f32,
    pub user_max_width: f32,
    pub block_gap: f32,
    pub item_gap: f32,
    pub pad_top: f32,
    pub pad_bottom: f32,
    pub radius: f32,
    /// Word prefixes that turn `prefix` + digits into an id link (`exp-0042`, `E-142`).
    pub id_prefixes: Vec<&'static str>,
}

impl Style {
    /// The app-design.md dark theme.
    pub fn dark() -> Self {
        Style {
            body_font: Font::with_name("Noto Sans"),
            mono_font: Font::with_name("DejaVu Sans Mono"),
            num_font: Font::with_name("Noto Sans"),
            body_size: 17.0,
            body_line: 28.0,
            code_size: 14.0,
            code_line: 21.0,
            small_size: 13.0,
            h_sizes: [26.0, 22.0, 19.0],
            zoom: 1.0,
            background: color!(0x191919),
            text: color!(0xefefef),
            muted: color!(0x9c9c9c),
            link: color!(0x6f9ef5),
            accent: color!(0xe17051),
            good: color!(0x00ec3f),
            bad: color!(0xe17051),
            inline_code: color!(0xe6c07b),
            inline_code_bg: color!(0x2a2a2a),
            code_bg: color!(0x222222),
            bubble: color!(0x252525),
            card_border: color!(0x2c2c2c),
            hairline: color!(0x302f30),
            selection: Color { a: 0.55, ..color!(0x3a5a8c) },
            find_match: Color { a: 0.35, ..color!(0xd6b656) },
            find_current: Color { a: 0.75, ..color!(0xe17051) },
            pill_bg: color!(0x303030),
            scrollbar: color!(0x3a3a3a),
            scrollbar_hover: color!(0x9c9c9c),
            syntax: SyntaxColors {
                plain: color!(0xd4d4d4),
                keyword: color!(0xc586c0),
                string: color!(0xce9178),
                comment: color!(0x6a9955),
                number: color!(0xb5cea8),
                function: color!(0xdcdcaa),
                ty: color!(0x4ec9b0),
            },
            column_width: 890.0,
            user_max_width: 620.0,
            block_gap: 14.0,
            item_gap: 20.0,
            pad_top: 24.0,
            pad_bottom: 24.0,
            radius: 12.0,
            id_prefixes: vec!["exp-", "E-"],
        }
    }

    /// A logical size scaled by the zoom factor.
    #[inline]
    pub fn px(&self, v: f32) -> f32 {
        v * self.zoom
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::dark()
    }
}
