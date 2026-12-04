//! Storage: what fills the disk and what can be cleared, as a place in the
//! sidebar. It shows where the files do, with the sidebar, tabs and footer
//! around it, and Back leaves it. Scanning and clearing are `crate::df`'s;
//! this is how they look in the browser, and the keys.
//!
//! A usage bar sits on top, then four sections: Cleanup (caches, logs and
//! builds that come back on their own), Your files (copies and old
//! screenshots), Apps, and Docker when it is installed. Each lists what can
//! go with the safe things picked, and details for the selected one beside
//! it. `c` clears what is picked after a y/n in the footer.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::app::{self, App, Handoff, Hit as AppHit};
use super::hints;
use super::keymap::Action;
use super::tasks;
use super::theme::Theme;
use super::ui::{centered, fill, keys_at, text, text_right};
use super::views::wrap;
use crate::df::clutter::{self, Item, Pick};
use crate::df::docker::{self, Docker, State};
use crate::df::files::{self, Kind, Search};
use crate::df::uninstall::{self, Removal};
use crate::df::{self, Category, Progress, Volume};
use crate::fmt;

pub const NAME: &str = "Storage";

/// How often the screen follows work in progress.
const BEAT: Duration = Duration::from_millis(200);

const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Cleanup,
    Files,
    Apps,
    Docker,
}

impl Section {
    const ALL: [Section; 4] = [
        Section::Cleanup,
        Section::Files,
        Section::Apps,
        Section::Docker,
    ];

    fn label(self) -> &'static str {
        match self {
            Section::Cleanup => "Cleanup",
            Section::Files => "Your files",
            Section::Apps => "Apps",
            Section::Docker => "Docker",
        }
    }
}

/// Something clickable in Storage.
#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    /// The place in the sidebar.
    Open,
    Section(Section),
    /// A row of the list, counting only rows that can be selected.
    Row(usize),
    /// A row's dot, which picks it.
    Pick(usize),
    /// A line of the details.
    Line(usize),
}

/// Work on another thread, and what it gives back once done.
struct Job<T>(Arc<Mutex<Option<T>>>);

impl<T: Send + 'static> Job<T> {
    fn spawn(work: impl FnOnce() -> T + Send + 'static) -> Job<T> {
        let slot = Arc::new(Mutex::new(None));
        let done = slot.clone();
        std::thread::spawn(move || *done.lock().unwrap() = Some(work()));
        Job(slot)
    }

    fn take(&self) -> Option<T> {
        self.0.lock().unwrap().take()
    }
}

/// A message for the footer, and whether it reports a failure.
type Said = Option<(String, bool)>;

/// Storage's state, shared by every tab: one scan serves them all.
#[derive(Default)]
pub struct Storage {
    section: Section,
    /// The selected row of each section.
    at: [usize; 4],
    scroll: usize,
    /// The line selected in the details, while the keys move there.
    inside: Option<usize>,
    inside_scroll: usize,
    /// The question in the footer, waiting for y or n.
    ask: Option<Ask>,
    /// When to look at the work in progress again.
    beat: Option<Instant>,
    volume: Volume,
    /// Rows the list had room for, for paging.
    page: usize,
    cleanup: Cleanup,
    files: Files,
    apps: Apps,
    docker: Dock,
}

struct Ask {
    text: String,
    yes: &'static str,
    then: Then,
}

#[derive(Clone, Copy)]
enum Then {
    Clear,
    KeepLogsSmall,
}

#[derive(Default)]
struct Cleanup {
    progress: Option<Arc<Progress>>,
    /// What can go, found once the scan ends. Largest first.
    items: Option<Arc<Vec<Item>>>,
    picked: HashSet<usize>,
    /// Lines of an item's details left out, by what they name.
    left_out: HashMap<usize, HashSet<String>>,
    /// While clearing: what had been freed before it began.
    clearing: Option<u64>,
    /// System data is worked out, which happens once the scan ends.
    counted: bool,
}

#[derive(Default)]
struct Files {
    search: Option<Arc<Search>>,
    found: Option<Arc<files::Found>>,
    picked: HashSet<usize>,
    /// The copy kept of a set, when it isn't the first.
    keep: HashMap<usize, usize>,
    /// Moved to the Trash.
    gone: HashSet<usize>,
}

#[derive(Default)]
struct Apps {
    job: Option<Job<Vec<uninstall::App>>>,
    list: Option<Vec<uninstall::App>>,
    picked: HashSet<usize>,
    gone: HashSet<usize>,
}

#[derive(Default)]
struct Dock {
    /// The docker program, looked for on the first visit.
    bin: Option<PathBuf>,
    looked: bool,
    /// Something done with Docker and the read after it.
    job: Option<Job<(Said, State)>>,
    /// What the job is doing, when not only reading.
    busy: Option<&'static str>,
    state: Option<State>,
    logs: HashSet<String>,
    builds: HashSet<String>,
    cache: bool,
    unused: bool,
    stopped: bool,
    volumes: bool,
}

/// What a row of the list, or a line of the details, stands for.
#[derive(Clone, Debug, PartialEq)]
enum Id {
    Item(usize),
    Entry(usize),
    App(usize),
    Log(String),
    Build(String),
    Cache,
    Unused,
    Stopped,
    Volumes,
    /// A line of an item's details, by what it names.
    Target(String),
    /// One of a set of copies.
    Copy(usize),
    /// A line only to read.
    Note,
}

enum Row {
    /// A group's name, and what it comes to.
    Head(&'static str, String),
    Line(Line),
}

struct Line {
    id: Id,
    name: String,
    note: String,
    right: String,
    /// Picked or not, or None when it isn't something to pick.
    picked: Option<bool>,
    /// Being cleared now.
    busy: bool,
}

impl Line {
    fn new(id: Id, name: String, note: String, right: String, picked: Option<bool>) -> Line {
        Line {
            id,
            name,
            note,
            right,
            picked,
            busy: false,
        }
    }
}

struct Detail {
    title: String,
    sub: String,
    text: String,
    lines: Vec<Line>,
}

fn lines(rows: &[Row]) -> impl Iterator<Item = &Line> {
    rows.iter().filter_map(|row| match row {
        Row::Line(line) => Some(line),
        Row::Head(..) => None,
    })
}

fn flip<T: Eq + Hash>(set: &mut HashSet<T>, value: T) {
    if !set.remove(&value) {
        set.insert(value);
    }
}

/// "1 file", "3 files".
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// `text` with the home folder written `~`.
fn short(text: &str) -> String {
    let home = df::home();
    let home = home.to_string_lossy();
    if home.len() > 1 {
        text.replace(&*home, "~")
    } else {
        text.to_string()
    }
}

/// The index `by` away from `at`, kept within `n` items.
fn moved(at: usize, by: isize, n: usize) -> usize {
    at.saturating_add_signed(by).min(n.saturating_sub(1))
}

/// Keymap actions that still work on Storage: going places, tabs, the
/// command line, settings, help, undo and quitting. Its own keys come first.
pub fn allowed(action: Action) -> bool {
    use Action as A;
    matches!(
        action,
        A::Back
            | A::Forward
            | A::Home
            | A::PickPlace
            | A::Storage
            | A::CommandLine
            | A::Settings
            | A::FindHome
            | A::Help
            | A::NewTab
            | A::NextTab
            | A::PreviousTab
            | A::CloseTab
            | A::Quit
            | A::QuitStayPut
            | A::ToggleSidebar
            | A::ToggleMouse
            | A::Tasks
            | A::Undo
            | A::Redo
    )
}

#[cfg(test)]
impl Storage {
    /// Storage as if it had scanned already, so tests never walk the real
    /// home folder.
    pub fn scanned() -> Storage {
        let mut s = Storage::default();
        s.cleanup.progress = Some(Arc::default());
        s.docker.looked = true;
        s
    }
}

impl Storage {
    /// On arriving. The scan starts on the first visit.
    pub fn open(&mut self) {
        self.volume = df::volume();
        if !self.docker.looked {
            self.docker.looked = true;
            self.docker.bin = docker::find();
        }
        if self.cleanup.progress.is_none() {
            self.scan();
        }
        self.start();
    }

