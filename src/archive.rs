//! Archives: telling them apart by name, unpacking them safely, extracting
//! them next to themselves (`X`), and the cache the browser unpacks them into
//! to go inside.
//!
//! Everything an archive says is untrusted. Unpacking never writes outside
//! the destination: names with `..`, absolute names and drive prefixes are
//! refused, and so are links that point outside. Links are made last, after
//! every file and folder, so nothing is ever written through one. On
//! Windows, names Windows would read as something else (a drive, a stream,
//! a device like CON, or `..` with a dot or space after it) are refused too.

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, FileTimes};
use std::hash::Hasher;
use std::io::{self, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Zip,
    Tar(Codec),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Plain,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

/// Longest first, so ".tar.gz" wins over a bare ".gz" if one is ever added.
const SUFFIXES: &[(&str, Kind)] = &[
    (".tar.bz2", Kind::Tar(Codec::Bzip2)),
    (".tar.zst", Kind::Tar(Codec::Zstd)),
    (".tar.gz", Kind::Tar(Codec::Gzip)),
    (".tar.xz", Kind::Tar(Codec::Xz)),
    (".tbz2", Kind::Tar(Codec::Bzip2)),
    (".tzst", Kind::Tar(Codec::Zstd)),
    (".tgz", Kind::Tar(Codec::Gzip)),
    (".txz", Kind::Tar(Codec::Xz)),
    (".tar", Kind::Tar(Codec::Plain)),
    (".zip", Kind::Zip),
];

fn suffix(name: &str) -> Option<(usize, Kind)> {
    SUFFIXES.iter().find_map(|&(suf, kind)| {
        let at = name.len().checked_sub(suf.len())?;
        let fits = at > 0
            && name.is_char_boundary(at)
            && name.as_bytes()[at..].eq_ignore_ascii_case(suf.as_bytes());
        fits.then_some((at, kind))
    })
}

/// The kind of archive a file is, by its name.
pub fn kind(name: &str) -> Option<Kind> {
    suffix(name).map(|(_, kind)| kind)
}

/// The name without its archive extension: "photos.tar.gz" gives "photos".
pub fn stem(name: &str) -> &str {
    suffix(name).map_or(name, |(at, _)| &name[..at])
}

/// How much one unpacking may write, against decompression bombs.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bytes: u64,
    pub entries: u64,
}

pub const UNLIMITED: Limits = Limits {
    bytes: u64::MAX,
    entries: u64::MAX,
};

/// Archives larger than this, packed or unpacked, are not unpacked to go
/// inside. `X` still extracts them.
pub const BROWSE: Limits = Limits {
    bytes: 1 << 30,
    entries: 100_000,
};

/// Reports progress as (done, total), in units only the ratio matters for.
pub type Progress<'a> = &'a mut dyn FnMut(u64, u64);

/// Unpacks `archive` into the folder `into`, which must exist and be empty.
/// Returns the bytes written. On error `into` may hold part of the archive;
/// the caller removes it.
pub fn unpack(
    archive: &Path,
    into: &Path,
    limits: Limits,
    cancel: &AtomicBool,
    progress: Progress,
) -> io::Result<u64> {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let kind = kind(&name).ok_or_else(|| invalid("lsd can't open this kind of archive."))?;
    let file = File::open(archive)?;
    let mut out = Out {
        root: into.to_path_buf(),
        limits,
        cancel,
        written: 0,
        entries: 0,
        made: HashSet::new(),
        dirs: Vec::new(),
        links: Vec::new(),
        buf: vec![0; 1 << 16],
    };
    match kind {
        Kind::Zip => unzip(file, &mut out, progress)?,
        Kind::Tar(codec) => untar(file, codec, &mut out, progress)?,
    }
    out.finish()
}

fn unzip(file: File, out: &mut Out, progress: Progress) -> io::Result<()> {
    let mut zip = zip::ZipArchive::new(BufReader::new(file))?;
    // The sizes are the archive's word and may lie, so `Out` also counts
    // what it really writes. But a bomb that admits it is one is refused
    // before anything is written.
    let (mut declared, mut total) = (0u64, 0u64);
    for i in 0..zip.len() {
        let f = zip.by_index_data(i)?;
        if f.encrypted() {
            return Err(invalid("It's protected with a password."));
        }
        declared = declared.saturating_add(f.size());
        total = total.saturating_add(f.compressed_size());
    }
    if declared > out.limits.bytes || zip.len() as u64 > out.limits.entries {
        return Err(too_large());
    }
    let mut done = 0;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        done += f.compressed_size();
        let name = f.name()?.into_owned();
        let Some(rel) = inside(name.as_bytes(), true)? else {
            continue;
        };
        if mac_junk(&rel) {
            continue;
        }
        let mode = f.unix_mode();
        let mtime = zip_mtime(&f);
        if f.is_dir() {
            out.dir(&rel, mode.unwrap_or(0o755), mtime)?;
        } else if f.is_symlink() {
            let mut target = Vec::new();
            (&mut f).take(4096).read_to_end(&mut target)?;
            out.symlink(&rel, &target)?;
        } else {
            out.file(&rel, &mut f, mode.unwrap_or(0o644), mtime)?;
        }
        progress(done, total);
    }
    Ok(())
}

