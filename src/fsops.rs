//! File operations used by the browser, with Finder semantics: nothing is ever
//! overwritten, and name clashes get Finder names instead.

#[cfg(any(target_os = "macos", test))]
mod ds_store;
mod trash;

#[cfg(unix)]
use std::ffi::CString;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

/// What the Trash is called here.
pub const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

/// Moves an item to the Trash (macOS), the freedesktop trash (Linux) or the
/// Recycle Bin (Windows). Returns where it went, so it can be put back.
pub fn trash(path: &Path) -> io::Result<PathBuf> {
    trash::trash_item(path).map_err(|err| about(path, err))
}

/// Whether `dir` is a user's folder in a Windows Recycle Bin, where items
/// have made-up names and their real ones are kept beside them.
pub fn is_recycle_bin(dir: &Path) -> bool {
    cfg!(windows)
        && dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("$Recycle.Bin"))
}

/// Whether an entry of a Trash folder is something put in the Trash, not the
/// system's own bookkeeping: Finder's .DS_Store, or the Recycle Bin's `$I`
/// records and desktop.ini.
pub fn listed_in_trash(name: &OsStr) -> bool {
    if cfg!(windows) {
        name.as_encoded_bytes().starts_with(b"$R")
    } else {
        name != ".DS_Store"
    }
}

/// The user's own folder in the Recycle Bin of the drive at `root`.
#[cfg(windows)]
pub fn recycle_bin(root: &Path) -> Option<PathBuf> {
    Some(root.join("$Recycle.Bin").join(crate::win::user_sid()?))
}

/// Call after moving an item back out of the Trash: on Linux this drops its
/// .trashinfo file, so the Trash no longer lists it.
pub fn untrashed(trashed: &Path) {
    trash::forget(trashed);
}

/// Where an item in the Trash came from, when that is known: from its
/// .trashinfo file on Linux, and on macOS from lsd's own record of what it
/// trashed or from Finder's Put Back record.
pub fn origin(trashed: &Path) -> Option<PathBuf> {
    // A record is only trusted with a full path that stays where it says.
    trash::origin(trashed).filter(|path| {
        path.is_absolute()
            && path.file_name().is_some()
            && !path.components().any(|c| c == Component::ParentDir)
    })
}

/// Moves an item out of the Trash to `origin`, making its folder again if
/// it is gone, as Finder does. When the name is taken there, the item gets
/// the next free one ("a 2.txt"), like any move: nothing is overwritten.
/// Returns where it went.
pub fn put_back(trashed: &Path, origin: &Path) -> io::Result<PathBuf> {
    let (Some(dir), Some(name)) = (origin.parent(), origin.file_name()) else {
        return Err(invalid("This item can't be put back."));
    };
    let meta = fs::symlink_metadata(trashed).map_err(|err| about(trashed, err))?;
    fs::create_dir_all(dir).map_err(|err| about(trashed, err))?;
    let (stem, ext) = split_name(name, meta.is_dir());
    let dest = first_free(
        dir,
        |n| numbered(stem, ext, n),
        |dest| move_to(trashed, dest),
    )
    .map_err(|err| about(trashed, err))?;
    untrashed(trashed);
    Ok(dest)
}

/// Copies items into `dest_dir`. Copying into the item's own folder gives
/// Finder names ("a copy.txt", "a copy 2.txt"); a clash in another folder
/// gives "a 2.txt". Folders are copied recursively, keeping permissions and
/// modified times, and symlinks are copied as links. Returns the new paths.
/// An item stopped or failed partway is removed, so it is never left half copied.
pub fn copy_into(srcs: &[PathBuf], dest_dir: &Path, watch: &mut Watch) -> io::Result<Vec<PathBuf>> {
    let dest_real = dunce::canonicalize(dest_dir)?;
    srcs.iter()
        .map(|src| copy_one(src, dest_dir, &dest_real, watch).map_err(|err| about(src, err)))
        .collect()
}

/// Moves items into `dest_dir`, renaming on clashes ("a 2.txt"). Returns the new paths.
/// An item already in `dest_dir` stays where it is.
pub fn move_into(srcs: &[PathBuf], dest_dir: &Path, watch: &mut Watch) -> io::Result<Vec<PathBuf>> {
    let dest_real = dunce::canonicalize(dest_dir)?;
    srcs.iter()
        .map(|src| move_one(src, dest_dir, &dest_real, watch).map_err(|err| about(src, err)))
        .collect()
}

/// How much there is to copy, or how much was copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    /// Files and symlinks. Folders are not counted.
    pub files: u64,
}

/// How far a copy or move has got.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: Size,
    /// All there is to copy, when it could be measured in time.
    pub total: Option<Size>,
    /// The name of the file being copied.
    pub file: String,
}

/// Follows a copy or a move: `report` hears how far it got at the start of
/// every file and after every chunk of one (small files in a folder, copied
/// several at a time, as each ends), and stops it by returning false.
pub struct Watch<'a> {
    pub progress: Progress,
    report: Box<dyn FnMut(&Progress) -> bool + 'a>,
    stopped: bool,
}

/// Files are copied this much at a time, so a large one reports as it goes
/// and can be stopped partway.
const CHUNK: u64 = 4 << 20;

/// What macOS reads and writes at a time when it can't clone. std's
/// io::copy goes 8 KB at a time there, which took twice as long; past 1 MB
/// it was no faster.
#[cfg(target_os = "macos")]
const BUFFER: u64 = 1 << 20;

/// Small files in a folder are copied on this many threads at once. In tests,
/// 20,000 small files copied 2 to 3 times as fast, and 4 threads already got
/// most of that.
const THREADS: usize = 8;

/// How many small files a folder copy collects before it copies them, so a
/// huge tree is never all held in memory.
const BATCH: usize = 1024;

/// Hears the bytes of a file as they are copied, and stops the copy by failing.
type Wrote<'a> = &'a mut dyn FnMut(u64) -> io::Result<()>;

impl<'a> Watch<'a> {
    pub fn new(report: impl FnMut(&Progress) -> bool + 'a) -> Watch<'a> {
        Watch {
            progress: Progress::default(),
            report: Box::new(report),
            stopped: false,
        }
    }

    /// Nobody is watching, and nothing stops.
    pub fn quiet() -> Watch<'static> {
        Watch::new(|_| true)
    }

    /// Whether `report` said to stop. Once it has, it stays stopped.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Reports, and returns false once told to stop.
    pub fn go_on(&mut self) -> bool {
        if !self.stopped && !(self.report)(&self.progress) {
            self.stopped = true;
        }
        !self.stopped
    }

    fn tell(&mut self) -> io::Result<()> {
        if self.go_on() {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."))
        }
    }

    pub(crate) fn start_file(&mut self, path: &Path) -> io::Result<()> {
        self.progress.file = file_name(path);
        self.tell()
    }

