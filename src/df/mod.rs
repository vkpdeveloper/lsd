//! What fills the disk, and what can be cleared: the Disk place's data.
//! UI-free: workers write into a shared [`Progress`] that the UI samples
//! while it draws.
//!
//! Ported from Beautiful Disk (github.com/vkpdeveloper/beautifuldisk).

pub mod clutter;
pub mod docker;
pub mod files;
pub mod uninstall;

mod access;
mod bulk;
mod history;
#[cfg(target_os = "macos")]
mod mac;
mod tree;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;

use clutter::Item;
use tree::Tree;

/// Storage knows where macOS and Linux keep caches and leftovers. On
/// Windows it stays out of sight until it knows Windows' own.
pub const AVAILABLE: bool = cfg!(unix);
pub const UNAVAILABLE: &str = "Storage isn’t on Windows yet.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Apps,
    Developer,
    Photos,
    Movies,
    Documents,
    Music,
    System,
    Caches,
    Trash,
}

impl Category {
    /// Bar order, left to right. The legend reads it row by row.
    pub const ALL: [Category; 9] = [
        Category::Apps,
        Category::Developer,
        Category::Photos,
        Category::Movies,
        Category::Documents,
        Category::Music,
        Category::System,
        Category::Caches,
        Category::Trash,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Category::Apps => "Apps",
            Category::Developer => "Developer",
            Category::Photos => "Photos",
            Category::Movies => "Movies",
            Category::Documents => "Documents",
            Category::Music => "Music",
            Category::System => "System data",
            Category::Caches => "Caches",
            Category::Trash => "Trash",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Volume {
    pub total: u64,
    pub used: u64,
}

#[cfg(windows)]
pub fn volume() -> Volume {
    let space = crate::win::system_root().and_then(|root| crate::win::disk_space(&root));
    let (total, free) = space.unwrap_or((0, 0));
    Volume {
        total,
        used: total.saturating_sub(free),
    }
}

#[cfg(unix)]
pub fn volume() -> Volume {
    let path = std::ffi::CString::new("/").unwrap();
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return Volume { total: 0, used: 0 };
    }
    let block = stat.f_frsize as u64;
    let total = stat.f_blocks as u64 * block;
    Volume {
        total,
        used: total.saturating_sub(stat.f_bavail as u64 * block),
    }
}

/// Live state of a scan or clean, shared between a worker and the UI.
#[derive(Default)]
pub struct Progress {
    bytes: [AtomicU64; 9],
    freed: AtomicU64,
    done: AtomicBool,
    current: Mutex<String>,
    /// Cleanup items, set once detection finishes after the scan.
    items: Mutex<Option<Arc<Vec<Item>>>>,
    /// Bit `i` is set while item `i` is being cleared.
    cleaning: AtomicU64,
    /// What the last clean left behind, and why.
    kept: Mutex<Vec<String>>,
}

impl Progress {
    pub fn bytes(&self, category: Category) -> u64 {
        self.bytes[category as usize].load(Relaxed)
    }

    pub fn freed(&self) -> u64 {
        self.freed.load(Relaxed)
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Relaxed)
    }

    pub fn current(&self) -> String {
        self.current.lock().unwrap().clone()
    }

    pub(crate) fn add(&self, category: Category, bytes: u64) {
        self.bytes[category as usize].fetch_add(bytes, Relaxed);
    }

    pub fn items(&self) -> Option<Arc<Vec<Item>>> {
        self.items.lock().unwrap().clone()
    }

    fn set_items(&self, items: Vec<Item>) {
        *self.items.lock().unwrap() = Some(Arc::new(items));
    }

    /// Items being cleared right now, one bit each (items past 64 never show).
    pub fn cleaning(&self) -> u64 {
        self.cleaning.load(Relaxed)
    }

    pub(crate) fn set_cleaning(&self, item: usize, on: bool) {
        let Some(bit) = 1u64.checked_shl(item as u32) else {
            return;
        };
        if on {
            self.cleaning.fetch_or(bit, Relaxed);
        } else {
            self.cleaning.fetch_and(!bit, Relaxed);
        }
    }

