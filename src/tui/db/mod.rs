//! A SQLite database, full screen: its tables and views on the left, their
//! rows in the table viewer's grid, and a SQL editor with vim's keys and
//! completion below.
//!
//! Every query runs on the worker (see `worker`); this side keeps only the
//! pages of rows on screen, the pending edits, and the editor.

mod draw;
mod editor;
mod preview;
mod sql;
mod worker;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use super::field::Field;
use super::table::{Grid, Outcome};
use super::work::Msg;
use crate::doc::Line;
use crate::entry::Entry;
use editor::{Editor, Mode};
use sql::Want;
use worker::{Changes, Col, Handles, Key, PAGE, Request, Row, Schema, Source, Val};

pub use preview::{Key as PreviewKey, Look, Previews, draw_brief};
pub use worker::Reply;

/// What every SQLite database starts with.
const MAGIC: &[u8; 16] = b"SQLite format 3\0";
/// No column is drawn wider than this. The whole cell shows below the grid.
const MAX_COL_W: usize = 40;
/// Keys closer together than this are pasted text, not typing: no
/// completions pop up, and Enter starts a new line.
const PASTE: Duration = Duration::from_millis(3);
/// Completions shown at once.
const POPUP_ROWS: usize = 8;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Statements run in this session, oldest first.
static HISTORY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Whether `e` could be a database: a regular file at least a header long.
pub fn maybe(e: &Entry) -> bool {
    !e.is_dir
        && e.size >= 100
        // Only a regular file: reading a FIFO would wait forever. Windows
        // keeps no file type in the mode, and has no FIFOs on its disks.
        && (cfg!(windows) || e.mode & 0o170000 == 0o100000)
        && !crate::remote::is_remote(&e.path)
}

/// Whether the file starts like a SQLite database, whatever its name.
pub fn is_sqlite(path: &Path) -> bool {
    let mut head = [0u8; 16];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == MAGIC)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Tables,
    Grid,
    Editor,
}

/// What the line under the grid is doing.
enum Input {
    None,
    Search(Field),
    Edit(Field),
    /// Leaving with unsaved edits: save, discard or stay.
    Leave,
}

/// Rows of a table, a view or a query, as far as they are loaded.
struct View {
    /// Replies for an older view are dropped.
    id: u64,
    source: Source,
    /// The table it shows, for edits.
    table: Option<String>,
    title: String,
    cols: Vec<Col>,
    /// Rows, as far as known. With `exact` false there may be more.
    len: usize,
    exact: bool,
    /// Every row is in `pages`: a statement that cannot be paged again.
    complete: bool,
    pages: HashMap<usize, Vec<Row>>,
    asked: HashSet<usize>,
    /// A table's rows were asked to be counted.
    counted: bool,
    widths: Vec<usize>,
    numeric: Vec<bool>,
    sort: Option<(usize, bool)>,
    grid: Grid,
    key: Option<Key>,
    /// Why its rows cannot be changed.
    fixed: Option<&'static str>,
}

impl View {
    fn new(id: u64, source: Source, title: String, cols: Vec<Col>) -> View {
        let mut v = View {
            id,
            table: match &source {
                Source::Table { name, .. } => Some(name.clone()),
                Source::Query(_) => None,
            },
            key: match &source {
                Source::Table { key, .. } => key.clone(),
                Source::Query(_) => None,
            },
            source,
            title,
            cols: Vec::new(),
            len: 0,
            exact: false,
            complete: false,
            pages: HashMap::new(),
            asked: HashSet::new(),
            counted: false,
            widths: Vec::new(),
            numeric: Vec::new(),
            sort: None,
            grid: Grid::new(),
            fixed: Some("Query results are read only"),
        };
        v.set_cols(cols);
        v
    }

    fn set_cols(&mut self, cols: Vec<Col>) {
        self.widths = cols
            .iter()
            .map(|c| {
                let kind = if c.kind.is_empty() {
                    0
                } else {
                    crate::fmt::width(&c.kind) + 1
                };
                (crate::fmt::width(&c.name) + kind + 2).clamp(1, MAX_COL_W)
            })
            .collect();
        self.numeric = vec![false; cols.len()];
        self.cols = cols;
    }

    fn row(&self, pos: usize) -> Option<&Row> {
        self.pages.get(&(pos / PAGE))?.get(pos % PAGE)
    }

    /// Stores a page, and learns from it how many rows there are.
    fn add_page(&mut self, page: usize, cols: Vec<Col>, rows: Vec<Row>) {
        if !cols.is_empty() && cols != self.cols {
            self.set_cols(cols);
        }
        if rows.len() < PAGE {
            self.len = page * PAGE + rows.len();
            self.exact = true;
        } else if !self.exact {
            // One more than we have, so scrolling there asks for the next page.
            self.len = self.len.max((page + 1) * PAGE + 1);
        }
        for row in &rows {
            for (c, v) in row.cells.iter().enumerate() {
                if let Some(w) = self.widths.get_mut(c) {
                    *w = (*w).max(crate::fmt::width(&draw::one_line(&v.text())).min(MAX_COL_W));
                }
            }
        }
        if page == 0 {
            self.numeric = (0..self.cols.len())
                .map(|c| {
                    let mut filled = rows
                        .iter()
                        .filter_map(|r| r.cells.get(c))
                        .filter(|v| !matches!(v, Val::Null))
                        .peekable();
                    filled.peek().is_some() && filled.all(Val::is_number)
                })
                .collect();
        }
        self.pages.insert(page, rows);
    }

    /// Forgets the rows, to load them again in a new order or after a write.
    fn reset(&mut self, id: u64) {
        self.id = id;
        self.pages.clear();
        self.asked.clear();
        self.counted = false;
    }
}

/// Pending changes to one table, by row key.
struct Edits {
    key: Vec<String>,
    cols: Vec<String>,
    cells: HashMap<Vec<Val>, BTreeMap<usize, Val>>,
    deleted: HashSet<Vec<Val>>,
    /// New rows; None keeps the column's default.
    added: Vec<Vec<Option<Val>>>,
}

impl Edits {
    fn count(&self) -> usize {
        self.cells.values().map(BTreeMap::len).sum::<usize>()
            + self.deleted.len()
            + self.added.len()
    }

