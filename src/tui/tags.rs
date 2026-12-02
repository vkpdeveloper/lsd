//! Tags in the browser: dots after names, the Tags popup (T), the sidebar's
//! Tags, and `#` in the filter. `crate::tags` stores them.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{self, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Hit, Mode, describe_items};
use super::find;
use super::hints;
use super::theme::Theme;
use super::ui::{centered, edit_line, fill, text};
use crate::entry::Entry;
use crate::fmt;
use crate::fsops;
use crate::places::{Place, PlaceKind};
use crate::tags::{self, Color, Index, Tag};

/// How long tags read from files are trusted, so tags changed elsewhere,
/// in Finder say, show up soon after.
const FRESH: Duration = Duration::from_secs(2);
/// Dots after a name, at most, as in Finder.
const DOTS: usize = 3;

pub const HINTS: [(&str, &str); 3] = [
    ("Enter", "Add or remove"),
    ("Tab", "Color"),
    ("Esc", "Close"),
];

pub struct Store {
    /// None in tests, and when the file can't be opened.
    index: Option<Index>,
    /// Tags read from files lately.
    seen: HashMap<PathBuf, Vec<Tag>>,
    read_at: Instant,
    /// Colors chosen in lsd or seen on files, by tag.
    colors: HashMap<String, Color>,
    /// The sidebar's tags: those some file has.
    pub places: Vec<Place>,
    /// The tags offered before any is used, read when the popup first opens.
    favorites: Option<Vec<Tag>>,
}

impl Store {
    pub fn open() -> Store {
        let mut store = Store {
            index: Index::path().and_then(|path| Index::open(&path).ok()),
            seen: HashMap::new(),
            read_at: Instant::now(),
            colors: HashMap::new(),
            places: Vec::new(),
            favorites: None,
        };
        store.reload();
        store
    }

    /// Rereads the colors and the tags in use, which other windows may
    /// have changed too.
    fn reload(&mut self) {
        let Some(index) = &self.index else { return };
        self.colors = index.colors().unwrap_or_default().into_iter().collect();
        self.places = index
            .in_use()
            .unwrap_or_default()
            .into_iter()
            .map(|name| Place {
                name,
                path: PathBuf::new(),
                kind: PlaceKind::Tag,
            })
            .collect();
    }

    /// The tags on `path`: the file's own when it can say, else the index's.
    pub fn get(&mut self, path: &Path) -> &[Tag] {
        if self.read_at.elapsed() > FRESH {
            self.seen.clear();
            self.read_at = Instant::now();
            self.reload();
        }
        if !self.seen.contains_key(path) {
            let tags = self.read(path);
            self.seen.insert(path.to_path_buf(), tags);
        }
        &self.seen[path]
    }

    /// Reads `path`'s tags, correcting the index when it knew otherwise.
    fn read(&mut self, path: &Path) -> Vec<Tag> {
        if !tags::can_tag(path) {
            return Vec::new();
        }
        let known = self
            .index
            .as_ref()
            .and_then(|index| index.tags_of(path).ok())
            .unwrap_or_default();
        let Ok(found) = tags::read(path) else {
            return known.into_iter().map(Tag::named).collect();
        };
        let Some(index) = &self.index else {
            return found;
        };
        let mut changed = false;
        if found.iter().map(|t| &t.name).ne(known.iter()) {
            let names: Vec<String> = found.iter().map(|t| t.name.clone()).collect();
            changed |= index.set(path, &names).is_ok();
        }
        // Finder's colors, for tags with none in lsd yet.
        for tag in &found {
            if tag.color != Color::None && !self.colors.contains_key(&tag.name) {
                changed |= index.set_color(&tag.name, tag.color, true).is_ok();
            }
        }
        if changed {
            self.reload();
        }
        found
    }

    /// The tag called `name`, in its color.
    fn tag(&self, name: &str) -> Tag {
        let tag = Tag::named(name.into());
        Tag {
            color: self.colors.get(name).copied().unwrap_or(tag.color),
            ..tag
        }
    }

