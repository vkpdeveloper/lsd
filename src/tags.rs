//! File tags, kept where other apps look for them: Finder's tags on macOS
//! (the `com.apple.metadata:_kMDItemUserTags` attribute), and on Linux
//! `user.xdg.tags`, which Dolphin and Baloo read and write. Windows has none
//! that apps share, so there lsd keeps Linux's list in an NTFS stream of the
//! file's own, which goes wherever the file goes on the disk.
//!
//! lsd also keeps an index of the tags it has set or seen, in a small SQLite
//! file. It lists a tag's files without Spotlight or Baloo, holds tags for
//! disks that can't store attributes, and keeps the colors chosen in lsd,
//! which can go beyond Finder's seven. The files stay the truth: whenever lsd
//! reads a file's tags, the index is corrected to match.

#[cfg(unix)]
use std::ffi::CString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::time::Duration;

use rusqlite::Connection;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub color: Color,
}

impl Tag {
    /// A tag in the color its name suggests, if any: "Red" is red.
    pub fn named(name: String) -> Tag {
        Tag {
            color: Color::of_name(&name),
            name,
        }
    }
}

/// A tag's color: Finder's seven, plus teal and pink, which Finder stores as
/// no color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    None,
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
    Gray,
}

impl Color {
    /// In the order Tab cycles through them.
    pub const ALL: [Color; 10] = [
        Color::None,
        Color::Red,
        Color::Orange,
        Color::Yellow,
        Color::Green,
        Color::Teal,
        Color::Blue,
        Color::Purple,
        Color::Pink,
        Color::Gray,
    ];

    /// The number Finder stores after a tag's name.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn finder(self) -> u8 {
        match self {
            Color::Gray => 1,
            Color::Green => 2,
            Color::Purple => 3,
            Color::Blue => 4,
            Color::Yellow => 5,
            Color::Red => 6,
            Color::Orange => 7,
            Color::None | Color::Teal | Color::Pink => 0,
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn from_finder(n: u8) -> Color {
        match n {
            1 => Color::Gray,
            2 => Color::Green,
            3 => Color::Purple,
            4 => Color::Blue,
            5 => Color::Yellow,
            6 => Color::Red,
            7 => Color::Orange,
            _ => Color::None,
        }
    }

    /// Its name, as the index stores it.
    pub fn name(self) -> &'static str {
        match self {
            Color::None => "none",
            Color::Red => "red",
            Color::Orange => "orange",
            Color::Yellow => "yellow",
            Color::Green => "green",
            Color::Teal => "teal",
            Color::Blue => "blue",
            Color::Purple => "purple",
            Color::Pink => "pink",
            Color::Gray => "gray",
        }
    }

    fn parse(name: &str) -> Option<Color> {
        Color::ALL.into_iter().find(|c| c.name() == name)
    }

    /// The color a tag's name suggests: Finder's default tags are named
    /// after their colors.
    fn of_name(tag: &str) -> Color {
        let lower = tag.to_lowercase();
        let lower = if lower == "grey" { "gray" } else { &lower };
        Color::parse(lower).unwrap_or(Color::None)
    }

    pub fn next(self) -> Color {
        let i = Color::ALL.iter().position(|&c| c == self).unwrap_or(0);
        Color::ALL[(i + 1) % Color::ALL.len()]
    }
}

/// Whether `name` can be a tag: Linux keeps tags in one comma-separated
/// list, and Finder puts the color after a newline.
pub fn valid(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains([',', '\n'])
}

/// Whether `path` can carry tags: a local file, not one inside an archive
/// being browsed or on a remote server (`/ssh:host/...`).
pub fn can_tag(path: &Path) -> bool {
    path.is_absolute()
        && !path.as_os_str().as_encoded_bytes().starts_with(b"/ssh:")
        && !path.starts_with(crate::archive::cache_root())
}

// Reading and writing a file's tags

#[cfg(target_os = "macos")]
const FINDER_TAGS: &str = "com.apple.metadata:_kMDItemUserTags";
#[cfg(target_os = "macos")]
const FINDER_INFO: &str = "com.apple.FinderInfo";
#[cfg(all(unix, not(target_os = "macos")))]
const XDG_TAGS: &str = "user.xdg.tags";

