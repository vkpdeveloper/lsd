//! Styles that fit the user's terminal theme. Text keeps the terminal's own
//! colors. The accent is the cursor color when that is a real color, as Leaf
//! does, else the theme's ANSI blue. When the terminal tells us its
//! background, surfaces (sidebar, pills, bars) are the background tinted
//! toward the accent; otherwise everything falls back to attributes that need
//! no RGB.

use ratatui::style::{Color, Modifier, Style};

use crate::halfblock;
use crate::term::{Colors, Rgb};

pub struct Theme {
    /// The sidebar, bars and panels: a faint surface.
    pub chrome: Style,
    /// Pills, the inactive selection and the surface behind a selected icon.
    pub soft: Style,
    /// Every other row in the list view.
    pub stripe: Style,
    /// The selection: a wash of the accent behind the normal text.
    pub sel: Style,
    /// Accent text, for marks and the current place.
    pub accent: Style,
    /// Secondary text.
    pub dim: Style,
    /// Separators and placeholders.
    pub faint: Style,
    pub error: Style,
    /// Added and removed lines in a diff: a faint green or red wash over the
    /// background, or green and red text when the background is unknown.
    pub add: Style,
    pub del: Style,
    /// What fills the disk, one color per `df::Category`, in its order.
    pub parts: [Color; 9],
}

/// The colors of what fills the disk: apps, developer, photos, movies,
/// documents, music, system data, caches and the Trash.
const PARTS: [Rgb; 9] = [
    (88, 145, 245),
    (76, 195, 120),
    (235, 110, 170),
    (160, 110, 235),
    (70, 175, 225),
    (170, 200, 70),
    (140, 140, 150),
    (240, 150, 60),
    (230, 85, 80),
];

/// The accent when the terminal names none: a plain blue.
const BLUE: Rgb = (66, 135, 245);

impl Theme {
    /// The theme for `colors`, from `term::ask`, or the plain one when the
    /// terminal did not say.
    pub fn detect(colors: Option<Colors>, truecolor: bool) -> Theme {
        let Some(c) = colors else {
            return Theme::plain();
        };
        let rgb = |v: Rgb| {
            if truecolor {
                Color::Rgb(v.0, v.1, v.2)
            } else {
                Color::Indexed(halfblock::ansi256(v))
            }
        };
        let mix = |amount| rgb(c.mix(amount));
        let wash = |color: Rgb| {
            let amount = if c.is_dark() { 0.2 } else { 0.14 };
            rgb(blend(c.bg, color, amount))
        };
        let cursor = c.cursor.filter(|&cursor| is_accent(cursor, c.bg));
        let accent = cursor.or(c.blue).unwrap_or(BLUE);
        // A little of the text color makes a surface show on pure black or
        // white, and a little of the accent tints it to match the theme.
        let surface = |amount: f32| rgb(blend(c.mix(amount), accent, amount * 0.6));
        let tint = if c.is_dark() { 0.36 } else { 0.22 };
        Theme {
            chrome: Style::new().bg(surface(0.08)),
            soft: Style::new().bg(surface(0.16)),
            stripe: Style::new().bg(mix(0.025)),
            // The selection is a wash of the accent under the theme's own
            // text, softer than a solid bar.
            sel: Style::new()
                .bg(rgb(readable_wash(c, accent, tint)))
                .fg(rgb(c.fg)),
            // Color::Blue is the theme's blue even when it did not say which.
            accent: Style::new().fg(cursor.map_or(Color::Blue, rgb)),
            dim: Style::new().fg(mix(0.55)),
            faint: Style::new().fg(mix(0.3)),
            error: Style::new().fg(Color::Red),
            add: Style::new().bg(wash((63, 185, 80))),
            del: Style::new().bg(wash((248, 81, 73))),
            parts: PARTS.map(rgb),
        }
    }

