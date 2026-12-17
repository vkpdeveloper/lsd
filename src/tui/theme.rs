//! Styles that fit the user's terminal theme. Text keeps the terminal's own
//! colors. The accent is the cursor color when that is a real color, as Leaf
//! does, else the theme's ANSI blue. When the terminal tells us its
//! background, surfaces (sidebar, pills, bars) are the background tinted
//! toward the accent; otherwise everything falls back to attributes that need
//! no RGB.

use ratatui::style::{Color, Modifier, Style};

use crate::config::ColorRules;
use crate::entry::Entry;
use crate::glyph::{self, Class};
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
    files: [(Class, Color); 8],
    truecolor: bool,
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
            return Theme::plain(truecolor);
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
        let accent = cursor.or(c.palette[3]).unwrap_or(BLUE);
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
            files: file_colors(c, truecolor),
            truecolor,
        }
    }

    fn plain(truecolor: bool) -> Theme {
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
            files: [
                (Class::Folder, Color::Blue),
                (Class::App, Color::Green),
                (Class::Image, Color::Magenta),
                (Class::Video, Color::LightMagenta),
                (Class::Audio, Color::Cyan),
                (Class::Pdf, Color::LightRed),
                (Class::Archive, Color::Red),
                (Class::Code, Color::Yellow),
            ],
            truecolor,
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

    /// An explicit color is the user's choice, even at low contrast.
    pub fn file_color(&self, entry: &Entry, rules: &ColorRules) -> Option<Color> {
        let class = glyph::class(entry);
        match rules.get(class, &entry.name) {
            Some(Color::Reset) => None,
            Some(Color::Rgb(r, g, b)) if !self.truecolor => {
                Some(Color::Indexed(halfblock::ansi256((r, g, b))))
            }
            Some(color) => Some(color),
            None => self
                .files
                .iter()
                .find(|(k, _)| *k == class)
                .map(|&(_, c)| c),
        }
    }

    /// Only the focused pane shows the selection's accent.
    pub fn unfocused(&self) -> Theme {
        Theme {
            sel: self.soft,
            ..*self
        }
    }

    /// Background color of a style, for pictures drawn on a surface.
    pub fn bg_of(style: Style) -> Color {
        style.bg.unwrap_or(Color::Reset)
    }
}

/// Use the terminal's hues wherever available. Mix two more for video and
/// PDF. Plain text and unrecognized files keep the regular foreground.
fn file_colors(c: Colors, truecolor: bool) -> [(Class, Color); 8] {
    let [red, green, yellow, blue, magenta, cyan] = c.palette;
    let red = red.unwrap_or((230, 85, 80));
    let green = green.unwrap_or((76, 195, 120));
    let yellow = yellow.unwrap_or((240, 190, 60));
    let blue = blue.unwrap_or(BLUE);
    let magenta = magenta.unwrap_or((235, 110, 170));
    let cyan = cyan.unwrap_or((70, 190, 210));

    let mut stripe = c.mix(0.025);
    if !truecolor {
        stripe = halfblock::indexed_rgb(halfblock::ansi256(stripe));
    }
    let readable = |rgb| contrast(rgb, c.bg) >= 4.5 && contrast(rgb, stripe) >= 4.5;

    // Rounding each shade independently can turn it gray, erase contrast
    // or give two types the same color. Pick from the readable colors once
    // per theme, removing each one as it is used.
    let mut available = Vec::new();
    if !truecolor {
        for index in 16..232 {
            let rgb @ (r, g, b) = halfblock::indexed_rgb(index);
            if (r != g || g != b) && readable(rgb) {
                available.push((index, rgb));
            }
        }
    }
    let pole = if c.is_dark() {
        (255, 255, 255)
    } else {
        (0, 0, 0)
    };
    let mut ink = |base| {
        let Some(target) = (0..=20)
            .map(|step| blend(base, pole, step as f32 / 20.0))
            .find(|&rgb| readable(rgb))
        else {
            return Color::Reset;
        };
        if truecolor {
            return Color::Rgb(target.0, target.1, target.2);
        }
        match available
            .iter()
            .enumerate()
            .min_by_key(|(_, (_, rgb))| halfblock::distance(target, *rgb))
        {
            Some((i, _)) => Color::Indexed(available.swap_remove(i).0),
            None => Color::Reset,
        }
    };
    [
        (Class::Folder, ink(blue)),
        (Class::App, ink(green)),
        (Class::Image, ink(magenta)),
        (Class::Audio, ink(cyan)),
        (Class::Archive, ink(red)),
        (Class::Code, ink(yellow)),
        (Class::Video, ink(blend(blue, magenta, 0.5))),
        (Class::Pdf, ink(blend(red, yellow, 0.5))),
    ]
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
    fn file_colors_keep_readable_hues_and_correct_low_contrast() {
        for (fg, bg) in [
            ((205, 214, 244), (30, 30, 46)),
            ((40, 40, 40), (255, 255, 255)),
        ] {
            let mut palette = [None; 6];
            palette[0] = Some(bg);
            palette[3] = Some(fg);
            let c = Colors {
                fg,
                bg,
                cursor: None,
                palette,
            };
            let th = Theme::detect(Some(c), true);
            for (class, color) in th.files {
                let ink = rgb(Some(color));
                if class == Class::Folder {
                    assert_eq!(ink, fg);
                }
                assert!(contrast(ink, bg) >= 4.5, "{class:?}");
                assert!(contrast(ink, rgb(th.stripe.bg)) >= 4.5, "{class:?}");
            }
        }
    }

    #[test]
    fn indexed_file_colors_stay_distinct_and_readable_after_rounding() {
        let c = Colors {
            fg: (52, 52, 52),
            bg: (250, 250, 250),
            cursor: None,
            palette: [
                None,
                Some((99, 180, 101)),
                Some((232, 174, 41)),
                None,
                None,
                None,
            ],
        };
        let th = Theme::detect(Some(c), false);
        let stripe = halfblock::indexed_rgb(halfblock::ansi256(c.mix(0.025)));
        let mut seen = std::collections::HashSet::new();
        for (class, color) in th.files {
            let Color::Indexed(index) = color else {
                panic!("{class:?}")
            };
            let rgb @ (r, g, b) = halfblock::indexed_rgb(index);
            assert!(seen.insert(index) && (r != g || g != b), "{class:?}");
            assert!(contrast(rgb, c.bg) >= 4.5 && contrast(rgb, stripe) >= 4.5);
        }
    }

    #[test]
    fn custom_file_colors_work_without_theme_replies() {
        let rules = crate::config::parse(None, "[colors]\ncode = \"#ff0000\"\n").colors;
        let file = Entry {
            name: "app.rs".into(),
            ..Entry::default()
        };
        let th = Theme::detect(None, false);
        assert_eq!(
            th.file_color(&file, &ColorRules::default()),
            Some(Color::Yellow)
        );
        assert_eq!(th.file_color(&file, &rules), Some(Color::Indexed(196)));
        assert_eq!(
            Theme::detect(None, true).file_color(&file, &rules),
            Some(Color::Rgb(255, 0, 0))
        );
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
                    palette: [None, None, None, blue, None, None],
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
                palette: [None, None, None, Some((82, 168, 255)), None, None],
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
                palette: [None; 6],
            };
            let t = Theme::detect(Some(colors), true);
            let (chrome, soft) = (rgb(t.chrome.bg), rgb(t.soft.bg));
            assert!(contrast(chrome, bg) >= 1.15, "{chrome:?} on {bg:?}");
            assert!(contrast(soft, chrome) >= 1.15, "{soft:?} on {chrome:?}");
        }
    }
}