    /// When to look at the work in progress next, while there is some.
    pub fn due(&self) -> Option<Instant> {
        self.beat
    }

    fn wake(&mut self) {
        self.beat = Some(Instant::now());
    }

    /// Docker only when it is installed. Apps not on Windows, where apps
    /// are removed from Settings, which lsd doesn't read.
    fn sections(&self) -> impl Iterator<Item = Section> + use<> {
        let docker = self.docker.bin.is_some();
        Section::ALL
            .into_iter()
            .filter(move |&s| s != Section::Docker || docker)
            .filter(|&s| s != Section::Apps || !cfg!(windows))
    }

    fn show(&mut self, section: Section) {
        if self.section != section {
            self.section = section;
            self.inside = None;
            self.scroll = 0;
        }
        self.start();
    }

    fn cycle(&mut self, by: isize) {
        let all: Vec<Section> = self.sections().collect();
        let at = all.iter().position(|&s| s == self.section).unwrap_or(0);
        let to = (at as isize + by).rem_euclid(all.len() as isize) as usize;
        self.show(all[to]);
    }

    /// Starts what a section shows, the first time it is shown.
    fn start(&mut self) {
        match self.section {
            Section::Files if self.files.search.is_none() => self.find_files(),
            Section::Apps if self.apps.list.is_none() && self.apps.job.is_none() => {
                self.read_apps()
            }
            Section::Docker if self.docker.state.is_none() && self.docker.job.is_none() => {
                self.docker_job(None, |_| None)
            }
            _ => {}
        }
    }

    fn scan(&mut self) {
        let progress = Arc::new(Progress::default());
        df::scan(progress.clone());
        self.cleanup = Cleanup {
            progress: Some(progress),
            ..Cleanup::default()
        };
        self.wake();
    }

    fn find_files(&mut self) {
        let search = Arc::new(Search::default());
        files::find(search.clone());
        self.files = Files {
            search: Some(search),
            ..Files::default()
        };
        self.wake();
    }

    fn read_apps(&mut self) {
        self.apps.job = Some(Job::spawn(|| uninstall::list(&df::home())));
        self.wake();
    }

    /// Runs `work` with the docker program, then reads Docker again.
    fn docker_job(
        &mut self,
        busy: Option<&'static str>,
        work: impl FnOnce(&Path) -> Said + Send + 'static,
    ) {
        let Some(bin) = self.docker.bin.clone() else {
            return;
        };
        self.docker.busy = busy;
        self.docker.job = Some(Job::spawn(move || {
            let said = work(&bin);
            (said, docker::read(&bin))
        }));
        self.wake();
    }

    /// Whether `section` is busy: scanning, clearing, searching or reading.
    fn working(&self, section: Section) -> bool {
        match section {
            Section::Cleanup => {
                self.cleanup.progress.is_some()
                    && (self.cleanup.items.is_none() || self.cleanup.clearing.is_some())
            }
            Section::Files => self.files.search.is_some() && self.files.found.is_none(),
            Section::Apps => self.apps.job.is_some(),
            Section::Docker => self.docker.job.is_some(),
        }
    }

    /// `r`: the section looks again.
    fn refresh(&mut self) -> Said {
        if self.working(self.section) {
            return Some(("Still working on it".into(), false));
        }
        self.volume = df::volume();
        self.inside = None;
        match self.section {
            Section::Cleanup => self.scan(),
            Section::Files => self.find_files(),
            Section::Apps => self.read_apps(),
            Section::Docker => self.docker_job(None, |_| None),
        }
        None
    }

    // The list

    fn rows(&self) -> Vec<Row> {
        match self.section {
            Section::Cleanup => self.cleanup.rows(),
            Section::Files => self.files.rows(),
            Section::Apps => self.apps.rows(),
            Section::Docker => self.docker.rows(),
        }
    }

    /// The selected row, kept within the rows there are now.
    fn at(&self, rows: &[Row]) -> usize {
        let n = lines(rows).count();
        self.at[self.section as usize].min(n.saturating_sub(1))
    }

    fn selected(&self) -> Option<Id> {
        let rows = self.rows();
        let at = self.at(&rows);
        lines(&rows).nth(at).map(|line| line.id.clone())
    }

    fn select(&mut self, i: usize) {
        self.at[self.section as usize] = i;
        self.inside = None;
    }

    pub(super) fn step(&mut self, by: isize) {
        match self.inside {
            Some(at) => {
                let n = self.detail_now().map_or(0, |d| d.lines.len());
                self.inside = Some(moved(at, by, n));
            }
            None => {
                let rows = self.rows();
                let at = moved(self.at(&rows), by, lines(&rows).count());
                self.select(at);
            }
        }
    }

    /// Space: picks the selected row, or in the details, the selected line.
    fn toggle(&mut self) {
        let Some(id) = self.selected() else { return };
        let Some(at) = self.inside else {
            return self.pick(&id);
        };
        let line = self
            .detail(&id)
            .and_then(|mut d| (at < d.lines.len()).then(|| d.lines.swap_remove(at)));
        if let Some(line) = line.filter(|l| l.picked.is_some()) {
            self.pick_line(&id, &line.id);
        }
    }

    fn pick(&mut self, id: &Id) {
        let d = &mut self.docker;
        match id {
            Id::Item(i) => flip(&mut self.cleanup.picked, *i),
            Id::Entry(i) => flip(&mut self.files.picked, *i),
            Id::App(i) => flip(&mut self.apps.picked, *i),
            Id::Log(id) => flip(&mut d.logs, id.clone()),
            Id::Build(name) => flip(&mut d.builds, name.clone()),
            Id::Cache => d.cache = !d.cache,
            Id::Unused => d.unused = !d.unused,
            Id::Stopped => d.stopped = !d.stopped,
            Id::Volumes => d.volumes = !d.volumes,
            Id::Target(_) | Id::Copy(_) | Id::Note => {}
        }
    }

    /// A line of the details: a path to leave out, or the copy to keep.
    fn pick_line(&mut self, row: &Id, line: &Id) {
        match (row, line) {
            (Id::Item(i), Id::Target(what)) => {
                let c = &mut self.cleanup;
                let Some(item) = c.items.as_ref().and_then(|items| items.get(*i)) else {
                    return;
                };
                let targets = item.targets();
                let out = c.left_out.entry(*i).or_default();
                if c.picked.contains(i) {
                    flip(out, what.clone());
                } else {
                    // Ticking a line of an unpicked item picks that line
                    // alone.
                    *out = targets
                        .iter()
                        .filter(|t| !t.paths.is_empty() && t.what != *what)
                        .map(|t| t.what.clone())
                        .collect();
                }
                // Leaving every line out unpicks the item.
                let none = targets
                    .iter()
                    .all(|t| t.paths.is_empty() || out.contains(&t.what));
                if none {
                    c.picked.remove(i);
                } else {
                    c.picked.insert(*i);
                }
            }
            (Id::Entry(i), Id::Copy(j)) => {
                self.files.keep.insert(*i, *j);
                self.files.picked.insert(*i);
            }
            _ => {}
        }
    }

