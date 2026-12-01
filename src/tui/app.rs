//! Browser state and the actions keys and clicks trigger. Nothing here draws.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;

use super::db;
use super::extract::{self, Archives};
use super::find::Finder;
use super::git::Git;
use super::input::Pending;
use super::keymap::{self, Keymap};
use super::menu::Menu;
use super::settings;
use super::sizes::Sizes;
use super::storage::{self, Storage};
use super::table::{self, Table};
use super::tabs::Tabs;
use super::tasks::{self, Tasks};
use super::undo::{self, Action, Journal, Note, Step};
use super::work::{self, Done, Listing, Msg};
use crate::config::{self, Prefs};
use crate::df::clutter;
use crate::entry::{Entry, Sort, SortKey};
use crate::git::Stamp;
use crate::glyph::Icons;
use crate::places::{self, Place, PlaceKind};
use crate::{archive, doc, editor, fsops, leaf, rename};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Icons,
    List,
    Columns,
    Gallery,
}

impl View {
    pub const ALL: [View; 4] = [View::Icons, View::List, View::Columns, View::Gallery];

    pub fn label(self) -> &'static str {
        match self {
            View::Icons => "Icons",
            View::List => "List",
            View::Columns => "Columns",
            View::Gallery => "Gallery",
        }
    }
}

/// Where a tab is: a folder, or Storage. Back and forward go through both.
#[derive(Clone, Debug, PartialEq)]
pub enum Loc {
    Dir(PathBuf),
    Storage,
}

/// A program that takes over the terminal until it quits.
pub enum Handoff {
    /// Leaf, reading a document.
    Leaf { leaf: PathBuf, path: PathBuf },
    /// The editor, on a text file, at a line if given.
    Edit {
        editor: String,
        path: PathBuf,
        line: Option<u64>,
    },
    /// The editor, on the names of `items` (`R`).
    Rename {
        editor: String,
        list: PathBuf,
        items: Vec<PathBuf>,
    },
    /// The editor, on the config file, which is read again after.
    Config { editor: String, path: PathBuf },
    /// Commands that remove apps on Linux, one after another, which may ask
    /// for a password.
    Run(Vec<Vec<String>>),
}

pub enum Mode {
    Normal,
    /// vim's visual mode: the items between the anchor and the selection
    /// are marked while it lasts.
    Visual(Visual),
    /// Typing in the filter field.
    Filter,
    /// Typing a `:` command.
    Command(String),
    Rename(Rename),
    /// Waiting for y/n.
    Confirm(Confirm),
    Help,
    QuickLook,
    /// Keys scroll the selected file's diff, in the preview pane or full screen.
    Diff {
        full: bool,
    },
    /// Keys move through the sidebar (`gs`). The number is the place picked,
    /// counting Favorites, then Locations.
    Sidebar(usize),
    /// A CSV or TSV file, full screen.
    Table(Box<Table>),
    /// A SQLite database, full screen.
    Db(Box<db::Explorer>),
    /// The right-click menu.
    Menu(Menu),
    /// Where to extract an archive (`X`), or whether to stop.
    Extract(extract::Prompt),
    /// Finding files or text anywhere in the project, over the browser.
    Find,
    /// The settings screen (`g,`).
    Settings(Box<settings::Screen>),
}

pub struct Visual {
    anchor: PathBuf,
    /// Marks from before, put back if visual mode is cancelled.
    saved: HashSet<PathBuf>,
}

pub struct Rename {
    pub path: PathBuf,
    pub text: Vec<char>,
    pub cursor: usize,
}

/// Where renaming starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameAt {
    /// Cursor before the extension, like Finder.
    Extension,
    Start,
    End,
    /// The name is cleared and the extension kept (vim's `cw`).
    NewStem,
    /// Everything is cleared (`cc`).
    NewName,
}

/// Where `zt`, `zz` and `zb` put the selection, and where `H`, `M` and `L` jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Top,
    Middle,
    Bottom,
}

pub struct Status {
    pub text: String,
    pub error: bool,
    /// It reports something `u` undoes, so the footer offers that.
    pub undo: bool,
}

pub struct Clip {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

/// Something clickable, recorded while drawing.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    /// An item of the current folder, by index into `visible`.
    Item(usize),
    /// A folder to go to (sidebar, path bar).
    Go(PathBuf),
    /// An item in another folder (Miller columns): go there and select it.
    Reveal(PathBuf),
    Back,
    Forward,
    View(View),
    Filter,
    Sort(SortKey),
    /// A text preview: the wheel scrolls it.
    Text,
    /// A diff in the preview pane: the wheel scrolls it, a click focuses it.
    Diff,
    /// A key hint: a click presses the key.
    Key(KeyCode),
    /// A hint for a key the config can change: a click does what it does.
    Act(keymap::Action),
    /// A row of the settings screen, and the key in it, if one was clicked.
    Setting(usize, Option<usize>),
    /// An entry of the right-click menu.
    Menu(usize),
    /// Empty space in the files: a right click opens the folder's menu.
    Background,
    /// A tab in the tab bar, and its close mark.
    Tab(usize),
    CloseTab(usize),
    /// A result in the finder, by index.
    Found(usize),
    /// Something in Storage, or the place itself.
    Storage(storage::Hit),
}

/// What the background check in `App::tick` found.
pub struct Check {
    cwd: PathBuf,
    free: Option<u64>,
    mtime: Option<SystemTime>,
    /// The nearest folder that still exists, when `cwd` is gone.
    gone: Option<PathBuf>,
    /// The selected file changed on disk.
    edited: bool,
    /// The repository's stamp, and its root.
    stamp: Option<(Stamp, PathBuf)>,
}

/// How long to hold the old frame while a folder loads, so fast folders
/// appear without a "Loading" flash.
const DEFER: Duration = Duration::from_millis(60);

/// Selection changes closer together than this are a held key or a fast
/// scroll. Previews wait until it stops for this long: a big picture costs
/// the terminal far more to decode than the list costs to draw, and while it
/// is busy the list stops moving.
const SETTLE: Duration = Duration::from_millis(120);

/// What a y/n prompt waits to do.
pub enum Confirm {
    /// Move these to the Trash.
    Trash(Vec<PathBuf>),
    /// Delete these, in the Trash already, for good.
    Delete(Vec<PathBuf>),
    /// Empty the Trash: what was in it when asked, and its size once measured.
    Empty {
        items: Vec<PathBuf>,
        bytes: Option<u64>,
    },
}

