//! Find anywhere: files by name (Ctrl-f) or lines by content (Ctrl-g) in the
//! whole project, or in the home folder (F, Ctrl-Shift-f), over the browser,
//! with fff's typo tolerant matching and ranking by what was opened recently
//! and often.
//!
//! The project is the git repository holding the current folder, else the
//! folder itself. fff indexes it on a background thread and keeps it current
//! with a watcher, so opening the finder again is instant. The home folder
//! has an index of its own, so going between the two doesn't index again.
//! Each keystroke sends a search to that thread, which runs only the newest
//! one; a newer search also stops a content search still going. Replies carry
//! their search's number, so late ones are dropped.
//!
//! fff keeps what was opened in an LMDB file in lsd's cache folder. Its
//! logging and crash handlers are never installed, so it writes nothing to
//! the terminal.
//!
//! The finder also shows fixed lists of files, such as a tag's: typing then
//! narrows the list rather than searching.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use fff_search::{
    FFFQuery, FilePicker, FilePickerOptions, FrecencyTracker, FuzzyQuery, FuzzySearchOptions,
    GrepConfig, GrepSearchOptions, MixedItemRef, MixedSearchConfig, PaginationArgs, QueryParser,
    SharedFilePicker, SharedFrecency,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Handoff, Hit, Mode};
use super::hints;
use super::ui::{self, Ctx, centered, edit_line, fill, text, text_right};
use super::views;
use super::work::Msg;
use crate::doc::code;
use crate::editor;
use crate::entry::Entry;
use crate::fmt;
use crate::git::Repo;
use crate::places;

/// Names shown for a query. Past this, typing more is quicker than scrolling.
const NAMES: usize = 200;
/// Content matches asked for at a time, so the first ones show while the
/// rest of the project is searched.
const PAGE: usize = 100;
/// Content matches kept for a query.
const MATCHES: usize = 1000;
/// How often the indexing count updates.
const PROGRESS: Duration = Duration::from_millis(100);
/// As in the browser: while the selection moves faster than this, the
/// preview waits.
const SETTLE: Duration = Duration::from_millis(120);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Bytes read on each side of a content match for its preview.
const AROUND: u64 = 16 << 10;

/// Where the finder looks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The git repository holding the current folder, else the folder.
    Project,
    Home,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Files and folders by name.
    Files,
    /// Lines inside files.
    Text,
}

/// A result.
#[derive(Clone)]
pub struct Item {
    /// The path from the search root.
    rel: String,
    is_dir: bool,
    size: u64,
    /// Seconds since the epoch, 0 when unknown.
    modified: u64,
    /// Matched byte ranges: in `rel` for names, in the line's text for content.
    hl: Vec<(usize, usize)>,
    /// The line, for a content match.
    line: Option<Line>,
}

#[derive(Clone)]
pub struct Line {
    /// From 1.
    number: u64,
    /// Where in the file the line is.
    offset: u64,
    /// Trimmed, with tabs as spaces.
    text: String,
}

/// What the search thread sends back, as `Msg::Find`.
pub enum Reply {
    Indexing {
        search: u64,
        files: usize,
    },
    Results {
        search: u64,
        items: Vec<Item>,
        /// All the names that match, when more than were sent.
        total: usize,
        /// More of the same search, after the ones already sent.
        append: bool,
        done: bool,
    },
    Failed {
        search: u64,
        text: String,
    },
    /// The preview of a content match.
    Excerpt(Box<Excerpt>),
    /// The files of a fixed list, from `root`.
    Listed {
        search: u64,
        root: PathBuf,
        items: Vec<Item>,
    },
}

enum State {
    Idle,
    Indexing(usize),
    Searching,
    Done,
    Failed(String),
}

/// Which excerpt: the file, the matching line, the wheel's scroll and the rows.
type ExcerptKey = (PathBuf, u64, isize, u16);

/// The preview of a content match. Made on its own thread: reading the file
/// and coloring it, the first time for a language, can take a while.
pub struct Excerpt {
    key: ExcerptKey,
    /// The number of the first line shown.
    first: u64,
    /// The row of the matching line, when it is in view.
    mark: Option<usize>,
    /// How far the view ended up from where it puts the match.
    peek: isize,
    lines: Vec<Vec<(Style, String)>>,
}

pub struct Finder {
    kind: Kind,
    query: String,
    root: PathBuf,
    items: Vec<Item>,
    total: usize,
    state: State,
    sel: usize,
    scroll: usize,
    /// Keep the selection in view. The wheel turns it off.
    follow: bool,
    /// Lines the preview is scrolled by the wheel.
    peek: isize,
    excerpt: Option<Excerpt>,
    /// The excerpt being made.
    wanted: Option<ExcerptKey>,
    /// The number of the newest search.
    search: u64,
    /// The title of a fixed list shown in place of a search, and its files.
    fixed: Option<String>,
    all: Vec<Item>,
    /// Set to stop the newest search.
    abort: Arc<AtomicBool>,
    jobs: Option<Sender<Job>>,
    tx: Sender<Msg>,
    /// Where the last frame drew the finder, its list and its preview.
    frame: Rect,
    list: Rect,
    preview: Rect,
    click: Option<(Instant, usize)>,
    moved: Option<Instant>,
    /// When the newest search was sent and when the finder was opened, until
    /// their results arrive. For `LSD_FRAME_STATS`.
    asked: Option<Instant>,
    opened: Option<Instant>,
    latency: Vec<Duration>,
    first: Vec<Duration>,
}

