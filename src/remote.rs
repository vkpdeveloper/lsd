//! Files on other machines, over SFTP.
//!
//! A remote item has a path like `/ssh:web/home/me/notes.txt`: the host as
//! `~/.ssh/config` names it, then the path on that host. Such paths travel
//! through history, tabs, marks and the clipboard like any other, and the
//! places that touch the disk ask [`is_remote`] and come here instead. A local
//! call on one only fails, since no such folder exists here.
//!
//! Each host gets one SFTP session per run, shared by every thread. It runs
//! the system `ssh`, so keys, the agent, ProxyJump and ControlMaster work the
//! way they do in a terminal, with nothing to set up.

mod hosts;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, FileTimes};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use hosts::hosts;

use crate::entry::Entry;
use crate::fsops::{self, Size, Watch};
use crate::sftp::{Attrs, Session};

const SCHEME: &[u8] = b"/ssh:";

/// Whether `b` ends a name. On Windows paths join with `\`, so a remote
/// path built there may hold either.
fn separator(b: &u8) -> bool {
    *b == b'/' || (cfg!(windows) && *b == b'\\')
}

/// The scheme and the rest, `web/srv`, of a remote path.
fn after_scheme(path: &Path) -> Option<&[u8]> {
    let bytes = path.as_os_str().as_encoded_bytes();
    let (sep, rest) = bytes.split_first()?;
    (separator(sep) && rest.starts_with(&SCHEME[1..])).then(|| &rest[SCHEME.len() - 1..])
}

/// Whether `path` is on another machine.
pub fn is_remote(path: &Path) -> bool {
    after_scheme(path).is_some()
}

/// A path on a host as the host writes it, with `/` between names.
pub fn slashes(path: &Path) -> Vec<u8> {
    slashed(path.as_os_str().as_encoded_bytes())
}

fn slashed(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .map(|b| if separator(b) { b'/' } else { *b })
        .collect()
}

/// The host and the path on it, for a remote path. The host's root folder
/// is `/ssh:web`, with or without the slash.
pub fn split(path: &Path) -> Option<(&str, PathBuf)> {
    let rest = after_scheme(path)?;
    let (host, at) = match rest.iter().position(separator) {
        Some(slash) => rest.split_at(slash),
        None => (rest, &b"/"[..]),
    };
    let host = std::str::from_utf8(host).ok().filter(|h| !h.is_empty())?;
    Some((host, crate::sys::os_string(slashed(at)).into()))
}

/// The host a path is on, or None for this machine.
pub fn host(path: &Path) -> Option<&str> {
    split(path).map(|(host, _)| host)
}

