//! The scanned folder tree: every folder under the category roots, with the
//! bytes of the files directly inside it.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::thread;

use crate::df::bulk::{Dir, Kind};
use crate::df::{Category, Progress, roots};

const NONE: u32 = u32::MAX;

struct Node {
    parent: u32,
    category: Category,
    /// Inside Xcode's DerivedData or a folder marked with a CACHEDIR.TAG:
    /// build output and caches.
    build_output: bool,
    /// Bytes of the files directly inside, not counting subfolders.
    own: u64,
    /// Full path for roots, a single name otherwise.
    name: Box<[u8]>,
}

pub struct Tree {
    nodes: Vec<Node>,
}

pub(crate) fn pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        // Directory reads block in the kernel; a few extra threads keep cores busy.
        let threads = thread::available_parallelism().map_or(8, |n| n.get() + n.get() / 2);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    })
}

/// What one folder holds, from a single listing.
struct Listing {
    own: u64,
    /// Holds a CACHEDIR.TAG: tools like Cargo and pytest mark their build
    /// output and caches with one.
    cache_tag: bool,
    subdirs: Vec<(OsString, Option<Dir>)>,
}

fn list(handle: &Dir, dev: u64) -> Listing {
    let mut listing = Listing {
        own: 0,
        cache_tag: false,
        subdirs: Vec::new(),
    };
    let _ = handle.read(|entry| {
        if entry.dev != dev {
            return;
        }
        if entry.kind == Kind::Dir {
            listing
                .subdirs
                .push((entry.name.to_owned(), handle.open_child(entry.name)));
            return;
        }
        if entry.name == "CACHEDIR.TAG" {
            listing.cache_tag = true;
        }
        // A hard-linked file counts a share per link, so the links add up to
        // its size once without tracking every inode across the scan.
        let size = entry.size / entry.links.max(1) as u64;
        listing.own += size;
    });
    listing
}

struct Walk<'a> {
    nodes: Mutex<Vec<Node>>,
    progress: &'a Progress,
    dirs: AtomicU64,
}

struct Place {
    parent: u32,
    category: Category,
    build_output: bool,
    dev: u64,
}

impl<'a> Walk<'a> {
    /// Adds `path` and everything below it to the tree.
    fn dir<'s>(
        &'s self,
        scope: &rayon::Scope<'s>,
        path: PathBuf,
        name: Box<[u8]>,
        handle: Option<Dir>,
        at: Place,
    ) where
        'a: 's,
    {
        let Some(handle) = handle.or_else(|| Dir::open(&path).ok()) else {
            return;
        };
        if self.dirs.fetch_add(1, Relaxed).is_multiple_of(16) {
            self.progress.show(&path);
        }
        let listing = list(&handle, at.dev);
        drop(handle);
        self.progress.add(at.category, listing.own);
        let at = Place {
            build_output: at.build_output || listing.cache_tag,
            ..at
        };
        let index = self.push(Node {
            parent: at.parent,
            category: at.category,
            build_output: at.build_output,
            own: listing.own,
            name,
        });
        self.children(scope, &path, index, listing.subdirs, &at);
    }

    fn push(&self, node: Node) -> u32 {
        let mut nodes = self.nodes.lock().unwrap();
        nodes.push(node);
        nodes.len() as u32 - 1
    }

    /// Walks `subdirs` of the folder at `index`, placed at `at`.
    fn children<'s>(
        &'s self,
        scope: &rayon::Scope<'s>,
        path: &Path,
        index: u32,
        subdirs: Vec<(OsString, Option<Dir>)>,
        at: &Place,
    ) where
        'a: 's,
    {
        for (name, handle) in subdirs {
            let child = path.join(&name);
            let place = Place {
                parent: index,
                category: at.category,
                build_output: at.build_output || name == "DerivedData",
                dev: at.dev,
            };
            let name = name.into_vec().into_boxed_slice();
            scope.spawn(move |scope| self.dir(scope, child, name, handle, place));
        }
    }
}

impl Tree {
    /// Walks every category root.
    pub fn scan(home: &Path, progress: &Progress) -> Tree {
        let state = Walk {
            nodes: Mutex::default(),
            progress,
            dirs: AtomicU64::new(0),
        };
        let walk = &state;
        pool().scope(|scope| {
            for (root, category) in roots(home) {
                let Ok(md) = fs::metadata(&root) else {
                    continue;
                };
                let name = root.as_os_str().as_bytes().into();
                let place = Place {
                    parent: NONE,
                    category,
                    build_output: false,
                    dev: md.dev(),
                };
                scope.spawn(move |scope| walk.dir(scope, root, name, None, place));
            }
        });
        Tree {
            nodes: state.nodes.into_inner().unwrap(),
        }
    }

