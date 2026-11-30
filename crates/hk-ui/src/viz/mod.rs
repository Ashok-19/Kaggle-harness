//! The app's visual language (docs/app-visual.md §1.1 and "Revisions after review"): one status
//! table (a glyph shape and a colour per status, so status is never colour alone), competition
//! monograms on neutral fills, real hatching geometry, and the drawing helpers every visual
//! shares. Pure geometry is tested; drawing uses quads plus the feathered meshes of
//! [`crate::motion::stroke_mesh`] (no new crate). Theme-agnostic: the app passes a [`VizStyle`].
//!
//! Layer order: within one iced layer, quads draw under meshes, so a hover or selection ring
//! (a quad) is drawn in its own `with_layer` above the glyphs ([`ring`]).
//!
//! Nothing here animates: a running glyph is a static ring, so a visual costs 0 frames idle.

pub mod color;
pub mod strip;

use crate::motion::stroke_mesh;
use iced::advanced::graphics::mesh::{Indexed, Mesh, Renderer as MeshRenderer, SolidVertex2D};
use iced::advanced::renderer::{self, Quad};
use iced::{Border, Color, Point, Rectangle, Size, Transformation};

/// The smallest glyph (review: at least 10 px). Hubs are 14.
pub const GLYPH: f32 = 10.0;
pub const HUB: f32 = 14.0;

/// An outcome, in the one table every visual uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Status {
    /// Was champion (the promoted line).
    Promoted,
    Banked,
    /// Scored, not better.
    NoGain,
    /// A dead end with a measured number (worker_refuted).
    Refuted,
    Blocked,
    /// Lint, smoke, run, score mismatch or worker failure.
    Failed,
    /// Stopped by the user.
    Stopped,
    Running,
    Queued,
    /// An LB probe.
    Probe,
    /// A polish run (the polish lane re-running a program with a new seed) that didn't promote.
    Polish,
}

impl Status {
    pub const ALL: [Status; 11] = [Status::Promoted, Status::Banked, Status::NoGain, Status::Refuted, Status::Blocked, Status::Failed, Status::Stopped, Status::Running, Status::Queued, Status::Probe, Status::Polish];

    pub fn word(self) -> &'static str {
        match self {
            Status::Promoted => "Promoted",
            Status::Banked => "Banked",
            Status::NoGain => "No gain",
            Status::Refuted => "Refuted",
            Status::Blocked => "Blocked",
            Status::Failed => "Failed",
            Status::Stopped => "Stopped",
            Status::Running => "Running",
            Status::Queued => "Queued",
            Status::Probe => "LB probe",
            Status::Polish => "Polish",
        }
    }

    pub fn shape(self) -> Shape {
        match self {
            Status::Promoted => Shape::SquareHalo,
            Status::Banked => Shape::Square,
            Status::NoGain => Shape::HollowSquare,
            Status::Refuted => Shape::SquareX,
            Status::Blocked => Shape::SquareBar,
            Status::Failed => Shape::Diamond,
            Status::Stopped => Shape::Circle,
            Status::Running => Shape::Ring,
            Status::Queued => Shape::DashedSquare,
            Status::Probe => Shape::Plus,
            Status::Polish => Shape::Triangle,
        }
    }
}

/// Glyph shapes: one per status, never shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    SquareHalo,
    Square,
    HollowSquare,
    SquareX,
    SquareBar,
    Diamond,
    Circle,
    Ring,
    DashedSquare,
    Plus,
    Triangle,
}

/// Colours and sizes from the app's theme tokens (sRGB bytes, so the palette tests can check
/// contrast and colour-vision distances on the exact values drawn).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VizStyle {
    pub dark: bool,
    pub bg: [u8; 3],
    /// Bands and competition fills (`bg.raised`, full strength: visible in light too).
    pub band: [u8; 3],
    pub hairline: [u8; 3],
    pub text: [u8; 3],
    pub muted: [u8; 3],
    pub faint: [u8; 3],
    pub success: [u8; 3],
    pub blue: [u8; 3],
    pub violet: [u8; 3],
    pub amber: [u8; 3],
    pub pink: [u8; 3],
    pub teal: [u8; 3],
    /// Polish runs only.
    pub sky: [u8; 3],
    pub accent: [u8; 3],
    /// One device pixel in logical units (1 / zoom): the mesh feather.
    pub px: f32,
}