impl Finder {
    pub fn new(tx: Sender<Msg>) -> Finder {
        Finder {
            kind: Kind::Files,
            query: String::new(),
            root: PathBuf::new(),
            items: Vec::new(),
            total: 0,
            state: State::Idle,
            sel: 0,
            scroll: 0,
            follow: true,
            peek: 0,
            excerpt: None,
            wanted: None,
            search: 0,
            fixed: None,
            all: Vec::new(),
            abort: Arc::new(AtomicBool::new(false)),
            jobs: None,
            tx,
            frame: Rect::default(),
            list: Rect::default(),
            preview: Rect::default(),
            click: None,
            moved: None,
            asked: None,
            opened: None,
            latency: Vec::new(),
            first: Vec::new(),
        }
    }

    /// Sends the query to the search thread, starting it the first time.
    fn search(&mut self) {
        if self.fixed.is_some() {
            self.narrow();
            return;
        }
        self.abort.store(true, Ordering::Relaxed);
        self.abort = Arc::new(AtomicBool::new(false));
        self.search += 1;
        self.asked = Some(Instant::now());
        let jobs = self.jobs.get_or_insert_with(|| spawn(self.tx.clone()));
        let job = Job::Search(Search {
            id: self.search,
            root: self.root.clone(),
            kind: self.kind,
            query: self.query.clone(),
            abort: self.abort.clone(),
        });
        if jobs.send(job).is_err() {
            self.state = State::Failed("Search stopped working".into());
        }
    }

    /// The files of a fixed list with the query in their path.
    fn narrow(&mut self) {
        let needle = self.query.to_lowercase();
        self.items = self
            .all
            .iter()
            .filter_map(|item| {
                let lower = item.rel.to_lowercase();
                let at = lower.find(&needle)?;
                // Lowercase can change a name's length, and then the match
                // can't be pointed at in it.
                let hl = if lower.len() == item.rel.len() && !needle.is_empty() {
                    vec![(at, at + needle.len())]
                } else {
                    Vec::new()
                };
                Some(Item { hl, ..item.clone() })
            })
            .collect();
        self.total = self.items.len();
        self.sel = 0;
        self.scroll = 0;
        self.follow = true;
        self.peek = 0;
    }

    fn selected(&self) -> Option<&Item> {
        self.items.get(self.sel)
    }

