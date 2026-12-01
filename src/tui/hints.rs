//! The footer and the help for keys: the keys that fit the selection, the
//! clipboard, what was just done, the which-key panel that opens while a
//! half-typed command waits, and the `?` list. One key table feeds both
//! panels.

use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::SystemTime;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Clear, Widget};

use super::app::{App, Hit, Mode};
use super::theme::Theme;
use super::ui::{self, Ctx, fill, keys, keys_at, keys_width, text, text_right};
use super::{db, extract, table, tasks};
use crate::entry::Entry;
use crate::git::Status;
use crate::glyph::Icons;
use crate::{archive, doc, editor, fmt, kitty, leaf};

/// Keys by task, one entry per key. Neighbors with the same label share a
/// line in the `?` list. The which-key panel lists the entries that start
/// with the key typed so far, so each key of a pair needs its own entry.
pub const KEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "Move",
        &[
            ("j", "Down"),
            ("k", "Up"),
            ("h", "Left, or out of the folder"),
            ("l", "Right, or into the folder"),
            ("gg", "First item"),
            ("G", "Last item"),
            ("Ctrl-d", "Half page down"),
            ("Ctrl-u", "Half page up"),
            ("H", "Top of the screen"),
            ("M", "Middle of the screen"),
            ("L", "Bottom of the screen"),
            ("fx", "Next name starting with x"),
            (";", "Same letter, next"),
            (",", "Same letter, previous"),
            ("5j", "Down 5 items"),
        ],
    ),
    (
        "Go",
        &[
            ("Enter", "Open"),
            ("gx", "Open in default app"),
            ("-", "Enclosing folder"),
            ("Backspace", "Enclosing folder"),
            ("Ctrl-o", "Back"),
            ("Ctrl-i", "Forward"),
            ("~", "Home"),
            ("gs", "Pick a place in the sidebar"),
            (":cd", "Go to a folder"),
        ],
    ),
    (
        "Find",
        &[
            ("/", "Filter"),
            ("n", "Next match"),
            ("N", "Previous match"),
            ("Ctrl-f", "Find files in the project"),
            ("Ctrl-g", "Search inside files"),
            ("F", "Find files in home"),
            ("Esc", "Clear filter, then marks"),
        ],
    ),
    (
        "Files",
        &[
            ("Space", "Quick Look"),
            ("yy", "Copy"),
            ("dd", "Cut"),
            ("p", "Paste"),
            ("yj", "Copy this and the next"),
            ("dG", "Cut to the last item"),
            ("yp", "Copy path"),
            ("yn", "Copy name"),
            ("v", "Select a range"),
            ("m", "Mark"),
            ("r", "Rename"),
            ("I", "Rename"),
            ("A", "Rename"),
            ("cw", "Replace the name"),
            ("cc", "Replace name and extension"),
            ("C", "Replace name and extension"),
            ("R", "Rename many in your editor"),
            ("a", "New folder"),
            ("X", "Extract an archive"),
            ("D", "Move to Trash"),
            ("Delete", "Move to Trash"),
            ("u", "Undo"),
            ("Ctrl-r", "Redo"),
            ("w", "Copies and moves in progress"),
            ("O", ui::REVEAL),
        ],
    ),
    (
        "View",
        &[
            ("zi", "Icons"),
            ("zl", "List"),
            ("zc", "Columns"),
            ("zg", "Gallery"),
            ("zt", "Selection at the top"),
            ("zz", "Selection in the middle"),
            ("zb", "Selection at the bottom"),
            ("zh", "Hidden files"),
            (".", "Hidden files"),
            ("zv", ".env values"),
            ("zp", "Preview pane"),
            ("zs", "Sidebar"),
            ("zm", "Mouse"),
            ("s", "Sort by"),
            ("S", "Reverse the order"),
            ("gd", "Diff"),
            ("gD", "Full-screen diff"),
        ],
    ),
    (
        "Tabs",
        &[
            ("t", "New tab"),
            ("gt", "Next tab"),
            ("gT", "Previous tab"),
            ("q", "Close tab, quit on the last"),
            ("ZZ", "Quit"),
            ("ZQ", "Quit"),
            ("Q", "Quit, shell stays put"),
        ],
    ),
];

/// The name of what follows a key, for the which-key panel's title.
fn lead_name(c: char) -> &'static str {
    match c {
        'g' => "Go",
        'z' => "View",
        'Z' => "Quit",
        'c' => "Replace",
        'f' => "Jump",
        'y' => "Copy",
        'd' => "Cut",
        _ => "",
    }
}

/// The keys that can follow `lead`, as (next key, label), in groups.
/// Only moves can follow when an operator waits for one.
fn following(lead: char, moves_only: bool) -> Vec<Vec<(&'static str, &'static str)>> {
    KEYS.iter()
        .filter(|(group, _)| !moves_only || *group == "Move")
        .map(|(_, keys)| {
            keys.iter()
                .filter_map(|&(key, label)| {
                    let rest = key.strip_prefix(lead)?;
                    (rest.chars().count() == 1).then_some((rest, label))
                })
                .collect::<Vec<_>>()
        })
        .filter(|group| !group.is_empty())
        .collect()
}