pub struct App {
    pub cwd: PathBuf,
    pub list: Rc<Listing>,
    /// Indices into `list.entries` that pass the hidden and name filters.
    pub visible: Vec<usize>,
    /// Index into `visible`.
    pub sel: usize,
    /// First visible row of the current view.
    pub scroll: usize,
    /// Scroll so the selection is visible on the next draw.
    pub follow: bool,
    pub view: View,
    pub sort: Sort,
    pub hidden: bool,
    /// Show the values in `.env` files, which are hidden at first.
    pub reveal: bool,
    pub filter: String,
    /// The last filter typed, for `n` and `N`.
    pub search: String,
    /// The letter of the last `f` jump, for `;` and `,`.
    pub find: Option<char>,
    /// A vim command typed so far.
    pub keys: Pending,
    pub mode: Mode,
    pub marks: HashSet<PathBuf>,
    pub clip: Option<Clip>,
    pub back: Vec<Loc>,
    pub fwd: Vec<Loc>,
    /// Storage shows in place of the folder, which stays loaded underneath.
    pub on_storage: bool,
    /// What fills the disk, shared by every tab.
    pub storage: Storage,
    /// Last selected name per folder, restored on return.
    pub(super) memory: HashMap<PathBuf, String>,
    /// Name to select once the current folder (re)loads.
    pending: Option<String>,
    pub dirs: HashMap<PathBuf, Rc<Listing>>,
    loading: HashSet<PathBuf>,
    /// Folders the last draw needed but did not have.
    pub want_dirs: Vec<PathBuf>,
    pub error: Option<String>,
    pub status: Option<Status>,
    /// Lines of the `?` list scrolled off the top.
    pub help_top: usize,
    pub preview: bool,
    /// The file whose text preview the wheel scrolled, and how many lines.
    text_top: (PathBuf, usize),
    /// Mouse capture. Off, the terminal selects text itself.
    pub mouse: bool,
    pub sidebar: bool,
    pub favorites: Vec<Place>,
    /// Folders visited lately that are not favorites or locations.
    pub recent: Vec<Place>,
    pub locations: Vec<Place>,
    pub free: Option<u64>,
    pub hits: Vec<(Rect, Hit)>,
    /// Icon grid columns and items per page, from the last draw.
    pub grid_cols: usize,
    pub page: usize,
    /// Escapes for the terminal itself (clipboard), written before the next frame.
    pub osc: Vec<u8>,
    /// Hold drawing until this instant while the current folder loads.
    pub defer: Option<Instant>,
    /// A program to give the terminal to before the next frame.
    pub handoff: Option<Handoff>,
    /// When the selection last moved.
    moved: Option<Instant>,
    /// Previews wait until this instant, while the selection moves fast.
    pub settle: Option<Instant>,
    /// A `tick` check is running.
    checking: bool,
    pub git: Git,
    /// Archives gone inside, and the one unpacking.
    pub arc: Archives,
    /// File operations of this session, for undo and redo.
    pub journal: Journal,
    /// Folder sizes, measured in the background.
    pub sizes: Sizes,
    /// The home Trash: deleting inside it is for good.
    pub trash: Option<PathBuf>,
    /// Copies, moves and moves to the Trash, running or just finished.
    pub tasks: Tasks,
    pub finder: Finder,
    pub quit: bool,
    /// Quit with `Q`: the folder is not written for `--cwd-file`, so the
    /// shell stays where it was.
    pub stay_put: bool,
    pub tabs: Tabs,
    pub keymap: Keymap,
    /// The settings in the config file, which the browser starts with.
    pub prefs: Prefs,
    pub config: config::File,
    pub icons: Icons,
    tx: Sender<Msg>,
}

impl App {
    pub fn new(
        start: PathBuf,
        select: Option<String>,
        sort: Sort,
        hidden: bool,
        tx: Sender<Msg>,
    ) -> App {
        let canon = |mut p: Place| {
            p.path = std::fs::canonicalize(&p.path).unwrap_or(p.path);
            p
        };
        let favorites: Vec<Place> = places::favorites().into_iter().map(canon).collect();
        let mut locations: Vec<Place> = places::locations().into_iter().map(canon).collect();
        locations.push(Place {
            name: storage::NAME.into(),
            path: PathBuf::new(),
            kind: PlaceKind::Storage,
        });
        let recent = places::recent(|dir| {
            favorites
                .iter()
                .chain(&locations)
                .any(|place| place.path == dir)
        });
        let mut app = App {
            cwd: PathBuf::new(),
            list: Rc::new(Listing::empty(sort)),
            visible: Vec::new(),
            sel: 0,
            scroll: 0,
            follow: true,
            view: View::Icons,
            sort,
            hidden,
            reveal: false,
            filter: String::new(),
            search: String::new(),
            find: None,
            keys: Pending::default(),
            mode: Mode::Normal,
            marks: HashSet::new(),
            clip: None,
            back: Vec::new(),
            fwd: Vec::new(),
            on_storage: false,
            storage: Storage::default(),
            memory: HashMap::new(),
            pending: None,
            dirs: HashMap::new(),
            loading: HashSet::new(),
            want_dirs: Vec::new(),
            error: None,
            status: None,
            help_top: 0,
            preview: true,
            text_top: (PathBuf::new(), 0),
            mouse: true,
            sidebar: true,
            favorites,
            recent,
            locations,
            free: None,
            hits: Vec::new(),
            grid_cols: 1,
            page: 1,
            osc: Vec::new(),
            defer: None,
            handoff: None,
            moved: None,
            settle: None,
            checking: false,
            git: Git::new(tx.clone()),
            arc: Archives::new(tx.clone()),
            journal: Journal::default(),
            sizes: Sizes::new(&tx),
            // Resolved like `cwd`, so one can be found inside the other.
            trash: places::trash_dir().map(|t| std::fs::canonicalize(&t).unwrap_or(t)),
            tasks: Tasks::default(),
            finder: Finder::new(tx.clone()),
            quit: false,
            stay_put: false,
            tabs: Tabs::default(),
            keymap: Keymap::default(),
            prefs: Prefs::default(),
            config: config::File::default(),
            icons: Icons::Emoji,
            tx,
        };
        if let Some(name) = select {
            app.memory.insert(start.clone(), name);
        }
        app.enter(start);
        app
    }

    /// The sidebar's places in the order it shows them.
    pub fn places(&self) -> impl Iterator<Item = &Place> {
        self.favorites
            .iter()
            .chain(&self.recent)
            .chain(&self.locations)
    }

    pub fn current(&self) -> Option<&Entry> {
        self.visible.get(self.sel).map(|&i| &self.list.entries[i])
    }

    pub fn entry(&self, visible_index: usize) -> Option<&Entry> {
        self.visible
            .get(visible_index)
            .map(|&i| &self.list.entries[i])
    }

    pub fn is_loading(&self) -> bool {
        self.loading.contains(&self.cwd)
    }