    fn plain() -> Theme {
        Theme {
            chrome: Style::new(),
            soft: Style::new().add_modifier(Modifier::BOLD),
            stripe: Style::new(),
            // Reversed blue: blue background, text in the terminal's background color.
            sel: Style::new()
                .fg(Color::Blue)
                .add_modifier(Modifier::REVERSED),
            accent: Style::new().fg(Color::Blue),
            dim: Style::new().add_modifier(Modifier::DIM),
            faint: Style::new().add_modifier(Modifier::DIM),
            error: Style::new().fg(Color::Red),
            add: Style::new().fg(Color::Green),
            del: Style::new().fg(Color::Red),
            parts: [
                Color::Blue,
                Color::Green,
                Color::Magenta,
                Color::LightMagenta,
                Color::Cyan,
                Color::Yellow,
                Color::Gray,
                Color::LightRed,
                Color::Red,
            ],
        }
    }

    /// Background color of a style, for pictures drawn on a surface.
    pub fn bg_of(style: Style) -> Color {
        style.bg.unwrap_or(Color::Reset)
    }
}

/// Whether the cursor color `rgb` can be the accent: colorful, since cursors
/// are often just the text color or a gray, and readable on `bg`.
fn is_accent(rgb: Rgb, bg: Rgb) -> bool {
    let (r, g, b) = rgb;
    let chroma = r.max(g).max(b) - r.min(g).min(b);
    chroma >= 64 && contrast(rgb, bg) >= 3.0
}

/// The background washed `tint` of the way toward `color`, or less when the
/// text would no longer read well on it.
fn readable_wash(c: Colors, color: Rgb, tint: f32) -> Rgb {
    let mut tint = tint;
    while tint > 0.05 && contrast(blend(c.bg, color, tint), c.fg) < 4.5 {
        tint -= 0.04;
    }
    blend(c.bg, color, tint)
}

/// `amount` (0..=1) of the way from `a` to `b`.
fn blend(a: Rgb, b: Rgb, amount: f32) -> Rgb {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// WCAG contrast ratio between two colors.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let lum = |(r, g, b): Rgb| {
        let lin = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(color: Option<Color>) -> Rgb {
        match color {
            Some(Color::Rgb(r, g, b)) => (r, g, b),
            other => panic!("not an RGB color: {other:?}"),
        }
    }

    #[test]
    fn selection_keeps_text_readable() {
        let themes = [
            ((205, 214, 244), (30, 30, 46)),
            ((40, 40, 40), (255, 255, 255)),
            ((237, 237, 237), (0, 0, 0)),
        ];
        // Blues the theme names, none, and bright cursors that take the accent.
        let accents = [
            (None, Some((137, 180, 250))),
            (None, Some((0, 0, 200))),
            (None, None),
            (Some((255, 204, 0)), None),
            (Some((80, 250, 123)), None),
        ];
        for (fg, bg) in themes {
            for (cursor, blue) in accents {
                let colors = Colors {
                    fg,
                    bg,
                    cursor,
                    blue,
                };
                let sel = rgb(Theme::detect(Some(colors), true).sel.bg);
                assert!(contrast(sel, fg) >= 4.5, "{colors:?}");
            }
        }
    }

    #[test]
    fn the_cursor_is_the_accent_only_when_it_is_a_color() {
        let accent = |cursor| {
            let colors = Colors {
                fg: (237, 237, 237),
                bg: (0, 0, 0),
                cursor,
                blue: Some((82, 168, 255)),
            };
            Theme::detect(Some(colors), true).accent.fg
        };
        assert_eq!(accent(Some((255, 153, 7))), Some(Color::Rgb(255, 153, 7)));
        assert_eq!(
            accent(Some((237, 237, 237))),
            Some(Color::Blue),
            "text color"
        );
        assert_eq!(accent(Some((150, 160, 170))), Some(Color::Blue), "a gray");
        assert_eq!(
            accent(Some((0, 0, 255))),
            Some(Color::Blue),
            "unreadable on black"
        );
        assert_eq!(accent(None), Some(Color::Blue));
    }

    #[test]
    fn surfaces_show_on_black_and_white() {
        for (fg, bg) in [((237, 237, 237), (0, 0, 0)), ((0, 0, 0), (255, 255, 255))] {
            let colors = Colors {
                fg,
                bg,
                cursor: None,
                blue: None,
            };
            let t = Theme::detect(Some(colors), true);
            let (chrome, soft) = (rgb(t.chrome.bg), rgb(t.soft.bg));
            assert!(contrast(chrome, bg) >= 1.15, "{chrome:?} on {bg:?}");
            assert!(contrast(soft, chrome) >= 1.15, "{soft:?} on {chrome:?}");
        }
    }
}
