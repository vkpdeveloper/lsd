//! Files lsd keeps between runs, in `$XDG_STATE_HOME/lsd`, else
//! `~/.local/state/lsd`: the recent folders, the undo journal and, on macOS,
//! where the items lsd moved to the Trash came from.
//!
//! Several lsd windows can share a file. A change takes `lock`, reads the
//! file again, and `write`s the new version to a temporary file renamed into
//! place, so no window loses another's change and nobody ever reads half a file.
//!
//! The journal and the Trash record are lines of tab-separated fields. A
//! field escapes `%`, tabs and line breaks as `%25`, `%09`, `%0A` and `%0D`,
//! and keeps every other byte as it is, so names in any encoding go through.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

pub fn dir() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| crate::places::home_dir().map(|home| home.join(".local/state")))?;
    Some(state.join("lsd"))
}

/// Waits for `file` to be free, and keeps it until the returned handle is
/// dropped. The lock is a file next to it, since `write` replaces the file.
pub fn lock(file: &Path) -> io::Result<File> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let lock = File::options()
        .create(true)
        .append(true)
        .open(with_suffix(file, ".lock"))?;
    loop {
        // SAFETY: flock takes any open descriptor; the lock goes with it.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(lock);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// What `file` holds, or nothing when there is no file yet.
pub fn read(file: &Path) -> io::Result<Vec<u8>> {
    match fs::read(file) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        result => result,
    }
}

/// Replaces `file` with `bytes` in one step.
pub fn write(file: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    // Named for this process, so two windows never write the same one.
    let tmp = with_suffix(file, &format!(".{}", std::process::id()));
    fs::write(&tmp, bytes)
        .and_then(|()| fs::rename(&tmp, file))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Adds a line of `fields` to `out`.
pub fn push_line<'a>(out: &mut Vec<u8>, fields: impl IntoIterator<Item = &'a [u8]>) {
    for (i, field) in fields.into_iter().enumerate() {
        if i > 0 {
            out.push(b'\t');
        }
        for &b in field {
            match b {
                b'%' | b'\t' | b'\n' | b'\r' => {
                    out.extend_from_slice(format!("%{b:02X}").as_bytes())
                }
                _ => out.push(b),
            }
        }
    }
    out.push(b'\n');
}

/// The fields of a line `push_line` wrote, or None when one is garbled.
pub fn split_line(line: &[u8]) -> Option<Vec<Vec<u8>>> {
    line.split(|&b| b == b'\t')
        .map(crate::fsops::percent_decode)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_keep_any_bytes() {
        let odd: &[u8] = b"tab\there\nnew%line\r\xff\xfe caf\xc3\xa9";
        let mut out = Vec::new();
        push_line(&mut out, [b"plain".as_slice(), odd, b""]);
        assert_eq!(out.iter().filter(|&&b| b == b'\n').count(), 1);
        let line = out.strip_suffix(b"\n").unwrap();
        assert_eq!(
            split_line(line).unwrap(),
            [b"plain".to_vec(), odd.to_vec(), Vec::new()]
        );
        // A cut-off or bad escape is refused, not guessed at.
        assert!(split_line(b"a%2").is_none());
        assert!(split_line(b"a%zz").is_none());
    }
}