/// The key the which-key panel lists followers of, and whether only moves
/// can follow: after an operator's second key, or in visual mode.
fn lead(app: &App) -> Option<(char, bool)> {
    let (prefix, op) = (app.keys.prefix(), app.keys.op());
    let lead = prefix.or(op)?;
    let visual = matches!(app.mode, Mode::Visual(_));
    Some((lead, visual || (prefix.is_some() && op.is_some())))
}

// The footer

/// The footer in normal and visual mode: the which-key panel once it opens,
/// else what was just done or the keys that fit the selection, with the
/// clipboard and the folder's status on the right.
pub fn browse(buf: &mut Buffer, area: Rect, app: &mut App, cx: &Ctx) {
    let th = cx.th;
    if app.keys.open && which_key(buf, area, app, th) {
        return;
    }
    let (x, y) = (area.x + 2, area.y);
    let mut right = area.right().saturating_sub(2);

    // The left side, in the order it wins: the selection being made, a
    // message, a running job, then the keys for what is selected.
    let visual = matches!(app.mode, Mode::Visual(_));
    let said = match &app.status {
        Some(s) if !visual => Some((s.text.clone(), s.error, s.undo)),
        _ => None,
    };
    // Copies and moves first: the footer has room for one progress line.
    let busy = said.is_none() && !visual && (app.tasks.busy() || app.arc.busy());
    let (selected, pairs) = suggest(app, cx.git.as_deref(), tools());
    let undo_w = |undo: bool| if undo { 3 + keys_width(UNDO) } else { 0 };
    let need = match &said {
        Some((text, _, undo)) => fmt::width(text) as u16 + undo_w(*undo),
        None if busy => 32,
        None => {
            let lead = selected.as_deref().map_or(0, |s| fmt::width(s) as u16 + 3);
            lead + keys_width(&pairs[..pairs.len().min(3)])
        }
    };

    // The right side, laid out first so the left takes what is left: the
    // keys typed so far or the folder's status, then the clipboard.
    let chip = chip(app, cx.icons);
    let chip_w = chip.as_ref().map_or(0, |c| c.width() + 3);
    let pending = app.keys.show();
    let (status, style) = if pending.is_empty() {
        let shows_selected = said.is_none() && !busy && selected.is_some();
        let fits = |s: &String| x + need + chip_w + fmt::width(s) as u16 + 3 <= right;
        let status = folder_status(app, shows_selected)
            .into_iter()
            .find(fits)
            .unwrap_or_default();
        (status, th.faint)
    } else {
        (pending, Style::new())
    };
    if !status.is_empty() {
        text_right(buf, right, y, &status, style);
        right = right.saturating_sub(fmt::width(&status) as u16 + 3);
    }
    if let Some(chip) = chip {
        right = chip.draw(buf, right, y, app, th);
    }

    let w = right.saturating_sub(x);
    match said {
        Some((said, error, undo)) => {
            let style = if error { th.error } else { Style::new() };
            let room = w.saturating_sub(undo_w(undo));
            let line = fmt::ellipsize_end(&said, room as usize);
            let end = text(buf, x, y, &line, room, style);
            if undo && let Some(rect) = keys_at(buf, end + 3, y, undo_w(true), UNDO, th).pop() {
                app.hits.push((rect, Hit::Key(KeyCode::Char('u'))));
            }
        }
        None if busy && app.tasks.busy() => tasks::progress(buf, x, y, w, app, th),
        None if busy => extract::progress(buf, x, y, w, app, th),
        None => {
            let mut at = x;
            if let Some(s) = &selected {
                let bold = th.accent.add_modifier(Modifier::BOLD);
                at = text(buf, at, y, s, w, bold) + 3;
            }
            keys(buf, at, y, right.saturating_sub(at), &pairs, th);
        }
    }
}

const UNDO: &[(&str, &str)] = &[("u", "Undo")];

/// The footer while filtering. With a single match, Enter opens it.
pub fn filter(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let w = area.width.saturating_sub(4);
    let esc = ("Esc", "Clear");
    let enter = match app.current() {
        Some(e) if app.visible.len() == 1 && !app.filter.is_empty() => {
            let room = w.saturating_sub(keys_width(&[("Enter", ""), esc]) + 3);
            let label = format!("{} {}", enter_label(e, tools()), e.name);
            fmt::ellipsize_end(&label, room as usize)
        }
        _ => "Done".to_string(),
    };
    keys(buf, area.x + 2, area.y, w, &[("Enter", &enter), esc], th);
}