    /// A file copied off this thread is done, all `bytes` of it.
    fn copied(&mut self, path: &Path, bytes: u64) -> io::Result<()> {
        self.progress.file = file_name(path);
        self.file_done(bytes);
        self.tell()
    }

    fn wrote(&mut self, bytes: u64) -> io::Result<()> {
        self.progress.done.bytes += bytes;
        self.tell()
    }

    /// A file is done, with `bytes` more than `wrote` already counted.
    pub(crate) fn file_done(&mut self, bytes: u64) {
        self.progress.done.bytes += bytes;
        self.progress.done.files += 1;
    }
}

/// What copying `paths` takes: their bytes and files, inside folders too,
/// symlinks not followed, the way the copy counts them. Gives up with None at
/// `until`, so a huge tree doesn't hold up the copy, or when `watch` says to
/// stop. What can't be read isn't counted; the copy itself reports it.
pub fn measure(paths: &[PathBuf], until: Instant, watch: &mut Watch) -> Option<Size> {
    let mut size = Size::default();
    let mut dirs = Vec::new();
    let mut seen = 0u32;
    let mut count = |path: PathBuf, meta: &Metadata, dirs: &mut Vec<PathBuf>| {
        let kind = meta.file_type();
        if kind.is_dir() {
            dirs.push(path);
        } else if kind.is_file() {
            size.bytes += meta.len();
            size.files += 1;
        } else if kind.is_symlink() {
            size.files += 1;
        }
    };
    for path in paths {
        if let Ok(meta) = fs::symlink_metadata(path) {
            count(path.clone(), &meta, &mut dirs);
        }
    }
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if let Ok(meta) = entry.metadata() {
                count(entry.path(), &meta, &mut dirs);
            }
            seen += 1;
            if seen.is_multiple_of(256) && (Instant::now() >= until || !watch.go_on()) {
                return None;
            }
        }
    }
    Some(size)
}

/// Whether moving `src` into `dest_dir` means copying it. A move within one
/// volume is a rename, which is instant.
#[cfg(unix)]
pub fn crosses_devices(src: &Path, dest_dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(src), fs::metadata(dest_dir)) {
        (Ok(a), Ok(b)) => a.dev() != b.dev(),
        _ => false,
    }
}

/// Whether moving `src` into `dest_dir` means copying it. A move within one
/// volume is a rename, which is instant.
#[cfg(windows)]
pub fn crosses_devices(src: &Path, dest_dir: &Path) -> bool {
    let root = |path: &Path| {
        std::path::absolute(path)
            .ok()
            .and_then(|p| crate::win::volume_root(&p))
    };
    match (src.parent().and_then(root), root(dest_dir)) {
        (Some(a), Some(b)) => !a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
        _ => false,
    }
}

/// Characters a name can't have: the path separators, and on Windows the
/// drive and stream separator and the others Windows reserves.
pub(crate) const NOT_IN_NAMES: &[char] = if cfg!(windows) {
    &['/', '\\', ':', '*', '?', '"', '<', '>', '|', '\0']
} else {
    &['/', '\0']
};

/// Renames in place. Refuses to overwrite an existing item.
pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    if new_name.is_empty() || new_name == "." || new_name == ".." || new_name.contains(NOT_IN_NAMES)
    {
        return Err(invalid("That name can't be used."));
    }
    let Some(old_name) = path.file_name() else {
        return Err(invalid("This item can't be renamed."));
    };
    if old_name == new_name {
        return Ok(path.to_path_buf());
    }
    let dest = path.with_file_name(new_name);
    match rename_noreplace(path, &dest) {
        // On some case-insensitive volumes (exFAT, FAT) "a.txt" -> "A.txt"
        // clashes with itself. That is a rename, not an overwrite.
        Err(err)
            if err.kind() == io::ErrorKind::AlreadyExists
                && old_name.to_string_lossy().to_lowercase() == new_name.to_lowercase()
                && same_file(path, &dest) =>
        {
            fs::rename(path, &dest)?
        }
        result => result?,
    }
    Ok(dest)
}

/// Moves `src` to exactly `dest`, which must not exist yet, across volumes too.
pub fn move_to(src: &Path, dest: &Path) -> io::Result<()> {
    move_item(src, dest, &mut Watch::quiet())
}

fn move_item(src: &Path, dest: &Path, watch: &mut Watch) -> io::Result<()> {
    match rename_noreplace(src, dest) {
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            copy_then_remove(src, dest, watch)
        }
        result => result,
    }
}

/// A move to another volume. Stopped or failed while copying, the original
/// stays whole and the copy goes.
fn copy_then_remove(src: &Path, dest: &Path, watch: &mut Watch) -> io::Result<()> {
    let meta = fs::symlink_metadata(src)?;
    // Another volume, so cloning can't work.
    copy_item(src, dest, &meta, false, watch)?;
    if meta.is_dir() {
        fs::remove_dir_all(src)
    } else {
        fs::remove_file(src)
    }
}

/// Creates "untitled folder" (or "untitled folder 2", ...) in `dir`.
pub fn new_folder(dir: &Path) -> io::Result<PathBuf> {
    first_free(
        dir,
        |n| numbered(b"untitled folder", b"", n),
        |dest| fs::create_dir(dest),
    )
}

/// Opens with the default app, as a double click in Explorer does.
#[cfg(windows)]
pub fn open(path: &Path) -> io::Result<()> {
    crate::win::shell_open(&std::path::absolute(path)?)
}

/// Shows the item selected in Explorer.
#[cfg(windows)]
pub fn reveal(path: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    let path = std::path::absolute(path)?;
    // Explorer reads its own command line: the path is quoted after the
    // comma, and Windows names can't hold a quote.
    let arg = format!("/select,\"{}\"", path.display());
    launch(Command::new("explorer.exe").raw_arg(arg))
}

/// Opens with the default app, detached and silent.
#[cfg(unix)]
pub fn open(path: &Path) -> io::Result<()> {
    #[cfg(not(target_os = "macos"))]
    need_desktop()?;
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // Absolute, so a name starting with "-" is never read as an option.
    launch(Command::new(opener).arg(std::path::absolute(path)?))
}

/// Shows the item selected in Finder (macOS) or the system file manager (Linux).
#[cfg(unix)]
pub fn reveal(path: &Path) -> io::Result<()> {
    let path = std::path::absolute(path)?;
    #[cfg(target_os = "macos")]
    {
        launch(Command::new("open").arg("-R").arg(path))
    }
    #[cfg(not(target_os = "macos"))]
    {
        need_desktop()?;
        reveal_freedesktop(&path)
    }
}