    /// Enter: into the details, or there, picks the line.
    fn enter(&mut self) {
        if self.inside.is_some() {
            return self.toggle();
        }
        if self.detail_now().is_some_and(|d| !d.lines.is_empty()) {
            self.inside = Some(0);
            self.inside_scroll = 0;
        }
    }

    /// What `c` frees in the section, as picked now.
    fn picked_bytes(&self) -> u64 {
        match self.section {
            Section::Cleanup => self.cleanup.picked_bytes(),
            Section::Files => self.files.picked().map(|(_, e)| e.bytes).sum(),
            Section::Apps => self.apps.picked().map(|(_, a)| a.bytes()).sum(),
            Section::Docker => match &self.docker.state {
                Some(State::Ready(d)) => self.docker.picked_bytes(d),
                _ => 0,
            },
        }
    }

    /// What the list says when it has no rows.
    fn empty(&self) -> String {
        match self.section {
            Section::Cleanup => match (&self.cleanup.progress, &self.cleanup.items) {
                (_, Some(_)) => "Nothing to clear".into(),
                (Some(p), None) if !p.is_done() => "Counting what fills the disk".into(),
                _ => "Looking for what can go".into(),
            },
            Section::Files => match (&self.files.search, &self.files.found) {
                (Some(s), None) => {
                    let total = s.total.load(Relaxed);
                    if total == 0 {
                        "Looking through your files".into()
                    } else {
                        let checked = s.checked.load(Relaxed);
                        format!("Comparing {checked} of {total} files")
                    }
                }
                _ => "No copies or old screenshots".into(),
            },
            Section::Apps => match &self.apps.list {
                Some(_) => "No apps to remove".into(),
                None => "Reading apps".into(),
            },
            Section::Docker => match (self.docker.busy, &self.docker.state) {
                (Some(busy), _) => busy.into(),
                (None, Some(State::Stopped)) => "Docker isn't running".into(),
                (None, Some(State::Ready(_))) => "Nothing to clear in Docker".into(),
                (None, None) => "Reading Docker".into(),
            },
        }
    }

    // The details

    fn detail_now(&self) -> Option<Detail> {
        self.selected().and_then(|id| self.detail(&id))
    }

    fn detail(&self, id: &Id) -> Option<Detail> {
        match id {
            Id::Item(i) => self.cleanup.detail(*i),
            Id::Entry(i) => self.files.detail(*i),
            Id::App(i) => self.apps.detail(*i),
            _ => match &self.docker.state {
                Some(State::Ready(d)) => Dock::detail(d, id),
                _ => None,
            },
        }
    }
}

impl Cleanup {
    fn rows(&self) -> Vec<Row> {
        let Some(items) = &self.items else {
            return Vec::new();
        };
        let cleaning = self.progress.as_ref().map_or(0, |p| p.cleaning());
        let mut rows = Vec::new();
        for (pick, head) in [
            (Pick::Dev, "Developer caches"),
            (Pick::On, "Safe to clear"),
            (Pick::Off, "Check first"),
        ] {
            let group: Vec<usize> = (0..items.len())
                .filter(|&i| items[i].pick == pick && items[i].left() > 0)
                .collect();
            if group.is_empty() {
                continue;
            }
            let total = group.iter().map(|&i| items[i].bytes()).sum();
            rows.push(Row::Head(head, fmt::size(total)));
            for i in group {
                let item = &items[i];
                let mut line = Line::new(
                    Id::Item(i),
                    item.name.clone(),
                    String::new(),
                    item.size(),
                    Some(self.picked.contains(&i)),
                );
                line.busy = 1u64
                    .checked_shl(i as u32)
                    .is_some_and(|bit| cleaning & bit != 0);
                rows.push(Row::Line(line));
            }
        }
        rows
    }

    fn detail(&self, i: usize) -> Option<Detail> {
        let item = self.items.as_ref()?.get(i)?;
        let out = self.left_out.get(&i);
        let lines = item
            .targets()
            .into_iter()
            .map(|t| {
                let picked = (!t.paths.is_empty())
                    .then(|| self.picked.contains(&i) && !out.is_some_and(|o| o.contains(&t.what)));
                Line::new(
                    Id::Target(t.what.clone()),
                    short(&t.what),
                    short(&t.how),
                    if item.counted() {
                        String::new()
                    } else {
                        fmt::size(t.bytes)
                    },
                    picked,
                )
            })
            .collect();
        Some(Detail {
            title: item.name.clone(),
            sub: format!("{} · {}", item.category.name(), item.size()),
            text: item.detail.clone(),
            lines,
        })
    }

    /// The picked items that still hold something, and the lines of each
    /// left out.
    fn chosen(&self) -> Vec<clutter::Chosen> {
        let Some(items) = &self.items else {
            return Vec::new();
        };
        let mut picked: Vec<usize> = self
            .picked
            .iter()
            .copied()
            .filter(|&i| items.get(i).is_some_and(|item| item.left() > 0))
            .collect();
        picked.sort_unstable();
        picked
            .into_iter()
            .map(|i| {
                let mut chosen = clutter::Chosen::whole(i);
                if let Some(out) = self.left_out.get(&i) {
                    for t in items[i].targets() {
                        if out.contains(&t.what) && !t.paths.is_empty() {
                            chosen.left_out.extend(t.paths);
                            chosen.left_out_bytes += t.bytes;
                        }
                    }
                }
                chosen
            })
            .collect()
    }

    fn picked_bytes(&self) -> u64 {
        let Some(items) = &self.items else { return 0 };
        self.chosen()
            .iter()
            .map(|c| items[c.item].bytes().saturating_sub(c.left_out_bytes))
            .sum()
    }
}

impl Files {
    /// The entries not yet moved to the Trash, with their indices.
    fn shown(&self) -> impl Iterator<Item = (usize, &files::Entry)> {
        self.found
            .iter()
            .flat_map(|found| found.entries.iter().enumerate())
            .filter(|(i, _)| !self.gone.contains(i))
    }

    fn picked(&self) -> impl Iterator<Item = (usize, &files::Entry)> {
        self.shown().filter(|(i, _)| self.picked.contains(i))
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (head, copies) in [("Copies", true), ("Old screenshots", false)] {
            let group: Vec<_> = self
                .shown()
                .filter(|(_, e)| matches!(e.kind, Kind::Copies(_)) == copies)
                .collect();
            if group.is_empty() {
                continue;
            }
            let total = group.iter().map(|(_, e)| e.bytes).sum();
            rows.push(Row::Head(head, fmt::size(total)));
            for (i, e) in group {
                let note = match &e.kind {
                    Kind::Copies(files) => format!("{} copies", files.len()),
                    Kind::Screenshot(file) => fmt::date(file.modified),
                };
                rows.push(Row::Line(Line::new(
                    Id::Entry(i),
                    e.name(),
                    note,
                    fmt::size(e.bytes),
                    Some(self.picked.contains(&i)),
                )));
            }
        }
        rows
    }