/// The left of the footer when nothing else is said: how many are selected,
/// if any are, and the keys that fit, most useful first.
fn suggest(
    app: &App,
    git: Option<&Status>,
    tools: Tools,
) -> (Option<String>, Vec<(&'static str, &'static str)>) {
    let selected = format!("{} selected", app.marks.len());
    if matches!(app.mode, Mode::Visual(_)) {
        let keys = vec![
            ("y", "Copy"),
            ("d", "Cut"),
            ("D", "Trash"),
            ("o", "Other end"),
            ("Esc", "Cancel"),
        ];
        return (Some(selected), keys);
    }
    if !app.marks.is_empty() {
        // Esc clears a filter before it clears the marks.
        let esc = if app.filter.is_empty() {
            "Clear"
        } else {
            "Clear filter"
        };
        let keys = vec![("yy", "Copy"), ("dd", "Cut"), ("D", "Trash"), ("Esc", esc)];
        return (Some(selected), keys);
    }
    let read_only = app.arc.inside(&app.cwd);
    let Some(e) = app.current() else {
        let keys = if app.is_loading() {
            Vec::new()
        } else if !app.filter.is_empty() {
            vec![("Esc", "Clear filter")]
        } else {
            let mut keys = Vec::new();
            if !read_only {
                keys.push(("a", "New folder"));
                // Unless the clipboard on the right already offers it.
                if app.clip.is_some() && !paste_here(app) {
                    keys.push(("p", "Paste"));
                }
            }
            keys.push(("-", "Up"));
            keys
        };
        return (None, keys);
    };
    let mut keys = Vec::new();
    // An archive is more often unpacked than looked into.
    if !e.is_dir && archive::kind(&e.name).is_some() {
        keys.push(("X", "Extract"));
    }
    keys.push(("Enter", enter_label(e, tools)));
    keys.push(("Space", "Quick Look"));
    // Git shows no diff for binary files, which `sniff` tells apart the
    // same way, by a NUL byte.
    if !e.is_dir && git.is_some_and(|s| s.change(&e.path).is_some()) && sniff(e).1 {
        keys.push(("gd", "Diff"));
    }
    if !read_only {
        keys.push(("r", "Rename"));
    }
    keys.push(("?", "Keys"));
    (None, keys)
}

/// Programs that `App::open` hands files to, when they are installed.
#[derive(Clone, Copy)]
struct Tools {
    leaf: bool,
    editor: bool,
}

/// Looked up once: finding them searches PATH.
fn tools() -> Tools {
    static TOOLS: OnceLock<Tools> = OnceLock::new();
    *TOOLS.get_or_init(|| Tools {
        leaf: leaf::command().is_some(),
        editor: editor::command().is_some(),
    })
}

/// What Enter does to `e`, in the order `App::open` decides it.
fn enter_label(e: &Entry, tools: Tools) -> &'static str {
    if e.is_dir {
        return "Open";
    }
    if archive::kind(&e.name).is_some() {
        return "Look inside";
    }
    if table::is_table(&e.name) && e.size <= table::MAX_BYTES {
        return "Open";
    }
    let (sqlite, text) = sniff(e);
    if sqlite {
        "Explore"
    } else if tools.leaf && leaf::reads(e) {
        "Read"
    } else if tools.editor && text {
        "Edit"
    } else {
        "Open"
    }
}

type Sniffed = ((PathBuf, Option<SystemTime>, u64), (bool, bool));

thread_local! {
    static SNIFFED: RefCell<Option<Sniffed>> = const { RefCell::new(None) };
}

/// Whether `e` is a SQLite database and whether it is text, as `App::open`
/// checks. Both read the file and the footer asks on every frame, so the
/// answer for the last file is kept.
fn sniff(e: &Entry) -> (bool, bool) {
    let key = (e.path.clone(), e.modified, e.size);
    SNIFFED.with_borrow_mut(|last| match last {
        Some((k, answer)) if *k == key => *answer,
        _ => {
            let answer = (db::maybe(e) && db::is_sqlite(&e.path), doc::is_text(e));
            *last = Some((key, answer));
            answer
        }
    })
}

/// Whether `p` would put the clipboard somewhere new: it came from another
/// folder, isn't here already (as after pasting it), and this folder can
/// be changed.
fn paste_here(app: &App) -> bool {
    let Some(first) = app.clip.as_ref().and_then(|c| c.paths.first()) else {
        return false;
    };
    let name = first.file_name().unwrap_or_default().to_string_lossy();
    first.parent() != Some(app.cwd.as_path())
        && !app.list.entries.iter().any(|e| e.name == name)
        && !app.arc.inside(&app.cwd)
}

/// The folder's status, then shorter versions for a narrow window.
fn folder_status(app: &App, shows_selected: bool) -> [String; 2] {
    let n = app.visible.len();
    let count = if app.is_loading() && n == 0 {
        "Loading".to_string()
    } else if !app.marks.is_empty() && !shows_selected {
        format!("{} of {n} selected", app.marks.len())
    } else if n == 1 {
        "1 item".to_string()
    } else {
        format!("{n} items")
    };
    let full = match app.free {
        Some(free) => format!("{count} · {} free", fmt::size(free)),
        None => count.clone(),
    };
    [full, count]
}

