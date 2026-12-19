//! The footer and the help for keys: the keys that fit the selection, the
//! clipboard, what was just done, the which-key panel that opens while a
//! half-typed command waits, and the `?` list. All of them show the keys of
//! the keymap, so they follow the config.

use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::SystemTime;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Clear, Widget};

use super::app::{App, Hit, Mode};
use super::keymap::{self, ACTIONS, Action, Group, Key, Keymap, Lookup};
use super::theme::Theme;
use super::ui::{Ctx, edit_line, fill, keys, keys_at, keys_width, text, text_right};
use super::{db, extract, table, tasks};
use crate::entry::Entry;
use crate::git::Status;
use crate::glyph::Icons;
use crate::{archive, doc, editor, fmt, kitty, leaf};

/// A key and what it does, as the panels show them.
type Pair = (String, String);

/// Keys as the hints and the `?` list show them: an operator doubled, as it
/// acts on the selection that way (`yy`), and the jump with its letter (`fx`).
fn shown(action: Action, keys: &[Key]) -> String {
    let mut all = keys.to_vec();
    if action.operator() {
        all.extend_from_slice(keys);
    }
    if action == Action::JumpToLetter {
        all.push(Key::char('x'));
    }
    keymap::label(&all)
}

/// The first keys of `action` as hints show them, if it has any.
pub(super) fn key_of(map: &Keymap, action: Action) -> Option<String> {
    map.triggers(action).next().map(|t| shown(action, t))
}

/// The first keys of the move `action` that still move after the operator
/// keys `op`, skipping those a key after the operator takes (`yn` copies
/// the name even when `n` moves down).
fn move_after<'a>(map: &'a Keymap, op: &[Key], action: Action) -> Option<&'a [Key]> {
    map.triggers(action).find(|t| {
        let after = |n: usize| map.lookup(&[op, &t[..n]].concat());
        (1..t.len()).all(|n| !matches!(after(n), Lookup::Action(_)))
            && after(t.len()) == Lookup::None
    })
}

/// Keys by group for the `?` list: up to three for each action, with
/// examples of a count, a move after an operator and a `:` command.
fn key_list(map: &Keymap) -> Vec<(&'static str, Vec<Pair>)> {
    Group::ALL
        .iter()
        .map(|&group| {
            let mut pairs = Vec::new();
            for info in ACTIONS.iter().filter(|i| i.group == group) {
                let keys: Vec<String> = map
                    .triggers(info.action)
                    .take(3)
                    .map(|t| shown(info.action, t))
                    .collect();
                if !keys.is_empty() {
                    pairs.push((keys.join("  "), info.label.to_string()));
                }
                pairs.extend(examples(map, info.action));
            }
            (group.name(), pairs)
        })
        .collect()
}

/// The examples the `?` list shows after `action`, with the keys they take
/// now.
fn examples(map: &Keymap, action: Action) -> Vec<Pair> {
    let first = |a: Action| map.triggers(a).next();
    let join = |parts: &[&[Key]]| keymap::label(&parts.concat());
    let mut out = Vec::new();
    match action {
        Action::Down => {
            if let Some(down) = first(Action::Down) {
                out.push((join(&[&[Key::char('5')], down]), "Down 5 items".into()));
            }
        }
        Action::Paste => {
            if let Some(copy) = first(Action::Copy)
                && let Some(down) = move_after(map, copy, Action::Down)
            {
                out.push((join(&[copy, down]), "Copy this and the next".into()));
            }
            if let Some(cut) = first(Action::Cut)
                && let Some(last) = move_after(map, cut, Action::Last)
            {
                out.push((join(&[cut, last]), "Cut to the last item".into()));
            }
        }
        Action::CommandLine => {
            if let Some(colon) = first(Action::CommandLine) {
                let cd = [Key::char('c'), Key::char('d')];
                out.push((join(&[colon, &cd]), "Go to a folder".into()));
                let fix = [Key::char('f'), Key::char('i'), Key::char('x')];
                out.push((join(&[colon, &fix]), "Tell us what to fix".into()));
            }
        }
        _ => {}
    }
    out
}