    fn changes(&self, table: &str) -> Changes {
        Changes {
            table: table.to_string(),
            key: self.key.clone(),
            cols: self.cols.clone(),
            deletes: self.deleted.iter().cloned().collect(),
            updates: self
                .cells
                .iter()
                .filter(|(k, _)| !self.deleted.contains(*k))
                .map(|(k, cells)| {
                    (
                        k.clone(),
                        cells.iter().map(|(c, v)| (*c, v.clone())).collect(),
                    )
                })
                .collect(),
            inserts: self
                .added
                .iter()
                .map(|row| {
                    row.iter()
                        .enumerate()
                        .filter_map(|(c, v)| Some((c, v.clone()?)))
                        .collect()
                })
                .collect(),
        }
    }
}

/// A completion.
#[derive(Clone, Debug)]
struct Item {
    label: String,
    /// What it inserts: quoted when it has to be, `(` after a function.
    insert: String,
    /// Dimmed after it: a column's type, "table", "function".
    detail: String,
}

struct Popup {
    items: Vec<Item>,
    sel: usize,
    /// Bytes of the editor's text the completion replaces.
    word: Range<usize>,
    /// Moved with the keys: Enter takes it even without typing first.
    moved: bool,
}

/// Where the last draw put things, for clicks.
#[derive(Default)]
struct Areas {
    list: Rect,
    grid: Rect,
    editor: Rect,
    /// Where the editor's text starts.
    text: Rect,
    popup: Rect,
    popup_top: usize,
}

pub struct Explorer {
    pub id: u64,
    name: String,
    tx: Sender<Request>,
    handles: Arc<Handles>,
    schema: Option<Schema>,
    error: Option<String>,
    counts: HashMap<String, u64>,
    focus: Focus,
    /// The highlighted table in the list, and the first one on screen.
    pick: usize,
    list_top: usize,
    view: Option<View>,
    next_view: u64,
    edits: BTreeMap<String, Edits>,
    editor: Editor,
    show_editor: bool,
    /// The editor's text in color, and the version it was colored at.
    colored: Option<(u64, Vec<Line>)>,
    /// The statement last run, and where it starts in the editor.
    ran: (String, usize),
    /// Where SQLite saw an error, in the editor's text.
    error_at: Option<Range<usize>>,
    popup: Option<Popup>,
    /// Browsing the history: the entry shown, and the text from before.
    history: Option<(usize, String)>,
    input: Input,
    query: String,
    status: Option<(String, bool)>,
    running: bool,
    saving: bool,
    searching: bool,
    /// Go to the last row once the rows are counted.
    to_end: bool,
    pending: Option<char>,
    keys: bool,
    last_key: Option<Instant>,
    areas: Areas,
}

impl Drop for Explorer {
    fn drop(&mut self) {
        self.handles.close();
    }
}

impl Explorer {
    /// Opens the database read-only on a worker. The schema arrives as a reply.
    pub fn open(path: PathBuf, tx: Sender<Msg>) -> Explorer {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (tx, handles) = worker::spawn(path, id, tx);
        // Compiles the SQL grammar now, so the first keystroke does not wait.
        std::thread::spawn(|| {
            crate::doc::code::highlight("select 1", crate::doc::code::syntax_for_token("sql"))
                .for_each(drop)
        });
        Explorer {
            id,
            name,
            tx,
            handles,
            schema: None,
            error: None,
            counts: HashMap::new(),
            focus: Focus::Grid,
            pick: 0,
            list_top: 0,
            view: None,
            next_view: 1,
            edits: BTreeMap::new(),
            editor: Editor::default(),
            show_editor: false,
            colored: None,
            ran: (String::new(), 0),
            error_at: None,
            popup: None,
            history: None,
            input: Input::None,
            query: String::new(),
            status: None,
            running: false,
            saving: false,
            searching: false,
            to_end: false,
            pending: None,
            keys: false,
            last_key: None,
            areas: Areas::default(),
        }
    }