/// The clipboard, on the right of the footer.
struct Chip {
    what: String,
    /// "Paste here" or "Move here", when `p` would put it somewhere new.
    paste: Option<&'static str>,
}

fn chip(app: &App, icons: Icons) -> Option<Chip> {
    let clip = app.clip.as_ref()?;
    let n = clip.paths.len();
    let glyph = match (icons, clip.cut) {
        (Icons::Nerd, false) => "\u{f0c5} ",
        (Icons::Nerd, true) => "\u{f0c4} ",
        (_, false) => "⧉ ",
        (_, true) => "",
    };
    let what = format!("{glyph}{n} {}", if clip.cut { "cut" } else { "copied" });
    let paste = paste_here(app).then_some(if clip.cut { "Move here" } else { "Paste here" });
    Some(Chip { what, paste })
}

impl Chip {
    fn width(&self) -> u16 {
        let paste = self.paste.map_or(0, |p| 5 + fmt::width(p));
        (fmt::width(&self.what) + paste + 2) as u16
    }

    /// Draws the chip so it ends at `right`. Returns where the space left
    /// of it ends.
    fn draw(&self, buf: &mut Buffer, right: u16, y: u16, app: &mut App, th: &Theme) -> u16 {
        let w = self.width();
        let x = right.saturating_sub(w);
        let rect = Rect::new(x, y, w, 1);
        let style = chip_style(th);
        fill(buf, rect, style);
        let mut at = text(buf, x + 1, y, &self.what, w, style);
        if let Some(paste) = self.paste {
            at = text(buf, at + 3, y, "p", 1, style.add_modifier(Modifier::BOLD));
            text(buf, at + 1, y, paste, w, style);
            app.hits.push((rect, Hit::Key(KeyCode::Char('p'))));
        }
        x.saturating_sub(3)
    }
}

/// Accent text on a wash of the accent, half as strong as the selection's
/// so the two don't read alike.
fn chip_style(th: &Theme) -> Style {
    let bg = match (th.sel.bg, th.chrome.bg) {
        (Some(Color::Rgb(r, g, b)), Some(Color::Rgb(r0, g0, b0))) => {
            let mid = |a: u8, b: u8| ((a as u16 + b as u16) / 2) as u8;
            Some(Color::Rgb(mid(r, r0), mid(g, g0), mid(b, b0)))
        }
        (bg, _) => bg,
    };
    Style { bg, ..th.accent }
}

// Panels

/// The surface of the key panels and the task list: the soft background,
/// without the bold the plain theme gives it.
pub fn surface(th: &Theme) -> Style {
    Style {
        bg: th.soft.bg,
        ..Style::new()
    }
}

/// Space between a key and its label, and between columns.
const KEY_GAP: u16 = 2;
const COL_GAP: u16 = 4;

/// What can follow the keys typed so far, in columns above the footer, with
/// "Esc Cancel" in the footer. False, and nothing drawn, when nothing can.
fn which_key(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) -> bool {
    let Some((lead, moves_only)) = lead(app) else {
        return false;
    };
    let groups = following(lead, moves_only);
    if groups.is_empty() {
        return false;
    }
    let typed = app.keys.show();
    let name = lead_name(lead);
    let x = area.x + 2;
    let title_w = (fmt::width(&typed) + 1 + fmt::width(name)) as u16;
    let cols_x = x + (title_w + COL_GAP).max(10);
    let room = area.right().saturating_sub(cols_x + 2);
    let columns = arrange(&groups, room);
    // Kept clear of the top line.
    let max_rows = area.y.saturating_sub(buf.area.y + 3) as usize;
    let rows = columns
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0)
        .min(max_rows) as u16;
    let top = area.y - rows - 2;
    let panel = Rect::new(area.x, top, area.width, rows + 3);
    Clear.render(panel, buf);
    fill(buf, panel, surface(th));

    let at = text(
        buf,
        x,
        top + 1,
        &typed,
        title_w,
        th.accent.add_modifier(Modifier::BOLD),
    );
    text(buf, at + 1, top + 1, name, title_w, th.dim);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut cx = cols_x;
    for col in &columns {
        let (kw, lw) = col_widths(col);
        let label_w = lw.min(area.right().saturating_sub(cx + kw + KEY_GAP + 2));
        for (&(key, label), y) in col.iter().zip(top + 1..top + 1 + rows) {
            text(buf, cx, y, key, kw, bold);
            let label = fmt::ellipsize_end(label, label_w as usize);
            text(buf, cx + kw + KEY_GAP, y, &label, label_w, Style::new());
        }
        cx += kw + KEY_GAP + lw + COL_GAP;
    }
    keys(
        buf,
        x,
        area.y,
        area.width.saturating_sub(4),
        &[("Esc", "Cancel")],
        th,
    );
    true
}

