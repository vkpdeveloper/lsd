//! Terminal settings lsd needs that can be off, and how to turn them on:
//!
//! - tmux's `allow-passthrough`. Pictures and copying (`yp`, `yn`) are
//!   wrapped in tmux's passthrough escape, which tmux 3.3 and later drop
//!   unless it is on.
//! - iTerm2's "Applications in terminal may access clipboard", off by
//!   default, without which iTerm2 ignores copying (OSC 52).
//!
//! The check runs off the UI thread at startup. Nothing changes until the
//! user says yes.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::places::home_dir;

/// A setting that is off, which lsd offers to turn on.
#[derive(Clone, Debug)]
pub enum Fix {
    /// tmux drops pictures and copying. `conf` gets the line, unless it has
    /// it already (`adds` is false) and tmux just hasn't read it again.
    Passthrough {
        tmux: Tmux,
        conf: PathBuf,
        adds: bool,
    },
    /// iTerm2 ignores copying.
    Clipboard(Iterm),
}

impl Fix {
    /// The name "don't ask again" is remembered by.
    pub fn id(&self) -> &'static str {
        match self {
            Fix::Passthrough { .. } => PASSTHROUGH,
            Fix::Clipboard(_) => CLIPBOARD,
        }
    }
}

pub const PASSTHROUGH: &str = "tmux-passthrough";
const CLIPBOARD: &str = "iterm2-clipboard";

/// What to ask about, from the startup check. `tmux_hint` is the terminal
/// check's verdict that tmux is blocking pictures, read from tmux's live
/// value for lsd's pane.
pub fn check(tmux_hint: bool, store: &Store) -> Vec<Fix> {
    let tmux = Tmux::from_env();
    let mut found = Vec::new();
    if let Some(tmux) = &tmux
        && tmux_hint
        && !store.dismissed(PASSTHROUGH)
        && let Some(home) = home_dir()
    {
        let files = tmux.display("#{config_files}").unwrap_or_default();
        let xdg = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute());
        let conf = tmux_conf(&files, &home, xdg.as_deref());
        let adds = !fs::read(&conf).is_ok_and(|bytes| has_line(&String::from_utf8_lossy(&bytes)));
        found.push(Fix::Passthrough {
            tmux: tmux.clone(),
            conf,
            adds,
        });
    }
    if !store.dismissed(CLIPBOARD) && in_iterm2(tmux.as_ref()) {
        let iterm = Iterm::default();
        // Settings kept in a folder replace these when iTerm2 starts, so a
        // change here might not last. iTerm2 says itself where to turn it on
        // when something copies.
        if !iterm.clipboard_allowed() && !iterm.custom_folder() {
            found.push(Fix::Clipboard(iterm));
        }
    }
    found
}

/// Whether tmux's answer for `#{allow-passthrough}` means it drops
/// passthrough. Before tmux 3.3 the option didn't exist, the answer is empty,
/// and everything passed through.
pub fn passthrough_off(value: &str) -> bool {
    value.trim() == "off"
}

// tmux

/// The tmux server lsd runs in, by its socket, so tests can use their own.
#[derive(Clone, Debug)]
pub struct Tmux {
    socket: PathBuf,
    /// lsd's pane, so questions get the values it actually has.
    pane: Option<OsString>,
}

impl Tmux {
    /// From `$TMUX`, which is "socket,pid,session".
    pub fn from_env() -> Option<Tmux> {
        let var = env::var_os("TMUX")?;
        let socket = var.as_bytes().split(|&b| b == b',').next()?;
        if socket.is_empty() {
            return None;
        }
        Some(Tmux {
            socket: PathBuf::from(std::ffi::OsStr::from_bytes(socket)),
            pane: env::var_os("TMUX_PANE"),
        })
    }

    #[cfg(test)]
    pub fn at(socket: PathBuf) -> Tmux {
        Tmux { socket, pane: None }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.arg("-S").arg(&self.socket);
        cmd
    }

