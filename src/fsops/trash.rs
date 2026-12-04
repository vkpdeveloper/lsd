//! Moving one item to the Trash, and finding where an item in the Trash
//! came from, to put it back.

use std::io;
use std::path::{Path, PathBuf};

/// Moves `path` to the Trash and returns where it ended up. Goes through
/// NSFileManager, the system's way to trash a file. Foundation is loaded
/// here, not linked, so runs that trash nothing don't pay for it.
///
/// NSFileManager leaves no record for Finder's Put Back, so lsd keeps its
/// own of where the item came from.
#[cfg(target_os = "macos")]
pub fn trash_item(path: &Path) -> io::Result<PathBuf> {
    let original = std::path::absolute(path)?;
    let trashed = ns_trash(&original)?;
    if let Some(file) = record::file() {
        // Only Put Back needs it, so failing to note it doesn't fail the trashing.
        let _ = record::add(&file, &trashed, &original);
    }
    Ok(trashed)
}

#[cfg(target_os = "macos")]
fn ns_trash(path: &Path) -> io::Result<PathBuf> {
    use std::ffi::{CStr, c_char};
    use std::os::unix::ffi::OsStrExt;
    use std::ptr::null_mut;

    use crate::thumb::objc::{self, Id, Pool, msg};

    // For a proper NotFound instead of a Foundation message.
    let meta = std::fs::symlink_metadata(path)?;
    if objc::dlopen(c"/System/Library/Frameworks/Foundation.framework/Foundation").is_null() {
        return Err(io::Error::other("Foundation could not be loaded."));
    }
    let _pool = Pool::new();
    // SAFETY: Foundation is loaded, and every message matches its documented
    // signature. Results are autoreleased and drained with the pool.
    unsafe {
        let url = objc::file_url(path, meta.is_dir());
        if url.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Not a valid path.",
            ));
        }
        let manager = msg!(objc::class(c"NSFileManager"), c"defaultManager"; Id);
        let mut trashed: Id = null_mut();
        let mut error: Id = null_mut();
        let ok = msg!(manager, c"trashItemAtURL:resultingItemURL:error:",
            url => Id, &mut trashed => *mut Id, &mut error => *mut Id; bool);
        if !ok {
            let message = objc::string(msg!(error, c"localizedDescription"; Id));
            return Err(io::Error::other(
                message.unwrap_or_else(|| "Couldn't move it to the Trash.".into()),
            ));
        }
        let repr = if trashed.is_null() {
            std::ptr::null()
        } else {
            msg!(trashed, c"fileSystemRepresentation"; *const c_char)
        };
        if repr.is_null() {
            return Err(io::Error::other(
                "The Trash did not say where the item went.",
            ));
        }
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(
            CStr::from_ptr(repr).to_bytes(),
        )))
    }
}

/// Moves `path` to the Trash and returns where it ended up.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn trash_item(path: &Path) -> io::Result<PathBuf> {
    freedesktop::trash(path, &freedesktop::data_home()?)
}

/// Moves `path` to the Recycle Bin of its drive and returns where it ended up.
#[cfg(windows)]
pub fn trash_item(path: &Path) -> io::Result<PathBuf> {
    let original = super::locate(path)?.0;
    let no_bin = || io::Error::new(io::ErrorKind::Unsupported, "This drive has no Recycle Bin.");
    let root = crate::win::volume_root(&original).ok_or_else(no_bin)?;
    if !root.join("$Recycle.Bin").is_dir() {
        return Err(no_bin());
    }
    let bin = super::recycle_bin(&root).ok_or_else(no_bin)?;
    if !bin.is_dir() {
        crate::win::create_private_dir(&bin)?;
    }
    recycle::trash(&original, &bin)
}

/// After `trashed` was moved back out of the Trash. lsd's own record of it
/// goes the next time lsd trashes something, as it is no longer in the Trash.
#[cfg(target_os = "macos")]
pub fn forget(_trashed: &Path) {}

