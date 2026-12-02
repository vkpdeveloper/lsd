//! The user's own files worth a second look: copies of the same file, and
//! screenshots older than three months. UI-free, like `disk`: a worker fills
//! a shared [`Search`] that the UI samples every frame.
//!
//! Only folders people put files in by hand are read (never app data or
//! code), because deleting one copy of something an app or project uses
//! breaks it. Removing moves files to the Trash, so they can be put back.

use std::collections::HashMap;
use std::fs::{self, File as FsFile};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

use crate::df::{self, tree};

/// Smaller copies are not worth a tile.
const MIN_COPY: u64 = 1_000_000;
/// Screenshots older than this count as old.
const OLD: Duration = Duration::from_secs(90 * 24 * 3600);
/// Bytes read from each end of a file before reading all of it.
const EDGE: u64 = 16 * 1024;

#[derive(Clone)]
pub struct File {
    pub path: PathBuf,
    /// Bytes on disk.
    pub size: u64,
    pub modified: SystemTime,
}

pub enum Kind {
    /// The same bytes in several places. `files[0]` is the one kept unless
    /// the user picks another.
    Copies(Vec<File>),
    Screenshot(File),
}

pub struct Entry {
    pub kind: Kind,
    /// What trashing it frees: every copy but the kept one (clones that
    /// share their blocks free nothing), or the whole screenshot.
    pub bytes: u64,
}

impl Entry {
    pub fn files(&self) -> &[File] {
        match &self.kind {
            Kind::Copies(files) => files,
            Kind::Screenshot(file) => std::slice::from_ref(file),
        }
    }

    pub fn name(&self) -> String {
        file_name(&self.files()[0].path)
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

pub struct Found {
    /// Largest first.
    pub entries: Vec<Entry>,
}

/// Live state of a search, shared between the worker and the UI.
#[derive(Default)]
pub struct Search {
    /// Files compared so far, of how many need comparing.
    pub checked: AtomicU64,
    pub total: AtomicU64,
    /// Bytes in copies found so far.
    pub copies: AtomicU64,
    found: Mutex<Option<Arc<Found>>>,
}

impl Search {
    pub fn found(&self) -> Option<Arc<Found>> {
        self.found.lock().unwrap().clone()
    }
}

/// Where people keep their own files, most deliberate first: when copies
/// match, the one in the earliest folder stays.
fn roots(home: &Path) -> Vec<PathBuf> {
    let names: &[&str] = if cfg!(target_os = "macos") {
        &["Pictures", "Documents", "Movies", "Desktop", "Downloads"]
    } else {
        &["Pictures", "Documents", "Videos", "Desktop", "Downloads"]
    };
    names.iter().map(|n| home.join(n)).collect()
}

/// Folders that belong to an app or a project, not to the person. Their
/// files go together; a copy there is not a spare.
fn skip_dir(name: &str) -> bool {
    const PACKAGES: [&str; 14] = [
        "app",
        "photoslibrary",
        "musiclibrary",
        "tvlibrary",
        "imovielibrary",
        "fcpbundle",
        "logicx",
        "band",
        "bundle",
        "framework",
        "xcodeproj",
        "xcworkspace",
        "sparsebundle",
        "lrlibrary",
    ];
    name.starts_with('.')
        || name == "node_modules"
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| PACKAGES.contains(&ext.to_ascii_lowercase().as_str()))
}

/// Not on this Mac: iCloud keeps only a placeholder until it's opened, and
/// reading it would download it.
#[cfg(target_os = "macos")]
fn dataless(md: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    md.st_flags() & SF_DATALESS != 0
}

#[cfg(not(target_os = "macos"))]
fn dataless(_md: &fs::Metadata) -> bool {
    false
}

/// Which file this is, so hard links to one file count once.
#[cfg(unix)]
fn file_key(md: &fs::Metadata, _: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (md.dev(), md.ino())
}

/// Which file this is, so hard links to one file count once. Windows tells
/// only when the file is opened.
#[cfg(windows)]
fn file_key(_: &fs::Metadata, path: &Path) -> (u64, u64) {
    crate::win::file_id(path).map_or((0, 0), |(volume, index)| (volume.into(), index))
}

fn is_screenshot(path: &Path, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let picture = [".png", ".jpg", ".jpeg", ".heic", ".mov", ".mp4"]
        .iter()
        .any(|ext| lower.ends_with(ext));
    if !picture {
        return false;
    }
    ["screenshot", "screen shot", "screen recording"]
        .iter()
        .any(|p| lower.starts_with(p))
        || marked_screenshot(path)
}

/// macOS tags every screenshot it saves, whatever the language or name.
#[cfg(target_os = "macos")]
fn marked_screenshot(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let name = c"com.apple.metadata:kMDItemIsScreenCapture";
    unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            std::ptr::null_mut(),
            0,
            0,
            libc::XATTR_NOFOLLOW,
        ) >= 0
    }
}