    pub(crate) fn start_cleaning(&self) {
        self.done.store(false, Relaxed);
        self.kept.lock().unwrap().clear();
    }

    pub(crate) fn keep(&self, why: String) {
        self.kept.lock().unwrap().push(why);
    }

    pub fn kept(&self) -> Vec<String> {
        self.kept.lock().unwrap().clone()
    }

    pub(crate) fn finish_cleaning(&self) {
        self.done.store(true, Relaxed);
    }

    pub(crate) fn set_system(&self, bytes: u64) {
        self.bytes[Category::System as usize].store(bytes, Relaxed);
    }

    pub(crate) fn remove(&self, category: Category, bytes: u64) {
        let _ = self.bytes[category as usize]
            .try_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(bytes)));
        self.freed.fetch_add(bytes, Relaxed);
    }

    /// Updates the path shown in the UI without ever blocking a worker.
    pub(crate) fn show(&self, path: &Path) {
        if let Ok(mut current) = self.current.try_lock() {
            current.clear();
            current.push_str(&path.to_string_lossy());
        }
    }

    fn finish(&self, totals: [u64; 9]) {
        for (bytes, total) in self.bytes.iter().zip(totals) {
            bytes.store(total, Relaxed);
        }
        self.done.store(true, Relaxed);
    }
}

pub fn home() -> PathBuf {
    crate::places::home_dir().unwrap_or_else(|| "/".into())
}

/// Where each category lives. System data is whatever the disk uses beyond these.
pub(crate) fn roots(home: &Path) -> Vec<(PathBuf, Category)> {
    let h = |p: &str| home.join(p);
    #[cfg(target_os = "macos")]
    let mut roots = vec![
        ("/Applications".into(), Category::Apps),
        (h("Applications"), Category::Apps),
        (h("Library/Developer"), Category::Developer),
        (h("Pictures"), Category::Photos),
        (h("Movies"), Category::Movies),
        (h("Documents"), Category::Documents),
        (h("Desktop"), Category::Documents),
        (h("Downloads"), Category::Documents),
        (h("Music"), Category::Music),
        (h("Library/Caches"), Category::Caches),
        (h(".Trash"), Category::Trash),
    ];
    // Installed software lives in /usr and /opt plus Flatpak and Snap.
    #[cfg(not(target_os = "macos"))]
    let mut roots = vec![
        ("/usr".into(), Category::Apps),
        ("/opt".into(), Category::Apps),
        ("/var/lib/flatpak".into(), Category::Apps),
        ("/snap".into(), Category::Apps),
        (h(".local/share/flatpak"), Category::Apps),
        (h("Pictures"), Category::Photos),
        (h("Videos"), Category::Movies),
        (h("Documents"), Category::Documents),
        (h("Desktop"), Category::Documents),
        (h("Downloads"), Category::Documents),
        (h("Music"), Category::Music),
        (h(".cache"), Category::Caches),
        (h(".local/share/Trash"), Category::Trash),
    ];
    for dev in clutter::EXTRA_ROOTS
        .iter()
        .chain(clutter::PROJECTS)
        .copied()
        .chain([
            ".cargo",
            ".rustup",
            ".npm",
            ".bun",
            ".gradle",
            ".m2",
            ".cocoapods",
            "Library/pnpm",
        ])
    {
        let path = h(dev);
        // ~/.cache is already the Caches root on Linux. A link to another
        // folder would count that folder twice.
        if roots.iter().all(|(root, _)| *root != path) && !path.is_symlink() {
            roots.push((path, Category::Developer));
        }
    }
    roots
}

/// Scans every category root, then looks for what can be cleared.
/// Returns immediately.
pub fn scan(progress: Arc<Progress>) {
    thread::spawn(move || {
        bulk::raise_fd_limit();
        let home = home();
        let tree = Tree::scan(&home, &progress);
        progress.finish(tree.totals());
        progress.set_items(clutter::detect(&tree.index(), &home));
    });
}