/// After `trashed` was moved back out of the Trash: drops its .trashinfo file.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn forget(trashed: &Path) {
    freedesktop::forget(trashed);
}

/// After `trashed` was moved back out of the Recycle Bin, or deleted from
/// it: drops its record, so Explorer no longer lists it.
#[cfg(windows)]
pub fn forget(trashed: &Path) {
    recycle::forget(trashed);
}

/// Where an item in the Trash came from: lsd's own record if lsd trashed
/// it, else Finder's Put Back record.
#[cfg(target_os = "macos")]
pub fn origin(trashed: &Path) -> Option<PathBuf> {
    record::file()
        .and_then(|file| record::find(&file, trashed))
        .or_else(|| finder_origin(trashed))
}

/// Where an item in the Trash came from, from its .trashinfo file.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn origin(trashed: &Path) -> Option<PathBuf> {
    freedesktop::origin(trashed)
}

/// Where an item in the Recycle Bin came from, from its record.
#[cfg(windows)]
pub fn origin(trashed: &Path) -> Option<PathBuf> {
    recycle::origin(trashed)
}

/// Where Finder would put an item back, from the `.DS_Store` in its
/// folder. Finder keeps the folder relative to the top of the disk, and the
/// Trash in the home folder only holds items from the disk mounted at `/`.
#[cfg(any(target_os = "macos", test))]
fn finder_origin(trashed: &Path) -> Option<PathBuf> {
    let name = trashed.file_name()?.to_str()?;
    let store = std::fs::read(trashed.parent()?.join(".DS_Store")).ok()?;
    let (folder, original) = super::ds_store::put_back(&store, name)?;
    let original = original.unwrap_or_else(|| name.to_string());
    if original.is_empty() || original.contains('/') {
        return None;
    }
    Some(Path::new("/").join(folder).join(original))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::finder_origin;
    use crate::fsops::ds_store::tests::{leaf, store, text};
    use crate::fsops::tests::TempDir;

    #[test]
    fn finder_records_give_the_folder_and_the_old_name() {
        let tmp = TempDir::new();
        let trash = tmp.path().join(".Trash");
        fs::create_dir(&trash).unwrap();
        let records = [
            text("a.txt", b"ptbL", "Users/me/Desktop/"),
            text("b 2.txt", b"ptbL", "Users/me/Documents/"),
            text("b 2.txt", b"ptbN", "b.txt"),
            text("c", b"ptbL", "Users/me/"),
            text("c", b"ptbN", "../c"),
        ];
        fs::write(trash.join(".DS_Store"), store(&[leaf(&records)])).unwrap();
        let origin = |name: &str| finder_origin(&trash.join(name));

        // Without a kept name, the item still has its old one.
        assert_eq!(
            origin("a.txt"),
            Some(PathBuf::from("/Users/me/Desktop/a.txt"))
        );
        assert_eq!(
            origin("b 2.txt"),
            Some(PathBuf::from("/Users/me/Documents/b.txt"))
        );
        // A name that is a path is not trusted.
        assert_eq!(origin("c"), None);
        assert_eq!(origin("d"), None);
    }
}

/// lsd's own record of where the items it moved to the Trash came from, a
/// line per item: where it is in the Trash, where it came from, and its
/// device and inode, so an entry never applies to another item that took
/// the same name in the Trash later. Entries go once their item has left
/// the Trash.
#[cfg(all(unix, any(target_os = "macos", test)))]
mod record {
    use std::ffi::OsStr;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use crate::state;