/// The modified time: the Unix one if the zip has it, else the DOS one, which
/// is local time.
fn zip_mtime<R: Read>(f: &zip::read::ZipFile<R>) -> Option<SystemTime> {
    for field in f.extra_data_fields() {
        if let zip::ExtraField::ExtendedTimestamp(t) = field
            && let Some(secs) = t.mod_time()
        {
            return Some(UNIX_EPOCH + Duration::from_secs(secs.into()));
        }
    }
    let t = f.last_modified()?;
    #[cfg(windows)]
    {
        let local = windows_sys::Win32::Foundation::SYSTEMTIME {
            wYear: t.year(),
            wMonth: t.month().into(),
            wDayOfWeek: 0,
            wDay: t.day().into(),
            wHour: t.hour().into(),
            wMinute: t.minute().into(),
            wSecond: t.second().into(),
            wMilliseconds: 0,
        };
        crate::win::from_local_time(&local)
    }
    #[cfg(unix)]
    zip_mtime_unix(t)
}

#[cfg(unix)]
fn zip_mtime_unix(t: zip::DateTime) -> Option<SystemTime> {
    // SAFETY: tm is plain data, and mktime only reads and normalizes it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = i32::from(t.year()) - 1900;
    tm.tm_mon = i32::from(t.month()) - 1;
    tm.tm_mday = t.day().into();
    tm.tm_hour = t.hour().into();
    tm.tm_min = t.minute().into();
    tm.tm_sec = t.second().into();
    tm.tm_isdst = -1;
    // SAFETY: as above.
    let secs = unsafe { libc::mktime(&mut tm) };
    u64::try_from(secs)
        .ok()
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

/// Counts the bytes read from the archive file, for progress.
struct Counted<R> {
    inner: R,
    read: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

fn untar(file: File, codec: Codec, out: &mut Out, progress: Progress) -> io::Result<()> {
    let total = file.metadata()?.len();
    let read = Rc::new(Cell::new(0));
    let raw = BufReader::with_capacity(
        1 << 16,
        Counted {
            inner: file,
            read: read.clone(),
        },
    );
    let stream: Box<dyn Read> = match codec {
        Codec::Plain => Box::new(raw),
        Codec::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(raw)),
        Codec::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(raw)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(raw, true)),
        Codec::Zstd => Box::new(zstd::stream::read::Decoder::with_buffer(raw)?),
    };
    let mut tar = tar::Archive::new(stream);
    for entry in tar.entries()? {
        let mut entry = entry?;
        progress(read.get(), total);
        let Some(rel) = inside(&entry.path_bytes(), false)? else {
            continue;
        };
        if mac_junk(&rel) {
            continue;
        }
        let header = entry.header();
        let kind = header.entry_type();
        let mode = header.mode().unwrap_or(0o644);
        let mtime = header
            .mtime()
            .ok()
            .map(|s| UNIX_EPOCH + Duration::from_secs(s));
        if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() {
            out.file(&rel, &mut entry, mode, mtime)?;
        } else if kind.is_dir() {
            out.dir(&rel, mode, mtime)?;
        } else if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name_bytes()
                .ok_or_else(|| invalid("It has a link with no target."))?
                .into_owned();
            if kind.is_symlink() {
                out.symlink(&rel, &target)?;
            } else {
                // A hard link names another item of the archive.
                let target = inside(&target, false)?.ok_or_else(|| escapes(&target))?;
                out.hard_link(&rel, &target)?;
            }
        }
        // Devices and pipes are skipped. Long names and pax headers are
        // applied by the tar crate before an entry gets here.
    }
    progress(total, total);
    Ok(())
}

/// An entry's name as a path inside the destination, or None for the
/// destination itself ("", "./"). Refuses anything that could land outside
/// it, even "a/../b": a real archive has no reason to write that.
fn inside(name: &[u8], backslash: bool) -> io::Result<Option<PathBuf>> {
    // Windows reads a backslash in any name as a separator.
    let backslash = backslash || cfg!(windows);
    let sep = |b: &u8| *b == b'/' || (backslash && *b == b'\\');
    if name.contains(&0) || name.first().is_some_and(sep) {
        return Err(escapes(name));
    }
    let mut path = PathBuf::new();
    for (i, part) in name.split(sep).enumerate() {
        match part {
            b"" | b"." => {}
            b".." => return Err(escapes(name)),
            // "C:" is a drive on Windows: a root.
            [letter, b':'] if i == 0 && letter.is_ascii_alphabetic() => return Err(escapes(name)),
            _ if cfg!(windows) && !windows_name(part) => return Err(escapes(name)),
            _ => path.push(&*crate::sys::os_str(part)),
        }
    }
    Ok((!path.as_os_str().is_empty()).then_some(path))
}