/// What the which-key panel shows: its title, and what can follow the keys
/// typed so far, in groups. None when nothing waits.
fn following(app: &App) -> Option<(String, Vec<Vec<Pair>>)> {
    let map = &app.keymap;
    if app.keys.letter() {
        let x = vec![("x".to_string(), "Next name starting with x".to_string())];
        return Some(("Jump".into(), vec![x]));
    }
    let op = app.keys.op();
    let seq = app.keys.seq();
    if let Some((op, op_keys)) = op
        && seq.is_empty()
    {
        // The operator again, a move, then keys bound after the operator's.
        let verb = op.label();
        let mut first = vec![(keymap::label(op_keys), verb.to_string())];
        if let Some(down) = move_after(map, op_keys, Action::Down) {
            first.push((keymap::label(down), format!("{verb} this and the next")));
        }
        if let Some(last) = move_after(map, op_keys, Action::Last) {
            first.push((keymap::label(last), format!("{verb} to the last item")));
        }
        let mut groups = vec![first];
        groups.extend(grouped(map, &map.next(op_keys)));
        return Some((verb.to_string(), groups));
    }
    if seq.is_empty() {
        return None;
    }
    // After an operator, or in visual mode, only moves can follow, unless
    // they were bound after the operator's keys.
    let moves_only = op.is_some() || matches!(app.mode, Mode::Visual(_));
    let mut next = match op {
        Some((_, op_keys)) => map.next(&[op_keys, seq].concat()),
        None => Vec::new(),
    };
    for (key, does) in map.next(seq) {
        let fits = match does {
            Some(a) => a.moves() || op.is_some_and(|(op, _)| op == a),
            None => {
                let more = [seq, &[key]].concat();
                ACTIONS
                    .iter()
                    .filter(|i| i.action.moves())
                    .any(|i| map.triggers(i.action).any(|t| t.starts_with(&more)))
            }
        };
        if (fits || !moves_only) && !next.iter().any(|(k, _)| *k == key) {
            next.push((key, does));
        }
    }
    let title = title(map, &next);
    Some((title, grouped(map, &next)))
}

/// Next keys in groups, in the order of the `?` list. Keys that only lead
/// to more come last.
fn grouped(map: &Keymap, next: &[(Key, Option<Action>)]) -> Vec<Vec<Pair>> {
    let order = |a: Action| ACTIONS.iter().position(|i| i.action == a);
    let mut groups = Vec::new();
    for group in Group::ALL {
        let mut in_group: Vec<(Key, Action)> = next
            .iter()
            .filter_map(|&(k, does)| does.map(|a| (k, a)))
            .filter(|(_, a)| a.info().group == group)
            .collect();
        in_group.sort_by_key(|&(_, a)| order(a));
        if !in_group.is_empty() {
            groups.push(
                in_group
                    .into_iter()
                    .map(|(k, a)| (k.label(), map.label(a).to_string()))
                    .collect(),
            );
        }
    }
    let more: Vec<Pair> = next
        .iter()
        .filter(|(_, does)| does.is_none())
        .map(|(k, _)| (k.label(), "More keys".to_string()))
        .collect();
    if !more.is_empty() {
        groups.push(more);
    }
    groups
}