impl VizStyle {
    /// The default palettes (docs/app-restyle.md tokens; muted Okabe-Ito hues). Each status
    /// colour means one thing: pink only "failed", amber only "blocked", violet only
    /// "refuted" (review fix: refuted and failed were both pink). The pink is lighter (dark) or
    /// darker (light) than the amber and the accent, so tritanopes still tell them apart.
    pub fn new(dark: bool) -> VizStyle {
        if dark {
            VizStyle { dark, bg: [0x19, 0x19, 0x19], band: [0x25, 0x25, 0x25], hairline: [0x30, 0x2f, 0x30], text: [0xef, 0xef, 0xef], muted: [0x9c, 0x9c, 0x9c], faint: [0x73, 0x73, 0x73], success: [0x6f, 0xbf, 0x86], blue: [0x6f, 0x9e, 0xf5], violet: [0xa9, 0x8e, 0xe0], amber: [0xd6, 0xa6, 0x45], pink: [0xf5, 0xb8, 0xd2], teal: [0x4f, 0xb3, 0x9a], sky: [0x63, 0xb8, 0xd9], accent: [0xe1, 0x70, 0x51], px: 1.0 }
        } else {
            VizStyle { dark, bg: [0xff, 0xff, 0xff], band: [0xf2, 0xf2, 0xf1], hairline: [0xe6, 0xe6, 0xe3], text: [0x1a, 0x1a, 0x19], muted: [0x6b, 0x6b, 0x67], faint: [0x8f, 0x8f, 0x8a], success: [0x2e, 0x7d, 0x4f], blue: [0x25, 0x63, 0xc9], violet: [0x6e, 0x52, 0xb8], amber: [0x8a, 0x5d, 0x00], pink: [0x7d, 0x24, 0x56], teal: [0x1f, 0x7a, 0x63], sky: [0x1b, 0x6f, 0x8f], accent: [0xc2, 0x5a, 0x3a], px: 1.0 }
        }
    }

    pub fn rgb(&self, s: Status) -> [u8; 3] {
        match s {
            Status::Promoted => self.success,
            Status::Banked => self.blue,
            Status::NoGain | Status::Stopped => self.muted,
            Status::Refuted => self.violet,
            Status::Blocked => self.amber,
            Status::Failed => self.pink,
            Status::Running => self.accent,
            Status::Queued => self.faint,
            Status::Probe => self.teal,
            Status::Polish => self.sky,
        }
    }

    pub fn color(&self, s: Status) -> Color {
        c(self.rgb(s))
    }
}

pub fn c(v: [u8; 3]) -> Color {
    Color::from_rgb8(v[0], v[1], v[2])
}

// ---------- geometry (pure) ----------

/// The 45° hatch lines inside `r`, `gap` apart (exact segments: no clipping needed). Used for
/// a second competition's fill and for waiting spans.
pub fn hatch_segments(r: Rectangle, gap: f32) -> Vec<(Point, Point)> {
    let gap = gap.max(2.0);
    let mut v = vec![];
    // Lines x − y = k for k from (left − bottom) to (right − top), each clipped to the box.
    let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.width, r.y + r.height);
    let mut k = x0 - y1 + gap * 0.5;
    while k < x1 - y0 {
        // Points (x, x − k): y within [y0, y1] and x within [x0, x1].
        let xa = (y0 + k).max(x0);
        let xb = (y1 + k).min(x1);
        if xb > xa {
            v.push((Point::new(xa, xa - k), Point::new(xb, xb - k)));
        }
        k += gap;
    }
    v
}