/// The path lsd uses for `at` on `host`.
pub fn join(host: &str, at: &Path) -> PathBuf {
    let mut bytes = SCHEME.to_vec();
    bytes.extend_from_slice(host.as_bytes());
    let at = slashes(at);
    if at != b"/" {
        if !at.starts_with(b"/") {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(&at);
    }
    PathBuf::from(crate::sys::os_string(bytes))
}

/// A host's root folder.
pub fn root(host: &str) -> PathBuf {
    join(host, Path::new("/"))
}

/// A path the way people and `scp` write it: `web:/home/me`. Local paths
/// stay as they are.
pub fn display(path: &Path) -> String {
    match split(path) {
        Some((host, at)) => format!("{host}:{}", at.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Whether two paths are on the same machine.
pub fn same_machine(a: &Path, b: &Path) -> bool {
    host(a) == host(b)
}

// Connections

struct Conn {
    session: Arc<Session>,
    /// The login folder.
    home: PathBuf,
}

/// Each host has a slot of its own, locked while connecting, so two threads
/// never start two sessions to one host, and a slow host never holds up
/// another.
type Slot = Arc<Mutex<Option<Conn>>>;

static CONNS: LazyLock<Mutex<HashMap<String, Slot>>> = LazyLock::new(Default::default);

fn slot(host: &str) -> Slot {
    let mut all = CONNS.lock().unwrap_or_else(PoisonError::into_inner);
    all.entry(host.to_string()).or_default().clone()
}

/// The session to `host` and the login folder there, connecting when there
/// is none. Without `prompt`, ssh may not ask anything, so it fails when a
/// password, a passphrase or a new host key is needed; with it, lsd has
/// handed ssh the terminal to ask.
pub fn connect(host: &str, prompt: bool) -> io::Result<(Arc<Session>, PathBuf)> {
    let slot = slot(host);
    let mut conn = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(c) = conn.as_ref().filter(|c| c.session.is_open()) {
        return Ok((c.session.clone(), c.home.clone()));
    }
    let session = Arc::new(Session::connect(host, prompt)?);
    let home = session.realpath(Path::new("."))?;
    *conn = Some(Conn {
        session: session.clone(),
        home: home.clone(),
    });
    Ok((session, home))
}

/// The session to `host`, connecting without asking anything if needed.
pub fn session(host: &str) -> io::Result<Arc<Session>> {
    connect(host, false).map(|(session, _)| session)
}

/// The session to `host` if one is open. Never connects, so a check that
/// runs every second can't start one.
fn open(host: &str) -> Option<Arc<Session>> {
    with_open(host, |c| c.session.clone())
}

/// The login folder on `host` if a session is open. Never connects.
pub fn known_home(host: &str) -> Option<PathBuf> {
    with_open(host, |c| join(host, &c.home))
}

fn with_open<T>(host: &str, f: impl FnOnce(&Conn) -> T) -> Option<T> {
    let slot = CONNS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(host)?
        .clone();
    // Busy means connecting, so not open yet.
    let conn = slot.try_lock().ok()?;
    conn.as_ref().filter(|c| c.session.is_open()).map(f)
}

/// Whether a connect error is one that signing in at the terminal can fix.
pub fn needs_sign_in(err: &io::Error) -> bool {
    crate::sftp::needs_prompt(err)
}

/// For tests: `session` answers for `host`.
#[cfg(all(test, unix))]
pub fn adopt(host: &str, session: Session) {
    let home = session.realpath(Path::new(".")).unwrap();
    *slot(host).lock().unwrap() = Some(Conn {
        session: Arc::new(session),
        home,
    });
}

// Listing

/// Symlinks looked up at once while listing.
const LOOKUPS: usize = 16;

/// A remote folder's entries, hidden ones included, and its modified time.
pub fn read_dir(dir: &Path) -> io::Result<(Vec<Entry>, Option<SystemTime>)> {
    let (host, at) = split(dir).ok_or_else(not_remote)?;
    let session = session(host)?;
    let mtime = session.stat(&at)?.modified();
    let mut entries: Vec<Entry> = session
        .read_dir(&at)?
        .into_iter()
        .map(|item| {
            let name = item.name.to_string_lossy().into_owned();
            to_entry(name, dir.join(&item.name), &item.attrs)
        })
        .collect();
    let mut links: Vec<&mut Entry> = entries.iter_mut().filter(|e| e.is_symlink).collect();
    if !links.is_empty() {
        // One round trip each, so they go at once.
        let per = links.len().div_ceil(LOOKUPS);
        let session = &*session;
        std::thread::scope(|scope| {
            for chunk in links.chunks_mut(per) {
                scope.spawn(move || chunk.iter_mut().for_each(|e| follow(session, e)));
            }
        });
    }
    Ok((entries, mtime))
}

/// The entry for one remote item, for showing it before the folder reloads.
pub fn entry(path: &Path) -> io::Result<Entry> {
    let (host, at) = split(path).ok_or_else(not_remote)?;
    let session = session(host)?;
    let name = at.file_name().unwrap_or(at.as_os_str());
    let mut e = to_entry(
        name.to_string_lossy().into_owned(),
        path.to_path_buf(),
        &session.lstat(&at)?,
    );
    if e.is_symlink {
        follow(&session, &mut e);
    }
    Ok(e)
}

fn to_entry(name: String, path: PathBuf, a: &Attrs) -> Entry {
    Entry {
        name,
        path,
        is_dir: a.is_dir(),
        is_symlink: a.is_symlink(),
        size: a.size.unwrap_or(0),
        modified: a.modified(),
        created: None,
        mode: a.perm.unwrap_or(0),
        hidden_attr: false,
    }
}

/// A symlink takes its type and size from what it points at, like a local
/// one does in `Entry`.
fn follow(session: &Session, e: &mut Entry) {
    let target = split(&e.path).and_then(|(_, at)| session.stat(&at).ok());
    match target {
        Some(a) => {
            e.is_dir = a.is_dir();
            e.size = a.size.unwrap_or(0);
            e.modified = a.modified();
            e.mode = a.perm.unwrap_or(0);
        }
        // Broken: never shown as something to run.
        None => e.mode = 0,
    }
}

/// The modified time and size of a remote item, while its host is
/// connected. None when it isn't, or the item is gone.
pub fn peek(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let (host, at) = split(path)?;
    let a = open(host)?.stat(&at).ok()?;
    Some((a.modified(), a.size.unwrap_or(0)))
}

/// Free space on the disk holding a remote folder, while its host is
/// connected.
pub fn free_space(path: &Path) -> Option<u64> {
    let (host, at) = split(path)?;
    open(host)?.free_space(&at).ok()
}

/// The login folder on `host`, connecting without asking anything.
pub fn home(host: &str) -> io::Result<PathBuf> {
    connect(host, false).map(|(_, home)| join(host, &home))
}

// Changes on one machine

/// Renames a remote item in place, never over another item.
pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    if new_name.is_empty() || new_name == "." || new_name == ".." || new_name.contains(['/', '\0'])
    {
        return Err(fsops::invalid("That name can't be used."));
    }
    let (host, at) = split(path).ok_or_else(not_remote)?;
    let session = session(host)?;
    let dest = at.with_file_name(new_name);
    // SFTP's rename refuses to overwrite too, but only says "Failure".
    if session.lstat(&dest).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("There's already an item named “{new_name}”."),
        ));
    }
    session.rename(&at, &dest)?;
    Ok(join(host, &dest))
}

