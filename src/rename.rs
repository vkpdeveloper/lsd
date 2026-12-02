//! Renaming and moving many items as one step, for `R` (names edited in your
//! editor) and for undo. Every item goes to a temporary name first, so swaps
//! and cycles (a to b, b to a) work, and nothing is ever overwritten.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::fsops;

/// The list `R` opens in the editor: one name per line.
pub fn list(items: &[PathBuf]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for item in items {
        let name = item
            .file_name()
            .unwrap_or(item.as_os_str())
            .as_encoded_bytes();
        if name.contains(&b'\n') {
            return Err(format!(
                "“{}” has a line break in its name",
                String::from_utf8_lossy(name).replace('\n', " ")
            ));
        }
        out.extend_from_slice(name);
        out.push(b'\n');
    }
    Ok(out)
}

/// Writes the list to a new file in the temp folder, for the editor.
pub fn write_list(items: &[PathBuf]) -> Result<PathBuf, String> {
    let text = list(items)?;
    let dir = std::env::temp_dir();
    let mut n = 0;
    loop {
        let path = dir.join(format!("lsd-rename-{}-{n}.txt", std::process::id()));
        let mut file = fs::File::options();
        file.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
        let file = file.open(&path);
        match file {
            Ok(mut file) => {
                return match file.write_all(&text) {
                    Ok(()) => Ok(path),
                    Err(err) => {
                        let _ = fs::remove_file(&path);
                        Err(fsops::describe(&err))
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(err) => return Err(fsops::describe(&err)),
        }
    }
}

/// Reads the edited list back: line `i` is the new name of `items[i]`.
/// Returns the renames to make as (old, new), leaving out unchanged lines,
/// or why the list can't be used.
pub fn plan(items: &[PathBuf], edited: &[u8]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    // Editors add a newline at the end, and a stray blank line there is harmless.
    let mut end = edited.len();
    while end > 0 && edited[end - 1] == b'\n' {
        end -= 1;
    }
    let lines: Vec<&[u8]> = if end == 0 {
        Vec::new()
    } else {
        let lines = edited[..end].split(|&b| b == b'\n');
        // Notepad ends lines with CR LF.
        lines
            .map(|line| match line.strip_suffix(b"\r") {
                Some(line) if cfg!(windows) => line,
                _ => line,
            })
            .collect()
    };
    if lines.len() != items.len() {
        return Err(format!(
            "the list has {} for {}. Keep one name per line",
            count(lines.len(), "line"),
            count(items.len(), "item")
        ));
    }
    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for (n, (item, &line)) in items.iter().zip(&lines).enumerate() {
        let name = crate::sys::os_str(line);
        let shown = name.to_string_lossy();
        let n = n + 1;
        if line.is_empty() {
            return Err(format!("line {n} is empty"));
        }
        let banned = |b: &u8| b.is_ascii() && fsops::NOT_IN_NAMES.contains(&char::from(*b));
        if let Some(b) = line.iter().copied().find(banned) {
            let c = if b == 0 { '/' } else { char::from(b) };
            return Err(format!("line {n} has a “{c}”, which names can't have"));
        }
        if line == b"." || line == b".." {
            return Err(format!("line {n} can't be “{shown}”"));
        }
        if !seen.insert(line) {
            return Err(format!("two lines say “{shown}”"));
        }
        if item.file_name() != Some(&*name) {
            pairs.push((item.clone(), item.with_file_name(&*name)));
        }
    }
    check(&pairs)?;
    Ok(pairs)
}

fn count(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// Checks that every `from` is still there and every `to` is free, or is
/// one of the items moving away. Says what is wrong otherwise.
pub fn check(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    let mut moving = HashSet::new();
    for (from, _) in pairs {
        match id(from) {
            Some(id) => moving.insert(id),
            None => return Err(format!("“{}” is no longer there", name(from))),
        };
    }
    let mut targets = HashSet::new();
    for (_, to) in pairs {
        if !targets.insert(to) {
            return Err(format!("two items would be called “{}”", name(to)));
        }
        if let Some(dir) = to.parent()
            && !dir.is_dir()
        {
            return Err(format!("the folder “{}” is gone", name(dir)));
        }
        // An item moving away frees its name. On a volume that ignores case,
        // "a.txt" is also found as "A.txt", which is the same item.
        if let Some(id) = id(to)
            && !moving.contains(&id)
        {
            return Err(format!("“{}” already exists", name(to)));
        }
    }
    Ok(())
}

/// Which item `path` is (a link itself, not what it points to), whatever
/// name it is found by.
#[cfg(unix)]
fn id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn id(path: &Path) -> Option<(u64, u64)> {
    crate::win::file_id(path).map(|(volume, index)| (volume.into(), index))
}

/// Moves every `from` to its `to` as one step: all of them, or on an error
/// none of them (as far as putting things back works). Call `check` first
/// for a clear message; this still never replaces anything.
pub fn apply(pairs: &[(PathBuf, PathBuf)]) -> io::Result<()> {
    // First out of the way, to a free name in the item's own folder.
    let mut parked: Vec<PathBuf> = Vec::new();
    for (i, (from, _)) in pairs.iter().enumerate() {
        match park(from, i) {
            Ok(tmp) => parked.push(tmp),
            Err(err) => {
                for (tmp, (from, _)) in parked.iter().zip(pairs) {
                    let _ = fsops::rename_noreplace(tmp, from);
                }
                return Err(err);
            }
        }
    }
    // Then to the new names.
    for i in 0..pairs.len() {
        if let Err(err) = fsops::move_to(&parked[i], &pairs[i].1) {
            for (tmp, to) in parked.iter().zip(pairs.iter().map(|(_, to)| to)).take(i) {
                let _ = fsops::move_to(to, tmp);
            }
            for (tmp, (from, _)) in parked.iter().zip(pairs) {
                let _ = fsops::rename_noreplace(tmp, from);
            }
            let item = name(&pairs[i].0);
            return Err(io::Error::new(err.kind(), format!("{item}: {err}")));
        }
    }
    Ok(())
}

/// Renames `from` to a temporary name next to it and returns that name.
fn park(from: &Path, i: usize) -> io::Result<PathBuf> {
    let pid = std::process::id();
    let mut n = 0;
    loop {
        let tmp = from.with_file_name(format!(".lsd-rename-{pid}-{i}-{n}"));
        match fsops::rename_noreplace(from, &tmp) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => n += 1,
            result => return result.map(|()| tmp),
        }
    }
}

pub fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;

    fn setup(names: &[&str]) -> (TempDir, Vec<PathBuf>) {
        let tmp = TempDir::new();
        let items = names
            .iter()
            .map(|n| {
                let path = tmp.path().join(n);
                fs::write(&path, n).unwrap();
                path
            })
            .collect();
        (tmp, items)
    }

    /// Each file holds its original name, so this shows what went where.
    fn contents(dir: &Path) -> Vec<(String, String)> {
        let mut found: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let path = e.unwrap().path();
                (name(&path), fs::read_to_string(&path).unwrap())
            })
            .collect();
        found.sort();
        found
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn swaps_and_cycles_work() {
        let (tmp, items) = setup(&["a", "b", "c", "d"]);
        // a and b swap, c goes to d's name and d to c's, nothing else.
        let plan = plan(&items, b"b\na\nd\nc\n").unwrap();
        assert_eq!(plan.len(), 4);
        apply(&plan).unwrap();
        assert_eq!(
            contents(tmp.path()),
            pairs(&[("a", "b"), ("b", "a"), ("c", "d"), ("d", "c")])
        );
    }

    #[test]
    fn unchanged_lines_are_skipped() {
        let (_tmp, items) = setup(&["keep", "old"]);
        let plan = plan(&items, b"keep\nnew\n\n").unwrap();
        assert_eq!(plan, [(items[1].clone(), items[1].with_file_name("new"))]);
    }

    #[test]
    fn refuses_bad_lists_and_changes_nothing() {
        let (tmp, items) = setup(&["a", "b", "outside"]);
        let items = &items[..2];
        for (list, why) in [
            (&b"x\n"[..], "the list has 1 line for 2 items"),
            (b"\nb\n", "line 1 is empty"),
            (b"x/y\nb\n", "line 1 has a “/”"),
            (b"..\nb\n", "line 1 can't be “..”"),
            (b"same\nsame\n", "two lines say “same”"),
            // b keeps its name, so a can't take it.
            (b"b\nb\n", "two lines say “b”"),
            (b"outside\nb\n", "“outside” already exists"),
        ] {
            let err = plan(items, list).unwrap_err();
            assert!(err.starts_with(why), "{err:?} for {list:?}");
        }
        assert_eq!(
            contents(tmp.path()),
            pairs(&[("a", "a"), ("b", "b"), ("outside", "outside")])
        );
    }

    #[test]
    fn a_clash_found_while_applying_puts_everything_back() {
        let (tmp, items) = setup(&["a", "b"]);
        let plan = plan(&items, b"b\nc\n").unwrap();
        // Something takes "c" after the check.
        fs::write(tmp.path().join("c"), "intruder").unwrap();
        let err = apply(&plan).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            contents(tmp.path()),
            pairs(&[("a", "a"), ("b", "b"), ("c", "intruder")])
        );
    }

    #[test]
    fn names_with_line_breaks_cannot_be_listed() {
        assert!(list(&[PathBuf::from("/x/a\nb")]).is_err());
        assert_eq!(
            list(&[PathBuf::from("/x/a"), PathBuf::from("/x/b c")]).unwrap(),
            b"a\nb c\n"
        );
    }
}
