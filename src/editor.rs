//! Text and code files that lsd has no viewer for open in your editor:
//! `$LSD_EDITOR`, then `$VISUAL`, then `$EDITOR`, else the first of Neovim,
//! Helix, Vim, vi and nano that is installed. Windows has no vi, but has
//! Notepad, and lately Microsoft Edit, which works in the terminal. Like
//! Leaf, the editor gets the terminal until it quits.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::leaf;

/// Editors tried in order when none is set.
const EDITORS: &[&str] = if cfg!(windows) {
    &["nvim", "hx", "vim", "nano", "edit", "notepad"]
} else {
    &["nvim", "hx", "helix", "vim", "vi", "nano"]
};

/// The editor command, as a shell snippet the file path goes after.
pub fn command() -> Option<String> {
    pick(|var| std::env::var(var).ok(), leaf::find)
}

fn pick(
    var: impl Fn(&str) -> Option<String>,
    find: impl Fn(&str) -> Option<PathBuf>,
) -> Option<String> {
    ["LSD_EDITOR", "VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(var)
        .find(|v| !v.trim().is_empty())
        .or_else(|| {
            let path = EDITORS.iter().find_map(|name| find(name))?;
            Some(quote(&path.to_string_lossy()))
        })
}

/// Single quotes for the shell.
#[cfg(unix)]
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Double quotes for cmd. Windows names can't hold one.
#[cfg(windows)]
fn quote(s: &str) -> String {
    format!("\"{s}\"")
}

/// Runs the editor on `path` in this terminal and waits for it to quit. The
/// caller must have given up the terminal first, as for Leaf. With `line`,
/// editors that take a line to start at open there.
///
/// The command goes through `sh` like git's `core.editor`, so a setting such
/// as `code --wait` works. Only a missing editor is an error: editors exit
/// with other codes on purpose (Vim's `:cq`).
#[cfg(unix)]
pub fn open(editor: &str, path: &Path, line: Option<u64>) -> Result<(), String> {
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg("sh")
        .args(line_args(editor, path, line))
        .status()
        .map_err(|err| err.to_string())?;
    match status.code() {
        Some(126 | 127) => Err(format!("Could not run {editor}")),
        _ => Ok(()),
    }
}

/// On Windows the command goes through cmd. `/S` runs what is inside the
/// outer quotes as it is, quotes and all. cmd exits with 1 when it can't
/// find the editor, as an editor may on purpose, so it is looked for first.
#[cfg(windows)]
pub fn open(editor: &str, path: &Path, line: Option<u64>) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    if !installed(editor) {
        return Err(format!("Could not run {editor}"));
    }
    let mut cmd = Command::new("cmd");
    let mut command = format!("/S /C \"{editor}");
    // cmd fills in %NAMES% even inside quotes, so a path like
    // `%USERNAME%.txt` reaches cmd in a variable: what a variable holds isn't
    // filled in again.
    for (i, arg) in line_args(editor, path, line).into_iter().enumerate() {
        let var = format!("LSD_EDITOR_ARG{i}");
        command.push_str(&format!(" \"%{var}%\""));
        cmd.env(var, arg);
    }
    command.push('"');
    cmd.raw_arg(command)
        .status()
        .map_err(|err| err.to_string())?;
    Ok(())
}

/// Whether cmd would find the program `editor` starts with: a path to it, or
/// a name on the PATH, with or without one of `PATHEXT`'s extensions.
#[cfg(windows)]
fn installed(editor: &str) -> bool {
    let editor = editor.trim_start();
    let word = match editor.strip_prefix('"') {
        Some(rest) => rest.split('"').next(),
        None => editor.split_whitespace().next(),
    };
    let word = Path::new(word.unwrap_or_default());
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let found = |base: PathBuf| {
        (base.extension().is_some() && base.is_file())
            || exts.split(';').filter(|e| !e.is_empty()).any(|ext| {
                let mut name = base.clone().into_os_string();
                name.push(ext);
                Path::new(&name).is_file()
            })
    };
    if word.parent().is_some_and(|dir| !dir.as_os_str().is_empty()) {
        return found(word.to_path_buf());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| found(dir.join(word)))
}

/// The arguments that open `path` at `line` in `editor`. Each editor family
/// spells it its own way; any other editor gets the plain path.
fn line_args(editor: &str, path: &Path, line: Option<u64>) -> Vec<OsString> {
    let Some(line) = line else {
        return vec![path.into()];
    };
    let at_line = || {
        let mut arg = OsString::from(path);
        arg.push(format!(":{line}"));
        arg
    };
    match program(editor) {
        "vi" | "vim" | "nvim" | "nano" => vec![format!("+{line}").into(), path.into()],
        "hx" | "helix" | "zed" | "subl" => vec![at_line()],
        "code" => vec!["-g".into(), at_line()],
        _ => vec![path.into()],
    }
}

