//! Folder sizes, like Finder's "Calculate all sizes": the logical size of
//! everything inside a folder, hidden and ignored files included.
//!
//! Walks run on a small pool of their own at a low OS priority, so they never
//! hold up the workers that draw previews and thumbnails. They are asked for
//! after each frame: the selected folder and the rows on screen first, then
//! the rest of the folder. Leaving a folder cancels its walks.

use std::collections::hash_map::Entry as Slot;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use super::app::{App, View};
use super::groups::GroupBy;
use super::work::{Listing, Msg};
use crate::entry::{self, Entry, Sort, SortKey};
use crate::sys;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Total {
    /// Logical bytes of the files inside, as Finder counts them.
    pub bytes: u64,
    /// Files, folders and links inside, not counting the folder itself.
    pub items: usize,
}

/// What a walk found.
pub struct Measured {
    /// The folder's date in the listing that asked, so it is measured again
    /// only once lsd notices a change.
    mtime: Option<SystemTime>,
    /// None for a folder on another volume, which is not walked.
    total: Option<Total>,
}

/// One folder's items, read by `read`.
#[derive(Default)]
struct Read {
    total: Total,
    /// Folders inside, still to read.
    dirs: Vec<PathBuf>,
    /// Files with more than one name, as (device, inode, size): the walk
    /// counts each once.
    links: Vec<(u64, u64, u64)>,
}

/// Reads one folder without following symlinks. Folders on another volume
/// than `dev` are counted but not entered, and unreadable items are skipped.
/// None as soon as `cancelled` says so.
fn read(dir: &Path, dev: u64, cancelled: &impl Fn() -> bool) -> Option<Read> {
    let mut read = Read::default();
    let Ok(items) = std::fs::read_dir(dir) else {
        return Some(read);
    };
    for item in items {
        if cancelled() {
            return None;
        }
        let Ok(item) = item else { continue };
        let Ok(meta) = item.metadata() else { continue };
        if meta.is_dir() {
            read.total.items += 1;
            let path = item.path();
            if sys::device(&meta) == dev && !data_volume(&path) {
                read.dirs.push(path);
            }
        } else if let Some((dev, ino)) = sys::hard_link(&meta) {
            read.links.push((dev, ino, meta.len()));
        } else {
            read.total.items += 1;
            read.total.bytes += meta.len();
        }
    }
    Some(read)
}

/// macOS mounts the data volume here with the same device number as the
/// system volume, and /Users and the rest already reach it, so walking it
/// would count all of it twice.
fn data_volume(path: &Path) -> bool {
    cfg!(target_os = "macos") && path == Path::new("/System/Volumes/Data")
}

/// A folder being measured. Every worker can read the folders inside it, so
/// one huge folder does not wait on a single thread.
struct Walk {
    id: u64,
    root: PathBuf,
    dev: u64,
    mtime: Option<SystemTime>,
    total: Total,
    seen: HashSet<(u64, u64)>,
    dirs: Vec<PathBuf>,
    /// Folders workers are reading right now, and have taken in all.
    reading: usize,
    taken: u64,
}

impl Walk {
    fn new(id: u64, root: PathBuf, dev: u64, mtime: Option<SystemTime>) -> Walk {
        Walk {
            id,
            dirs: vec![root.clone()],
            root,
            dev,
            mtime,
            total: Total::default(),
            seen: HashSet::new(),
            reading: 0,
            taken: 0,
        }
    }

    fn add(&mut self, read: Read) {
        self.total.items += read.total.items;
        self.total.bytes += read.total.bytes;
        for (dev, ino, len) in read.links {
            if self.seen.insert((dev, ino)) {
                self.total.items += 1;
                self.total.bytes += len;
            }
        }
        self.dirs.extend(read.dirs);
    }
}

/// Adds up everything under `root` on one thread, as the pool does on many.
#[cfg(test)]
fn walk(root: &Path, cancelled: impl Fn() -> bool) -> Option<Total> {
    let dev = sys::device(&std::fs::symlink_metadata(root).ok()?);
    let mut walk = Walk::new(0, root.to_path_buf(), dev, None);
    while let Some(dir) = walk.dirs.pop() {
        let read = read(&dir, dev, &cancelled)?;
        walk.add(read);
    }
    Some(walk.total)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Queued,
    Running,
    /// Its result is on the way to the UI, which clears this on arrival so
    /// the folder is not walked twice meanwhile.
    Sent,
}

