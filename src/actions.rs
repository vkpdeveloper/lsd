//! Your own actions: scripts in `~/.config/lsd/actions` that lsd offers on
//! the items you pick, like "Convert to PNG" on 30 photos.
//!
//! A script works as soon as it is there and can run: marked executable
//! (`chmod +x`), or on Windows a .ps1, .cmd, .bat or .exe file. Comments at
//! its top can say how it is offered and run:
//!
//! ```sh
//! #!/bin/sh
//! # name: Convert to PNG
//! # files: *.heic *.heif
//! # run: background
//! # each: yes
//! ```
//!
//! and `[actions."file name"]` in config.toml says the same, winning over
//! the script, and can give it a key. It gets the items as arguments, runs
//! in the folder they are in, and finds that folder in `LSD_DIR` too.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::fsops::{self, Progress, Size};

/// What the top of a script, or its table in config.toml, says. Each part
/// left out is up to the other, then to the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub name: Option<String>,
    /// Patterns the names must match, like `*.heic`.
    pub files: Option<Vec<String>>,
    pub takes: Option<Takes>,
    pub count: Option<Count>,
    pub run: Option<Run>,
    /// Runs once for each item, rather than once for all of them.
    pub each: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    Files,
    Folders,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    One,
    /// Two or more.
    Many,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// In the terminal, in place of lsd, which comes back after a key.
    Terminal,
    /// As a task in the `w` list while lsd goes on.
    Background,
}

impl Settings {
    /// Sets the part called `key` from `value`, as the script or the config
    /// writes it.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let value = value.trim();
        match key {
            "name" if !value.is_empty() => self.name = Some(value.to_string()),
            "name" => return Err("name needs a value".into()),
            "files" => {
                let patterns = value.split([' ', ',']).filter(|p| !p.is_empty());
                self.files = Some(patterns.map(str::to_owned).collect());
            }
            "takes" => {
                self.takes = Some(match value {
                    "files" | "file" => Takes::Files,
                    "folders" | "folder" => Takes::Folders,
                    "both" => Takes::Both,
                    _ => return Err("takes is files, folders or both".into()),
                })
            }
            "count" => {
                self.count = Some(match value {
                    "one" => Count::One,
                    "many" => Count::Many,
                    "any" => Count::Any,
                    _ => return Err("count is one, many or any".into()),
                })
            }
            "run" => {
                self.run = Some(match value {
                    "terminal" => Run::Terminal,
                    "background" => Run::Background,
                    _ => return Err("run is terminal or background".into()),
                })
            }
            "each" => {
                self.each = Some(match value {
                    "yes" | "true" => true,
                    "no" | "false" => false,
                    _ => return Err("each is yes or no".into()),
                })
            }
            _ => return Err(format!("no action setting is called “{key}”")),
        }
        Ok(())
    }

    /// These, with what `under` says where these say nothing.
    fn or(self, under: Settings) -> Settings {
        Settings {
            name: self.name.or(under.name),
            files: self.files.or(under.files),
            takes: self.takes.or(under.takes),
            count: self.count.or(under.count),
            run: self.run.or(under.run),
            each: self.each.or(under.each),
        }
    }
}

/// The parts a script's comments can set. `key` isn't one: a script you
/// drop in can't take a key from you.
const HEADER_KEYS: [&str; 6] = ["name", "files", "takes", "count", "run", "each"];

/// The settings in the comments at the top of a script, down to its first
/// line of code. Other comments are skipped. What's wrong is said by line.
pub fn header(text: &str) -> (Settings, Option<String>) {
    let mut settings = Settings::default();
    let mut problem = None;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        let first = i == 0 && (line.starts_with("#!") || line.eq_ignore_ascii_case("@echo off"));
        if first || line.is_empty() {
            continue;
        }
        let Some(comment) = comment_in(line) else {
            break;
        };
        let Some((key, value)) = comment.split_once(':') else {
            continue;
        };
        let key = key.trim().to_lowercase();
        if !HEADER_KEYS.contains(&key.as_str()) {
            continue;
        }
        if let Err(why) = settings.set(&key, value) {
            problem.get_or_insert(format!("line {}: {why}", i + 1));
        }
    }
    (settings, problem)
}