    /// `trashed` in lsd's state folder. None in tests, which must leave the
    /// real one alone.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn file() -> Option<PathBuf> {
        if cfg!(test) {
            return None;
        }
        state::dir().map(|dir| dir.join("trashed"))
    }

    struct Entry {
        trashed: PathBuf,
        original: PathBuf,
        id: (u64, u64),
    }

    fn id(path: &Path) -> Option<(u64, u64)> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some((meta.dev(), meta.ino()))
    }

    fn entries(text: &[u8]) -> impl Iterator<Item = Entry> {
        text.split(|&b| b == b'\n').filter_map(|line| {
            let [trashed, original, dev, ino] =
                <[Vec<u8>; 4]>::try_from(state::split_line(line)?).ok()?;
            let number = |n: &[u8]| std::str::from_utf8(n).ok()?.parse().ok();
            Some(Entry {
                trashed: PathBuf::from(OsStr::from_bytes(&trashed)),
                original: PathBuf::from(OsStr::from_bytes(&original)),
                id: (number(&dev)?, number(&ino)?),
            })
        })
    }

    fn push(out: &mut Vec<u8>, e: &Entry) {
        let (dev, ino) = (e.id.0.to_string(), e.id.1.to_string());
        let fields = [e.trashed.as_os_str(), e.original.as_os_str()].map(OsStr::as_bytes);
        state::push_line(
            out,
            fields.into_iter().chain([dev.as_bytes(), ino.as_bytes()]),
        );
    }

    /// Notes that `trashed`, now in the Trash, came from `original`.
    pub fn add(file: &Path, trashed: &Path, original: &Path) -> io::Result<()> {
        let entry = Entry {
            trashed: trashed.to_path_buf(),
            original: original.to_path_buf(),
            id: id(trashed).ok_or(io::ErrorKind::NotFound)?,
        };
        let _lock = state::lock(file)?;
        let mut out = Vec::new();
        for e in entries(&state::read(file)?) {
            if e.trashed != entry.trashed && id(&e.trashed) == Some(e.id) {
                push(&mut out, &e);
            }
        }
        push(&mut out, &entry);
        state::write(file, &out)
    }

    /// Where `trashed` came from, if lsd moved it to the Trash. Matched by
    /// name and inode, not the whole path, which may be spelled through a
    /// symlink (`/var` for `/private/var`).
    pub fn find(file: &Path, trashed: &Path) -> Option<PathBuf> {
        let text = state::read(file).ok()?;
        let id = id(trashed)?;
        entries(&text)
            .find(|e| e.id == id && e.trashed.file_name() == trashed.file_name())
            .map(|e| e.original)
    }

    #[cfg(test)]
    mod tests {
        use std::fs;

        use super::*;
        use crate::fsops::tests::TempDir;

        #[test]
        fn knows_only_the_items_it_trashed_while_they_are_there() {
            let tmp = TempDir::new();
            let file = tmp.path().join("state/trashed");
            let trash = tmp.path().join("Trash");
            fs::create_dir(&trash).unwrap();
            let (a, b) = (trash.join("a.txt"), trash.join("b"));
            fs::write(&a, "a").unwrap();
            fs::create_dir(&b).unwrap();
            let from = |name: &str| tmp.path().join("docs\tand\nmore").join(name);

            add(&file, &a, &from("a.txt")).unwrap();
            add(&file, &b, &from("b")).unwrap();
            assert_eq!(find(&file, &a), Some(from("a.txt")));
            assert_eq!(find(&file, &b), Some(from("b")));

            // Emptied from the Trash, and another item took its name there:
            // its entry is not this item's.
            fs::write(trash.join("other"), "").unwrap();
            fs::remove_file(&a).unwrap();
            fs::rename(trash.join("other"), &a).unwrap();
            assert_eq!(find(&file, &a), None);
            // Gone from the Trash: dropped on the next change.
            fs::remove_dir(&b).unwrap();
            let c = trash.join("c");
            fs::write(&c, "c").unwrap();
            add(&file, &c, &from("c")).unwrap();
            let text = fs::read(&file).unwrap();
            assert_eq!(entries(&text).count(), 1);
            assert_eq!(find(&file, &c), Some(from("c")));
        }
    }
}

/// The freedesktop.org Trash spec, version 1.0:
/// <https://specifications.freedesktop.org/trash-spec/1.0/>
///
/// Built on macOS too when testing, so the format is checked everywhere.
#[cfg(all(unix, any(not(target_os = "macos"), test)))]
mod freedesktop {
    use std::ffi::OsString;
    use std::fs::{self, DirBuilder, File};
    use std::io::{self, Write};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::{Path, PathBuf};