/// Linux opens things through the desktop. Without one (over SSH, on a
/// console) xdg-open can only fail, and it would fail out of sight.
#[cfg(all(unix, not(target_os = "macos")))]
fn need_desktop() -> io::Result<()> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some() {
        Ok(())
    } else {
        Err(io::Error::other("There's no desktop here to open it in."))
    }
}

/// An error as people should read it: lsd's own messages as written, the
/// system's without Rust's "(os error 13)".
pub fn describe(err: &io::Error) -> String {
    if err.raw_os_error().is_none() && err.get_ref().is_none() {
        // Only a kind, which reads "permission denied".
        let text = err.kind().to_string();
        let mut chars = text.chars();
        return match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => text,
        };
    }
    let text = err.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

fn copy_one(
    src: &Path,
    dest_dir: &Path,
    dest_real: &Path,
    watch: &mut Watch,
) -> io::Result<PathBuf> {
    let (src_real, name) = locate(src)?;
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() && dest_real.starts_with(&src_real) {
        return Err(invalid("A folder can't be copied into itself."));
    }
    let (stem, ext) = split_name(name, meta.is_dir());
    let copy = |dest: &Path| copy_item(src, dest, &meta, true, watch);
    if src_real.parent() == Some(dest_real) {
        first_free(dest_dir, |n| copy_name(stem, ext, n), copy)
    } else {
        first_free(dest_dir, |n| numbered(stem, ext, n), copy)
    }
}

fn move_one(
    src: &Path,
    dest_dir: &Path,
    dest_real: &Path,
    watch: &mut Watch,
) -> io::Result<PathBuf> {
    let (src_real, name) = locate(src)?;
    // Like dropping an item on the folder it is already in: nothing to do.
    if src_real.parent() == Some(dest_real) {
        return Ok(src.to_path_buf());
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() && dest_real.starts_with(&src_real) {
        return Err(invalid("A folder can't be moved into itself."));
    }
    let (stem, ext) = split_name(name, meta.is_dir());
    first_free(
        dest_dir,
        |n| numbered(stem, ext, n),
        |dest| move_item(src, dest, watch),
    )
}

/// The item's real path (its folder resolved, the item itself not followed,
/// so a symlink stays a symlink) and its name.
fn locate(path: &Path) -> io::Result<(PathBuf, &OsStr)> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid("This item can't be moved or copied."))?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    Ok((dunce::canonicalize(parent)?.join(name), name))
}

/// Tries `dir/name(1)`, `dir/name(2)`, ... until `create` succeeds. `create`
/// must fail with `AlreadyExists` instead of replacing anything, which makes
/// choosing the name and creating the item a single atomic step.
fn first_free(
    dir: &Path,
    name: impl Fn(u32) -> OsString,
    mut create: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let mut n = 1;
    loop {
        let dest = dir.join(name(n));
        match create(&dest) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => n += 1,
            result => return result.map(|()| dest),
        }
    }
}

/// Splits "photo.jpg" into ("photo", ".jpg"). Folders keep their whole name,
/// since a dot in a folder name ("v1.2", "node-18.0") is rarely an extension.
pub(crate) fn split_name(name: &OsStr, is_dir: bool) -> (&[u8], &[u8]) {
    let bytes = name.as_encoded_bytes();
    match bytes.iter().rposition(|&b| b == b'.') {
        // A leading dot (".bashrc") starts the name, not an extension.
        Some(dot) if dot > 0 && !is_dir => bytes.split_at(dot),
        _ => (bytes, &[]),
    }
}

/// "a.txt", "a 2.txt", "a 3.txt", ...
pub(crate) fn numbered(stem: &[u8], ext: &[u8], n: u32) -> OsString {
    let mut name = stem.to_vec();
    if n > 1 {
        name.extend_from_slice(format!(" {n}").as_bytes());
    }
    name.extend_from_slice(ext);
    crate::sys::os_string(name)
}

/// "a copy.txt", "a copy 2.txt", ... Copying "a copy.txt" continues the
/// sequence ("a copy 2.txt") instead of giving "a copy copy.txt", like Finder.
pub(crate) fn copy_name(stem: &[u8], ext: &[u8], n: u32) -> OsString {
    let base = strip_copy_suffix(stem);
    let mut name = base.to_vec();
    name.extend_from_slice(b" copy");
    numbered(&name, ext, n)
}

/// "a copy" and "a copy 7" -> "a"; anything else is returned unchanged.
fn strip_copy_suffix(stem: &[u8]) -> &[u8] {
    let digits = stem.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    let rest = &stem[..stem.len() - digits];
    let rest = if digits > 0 {
        match rest.strip_suffix(b" ") {
            Some(rest) => rest,
            None => return stem,
        }
    } else {
        rest
    };
    match rest.strip_suffix(b" copy") {
        Some(base) if !base.is_empty() => base,
        _ => stem,
    }
}

/// Copies `src` to `dest`, which must not exist yet; if it does, fails with
/// `AlreadyExists` and leaves it alone. A folder that fails partway is
/// removed. `clones` is false when cloning can't work, across volumes.
fn copy_item(
    src: &Path,
    dest: &Path,
    meta: &Metadata,
    clones: bool,
    watch: &mut Watch,
) -> io::Result<()> {
    let clones = AtomicBool::new(clones);
    if !meta.is_dir() {
        return copy_leaf(src, dest, meta, &clones, watch);
    }
    fs::create_dir(dest)?;
    copy_dir(src, dest, meta, &clones, watch).inspect_err(|_| {
        let _ = fs::remove_dir_all(dest);
    })
}

/// Fills the new, empty folder `dest` with the contents of `src`. Small files
/// are most of the time a big tree takes, so they are collected and copied
/// several at a time; a large one is copied as it is found, a chunk at a
/// time, so it reports as it goes. `clones` says whether to try cloning.
fn copy_dir(
    src: &Path,
    dest: &Path,
    meta: &Metadata,
    clones: &AtomicBool,
    watch: &mut Watch,
) -> io::Result<()> {
    let mut batch = Batch {
        files: Vec::new(),
        dirs: Vec::new(),
        clones,
    };
    batch.walk(src, dest, meta, watch)?;
    batch.copy(watch)
}

/// The small files and links of a folder copy waiting to be copied, and the
/// folders whose contents have all been found.
struct Batch<'a> {
    files: Vec<Leaf>,
    /// Each after the folders inside it.
    dirs: Vec<(PathBuf, Metadata)>,
    clones: &'a AtomicBool,
}

struct Leaf {
    from: PathBuf,
    to: PathBuf,
    meta: Metadata,
}

