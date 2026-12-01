//! The window: top bar, sidebar, key hints, help, and the helpers every view
//! uses to put text and pictures into the buffer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Hit, Mode, Rename, View};
use super::extract;
use super::find;
use super::git;
use super::menu;
use super::pics::Pics;
use super::tabs;
use super::theme::Theme;
use super::views;
use super::work::Loader;
use crate::entry::Entry;
use crate::fmt;
use crate::git::Status;
use crate::glyph::{self, Icons};
use crate::places::{Place, PlaceKind};

pub struct Ctx<'a> {
    pub th: &'a Theme,
    pub pics: &'a mut Pics,
    pub load: &'a mut Loader,
    pub icons: Icons,
    /// The git status of the repository holding the current folder.
    pub git: Option<Arc<Status>>,
    /// False while the selection moves fast: previews leave out pictures,
    /// text and diffs until it stops.
    pub settled: bool,
}

const SIDEBAR_W: u16 = 22;

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    app.hits.clear();
    if area.width < 40 || area.height < 10 {
        text(
            buf,
            area.x,
            area.y,
            "Make the window larger",
            area.width,
            cx.th.dim,
        );
        return;
    }
    if matches!(app.mode, Mode::QuickLook) {
        match app.current().cloned() {
            Some(e) => return views::quick_look(buf, area, app, &e, cx),
            None => app.mode = Mode::Normal,
        }
    }
    if let Mode::Table(t) = &mut app.mode {
        return t.draw(buf, area, cx.th);
    }
    if let Mode::Db(x) = &mut app.mode {
        return x.draw(buf, area, cx.th);
    }
    if matches!(app.mode, Mode::Diff { full: true }) {
        match app.current().cloned() {
            Some(e) if git::full(buf, area, app, &e, cx) => return,
            _ => app.mode = Mode::Normal,
        }
    }

    // The top bar, the tabs row when there are tabs, the body, and the
    // footer on the last row.
    let top = Rect { height: 1, ..area };
    let hints_row = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    let tabs_h = u16::from(app.tabs.len() > 1);
    let mut body = Rect {
        y: area.y + 1 + tabs_h,
        height: area.height - 2 - tabs_h,
        ..area
    };
    // With the keys in it, the sidebar shows even when hidden or a bit narrow.
    let focused = matches!(app.mode, Mode::Sidebar(_)) && area.width >= SIDEBAR_W * 2;
    let side = ((app.sidebar && area.width >= 72) || focused).then(|| {
        body.x += SIDEBAR_W;
        body.width -= SIDEBAR_W;
        // One surface from the top bar down to the footer.
        let side = Rect {
            width: SIDEBAR_W,
            height: body.bottom() - area.y,
            ..area
        };
        fill(buf, side, cx.th.chrome);
        side
    });
    toolbar(buf, top, body.x, app, cx);
    if tabs_h > 0 {
        let row = Rect {
            y: area.y + 1,
            height: 1,
            ..body
        };
        tabs::draw(buf, row, app, cx.th);
    }
    if let Some(side) = side {
        let side = Rect {
            y: body.y,
            height: body.height,
            ..side
        };
        sidebar(buf, side, app, cx);
    }
    let pane = (app.preview && matches!(app.view, View::Icons | View::List) && body.width >= 64)
        .then(|| {
            let w = (body.width * 3 / 10).clamp(30, 44);
            body.width -= w;
            Rect {
                x: body.right(),
                width: w,
                ..body
            }
        });
    app.git.pane = pane.is_some() || app.view == View::Columns;
    // First, so the items drawn over it take the click.
    app.hits.push((body, Hit::Background));

    if let Some(err) = &app.error {
        let msg = format!("Can’t open this folder: {err}");
        centered(buf, body, &msg, cx.th.dim);
    } else if app.visible.is_empty() {
        let msg = if app.is_loading() {
            "Loading"
        } else if !app.filter.is_empty() {
            "No matches"
        } else {
            "Empty folder"
        };
        if app.view == View::Columns {
            views::columns(buf, body, app, cx);
        } else {
            centered(buf, body, msg, cx.th.faint);
        }
    } else {
        match app.view {
            View::Icons => views::icons(buf, body, app, cx),
            View::List => views::list(buf, body, app, cx),
            View::Columns => views::columns(buf, body, app, cx),
            View::Gallery => views::gallery(buf, body, app, cx),
        }
    }
    if let Some(pane) = pane {
        views::pane(buf, pane, app, cx);
    }
    hints(buf, hints_row, app, cx);
    if matches!(app.mode, Mode::Help) {
        help(buf, area, HELP, cx.th);
    }
    menu::draw(buf, area, app, cx.th);
    extract::draw(buf, area, app, cx.th);
    if matches!(app.mode, Mode::Find) {
        find::draw(buf, area, app, cx);
    }
}

