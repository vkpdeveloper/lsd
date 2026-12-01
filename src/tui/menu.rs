//! The right-click menu: the actions keys already have, for an item or for
//! the folder.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Hit, Mode, RenameAt};
use super::hints;
use super::tabs;
use super::theme::Theme;
use super::ui::{self, fill, text};
use crate::archive;
use crate::entry::SortKey;
use crate::fmt;

pub struct Menu {
    pub entries: Vec<Action>,
    /// The highlighted entry, from hovering or j and k.
    pub sel: Option<usize>,
    /// Where it was opened. Drawing keeps it on screen.
    pub at: Position,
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
    Reveal,
    Hidden,
    Sort(SortKey),
}

/// Opens the menu at `at`: for visible item `item`, or for the folder when
/// None.
pub fn open(app: &mut App, item: Option<usize>, at: Position) {
    use Action::*;
    let paste = app.clip.is_some();
    let entries = match item {
        Some(i) => {
            app.pick(i);
            // Like Finder: on a marked item the menu acts on all of them,
            // on any other item only on that one.
            let marked = app.current().is_some_and(|e| app.marks.contains(&e.path));
            if !marked {
                app.marks.clear();
            }
            let mut v = vec![Open];
            if app
                .current()
                .is_some_and(|e| e.is_dir && !e.name.ends_with(".app"))
            {
                v.push(OpenInNewTab);
            }
            v.extend([OpenDefault, QuickLook]);
            if app
                .current()
                .is_some_and(|e| !e.is_dir && archive::kind(&e.name).is_some())
            {
                v.push(Extract);
            }
            v.extend([Copy, Cut]);
            if paste {
                v.push(Paste);
            }
            v.extend([CopyPath, CopyName, Rename]);
            if app.marks.len() > 1 {
                v.push(RenameMany);
            }
            v.extend([NewFolder, Trash, Reveal]);
            v
        }
        None => {
            let mut v = Vec::new();
            if paste {
                v.push(Paste);
            }
            v.extend([NewFolder, Hidden]);
            v.extend([SortKey::Name, SortKey::Kind, SortKey::Date, SortKey::Size].map(Sort));
            v
        }
    };
    app.mode = Mode::Menu(Menu {
        entries,
        sel: None,
        at,
    });
}

fn label(app: &App, action: Action) -> String {
    let s = match action {
        Action::Open => "Open",
        Action::OpenInNewTab => "Open in New Tab",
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
        Action::Trash => "Move to Trash",
        Action::Reveal => ui::REVEAL,
        Action::Hidden if app.hidden => "Hide hidden files",
        Action::Hidden => "Show hidden files",
        Action::Sort(key) => {
            let name = match key {
                SortKey::Name => "Name",
                SortKey::Kind => "Kind",
                SortKey::Date => "Date",
                SortKey::Size => "Size",
            };
            // The current order gets the list header's arrow.
            let arrow = if app.sort.key != key {
                ""
            } else if matches!(key, SortKey::Date | SortKey::Size) != app.sort.reverse {
                " ▾"
            } else {
                " ▴"
            };
            return format!("Sort by {name}{arrow}");
        }
    };
    s.to_string()
}

/// Closes the menu, then does what the entry says.
pub fn run(app: &mut App, i: usize) {
    let Mode::Menu(menu) = &app.mode else { return };
    let Some(&action) = menu.entries.get(i) else {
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
        Action::Reveal => app.show_in_finder(),
        Action::Hidden => app.toggle_hidden(),
        Action::Sort(key) => app.sort_by(key),
    }
}

pub fn key(app: &mut App, k: KeyEvent) {
    let Mode::Menu(menu) = &mut app.mode else {
        return;
    };
    let n = menu.entries.len();
    match k.code {
        KeyCode::Char('j') | KeyCode::Down => {
            menu.sel = Some(menu.sel.map_or(0, |s| (s + 1) % n));
        }
        KeyCode::Char('k') | KeyCode::Up => {
            menu.sel = Some(menu.sel.map_or(n - 1, |s| (s + n - 1) % n));
        }
        KeyCode::Enter => {
            if let Some(i) = menu.sel {
                run(app, i);
            }
        }
        KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
        _ => {}
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let Mode::Menu(menu) = &app.mode else { return };
    let labels: Vec<String> = menu.entries.iter().map(|&a| label(app, a)).collect();
    let widest = labels.iter().map(|l| fmt::width(l)).max().unwrap_or(0) as u16;
    let w = (widest + 4).min(area.width);
    let h = (labels.len() as u16 + 2).min(area.height);
    // Below and right of the pointer, pushed back in at the edges.
    let x = menu.at.x.min(area.right().saturating_sub(w)).max(area.x);
    let y = menu.at.y.min(area.bottom().saturating_sub(h)).max(area.y);
    let rect = Rect::new(x, y, w, h);
    let sel = menu.sel;
    hints::backdrop(buf, area, th);
    Clear.render(rect, buf);
    fill(buf, rect, th.chrome);
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .render(rect, buf);
    let inner = rect.inner(ratatui::layout::Margin::new(1, 1));
    for (i, (label, y)) in labels.iter().zip(inner.top()..inner.bottom()).enumerate() {
        let row = Rect::new(inner.x, y, inner.width, 1);
        let style = if sel == Some(i) {
            th.sel.add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        fill(buf, row, style);
        text(buf, row.x + 1, y, label, row.width.saturating_sub(2), style);
        app.hits.push((row, Hit::Menu(i)));
    }
}