/// The text of a comment line: `#` or `//`, or `::` or `rem` in a batch file.
fn comment_in(line: &str) -> Option<&str> {
    if let Some(text) = ["#", "//", "::"]
        .iter()
        .find_map(|start| line.strip_prefix(start))
    {
        return Some(text);
    }
    let (word, text) = line.split_at_checked(3)?;
    let rem = word.eq_ignore_ascii_case("rem");
    (rem && (text.is_empty() || text.starts_with(char::is_whitespace))).then_some(text)
}

/// An action, ready to offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    /// Its file name in the actions folder, which config.toml goes by.
    pub file: String,
    pub path: PathBuf,
    pub name: String,
    pub files: Vec<String>,
    pub takes: Takes,
    pub count: Count,
    pub run: Run,
    pub each: bool,
    /// What is wrong in its header, said in place of running it.
    pub problem: Option<String>,
}

impl Action {
    fn new(file: &str, path: PathBuf, settings: Settings, problem: Option<String>) -> Action {
        let files = settings.files.unwrap_or_default();
        Action {
            file: file.to_string(),
            path,
            name: settings.name.unwrap_or_else(|| name_of(file)),
            // Patterns are about files, unless it says otherwise.
            takes: settings.takes.unwrap_or(if files.is_empty() {
                Takes::Both
            } else {
                Takes::Files
            }),
            files,
            count: settings.count.unwrap_or(Count::Any),
            run: settings.run.unwrap_or(Run::Terminal),
            each: settings.each.unwrap_or(false),
            problem,
        }
    }

    /// Whether it is offered for `items`, each with whether it is a folder.
    pub fn fits(&self, items: &[(PathBuf, bool)]) -> bool {
        let count = match self.count {
            Count::One => items.len() == 1,
            Count::Many => items.len() > 1,
            Count::Any => !items.is_empty(),
        };
        count
            && items.iter().all(|(path, dir)| {
                let kind = match self.takes {
                    Takes::Files => !dir,
                    Takes::Folders => *dir,
                    Takes::Both => true,
                };
                let name = path.file_name().unwrap_or_default();
                let name = name.to_string_lossy();
                kind && (self.files.is_empty() || self.files.iter().any(|p| glob(p, &name)))
            })
    }

    /// The commands it runs on `items`: one for all of them, or one each.
    pub fn commands(&self, dir: &Path, items: &[PathBuf]) -> Vec<Command> {
        let batches: Vec<&[PathBuf]> = if self.each {
            items.chunks(1).collect()
        } else {
            vec![items]
        };
        batches
            .into_iter()
            .map(|batch| {
                let mut cmd = program(&self.path);
                cmd.args(batch).current_dir(dir).env("LSD_DIR", dir);
                cmd
            })
            .collect()
    }
}

/// What runs the script: itself, or on Windows PowerShell for a .ps1, which
/// Windows would only open in Notepad.
fn program(path: &Path) -> Command {
    #[cfg(windows)]
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ps1"))
    {
        let mut cmd = Command::new("powershell.exe");
        // The policy is for scripts from elsewhere. This one the user put in
        // lsd's folder to run, as `chmod +x` says on Unix.
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(path);
        return cmd;
    }
    Command::new(path)
}