    pub fn color_of(&self, name: &str) -> Color {
        self.tag(name).color
    }

    /// The colors of the dots after `path`'s name: its last few tags, which
    /// Finder shows on top.
    pub fn dots(&mut self, path: &Path) -> Vec<Color> {
        let n = self.get(path).len();
        let tags = &self.seen[path];
        tags[n.saturating_sub(DOTS)..]
            .iter()
            .map(|t| self.colors.get(&t.name).copied().unwrap_or(t.color))
            .collect()
    }

    pub fn names(&mut self, path: &Path) -> Vec<String> {
        self.get(path).iter().map(|t| t.name.clone()).collect()
    }

    /// Sets the tags on `path`, in the file and the index. On a disk that
    /// can't store attributes, the index alone holds them.
    fn set(&mut self, path: &Path, tags: Vec<Tag>) -> io::Result<()> {
        let names: Vec<String> = tags.iter().map(|t| t.name.clone()).collect();
        if let Err(err) = tags::write(path, &tags) {
            let unsupported = matches!(err.raw_os_error(),
                Some(n) if n == libc::ENOTSUP || n == libc::EOPNOTSUPP);
            let index = self.index.as_ref().filter(|_| unsupported).ok_or(err)?;
            index.set(path, &names).map_err(io::Error::other)?;
        } else if let Some(index) = &self.index {
            let _ = index.set(path, &names);
        }
        self.seen.insert(path.to_path_buf(), tags);
        Ok(())
    }
}

/// A tag's dot in its color, or a ring for a tag with none.
pub fn dot(buf: &mut Buffer, x: u16, y: u16, color: Color, base: Style, th: &Theme) {
    match term_color(color) {
        Some(c) => text(buf, x, y, "●", 1, base.fg(c)),
        None if base == Style::new() => text(buf, x, y, "○", 1, th.dim),
        None => text(buf, x, y, "○", 1, base),
    };
}

/// Dots for `colors` from `x`. Returns the column after them.
pub fn dots(buf: &mut Buffer, x: u16, y: u16, colors: &[Color], base: Style, th: &Theme) -> u16 {
    for (i, &color) in colors.iter().enumerate() {
        dot(buf, x + i as u16, y, color, base, th);
    }
    x + colors.len() as u16
}

/// The terminal's color for a tag. Orange, pink and gray have no ANSI
/// color of their own, so they take fixed ones that read on light and dark.
fn term_color(color: Color) -> Option<style::Color> {
    Some(match color {
        Color::None => return None,
        Color::Red => style::Color::Red,
        Color::Orange => style::Color::Indexed(208),
        Color::Yellow => style::Color::Yellow,
        Color::Green => style::Color::Green,
        Color::Teal => style::Color::Cyan,
        Color::Blue => style::Color::Blue,
        Color::Purple => style::Color::Magenta,
        Color::Pink => style::Color::Indexed(205),
        Color::Gray => style::Color::Indexed(245),
    })
}

/// Every file with the tag `name`, in the finder.
pub fn show(app: &mut App, name: &str) {
    let tag = name.to_string();
    find::open_list(app, format!("Tagged “{name}”"), move || {
        let index = Index::path().and_then(|path| Index::open(&path).ok());
        tags::files_with(&tag, index.as_ref())
    });
}

/// The items with a tag containing `needle`, for `#needle` in the filter.
/// `#` alone keeps every tagged item.
pub fn visible(store: &mut Store, entries: &[Entry], hidden: bool, needle: &str) -> Vec<usize> {
    let needle = needle.to_lowercase();
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| hidden || !e.is_hidden())
        .filter(|(_, e)| {
            store
                .get(&e.path)
                .iter()
                .any(|t| t.name.to_lowercase().contains(&needle))
        })
        .map(|(i, _)| i)
        .collect()
}

// The popup

/// The Tags popup: the tags offered, with whether the targets have each.
pub struct Screen {
    targets: Vec<PathBuf>,
    /// Every tag offered, by name.
    names: Vec<String>,
    query: String,
    sel: usize,
    scroll: usize,
    /// Where the last frame drew it.
    frame: Rect,
}