/// A folder asked for, with its date in the listing.
type Ask = (PathBuf, Option<SystemTime>);

enum Task {
    Start(Ask),
    Read { walk: u64, dir: PathBuf, dev: u64 },
}

#[derive(Default)]
struct Queue {
    /// What is on screen, replaced after each frame.
    urgent: VecDeque<Ask>,
    on_screen: HashSet<PathBuf>,
    /// Everything asked for, in order.
    rest: VecDeque<Ask>,
    state: HashMap<PathBuf, State>,
    walks: Vec<Walk>,
    next_id: u64,
}

impl Queue {
    /// Folders on screen start first. Then walks under way get help, those
    /// on screen first, taking turns so a huge folder does not hold up the
    /// small ones beside it. Only then does the rest of the folder start.
    fn task(&mut self) -> Option<Task> {
        if let Some(ask) = pop_queued(&mut self.urgent, &mut self.state) {
            return Some(Task::Start(ask));
        }
        let on_screen = &self.on_screen;
        let walk = self
            .walks
            .iter_mut()
            .filter(|w| !w.dirs.is_empty())
            .min_by_key(|w| (!on_screen.contains(&w.root), w.taken));
        if let Some(walk) = walk
            && let Some(dir) = walk.dirs.pop()
        {
            walk.reading += 1;
            walk.taken += 1;
            return Some(Task::Read {
                walk: walk.id,
                dir,
                dev: walk.dev,
            });
        }
        pop_queued(&mut self.rest, &mut self.state).map(Task::Start)
    }
}

fn pop_queued(asks: &mut VecDeque<Ask>, state: &mut HashMap<PathBuf, State>) -> Option<Ask> {
    while let Some(ask) = asks.pop_front() {
        if let Some(s @ State::Queued) = state.get_mut(&ask.0) {
            *s = State::Running;
            return Some(ask);
        }
    }
    None
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    /// Bumped on leaving a folder: reads started before then stop.
    generation: AtomicU64,
}

fn worker(shared: Arc<Shared>, tx: Sender<Msg>) {
    lower_priority();
    loop {
        let (task, generation) = {
            let Ok(mut q) = shared.queue.lock() else {
                return;
            };
            loop {
                if let Some(task) = q.task() {
                    break (task, shared.generation.load(Ordering::Relaxed));
                }
                q = match shared.wake.wait(q) {
                    Ok(q) => q,
                    Err(_) => return,
                };
            }
        };
        let current = || shared.generation.load(Ordering::Relaxed) == generation;
        let done = match task {
            Task::Start((path, mtime)) => {
                let dev = |p: &Path| std::fs::symlink_metadata(p).ok().map(|m| sys::device(&m));
                let parent = path.parent().and_then(dev);
                let Ok(mut q) = shared.queue.lock() else {
                    return;
                };
                if !current() {
                    continue;
                }
                match dev(&path) {
                    // Gone, or a volume of its own (in /Volumes, say): no size.
                    Some(d) if parent.is_none_or(|p| p == d) => {
                        let id = q.next_id;
                        q.next_id += 1;
                        q.walks.push(Walk::new(id, path, d, mtime));
                        shared.wake.notify_all();
                        None
                    }
                    _ => {
                        q.state.insert(path.clone(), State::Sent);
                        Some((path, Measured { mtime, total: None }))
                    }
                }
            }
            Task::Read { walk, dir, dev } => {
                let read = read(&dir, dev, &|| !current());
                let Ok(mut q) = shared.queue.lock() else {
                    return;
                };
                // Left behind: the walk is gone.
                let (Some(read), Some(at)) = (read, q.walks.iter().position(|w| w.id == walk))
                else {
                    continue;
                };
                let w = &mut q.walks[at];
                w.reading -= 1;
                w.add(read);
                if !w.dirs.is_empty() {
                    shared.wake.notify_all();
                }
                if w.dirs.is_empty() && w.reading == 0 {
                    let w = q.walks.remove(at);
                    q.state.insert(w.root.clone(), State::Sent);
                    let measured = Measured {
                        mtime: w.mtime,
                        total: Some(w.total),
                    };
                    Some((w.root, measured))
                } else {
                    None
                }
            }
        };
        if let Some((path, measured)) = done
            && tx.send(Msg::Size(path, measured)).is_err()
        {
            return;
        }
    }
}