/// Makes "untitled folder" (or "untitled folder 2", ...) in a remote folder.
pub fn new_folder(dir: &Path) -> io::Result<PathBuf> {
    let (to, at) = locate(dir)?;
    let name = first_free(
        &to,
        &at,
        |n| fsops::numbered(b"untitled folder", b"", n),
        |dest, made| {
            to.mkdir(dest, 0o777)?;
            *made = true;
            Ok(())
        },
    )?;
    Ok(dir.join(name))
}

/// Deletes a remote item for good, a folder with everything in it. Links
/// are removed, never followed.
pub fn delete(path: &Path) -> io::Result<()> {
    let (side, at) = locate(path)?;
    side.remove_tree(&at)
}

// Copies and moves

/// One end of a copy or a move: this machine, or a host.
enum Side {
    Local,
    Remote(Arc<Session>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link,
}

/// What a copy keeps of an item.
struct Meta {
    kind: Kind,
    size: u64,
    /// Permission bits only.
    perm: u32,
    mtime: Option<SystemTime>,
    atime: Option<SystemTime>,
}

/// Where `path` lives, and its path there.
fn locate(path: &Path) -> io::Result<(Side, PathBuf)> {
    match split(path) {
        Some((host, at)) => Ok((Side::Remote(session(host)?), at)),
        None => Ok((Side::Local, path.to_path_buf())),
    }
}

impl Side {
    fn lstat(&self, p: &Path) -> io::Result<Meta> {
        match self {
            Side::Local => {
                let m = fs::symlink_metadata(p)?;
                let t = m.file_type();
                let kind = if t.is_dir() {
                    Kind::Dir
                } else if t.is_symlink() {
                    Kind::Link
                } else if t.is_file() {
                    Kind::File
                } else {
                    return Err(fsops::invalid("Special files can't be copied."));
                };
                Ok(Meta {
                    kind,
                    size: m.len(),
                    perm: crate::sys::mode(&m),
                    mtime: m.modified().ok(),
                    atime: m.accessed().ok(),
                })
            }
            Side::Remote(s) => {
                let a = s.lstat(p)?;
                let kind = if a.is_dir() {
                    Kind::Dir
                } else if a.is_symlink() {
                    Kind::Link
                } else if a.is_file() {
                    Kind::File
                } else {
                    return Err(fsops::invalid("Special files can't be copied."));
                };
                let time = |t: Option<u32>| t.map(|t| UNIX_EPOCH + Duration::from_secs(t.into()));
                Ok(Meta {
                    kind,
                    size: a.size.unwrap_or(0),
                    perm: a.perm.unwrap_or(0o644) & 0o7777,
                    mtime: time(a.mtime),
                    atime: time(a.atime),
                })
            }
        }
    }

    /// Whether nothing is at `p` yet.
    fn free(&self, p: &Path) -> io::Result<bool> {
        let found = match self {
            Side::Local => fs::symlink_metadata(p).map(drop),
            Side::Remote(s) => s.lstat(p).map(drop),
        };
        match found {
            Ok(()) => Ok(false),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(err) => Err(err),
        }
    }

    fn names(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        match self {
            Side::Local => fs::read_dir(dir)?
                .map(|e| e.map(|e| e.file_name()))
                .collect(),
            Side::Remote(s) => Ok(s.read_dir(dir)?.into_iter().map(|e| e.name).collect()),
        }
    }

    fn read_link(&self, p: &Path) -> io::Result<PathBuf> {
        match self {
            Side::Local => fs::read_link(p),
            Side::Remote(s) => s.read_link(p),
        }
    }

    /// Makes `link` here a link like `src` on `from`.
    fn copy_link(&self, from: &Side, src: &Path, link: &Path) -> io::Result<()> {
        let target = from.read_link(src)?;
        match self {
            // Windows makes a link to a folder and one to a file
            // differently, for good, and the target may not be copied yet,
            // so the source tells which.
            #[cfg(windows)]
            Side::Local => crate::sys::symlink_as(&target, link, from.leads_to_dir(src)),
            #[cfg(unix)]
            Side::Local => crate::sys::symlink(&target, link),
            Side::Remote(s) => s.symlink(&target, link),
        }
    }

