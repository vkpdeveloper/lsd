//! The config file, `~/.config/lsd/config`, written the way Ghostty's is: one
//! `name = value` per line, `#` comments on lines of their own, later lines
//! winning, and `keybind = trigger=action` lines for keys. The settings
//! screen writes it too, changing only the lines it must, so comments and
//! the order of the rest stay as they were.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::entry::SortKey;
use crate::glyph::Icons;
use crate::places;
use crate::tui::View;

/// What a new file starts with.
const HEADER: &str = "\
# lsd settings, one per line as `name = value`. Later lines win.
# Keys: `keybind = ctrl+d=half_page_down`, `keybind = g>s=pick_place` for keys
# pressed one after the other, and `keybind = x=unbind` to free a key.
# Press g, in lsd to change these on screen.
";

/// `$XDG_CONFIG_HOME/lsd/config`, else `~/.config/lsd/config`, on every
/// system, as Ghostty does.
pub fn path() -> Option<PathBuf> {
    // Tests build many browsers, and must leave the real file alone.
    if cfg!(test) {
        return None;
    }
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| places::home_dir().map(|home| home.join(".config")))?;
    Some(dir.join("lsd/config"))
}

/// The file's lines, kept as written.
#[derive(Debug, Default)]
pub struct File {
    path: Option<PathBuf>,
    lines: Vec<String>,
}

impl File {
    /// The file at `path`, empty when it doesn't exist yet. None keeps
    /// changes in memory only.
    pub fn read(path: Option<PathBuf>) -> File {
        let text = path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default();
        File {
            path,
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Each setting in order: its line number from 1, its name, and its
    /// value, or None when the line has no `=`. Quotes around a value go.
    pub fn entries(&self) -> impl Iterator<Item = (usize, &str, Option<&str>)> {
        self.lines.iter().enumerate().filter_map(|(i, line)| {
            let (name, value) = entry(line)?;
            Some((i + 1, name, value))
        })
    }

    /// Makes `values` the only lines for `name`, where its first line was,
    /// or at the end. No values removes the setting.
    pub fn set(&mut self, name: &str, values: &[String]) {
        let at = self.lines.iter().position(|l| is(l, name));
        self.lines.retain(|l| !is(l, name));
        let new = values.iter().map(|v| format!("{name} = {v}"));
        match at {
            Some(i) => {
                self.lines.splice(i..i, new);
            }
            None if values.is_empty() => {}
            None => {
                // A blank line after other settings, not after a comment,
                // which may be about what follows.
                let after = self.lines.last().and_then(|l| entry(l));
                if after.is_some_and(|(n, _)| n != name) {
                    self.lines.push(String::new());
                }
                self.lines.extend(new);
            }
        }
    }

    pub fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        text
    }

    /// Writes the file, starting it with a few lines on its format if it is
    /// new. Without a path, nothing is written.
    pub fn save(&mut self) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if !path.exists() && !self.lines.iter().any(|l| l.starts_with('#')) {
            let mut lines: Vec<String> = HEADER.lines().map(str::to_string).collect();
            if !self.lines.is_empty() {
                lines.push(String::new());
            }
            lines.append(&mut self.lines);
            self.lines = lines;
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        // Whole or not at all, so an editor or a crash never sees half.
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, self.text())?;
        fs::rename(&tmp, path)
    }
}

/// A line's name and value, or None for a blank line or a comment.
fn entry(line: &str) -> Option<(&str, Option<&str>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    Some(match line.split_once('=') {
        Some((name, value)) => (name.trim(), Some(unquote(value.trim()))),
        None => (line, None),
    })
}

fn is(line: &str, name: &str) -> bool {
    entry(line).is_some_and(|(n, _)| n == name)
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

/// The settings other than keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub view: View,
    pub hidden: bool,
    pub sort: SortKey,
    pub reverse: bool,
    pub folders_first: bool,
    pub preview: bool,
    pub sidebar: bool,
    pub mouse: bool,
    pub icons: Icons,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            view: View::Icons,
            hidden: false,
            sort: SortKey::Name,
            reverse: false,
            folders_first: false,
            preview: true,
            sidebar: true,
            mouse: true,
            icons: Icons::Emoji,
        }
    }
}

