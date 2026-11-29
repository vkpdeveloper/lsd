//! Text and code files that lsd has no viewer for open in your editor:
//! `$LSD_EDITOR`, then `$VISUAL`, then `$EDITOR`, else the first of Neovim,
//! Helix, Vim, vi and nano that is installed. Like Leaf, the editor gets the
//! terminal until it quits.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::leaf;

/// Editors tried in order when none is set.
const EDITORS: &[&str] = &["nvim", "hx", "helix", "vim", "vi", "nano"];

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
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Runs the editor on `path` in this terminal and waits for it to quit. The
/// caller must have given up the terminal first, as for Leaf. With `line`,
/// editors that take a line to start at open there.
///
/// The command goes through `sh` like git's `core.editor`, so a setting such
/// as `code --wait` works. Only a missing editor is an error: editors exit
/// with other codes on purpose (Vim's `:cq`).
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
/// `code --wait` give `nvim` and `code`.
fn program(editor: &str) -> &str {
    let editor = editor.trim_start();
    let word = match editor.chars().next() {
        Some(q @ ('\'' | '"')) => editor[1..].split(q).next(),
        _ => editor.split_whitespace().next(),
    };
    word.map_or("", |w| w.rsplit('/').next().unwrap_or(w))
}

#[cfg(test)]
mod tests {
    use super::*;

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