impl Batch<'_> {
    /// Makes the folders of `src` inside `dest` and finds what goes in them.
    fn walk(
        &mut self,
        src: &Path,
        dest: &Path,
        meta: &Metadata,
        watch: &mut Watch,
    ) -> io::Result<()> {
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            let (from, to) = (entry.path(), dest.join(entry.file_name()));
            let kind = meta.file_type();
            if kind.is_dir() {
                fs::create_dir(&to)?;
                self.walk(&from, &to, &meta, watch)?;
            } else if kind.is_file() && meta.len() > CHUNK {
                copy_leaf(&from, &to, &meta, self.clones, watch)?;
            } else if kind.is_file() || kind.is_symlink() {
                self.files.push(Leaf { from, to, meta });
                if self.files.len() >= BATCH {
                    self.copy(watch)?;
                }
            }
            // Sockets, pipes and devices are skipped: they are endpoints, not
            // content, and reading one could block forever.
        }
        self.dirs.push((dest.to_path_buf(), meta.clone()));
        Ok(())
    }

    /// Copies the files found so far on up to THREADS threads, then gives
    /// the folders found so far their times and permissions.
    fn copy(&mut self, watch: &mut Watch) -> io::Result<()> {
        let files = std::mem::take(&mut self.files);
        let (next, stop) = (AtomicUsize::new(0), AtomicBool::new(false));
        let mut failed = None;
        thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            for _ in 0..THREADS.min(files.len()) {
                let (tx, files, next, stop, clones) =
                    (tx.clone(), &files, &next, &stop, self.clones);
                scope.spawn(move || {
                    while !stop.load(Ordering::Relaxed)
                        && let Some(leaf) = files.get(next.fetch_add(1, Ordering::Relaxed))
                    {
                        // Small enough that a stop can wait for the whole file.
                        let copied =
                            copy_file(&leaf.from, &leaf.to, &leaf.meta, clones, &mut |_| Ok(()));
                        let _ = tx.send((leaf, copied));
                    }
                });
            }
            drop(tx);
            // `watch` hears each file here, on its own thread.
            for (leaf, copied) in rx {
                if failed.is_some() {
                    continue;
                }
                let bytes = if leaf.meta.is_file() {
                    leaf.meta.len()
                } else {
                    0
                };
                if let Err(err) = copied.and_then(|_| watch.copied(&leaf.from, bytes)) {
                    failed = Some(err);
                    stop.store(true, Ordering::Relaxed);
                }
            }
        });
        if let Some(err) = failed {
            return Err(err);
        }
        // Last, so a read-only folder can still be filled, and the writes
        // into it don't bump its modified time. One handle for both, because
        // the new permissions may not let us open it again.
        for (dir, meta) in self.dirs.drain(..) {
            let dir = open_dir(&dir)?;
            dir.set_times(times(&meta)?)?;
            dir.set_permissions(meta.permissions())?;
        }
        Ok(())
    }
}

/// Copies a file, or a symlink as a link, to `dest`, which must not exist,
/// telling `watch` as it goes.
fn copy_leaf(
    src: &Path,
    dest: &Path,
    meta: &Metadata,
    clones: &AtomicBool,
    watch: &mut Watch,
) -> io::Result<()> {
    watch.start_file(src)?;
    let cloned = copy_file(src, dest, meta, clones, &mut |n| watch.wrote(n))?;
    watch.file_done(cloned);
    Ok(())
}

/// Copies a file, or a symlink as a link, to `dest`, which must not exist,
/// keeping its permissions and times. `wrote` hears each chunk as it is
/// copied and stops the copy by failing; a file stopped or failed partway is
/// removed. Returns the bytes `wrote` didn't hear: all of them for a clone,
/// which is instant, and none otherwise.
fn copy_file(
    src: &Path,
    dest: &Path,
    meta: &Metadata,
    clones: &AtomicBool,
    wrote: Wrote,
) -> io::Result<u64> {
    let kind = meta.file_type();
    if clone_file(src, dest, clones)? {
        // Symlinks count as files of no bytes, the way `measure` counts them.
        return Ok(if kind.is_file() { meta.len() } else { 0 });
    }
    if kind.is_symlink() {
        let target = fs::read_link(src)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, dest)?;
        #[cfg(windows)]
        if std::os::windows::fs::FileTypeExt::is_symlink_dir(&kind) {
            std::os::windows::fs::symlink_dir(target, dest)?;
        } else {
            std::os::windows::fs::symlink_file(target, dest)?;
        }
        return Ok(0);
    }
    if !kind.is_file() {
        return Err(invalid("Special files can't be copied."));
    }
    let from = File::open(src)?;
    let mut to = File::options();
    to.write(true).create_new(true);
    #[cfg(unix)]
    to.mode(0o600);
    let mut to = to.open(dest)?;
    copy_data(&from, &mut to, meta.len(), wrote)
        .and_then(|()| to.set_times(times(meta)?))
        .and_then(|()| to.set_permissions(meta.permissions()))
        .inspect_err(|_| {
            let _ = fs::remove_file(dest);
        })?;
    Ok(0)
}

/// Copies the contents a chunk at a time, telling `wrote` after each. Each
/// chunk is a copy_file_range, which shares blocks on Btrfs and XFS.
#[cfg(not(target_os = "macos"))]
fn copy_data(from: &File, to: &mut File, _len: u64, wrote: Wrote) -> io::Result<()> {
    loop {
        let n = io::copy(&mut Read::take(from, CHUNK), to)?;
        if n == 0 {
            return Ok(());
        }
        wrote(n)?;
    }
}

/// Copies the contents a chunk at a time, telling `wrote` after each.
#[cfg(target_os = "macos")]
fn copy_data(from: &File, to: &mut File, len: u64, wrote: Wrote) -> io::Result<()> {
    use std::io::Write;
    // No bigger than the file, so thousands of small ones don't each fill a
    // megabyte with zeros first.
    let mut buf = vec![0; len.clamp(16 << 10, BUFFER) as usize];
    loop {
        let mut chunk = Read::take(from, CHUNK);
        let mut n = 0;
        loop {
            match chunk.read(&mut buf) {
                Ok(0) => break,
                Ok(got) => {
                    to.write_all(&buf[..got])?;
                    n += got as u64;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        if n == 0 {
            return Ok(());
        }
        wrote(n)?;
    }
}

/// Clones a file or symlink on APFS: instant, shares blocks, and keeps all
/// metadata. Returns false when the volume can't clone (not APFS, or `dest`
/// is on another volume), and clears `clones` so the rest of the copy doesn't
/// try again. std::fs::copy also clones, but it would replace an existing `dest`.
#[cfg(target_os = "macos")]
fn clone_file(src: &Path, dest: &Path, clones: &AtomicBool) -> io::Result<bool> {
    const CLONE_NOFOLLOW: u32 = 0x0001;
    if !clones.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let (src, dest) = (c_path(src)?, c_path(dest)?);
    // SAFETY: both are valid NUL-terminated paths.
    if unsafe { libc::clonefile(src.as_ptr(), dest.as_ptr(), CLONE_NOFOLLOW) } == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ENOTSUP | libc::EXDEV) => {
            clones.store(false, Ordering::Relaxed);
            Ok(false)
        }
        _ => Err(err),
    }
}

/// Linux has no clonefile. copy_data's copy_file_range shares blocks instead,
/// where the file system can.
#[cfg(not(target_os = "macos"))]
fn clone_file(_src: &Path, _dest: &Path, _clones: &AtomicBool) -> io::Result<bool> {
    Ok(false)
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// A folder (or file), opened to set its times and permissions.
#[cfg(unix)]
pub(crate) fn open_dir(dir: &Path) -> io::Result<File> {
    File::open(dir)
}

/// A folder (or file), opened to set its times and attributes. Windows
/// opens folders only with backup semantics.
#[cfg(windows)]
pub(crate) fn open_dir(dir: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    File::options()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)
}

fn times(meta: &Metadata) -> io::Result<FileTimes> {
    Ok(FileTimes::new()
        .set_accessed(meta.accessed()?)
        .set_modified(meta.modified()?))
}

/// Renames without ever replacing `to`; fails with `AlreadyExists` if it exists.
#[cfg(target_os = "macos")]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are valid NUL-terminated paths.
    if unsafe { libc::renamex_np(from_c.as_ptr(), to_c.as_ptr(), libc::RENAME_EXCL) } == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // Some network and FAT volumes can't do an exclusive rename.
        Some(libc::ENOTSUP) => rename_checked(from, to),
        _ => Err(err),
    }
}