    /// Prints search timings, for `LSD_FRAME_STATS`.
    pub fn report(&self) {
        for d in &self.first {
            eprintln!("lsd: find first results {:.1} ms", ms(*d));
        }
        if self.latency.is_empty() {
            return;
        }
        let mut v = self.latency.clone();
        v.sort();
        let at = |q: f64| ms(v[((v.len() - 1) as f64 * q).round() as usize]);
        eprintln!(
            "lsd: find {} searches, median {:.1} ms, p95 {:.1} ms, max {:.1} ms",
            v.len(),
            at(0.5),
            at(0.95),
            at(1.0)
        );
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The folder to search from `dir`: its git repository, else itself.
fn search_root(dir: &Path) -> PathBuf {
    Repo::find(dir).map_or_else(|| dir.to_path_buf(), |r| r.root)
}

pub fn open(app: &mut App, scope: Scope, kind: Kind) {
    if matches!(scope, Scope::Project) && app.local_only("search") {
        return;
    }
    let root = match scope {
        Scope::Project => Some(search_root(&app.cwd)),
        Scope::Home => places::home_dir(),
    };
    let Some(root) = root else {
        app.fail("No home folder: $HOME isn't set");
        return;
    };
    let f = &mut app.finder;
    f.root = root;
    f.kind = kind;
    f.fixed = None;
    f.all.clear();
    f.query.clear();
    f.items.clear();
    f.state = State::Idle;
    f.sel = 0;
    f.scroll = 0;
    f.follow = true;
    f.peek = 0;
    f.opened = Some(Instant::now());
    f.search();
    app.mode = Mode::Find;
}

/// Opens the finder on a fixed list of files, which `files` finds on a
/// thread of its own.
pub fn open_list(
    app: &mut App,
    title: String,
    files: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
) {
    let f = &mut app.finder;
    f.abort.store(true, Ordering::Relaxed);
    f.search += 1;
    f.fixed = Some(title);
    f.kind = Kind::Files;
    f.query.clear();
    f.items.clear();
    f.all.clear();
    f.state = State::Searching;
    f.sel = 0;
    f.scroll = 0;
    f.follow = true;
    f.peek = 0;
    let (search, tx) = (f.search, f.tx.clone());
    std::thread::spawn(move || {
        let (root, items) = listed(files());
        let _ = tx.send(Msg::Find(Reply::Listed {
            search,
            root,
            items,
        }));
    });
    app.mode = Mode::Find;
}

/// Results for `paths`, by name, from the folder holding them all.
fn listed(paths: Vec<PathBuf>) -> (PathBuf, Vec<Item>) {
    let mut root = paths
        .first()
        .and_then(|p| p.parent())
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    for path in &paths {
        while !path.starts_with(&root) && root.pop() {}
    }
    let mut items: Vec<Item> = paths
        .iter()
        .map(|path| {
            let meta = std::fs::metadata(path).ok();
            Item {
                rel: path
                    .strip_prefix(&root)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .into_owned(),
                is_dir: meta.as_ref().is_some_and(|m| m.is_dir()),
                size: meta.as_ref().map_or(0, |m| m.len()),
                modified: meta
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs()),
                hl: Vec::new(),
                line: None,
            }
        })
        .collect();
    let name = |item: &Item| {
        let at = item.rel.rfind('/').map_or(0, |i| i + 1);
        item.rel[at..].to_lowercase()
    };
    items.sort_by_cached_key(name);
    (root, items)
}

fn close(app: &mut App) {
    app.finder.abort.store(true, Ordering::Relaxed);
    app.mode = Mode::Normal;
}

/// Takes a reply from the search thread. True when it should be drawn.
pub fn on_reply(app: &mut App, reply: Reply) -> bool {
    let f = &mut app.finder;
    if let Reply::Excerpt(mut x) = reply {
        if f.wanted.as_ref() != Some(&x.key) {
            return false;
        }
        f.wanted = None;
        // Where the wheel ended up, kept in range.
        if f.peek == x.key.2 {
            f.peek = x.peek;
        }
        x.key.2 = x.peek;
        f.excerpt = Some(*x);
        return matches!(app.mode, Mode::Find);
    }
    let search = match &reply {
        Reply::Indexing { search, .. }
        | Reply::Results { search, .. }
        | Reply::Failed { search, .. }
        | Reply::Listed { search, .. } => *search,
        Reply::Excerpt(_) => return false,
    };
    if search != f.search {
        return false;
    }
    match reply {
        Reply::Indexing { files, .. } => {
            // Waiting for the index is not search time.
            f.asked = None;
            f.state = State::Indexing(files);
        }
        Reply::Results {
            items,
            total,
            append,
            done,
            ..
        } => {
            if let Some(at) = f.asked.take() {
                f.latency.push(at.elapsed());
            }
            if let Some(at) = f.opened.take() {
                f.first.push(at.elapsed());
            }
            if append {
                f.items.extend(items);
            } else {
                f.items = items;
                f.scroll = 0;
                f.follow = true;
                f.peek = 0;
                // New results while typing count as moving: the preview
                // waits until they stop changing.
                let now = Instant::now();
                if f.moved.is_some_and(|at| now - at < SETTLE) {
                    app.settle = Some(now + SETTLE);
                }
                f.moved = Some(now);
                f.sel = 0;
            }
            f.total = total.max(f.items.len());
            f.state = if done { State::Done } else { State::Searching };
        }
        Reply::Failed { text, .. } => f.state = State::Failed(text),
        Reply::Listed { root, items, .. } => {
            f.root = root;
            f.all = items;
            f.state = State::Done;
            f.narrow();
        }
        Reply::Excerpt(_) => {}
    }
    matches!(app.mode, Mode::Find)
}

fn select(app: &mut App, i: usize) {
    let f = &mut app.finder;
    let i = i.min(f.items.len().saturating_sub(1));
    if i != f.sel {
        let now = Instant::now();
        if f.moved.is_some_and(|at| now - at < SETTLE) {
            app.settle = Some(now + SETTLE);
        }
        f.moved = Some(now);
        f.peek = 0;
    }
    f.sel = i;
    f.follow = true;
}

fn step(app: &mut App, by: isize) {
    let i = app.finder.sel.saturating_add_signed(by);
    select(app, i);
}

/// Goes to the selected result in the browser: into a folder, or to the
/// folder of a file with the file selected.
fn go(app: &mut App) {
    let f = &app.finder;
    let Some(item) = f.selected() else { return };
    let path = f.root.join(&item.rel);
    let is_dir = item.is_dir;
    close(app);
    if is_dir {
        app.go(path);
        return;
    }
    track(&app.finder, path.clone());
    // The file must be visible to be selected.
    if !app.filter.is_empty() {
        app.set_filter(String::new());
    }
    let hidden = path
        .file_name()
        .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."));
    if hidden && !app.hidden {
        app.toggle_hidden();
    }
    app.reveal(&path);
}

/// Opens the selected file in the editor, at the matching line.
fn edit(app: &mut App) {
    let f = &app.finder;
    let Some(item) = f.selected() else { return };
    if item.is_dir {
        go(app);
        return;
    }
    let path = f.root.join(&item.rel);
    let line = item.line.as_ref().map(|l| l.number);
    let Some(editor) = editor::command() else {
        app.fail("No editor found, set $EDITOR");
        return;
    };
    track(f, path.clone());
    close(app);
    app.handoff = Some(Handoff::Edit { editor, path, line });
}

/// Tells fff a file was opened, so it ranks higher next time.
fn track(f: &Finder, path: PathBuf) {
    if let Some(jobs) = &f.jobs {
        let _ = jobs.send(Job::Opened(path));
    }
}

pub fn key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let page = app.finder.list.height.max(1) as isize;
    let f = &mut app.finder;
    match k.code {
        KeyCode::Esc => close(app),
        KeyCode::Enter => go(app),
        KeyCode::Char('o') if ctrl => edit(app),
        KeyCode::Tab | KeyCode::BackTab if f.fixed.is_none() => {
            f.kind = match f.kind {
                Kind::Files => Kind::Text,
                Kind::Text => Kind::Files,
            };
            f.items.clear();
            f.state = State::Idle;
            f.search();
        }
        KeyCode::Up => step(app, -1),
        KeyCode::Char('p') if ctrl => step(app, -1),
        KeyCode::Down => step(app, 1),
        KeyCode::Char('n') if ctrl => step(app, 1),
        KeyCode::PageUp => step(app, -page),
        KeyCode::PageDown => step(app, page),
        KeyCode::Home if ctrl => select(app, 0),
        KeyCode::End if ctrl => select(app, usize::MAX),
        KeyCode::Backspace if alt => delete_word(f),
        KeyCode::Char('w') if ctrl => delete_word(f),
        KeyCode::Backspace => {
            if f.query.pop().is_some() {
                f.search();
            }
        }
        KeyCode::Char('u') if ctrl => {
            if !f.query.is_empty() {
                f.query.clear();
                f.search();
            }
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            f.query.push(c);
            f.search();
        }
        _ => {}
    }
}