    use super::super::{
        first_free, numbered, percent_decode, percent_encode, rename_noreplace, split_name,
    };

    /// $XDG_DATA_HOME, or ~/.local/share. Tests pass their own folder.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn data_home() -> io::Result<PathBuf> {
        if let Some(dir) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from)
            && dir.is_absolute()
        {
            return Ok(dir);
        }
        let home = std::env::var_os("HOME")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set."))?;
        Ok(Path::new(&home).join(".local/share"))
    }

    /// Now, in local time, as the spec's `DeletionDate` wants it.
    fn deletion_date() -> io::Result<String> {
        let t = crate::fmt::Local::at(std::time::SystemTime::now())
            .ok_or_else(|| io::Error::other("The local time is unknown."))?;
        Ok(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        ))
    }

    /// Moves `path` into the right trash, writing its .trashinfo file first.
    pub fn trash(path: &Path, data_home: &Path) -> io::Result<PathBuf> {
        let meta = fs::symlink_metadata(path)?;
        let name = path.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "This item can't be trashed.")
        })?;
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let original = fs::canonicalize(parent)?.join(name);
        let (trash_dir, base) = trash_dir_for(&original, meta.dev(), data_home)?;

        let (files, info) = (trash_dir.join("files"), trash_dir.join("info"));
        for dir in [&files, &info] {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        // Relative to the volume for a volume's own trash, so the item can
        // still be put back when the volume is mounted somewhere else.
        let stored = base.map_or(original.as_path(), |base| {
            original.strip_prefix(base).unwrap_or(&original)
        });
        let entry = format!(
            "[Trash Info]\nPath={}\nDeletionDate={}\n",
            percent_encode(stored.as_os_str().as_bytes()),
            deletion_date()?,
        );

        let (stem, ext) = split_name(name, meta.is_dir());
        first_free(
            &files,
            |n| numbered(stem, ext, n),
            |dest| {
                // The spec reserves a name by creating its info file
                // exclusively, so two programs never pick the same one.
                let mut info_name = dest.file_name().unwrap_or_default().to_os_string();
                info_name.push(".trashinfo");
                let info_path = info.join(info_name);
                let mut file = File::options()
                    .write(true)
                    .create_new(true)
                    .open(&info_path)?;
                file.write_all(entry.as_bytes())
                    .and_then(|()| rename_noreplace(path, dest))
                    .inspect_err(|_| {
                        let _ = fs::remove_file(&info_path);
                    })
            },
        )
    }

    /// Removes the info file of an item that was in `<trash>/files`, once
    /// the item is out again. Anything else is left alone.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn forget(trashed: &Path) {
        if let Some((_, info)) = info_file(trashed) {
            let _ = fs::remove_file(info);
        }
    }

    /// Where an item in `<trash>/files` came from, from its info file.
    pub fn origin(trashed: &Path) -> Option<PathBuf> {
        let (trash_dir, info) = info_file(trashed)?;
        let text = fs::read(info).ok()?;
        let mut in_group = false;
        for line in text.split(|&b| b == b'\n').map(<[u8]>::trim_ascii) {
            if line.starts_with(b"[") {
                in_group = line == b"[Trash Info]";
            } else if in_group && let Some(value) = line.strip_prefix(b"Path=") {
                let path = PathBuf::from(OsString::from_vec(percent_decode(value)?));
                if path.is_absolute() {
                    return Some(path);
                }
                // Relative to the folder the trash is in: the data folder
                // for the home trash, the top of the disk for a disk's own
                // trash, `$top/.Trash-$uid`, or `$top/.Trash/$uid`.
                let mut base = trash_dir.parent()?;
                if base.file_name().is_some_and(|n| n == ".Trash") {
                    base = base.parent()?;
                }
                return Some(base.join(path));
            }
        }
        None
    }

    /// The trash holding `trashed`, which must be in its `files` folder,
    /// and the item's info file.
    fn info_file(trashed: &Path) -> Option<(&Path, PathBuf)> {
        let (files, name) = (trashed.parent()?, trashed.file_name()?);
        if files.file_name()?.as_bytes() != b"files" {
            return None;
        }
        let trash_dir = files.parent()?;
        let mut info_name = name.to_os_string();
        info_name.push(".trashinfo");
        Some((trash_dir, trash_dir.join("info").join(info_name)))
    }

    /// Picks the trash for an item on device `dev`: the home trash when it is
    /// on the same device, otherwise one at the top of the item's volume.
    /// Also returns the folder `Path=` is stored relative to (none for the
    /// home trash, which stores absolute paths).
    fn trash_dir_for(
        item: &Path,
        dev: u64,
        data_home: &Path,
    ) -> io::Result<(PathBuf, Option<PathBuf>)> {
        let home_trash = data_home.join("Trash");
        let home_dev = home_trash
            .ancestors()
            .find_map(|dir| fs::metadata(dir).ok())
            .map(|meta| meta.dev());
        if home_dev == Some(dev) {
            return Ok((home_trash, None));
        }

        let top = volume_top(item, dev);
        // SAFETY: getuid has no preconditions and can't fail.
        let uid = unsafe { libc::getuid() };
        // An admin-made $top/.Trash must be a real folder with the sticky bit,
        // so users can't tamper with each other's trash.
        let shared = top.join(".Trash");
        if fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0) {
            let dir = shared.join(uid.to_string());
            if private_dir(&dir, uid).is_ok() {
                return Ok((dir, Some(top)));
            }
        }
        let dir = top.join(format!(".Trash-{uid}"));
        private_dir(&dir, uid).map_err(|_| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "Items on this disk can't be moved to the Trash.",
            )
        })?;
        Ok((dir, Some(top)))
    }

    /// The highest folder above `item` that is still on device `dev`.
    fn volume_top(item: &Path, dev: u64) -> PathBuf {
        let mut top = item;
        while let Some(up) = top.parent() {
            if !fs::metadata(up).is_ok_and(|meta| meta.dev() == dev) {
                break;
            }
            top = up;
        }
        top.to_path_buf()
    }

    /// Makes sure `dir` is a folder of ours, creating it as private if needed.
    fn private_dir(dir: &Path, uid: u32) -> io::Result<()> {
        match DirBuilder::new().mode(0o700).create(dir) {
            Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        let meta = fs::symlink_metadata(dir)?;
        if meta.is_dir() && meta.uid() == uid {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        }
    }

    #[cfg(test)]
    mod tests {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        use super::*;

        #[test]
        fn writes_trashinfo_and_numbers_clashes() {
            let tmp = crate::fsops::tests::TempDir::new();
            let data_home = tmp.path().join("data");
            let item = tmp.path().join("old notes.txt");
            fs::write(&item, "first").unwrap();

            let trashed = trash(&item, &data_home).unwrap();
            let trash_dir = data_home.join("Trash");
            assert_eq!(trashed, trash_dir.join("files/old notes.txt"));
            assert!(!item.exists());
            assert_eq!(fs::read_to_string(&trashed).unwrap(), "first");

            let info = fs::read_to_string(trash_dir.join("info/old notes.txt.trashinfo")).unwrap();
            let lines: Vec<_> = info.lines().collect();
            let original = fs::canonicalize(tmp.path()).unwrap().join("old notes.txt");
            let expected_path = format!("Path={}", percent_encode(original.as_os_str().as_bytes()));
            assert_eq!(lines[0], "[Trash Info]");
            assert_eq!(lines[1], expected_path);
            assert!(lines[1].ends_with("/old%20notes.txt"));
            let date = lines[2].strip_prefix("DeletionDate=").unwrap();
            let shape = date
                .bytes()
                .map(|b| if b.is_ascii_digit() { b'0' } else { b });
            assert!(shape.eq(*b"0000-00-00T00:00:00"), "{date}");

            // A second item with the same name gets the next free name.
            fs::write(&item, "second").unwrap();
            let trashed = trash(&item, &data_home).unwrap();
            assert_eq!(trashed, trash_dir.join("files/old notes 2.txt"));
            assert!(trash_dir.join("info/old notes 2.txt.trashinfo").exists());
            assert_eq!(fs::read_to_string(&trashed).unwrap(), "second");
        }

        #[test]
        fn skips_names_already_in_the_trash() {
            let tmp = crate::fsops::tests::TempDir::new();
            let data_home = tmp.path().join("data");
            let files = data_home.join("Trash/files");
            fs::create_dir_all(&files).unwrap();
            // Left behind without an info file, for example by a crash.
            fs::write(files.join("a"), "stale").unwrap();
            let item = tmp.path().join("a");
            fs::create_dir(&item).unwrap();

            let trashed = trash(&item, &data_home).unwrap();
            assert_eq!(trashed, files.join("a 2"));
            assert_eq!(fs::read_to_string(files.join("a")).unwrap(), "stale");
            assert!(!data_home.join("Trash/info/a.trashinfo").exists());
        }

        #[test]
        fn put_back_drops_the_info_file() {
            let tmp = crate::fsops::tests::TempDir::new();
            let data_home = tmp.path().join("data");
            let item = tmp.path().join("report.pdf");
            fs::write(&item, "pdf").unwrap();
            let trashed = trash(&item, &data_home).unwrap();
            let info = data_home.join("Trash/info/report.pdf.trashinfo");
            assert!(info.exists());

            crate::fsops::move_to(&trashed, &item).unwrap();
            forget(&trashed);
            assert_eq!(fs::read_to_string(&item).unwrap(), "pdf");
            assert!(!info.exists());
            assert!(!trashed.exists());
        }

        #[test]
        fn knows_where_items_came_from() {
            let tmp = crate::fsops::tests::TempDir::new();
            let data_home = tmp.path().join("data");
            let item = tmp.path().join("50% off #2.txt");
            fs::write(&item, "").unwrap();
            let trashed = trash(&item, &data_home).unwrap();
            let original = fs::canonicalize(tmp.path()).unwrap().join("50% off #2.txt");
            assert_eq!(origin(&trashed), Some(original));

            // A disk's own trash keeps paths relative to the top of the disk.
            let top = tmp.path().join("disk");
            for trash_dir in [top.join(".Trash-1000"), top.join(".Trash/1000")] {
                fs::create_dir_all(trash_dir.join("files")).unwrap();
                fs::create_dir_all(trash_dir.join("info")).unwrap();
                let info =
                    "[Trash Info]\nPath=photos/cat%20one.jpg\nDeletionDate=2026-12-01T10:00:00\n";
                fs::write(trash_dir.join("info/cat one.jpg.trashinfo"), info).unwrap();
                let trashed = trash_dir.join("files/cat one.jpg");
                assert_eq!(origin(&trashed), Some(top.join("photos/cat one.jpg")));
            }

            // No info file, or an item outside a trash's files folder.
            assert_eq!(origin(&data_home.join("Trash/files/other")), None);
            assert_eq!(origin(&tmp.path().join("files")), None);
        }

        #[test]
        fn encodes_paths_like_urls() {
            let name = OsString::from_vec(b"/x/caf\xc3\xa9 #1%.txt".to_vec());
            assert_eq!(
                percent_encode(name.as_bytes()),
                "/x/caf%C3%A9%20%231%25.txt"
            );
        }
    }
}