/// Renames without ever replacing `to`; fails with `AlreadyExists` if it exists.
#[cfg(windows)]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    crate::win::rename_noreplace(from, to)
}

/// Renames without ever replacing `to`; fails with `AlreadyExists` if it exists.
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let (from_c, to_c) = (c_path(from)?, c_path(to)?);
    // The raw syscall, since musl (which the release builds link) has no
    // renameat2 wrapper, and neither does glibc before 2.28.
    // SAFETY: both are valid NUL-terminated paths, relative to the working directory.
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // EINVAL: the file system doesn't support the flag (some network and
        // FUSE ones). ENOSYS: a kernel older than 3.15.
        Some(libc::EINVAL | libc::ENOSYS) => rename_checked(from, to),
        _ => Err(err),
    }
}

/// For volumes without an atomic no-replace rename: check, then rename. Another
/// process could create `to` in between, but this is the best those volumes allow.
#[cfg(unix)]
fn rename_checked(from: &Path, to: &Path) -> io::Result<()> {
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from_raw_os_error(libc::EEXIST)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(windows)]
fn same_file(a: &Path, b: &Path) -> bool {
    use crate::win::file_id;
    file_id(a).is_some_and(|a| file_id(b) == Some(a))
}

/// Starts a helper without blocking and without touching the terminal, which
/// the browser owns: no stdio, and its own process group so keys typed in the
/// terminal (Ctrl-C) never reach it. A thread reaps it so it can't linger as
/// a zombie.
fn launch(cmd: &mut Command) -> io::Result<()> {
    let mut child = quiet(cmd).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn quiet(cmd: &mut Command) -> &mut Command {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    cmd.process_group(0);
    // No console of its own, and Ctrl-C in lsd's never reaches it.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(cmd, crate::win::DETACHED);
    cmd
}

/// Asks the file manager over D-Bus to show the item selected. The call can
/// wait on a file manager starting up, so it runs on its own thread, which
/// opens the parent folder instead if nobody answers.
#[cfg(all(unix, not(target_os = "macos")))]
fn reveal_freedesktop(path: &Path) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("/")).to_path_buf();
    let uri = format!(
        "file://{}",
        percent_encode(path.as_os_str().as_encoded_bytes())
    );
    let mut cmd = if has_command("gdbus") {
        let mut cmd = Command::new("gdbus");
        cmd.args([
            "call",
            "--session",
            "--dest=org.freedesktop.FileManager1",
            "--object-path=/org/freedesktop/FileManager1",
            "--method=org.freedesktop.FileManager1.ShowItems",
            // The URI is percent-encoded, so it can't contain a quote.
            &format!("['{uri}']"),
            "",
        ]);
        cmd
    } else if has_command("dbus-send") {
        let mut cmd = Command::new("dbus-send");
        cmd.args([
            "--session",
            "--print-reply",
            "--dest=org.freedesktop.FileManager1",
            "--type=method_call",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{uri}"),
            "string:",
        ]);
        cmd
    } else {
        return open(&parent);
    };
    let mut child = quiet(&mut cmd).spawn()?;
    std::thread::spawn(move || {
        if !child.wait().is_ok_and(|status| status.success()) {
            let _ = open(&parent);
        }
    });
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn has_command(name: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
}