fn delete_word(f: &mut Finder) {
    let chars: Vec<char> = f.query.chars().collect();
    let keep = super::input::word_start(&chars);
    if keep < chars.len() {
        f.query = chars[..keep].iter().collect();
        f.search();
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
    match m.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            match hit {
                Some(Hit::Found(i)) => {
                    let now = Instant::now();
                    let double = app
                        .finder
                        .click
                        .is_some_and(|(at, j)| j == i && now - at < DOUBLE_CLICK);
                    app.finder.click = (!double).then_some((now, i));
                    select(app, i);
                    if double {
                        go(app);
                    }
                }
                Some(Hit::Key(code)) => key(app, KeyEvent::new(code, KeyModifiers::NONE)),
                _ if !app.finder.frame.contains(pos) => close(app),
                _ => return false,
            }
            true
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let by = if m.kind == MouseEventKind::ScrollUp {
                -3
            } else {
                3
            };
            let f = &mut app.finder;
            if f.preview.contains(pos) {
                f.peek += by;
            } else {
                f.scroll = f.scroll.saturating_add_signed(by);
                f.follow = false;
            }
            true
        }
        _ => false,
    }
}

pub fn hints(f: &Finder) -> Vec<(&'static str, &'static str)> {
    let other = match f.kind {
        Kind::Files => "Contents",
        Kind::Text => "Names",
    };
    let mut pairs = vec![("Enter", "Go"), ("Ctrl-o", "Edit")];
    if f.fixed.is_none() {
        pairs.push(("Tab", other));
    }
    pairs.push(("Esc", "Close"));
    pairs
}

// Drawing

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let th = cx.th;
    // Only the finder's own targets are under the pointer.
    app.hits.clear();
    let w = (area.width * 9 / 10).max(area.width.min(64));
    let h = (area.height * 8 / 10).max(area.height.min(14));
    let frame = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    hints::backdrop(buf, area, th);
    Clear.render(frame, buf);
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .render(frame, buf);
    let inner = frame.inner(Margin::new(1, 1));
    if inner.height < 3 || inner.width < 10 {
        return;
    }
    let f = &mut app.finder;
    f.frame = frame;

    // The root on the top edge, and the two kinds as tabs on the right. A
    // fixed list has its title instead, and no tabs.
    let title = match &f.fixed {
        Some(title) => format!(" {title} "),
        None => format!(" {} ", home_relative(&f.root)),
    };
    let mut right = frame.right().saturating_sub(2);
    let tabs = if f.fixed.is_some() {
        &[][..]
    } else {
        &[Kind::Text, Kind::Files][..]
    };
    for &kind in tabs {
        let label = match kind {
            Kind::Files => " Names ",
            Kind::Text => " Contents ",
        };
        let lw = fmt::width(label) as u16;
        right = right.saturating_sub(lw);
        let style = if kind == f.kind {
            th.accent.add_modifier(Modifier::BOLD)
        } else {
            th.dim
        };
        text(buf, right, frame.y, label, lw, style);
        if kind != f.kind {
            app.hits
                .push((Rect::new(right, frame.y, lw, 1), Hit::Key(KeyCode::Tab)));
        }
    }
    let room = right.saturating_sub(frame.x + 3);
    let title = fmt::ellipsize_middle(&title, room as usize);
    text(
        buf,
        frame.x + 2,
        frame.y,
        &title,
        room,
        Style::new().add_modifier(Modifier::BOLD),
    );

    // The query, with what the search is doing on the right.
    let y = inner.y;
    let status = status(f);
    let status_w = fmt::width(&status) as u16;
    text_right(buf, inner.right() - 1, y, &status, th.dim);
    text(buf, inner.x + 1, y, "›", 1, th.accent);
    let field = Rect::new(inner.x + 3, y, inner.width.saturating_sub(5 + status_w), 1);
    let chars: Vec<char> = f.query.chars().collect();
    edit_line(buf, field, &chars, chars.len(), true, Style::new());
    if chars.is_empty() {
        let hint = match f.kind {
            _ if f.fixed.is_some() => "Filter",
            Kind::Files => "Find files",
            Kind::Text => "Search inside files",
        };
        text(
            buf,
            field.x + 1,
            y,
            hint,
            field.width.saturating_sub(1),
            th.faint,
        );
    }
    let sep = y + 1;
    text(buf, frame.x, sep, "├", 1, th.faint);
    text(buf, frame.right() - 1, sep, "┤", 1, th.faint);
    for x in inner.left()..inner.right() {
        text(buf, x, sep, "─", 1, th.faint);
    }

    // The results on the left, the selected one on the right when there is room.
    let body = Rect {
        y: sep + 1,
        height: inner.bottom().saturating_sub(sep + 1),
        ..inner
    };
    let (list, preview) = if body.width >= 70 {
        let lw = (body.width * 2 / 5).max(32);
        let x = body.x + lw;
        text(buf, x, sep, "┬", 1, th.faint);
        text(buf, x, frame.bottom() - 1, "┴", 1, th.faint);
        ui::vline(buf, x, body, th.faint);
        let preview = Rect {
            x: x + 2,
            width: body.right().saturating_sub(x + 3),
            ..body
        };
        (Rect { width: lw, ..body }, preview)
    } else {
        (body, Rect::default())
    };
    f.list = list;
    f.preview = preview;

    match &f.state {
        State::Failed(msg) => {
            centered(buf, body, msg, th.error);
            return;
        }
        State::Indexing(_) if f.items.is_empty() => {
            centered(buf, body, "Indexing", th.faint);
            return;
        }
        State::Done if f.items.is_empty() && !(f.kind == Kind::Text && f.query.is_empty()) => {
            centered(buf, body, "No results", th.faint);
            return;
        }
        _ => {}
    }

    let rows = list.height as usize;
    if f.follow {
        if f.sel < f.scroll {
            f.scroll = f.sel;
        } else if f.sel >= f.scroll + rows {
            f.scroll = f.sel + 1 - rows;
        }
    }
    f.scroll = f.scroll.min(f.items.len().saturating_sub(rows));
    for (i, y) in (f.scroll..f.items.len()).zip(list.top()..list.bottom()) {
        let row = Rect {
            y,
            height: 1,
            ..list
        };
        let selected = i == f.sel;
        let item = &f.items[i];
        let base = if selected { th.sel } else { Style::new() };
        // Matches in the theme's accent; on the selection that is hard to
        // read, so there they are underlined instead.
        let strong = if selected {
            base.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            th.accent.add_modifier(Modifier::BOLD)
        };
        let dim = if selected { base } else { th.dim };
        fill(buf, row, base);
        let right = row.right().saturating_sub(1);
        let x = row.x + 1;
        match &item.line {
            None => {
                let e = entry(&f.root, item);
                let x = text(buf, x, y, ui::glyph(&e, cx.icons), 2, base);
                let name_at = item.rel.rfind('/').map_or(0, |i| i + 1);
                let x = marked(
                    buf,
                    x + 1,
                    y,
                    right,
                    &item.rel[name_at..],
                    name_at,
                    &item.hl,
                    base,
                    strong,
                );
                if name_at > 0 {
                    let dir = &item.rel[..name_at - 1];
                    marked(buf, x + 2, y, right, dir, 0, &item.hl, dim, strong);
                }
            }
            Some(line) => {
                let max = (row.width as usize * 2 / 5).max(12);
                let path = fmt::ellipsize_middle(&item.rel, max);
                let x = text(buf, x, y, &path, right.saturating_sub(x), dim);
                let x = text(
                    buf,
                    x,
                    y,
                    &format!(":{}", line.number),
                    right.saturating_sub(x),
                    dim,
                );
                excerpt_row(buf, x + 2, y, right, line, &item.hl, base, strong, th.faint);
            }
        }
        app.hits.push((row, Hit::Found(i)));
    }

    if preview.is_empty() || !cx.settled {
        return;
    }
    // Fields, not `selected`, so the excerpt can be stored while it is borrowed.
    let Some(item) = f.items.get(f.sel) else {
        return;
    };
    let e = entry(&f.root, item);
    match &item.line {
        Some(line) => {
            let key = (e.path.clone(), line.number, f.peek, preview.height);
            if f.excerpt.as_ref().is_none_or(|x| x.key != key) && f.wanted.as_ref() != Some(&key) {
                f.wanted = Some(key.clone());
                let tx = f.tx.clone();
                let (number, offset) = (line.number, line.offset);
                std::thread::spawn(move || {
                    if let Some(x) = excerpt(&key.0, number, offset, key.3 as usize, key.2) {
                        let _ = tx.send(Msg::Find(Reply::Excerpt(Box::new(Excerpt { key, ..x }))));
                    }
                });
            }
            // While the wheel scrolls it, the excerpt before stays up.
            if let Some(x) = &f.excerpt
                && x.key.0 == e.path
                && x.key.1 == line.number
            {
                draw_excerpt(buf, preview, x, th);
            }
        }
        None => {
            // The browser's own preview keeps one scroll position, and it may
            // show another file under the finder, so set ours each frame.
            let top = f.peek.max(0) as usize;
            app.set_text_top(&e.path, top);
            views::look(buf, preview, app, &e, cx);
            app.finder.peek = app.text_top(&e.path) as isize;
        }
    }
}