/// The tags on `path`. An error means it can't say, as on a disk that
/// doesn't store attributes.
#[cfg(target_os = "macos")]
pub fn read(path: &Path) -> io::Result<Vec<Tag>> {
    if let Some(data) = xattr::get(path, FINDER_TAGS)? {
        let lines = bplist::decode(&data).ok_or(io::ErrorKind::InvalidData)?;
        return Ok(lines.iter().map(|line| from_finder(line)).collect());
    }
    // Before tags, Finder had one color label. It still shows it as a tag.
    let info = xattr::get(path, FINDER_INFO)?.unwrap_or_default();
    Ok(match Color::from_finder(label(&info)) {
        Color::None => Vec::new(),
        color => vec![Tag {
            name: english(color).into(),
            color,
        }],
    })
}

/// Sets the tags on `path`, as Finder does: the list, even when empty, and
/// the old color label set to the last colored tag, for apps that only know
/// labels.
#[cfg(target_os = "macos")]
pub fn write(path: &Path, tags: &[Tag]) -> io::Result<()> {
    let lines: Vec<String> = tags
        .iter()
        .map(|t| format!("{}\n{}", t.name, t.color.finder()))
        .collect();
    xattr::set(path, FINDER_TAGS, &bplist::encode(&lines))?;
    let wanted = tags
        .iter()
        .rev()
        .map(|t| t.color.finder())
        .find(|&n| n != 0)
        .unwrap_or(0);
    let mut info = xattr::get(path, FINDER_INFO)?.unwrap_or_default();
    if label(&info) == wanted {
        return Ok(());
    }
    info.resize(32, 0);
    info[9] = info[9] & !0x0E | wanted << 1;
    // Finder removes FinderInfo once nothing is left in it.
    if info.iter().all(|&b| b == 0) {
        xattr::remove(path, FINDER_INFO)
    } else {
        xattr::set(path, FINDER_INFO, &info)
    }
}

/// The color label in FinderInfo: bits 1 to 3 of byte 9, the Finder flags.
#[cfg(target_os = "macos")]
fn label(info: &[u8]) -> u8 {
    info.get(9).map_or(0, |b| b >> 1 & 7)
}

/// What Finder calls a label's color in English.
#[cfg(target_os = "macos")]
fn english(color: Color) -> &'static str {
    match color {
        Color::Gray => "Gray",
        Color::Green => "Green",
        Color::Purple => "Purple",
        Color::Blue => "Blue",
        Color::Yellow => "Yellow",
        Color::Red => "Red",
        Color::Orange => "Orange",
        Color::None | Color::Teal | Color::Pink => "",
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn read(path: &Path) -> io::Result<Vec<Tag>> {
    let data = xattr::get(path, XDG_TAGS)?.unwrap_or_default();
    Ok(parse_xdg(&data).into_iter().map(Tag::named).collect())
}

/// Sets `user.xdg.tags`, or removes it when there are none, as Dolphin does.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn write(path: &Path, tags: &[Tag]) -> io::Result<()> {
    if tags.is_empty() {
        return xattr::remove(path, XDG_TAGS);
    }
    xattr::set(path, XDG_TAGS, format_xdg(tags).as_bytes())
}

#[cfg(windows)]
pub fn read(path: &Path) -> io::Result<Vec<Tag>> {
    match fs::read(stream(path)?) {
        Ok(data) => Ok(parse_xdg(&data).into_iter().map(Tag::named).collect()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

/// Writes the stream, or removes it when there are none. Windows counts a
/// stream's change as the file's, so its modified time is put back.
#[cfg(windows)]
pub fn write(path: &Path, tags: &[Tag]) -> io::Result<()> {
    let stream = stream(path)?;
    let modified = fs::metadata(path)?.modified()?;
    if tags.is_empty() {
        match fs::remove_file(&stream) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            done => done?,
        }
    } else {
        fs::write(&stream, format_xdg(tags))?;
    }
    crate::fsops::open_dir(path)?.set_modified(modified)
}

/// `path:lsd.tags`, the stream lsd keeps tags in. Unsupported on a disk
/// without streams, like FAT, which leaves the tags to the index.
#[cfg(windows)]
fn stream(path: &Path) -> io::Result<PathBuf> {
    if !crate::win::named_streams(path) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut name = path.as_os_str().to_owned();
    name.push(":lsd.tags");
    Ok(name.into())
}

/// Whether `err` from [`write`] means the disk can't keep tags, so the index
/// alone holds them.
pub fn unsupported(err: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(err.raw_os_error(), Some(n) if n == libc::ENOTSUP || n == libc::EOPNOTSUPP)
    }
    #[cfg(windows)]
    {
        err.kind() == io::ErrorKind::Unsupported
    }
}

/// A tag as Finder stores it: "Name\n6", the color's number after the name.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn from_finder(line: &str) -> Tag {
    let (name, n) = line.split_once('\n').unwrap_or((line, "0"));
    Tag {
        name: name.into(),
        color: Color::from_finder(n.parse().unwrap_or(0)),
    }
}