#[cfg(not(target_os = "macos"))]
fn marked_screenshot(_path: &Path) -> bool {
    false
}

struct Seen {
    file: File,
    len: u64,
    id: (u64, u64),
    /// Index of the root it was found under, for which copy stays.
    root: usize,
}

#[derive(Default)]
struct Walked {
    big: Vec<Seen>,
    shots: Vec<File>,
}

fn walk<'s>(
    scope: &rayon::Scope<'s>,
    dir: PathBuf,
    root: usize,
    out: &'s Mutex<Walked>,
    now: SystemTime,
) {
    let Ok(read) = fs::read_dir(&dir) else {
        return;
    };
    let entries: Vec<_> = read.flatten().collect();
    // A folder under version control is a project, not loose files.
    if entries.iter().any(|e| e.file_name() == ".git") {
        return;
    }
    let mut big = Vec::new();
    let mut shots = Vec::new();
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if kind.is_dir() {
            if !skip_dir(&name) {
                scope.spawn(move |scope| walk(scope, path, root, out, now));
            }
            continue;
        }
        if !kind.is_file() || name.starts_with('.') {
            continue;
        }
        let Ok(md) = entry.metadata() else {
            continue;
        };
        if dataless(&md) {
            continue;
        }
        let file = File {
            path,
            size: crate::sys::allocated(&md),
            modified: md.modified().unwrap_or(now),
        };
        let old = now.duration_since(file.modified).unwrap_or_default() > OLD;
        if old && is_screenshot(&file.path, &name) {
            shots.push(file.clone());
        }
        if md.len() >= MIN_COPY {
            big.push(Seen {
                id: file_key(&md, &file.path),
                file,
                len: md.len(),
                root,
            });
        }
    }
    let mut out = out.lock().unwrap();
    out.big.extend(big);
    out.shots.extend(shots);
}

fn hash_edges(path: &Path, len: u64) -> io::Result<[u8; 32]> {
    let mut f = FsFile::open(path)?;
    let mut buf = vec![0; EDGE as usize];
    let mut hasher = blake3::Hasher::new();
    let n = f.read(&mut buf)?;
    hasher.update(&buf[..n]);
    if len > EDGE * 2 {
        f.seek(SeekFrom::Start(len - EDGE))?;
        f.read_exact(&mut buf)?;
        hasher.update(&buf);
    }
    Ok(*hasher.finalize().as_bytes())
}

fn hash_all(path: &Path) -> io::Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(FsFile::open(path)?)?;
    Ok(*hasher.finalize().as_bytes())
}

/// Keeps groups of two or more, by `key`.
fn regroup<K: std::hash::Hash + Eq + Send>(
    groups: Vec<Vec<Seen>>,
    search: &Search,
    key: impl Fn(&Seen) -> Option<K> + Sync,
) -> Vec<Vec<Seen>> {
    groups
        .into_par_iter()
        .flat_map_iter(|group| {
            let mut by: HashMap<K, Vec<Seen>> = HashMap::new();
            for seen in group {
                let k = key(&seen);
                search.checked.fetch_add(1, Relaxed);
                if let Some(k) = k {
                    by.entry(k).or_default().push(seen);
                }
            }
            by.into_values().filter(|g| g.len() > 1)
        })
        .collect()
}

/// Which copy stays: the one in the most deliberate folder, then the oldest
/// (the original), then the shortest name (not "photo (1).jpg").
fn keeper_order(a: &Seen, b: &Seen) -> std::cmp::Ordering {
    a.root
        .cmp(&b.root)
        .then(a.file.modified.cmp(&b.file.modified))
        .then(
            file_name(&a.file.path)
                .len()
                .cmp(&file_name(&b.file.path).len()),
        )
}

/// Bytes only this file holds: an APFS clone shares its blocks with the
/// file it was copied from, so trashing it frees nothing.
#[cfg(target_os = "macos")]
fn private_size(file: &File) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(file.path.as_os_str().as_bytes()) else {
        return file.size;
    };
    let mut list: libc::attrlist = unsafe { std::mem::zeroed() };
    list.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    list.forkattr = libc::ATTR_CMNEXT_PRIVATESIZE;
    let mut buf = [0u8; 16];
    let ok = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut list).cast(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_NOFOLLOW,
        )
    } == 0;
    if !ok {
        return file.size;
    }
    // A u32 length, then the size.
    u64::from_ne_bytes(buf[4..12].try_into().unwrap())
}