    pub fn dirty(&self) -> bool {
        !self.edits.is_empty()
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error));
    }

    fn send(&mut self, req: Request) {
        if self.tx.send(req).is_err() {
            self.say("The database closed", true);
        }
    }

    fn new_view_id(&mut self) -> u64 {
        // The worker drops a search for a view that is gone, without a reply.
        self.searching = false;
        self.next_view += 1;
        self.next_view
    }

    fn objects(&self) -> &[worker::Object] {
        self.schema.as_ref().map_or(&[], |s| &s.objects)
    }

    // Replies

    pub fn reply(&mut self, reply: Reply) -> Outcome {
        match reply {
            Reply::Opened(Ok(schema)) => {
                let current = self.view.as_ref().and_then(|v| v.table.clone());
                // Reloaded after a write: the counts come again.
                if self.schema.replace(schema).is_some() {
                    self.counts.clear();
                }
                match current {
                    // After a write: the table may have changed, or gone.
                    Some(name) => match self.objects().iter().position(|o| o.name == name) {
                        Some(i) => {
                            self.pick = i;
                            self.refresh();
                        }
                        None => self.view = None,
                    },
                    None if self.view.is_none() && !self.objects().is_empty() => self.open_table(0),
                    None => {}
                }
                if self.objects().is_empty() && self.view.is_none() {
                    self.write_sql();
                }
            }
            Reply::Opened(Err(err)) => self.error = Some(err),
            Reply::Counted(table, n) => {
                if let Some(v) = &mut self.view
                    && v.table.as_deref() == Some(&table)
                {
                    v.len = n as usize;
                    v.exact = true;
                }
                self.counts.insert(table, n);
            }
            Reply::Page { view, page, rows } => {
                if let Some(v) = self.view.as_mut().filter(|v| v.id == view) {
                    match rows {
                        Ok((cols, rows)) => v.add_page(page, cols, rows),
                        Err(err) => {
                            v.asked.remove(&page);
                            self.say(err, true);
                        }
                    }
                }
            }
            Reply::Count { view, rows } => {
                if let Some(v) = self.view.as_mut().filter(|v| v.id == view) {
                    match rows {
                        Ok(n) => {
                            v.len = n;
                            v.exact = true;
                        }
                        Err(err) => self.say(err, true),
                    }
                    if std::mem::take(&mut self.to_end) {
                        let last = self.shown_rows().saturating_sub(1);
                        if let Some(v) = &mut self.view {
                            v.grid.row = last;
                        }
                    }
                }
            }
            Reply::Found { view, at } => {
                self.searching = false;
                if let Some(v) = self.view.as_mut().filter(|v| v.id == view) {
                    match at {
                        Ok(Some((row, col))) => {
                            v.grid.row = row;
                            v.grid.col = col;
                            v.grid.follow = true;
                        }
                        Ok(None) => {
                            let q = self.query.clone();
                            self.say(format!("Not found: {q}"), true);
                        }
                        Err(err) => self.say(err, true),
                    }
                }
            }
            Reply::Ran(result) => self.on_ran(result),
            Reply::Committed { result, leave } => {
                self.saving = false;
                match result {
                    Ok(n) => {
                        self.edits.clear();
                        if leave {
                            return Outcome::Leave { saved: true };
                        }
                        let s = if n == 1 { "" } else { "s" };
                        self.say(format!("Saved {n} row{s}"), false);
                    }
                    Err(err) => {
                        self.input = Input::None;
                        self.say(format!("Nothing saved: {err}"), true);
                    }
                }
            }
        }
        Outcome::Stay
    }

    fn on_ran(&mut self, result: Result<worker::Ran, worker::Failure>) {
        self.running = false;
        let ran = match result {
            Ok(ran) => ran,
            Err(f) => {
                if let Some(off) = f.offset {
                    let at = self.ran.1 + off;
                    let text = self.editor.text();
                    let end = sql::tokens(&text)
                        .iter()
                        .find(|t| t.start <= at && at < t.end)
                        .map_or_else(|| text.ceil_char_boundary(at + 1), |t| t.end);
                    self.error_at = Some(at..end.max(at + 1));
                }
                self.say(f.msg, true);
                return;
            }
        };
        let took = took(ran.took);
        if let Some((n, _)) = &ran.changed {
            let s = if *n == 1 { "" } else { "s" };
            self.say(format!("{n} row{s} changed in {took}"), false);
        } else if ran.cols.is_empty() {
            self.say(format!("Done in {took}"), false);
        }
        if ran.cols.is_empty() {
            return;
        }
        let id = self.new_view_id();
        let title = if ran.changed.is_some() {
            "Returned rows"
        } else {
            "Query"
        };
        let mut v = View::new(
            id,
            Source::Query(self.ran.0.clone()),
            title.into(),
            ran.cols,
        );
        let n = ran.rows.len();
        if ran.paged {
            v.add_page(0, Vec::new(), ran.rows);
        } else {
            // Kept whole: running it again could write again.
            v.complete = true;
            for (i, chunk) in ran.rows.chunks(PAGE).enumerate() {
                v.add_page(i, Vec::new(), chunk.to_vec());
            }
            v.len = n;
            v.exact = true;
        }
        if ran.changed.is_none() {
            let more = if v.exact { "" } else { "+" };
            let s = if n == 1 && v.exact { "" } else { "s" };
            self.say(format!("{n}{more} row{s} in {took}"), false);
        }
        self.view = Some(v);
    }

    // Opening

    fn open_table(&mut self, i: usize) {
        let Some(o) = self.objects().get(i) else {
            return;
        };
        let source = Source::Table {
            name: o.name.clone(),
            key: o.key.clone(),
        };
        let (title, cols, fixed) = (o.name.clone(), o.cols.clone(), o.fixed);
        let id = self.new_view_id();
        let mut v = View::new(id, source, title.clone(), cols);
        v.fixed = fixed;
        if let Some(&n) = self.counts.get(&title) {
            v.len = n as usize;
            v.exact = true;
        }
        self.pick = i;
        self.view = Some(v);
    }

    /// Loads the table on screen again, keeping the cursor and the sort.
    fn refresh(&mut self) {
        let id = self.new_view_id();
        let Some(v) = &mut self.view else { return };
        if v.table.is_none() {
            return;
        }
        v.reset(id);
        v.exact = false;
    }

    /// Asks for the pages on screen and the one after, and lets go of pages
    /// far away. A table is counted after its first page, so a slow count
    /// never holds up its rows.
    fn request_pages(&mut self) {
        let Some(v) = &mut self.view else { return };
        if v.complete {
            return;
        }
        let shown = v.grid.shown();
        let first = shown.start / PAGE;
        let last = (shown.end + PAGE / 2).min(v.len) / PAGE;
        let mut asks = Vec::new();
        for page in first..=last {
            let exists = page * PAGE < v.len || (page == 0 && !v.exact);
            if exists && !v.pages.contains_key(&page) && v.asked.insert(page) {
                asks.push(page);
            }
        }
        let count = v.table.is_some() && !v.exact && !std::mem::replace(&mut v.counted, true);
        if v.pages.len() > 64 {
            v.pages.retain(|&p, _| p + 8 >= first && p <= last + 8);
            v.asked.retain(|&p| p + 8 >= first && p <= last + 8);
        }
        let (id, source, sort) = (v.id, v.source.clone(), v.sort);
        for page in asks {
            self.send(Request::Page {
                view: id,
                source: source.clone(),
                sort,
                page,
            });
        }
        if count {
            self.send(Request::Count { view: id, source });
        }
    }

    /// Rows in the grid: the table's and the new ones.
    fn shown_rows(&self) -> usize {
        let Some(v) = &self.view else { return 0 };
        v.len + self.added(v).len()
    }

    fn added(&self, v: &View) -> &[Vec<Option<Val>>] {
        v.table
            .as_ref()
            .and_then(|t| self.edits.get(t))
            .map_or(&[], |e| &e.added)
    }

    // Keys

    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let now = Instant::now();
        let paste = self.last_key.is_some_and(|t| now.duration_since(t) < PASTE);
        self.last_key = Some(now);
        if self.keys {
            self.keys = false;
            return Outcome::Stay;
        }
        if !matches!(self.input, Input::Leave) {
            self.status = None;
        }
        if (self.running || self.searching)
            && (k.code == KeyCode::Esc || (ctrl && k.code == KeyCode::Char('c')))
        {
            self.handles.interrupt();
            return Outcome::Stay;
        }
        if let Some(view) = &mut self.view {
            view.grid.follow = true;
        }
        match &mut self.input {
            Input::Search(field) => {
                match k.code {
                    KeyCode::Enter => {
                        self.query = field.value().to_string();
                        self.input = Input::None;
                        self.search(false, false);
                    }
                    KeyCode::Esc => self.input = Input::None,
                    _ => {
                        field.key(k);
                    }
                }
                return Outcome::Stay;
            }
            Input::Edit(field) => {
                match k.code {
                    KeyCode::Enter | KeyCode::Tab => {
                        let value = field.value().to_string();
                        self.input = Input::None;
                        self.set(Some(value));
                        self.next_cell(k.code);
                    }
                    KeyCode::Char('n') if ctrl => {
                        self.input = Input::None;
                        self.set(None);
                    }
                    KeyCode::Esc => self.input = Input::None,
                    _ => {
                        field.key(k);
                    }
                }
                return Outcome::Stay;
            }
            Input::Leave => {
                return match k.code {
                    KeyCode::Char('y') | KeyCode::Enter => self.save(true),
                    KeyCode::Char('n') => Outcome::Leave { saved: false },
                    _ => {
                        self.input = Input::None;
                        Outcome::Stay
                    }
                };
            }
            Input::None => {}
        }
        if ctrl && k.code == KeyCode::Char('s') {
            return self.save(false);
        }
        match self.focus {
            Focus::Editor => {
                self.editor_key(k, paste);
                Outcome::Stay
            }
            Focus::Tables => self.list_key(k),
            Focus::Grid => self.grid_key(k),
        }
    }

    fn next_cell(&mut self, code: KeyCode) {
        if let Some(v) = &mut self.view
            && code == KeyCode::Tab
            && v.grid.col + 1 < v.cols.len()
        {
            v.grid.col += 1;
            self.edit();
        }
    }

    fn leave(&mut self) -> Outcome {
        if self.saving {
            self.say("Still saving", false);
            Outcome::Stay
        } else if self.dirty() {
            self.input = Input::Leave;
            Outcome::Stay
        } else {
            Outcome::Leave { saved: false }
        }
    }

    /// Keys every pane shares. None when the key is not one of them.
    fn common_key(&mut self, k: KeyEvent) -> Option<Outcome> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('c') if ctrl => return Some(self.leave()),
            KeyCode::Char('q') | KeyCode::Esc if !ctrl => return Some(self.leave()),
            KeyCode::Char('?') => self.keys = true,
            KeyCode::Char('e') if !ctrl => self.write_sql(),
            KeyCode::Char('E') => {
                self.show_editor = false;
                self.popup = None;
            }
            KeyCode::Char('r') if ctrl => self.run(),
            KeyCode::F(5) => self.run(),
            _ => return None,
        }
        Some(Outcome::Stay)
    }

    fn list_key(&mut self, k: KeyEvent) -> Outcome {
        let pending = self.pending.take();
        let last = self.objects().len().saturating_sub(1);
        match k.code {
            KeyCode::Char('j') | KeyCode::Down => self.pick = (self.pick + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => self.pick = self.pick.saturating_sub(1),
            KeyCode::Char('g') if pending == Some('g') => self.pick = 0,
            KeyCode::Char('g') => self.pending = Some('g'),
            KeyCode::Char('G') => self.pick = last,
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right | KeyCode::Tab => {
                if self.view.as_ref().and_then(|v| v.table.as_ref())
                    != self.objects().get(self.pick).map(|o| &o.name)
                {
                    self.open_table(self.pick);
                }
                self.focus = Focus::Grid;
            }
            _ => return self.common_key(k).unwrap_or(Outcome::Stay),
        }
        Outcome::Stay
    }

    fn grid_key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let pending = self.pending.take();
        let rows = self.shown_rows();
        let list = self.areas.list.width > 0;
        let Some(v) = &mut self.view else {
            if matches!(k.code, KeyCode::Char('h') | KeyCode::Left) && list {
                self.focus = Focus::Tables;
                return Outcome::Stay;
            }
            return self.common_key(k).unwrap_or(Outcome::Stay);
        };
        let cols = v.cols.len();
        let g = &mut v.grid;
        let half = (g.page / 2).max(1) as isize;
        let page = g.page.max(1) as isize;
        use KeyCode::*;
        match (k.code, ctrl, pending) {
            (Char('j'), false, _) | (Down, _, _) | (Char('n'), true, _) => g.down(1, rows),
            (Char('k'), false, _) | (Up, _, _) | (Char('p'), true, _) => g.down(-1, rows),
            (Char('h'), false, _) | (Left, _, _) if g.col == 0 && list => {
                self.focus = Focus::Tables
            }
            (Char('h'), false, _) | (Left, _, _) | (BackTab, _, _) => {
                g.col = g.col.saturating_sub(1)
            }
            (Char('l'), false, _) | (Right, _, _) | (Tab, _, _) => {
                g.col = (g.col + 1).min(cols.saturating_sub(1))
            }
            (Char('0' | '^'), false, _) | (Home, _, _) => g.col = 0,
            (Char('$'), false, _) | (End, _, _) => g.col = cols.saturating_sub(1),
            (Char('g'), false, Some('g')) => g.row = 0,
            (Char('G'), false, _) => {
                if v.exact {
                    g.row = rows.saturating_sub(1);
                } else {
                    self.to_end = true;
                    let (view, source) = (v.id, v.source.clone());
                    self.say("Counting rows", false);
                    self.send(Request::Count { view, source });
                }
            }
            (Char('d'), true, _) => g.down(half, rows),
            (Char('u'), true, _) => g.down(-half, rows),
            (Char('f'), true, _) | (PageDown, _, _) | (Char(' '), false, _) => g.down(page, rows),
            (Char('b'), true, _) | (PageUp, _, _) => g.down(-page, rows),
            (Char('J'), false, _) => self.step_table(1),
            (Char('K'), false, _) => self.step_table(-1),
            (Char('s'), false, _) => self.cycle_sort(),
            (Char('/'), false, _) => self.input = Input::Search(Field::default()),
            (Char('n'), false, _) => self.search(false, true),
            (Char('N'), false, _) => self.search(true, true),
            (Enter, _, _) | (Char('i'), false, _) => self.edit(),
            (Char('o' | 'O'), false, _) => self.add_row(),
            (Char('d'), false, Some('d')) => self.delete(),
            (Char(c @ ('g' | 'd')), false, None) => self.pending = Some(c),
            _ => return self.common_key(k).unwrap_or(Outcome::Stay),
        }
        Outcome::Stay
    }

    fn step_table(&mut self, by: isize) {
        let n = self.objects().len();
        if n == 0 {
            return;
        }
        let at = self
            .view
            .as_ref()
            .and_then(|v| v.table.as_ref())
            .and_then(|t| self.objects().iter().position(|o| &o.name == t))
            .unwrap_or(self.pick);
        let i = (at as isize + by).clamp(0, n as isize - 1) as usize;
        if i != at || self.view.as_ref().is_none_or(|v| v.table.is_none()) {
            self.open_table(i);
        }
    }

    fn cycle_sort(&mut self) {
        let id = self.new_view_id();
        let Some(v) = &mut self.view else { return };
        if v.cols.is_empty() {
            return;
        }
        if v.complete {
            self.say("Only tables, views and SELECT results sort", true);
            return;
        }
        let c = v.grid.col;
        v.sort = match v.sort {
            Some((s, false)) if s == c => Some((c, true)),
            Some((s, true)) if s == c => None,
            _ => Some((c, false)),
        };
        v.reset(id);
        v.grid.row = 0;
    }

    // Search

    /// Moves to the next cell that matches, reading across then down, from
    /// the cursor (`skip` past it) and wrapping around. The worker reads the
    /// rows that are not loaded.
    fn search(&mut self, back: bool, skip: bool) {
        if self.query.is_empty() {
            return;
        }
        let Some(v) = &mut self.view else { return };
        let from = (v.grid.row, v.grid.col);
        if !skip
            && v.row(from.0)
                .and_then(|r| r.cells.get(from.1))
                .is_some_and(|c| c.matches(&self.query))
        {
            return;
        }
        if v.complete {
            let cols = v.cols.len().max(1);
            let total = v.len * cols;
            let here = from.0 * cols + from.1;
            let found = (1..=total)
                .map(|i| {
                    if back {
                        (here + total - i % total) % total
                    } else {
                        (here + i) % total
                    }
                })
                .find(|&p| {
                    v.row(p / cols)
                        .and_then(|r| r.cells.get(p % cols))
                        .is_some_and(|c| c.matches(&self.query))
                });
            match found {
                Some(p) => (v.grid.row, v.grid.col) = (p / cols, p % cols),
                None => {
                    let q = self.query.clone();
                    self.say(format!("Not found: {q}"), true);
                }
            }
            return;
        }
        let req = Request::Find {
            view: v.id,
            source: v.source.clone(),
            sort: v.sort,
            from,
            query: self.query.clone(),
            back,
        };
        self.searching = true;
        self.send(req);
    }

    // Edits

    /// The value under the cursor: a table's row and its key, or a new row.
    fn cursor_value(&self) -> Result<(Option<Vec<Val>>, Option<Val>), &'static str> {
        let Some(v) = &self.view else {
            return Err("Nothing to edit");
        };
        if let Some(why) = v.fixed {
            return Err(why);
        }
        let (pos, c) = (v.grid.row, v.grid.col);
        if c >= v.cols.len() {
            return Err("Nothing to edit");
        }
        if pos >= v.len {
            let added = self.added(v);
            return match added.get(pos - v.len) {
                Some(row) => Ok((None, row[c].clone())),
                None => Err("Nothing to edit"),
            };
        }
        let Some(row) = v.row(pos) else {
            return Err("Still loading this row");
        };
        let edits = v.table.as_ref().and_then(|t| self.edits.get(t));
        if edits.is_some_and(|e| e.deleted.contains(&row.key)) {
            return Err("This row is deleted. dd keeps it");
        }
        if row.key.iter().any(|k| matches!(k, Val::Blob(_))) {
            return Err("Rows keyed by a BLOB cannot be edited here");
        }
        let value = edits
            .and_then(|e| e.cells.get(&row.key))
            .and_then(|cells| cells.get(&c))
            .unwrap_or(&row.cells[c]);
        Ok((Some(row.key.clone()), Some(value.clone())))
    }

    fn edit(&mut self) {
        match self.cursor_value() {
            Ok((_, Some(Val::Blob(_)))) => self.say("BLOBs cannot be edited here", true),
            Ok((_, value)) => {
                let text = match &value {
                    Some(Val::Null) | None => String::new(),
                    Some(v) => v.text().into_owned(),
                };
                self.input = Input::Edit(Field::new(&text));
            }
            Err(why) => self.say(why, true),
        }
    }

    /// The edits of the table on screen, made when it gets its first one.
    fn table_edits(&mut self) -> Option<&mut Edits> {
        let v = self.view.as_ref()?;
        let table = v.table.clone()?;
        let key = match v.key.as_ref()? {
            Key::Rowid(alias) => vec![alias.clone()],
            Key::Pk(cols) => cols.iter().map(|&c| v.cols[c].name.clone()).collect(),
        };
        let cols = v.cols.iter().map(|c| c.name.clone()).collect();
        Some(self.edits.entry(table).or_insert_with(|| Edits {
            key,
            cols,
            cells: HashMap::new(),
            deleted: HashSet::new(),
            added: Vec::new(),
        }))
    }

    /// Sets the cell under the cursor to `text`, or to NULL.
    fn set(&mut self, text: Option<String>) {
        let Ok((key, old)) = self.cursor_value() else {
            return;
        };
        let Some(v) = &self.view else { return };
        let (pos, c, len) = (v.grid.row, v.grid.col, v.len);
        let kind = v.cols[c].kind.clone();
        let original = v.row(pos).map(|r| r.cells[c].clone());
        let value = match text {
            None => Val::Null,
            // Untouched, an empty field leaves a NULL as it is.
            Some(t) if t.is_empty() && matches!(old, Some(Val::Null) | None) => return,
            Some(t) => typed(&t, &kind, old.as_ref()),
        };
        let w = crate::fmt::width(&draw::one_line(&value.text())).min(MAX_COL_W);
        let Some(edits) = self.table_edits() else {
            return;
        };
        match key {
            None => {
                if let Some(row) = edits.added.get_mut(pos - len) {
                    row[c] = Some(value);
                }
            }
            Some(key) => {
                let cells = edits.cells.entry(key.clone()).or_default();
                if original.as_ref() == Some(&value) {
                    cells.remove(&c);
                    if cells.is_empty() {
                        edits.cells.remove(&key);
                    }
                } else {
                    cells.insert(c, value);
                }
            }
        }
        self.edits.retain(|_, e| e.count() > 0);
        if let Some(v) = &mut self.view
            && let Some(cw) = v.widths.get_mut(c)
        {
            *cw = (*cw).max(w);
        }
    }

    /// Adds a row at the end and starts editing it. New rows show after all
    /// the others until they are saved.
    fn add_row(&mut self) {
        if let Some(why) = self.view.as_ref().and_then(|v| v.fixed) {
            self.say(why, true);
            return;
        }
        let Some(cols) = self.view.as_ref().map(|v| v.cols.len()) else {
            return;
        };
        let Some(edits) = self.table_edits() else {
            return;
        };
        edits.added.push(vec![None; cols]);
        let rows = self.shown_rows();
        if let Some(v) = &mut self.view {
            v.grid.row = rows - 1;
            v.grid.col = 0;
        }
        self.edit();
    }

    /// Marks the row for deletion, or keeps it again. A new row just goes.
    fn delete(&mut self) {
        let Some(v) = &self.view else { return };
        if let Some(why) = v.fixed {
            return self.say(why, true);
        }
        let (pos, len) = (v.grid.row, v.len);
        let key = if pos >= len {
            None
        } else {
            match v.row(pos) {
                Some(r) if r.key.iter().any(|k| matches!(k, Val::Blob(_))) => {
                    return self.say("Rows keyed by a BLOB cannot be deleted here", true);
                }
                Some(r) => Some(r.key.clone()),
                None => return self.say("Still loading this row", true),
            }
        };
        let Some(edits) = self.table_edits() else {
            return;
        };
        let msg = match key {
            None => {
                edits.added.remove(pos - len);
                "New row removed"
            }
            Some(key) if edits.deleted.remove(&key) => "Row kept",
            Some(key) => {
                edits.deleted.insert(key);
                "Row deleted. Ctrl-s saves"
            }
        };
        self.edits.retain(|_, e| e.count() > 0);
        let rows = self.shown_rows();
        if let Some(v) = &mut self.view {
            v.grid.down(0, rows);
        }
        self.say(msg, false);
    }

    /// Commits every edit in one transaction, on a read-write connection.
    fn save(&mut self, leave: bool) -> Outcome {
        if self.edits.is_empty() {
            if leave {
                return Outcome::Leave { saved: false };
            }
            self.say("No changes", false);
            return Outcome::Stay;
        }
        if self.saving {
            return Outcome::Stay;
        }
        let changes = self.edits.iter().map(|(t, e)| e.changes(t)).collect();
        self.saving = true;
        self.say("Saving", false);
        self.send(Request::Commit { changes, leave });
        Outcome::Stay
    }

    // The editor

    /// Shows the editor, ready to type in.
    fn write_sql(&mut self) {
        self.show_editor = true;
        self.focus = Focus::Editor;
        self.editor.start_insert();
    }

    fn editor_key(&mut self, k: KeyEvent, paste: bool) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::F(5) => return self.run(),
            KeyCode::Char('s') if ctrl => {
                self.save(false);
                return;
            }
            _ => {}
        }
        if self.editor.mode == Mode::Insert {
            self.insert_key(k, paste);
            return;
        }
        // Normal and visual mode: Esc leaves the editor once nothing is
        // left to cancel, and Enter runs the statement.
        let idle = self.editor.pending().is_empty() && self.editor.mode == Mode::Normal;
        match k.code {
            KeyCode::Esc | KeyCode::Char('c') if k.code == KeyCode::Esc || ctrl => {
                if !self.editor.escape() {
                    self.focus = Focus::Grid;
                }
                return;
            }
            KeyCode::Enter if idle => return self.run(),
            KeyCode::Char('?') if idle => {
                self.keys = true;
                return;
            }
            KeyCode::Up if idle && self.editor.at_first_line() => return self.recall(true),
            KeyCode::Down if idle && self.editor.at_last_line() && self.history.is_some() => {
                return self.recall(false);
            }
            _ => {}
        }
        let version = self.editor.version;
        self.editor.vim_key(k);
        if self.editor.version != version {
            self.error_at = None;
        }
        if self.editor.mode == Mode::Insert {
            self.popup = None;
        }
    }

    fn insert_key(&mut self, k: KeyEvent, paste: bool) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(p) = &mut self.popup {
            let n = p.items.len();
            match k.code {
                KeyCode::Up | KeyCode::Char('p') if k.code == KeyCode::Up || ctrl => {
                    p.sel = (p.sel + n - 1) % n;
                    p.moved = true;
                    return;
                }
                KeyCode::Down | KeyCode::Char('n') if k.code == KeyCode::Down || ctrl => {
                    p.sel = (p.sel + 1) % n;
                    p.moved = true;
                    return;
                }
                KeyCode::Tab => return self.accept(),
                KeyCode::Enter if !paste => {
                    let typed = &self.editor.text()[p.word.clone()];
                    let same = p.items[p.sel].label.eq_ignore_ascii_case(typed);
                    if p.moved || (!typed.is_empty() && !same) {
                        return self.accept();
                    }
                    self.popup = None;
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Char('r') if ctrl => return self.run(),
            // Esc closes the completions too, as it ends typing.
            KeyCode::Esc | KeyCode::Char('c') if k.code == KeyCode::Esc || ctrl => {
                self.popup = None;
                self.editor.escape();
                return;
            }
            KeyCode::Char('n') | KeyCode::Char(' ') if ctrl => return self.complete(true),
            KeyCode::Up if self.editor.at_first_line() => return self.recall(true),
            KeyCode::Down if self.editor.at_last_line() && self.history.is_some() => {
                return self.recall(false);
            }
            _ => {}
        }
        let version = self.editor.version;
        if !self.editor.insert_key(k) {
            return;
        }
        if self.editor.version != version {
            self.error_at = None;
        }
        // Completions follow typing, not pasting or moving.
        match k.code {
            _ if paste => self.popup = None,
            KeyCode::Char(c) if !ctrl && (c.is_alphanumeric() || c == '_' || c == '.') => {
                self.complete(false)
            }
            KeyCode::Char(' ') if !ctrl => {
                self.popup = None;
                let text = self.editor.text();
                let cx = sql::context(&text, self.editor.cursor());
                if cx.want == Want::Tables {
                    self.complete(false);
                }
            }
            KeyCode::Backspace | KeyCode::Delete if self.popup.is_some() => self.complete(false),
            _ => self.popup = None,
        }
    }

    /// Text pasted in one piece, which the editor takes whole when it has
    /// the keys. False when it doesn't, and the text is typed instead.
    pub fn paste(&mut self, text: &str) -> bool {
        if self.focus != Focus::Editor || !matches!(self.input, Input::None) {
            return false;
        }
        self.popup = None;
        self.editor.paste(text);
        self.error_at = None;
        true
    }

    /// Shows what fits at the cursor. `asked` shows it even before typing.
    fn complete(&mut self, asked: bool) {
        let text = self.editor.text();
        let cx = sql::context(&text, self.editor.cursor());
        let typed = &text[cx.word.clone()];
        if !asked && typed.is_empty() && matches!(cx.want, Want::Exprs | Want::Keywords) {
            self.popup = None;
            return;
        }
        let items = self.candidates(&cx, typed);
        let only = items.len() == 1 && items[0].label.eq_ignore_ascii_case(typed);
        self.popup = (!items.is_empty() && (asked || !only)).then_some(Popup {
            items,
            sel: 0,
            word: cx.word,
            moved: false,
        });
    }

    /// Completions for the context, best first.
    fn candidates(&self, cx: &sql::Context, typed: &str) -> Vec<Item> {
        let objects = self.objects();
        let find = |name: &str| objects.iter().find(|o| o.name.eq_ignore_ascii_case(name));
        // Scope first: aliases, then the tables they stand for.
        let resolve = |name: &str| {
            cx.scope
                .iter()
                .find(|s| {
                    s.alias
                        .as_deref()
                        .is_some_and(|a| a.eq_ignore_ascii_case(name))
                })
                .map(|s| s.table.as_str())
                .or(Some(name))
                .and_then(find)
        };
        let mut items: Vec<(u8, Item)> = Vec::new();
        let mut add = |prio: u8, label: &str, insert: String, detail: &str| {
            items.push((
                prio,
                Item {
                    label: label.to_string(),
                    insert,
                    detail: detail.to_string(),
                },
            ));
        };
        let columns =
            |o: &worker::Object, prio: u8, add: &mut dyn FnMut(u8, &str, String, &str)| {
                for c in &o.cols {
                    let detail = if c.kind.is_empty() { "column" } else { &c.kind };
                    add(prio, &c.name, sql::quote(&c.name), detail);
                }
            };
        let tables = |prio: u8, add: &mut dyn FnMut(u8, &str, String, &str)| {
            for o in objects {
                add(
                    prio,
                    &o.name,
                    sql::quote(&o.name),
                    if o.view { "view" } else { "table" },
                );
            }
            for c in &cx.ctes {
                add(prio, c, sql::quote(c), "with");
            }
        };
        let upper = typed.is_empty() || typed.chars().any(|c| c.is_ascii_uppercase());
        let keywords = |prio: u8, add: &mut dyn FnMut(u8, &str, String, &str)| {
            for k in sql::KEYWORDS {
                let word = if upper {
                    k.to_string()
                } else {
                    k.to_ascii_lowercase()
                };
                add(prio, k, word, "keyword");
            }
        };
        match &cx.want {
            Want::Tables => tables(0, &mut add),
            Want::Columns(name) => {
                if let Some(o) = resolve(name) {
                    columns(o, 0, &mut add);
                }
            }
            Want::Keywords => keywords(0, &mut add),
            Want::Exprs => {
                let in_scope: Vec<_> = cx.scope.iter().filter_map(|s| find(&s.table)).collect();
                for o in &in_scope {
                    columns(o, 0, &mut add);
                }
                for s in &cx.scope {
                    if let Some(a) = &s.alias {
                        add(1, a, sql::quote(a), "alias");
                    }
                }
                for f in self.schema.iter().flat_map(|s| &s.functions) {
                    add(2, f, format!("{f}("), "function");
                }
                keywords(3, &mut add);
                if in_scope.is_empty() {
                    // Nothing named yet, as in `SELECT na`: every column.
                    for o in objects {
                        columns(o, 4, &mut add);
                    }
                }
                tables(5, &mut add);
            }
        }
        let mut seen = HashSet::new();
        let mut scored: Vec<(u8, u8, Item)> = items
            .into_iter()
            .filter_map(|(prio, item)| Some((sql::score(typed, &item.label)?, prio, item)))
            .filter(|(_, _, item)| seen.insert(item.label.to_lowercase()))
            .collect();
        // Before typing, columns keep their table's order. After, the
        // shortest match is most likely the one meant.
        if !typed.is_empty() {
            scored.sort_by(|a, b| {
                (a.0, a.1, a.2.label.len())
                    .cmp(&(b.0, b.1, b.2.label.len()))
                    .then_with(|| a.2.label.to_lowercase().cmp(&b.2.label.to_lowercase()))
            });
        } else {
            scored.sort_by_key(|(score, prio, _)| (*score, *prio));
        }
        scored.truncate(50);
        scored.into_iter().map(|(_, _, item)| item).collect()
    }

    fn accept(&mut self) {
        let Some(p) = self.popup.take() else { return };
        let item = &p.items[p.sel];
        self.editor.replace(p.word, &item.insert);
        self.error_at = None;
    }

    /// Steps through the statements run before, `back` to older ones.
    fn recall(&mut self, back: bool) {
        let history = HISTORY.lock().map(|h| h.clone()).unwrap_or_default();
        if history.is_empty() {
            return;
        }
        let next = match (&self.history, back) {
            (None, true) => Some(history.len() - 1),
            (None, false) => return,
            (Some((i, _)), true) => Some(i.saturating_sub(1)),
            (Some((i, _)), false) => (i + 1 < history.len()).then_some(i + 1),
        };
        self.popup = None;
        match next {
            Some(i) => {
                let draft = match self.history.take() {
                    Some((_, draft)) => draft,
                    None => self.editor.text(),
                };
                self.editor.set_text(&history[i]);
                self.history = Some((i, draft));
            }
            None => {
                if let Some((_, draft)) = self.history.take() {
                    self.editor.set_text(&draft);
                }
            }
        }
    }

    /// Runs the statement under the editor's cursor.
    fn run(&mut self) {
        if self.running {
            return;
        }
        let text = self.editor.text();
        let Some(range) = sql::statement_at(&text, self.editor.cursor()) else {
            self.write_sql();
            self.say("Write a statement first, then Ctrl-r runs it", false);
            return;
        };
        let stmt = text[range.clone()].to_string();
        if let Ok(mut h) = HISTORY.lock()
            && h.last() != Some(&stmt)
        {
            h.push(stmt.clone());
        }
        self.history = None;
        self.error_at = None;
        self.popup = None;
        self.running = true;
        self.ran = (stmt.clone(), range.start);
        self.send(Request::Run(stmt));
    }

    // The mouse

    /// Returns whether anything changed.
    pub fn mouse(&mut self, m: MouseEvent) -> bool {
        if self.keys {
            if let MouseEventKind::Down(_) = m.kind {
                self.keys = false;
                return true;
            }
            return false;
        }
        let pos = Position::new(m.column, m.row);
        let a = &self.areas;
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.popup.is_some() && a.popup.contains(pos) {
                    let i = a.popup_top + (m.row - a.popup.y) as usize;
                    if let Some(p) = &mut self.popup
                        && i < p.items.len()
                    {
                        p.sel = i;
                        self.accept();
                    }
                    return true;
                }
                if !matches!(self.input, Input::None) {
                    return false;
                }
                self.popup = None;
                if a.list.contains(pos) {
                    let i = self.list_top + (m.row - a.list.y) as usize;
                    if i < self.objects().len() {
                        self.focus = Focus::Tables;
                        self.pick = i;
                        let open = self.view.as_ref().and_then(|v| v.table.as_ref());
                        if open != Some(&self.objects()[i].name) {
                            self.open_table(i);
                        }
                    }
                    return true;
                }
                if a.editor.contains(pos) {
                    let text = a.text;
                    if self.focus != Focus::Editor {
                        self.write_sql();
                    }
                    if text.contains(pos) {
                        let row = self.editor.top + (m.row - text.y) as usize;
                        let col = self.editor.left + (m.column - text.x) as usize;
                        self.editor.click(row, col);
                    }
                    return true;
                }
                let rows = self.shown_rows();
                if let Some(v) = &mut self.view
                    && a.grid.contains(pos)
                {
                    v.grid.follow = false;
                    v.grid.click(m.column, m.row, rows);
                    self.focus = Focus::Grid;
                    return true;
                }
                false
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = m.kind == MouseEventKind::ScrollDown;
                if a.list.contains(pos) {
                    let last = self.objects().len().saturating_sub(1);
                    self.pick = if down {
                        (self.pick + 3).min(last)
                    } else {
                        self.pick.saturating_sub(3)
                    };
                } else if a.editor.contains(pos) {
                    self.editor.scroll(if down { 3 } else { -3 });
                } else {
                    let rows = self.shown_rows();
                    let Some(v) = &mut self.view else {
                        return false;
                    };
                    v.grid.follow = false;
                    v.grid.down(if down { 3 } else { -3 }, rows);
                }
                true
            }
            MouseEventKind::ScrollRight | MouseEventKind::ScrollLeft => {
                let Some(v) = &mut self.view else {
                    return false;
                };
                v.grid.col = if m.kind == MouseEventKind::ScrollRight {
                    (v.grid.col + 1).min(v.cols.len().saturating_sub(1))
                } else {
                    v.grid.col.saturating_sub(1)
                };
                true
            }
            _ => false,
        }
    }
}