/// Columns between the parts of the top bar.
const GAP: u16 = 3;
const FILTER_W: u16 = 12;
const SEP: &str = "  ›  ";

/// The top bar: back and forward over the sidebar, then the breadcrumb and
/// the git branch from `start`, and the view switch and filter on the right.
/// As it narrows, the views shorten to letters, then the branch goes, then
/// the filter unless it is in use, then the views. Parent folders give way
/// to `…` all along.
fn toolbar(buf: &mut Buffer, area: Rect, start: u16, app: &mut App, cx: &mut Ctx) {
    let th = cx.th;
    let y = area.y;
    let x = area.x + 2;
    let nav = |on: bool| if on { th.dim } else { th.faint };
    text(buf, x, y, "‹", 1, nav(!app.back.is_empty()));
    text(buf, x + 2, y, "›", 1, nav(!app.fwd.is_empty()));
    app.hits.push((Rect::new(x - 1, y, 3, 1), Hit::Back));
    app.hits.push((Rect::new(x + 2, y, 3, 1), Hit::Forward));
    let start = (start + 2).max(x + 6);

    let crumbs = crumbs(app);
    let current = crumbs.last().map_or(0, |(name, _)| fmt::width(name)) as u16;
    let collapsed = if crumbs.len() > 1 {
        1 + fmt::width(SEP) as u16
    } else {
        0
    };
    let branch = cx
        .git
        .as_deref()
        .and_then(git::branch)
        .map(|b| match cx.icons {
            Icons::Nerd => format!("\u{e0a0} {b}"),
            _ => b,
        });
    let branch_w = branch.as_deref().map_or(0, |b| GAP + fmt::width(b) as u16);
    let right = area.right().saturating_sub(2);
    let room = right.saturating_sub(start);

    let filter_on = matches!(app.mode, Mode::Filter) || !app.filter.is_empty();
    let views_w = |short: bool| -> u16 {
        View::ALL
            .iter()
            .map(|v| if short { 3 } else { v.label().len() as u16 + 2 })
            .sum()
    };
    // The breadcrumb at its shortest keeps a dozen columns of the current
    // folder, or all of it beside the branch.
    let width = |views: Option<bool>, filter: bool, branch: bool| {
        let left = if branch {
            collapsed + current + branch_w
        } else {
            collapsed + current.min(12)
        };
        let right = match (views, filter) {
            (Some(short), true) => views_w(short) + GAP + FILTER_W,
            (Some(short), false) => views_w(short),
            (None, true) => FILTER_W,
            (None, false) => 0,
        };
        left + GAP + right
    };
    let (views, filter, show_branch) = [
        (Some(false), true, true),
        (Some(true), true, true),
        (Some(true), true, false),
        (Some(true), false, false),
        (None, false, false),
    ]
    .into_iter()
    .map(|(views, filter, b)| (views, filter || filter_on, b && branch.is_some()))
    .find(|&(views, filter, b)| width(views, filter, b) <= room)
    .unwrap_or((None, filter_on, false));

    let mut end = right;
    if filter {
        end = end.saturating_sub(FILTER_W);
        let field = Rect::new(end, y, FILTER_W, 1);
        filter_field(buf, field, app, th);
        app.hits.push((field, Hit::Filter));
        end = end.saturating_sub(GAP);
    }
    if let Some(short) = views {
        let mut sx = end.saturating_sub(views_w(short));
        end = sx;
        for view in View::ALL {
            let label = if short {
                &view.label()[..1]
            } else {
                view.label()
            };
            let label = format!(" {label} ");
            let w = label.len() as u16;
            let style = if view == app.view {
                th.soft.add_modifier(Modifier::BOLD)
            } else {
                th.dim
            };
            text(buf, sx, y, &label, w, style);
            app.hits.push((Rect::new(sx, y, w, 1), Hit::View(view)));
            sx += w;
        }
    }
    let end = end.saturating_sub(GAP);

    let branch = branch.filter(|_| show_branch);
    let crumbs_end = end.saturating_sub(if branch.is_some() { branch_w } else { 0 });
    let x = breadcrumb(buf, start, y, crumbs_end, &crumbs, app, th);
    if let Some(branch) = branch {
        text(buf, x + GAP, y, &branch, fmt::width(&branch) as u16, th.dim);
    }
}