    /// Marked items in display order, or the selection when nothing is marked.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.marks.is_empty() {
            return self.current().map(|e| e.path.clone()).into_iter().collect();
        }
        self.visible
            .iter()
            .map(|&i| &self.list.entries[i].path)
            .filter(|p| self.marks.contains(*p))
            .cloned()
            .collect()
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: false,
            undo: false,
        });
    }

    pub fn fail(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: true,
            undo: false,
        });
    }

    /// Says what was just done, which the last step in the journal undoes.
    pub fn did(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: false,
            undo: true,
        });
    }

    // Selection

    pub fn select(&mut self, i: usize) {
        let i = i.min(self.visible.len().saturating_sub(1));
        if i != self.sel {
            let now = Instant::now();
            if self.moved.is_some_and(|at| now - at < SETTLE) {
                self.settle = Some(now + SETTLE);
            }
            self.moved = Some(now);
        }
        self.sel = i;
        self.follow = true;
    }

    /// Selects the item under the pointer. It is on screen already, so the
    /// view stays put and a double click lands on the same item.
    pub fn pick(&mut self, i: usize) {
        self.select(i);
        self.follow = false;
    }

    pub fn move_by(&mut self, delta: isize) {
        let last = self.visible.len().saturating_sub(1) as isize;
        self.select((self.sel as isize + delta).clamp(0, last.max(0)) as usize);
    }

    pub fn scroll_by(&mut self, rows: isize) {
        self.scroll = (self.scroll as isize + rows).max(0) as usize;
        self.follow = false;
    }

    pub fn toggle_mark(&mut self) {
        let Some(path) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        if !self.marks.remove(&path) {
            self.marks.insert(path);
        }
        self.move_by(1);
    }

    /// Paths from visible item `a` to `b`, both included, in display order.
    pub fn span(&self, a: usize, b: usize) -> Vec<PathBuf> {
        let Some(last) = self.visible.len().checked_sub(1) else {
            return Vec::new();
        };
        let (lo, hi) = (a.min(b).min(last), a.max(b).min(last));
        self.visible[lo..=hi]
            .iter()
            .map(|&i| self.list.entries[i].path.clone())
            .collect()
    }

    /// Items per row: the icon grid's columns, one in every other view.
    pub fn cols(&self) -> usize {
        if self.view == View::Icons {
            self.grid_cols.max(1)
        } else {
            1
        }
    }

    /// Rows on screen, from the last draw.
    pub fn rows_shown(&self) -> usize {
        (self.page / self.cols()).max(1)
    }

    /// The first row on screen. The gallery has no scroll: it keeps the
    /// selection in the middle.
    pub fn top_row(&self) -> usize {
        if self.view == View::Gallery {
            let n = self.visible.len();
            return self
                .sel
                .saturating_sub(self.page / 2)
                .min(n.saturating_sub(self.page));
        }
        self.scroll
    }

    /// Scrolls so the selection sits at the top, middle or bottom (`zt`,
    /// `zz`, `zb`).
    pub fn align(&mut self, at: Align) {
        let (row, rows) = (self.sel / self.cols(), self.rows_shown());
        self.scroll = match at {
            Align::Top => row,
            Align::Middle => row.saturating_sub((rows - 1) / 2),
            Align::Bottom => (row + 1).saturating_sub(rows),
        };
        self.follow = false;
    }

    // Visual mode

    pub fn start_visual(&mut self) {
        let Some(anchor) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        let saved = self.marks.clone();
        self.mode = Mode::Visual(Visual { anchor, saved });
        self.update_visual();
    }

    /// Marks the range again after the selection moved.
    pub fn update_visual(&mut self) {
        let Mode::Visual(v) = &self.mode else { return };
        // The anchor is found by path, so a reload cannot shift it.
        let anchor = self
            .visible
            .iter()
            .position(|&i| self.list.entries[i].path == v.anchor)
            .unwrap_or(self.sel);
        let mut marks = v.saved.clone();
        marks.extend(self.span(anchor, self.sel));
        self.marks = marks;
    }

    /// `o`: the selection jumps to the other end of the range.
    pub fn swap_visual(&mut self) {
        let Some(here) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        let Mode::Visual(v) = &mut self.mode else {
            return;
        };
        let anchor = std::mem::replace(&mut v.anchor, here);
        if let Some(i) = self
            .visible
            .iter()
            .position(|&i| self.list.entries[i].path == anchor)
        {
            self.select(i);
        }
    }

    /// Leaves visual mode. Cancelling puts the old marks back; otherwise the
    /// range was acted on and nothing stays marked, as in vim.
    pub fn end_visual(&mut self, cancel: bool) {
        if let Mode::Visual(v) = std::mem::replace(&mut self.mode, Mode::Normal) {
            self.marks = if cancel { v.saved } else { HashSet::new() };
        }
    }

    // Navigation

    /// Where this tab is now.
    pub fn here(&self) -> Loc {
        if self.on_storage {
            Loc::Storage
        } else {
            Loc::Dir(self.cwd.clone())
        }
    }

    pub fn go(&mut self, path: PathBuf) {
        if path == self.cwd && !self.on_storage {
            return;
        }
        self.back.push(self.here());
        self.fwd.clear();
        self.arrive(Loc::Dir(path));
    }

    /// Shows Storage in place of the folder.
    pub fn show_storage(&mut self) {
        if self.on_storage {
            return;
        }
        self.back.push(self.here());
        self.fwd.clear();
        self.arrive(Loc::Storage);
    }

    /// Goes to a sidebar place.
    pub fn visit(&mut self, place: &Place) {
        match place.kind {
            PlaceKind::Storage => self.show_storage(),
            _ => self.go(place.path.clone()),
        }
    }

    /// Whether this tab is at a sidebar place.
    pub fn is_here(&self, place: &Place) -> bool {
        match place.kind {
            PlaceKind::Storage => self.on_storage,
            _ => !self.on_storage && place.path == self.cwd,
        }
    }

    fn arrive(&mut self, loc: Loc) {
        self.mode = Mode::Normal;
        match loc {
            Loc::Storage => {
                self.on_storage = true;
                self.storage.open();
            }
            // The folder left for Storage is as it was: same filter, marks
            // and selection.
            Loc::Dir(path) if path == self.cwd => self.on_storage = false,
            Loc::Dir(path) => {
                self.on_storage = false;
                self.enter(path);
            }
        }
    }

    /// Goes to the folder holding `path` and selects it.
    pub fn reveal(&mut self, path: &Path) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let name = name.to_string_lossy().into_owned();
        if dir == self.cwd {
            if self.on_storage {
                self.go(dir.to_path_buf());
            }
            if let Some(i) = self.position(&name) {
                self.select(i);
            }
            return;
        }
        self.memory.insert(dir.to_path_buf(), name);
        self.go(dir.to_path_buf());
    }

    pub fn parent(&mut self) {
        // Above an archive's top level is the folder holding it.
        let Some((parent, name)) = self.arc.up(&self.cwd) else {
            return;
        };
        self.memory.insert(parent.clone(), name);
        self.go(parent);
    }

    pub fn go_back(&mut self) {
        if let Some(loc) = self.back.pop() {
            self.fwd.push(self.here());
            self.arrive(loc);
        }
    }

    pub fn go_forward(&mut self) {
        if let Some(loc) = self.fwd.pop() {
            self.back.push(self.here());
            self.arrive(loc);
        }
    }

    pub fn home(&mut self) {
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            self.go(std::fs::canonicalize(&home).unwrap_or(home));
        }
    }

    /// `:cd`: a folder relative to this one, `~` for home, `-` for back.
    pub fn cd(&mut self, arg: &str) {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let path = match (arg, &home) {
            ("", _) => return self.home(),
            ("-", _) => return self.go_back(),
            ("~", Some(home)) => home.clone(),
            (arg, Some(home)) if arg.starts_with("~/") => home.join(&arg[2..]),
            (arg, _) => self.cwd.join(arg),
        };
        match std::fs::canonicalize(&path) {
            Ok(dir) if dir.is_dir() => self.go(dir),
            _ => self.fail(format!("No such folder: {arg}")),
        }
    }

    pub(super) fn enter(&mut self, path: PathBuf) {
        if let Some(name) = self.current().map(|e| e.name.clone()) {
            self.memory.insert(self.cwd.clone(), name);
        }
        let place = self
            .favorites
            .iter()
            .chain(&self.locations)
            .any(|p| p.path == path);
        if !place && !self.arc.inside(&path) {
            places::visit(&mut self.recent, &path);
        }
        self.cwd = path;
        self.sizes.leave();
        self.filter.clear();
        self.marks.clear();
        self.mode = Mode::Normal;
        self.error = None;
        self.scroll = 0;
        self.follow = true;
        self.pending = self.memory.get(&self.cwd).cloned();
        self.git.enter(&self.cwd);
        // Free space follows from the next check, off this thread.
        self.tick();
        match self.dirs.get(&self.cwd).cloned() {
            Some(list) => {
                let fresh = modified(&self.cwd) == list.mtime;
                self.set_list(list);
                if !fresh {
                    self.load(self.cwd.clone());
                }
            }
            None => {
                // Keep `pending` for when the real listing arrives.
                self.list = Rc::new(Listing::empty(self.sort));
                self.visible.clear();
                self.sel = 0;
                self.load(self.cwd.clone());
                self.defer = Some(Instant::now() + DEFER);
            }
        }
    }

    pub fn load(&mut self, path: PathBuf) {
        if self.loading.insert(path.clone()) {
            work::load_dir(&self.tx, path, self.sort);
        }
    }

    /// A listing for another folder (Miller columns), loading it if needed.
    pub fn dir(&mut self, path: &Path) -> Option<Rc<Listing>> {
        match self.dirs.get(path) {
            Some(list) => Some(list.clone()),
            None => {
                if !self.loading.contains(path) {
                    self.want_dirs.push(path.to_path_buf());
                }
                None
            }
        }
    }

    pub fn on_dir(&mut self, path: PathBuf, result: Result<Listing, String>) {
        self.loading.remove(&path);
        let here = path == self.cwd;
        match result {
            Ok(mut listing) => {
                // The worker sorts folders by their own size, not their total.
                if !same_sort(listing.sort, self.sort) || self.sort.key == SortKey::Size {
                    self.sizes.sort(&mut listing.entries, self.sort);
                    listing.sort = self.sort;
                }
                let list = Rc::new(listing);
                if self.dirs.len() > 64 {
                    self.dirs.clear();
                }
                let reload = self.dirs.insert(path, list.clone()).is_some();
                if here && reload {
                    // Files changed, so the git status and sizes may have too.
                    self.git.refresh(true);
                    self.sizes.changed(&self.cwd);
                }
                if here {
                    self.error = None;
                    self.set_list(list);
                }
            }
            Err(err) if here => {
                self.error = Some(err);
                self.set_list(Rc::new(Listing::empty(self.sort)));
            }
            Err(_) => {}
        }
        if here {
            self.defer = None;
        }
    }

    /// Replaces the current listing, keeping the selection on the same name.
    fn set_list(&mut self, list: Rc<Listing>) {
        let keep = self
            .pending
            .take()
            .or_else(|| self.current().map(|e| e.name.clone()));
        self.list = list;
        self.rebuild();
        let at = keep.and_then(|name| self.position(&name));
        self.select(at.unwrap_or(self.sel));
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.visible
            .iter()
            .position(|&i| self.list.entries[i].name == name)
    }

    fn rebuild(&mut self) {
        self.visible = visible(&self.list.entries, self.hidden, &self.filter);
    }

    /// Once a second: looks on a background thread for changes to the
    /// folder, the selected file and the repository, and for free space. A
    /// slow or stuck disk then never stops the browser; at most one check
    /// runs at a time.
    pub fn tick(&mut self) {
        if self.checking {
            return;
        }
        self.checking = true;
        let cwd = self.cwd.clone();
        let file = self
            .current()
            .filter(|e| !e.is_dir)
            .map(|e| (e.path.clone(), e.modified, e.size));
        let repo = self.git.repo().cloned();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // A file edited in place leaves its folder's date alone, so the
            // selected one is checked too: its preview and diff should follow.
            let edited = file.is_some_and(|(path, modified, size)| {
                std::fs::metadata(path)
                    .is_ok_and(|m| m.modified().ok() != modified || m.len() != size)
            });
            let gone = (!cwd.is_dir()).then(|| {
                let mut dir = cwd.clone();
                while !dir.is_dir() && dir.pop() {}
                dir
            });
            let check = Check {
                free: places::free_space(&cwd),
                mtime: modified(&cwd),
                stamp: repo.map(|r| (r.stamp(), r.root)),
                cwd,
                gone,
                edited,
            };
            let _ = tx.send(Msg::Checked(check));
        });
    }

    /// Acts on what `tick` found. True when the screen changed.
    pub fn on_check(&mut self, check: Check) -> bool {
        self.checking = false;
        if check.cwd != self.cwd {
            // Moved on since; the next tick looks at the new folder.
            return false;
        }
        let changed = check.free != self.free;
        self.free = check.free;
        if self.is_loading() || self.error.is_some() {
            return changed;
        }
        if let Some(mut dir) = check.gone {
            if self.arc.inside(&self.cwd) {
                dir = self.arc.outside(&self.cwd);
            }
            self.enter(dir);
            return true;
        }
        if check.edited || check.mtime != self.list.mtime {
            self.load(self.cwd.clone());
        }
        if let Some((stamp, root)) = check.stamp {
            self.git.on_stamp(&root, stamp);
        }
        changed
    }

    // View options

    pub fn set_filter(&mut self, text: String) {
        let keep = self.current().map(|e| e.name.clone());
        if !text.is_empty() {
            self.search.clone_from(&text);
        }
        let needle = text.to_lowercase();
        // Typing more of the same text can only drop items, so the items
        // already shown are all there is to check.
        let narrows = needle.contains(&self.filter.to_lowercase());
        self.filter = text;
        if narrows {
            let entries = &self.list.entries;
            self.visible
                .retain(|&i| contains_ignore_case(&entries[i].name, &needle));
        } else {
            self.rebuild();
        }
        let at = keep.and_then(|name| self.position(&name));
        self.select(at.unwrap_or(0));
    }

    /// Shows or hides the values in `.env` files.
    pub fn toggle_values(&mut self) {
        self.reveal = !self.reveal;
        self.say(if self.reveal {
            "Showing .env values"
        } else {
            "Hiding .env values"
        });
    }

    pub fn toggle_mouse(&mut self) {
        self.mouse = !self.mouse;
        self.say(if self.mouse { "Mouse on" } else { "Mouse off" });
    }

    /// Notes the file a preview shows, so that coming back to a file shows
    /// its top again.
    pub fn previewing(&mut self, path: &Path) {
        if self.text_top.0 != path {
            self.text_top = (path.to_path_buf(), 0);
        }
    }

    /// How many lines the text preview of `path` is scrolled.
    pub fn text_top(&self, path: &Path) -> usize {
        if self.text_top.0 == path {
            self.text_top.1
        } else {
            0
        }
    }

    pub fn set_text_top(&mut self, path: &Path, top: usize) {
        if self.text_top(path) != top {
            self.text_top = (path.to_path_buf(), top);
        }
    }

    /// Scrolls the selected file's text preview. Drawing keeps it in range.
    pub fn scroll_text(&mut self, by: isize) {
        if let Some(path) = self.current().map(|e| e.path.clone()) {
            let top = self.text_top(&path).saturating_add_signed(by);
            self.set_text_top(&path, top);
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.hidden = !self.hidden;
        let keep = self.current().map(|e| e.name.clone());
        self.rebuild();
        let at = keep.and_then(|name| self.position(&name));
        self.select(at.unwrap_or(self.sel));
        self.say(if self.hidden {
            "Showing hidden files"
        } else {
            "Hiding hidden files"
        });
    }

    pub fn cycle_sort(&mut self) {
        self.sort.key = match self.sort.key {
            SortKey::Name => SortKey::Kind,
            SortKey::Kind => SortKey::Date,
            SortKey::Date => SortKey::Size,
            SortKey::Size => SortKey::Name,
        };
        self.sort.reverse = false;
        self.resort();
    }

    pub fn reverse_sort(&mut self) {
        self.sort.reverse = !self.sort.reverse;
        self.resort();
    }

    pub fn sort_by(&mut self, key: SortKey) {
        if self.sort.key == key {
            self.sort.reverse = !self.sort.reverse;
        } else {
            self.sort.key = key;
            self.sort.reverse = false;
        }
        self.resort();
    }

    pub(super) fn resort(&mut self) {
        // Name the selection before the list is taken apart, so it survives.
        self.pending = self
            .pending
            .take()
            .or_else(|| self.current().map(|e| e.name.clone()));
        // Other folders are re-read sorted the new way when shown again.
        self.dirs.clear();
        let mut list = std::mem::replace(&mut self.list, Rc::new(Listing::empty(self.sort)));
        self.visible.clear();
        // Nothing else holds the list now, so it is sorted in place.
        match Rc::get_mut(&mut list) {
            Some(own) => {
                self.sizes.sort(&mut own.entries, self.sort);
                own.sort = self.sort;
            }
            None => {
                let mut entries = list.entries.clone();
                self.sizes.sort(&mut entries, self.sort);
                list = Rc::new(Listing {
                    entries,
                    mtime: list.mtime,
                    sort: self.sort,
                });
            }
        }
        self.dirs.insert(self.cwd.clone(), list.clone());
        self.set_list(list);
        self.say(format!("Sorted by {}", sort_label(self.sort)));
    }

    // Actions

    /// Opens a folder in place, documents in Leaf, anything else (apps too)
    /// with its default app.
    pub fn open(&mut self) {
        let Some(e) = self.current() else { return };
        let (path, name) = (e.path.clone(), e.name.clone());
        if e.is_dir && !name.ends_with(".app") {
            self.go(path);
            return;
        }
        if !e.is_dir && archive::kind(&name).is_some() {
            self.open_archive(path);
            return;
        }
        if table::is_table(&name) && !e.is_dir && e.size <= table::MAX_BYTES {
            match Table::open(&path) {
                Ok(t) => self.mode = Mode::Table(Box::new(t)),
                Err(err) => self.fail(format!("Could not open “{name}”: {err}")),
            }
            return;
        }
        if db::maybe(e) && db::is_sqlite(&path) {
            self.mode = Mode::Db(Box::new(db::Explorer::open(path, self.tx.clone())));
            return;
        }
        if leaf::reads(e)
            && let Some(leaf) = leaf::command()
        {
            self.handoff = Some(Handoff::Leaf { leaf, path });
            return;
        }
        if doc::is_text(e)
            && let Some(editor) = editor::command()
        {
            self.handoff = Some(Handoff::Edit {
                editor,
                path,
                line: None,
            });
            return;
        }
        self.open_default();
    }

    /// A reply from a database explorer's worker. Returns whether to draw.
    pub fn on_db(&mut self, id: u64, reply: db::Reply) -> bool {
        let Mode::Db(x) = &mut self.mode else {
            return false;
        };
        if x.id != id {
            return false;
        }
        if let table::Outcome::Leave { saved } = x.reply(reply) {
            self.mode = Mode::Normal;
            if saved {
                self.load(self.cwd.clone());
            }
        }
        true
    }

    /// Opens with the default app, even a folder or a document (`gx`).
    pub fn open_default(&mut self) {
        let Some(e) = self.current() else { return };
        let (path, name) = (e.path.clone(), e.name.clone());
        if let Err(err) = fsops::open(&path) {
            self.fail(format!(
                "Could not open “{name}”: {}",
                fsops::describe(&err)
            ));
        }
    }

    pub fn show_in_finder(&mut self) {
        let Some(path) = self.current().map(|e| e.path.clone()) else {
            return;
        };
        if let Err(err) = fsops::reveal(&path) {
            self.fail(format!("Could not reveal: {}", fsops::describe(&err)));
        }
    }

    /// Puts the paths on the system clipboard, one per line (`yp`), or just
    /// the names (`yn`).
    pub fn copy_text(&mut self, paths: &[PathBuf], names: bool) {
        if paths.is_empty() {
            return;
        }
        let text = paths
            .iter()
            .map(|p| match p.file_name() {
                Some(name) if names => name.to_string_lossy(),
                _ => p.to_string_lossy(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.osc.extend_from_slice(&clipboard_osc(&text));
        let what = if names { "name" } else { "path" };
        self.say(match paths.len() {
            1 => format!("Copied {what}"),
            n => format!("Copied {n} {what}s"),
        });
    }

    /// Copies or cuts items, to paste with `p`.
    pub fn set_clip(&mut self, paths: Vec<PathBuf>, cut: bool) {
        if paths.is_empty() || (cut && self.read_only("cut")) {
            return;
        }
        let what = describe_items(&paths);
        self.say(if cut {
            format!("Cut {what}")
        } else {
            format!("Copied {what}")
        });
        self.clip = Some(Clip { paths, cut });
    }

    pub fn paste(&mut self) {
        if self.clip.is_some() && self.read_only("paste") {
            return;
        }
        let Some(clip) = &self.clip else {
            self.say("Nothing to paste");
            return;
        };
        let (paths, cut, dest) = (clip.paths.clone(), clip.cut, self.cwd.clone());
        if cut {
            self.clip = None;
        }
        let verb = if cut { "Moving" } else { "Copying" };
        let title = format!("{verb} {}", describe_items(&paths));
        // No message: the progress line says it, once the paste takes a while.
        self.tasks.start(&self.tx, title, move |report| {
            tasks::paste(&paths, &dest, cut, report)
        });
    }

    /// `D`: asks before moving `paths` to the Trash, or, when they are in
    /// it already, before deleting them for good.
    pub fn ask_trash(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.read_only("move to the Trash") {
            return;
        }
        let in_trash = |p: &PathBuf| {
            self.trash
                .as_ref()
                .is_some_and(|t| p.starts_with(t) && p != t)
        };
        self.mode = Mode::Confirm(if paths.iter().all(in_trash) {
            Confirm::Delete(paths)
        } else {
            Confirm::Trash(paths)
        });
    }

    /// Whether the folder shown is the Trash, or a folder in it.
    pub fn showing_trash(&self) -> bool {
        self.trash.as_ref().is_some_and(|t| self.cwd.starts_with(t))
    }

    /// `E`: asks before emptying the Trash, measuring it meanwhile.
    pub fn ask_empty(&mut self) {
        let Some(trash) = self.trash.clone() else {
            return;
        };
        let items: Vec<PathBuf> = match std::fs::read_dir(&trash) {
            // Finder's own .DS_Store isn't something put in the Trash.
            Ok(entries) => entries
                .flatten()
                .filter(|e| e.file_name() != ".DS_Store")
                .map(|e| e.path())
                .collect(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                return self.fail(format!(
                    "Could not open the Trash: {}",
                    fsops::describe(&err)
                ));
            }
        };
        if items.is_empty() {
            return self.say("The Trash is empty");
        }
        let (tx, measure) = (self.tx.clone(), items.clone());
        std::thread::spawn(move || {
            let bytes = measure.iter().map(|p| clutter::dir_size(p)).sum();
            let _ = tx.send(Msg::TrashSize(bytes));
        });
        self.mode = Mode::Confirm(Confirm::Empty { items, bytes: None });
    }

    pub fn on_trash_size(&mut self, size: u64) -> bool {
        match &mut self.mode {
            Mode::Confirm(Confirm::Empty { bytes, .. }) => {
                *bytes = Some(size);
                true
            }
            _ => false,
        }
    }

    /// y in a confirmation.
    pub fn confirmed(&mut self, confirm: Confirm) {
        let (paths, emptying) = match confirm {
            Confirm::Trash(paths) => return self.trash(paths),
            Confirm::Delete(paths) => (paths, false),
            Confirm::Empty { items, .. } => (items, true),
        };
        let title = if emptying {
            "Emptying the Trash".to_string()
        } else {
            format!("Deleting {}", describe_items(&paths))
        };
        self.mode = Mode::Normal;
        for p in &paths {
            self.marks.remove(p);
        }
        let home = crate::df::home();
        self.tasks.start(&self.tx, title, move |report| {
            tasks::delete(&paths, emptying, &home, report)
        });
    }

    pub fn trash(&mut self, paths: Vec<PathBuf>) {
        let title = format!("Moving {} to the Trash", describe_items(&paths));
        self.mode = Mode::Normal;
        for p in &paths {
            self.marks.remove(p);
        }
        self.tasks
            .start(&self.tx, title, move |report| tasks::trash(&paths, report));
    }

    pub fn on_done(&mut self, done: Done) {
        self.status = Some(Status {
            text: done.text,
            error: done.error,
            undo: matches!(done.journal, Some(Note::Did(_))),
        });
        if done.select.is_some() {
            self.pending = done.select;
        }
        if let Some(note) = done.journal
            && let Some(path) = self.journal.on_note(note)
        {
            // Undo selects what it changed, in whichever folder that is.
            match (path.parent(), path.file_name()) {
                (Some(dir), Some(name)) if dir == self.cwd => {
                    self.pending = Some(name.to_string_lossy().into_owned());
                }
                // Storage stays: undoing there puts back what it cleared.
                _ if self.on_storage => {}
                _ => self.reveal(&path),
            }
        }
        self.load(self.cwd.clone());
    }

    /// `u` and `Ctrl-r`.
    pub fn undo(&mut self, redo: bool) {
        match self.journal.take(redo) {
            Ok(step) => work::run_op(&self.tx, move || undo::run(step, redo)),
            Err(why) => self.say(why),
        }
    }

    /// `R`: the names of `items` in the editor. Saving the list renames them.
    pub fn start_bulk_rename(&mut self, items: Vec<PathBuf>) {
        if items.is_empty() || self.read_only("rename") {
            return;
        }
        let Some(editor) = editor::command() else {
            self.fail("No editor found. Set LSD_EDITOR or EDITOR");
            return;
        };
        match rename::write_list(&items) {
            Ok(list) => {
                self.handoff = Some(Handoff::Rename {
                    editor,
                    list,
                    items,
                })
            }
            Err(why) => self.fail(format!("Can't rename these: {why}")),
        }
    }

    /// Back from the editor: checks the list and renames, or says why not.
    pub fn finish_bulk_rename(
        &mut self,
        list: &Path,
        items: Vec<PathBuf>,
        edited: Result<(), String>,
    ) {
        let text = edited.and_then(|()| std::fs::read(list).map_err(|e| fsops::describe(&e)));
        let _ = std::fs::remove_file(list);
        let pairs = match text.and_then(|text| rename::plan(&items, &text)) {
            Ok(pairs) => pairs,
            Err(why) => return self.fail(format!("Did not rename: {why}")),
        };
        if pairs.is_empty() {
            return self.say("No names changed");
        }
        self.marks.clear();
        // The selection follows its item to the new name.
        let select = self
            .current()
            .and_then(|e| pairs.iter().find(|(old, _)| *old == e.path))
            .map(|(_, new)| rename::name(new));
        work::run_op(&self.tx, move || {
            if let Err(err) = rename::apply(&pairs) {
                return Done {
                    text: format!("Did not rename: {}", fsops::describe(&err)),
                    error: true,
                    select: None,
                    journal: None,
                };
            }
            let olds: Vec<_> = pairs.iter().map(|(old, _)| old.clone()).collect();
            let text = match pairs.as_slice() {
                [(old, new)] => {
                    format!("Renamed “{}” to “{}”", rename::name(old), rename::name(new))
                }
                many => format!("Renamed {} items", many.len()),
            };
            Done {
                text,
                error: false,
                select,
                journal: Some(Note::Did(Step {
                    label: format!("rename of {}", describe_items(&olds)),
                    action: Action::Move(pairs.into_iter().map(|(old, new)| (new, old)).collect()),
                })),
            }
        });
    }

    pub fn start_rename(&mut self, at: RenameAt) {
        if self.read_only("rename") {
            return;
        }
        let Some(e) = self.current() else { return };
        let mut text: Vec<char> = e.name.chars().collect();
        // Folders and dotfiles have no extension.
        let stem = match e.name.rfind('.') {
            Some(dot) if dot > 0 && !e.is_dir => e.name[..dot].chars().count(),
            _ => text.len(),
        };
        let cursor = match at {
            RenameAt::Extension => stem,
            RenameAt::Start => 0,
            RenameAt::End => text.len(),
            RenameAt::NewStem => {
                text.drain(..stem);
                0
            }
            RenameAt::NewName => {
                text.clear();
                0
            }
        };
        self.mode = Mode::Rename(Rename {
            path: e.path.clone(),
            text,
            cursor,
        });
    }

    pub fn commit_rename(&mut self) {
        let Mode::Rename(r) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        let name: String = r.text.iter().collect();
        let name = name.trim();
        let unchanged = r.path.file_name().is_some_and(|n| n == name);
        if name.is_empty() || unchanged {
            return;
        }
        match fsops::rename(&r.path, name) {
            Ok(new) => {
                self.journal.record(Step {
                    label: format!(
                        "rename of {}",
                        describe_items(std::slice::from_ref(&r.path))
                    ),
                    action: Action::Move(vec![(new.clone(), r.path.clone())]),
                });
                self.upsert(Some(&r.path), &new);
                self.did(format!("Renamed to “{name}”"));
            }
            Err(err) => self.fail(format!("Could not rename: {}", fsops::describe(&err))),
        }
    }

    pub fn new_folder(&mut self) {
        if self.read_only("make folders") {
            return;
        }
        match fsops::new_folder(&self.cwd) {
            Ok(path) => {
                self.journal.record(Step {
                    label: format!("new folder {}", describe_items(std::slice::from_ref(&path))),
                    action: Action::RemoveFolder(path.clone()),
                });
                if !self.filter.is_empty() {
                    self.set_filter(String::new());
                }
                self.upsert(None, &path);
                self.start_rename(RenameAt::Extension);
            }
            Err(err) => self.fail(format!(
                "Could not make a folder: {}",
                fsops::describe(&err)
            )),
        }
    }

    /// Shows a renamed or new item right away instead of waiting for the reload.
    fn upsert(&mut self, old: Option<&Path>, new: &Path) {
        let mut entries = self.list.entries.clone();
        entries.retain(|e| Some(e.path.as_path()) != old && e.path != new);
        if let Ok(e) = Entry::from_path(new) {
            entries.push(e);
        }
        self.sizes.sort(&mut entries, self.sort);
        self.pending = new.file_name().map(|n| n.to_string_lossy().into_owned());
        let list = Rc::new(Listing {
            entries,
            mtime: self.list.mtime,
            sort: self.sort,
        });
        self.dirs.insert(self.cwd.clone(), list.clone());
        self.set_list(list);
    }
}

/// Indices of entries that pass the hidden and name filters. The name filter
/// is a case-insensitive substring match.
pub fn visible(entries: &[Entry], hidden: bool, filter: &str) -> Vec<usize> {
    let needle = filter.to_lowercase();
    entries
        .iter()
        .enumerate()
        .filter(|(_, e)| hidden || !e.is_hidden())
        .filter(|(_, e)| contains_ignore_case(&e.name, &needle))
        .map(|(i, _)| i)
        .collect()
}

/// `name.to_lowercase().contains(needle)` for a lowercase `needle`, without
/// allocating a lowercase copy of every name when both are plain ASCII.
fn contains_ignore_case(name: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if name.is_ascii() && needle.is_ascii() {
        let (name, needle) = (name.as_bytes(), needle.as_bytes());
        return name
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle));
    }
    name.to_lowercase().contains(needle)
}

/// One step of `rows` rows in a grid of `cols` columns holding `len` items.
pub fn grid_step(sel: usize, rows: isize, cols: usize, len: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let target = sel as isize + rows * cols as isize;
    if target < 0 {
        return None;
    }
    let target = target as usize;
    if target < len {
        return Some(target);
    }
    // Into the short last row, if there is one below us.
    let last_row = (len - 1) / cols;
    (rows > 0 && sel / cols < last_row).then_some(len - 1)
}

/// Rows kept between the selection and the edge of a page this tall.
pub fn margin(page: usize) -> usize {
    (page / 6).min(3)
}

/// Keeps `sel_row` inside a window of `page` rows starting at `scroll`, with
/// a few rows of margin on tall pages so the next rows show before the
/// selection reaches the edge.
pub fn follow(scroll: usize, sel_row: usize, page: usize, total: usize) -> usize {
    let page = page.max(1);
    let margin = margin(page);
    let lo = sel_row.saturating_sub(margin);
    let hi = (sel_row + margin).min(total.saturating_sub(1));
    let mut scroll = scroll.min(total.saturating_sub(page));
    if lo < scroll {
        scroll = lo;
    } else if hi >= scroll + page {
        scroll = hi + 1 - page;
    }
    scroll
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub(super) fn same_sort(a: Sort, b: Sort) -> bool {
    a.key == b.key && a.reverse == b.reverse && a.dirs_first == b.dirs_first
}

pub fn sort_label(sort: Sort) -> &'static str {
    match (sort.key, sort.reverse) {
        (SortKey::Name, false) => "Name, A to Z",
        (SortKey::Name, true) => "Name, Z to A",
        (SortKey::Kind, false) => "Kind, A to Z",
        (SortKey::Kind, true) => "Kind, Z to A",
        (SortKey::Date, false) => "Date Modified, newest first",
        (SortKey::Date, true) => "Date Modified, oldest first",
        (SortKey::Size, false) => "Size, largest first",
        (SortKey::Size, true) => "Size, smallest first",
    }
}

/// “photo.png” or "3 items".
pub(super) fn describe_items(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!(
            "“{}”",
            one.file_name().unwrap_or_default().to_string_lossy()
        ),
        many => format!("{} items", many.len()),
    }
}

