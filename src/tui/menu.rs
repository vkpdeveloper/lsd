//! The right-click menu: the actions keys already have, for an item or for
//! the folder, each with its key.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Clear, Widget};

use super::app::{App, Hit, Mode, RenameAt};
use super::hints;
use super::keymap;
use super::tabs;
use super::theme::Theme;
use super::ui::{self, fill, text, text_right};
use crate::archive;
use crate::entry::SortKey;
use crate::fmt;

pub struct Menu {
    pub lines: Vec<Line>,
    /// The highlighted line, from hovering or j and k. Always an entry.
    pub sel: Option<usize>,
    /// Where it was opened. It opens with a corner there.
    pub at: Position,
    /// Where it was last drawn: a click on it but off an entry does nothing.
    pub rect: Rect,
    /// Whether the right button moved since the menu opened, so letting go
    /// of it on an entry chooses that entry, as on a Mac.
    pub dragged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Entry(Action),
    Separator,
    Heading(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    OpenInNewTab,
    OpenDefault,
    QuickLook,
    Extract,
    Copy,
    Cut,
    Paste,
    CopyPath,
    CopyName,
    Rename,
    /// In the editor, when several items are marked.
    RenameMany,
    NewFolder,
    Trash,
    EmptyTrash,
    Reveal,
    Hidden,
    Sort(SortKey),
}

impl Menu {
    fn entry(&self, i: usize) -> Option<Action> {
        match self.lines.get(i) {
            Some(&Line::Entry(action)) => Some(action),
            _ => None,
        }
    }

    /// The next entry from the highlighted one, `by` lines on, wrapping.
    fn step(&mut self, by: isize) {
        let n = self.lines.len() as isize;
        let mut i = match self.sel {
            Some(s) => s as isize,
            None if by > 0 => -1,
            None => n,
        };
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            if self.entry(i as usize).is_some() {
                self.sel = Some(i as usize);
                return;
            }
        }
    }
}

/// Opens the menu at `at`: for visible item `item`, or for the folder when
/// None.
pub fn open(app: &mut App, item: Option<usize>, at: Position) {
    use Action::*;
    let paste = app.clip.is_some().then_some(Paste);
    let empty = app.showing_trash().then_some(EmptyTrash);
    let groups: Vec<Vec<Line>> = match item {
        Some(i) => {
            app.pick(i);
            // Like Finder: on a marked item the menu acts on all of them,
            // on any other item only on that one.
            let marked = app.current().is_some_and(|e| app.marks.contains(&e.path));
            if !marked {
                app.marks.clear();
            }
            let folder = app
                .current()
                .is_some_and(|e| e.is_dir && !e.name.ends_with(".app"));
            let archive = app
                .current()
                .is_some_and(|e| !e.is_dir && archive::kind(&e.name).is_some());
            let many = (app.marks.len() > 1).then_some(RenameMany);
            [
                vec![
                    Some(Open),
                    folder.then_some(OpenInNewTab),
                    Some(OpenDefault),
                    Some(QuickLook),
                    archive.then_some(Extract),
                ],
                vec![Some(Copy), Some(Cut), paste, Some(CopyPath), Some(CopyName)],
                vec![Some(Rename), many, Some(NewFolder), Some(Reveal)],
                vec![Some(Trash), empty],
            ]
            .into_iter()
            .map(|g| g.into_iter().flatten().map(Line::Entry).collect())
            .collect()
        }
        None => {
            let sorts = [SortKey::Name, SortKey::Kind, SortKey::Date, SortKey::Size];
            let mut sort = vec![Line::Heading("Sort by")];
            sort.extend(sorts.map(|key| Line::Entry(Sort(key))));
            vec![
                [paste, Some(NewFolder)]
                    .into_iter()
                    .flatten()
                    .map(Line::Entry)
                    .collect(),
                empty.map(Line::Entry).into_iter().collect(),
                vec![Line::Entry(Hidden)],
                sort,
            ]
        }
    };
    let lines = groups
        .into_iter()
        .filter(|g| !g.is_empty())
        .enumerate()
        .flat_map(|(i, g)| (i > 0).then_some(Line::Separator).into_iter().chain(g))
        .collect();
    app.mode = Mode::Menu(Menu {
        lines,
        sel: None,
        at,
        rect: Rect::default(),
        dragged: false,
    });
}