/// A competition's monogram: two letters from its slug ("titanic" → "TI", "s5e3" → "S5",
/// "house-prices" → "HP").
pub fn monogram(slug: &str) -> String {
    let parts: Vec<&str> = slug.split(['-', '_', ' ']).filter(|p| !p.is_empty()).collect();
    let up = |s: &str, n: usize| s.chars().filter(|c| c.is_alphanumeric()).take(n).collect::<String>().to_uppercase();
    match parts.as_slice() {
        [] => "?".into(),
        [one] => up(one, 2),
        [a, b, ..] => format!("{}{}", up(a, 1), up(b, 1)),
    }
}

/// Fill of the `i`-th competition shown together: neutral for the first, neutral plus hatching
/// for the second, and so on alternating (never a status colour). True = hatched.
pub fn comp_hatched(i: usize) -> bool {
    i % 2 == 1
}

// ---------- drawing ----------

fn quad<R: renderer::Renderer>(r: &mut R, b: Rectangle, fill: Color, radius: f32, border: Option<(f32, Color)>) {
    let (bw, bc) = border.unwrap_or((0.0, Color::TRANSPARENT));
    r.fill_quad(Quad { bounds: b, border: Border { radius: radius.into(), width: bw, color: bc }, ..Quad::default() }, fill);
}

/// Several open polylines as one mesh, in coordinates relative to `origin`.
fn lines_mesh(origin: Point, lines: &[Vec<Point>], width: f32, px: f32, col: Color) -> Indexed<SolidVertex2D> {
    let mut out = Indexed { vertices: vec![], indices: vec![] };
    for l in lines {
        let local: Vec<Point> = l.iter().map(|p| Point::new(p.x - origin.x, p.y - origin.y)).collect();
        let m = stroke_mesh(&local, width, px, col);
        let base = out.vertices.len() as u32;
        out.vertices.extend(m.vertices);
        out.indices.extend(m.indices.into_iter().map(|i| i + base));
    }
    out
}

/// Draw polylines (feathered meshes) clipped to `clip`.
pub fn draw_lines<R: renderer::Renderer + MeshRenderer>(r: &mut R, clip: Rectangle, lines: &[Vec<Point>], width: f32, px: f32, col: Color) {
    if lines.is_empty() {
        return;
    }
    let origin = Point::new(clip.x.floor(), clip.y.floor());
    let buffers = lines_mesh(origin, lines, width, px, col);
    if buffers.indices.is_empty() {
        return;
    }
    r.draw_mesh(Mesh::Solid { buffers, transformation: Transformation::translate(origin.x, origin.y), clip_bounds: Rectangle::new(Point::new(clip.x - origin.x, clip.y - origin.y), clip.size()) });
}

/// Hatch `rect` with 1 px lines (real geometry).
pub fn hatch<R: renderer::Renderer + MeshRenderer>(r: &mut R, rect: Rectangle, gap: f32, px: f32, col: Color) {
    let lines: Vec<Vec<Point>> = hatch_segments(rect, gap).into_iter().map(|(a, b)| vec![a, b]).collect();
    draw_lines(r, Rectangle::new(Point::new(rect.x - 2.0, rect.y - 2.0), Size::new(rect.width + 4.0, rect.height + 4.0)), &lines, 1.0, px, col);
}

/// One status glyph of `size` (≥ [`GLYPH`]) centred at `at`. `bg` cuts the halo and fills the
/// hollow shapes so they read over lines.
pub fn glyph<R: renderer::Renderer + MeshRenderer>(r: &mut R, st: Status, at: Point, size: f32, s: &VizStyle) {
    draw_shape(r, st.shape(), s.color(st), at, size, s);
}