/// Whether Windows takes `part` as the plain name it looks like. It drops a
/// dot or space at the end (so ".. " is ".."), reads `:` as a drive or a
/// stream, keeps some characters out of names, and opens CON, NUL and the
/// like as devices, with any extension.
fn windows_name(part: &[u8]) -> bool {
    const RESERVED: [&[u8]; 4] = [b"CON", b"PRN", b"AUX", b"NUL"];
    const NUMBERED: [&[u8]; 2] = [b"COM", b"LPT"];
    if part.ends_with(b".") || part.ends_with(b" ") {
        return false;
    }
    if part.iter().any(|&b| b < 0x20 || b"<>:\"|?*".contains(&b)) {
        return false;
    }
    let stem = part
        .split(|&b| b == b'.')
        .next()
        .unwrap_or(part)
        .trim_ascii_end();
    let device = RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r))
        || NUMBERED.iter().any(|r| {
            stem.len() == 4 && stem[..3].eq_ignore_ascii_case(r) && stem[3].is_ascii_digit()
        });
    !device
}

/// Finder adds `__MACOSX` to zips it makes: resource forks nobody wants as
/// files.
fn mac_junk(rel: &Path) -> bool {
    rel.components().next() == Some(Component::Normal(OsStr::new("__MACOSX")))
}

/// Writes entries under `root`, keeping count against the limits.
struct Out<'a> {
    root: PathBuf,
    limits: Limits,
    cancel: &'a AtomicBool,
    written: u64,
    entries: u64,
    /// Folders known to exist, relative to `root`.
    made: HashSet<PathBuf>,
    /// Folder entries, to get their permissions and times once filled.
    dirs: Vec<(PathBuf, u32, Option<SystemTime>)>,
    /// Symlinks (where, target), made last.
    links: Vec<(PathBuf, PathBuf)>,
    buf: Vec<u8>,
}

impl Out<'_> {
    fn count(&mut self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        self.entries += 1;
        if self.entries > self.limits.entries {
            return Err(too_large());
        }
        Ok(())
    }

    /// Makes `rel` and the folders above it. None of them can be a link,
    /// since links come last, but each is checked to be a real folder anyway.
    fn mkdirs(&mut self, rel: &Path) -> io::Result<()> {
        let mut at = PathBuf::new();
        for part in rel.components() {
            at.push(part);
            if self.made.contains(&at) {
                continue;
            }
            let path = self.root.join(&at);
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(clash(&at)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    #[cfg_attr(windows, allow(unused_mut))]
                    let mut builder = DirBuilder::new();
                    #[cfg(unix)]
                    builder.mode(0o755);
                    builder.create(&path)?;
                }
                Err(err) => return Err(err),
            }
            self.made.insert(at.clone());
        }
        Ok(())
    }

    fn parents(&mut self, rel: &Path) -> io::Result<()> {
        match rel.parent() {
            Some(parent) => self.mkdirs(parent),
            None => Ok(()),
        }
    }

    fn dir(&mut self, rel: &Path, mode: u32, mtime: Option<SystemTime>) -> io::Result<()> {
        self.count()?;
        self.mkdirs(rel)?;
        self.dirs.push((rel.to_path_buf(), mode, mtime));
        Ok(())
    }

    /// The path for a new file at `rel`. A later entry with the same name
    /// replaces an earlier file, as tar does.
    fn fresh(&mut self, rel: &Path) -> io::Result<PathBuf> {
        self.parents(rel)?;
        let path = self.root.join(rel);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => fs::remove_file(&path)?,
            Ok(_) => return Err(clash(rel)),
            Err(_) => {}
        }
        Ok(path)
    }

    fn file(
        &mut self,
        rel: &Path,
        data: &mut dyn Read,
        mode: u32,
        mtime: Option<SystemTime>,
    ) -> io::Result<()> {
        self.count()?;
        let path = self.fresh(rel)?;
        let mut file = File::options();
        file.write(true).create_new(true);
        #[cfg(unix)]
        file.mode(0o600);
        let mut file = file.open(&path)?;
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(stopped());
            }
            let n = match data.read(&mut self.buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            };
            self.written += n as u64;
            if self.written > self.limits.bytes {
                return Err(too_large());
            }
            file.write_all(&self.buf[..n])?;
        }
        if let Some(mtime) = mtime {
            file.set_times(FileTimes::new().set_modified(mtime))?;
        }
        // No setuid, setgid or sticky bits from an archive, and always
        // readable by its owner. Windows has no modes to give.
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode((mode & 0o777) | 0o400))?;
        #[cfg(windows)]
        let _ = mode;
        Ok(())
    }

    /// Accepts a link only if it is relative and stays inside: worked out
    /// from where the link sits, `..` never climbs above the root.
    fn symlink(&mut self, rel: &Path, target: &[u8]) -> io::Result<()> {
        self.count()?;
        let sep = |b: &u8| *b == b'/' || (cfg!(windows) && *b == b'\\');
        if target.is_empty() || target.contains(&0) || target.first().is_some_and(sep) {
            return Err(escapes(target));
        }
        let mut depth = rel.components().count() - 1;
        for part in target.split(sep) {
            match part {
                b"" | b"." => {}
                b".." => depth = depth.checked_sub(1).ok_or_else(|| escapes(target))?,
                _ if cfg!(windows) && !windows_name(part) => return Err(escapes(target)),
                _ => depth += 1,
            }
        }
        self.parents(rel)?;
        let mut target = PathBuf::from(crate::sys::os_str(target).into_owned());
        // Windows follows a link only through backslashes.
        if cfg!(windows) {
            target = target.components().collect();
        }
        self.links.push((rel.to_path_buf(), target));
        Ok(())
    }

    fn hard_link(&mut self, rel: &Path, target: &Path) -> io::Result<()> {
        self.count()?;
        let from = self.root.join(target);
        // Only to a file already unpacked: never a folder, never a link.
        if !fs::symlink_metadata(&from).is_ok_and(|m| m.is_file()) {
            return Err(invalid("It has a link to an item it doesn't hold."));
        }
        let path = self.fresh(rel)?;
        fs::hard_link(from, path)
    }

    fn finish(mut self) -> io::Result<u64> {
        let mut made = Vec::new();
        let mut queue = std::mem::take(&mut self.links);
        // Everything else is unpacked by now, so on Windows the target is
        // there to tell a link to a folder from one to a file, which can't
        // change once it's made. A link to another link waits for that one:
        // each round makes those whose target is there, and once none is,
        // the rest.
        let there = |(rel, target): &(PathBuf, PathBuf)| {
            !cfg!(windows)
                || self
                    .root
                    .join(rel)
                    .parent()
                    .is_some_and(|dir| dir.join(target).exists())
        };
        while !queue.is_empty() {
            let (mut now, mut later): (Vec<_>, Vec<_>) = queue.into_iter().partition(there);
            if now.is_empty() {
                std::mem::swap(&mut now, &mut later);
            }
            for (rel, target) in now {
                match crate::sys::symlink(&target, &self.root.join(&rel)) {
                    Ok(()) => made.push((rel, target)),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                        return Err(clash(&rel));
                    }
                    // The archive's other items still come out.
                    Err(err) if not_allowed(&err) => {}
                    Err(err) => return Err(err),
                }
            }
            queue = later;
        }
        self.links = made;
        // Each link was checked on its own, but one can point through
        // another ("a" to ".", "b" to "a/x/../.."), so now that all exist,
        // where each really leads is checked too. A link that leads nowhere
        // is dropped: it could only ever lead outside once the folders it
        // names were made.
        let root = fs::canonicalize(&self.root)?;
        for (rel, target) in &self.links {
            let path = self.root.join(rel);
            match fs::canonicalize(&path) {
                Ok(real) if real.starts_with(&root) => {}
                Ok(_) => return Err(escapes(target.as_os_str().as_encoded_bytes())),
                Err(_) => remove_link(&path)?,
            }
        }
        // Deepest first, since filling a folder changes its modified time.
        let mut dirs = self.dirs;
        dirs.sort_by_key(|(rel, ..)| std::cmp::Reverse(rel.components().count()));
        for (rel, mode, mtime) in dirs {
            let dir = crate::fsops::open_dir(&self.root.join(rel))?;
            if let Some(mtime) = mtime {
                dir.set_times(FileTimes::new().set_modified(mtime))?;
            }
            // Always open to its owner, so it can be filled and removed.
            #[cfg(unix)]
            dir.set_permissions(fs::Permissions::from_mode((mode & 0o777) | 0o700))?;
            #[cfg(windows)]
            let _ = mode;
        }
        Ok(self.written)
    }
}

