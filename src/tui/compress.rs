//! Compress (`B`): a popup that asks the archive's name, its format and,
//! for a zip, an optional password, then makes it as a background task.
//!
//! The password lives only in this popup and the task that uses it. It is
//! never shown, and never goes in a message, the task list or the journal.

use std::io;
use std::path::PathBuf;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Mode, describe_items};
use super::hints;
use super::input::word_start;
use super::theme::Theme;
use super::ui::{edit_line, fill, keys, text};
use super::undo::{Action, Note, Step};
use super::work::Done;
use crate::archive::{self, Kind};
use crate::compress::{self, FORMATS, extension, suggest, with_extension};
use crate::{fmt, fsops};

/// What the `Mode::Compress` popup holds.
pub struct Prompt {
    items: Vec<PathBuf>,
    /// Where the archive goes: the folder the items were picked in.
    dir: PathBuf,
    kind: Kind,
    name: Field,
    /// Used only when the format is zip.
    password: Field,
    focus: Focus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Name,
    Format,
    Password,
}

#[derive(Default)]
struct Field {
    text: Vec<char>,
    cursor: usize,
}

impl Field {
    /// `name`, with the cursor before its extension, ready to retype the
    /// name and keep the format.
    fn named(name: &str) -> Field {
        let text: Vec<char> = name.chars().collect();
        Field {
            cursor: archive::stem(name).chars().count(),
            text,
        }
    }

    fn string(&self) -> String {
        self.text.iter().collect()
    }
}

impl Prompt {
    /// The rows Tab moves through. Only a zip has a password.
    fn rows(&self) -> &'static [Focus] {
        if self.kind == Kind::Zip {
            &[Focus::Name, Focus::Format, Focus::Password]
        } else {
            &[Focus::Name, Focus::Format]
        }
    }

    fn step(&mut self, by: isize) {
        let rows = self.rows();
        let at = rows.iter().position(|&f| f == self.focus).unwrap_or(0);
        self.focus = rows[(at as isize + by).rem_euclid(rows.len() as isize) as usize];
    }

    /// The next or previous format. The name follows: a suggested name is
    /// suggested again, and a typed one keeps its stem.
    fn switch(&mut self, by: isize) {
        let at = FORMATS.iter().position(|&k| k == self.kind).unwrap_or(0);
        let kind = FORMATS[(at as isize + by).rem_euclid(FORMATS.len() as isize) as usize];
        let name = self.name.string();
        let name = if name == suggest(&self.dir, &self.items, self.kind) {
            suggest(&self.dir, &self.items, kind)
        } else if name.trim().is_empty() {
            name
        } else {
            with_extension(name.trim(), kind)
        };
        self.name = Field::named(&name);
        self.kind = kind;
    }
}

impl App {
    /// What Compress takes: the marked items, or the selection. Every way
    /// in comes through here, so what can't be compressed is refused here.
    fn compress_items(&mut self) -> Option<Vec<PathBuf>> {
        if self.read_only("compress") || self.local_only("compress") {
            return None;
        }
        let items = self.targets();
        (!items.is_empty()).then_some(items)
    }

    /// `B`: asks how to compress the marked items or the selection.
    pub fn compress_prompt(&mut self) {
        let Some(items) = self.compress_items() else {
            return;
        };
        self.end_visual(false);
        let kind = self.archive_format;
        let name = suggest(&self.cwd, &items, kind);
        self.mode = Mode::Compress(Prompt {
            dir: self.cwd.clone(),
            items,
            kind,
            name: Field::named(&name),
            password: Field::default(),
            focus: Focus::Name,
        });
    }

    fn start_compress(&mut self) {
        let Mode::Compress(p) = &self.mode else {
            return;
        };
        let typed = p.name.string();
        if typed.trim().is_empty() {
            return;
        }
        let Mode::Compress(p) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        let Prompt {
            items,
            dir,
            kind,
            password,
            ..
        } = p;
        let name = with_extension(typed.trim(), kind);
        let password = (kind == Kind::Zip && !password.text.is_empty()).then(|| password.string());
        // The next archive starts in this format.
        self.archive_format = kind;
        for item in &items {
            self.marks.remove(item);
        }
        let what = describe_items(&items);
        let title = format!("Compressing {what}");
        self.tasks.start(&self.tx, title, move |report| {
            let made = compress::compress(&items, &dir, &name, kind, password.as_deref(), report);
            done(made, &what)
        });
    }
}