/// The program's file name in an editor command: `'/opt/bin/nvim'` and
/// `code --wait` give `nvim` and `code`, as does `"C:\...\nvim.exe"` on
/// Windows.
fn program(editor: &str) -> &str {
    let editor = editor.trim_start();
    let word = match editor.chars().next() {
        Some(q @ ('\'' | '"')) => editor[1..].split(q).next(),
        _ => editor.split_whitespace().next(),
    };
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let name = word.map_or("", |w| w.rsplit(separators).next().unwrap_or(w));
    if cfg!(windows)
        && let Some((stem, ext)) = name.rsplit_once('.')
        && ["exe", "cmd", "bat"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    {
        return stem;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The order and quoting of macOS and Linux.
    #[cfg(unix)]
    #[test]
    fn picks_the_set_editor_then_the_first_installed() {
        let installed = |names: &'static [&'static str]| {
            move |name: &str| {
                names
                    .contains(&name)
                    .then(|| PathBuf::from("/bin").join(name))
            }
        };
        let none = |_: &str| None;
        assert_eq!(
            pick(none, installed(&["vim", "nvim", "hx"])),
            Some("'/bin/nvim'".into())
        );
        assert_eq!(
            pick(none, installed(&["nano", "hx"])),
            Some("'/bin/hx'".into())
        );
        assert_eq!(pick(none, installed(&[])), None);

        let set = |var: &str| match var {
            "EDITOR" => Some("code --wait".to_string()),
            "VISUAL" => Some("  ".to_string()),
            _ => None,
        };
        assert_eq!(pick(set, installed(&["nvim"])), Some("code --wait".into()));
        let lsd = |var: &str| (var == "LSD_EDITOR").then(|| "hx".to_string());
        assert_eq!(pick(lsd, installed(&["nvim"])), Some("hx".into()));
    }

    #[test]
    fn opens_at_a_line_the_way_each_editor_wants() {
        let path = Path::new("/src/a b.rs");
        let args = |editor: &str, line| {
            line_args(editor, path, line)
                .into_iter()
                .map(|a| a.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(args("'/opt/bin/nvim'", Some(12)), ["+12", "/src/a b.rs"]);
        assert_eq!(args("nano -l", Some(3)), ["+3", "/src/a b.rs"]);
        assert_eq!(args("hx", Some(12)), ["/src/a b.rs:12"]);
        assert_eq!(args("zed --wait", Some(12)), ["/src/a b.rs:12"]);
        assert_eq!(args("code --wait", Some(12)), ["-g", "/src/a b.rs:12"]);
        assert_eq!(
            args(
                "\"/Applications/Visual Studio Code.app/bin/code\" -w",
                Some(5)
            ),
            ["-g", "/src/a b.rs:5"]
        );
        assert_eq!(args("emacs", Some(12)), ["/src/a b.rs"]);
        assert_eq!(args("nvim", None), ["/src/a b.rs"]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_editors_are_named_without_their_folder_or_extension() {
        assert_eq!(
            program(r#""C:\Program Files\Neovim\bin\nvim.exe" -p"#),
            "nvim"
        );
        assert_eq!(program(r"C:\tools\code.CMD --wait"), "code");
    }

    /// `%OS%` is always set on Windows, so cmd would put in its value.
    #[cfg(windows)]
    #[test]
    fn passes_paths_with_spaces_whole() {
        let dir = std::env::temp_dir().join(format!("lsd-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a 'b' %OS% c.txt");
        let out = dir.join("out");
        // A stand-in editor that records the argument it got.
        let editor = dir.join("record.cmd");
        let script = format!(
            "@echo off\r\n> {} echo %~1\r\n",
            quote(&out.to_string_lossy())
        );
        std::fs::write(&editor, script).unwrap();
        open(&quote(&editor.to_string_lossy()), &file, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&out).unwrap().trim_end(),
            file.to_string_lossy()
        );
        assert!(open("lsd-no-such-editor", &file, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn passes_paths_with_spaces_whole() {
        let dir = std::env::temp_dir().join(format!("lsd-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a 'b' c.txt");
        let out = dir.join("out");
        // A stand-in editor that records the argument it got.
        let editor = format!("printf %s >{}", quote(&out.to_string_lossy()));
        open(&editor, &file, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            file.to_string_lossy()
        );
        assert!(open("lsd-no-such-editor", &file, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