/// Widths of the keys and of the labels in a column.
fn col_widths(col: &[(&str, &str)]) -> (u16, u16) {
    let keys = col.iter().map(|(k, _)| fmt::width(k)).max().unwrap_or(0);
    let labels = col.iter().map(|(_, l)| fmt::width(l)).max().unwrap_or(0);
    (keys as u16, labels as u16)
}

/// The groups in columns `room` wide at most, as short as can be: each group
/// in columns of its own when that fits, else flowing one after another.
fn arrange<'a>(groups: &[Vec<(&'a str, &'a str)>], room: u16) -> Vec<Vec<(&'a str, &'a str)>> {
    let all = groups.concat();
    let width = |cols: &[Vec<(&str, &str)>]| {
        let content: u16 = cols
            .iter()
            .map(|c| {
                let (kw, lw) = col_widths(c);
                kw + KEY_GAP + lw
            })
            .sum();
        content + COL_GAP * (cols.len() as u16).saturating_sub(1)
    };
    for apart in [true, false] {
        for rows in 1..=all.len() {
            let cols: Vec<Vec<_>> = if apart {
                groups
                    .iter()
                    .flat_map(|g| g.chunks(rows).map(<[_]>::to_vec))
                    .collect()
            } else {
                all.chunks(rows).map(<[_]>::to_vec).collect()
            };
            if width(&cols) <= room {
                return cols;
            }
        }
    }
    // Too narrow for anything: one column, cut at the edge.
    vec![all]
}

/// The `?` list over the browser, scrolled by `App::help_top`, with its
/// own footer.
pub fn help(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let (top, scrolls) = panel(buf, area, KEYS, app.help_top, th);
    app.help_top = top;
    let footer = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    Clear.render(footer, buf);
    let pairs: &[(&str, &str)] = if scrolls {
        &[("j k", "Scroll"), ("Esc", "Close")]
    } else {
        &[("Esc", "Close")]
    };
    keys(
        buf,
        footer.x + 2,
        footer.y,
        footer.width.saturating_sub(4),
        pairs,
        th,
    );
}

/// A line of a key list.
enum Line<'a> {
    Head(&'a str),
    Key(String, &'a str),
    Gap,
}

/// Groups of keys in columns on a panel over everything but the footer,
/// which is dimmed. A group without a name gets no heading. `top` lines are
/// scrolled off. Returns `top` held to what there is, and whether there is
/// more than fits.
pub fn panel(
    buf: &mut Buffer,
    area: Rect,
    groups: &[(&str, &[(&str, &str)])],
    top: usize,
    th: &Theme,
) -> (usize, bool) {
    backdrop(buf, area, th);
    let room = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    let blocks: Vec<Vec<Line>> = groups
        .iter()
        .map(|(name, keys)| block(name, keys))
        .collect();
    let heights: Vec<usize> = blocks.iter().map(Vec::len).collect();
    // As many columns as fit side by side, each with whole groups.
    let mut packed = pack(&heights, 1);
    for n in (2..=4).rev() {
        let cols = pack(&heights, n);
        let w: u16 = cols
            .iter()
            .map(|c| block_widths(&blocks[c.clone()]).2)
            .sum();
        if w + COL_GAP * (cols.len() as u16 - 1) + 4 <= room.width {
            packed = cols;
            break;
        }
    }
    let mut blocks = blocks.into_iter();
    let columns: Vec<Vec<Line>> = packed
        .iter()
        .map(|c| {
            let mut col = Vec::new();
            for b in blocks.by_ref().take(c.len()) {
                if !col.is_empty() {
                    col.push(Line::Gap);
                }
                col.extend(b);
            }
            col
        })
        .collect();

    let widths: Vec<(u16, u16, u16)> = columns.iter().map(|c| line_widths(c)).collect();
    let content: u16 = widths.iter().map(|w| w.2).sum::<u16>()
        + COL_GAP * (columns.len() as u16).saturating_sub(1);
    let w = (content + 4).min(room.width);
    let tall = columns.iter().map(Vec::len).max().unwrap_or(0);
    let h = (tall as u16 + 2).min(room.height);
    let rect = Rect::new(
        room.x + (room.width - w) / 2,
        room.y + (room.height - h) / 2,
        w,
        h,
    );
    Clear.render(rect, buf);
    fill(buf, rect, surface(th));
    let shown = h.saturating_sub(2) as usize;
    let top = top.min(tall.saturating_sub(shown));
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut x = rect.x + 2;
    for (col, (kw, _, cw)) in columns.iter().zip(widths) {
        let cw = cw.min(rect.right().saturating_sub(x + 2));
        for (line, y) in col.iter().skip(top).zip(rect.y + 1..rect.bottom() - 1) {
            match line {
                Line::Head(name) => {
                    text(buf, x, y, name, cw, th.dim);
                }
                Line::Key(key, label) => {
                    text(buf, x, y, key, kw, bold);
                    let lw = cw.saturating_sub(kw + KEY_GAP);
                    let label = fmt::ellipsize_end(label, lw as usize);
                    text(buf, x + kw + KEY_GAP, y, &label, lw, Style::new());
                }
                Line::Gap => {}
            }
        }
        x += cw + COL_GAP;
    }
    (top, tall > shown)
}

/// A group's lines: its heading, then its keys, neighbors with the same
/// label on one line.
fn block<'a>(name: &'a str, keys: &'a [(&'a str, &'a str)]) -> Vec<Line<'a>> {
    let mut lines = Vec::new();
    if !name.is_empty() {
        lines.push(Line::Head(name));
    }
    for &(key, label) in keys {
        match lines.last_mut() {
            Some(Line::Key(keys, last)) if *last == label => {
                keys.push_str("  ");
                keys.push_str(key);
            }
            _ => lines.push(Line::Key(key.to_string(), label)),
        }
    }
    lines
}

/// Widths of the keys, the labels, and the whole of some lines.
fn line_widths(lines: &[Line]) -> (u16, u16, u16) {
    let (mut kw, mut lw, mut head) = (0, 0, 0);
    for line in lines {
        match line {
            Line::Head(name) => head = head.max(fmt::width(name)),
            Line::Key(key, label) => {
                kw = kw.max(fmt::width(key));
                lw = lw.max(fmt::width(label));
            }
            Line::Gap => {}
        }
    }
    let (kw, lw) = (kw as u16, lw as u16);
    (kw, lw, (kw + KEY_GAP + lw).max(head as u16))
}

fn block_widths(blocks: &[Vec<Line>]) -> (u16, u16, u16) {
    let (kw, lw, head) = blocks
        .iter()
        .map(|b| line_widths(b))
        .fold((0, 0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1), a.2.max(b.2)));
    (kw, lw, head.max(kw + KEY_GAP + lw))
}