/// OSC 52 sets the system clipboard. In tmux it is also wrapped in a
/// passthrough, which works even when tmux's own `set-clipboard` is off.
fn clipboard_osc(text: &str) -> Vec<u8> {
    let seq = format!("\x1b]52;c;{}\x07", B64.encode(text));
    let mut out = seq.clone().into_bytes();
    if std::env::var_os("TMUX").is_some() {
        out.extend_from_slice(b"\x1bPtmux;");
        out.extend_from_slice(seq.replace('\x1b', "\x1b\x1b").as_bytes());
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Entry {
        Entry {
            name: name.into(),
            path: PathBuf::from("/x").join(name),
            is_dir: false,
            is_symlink: false,
            size: 0,
            modified: None,
            created: None,
            mode: 0o644,
        }
    }

    #[test]
    fn filter_skips_hidden_and_matches_any_case() {
        let entries: Vec<Entry> = ["Photo.png", ".hidden-photo", "notes.txt", "PHOTOS"]
            .into_iter()
            .map(entry)
            .collect();
        assert_eq!(visible(&entries, false, ""), [0, 2, 3]);
        assert_eq!(visible(&entries, false, "photo"), [0, 3]);
        assert_eq!(visible(&entries, true, "photo"), [0, 1, 3]);
    }

    #[test]
    fn filter_handles_non_ascii_names() {
        assert!(contains_ignore_case("Ärger.txt", "är"));
        assert!(contains_ignore_case("Photo.png", "oto"));
        assert!(!contains_ignore_case("Photo.png", "x"));
    }

    #[test]
    fn grid_moves_like_finder() {
        // 10 items in rows of 4: the last row holds 8 and 9.
        assert_eq!(grid_step(1, 1, 4, 10), Some(5));
        assert_eq!(grid_step(6, 1, 4, 10), Some(9)); // into the short row
        assert_eq!(grid_step(9, 1, 4, 10), None);
        assert_eq!(grid_step(2, -1, 4, 10), None);
        assert_eq!(grid_step(9, -1, 4, 10), Some(5));
    }

    #[test]
    fn follow_keeps_selection_in_view() {
        assert_eq!(follow(0, 3, 5, 20), 0);
        assert_eq!(follow(0, 7, 5, 20), 3);
        assert_eq!(follow(10, 4, 5, 20), 4);
        // Clamped when the list shrank.
        assert_eq!(follow(18, 2, 5, 6), 1);
        // Tall pages keep three rows between the selection and the edge.
        assert_eq!(follow(0, 15, 18, 40), 1);
        assert_eq!(follow(10, 12, 18, 40), 9);
        assert_eq!(follow(22, 39, 18, 40), 22);
    }

    /// Waits for the result of a file operation.
    fn next_done(rx: &std::sync::mpsc::Receiver<Msg>) -> Done {
        loop {
            if let Msg::Done(done) = rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                return done;
            }
        }
    }

    #[test]
    fn bulk_rename_then_undo_and_redo() {
        let tmp = crate::fsops::tests::TempDir::new();
        let dir = std::fs::canonicalize(tmp.path()).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = App::new(dir.clone(), None, Sort::default(), false, tx);
        let items: Vec<_> = ["a", "b", "c"].map(|n| dir.join(n)).into();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();

        // The editor swapped a and b, and left c alone.
        let list = rename::write_list(&items).unwrap();
        std::fs::write(&list, "b\na\nc\n").unwrap();
        app.finish_bulk_rename(&list, items.clone(), Ok(()));
        assert!(!list.exists(), "the list is removed");
        let done = next_done(&rx);
        assert_eq!(done.text, "Renamed 2 items");
        app.on_done(done);
        assert_eq!(
            (read("a"), read("b"), read("c")),
            ("b".into(), "a".into(), "c".into())
        );

        app.undo(false);
        let done = next_done(&rx);
        assert_eq!(done.text, "Undid rename of 2 items");
        app.on_done(done);
        assert_eq!((read("a"), read("b")), ("a".into(), "b".into()));

        app.undo(true);
        let done = next_done(&rx);
        assert_eq!(done.text, "Redid rename of 2 items");
        app.on_done(done);
        assert_eq!((read("a"), read("b")), ("b".into(), "a".into()));

        // A list that doesn't fit renames nothing.
        let list = rename::write_list(&items).unwrap();
        std::fs::write(&list, "x\nx\nc\n").unwrap();
        app.finish_bulk_rename(&list, items, Ok(()));
        let status = app.status.as_ref().unwrap();
        assert!(status.error);
        assert_eq!(status.text, "Did not rename: two lines say “x”");
        assert_eq!((read("a"), read("b")), ("b".into(), "a".into()));
    }

    #[test]
    fn history_goes_back_and_forward() {
        let dir = std::env::temp_dir().join(format!("lsd-tui-history-{}", std::process::id()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(dir.clone(), None, Sort::default(), false, tx);
        app.go(a.clone());
        app.go(b.clone());
        app.go_back();
        assert_eq!(app.cwd, a);
        app.go_back();
        assert_eq!(app.cwd, dir);
        app.go_forward();
        assert_eq!(app.cwd, a);
        // Going somewhere new drops the forward history.
        app.go(b.clone());
        assert!(app.fwd.is_empty());
        assert_eq!(app.back, [Loc::Dir(dir.clone()), Loc::Dir(a)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn storage_is_a_place_in_the_history() {
        let dir = std::env::temp_dir().join(format!("lsd-tui-storage-{}", std::process::id()));
        let a = dir.join("a");
        std::fs::create_dir_all(&a).unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(dir.clone(), None, Sort::default(), false, tx);
        app.storage = Storage::scanned();
        app.go(a.clone());
        app.show_storage();
        assert!(app.on_storage);
        assert_eq!(app.cwd, a, "the folder waits behind Storage");

        app.go_back();
        assert!(!app.on_storage);
        assert_eq!(app.cwd, a);
        assert_eq!(app.fwd, [Loc::Storage]);
        app.go_forward();
        assert!(app.on_storage);

        // Going to a folder leaves Storage, and Back returns to it.
        app.go(dir.clone());
        assert!(!app.on_storage);
        assert_eq!(app.cwd, dir);
        app.go_back();
        assert!(app.on_storage);
        assert_eq!(app.back, [Loc::Dir(dir.clone()), Loc::Dir(a)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