/// Every folder from the root down to the current one, with its name.
fn crumbs(app: &App) -> Vec<(String, PathBuf)> {
    let mut crumbs = Vec::new();
    let mut dir = Some(app.cwd.clone());
    while let Some(d) = dir {
        dir = app.arc.up(&d).map(|(up, _)| up);
        crumbs.push((display_name(app, &d), d));
    }
    crumbs.reverse();
    crumbs
}

/// Draws `crumbs` from `x` up to `end`, leaving out folders from the left
/// with `…` when they do not fit. Returns the column after the last.
fn breadcrumb(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    end: u16,
    crumbs: &[(String, PathBuf)],
    app: &mut App,
    th: &Theme,
) -> u16 {
    let sep = fmt::width(SEP);
    let room = end.saturating_sub(x) as usize;
    // Columns from crumb `first` on, with the `…` when there are any before.
    let width = |first: usize| {
        let names: usize = crumbs[first..].iter().map(|(n, _)| fmt::width(n)).sum();
        let before = if first > 0 { 1 + sep } else { 0 };
        before + names + sep * (crumbs.len() - first - 1)
    };
    let mut first = 0;
    while first + 1 < crumbs.len() && width(first) > room {
        first += 1;
    }
    if first > 0 {
        // Goes to the nearest folder it stands for.
        app.hits
            .push((Rect::new(x, y, 1, 1), Hit::Go(crumbs[first - 1].1.clone())));
        x = text(buf, x, y, "…", 1, th.dim);
        x = text(buf, x, y, SEP, sep as u16, th.faint);
    }
    let last = crumbs.len() - 1;
    for (i, (name, path)) in crumbs.iter().enumerate().skip(first) {
        let name = fmt::ellipsize_end(name, end.saturating_sub(x) as usize);
        let w = fmt::width(&name) as u16;
        let style = if i == last {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            th.dim
        };
        text(buf, x, y, &name, w, style);
        app.hits
            .push((Rect::new(x, y, w, 1), Hit::Go(path.clone())));
        x += w;
        if i != last {
            x = text(buf, x, y, SEP, sep as u16, th.faint);
        }
    }
    x
}

fn filter_field(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let filtering = matches!(app.mode, Mode::Filter);
    let slash = if filtering { th.accent } else { th.faint };
    text(buf, area.x, area.y, "/", 1, slash);
    let inner = Rect {
        x: area.x + 3,
        width: area.width.saturating_sub(3),
        ..area
    };
    if app.filter.is_empty() && !filtering {
        text(buf, inner.x, inner.y, "Filter", inner.width, th.faint);
        return;
    }
    let chars: Vec<char> = app.filter.chars().collect();
    let style = if filtering { Style::new() } else { th.accent };
    edit_line(buf, inner, &chars, chars.len(), filtering, style);
}

