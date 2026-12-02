use std::cmp::Ordering;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One file system item, with the metadata every view needs. Built from a
/// single `lstat` (plus a `stat` for symlinks) so listing stays cheap.
#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    /// True for directories and symlinks that point at directories.
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub mode: u32,
    /// Windows' hidden attribute. A name starting with a dot hides an item
    /// everywhere.
    pub hidden_attr: bool,
}

impl Entry {
    pub fn from_path(path: &Path) -> io::Result<Entry> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let lmeta = fs::symlink_metadata(path)?;
        Ok(Entry::from_metadata(name, path.to_path_buf(), &lmeta))
    }

    fn from_metadata(name: String, path: PathBuf, lmeta: &Metadata) -> Entry {
        let is_symlink = lmeta.file_type().is_symlink();
        // Follow symlinks for type and size, but keep the link itself when the target is gone.
        let followed = if is_symlink {
            fs::metadata(&path).ok()
        } else {
            None
        };
        let meta = followed.as_ref().unwrap_or(lmeta);
        // A link's own permission bits mean nothing (always rwx on Linux), so a
        // broken link mustn't read as executable.
        let broken = is_symlink && followed.is_none();
        Entry {
            name,
            path,
            is_dir: meta.is_dir(),
            is_symlink,
            size: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            mode: if broken { 0 } else { mode_of(meta) },
            hidden_attr: hidden_attr(lmeta),
        }
    }

    pub fn is_hidden(&self) -> bool {
        self.name.starts_with('.') || self.hidden_attr
    }

    /// Lowercased extension without the dot, or "" when there is none.
    pub fn ext(&self) -> String {
        self.ext_raw().to_ascii_lowercase()
    }

    /// The extension as written, borrowed, for comparing without allocating.
    fn ext_raw(&self) -> &str {
        if self.is_dir {
            return "";
        }
        Path::new(&self.name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
    }
}

#[cfg(unix)]
fn mode_of(meta: &Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode()
}

#[cfg(not(unix))]
fn mode_of(_: &Metadata) -> u32 {
    0
}

#[cfg(windows)]
fn hidden_attr(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    meta.file_attributes() & HIDDEN != 0
}

#[cfg(not(windows))]
fn hidden_attr(_: &Metadata) -> bool {
    false
}

/// Reads a directory. Entries that vanish between readdir and stat are skipped.
/// In the Recycle Bin, items show by the names they had.
pub fn read_dir(dir: &Path, show_hidden: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let trash = crate::fsops::is_recycle_bin(dir);
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let mut name = item.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        if trash {
            if !crate::fsops::listed_in_trash(&item.file_name()) {
                continue;
            }
            if let Some(original) = crate::fsops::origin(&item.path())
                .as_deref()
                .and_then(Path::file_name)
            {
                name = original.to_string_lossy().into_owned();
            }
        }
        let Ok(lmeta) = item.metadata() else { continue };
        let entry = Entry::from_metadata(name, item.path(), &lmeta);
        // Checked again: in the Recycle Bin the name is only known now.
        if show_hidden || !entry.is_hidden() {
            entries.push(entry);
        }
    }
    Ok(entries)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum SortKey {
    #[default]
    Name,
    Kind,
    Date,
    Size,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sort {
    pub key: SortKey,
    pub reverse: bool,
    pub dirs_first: bool,
}

pub fn sort(entries: &mut [Entry], sort: Sort) {
    sort_with(entries, sort, |e| Some(e.size));
}

/// Like `sort`, with each item's size from `size`. Items without one sort
/// as the smallest.
pub fn sort_with(entries: &mut [Entry], sort: Sort, size: impl Fn(&Entry) -> Option<u64>) {
    entries.sort_by(|a, b| {
        if sort.dirs_first && a.is_dir != b.is_dir {
            return b.is_dir.cmp(&a.is_dir);
        }
        let ord = match sort.key {
            SortKey::Name => Ordering::Equal,
            SortKey::Kind => a
                .ext_raw()
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(b.ext_raw().bytes().map(|c| c.to_ascii_lowercase())),
            // Newest and largest first, like Finder and `ls -t` / `ls -S`.
            SortKey::Date => b.modified.cmp(&a.modified),
            SortKey::Size => size(b).cmp(&size(a)),
        }
        .then_with(|| natural_cmp(&a.name, &b.name));
        if sort.reverse { ord.reverse() } else { ord }
    });
}

/// Finder-style name order: case-insensitive, and digit runs compare by value,
/// so "file 2" sorts before "file 10".
pub fn natural_cmp(mut a: &str, mut b: &str) -> Ordering {
    loop {
        match (a.chars().next(), b.chars().next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (na, rest_a) = split_number(a);
                let (nb, rest_b) = split_number(b);
                let (na, nb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
                if ord != Ordering::Equal {
                    return ord;
                }
                (a, b) = (rest_a, rest_b);
            }
            (Some(x), Some(y)) => {
                let ord = if x.is_ascii() && y.is_ascii() {
                    x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase())
                } else {
                    x.to_lowercase().cmp(y.to_lowercase())
                };
                if ord != Ordering::Equal {
                    return ord;
                }
                (a, b) = (&a[x.len_utf8()..], &b[y.len_utf8()..]);
            }
        }
    }
}

/// The run of ASCII digits at the start of `s`, and what follows it.
fn split_number(s: &str) -> (&str, &str) {
    s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn broken_link_is_not_executable() {
        let tmp = crate::fsops::tests::TempDir::new();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        let entry = Entry::from_path(&link).unwrap();
        assert!(entry.is_symlink);
        assert_eq!(entry.mode & 0o111, 0);
    }

    #[test]
    fn natural_order_matches_finder() {
        let mut names = vec!["file10", "File2", "file1", "alpha", "file02b"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, ["alpha", "file1", "File2", "file02b", "file10"]);
    }
}