/// Any shape in any colour (a check's pass mark, a skipped step): the same drawing as [`glyph`].
pub fn draw_shape<R: renderer::Renderer + MeshRenderer>(r: &mut R, shape: Shape, col: Color, at: Point, size: f32, s: &VizStyle) {
    let size = size.max(GLYPH);
    let bg = c(s.bg);
    let h = size / 2.0;
    let sq = Rectangle::new(Point::new((at.x - h).round(), (at.y - h).round()), Size::new(size.round(), size.round()));
    let stroke = (size / 7.0).clamp(1.25, 2.0);
    let inset = |d: f32| Rectangle::new(Point::new(sq.x + d, sq.y + d), Size::new(sq.width - 2.0 * d, sq.height - 2.0 * d));
    let clip = Rectangle::new(Point::new(sq.x - 4.0, sq.y - 4.0), Size::new(sq.width + 8.0, sq.height + 8.0));
    match shape {
        Shape::SquareHalo => {
            // The halo: a ring 2 px out, then the filled square.
            quad(r, Rectangle::new(Point::new(sq.x - 2.5, sq.y - 2.5), Size::new(sq.width + 5.0, sq.height + 5.0)), Color::TRANSPARENT, 2.5, Some((1.0, col)));
            quad(r, sq, col, 1.5, None);
        }
        Shape::Square => quad(r, sq, col, 1.5, None),
        Shape::HollowSquare => quad(r, sq, bg, 1.5, Some((stroke, col))),
        Shape::SquareX => {
            quad(r, sq, bg, 1.5, Some((stroke, col)));
            let i = inset(2.5);
            draw_lines(r, clip, &[vec![Point::new(i.x, i.y), Point::new(i.x + i.width, i.y + i.height)], vec![Point::new(i.x + i.width, i.y), Point::new(i.x, i.y + i.height)]], stroke, s.px, col);
        }
        Shape::SquareBar => {
            quad(r, sq, bg, 1.5, Some((stroke, col)));
            let i = inset(2.5);
            quad(r, Rectangle::new(Point::new(i.x, at.y - stroke / 2.0), Size::new(i.width, stroke)), col, 0.0, None);
        }
        Shape::Diamond => {
            let d = h + 0.5;
            let pts = vec![Point::new(at.x, at.y - d), Point::new(at.x + d, at.y), Point::new(at.x, at.y + d), Point::new(at.x - d, at.y), Point::new(at.x, at.y - d)];
            draw_lines(r, clip, &[pts], stroke, s.px, col);
        }
        Shape::Circle => quad(r, sq, bg, h, Some((stroke, col))),
        Shape::Ring => {
            quad(r, sq, bg, h, Some((stroke, col)));
            quad(r, inset(h * 0.55), col, h, None);
        }
        Shape::DashedSquare => {
            // Four short sides with gaps at the corners.
            let g = size * 0.2;
            let (x0, y0, x1, y1) = (sq.x, sq.y, sq.x + sq.width, sq.y + sq.height);
            for b in [
                Rectangle::new(Point::new(x0 + g, y0), Size::new(sq.width - 2.0 * g, stroke)),
                Rectangle::new(Point::new(x0 + g, y1 - stroke), Size::new(sq.width - 2.0 * g, stroke)),
                Rectangle::new(Point::new(x0, y0 + g), Size::new(stroke, sq.height - 2.0 * g)),
                Rectangle::new(Point::new(x1 - stroke, y0 + g), Size::new(stroke, sq.height - 2.0 * g)),
            ] {
                quad(r, b, col, 0.0, None);
            }
        }
        Shape::Triangle => {
            let d = h + 0.5;
            let pts = vec![Point::new(at.x, at.y - d), Point::new(at.x + d, at.y + d * 0.8), Point::new(at.x - d, at.y + d * 0.8), Point::new(at.x, at.y - d)];
            draw_lines(r, clip, &[pts], stroke, s.px, col);
        }
        Shape::Plus => {
            let t = stroke + 0.5;
            quad(r, Rectangle::new(Point::new(sq.x, at.y - t / 2.0), Size::new(sq.width, t)), col, 0.0, None);
            quad(r, Rectangle::new(Point::new(at.x - t / 2.0, sq.y), Size::new(t, sq.height)), col, 0.0, None);
        }
    }
}

/// A hover or selection ring around a glyph, in its own layer so it draws above the meshes.
pub fn ring<R: renderer::Renderer>(r: &mut R, at: Point, size: f32, col: Color) {
    let h = size.max(GLYPH) / 2.0 + 4.0;
    let b = Rectangle::new(Point::new((at.x - h).round(), (at.y - h).round()), Size::new((2.0 * h).round(), (2.0 * h).round()));
    let layer = Rectangle::new(Point::new(b.x - 2.0, b.y - 2.0), Size::new(b.width + 4.0, b.height + 4.0));
    r.with_layer(layer, |r| quad(r, b, Color::TRANSPARENT, 4.0, Some((1.5, col))));
}

