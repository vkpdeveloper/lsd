//! The config file, `~/.config/lsd/config.toml` (`%APPDATA%\lsd` on
//! Windows): settings at the top, file colors in `[colors]`,
//! `[keys]` for keys and `[actions."file"]` for your own actions. The
//! settings screen writes it too, through toml_edit, changing only what it
//! must, so comments and the order of the rest stay as they were.
//!
//! It was `~/.config/lsd/config` before, one `name = value` per line the way
//! Ghostty's is. When only that file is there, config.toml is written from
//! it, and the old file is left as it was.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use ratatui::style::Color;
use toml_edit::{Decor, Document, DocumentMut, Item, Key, RawString, Table, TableLike, Value};

use crate::actions;
use crate::entry::SortKey;
use crate::fsops;
use crate::glyph::{Class, Icons};
use crate::tui::{GroupBy, View};

/// What a new file starts with.
const HEADER: &str = "\
# lsd settings. Press g, in lsd to change them on screen.
# Keys go in [keys], like \"ctrl+d\" = \"half_page_down\" or x = \"unbind\".
# Scripts in the actions folder next to this file are your own actions.
";

/// `$XDG_CONFIG_HOME/lsd`, else `~/.config/lsd` on macOS and Linux, as
/// Ghostty does, and `%APPDATA%\lsd` on Windows. It holds config.toml and
/// the actions folder.
pub fn dir() -> Option<PathBuf> {
    // Tests build many browsers, and must leave the real files alone.
    if cfg!(test) {
        return None;
    }
    crate::sys::base_dir(crate::sys::Base::Config).map(|base| base.join("lsd"))
}

/// The file as written, ready to change.
#[derive(Debug, Default)]
pub struct File {
    path: Option<PathBuf>,
    doc: DocumentMut,
    /// The line that kept the file from being read, if one did. Nothing is
    /// saved over such a file, so what it holds isn't lost.
    broken: Option<usize>,
}

impl File {
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn text(&self) -> String {
        self.doc.to_string()
    }

    /// Sets `opt` to `value`, as `Prefs::written` gives it: on and off as
    /// `true` and `false`, the rest as text. None takes it out of the file.
    pub fn set(&mut self, opt: Opt, value: Option<&str>) {
        let value = value.map(|v| {
            if opt.switch() {
                Value::from(v == "true")
            } else {
                Value::from(v)
            }
        });
        self.put(opt.name(), value);
    }

    /// A setting at the top: changed in place, keeping the comments around
    /// it, or added after the others, or taken out.
    fn put(&mut self, name: &str, value: Option<Value>) {
        let head = take_head(&mut self.doc);
        let root = self.doc.as_table_mut();
        match value {
            None => {
                root.remove(name);
            }
            // In place, as `insert` would forget the comments above it.
            Some(mut value) => match root.get_mut(name) {
                Some(item) => {
                    if let Some(old) = item.as_value() {
                        *value.decor_mut() = old.decor().clone();
                    }
                    *item = Item::Value(value);
                }
                None => {
                    root.insert(name, Item::Value(value));
                }
            },
        }
        put_head(&mut self.doc, &head);
    }

    /// Makes `[keys]` hold `lines`, each `trigger=action` or `clear`, in
    /// their order, which matters: a later key wins. A key that stays keeps
    /// its comments. No lines take the table out.
    pub fn set_keys(&mut self, lines: &[String]) {
        let head = take_head(&mut self.doc);
        if lines.is_empty() {
            self.doc.remove("keys");
        } else {
            if !self.doc.get("keys").is_some_and(Item::is_table) {
                self.doc.insert("keys", toml_edit::table());
            }
            let table = self.doc["keys"]
                .as_table_mut()
                .expect("keys was just made a table");
            let old: Vec<(Key, Item)> = table
                .iter()
                .filter_map(|(k, _)| table.get_key_value(k))
                .map(|(k, item)| (k.clone(), item.clone()))
                .collect();
            table.clear();
            for line in lines {
                let (trigger, mut value) = match line.rsplit_once('=') {
                    Some((trigger, action)) => (trigger, Value::from(action)),
                    None => (line.as_str(), Value::from(true)),
                };
                let mut key = Key::new(trigger);
                if let Some((old_key, old_item)) = old.iter().find(|(k, _)| k.get() == trigger) {
                    key = key.with_leaf_decor(old_key.leaf_decor().clone());
                    if let Some(old_value) = old_item.as_value() {
                        *value.decor_mut() = old_value.decor().clone();
                    }
                }
                table.insert_formatted(&key, Item::Value(value));
            }
        }
        put_head(&mut self.doc, &head);
    }