/// How a compress ended. The archive is selected, and undo moves it to the
/// Trash, as it does a copy.
fn done(made: io::Result<PathBuf>, what: &str) -> Done {
    match made {
        Ok(path) => {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            Done {
                text: format!("Compressed {what} into “{name}”"),
                error: false,
                select: Some(name),
                journal: Some(Note::Did(Step {
                    label: format!("compress of {what}"),
                    action: Action::Trash(vec![path]),
                })),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Done {
            text: format!("Stopped compressing {what}"),
            error: false,
            select: None,
            journal: None,
        },
        Err(err) => Done {
            text: format!("Could not compress {what}: {}", fsops::describe(&err)),
            error: true,
            select: None,
            journal: None,
        },
    }
}

pub fn key(app: &mut App, k: KeyEvent) {
    let Mode::Compress(p) = &mut app.mode else {
        return;
    };
    match (k.code, p.focus) {
        (KeyCode::Esc, _) => app.mode = Mode::Normal,
        (KeyCode::Enter, _) => app.start_compress(),
        (KeyCode::Tab | KeyCode::Down, _) => p.step(1),
        (KeyCode::BackTab | KeyCode::Up, _) => p.step(-1),
        (KeyCode::Left | KeyCode::Char('h'), Focus::Format) => p.switch(-1),
        (KeyCode::Right | KeyCode::Char('l' | ' '), Focus::Format) => p.switch(1),
        // A name, not a path.
        (KeyCode::Char('/'), Focus::Name) => {}
        (_, Focus::Name) => edit(&mut p.name, k),
        (_, Focus::Password) => edit(&mut p.password, k),
        (_, Focus::Format) => {}
    }
}

/// Typing in a field, as in the other prompts.
fn edit(f: &mut Field, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Left => f.cursor = f.cursor.saturating_sub(1),
        KeyCode::Right => f.cursor = (f.cursor + 1).min(f.text.len()),
        KeyCode::Home => f.cursor = 0,
        KeyCode::End => f.cursor = f.text.len(),
        KeyCode::Char('a') if ctrl => f.cursor = 0,
        KeyCode::Char('e') if ctrl => f.cursor = f.text.len(),
        KeyCode::Char('u') if ctrl => {
            f.text.drain(..f.cursor);
            f.cursor = 0;
        }
        KeyCode::Char('w') if ctrl => {
            let start = word_start(&f.text[..f.cursor]);
            f.text.drain(start..f.cursor);
            f.cursor = start;
        }
        KeyCode::Backspace if f.cursor > 0 => {
            f.cursor -= 1;
            f.text.remove(f.cursor);
        }
        KeyCode::Delete if f.cursor < f.text.len() => {
            f.text.remove(f.cursor);
        }
        KeyCode::Char(c) if !ctrl => {
            f.text.insert(f.cursor, c);
            f.cursor += 1;
        }
        _ => {}
    }
}

/// The popup, over the files.
pub fn draw(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let Mode::Compress(p) = &app.mode else {
        return;
    };
    let rows = p.rows();
    let w = area.width.saturating_sub(8).clamp(20, 72).min(area.width);
    let h = rows.len() as u16 + 2;
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + area.height / 3,
        w,
        h,
    )
    .intersection(area);
    hints::backdrop(buf, area, th);
    Clear.render(rect, buf);
    fill(buf, rect, th.chrome);
    let title = format!(" Compress {} ", describe_items(&p.items));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(fmt::ellipsize_end(&title, w.saturating_sub(4) as usize))
        .title_style(th.dim)
        .render(rect, buf);
    let inner = rect.inner(Margin::new(2, 1));
    const LABEL: u16 = 10;
    let field = |y| Rect::new(inner.x + LABEL, y, inner.width.saturating_sub(LABEL), 1);
    for (&row, y) in rows.iter().zip(inner.y..inner.bottom()) {
        let focused = row == p.focus;
        let label = match row {
            Focus::Name => "Name",
            Focus::Format => "Format",
            Focus::Password => "Password",
        };
        let label_style = if focused { Style::new() } else { th.dim };
        text(buf, inner.x, y, label, LABEL, label_style);
        let area = field(y);
        match row {
            Focus::Name => edit_line(
                buf,
                area,
                &p.name.text,
                p.name.cursor,
                focused,
                Style::new(),
            ),
            Focus::Format => formats(buf, area, p.kind, focused, th),
            Focus::Password if p.password.text.is_empty() => {
                text(buf, area.x, y, "Optional", area.width, th.faint);
                edit_line(buf, area, &[], 0, focused, th.faint);
            }
            Focus::Password => {
                let dots = vec!['•'; p.password.text.len()];
                edit_line(buf, area, &dots, p.password.cursor, focused, Style::new());
            }
        }
    }
}

/// Every format, the chosen one as a pill, or where they don't fit, just
/// the chosen one between arrows.
fn formats(buf: &mut Buffer, area: Rect, kind: Kind, focused: bool, th: &Theme) {
    let label = |k: Kind| &extension(k)[1..];
    let pill = if focused {
        Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        th.soft
    };
    let need: usize = FORMATS.iter().map(|&k| label(k).len() + 3).sum();
    if need > area.width as usize + 1 {
        let one = format!("‹ {} ›", label(kind));
        text(buf, area.x, area.y, &one, area.width, Style::new());
        return;
    }
    // A column in, so the first label lines up with the fields above.
    let mut x = area.x.saturating_sub(1);
    for k in FORMATS {
        let style = if k == kind { pill } else { th.dim };
        let shown = format!(" {} ", label(k));
        x = text(
            buf,
            x,
            area.y,
            &shown,
            area.right().saturating_sub(x),
            style,
        ) + 1;
    }
}