/// The Recycle Bin as Explorer keeps it. Each drive has a `$Recycle.Bin`
/// folder with one folder per user, named by the user's security id. An
/// item there is renamed `$R` with six random letters and digits and its
/// extension, and beside it `$I` with the same is its record: its size, when
/// it was deleted and the full path it had, which is what Explorer shows
/// and restores from.
///
/// The record's format is built on every system when testing, so it is
/// checked everywhere.
#[cfg(any(windows, test))]
mod recycle {
    /// The record Windows 10 and later write: version 2, the size, the
    /// FILETIME it was deleted, the path's length in UTF-16 units with its
    /// NUL, then the path and the NUL.
    pub fn record(size: u64, deleted: u64, path: &[u16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(28 + 2 * (path.len() + 1));
        out.extend_from_slice(&2u64.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&deleted.to_le_bytes());
        out.extend_from_slice(&(path.len() as u32 + 1).to_le_bytes());
        for unit in path.iter().chain(&[0]) {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    /// The path in a record. Version 1 (Windows Vista to 8.1) keeps it in
    /// 260 units at offset 24, version 2 after its length at offset 24.
    pub fn path(record: &[u8]) -> Option<Vec<u16>> {
        let version = u64::from_le_bytes(record.get(..8)?.try_into().ok()?);
        let units = match version {
            1 => record.get(24..24 + 520)?,
            2 => {
                let len = u32::from_le_bytes(record.get(24..28)?.try_into().ok()?) as usize;
                record.get(28..28 + 2 * len)?
            }
            _ => return None,
        };
        let path: Vec<u16> = units
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&unit| unit != 0)
            .collect();
        (!path.is_empty()).then_some(path)
    }

    #[cfg(windows)]
    pub use windows::*;

    #[cfg(windows)]
    mod windows {
        use std::fs::{self, File};
        use std::io::{self, Write};
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use std::path::{Path, PathBuf};
        use std::time::{Instant, SystemTime};

        use crate::fsops::{Watch, measure, rename_noreplace, split_name};

        /// Moves `original`, a full path, into `bin`, the user's folder in
        /// its drive's Recycle Bin, writing its record first.
        pub fn trash(original: &Path, bin: &Path) -> io::Result<PathBuf> {
            let meta = fs::symlink_metadata(original)?;
            let name = original.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "This item can't be trashed.")
            })?;
            let (_, ext) = split_name(name, false);
            // A folder's size takes a walk, so it is only counted for a
            // moment. Explorer shows it; nothing depends on it.
            let size = if meta.is_dir() {
                let until = Instant::now() + std::time::Duration::from_millis(500);
                measure(&[original.to_path_buf()], until, &mut Watch::quiet())
                    .map_or(0, |size| size.bytes)
            } else {
                meta.len()
            };
            let ticks = crate::win::filetime(SystemTime::now()).map_or(0, |ft| {
                u64::from(ft.dwHighDateTime) << 32 | u64::from(ft.dwLowDateTime)
            });
            let units: Vec<u16> = original.as_os_str().encode_wide().collect();
            let entry = super::record(size, ticks, &units);
            let ext = String::from_utf8_lossy(ext);
            for _ in 0..100 {
                let id = random_id().ok_or_else(|| io::Error::other("No random numbers."))?;
                let (info, dest) = (
                    bin.join(format!("$I{id}{ext}")),
                    bin.join(format!("$R{id}{ext}")),
                );
                // Created exclusively, which reserves the name.
                let mut file = match File::options().write(true).create_new(true).open(&info) {
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    file => file?,
                };
                return file
                    .write_all(&entry)
                    .and_then(|()| rename_noreplace(original, &dest))
                    .map(|()| dest)
                    .inspect_err(|_| {
                        drop(file);
                        let _ = fs::remove_file(&info);
                    });
            }
            Err(io::Error::from(io::ErrorKind::AlreadyExists))
        }