    /// Re-reads the folders that changed since the tree was saved. Returns
    /// false when FSEvents can't say, and a full scan is needed.
    fn find(&self, roots: &[u32], children: &Children, path: &Path) -> Option<(u32, bool)> {
        let (mut index, rest) = roots.iter().find_map(|&r| {
            let root = Path::new(OsStr::from_bytes(&self.nodes[r as usize].name));
            path.strip_prefix(root).ok().map(|rest| (r, rest))
        })?;
        for part in rest.components() {
            let name = part.as_os_str().as_bytes();
            let child = children
                .of(index)
                .iter()
                .copied()
                .find(|&c| &*self.nodes[c as usize].name == name);
            match child {
                Some(child) => index = child,
                None => return Some((index, false)),
            }
        }
        Some((index, true))
    }

    pub fn totals(&self) -> [u64; 9] {
        let mut totals = [0; 9];
        for node in self.nodes.iter() {
            totals[node.category as usize] += node.own;
        }
        totals
    }
}

/// Read-only lookups over a finished tree: folder sizes, subfolders and
/// searches by name.
pub struct Index<'a> {
    tree: &'a Tree,
    children: Children,
    roots: Vec<u32>,
    /// Bytes of each folder including everything below it.
    size: Vec<u64>,
}

impl Tree {
    pub fn index(&self) -> Index<'_> {
        let nodes = &self.nodes;
        let mut size: Vec<u64> = nodes.iter().map(|n| n.own).collect();
        // Children always come after their parent, so one backward pass
        // adds every folder into its parent.
        for i in (0..nodes.len()).rev() {
            let parent = nodes[i].parent;
            if parent != NONE {
                size[parent as usize] += size[i];
            }
        }
        Index {
            tree: self,
            children: Children::new(nodes),
            roots: (0..nodes.len() as u32)
                .filter(|&i| nodes[i as usize].parent == NONE)
                .collect(),
            size,
        }
    }
}

impl Index<'_> {
    fn at(&self, path: &Path) -> Option<u32> {
        match self.tree.find(&self.roots, &self.children, path)? {
            (index, true) => Some(index),
            _ => None,
        }
    }

    /// Size of the folder at `path`, 0 if it isn't in the tree.
    pub fn size(&self, path: &Path) -> u64 {
        self.at(path).map_or(0, |i| self.size[i as usize])
    }

    /// Subfolders of `path` with their sizes.
    pub fn subdirs(&self, path: &Path) -> Vec<(PathBuf, u64)> {
        let Some(index) = self.at(path) else {
            return Vec::new();
        };
        self.children
            .of(index)
            .iter()
            .map(|&c| {
                let name = OsStr::from_bytes(&self.tree.nodes[c as usize].name);
                (path.join(name), self.size[c as usize])
            })
            .collect()
    }

    /// Topmost folders under `bases` that `matches` accepts, given the
    /// folder's name and its parent's name. Nothing below a match is visited.
    pub fn search(
        &self,
        bases: &[PathBuf],
        matches: impl Fn(&[u8], &[u8], bool) -> bool,
    ) -> Vec<(PathBuf, u64)> {
        let nodes = &self.tree.nodes;
        // 0: outside every base, 1: inside a base, 2: inside a match.
        let mut state = vec![0u8; nodes.len()];
        for base in bases {
            if let Some(i) = self.at(base) {
                state[i as usize] = 1;
            }
        }
        let mut found = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            if node.parent != NONE {
                let inherited = state[node.parent as usize];
                state[i] = state[i].max(inherited);
            }
            if state[i] != 1 || node.parent == NONE {
                continue;
            }
            let parent = &nodes[node.parent as usize].name;
            if matches(&node.name, parent, node.build_output) {
                state[i] = 2;
                found.push((path_of(nodes, i as u32), self.size[i]));
            }
        }
        found
    }
}

fn path_of(nodes: &[Node], mut index: u32) -> PathBuf {
    let mut parts = Vec::new();
    while index != NONE {
        let node = &nodes[index as usize];
        parts.push(OsStr::from_bytes(&node.name));
        index = node.parent;
    }
    parts.iter().rev().collect()
}

/// Each folder's subfolders as one flat array (built from parent links), so
/// indexing 400k folders takes milliseconds, not a map per folder.
struct Children {
    start: Vec<u32>,
    kids: Vec<u32>,
}

impl Children {
    fn new(nodes: &[Node]) -> Children {
        let mut start = vec![0u32; nodes.len() + 1];
        for node in nodes.iter().filter(|n| n.parent != NONE) {
            start[node.parent as usize + 1] += 1;
        }
        for i in 0..nodes.len() {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut kids = vec![0u32; start[nodes.len()] as usize];
        for (i, node) in nodes.iter().enumerate() {
            if node.parent != NONE {
                let slot = &mut fill[node.parent as usize];
                kids[*slot as usize] = i as u32;
                *slot += 1;
            }
        }
        Children { start, kids }
    }

    /// Subfolders of `index`.
    fn of(&self, index: u32) -> &[u32] {
        match (
            self.start.get(index as usize),
            self.start.get(index as usize + 1),
        ) {
            (Some(&a), Some(&b)) => &self.kids[a as usize..b as usize],
            _ => &[],
        }
    }
}