/// "convert_to-png.sh" is "Convert to png".
fn name_of(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .map_or(file.into(), |s| s.to_string_lossy());
    let words = stem.replace(['-', '_'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => file.to_string(),
    }
}

/// Match without regard to case. Only lowercase literals, since one
/// character can expand to several and `?` must consume exactly one.
pub(crate) fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // The usual walk, going back to the last `*` on a miss.
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if pi < p.len()
            && (p[pi] == '?' || p[pi] == n[ni] || p[pi].to_lowercase().eq(n[ni].to_lowercase()))
        {
            pi += 1;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// What is in the actions folder.
#[derive(Debug, Default)]
pub struct Found {
    /// By name.
    pub actions: Vec<Action>,
    /// Scripts that can't run yet: not executable, or on Windows not a kind
    /// Windows runs, like a shell script.
    pub idle: Vec<String>,
}

/// Reads the actions in `dir`, with what `config` says of each by file name.
pub fn scan(dir: &Path, config: &HashMap<String, Settings>) -> Found {
    let mut found = Found::default();
    let Ok(list) = fs::read_dir(dir) else {
        return found;
    };
    for entry in list.flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        // Following links, so a script linked in from elsewhere works.
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if file.starts_with('.') || !meta.is_file() {
            continue;
        }
        let top = head(&path);
        if !crate::sys::runs(&path, &meta) {
            if top.starts_with("#!") {
                found.idle.push(file);
            }
            continue;
        }
        let (mine, problem) = header(&top);
        let settings = config.get(&file).cloned().unwrap_or_default().or(mine);
        found
            .actions
            .push(Action::new(&file, path, settings, problem));
    }
    found.actions.sort_by_key(|a| a.name.to_lowercase());
    found.idle.sort();
    found
}

/// The start of a file, where a header would be. On Windows, without the
/// byte order mark that editors there may write first.
fn head(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(file) = fs::File::open(path) {
        let _ = file.take(4096).read_to_end(&mut bytes);
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cfg!(windows) && text.starts_with('\u{feff}') {
        text.remove(0);
    }
    text
}

// Running in the background

/// How often a running script is checked on, and whether it was stopped.
const POLL: Duration = Duration::from_millis(50);

/// Runs `action` on `items` with no terminal, telling `report` how many
/// runs are done, and stopping when it says to. Returns what to show at the
/// bottom and whether that is an error: the last line it wrote to say why
/// it failed, or that it worked.
pub fn run_in_background(
    action: &Action,
    dir: &Path,
    items: &[PathBuf],
    report: &mut dyn FnMut(&Progress) -> bool,
) -> (String, bool) {
    let name = &action.name;
    let commands = action.commands(dir, items);
    let total = commands.len();
    let mut failed = 0;
    let mut why = String::new();
    let mut said = String::new();
    for (i, cmd) in commands.into_iter().enumerate() {
        let progress = Progress {
            done: Size {
                bytes: 0,
                files: i as u64,
            },
            total: (total > 1).then_some(Size {
                bytes: 0,
                files: total as u64,
            }),
            file: match items.get(i).and_then(|item| item.file_name()) {
                Some(item) if action.each => item.to_string_lossy().into_owned(),
                _ => name.clone(),
            },
        };
        match run_one(cmd, &mut || report(&progress)) {
            Ok(Ended::Worked(out)) => said = out,
            Ok(Ended::Failed(line)) => {
                failed += 1;
                why = line;
            }
            Ok(Ended::Stopped) if i == 0 => return (format!("Stopped {name}"), false),
            Ok(Ended::Stopped) => return (format!("Stopped {name} after {i} of {total}"), false),
            Err(err) => {
                failed += 1;
                why = fsops::describe(&err);
            }
        }
    }
    match failed {
        0 if said.is_empty() => (format!("{name} done"), false),
        0 => (format!("{name}: {said}"), false),
        _ if total == 1 => (format!("{name} failed: {why}"), true),
        _ => (format!("{name} failed on {failed} of {total}: {why}"), true),
    }
}

enum Ended {
    /// With the last line it wrote, if any.
    Worked(String),
    /// With the line that best says why.
    Failed(String),
    Stopped,
}

/// Runs one command to its end, asking `go_on` as it runs.
fn run_one(mut cmd: Command, go_on: &mut dyn FnMut() -> bool) -> io::Result<Ended> {
    let mut out = scratch()?;
    let mut err = scratch()?;
    cmd.stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?);
    // Its own group, so stopping it stops what it started too, and Ctrl-C in
    // lsd never reaches it.
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    cmd.creation_flags(crate::win::DETACHED);
    let mut child = cmd.spawn()?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if !go_on() {
            stop(&mut child);
            return Ok(Ended::Stopped);
        }
        std::thread::sleep(POLL);
    };
    let said = last_line(&mut out);
    if status.success() {
        return Ok(Ended::Worked(said));
    }
    let line = [last_line(&mut err), said]
        .into_iter()
        .find(|l| !l.is_empty())
        .unwrap_or_else(|| ended(status));
    Ok(Ended::Failed(line))
}

