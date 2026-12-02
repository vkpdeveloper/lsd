//! Jumping with zoxide: `gz` opens a picker over the browser with the
//! folders zoxide knows, best first, which typing narrows. `:z words` goes
//! straight to the best match, as the shell's `z` does.

use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Mode};
use super::find::home_relative;
use super::here::is_local_folder;
use super::hints;
use super::input::word_start;
use super::theme::Theme;
use super::ui::{centered, edit_line, fill, text, text_right};
use crate::{fmt, zoxide};

/// The picker's keys, for the bottom line.
pub const HINTS: &[(&str, &str)] = &[("↑ ↓", "Move"), ("Enter", "Go"), ("Esc", "Close")];

/// Said when a key bound in the config, or `:z`, asks for a zoxide that
/// isn't there.
const MISSING: &str = "zoxide isn't installed";

/// Rows of folders at most, so the picker stays a small window.
const ROWS: usize = 14;

pub struct Picker {
    /// Every folder zoxide gave, best first.
    folders: Vec<Choice>,
    query: String,
    /// Indices into `folders` of those matching the query, best first.
    shown: Vec<usize>,
    /// Index into `shown`.
    sel: usize,
    /// First of `shown` on screen.
    top: usize,
    /// Where the window and its list were drawn, for the mouse.
    frame: Rect,
    list: Rect,
}

struct Choice {
    path: PathBuf,
    score: f64,
    /// The path as shown, home as `~`.
    label: String,
    /// `label` in lowercase, to match against.
    lower: String,
}

impl Picker {
    fn new(found: Vec<zoxide::Folder>) -> Picker {
        let folders: Vec<Choice> = found
            .into_iter()
            .map(|f| {
                let label = home_relative(&f.path);
                Choice {
                    lower: label.to_lowercase(),
                    label,
                    path: f.path,
                    score: f.score,
                }
            })
            .collect();
        let shown = (0..folders.len()).collect();
        Picker {
            folders,
            query: String::new(),
            shown,
            sel: 0,
            top: 0,
            frame: Rect::default(),
            list: Rect::default(),
        }
    }

    fn refilter(&mut self) {
        let query = self.query.to_lowercase();
        self.shown = (0..self.folders.len())
            .filter(|&i| matches(&self.folders[i].lower, &query))
            .collect();
        self.sel = 0;
        self.top = 0;
    }

    fn step(&mut self, by: isize) {
        let last = self.shown.len().saturating_sub(1);
        self.sel = self.sel.saturating_add_signed(by).min(last);
    }

    fn selected(&self) -> Option<&Path> {
        let &i = self.shown.get(self.sel)?;
        Some(&self.folders[i].path)
    }
}

/// Whether every word of `query` is in `label`, in order, the way zoxide
/// matches its own words, but anywhere in the path so that each letter typed
/// narrows the list. Both are lowercase.
fn matches(label: &str, query: &str) -> bool {
    let mut rest = label;
    for word in query.split_whitespace() {
        match rest.find(word) {
            Some(at) => rest = &rest[at + word.len()..],
            None => return false,
        }
    }
    true
}

/// The folder shown, which zoxide's answers leave out, as the shell's `z`
/// and `zi` do. Inside an archive or on another machine there is none.
fn exclude(app: &App) -> Option<&Path> {
    is_local_folder(app, &app.cwd).then_some(app.cwd.as_path())
}

/// `gz`: the picker, with every folder zoxide knows but this one.
pub fn open(app: &mut App) {
    let Some(zoxide) = zoxide::command() else {
        return app.fail(MISSING);
    };
    match zoxide::list(zoxide, exclude(app)) {
        Ok(found) if found.is_empty() => app.say("zoxide knows no other folders yet"),
        Ok(found) => app.mode = Mode::Jump(Box::new(Picker::new(found))),
        Err(why) => app.fail(why),
    }
}

/// `:z words`, like the shell's `z`: a folder path (`..`, `~/src`, `-` for
/// back) goes there, other words to zoxide's best match. Alone, the picker.
pub fn z(app: &mut App, arg: &str) {
    let Some(zoxide) = zoxide::command() else {
        return app.fail(MISSING);
    };
    if arg.is_empty() {
        return open(app);
    }
    let path = arg == "-" || arg == "~" || arg.starts_with("~/") || app.cwd.join(arg).is_dir();
    if path {
        return app.cd(arg);
    }
    let words: Vec<&str> = arg.split_whitespace().collect();
    match zoxide::query(zoxide, &words, exclude(app)) {
        Ok(dir) => go_to(app, &dir),
        Err(why) => app.fail(why),
    }
}

/// zoxide keeps paths as they were added, symlinks and all; the browser
/// works with resolved ones.
fn go_to(app: &mut App, dir: &Path) {
    match std::fs::canonicalize(dir) {
        Ok(dir) if dir.is_dir() => app.go(dir),
        _ => app.fail(format!("No such folder: {}", dir.display())),
    }
}

fn choose(app: &mut App) {
    let Mode::Jump(p) = &app.mode else { return };
    let Some(dir) = p.selected().map(Path::to_path_buf) else {
        return;
    };
    app.mode = Mode::Normal;
    go_to(app, &dir);
}

pub fn key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let Mode::Jump(p) = &mut app.mode else { return };
    let page = p.list.height.max(1) as isize;
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Enter => choose(app),
        KeyCode::Up => p.step(-1),
        KeyCode::Down => p.step(1),
        KeyCode::Char('p') if ctrl => p.step(-1),
        KeyCode::Char('n') if ctrl => p.step(1),
        KeyCode::PageUp => p.step(-page),
        KeyCode::PageDown => p.step(page),
        KeyCode::Backspace => {
            if p.query.pop().is_some() {
                p.refilter();
            }
        }
        KeyCode::Char('u') if ctrl => {
            p.query.clear();
            p.refilter();
        }
        KeyCode::Char('w') if ctrl => {
            let chars: Vec<char> = p.query.chars().collect();
            p.query = chars[..word_start(&chars)].iter().collect();
            p.refilter();
        }
        KeyCode::Char(c) if !ctrl => {
            p.query.push(c);
            p.refilter();
        }
        _ => {}
    }
}