/// `user.xdg.tags` is the names joined by commas, with no escaping; empty
/// names are skipped.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn parse_xdg(data: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(data)
        .split(',')
        .filter(|name| !name.is_empty())
        .map(String::from)
        .collect()
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn format_xdg(tags: &[Tag]) -> String {
    let names: Vec<&str> = tags.iter().map(|t| t.name.as_str()).collect();
    names.join(",")
}

/// Extended attributes, following symlinks: Linux allows no user attributes
/// on a link itself.
#[cfg(unix)]
mod xattr {
    use std::ffi::{CString, c_char, c_void};
    use std::io;
    use std::path::Path;

    use super::c_path;

    #[cfg(target_os = "macos")]
    const MISSING: i32 = libc::ENOATTR;
    #[cfg(not(target_os = "macos"))]
    const MISSING: i32 = libc::ENODATA;

    // SAFETY, for the three wrappers: the callers pass NUL-terminated
    // strings, and `value` is valid for `size` bytes.
    #[cfg(target_os = "macos")]
    unsafe fn getxattr(
        p: *const c_char,
        n: *const c_char,
        value: *mut c_void,
        size: usize,
    ) -> isize {
        unsafe { libc::getxattr(p, n, value, size, 0, 0) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn setxattr(
        p: *const c_char,
        n: *const c_char,
        value: *const c_void,
        size: usize,
    ) -> i32 {
        unsafe { libc::setxattr(p, n, value, size, 0, 0) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn removexattr(p: *const c_char, n: *const c_char) -> i32 {
        unsafe { libc::removexattr(p, n, 0) }
    }
    #[cfg(not(target_os = "macos"))]
    unsafe fn getxattr(
        p: *const c_char,
        n: *const c_char,
        value: *mut c_void,
        size: usize,
    ) -> isize {
        unsafe { libc::getxattr(p, n, value, size) }
    }
    #[cfg(not(target_os = "macos"))]
    unsafe fn setxattr(
        p: *const c_char,
        n: *const c_char,
        value: *const c_void,
        size: usize,
    ) -> i32 {
        unsafe { libc::setxattr(p, n, value, size, 0) }
    }
    #[cfg(not(target_os = "macos"))]
    unsafe fn removexattr(p: *const c_char, n: *const c_char) -> i32 {
        unsafe { libc::removexattr(p, n) }
    }

    /// The attribute's value, or None when the file has none by that name.
    pub fn get(path: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
        let (path, name) = (c_path(path)?, attr(name));
        loop {
            // SAFETY: a null buffer of size 0 asks only for the size.
            let size = unsafe { getxattr(path.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0) };
            if size < 0 {
                return missing(io::Error::last_os_error());
            }
            let mut buf = vec![0u8; size as usize];
            // SAFETY: buf has room for buf.len() bytes.
            let n = unsafe {
                getxattr(
                    path.as_ptr(),
                    name.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if n >= 0 {
                buf.truncate(n as usize);
                return Ok(Some(buf));
            }
            let err = io::Error::last_os_error();
            // ERANGE: it grew in between, so ask for its size again.
            if err.raw_os_error() != Some(libc::ERANGE) {
                return missing(err);
            }
        }
    }

    pub fn set(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
        let (path, name) = (c_path(path)?, attr(name));
        // SAFETY: value is valid for value.len() bytes.
        let r = unsafe {
            setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
            )
        };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Removes the attribute. Fine when there is none.
    pub fn remove(path: &Path, name: &str) -> io::Result<()> {
        let (path, name) = (c_path(path)?, attr(name));
        // SAFETY: both are NUL-terminated.
        if unsafe { removexattr(path.as_ptr(), name.as_ptr()) } == 0 {
            return Ok(());
        }
        missing(io::Error::last_os_error()).map(|_| ())
    }

    fn attr(name: &str) -> CString {
        CString::new(name).expect("attribute names have no NUL")
    }

    fn missing(err: io::Error) -> io::Result<Option<Vec<u8>>> {
        if err.raw_os_error() == Some(MISSING) {
            Ok(None)
        } else {
            Err(err)
        }
    }
}

#[cfg(unix)]
fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// Binary property lists, just enough for Finder's tags: an array of
/// strings, in Apple's `bplist00` format.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod bplist {
    /// The strings in an array, or None when `data` is anything else.
    pub fn decode(data: &[u8]) -> Option<Vec<String>> {
        if !data.starts_with(b"bplist00") || data.len() < 8 + 32 {
            return None;
        }
        // The trailer: sizes of offsets and object references, then the
        // number of objects, the top one and where the offset table is.
        let trailer = &data[data.len() - 32..];
        let (offset_size, ref_size) = (trailer[6] as usize, trailer[7] as usize);
        let count = number(&trailer[8..16]);
        let top = number(&trailer[16..24]);
        let table = number(&trailer[24..32]);
        let offset = |object: usize| -> Option<usize> {
            if object >= count {
                return None;
            }
            let at = table.checked_add(object.checked_mul(offset_size)?)?;
            Some(number(slice(data, at, offset_size)?))
        };
        let at = offset(top)?;
        if data.get(at)? >> 4 != 0xA {
            return None;
        }
        let (len, mut at) = length(data, at)?;
        let mut out = Vec::new();
        for _ in 0..len {
            let object = number(slice(data, at, ref_size)?);
            at += ref_size;
            out.push(string(data, offset(object)?)?);
        }
        Some(out)
    }

    pub fn encode(strings: &[String]) -> Vec<u8> {
        let count = strings.len() + 1;
        let ref_size = size_for(count as u64);
        let mut out = b"bplist00".to_vec();
        // The array is object 0, and its strings are 1 to n.
        let mut offsets = vec![out.len()];
        header(&mut out, 0xA, strings.len());
        for i in 1..count {
            put(&mut out, i as u64, ref_size);
        }
        for s in strings {
            offsets.push(out.len());
            if s.is_ascii() {
                header(&mut out, 0x5, s.len());
                out.extend_from_slice(s.as_bytes());
            } else {
                let units: Vec<u16> = s.encode_utf16().collect();
                header(&mut out, 0x6, units.len());
                for unit in units {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
            }
        }
        let table = out.len();
        let offset_size = size_for(table as u64);
        for at in offsets {
            put(&mut out, at as u64, offset_size);
        }
        out.extend_from_slice(&[0; 6]);
        out.push(offset_size as u8);
        out.push(ref_size as u8);
        out.extend_from_slice(&(count as u64).to_be_bytes());
        out.extend_from_slice(&0u64.to_be_bytes());
        out.extend_from_slice(&(table as u64).to_be_bytes());
        out
    }

    /// A marker with the object's kind and length: the length in its low
    /// four bits, or 15 and an integer after it.
    fn header(out: &mut Vec<u8>, kind: u8, len: usize) {
        if len < 15 {
            out.push(kind << 4 | len as u8);
            return;
        }
        out.push(kind << 4 | 0xF);
        let size = size_for(len as u64);
        out.push(0x10 | size.trailing_zeros() as u8);
        put(out, len as u64, size);
    }

    /// The length of the object at `at`, and where its contents start.
    fn length(data: &[u8], at: usize) -> Option<(usize, usize)> {
        let low = data.get(at)? & 0xF;
        if low != 0xF {
            return Some((low as usize, at + 1));
        }
        let marker = *data.get(at + 1)?;
        if marker >> 4 != 0x1 {
            return None;
        }
        let size = 1usize << (marker & 0xF);
        Some((number(slice(data, at + 2, size)?), at + 2 + size))
    }

    /// An ASCII or UTF-16 string.
    fn string(data: &[u8], at: usize) -> Option<String> {
        let kind = data.get(at)? >> 4;
        let (len, at) = length(data, at)?;
        match kind {
            0x5 => Some(String::from_utf8_lossy(slice(data, at, len)?).into_owned()),
            0x6 => {
                let units: Vec<u16> = slice(data, at, len.checked_mul(2)?)?
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&b| u16::from_be_bytes(b))
                    .collect();
                String::from_utf16(&units).ok()
            }
            _ => None,
        }
    }

    fn slice(data: &[u8], at: usize, len: usize) -> Option<&[u8]> {
        data.get(at..at.checked_add(len)?)
    }

    /// A big-endian unsigned number, as long as it fits.
    fn number(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .fold(0usize, |n, &b| n.wrapping_shl(8) | b as usize)
    }

    fn size_for(n: u64) -> usize {
        match n {
            0..=0xFF => 1,
            0x100..=0xFFFF => 2,
            0x1_0000..=0xFFFF_FFFF => 4,
            _ => 8,
        }
    }

    fn put(out: &mut Vec<u8>, n: u64, size: usize) {
        out.extend_from_slice(&n.to_be_bytes()[8 - size..]);
    }
}

// lsd's index

/// The tags lsd has set or seen, by file, and the colors of tags.
pub struct Index(Connection);

impl Index {
    /// `$XDG_DATA_HOME/lsd/tags.db`, else `~/.local/share/lsd/tags.db`, or
    /// `%APPDATA%\lsd\tags.db` on Windows.
    pub fn path() -> Option<PathBuf> {
        // Tests build many browsers, and must leave the real index alone.
        if cfg!(test) {
            return None;
        }
        let data = crate::sys::base_dir(crate::sys::Base::Data)?;
        Some(data.join("lsd").join("tags.db"))
    }

    pub fn open(path: &Path) -> rusqlite::Result<Index> {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let db = Connection::open(path)?;
        // Other lsd windows may be writing.
        db.busy_timeout(Duration::from_secs(1))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS tags (name TEXT PRIMARY KEY, color TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS tagged (
                 path BLOB NOT NULL,
                 tag TEXT NOT NULL,
                 PRIMARY KEY (path, tag)
             );
             CREATE INDEX IF NOT EXISTS tagged_by_tag ON tagged (tag);",
        )?;
        Ok(Index(db))
    }

    /// The tags `path` has, as far as the index knows, in the file's order.
    pub fn tags_of(&self, path: &Path) -> rusqlite::Result<Vec<String>> {
        let mut q = self
            .0
            .prepare("SELECT tag FROM tagged WHERE path = ?1 ORDER BY rowid")?;
        q.query_map([path.as_os_str().as_encoded_bytes()], |row| row.get(0))?
            .collect()
    }

    /// Records that `path` has exactly `tags`.
    pub fn set(&self, path: &Path, tags: &[String]) -> rusqlite::Result<()> {
        let key = path.as_os_str().as_encoded_bytes();
        let tx = self.0.unchecked_transaction()?;
        tx.execute("DELETE FROM tagged WHERE path = ?1", [key])?;
        for tag in tags {
            tx.execute(
                "INSERT OR IGNORE INTO tagged (path, tag) VALUES (?1, ?2)",
                (key, tag),
            )?;
        }
        tx.commit()
    }

    pub fn files(&self, tag: &str) -> rusqlite::Result<Vec<PathBuf>> {
        let mut q = self.0.prepare("SELECT path FROM tagged WHERE tag = ?1")?;
        q.query_map([tag], |row| row.get::<_, Vec<u8>>(0))?
            .map(|bytes| Ok(crate::sys::os_string(bytes?).into()))
            .collect()
    }

    /// The tags some file has, by name.
    pub fn in_use(&self) -> rusqlite::Result<Vec<String>> {
        let mut q = self
            .0
            .prepare("SELECT DISTINCT tag FROM tagged ORDER BY tag COLLATE NOCASE")?;
        q.query_map([], |row| row.get(0))?.collect()
    }

    /// Every tag with a color of its own.
    pub fn colors(&self) -> rusqlite::Result<Vec<(String, Color)>> {
        let mut q = self.0.prepare("SELECT name, color FROM tags")?;
        q.query_map([], |row| {
            let color: String = row.get(1)?;
            Ok((row.get(0)?, Color::parse(&color).unwrap_or(Color::None)))
        })?
        .collect()
    }

    /// Gives `tag` a color, or with `learned`, only when it has none yet:
    /// a color seen on a file doesn't override one chosen in lsd.
    pub fn set_color(&self, tag: &str, color: Color, learned: bool) -> rusqlite::Result<()> {
        let sql = if learned {
            "INSERT OR IGNORE INTO tags (name, color) VALUES (?1, ?2)"
        } else {
            "INSERT OR REPLACE INTO tags (name, color) VALUES (?1, ?2)"
        };
        self.0.execute(sql, (tag, color.name())).map(|_| ())
    }
}

// Finding a tag's files

/// Every file with `tag` that lsd's index and Spotlight or Baloo know of,
/// checked against the files themselves. Index rows found wrong on the way
/// are corrected: lsd may not have seen a file untagged or deleted.
pub fn files_with(tag: &str, index: Option<&Index>) -> Vec<PathBuf> {
    let mut paths = index
        .and_then(|index| index.files(tag).ok())
        .unwrap_or_default();
    paths.extend(search(tag));
    paths.sort();
    paths.dedup();
    paths.retain(|path| has(path, tag, index));
    paths
}

fn has(path: &Path, tag: &str, index: Option<&Index>) -> bool {
    let indexed = || index.and_then(|index| index.tags_of(path).ok());
    if fs::symlink_metadata(path).is_err() {
        // Gone. A missing folder may be a disk not plugged in, whose files
        // the index may be all that remembers.
        if let Some(index) = index
            && path.parent().is_some_and(Path::is_dir)
        {
            let _ = index.set(path, &[]);
        }
        return false;
    }
    match read(path) {
        Ok(tags) => {
            let names: Vec<String> = tags.into_iter().map(|t| t.name).collect();
            if let Some(index) = index
                && indexed().is_some_and(|known| known != names)
            {
                let _ = index.set(path, &names);
            }
            names.iter().any(|name| name == tag)
        }
        // The file can't say, so the index is all there is.
        Err(_) => indexed().is_some_and(|known| known.iter().any(|name| name == tag)),
    }
}

/// Files Spotlight has with `tag`. It indexes most of the disk, though not
/// temporary folders.
#[cfg(target_os = "macos")]
fn search(tag: &str) -> Vec<PathBuf> {
    let query = format!("kMDItemUserTags == '{}'", escape_query(tag));
    paths(Command::new("mdfind").arg("-0").arg(query), b'\0')
}

/// Spotlight's query strings take a backslash before a quote or backslash,
/// and `*` is a wildcard unless escaped.
#[cfg(target_os = "macos")]
fn escape_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '\'' | '"' | '*') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Files Baloo has with `tag`, when Baloo is installed.
#[cfg(all(unix, not(target_os = "macos")))]
fn search(tag: &str) -> Vec<PathBuf> {
    // Baloo's queries have no way to quote a double quote.
    if tag.contains('"') {
        return Vec::new();
    }
    let query = format!("tags:\"{tag}\"");
    ["baloosearch6", "baloosearch"]
        .iter()
        .map(|program| paths(Command::new(program).arg(&query), b'\n'))
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// Windows Search knows nothing of lsd's streams: the index is all there is.
#[cfg(windows)]
fn search(_tag: &str) -> Vec<PathBuf> {
    Vec::new()
}

/// The absolute paths a command prints, split at `sep`. None when it can't run.
#[cfg(unix)]
fn paths(command: &mut Command, sep: u8) -> Vec<PathBuf> {
    let Ok(out) = command.stdin(Stdio::null()).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    out.stdout
        .split(|&b| b == sep)
        .map(|line| PathBuf::from(&*crate::sys::os_str(line)))
        .filter(|path| path.is_absolute())
        .collect()
}

/// The tags offered before any is used: Finder's favorites on macOS, which
/// the user may have renamed, else Finder's seven defaults.
pub fn favorites() -> Vec<Tag> {
    let names = finder_favorites();
    let names = if names.is_empty() {
        ["Red", "Orange", "Yellow", "Green", "Blue", "Purple", "Gray"]
            .map(String::from)
            .to_vec()
    } else {
        names
    };
    names.into_iter().map(Tag::named).collect()
}

#[cfg(target_os = "macos")]
fn finder_favorites() -> Vec<String> {
    let Some(home) = crate::places::home_dir() else {
        return Vec::new();
    };
    let plist = home.join("Library/Preferences/com.apple.finder.plist");
    let out = Command::new("plutil")
        .args(["-extract", "FavoriteTagNames", "json", "-o", "-"])
        .arg(plist)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(out) = out else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<String>>(&out.stdout)
        .unwrap_or_default()
        .into_iter()
        .filter(|name| valid(name))
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn finder_favorites() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    /// What Finder wrote for Green, "Café ☕" (no color) and Orange.
    const FINDER: &str = "62 70 6C 69 73 74 30 30 A3 01 02 03 57 47 72 65 65 6E 0A 32 68 00 43 00 61 00 66 00 E9 00 20 26 15 00 0A 00 30 58 4F 72 61 6E 67 65 0A 37 08 0C 14 25 00 00 00 00 00 00 01 01 00 00 00 00 00 00 00 04 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 2E";

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn writes_tags_as_finder_does() {
        let finder = strings(&["Green\n2", "Café ☕\n0", "Orange\n7"]);
        assert_eq!(bplist::encode(&finder), hex(FINDER));
        assert_eq!(bplist::decode(&hex(FINDER)), Some(finder));
        let red = "62 70 6C 69 73 74 30 30 A1 01 55 52 65 64 0A 36 08 0A 00 00 00 00 00 00 01 01 00 00 00 00 00 00 00 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 10";
        assert_eq!(bplist::encode(&strings(&["Red\n6"])), hex(red));
    }

    #[test]
    fn bplist_round_trips() {
        let long = "A tag named at some length\n0".to_string();
        let many: Vec<String> = (0..300).map(|i| format!("Tag {i} ✓\n0")).collect();
        for list in [
            vec![],
            strings(&["Work\n0", "Ünïcødé 日本\n4", "😀\n0"]),
            vec![long],
            many,
        ] {
            assert_eq!(bplist::decode(&bplist::encode(&list)), Some(list));
        }
        assert_eq!(bplist::decode(b"bplist00"), None, "cut short");
        assert_eq!(bplist::decode(&hex(FINDER)[..60]), None, "cut short");
    }

    #[test]
    fn finder_lines_hold_name_and_color() {
        assert_eq!(
            from_finder("Red\n6"),
            Tag {
                name: "Red".into(),
                color: Color::Red
            }
        );
        assert_eq!(from_finder("Work").color, Color::None);
        for color in Color::ALL {
            let back = Color::from_finder(color.finder());
            assert!(back == color || color.finder() == 0, "{color:?}");
        }
    }

    #[test]
    fn xdg_tags_are_comma_separated() {
        assert_eq!(
            parse_xdg(b"Work,,Big plans,"),
            strings(&["Work", "Big plans"])
        );
        assert_eq!(parse_xdg(b""), Vec::<String>::new());
        let tags = [Tag::named("Work".into()), Tag::named("Café".into())];
        assert_eq!(format_xdg(&tags), "Work,Café");
        assert!(!valid("a,b") && !valid(" ") && valid("Big plans"));
    }

    #[test]
    fn names_suggest_colors() {
        assert_eq!(Tag::named("Grey".into()).color, Color::Gray);
        assert_eq!(Tag::named("red".into()).color, Color::Red);
        assert_eq!(Tag::named("Work".into()).color, Color::None);
        assert_eq!(Color::Gray.next(), Color::None);
    }

    #[test]
    fn only_local_paths_take_tags() {
        assert!(can_tag(&std::env::temp_dir().join("a")));
        assert!(!can_tag(Path::new("/ssh:host/home/a")));
        assert!(!can_tag(Path::new("a")));
        assert!(!can_tag(&crate::archive::cache_root().join("x/a")));
    }

    #[cfg(target_os = "macos")]
    fn xattr_wx(name: &str, value: &str, path: &Path) {
        let ok = Command::new("xattr")
            .args(["-wx", name, value])
            .arg(path)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_what_finder_wrote() {
        let dir = TempDir::new();
        let file = dir.path().join("a");
        fs::write(&file, "").unwrap();
        assert_eq!(read(&file).unwrap(), []);
        xattr_wx(FINDER_TAGS, FINDER, &file);
        let names: Vec<(String, Color)> = read(&file)
            .unwrap()
            .into_iter()
            .map(|t| (t.name, t.color))
            .collect();
        assert_eq!(
            names,
            [
                ("Green".into(), Color::Green),
                ("Café ☕".into(), Color::None),
                ("Orange".into(), Color::Orange)
            ]
        );

        // A color label from before tags reads as its color's tag.
        let old = dir.path().join("b");
        fs::write(&old, "").unwrap();
        let info = "00 00 00 00 00 00 00 00 00 08 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";
        xattr_wx(FINDER_INFO, info, &old);
        assert_eq!(read(&old).unwrap(), [Tag::named("Blue".into())]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn writes_the_label_finder_shows() {
        let dir = TempDir::new();
        let file = dir.path().join("a");
        fs::write(&file, "").unwrap();
        let tags = [
            Tag::named("Orange".into()),
            Tag::named("Green".into()),
            Tag {
                name: "Work".into(),
                color: Color::Teal,
            },
        ];
        write(&file, &tags).unwrap();
        let info = xattr::get(&file, FINDER_INFO).unwrap().unwrap();
        assert_eq!(label(&info), 2, "the last colored tag: Green");
        let back = read(&file).unwrap();
        assert_eq!(back[2].color, Color::None, "teal is lsd's own");
        assert_eq!(back[..2], tags[..2]);

        write(&file, &[]).unwrap();
        assert_eq!(read(&file).unwrap(), []);
        let list = xattr::get(&file, FINDER_TAGS).unwrap();
        assert_eq!(list.as_deref().map(bplist::decode), Some(Some(vec![])));
        assert_eq!(
            xattr::get(&file, FINDER_INFO).unwrap(),
            None,
            "removed once empty"
        );
    }

    #[test]
    fn index_follows_the_files() {
        let dir = TempDir::new();
        let index = Index::open(&dir.path().join("lsd/tags.db")).unwrap();
        let (a, b, gone) = (
            dir.path().join("a"),
            dir.path().join("b"),
            dir.path().join("gone"),
        );
        fs::write(&a, "").unwrap();
        fs::write(&b, "").unwrap();
        let work = Tag::named("lsd test".into());
        write(&a, std::slice::from_ref(&work)).unwrap();
        for path in [&a, &b, &gone] {
            index
                .set(path, &strings(&["lsd test", "lsd test 2"]))
                .unwrap();
        }
        assert_eq!(
            index.tags_of(&a).unwrap(),
            strings(&["lsd test", "lsd test 2"])
        );
        assert_eq!(
            index.in_use().unwrap(),
            strings(&["lsd test", "lsd test 2"])
        );

        // b's own tags say it has none, and gone is gone. The name is one
        // Spotlight won't know from real files.
        assert_eq!(
            files_with("lsd test", Some(&index)),
            std::slice::from_ref(&a)
        );
        assert_eq!(index.tags_of(&a).unwrap(), strings(&["lsd test"]));
        assert_eq!(index.tags_of(&b).unwrap(), Vec::<String>::new());
        assert_eq!(index.tags_of(&gone).unwrap(), Vec::<String>::new());
        assert_eq!(index.in_use().unwrap(), strings(&["lsd test"]));

        index.set_color("lsd test", Color::Teal, false).unwrap();
        index.set_color("lsd test", Color::Blue, true).unwrap();
        assert_eq!(index.colors().unwrap(), [("lsd test".into(), Color::Teal)]);
    }

    #[cfg(windows)]
    #[test]
    fn tags_go_with_the_file_and_keep_its_time() {
        let dir = TempDir::new();
        let file = dir.path().join("a.txt");
        fs::write(&file, "hi").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        crate::fsops::open_dir(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(read(&file).unwrap(), []);

        let tags = [Tag::named("Work".into()), Tag::named("Café".into())];
        write(&file, &tags).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), old);
        assert_eq!(fs::read(&file).unwrap(), b"hi", "the file's data stays");
        let moved = dir.path().join("b.txt");
        fs::rename(&file, &moved).unwrap();
        assert_eq!(read(&moved).unwrap(), tags);

        write(&moved, &[]).unwrap();
        assert_eq!(read(&moved).unwrap(), []);
        assert!(fs::metadata(stream(&moved).unwrap()).is_err(), "removed");
        write(&moved, &[]).unwrap();
        assert_eq!(fs::metadata(&moved).unwrap().modified().unwrap(), old);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn spotlight_queries_are_escaped() {
        assert_eq!(escape_query(r#"it's "a*b"\"#), r#"it\'s \"a\*b\"\\"#);
    }
}
