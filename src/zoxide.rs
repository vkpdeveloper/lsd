//! zoxide, for people who already use it: the browser tells it the folders
//! it visits, as the shell hook does, and asks it where to jump. Everything
//! goes through the `zoxide` command; lsd never reads its database.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The `zoxide` command, when it is on PATH. Looked for once: without it,
/// lsd offers no zoxide keys at all.
pub fn command() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            use std::os::unix::fs::PermissionsExt;
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .map(|dir| dir.join("zoxide"))
                .find(|p| {
                    p.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
        })
        .as_deref()
}

/// Counts a visit to `dir`, on a thread of its own so a slow disk never
/// holds up the browser. zoxide leaves out `_ZO_EXCLUDE_DIRS` itself (home,
/// unless set otherwise).
pub fn add(zoxide: &Path, dir: PathBuf) {
    let zoxide = zoxide.to_path_buf();
    std::thread::spawn(move || {
        // Its messages would land on the browser's screen.
        let _ = Command::new(zoxide)
            .args(["add", "--"])
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
}

/// A folder zoxide knows, and how often and lately it was visited.
#[derive(Debug, PartialEq)]
pub struct Folder {
    pub score: f64,
    pub path: PathBuf,
}

/// Every folder zoxide knows, best first, but `exclude`, the folder shown.
pub fn list(zoxide: &Path, exclude: Option<&Path>) -> Result<Vec<Folder>, String> {
    let mut cmd = Command::new(zoxide);
    cmd.args(["query", "--list", "--score"]);
    if let Some(dir) = exclude {
        cmd.arg("--exclude").arg(dir);
    }
    run(&mut cmd).map(|out| parse_list(&out))
}

/// The folder the shell's `z` would go to for `words`, never `exclude`.
/// When nothing matches, the error is zoxide's own message.
pub fn query(zoxide: &Path, words: &[&str], exclude: Option<&Path>) -> Result<PathBuf, String> {
    let mut cmd = Command::new(zoxide);
    cmd.arg("query");
    if let Some(dir) = exclude {
        cmd.arg("--exclude").arg(dir);
    }
    cmd.arg("--").args(words);
    let out = run(&mut cmd)?;
    let line = out.split(|&b| b == b'\n').next().unwrap_or_default();
    Ok(PathBuf::from(OsStr::from_bytes(line)))
}

/// Output, or what zoxide said went wrong. Paths are bytes, as they may
/// not be UTF-8.
fn run(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run zoxide: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if said.is_empty() {
        "zoxide failed".into()
    } else {
        said
    })
}

/// `zoxide query --list --score`: a line per folder, the score padded to
/// six columns, a space, then the path, which may hold spaces itself.
fn parse_list(out: &[u8]) -> Vec<Folder> {
    out.split(|&b| b == b'\n')
        .filter_map(|line| {
            let line = line.trim_ascii_start();
            let space = line.iter().position(|&b| b == b' ')?;
            let score = std::str::from_utf8(&line[..space]).ok()?.parse().ok()?;
            let path = &line[space + 1..];
            (!path.is_empty()).then(|| Folder {
                score,
                path: PathBuf::from(OsStr::from_bytes(path)),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_scored_list() {
        // As zoxide 0.10 prints it, spaces and non-ASCII names included.
        let out = "  64.0 /Users/me/Developer/lsd\n   4.5 /Users/me/My Files\n   0.2 /tmp/ünï\n\n";
        let folders = parse_list(out.as_bytes());
        assert_eq!(
            folders,
            [
                Folder {
                    score: 64.0,
                    path: "/Users/me/Developer/lsd".into()
                },
                Folder {
                    score: 4.5,
                    path: "/Users/me/My Files".into()
                },
                Folder {
                    score: 0.2,
                    path: "/tmp/ünï".into()
                },
            ]
        );
        // A score in the thousands fills its column.
        let wide = parse_list(b"1234.5 /a\n");
        assert_eq!(wide[0].score, 1234.5);
        assert!(parse_list(b"garbage\n").is_empty());
    }

    #[test]
    fn keeps_paths_that_are_not_utf8() {
        let folders = parse_list(b"   1.0 /tmp/caf\xe9\n");
        assert_eq!(folders[0].path.as_os_str().as_bytes(), b"/tmp/caf\xe9");
    }
}