/// A click on a folder goes there, one outside the window closes it, and
/// the wheel moves the selection.
pub fn mouse(app: &mut App, m: MouseEvent) -> bool {
    let Mode::Jump(p) = &mut app.mode else {
        return false;
    };
    let pos = Position::new(m.column, m.row);
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) if p.list.contains(pos) => {
            let i = p.top + usize::from(m.row - p.list.y);
            if i < p.shown.len() {
                p.sel = i;
                choose(app);
            }
        }
        MouseEventKind::Down(_) if !p.frame.contains(pos) => app.mode = Mode::Normal,
        MouseEventKind::ScrollUp => p.step(-1),
        MouseEventKind::ScrollDown => p.step(1),
        _ => return false,
    }
    true
}

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let Mode::Jump(p) = &mut app.mode else {
        return;
    };
    // The same height whatever is typed, so the window doesn't jump around.
    let rows = p.folders.len().min(ROWS) as u16;
    let h = (rows + 4).min(area.height.saturating_sub(2));
    let w = area.width.saturating_sub(8).clamp(20, 80).min(area.width);
    let frame = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 3,
        w,
        h,
    );
    p.frame = frame;
    hints::backdrop(buf, area, th);
    Clear.render(frame, buf);
    fill(buf, frame, th.chrome);
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(" Jump ")
        .title_style(th.dim)
        .render(frame, buf);
    let inner = frame.inner(Margin::new(1, 1));
    if inner.height < 3 || inner.width < 10 {
        return;
    }

    // The query, then a line, then the folders.
    let y = inner.y;
    text(buf, inner.x + 1, y, "›", 1, th.accent);
    let field = Rect::new(inner.x + 3, y, inner.width.saturating_sub(4), 1);
    let chars: Vec<char> = p.query.chars().collect();
    edit_line(buf, field, &chars, chars.len(), true, Style::new());
    if chars.is_empty() {
        let room = field.width.saturating_sub(1);
        text(buf, field.x + 1, y, "Type to filter", room, th.faint);
    }
    text(buf, frame.x, y + 1, "├", 1, th.faint);
    text(buf, frame.right() - 1, y + 1, "┤", 1, th.faint);
    for x in inner.left()..inner.right() {
        text(buf, x, y + 1, "─", 1, th.faint);
    }
    let list = Rect {
        y: y + 2,
        height: inner.height - 2,
        ..inner
    };
    p.list = list;
    if p.shown.is_empty() {
        centered(buf, list, "No matches", th.faint);
        return;
    }

    let rows = list.height as usize;
    if p.sel < p.top {
        p.top = p.sel;
    } else if p.sel >= p.top + rows {
        p.top = p.sel + 1 - rows;
    }
    for (n, y) in (p.top..p.shown.len()).zip(list.top()..list.bottom()) {
        let row = Rect {
            y,
            height: 1,
            ..list
        };
        let c = &p.folders[p.shown[n]];
        let selected = n == p.sel;
        let base = if selected { th.sel } else { th.chrome };
        fill(buf, row, base);
        let score = format!("{:.1}", c.score);
        let score_w = fmt::width(&score) as u16;
        let right = row.right().saturating_sub(1);
        text_right(
            buf,
            right,
            y,
            &score,
            if selected { base } else { th.faint },
        );
        let room = right.saturating_sub(row.x + 1 + score_w + 2);
        let label = fmt::ellipsize_middle(&c.label, room as usize);
        text(buf, row.x + 1, y, &label, room, base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(paths: &[&str]) -> Picker {
        let found = paths
            .iter()
            .enumerate()
            .map(|(i, p)| zoxide::Folder {
                score: (paths.len() - i) as f64,
                path: PathBuf::from(p),
            })
            .collect();
        Picker::new(found)
    }

    fn shown(p: &Picker) -> Vec<&str> {
        p.shown
            .iter()
            .map(|&i| p.folders[i].label.as_str())
            .collect()
    }

    #[test]
    fn words_match_in_order_ignoring_case() {
        assert!(matches("/src/lsd/docs", "lsd"));
        assert!(matches("/src/lsd/docs", "src doc"));
        assert!(!matches("/src/lsd/docs", "doc src"), "in order");
        assert!(!matches("/src/lsd/docs", "lsd lsd"), "each word once");
        assert!(matches("/src/lsd/docs", ""));
        assert!(matches("/src/lsd/docs", "  "));
    }

    #[test]
    fn typing_narrows_and_keeps_zoxide_order() {
        let mut p = picker(&["/work/lsd", "/Work/Notes", "/tmp/lsd-test", "/srv"]);
        assert_eq!(shown(&p).len(), 4);
        for c in "LSD".chars() {
            p.query.push(c);
            p.refilter();
        }
        assert_eq!(shown(&p), ["/work/lsd", "/tmp/lsd-test"]);
        p.step(5);
        assert_eq!(p.selected(), Some(Path::new("/tmp/lsd-test")));
        p.query = "work".into();
        p.refilter();
        assert_eq!(shown(&p), ["/work/lsd", "/Work/Notes"]);
        assert_eq!(p.sel, 0, "a new query starts at the best match");
        p.query = "nothing".into();
        p.refilter();
        assert_eq!(p.selected(), None);
    }
}