/// One of `Prefs`, by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opt {
    View,
    Hidden,
    Sort,
    Reverse,
    FoldersFirst,
    Preview,
    Sidebar,
    Mouse,
    Icons,
}

const OFF_ON: &[(&str, &str)] = &[("false", "Off"), ("true", "On")];
const SORTS: [SortKey; 4] = [SortKey::Name, SortKey::Kind, SortKey::Date, SortKey::Size];
const ICONS: [Icons; 3] = [Icons::Emoji, Icons::Nerd, Icons::None];

impl Opt {
    pub const ALL: [Opt; 9] = [
        Opt::View,
        Opt::Hidden,
        Opt::Sort,
        Opt::Reverse,
        Opt::FoldersFirst,
        Opt::Preview,
        Opt::Sidebar,
        Opt::Mouse,
        Opt::Icons,
    ];

    /// Its name in the file.
    pub fn name(self) -> &'static str {
        match self {
            Opt::View => "view",
            Opt::Hidden => "show-hidden-files",
            Opt::Sort => "sort",
            Opt::Reverse => "sort-reverse",
            Opt::FoldersFirst => "folders-first",
            Opt::Preview => "preview-pane",
            Opt::Sidebar => "sidebar",
            Opt::Mouse => "mouse",
            Opt::Icons => "icons",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Opt::View => "View",
            Opt::Hidden => "Hidden files",
            Opt::Sort => "Sort by",
            Opt::Reverse => "Reverse order",
            Opt::FoldersFirst => "Folders first",
            Opt::Preview => "Preview pane",
            Opt::Sidebar => "Sidebar",
            Opt::Mouse => "Mouse",
            Opt::Icons => "Text icons",
        }
    }

    /// Its values, as written in the file and as shown.
    pub fn choices(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Opt::View => &[
                ("icons", "Icons"),
                ("list", "List"),
                ("columns", "Columns"),
                ("gallery", "Gallery"),
            ],
            Opt::Sort => &[
                ("name", "Name"),
                ("kind", "Kind"),
                ("date", "Date"),
                ("size", "Size"),
            ],
            Opt::Icons => &[("emoji", "Emoji"), ("nerd", "Nerd Font"), ("none", "None")],
            _ => OFF_ON,
        }
    }

    fn from_name(name: &str) -> Option<Opt> {
        Opt::ALL.into_iter().find(|o| o.name() == name)
    }
}

impl Prefs {
    /// The value of `opt`, as an index into `opt.choices()`.
    pub fn get(&self, opt: Opt) -> usize {
        match opt {
            Opt::View => View::ALL.iter().position(|&v| v == self.view).unwrap_or(0),
            Opt::Sort => SORTS.iter().position(|&s| s == self.sort).unwrap_or(0),
            Opt::Icons => ICONS.iter().position(|&i| i == self.icons).unwrap_or(0),
            Opt::Hidden => self.hidden.into(),
            Opt::Reverse => self.reverse.into(),
            Opt::FoldersFirst => self.folders_first.into(),
            Opt::Preview => self.preview.into(),
            Opt::Sidebar => self.sidebar.into(),
            Opt::Mouse => self.mouse.into(),
        }
    }

    /// Sets `opt` to choice `i`, held to the last.
    pub fn set(&mut self, opt: Opt, i: usize) {
        let i = i.min(opt.choices().len() - 1);
        match opt {
            Opt::View => self.view = View::ALL[i],
            Opt::Sort => self.sort = SORTS[i],
            Opt::Icons => self.icons = ICONS[i],
            Opt::Hidden => self.hidden = i == 1,
            Opt::Reverse => self.reverse = i == 1,
            Opt::FoldersFirst => self.folders_first = i == 1,
            Opt::Preview => self.preview = i == 1,
            Opt::Sidebar => self.sidebar = i == 1,
            Opt::Mouse => self.mouse = i == 1,
        }
    }

    /// The value of `opt` as the file has it, or None when it is the default.
    pub fn written(&self, opt: Opt) -> Option<&'static str> {
        let i = self.get(opt);
        (i != Prefs::default().get(opt)).then(|| opt.choices()[i].0)
    }
}