    /// Expands a format like `#{allow-passthrough}` for lsd's pane.
    pub fn display(&self, format: &str) -> Option<String> {
        let mut cmd = self.command();
        cmd.args(["display-message", "-p"]);
        if let Some(pane) = &self.pane {
            cmd.arg("-t").arg(pane);
        }
        let out = cmd.arg(format).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    /// Turns passthrough on in the running server, then asks again: a
    /// window or pane can still turn it off for itself.
    ///
    /// `set -g` changes this one option. Sourcing the whole config would
    /// also run everything else in it again, which isn't always harmless
    /// (hooks and key tables appended twice, plugin managers rerun).
    pub fn allow_passthrough(&self) -> Result<(), String> {
        let out = self
            .command()
            .args(["set-option", "-g", "allow-passthrough", "on"])
            .output()
            .map_err(|e| format!("Couldn't run tmux: {e}"))?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("tmux said: {why}"));
        }
        match self.display("#{allow-passthrough}") {
            Some(value) if passthrough_off(&value) => {
                Err("A tmux window or pane still turns passthrough off".into())
            }
            _ => Ok(()),
        }
    }
}

/// The config file to add the line to. tmux reads each file of
/// `config_files` (its own list, with the `-f` file if one was given) that
/// exists, in order, so the last of them in the home folder has the last
/// word. When none exists yet, it's the first tmux looks for. Before tmux
/// 3.2 there's no list, and tmux looks for the files below.
pub fn tmux_conf(config_files: &str, home: &Path, xdg_config: Option<&Path>) -> PathBuf {
    let mut files: Vec<PathBuf> = config_files
        .split(',')
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
        .filter(|f| f.starts_with(home))
        .collect();
    if files.is_empty() {
        files.push(home.join(".tmux.conf"));
        files.extend(xdg_config.map(|dir| dir.join("tmux/tmux.conf")));
        files.push(home.join(".config/tmux/tmux.conf"));
    }
    let found = files.iter().rev().find(|f| f.exists());
    found.unwrap_or(&files[0]).clone()
}

const LINE: &str = "set -g allow-passthrough on";
const COMMENT: &str = "# Added by lsd: lets pictures and copying through tmux.";

/// Whether a tmux config turns passthrough on: the last line that sets it
/// decides.
fn has_line(text: &str) -> bool {
    let setting = text.lines().rev().find_map(|line| {
        let line = line.split('#').next().unwrap_or_default();
        let words: Vec<&str> = line.split_whitespace().collect();
        let set = matches!(
            words.first(),
            Some(&("set" | "set-option" | "setw" | "set-window-option"))
        );
        (set && words.contains(&"allow-passthrough")).then(|| words.last().copied())
    });
    matches!(setting, Some(Some("on" | "all")))
}

/// Adds the line to `conf`, under a comment, unless it turns passthrough on
/// already. An existing file is copied to `<conf>.lsd-backup` first. Returns
/// whether the file changed.
pub fn add_line(conf: &Path) -> io::Result<bool> {
    let old = match fs::read(conf) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut add = String::new();
    match &old {
        Some(bytes) if has_line(&String::from_utf8_lossy(bytes)) => return Ok(false),
        Some(bytes) => {
            backup(conf, bytes)?;
            if !bytes.is_empty() {
                // A blank line before ours, and an end to the last line.
                add.push_str(if bytes.ends_with(b"\n") { "\n" } else { "\n\n" });
            }
        }
        None => {
            if let Some(dir) = conf.parent() {
                fs::create_dir_all(dir)?;
            }
        }
    }
    add.push_str(&format!("{COMMENT}\n{LINE}\n"));
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(conf)?
        .write_all(add.as_bytes())?;
    Ok(true)
}