    /// Writes the file, starting it with a few lines on how it's written if
    /// it is new. Without a path, nothing is written.
    pub fn save(&mut self) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        if let Some(n) = self.broken {
            return Err(format!("Not saved, as line {n} of the config is wrong"));
        }
        let commented = self.text().lines().any(|l| l.trim_start().starts_with('#'));
        if !path.exists() && !commented {
            put_head(&mut self.doc, &format!("{HEADER}\n"));
        }
        write(&path, &self.text())
            .map_err(|err| format!("Couldn’t save the config: {}", fsops::describe(&err)))
    }
}

/// `opt` set to `value` as the file has it, to show how it's written.
pub fn line(opt: Opt, value: &str) -> String {
    let value = if opt.switch() {
        Value::from(value == "true")
    } else {
        Value::from(value)
    };
    format!("{} = {value}", opt.name())
}

/// A line of `[keys]`, to show how it's written.
pub fn key_line(trigger: &str, action: &str) -> String {
    format!("{} = {}", Key::new(trigger), Value::from(action))
}

/// Whole or not at all, so an editor or a crash never sees half.
fn write(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

// The comments at the top
//
// toml_edit keeps a comment with what follows it, so the lines at the top of
// the file belong to its first setting and would go with it. The part of
// them above a blank line is about the file instead: it is taken off before
// each change and put back on whatever is first after it.

fn take_head(doc: &mut DocumentMut) -> String {
    let mut head = String::new();
    first_prefix(doc, |prefix, table| {
        let (top, rest) = split_head(prefix)?;
        head = top.to_string();
        // A blank line still parts a table from settings added above it.
        Some(if table {
            format!("\n{rest}")
        } else {
            rest.to_string()
        })
    });
    head
}

fn put_head(doc: &mut DocumentMut, head: &str) {
    if head.is_empty() {
        return;
    }
    first_prefix(doc, |prefix, _| {
        Some(format!(
            "{head}{}",
            prefix.trim_start_matches(char::is_whitespace)
        ))
    });
}

/// The comments in `prefix` down to its last blank line, and what follows,
/// when there are any.
fn split_head(prefix: &str) -> Option<(&str, &str)> {
    let mut end = None;
    let mut at = 0;
    for line in prefix.split_inclusive('\n') {
        at += line.len();
        if line.trim().is_empty() {
            end = Some(at);
        }
    }
    let (top, rest) = prefix.split_at(end?);
    top.contains('#').then_some((top, rest))
}

/// Changes the text before the first thing in the file: its first setting,
/// else its first table, else all of it. `change` gets the text and whether
/// it is a table's, and gives the new text, or None to leave it.
fn first_prefix(doc: &mut DocumentMut, change: impl FnOnce(&str, bool) -> Option<String>) {
    fn text(decor: &Decor) -> String {
        let prefix = decor.prefix().and_then(RawString::as_str);
        prefix.unwrap_or_default().to_string()
    }
    let root = doc.as_table_mut();
    if let Some((mut key, _)) = root.iter_mut().find(|(_, item)| item.is_value()) {
        let decor = key.leaf_decor_mut();
        if let Some(new) = change(&text(decor), false) {
            decor.set_prefix(new);
        }
        return;
    }
    if let Some(table) = first_table(root) {
        let decor = table.decor_mut();
        if let Some(new) = change(&text(decor), true) {
            decor.set_prefix(new);
        }
        return;
    }
    let trailing = doc.trailing().as_str().unwrap_or_default().to_string();
    if let Some(new) = change(&trailing, false) {
        doc.set_trailing(new);
    }
}

/// The table written first: the one placed first, looking inside tables
/// without a heading of their own, like `actions` in `[actions."a.sh"]`.
fn first_table(table: &mut Table) -> Option<&mut Table> {
    let at = |t: &Table| t.position().unwrap_or(isize::MAX);
    let mut first: Option<&mut Table> = None;
    for (_, item) in table.iter_mut() {
        let Some(t) = item.as_table_mut() else {
            continue;
        };
        let t = if t.is_implicit() {
            first_table(t)
        } else {
            Some(t)
        };
        if let Some(t) = t
            && first.as_deref().is_none_or(|f| at(t) < at(f))
        {
            first = Some(t);
        }
    }
    first
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorRows {
    None,
    Name,
    Row,
}

/// Explicit overrides only. Reset means to leave the item plain even if
/// the theme or a less specific rule would color it.
#[derive(Default)]
pub struct ColorRules {
    types: HashMap<Class, Color>,
    patterns: Vec<(String, Color)>,
}

impl ColorRules {
    pub fn get(&self, class: Class, name: &str) -> Option<Color> {
        if !self.patterns.is_empty() {
            let name = name.to_lowercase();
            for (pattern, color) in self.patterns.iter().rev() {
                if actions::glob(pattern, &name) {
                    return Some(*color);
                }
            }
        }
        self.types.get(&class).copied()
    }
}

fn row_color(value: &str) -> Option<Color> {
    match value {
        "none" => Some(Color::Reset),
        // In ratatui, White is bright white and Gray is ANSI white.
        s if s.eq_ignore_ascii_case("white") => Some(Color::Gray),
        _ => value.parse().ok(),
    }
}

/// The settings other than keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub view: View,
    pub hidden: bool,
    pub sort: SortKey,
    pub reverse: bool,
    pub folders_first: bool,
    pub group: GroupBy,
    pub preview: bool,
    pub sidebar: bool,
    pub mouse: bool,
    pub icons: Icons,
    pub color_rows: ColorRows,
    /// Anonymous usage counts, see `crate::usage`.
    pub usage: bool,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            view: View::Icons,
            hidden: false,
            sort: SortKey::Name,
            reverse: false,
            folders_first: false,
            group: GroupBy::None,
            preview: true,
            sidebar: true,
            mouse: true,
            icons: Icons::Emoji,
            color_rows: ColorRows::Name,
            usage: true,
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
    Group,
    Preview,
    Sidebar,
    Mouse,
    Icons,
    ColorRows,
    Usage,
}

const OFF_ON: &[(&str, &str)] = &[("false", "Off"), ("true", "On")];
const SORTS: [SortKey; 4] = [SortKey::Name, SortKey::Kind, SortKey::Date, SortKey::Size];
const ICONS: [Icons; 3] = [Icons::Emoji, Icons::Nerd, Icons::None];
const COLOR_ROWS: [ColorRows; 3] = [ColorRows::None, ColorRows::Name, ColorRows::Row];

impl Opt {
    pub const ALL: [Opt; 12] = [
        Opt::View,
        Opt::Hidden,
        Opt::Sort,
        Opt::Reverse,
        Opt::FoldersFirst,
        Opt::Group,
        Opt::Preview,
        Opt::Sidebar,
        Opt::Mouse,
        Opt::Icons,
        Opt::ColorRows,
        Opt::Usage,
    ];

    /// Its name in the file.
    pub fn name(self) -> &'static str {
        match self {
            Opt::View => "view",
            Opt::Hidden => "show-hidden-files",
            Opt::Sort => "sort",
            Opt::Reverse => "sort-reverse",
            Opt::FoldersFirst => "folders-first",
            Opt::Group => "group-by",
            Opt::Preview => "preview-pane",
            Opt::Sidebar => "sidebar",
            Opt::Mouse => "mouse",
            Opt::Icons => "icons",
            Opt::ColorRows => "color-rows",
            Opt::Usage => "usage-stats",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Opt::View => "View",
            Opt::Hidden => "Hidden files",
            Opt::Sort => "Sort by",
            Opt::Reverse => "Reverse order",
            Opt::FoldersFirst => "Folders first",
            Opt::Group => "Group by",
            Opt::Preview => "Preview pane",
            Opt::Sidebar => "Sidebar",
            Opt::Mouse => "Mouse",
            Opt::Icons => "Text icons",
            Opt::ColorRows => "Color rows",
            Opt::Usage => "Usage stats",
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
            Opt::Group => &[
                ("none", "None"),
                ("kind", "Kind"),
                ("date", "Date Modified"),
                ("size", "Size"),
                ("name", "Name"),
            ],
            Opt::Icons => &[("emoji", "Emoji"), ("nerd", "Nerd Font"), ("none", "None")],
            Opt::ColorRows => &[("none", "Off"), ("name", "Name"), ("row", "Whole row")],
            _ => OFF_ON,
        }
    }

    /// On or off, written `true` or `false`.
    fn switch(self) -> bool {
        self.choices() == OFF_ON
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
            Opt::Group => GroupBy::ALL
                .iter()
                .position(|&g| g == self.group)
                .unwrap_or(0),
            Opt::Icons => ICONS.iter().position(|&i| i == self.icons).unwrap_or(0),
            Opt::ColorRows => COLOR_ROWS
                .iter()
                .position(|&c| c == self.color_rows)
                .unwrap_or(0),
            Opt::Hidden => self.hidden.into(),
            Opt::Reverse => self.reverse.into(),
            Opt::FoldersFirst => self.folders_first.into(),
            Opt::Preview => self.preview.into(),
            Opt::Sidebar => self.sidebar.into(),
            Opt::Mouse => self.mouse.into(),
            Opt::Usage => self.usage.into(),
        }
    }

    /// Sets `opt` to choice `i`, held to the last.
    pub fn set(&mut self, opt: Opt, i: usize) {
        let i = i.min(opt.choices().len() - 1);
        match opt {
            Opt::View => self.view = View::ALL[i],
            Opt::Sort => self.sort = SORTS[i],
            Opt::Group => self.group = GroupBy::ALL[i],
            Opt::Icons => self.icons = ICONS[i],
            Opt::ColorRows => self.color_rows = COLOR_ROWS[i],
            Opt::Hidden => self.hidden = i == 1,
            Opt::Reverse => self.reverse = i == 1,
            Opt::FoldersFirst => self.folders_first = i == 1,
            Opt::Preview => self.preview = i == 1,
            Opt::Sidebar => self.sidebar = i == 1,
            Opt::Mouse => self.mouse = i == 1,
            Opt::Usage => self.usage = i == 1,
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
    pub colors: ColorRules,
    /// The `[keys]` entries as `trigger=action`, or `clear`, with their line
    /// numbers, for the browser to read.
    pub keybinds: Vec<(usize, String)>,
    /// What `[actions."file"]` says of each action, by its file name.
    pub actions: HashMap<String, actions::Settings>,
    /// Each action's `key`, by line number: the file name, then the keys.
    pub action_keys: Vec<(usize, String, String)>,
    /// What lsd doesn't understand, by line number.
    pub errors: Vec<(usize, String)>,
    /// Something to say once, and whether it is an error.
    pub note: Option<(String, bool)>,
}

pub fn load() -> Loaded {
    let Some(dir) = dir() else {
        return parse(None, "");
    };
    let note = migrate(&dir);
    let mut loaded = read(Some(dir.join("config.toml")));
    loaded.note = note;
    loaded
}

/// The file at `path`, empty when it doesn't exist yet. None keeps changes
/// in memory only.
pub fn read(path: Option<PathBuf>) -> Loaded {
    let text = path
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .unwrap_or_default();
    parse(path, &text)
}

pub fn parse(path: Option<PathBuf>, text: &str) -> Loaded {
    let mut loaded = Loaded {
        file: File {
            path,
            ..File::default()
        },
        prefs: Prefs::default(),
        colors: ColorRules::default(),
        keybinds: Vec::new(),
        actions: HashMap::new(),
        action_keys: Vec::new(),
        errors: Vec::new(),
        note: None,
    };
    let doc = match Document::parse(text) {
        Ok(doc) => doc,
        Err(err) => {
            let n = line_at(text, err.span());
            loaded.errors.push((n, err.message().to_string()));
            loaded.file.broken = Some(n);
            return loaded;
        }
    };
    for (name, item) in doc.iter() {
        let n = line_at(text, item.span());
        match (name, item.as_table_like(), item.as_value()) {
            ("keys", Some(table), _) => loaded.keys(table, text),
            ("actions", Some(table), _) => loaded.actions(table, text),
            ("colors", Some(table), _) => loaded.colors(table, text),
            ("keys" | "actions" | "colors", ..) => {
                let why = format!("{name} is a table: [{name}]");
                loaded.errors.push((n, why));
            }
            (_, _, Some(value)) => loaded.pref(n, name, value),
            _ => {
                let why = format!("no setting is called “{name}”");
                loaded.errors.push((n, why));
            }
        }
    }
    loaded.file.doc = doc.into_mut();
    loaded
}

impl Loaded {
    fn pref(&mut self, n: usize, name: &str, value: &Value) {
        let Some(opt) = Opt::from_name(name) else {
            let why = format!("no setting is called “{name}”");
            return self.errors.push((n, why));
        };
        let text = match value {
            Value::String(s) => s.value().as_str(),
            Value::Boolean(b) if *b.value() => "true",
            Value::Boolean(_) => "false",
            _ => "",
        };
        match opt.choices().iter().position(|&(v, _)| v == text) {
            Some(i) => self.prefs.set(opt, i),
            None if opt.switch() => self.errors.push((n, format!("{name} is true or false"))),
            None => {
                let names: Vec<&str> = opt.choices().iter().map(|c| c.0).collect();
                let why = format!("{name} is one of {}", names.join(", "));
                self.errors.push((n, why));
            }
        }
    }

    fn colors(&mut self, table: &dyn TableLike, text: &str) {
        for (key, item) in table.iter() {
            let Some(color) = item.as_str().and_then(row_color) else {
                let why = format!("“{key}” takes a color like \"blue\", \"#e5c07b\" or \"none\"");
                self.errors.push((line_at(text, item.span()), why));
                continue;
            };
            if let Ok(class) = Class::from_str(key, true) {
                self.colors.types.insert(class, color);
            } else {
                self.colors.patterns.push((key.to_lowercase(), color));
            }
        }
    }

    fn keys(&mut self, table: &dyn TableLike, text: &str) {
        for (trigger, item) in table.iter() {
            let n = line_at(text, item.span());
            match item.as_value() {
                Some(Value::String(action)) => {
                    self.keybinds
                        .push((n, format!("{trigger}={}", action.value())));
                }
                Some(Value::Boolean(on)) if trigger == "clear" => {
                    if *on.value() {
                        self.keybinds.push((n, "clear".into()));
                    }
                }
                _ => {
                    let why = format!("“{trigger}” takes an action, like \"down\"");
                    self.errors.push((n, why));
                }
            }
        }
    }

    fn actions(&mut self, table: &dyn TableLike, text: &str) {
        for (file, item) in table.iter() {
            let Some(settings) = item.as_table_like() else {
                let n = line_at(text, item.span());
                let why = format!("[actions.\"{file}\"] takes settings, like name = \"…\"");
                self.errors.push((n, why));
                continue;
            };
            let mut over = actions::Settings::default();
            for (key, item) in settings.iter() {
                let n = line_at(text, item.span());
                let value = item.as_value().map(plain).unwrap_or_default();
                if key == "key" {
                    self.action_keys.push((n, file.to_string(), value));
                } else if let Err(why) = over.set(key, &value) {
                    self.errors.push((n, why));
                }
            }
            self.actions.insert(file.to_string(), over);
        }
    }
}

/// A value as the words an action's header would have: a list as its
/// items apart by spaces.
fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => s.value().clone(),
        Value::Array(list) => {
            let items: Vec<String> = list.iter().map(plain).collect();
            items.join(" ")
        }
        other => {
            let mut bare = other.clone();
            bare.decor_mut().clear();
            bare.to_string()
        }
    }
}