impl Screen {
    /// The tags the query matches, then the tag it would make when none
    /// has that name. Each with whether it is that new one.
    fn rows(&self) -> Vec<(&str, bool)> {
        let name = self.query.trim();
        let needle = name.to_lowercase();
        let mut rows: Vec<(&str, bool)> = self
            .names
            .iter()
            .filter(|n| n.to_lowercase().contains(&needle))
            .map(|n| (n.as_str(), false))
            .collect();
        if tags::valid(name) && !self.names.iter().any(|n| n.to_lowercase() == needle) {
            rows.push((name, true));
        }
        rows
    }
}

/// Opens the popup for `targets`.
pub fn open(app: &mut App, targets: Vec<PathBuf>) {
    if app.read_only("tag items") || app.local_only("tag items") {
        return;
    }
    let targets: Vec<PathBuf> = targets.into_iter().filter(|p| tags::can_tag(p)).collect();
    if targets.is_empty() {
        return;
    }
    let store = &mut app.tags;
    let favorites = store.favorites.get_or_insert_with(tags::favorites);
    let mut names: Vec<String> = favorites
        .iter()
        .map(|t| t.name.clone())
        .chain(store.places.iter().map(|p| p.name.clone()))
        .chain(store.colors.keys().cloned())
        .collect();
    for path in &targets {
        names.extend(store.names(path));
    }
    names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
    names.dedup();
    app.mode = Mode::Tags(Screen {
        targets,
        names,
        query: String::new(),
        sel: 0,
        scroll: 0,
        frame: Rect::default(),
    });
}

pub fn key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let Mode::Tags(s) = &mut app.mode else {
        return;
    };
    let last = s.rows().len().saturating_sub(1);
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Up => s.sel = s.sel.saturating_sub(1),
        KeyCode::Char('p') if ctrl => s.sel = s.sel.saturating_sub(1),
        KeyCode::Down => s.sel = (s.sel + 1).min(last),
        KeyCode::Char('n') if ctrl => s.sel = (s.sel + 1).min(last),
        KeyCode::Enter => pick(app),
        // With a name being typed, a space is part of it.
        KeyCode::Char(' ') if s.query.is_empty() => pick(app),
        KeyCode::Tab => recolor(app),
        KeyCode::Backspace => {
            s.query.pop();
            s.sel = 0;
        }
        KeyCode::Char('u') if ctrl => {
            s.query.clear();
            s.sel = 0;
        }
        // Linux keeps a file's tags in one comma-separated list.
        KeyCode::Char(c) if !ctrl && !alt && c != ',' => {
            s.query.push(c);
            s.sel = 0;
        }
        _ => {}
    }
}

pub fn mouse(app: &mut App, m: MouseEvent) -> bool {
    let pos = Position::new(m.column, m.row);
    let hit = app
        .hits
        .iter()
        .rev()
        .find(|(rect, _)| rect.contains(pos))
        .map(|(_, hit)| hit.clone());
    let Mode::Tags(s) = &mut app.mode else {
        return false;
    };
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => match hit {
            Some(Hit::Tag(name)) => {
                s.sel = s
                    .rows()
                    .iter()
                    .position(|(n, _)| *n == name)
                    .unwrap_or(s.sel);
                pick(app);
            }
            _ if !s.frame.contains(pos) => app.mode = Mode::Normal,
            _ => return false,
        },
        MouseEventKind::ScrollUp => s.sel = s.sel.saturating_sub(1),
        MouseEventKind::ScrollDown => s.sel = (s.sel + 1).min(s.rows().len().saturating_sub(1)),
        _ => return false,
    }
    true
}