/// Splits blocks `heights` lines tall, in order, into at most `n` columns as
/// short as can be, with a blank line between blocks in a column.
fn pack(heights: &[usize], n: usize) -> Vec<Range<usize>> {
    let n = n.max(1);
    // Taller columns until they fit. One as tall as everything always does.
    let mut limit = heights.iter().copied().max().unwrap_or(0);
    loop {
        let mut cols = Vec::new();
        let (mut start, mut h) = (0, 0);
        for (i, &bh) in heights.iter().enumerate() {
            let need = if i == start { bh } else { h + 1 + bh };
            if need > limit {
                cols.push(start..i);
                (start, h) = (i, bh);
            } else {
                h = need;
            }
        }
        cols.push(start..heights.len());
        if cols.len() <= n {
            return cols;
        }
        limit += 1;
    }
}

/// Dims what is drawn in `area`, but for the footer on its last row, which
/// holds the keys for the panel on top. Text fades to the faint color;
/// pictures go, as their cells can't be dimmed.
pub fn backdrop(buf: &mut Buffer, area: Rect, th: &Theme) {
    let area = Rect {
        height: area.height.saturating_sub(1),
        ..area
    }
    .intersection(buf.area);
    for pos in area.positions() {
        let Some(cell) = buf.cell_mut(pos) else {
            continue;
        };
        let sym = cell.symbol();
        let picture = cell.diff_option == CellDiffOption::Skip
            || sym.contains(kitty::PLACEHOLDER)
            || sym == "▀"
            || sym == "▄";
        if picture {
            cell.reset();
        } else {
            cell.modifier.remove(Modifier::BOLD);
            cell.set_style(th.faint);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    use ratatui::crossterm::event::{Event, KeyEvent, KeyModifiers};

    use super::super::app::Clip;
    use super::super::input::{self, Clicks};
    use super::super::work::{Done, Listing, Msg};
    use super::*;
    use crate::entry::Sort;
    use crate::fsops::tests::TempDir;

    const ALL: Tools = Tools {
        leaf: true,
        editor: true,
    };

    /// A browser in `dir`, listing what is there.
    fn browse_in(dir: &Path) -> (App, Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = App::new(dir.to_path_buf(), None, Sort::default(), false, tx);
        let mut entries: Vec<Entry> = fs::read_dir(dir)
            .unwrap()
            .map(|e| Entry::from_path(&e.unwrap().path()).unwrap())
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let listing = Listing {
            entries,
            mtime: None,
            sort: Sort::default(),
        };
        app.on_dir(dir.to_path_buf(), Ok(listing));
        (app, rx)
    }

    fn select(app: &mut App, name: &str) {
        let i = (0..app.visible.len())
            .find(|&i| app.entry(i).is_some_and(|e| e.name == name))
            .unwrap();
        app.select(i);
    }

    fn press(app: &mut App, c: char) {
        let k = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        input::handle(app, &mut Clicks::default(), Event::Key(k));
    }

    fn keys_of(pairs: &[(&str, &str)]) -> Vec<String> {
        pairs.iter().map(|(k, l)| format!("{k} {l}")).collect()
    }

    #[test]
    fn hints_follow_the_selection() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        fs::create_dir(dir.join("docs")).unwrap();
        fs::write(dir.join("photos.zip"), b"PK\x03\x04\0\0").unwrap();
        fs::write(dir.join("notes.md"), "# Notes").unwrap();
        fs::write(dir.join("main.rs"), "fn main() {}").unwrap();
        fs::write(dir.join("blob.bin"), [0u8, 1, 2]).unwrap();
        let mut db = b"SQLite format 3\0".to_vec();
        db.resize(512, 0);
        fs::write(dir.join("app.db"), db).unwrap();
        let (mut app, _rx) = browse_in(dir);
        let hints = |app: &App, tools| keys_of(&suggest(app, None, tools).1);

        select(&mut app, "docs");
        assert_eq!(
            hints(&app, ALL),
            ["Enter Open", "Space Quick Look", "r Rename", "? Keys"]
        );
        select(&mut app, "photos.zip");
        assert_eq!(hints(&app, ALL)[..2], ["X Extract", "Enter Look inside"]);
        select(&mut app, "app.db");
        assert_eq!(hints(&app, ALL)[0], "Enter Explore");
        select(&mut app, "notes.md");
        assert_eq!(hints(&app, ALL)[0], "Enter Read");
        // Without Leaf, Markdown is text for the editor.
        let no_leaf = Tools {
            leaf: false,
            editor: true,
        };
        assert_eq!(hints(&app, no_leaf)[0], "Enter Edit");
        select(&mut app, "main.rs");
        assert_eq!(hints(&app, ALL)[0], "Enter Edit");
        let none = Tools {
            leaf: false,
            editor: false,
        };
        assert_eq!(hints(&app, none)[0], "Enter Open");
        select(&mut app, "blob.bin");
        assert_eq!(hints(&app, ALL)[0], "Enter Open");

        // A file git sees changed can show its diff.
        let out = "1 .M N... 100644 100644 100644 de98 de98 main.rs\0? photos.zip";
        let git = Status::parse(dir, out.as_bytes());
        select(&mut app, "main.rs");
        let with_git = keys_of(&suggest(&app, Some(&git), ALL).1);
        assert_eq!(with_git[2], "gd Diff");
        // Not one it didn't change, nor a binary file, which has no diff.
        for name in ["notes.md", "photos.zip"] {
            select(&mut app, name);
            let hints = keys_of(&suggest(&app, Some(&git), ALL).1);
            assert!(!hints.contains(&"gd Diff".into()), "{name}");
        }
    }

    #[test]
    fn marked_items_and_an_empty_folder() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        for name in ["a", "b", "c"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let (mut app, _rx) = browse_in(dir);
        app.marks.insert(dir.join("a"));
        app.marks.insert(dir.join("c"));
        let (selected, keys) = suggest(&app, None, ALL);
        assert_eq!(selected.as_deref(), Some("2 selected"));
        assert_eq!(
            keys_of(&keys),
            ["yy Copy", "dd Cut", "D Trash", "Esc Clear"]
        );
        // The count on the right doesn't say the same again.
        assert_eq!(folder_status(&app, true)[1], "3 items");
        assert_eq!(folder_status(&app, false)[1], "2 of 3 selected");

        let empty = dir.join("empty");
        fs::create_dir(&empty).unwrap();
        let (mut app, _rx) = browse_in(&empty);
        let hints = |app: &App| keys_of(&suggest(app, None, ALL).1);
        assert_eq!(hints(&app), ["a New folder", "- Up"]);
        // The clipboard on the right offers to paste: no need twice.
        app.clip = Some(Clip {
            paths: vec![dir.join("a")],
            cut: false,
        });
        assert_eq!(hints(&app), ["a New folder", "- Up"]);
        assert_eq!(chip(&app, Icons::None).unwrap().paste, Some("Paste here"));
    }

    #[test]
    fn paste_here_only_somewhere_new() {
        let tmp = TempDir::new();
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("a.txt"), "a").unwrap();

        // Copied in its own folder: pasting there is no guess.
        let (mut app, _rx) = browse_in(&src);
        press(&mut app, 'y');
        press(&mut app, 'y');
        let chip_here = chip(&app, Icons::None).unwrap();
        assert_eq!(chip_here.what, "⧉ 1 copied");
        assert_eq!(chip_here.paste, None);

        // In another folder it is, and pasting is the first thing offered.
        let clip = app.clip.take();
        let (mut app, rx) = browse_in(&dst);
        app.clip = clip;
        assert_eq!(chip(&app, Icons::None).unwrap().paste, Some("Paste here"));
        app.clip.as_mut().unwrap().cut = true;
        let cut = chip(&app, Icons::None).unwrap();
        assert_eq!((cut.what.as_str(), cut.paste), ("1 cut", Some("Move here")));
        app.clip.as_mut().unwrap().cut = false;

        // After pasting, the result says `u` undoes it, until the next key.
        press(&mut app, 'p');
        app.on_done(next_done(&rx));
        let status = app.status.as_ref().unwrap();
        assert_eq!(
            (status.text.as_str(), status.undo),
            ("Copied “a.txt”", true)
        );
        press(&mut app, 'j');
        assert!(app.status.is_none());
        // And now that it's here, pasting again isn't offered.
        let (mut again, _rx) = browse_in(&dst);
        again.clip = app.clip.take();
        assert_eq!(chip(&again, Icons::None).unwrap().paste, None);
    }

    /// The end of the next job, whether a plain one or a task (copy, move,
    /// Trash).
    fn next_done(rx: &Receiver<Msg>) -> Done {
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Msg::Done(done) | Msg::Task(_, tasks::Event::Done(done)) => return done,
                _ => {}
            }
        }
    }

    #[test]
    fn a_rename_can_be_undone_and_a_message_cannot() {
        let tmp = TempDir::new();
        fs::write(tmp.path().join("a"), "a").unwrap();
        let (mut app, _rx) = browse_in(tmp.path());
        app.say("Copied path");
        assert!(!app.status.as_ref().unwrap().undo);
        press(&mut app, 'C');
        press(&mut app, 'b');
        input::handle(
            &mut app,
            &mut Clicks::default(),
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        );
        let status = app.status.as_ref().unwrap();
        assert_eq!(
            (status.text.as_str(), status.undo),
            ("Renamed to “b”", true)
        );
    }

    #[test]
    fn one_filter_match_opens_with_enter() {
        let tmp = TempDir::new();
        fs::create_dir(tmp.path().join("docs")).unwrap();
        fs::create_dir(tmp.path().join("src")).unwrap();
        let (mut app, _rx) = browse_in(tmp.path());
        let th = Theme::detect(None, false);
        let line = |app: &App| {
            let area = Rect::new(0, 0, 60, 1);
            let mut buf = Buffer::empty(area);
            filter(&mut buf, area, app, &th);
            let s: String = buf.content.iter().map(|c| c.symbol()).collect();
            s.trim().to_string()
        };
        app.mode = Mode::Filter;
        app.set_filter("s".into());
        assert_eq!(line(&app), "Enter Done   Esc Clear");
        app.set_filter("do".into());
        assert_eq!(line(&app), "Enter Open docs   Esc Clear");
    }

    #[test]
    fn which_key_lists_what_can_follow() {
        let next = |lead, moves_only| -> Vec<&str> {
            following(lead, moves_only)
                .concat()
                .iter()
                .map(|(k, _)| *k)
                .collect()
        };
        assert_eq!(next('g', false), ["g", "x", "s", "d", "D", "t", "T"]);
        assert_eq!(next('y', false), ["y", "j", "p", "n"]);
        assert_eq!(next('Z', false), ["Z", "Q"]);
        // After an operator, only moves.
        assert_eq!(next('g', true), ["g"]);
        assert_eq!(next('f', true), ["x"]);
        assert!(next('z', true).is_empty());

        // Keys in groups: `gd` and `gD` stay together when there is room,
        // as there is in a window 120 columns wide.
        let groups = following('g', false);
        let cols = arrange(&groups, 106);
        assert_eq!(cols.len(), 4);
        assert_eq!(cols[2], [("d", "Diff"), ("D", "Full-screen diff")]);
    }

    #[test]
    fn which_key_opens_once_a_command_waits() {
        let tmp = TempDir::new();
        let (mut app, _rx) = browse_in(tmp.path());
        assert!(app.keys.due().is_none());
        press(&mut app, 'g');
        let due = app.keys.due().expect("a panel to open");
        assert!(due > std::time::Instant::now());
        assert_eq!(lead(&app), Some(('g', false)));
        // Once open, it waits for nothing more, so the loop doesn't spin.
        app.keys.open = true;
        assert!(app.keys.due().is_none());
        press(&mut app, 'g');
        assert!(app.keys.due().is_none() && !app.keys.open);

        press(&mut app, 'y');
        press(&mut app, 'g');
        assert_eq!(lead(&app), Some(('g', true)));
    }

    #[test]
    fn groups_pack_into_short_columns() {
        assert_eq!(pack(&[3, 3, 3], 3), [0..1, 1..2, 2..3]);
        assert_eq!(pack(&[3, 3, 3], 2), [0..2, 2..3]);
        assert_eq!(pack(&[5, 1, 1, 1], 2), [0..1, 1..4]);
        assert_eq!(pack(&[4, 4], 1).len(), 1);
    }
}