/// The file and what it says.
pub struct Loaded {
    pub file: File,
    pub prefs: Prefs,
    /// The `keybind` values, with their line numbers, for the browser to read.
    pub keybinds: Vec<(usize, String)>,
    /// Lines that say nothing lsd understands, by line number.
    pub errors: Vec<(usize, String)>,
}

pub fn load() -> Loaded {
    read(File::read(path()))
}

pub fn read(file: File) -> Loaded {
    let mut prefs = Prefs::default();
    let mut keybinds = Vec::new();
    let mut errors = Vec::new();
    for (n, name, value) in file.entries() {
        let Some(value) = value else {
            errors.push((n, format!("“{name}” needs a value: {name} = …")));
            continue;
        };
        if name == "keybind" {
            keybinds.push((n, value.to_string()));
            continue;
        }
        let Some(opt) = Opt::from_name(name) else {
            errors.push((n, format!("no setting is called “{name}”")));
            continue;
        };
        // A blank value puts the default back, as in Ghostty.
        if value.is_empty() {
            prefs.set(opt, Prefs::default().get(opt));
            continue;
        }
        match opt.choices().iter().position(|&(v, _)| v == value) {
            Some(i) => prefs.set(opt, i),
            None => {
                let names: Vec<&str> = opt.choices().iter().map(|c| c.0).collect();
                errors.push((n, format!("{name} is one of {}", names.join(", "))));
            }
        }
    }
    Loaded {
        file,
        prefs,
        keybinds,
        errors,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> File {
        File {
            path: None,
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    #[test]
    fn reads_settings_and_keys_and_says_what_is_wrong() {
        let loaded = read(file(
            "# mine\n\
             view = list\n\
             sort = \"size\"\n\
             sort = date\n\
             mouse = false\n\
             keybind = ctrl+d=half_page_down\n\
             \n\
             colour = red\n\
             icons = huge\n\
             sidebar\n\
             mouse =\n",
        ));
        let p = loaded.prefs;
        assert_eq!(
            (p.view, p.sort),
            (View::List, SortKey::Date),
            "later lines win"
        );
        assert!(p.mouse, "a blank value puts the default back");
        assert_eq!(loaded.keybinds, [(6, "ctrl+d=half_page_down".to_string())]);
        let lines: Vec<usize> = loaded.errors.iter().map(|e| e.0).collect();
        assert_eq!(lines, [8, 9, 10]);
        assert_eq!(loaded.errors[1].1, "icons is one of emoji, nerd, none");
    }

    #[test]
    fn set_keeps_comments_and_order() {
        let mut f = file("# my view\nview = list\nsort = size\nview = gallery\n# keys\n");
        f.set("view", &["columns".into()]);
        assert_eq!(f.text(), "# my view\nview = columns\nsort = size\n# keys\n");
        f.set("keybind", &["x=down".into(), "j=unbind".into()]);
        f.set("sort", &[]);
        assert_eq!(
            f.text(),
            "# my view\nview = columns\n# keys\nkeybind = x=down\nkeybind = j=unbind\n"
        );
        f.set("mouse", &["false".into()]);
        assert!(f.text().ends_with("keybind = j=unbind\n\nmouse = false\n"));
    }

    #[test]
    fn written_only_when_not_the_default() {
        let mut p = Prefs::default();
        assert_eq!(p.written(Opt::Preview), None);
        p.set(Opt::Preview, 0);
        assert_eq!(p.written(Opt::Preview), Some("false"));
        p.set(Opt::Icons, 1);
        assert_eq!(
            (p.icons, p.written(Opt::Icons)),
            (Icons::Nerd, Some("nerd"))
        );
    }

    #[test]
    fn a_new_file_starts_with_how_to_write_it() {
        let dir = crate::fsops::tests::TempDir::new();
        let path = dir.path().join("lsd/config");
        let mut f = File::read(Some(path.clone()));
        f.set("view", &["list".into()]);
        f.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# lsd settings"));
        assert!(text.ends_with("\n\nview = list\n"));
        // Saved again, it gets no second header.
        let mut f = File::read(Some(path.clone()));
        f.set("view", &[]);
        f.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{HEADER}\n"));
    }
}