fn stop(child: &mut Child) {
    // The group has the child's id, as it leads it.
    #[cfg(unix)]
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM);
    }
    // Windows has no group to signal, so the child and everything it
    // started are ended by process id.
    #[cfg(windows)]
    {
        let tree = Command::new("taskkill.exe")
            .args(["/T", "/F", "/PID"])
            .arg(child.id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(crate::win::DETACHED)
            .status();
        if !tree.is_ok_and(|status| status.success()) {
            let _ = child.kill();
        }
    }
    let _ = child.wait();
}

/// "exit code 2", or the signal that ended it.
pub fn ended(status: ExitStatus) -> String {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(windows)]
    let signal: Option<i32> = None;
    match (status.code(), signal) {
        // Windows' own errors, like 0xC0000005, read best in hex.
        (Some(code), _) if cfg!(windows) && code < 0 => format!("exit code {:#X}", code as u32),
        (Some(code), _) => format!("exit code {code}"),
        (None, Some(signal)) => format!("ended by signal {signal}"),
        (None, None) => "it didn’t finish".into(),
    }
}

/// A file for output, gone from its folder at once, so it never needs
/// cleaning up. A file rather than a pipe, so a script that leaves something
/// running with its output open doesn't hold lsd up.
fn scratch() -> io::Result<fs::File> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("lsd-action-{}-{n}", std::process::id()));
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    fs::remove_file(&path)?;
    Ok(file)
}