    fn detail(&self, i: usize) -> Option<Detail> {
        let entry = self.found.as_ref()?.entries.get(i)?;
        Some(match &entry.kind {
            Kind::Copies(copies) => {
                let keep = self.keep.get(&i).copied().unwrap_or(0);
                let picked = self.picked.contains(&i);
                Detail {
                    title: entry.name(),
                    sub: format!("{} copies · {}", copies.len(), fmt::size(entry.bytes)),
                    text: "The same file in more than one place. One stays and the rest go to the Trash.".into(),
                    lines: copies
                        .iter()
                        .enumerate()
                        .map(|(j, f)| {
                            let right = if j == keep {
                                "Kept".into()
                            } else {
                                fmt::size(f.size)
                            };
                            Line::new(
                                Id::Copy(j),
                                short(&f.path.to_string_lossy()),
                                fmt::date(f.modified),
                                right,
                                Some(picked && j != keep),
                            )
                        })
                        .collect(),
                }
            }
            Kind::Screenshot(f) => Detail {
                title: entry.name(),
                sub: format!("Screenshot · {}", fmt::size(f.size)),
                text: format!("Taken {}.", fmt::date(f.modified)),
                lines: vec![Line::new(
                    Id::Note,
                    short(&f.path.to_string_lossy()),
                    String::new(),
                    String::new(),
                    None,
                )],
            },
        })
    }

    /// The files `c` moves to the Trash: every copy but the kept one, and
    /// the screenshots.
    fn paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for (i, e) in self.picked() {
            let keep = self.keep.get(&i).copied().unwrap_or(0);
            match &e.kind {
                Kind::Copies(copies) => paths.extend(
                    copies
                        .iter()
                        .enumerate()
                        .filter(|&(j, _)| j != keep)
                        .map(|(_, f)| f.path.clone()),
                ),
                Kind::Screenshot(f) => paths.push(f.path.clone()),
            }
        }
        paths
    }
}

impl Apps {
    fn shown(&self) -> impl Iterator<Item = (usize, &uninstall::App)> {
        self.list
            .iter()
            .flat_map(|list| list.iter().enumerate())
            .filter(|(i, _)| !self.gone.contains(i))
    }

    fn picked(&self) -> impl Iterator<Item = (usize, &uninstall::App)> {
        self.shown().filter(|(i, _)| self.picked.contains(i))
    }

    fn rows(&self) -> Vec<Row> {
        self.shown()
            .map(|(i, app)| {
                Row::Line(Line::new(
                    Id::App(i),
                    app.name.clone(),
                    String::new(),
                    fmt::size(app.bytes()),
                    Some(self.picked.contains(&i)),
                ))
            })
            .collect()
    }

    fn detail(&self, i: usize) -> Option<Detail> {
        let app = self.list.as_ref()?.get(i)?;
        let text = match app.removal() {
            Removal::Trash(_) => {
                "Goes to the Trash with the files it keeps, so it can be put back.".into()
            }
            Removal::Command(command) => {
                let tool = command
                    .iter()
                    .find(|w| *w != "pkexec")
                    .cloned()
                    .unwrap_or_default();
                format!("Removed by {tool}, with its data.")
            }
        };
        let lines = app
            .files
            .iter()
            .map(|(path, bytes)| {
                Line::new(
                    Id::Note,
                    short(&path.to_string_lossy()),
                    String::new(),
                    fmt::size(*bytes),
                    None,
                )
            })
            .collect();
        Some(Detail {
            title: app.name.clone(),
            // Files that share space with copies, or are kept by a
            // snapshot, free less than they measure, so a big app's size
            // is only a ceiling.
            sub: match app.bytes() {
                b if b >= 1_000_000_000 => format!("App · up to {}", fmt::size(b)),
                b => format!("App · {}", fmt::size(b)),
            },
            text,
            lines,
        })
    }
}

impl Dock {
    /// Picks what is safe: every log, old builds, the build cache and
    /// unused images. Stopped containers and volumes wait to be picked.
    fn set(&mut self, state: State) {
        if let State::Ready(d) = &state {
            self.logs = d.logs.iter().map(|l| l.id.clone()).collect();
            self.builds = d.builds.iter().map(|b| b.name.clone()).collect();
            self.cache = d.cache.bytes > 0;
            self.unused = d.unused.bytes > 0;
            self.stopped = false;
            self.volumes = false;
        }
        self.state = Some(state);
    }

    fn rows(&self) -> Vec<Row> {
        let Some(State::Ready(d)) = &self.state else {
            return Vec::new();
        };
        let clearing = self.busy.is_some();
        let mut rows = Vec::new();
        let line = |id: Id, name: String, note: String, bytes: u64, picked: bool| {
            let mut line = Line::new(id, name, note, fmt::size(bytes), Some(picked));
            line.busy = clearing && picked;
            Row::Line(line)
        };
        if !d.logs.is_empty() {
            let total = d.logs.iter().map(|l| l.bytes).sum();
            rows.push(Row::Head("Logs", fmt::size(total)));
            for log in &d.logs {
                let state = if log.running { "running" } else { "stopped" };
                rows.push(line(
                    Id::Log(log.id.clone()),
                    log.name.clone(),
                    state.into(),
                    log.bytes,
                    self.logs.contains(&log.id),
                ));
            }
        }
        if !d.builds.is_empty() {
            let total = d.builds.iter().map(|b| b.old.bytes).sum();
            rows.push(Row::Head("Old builds", fmt::size(total)));
            for b in &d.builds {
                rows.push(line(
                    Id::Build(b.name.clone()),
                    b.name.clone(),
                    format!("{}, newest kept", count(b.count, "build", "builds")),
                    b.old.bytes,
                    self.builds.contains(&b.name),
                ));
            }
        }
        let parts = [
            (Id::Cache, "Build cache", d.cache.bytes, self.cache),
            (Id::Unused, "Unused images", d.unused.bytes, self.unused),
            (
                Id::Stopped,
                "Stopped containers",
                d.stopped.bytes,
                self.stopped,
            ),
        ];
        let parts: Vec<_> = parts.into_iter().filter(|p| p.2 > 0).collect();
        if !parts.is_empty() {
            let total = parts.iter().map(|p| p.2).sum();
            rows.push(Row::Head("Rebuilt when needed", fmt::size(total)));
            for (id, name, bytes, picked) in parts {
                rows.push(line(id, name.into(), String::new(), bytes, picked));
            }
        }
        if d.volumes.bytes > 0 {
            rows.push(Row::Head("Your data", fmt::size(d.volumes.bytes)));
            rows.push(line(
                Id::Volumes,
                "Unused volumes".into(),
                "gone for good".into(),
                d.volumes.bytes,
                self.volumes,
            ));
        }
        rows
    }

    fn detail(d: &Docker, id: &Id) -> Option<Detail> {
        let plain = |title: &str, bytes: u64, text: String| Detail {
            title: title.into(),
            sub: fmt::size(bytes),
            text,
            lines: Vec::new(),
        };
        Some(match id {
            Id::Log(id) => {
                let log = d.logs.iter().find(|l| l.id == *id)?;
                let state = if log.running { "Running" } else { "Stopped" };
                let grows = if log.capped {
                    ""
                } else {
                    " With no size limit, it grows back."
                };
                Detail {
                    title: log.name.clone(),
                    sub: format!("Log · {}", fmt::size(log.bytes)),
                    text: format!(
                        "{state}, created {}. Emptied, the container keeps running.{grows}",
                        docker::lower_first(&log.created)
                    ),
                    lines: Vec::new(),
                }
            }
            Id::Build(name) => {
                let b = d.builds.iter().find(|b| b.name == *name)?;
                Detail {
                    title: b.name.clone(),
                    sub: format!(
                        "{} · {}",
                        count(b.older, "older build", "older builds"),
                        fmt::size(b.old.bytes)
                    ),
                    text: "Older builds go with the stopped containers made from them. These stay:"
                        .into(),
                    lines: b
                        .kept
                        .iter()
                        .map(|(name, why)| {
                            Line::new(Id::Note, name.clone(), why.clone(), String::new(), None)
                        })
                        .collect(),
                }
            }
            Id::Cache => plain(
                "Build cache",
                d.cache.bytes,
                "Layers saved while building. Docker builds them again when needed.".into(),
            ),
            Id::Unused => plain(
                "Unused images",
                d.unused.bytes,
                format!(
                    "{} no container uses, downloaded again when needed.",
                    count(d.unused.images.len(), "image", "images")
                ),
            ),
            Id::Stopped => plain(
                "Stopped containers",
                d.stopped.bytes,
                if d.stopped.images.is_empty() {
                    format!(
                        "{}, removed with their logs.",
                        count(d.stopped.containers.len(), "container", "containers")
                    )
                } else {
                    format!(
                        "{}, with the images only they use.",
                        count(d.stopped.containers.len(), "container", "containers")
                    )
                },
            ),
            Id::Volumes => plain(
                "Unused volumes",
                d.volumes.bytes,
                format!(
                    "{} no container uses, like database files. Gone for good once cleared.",
                    count(d.volumes.count, "volume", "volumes")
                ),
            ),
            _ => return None,
        })
    }