/// Adds the highlighted tag to every target, or takes it off when all have
/// it. The new tag's row makes it.
fn pick(app: &mut App) {
    let Mode::Tags(s) = &mut app.mode else {
        return;
    };
    let Some((name, new)) = s.rows().get(s.sel).map(|&(n, new)| (n.to_string(), new)) else {
        return;
    };
    if new {
        let at = s
            .names
            .partition_point(|n| n.to_lowercase() < name.to_lowercase());
        s.names.insert(at, name.clone());
        s.query.clear();
        s.sel = at;
    }
    let targets = s.targets.clone();
    let store = &mut app.tags;
    let all = targets
        .iter()
        .all(|p| store.get(p).iter().any(|t| t.name == name));
    let mut failed = None;
    for path in &targets {
        let mut tags = store.get(path).to_vec();
        if all {
            tags.retain(|t| t.name != name);
        } else if tags.iter().any(|t| t.name == name) {
            continue;
        } else {
            tags.push(store.tag(&name));
        }
        if let Err(err) = store.set(path, tags) {
            failed = Some((path.clone(), err));
        }
    }
    store.reload();
    // A `#` filter shows tagged items, which may have changed.
    if app.filter.starts_with('#') {
        app.set_filter(app.filter.clone());
    }
    if let Some((path, err)) = failed {
        app.fail(format!(
            "Couldn’t tag {}: {}",
            describe_items(&[path]),
            fsops::describe(&err)
        ));
    }
}