/// The last line of text in `file`, without colors or other control codes.
fn last_line(file: &mut fs::File) -> String {
    let mut bytes = Vec::new();
    let end = file.seek(SeekFrom::End(0)).unwrap_or(0);
    if file.seek(SeekFrom::Start(end.saturating_sub(4096))).is_ok() {
        let _ = file.read_to_end(&mut bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    let line = text.lines().rev().map(plain).find(|l| !l.is_empty());
    line.unwrap_or_default()
}

/// `line` without escape codes such as colors, or other control characters.
fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // `ESC [ ... letter`, or ESC and one more.
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() || c == '~' {
                        break;
                    }
                }
            }
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;

    fn script(dir: &Path, file: &str, text: &str) -> PathBuf {
        let path = dir.join(file);
        fs::write(&path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    #[test]
    fn the_header_says_how_it_is_offered() {
        let (s, problem) = header(
            "#!/usr/bin/env bash\n\
             # Converts photos.\n\
             # Name: Convert to PNG\n\
             # files: *.HEIC, *.heif\n\
             #   run:  background\n\
             // each: yes\n\
             \n\
             # count: lots\n\
             set -e\n\
             # name: not this\n",
        );
        assert_eq!(s.name.as_deref(), Some("Convert to PNG"));
        assert_eq!(s.files, Some(vec!["*.HEIC".into(), "*.heif".into()]));
        assert_eq!(
            (s.run, s.each, s.count),
            (Some(Run::Background), Some(true), None)
        );
        assert_eq!(
            problem.as_deref(),
            Some("line 8: count is one, many or any")
        );
    }

    #[test]
    fn it_is_offered_only_where_it_fits() {
        let fits = |action: &Action, items: &[(&str, bool)]| {
            let items: Vec<(PathBuf, bool)> = items
                .iter()
                .map(|&(n, dir)| (Path::new("/photos").join(n), dir))
                .collect();
            action.fits(&items)
        };
        let mut settings = Settings::default();
        settings.set("files", "*.heic *.HEIF").unwrap();
        let photos = Action::new("to-png.sh", PathBuf::new(), settings, None);
        assert_eq!(photos.name, "To png");
        assert!(fits(&photos, &[("IMG_1.HEIC", false), ("b.heif", false)]));
        assert!(!fits(
            &photos,
            &[("IMG_1.HEIC", false), ("notes.txt", false)]
        ));
        // Patterns are about files unless it says otherwise.
        assert!(!fits(&photos, &[("album.heic", true)]));
        assert!(!fits(&photos, &[]));

        let mut settings = Settings::default();
        settings.set("takes", "folders").unwrap();
        settings.set("count", "one").unwrap();
        let folder = Action::new("zip", PathBuf::new(), settings, None);
        assert!(fits(&folder, &[("src", true)]));
        assert!(!fits(&folder, &[("src", true), ("docs", true)]));
        assert!(!fits(&folder, &[("a.txt", false)]));

        let any = Action::new("show", PathBuf::new(), Settings::default(), None);
        assert!(fits(&any, &[("a.txt", false), ("src", true)]));
    }

    #[test]
    fn glob_matches_like_a_shell() {
        assert!(glob("*.tar.gz", "a.b.tar.gz"));
        assert!(glob("*.rs", "*foo.rs"));
        assert!(glob("img_????.jpg", "img_0042.jpg"));
        assert!(glob("*", ""));
        assert!(!glob("*.jpg", "a.jpeg"));
        assert!(!glob("a*b*c", "abxbx"));
    }

    #[test]
    fn batch_files_say_it_in_their_comments() {
        let (s, problem) = header(
            "@echo off\r\n\
             :: name: Count them\r\n\
             REM run: background\r\n\
             rem\r\n\
             echo %*\r\n\
             :: each: yes\r\n",
        );
        assert_eq!(s.name.as_deref(), Some("Count them"));
        assert_eq!(
            (s.run, s.each, problem),
            (Some(Run::Background), None, None)
        );
        assert_eq!(comment_in("remember"), None);
    }

    #[cfg(unix)]
    #[test]
    fn scan_finds_scripts_and_the_config_wins() {
        let dir = TempDir::new();
        script(
            dir.path(),
            "to-png.sh",
            "#!/bin/sh\n# name: Convert to PNG\n# files: *.heic\n# run: background\n",
        );
        script(dir.path(), "count_lines", "#!/bin/sh\nwc -l \"$@\"\n");
        script(dir.path(), ".hidden", "#!/bin/sh\n");
        fs::write(dir.path().join("idle.sh"), "#!/bin/sh\n").unwrap();
        fs::write(dir.path().join("README"), "notes\n").unwrap();
        let mut over = Settings::default();
        over.set("name", "Make PNGs").unwrap();
        over.set("run", "terminal").unwrap();
        let config = HashMap::from([("to-png.sh".to_string(), over)]);

        let found = scan(dir.path(), &config);
        let names: Vec<&str> = found.actions.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Count lines", "Make PNGs"]);
        let png = &found.actions[1];
        // What the config leaves out, the script still says.
        assert_eq!(
            (png.run, png.files.as_slice()),
            (Run::Terminal, &["*.heic".to_string()][..])
        );
        assert_eq!(found.idle, ["idle.sh"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_background_run_gets_the_items_and_says_how_it_went() {
        let dir = TempDir::new();
        let items: Vec<PathBuf> = ["a.txt", "b.txt"]
            .iter()
            .map(|n| dir.path().join(n))
            .collect();
        for item in &items {
            fs::write(item, "").unwrap();
        }
        let tools = TempDir::new();
        // Once for all: it gets both and runs in their folder.
        let path = script(
            tools.path(),
            "list.sh",
            "#!/bin/sh\nfor f in \"$@\"; do echo \"$f\" >> \"$LSD_DIR/seen\"; done\n\
             printf '\\033[32mlisted %s\\033[0m\\n' \"$#\"\n",
        );
        let list = Action::new("list.sh", path, Settings::default(), None);
        let (said, error) = run_in_background(&list, dir.path(), &items, &mut |_| true);
        assert_eq!((said.as_str(), error), ("List: listed 2", false));
        let seen = fs::read_to_string(dir.path().join("seen")).unwrap();
        assert_eq!(
            seen.lines().collect::<Vec<_>>(),
            [&items[0], &items[1]].map(|p| p.to_str().unwrap())
        );

        // Once each, going on after one fails, and saying why.
        let path = script(
            tools.path(),
            "picky.sh",
            "#!/bin/sh\ncase \"$1\" in *b.txt) echo \"no b, please\" >&2; exit 3;; esac\n",
        );
        let mut settings = Settings::default();
        settings.set("each", "yes").unwrap();
        let picky = Action::new("picky.sh", path, settings, None);
        let mut runs = Vec::new();
        let (said, error) = run_in_background(&picky, dir.path(), &items, &mut |p| {
            runs.push(p.file.clone());
            true
        });
        assert_eq!(
            (said.as_str(), error),
            ("Picky failed on 1 of 2: no b, please", true)
        );
        assert_eq!(runs.first().map(String::as_str), Some("a.txt"));
        assert_eq!(runs.last().map(String::as_str), Some("b.txt"));
    }

    /// PowerShell scripts, batch files and shell scripts, which Windows
    /// can't run, as lsd finds and runs them there. The PowerShell one starts
    /// with a byte order mark, as Windows editors may write.
    #[cfg(windows)]
    #[test]
    fn windows_runs_its_own_kinds_of_script() {
        let dir = TempDir::new();
        script(
            dir.path(),
            "to-png.ps1",
            "\u{feff}# name: Convert to PNG\n# run: background\nWrite-Output \"got $($args.Count)\"\n",
        );
        script(
            dir.path(),
            "list.cmd",
            "@echo off\r\n:: name: List them\r\n\
             for %%f in (%*) do echo %%~f>> \"%LSD_DIR%\\seen\"\r\n\
             echo listed\r\n",
        );
        script(
            dir.path(),
            "fail.bat",
            "@echo off\r\necho no, please 1>&2\r\nexit /b 3\r\n",
        );
        script(dir.path(), "idle.sh", "#!/bin/sh\n");
        fs::write(dir.path().join("README"), "notes\n").unwrap();
        let found = scan(dir.path(), &HashMap::new());
        let names: Vec<&str> = found.actions.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Convert to PNG", "Fail", "List them"]);
        assert_eq!(found.idle, ["idle.sh"]);

        let items = [dir.path().join("a b.txt"), dir.path().join("c.txt")];
        let run =
            |i: usize| run_in_background(&found.actions[i], dir.path(), &items, &mut |_| true);
        assert_eq!(run(0), ("Convert to PNG: got 2".into(), false));
        assert_eq!(run(1), ("Fail failed: no, please".into(), true));
        assert_eq!(run(2), ("List them: listed".into(), false));
        let seen = fs::read_to_string(dir.path().join("seen")).unwrap();
        assert_eq!(
            seen.lines().collect::<Vec<_>>(),
            items.each_ref().map(|p| p.to_str().unwrap())
        );
    }

    #[test]
    fn a_background_run_can_be_stopped() {
        let dir = TempDir::new();
        let (file, text) = if cfg!(windows) {
            ("slow.cmd", "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n")
        } else {
            ("slow.sh", "#!/bin/sh\nsleep 30\n")
        };
        let path = script(dir.path(), file, text);
        let slow = Action::new(file, path, Settings::default(), None);
        let started = std::time::Instant::now();
        let (said, error) = run_in_background(&slow, dir.path(), &[], &mut |_| false);
        assert_eq!((said.as_str(), error), ("Stopped Slow", false));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