    /// The old builds, unused images and stopped containers picked.
    fn freed<'a>(&'a self, d: &'a Docker) -> impl Iterator<Item = &'a docker::Freed> {
        d.builds
            .iter()
            .filter(|b| self.builds.contains(&b.name))
            .map(|b| &b.old)
            .chain(self.unused.then_some(&d.unused))
            .chain(self.stopped.then_some(&d.stopped))
    }

    fn chosen(&self, d: &Docker) -> docker::Chosen {
        let mut chosen = docker::Chosen {
            logs: self.logs.iter().cloned().collect(),
            cache: self.cache,
            volumes: self.volumes,
            ..docker::Chosen::default()
        };
        for freed in self.freed(d) {
            chosen.containers.extend(freed.containers.iter().cloned());
            chosen.images.extend(freed.images.iter().cloned());
        }
        chosen
    }

    fn picked_bytes(&self, d: &Docker) -> u64 {
        let logs: u64 = d
            .logs
            .iter()
            .filter(|l| self.logs.contains(&l.id))
            .map(|l| l.bytes)
            .sum();
        let freed: u64 = self.freed(d).map(|f| f.bytes).sum();
        let part = |on: bool, part: docker::Part| if on { part.bytes } else { 0 };
        logs + freed + part(self.cache, d.cache) + part(self.volumes, d.volumes)
    }
}

// Work in progress

/// Looks at the work in progress and takes in what finished. True when the
/// screen changed.
pub fn beat(app: &mut App) -> bool {
    let s = &mut app.storage;
    s.beat = None;
    let mut said: Said = None;
    if let Some(p) = s.cleanup.progress.clone() {
        let c = &mut s.cleanup;
        // System data is what the disk uses beyond everything counted.
        if p.is_done() && !c.counted {
            s.volume = df::volume();
            let known: u64 = Category::ALL
                .iter()
                .filter(|&&c| c != Category::System)
                .map(|&c| p.bytes(c))
                .sum();
            p.set_system(s.volume.used.saturating_sub(known));
            c.counted = true;
        }
        if c.items.is_none()
            && let Some(items) = p.items()
        {
            c.picked = (0..items.len())
                .filter(|&i| items[i].pick != Pick::Off)
                .collect();
            c.items = Some(items);
        }
        if let Some(before) = c.clearing
            && p.is_done()
        {
            c.clearing = None;
            // What was cleared is gone, and what was kept stays, unpicked.
            c.picked.clear();
            c.left_out.clear();
            s.volume = df::volume();
            let freed = p.freed().saturating_sub(before);
            let kept = p.kept().join(", ");
            let text = match (freed, kept.is_empty()) {
                (0, false) => format!("Nothing cleared. Kept {kept}"),
                (_, false) => format!("Cleared {}. Kept {kept}", fmt::size(freed)),
                _ => format!("Cleared {}", fmt::size(freed)),
            };
            said = Some((text, false));
        }
    }
    if s.files.found.is_none()
        && let Some(search) = &s.files.search
    {
        s.files.found = search.found();
    }
    if let Some(list) = s.apps.job.as_ref().and_then(Job::take) {
        s.apps = Apps {
            list: Some(list),
            ..Apps::default()
        };
    }
    if let Some((note, state)) = s.docker.job.as_ref().and_then(Job::take) {
        s.docker.job = None;
        s.docker.busy = None;
        s.docker.set(state);
        said = note.or(said);
    }
    if Section::ALL.iter().any(|&section| s.working(section)) {
        s.beat = Some(Instant::now() + BEAT);
    }
    match said {
        Some((text, error)) => {
            if error {
                app.fail(text);
            } else {
                app.say(text);
            }
            true
        }
        None => app.on_storage,
    }
}

// Keys and clicks