        /// Six random letters and digits, as Explorer's names have.
        fn random_id() -> Option<String> {
            const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
            let mut bytes = [0u8; 6];
            crate::win::random(&mut bytes).then(|| {
                bytes
                    .iter()
                    .map(|&b| char::from(CHARS[usize::from(b) % CHARS.len()]))
                    .collect()
            })
        }

        /// The record beside an item in a Recycle Bin.
        fn record_file(trashed: &Path) -> Option<PathBuf> {
            let name = trashed.file_name()?.to_str()?;
            let rest = name.strip_prefix("$R")?;
            crate::fsops::is_recycle_bin(trashed.parent()?)
                .then(|| trashed.with_file_name(format!("$I{rest}")))
        }

        pub fn forget(trashed: &Path) {
            if let Some(info) = record_file(trashed) {
                let _ = fs::remove_file(info);
            }
        }

        pub fn origin(trashed: &Path) -> Option<PathBuf> {
            let units = super::path(&fs::read(record_file(trashed)?).ok()?)?;
            Some(PathBuf::from(std::ffi::OsString::from_wide(&units)))
        }

        #[cfg(test)]
        mod tests {
            use super::*;
            use crate::fsops::tests::TempDir;

            /// A user's folder in a Recycle Bin, made in `dir`.
            pub fn fake_bin(dir: &Path) -> PathBuf {
                let bin = dir.join("$Recycle.Bin").join("S-1-5-21-1-2-3-1001");
                fs::create_dir_all(&bin).unwrap();
                bin
            }