/// Whether `err` is Windows refusing a link: it makes them only in Developer
/// Mode or for an admin (ERROR_PRIVILEGE_NOT_HELD).
fn not_allowed(err: &io::Error) -> bool {
    cfg!(windows) && err.raw_os_error() == Some(1314)
}

/// Removes a link, which on Windows may be a link to a folder.
fn remove_link(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|err| {
        if cfg!(windows) {
            fs::remove_dir(path)
        } else {
            Err(err)
        }
    })
}

/// Unpacks `archive` as the folder `dest`. When `dest` is taken it becomes
/// "dest 2", "dest 3", and so on. An archive holding just one folder gives
/// that folder's contents, not a folder in a folder. Returns what it made.
pub fn extract(
    archive: &Path,
    dest: &Path,
    cancel: &AtomicBool,
    progress: Progress,
) -> io::Result<Vec<PathBuf>> {
    let (Some(dir), Some(name)) = (dest.parent(), dest.file_name()) else {
        return Err(invalid("Pick a folder to extract to."));
    };
    fs::create_dir_all(dir)?;
    // Next to the result, so moving it into place is a rename, and hidden
    // while it fills.
    let temp = scratch(dir)?;
    let result = unpack(archive, &temp, UNLIMITED, cancel, progress).and_then(|_| {
        let src = single_folder(&temp)?.unwrap_or_else(|| temp.clone());
        place(&src, dir, name)
    });
    // Gone already when it was moved into place whole.
    let _ = fs::remove_dir_all(&temp);
    result.map(|made| vec![made])
}

fn scratch(dir: &Path) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".lsd-extract-{}-{n}", std::process::id()));
        match fs::create_dir(&path) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            result => return result.map(|()| path),
        }
    }
}

/// The only item in `dir`, when that is a folder.
fn single_folder(dir: &Path) -> io::Result<Option<PathBuf>> {
    let mut items = fs::read_dir(dir)?;
    let (Some(first), None) = (items.next().transpose()?, items.next()) else {
        return Ok(None);
    };
    Ok(first.file_type()?.is_dir().then(|| first.path()))
}