    /// Whether `p` is a folder, or a link that leads to one.
    #[cfg(windows)]
    fn leads_to_dir(&self, p: &Path) -> bool {
        match self {
            Side::Local => p.is_dir(),
            Side::Remote(s) => s.stat(p).is_ok_and(|a| a.is_dir()),
        }
    }

    fn mkdir(&self, p: &Path, mode: u32) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Side::Local => fs::DirBuilder::new().mode(mode).create(p),
            #[cfg(windows)]
            Side::Local => fs::create_dir(p),
            Side::Remote(s) => s.mkdir(p, mode),
        }
    }

    /// Gives a copied item the original's permissions and times, once
    /// everything inside it is written.
    fn finish(&self, p: &Path, meta: &Meta) -> io::Result<()> {
        match self {
            Side::Local => {
                let times = FileTimes::new();
                let times = match meta.mtime {
                    Some(t) => times.set_modified(t),
                    None => times,
                };
                let times = match meta.atime {
                    Some(t) => times.set_accessed(t),
                    None => times,
                };
                fsops::open_dir(p)?.set_times(times)?;
                // Windows has only a read-only flag, which copies leave off.
                #[cfg(unix)]
                fs::set_permissions(p, fs::Permissions::from_mode(meta.perm))?;
                Ok(())
            }
            Side::Remote(s) => {
                let secs = |t: Option<SystemTime>| {
                    t.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs().min(u32::MAX.into()) as u32)
                };
                let mtime = secs(meta.mtime);
                s.setstat(
                    p,
                    &Attrs {
                        perm: Some(meta.perm),
                        mtime,
                        // SFTP sets both times or neither.
                        atime: mtime.and(secs(meta.atime).or(mtime)),
                        ..Attrs::default()
                    },
                )
            }
        }
    }

    /// Removes an item and, for a folder, everything in it. Links are
    /// removed, never followed.
    fn remove_tree(&self, p: &Path) -> io::Result<()> {
        match self {
            Side::Local => match fs::symlink_metadata(p)?.is_dir() {
                true => fs::remove_dir_all(p),
                false => fs::remove_file(p),
            },
            Side::Remote(s) => {
                if !s.lstat(p)?.is_dir() {
                    return s.remove(p);
                }
                for item in s.read_dir(p)? {
                    self.remove_tree(&p.join(item.name))?;
                }
                s.rmdir(p)
            }
        }
    }

    fn same(&self, other: &Side) -> bool {
        match (self, other) {
            (Side::Local, Side::Local) => true,
            (Side::Remote(a), Side::Remote(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// Copies items into `dest_dir`, where the items, the folder or both are on
/// other machines. Same rules as `fsops::copy_into`: nothing is overwritten,
/// a clash gets a Finder name, and an item stopped or failed partway is
/// removed. Returns the new paths.
pub fn copy_into(srcs: &[PathBuf], dest_dir: &Path, watch: &mut Watch) -> io::Result<Vec<PathBuf>> {
    let mut new = Vec::new();
    for src in srcs {
        if !is_remote(src) && !is_remote(dest_dir) {
            new.extend(fsops::copy_into(
                std::slice::from_ref(src),
                dest_dir,
                watch,
            )?);
            continue;
        }
        new.push(copy_one(src, dest_dir, false, watch).map_err(|err| fsops::about(src, err))?);
    }
    Ok(new)
}

/// Moves items into `dest_dir`, like `copy_into`. Within one host a move is
/// a rename; between machines it copies, then deletes the original once the
/// copy is whole.
pub fn move_into(srcs: &[PathBuf], dest_dir: &Path, watch: &mut Watch) -> io::Result<Vec<PathBuf>> {
    let mut new = Vec::new();
    for src in srcs {
        if !is_remote(src) && !is_remote(dest_dir) {
            new.extend(fsops::move_into(
                std::slice::from_ref(src),
                dest_dir,
                watch,
            )?);
            continue;
        }
        new.push(copy_one(src, dest_dir, true, watch).map_err(|err| fsops::about(src, err))?);
    }
    Ok(new)
}

fn copy_one(src: &Path, dest_dir: &Path, cut: bool, watch: &mut Watch) -> io::Result<PathBuf> {
    let (from, at) = locate(src)?;
    let (to, dir) = locate(dest_dir)?;
    let name = at
        .file_name()
        .ok_or_else(|| fsops::invalid("This item can't be moved or copied."))?
        .to_os_string();
    let meta = from.lstat(&at)?;
    let same = from.same(&to);
    let here = same && at.parent() == Some(&dir);
    if cut && here {
        // Dropped on the folder it's in: nothing to do.
        return Ok(src.to_path_buf());
    }
    if same && meta.kind == Kind::Dir && dir.starts_with(&at) {
        return Err(fsops::invalid(if cut {
            "A folder can't be moved into itself."
        } else {
            "A folder can't be copied into itself."
        }));
    }
    let (stem, ext) = fsops::split_name(&name, meta.kind == Kind::Dir);
    let names = |n| match here {
        true => fsops::copy_name(stem, ext, n),
        false => fsops::numbered(stem, ext, n),
    };
    let new = if cut && same {
        let Side::Remote(s) = &from else {
            unreachable!("local moves go through fsops");
        };
        first_free(&to, &dir, names, |dest, made| {
            s.rename(&at, dest)?;
            *made = true;
            Ok(())
        })?
    } else {
        let new = first_free(&to, &dir, names, |dest, made| {
            copy_tree(&from, &at, &to, dest, watch, made)
        })?;
        if cut {
            from.remove_tree(&at).map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("Copied, but could not delete the original: {err}"),
                )
            })?;
        }
        new
    };
    Ok(dest_dir.join(new))
}

/// Tries `dir/name(1)`, `dir/name(2)`, ... until `make` succeeds, skipping
/// names that are taken. SFTP only says "Failure" when an item is in the
/// way, so each name is looked at first. `make` sets its flag once it has
/// made something, which a failure then takes away again.
fn first_free(
    side: &Side,
    dir: &Path,
    name: impl Fn(u32) -> OsString,
    mut make: impl FnMut(&Path, &mut bool) -> io::Result<()>,
) -> io::Result<OsString> {
    let mut n = 1;
    loop {
        let candidate = name(n);
        let dest = dir.join(&candidate);
        n += 1;
        if !side.free(&dest)? {
            continue;
        }
        let mut made = false;
        match make(&dest, &mut made) {
            Ok(()) => return Ok(candidate),
            Err(err) if made => {
                let _ = side.remove_tree(&dest);
                return Err(err);
            }
            // Taken since we looked: try the next name.
            Err(_) if !side.free(&dest).unwrap_or(true) => {}
            Err(err) => return Err(err),
        }
    }
}

fn copy_tree(
    from: &Side,
    src: &Path,
    to: &Side,
    dest: &Path,
    watch: &mut Watch,
    made: &mut bool,
) -> io::Result<()> {
    let meta = from.lstat(src)?;
    match meta.kind {
        Kind::Dir => {
            // Open to us while it fills; `finish` sets the real permissions.
            to.mkdir(dest, 0o700)?;
            *made = true;
            for name in from.names(src)? {
                copy_tree(from, &src.join(&name), to, &dest.join(&name), watch, made)?;
            }
            to.finish(dest, &meta)
        }
        Kind::Link => {
            watch.start_file(src)?;
            to.copy_link(from, src, dest)?;
            *made = true;
            watch.file_done(0);
            Ok(())
        }
        Kind::File => {
            watch.start_file(src)?;
            send(from, src, to, dest, &meta, watch)?;
            *made = true;
            to.finish(dest, &meta)?;
            watch.file_done(0);
            Ok(())
        }
    }
}

/// Copies one file's bytes. A failed or stopped copy leaves nothing behind.
fn send(
    from: &Side,
    src: &Path,
    to: &Side,
    dest: &Path,
    meta: &Meta,
    watch: &mut Watch,
) -> io::Result<()> {
    let start = watch.progress.done.bytes;
    let mut progress = |n: u64| {
        watch.progress.done.bytes = start + n;
        watch.go_on()
    };
    // Writable by us until `finish` sets the real permissions.
    let mode = meta.perm & 0o777 | 0o600;
    match (from, to) {
        (Side::Local, Side::Remote(s)) => {
            s.upload(&mut File::open(src)?, dest, mode, &mut progress)?;
        }
        (Side::Remote(s), Side::Local) => {
            let mut out = File::options();
            out.write(true).create_new(true);
            #[cfg(unix)]
            out.mode(mode);
            let mut out = out.open(dest)?;
            if let Err(err) = s.download(src, &mut out, None, &mut progress) {
                drop(out);
                let _ = fs::remove_file(dest);
                return Err(err);
            }
        }
        (Side::Remote(a), Side::Remote(b)) => {
            // Streamed through lsd: one host can't reach the other.
            let (mut reader, mut writer) = io::pipe()?;
            let (pulled, pushed) = std::thread::scope(|scope| {
                let pull = scope.spawn(move || a.download(src, &mut writer, None, &mut |_| true));
                let pushed = b.upload(&mut reader, dest, mode, &mut progress);
                // A stopped upload ends the download too.
                drop(reader);
                let pulled = pull
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("The download stopped.")));
                (pulled, pushed)
            });
            pushed?;
            // The upload ends at the end of what came, so a download that
            // broke off leaves a short copy, which goes.
            if let Err(err) = pulled {
                let _ = b.remove(dest);
                return Err(err);
            }
        }
        (Side::Local, Side::Local) => unreachable!("local copies go through fsops"),
    }
    if watch.progress.done.bytes < start + meta.size {
        // A file that shrank meanwhile still counts as done.
        watch.progress.done.bytes = start + meta.size;
    }
    Ok(())
}