/// Copies `bytes` (the file at `conf`) to `<conf>.lsd-backup`. A backup
/// that exists already is kept: it holds the file from before lsd first
/// changed it.
fn backup(conf: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut name = conf.as_os_str().to_owned();
    name.push(".lsd-backup");
    match OpenOptions::new().write(true).create_new(true).open(name) {
        Ok(mut file) => file.write_all(bytes),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

// iTerm2

/// iTerm2's settings, through `defaults`, which goes through the same
/// preferences service iTerm2 reads from. Tests use a file of their own.
#[derive(Clone, Debug)]
pub struct Iterm {
    domain: OsString,
}

impl Default for Iterm {
    fn default() -> Iterm {
        Iterm {
            domain: "com.googlecode.iterm2".into(),
        }
    }
}

/// "Applications in terminal may access clipboard". iTerm2 reads it each
/// time something copies, so a change applies at once, without restarting
/// iTerm2. iTerm2 only writes the keys it changes, so it won't put the old
/// value back when it quits.
const ALLOW_CLIPBOARD: &str = "AllowClipboardAccess";

impl Iterm {
    #[cfg(test)]
    pub fn at(plist: &Path) -> Iterm {
        Iterm {
            domain: plist.as_os_str().to_owned(),
        }
    }

    /// `defaults read`, which fails for a key that was never set.
    fn read(&self, key: &str) -> Option<String> {
        let out = Command::new("defaults")
            .arg("read")
            .arg(&self.domain)
            .arg(key)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    pub fn clipboard_allowed(&self) -> bool {
        self.read(ALLOW_CLIPBOARD).as_deref() == Some("1")
    }

    fn custom_folder(&self) -> bool {
        self.read("LoadPrefsFromCustomFolder").as_deref() == Some("1")
    }

    pub fn allow_clipboard(&self) -> Result<(), String> {
        let out = Command::new("defaults")
            .arg("write")
            .arg(&self.domain)
            .args([ALLOW_CLIPBOARD, "-bool", "true"])
            .output()
            .map_err(|e| format!("Couldn't run defaults: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }
}

/// Whether lsd runs in iTerm2 on this Mac. Over SSH, iTerm2's settings are
/// on another machine.
fn in_iterm2(tmux: Option<&Tmux>) -> bool {
    if !cfg!(target_os = "macos")
        || env::var_os("SSH_CONNECTION").is_some()
        || env::var_os("SSH_TTY").is_some()
    {
        return false;
    }
    // In tmux, the terminal attached now names itself ("iTerm2 3.6.1"). The
    // variables below may be left from whichever terminal started the server.
    if let Some(name) = tmux.and_then(|t| t.display("#{client_termtype}"))
        && !name.is_empty()
    {
        return name.starts_with("iTerm2");
    }
    env::var_os("TERM_PROGRAM").is_some_and(|v| v == "iTerm.app")
        || env::var_os("LC_TERMINAL").is_some_and(|v| v == "iTerm2")
}

// Don't ask again

/// The fixes the user said not to ask about again, one name per line, in
/// lsd's state folder rather than the user's config.
#[derive(Clone, Debug, Default)]
pub struct Store {
    path: Option<PathBuf>,
}

impl Store {
    /// `$XDG_STATE_HOME/lsd/fixes`, else `~/.local/state/lsd/fixes`, next to
    /// the recent folders.
    pub fn open() -> Store {
        let state = env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .or_else(|| home_dir().map(|home| home.join(".local/state")));
        Store {
            path: state.map(|dir| dir.join("lsd/fixes")),
        }
    }

    #[cfg(test)]
    pub fn at(path: PathBuf) -> Store {
        Store { path: Some(path) }
    }

    pub fn dismissed(&self, id: &str) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        fs::read_to_string(path).is_ok_and(|text| text.lines().any(|line| line == id))
    }

    pub fn dismiss(&self, id: &str) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if self.dismissed(id) {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(file, "{id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;

    #[test]
    fn finds_the_config_tmux_reads() {
        let tmp = TempDir::new();
        let home = tmp.path();
        let xdg = home.join("xdg");
        let dot = home.join(".tmux.conf");
        let config = home.join(".config/tmux/tmux.conf");
        let files = |list: &[&Path]| {
            let list: Vec<_> = list.iter().map(|p| p.display().to_string()).collect();
            format!("/opt/homebrew/etc/tmux.conf,{}", list.join(","))
        };
        let listed = files(&[&dot, &config]);

        // Nothing yet: the first file tmux looks for.
        assert_eq!(tmux_conf(&listed, home, None), dot);
        assert_eq!(tmux_conf("", home, Some(&xdg)), dot);
        // Only the XDG one.
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "").unwrap();
        assert_eq!(tmux_conf(&listed, home, None), config);
        assert_eq!(tmux_conf("", home, None), config);
        // Both: tmux reads both, the XDG one last.
        fs::write(&dot, "").unwrap();
        assert_eq!(tmux_conf(&listed, home, None), config);
        // A file given with -f is the one tmux read.
        let given = home.join("work.conf");
        assert_eq!(tmux_conf(&files(&[&given]), home, None), given);
        // Files outside the home folder are never changed.
        assert_eq!(tmux_conf("/etc/tmux.conf", home, None), config);
    }

    #[test]
    fn reads_tmux_answers() {
        assert!(passthrough_off("off"));
        assert!(passthrough_off("off\n"));
        assert!(!passthrough_off("on"));
        assert!(!passthrough_off("all"));
        // tmux before 3.3 has no such option and passes everything through.
        assert!(!passthrough_off(""));
    }

    #[test]
    fn notices_the_line_in_a_config() {
        assert!(has_line("set -g allow-passthrough on\n"));
        assert!(has_line("set-option -gq allow-passthrough all # pictures"));
        assert!(has_line("setw -g allow-passthrough on"));
        assert!(!has_line(""));
        assert!(!has_line("# set -g allow-passthrough on"));
        // The last setting wins.
        assert!(!has_line(
            "set -g allow-passthrough on\nset -g allow-passthrough off\n"
        ));
        assert!(has_line(
            "set -g allow-passthrough off\nset -g allow-passthrough on\n"
        ));
    }

    #[test]
    fn adds_the_line_once() {
        let tmp = TempDir::new();
        let conf = tmp.path().join(".tmux.conf");
        fs::write(&conf, "set -g mouse on").unwrap();
        assert!(add_line(&conf).unwrap());
        assert!(!add_line(&conf).unwrap());
        assert_eq!(
            fs::read_to_string(&conf).unwrap(),
            format!("set -g mouse on\n\n{COMMENT}\n{LINE}\n")
        );

        // A new file, in a folder that doesn't exist yet.
        let conf = tmp.path().join(".config/tmux/tmux.conf");
        assert!(add_line(&conf).unwrap());
        assert_eq!(
            fs::read_to_string(&conf).unwrap(),
            format!("{COMMENT}\n{LINE}\n")
        );
        assert!(
            !tmp.path()
                .join(".config/tmux/tmux.conf.lsd-backup")
                .exists()
        );
    }

    #[test]
    fn keeps_the_first_backup() {
        let tmp = TempDir::new();
        let conf = tmp.path().join(".tmux.conf");
        let backup = tmp.path().join(".tmux.conf.lsd-backup");
        fs::write(&conf, "original\n").unwrap();
        add_line(&conf).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "original\n");

        // Changed since, without the line: the backup from before lsd stays.
        fs::write(&conf, "edited\n").unwrap();
        add_line(&conf).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "original\n");
    }

    #[test]
    fn remembers_not_to_ask() {
        let tmp = TempDir::new();
        let store = Store::at(tmp.path().join("state/lsd/fixes"));
        assert!(!store.dismissed(PASSTHROUGH));
        store.dismiss(PASSTHROUGH).unwrap();
        store.dismiss(PASSTHROUGH).unwrap();
        let again = Store::at(tmp.path().join("state/lsd/fixes"));
        assert!(again.dismissed(PASSTHROUGH));
        assert!(!again.dismissed(CLIPBOARD));
        assert_eq!(
            fs::read_to_string(tmp.path().join("state/lsd/fixes")).unwrap(),
            format!("{PASSTHROUGH}\n")
        );
    }

    /// Against a plist of the test's own, never iTerm2's.
    #[cfg(target_os = "macos")]
    #[test]
    fn turns_on_iterm2_clipboard_access() {
        let tmp = TempDir::new();
        let iterm = Iterm::at(&tmp.path().join("iterm2"));
        assert!(!iterm.clipboard_allowed());
        iterm.allow_clipboard().unwrap();
        assert!(iterm.clipboard_allowed());
        assert!(tmp.path().join("iterm2.plist").exists());
    }
}
