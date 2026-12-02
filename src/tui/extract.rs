//! Archives in the browser: going inside them like folders, and `X` to
//! extract one.
//!
//! Going inside unpacks the archive in the background into lsd's cache, then
//! browses that real folder, so every view, preview and thumbnail works as
//! anywhere else. A [`Mount`] ties that folder back to the archive: the path
//! bar shows `photos.zip › 2024`, going up leaves the archive, and nothing
//! inside can be changed.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Hit, Mode};
use super::hints;
use super::input::word_start;
use super::theme::Theme;
use super::ui::{edit_line, fill, keys, keys_at, text};
use super::undo::{Action, Note, Step};
use super::work::{Done, Msg};
use crate::{archive, fmt, fsops};

pub struct Archives {
    mounts: Vec<Mount>,
    job: Option<Job>,
    tx: Sender<Msg>,
}

/// An archive unpacked in the cache, and the archive it came from.
struct Mount {
    root: PathBuf,
    archive: PathBuf,
}

/// Unpacking that runs in the background. One at a time.
struct Job {
    name: String,
    /// `X`, rather than going inside.
    extract: bool,
    /// None until the first report, so a copy already in the cache opens
    /// without a flash of progress.
    percent: Option<u64>,
    cancel: Arc<AtomicBool>,
}

pub enum Event {
    Progress(u64),
    Opened {
        archive: PathBuf,
        /// Where the browser was when asked.
        from: PathBuf,
        result: Result<PathBuf, String>,
    },
    /// What `X` made, for undo to take back.
    Extracted(Result<Vec<PathBuf>, String>),
}

/// What the `Mode::Extract` popup asks.
pub enum Prompt {
    /// Where to extract to.
    Dest(Field),
    /// Whether to stop the running job.
    Stop,
}

pub struct Field {
    archive: PathBuf,
    /// Relative paths start here.
    base: PathBuf,
    text: Vec<char>,
    cursor: usize,
}

impl Archives {
    pub fn new(tx: Sender<Msg>) -> Archives {
        Archives {
            mounts: Vec::new(),
            job: None,
            tx,
        }
    }

    /// The archive whose top level is `dir`.
    pub fn archive_at(&self, dir: &Path) -> Option<&Path> {
        self.mounts
            .iter()
            .find(|m| m.root == dir)
            .map(|m| m.archive.as_path())
    }

    /// Whether `path` is inside an archive.
    pub fn inside(&self, path: &Path) -> bool {
        self.mounts.iter().any(|m| path.starts_with(&m.root))
    }

    /// The folder above `dir`, and the name to select there. Above an
    /// archive's top level is the folder holding the archive.
    pub fn up(&self, dir: &Path) -> Option<(PathBuf, String)> {
        // A server's root is the top: above it is this machine, not its parent.
        if crate::remote::split(dir).is_some_and(|(_, at)| at == Path::new("/")) {
            return None;
        }
        let below = self.archive_at(dir).unwrap_or(dir);
        let name = below.file_name()?.to_string_lossy().into_owned();
        Some((below.parent()?.to_path_buf(), name))
    }

    /// `dir`, or when that is inside an archive, the folder holding the
    /// outermost one.
    pub fn outside(&self, dir: &Path) -> PathBuf {
        let mut dir = dir.to_path_buf();
        while let Some(m) = self.mounts.iter().find(|m| dir.starts_with(&m.root)) {
            match m.archive.parent() {
                Some(parent) => dir = parent.to_path_buf(),
                None => break,
            }
        }
        dir
    }

    /// Whether the status line shows a job's progress.
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.percent.is_some())
    }

    fn start(&mut self, name: String, extract: bool) -> Arc<AtomicBool> {
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some(Job {
            name,
            extract,
            percent: None,
            cancel: cancel.clone(),
        });
        cancel
    }
}