/// What copying `paths` takes, like `fsops::measure`, for remote items too.
/// None once `until` passes.
pub fn measure(paths: &[PathBuf], until: Instant, watch: &mut Watch) -> Option<Size> {
    let mut size = Size::default();
    for path in paths {
        if !is_remote(path) {
            let local = fsops::measure(std::slice::from_ref(path), until, watch)?;
            size.bytes += local.bytes;
            size.files += local.files;
            continue;
        }
        let (side, at) = locate(path).ok()?;
        let mut todo = vec![at];
        while let Some(p) = todo.pop() {
            if Instant::now() >= until {
                return None;
            }
            let Ok(meta) = side.lstat(&p) else { continue };
            match meta.kind {
                Kind::Dir => {
                    let names = side.names(&p).unwrap_or_default();
                    todo.extend(names.into_iter().map(|n| p.join(n)));
                }
                Kind::File => {
                    size.bytes += meta.size;
                    size.files += 1;
                }
                Kind::Link => size.files += 1,
            }
        }
    }
    Some(size)
}

// Local copies, for previews and apps

/// The start of a file is enough for a text preview: one byte more than it
/// reads, so it can tell the file goes on.
pub const HEAD: u64 = crate::doc::PREVIEW_BYTES as u64 + 1;

/// A local copy of a remote file, kept in the cache for as long as the file
/// is unchanged: the whole of it, or only its first `limit` bytes.
pub fn fetch(e: &Entry, limit: Option<u64>) -> io::Result<PathBuf> {
    let mut key = Fnv::default();
    key.write(e.path.as_os_str().as_encoded_bytes());
    key.write(&e.size.to_le_bytes());
    let secs = e
        .modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    key.write(&secs.to_le_bytes());
    key.write(&limit.unwrap_or(u64::MAX).to_le_bytes());
    let local = cache_dir().join(format!("{:016x}", key.0)).join(&e.name);
    if local.exists() {
        return Ok(local);
    }
    download(&e.path, &local, limit, &mut Watch::quiet())?;
    Ok(local)
}