fn label(app: &App, action: Action) -> String {
    let s = match action {
        Action::Open => "Open",
        Action::OpenInNewTab => "Open in a new tab",
        Action::OpenDefault => "Open in default app",
        Action::QuickLook => "Quick Look",
        Action::Extract => "Extract to…",
        Action::Copy => "Copy",
        Action::Cut => "Cut",
        Action::Paste => "Paste",
        Action::CopyPath => "Copy path",
        Action::CopyName => "Copy name",
        Action::Rename => "Rename",
        Action::RenameMany => return format!("Rename {} items", app.marks.len()),
        Action::NewFolder => "New folder",
        // Items in the Trash already.
        Action::Trash if app.showing_trash() => "Delete for good",
        Action::Trash => "Move to Trash",
        Action::EmptyTrash => "Empty Trash",
        Action::Reveal => ui::REVEAL,
        Action::Hidden if app.hidden => "Hide hidden files",
        Action::Hidden => "Show hidden files",
        Action::Sort(SortKey::Name) => "Name",
        Action::Sort(SortKey::Kind) => "Kind",
        Action::Sort(SortKey::Date) => "Date",
        Action::Sort(SortKey::Size) => "Size",
    };
    s.to_string()
}

/// What shows on the right of an entry: the keys that do the same, or for
/// the current sort the list header's arrow.
fn right(app: &App, action: Action) -> Option<String> {
    use keymap::Action as K;
    let same = match action {
        Action::Open => K::Open,
        Action::OpenDefault => K::OpenDefault,
        Action::QuickLook => K::QuickLook,
        Action::Extract => K::Extract,
        Action::Copy => K::Copy,
        Action::Cut => K::Cut,
        Action::Paste => K::Paste,
        Action::CopyPath => K::CopyPath,
        Action::CopyName => K::CopyName,
        Action::Rename => K::Rename,
        Action::RenameMany => K::RenameMany,
        Action::NewFolder => K::NewFolder,
        Action::Trash => K::Trash,
        Action::EmptyTrash => K::EmptyTrash,
        Action::Reveal => K::Reveal,
        Action::Hidden => K::ToggleHidden,
        Action::Sort(key) if key == app.sort.key => {
            let down = matches!(key, SortKey::Date | SortKey::Size) != app.sort.reverse;
            return Some(if down { "▾" } else { "▴" }.into());
        }
        Action::OpenInNewTab | Action::Sort(_) => return None,
    };
    hints::key_of(&app.keymap, same)
}

/// Closes the menu, then does what the entry on line `i` says.
pub fn run(app: &mut App, i: usize) {
    let Mode::Menu(menu) = &app.mode else { return };
    let Some(action) = menu.entry(i) else {
        return;
    };
    app.mode = Mode::Normal;
    match action {
        Action::Open => app.open(),
        Action::OpenInNewTab => {
            if let Some(path) = app.current().map(|e| e.path.clone()) {
                tabs::open(app, path);
            }
        }
        Action::OpenDefault => app.open_default(),
        Action::QuickLook => {
            if app.current().is_some() {
                app.mode = Mode::QuickLook;
            }
        }
        Action::Extract => app.extract_prompt(),
        Action::Copy | Action::Cut => {
            let paths = app.targets();
            app.set_clip(paths, action == Action::Cut);
        }
        Action::Paste => app.paste(),
        Action::CopyPath | Action::CopyName => {
            let paths = app.targets();
            app.copy_text(&paths, action == Action::CopyName);
        }
        Action::Rename => app.start_rename(RenameAt::Extension),
        Action::RenameMany => {
            let paths = app.targets();
            app.start_bulk_rename(paths);
        }
        Action::NewFolder => app.new_folder(),
        Action::Trash => {
            let paths = app.targets();
            app.ask_trash(paths);
        }
        Action::EmptyTrash => app.ask_empty(),
        Action::Reveal => app.show_in_finder(),
        Action::Hidden => app.toggle_hidden(),
        Action::Sort(key) => app.sort_by(key),
    }
}

pub fn key(app: &mut App, k: KeyEvent) {
    let Mode::Menu(menu) = &mut app.mode else {
        return;
    };
    match k.code {
        KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => menu.step(1),
        KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => menu.step(-1),
        KeyCode::Char('g') | KeyCode::Home => {
            menu.sel = None;
            menu.step(1);
        }
        KeyCode::Char('G') | KeyCode::End => {
            menu.sel = None;
            menu.step(-1);
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            if let Some(i) = menu.sel {
                run(app, i);
            }
        }
        KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
        _ => {}
    }
}