/// Sends progress as a whole percent, only when it changes.
fn reporter(tx: Sender<Msg>) -> impl FnMut(u64, u64) {
    let mut last = None;
    move |done, total| {
        let percent = (done.min(total) * 100).checked_div(total).unwrap_or(0);
        if last != Some(percent) {
            last = Some(percent);
            let _ = tx.send(Msg::Archive(Event::Progress(percent)));
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// "~/Downloads/photos" for a path in the home folder.
pub(super) fn tilde(path: &Path) -> String {
    let home = crate::places::home_dir();
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// A typed path: `~` is home, and relative paths start at `base`.
fn expand(text: &str, base: &Path) -> PathBuf {
    let home = crate::places::home_dir();
    match (text, home) {
        ("~", Some(home)) => home,
        (t, Some(home)) if let Some(rest) = crate::places::below_home(t) => home.join(rest),
        (t, _) => base.join(t),
    }
}

impl App {
    /// Goes inside an archive, unpacking it first unless the cache has it.
    pub fn open_archive(&mut self, archive: PathBuf) {
        if let Some(job) = &self.arc.job {
            let msg = format!("Wait for “{}” to finish, or press X to stop it", job.name);
            self.fail(msg);
            return;
        }
        let name = file_name(&archive);
        let cancel = self.arc.start(name.clone(), false);
        let keep: Vec<PathBuf> = self.arc.mounts.iter().map(|m| m.root.clone()).collect();
        let (tx, from) = (self.arc.tx.clone(), self.cwd.clone());
        std::thread::spawn(move || {
            let mut report = reporter(tx.clone());
            let result = archive::browse(&archive, &keep, &cancel, &mut report).map_err(|err| {
                match err.kind() {
                    io::ErrorKind::FileTooLarge => {
                        format!("“{name}” is too large to open here. Press X to extract it.")
                    }
                    _ if cancel.load(Ordering::Relaxed) => format!("Stopped opening “{name}”"),
                    _ => format!("Could not open “{name}”: {}", fsops::describe(&err)),
                }
            });
            let _ = tx.send(Msg::Archive(Event::Opened {
                archive,
                from,
                result,
            }));
        });
    }

    /// `X`: asks where to extract the selected archive, or, while one is
    /// unpacking, whether to stop it.
    pub fn extract_prompt(&mut self) {
        if self.arc.job.is_some() {
            self.mode = Mode::Extract(Prompt::Stop);
            return;
        }
        if self.local_only("extract") {
            return;
        }
        let Some(e) = self.current() else { return };
        if e.is_dir || archive::kind(&e.name).is_none() {
            self.fail("Select a .zip or .tar archive to extract");
            return;
        }
        // Inside an archive, next to the outermost one.
        let base = self.arc.outside(&self.cwd);
        let text: Vec<char> = tilde(&archive::default_dest(&base, &e.name))
            .chars()
            .collect();
        self.mode = Mode::Extract(Prompt::Dest(Field {
            archive: e.path.clone(),
            base,
            cursor: text.len(),
            text,
        }));
    }

    fn start_extract(&mut self, archive: PathBuf, dest: PathBuf) {
        if self.arc.inside(&dest) || dest.starts_with(archive::cache_root()) {
            self.fail("Can’t extract into an archive");
            return;
        }
        let name = file_name(&archive);
        let cancel = self.arc.start(name.clone(), true);
        let tx = self.arc.tx.clone();
        std::thread::spawn(move || {
            let mut report = reporter(tx.clone());
            let result = archive::extract(&archive, &dest, &cancel, &mut report).map_err(|err| {
                if cancel.load(Ordering::Relaxed) {
                    format!("Stopped extracting “{name}”")
                } else {
                    format!("Could not extract “{name}”: {}", fsops::describe(&err))
                }
            });
            let _ = tx.send(Msg::Archive(Event::Extracted(result)));
        });
    }

    pub fn on_archive(&mut self, event: Event) {
        match event {
            Event::Progress(percent) => {
                if let Some(job) = &mut self.arc.job {
                    job.percent = Some(percent);
                }
            }
            Event::Opened {
                archive,
                from,
                result,
            } => {
                self.arc.job = None;
                match result {
                    Ok(root) => {
                        if self.arc.archive_at(&root).is_none() {
                            self.arc.mounts.push(Mount {
                                root: root.clone(),
                                archive: archive.clone(),
                            });
                        }
                        // Moved on meanwhile: stay, it opens at once now.
                        if self.cwd == from {
                            self.go(root);
                        } else {
                            self.say(format!("“{}” is ready", file_name(&archive)));
                        }
                    }
                    Err(msg) => self.fail(msg),
                }
            }
            Event::Extracted(result) => {
                let name = self.arc.job.take().map(|j| j.name).unwrap_or_default();
                match result {
                    Ok(made) => {
                        let Some(dest) = made.first().cloned() else {
                            return;
                        };
                        // `u` moves what was extracted to the Trash.
                        let step = Step {
                            label: format!("extract of “{name}”"),
                            action: Action::Trash(made),
                        };
                        if dest.parent() == Some(self.cwd.as_path()) {
                            self.on_done(Done {
                                text: format!("Extracted “{name}”"),
                                error: false,
                                select: Some(file_name(&dest)),
                                journal: Some(Note::Did(step)),
                            });
                        } else {
                            self.journal.record(step);
                            self.did(format!("Extracted “{name}” to {}", tilde(&dest)));
                        }
                    }
                    Err(msg) => self.fail(msg),
                }
            }
        }
    }

    /// True, after saying so, when this folder is inside an archive, where
    /// nothing can be changed.
    pub fn read_only(&mut self, what: &str) -> bool {
        let inside = self.arc.inside(&self.cwd);
        if inside {
            self.fail(format!(
                "Can’t {what} inside an archive. Copy items out with yy, then p."
            ));
        }
        inside
    }

    /// Says so and returns true when the folder shown is on a server, where
    /// `what` only works on this computer.
    pub fn local_only(&mut self, what: &str) -> bool {
        let remote = crate::remote::is_remote(&self.cwd);
        if remote {
            self.fail(format!("Can’t {what} on a server"));
        }
        remote
    }
}

pub fn key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let Mode::Extract(prompt) = &mut app.mode else {
        return;
    };
    let f = match prompt {
        Prompt::Stop => {
            if matches!(k.code, KeyCode::Char('y') | KeyCode::Enter)
                && let Some(job) = &app.arc.job
            {
                job.cancel.store(true, Ordering::Relaxed);
            }
            app.mode = Mode::Normal;
            return;
        }
        Prompt::Dest(f) => f,
    };
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Enter => {
            let typed: String = f.text.iter().collect();
            let typed = typed.trim();
            if typed.is_empty() {
                return;
            }
            let (archive, dest) = (f.archive.clone(), expand(typed, &f.base));
            app.mode = Mode::Normal;
            app.start_extract(archive, dest);
        }
        KeyCode::Tab => complete(f),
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

/// Tab: completes the last part of the path to the folders it starts, as
/// far as they agree. One match also gets its slash.
fn complete(f: &mut Field) {
    let typed: String = f.text[..f.cursor].iter().collect();
    let (head, part) = match typed.rfind('/') {
        Some(at) => typed.split_at(at + 1),
        None => ("", typed.as_str()),
    };
    let dir = expand(if head.is_empty() { "." } else { head }, &f.base);
    let lower = part.to_lowercase();
    let names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.to_lowercase().starts_with(&lower))
        .filter(|n| part.starts_with('.') || !n.starts_with('.'))
        .collect();
    let Some(first) = names.first() else { return };
    let mut common: Vec<char> = first.chars().collect();
    for name in &names[1..] {
        let same = common
            .iter()
            .zip(name.chars())
            .take_while(|(a, b)| **a == *b)
            .count();
        common.truncate(same);
    }
    if common.len() < part.chars().count() {
        return;
    }
    let mut done: Vec<char> = head.chars().chain(common).collect();
    if names.len() == 1 {
        done.push('/');
    }
    let rest = f.text.split_off(f.cursor);
    f.cursor = done.len();
    f.text = done;
    f.text.extend(rest);
}

/// The destination popup, over the files.
pub fn draw(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let Mode::Extract(Prompt::Dest(f)) = &app.mode else {
        return;
    };
    let w = area.width.saturating_sub(8).clamp(20, 72).min(area.width);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + area.height / 3,
        w,
        3,
    );
    hints::backdrop(buf, area, th);
    Clear.render(rect, buf);
    fill(buf, rect, th.chrome);
    let title = format!(" Extract “{}” to ", file_name(&f.archive));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(fmt::ellipsize_end(&title, w.saturating_sub(4) as usize))
        .title_style(th.dim)
        .render(rect, buf);
    let inner = rect.inner(Margin::new(2, 1));
    edit_line(buf, inner, &f.text, f.cursor, true, Style::new());
}

/// The bottom line while the popup is open.
pub fn hints(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &mut App, th: &Theme) {
    let Mode::Extract(prompt) = &app.mode else {
        return;
    };
    match prompt {
        Prompt::Dest(_) => keys(
            buf,
            x,
            y,
            w,
            &[("Enter", "Extract"), ("Tab", "Complete"), ("Esc", "Cancel")],
            th,
        ),
        Prompt::Stop => {
            let Some(job) = &app.arc.job else { return };
            let verb = if job.extract { "extracting" } else { "opening" };
            let ask = format!("Stop {verb} “{}”?  ", job.name);
            let after = text(buf, x, y, &ask, w, Style::new());
            let room = (x + w).saturating_sub(after);
            let drawn = keys_at(
                buf,
                after,
                y,
                room,
                &[("y", "Stop"), ("n", "Keep going")],
                th,
            );
            for (rect, c) in drawn.into_iter().zip(['y', 'n']) {
                app.hits.push((rect, Hit::Key(KeyCode::Char(c))));
            }
        }
    }
}

/// The running job's progress, in place of the key hints.
pub fn progress(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &mut App, th: &Theme) {
    let Some(job) = &app.arc.job else { return };
    let verb = if job.extract { "Extracting" } else { "Opening" };
    let line = format!("{verb} “{}”, {}%  ", job.name, job.percent.unwrap_or(0));
    let after = text(
        buf,
        x,
        y,
        &fmt::ellipsize_end(&line, w as usize),
        w,
        Style::new(),
    );
    let room = (x + w).saturating_sub(after);
    if let Some(rect) = keys_at(buf, after, y, room, &[("X", "Stop")], th).pop() {
        app.hits.push((rect, Hit::Key(KeyCode::Char('X'))));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{app::RenameAt, ui::display_name};
    use super::*;
    use crate::entry::Sort;

    const HOME: &str = "/lsd-extract-test/home";
    const ROOT: &str = "/lsd-extract-test/cache/k1";
    const INNER: &str = "/lsd-extract-test/cache/k2";

    /// Browsing `dir`, with photos.zip unpacked at ROOT, and inner.tar
    /// (inside photos.zip) at INNER.
    fn app(dir: &str) -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(PathBuf::from(dir), None, Sort::default(), false, tx);
        app.arc.mounts.push(Mount {
            root: ROOT.into(),
            archive: Path::new(HOME).join("photos.zip"),
        });
        app.arc.mounts.push(Mount {
            root: INNER.into(),
            archive: Path::new(ROOT).join("2024/inner.tar"),
        });
        app
    }

    fn error(app: &App) -> &str {
        let status = app.status.as_ref().expect("no message");
        assert!(status.error);
        &status.text
    }

    #[test]
    fn nothing_inside_an_archive_can_change() {
        let mut app = app(&format!("{ROOT}/2024"));
        let item = PathBuf::from(format!("{ROOT}/2024/a.jpg"));
        app.set_clip(vec![item.clone()], true);
        assert!(app.clip.is_none());
        assert!(error(&app).starts_with("Can’t cut inside an archive"));
        app.ask_trash(vec![item.clone()]);
        assert!(matches!(app.mode, Mode::Normal));
        app.new_folder();
        assert!(error(&app).contains("make folders"));
        // Copying out works, and pasting back in does not.
        app.set_clip(vec![item], false);
        assert!(app.clip.is_some());
        app.paste();
        assert!(error(&app).starts_with("Can’t paste"));
        app.status = None;
        app.start_rename(RenameAt::Extension);
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn paths_read_through_archives() {
        let app = app(HOME);
        let arc = &app.arc;
        let inner = Path::new(INNER).join("docs");
        assert!(arc.inside(&inner) && arc.inside(Path::new(ROOT)));
        assert!(!arc.inside(Path::new(HOME)));
        // Up from an archive's top level is the folder holding it, with the
        // archive selected.
        assert_eq!(
            arc.up(Path::new(ROOT)),
            Some((PathBuf::from(HOME), "photos.zip".into()))
        );
        assert_eq!(
            arc.up(Path::new(INNER)),
            Some((Path::new(ROOT).join("2024"), "inner.tar".into()))
        );
        assert_eq!(arc.outside(&inner), Path::new(HOME));
        assert_eq!(display_name(&app, Path::new(ROOT)), "photos.zip");
    }

    #[test]
    fn going_up_leaves_the_archive() {
        let mut app = app(ROOT);
        app.parent();
        assert_eq!(app.cwd, Path::new(HOME));
        app.go_back();
        assert_eq!(app.cwd, Path::new(ROOT));
    }

    #[test]
    fn tab_completes_folder_names() {
        let tmp = crate::fsops::tests::TempDir::new();
        for dir in ["Documents", "Downloads", "Desktop", ".hidden"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        std::fs::write(tmp.path().join("Doc.txt"), "").unwrap();
        let mut f = Field {
            archive: PathBuf::new(),
            base: tmp.path().to_path_buf(),
            text: "do".chars().collect(),
            cursor: 2,
        };
        let text = |f: &Field| f.text.iter().collect::<String>();
        complete(&mut f);
        assert_eq!(
            text(&f),
            "Do",
            "as far as the folders agree, files left out"
        );
        f.text.push('w');
        f.cursor = 3;
        complete(&mut f);
        assert_eq!(text(&f), "Downloads/");
        f.text = ".h".chars().collect();
        f.cursor = 2;
        complete(&mut f);
        assert_eq!(text(&f), ".hidden/");
    }
}