/// Walks only get the CPU that previews leave over. The disk is not
/// throttled: macOS's lower QoS classes made walks ten times slower.
fn lower_priority() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread's priority.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_DEFAULT, -15);
    }
    #[cfg(target_os = "linux")]
    // SAFETY: on Linux, a thread id given to setpriority sets that thread's nice value.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        libc::setpriority(libc::PRIO_PROCESS, tid, 10);
    }
}

struct Known {
    mtime: Option<SystemTime>,
    total: Option<Total>,
    /// Something inside changed since: still shown, but measured again.
    stale: bool,
}

/// Sizes re-sort the list at most this often while they arrive, so a folder of
/// thousands of small folders does not re-sort thousands of times.
const RESORT_EVERY: Duration = Duration::from_millis(250);

pub struct Sizes {
    known: HashMap<PathBuf, Known>,
    shared: Arc<Shared>,
    /// The listing whose folders were all asked for, to skip asking again.
    asked: Option<(PathBuf, usize, usize)>,
    /// When a size sort is due, and when the last one ran.
    resort: Option<Instant>,
    sorted: Instant,
    /// For `LSD_FRAME_STATS`: when this folder's first walk was asked for,
    /// and how many walks finished since.
    started: Option<(Instant, usize)>,
    filled: Vec<(usize, Duration)>,
}

impl Sizes {
    pub fn new(tx: &Sender<Msg>) -> Sizes {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
        });
        // Walks wait on the disk more than the CPU, but more than a few at a
        // time only crowd out previews.
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        for _ in 0..workers {
            let (shared, tx) = (shared.clone(), tx.clone());
            std::thread::spawn(move || worker(shared, tx));
        }
        Sizes {
            known: HashMap::new(),
            shared,
            asked: None,
            resort: None,
            sorted: Instant::now(),
            started: None,
            filled: Vec::new(),
        }
    }

    /// A folder's total once measured, even while it is measured again.
    pub fn get(&self, e: &Entry) -> Option<Total> {
        if !e.is_dir || e.is_symlink {
            return None;
        }
        self.known.get(&e.path).and_then(|k| k.total)
    }

    fn needs(&self, e: &Entry) -> bool {
        // Walking a folder on a server would take a round trip per folder.
        e.is_dir
            && !e.is_symlink
            && !crate::remote::is_remote(&e.path)
            && self
                .known
                .get(&e.path)
                .is_none_or(|k| k.stale || k.mtime != e.modified)
    }

    /// Sorts like `entry::sort`, with folders by their total. Folders not
    /// measured yet go last, after empty files.
    pub fn sort(&self, entries: &mut [Entry], sort: Sort) {
        entry::sort_with(entries, sort, |e| {
            if e.is_dir {
                self.get(e).map(|t| t.bytes)
            } else {
                Some(e.size)
            }
        });
    }

    /// Stops the walks for the folder being left.
    pub fn leave(&mut self) {
        if let Ok(mut q) = self.shared.queue.lock() {
            *q = Queue::default();
            self.shared.generation.fetch_add(1, Ordering::Relaxed);
        }
        self.asked = None;
        self.resort = None;
        self.started = None;
    }

    /// `dir` changed, so its total and those of the folders holding it are
    /// out of date.
    pub fn changed(&mut self, dir: &Path) {
        for path in dir.ancestors() {
            if let Some(k) = self.known.get_mut(path) {
                k.stale = true;
            }
        }
        self.asked = None;
    }

    /// When a size sort is waiting, for the main loop to wake up.
    pub fn resort_at(&self) -> Option<Instant> {
        self.resort
    }

    pub fn report(&self) {
        for (n, took) in &self.filled {
            let folders = if *n == 1 { "folder" } else { "folders" };
            eprintln!(
                "lsd: sizes for {n} {folders} in {:.1} ms",
                took.as_secs_f64() * 1000.0
            );
        }
    }

    fn ask(&mut self, urgent: Vec<Ask>, rest: Vec<Ask>) {
        let Ok(mut q) = self.shared.queue.lock() else {
            return;
        };
        let mut added = false;
        q.urgent.clear();
        q.on_screen = urgent.iter().map(|(path, _)| path.clone()).collect();
        for ask in urgent {
            if let Slot::Vacant(slot) = q.state.entry(ask.0.clone()) {
                slot.insert(State::Queued);
                // Also at the back, so it still runs once it scrolls away.
                q.rest.push_back(ask.clone());
                added = true;
            }
            q.urgent.push_back(ask);
        }
        for ask in rest {
            if let Slot::Vacant(slot) = q.state.entry(ask.0.clone()) {
                slot.insert(State::Queued);
                q.rest.push_back(ask);
                added = true;
            }
        }
        if added {
            self.started.get_or_insert((Instant::now(), 0));
            self.shared.wake.notify_all();
        }
    }
}