            #[test]
            fn trashes_with_a_record_and_puts_back() {
                let tmp = TempDir::new();
                let bin = fake_bin(tmp.path());
                let docs = dunce::canonicalize(tmp.path()).unwrap().join("docs");
                fs::create_dir(&docs).unwrap();
                let file = docs.join("Q3 report.pdf");
                fs::write(&file, "pdf").unwrap();
                fs::create_dir(docs.join("album")).unwrap();
                fs::write(docs.join("album/1.jpg"), vec![1; 100]).unwrap();

                let trashed = trash(&file, &bin).unwrap();
                let name = trashed.file_name().unwrap().to_str().unwrap();
                assert!(name.starts_with("$R") && name.ends_with(".pdf"), "{name}");
                assert_eq!(name.len(), "$R123456.pdf".len());
                assert!(!file.exists());
                assert_eq!(fs::read_to_string(&trashed).unwrap(), "pdf");
                assert_eq!(origin(&trashed), Some(file.clone()));
                let record = fs::read(bin.join(name.replacen("$R", "$I", 1))).unwrap();
                assert_eq!(&record[8..16], &3u64.to_le_bytes());

                let folder = trash(&docs.join("album"), &bin).unwrap();
                assert!(folder.join("1.jpg").exists());
                assert_eq!(origin(&folder), Some(docs.join("album")));

                crate::fsops::put_back(&trashed, &origin(&trashed).unwrap()).unwrap();
                assert_eq!(fs::read_to_string(&file).unwrap(), "pdf");
                assert_eq!(origin(&trashed), None);
                let mut left: Vec<_> = fs::read_dir(&bin)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect();
                left.sort();
                assert_eq!(left.len(), 2);
                assert!(left.iter().all(|n| n.len() == "$R123456".len()));
            }