/// What the search is doing, for the right of the query.
fn status(f: &Finder) -> String {
    let n = f.items.len();
    match f.state {
        State::Idle | State::Failed(_) => String::new(),
        State::Indexing(files) => format!("Indexing {} files", count(files)),
        State::Searching if n == 0 => "Searching".into(),
        State::Searching => format!("{} so far", count(n)),
        State::Done if f.kind == Kind::Text && f.query.is_empty() => String::new(),
        State::Done if f.total > n => format!("{} of {}", count(n), count(f.total)),
        State::Done if f.kind == Kind::Text && n >= MATCHES => format!("First {}", count(n)),
        State::Done => count(n),
    }
}

/// 12345 as 12,345.
fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub(super) fn home_relative(path: &Path) -> String {
    let home = crate::places::home_dir();
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// An entry for a result, from what fff knows, without touching the disk.
fn entry(root: &Path, item: &Item) -> Entry {
    let path = root.join(&item.rel);
    Entry {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        is_dir: item.is_dir,
        is_symlink: false,
        size: item.size,
        modified: (item.modified > 0)
            .then(|| SystemTime::UNIX_EPOCH + Duration::from_secs(item.modified)),
        created: None,
        mode: 0,
        hidden_attr: false,
        path,
    }
}

/// Writes `s` up to column `right`, with the parts in `hl` in `strong`.
/// `s` starts at byte `base` of the text the ranges point into. Returns the
/// column after it.
#[allow(clippy::too_many_arguments)]
fn marked(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    right: u16,
    s: &str,
    base: usize,
    hl: &[(usize, usize)],
    style: Style,
    strong: Style,
) -> u16 {
    let mut at = 0;
    for &(a, b) in hl {
        let a = a.saturating_sub(base).clamp(at, s.len());
        let b = b.saturating_sub(base).min(s.len());
        if a >= b || !s.is_char_boundary(a) || !s.is_char_boundary(b) {
            continue;
        }
        x = text(buf, x, y, &s[at..a], right.saturating_sub(x), style);
        x = text(buf, x, y, &s[a..b], right.saturating_sub(x), strong);
        at = b;
    }
    text(buf, x, y, &s[at..], right.saturating_sub(x), style)
}

/// A matching line in the list, moved left when needed so its first match
/// shows.
#[allow(clippy::too_many_arguments)]
fn excerpt_row(
    buf: &mut Buffer,
    mut x: u16,
    y: u16,
    right: u16,
    line: &Line,
    hl: &[(usize, usize)],
    style: Style,
    strong: Style,
    faint: Style,
) {
    let room = right.saturating_sub(x) as usize;
    let s = line.text.as_str();
    let mut start = 0;
    if let Some(&(first, _)) = hl.first()
        && s.is_char_boundary(first.min(s.len()))
        && fmt::width(&s[..first.min(s.len())]) + 8 > room * 2 / 3
    {
        // Keep about a third of the room before the match.
        let first = first.min(s.len());
        start = s[..first]
            .char_indices()
            .rev()
            .nth(room / 3)
            .map_or(0, |(i, _)| i);
        if start > 0 {
            x = text(buf, x, y, "…", 1, faint);
        }
    }
    marked(buf, x, y, right, &s[start..], start, hl, style, strong);
}

/// The lines around a content match, colored, with the match a third of the
/// way down `rows` and then `peek` lines further.
fn excerpt(path: &Path, number: u64, offset: u64, rows: usize, peek: isize) -> Option<Excerpt> {
    let mut file = File::open(path).ok()?;
    let start = offset.saturating_sub(AROUND);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(2 * AROUND).read_to_end(&mut bytes).ok()?;
    let at = usize::try_from(offset - start).ok()?.min(bytes.len());
    // From a whole line.
    let from = match start {
        0 => 0,
        _ => bytes[..at]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(at, |i| i + 1),
    };
    let before = bytes[from..at].iter().filter(|&&b| b == b'\n').count();
    let text = String::from_utf8_lossy(&bytes[from..]);
    let lines: Vec<&str> = text.lines().collect();
    let anchor = before as isize - (rows / 3) as isize;
    let last = lines.len().saturating_sub(rows) as isize;
    let top = (anchor + peek).min(last).max(0) as usize;
    let shown = lines[top.min(lines.len())..(top + rows).min(lines.len())].join("\n");
    let first_line = if from == 0 && start == 0 {
        lines.first().copied().unwrap_or("")
    } else {
        ""
    };
    let syntax = code::syntax_for_path(path, first_line);
    Some(Excerpt {
        key: Default::default(),
        first: (number + top as u64).saturating_sub(before as u64),
        mark: before.checked_sub(top).filter(|&r| r < rows),
        peek: top as isize - anchor,
        lines: code::highlight(&shown, syntax)
            .map(|line| line.into_iter().map(|s| (s.style, s.text)).collect())
            .collect(),
    })
}

fn draw_excerpt(buf: &mut Buffer, area: Rect, x: &Excerpt, th: &super::theme::Theme) {
    let digits = (x.first + x.lines.len() as u64).to_string().len();
    // The matching line gets the selection's background under its colors.
    let mark_style = match th.sel.bg {
        Some(bg) => Style::new().bg(bg),
        None => th.sel,
    };
    for (i, (line, y)) in x.lines.iter().zip(area.top()..area.bottom()).enumerate() {
        let number = format!("{:>digits$}  ", x.first + i as u64);
        let mut col = text(buf, area.x, y, &number, area.width, th.faint);
        for (style, s) in line {
            col = text(buf, col, y, s, area.right().saturating_sub(col), *style);
        }
        if x.mark == Some(i) {
            buf.set_style(
                Rect {
                    y,
                    height: 1,
                    ..area
                },
                mark_style,
            );
        }
    }
}

// The search thread

enum Job {
    Search(Search),
    /// A file was opened from the finder.
    Opened(PathBuf),
}

struct Search {
    id: u64,
    root: PathBuf,
    kind: Kind,
    query: String,
    abort: Arc<AtomicBool>,
}

fn spawn(tx: Sender<Msg>) -> Sender<Job> {
    let (jobs, rx) = mpsc::channel();
    // If the thread cannot start, sending fails and the finder says so.
    let _ = std::thread::Builder::new()
        .name("lsd-find".into())
        .spawn(move || run(rx, tx));
    jobs
}

fn run(jobs: Receiver<Job>, tx: Sender<Msg>) {
    let mut engine = Engine::new(tx);
    let mut next = None;
    loop {
        let Some(job) = next.take().or_else(|| jobs.recv().ok()) else {
            return;
        };
        match job {
            Job::Opened(path) => engine.opened(&path),
            Job::Search(mut search) => {
                // Only the newest search matters.
                for job in jobs.try_iter() {
                    match job {
                        Job::Search(newer) => search = newer,
                        Job::Opened(path) => engine.opened(&path),
                    }
                }
                next = engine.search(search, &jobs);
            }
        }
    }
}

struct Engine {
    /// The project's index, and the home folder's, kept apart so going from
    /// one to the other doesn't index again.
    project: Index,
    home: Index,
    home_dir: Option<PathBuf>,
    frecency: SharedFrecency,
    tx: Sender<Msg>,
}

#[derive(Default)]
struct Index {
    picker: SharedFilePicker,
    /// The folder the picker indexes.
    root: Option<PathBuf>,
}

impl Engine {
    fn new(tx: Sender<Msg>) -> Engine {
        // Without the database, search still works, just without ranking by
        // what was opened.
        let frecency = match FrecencyTracker::open(crate::thumb::cache_dir().join("fff")) {
            Ok(tracker) => {
                let shared = SharedFrecency::default();
                match shared.init(tracker) {
                    Ok(()) => shared,
                    Err(_) => SharedFrecency::noop(),
                }
            }
            Err(_) => SharedFrecency::noop(),
        };
        Engine {
            project: Index::default(),
            home: Index::default(),
            home_dir: places::home_dir(),
            frecency,
            tx,
        }
    }

    fn send(&self, reply: Reply) {
        let _ = self.tx.send(Msg::Find(reply));
    }

    /// Runs `search`. Returns a job that came in while it waited for the index.
    fn search(&mut self, search: Search, jobs: &Receiver<Job>) -> Option<Job> {
        let at_home = self.home_dir.as_ref() == Some(&search.root);
        let index = if at_home {
            &mut self.home
        } else {
            &mut self.project
        };
        let picker = index.picker.clone();
        if index.root.as_deref() != Some(search.root.as_path()) {
            index.root = None;
            let options = FilePickerOptions {
                base_path: search.root.to_string_lossy().into_owned(),
                // The content index reads every file once the scan is done:
                // worth it for a project, too much for a home folder.
                enable_content_indexing: !at_home && search.root.join(".git").exists(),
                enable_home_dir_scanning: true,
                ..Default::default()
            };
            // A new picker replaces and stops the old one.
            if let Err(err) =
                FilePicker::new_with_shared_state(picker.clone(), self.frecency.clone(), options)
            {
                let text = match err {
                    fff_search::Error::FilesystemRoot(_) => {
                        "Too big to search: the whole disk".into()
                    }
                    err => err.to_string(),
                };
                self.send(Reply::Failed {
                    search: search.id,
                    text,
                });
                return None;
            }
            index.root = Some(search.root.clone());
        }
        // Names are searchable once the whole tree is walked. Until then,
        // show how far it got, and give way to a newer search.
        loop {
            if search.abort.load(Ordering::Relaxed) {
                return None;
            }
            let progress = picker
                .read()
                .ok()
                .and_then(|p| p.as_ref().map(|p| p.get_scan_progress()));
            let Some(progress) = progress.filter(|p| p.is_scanning) else {
                break;
            };
            self.send(Reply::Indexing {
                search: search.id,
                files: progress.scanned_files_count,
            });
            match jobs.recv_timeout(PROGRESS) {
                Ok(Job::Opened(path)) => self.opened(&path),
                Ok(job) => return Some(job),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        match search.kind {
            Kind::Files => self.names(&picker, &search),
            Kind::Text => self.grep(&picker, &search),
        }
        None
    }

    fn names(&self, picker: &SharedFilePicker, search: &Search) {
        let Ok(guard) = picker.read() else {
            return;
        };
        let Some(picker) = guard.as_ref() else { return };
        let query = QueryParser::new(MixedSearchConfig).parse(&search.query);
        let found = picker.fuzzy_search_mixed(
            &query,
            None,
            FuzzySearchOptions {
                pagination: PaginationArgs {
                    offset: 0,
                    limit: NAMES,
                },
                ..Default::default()
            },
        );
        let mut items: Vec<Item> = found
            .items
            .iter()
            .filter_map(|item| {
                let (rel, is_dir, size, modified) = match item {
                    MixedItemRef::File(f) => (f.relative_path(picker), false, f.size, f.modified),
                    MixedItemRef::Dir(d) => {
                        let rel = d.relative_path(picker);
                        (rel.trim_end_matches('/').to_string(), true, 0, 0)
                    }
                };
                (!rel.is_empty()).then_some(Item {
                    rel,
                    is_dir,
                    size,
                    modified,
                    hl: Vec::new(),
                    line: None,
                })
            })
            .collect();
        highlight(&query, &mut items);
        // Less the ones left out above (the root itself).
        let total = found.total_matched - (found.items.len() - items.len());
        self.send(Reply::Results {
            search: search.id,
            items,
            total,
            append: false,
            done: true,
        });
    }

    /// Sends content matches a page at a time, until the project is done,
    /// enough are found, or a newer search stops it.
    fn grep(&self, picker: &SharedFilePicker, search: &Search) {
        if search.query.trim().is_empty() {
            self.send(Reply::Results {
                search: search.id,
                items: Vec::new(),
                total: 0,
                append: false,
                done: true,
            });
            return;
        }
        let query = QueryParser::new(GrepConfig).parse(&search.query);
        let mut offset = 0;
        let mut sent = 0;
        loop {
            // Copied out in a block, so the picker is free again while the
            // page goes out.
            let (mut items, next) = {
                let Ok(guard) = picker.read() else {
                    return;
                };
                let Some(picker) = guard.as_ref() else { return };
                let found = picker.grep(
                    &query,
                    &GrepSearchOptions {
                        file_offset: offset,
                        page_limit: PAGE,
                        trim_whitespace: true,
                        abort_signal: Some(search.abort.clone()),
                        ..Default::default()
                    },
                );
                // fff only sniffs contents for binaries while it builds the
                // content index, which is off outside git repositories. So
                // check the files that matched and flag the binary ones,
                // which later searches then skip.
                let binary: Vec<bool> = found
                    .files
                    .iter()
                    .map(|file| {
                        if !file.is_binary()
                            && looks_binary(&file.absolute_path(picker, picker.base_path()))
                        {
                            file.set_binary(true);
                        }
                        file.is_binary()
                    })
                    .collect();
                let items: Vec<Item> = found
                    .matches
                    .into_iter()
                    .filter_map(|m| {
                        let file = found.files.get(m.file_index)?;
                        if binary[m.file_index] {
                            return None;
                        }
                        Some(Item {
                            rel: file.relative_path(picker),
                            is_dir: false,
                            size: file.size,
                            modified: file.modified,
                            hl: m
                                .match_byte_offsets
                                .iter()
                                .map(|&(a, b)| (a as usize, b as usize))
                                .collect(),
                            line: Some(Line {
                                number: m.line_number,
                                offset: m.byte_offset,
                                // One byte for one byte, so the ranges still fit.
                                text: m.line_content.replace(['\t', '\r'], " "),
                            }),
                        })
                    })
                    .collect();
                (items, found.next_file_offset)
            };
            if search.abort.load(Ordering::Relaxed) {
                return;
            }
            items.truncate(MATCHES - sent);
            sent += items.len();
            let done = next == 0 || sent >= MATCHES;
            self.send(Reply::Results {
                search: search.id,
                items,
                total: 0,
                append: offset != 0,
                done,
            });
            if done {
                return;
            }
            offset = next;
        }
    }

    fn opened(&self, path: &Path) {
        let Ok(frecency) = self.frecency.read() else {
            return;
        };
        let Some(tracker) = frecency.as_ref() else {
            return;
        };
        if tracker.track_access(path).is_err() {
            return;
        }
        for index in [&self.project, &self.home] {
            if !index
                .root
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
            {
                continue;
            }
            if let Ok(mut picker) = index.picker.write()
                && let Some(picker) = picker.as_mut()
            {
                let _ = picker.update_single_file_frecency(path, tracker);
            }
        }
    }
}

/// The letters of each name that match, found the way fff matches them: it
/// ranks names but does not say which letters matched.
fn highlight(query: &FFFQuery, items: &mut [Item]) {
    let parts: Vec<&str> = match &query.fuzzy_query {
        FuzzyQuery::Text(text) => vec![*text],
        FuzzyQuery::Parts(parts) => parts.to_vec(),
        FuzzyQuery::Empty => return,
    };
    let parts: Vec<&str> = parts.into_iter().filter(|p| p.len() >= 2).collect();
    if parts.is_empty() || items.is_empty() {
        return;
    }
    let upper = parts.iter().any(|p| p.chars().any(char::is_uppercase));
    let config = neo_frizbee::Config {
        max_typos: Some((query.raw_query.len() as u16 / 4).clamp(2, 6)),
        sort: neo_frizbee::SortStrategy::Unsorted,
        scoring: neo_frizbee::Scoring {
            capitalization_bonus: if upper { 8 } else { 0 },
            matching_case_bonus: if upper { 4 } else { 0 },
            ..Default::default()
        },
        ..Default::default()
    };
    let paths: Vec<&str> = items.iter().map(|i| i.rel.as_str()).collect();
    let mut found: Vec<Vec<(usize, usize)>> = vec![Vec::new(); items.len()];
    for (n, part) in parts.into_iter().enumerate() {
        let mut config = config;
        if n > 0 {
            config.max_typos = config.max_typos.map(|t| t.min(part.len() as u16));
        }
        let mut matcher = neo_frizbee::Matcher::new(part, &config);
        for m in matcher.match_list_indices(&paths) {
            let Some(path) = paths.get(m.index as usize) else {
                continue;
            };
            // Character indices, as byte ranges.
            let chars: Vec<(usize, usize)> = path
                .char_indices()
                .map(|(i, c)| (i, i + c.len_utf8()))
                .collect();
            for &c in &m.indices {
                if let Some(&range) = chars.get(c as usize) {
                    found[m.index as usize].push(range);
                }
            }
        }
    }
    for (item, mut ranges) in items.iter_mut().zip(found) {
        ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (a, b) in ranges {
            match merged.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        item.hl = merged;
    }
}

/// A NUL byte near the start means binary, the test fff and git use.
fn looks_binary(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let mut head = Vec::with_capacity(16 << 10);
    file.take(16 << 10).read_to_end(&mut head).is_ok() && head.contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_the_repository_or_else_the_folder() {
        let dir = std::env::temp_dir().join(format!("find-root-test-{}", std::process::id()));
        let deep = dir.join("repo/src/deep");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        std::fs::create_dir_all(dir.join("plain/a")).unwrap();
        assert_eq!(search_root(&deep), dir.join("repo"));
        assert_eq!(search_root(&dir.join("repo")), dir.join("repo"));
        assert_eq!(search_root(&dir.join("plain/a")), dir.join("plain/a"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn excerpt_numbers_lines_from_the_middle_of_a_big_file() {
        let dir = std::env::temp_dir().join(format!("find-excerpt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.txt");
        let src: String = (1..=5000).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &src).unwrap();
        let offset = src.find("line 4000\n").unwrap() as u64;
        let shown = |x: &Excerpt, row: usize| {
            x.lines[row]
                .iter()
                .map(|(_, s)| s.as_str())
                .collect::<String>()
        };

        let x = excerpt(&path, 4000, offset, 9, 0).unwrap();
        let mark = x.mark.unwrap();
        assert_eq!(mark, 3);
        assert_eq!(x.first + mark as u64, 4000);
        assert_eq!(shown(&x, mark), "line 4000");
        assert_eq!(shown(&x, 0), format!("line {}", x.first));

        // Scrolled down past the match, the numbers still line up.
        let x = excerpt(&path, 4000, offset, 9, 20).unwrap();
        assert_eq!(x.mark, None);
        assert_eq!(shown(&x, 0), format!("line {}", x.first));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
