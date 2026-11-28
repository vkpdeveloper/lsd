//! Text and code files that lsd has no viewer for open in your editor:
//! `$LSD_EDITOR`, then `$VISUAL`, then `$EDITOR`, else the first of Neovim,
//! Helix, Vim, vi and nano that is installed. Like Leaf, the editor gets the
//! terminal until it quits.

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
/// caller must have given up the terminal first, as for Leaf.
///
/// The command goes through `sh` like git's `core.editor`, so a setting such
/// as `code --wait` works. Only a missing editor is an error: editors exit
/// with other codes on purpose (Vim's `:cq`).
pub fn open(editor: &str, path: &Path) -> Result<(), String> {
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$@\""))
        .arg("sh")
        .arg(path)
        .status()
        .map_err(|err| err.to_string())?;
    match status.code() {
        Some(126 | 127) => Err(format!("Could not run {editor}")),
        _ => Ok(()),
    }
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
    fn passes_paths_with_spaces_whole() {
        let dir = std::env::temp_dir().join(format!("lsd-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a 'b' c.txt");
        let out = dir.join("out");
        // A stand-in editor that records the argument it got.
        let editor = format!("printf %s >{}", quote(&out.to_string_lossy()));
        open(&editor, &file).unwrap();
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            file.to_string_lossy()
        );
        assert!(open("lsd-no-such-editor", &file).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