/// Asks for the sizes the screen shows, after a frame: the selected folder
/// when the preview pane shows it, and every folder of a list view or one in
/// size order, rows on screen first.
pub fn request(app: &mut App) {
    let all = app.view == View::List || by_size(app);
    let pane = app.preview && matches!(app.view, View::Icons | View::List);
    let sizes = &app.sizes;
    let mut urgent = Vec::new();
    // A folder passed over while a key is held is not worth walking.
    if pane
        && app.settle.is_none()
        && let Some(e) = app.current()
        && sizes.needs(e)
    {
        urgent.push((e.path.clone(), e.modified));
    }
    let mut rest = Vec::new();
    if all {
        let first = app.first_shown();
        let on_screen = app.visible.iter().skip(first).take(app.page);
        for &i in on_screen {
            let e = &app.list.entries[i];
            if sizes.needs(e) {
                urgent.push((e.path.clone(), e.modified));
            }
        }
        let key = (
            app.cwd.clone(),
            Rc::as_ptr(&app.list) as usize,
            app.visible.len(),
        );
        if sizes.asked.as_ref() != Some(&key) {
            rest = app
                .visible
                .iter()
                .map(|&i| &app.list.entries[i])
                .filter(|e| sizes.needs(e))
                .map(|e| (e.path.clone(), e.modified))
                .collect();
            app.sizes.asked = Some(key);
        }
    }
    app.sizes.ask(urgent, rest);
}

/// Stores a walk's result. True when the screen changes.
pub fn on_size(app: &mut App, path: PathBuf, m: Measured) -> bool {
    let sizes = &mut app.sizes;
    if let Ok(mut q) = sizes.shared.queue.lock()
        && q.state.get(&path) == Some(&State::Sent)
    {
        q.state.remove(&path);
    }
    let here = path.parent() == Some(app.cwd.as_path());
    let before = sizes.known.get(&path).map(|k| k.total);
    sizes.known.insert(
        path,
        Known {
            mtime: m.mtime,
            total: m.total,
            stale: false,
        },
    );
    if here && let Some((started, walked)) = &mut sizes.started {
        *walked += 1;
        if sizes.shared.queue.lock().is_ok_and(|q| q.state.is_empty()) {
            sizes.filled.push((*walked, started.elapsed()));
            sizes.started = None;
        }
    }
    let changed = before != Some(m.total);
    if here && changed && by_size(app) {
        app.sizes
            .resort
            .get_or_insert(app.sizes.sorted + RESORT_EVERY);
        resort_if_due(app, Instant::now());
    }
    here
}

/// Whether folder totals set the order: a size sort, or size groups.
fn by_size(app: &App) -> bool {
    app.sort.key == SortKey::Size || (app.group == GroupBy::Size && app.shows_groups())
}