/// Mouse events while the menu is open. `hit` is what is under the
/// pointer. Returns whether to draw.
pub fn mouse(app: &mut App, m: MouseEvent, hit: Option<Hit>) -> bool {
    let Mode::Menu(menu) = &mut app.mode else {
        return false;
    };
    let pos = Position::new(m.column, m.row);
    let on = match hit {
        Some(Hit::Menu(i)) => Some(i),
        _ => None,
    };
    if let MouseEventKind::Moved | MouseEventKind::Drag(_) = m.kind {
        menu.dragged |= m.kind == MouseEventKind::Drag(MouseButton::Right);
        let changed = menu.sel != on;
        menu.sel = on;
        return changed;
    }
    // A click on an entry chooses it, and so does letting go of the right
    // button on one after moving there with it held, as on a Mac.
    let choose = match m.kind {
        MouseEventKind::Down(MouseButton::Left | MouseButton::Right) => true,
        MouseEventKind::Up(MouseButton::Right) => menu.dragged,
        _ => false,
    };
    if choose && let Some(i) = on {
        run(app, i);
        return true;
    }
    // On the menu but off its entries nothing happens, so it stays open
    // under a pointer resting on its corner.
    if menu.rect.contains(pos) {
        return false;
    }
    match m.kind {
        // A right click elsewhere opens the menu there.
        MouseEventKind::Down(MouseButton::Right) => match hit {
            Some(Hit::Item(i)) => open(app, Some(i), pos),
            Some(Hit::Background) => open(app, None, pos),
            _ => app.mode = Mode::Normal,
        },
        // Any other click closes it, and does nothing else.
        MouseEventKind::Down(_) => app.mode = Mode::Normal,
        _ => return false,
    }
    true
}

/// Columns between an entry's name and its keys.
const KEY_GAP: u16 = 4;

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let Mode::Menu(menu) = &app.mode else { return };
    let (lines, sel, at) = (menu.lines.clone(), menu.sel, menu.at);
    // Each line's name and what shows on its right.
    let rows: Vec<(String, Option<String>)> = lines
        .iter()
        .map(|line| match *line {
            Line::Entry(action) => (label(app, action), right(app, action)),
            Line::Heading(name) => (name.to_string(), None),
            Line::Separator => (String::new(), None),
        })
        .collect();
    let width = |s: &str| fmt::width(s) as u16;
    let names = rows.iter().map(|(name, _)| width(name)).max().unwrap_or(0);
    let keys = rows.iter().filter_map(|(_, keys)| keys.as_deref());
    let keys = keys.map(width).max().map_or(0, |w| KEY_GAP + w);
    // The footer stays clear, as it says how to move in the menu.
    let room = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    let w = (names + keys + 6).min(room.width);
    let h = (lines.len() as u16 + 2).min(room.height);
    // A corner on the pointer: below and right of it, or above or left of it
    // where there is no room.
    let x = if at.x + w <= room.right() {
        at.x
    } else {
        (at.x + 1).saturating_sub(w).max(room.x)
    };
    let y = if at.y + h <= room.bottom() {
        at.y
    } else {
        (at.y + 1).saturating_sub(h).max(room.y)
    };
    let rect = Rect::new(x, y, w, h);

    hints::backdrop(buf, area, th);
    Clear.render(rect, buf);
    fill(buf, rect, hints::surface(th));
    let (left, end) = (rect.x + 3, rect.right().saturating_sub(3));
    let inner = end.saturating_sub(left);
    let ys = rect.y + 1..rect.bottom().saturating_sub(1);
    for (i, ((line, (name, keys)), y)) in lines.iter().zip(&rows).zip(ys).enumerate() {
        match line {
            Line::Separator => {
                let rule = "─".repeat(rect.width.saturating_sub(4) as usize);
                text(buf, rect.x + 2, y, &rule, rect.width, th.faint);
            }
            Line::Heading(_) => {
                text(buf, left, y, name, inner, th.dim);
            }
            Line::Entry(_) => {
                let bar = Rect::new(rect.x + 1, y, rect.width.saturating_sub(2), 1);
                if sel == Some(i) {
                    fill(buf, bar, th.sel);
                }
                text(buf, left, y, name, inner, Style::new());
                if let Some(keys) = keys {
                    text_right(buf, end, y, keys, th.dim);
                }
                app.hits.push((bar, Hit::Menu(i)));
            }
        }
    }
    if let Mode::Menu(menu) = &mut app.mode {
        menu.rect = rect;
    }
}