#[cfg(not(target_os = "macos"))]
fn private_size(file: &File) -> u64 {
    file.size
}

fn search_now(search: &Search) -> Found {
    let home = df::home();
    let now = SystemTime::now();
    let walked = Mutex::new(Walked::default());
    let roots = roots(&home);
    tree::pool().scope(|scope| {
        for (i, root) in roots.into_iter().enumerate() {
            let walked = &walked;
            scope.spawn(move |scope| walk(scope, root, i, walked, now));
        }
    });
    let Walked { big, mut shots } = walked.into_inner().unwrap();

    // Same length first, then the same first and last bytes, then the same
    // everything: most files drop out before being read in full.
    let mut by_len: HashMap<u64, Vec<Seen>> = HashMap::new();
    for seen in big {
        by_len.entry(seen.len).or_default().push(seen);
    }
    let groups: Vec<Vec<Seen>> = by_len
        .into_values()
        .filter_map(|mut g| {
            // Hard links are one file under two names.
            g.sort_by_key(|s| s.id);
            g.dedup_by_key(|s| s.id);
            (g.len() > 1).then_some(g)
        })
        .collect();
    let edges: u64 = groups.iter().map(|g| g.len() as u64).sum();
    search.total.store(edges * 2, Relaxed);
    let groups =
        tree::pool().install(|| regroup(groups, search, |s| hash_edges(&s.file.path, s.len).ok()));
    // Files already ruled out need no second read.
    let left: u64 = groups.iter().map(|g| g.len() as u64).sum();
    search.total.store(edges + left, Relaxed);
    let groups = tree::pool().install(|| {
        regroup(groups, search, |s| {
            let hash = hash_all(&s.file.path).ok();
            if hash.is_some() {
                search.copies.fetch_add(s.file.size, Relaxed);
            }
            hash
        })
    });

    let mut entries: Vec<Entry> = groups
        .into_iter()
        .filter_map(|mut g| {
            g.sort_by(keeper_order);
            let files: Vec<File> = g.into_iter().map(|s| s.file).collect();
            let bytes: u64 = files[1..].iter().map(private_size).sum();
            (bytes >= MIN_COPY).then_some(Entry {
                kind: Kind::Copies(files),
                bytes,
            })
        })
        .collect();
    // A screenshot that is also a spare copy shows once, as the copy.
    let copies: std::collections::HashSet<PathBuf> = entries
        .iter()
        .flat_map(|e| e.files().iter().map(|f| f.path.clone()))
        .collect();
    shots.retain(|f| !copies.contains(&f.path));
    entries.extend(shots.into_iter().map(|file| Entry {
        bytes: file.size,
        kind: Kind::Screenshot(file),
    }));
    entries.sort_by_key(|e| std::cmp::Reverse(e.bytes));
    Found { entries }
}

/// Searches in the background. Returns immediately.
pub fn find(search: Arc<Search>) {
    thread::spawn(move || {
        let found = Arc::new(search_now(&search));
        *search.found.lock().unwrap() = Some(found);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_and_project_folders_are_skipped() {
        assert!(skip_dir("Photos Library.photoslibrary"));
        assert!(skip_dir("Xcode.app"));
        assert!(skip_dir("node_modules"));
        assert!(skip_dir(".cache"));
        assert!(!skip_dir("Trip 2024"));
        assert!(!skip_dir("v1.2"));
    }

    #[test]
    fn finds_copies_but_not_hard_links_or_lookalikes() {
        let dir = std::env::temp_dir().join(format!("bd-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::create_dir_all(dir.join("b")).unwrap();
        let data: Vec<u8> = (0..2_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut other = data.clone();
        other[1_000_000] ^= 1; // same size and edges, different middle
        fs::write(dir.join("a/photo.jpg"), &data).unwrap();
        fs::write(dir.join("b/photo (1).jpg"), &data).unwrap();
        fs::write(dir.join("b/other.jpg"), &other).unwrap();
        fs::hard_link(dir.join("a/photo.jpg"), dir.join("a/link.jpg")).unwrap();

        let walked = Mutex::new(Walked::default());
        let search = Search::default();
        let now = SystemTime::now();
        rayon::scope(|s| walk(s, dir.clone(), 0, &walked, now));
        let big = walked.into_inner().unwrap().big;
        let mut g = vec![big];
        g[0].sort_by_key(|s| s.id);
        g[0].dedup_by_key(|s| s.id);
        assert_eq!(g[0].len(), 3, "the hard link is the same file");
        let g = regroup(g, &search, |s| hash_edges(&s.file.path, s.len).ok());
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].len(), 3, "edges can't tell the lookalike apart");
        let g = regroup(g, &search, |s| hash_all(&s.file.path).ok());
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
