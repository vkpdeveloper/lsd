//! Tells others which folder the browser shows: the terminal, with OSC 7 (or
//! OSC 9;9 in Windows Terminal), so new tabs and splits open there, and zoxide, so `z` learns the folders
//! visited in lsd. Only folders on this machine count: not one inside an
//! archive opened in place, nor one on another machine.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::app::App;
use crate::zoxide;

/// Whether `path` is a real folder on this machine, one a shell could be in.
/// The one place that decides what the terminal and zoxide hear of.
pub fn is_local_folder(app: &App, path: &Path) -> bool {
    // Remote folders are `/ssh:host/path`. `Path::starts_with` compares whole
    // names, and `ssh:host` isn't `ssh:`, so the bytes are compared.
    let remote = path.as_os_str().as_encoded_bytes().starts_with(b"/ssh:");
    !remote && !app.arc.inside(path)
}

/// The browser shows a new folder: the terminal hears of it before the next
/// frame. zoxide hears later, from `tick`, if the browser stays.
pub fn arrived(app: &mut App) {
    if is_local_folder(app, &app.cwd) {
        let seq = folder_seq(&app.cwd);
        app.osc.extend_from_slice(&seq);
    }
}

/// What tells the terminal the shell's own folder again, for when lsd quits
/// and the shell stays where it was. lsd never changes its own folder, so
/// that is still the one it started in.
pub fn back_to_shell() -> Vec<u8> {
    std::env::current_dir()
        .map(|dir| folder_seq(&dir))
        .unwrap_or_default()
}

#[cfg(unix)]
fn folder_seq(path: &Path) -> Vec<u8> {
    osc7(hostname(), path)
}

/// Windows Terminal's own, `ESC ] 9 ; 9 ; "C:\path" ESC \`, with the path
/// as it is.
#[cfg(windows)]
fn folder_seq(path: &Path) -> Vec<u8> {
    format!("\x1b]9;9;\"{}\"\x1b\\", path.display()).into_bytes()
}

/// `ESC ] 7 ; file://host/path ESC \`. The path is percent-encoded byte by
/// byte, keeping `/` and the characters URLs never encode.
///
/// Sent as it is in tmux too, without the passthrough the clipboard uses:
/// tmux keeps it as the pane's `pane_path`, and recent tmux passes the
/// active pane's folder on to the terminal itself. Passed through, every
/// pane would fight over the one folder of the terminal's tab.
#[cfg(unix)]
fn osc7(host: &str, path: &Path) -> Vec<u8> {
    let mut out = format!("\x1b]7;file://{host}").into_bytes();
    for &b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b);
        } else {
            out.extend_from_slice(format!("%{b:02X}").as_bytes());
        }
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// This machine's name. Terminals compare it with their own to tell a
/// folder here from one on another machine.
#[cfg(unix)]
fn hostname() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most `buf.len()` bytes into `buf`.
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
            return String::new();
        }
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..len]).into_owned()
    })
}

/// How long the browser must stay in a folder before zoxide hears of it.
/// Folders passed on the way somewhere else, or flicked through with a key
/// held down, don't count.
const STAY: Duration = Duration::from_secs(1);

/// The folders zoxide is told about, checked once a second.
pub struct Visits {
    /// The folder shown at the last check, and since when.
    seen: Option<(PathBuf, Instant)>,
    /// The folder zoxide heard of last, so a long stay counts once.
    told: Option<PathBuf>,
}

impl Visits {
    /// The folder lsd opens in counts as told: the shell was there first,
    /// and its own hook counted it.
    pub fn new(start: &Path) -> Visits {
        Visits {
            seen: None,
            told: Some(start.to_path_buf()),
        }
    }

    /// Notes the folder shown at `now`, None when it isn't one for zoxide.
    /// Returns it once the browser has stayed there long enough.
    fn note(&mut self, here: Option<&Path>, now: Instant) -> Option<PathBuf> {
        let Some(here) = here else {
            self.seen = None;
            return None;
        };
        match &self.seen {
            Some((dir, since)) if dir == here => {
                let stayed = now.duration_since(*since) >= STAY;
                if !stayed || self.told.as_deref() == Some(here) {
                    return None;
                }
                self.told = Some(here.to_path_buf());
                Some(here.to_path_buf())
            }
            _ => {
                self.seen = Some((here.to_path_buf(), now));
                None
            }
        }
    }
}

/// The once-a-second check: `zoxide add` for a folder the browser stays in,
/// off this thread. Storage is not a folder visit.
pub fn tick(visits: &mut Visits, app: &App, now: Instant) {
    let Some(zoxide) = zoxide::command() else {
        return;
    };
    let here = (!app.on_storage && is_local_folder(app, &app.cwd)).then_some(app.cwd.as_path());
    if let Some(dir) = visits.note(here, now) {
        zoxide::add(zoxide, dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Sort;

    #[cfg(unix)]
    fn seq(path: &str) -> String {
        String::from_utf8(osc7("mac", Path::new(path))).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn osc7_percent_encodes_the_path() {
        assert_eq!(seq("/Users/me/src"), "\x1b]7;file://mac/Users/me/src\x1b\\");
        assert_eq!(seq("/a b/100%"), "\x1b]7;file://mac/a%20b/100%25\x1b\\");
        assert_eq!(seq("/tmp/ünï"), "\x1b]7;file://mac/tmp/%C3%BCn%C3%AF\x1b\\");
        assert_eq!(
            seq("/x/a-b_c.d~e#f?"),
            "\x1b]7;file://mac/x/a-b_c.d~e%23f%3F\x1b\\"
        );
    }

    #[test]
    fn only_local_folders_count() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let app = App::new("/lsd-here-test".into(), None, Sort::default(), false, tx);
        assert!(is_local_folder(&app, Path::new("/Users/me/src")));
        assert!(!is_local_folder(&app, Path::new("/ssh:host/srv/www")));
        assert!(!is_local_folder(&app, Path::new("/ssh:host")));
        // Only a remote prefix, not a folder that happens to start the same.
        assert!(is_local_folder(&app, Path::new("/sshfs/mnt")));
    }

    #[test]
    fn zoxide_hears_of_folders_stayed_in() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_millis(s);
        let (start, a, b) = (Path::new("/start"), Path::new("/a"), Path::new("/b"));
        let mut v = Visits::new(start);
        // Staying where lsd opened adds nothing.
        assert_eq!(v.note(Some(start), at(0)), None);
        assert_eq!(v.note(Some(start), at(1000)), None);
        // Passing through `a` between two checks adds nothing.
        assert_eq!(v.note(Some(a), at(2000)), None);
        assert_eq!(v.note(Some(b), at(3000)), None);
        // Staying in `b` adds it, once.
        assert_eq!(v.note(Some(b), at(4000)), Some(b.into()));
        assert_eq!(v.note(Some(b), at(5000)), None);
        // An archive or Storage in between restarts the count.
        assert_eq!(v.note(Some(a), at(6000)), None);
        assert_eq!(v.note(None, at(7000)), None);
        assert_eq!(v.note(Some(a), at(8000)), None);
        assert_eq!(v.note(Some(a), at(9000)), Some(a.into()));
        // Back where it started, after being elsewhere, counts.
        assert_eq!(v.note(Some(start), at(10000)), None);
        assert_eq!(v.note(Some(start), at(11000)), Some(start.into()));
    }
}