/// Keys on Storage. False for the keys it leaves to the keymap, like going
/// places, tabs and quitting.
pub fn key(app: &mut App, k: KeyEvent) -> bool {
    if let Some(ask) = app.storage.ask.take() {
        if matches!(k.code, KeyCode::Char('y') | KeyCode::Enter) {
            act(app, ask.then);
        }
        return true;
    }
    let s = &mut app.storage;
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let half = (s.page / 2).max(1) as isize;
    let far = isize::MAX / 2;
    match k.code {
        KeyCode::Char('j') | KeyCode::Down => s.step(1),
        KeyCode::Char('k') | KeyCode::Up => s.step(-1),
        KeyCode::Char('d') if ctrl => s.step(half),
        KeyCode::Char('u') if ctrl => s.step(-half),
        KeyCode::PageDown => s.step(half * 2),
        KeyCode::PageUp => s.step(-half * 2),
        KeyCode::Char('G') | KeyCode::End => s.step(far),
        KeyCode::Home => s.step(-far),
        KeyCode::Char(' ' | 'm') if !ctrl => s.toggle(),
        KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => s.enter(),
        KeyCode::Char('h') | KeyCode::Left => s.inside = None,
        KeyCode::Esc if s.inside.is_some() => s.inside = None,
        KeyCode::Esc => app.go_back(),
        KeyCode::Tab => s.cycle(1),
        KeyCode::BackTab => s.cycle(-1),
        KeyCode::Char(c @ '1'..='4') => {
            if let Some(section) = s.sections().nth(c as usize - '1' as usize) {
                s.show(section);
            }
        }
        KeyCode::Char('c') if !ctrl => ask(app, Then::Clear),
        KeyCode::Char('L') if s.section == Section::Docker => ask(app, Then::KeepLogsSmall),
        KeyCode::Char('r') if !ctrl => {
            if let Some((text, _)) = s.refresh() {
                app.say(text);
            }
        }
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: Hit, double: bool) {
    let s = &mut app.storage;
    s.ask = None;
    match hit {
        Hit::Open => app.show_storage(),
        Hit::Section(section) => s.show(section),
        Hit::Row(i) => {
            s.select(i);
            if double {
                s.toggle();
            }
        }
        Hit::Pick(i) => {
            s.select(i);
            s.toggle();
        }
        Hit::Line(i) => {
            s.inside = Some(i);
            s.toggle();
        }
    }
}

/// The wheel moves the selection.
pub fn wheel(app: &mut App, up: bool) {
    app.storage.step(if up { -1 } else { 1 });
}

/// `c` and `L`: asks in the footer first, or says why not.
fn ask(app: &mut App, then: Then) {
    let s = &mut app.storage;
    if let Then::KeepLogsSmall = then {
        let can = matches!(&s.docker.state, Some(State::Ready(d)) if !d.capped && d.can_cap);
        if can && s.docker.job.is_none() {
            s.ask = Some(Ask {
                text: "Keep Docker logs small? Docker restarts, then each new container keeps 30 MB at most.".into(),
                yes: "Restart Docker",
                then,
            });
        }
        return;
    }
    if s.working(s.section) {
        return app.say("Still working on it");
    }
    let bytes = fmt::size(s.picked_bytes());
    let (text, yes) = match s.section {
        Section::Cleanup => {
            let chosen = s.cleanup.chosen();
            let what = match (chosen.as_slice(), &s.cleanup.items) {
                ([], _) | (_, None) => return app.say("Nothing picked"),
                ([one], Some(items)) => items[one.item].name.clone(),
                (many, _) => format!("{} items", many.len()),
            };
            // Snapshots alone have no size to show.
            let size = match s.picked_bytes() {
                0 => String::new(),
                _ => format!(", {bytes}"),
            };
            (
                format!("Clear {what}{size}? It can't be put back."),
                "Clear",
            )
        }
        Section::Files => {
            let n = s.files.paths().len();
            if n == 0 {
                return app.say("Nothing picked");
            }
            let what = count(n, "file", "files");
            (format!("Move {what} to the Trash, {bytes}?"), "Move")
        }
        Section::Apps => {
            let picked: Vec<&uninstall::App> = s.apps.picked().map(|(_, a)| a).collect();
            if let Some(open) = picked.iter().find(|a| a.is_open()) {
                let text = format!("Quit {} first", open.name);
                return app.fail(text);
            }
            let trash = picked
                .iter()
                .all(|a| matches!(a.removal(), Removal::Trash(_)));
            let text = match (picked.as_slice(), trash) {
                ([], _) => return app.say("Nothing picked"),
                ([one], true) => format!("Move {} and its files to the Trash?", one.name),
                (many, true) => format!(
                    "Move {} apps and their files to the Trash, {bytes}?",
                    many.len()
                ),
                ([one], false) => format!("Remove {} and its data?", one.name),
                (many, false) => format!("Remove {} apps and their data?", many.len()),
            };
            (text, if trash { "Move" } else { "Remove" })
        }
        Section::Docker => match &s.docker.state {
            Some(State::Stopped) => {
                s.docker_job(Some("Starting Docker"), |bin| {
                    (!docker::start(bin)).then(|| ("Docker didn't start".into(), true))
                });
                return;
            }
            Some(State::Ready(d)) if s.docker.picked_bytes(d) > 0 => (
                format!("Clear {bytes} from Docker? It can't be put back."),
                "Clear",
            ),
            _ => return app.say("Nothing picked"),
        },
    };
    s.ask = Some(Ask { text, yes, then });
}

/// Does what was asked, after a yes.
fn act(app: &mut App, then: Then) {
    let s = &mut app.storage;
    if let Then::KeepLogsSmall = then {
        return s.docker_job(Some("Restarting Docker"), |bin| {
            Some(if docker::keep_logs_small(bin) {
                (
                    "Logs are now capped at 30 MB per new container".into(),
                    false,
                )
            } else {
                ("Couldn't set the log limit".into(), true)
            })
        });
    }
    s.inside = None;
    match s.section {
        Section::Cleanup => {
            let c = &mut s.cleanup;
            let (Some(items), Some(progress)) = (c.items.clone(), c.progress.clone()) else {
                return;
            };
            c.clearing = Some(progress.freed());
            clutter::clean(items, c.chosen(), progress);
            s.wake();
        }
        // Through the browser's own Trash, so `u` puts them back.
        Section::Files => {
            let paths = s.files.paths();
            let picked = std::mem::take(&mut s.files.picked);
            s.files.gone.extend(picked);
            app.trash(paths);
        }
        Section::Apps => {
            let mut paths = Vec::new();
            let mut commands = Vec::new();
            for (_, a) in s.apps.picked() {
                match a.removal() {
                    Removal::Trash(files) => paths.extend(files),
                    Removal::Command(command) => commands.push(command),
                }
            }
            let picked = std::mem::take(&mut s.apps.picked);
            s.apps.gone.extend(picked);
            if !commands.is_empty() {
                app.handoff = Some(Handoff::Run(commands));
            }
            if !paths.is_empty() {
                app.trash(paths);
            }
        }
        Section::Docker => {
            let Some(State::Ready(d)) = &s.docker.state else {
                return;
            };
            let chosen = s.docker.chosen(d);
            let bytes = s.docker.picked_bytes(d);
            s.docker_job(Some("Clearing"), move |bin| {
                Some(if docker::clear(bin, &chosen) {
                    (format!("Cleared {} from Docker", fmt::size(bytes)), false)
                } else {
                    ("Some of it couldn't be cleared".into(), true)
                })
            });
        }
    }
}

/// After the commands that remove apps ran in the terminal.
pub fn ran(app: &mut App, result: Result<(), String>) {
    match result {
        Ok(()) => app.say("Removed"),
        Err(why) => app.fail(why),
    }
    app.storage.read_apps();
}

// Drawing

/// Storage, in the area the files take elsewhere.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let s = &mut app.storage;
    let hits = &mut app.hits;
    let top = header(buf, area, s, th);
    let rest = Rect {
        y: top + 1,
        height: area.bottom().saturating_sub(top + 1),
        ..area
    };
    if rest.height < 2 {
        return;
    }
    // Side by side when there is room, else the details take the list's
    // place while the keys are in them.
    let (list_area, side) = if rest.width >= 72 {
        let w = (rest.width * 2 / 5).clamp(30, 56);
        let side = Rect {
            x: rest.right() - w,
            width: w,
            ..rest
        };
        (
            Rect {
                width: rest.width - w,
                ..rest
            },
            Some(side),
        )
    } else if s.inside.is_some() {
        (Rect::default(), Some(rest))
    } else {
        (rest, None)
    };
    let rows = s.rows();
    if !list_area.is_empty() {
        list(buf, list_area, s, &rows, th, hits);
    }
    if let Some(side) = side
        && let Some(id) = lines(&rows).nth(s.at(&rows)).map(|l| l.id.clone())
        && let Some(detail) = s.detail(&id)
    {
        details(buf, side, s, &detail, th, hits);
    }
}