/// What typing `text` into a column means: a number where numbers belong
/// (by the column's type or the value it had), text otherwise.
fn typed(text: &str, kind: &str, old: Option<&Val>) -> Val {
    let kind = kind.to_ascii_uppercase();
    // SQLite's type affinity rules: text-like and untyped columns keep text.
    let numeric = if kind.contains("INT") {
        true
    } else if ["CHAR", "CLOB", "TEXT"].iter().any(|k| kind.contains(k)) {
        false
    } else if kind.contains("BLOB") || kind.is_empty() {
        old.is_some_and(Val::is_number)
    } else {
        true
    };
    if numeric || old.is_some_and(Val::is_number) {
        let t = text.trim();
        if let Ok(i) = t.parse::<i64>() {
            return Val::Int(i);
        }
        if t.bytes().any(|b| b.is_ascii_digit())
            && let Ok(r) = t.parse::<f64>()
            && r.is_finite()
        {
            return Val::Real(r);
        }
    }
    Val::Text(text.to_string())
}

fn took(d: Duration) -> String {
    if d < Duration::from_millis(1) {
        "under 1 ms".into()
    } else if d < Duration::from_secs(1) {
        format!("{} ms", d.as_millis())
    } else {
        format!("{:.1} s", d.as_secs_f64())
    }
}