/// The bottom line while the popup is open.
pub fn hints(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &App, th: &Theme) {
    let Mode::Compress(p) = &app.mode else {
        return;
    };
    let mut pairs = vec![("Enter", "Compress"), ("Tab", "Next")];
    if p.focus == Focus::Format {
        pairs.push(("← →", "Format"));
    }
    pairs.push(("Esc", "Cancel"));
    keys(buf, x, y, w, &pairs, th);
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Read;
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    use super::super::input::{self, Clicks};
    use super::super::tasks;
    use super::super::work::{Listing, Msg};
    use super::*;
    use crate::archive::Codec;
    use crate::entry::{Entry, Sort};
    use crate::fsops::tests::TempDir;
    use ratatui::crossterm::event::Event;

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

    fn press(app: &mut App, code: KeyCode) {
        let k = KeyEvent::new(code, KeyModifiers::NONE);
        input::handle(app, &mut Clicks::default(), Event::Key(k));
    }

    fn typed(app: &mut App, s: &str) {
        s.chars().for_each(|c| press(app, KeyCode::Char(c)));
    }

    fn prompt(app: &App) -> &Prompt {
        let Mode::Compress(p) = &app.mode else {
            panic!("no Compress popup");
        };
        p
    }

    fn next_done(rx: &Receiver<Msg>) -> Done {
        loop {
            if let Msg::Task(_, tasks::Event::Done(done)) =
                rx.recv_timeout(Duration::from_secs(10)).unwrap()
            {
                return done;
            }
        }
    }

    /// The popup as text, for checking what it shows.
    fn screen(app: &App) -> String {
        let area = Rect::new(0, 0, 80, 16);
        let mut buf = Buffer::empty(area);
        let th = Theme::detect(None, false);
        draw(&mut buf, area, app, &th);
        hints(&mut buf, 0, area.height - 1, area.width, app, &th);
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn marked_items_become_a_locked_zip_selected_and_undoable() {
        let tmp = TempDir::new();
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(tmp.path().join(name), name).unwrap();
        }
        let (mut app, rx) = browse_in(tmp.path());
        app.marks.insert(tmp.path().join("a.txt"));
        app.marks.insert(tmp.path().join("b.txt"));
        press(&mut app, KeyCode::Char('B'));
        assert_eq!(prompt(&app).name.string(), "Archive.zip");

        // The format follows the name, and only a zip asks for a password.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Right);
        assert_eq!(prompt(&app).name.string(), "Archive.tar.gz");
        assert_eq!(prompt(&app).rows().len(), 2);
        press(&mut app, KeyCode::Left);
        assert_eq!(prompt(&app).name.string(), "Archive.zip");
        press(&mut app, KeyCode::Tab);
        assert!(prompt(&app).focus == Focus::Password);
        typed(&mut app, "hunter2");
        let shown = screen(&app);
        assert!(
            shown.contains("•••••••") && !shown.contains("hunter2"),
            "{shown}"
        );

        press(&mut app, KeyCode::Enter);
        let done = next_done(&rx);
        assert_eq!(done.text, "Compressed 2 items into “Archive.zip”");
        assert_eq!(done.select.as_deref(), Some("Archive.zip"));
        let made = tmp.path().join("Archive.zip");
        let Some(Note::Did(Step { label, action })) = &done.journal else {
            panic!("no undo");
        };
        assert_eq!(label, "compress of 2 items");
        assert!(matches!(action, Action::Trash(p) if p == std::slice::from_ref(&made)));
        assert!(app.marks.is_empty());

        let mut zip = zip::ZipArchive::new(File::open(&made).unwrap()).unwrap();
        let mut text = String::new();
        zip.by_name_decrypt("b.txt", b"hunter2")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "b.txt");
        assert_eq!(zip.len(), 2);

        // The next one starts in the format picked last.
        app.mode = Mode::Normal;
        app.archive_format = Kind::Tar(Codec::Xz);
        press(&mut app, KeyCode::Char('B'));
        assert_eq!(prompt(&app).name.string(), "a.txt.tar.xz");
    }

    #[test]
    fn a_typed_name_keeps_its_stem_and_slashes_are_refused() {
        let tmp = TempDir::new();
        fs::create_dir(tmp.path().join("photos")).unwrap();
        let (mut app, _rx) = browse_in(tmp.path());
        press(&mut app, KeyCode::Char('B'));
        assert_eq!(prompt(&app).name.string(), "photos.zip");
        // The cursor waits before ".zip".
        typed(&mut app, " 2/");
        assert_eq!(prompt(&app).name.string(), "photos 2.zip");
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::BackTab);
        assert!(prompt(&app).focus == Focus::Format);
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(prompt(&app).name.string(), "photos 2.tar.bz2");
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.mode, Mode::Normal));
    }
}