/// How much of the disk is used, a bar of what fills it, and its legend.
/// Returns the row below.
fn header(buf: &mut Buffer, area: Rect, s: &Storage, th: &Theme) -> u16 {
    let x = area.x + 1;
    let right = area.right().saturating_sub(1);
    let w = right.saturating_sub(x);
    let mut y = area.y;
    let p = s.cleanup.progress.as_deref();
    let bytes = Category::ALL.map(|c| p.map_or(0, |p| p.bytes(c)));
    let used: u64 = bytes.iter().sum();
    let total = s.volume.total.max(1);
    let doing = match p {
        Some(p) if !s.cleanup.counted => Some(("Counting", p)),
        Some(p) if s.cleanup.clearing.is_some() => Some(("Clearing", p)),
        _ => None,
    };
    match doing {
        Some((what, p)) => {
            let after = text(buf, x, y, what, w, BOLD) + 2;
            let path = short(&p.current());
            let room = right.saturating_sub(after) as usize;
            text(
                buf,
                after,
                y,
                &fmt::ellipsize_middle(&path, room),
                room as u16,
                th.faint,
            );
        }
        None => {
            let free = format!("{} free", fmt::size(total.saturating_sub(used)));
            let line = format!("{} of {} used", fmt::size(used), fmt::size(total));
            text(buf, x, y, &line, w, BOLD);
            if fmt::width(&line) + fmt::width(&free) + 3 <= w as usize {
                text_right(buf, right, y, &free, th.dim);
            }
        }
    }
    y += 1;

    // The bar: each part's share of the disk, then the free space.
    let col = |b: u64| ((b as u128 * w as u128) / total as u128).min(w as u128) as u16;
    let mut sum = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let start = col(sum);
        sum += b;
        let style = Style::new().fg(th.parts[i]);
        for cx in start..col(sum) {
            text(buf, x + cx, y, "█", 1, style);
        }
    }
    let free = Rect::new(x + col(sum), y, w - col(sum), 1);
    if th.chrome.bg.is_some() {
        fill(buf, free, th.chrome);
    } else {
        for cx in free.left()..free.right() {
            text(buf, cx, y, "░", 1, th.faint);
        }
    }
    y += 1;

    // The legend, in the bar's order, on three rows at most: in a narrow
    // window the smallest parts give way.
    let need = |i: usize| {
        let size = fmt::size(bytes[i]);
        (2 + fmt::width(Category::ALL[i].name()) + 1 + fmt::width(&size)) as u16
    };
    // Where each part goes, as (column, row).
    let place = |shown: &[usize]| {
        let mut cx = x;
        let mut row = 0;
        let mut at = Vec::new();
        for &i in shown {
            if cx > x && cx + need(i) > right {
                row += 1;
                cx = x;
            }
            at.push((cx, row));
            cx += need(i) + 3;
        }
        at
    };
    let mut shown: Vec<usize> = (0..bytes.len()).filter(|&i| bytes[i] > 0).collect();
    while place(&shown).last().is_some_and(|&(_, row)| row > 2) {
        let Some(smallest) = shown.iter().copied().min_by_key(|&i| bytes[i]) else {
            break;
        };
        shown.retain(|&i| i != smallest);
    }
    let at = place(&shown);
    for (&i, &(cx, row)) in shown.iter().zip(&at) {
        let ly = y + row;
        text(buf, cx, ly, "■", 1, Style::new().fg(th.parts[i]));
        let name = Category::ALL[i].name();
        let end = text(
            buf,
            cx + 2,
            ly,
            name,
            right.saturating_sub(cx + 2),
            Style::new(),
        );
        let size = fmt::size(bytes[i]);
        text(
            buf,
            end + 1,
            ly,
            &size,
            right.saturating_sub(end + 1),
            th.dim,
        );
    }
    y + at.last().map_or(0, |&(_, row)| row) + 1
}

/// The rows of a section, like the list view: the selection's edge, a dot
/// for what is picked, the name, and the size on the right.
fn list(
    buf: &mut Buffer,
    area: Rect,
    s: &mut Storage,
    rows: &[Row],
    th: &Theme,
    hits: &mut Vec<(Rect, AppHit)>,
) {
    if lines(rows).next().is_none() {
        centered(buf, area, &s.empty(), th.faint);
        return;
    }
    // A blank line before each heading but the first.
    let mut shown: Vec<Option<&Row>> = Vec::new();
    for row in rows {
        if matches!(row, Row::Head(..)) && !shown.is_empty() {
            shown.push(None);
        }
        shown.push(Some(row));
    }
    let at = s.at(rows);
    let mut seen = 0;
    let sel_row = shown
        .iter()
        .position(|row| {
            if let Some(Row::Line(_)) = row {
                seen += 1;
                seen == at + 1
            } else {
                false
            }
        })
        .unwrap_or(0);
    let page = area.height as usize;
    s.page = page;
    s.scroll = app::follow(s.scroll, sel_row, page, shown.len());
    let index = |r: usize| {
        shown[..r]
            .iter()
            .filter(|row| matches!(row, Some(Row::Line(_))))
            .count()
    };
    let right = area.right().saturating_sub(1);
    for (r, row) in shown.iter().enumerate().skip(s.scroll).take(page) {
        let y = area.y + (r - s.scroll) as u16;
        match row {
            None => {}
            Some(Row::Head(title, total)) => {
                text(
                    buf,
                    area.x + 3,
                    y,
                    title,
                    area.width.saturating_sub(4),
                    th.dim,
                );
                text_right(buf, right, y, total, th.faint);
            }
            Some(Row::Line(line)) => {
                let i = index(r);
                let selected = i == at;
                let active = selected && s.inside.is_none();
                let rect = Rect::new(area.x, y, area.width, 1);
                if selected {
                    fill(buf, rect, if active { th.sel } else { th.soft });
                }
                if let (true, Some(bg)) = (active, th.sel.bg) {
                    text(buf, area.x, y, "▌", 1, th.accent.bg(bg));
                }
                dot(buf, area.x + 1, y, line.picked, th);
                let (name_style, dim) = match (active, selected) {
                    (true, _) => (th.sel.add_modifier(Modifier::BOLD), th.sel),
                    (false, true) => (BOLD, th.dim),
                    _ => (Style::new(), th.dim),
                };
                let (right_text, right_style) = if line.busy {
                    ("Clearing", th.accent)
                } else {
                    (line.right.as_str(), dim)
                };
                let right_w = fmt::width(right_text) as u16;
                text_right(buf, right, y, right_text, right_style);
                let x = area.x + 3;
                let room = right.saturating_sub(x + right_w + 2);
                let name = fmt::ellipsize_middle(&line.name, room as usize);
                let end = text(buf, x, y, &name, room, name_style);
                // Whole or not at all: half a date says nothing.
                let note_w = fmt::width(&line.note) as u16;
                if note_w > 0 && end + 2 + note_w <= x + room {
                    text(buf, end + 2, y, &line.note, note_w, dim);
                }
                hits.push((rect, AppHit::Storage(Hit::Row(i))));
                if line.picked.is_some() {
                    hits.push((Rect::new(area.x, y, 3, 1), AppHit::Storage(Hit::Pick(i))));
                }
            }
        }
    }
}

/// "●" when picked, "○" when not, nothing when it can't be.
fn dot(buf: &mut Buffer, x: u16, y: u16, picked: Option<bool>, th: &Theme) {
    match picked {
        Some(true) => text(buf, x, y, "●", 1, th.accent),
        Some(false) => text(buf, x, y, "○", 1, th.faint),
        None => x,
    };
}