/// `n` with thousands separators.
fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_keeps_numbers_numbers_and_text_text() {
        assert_eq!(typed("42", "INTEGER", None), Val::Int(42));
        assert_eq!(typed("4.5", "REAL", None), Val::Real(4.5));
        assert_eq!(typed("42", "TEXT", None), Val::Text("42".into()));
        assert_eq!(typed("007", "VARCHAR(10)", None), Val::Text("007".into()));
        // Untyped columns follow the value they had.
        assert_eq!(typed("7", "", Some(&Val::Int(1))), Val::Int(7));
        assert_eq!(
            typed("7", "", Some(&Val::Text("a".into()))),
            Val::Text("7".into())
        );
        assert_eq!(typed("n/a", "INTEGER", None), Val::Text("n/a".into()));
        assert_eq!(
            typed("", "TEXT", Some(&Val::Null)),
            Val::Text(String::new())
        );
    }

    /// An explorer on a fresh database, once its schema has arrived.
    fn explorer(dir: &Path, setup: &str) -> (Explorer, std::sync::mpsc::Receiver<Msg>) {
        let path = dir.join("t.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(setup)
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut x = Explorer::open(path, tx);
        while x.schema.is_none() {
            if let Msg::Db(_, reply) = rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                x.reply(reply);
            }
        }
        (x, rx)
    }

    #[test]
    fn views_refuse_edits_and_completion_follows_aliases() {
        let dir = std::env::temp_dir().join(format!("lsd-db-explorer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut x, _rx) = explorer(
            &dir,
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, nick TEXT);
             CREATE VIEW names AS SELECT name FROM users;",
        );
        let view = x.objects().iter().position(|o| o.view).unwrap();
        x.open_table(view);
        x.edit();
        assert_eq!(x.status, Some(("Views are read only".into(), true)));
        x.add_row();
        assert!(x.edits.is_empty());

        x.editor.set_text("SELECT u.n FROM users AS u");
        x.editor.col = "SELECT u.n".len();
        x.complete(false);
        let labels: Vec<_> = x
            .popup
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(|i| &i.label)
            .collect();
        assert_eq!(labels, ["name", "nick"]);
        x.accept();
        assert_eq!(x.editor.text(), "SELECT u.name FROM users AS u");
        drop(x);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn counts_with_separators() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000_000), "1,000,000");
    }

    #[test]
    fn detects_databases_by_their_header() {
        let dir = std::env::temp_dir().join(format!("lsd-db-magic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("no-extension");
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE TABLE t (x)")
            .unwrap();
        let fake = dir.join("fake.db");
        std::fs::write(&fake, "SQLite format 2 and more text").unwrap();
        assert!(is_sqlite(&db));
        assert!(!is_sqlite(&fake));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