/// Favorites, Recent and Locations on the sidebar's surface. The place you
/// are in has an accent edge; the one picked with `gs` has the selection.
fn sidebar(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let th = cx.th;
    enum Row {
        Title(&'static str),
        Place(usize),
        Gap,
    }
    let mut rows = Vec::new();
    let mut i = 0;
    for (title, n) in [
        ("Favorites", app.favorites.len()),
        ("Recent", app.recent.len()),
        ("Locations", app.locations.len()),
    ] {
        if n > 0 {
            if !rows.is_empty() {
                rows.push(Row::Gap);
            }
            rows.push(Row::Title(title));
            rows.extend((i..i + n).map(Row::Place));
            i += n;
        }
    }
    let places: Vec<Place> = app.places().cloned().collect();
    let picked = match app.mode {
        Mode::Sidebar(at) => Some(at),
        _ => None,
    };
    // Scrolled only when the picked place would be below the bottom.
    let height = area.height.saturating_sub(1) as usize;
    let skip = picked
        .and_then(|at| {
            rows.iter()
                .position(|r| matches!(r, Row::Place(i) if *i == at))
        })
        .map_or(0, |r| (r + 1).saturating_sub(height));
    for (y, row) in (area.y + 1..area.bottom()).zip(rows.iter().skip(skip)) {
        let (i, place) = match row {
            Row::Title(title) => {
                text(buf, area.x + 3, y, title, area.width - 4, th.dim);
                continue;
            }
            Row::Place(i) => (*i, &places[*i]),
            Row::Gap => continue,
        };
        let row = Rect::new(area.x + 1, y, area.width - 2, 1);
        let here = place.path == app.cwd;
        let (glyph, name_style) = if picked == Some(i) {
            fill(buf, row, th.sel);
            let bold = if here {
                Modifier::BOLD
            } else {
                Modifier::empty()
            };
            (th.sel, th.sel.add_modifier(bold))
        } else if here {
            (th.accent, th.accent.add_modifier(Modifier::BOLD))
        } else {
            (th.dim, Style::new())
        };
        if here {
            text(buf, row.x, y, "▎", 1, th.accent);
        }
        let mut x = row.x + 2;
        if cx.icons == Icons::Nerd {
            text(buf, x, y, place_glyph(place.kind), 1, glyph);
            x += 2;
        }
        let name = fmt::ellipsize_end(&place.name, (row.right() - x - 1) as usize);
        text(buf, x, y, &name, row.right() - x, name_style);
        app.hits.push((row, Hit::Go(place.path.clone())));
    }
}

fn place_glyph(kind: PlaceKind) -> &'static str {
    match kind {
        PlaceKind::Home => "\u{f015}",
        PlaceKind::Desktop => "\u{f108}",
        PlaceKind::Documents => "\u{f15c}",
        PlaceKind::Downloads => "\u{f019}",
        PlaceKind::Applications => "\u{f135}",
        PlaceKind::Pictures => "\u{f03e}",
        PlaceKind::Music => "\u{f001}",
        PlaceKind::Movies => "\u{f03d}",
        PlaceKind::Root | PlaceKind::Volume => "\u{f0a0}",
        PlaceKind::Trash => "\u{f1f8}",
        PlaceKind::Folder => "\u{f07b}",
    }
}

fn place<'a>(app: &'a App, path: &Path) -> Option<&'a Place> {
    app.favorites
        .iter()
        .chain(&app.locations)
        .find(|p| p.path == path)
}