/// Re-sorts and regroups by size once sizes came in and enough time passed
/// since the last time. The selected item keeps its place on screen. True
/// when it sorted.
pub fn resort_if_due(app: &mut App, now: Instant) -> bool {
    if app.sizes.resort.is_none_or(|at| at > now) {
        return false;
    }
    app.sizes.resort = None;
    app.sizes.sorted = now;
    if !by_size(app) {
        return false;
    }
    let keep = app.current().map(|e| e.path.clone());
    let offset = app.layout().place(app.sel).0.saturating_sub(app.scroll);
    if app.sort.key == SortKey::Size {
        let mut entries = app.list.entries.clone();
        app.sizes.sort(&mut entries, app.sort);
        let list = Rc::new(Listing {
            entries,
            mtime: app.list.mtime,
            sort: app.sort,
        });
        app.dirs.insert(app.cwd.clone(), list.clone());
        app.list = list;
    }
    app.rebuild();
    let at = keep.and_then(|p| {
        app.visible
            .iter()
            .position(|&i| app.list.entries[i].path == p)
    });
    if let Some(i) = at {
        app.sel = i;
        app.scroll = app.layout().place(i).0.saturating_sub(offset);
    }
    app.update_visual();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;
    use std::cell::Cell;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn hard_links_count_once_and_links_are_not_followed() {
        let tmp = TempDir::new();
        let root = tmp.path().join("root");
        fs::create_dir_all(root.join("sub/.hidden")).unwrap();
        fs::write(root.join("a"), vec![0; 1000]).unwrap();
        fs::hard_link(root.join("a"), root.join("sub/a-again")).unwrap();
        fs::write(root.join("sub/.hidden/b"), vec![0; 20]).unwrap();
        // A big folder outside, reached only through a link.
        fs::create_dir(tmp.path().join("big")).unwrap();
        fs::write(tmp.path().join("big/c"), vec![0; 5000]).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("big"), root.join("link")).unwrap();
        let link_len = fs::symlink_metadata(root.join("link")).unwrap().len();

        let total = walk(&root, || false).unwrap();
        // a, b and the link itself; folders add nothing.
        assert_eq!(total.bytes, 1000 + 20 + link_len);
        // a, sub, .hidden, b, link.
        assert_eq!(total.items, 5);
    }

    #[test]
    fn cancel_stops_a_walk() {
        let tmp = TempDir::new();
        for i in 0..50 {
            fs::write(tmp.path().join(i.to_string()), "x").unwrap();
        }
        let looks = Cell::new(0);
        let cancelled = || {
            looks.set(looks.get() + 1);
            looks.get() > 10
        };
        assert_eq!(walk(tmp.path(), cancelled), None);
        assert_eq!(looks.get(), 11);
    }

    #[test]
    fn workers_share_a_walk_and_report_each_folder() {
        let tmp = TempDir::new();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        for i in 0..20 {
            let dir = a.join(format!("d{i}/inner"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("f"), vec![0; 100]).unwrap();
        }
        fs::create_dir(&b).unwrap();
        fs::write(a.join("one"), vec![0; 7]).unwrap();
        // Counted once. Windows can't tell without opening each file, so
        // there it would count twice.
        #[cfg(unix)]
        fs::hard_link(a.join("one"), a.join("d3/inner/two")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut sizes = Sizes::new(&tx);
        sizes.ask(vec![(b.clone(), None)], vec![(a.clone(), None)]);
        let mut got = HashMap::new();
        while got.len() < 2 {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Msg::Size(path, m) => got.insert(path, m.total.unwrap()),
                _ => continue,
            };
        }
        // 20 x (d, inner, f) plus "one" once.
        assert_eq!(
            got[&a],
            Total {
                bytes: 2007,
                items: 61
            }
        );
        assert_eq!(got[&b], Total::default());
    }

    fn entry(name: &str, is_dir: bool, size: u64) -> Entry {
        Entry {
            name: name.into(),
            path: PathBuf::from("/x").join(name),
            is_dir,
            size,
            ..Entry::default()
        }
    }

    #[test]
    fn size_sort_uses_folder_totals() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut sizes = Sizes::new(&tx);
        let total = |bytes| Known {
            mtime: None,
            total: Some(Total { bytes, items: 1 }),
            stale: false,
        };
        sizes.known.insert("/x/big".into(), total(9000));
        sizes.known.insert("/x/small".into(), total(10));
        let mut entries = vec![
            entry("small", true, 640),
            entry("unknown", true, 99999),
            entry("file", false, 500),
            entry("big", true, 64),
            entry("empty", false, 0),
        ];
        let by_size = Sort {
            key: SortKey::Size,
            ..Sort::default()
        };
        sizes.sort(&mut entries, by_size);
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["big", "file", "small", "empty", "unknown"]);
    }
}