/// The selected row in full: its name, what it is, and what clearing it
/// touches, line by line.
fn details(
    buf: &mut Buffer,
    area: Rect,
    s: &mut Storage,
    d: &Detail,
    th: &Theme,
    hits: &mut Vec<(Rect, AppHit)>,
) {
    let inner = Rect {
        x: area.x + 3,
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(1),
        ..area
    };
    if inner.width < 12 || inner.height < 4 {
        return;
    }
    let w = inner.width;
    let mut y = inner.y;
    for line in fmt::label_lines(&d.title, w as usize) {
        text(buf, inner.x, y, &line, w, BOLD);
        y += 1;
    }
    text(buf, inner.x, y, &d.sub, w, th.dim);
    y += 2;
    for line in wrap(&d.text, w as usize) {
        if y >= inner.bottom() {
            return;
        }
        text(buf, inner.x, y, &line, w, th.dim);
        y += 1;
    }
    if !d.text.is_empty() {
        y += 1;
    }
    let n = d.lines.len();
    if n == 0 || y >= inner.bottom() {
        return;
    }
    let h: u16 = if d.lines.iter().any(|l| !l.note.is_empty()) {
        2
    } else {
        1
    };
    let room = ((inner.bottom() - y) / h) as usize;
    let at = s.inside.map(|at| at.min(n - 1));
    s.inside = at;
    s.inside_scroll = match at {
        Some(at) => app::follow(s.inside_scroll, at, room, n),
        None => 0,
    };
    for (k, line) in d.lines.iter().enumerate().skip(s.inside_scroll).take(room) {
        let selected = at == Some(k);
        let rect = Rect::new(inner.x - 1, y, w + 2, h);
        if selected {
            fill(buf, rect, th.sel);
        }
        let dim = if selected { th.sel } else { th.dim };
        dot(buf, inner.x, y, line.picked, th);
        let right_w = fmt::width(&line.right) as u16;
        text_right(buf, inner.right(), y, &line.right, dim);
        let x = inner.x + 2;
        let room = inner.right().saturating_sub(x + right_w + 2);
        let name = fmt::ellipsize_middle(&line.name, room as usize);
        let style = if selected { th.sel } else { Style::new() };
        text(buf, x, y, &name, room, style);
        if h == 2 {
            let note = fmt::ellipsize_end(&line.note, w.saturating_sub(2) as usize);
            text(buf, x, y + 1, &note, w.saturating_sub(2), dim);
        }
        hits.push((rect, AppHit::Storage(Hit::Line(k))));
        y += h;
    }
    let below = n.saturating_sub(s.inside_scroll + room);
    if below > 0 && at.is_none() && y < area.bottom() {
        let more = format!("{below} more, Enter shows them");
        text(buf, inner.x + 2, y, &more, w.saturating_sub(2), th.faint);
    }
}

/// The top bar's name and sections, where the view switch is elsewhere.
pub fn toolbar(buf: &mut Buffer, x: u16, y: u16, right: u16, app: &mut App, th: &Theme) {
    let name_w = fmt::width(NAME) as u16;
    text(buf, x, y, NAME, name_w, BOLD);
    let sections: Vec<Section> = app.storage.sections().collect();
    let w: u16 = sections.iter().map(|s| s.label().len() as u16 + 2).sum();
    let mut sx = right.saturating_sub(w);
    if sx < x + name_w + 3 {
        return;
    }
    for section in sections {
        let label = format!(" {} ", section.label());
        let lw = label.len() as u16;
        let style = if section == app.storage.section {
            th.soft.add_modifier(Modifier::BOLD)
        } else {
            th.dim
        };
        text(buf, sx, y, &label, lw, style);
        app.hits.push((
            Rect::new(sx, y, lw, 1),
            AppHit::Storage(Hit::Section(section)),
        ));
        sx += lw;
    }
}

/// The footer: the question, a message, a running task, or the keys, with
/// what is picked on the right.
pub fn hints(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    if app.keys.open && hints::which_key(buf, area, app, th) {
        return;
    }
    let (x, y) = (area.x + 2, area.y);
    let mut right = area.right().saturating_sub(2);
    let pending = app.keys.show();
    let picked = app.storage.picked_bytes();
    let side = if !pending.is_empty() {
        Some((pending, Style::new()))
    } else if picked > 0 && app.storage.ask.is_none() {
        Some((format!("{} picked", fmt::size(picked)), th.faint))
    } else {
        None
    };
    if let Some((side, style)) = side {
        text_right(buf, right, y, &side, style);
        right = right.saturating_sub(fmt::width(&side) as u16 + 3);
    }
    let w = right.saturating_sub(x);
    let clickable = |app: &mut App, drawn: Vec<Rect>, codes: &[KeyCode]| {
        for (rect, &code) in drawn.iter().zip(codes) {
            app.hits.push((*rect, AppHit::Key(code)));
        }
    };
    if let Some(ask) = &app.storage.ask {
        let at = text(buf, x, y, &ask.text, w, Style::new()) + 3;
        let pairs = [("y", ask.yes), ("n", "Cancel")];
        let drawn = keys_at(buf, at, y, right.saturating_sub(at), &pairs, th);
        clickable(app, drawn, &[KeyCode::Char('y'), KeyCode::Char('n')]);
        return;
    }
    if let Some(status) = &app.status {
        let style = if status.error { th.error } else { Style::new() };
        let undo = app.keymap.first(Action::Undo).filter(|_| status.undo);
        let line = fmt::ellipsize_end(&status.text, w as usize);
        let end = text(buf, x, y, &line, w, style);
        if let Some(key) = undo
            && let Some(rect) = keys_at(
                buf,
                end + 3,
                y,
                right.saturating_sub(end + 3),
                &[(&key, "Undo")],
                th,
            )
            .pop()
        {
            app.hits.push((rect, AppHit::Act(Action::Undo)));
        }
        return;
    }
    if app.tasks.busy() {
        return tasks::progress(buf, x, y, w, app, th);
    }
    let pairs = app.storage.keys();
    let shown: Vec<(&str, &str)> = pairs.iter().map(|(k, l, _)| (*k, *l)).collect();
    let codes: Vec<KeyCode> = pairs.iter().map(|(_, _, code)| *code).collect();
    let drawn = keys_at(buf, x, y, w, &shown, th);
    clickable(app, drawn, &codes);
}

impl Storage {
    /// The keys the footer offers, most useful first.
    fn keys(&self) -> Vec<(&'static str, &'static str, KeyCode)> {
        let space = KeyCode::Char(' ');
        let esc = ("Esc", "Back to the list", KeyCode::Esc);
        if self.inside.is_some() {
            let pick = match self.section {
                Section::Cleanup => Some(("Space", "Pick")),
                Section::Files => Some(("Space", "Keep this one")),
                _ => None,
            };
            return pick
                .map(|(k, l)| (k, l, space))
                .into_iter()
                .chain([("j k", "Move", KeyCode::Down), esc])
                .collect();
        }
        if let (Section::Docker, Some(State::Stopped)) = (self.section, &self.docker.state) {
            return vec![
                ("c", "Start Docker", KeyCode::Char('c')),
                ("r", "Look again", KeyCode::Char('r')),
            ];
        }
        let verb = match self.section {
            Section::Cleanup | Section::Docker => "Clear",
            Section::Files => "Move to the Trash",
            Section::Apps => "Remove",
        };
        let mut keys = vec![
            ("Space", "Pick", space),
            ("c", verb, KeyCode::Char('c')),
            ("Enter", "Details", KeyCode::Enter),
            ("Tab", "Next section", KeyCode::Tab),
            ("r", "Look again", KeyCode::Char('r')),
        ];
        if let (Section::Docker, Some(State::Ready(d))) = (self.section, &self.docker.state)
            && !d.capped
            && d.can_cap
        {
            keys.insert(2, ("L", "Keep logs small", KeyCode::Char('L')));
        }
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticking_a_line_of_an_unpicked_item_picks_that_line_alone() {
        let mut s = Storage::scanned();
        s.cleanup.items = Some(Arc::new(vec![Item::deleting(&["/a", "/b", "/c"])]));
        let left_out = |s: &Storage| {
            let mut out: Vec<_> = s
                .cleanup
                .chosen()
                .into_iter()
                .flat_map(|c| c.left_out)
                .collect();
            out.sort();
            out
        };
        let tick =
            |s: &mut Storage, line: &str| s.pick_line(&Id::Item(0), &Id::Target(line.into()));

        tick(&mut s, "/b");
        assert_eq!(left_out(&s), [PathBuf::from("/a"), PathBuf::from("/c")]);
        tick(&mut s, "/a");
        assert_eq!(left_out(&s), [PathBuf::from("/c")]);
        // Unticking every line unpicks the item.
        tick(&mut s, "/a");
        tick(&mut s, "/b");
        assert!(s.cleanup.chosen().is_empty());
    }
}