#[cfg(test)]
mod tests {
    use super::color::{contrast, delta_e, simulate, CVDS};
    use super::*;

    #[test]
    fn every_status_has_its_own_shape() {
        let shapes: std::collections::HashSet<Shape> = Status::ALL.iter().map(|s| s.shape()).collect();
        assert_eq!(shapes.len(), Status::ALL.len(), "status is never colour alone");
    }

    /// Each status colour means one thing, and the pairs that must never be confused stay apart
    /// for every colour-vision deficiency (CIEDE2000 ≥ 10), in both themes.
    #[test]
    fn palette_is_colour_blind_safe() {
        for dark in [true, false] {
            let s = VizStyle::new(dark);
            let coloured = [Status::Promoted, Status::Banked, Status::Refuted, Status::Blocked, Status::Failed, Status::Running, Status::Probe, Status::Polish];
            for (i, a) in coloured.iter().enumerate() {
                for b in &coloured[i + 1..] {
                    assert_ne!(s.rgb(*a), s.rgb(*b), "{a:?} and {b:?} share a colour (dark {dark})");
                }
            }
            let critical = [(Status::Promoted, Status::Refuted), (Status::Promoted, Status::Failed), (Status::Refuted, Status::Failed), (Status::Promoted, Status::Banked), (Status::Blocked, Status::Failed), (Status::Failed, Status::Running)];
            for (a, b) in critical {
                let (x, y) = (s.rgb(a), s.rgb(b));
                assert!(delta_e(x, y) >= 10.0, "{a:?}/{b:?} too close in normal vision (dark {dark}): {:.1}", delta_e(x, y));
                for k in CVDS {
                    let d = delta_e(simulate(x, k), simulate(y, k));
                    assert!(d >= 10.0, "{a:?}/{b:?} too close for {k:?} (dark {dark}): ΔE {d:.1}");
                }
            }
        }
    }

    /// Marks are at least 3:1 against the background; bands stay visible (≥ 1.08:1) in both themes.
    #[test]
    fn contrast_against_the_background() {
        for dark in [true, false] {
            let s = VizStyle::new(dark);
            for st in Status::ALL {
                let r = contrast(s.rgb(st), s.bg);
                assert!(r >= 3.0, "{st:?} {r:.2}:1 on the {} background", if dark { "dark" } else { "light" });
            }
            assert!(contrast(s.text, s.band) >= 4.5, "a monogram on its band");
            assert!(contrast(s.band, s.bg) >= 1.08, "the band vanishes (dark {dark}): {:.3}", contrast(s.band, s.bg));
        }
    }

    #[test]
    fn hatching_stays_inside_and_covers() {
        let r = Rectangle::new(Point::new(10.0, 20.0), Size::new(40.0, 12.0));
        let segs = hatch_segments(r, 4.0);
        assert!(segs.len() >= 10);
        for (a, b) in &segs {
            for p in [a, b] {
                assert!(p.x >= r.x - 1e-3 && p.x <= r.x + r.width + 1e-3 && p.y >= r.y - 1e-3 && p.y <= r.y + r.height + 1e-3, "{p:?} outside");
            }
            assert!(((b.x - a.x) - (b.y - a.y)).abs() < 1e-3, "45 degrees");
        }
        assert!(hatch_segments(Rectangle::new(Point::ORIGIN, Size::new(0.0, 5.0)), 4.0).is_empty());
    }

    #[test]
    fn monograms() {
        assert_eq!(monogram("titanic"), "TI");
        assert_eq!(monogram("house-prices"), "HP");
        assert_eq!(monogram("s5e3"), "S5");
        assert_eq!(monogram(""), "?");
        assert!(!comp_hatched(0) && comp_hatched(1));
    }
}