/// Gives the highlighted tag the next color.
fn recolor(app: &mut App) {
    let Mode::Tags(s) = &app.mode else {
        return;
    };
    let Some(&(name, false)) = s.rows().get(s.sel) else {
        return;
    };
    let store = &mut app.tags;
    let color = store.color_of(name).next();
    if let Some(index) = &store.index {
        let _ = index.set_color(name, color, false);
    }
    store.colors.insert(name.to_string(), color);
}

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let Mode::Tags(s) = &mut app.mode else {
        return;
    };
    // Only the popup's own rows are under the pointer.
    app.hits.clear();
    let rows: Vec<(String, bool)> = s
        .rows()
        .into_iter()
        .map(|(name, new)| (name.to_string(), new))
        .collect();
    let w = 44.min(area.width.saturating_sub(4));
    let list_h = (rows.len().max(1) as u16).min(area.height.saturating_sub(10).max(1));
    // Borders, the query and the line under it.
    let h = list_h + 4;
    let frame = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + area.height.saturating_sub(h) / 3,
        w,
        h,
    );
    s.frame = frame;
    hints::backdrop(buf, area, th);
    Clear.render(frame, buf);
    fill(buf, frame, th.chrome);
    let title = format!(" Tags for {} ", describe_items(&s.targets));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(fmt::ellipsize_end(&title, w.saturating_sub(4) as usize))
        .title_style(th.dim)
        .render(frame, buf);
    let inner = frame.inner(Margin::new(1, 1));
    if inner.width < 10 {
        return;
    }

    let y = inner.y;
    text(buf, inner.x + 1, y, "›", 1, th.accent);
    let field = Rect::new(inner.x + 3, y, inner.width - 4, 1);
    let chars: Vec<char> = s.query.chars().collect();
    edit_line(buf, field, &chars, chars.len(), true, Style::new());
    if chars.is_empty() {
        text(
            buf,
            field.x + 1,
            y,
            "Find or add a tag",
            field.width - 1,
            th.faint,
        );
    }
    let sep = y + 1;
    text(buf, frame.x, sep, "├", 1, th.faint);
    text(buf, frame.right() - 1, sep, "┤", 1, th.faint);
    for x in inner.left()..inner.right() {
        text(buf, x, sep, "─", 1, th.faint);
    }

    let list = Rect {
        y: sep + 1,
        height: list_h,
        ..inner
    };
    if rows.is_empty() {
        centered(buf, list, "No tags", th.faint);
        return;
    }
    s.sel = s.sel.min(rows.len() - 1);
    let page = list_h as usize;
    if s.sel < s.scroll {
        s.scroll = s.sel;
    } else if s.sel >= s.scroll + page {
        s.scroll = s.sel + 1 - page;
    }
    let (sel, scroll) = (s.sel, s.scroll);
    let targets = &s.targets;
    let store = &mut app.tags;
    for (i, y) in (scroll..rows.len()).zip(list.top()..list.bottom()) {
        let (name, new) = &rows[i];
        let row = Rect {
            y,
            height: 1,
            ..list
        };
        let base = if i == sel { th.sel } else { Style::new() };
        fill(buf, row, base);
        let x = row.x + 1;
        let room = row.right().saturating_sub(x + 5);
        if *new {
            let label = fmt::ellipsize_end(&format!("New tag “{name}”"), room as usize + 4);
            text(buf, x, y, "+", 1, if i == sel { base } else { th.accent });
            text(buf, x + 2, y, &label, room + 2, base);
        } else {
            let have = targets
                .iter()
                .filter(|p| store.get(p).iter().any(|t| &t.name == name))
                .count();
            let mark = match have {
                0 => " ",
                n if n == targets.len() => "✓",
                // Some of the targets have it.
                _ => "-",
            };
            text(buf, x, y, mark, 1, if i == sel { base } else { th.accent });
            dot(buf, x + 2, y, store.color_of(name), base, th);
            text(
                buf,
                x + 4,
                y,
                &fmt::ellipsize_end(name, room as usize),
                room,
                base,
            );
        }
        app.hits.push((row, Hit::Tag(name.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Sort;
    use crate::fsops::tests::TempDir;
    use crate::tui::work::Listing;

    /// A browser in `dir`, showing the files a, b and c made in it.
    fn app_in(dir: &Path) -> App {
        let dir = std::fs::canonicalize(dir).unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(dir.clone(), None, Sort::default(), false, tx);
        let entries = ["a", "b", "c"]
            .iter()
            .map(|name| {
                let path = dir.join(name);
                std::fs::write(&path, "").unwrap();
                Entry {
                    name: name.to_string(),
                    path,
                    is_dir: false,
                    is_symlink: false,
                    size: 0,
                    modified: None,
                    created: None,
                    mode: 0o644,
                }
            })
            .collect();
        let sort = Sort::default();
        app.on_dir(
            dir,
            Ok(Listing {
                entries,
                mtime: None,
                sort,
            }),
        );
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        key(app, KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn typed(app: &mut App, s: &str) {
        for c in s.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    /// `name`'s tags, read again from the file.
    fn tagged(app: &mut App, name: &str) -> Vec<String> {
        app.tags.seen.clear();
        let path = app.cwd.join(name);
        app.tags.names(&path)
    }

    fn shown(app: &App) -> Vec<&str> {
        app.visible
            .iter()
            .map(|&i| app.list.entries[i].name.as_str())
            .collect()
    }

    #[test]
    fn popup_adds_and_removes_tags() {
        let dir = TempDir::new();
        let mut app = app_in(dir.path());
        let (a, b) = (app.cwd.join("a"), app.cwd.join("b"));

        // A new tag, typed.
        open(&mut app, vec![a.clone()]);
        typed(&mut app, "Big plans");
        press(&mut app, KeyCode::Enter);
        assert_eq!(tagged(&mut app, "a"), ["Big plans"]);
        assert!(matches!(app.mode, Mode::Tags(_)), "stays open");

        // On two items, a tag only one has goes on both, then off both.
        open(&mut app, vec![a, b]);
        typed(&mut app, "big");
        press(&mut app, KeyCode::Enter);
        assert_eq!(tagged(&mut app, "b"), ["Big plans"]);
        press(&mut app, KeyCode::Enter);
        assert!(tagged(&mut app, "a").is_empty());
        assert!(tagged(&mut app, "b").is_empty());
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn filter_keeps_tagged_items() {
        let dir = TempDir::new();
        let mut app = app_in(dir.path());
        let b = app.cwd.join("b");
        open(&mut app, vec![b]);
        typed(&mut app, "Work");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);

        app.set_filter("#wo".into());
        assert_eq!(shown(&app), ["b"]);
        app.set_filter("#".into());
        assert_eq!(shown(&app), ["b"], "# alone: every tagged item");
        app.set_filter(String::new());
        assert_eq!(shown(&app), ["a", "b", "c"]);
    }
}