/// URL-style escaping for file URIs and trashinfo paths: every byte except
/// letters, digits, "-._~" and "/" becomes %XX.
#[cfg(all(unix, any(not(target_os = "macos"), test)))]
fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Turns every `%XX` back into its byte, or None when one is cut off or
/// isn't hex.
pub(crate) fn percent_decode(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.iter();
    while let Some(&b) = bytes.next() {
        if b == b'%' {
            let hex = [*bytes.next()?, *bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    Some(out)
}

#[cfg(unix)]
fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| invalid("The name contains a NUL byte."))
}

pub(crate) fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Prefixes an error with the item's name, so a failure in a batch says which
/// item it was.
pub(crate) fn about(path: &Path, err: io::Error) -> io::Error {
    let name = path.file_name().unwrap_or(path.as_os_str());
    io::Error::new(err.kind(), format!("{}: {err}", name.to_string_lossy()))
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, SystemTime};

    use super::*;

    /// A fresh folder under the system temp folder, removed on drop.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> TempDir {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("lsd-test-{}-{n}", std::process::id()));
            fs::create_dir(&path).unwrap();
            TempDir(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }

        /// Whether symbolic links can be made here. Windows makes them only
        /// in Developer Mode or for an admin, so there tests of links say
        /// they skipped.
        pub fn links_work(&self) -> bool {
            let probe = self.0.join(".link-probe");
            let made = crate::sys::symlink(Path::new("x"), &probe).is_ok();
            let _ = fs::remove_file(&probe);
            if !made {
                eprintln!("skipped links: this account can't make them");
            }
            made
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // Tests make read-only folders, which would stop remove_dir_all.
            #[cfg(unix)]
            fn writable(dir: &Path) {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
                for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        writable(&entry.path());
                    }
                }
            }
            #[cfg(unix)]
            writable(&self.0);
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A Trash made in `dir`, holding a file for each of `items`, named and
    /// filled with its name, with the record the system keeps of where it
    /// came from: Finder's Put Back record on macOS, a .trashinfo file on
    /// Linux. Returns where the items are.
    #[cfg(unix)]
    pub fn fake_trash(dir: &Path, items: &[(&str, &Path)]) -> Vec<PathBuf> {
        #[cfg(target_os = "macos")]
        let trash = {
            use super::ds_store::tests::{leaf, store, text};
            let trash = dir.join(".Trash");
            fs::create_dir_all(&trash).unwrap();
            let mut records = Vec::new();
            for &(name, from) in items {
                let folder = from.parent().unwrap().to_str().unwrap();
                let original = from.file_name().unwrap().to_str().unwrap();
                records.push(text(name, b"ptbL", &format!("{}/", &folder[1..])));
                records.push(text(name, b"ptbN", original));
            }
            fs::write(trash.join(".DS_Store"), store(&[leaf(&records)])).unwrap();
            trash
        };
        #[cfg(not(target_os = "macos"))]
        let trash = {
            let trash = dir.join("Trash");
            fs::create_dir_all(trash.join("files")).unwrap();
            fs::create_dir_all(trash.join("info")).unwrap();
            for &(name, from) in items {
                let info = format!(
                    "[Trash Info]\nPath={}\nDeletionDate=2026-12-01T10:00:00\n",
                    percent_encode(from.as_os_str().as_encoded_bytes())
                );
                fs::write(trash.join(format!("info/{name}.trashinfo")), info).unwrap();
            }
            trash.join("files")
        };
        items
            .iter()
            .map(|&(name, _)| {
                fs::write(trash.join(name), name).unwrap();
                trash.join(name)
            })
            .collect()
    }

    #[test]
    fn put_back_makes_the_folder_again_and_never_overwrites() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        let from = |name: &str| dir.join("work/2026").join(name);
        let in_trash = dir.join("in-trash");
        fs::create_dir(&in_trash).unwrap();
        let (report, notes) = (in_trash.join("report.pdf"), in_trash.join("notes.txt"));
        fs::write(&report, "trashed report").unwrap();
        fs::write(&notes, "trashed notes").unwrap();

        // Its folder is gone: it is made again.
        assert_eq!(
            put_back(&report, &from("report.pdf")).unwrap(),
            from("report.pdf")
        );
        assert_eq!(
            fs::read_to_string(from("report.pdf")).unwrap(),
            "trashed report"
        );
        assert!(!report.exists());

        // Its name is taken there: it gets a free one, and the other stays.
        fs::write(from("notes.txt"), "newer notes").unwrap();
        assert_eq!(
            put_back(&notes, &from("notes.txt")).unwrap(),
            from("notes 2.txt")
        );
        assert_eq!(
            fs::read_to_string(from("notes.txt")).unwrap(),
            "newer notes"
        );
        assert_eq!(
            fs::read_to_string(from("notes 2.txt")).unwrap(),
            "trashed notes"
        );
        assert!(!notes.exists());
    }

    #[cfg(unix)]
    #[test]
    fn errors_read_as_sentences() {
        let own = invalid("A folder can't be copied into itself.");
        assert_eq!(describe(&own), "A folder can't be copied into itself.");
        let named = about(
            Path::new("/x/a.png"),
            io::Error::from_raw_os_error(libc::EACCES),
        );
        assert_eq!(describe(&named), "a.png: Permission denied");
        let bare = io::Error::from(io::ErrorKind::PermissionDenied);
        assert_eq!(describe(&bare), "Permission denied");
    }

    #[test]
    fn duplicates_get_finder_names() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        let file = dir.join("a.txt");
        fs::write(&file, "x").unwrap();
        fs::create_dir(dir.join("pics.2024")).unwrap();

        let first = copy_into(std::slice::from_ref(&file), dir, &mut Watch::quiet()).unwrap();
        let second = copy_into(std::slice::from_ref(&file), dir, &mut Watch::quiet()).unwrap();
        assert_eq!(first, [dir.join("a copy.txt")]);
        assert_eq!(second, [dir.join("a copy 2.txt")]);
        // Copying a copy continues the sequence.
        let third = copy_into(&[dir.join("a copy.txt")], dir, &mut Watch::quiet()).unwrap();
        assert_eq!(third, [dir.join("a copy 3.txt")]);
        // A dot in a folder name is not an extension.
        let folder = copy_into(&[dir.join("pics.2024")], dir, &mut Watch::quiet()).unwrap();
        assert_eq!(folder, [dir.join("pics.2024 copy")]);
        assert_eq!(fs::read_to_string(dir.join("a copy 2.txt")).unwrap(), "x");
    }

    #[test]
    fn clash_in_another_folder_is_numbered() {
        let tmp = TempDir::new();
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(src.join(".env"), "new").unwrap();
        fs::write(dest.join(".env"), "old").unwrap();

        let copied = copy_into(&[src.join(".env")], &dest, &mut Watch::quiet()).unwrap();
        assert_eq!(copied, [dest.join(".env 2")]);
        assert_eq!(fs::read_to_string(dest.join(".env")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dest.join(".env 2")).unwrap(), "new");
    }

    #[test]
    fn new_folders_are_numbered() {
        let tmp = TempDir::new();
        assert_eq!(
            new_folder(tmp.path()).unwrap(),
            tmp.path().join("untitled folder")
        );
        assert_eq!(
            new_folder(tmp.path()).unwrap(),
            tmp.path().join("untitled folder 2")
        );
    }

    #[test]
    fn rename_never_overwrites() {
        let tmp = TempDir::new();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();

        let err = rename(&a, "b").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&a).unwrap(), "a");
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");

        for bad in ["", ".", "..", "x/y"] {
            let err = rename(&a, bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        assert_eq!(rename(&a, "c").unwrap(), tmp.path().join("c"));
        assert_eq!(names(tmp.path()), ["b", "c"]);
    }

    #[test]
    fn rename_can_change_only_case() {
        let tmp = TempDir::new();
        let file = tmp.path().join("photo.jpg");
        fs::write(&file, "x").unwrap();
        assert_eq!(
            rename(&file, "Photo.jpg").unwrap(),
            tmp.path().join("Photo.jpg")
        );
        assert_eq!(names(tmp.path()), ["Photo.jpg"]);
    }

    #[cfg(unix)]
    #[test]
    fn copy_keeps_metadata_and_links() {
        let tmp = TempDir::new();
        let src = tmp.path().join("project");
        let dest = tmp.path().join("backup");
        fs::create_dir_all(src.join("locked")).unwrap();
        fs::create_dir(&dest).unwrap();
        let script = src.join("run.sh");
        fs::write(&script, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o751)).unwrap();
        fs::write(src.join("locked/notes.txt"), "kept").unwrap();
        symlink("run.sh", src.join("link")).unwrap();
        symlink("missing", src.join("dangling")).unwrap();

        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let set_old = |path: &Path| {
            File::open(path)
                .unwrap()
                .set_times(FileTimes::new().set_accessed(old).set_modified(old))
                .unwrap()
        };
        set_old(&script);
        set_old(&src.join("locked"));
        fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
        set_old(&src);

        let copied = copy_into(std::slice::from_ref(&src), &dest, &mut Watch::quiet()).unwrap();
        let copy = dest.join("project");
        assert_eq!(copied, std::slice::from_ref(&copy));

        let meta = fs::metadata(copy.join("run.sh")).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o751);
        assert_eq!(meta.modified().unwrap(), old);
        let locked = fs::metadata(copy.join("locked")).unwrap();
        assert_eq!(locked.mode() & 0o7777, 0o555);
        assert_eq!(locked.modified().unwrap(), old);
        assert_eq!(fs::metadata(&copy).unwrap().modified().unwrap(), old);
        assert_eq!(
            fs::read_to_string(copy.join("locked/notes.txt")).unwrap(),
            "kept"
        );
        for (link, target) in [("link", "run.sh"), ("dangling", "missing")] {
            let path = copy.join(link);
            assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
            assert_eq!(fs::read_link(&path).unwrap(), Path::new(target));
        }
    }

    #[test]
    fn copy_or_move_into_itself_is_refused() {
        let tmp = TempDir::new();
        let folder = tmp.path().join("folder");
        fs::create_dir_all(folder.join("inner")).unwrap();
        for dest in [folder.clone(), folder.join("inner")] {
            let err =
                copy_into(std::slice::from_ref(&folder), &dest, &mut Watch::quiet()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            let err =
                move_into(std::slice::from_ref(&folder), &dest, &mut Watch::quiet()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(names(&folder), ["inner"]);
        assert!(names(&folder.join("inner")).is_empty());
    }

    #[test]
    fn move_renames_on_clash_and_keeps_the_original() {
        let tmp = TempDir::new();
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        fs::create_dir_all(src.join("album")).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(src.join("song.mp3"), "new").unwrap();
        fs::write(src.join("album/track.mp3"), "t").unwrap();
        fs::write(dest.join("song.mp3"), "old").unwrap();

        let moved = move_into(
            &[src.join("song.mp3"), src.join("album")],
            &dest,
            &mut Watch::quiet(),
        )
        .unwrap();
        assert_eq!(moved, [dest.join("song 2.mp3"), dest.join("album")]);
        assert!(names(&src).is_empty());
        assert_eq!(fs::read_to_string(dest.join("song.mp3")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dest.join("song 2.mp3")).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(dest.join("album/track.mp3")).unwrap(),
            "t"
        );

        // Moving into the folder it is already in changes nothing.
        let same = move_into(&[dest.join("song.mp3")], &dest, &mut Watch::quiet()).unwrap();
        assert_eq!(same, [dest.join("song.mp3")]);
        assert_eq!(names(&dest), ["album", "song 2.mp3", "song.mp3"]);
    }

    /// Needs a second file system. Docker and most Linux systems have a tmpfs
    /// at /dev/shm; elsewhere the test has nothing to check.
    #[cfg(unix)]
    #[test]
    fn move_across_devices_copies_then_removes() {
        let tmp = TempDir::new();
        let other = Path::new("/dev/shm");
        let temp_dev = fs::metadata(tmp.path()).unwrap().dev();
        if !fs::metadata(other).is_ok_and(|m| m.dev() != temp_dev) {
            eprintln!("skipped: no second file system at /dev/shm");
            return;
        }
        let dest = other.join(format!("lsd-test-{}", std::process::id()));
        fs::create_dir(&dest).unwrap();
        let folder = tmp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("f"), "data").unwrap();
        symlink("f", folder.join("l")).unwrap();

        let moved = move_into(std::slice::from_ref(&folder), &dest, &mut Watch::quiet());
        let data = fs::read_to_string(dest.join("folder/f"));
        let link = fs::read_link(dest.join("folder/l"));
        fs::remove_dir_all(&dest).unwrap();

        assert_eq!(moved.unwrap(), [dest.join("folder")]);
        assert_eq!(data.unwrap(), "data");
        assert_eq!(link.unwrap(), Path::new("f"));
        assert!(!folder.exists());
    }

    /// `/dev` is a file system of its own on macOS and Linux.
    #[cfg(unix)]
    #[test]
    fn only_a_move_to_another_volume_is_a_copy() {
        let tmp = TempDir::new();
        let file = tmp.path().join("a");
        fs::write(&file, "x").unwrap();
        fs::create_dir(tmp.path().join("b")).unwrap();
        assert!(!crosses_devices(&file, &tmp.path().join("b")));
        let dev = Path::new("/dev");
        if fs::metadata(dev).unwrap().dev() != fs::metadata(tmp.path()).unwrap().dev() {
            assert!(crosses_devices(&file, dev));
        }
    }

    const NEVER: Duration = Duration::from_secs(3600);

    #[cfg(unix)]
    #[test]
    fn copies_count_every_byte_and_file_they_measured() {
        let tmp = TempDir::new();
        let src = tmp.path().join("project");
        let dest = tmp.path().join("backup");
        fs::create_dir_all(src.join("sub/deeper")).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(src.join("a"), "12345").unwrap();
        fs::write(src.join("sub/deeper/b"), vec![7; 1000]).unwrap();
        fs::write(src.join("empty"), "").unwrap();
        symlink("a", src.join("link")).unwrap();

        let mut reports = Vec::new();
        let mut watch = Watch::new(|p| {
            reports.push(p.done);
            true
        });
        let total = measure(
            std::slice::from_ref(&src),
            Instant::now() + NEVER,
            &mut watch,
        );
        // Symlinks count as files with no bytes, folders not at all.
        assert_eq!(
            total,
            Some(Size {
                bytes: 1005,
                files: 4
            })
        );
        watch.progress.total = total;
        copy_into(std::slice::from_ref(&src), &dest, &mut watch).unwrap();
        assert_eq!(Some(watch.progress.done), total);
        drop(watch);
        // At least one report as each file starts, never going back.
        assert!(reports.len() >= 4);
        assert!(reports.windows(2).all(|w| w[0].bytes <= w[1].bytes));
    }

    #[test]
    fn large_files_report_each_chunk_and_stop_partway() {
        let tmp = TempDir::new();
        let src = tmp.path().join("big");
        let len = 2 * CHUNK + 5;
        fs::write(&src, vec![1u8; len as usize]).unwrap();
        let open = || File::open(&src).unwrap();
        let create = |name: &str| File::create(tmp.path().join(name)).unwrap();

        let mut seen = Vec::new();
        let mut watch = Watch::new(|p| {
            seen.push(p.done.bytes);
            true
        });
        copy_data(&open(), &mut create("copy"), len, &mut |n| watch.wrote(n)).unwrap();
        drop(watch);
        assert_eq!(seen, [CHUNK, 2 * CHUNK, len]);
        assert_eq!(
            fs::read(tmp.path().join("copy")).unwrap(),
            fs::read(&src).unwrap()
        );

        let mut watch = Watch::new(|p| p.done.bytes < CHUNK);
        let err = copy_data(&open(), &mut create("stopped"), len, &mut |n| {
            watch.wrote(n)
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(watch.stopped());
        assert_eq!(watch.progress.done.bytes, CHUNK);
    }

    /// What a move does when the rename fails because the destination is on
    /// another volume.
    #[test]
    fn a_move_to_another_volume_stops_cleanly_or_copies_then_removes() {
        let tmp = TempDir::new();
        let folder = tmp.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("1"), "one").unwrap();
        fs::write(folder.join("2"), "two").unwrap();
        let dest = tmp.path().join("moved");

        // Stopped after the first file: the original stays whole, and the
        // half-made copy goes.
        let mut watch = Watch::new(|p| p.done.files < 1);
        let err = copy_then_remove(&folder, &dest, &mut watch).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(!dest.exists());
        assert_eq!(names(&folder), ["1", "2"]);

        let mut watch = Watch::quiet();
        copy_then_remove(&folder, &dest, &mut watch).unwrap();
        assert_eq!(watch.progress.done, Size { bytes: 6, files: 2 });
        assert_eq!(names(&dest), ["1", "2"]);
        assert!(!folder.exists());
    }

    /// A folder of more small files than one batch holds, a large file, a
    /// link and a read-only folder.
    fn tree(tmp: &TempDir) -> PathBuf {
        let src = tmp.path().join("project");
        let many = src.join("locked/many");
        fs::create_dir_all(&many).unwrap();
        for i in 0..BATCH + 10 {
            fs::write(many.join(i.to_string()), i.to_string()).unwrap();
        }
        let big: Vec<u8> = (0..CHUNK + 5).map(|i| i as u8).collect();
        fs::write(src.join("big"), big).unwrap();
        fs::write(src.join("run.sh"), "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            fs::set_permissions(src.join("run.sh"), fs::Permissions::from_mode(0o751)).unwrap();
            symlink("run.sh", src.join("link")).unwrap();
        }
        for path in ["run.sh", "big", "locked/many", "locked", ""] {
            open_dir(&src.join(path))
                .unwrap()
                .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + OLD))
                .unwrap();
        }
        #[cfg(unix)]
        fs::set_permissions(src.join("locked"), fs::Permissions::from_mode(0o555)).unwrap();
        src
    }

    /// How long after 1970 `tree` dates what it makes.
    const OLD: Duration = Duration::from_secs(1 << 30);

    /// Without clones (another volume, or not APFS), files are read and
    /// written, several at a time, and keep the same permissions and times.
    #[test]
    fn a_copy_without_clones_keeps_permissions_times_and_links() {
        let tmp = TempDir::new();
        let src = tree(&tmp);
        let dest = tmp.path().join("copy");
        let total = measure(
            std::slice::from_ref(&src),
            Instant::now() + NEVER,
            &mut Watch::quiet(),
        );
        let mut watch = Watch::quiet();
        let meta = fs::symlink_metadata(&src).unwrap();
        copy_item(&src, &dest, &meta, false, &mut watch).unwrap();
        assert_eq!(Some(watch.progress.done), total);

        #[cfg(unix)]
        {
            let mode = |path: &str| fs::metadata(dest.join(path)).unwrap().mode() & 0o7777;
            assert_eq!(mode("run.sh"), 0o751);
            assert_eq!(mode("locked"), 0o555);
        }
        let modified = |path: &str| fs::metadata(dest.join(path)).unwrap().modified().unwrap();
        // Folders too, though files went into them after they were made.
        for path in ["run.sh", "big", "locked/many", "locked", ""] {
            assert_eq!(modified(path), SystemTime::UNIX_EPOCH + OLD, "{path}");
        }
        assert_eq!(
            fs::read(dest.join("big")).unwrap(),
            fs::read(src.join("big")).unwrap()
        );
        assert_eq!(names(&dest.join("locked/many")).len(), BATCH + 10);
        assert_eq!(fs::read_to_string(dest.join("locked/many/7")).unwrap(), "7");
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(dest.join("link")).unwrap(),
            Path::new("run.sh")
        );
    }

    /// Stopped while copying the small files, or partway through the large
    /// one, a folder copy leaves nothing behind, cloning or not.
    #[test]
    fn a_stop_mid_copy_leaves_nothing_half_copied() {
        let tmp = TempDir::new();
        let src = tree(&tmp);
        let meta = fs::symlink_metadata(&src).unwrap();
        let dest = tmp.path().join("copy");
        // After 100 small files, and after the first chunk of the large file:
        // with clones, at the report after it, since a clone is instant.
        let stops: [fn(&Progress) -> bool; 2] = [|p| p.done.files < 100, |p| p.done.bytes < CHUNK];
        for clones in [true, false] {
            for (i, go_on) in stops.into_iter().enumerate() {
                let mut watch = Watch::new(go_on);
                let err = copy_item(&src, &dest, &meta, clones, &mut watch).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{i}, {clones}");
                assert!(!dest.exists(), "{i}, clones: {clones}");
            }
        }
        assert_eq!(names(&src.join("locked/many")).len(), BATCH + 10);
    }

    /// Moves one throwaway file to the real Trash, then deletes it from there.
    /// Ignored by default so `cargo test` never touches the user's Trash; run
    /// with `cargo test -- --ignored`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn trashes_into_the_real_trash() {
        let tmp = TempDir::new();
        let file = tmp
            .path()
            .join(format!("lsd-trash-test-{}.txt", std::process::id()));
        fs::write(&file, "throwaway").unwrap();
        let trashed = trash::trash_item(&file).unwrap();
        let in_trash = fs::read_to_string(&trashed);
        let _ = fs::remove_file(&trashed);
        assert!(!file.exists());
        assert_eq!(in_trash.unwrap(), "throwaway");
        assert!(trashed.starts_with(std::env::var("HOME").unwrap()));
    }

    /// Trashes one throwaway file and puts it back. Ignored by default, like
    /// the test above.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn puts_back_from_the_real_trash() {
        let tmp = TempDir::new();
        let file = tmp
            .path()
            .join(format!("lsd-put-back-test-{}.txt", std::process::id()));
        fs::write(&file, "throwaway").unwrap();
        let trashed = trash(&file).unwrap();
        let moved = move_to(&trashed, &file);
        if moved.is_err() {
            let _ = fs::remove_file(&trashed);
        }
        moved.unwrap();
        untrashed(&trashed);
        assert!(!trashed.exists());
        assert_eq!(fs::read_to_string(&file).unwrap(), "throwaway");
    }
}