/// The line of `text` a span starts on, from 1.
fn line_at(text: &str, span: Option<Range<usize>>) -> usize {
    let at = span.map_or(0, |s| s.start).min(text.len());
    text.as_bytes()[..at]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

// The old file

/// Writes config.toml in `dir` from the old `config` file there, when only
/// that one exists, and leaves the old one as it was. Says so, or why it
/// couldn't.
fn migrate(dir: &Path) -> Option<(String, bool)> {
    let new = dir.join("config.toml");
    if new.exists() {
        return None;
    }
    let text = fs::read_to_string(dir.join("config")).ok()?;
    let mut file = from_old(&text);
    file.path = Some(new);
    Some(match file.save() {
        Ok(()) => ("Your settings are in config.toml now".into(), false),
        Err(why) => (why, true),
    })
}

/// A file in the old format, `name = value` lines where later ones win and
/// `keybind = trigger=action` lines for keys, written the new way. Lines it
/// doesn't know stay, for the new file to say what is wrong with them.
fn from_old(text: &str) -> File {
    let mut file = File::default();
    let mut keys: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if name == "keybind" {
            if value == "clear" {
                keys = vec![value.to_string()];
            } else if let Some((trigger, action)) = value.rsplit_once('=') {
                // One entry a key in a table, where the last one won.
                let trigger = trigger.trim();
                keys.retain(|k| k.rsplit_once('=').map(|(t, _)| t) != Some(trigger));
                keys.push(format!("{trigger}={}", action.trim()));
            }
            continue;
        }
        // A blank value put the default back.
        let value = (!value.is_empty()).then(|| match Opt::from_name(name) {
            Some(opt) if opt.switch() && matches!(value, "true" | "false") => {
                Value::from(value == "true")
            }
            _ => Value::from(value),
        });
        file.put(name, value);
    }
    file.set_keys(&keys);
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;

    fn file(text: &str) -> File {
        parse(None, text).file
    }

    #[test]
    fn file_patterns_override_types_and_later_patterns_win() {
        let loaded = parse(
            None,
            r##"color-rows = "row"
[colors]
"*.RS" = "bright-black"
code = "#e5c07b"
"test?.rs" = "none"
image = "not-a-color"
folder = "blue"
"##,
        );
        assert_eq!(loaded.prefs.color_rows, ColorRows::Row);
        assert_eq!(loaded.errors.len(), 1);
        assert_eq!(loaded.errors[0].0, 6);
        let colors = loaded.colors;
        assert_eq!(
            colors.get(Class::Code, "main.py"),
            Some(Color::Rgb(229, 192, 123))
        );
        assert_eq!(colors.get(Class::Code, "main.rs"), Some(Color::DarkGray));
        assert_eq!(colors.get(Class::Code, "Test1.RS"), Some(Color::Reset));
        assert_eq!(colors.get(Class::Image, "a.jpg"), None);
        assert_eq!(colors.get(Class::Folder, "src"), Some(Color::Blue));
    }

    #[test]
    fn reads_settings_and_keys_and_says_which_line_is_wrong() {
        let loaded = parse(
            None,
            "# mine\n\
             view = \"list\"\n\
             sort = \"date\"\n\
             mouse = false\n\
             colour = \"red\"\n\
             icons = \"huge\"\n\
             sidebar = \"no\"\n\
             \n\
             [keys]\n\
             clear = true\n\
             \"ctrl+d\" = \"half_page_down\"\n\
             j = 3\n",
        );
        let p = loaded.prefs;
        assert_eq!(
            (p.view, p.sort, p.mouse),
            (View::List, SortKey::Date, false)
        );
        assert_eq!(
            loaded.keybinds,
            [
                (10, "clear".to_string()),
                (11, "ctrl+d=half_page_down".to_string())
            ]
        );
        let lines: Vec<usize> = loaded.errors.iter().map(|e| e.0).collect();
        assert_eq!(lines, [5, 6, 7, 12]);
        assert_eq!(loaded.errors[1].1, "icons is one of emoji, nerd, none");
        assert_eq!(loaded.errors[2].1, "sidebar is true or false");
    }

    #[test]
    fn a_file_that_isnt_toml_says_where_and_is_never_saved_over() {
        let dir = TempDir::new();
        let path = dir.path().join("config.toml");
        fs::write(&path, "mouse = false\nview = list\n").unwrap();
        let mut loaded = read(Some(path.clone()));
        assert_eq!(loaded.errors[0].0, 2);
        loaded.file.set(Opt::Sidebar, Some("false"));
        assert!(loaded.file.save().is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "mouse = false\nview = list\n"
        );
    }

    #[test]
    fn set_changes_only_its_own_line() {
        let mut f = file(
            "# about the file\n\
             \n\
             # I like lists\n\
             view = \"list\" # for now\n\
             mouse = false\n\
             \n\
             # mine\n\
             [keys]\n\
             x = \"down\"\n",
        );
        f.set(Opt::View, Some("columns"));
        f.set(Opt::Sort, Some("size"));
        f.set(Opt::Mouse, Some("true"));
        assert_eq!(
            f.text(),
            "# about the file\n\
             \n\
             # I like lists\n\
             view = \"columns\" # for now\n\
             mouse = true\n\
             sort = \"size\"\n\
             \n\
             # mine\n\
             [keys]\n\
             x = \"down\"\n"
        );
        // The comment on top is about the file and stays on top; the one
        // over a setting goes with it.
        for opt in [Opt::View, Opt::Mouse, Opt::Sort] {
            f.set(opt, None);
        }
        assert_eq!(
            f.text(),
            "# about the file\n\n# mine\n[keys]\nx = \"down\"\n"
        );
        f.set(Opt::Hidden, Some("true"));
        assert_eq!(
            f.text(),
            "# about the file\n\nshow-hidden-files = true\n\n# mine\n[keys]\nx = \"down\"\n"
        );
    }

    #[test]
    fn set_keys_keeps_their_order_and_comments() {
        let mut f = file("[keys]\n# my down\nx = \"down\"\nj = \"unbind\"\n");
        f.set_keys(&["n=down".into(), "x=down".into()]);
        assert_eq!(f.text(), "[keys]\nn = \"down\"\n# my down\nx = \"down\"\n");
        f.set_keys(&["clear".into(), "g>s=pick_place".into()]);
        assert_eq!(f.text(), "[keys]\nclear = true\n\"g>s\" = \"pick_place\"\n");
        let loaded = parse(None, &f.text());
        let keys: Vec<&str> = loaded.keybinds.iter().map(|k| k.1.as_str()).collect();
        assert_eq!(keys, ["clear", "g>s=pick_place"]);
        f.set_keys(&[]);
        assert_eq!(f.text(), "");
    }

    #[test]
    fn a_new_file_starts_with_how_to_write_it() {
        let dir = TempDir::new();
        let path = dir.path().join("lsd/config.toml");
        let mut f = read(Some(path.clone())).file;
        f.set(Opt::View, Some("list"));
        f.save().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{HEADER}\nview = \"list\"\n"));
        // Back at the defaults, it keeps the header and gets no second one.
        let mut f = read(Some(path.clone())).file;
        f.set(Opt::View, None);
        f.save().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{HEADER}\n"));
    }

    #[test]
    fn the_old_file_moves_to_toml_and_stays_as_it_was() {
        let dir = TempDir::new();
        let old = "# lsd settings, one per line\n\
                   view = list\n\
                   sort = \"size\"\n\
                   mouse = false\n\
                   mouse =\n\
                   colour = red\n\
                   keybind = x=down\n\
                   keybind = ctrl+d=half_page_down\n\
                   keybind = x=up\n";
        fs::write(dir.path().join("config"), old).unwrap();
        let note = migrate(dir.path()).unwrap();
        assert!(!note.1, "{}", note.0);
        assert_eq!(fs::read_to_string(dir.path().join("config")).unwrap(), old);

        let loaded = read(Some(dir.path().join("config.toml")));
        assert_eq!(
            (loaded.prefs.view, loaded.prefs.sort),
            (View::List, SortKey::Size)
        );
        assert!(loaded.prefs.mouse, "a blank value put the default back");
        let keys: Vec<&str> = loaded.keybinds.iter().map(|k| k.1.as_str()).collect();
        assert_eq!(keys, ["ctrl+d=half_page_down", "x=up"]);
        // What it didn't know is still said, at its new line.
        let text = loaded.file.text();
        let line = text.lines().position(|l| l.starts_with("colour")).unwrap() + 1;
        assert_eq!(
            loaded.errors,
            [(line, "no setting is called “colour”".to_string())]
        );
        assert!(text.starts_with(HEADER));

        // Done once: config.toml is never written over from the old file.
        fs::write(dir.path().join("config.toml"), "view = \"gallery\"\n").unwrap();
        assert_eq!(migrate(dir.path()), None);
        let text = fs::read_to_string(dir.path().join("config.toml")).unwrap();
        assert_eq!(text, "view = \"gallery\"\n");
    }

    #[test]
    fn actions_take_settings_and_a_key() {
        let loaded = parse(
            None,
            "[actions.\"to-png.sh\"]\n\
             name = \"Make PNGs\"\n\
             files = [\"*.heic\", \"*.HEIF\"]\n\
             each = true\n\
             key = \"g>p\"\n\
             run = \"later\"\n",
        );
        let over = &loaded.actions["to-png.sh"];
        assert_eq!(over.name.as_deref(), Some("Make PNGs"));
        assert_eq!(
            over.files.as_deref(),
            Some(&["*.heic".into(), "*.heif".into()][..])
        );
        assert_eq!(over.each, Some(true));
        assert_eq!(
            loaded.action_keys,
            [(5, "to-png.sh".to_string(), "g>p".to_string())]
        );
        assert_eq!(
            loaded.errors,
            [(6, "run is terminal or background".to_string())]
        );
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
}