/// The which-key panel's title: the first word every label shares (Quit,
/// Replace), else the group most of the keys belong to.
fn title(map: &Keymap, next: &[(Key, Option<Action>)]) -> String {
    let labels: Vec<&str> = next
        .iter()
        .filter_map(|(_, a)| a.map(|a| map.label(a)))
        .collect();
    let word = |l: &str| l.split([' ', ',']).next().unwrap_or_default().to_string();
    if let [first, rest @ ..] = labels.as_slice()
        && !rest.is_empty()
        && rest.iter().all(|l| word(l) == word(first))
    {
        return word(first);
    }
    let count = |g: Group| {
        next.iter()
            .filter(|(_, a)| a.is_some_and(|a| a.info().group == g))
            .count()
    };
    Group::ALL
        .into_iter()
        .filter(|&g| count(g) > 0)
        .max_by_key(|&g| (count(g), std::cmp::Reverse(g as usize)))
        .map_or_else(String::new, |g| g.name().to_string())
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
    let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, l)| (k.as_str(), *l)).collect();
    let undo_key = app.keymap.first(Action::Undo);
    let undo = undo_key.as_deref().map(|k| [(k, "Undo")]);
    let undo_w = |said_undo: bool| match &undo {
        Some(pair) if said_undo => 3 + keys_width(pair),
        _ => 0,
    };
    let need = match &said {
        Some((text, _, undo)) => fmt::width(text) as u16 + undo_w(*undo),
        None if busy => tasks::WIDTH,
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
        Some((said, error, said_undo)) => {
            let style = if error { th.error } else { Style::new() };
            let room = w.saturating_sub(undo_w(said_undo));
            let line = fmt::ellipsize_end(&said, room as usize);
            let end = text(buf, x, y, &line, room, style);
            if said_undo
                && let Some(pair) = &undo
                && let Some(rect) = keys_at(buf, end + 3, y, undo_w(true), pair, th).pop()
            {
                app.hits.push((rect, Hit::Act(Action::Undo)));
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

/// The footer while filtering. With a single match, Enter opens it.
pub fn filter(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let w = area.width.saturating_sub(4);
    let esc = ("Esc", "Clear");
    let enter = match app.current() {
        Some(e) if app.visible.len() == 1 && !app.filter.is_empty() => {
            let room = w.saturating_sub(keys_width(&[("Enter", ""), esc]) + 3);
            let label = format!("{} {}", enter_label(e, tools(), app.picker), e.name);
            fmt::ellipsize_end(&label, room as usize)
        }
        _ => "Done".to_string(),
    };
    keys(buf, area.x + 2, area.y, w, &[("Enter", &enter), esc], th);
}

/// The left of the footer when nothing else is said: how many are selected,
/// if any are, and the keys that fit, most useful first. Actions without a
/// key are left out.
fn suggest(
    app: &App,
    git: Option<&Status>,
    tools: Tools,
) -> (Option<String>, Vec<(String, &'static str)>) {
    use Action as A;
    let map = &app.keymap;
    let pick = |hints: &[(Action, &'static str)]| -> Vec<(String, &'static str)> {
        hints
            .iter()
            .filter_map(|&(a, label)| Some((key_of(map, a)?, label)))
            .collect()
    };
    let selected = format!("{} selected", app.marks.len());
    // In the Trash, `D` deletes for good.
    let trash = if app.showing_trash() {
        "Delete"
    } else {
        "Trash"
    };
    // Picked items in the Trash are most likely there to go back.
    let put_back = app.showing_trash_top().then_some((A::PutBack, "Put Back"));
    if matches!(app.mode, Mode::Visual(_)) {
        // The operators act at once here, so they aren't doubled.
        let hints = put_back.into_iter().chain([
            (A::Copy, "Copy"),
            (A::Cut, "Cut"),
            (A::Trash, trash),
            (A::OtherEnd, "Other end"),
            (A::Clear, "Cancel"),
        ]);
        let keys = hints
            .filter_map(|(a, label)| Some((map.first(a)?, label)))
            .collect();
        return (Some(selected), keys);
    }
    if !app.marks.is_empty() {
        // Esc clears a filter before it clears the marks.
        let esc = if app.filter.is_empty() {
            "Clear"
        } else {
            "Clear filter"
        };
        let hints: Vec<_> = put_back
            .into_iter()
            .chain([
                (A::Copy, "Copy"),
                (A::Cut, "Cut"),
                (A::Trash, trash),
                (A::Clear, esc),
            ])
            .collect();
        let keys = pick(&hints);
        return (Some(selected), keys);
    }
    let read_only = app.arc.inside(&app.cwd);
    let Some(e) = app.current() else {
        let keys = if app.is_loading() {
            Vec::new()
        } else if !app.filter.is_empty() {
            pick(&[(A::Clear, "Clear filter")])
        } else {
            let mut hints = Vec::new();
            if !read_only {
                hints.push((A::NewFolder, "New folder"));
                // Unless the clipboard on the right already offers it.
                if app.clip.is_some() && !paste_here(app) {
                    hints.push((A::Paste, "Paste"));
                }
            }
            hints.push((A::Parent, "Up"));
            pick(&hints)
        };
        return (None, keys);
    };
    let mut hints: Vec<_> = put_back.into_iter().collect();
    if app.showing_trash() {
        let empty = if cfg!(windows) {
            "Empty Recycle Bin"
        } else {
            "Empty Trash"
        };
        hints.push((A::EmptyTrash, empty));
    }
    // An archive is more often unpacked than looked into.
    if !e.is_dir && archive::kind(&e.name).is_some() {
        hints.push((A::Extract, "Extract"));
    }
    hints.push((A::Open, enter_label(e, tools, app.picker)));
    hints.push((A::QuickLook, "Quick Look"));
    // Git shows no diff for binary files, which `sniff` tells apart the
    // same way, by a NUL byte.
    if !e.is_dir && git.is_some_and(|s| s.change(&e.path).is_some()) && sniff(e).1 {
        hints.push((A::Diff, "Diff"));
    }
    if !read_only {
        hints.push((A::Rename, "Rename"));
    }
    hints.push((A::Help, "Keys"));
    (None, pick(&hints))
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
fn enter_label(e: &Entry, tools: Tools, picker: bool) -> &'static str {
    if e.is_dir && !e.name.ends_with(".app") {
        return "Open";
    }
    if picker {
        return "Pick";
    }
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
    /// "Paste here" or "Move here", when pasting would put it somewhere new.
    paste: Option<&'static str>,
    /// The key that pastes.
    key: String,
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
    let key = app.keymap.first(Action::Paste).unwrap_or_default();
    Some(Chip { what, paste, key })
}

impl Chip {
    fn width(&self) -> u16 {
        let paste = self
            .paste
            .map_or(0, |p| 4 + fmt::width(&self.key) + fmt::width(p));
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
            let bold = style.add_modifier(Modifier::BOLD);
            at = text(buf, at + 3, y, &self.key, w, bold);
            text(buf, at + 1, y, paste, w, style);
            app.hits.push((rect, Hit::Act(Action::Paste)));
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
pub(super) fn which_key(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) -> bool {
    let Some((name, groups)) = following(app) else {
        return false;
    };
    if groups.is_empty() {
        return false;
    }
    let typed = app.keys.show();
    let x = area.x + 2;
    let title_w = (fmt::width(&typed) + 1 + fmt::width(&name)) as u16;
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
    text(buf, at + 1, top + 1, &name, title_w, th.dim);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut cx = cols_x;
    for col in &columns {
        let (kw, lw) = col_widths(col);
        let label_w = lw.min(area.right().saturating_sub(cx + kw + KEY_GAP + 2));
        for ((key, label), y) in col.iter().zip(top + 1..top + 1 + rows) {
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
fn col_widths(col: &[Pair]) -> (u16, u16) {
    let keys = col.iter().map(|(k, _)| fmt::width(k)).max().unwrap_or(0);
    let labels = col.iter().map(|(_, l)| fmt::width(l)).max().unwrap_or(0);
    (keys as u16, labels as u16)
}

/// The groups in columns `room` wide at most, as short as can be: each group
/// in columns of its own when that fits, else flowing one after another.
fn arrange(groups: &[Vec<Pair>], room: u16) -> Vec<Vec<Pair>> {
    let all = groups.concat();
    let width = |cols: &[Vec<Pair>]| {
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

/// The `?` list over the browser, narrowed by `App::help_search` and
/// scrolled by `App::help_top`, with its own footer.
pub fn help(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let list = search(key_list(&app.keymap), app.help_search.value());
    let none = format!("No keys match “{}”", app.help_search.value());
    let mut groups: Vec<(&str, &[Pair])> = list.iter().map(|(n, p)| (*n, p.as_slice())).collect();
    if groups.is_empty() {
        groups.push((&none, &[]));
    }
    let (top, scrolls) = panel(buf, area, &groups, app.help_top, th);
    app.help_top = top;
    let footer = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    Clear.render(footer, buf);
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if app.help_typing {
        pairs.extend([("Enter", "Done"), ("Esc", "Clear")]);
    } else {
        let slash = if app.help_search.is_empty() {
            "Search"
        } else {
            "Edit"
        };
        pairs.push(("/", slash));
        if scrolls {
            pairs.push(("j k", "Scroll"));
        }
        let esc = if app.help_search.is_empty() {
            "Close"
        } else {
            "Clear"
        };
        pairs.push(("Esc", esc));
    }
    let (mut x, mut w) = (footer.x + 2, footer.width.saturating_sub(4));
    // The search, as it's typed or as it narrows the list, in what the keys
    // leave, though never less than a third.
    if app.help_typing || !app.help_search.is_empty() {
        let mut typed: Vec<char> = vec!['/'];
        typed.extend(app.help_search.chars());
        let at = app.help_search.at() + 1;
        let room = w.saturating_sub(keys_width(&pairs) + 2).max(w / 3);
        let tw = (typed.len() as u16 + 1).min(room);
        let style = if app.help_typing {
            Style::new()
        } else {
            th.dim
        };
        let line = Rect::new(x, footer.y, tw, 1);
        edit_line(buf, line, &typed, at, app.help_typing, style);
        x += tw + 2;
        w = w.saturating_sub(tw + 2);
    }
    keys(buf, x, footer.y, w, &pairs, th);
}

/// The keys whose group, keys or label hold every word of `query`, ignoring
/// case: "tab" finds the Tabs group, "copy path" finds `yp`. Groups left
/// without keys go.
fn search(list: Vec<(&'static str, Vec<Pair>)>, query: &str) -> Vec<(&'static str, Vec<Pair>)> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    list.into_iter()
        .map(|(group, mut pairs)| {
            let name = group.to_lowercase();
            pairs.retain(|(key, label)| {
                let all = format!("{name} {} {}", key.to_lowercase(), label.to_lowercase());
                words.iter().all(|w| all.contains(w))
            });
            (group, pairs)
        })
        .filter(|(_, pairs)| !pairs.is_empty())
        .collect()
}

/// A line of a key list.
enum Line<'a> {
    Head(&'a str),
    Key(&'a str, &'a str),
    Gap,
}

/// Groups of keys in columns on a panel over everything but the footer,
/// which is dimmed. A group without a name gets no heading. `top` lines are
/// scrolled off. Returns `top` held to what there is, and whether there is
/// more than fits.
pub fn panel<K: AsRef<str>, L: AsRef<str>>(
    buf: &mut Buffer,
    area: Rect,
    groups: &[(&str, &[(K, L)])],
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

/// A group's lines: its heading, then its keys.
fn block<'a, K: AsRef<str>, L: AsRef<str>>(name: &'a str, keys: &'a [(K, L)]) -> Vec<Line<'a>> {
    let mut lines = Vec::new();
    if !name.is_empty() {
        lines.push(Line::Head(name));
    }
    lines.extend(keys.iter().map(|(k, l)| Line::Key(k.as_ref(), l.as_ref())));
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

    use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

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

    fn keys_of(pairs: &[(String, &str)]) -> Vec<String> {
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
    fn in_the_trash_d_deletes_and_e_empties() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        for name in ["a", "b"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let (mut app, _rx) = browse_in(dir);
        app.trash = Some(dir.to_path_buf());
        let hints = |app: &App| keys_of(&suggest(app, None, ALL).1);
        assert_eq!(
            hints(&app)[..2],
            [
                "b Put Back".into(),
                format!("E Empty {}", crate::fsops::TRASH)
            ]
        );
        app.marks.insert(dir.join("a"));
        assert_eq!(
            hints(&app),
            ["b Put Back", "yy Copy", "dd Cut", "D Delete", "Esc Clear"]
        );
        // Inside a folder in the Trash, items have no record of their own.
        fs::create_dir(dir.join("album")).unwrap();
        fs::write(dir.join("album/1.jpg"), "1").unwrap();
        let (mut app, _rx) = browse_in(&dir.join("album"));
        app.trash = Some(dir.to_path_buf());
        app.marks.insert(dir.join("album/1.jpg"));
        assert_eq!(hints(&app), ["yy Copy", "dd Cut", "D Delete", "Esc Clear"]);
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

    /// The keys the which-key panel lists after `typed`, and its title.
    fn next_keys(app: &mut App, typed: &str) -> (String, Vec<String>) {
        app.keys = Default::default();
        app.mode = Mode::Normal;
        for c in typed.chars() {
            press(app, c);
        }
        let (title, groups) = following(app).expect("keys to wait");
        let keys = groups.concat().into_iter().map(|(k, _)| k).collect();
        (title, keys)
    }

    #[test]
    fn which_key_lists_what_can_follow() {
        let tmp = TempDir::new();
        let (mut app, _rx) = browse_in(tmp.path());
        let (title, keys) = next_keys(&mut app, "g");
        assert_eq!(title, "Go");
        let mut go = vec!["g", "x", "s", "f", "z", ",", "d", "D", "t", "T"];
        // gz, the zoxide jump, only where zoxide is installed.
        go.retain(|&k| k != "z" || Action::Zoxide.available());
        assert_eq!(keys, go);
        assert_eq!(
            next_keys(&mut app, "y"),
            (
                "Copy".into(),
                vec!["y", "j", "G", "p", "n"]
                    .into_iter()
                    .map(String::from)
                    .collect()
            )
        );
        assert_eq!(next_keys(&mut app, "Z").0, "Quit");
        assert_eq!(next_keys(&mut app, "c").0, "Replace");
        // After an operator, only moves.
        assert_eq!(next_keys(&mut app, "yg").1, ["g"]);
        assert_eq!(next_keys(&mut app, "yf").1, ["x"]);
        assert!(next_keys(&mut app, "yz").1.is_empty());

        // Keys bound in the config show as they are.
        app.keymap.apply("space>f=find_files").unwrap();
        assert_eq!(
            next_keys(&mut app, " "),
            ("Find".into(), vec!["f".to_string()])
        );

        // Keys in groups: `gd` and `gD` stay together when there is room,
        // as there is in a window 120 columns wide.
        let (_, groups) = {
            next_keys(&mut app, "g");
            following(&app).unwrap()
        };
        let cols = arrange(&groups, 106);
        let pair = |k: &str, l: &str| (k.to_string(), l.to_string());
        assert!(cols.contains(&vec![pair("d", "Diff"), pair("D", "Full-screen diff")]));
    }

    #[test]
    fn searching_the_key_list_needs_every_word() {
        let map = Keymap::default();
        let found = |query: &str| search(key_list(&map), query);
        let copy_path = found("COPY path");
        assert_eq!(copy_path.len(), 1);
        assert!(copy_path[0].1.contains(&("yp".into(), "Copy path".into())));
        // A group's name finds all of its keys.
        let tabs = found("tabs");
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].0, "Tabs");
        let all = key_list(&map);
        assert_eq!(Some(&tabs[0]), all.iter().find(|(name, _)| *name == "Tabs"));
        assert!(found("no such key").is_empty());
        assert_eq!(found("").len(), Group::ALL.len());
    }

    #[test]
    fn the_key_list_follows_the_keymap() {
        let mut map = Keymap::default();
        let list = |map: &Keymap| -> Vec<String> {
            key_list(map)
                .into_iter()
                .flat_map(|(_, pairs)| pairs)
                .map(|(k, l)| format!("{k} {l}"))
                .collect()
        };
        let all = list(&map);
        for line in [
            "j  Ctrl-n  ↓ Down",
            "5j Down 5 items",
            "yy Copy",
            "fx Next name starting with a letter",
            "yj Copy this and the next",
            ":cd Go to a folder",
        ] {
            assert!(all.contains(&line.to_string()), "{line}");
        }
        map.apply("j=unbind").unwrap();
        map.apply("y=unbind").unwrap();
        let all = list(&map);
        assert!(all.contains(&"Ctrl-n  ↓ Down".to_string()));
        assert!(all.contains(&"5 Ctrl-n Down 5 items".to_string()));
        // `yn` copies the name, so the example moves with the next key.
        let mut map = Keymap::default();
        map.apply("j=unbind").unwrap();
        map.apply("n=down").unwrap();
        assert!(list(&map).contains(&"y Ctrl-n Copy this and the next".to_string()));
        assert!(
            !all.iter()
                .any(|l| l.ends_with(" Copy") || l.contains("Copy this"))
        );
    }

    #[test]
    fn which_key_opens_once_a_command_waits() {
        let tmp = TempDir::new();
        let (mut app, _rx) = browse_in(tmp.path());
        assert!(app.keys.due().is_none());
        press(&mut app, 'g');
        let due = app.keys.due().expect("a panel to open");
        assert!(due > std::time::Instant::now());
        // Once open, it waits for nothing more, so the loop doesn't spin.
        app.keys.open = true;
        assert!(app.keys.due().is_none());
        press(&mut app, 'g');
        assert!(app.keys.due().is_none() && !app.keys.open);
        assert!(following(&app).is_none());
    }

    #[test]
    fn groups_pack_into_short_columns() {
        assert_eq!(pack(&[3, 3, 3], 3), [0..1, 1..2, 2..3]);
        assert_eq!(pack(&[3, 3, 3], 2), [0..2, 2..3]);
        assert_eq!(pack(&[5, 1, 1, 1], 2), [0..1, 1..4]);
        assert_eq!(pack(&[4, 4], 1).len(), 1);
    }
}