/// A fresh local copy of a remote file to open in an app, in a folder of its
/// own per remote file, so saving it back knows where it goes.
pub fn fetch_to_open(path: &Path, watch: &mut Watch) -> io::Result<PathBuf> {
    let mut key = Fnv::default();
    key.write(path.as_os_str().as_encoded_bytes());
    let name = path
        .file_name()
        .ok_or_else(|| fsops::invalid("This item can't be opened."))?;
    let local = cache_dir()
        .join("open")
        .join(format!("{:016x}", key.0))
        .join(name);
    watch.start_file(path)?;
    download(path, &local, None, watch)?;
    Ok(local)
}

/// Downloads a remote file to `local` in one step: a half-done download is
/// never seen there, and one that fails leaves nothing.
fn download(path: &Path, local: &Path, limit: Option<u64>, watch: &mut Watch) -> io::Result<()> {
    let (host, at) = split(path).ok_or_else(not_remote)?;
    let session = session(host)?;
    let dir = local.parent().ok_or_else(not_remote)?;
    fs::create_dir_all(dir)?;
    tidy_soon();
    let part = dir.join(format!(".part-{}", std::process::id()));
    let result = File::create(&part).and_then(|mut out| {
        let start = watch.progress.done.bytes;
        session.download(&at, &mut out, limit, &mut |n| {
            watch.progress.done.bytes = start + n;
            watch.go_on()
        })
    });
    match result.and_then(|_| fs::rename(&part, local)) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&part);
            Err(err)
        }
    }
}

/// Puts a local copy back over the remote file it came from, in one step:
/// it's written next to the original, then renamed over it.
pub fn save(local: &Path, path: &Path) -> io::Result<()> {
    let (host, at) = split(path).ok_or_else(not_remote)?;
    let session = session(host)?;
    let mode = session.stat(&at).ok().and_then(|a| a.perm).unwrap_or(0o644) & 0o7777;
    let name = at.file_name().unwrap_or_default().to_string_lossy();
    let temp = at.with_file_name(format!(".{name}.lsd-{}", std::process::id()));
    session.upload(&mut File::open(local)?, &temp, mode, &mut |_| true)?;
    // Uploads honour the server's umask; the original's bits are kept.
    let _ = session.setstat(
        &temp,
        &Attrs {
            perm: Some(mode),
            ..Attrs::default()
        },
    );
    session.posix_rename(&temp, &at).inspect_err(|_| {
        let _ = session.remove(&temp);
    })
}