/// What Finder calls a folder: its place name ("Macintosh HD"), else its own name.
pub fn display_name(app: &App, path: &Path) -> String {
    // An archive's top level goes by the archive's name.
    if let Some(archive) = app.arc.archive_at(path) {
        return archive
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
    }
    if let Some(p) = place(app, path)
        && p.kind != PlaceKind::Home
    {
        return p.name.clone();
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn hints(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let th = cx.th;
    let (x, y) = (area.x + 2, area.y);
    let mut w = area.width.saturating_sub(4);
    // A half-typed vim command, in the corner like vim's showcmd.
    let pending = app.keys.show();
    if !pending.is_empty() {
        text_right(buf, area.right() - 2, y, &pending, Style::new());
        w = w.saturating_sub(fmt::width(&pending) as u16 + 2);
    }
    match &app.mode {
        Mode::Confirm(paths) => {
            let what = match paths.as_slice() {
                [one] => format!(
                    "“{}”",
                    one.file_name().unwrap_or_default().to_string_lossy()
                ),
                many => format!("{} items", many.len()),
            };
            let x = text(
                buf,
                x,
                y,
                &format!("Move {what} to the Trash?  "),
                w,
                Style::new(),
            );
            let drawn = keys_at(
                buf,
                x,
                y,
                area.right().saturating_sub(x),
                &[("y", "Move"), ("n", "Cancel")],
                th,
            );
            for (rect, c) in drawn.into_iter().zip(['y', 'n']) {
                app.hits.push((rect, Hit::Key(KeyCode::Char(c))));
            }
        }
        Mode::Visual(_) => {
            let selected = format!("{} selected  ", app.marks.len());
            let bold = Style::new().add_modifier(Modifier::BOLD);
            let x = text(buf, x, y, &selected, w, bold);
            let pairs = [
                ("y", "Copy"),
                ("d", "Cut"),
                ("D", "Trash"),
                ("o", "Other end"),
                ("Esc", "Cancel"),
            ];
            keys(buf, x, y, (area.x + 2 + w).saturating_sub(x), &pairs, th);
        }
        Mode::Command(line) => {
            let x = text(buf, x, y, ":", 1, Style::new());
            let chars: Vec<char> = line.chars().collect();
            let field = Rect::new(x, y, (area.x + 2 + w).saturating_sub(x), 1);
            edit_line(buf, field, &chars, chars.len(), true, Style::new());
        }
        Mode::Rename(_) => keys(buf, x, y, w, &[("Enter", "Rename"), ("Esc", "Cancel")], th),
        Mode::Extract(_) => extract::hints(buf, x, y, w, app, th),
        Mode::Filter => keys(buf, x, y, w, &[("Enter", "Done"), ("Esc", "Clear")], th),
        Mode::Find => keys(buf, x, y, w, &find::hints(&app.finder), th),
        Mode::Sidebar(_) => keys(
            buf,
            x,
            y,
            w,
            &[("j k", "Move"), ("Enter", "Go"), ("Esc", "Back")],
            th,
        ),
        Mode::Diff { .. } => keys(
            buf,
            x,
            y,
            w,
            &[
                ("j k", "Scroll"),
                ("n N", "Next, previous change"),
                ("h l", "Sideways"),
                ("Enter", "Full screen"),
                ("Esc", "Back"),
            ],
            th,
        ),
        _ if app.status.is_none() && app.arc.busy() => extract::progress(buf, x, y, w, app, th),
        _ => match &app.status {
            Some(s) => {
                let style = if s.error { th.error } else { Style::new() };
                text(
                    buf,
                    x,
                    y,
                    &fmt::ellipsize_end(&s.text, w as usize),
                    w,
                    style,
                );
            }
            None => keys(
                buf,
                x,
                y,
                w,
                &[
                    ("Enter", "Open"),
                    ("Space", "Quick Look"),
                    ("/", "Filter"),
                    ("yy", "Copy"),
                    ("dd", "Cut"),
                    ("p", "Paste"),
                    ("?", "Keys"),
                    ("q", "Quit"),
                ],
                th,
            ),
        },
    }
}

/// "key label · key label", dropping pairs that do not fit.
pub fn keys(buf: &mut Buffer, x: u16, y: u16, w: u16, pairs: &[(&str, &str)], th: &Theme) {
    keys_at(buf, x, y, w, pairs, th);
}

/// Columns `keys` takes to draw every pair.
pub fn keys_width(pairs: &[(&str, &str)]) -> u16 {
    let text: usize = pairs
        .iter()
        .map(|(k, l)| fmt::width(k) + 1 + fmt::width(l))
        .sum();
    (text + fmt::width(KEYS_SEP) * pairs.len().saturating_sub(1)) as u16
}

const KEYS_SEP: &str = " · ";

/// `keys`, returning where each pair that fit was drawn, so it can be clicked.
pub fn keys_at(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    w: u16,
    pairs: &[(&str, &str)],
    th: &Theme,
) -> Vec<Rect> {
    let end = x + w;
    let mut drawn = Vec::new();
    for (i, (key, label)) in pairs.iter().enumerate() {
        let sep = if i == 0 {
            0
        } else {
            fmt::width(KEYS_SEP) as u16
        };
        let need = (fmt::width(key) + 1 + fmt::width(label)) as u16;
        if x + sep + need > end {
            break;
        }
        if i > 0 {
            x = text(buf, x, y, KEYS_SEP, sep, th.faint);
        }
        drawn.push(Rect::new(x, y, need, 1));
        x = text(buf, x, y, key, need, Style::new());
        x = text(buf, x + 1, y, label, need, th.dim);
    }
    drawn
}

const HELP: &[(&str, &str)] = &[
    ("h j k l", "Move"),
    ("Enter", "Open"),
    ("gx", "Open in default app"),
    ("-  Backspace", "Enclosing folder"),
    ("Ctrl-o  Ctrl-i", "Back, forward"),
    ("~", "Home"),
    ("gs", "Pick a place in the sidebar"),
    ("gg  G", "First, last"),
    ("Ctrl-d  Ctrl-u", "Half page down, up"),
    ("PgDn  PgUp", "Page down, up"),
    ("H  M  L", "Top, middle, bottom"),
    ("fx  ;  ,", "Jump by letter"),
    ("/  n  N", "Filter, find again"),
    ("Ctrl-f", "Find files in the project"),
    ("Ctrl-g", "Search inside files"),
    ("F  Ctrl-Shift-f", "Find files in home"),
    ("5j  3dd", "Repeat with a count"),
    ("yy  dd  p", "Copy, cut, paste"),
    ("yj  dG", "Copy, cut to a move"),
    ("v", "Select a range"),
    ("m", "Mark"),
    ("yp  yn", "Copy path, name"),
    ("r  I  A", "Rename"),
    ("cw  cc", "Replace name, all"),
    ("R", "Rename many in your editor"),
    ("a", "New folder"),
    ("X", "Extract an archive"),
    ("D  Delete", "Move to Trash"),
    ("u  Ctrl-r", "Undo, redo"),
    ("Space", "Quick Look"),
    ("gd", "Focus the diff"),
    ("gD", "Full-screen diff"),
    ("zi  zl", "Icons, list"),
    ("zc  zg", "Columns, gallery"),
    ("zt  zz  zb", "Scroll top, mid, bottom"),
    ("zh  .", "Hidden files"),
    ("zv", ".env values"),
    ("zm", "Mouse"),
    ("zp  zs", "Preview pane, sidebar"),
    ("s  S", "Sort by, reverse"),
    ("O", REVEAL),
    (":cd", "Go to a folder"),
    ("Esc", "Clear filter, marks"),
    ("t", "New tab"),
    ("gt  gT  3gt", "Next, previous, third tab"),
    ("q  :q", "Close tab, quit on the last"),
    ("ZZ  :qa", "Quit"),
    ("Q", "Quit, shell stays put"),
];

pub const REVEAL: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else {
    "Show in file manager"
};

/// A panel over `area` listing keys and what they do, in two columns when
/// one does not fit.
pub fn help(buf: &mut Buffer, area: Rect, rows: &[(&str, &str)], th: &Theme) {
    const GAP: u16 = 3;
    let cols: u16 = if area.height >= rows.len() as u16 + 4 {
        1
    } else {
        2
    };
    let per_col = rows.len().div_ceil(cols as usize);
    // Natural widths, shrunk to fit a narrow window. Each column sizes its
    // keys on its own, so short keys leave more room for their labels.
    let key_ws: Vec<u16> = rows
        .chunks(per_col)
        .map(|keys| keys.iter().map(|(k, _)| fmt::width(k)).max().unwrap_or(0) as u16 + 2)
        .collect();
    let natural = rows
        .chunks(per_col)
        .zip(&key_ws)
        .map(|(keys, key_w)| {
            key_w + keys.iter().map(|(_, w)| fmt::width(w)).max().unwrap_or(0) as u16
        })
        .max()
        .unwrap_or(0);
    let room = area.width.saturating_sub(6 + GAP * (cols - 1)) / cols;
    let col_w = natural.min(room);
    let w = col_w * cols + GAP * (cols - 1) + 4;
    let h = (per_col as u16 + 4).min(area.height - 2);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    // A blank margin keeps the labels underneath off the border.
    Clear.render(rect.outer(Margin::new(2, 1)).intersection(area), buf);
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(" keys ")
        .title_style(th.dim)
        .render(rect, buf);
    let inner = Rect::new(rect.x + 2, rect.y + 2, rect.width - 4, rect.height - 3);
    for (i, (key, what)) in rows.iter().enumerate() {
        let (c, r) = (i / per_col, i % per_col);
        let key_w = key_ws[c].min(col_w / 2);
        let x = inner.x + c as u16 * (col_w + GAP);
        let y = inner.y + r as u16;
        if y >= inner.bottom() {
            continue;
        }
        let key = fmt::ellipsize_end(key, key_w.saturating_sub(1) as usize);
        let what = fmt::ellipsize_end(what, (col_w - key_w) as usize);
        text(
            buf,
            x,
            y,
            &key,
            key_w,
            Style::new().add_modifier(Modifier::BOLD),
        );
        text(buf, x + key_w, y, &what, col_w - key_w, th.dim);
    }
}

// Helpers shared by the views.

/// Writes `s` at (x, y), at most `max` columns. Returns the column after it.
pub fn text(buf: &mut Buffer, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if max == 0 || !buf.area.contains(Position::new(x, y)) {
        return x;
    }
    let max = max.min(buf.area.right() - x);
    buf.set_stringn(x, y, s, max as usize, style).0
}

/// Writes `s` so it ends just before column `right`.
pub fn text_right(buf: &mut Buffer, right: u16, y: u16, s: &str, style: Style) {
    let w = fmt::width(s) as u16;
    text(buf, right.saturating_sub(w), y, s, w, style);
}

pub fn fill(buf: &mut Buffer, area: Rect, style: Style) {
    buf.set_style(area.intersection(buf.area), style);
}

pub fn vline(buf: &mut Buffer, x: u16, area: Rect, style: Style) {
    for y in area.top()..area.bottom() {
        text(buf, x, y, "│", 1, style);
    }
}

pub fn centered(buf: &mut Buffer, area: Rect, msg: &str, style: Style) {
    let msg = fmt::ellipsize_end(msg, area.width.saturating_sub(4) as usize);
    let w = fmt::width(&msg) as u16;
    let x = area.x + area.width.saturating_sub(w) / 2;
    text(buf, x, area.y + area.height / 2, &msg, w, style);
}

/// The text icon for an entry, without its trailing space.
pub fn glyph(e: &Entry, icons: Icons) -> &'static str {
    glyph::icon(e, icons).trim_end()
}

/// A glyph centered in `area`.
pub fn glyph_in(buf: &mut Buffer, area: Rect, e: &Entry, icons: Icons) {
    let g = glyph(e, icons);
    let w = fmt::width(g) as u16;
    let x = area.x + area.width.saturating_sub(w) / 2;
    text(buf, x, area.y + area.height / 2, g, w, Style::new());
}

/// A one-line text field with a block cursor, scrolled to keep the cursor in view.
pub fn edit_line(
    buf: &mut Buffer,
    area: Rect,
    text_: &[char],
    cursor: usize,
    show_cursor: bool,
    style: Style,
) {
    use unicode_width::UnicodeWidthChar;
    let w = area.width as usize;
    if w == 0 {
        return;
    }
    let width = |cs: &[char]| cs.iter().map(|c| c.width().unwrap_or(0)).sum::<usize>();
    let mut start = 0;
    while start < cursor && width(&text_[start..cursor]) >= w {
        start += 1;
    }
    let shown: String = text_[start..].iter().collect();
    text(buf, area.x, area.y, &shown, area.width, style);
    if show_cursor {
        let cx = area.x + width(&text_[start..cursor]) as u16;
        if let Some(cell) = buf.cell_mut((cx, area.y)) {
            cell.modifier.insert(Modifier::REVERSED);
        }
    }
}

/// The rename field, over a name.
/// The inline rename field, with a column of padding on each side.
pub fn rename_field(buf: &mut Buffer, area: Rect, r: &Rename, th: &Theme) {
    // It may sit over other labels, so blank it first.
    Clear.render(area.intersection(buf.area), buf);
    fill(buf, area, th.soft.remove_modifier(Modifier::BOLD));
    let inner = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2),
        ..area
    };
    edit_line(buf, inner, &r.text, r.cursor, true, Style::new());
}