/// "photos", "photos 2", "photos 3", ...
fn numbered(name: &OsStr, n: u32) -> OsString {
    let mut bytes = name.as_encoded_bytes().to_vec();
    if n > 1 {
        bytes.extend_from_slice(format!(" {n}").as_bytes());
    }
    crate::sys::os_string(bytes)
}

/// Moves the folder `src` to the first free `dir/name`, `dir/name 2`, ...
/// Making the empty folder claims the name, and renaming onto an empty
/// folder replaces it, so nothing that was there is ever overwritten.
fn place(src: &Path, dir: &Path, name: &OsStr) -> io::Result<PathBuf> {
    for n in 1.. {
        let dest = dir.join(numbered(name, n));
        match fs::create_dir(&dest) {
            Ok(()) => {
                return fs::rename(src, &dest)
                    .map(|()| dest.clone())
                    .inspect_err(|_| {
                        let _ = fs::remove_dir(&dest);
                    });
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    unreachable!("names ran out")
}

/// Where `X` extracts by default: next to the archive, named after it, like
/// Archive Utility.
pub fn default_dest(dir: &Path, archive_name: &str) -> PathBuf {
    let name = OsStr::new(stem(archive_name));
    (1..)
        .map(|n| dir.join(numbered(name, n)))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap_or_else(|| dir.join(name))
}

// The browsing cache: `<cache>/archives/<key>/` holds an archive unpacked,
// and `<key>.size` its size in bytes. The size file's modified time is when
// it was last used, for evicting the least recently used.

/// Bytes the cache may hold before the least recently used are removed.
const CACHE_BYTES: u64 = 2 << 30;

pub fn cache_root() -> PathBuf {
    crate::thumb::cache_dir().join("archives")
}

/// The archive unpacked in the cache, unpacking it first unless an unchanged
/// copy is there. `keep` are copies in use, never evicted.
pub fn browse(
    archive: &Path,
    keep: &[PathBuf],
    cancel: &AtomicBool,
    progress: Progress,
) -> io::Result<PathBuf> {
    browse_in(&cache_root(), CACHE_BYTES, archive, keep, cancel, progress)
}

fn browse_in(
    root: &Path,
    budget: u64,
    archive: &Path,
    keep: &[PathBuf],
    cancel: &AtomicBool,
    progress: Progress,
) -> io::Result<PathBuf> {
    let meta = fs::metadata(archive)?;
    fs::create_dir_all(root)?;
    let key = format!("{:016x}", key(archive, &meta));
    let dir = root.join(&key);
    let stamp = root.join(format!("{key}.size"));
    if stamp.is_file() && dir.is_dir() {
        File::options()
            .write(true)
            .open(&stamp)?
            .set_modified(SystemTime::now())?;
        return Ok(dir);
    }
    if meta.len() > BROWSE.bytes {
        return Err(too_large());
    }
    // Left over from an eviction or a crash.
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    evict(root, keep, budget.saturating_sub(meta.len()));
    let part = root.join(format!(".part-{}-{key}", std::process::id()));
    let _ = fs::remove_dir_all(&part);
    fs::create_dir(&part)?;
    let written = match unpack(archive, &part, BROWSE, cancel, progress) {
        Ok(n) => n,
        Err(err) => {
            let _ = fs::remove_dir_all(&part);
            return Err(err);
        }
    };
    if let Err(err) = fs::rename(&part, &dir) {
        let _ = fs::remove_dir_all(&part);
        // Another lsd unpacked the same archive meanwhile.
        if !dir.is_dir() {
            return Err(err);
        }
    }
    fs::write(&stamp, written.to_string())?;
    let mut keep = keep.to_vec();
    keep.push(dir.clone());
    evict(root, &keep, budget);
    Ok(dir)
}

/// The cache key: a changed archive gets a fresh copy.
fn key(archive: &Path, meta: &fs::Metadata) -> u64 {
    // FNV-1a: stable across runs and Rust versions, unlike DefaultHasher.
    struct Fnv(u64);
    impl Hasher for Fnv {
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        fn finish(&self) -> u64 {
            self.0
        }
    }
    let mut h = Fnv(0xcbf2_9ce4_8422_2325);
    h.write(archive.as_os_str().as_encoded_bytes());
    h.write_u8(0);
    h.write_u64(meta.len());
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    h.write_u64(mtime.as_secs());
    h.write_u32(mtime.subsec_nanos());
    h.finish()
}

/// Removes the least recently used copies until the cache fits `budget`,
/// and unfinished ones a day old.
fn evict(root: &Path, keep: &[PathBuf], budget: u64) {
    let day_old = |m: &fs::Metadata| {
        m.modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(86_400))
    };
    let mut copies = Vec::new();
    for item in fs::read_dir(root).into_iter().flatten().flatten() {
        let (path, name) = (item.path(), item.file_name());
        let Ok(meta) = item.metadata() else { continue };
        if name.as_encoded_bytes().starts_with(b".part-") {
            if day_old(&meta) {
                let _ = fs::remove_dir_all(&path);
            }
        } else if path.extension() == Some(OsStr::new("size")) {
            let size = fs::read_to_string(&path)
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            copies.push((meta.modified().ok(), size, path));
        }
    }
    let mut total: u64 = copies.iter().map(|(_, size, _)| size).sum();
    copies.sort_by_key(|(used, ..)| *used);
    for (_, size, stamp) in copies {
        if total <= budget {
            break;
        }
        let dir = stamp.with_extension("");
        if keep.contains(&dir) {
            continue;
        }
        // The stamp first, so a half-removed copy never reads as complete.
        let _ = fs::remove_file(&stamp);
        let _ = fs::remove_dir_all(&dir);
        total -= size;
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn escapes(name: &[u8]) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "It has an item that points outside it: {}",
            String::from_utf8_lossy(name)
        ),
    )
}

fn clash(rel: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("It has two different items named {}", rel.display()),
    )
}