            #[test]
            fn lists_items_by_the_names_they_had() {
                let tmp = TempDir::new();
                let bin = fake_bin(tmp.path());
                let file = dunce::canonicalize(tmp.path()).unwrap().join("notes.txt");
                fs::write(&file, "notes").unwrap();
                trash(&file, &bin).unwrap();
                fs::write(bin.join("desktop.ini"), "").unwrap();

                let entries = crate::entry::read_dir(&bin, true).unwrap();
                let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(names, ["notes.txt"]);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_both_record_versions() {
            let path: Vec<u16> = r"C:\Users\ana\Desktop\café.txt".encode_utf16().collect();
            let v2 = record(42, 133_000_000_000_000_000, &path);
            assert_eq!(v2.len(), 28 + 2 * (path.len() + 1));
            assert_eq!(&v2[..8], &2u64.to_le_bytes());
            assert_eq!(&v2[8..16], &42u64.to_le_bytes());
            assert_eq!(super::path(&v2), Some(path.clone()));

            let mut v1 = vec![0; 544];
            v1[0] = 1;
            for (i, unit) in path.iter().enumerate() {
                v1[24 + 2 * i..26 + 2 * i].copy_from_slice(&unit.to_le_bytes());
            }
            assert_eq!(super::path(&v1), Some(path));

            assert_eq!(super::path(&v2[..30]), None);
            assert_eq!(super::path(&[3; 40]), None);
        }
    }
}