/// Where local copies of remote files go.
fn cache_dir() -> PathBuf {
    crate::thumb::cache_dir().join("remote")
}

/// Copies untouched this long are deleted, once per run.
const KEEP_COPIES: Duration = Duration::from_secs(7 * 24 * 3600);

fn tidy_soon() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| tidy(&cache_dir(), SystemTime::now()));
    });
}

/// Deletes the cache's copies that haven't been touched for a week.
fn tidy(dir: &Path, now: SystemTime) {
    for folder in [dir.to_path_buf(), dir.join("open")] {
        let Ok(items) = fs::read_dir(&folder) else {
            continue;
        };
        for item in items.flatten() {
            let path = item.path();
            if path.file_name() == Some(OsStr::new("open")) {
                continue;
            }
            let old = item
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > KEEP_COPIES));
            if old {
                let _ = fs::remove_dir_all(&path);
            }
        }
    }
}

/// FNV-1a: cache names that stay the same from one run to the next.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

fn not_remote() -> io::Error {
    fsops::invalid("Not a path on a server.")
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, symlink};
    #[cfg(unix)]
    use std::process::Command;

    use super::*;
    #[cfg(unix)]
    use crate::fsops::tests::TempDir;

    /// Serves `host` from a local sftp-server, so remote paths on it reach
    /// this machine's disk. False on a machine without one.
    #[cfg(unix)]
    fn serve(host: &str) -> bool {
        let servers = [
            "/usr/libexec/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/lib/ssh/sftp-server",
        ];
        let Some(server) = servers.into_iter().find(|p| Path::new(p).exists()) else {
            eprintln!("No sftp-server on this machine, so the remote tests are skipped.");
            return false;
        };
        adopt(host, Session::start(Command::new(server)).unwrap());
        true
    }

    /// Same names, bytes, links, permission bits and file times.
    #[cfg(unix)]
    fn same_tree(a: &Path, b: &Path) {
        let (ma, mb) = (
            fs::symlink_metadata(a).unwrap(),
            fs::symlink_metadata(b).unwrap(),
        );
        assert_eq!(ma.is_symlink(), mb.is_symlink(), "{b:?}");
        if ma.is_symlink() {
            assert_eq!(fs::read_link(a).unwrap(), fs::read_link(b).unwrap());
            return;
        }
        assert_eq!(ma.mode() & 0o7777, mb.mode() & 0o7777, "{b:?}");
        if ma.is_dir() {
            let names = |p: &Path| {
                let mut names: Vec<_> = fs::read_dir(p)
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect();
                names.sort();
                names
            };
            assert_eq!(names(a), names(b), "{b:?}");
            for name in names(a) {
                same_tree(&a.join(&name), &b.join(&name));
            }
        } else {
            assert_eq!(fs::read(a).unwrap(), fs::read(b).unwrap(), "{b:?}");
            assert_eq!(ma.mtime(), mb.mtime(), "{b:?}");
        }
    }

    #[test]
    fn remote_paths() {
        let p = Path::new("/ssh:web/srv/www");
        assert!(is_remote(p));
        assert!(!is_remote(Path::new("/srv/www")));
        assert_eq!(split(p), Some(("web", PathBuf::from("/srv/www"))));
        assert_eq!(
            split(Path::new("/ssh:web")),
            Some(("web", PathBuf::from("/")))
        );
        assert_eq!(split(Path::new("/ssh:/srv")), None);
        assert_eq!(join("web", Path::new("/srv/www")), p);
        // Joined on Windows with `\`, it still reaches the host with `/`.
        assert_eq!(slashes(&p.join("a")), b"/ssh:web/srv/www/a");
        assert_eq!(
            split(&root("web").join("srv")),
            Some(("web", PathBuf::from("/srv")))
        );
        assert_eq!(root("web"), Path::new("/ssh:web"));
        assert_eq!(display(p), "web:/srv/www");
        assert!(same_machine(p, Path::new("/ssh:web/tmp")));
        assert!(!same_machine(p, Path::new("/ssh:db/srv/www")));
        assert!(!same_machine(p, Path::new("/srv/www")));
    }

    #[cfg(unix)]
    #[test]
    fn copies_and_moves_go_every_way() {
        if !serve("copy-a") || !serve("copy-b") {
            return;
        }
        let tmp = TempDir::new();
        let root = tmp.path();
        let src = root.join("src");
        fs::create_dir_all(src.join("inner")).unwrap();
        fs::write(src.join("run.sh"), "echo hi").unwrap();
        fs::set_permissions(src.join("run.sh"), Permissions::from_mode(0o750)).unwrap();
        let old = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        File::options()
            .write(true)
            .open(src.join("run.sh"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        // Several SFTP reads and writes long.
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(src.join("inner/big.bin"), &big).unwrap();
        symlink("run.sh", src.join("link")).unwrap();
        for dir in ["up", "across", "down"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        let a = |p: &str| join("copy-a", &root.join(p));
        let b = |p: &str| join("copy-b", &root.join(p));
        let mut watch = Watch::quiet();

        // This machine to a host, a host to another through lsd, and back.
        let up = copy_into(std::slice::from_ref(&src), &a("up"), &mut watch).unwrap();
        assert_eq!(up, [a("up/src")]);
        copy_into(&[a("up/src")], &b("across"), &mut watch).unwrap();
        let down = copy_into(&[b("across/src")], &root.join("down"), &mut watch).unwrap();
        assert_eq!(down, [root.join("down/src")]);
        for copy in ["up/src", "across/src", "down/src"] {
            same_tree(&src, &root.join(copy));
        }
        assert_eq!(watch.progress.done.bytes, 3 * (big.len() as u64 + 7));

        // Nothing is overwritten: a clash gets a new name, and a copy into
        // its own folder gets Finder's.
        let again = copy_into(std::slice::from_ref(&src), &a("up"), &mut watch).unwrap();
        assert_eq!(again, [a("up/src 2")]);
        let beside = copy_into(&[a("up/src/run.sh")], &a("up/src"), &mut watch).unwrap();
        assert_eq!(beside, [a("up/src/run copy.sh")]);

        // A move within a host is a rename; between machines the original
        // goes once the copy is whole.
        let moved = move_into(&[a("up/src 2")], &a("across"), &mut watch).unwrap();
        assert_eq!(moved, [a("across/src 2")]);
        let moved = move_into(&[a("across/src 2")], &root.join("down"), &mut watch).unwrap();
        assert_eq!(moved, [root.join("down/src 2")]);
        assert!(!root.join("up/src 2").exists() && !root.join("across/src 2").exists());
        same_tree(&src, &root.join("down/src 2"));
        // Dropped on its own folder, it stays put.
        assert_eq!(
            move_into(&[a("down/src 2")], &a("down"), &mut watch).unwrap(),
            [a("down/src 2")]
        );

        let err = copy_into(&[a("up/src")], &a("up/src/inner"), &mut watch).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn a_stopped_copy_leaves_nothing() {
        if !serve("stop") {
            return;
        }
        let tmp = TempDir::new();
        let file = tmp.path().join("big.bin");
        fs::write(&file, vec![7u8; 4_000_000]).unwrap();
        fs::create_dir(tmp.path().join("to")).unwrap();
        // Stops as soon as the first bytes are written.
        let mut watch = Watch::new(|p: &fsops::Progress| p.done.bytes == 0);
        let dest = join("stop", &tmp.path().join("to"));
        assert!(copy_into(std::slice::from_ref(&file), &dest, &mut watch).is_err());
        assert!(watch.stopped());
        assert_eq!(fs::read_dir(tmp.path().join("to")).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn changes_on_a_server() {
        if !serve("edit") {
            return;
        }
        let tmp = TempDir::new();
        let dir = join("edit", tmp.path());
        let made = new_folder(&dir).unwrap();
        assert_eq!(made, dir.join("untitled folder"));
        assert_eq!(new_folder(&dir).unwrap(), dir.join("untitled folder 2"));

        let err = rename(&made, "untitled folder 2").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(rename(&made, "a/b").is_err());
        let docs = rename(&made, "docs").unwrap();
        assert_eq!(docs, dir.join("docs"));

        // Deleting a folder removes a link in it, not what it points at.
        fs::write(tmp.path().join("docs/a.txt"), "x").unwrap();
        symlink(
            tmp.path().join("untitled folder 2"),
            tmp.path().join("docs/out"),
        )
        .unwrap();
        delete(&docs).unwrap();
        assert!(!tmp.path().join("docs").exists());
        assert!(tmp.path().join("untitled folder 2").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn saving_puts_a_copy_back_and_keeps_permissions() {
        if !serve("save") {
            return;
        }
        let tmp = TempDir::new();
        let file = tmp.path().join("app.conf");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
        let local = tmp.path().join("copy");
        fs::write(&local, "new and longer").unwrap();

        save(&local, &join("save", &file)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new and longer");
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
        // The temporary upload is gone.
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
    }
}