/// Too large to unpack for going inside. The browser offers `X` instead.
fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::FileTooLarge, "It's too large to open here.")
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Stopped.")
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::fsops::tests::TempDir;

    enum Item<'a> {
        File(&'a str, &'a [u8], u32),
        Dir(&'a str),
        Link(&'a str, &'a str),
        Hard(&'a str, &'a str),
    }
    use Item::*;

    const MTIME: u64 = 1_600_000_000;

    /// A tar written header by header, so it can hold names a careful
    /// writer would refuse.
    fn tar(items: &[Item]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for item in items {
            let mut h = tar::Header::new_gnu();
            let (name, data, kind, link, mode): (&str, &[u8], _, &str, u32) = match *item {
                File(n, d, m) => (n, d, tar::EntryType::Regular, "", m),
                Dir(n) => (n, b"", tar::EntryType::Directory, "", 0o755),
                Link(n, t) => (n, b"", tar::EntryType::Symlink, t, 0o777),
                Hard(n, t) => (n, b"", tar::EntryType::Link, t, 0o644),
            };
            let old = h.as_old_mut();
            old.name[..name.len()].copy_from_slice(name.as_bytes());
            old.linkname[..link.len()].copy_from_slice(link.as_bytes());
            h.set_entry_type(kind);
            h.set_mode(mode);
            h.set_size(data.len() as u64);
            h.set_mtime(MTIME);
            h.set_cksum();
            b.append(&h, data).unwrap();
        }
        b.into_inner().unwrap()
    }

    fn zip(items: &[Item]) -> Vec<u8> {
        use zip::write::SimpleFileOptions;
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        for item in items {
            match *item {
                File(n, d, m) => {
                    z.start_file(n, opts.unix_permissions(m)).unwrap();
                    z.write_all(d).unwrap();
                }
                Dir(n) => z.add_directory(n, opts).unwrap(),
                Link(n, t) => z.add_symlink(n, t, opts).unwrap(),
                Hard(..) => unreachable!("zips have no hard links"),
            }
        }
        z.finish().unwrap().into_inner()
    }

    fn compress(codec: Codec, tar: Vec<u8>) -> Vec<u8> {
        match codec {
            Codec::Plain => tar,
            Codec::Gzip => {
                let mut e = flate2::write::GzEncoder::new(Vec::new(), Default::default());
                e.write_all(&tar).unwrap();
                e.finish().unwrap()
            }
            Codec::Bzip2 => {
                let mut e = bzip2::write::BzEncoder::new(Vec::new(), Default::default());
                e.write_all(&tar).unwrap();
                e.finish().unwrap()
            }
            Codec::Xz => {
                let opts = lzma_rust2::XzOptions::with_preset(1);
                let mut e = lzma_rust2::XzWriter::new(Vec::new(), opts).unwrap();
                e.write_all(&tar).unwrap();
                e.finish().unwrap()
            }
            Codec::Zstd => zstd::encode_all(&tar[..], 1).unwrap(),
        }
    }

    /// Writes an archive named `name` into `dir`, built for its extension.
    fn make(dir: &Path, name: &str, items: &[Item]) -> PathBuf {
        let path = dir.join(name);
        let bytes = match kind(name).unwrap() {
            Kind::Zip => zip(items),
            Kind::Tar(codec) => compress(codec, tar(items)),
        };
        fs::write(&path, bytes).unwrap();
        path
    }

    fn unpack_to(archive: &Path, limits: Limits) -> (PathBuf, io::Result<u64>) {
        let mut into = archive.as_os_str().to_owned();
        into.push(".out");
        let into = PathBuf::from(into);
        fs::create_dir(&into).unwrap();
        let result = unpack(
            archive,
            &into,
            limits,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        (into, result)
    }

    const SAMPLE: &[Item] = &[
        Dir("top/"),
        File("top/run.sh", b"#!/bin/sh\necho hi\n", 0o755),
        Dir("top/docs/"),
        File("top/docs/a.txt", b"hello", 0o644),
        Link("top/link", "run.sh"),
        Link("top/docs/up", "../run.sh"),
    ];

    #[test]
    fn names_tell_the_kind_and_the_stem() {
        assert_eq!(kind("a.ZIP"), Some(Kind::Zip));
        assert_eq!(kind("a.tar.gz"), Some(Kind::Tar(Codec::Gzip)));
        assert_eq!(kind("a.tbz2"), Some(Kind::Tar(Codec::Bzip2)));
        assert_eq!(kind("a.txz"), Some(Kind::Tar(Codec::Xz)));
        assert_eq!(kind("a.tar.zst"), Some(Kind::Tar(Codec::Zstd)));
        assert_eq!(kind("a.7z"), None);
        assert_eq!(kind(".zip"), None, "a dotfile, not an archive");
        assert_eq!(stem("photos.tar.gz"), "photos");
        assert_eq!(stem("v1.2.zip"), "v1.2");
        assert_eq!(stem("notes.txt"), "notes.txt");
    }

    #[test]
    fn every_format_unpacks_files_folders_links_and_modes() {
        let tmp = TempDir::new();
        let links = tmp.links_work();
        for name in [
            "s.zip",
            "s.tar",
            "s.tar.gz",
            "s.tgz",
            "s.tar.bz2",
            "s.tbz2",
            "s.tar.xz",
            "s.txz",
            "s.tar.zst",
            "s.tzst",
        ] {
            let archive = make(tmp.path(), name, SAMPLE);
            let (out, result) = unpack_to(&archive, BROWSE);
            result.unwrap_or_else(|e| panic!("{name}: {e}"));
            let top = out.join("top");
            let run = top.join("run.sh");
            assert_eq!(
                fs::read(top.join("docs/a.txt")).unwrap(),
                b"hello",
                "{name}"
            );
            #[cfg(unix)]
            {
                let mode = fs::metadata(&run).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o755, "{name}: executable bits");
            }
            if links {
                assert_eq!(
                    fs::read_link(top.join("link")).unwrap(),
                    Path::new("run.sh")
                );
                assert_eq!(
                    fs::read(top.join("docs/up")).unwrap(),
                    b"#!/bin/sh\necho hi\n"
                );
            } else {
                assert!(!top.join("link").exists(), "{name}: skipped");
            }
            if name != "s.zip" {
                let mtime = fs::metadata(&run).unwrap().modified().unwrap();
                assert_eq!(mtime, UNIX_EPOCH + Duration::from_secs(MTIME), "{name}");
                let dir = fs::metadata(top.join("docs")).unwrap().modified().unwrap();
                assert_eq!(
                    dir,
                    UNIX_EPOCH + Duration::from_secs(MTIME),
                    "{name}: folder"
                );
            }
        }
    }

    #[test]
    fn extract_unwraps_a_single_folder_and_never_overwrites() {
        let tmp = TempDir::new();
        let archive = make(tmp.path(), "photos.zip", SAMPLE);
        let none = AtomicBool::new(false);
        let dest = default_dest(tmp.path(), "photos.zip");
        assert_eq!(dest, tmp.path().join("photos"));
        let made = extract(&archive, &dest, &none, &mut |_, _| {}).unwrap();
        assert_eq!(made, [tmp.path().join("photos")]);
        assert!(dest.join("run.sh").is_file(), "top/ is not nested");
        // Taken now, so the next one is numbered.
        assert_eq!(
            default_dest(tmp.path(), "photos.zip"),
            tmp.path().join("photos 2")
        );
        let made = extract(&archive, &dest, &none, &mut |_, _| {}).unwrap();
        assert_eq!(made, [tmp.path().join("photos 2")]);
        assert_eq!(fs::read(dest.join("docs/a.txt")).unwrap(), b"hello");

        // Two items at the top stay together in the new folder.
        let loose = make(
            tmp.path(),
            "loose.tar",
            &[File("a", b"1", 0o644), Dir("b/")],
        );
        let dest = tmp.path().join("loose");
        extract(&loose, &dest, &none, &mut |_, _| {}).unwrap();
        assert!(dest.join("a").is_file() && dest.join("b").is_dir());
        // No scratch folders left behind.
        let hidden = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .count();
        assert_eq!(hidden, 0);
    }

    #[test]
    fn names_that_leave_the_folder_are_refused() {
        let tmp = TempDir::new();
        let cases: &[(&str, &str)] = &[
            ("dots.tar", "../evil"),
            ("deep.tar", "a/../../evil"),
            ("abs.tar", "/tmp/evil"),
            ("dots.zip", "../evil"),
            ("slash.zip", "..\\evil"),
            ("drive.zip", "C:/evil"),
            ("abs.zip", "/tmp/evil"),
        ];
        for (name, entry) in cases {
            let archive = make(tmp.path(), name, &[File(entry, b"x", 0o644)]);
            let (out, result) = unpack_to(&archive, UNLIMITED);
            let err = result.expect_err(name);
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name}");
            assert!(err.to_string().contains("outside"), "{name}: {err}");
            assert!(!tmp.path().join("evil").exists(), "{name}");
            assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "{name}");
        }
    }

    #[test]
    fn links_that_lead_outside_are_refused() {
        let tmp = TempDir::new();
        // Something outside for a link to reach.
        fs::write(tmp.path().join("secret"), b"x").unwrap();
        let cases: &[(&str, &[Item])] = &[
            ("up.tar", &[Link("l", "../secret")]),
            ("abs.tar", &[Link("l", "/etc/passwd")]),
            ("hard.tar", &[Hard("h", "../secret")]),
            ("up.zip", &[Link("l", "../secret")]),
            // Each link stays inside on its own, but "a" leads back to the
            // top, so "z" climbs out through it.
            (
                "chain.tar",
                &[
                    Link("a", "."),
                    Dir("x/y/"),
                    Link("z", "a/x/y/../../../secret"),
                ],
            ),
            // A file written through a link: the link can't be made over
            // the folder the file needed.
            (
                "through.tar",
                &[Link("d", ".."), File("d/secret", b"y", 0o644)],
            ),
            (
                "through.zip",
                &[Link("d", "."), File("d/evil", b"y", 0o644)],
            ),
        ];
        let links = tmp.links_work();
        for (name, items) in cases {
            // Without links, none is made to climb through.
            if *name == "chain.tar" && !links {
                continue;
            }
            let archive = make(tmp.path(), name, items);
            let (out, result) = unpack_to(&archive, UNLIMITED);
            // Windows takes the `..`s out of a link's target before it
            // follows the links in it, so there "z" can't climb out through
            // "a", and leads nowhere.
            if cfg!(windows) && *name == "chain.tar" {
                result.unwrap();
                assert!(!out.join("z").exists());
                continue;
            }
            let err = result.expect_err(name);
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name}: {err}");
        }
        assert_eq!(fs::read(tmp.path().join("secret")).unwrap(), b"x");
        assert!(!Path::new("/tmp/evil").exists());
    }

    /// On Windows a link is to a folder or to a file once and for all, so a
    /// link to a link to a folder must wait for that one.
    #[test]
    fn a_link_to_a_link_to_a_folder_works() {
        let tmp = TempDir::new();
        if !tmp.links_work() {
            return;
        }
        let items = [
            Link("first", "second"),
            Link("second", "real"),
            Dir("real/"),
            File("real/a.txt", b"hello", 0o644),
        ];
        let archive = make(tmp.path(), "chain.tar", &items);
        let (out, result) = unpack_to(&archive, UNLIMITED);
        result.unwrap();
        assert_eq!(fs::read(out.join("first/a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn limits_stop_bombs() {
        let tmp = TempDir::new();
        let big = vec![0u8; 64 << 10];
        let small = Limits {
            bytes: 32 << 10,
            entries: 10,
        };
        // A zip says how big it is: refused before writing anything.
        let archive = make(tmp.path(), "bomb.zip", &[File("zeros", &big, 0o644)]);
        let (out, result) = unpack_to(&archive, small);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        // A compressed tar only shows as it unpacks.
        let archive = make(tmp.path(), "bomb.tar.gz", &[File("zeros", &big, 0o644)]);
        let (_, result) = unpack_to(&archive, small);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        let many: Vec<String> = (0..20).map(|i| format!("f{i}")).collect();
        let items: Vec<Item> = many.iter().map(|n| File(n, b"", 0o644)).collect();
        let archive = make(tmp.path(), "many.tar.zst", &items);
        let (_, result) = unpack_to(&archive, small);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn stopping_ends_an_extraction_and_cleans_up() {
        let tmp = TempDir::new();
        let archive = make(tmp.path(), "a.tar", SAMPLE);
        let stop = AtomicBool::new(true);
        let dest = tmp.path().join("a");
        let err = extract(&archive, &dest, &stop, &mut |_, _| {}).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1, "only a.tar");
    }

    #[test]
    fn the_cache_reuses_refreshes_and_evicts() {
        let tmp = TempDir::new();
        let root = tmp.path().join("cache");
        let none = AtomicBool::new(false);
        let archive = make(tmp.path(), "a.zip", SAMPLE);
        let open = |keep: &[PathBuf]| {
            browse_in(&root, 1 << 30, &archive, keep, &none, &mut |_, _| {}).unwrap()
        };
        let first = open(&[]);
        assert!(first.join("top/run.sh").is_file());
        assert_eq!(open(&[]), first, "unchanged: the same copy");
        make(tmp.path(), "a.zip", &[File("new.txt", b"changed", 0o644)]);
        let second = open(&[]);
        assert_ne!(second, first, "changed: a fresh copy");
        assert!(second.join("new.txt").is_file());

        // Least recently used first, never one in use.
        let stamps: Vec<PathBuf> = ["x", "y", "z"]
            .iter()
            .enumerate()
            .map(|(age, key)| {
                fs::create_dir(root.join(key)).unwrap();
                let stamp = root.join(format!("{key}.size"));
                fs::write(&stamp, "100").unwrap();
                let used = SystemTime::now() - Duration::from_secs(1000 - age as u64);
                fs::File::options()
                    .write(true)
                    .open(&stamp)
                    .unwrap()
                    .set_modified(used)
                    .unwrap();
                stamp
            })
            .collect();
        let keep = [root.join("x"), first.clone(), second.clone()];
        // 300 in the three, and 30 or so in the two real copies.
        evict(&root, &keep, 290);
        assert!(root.join("x").is_dir(), "in use");
        assert!(
            !root.join("y").exists() && !stamps[1].exists(),
            "oldest free one goes"
        );
        assert!(root.join("z").is_dir());
    }
}
