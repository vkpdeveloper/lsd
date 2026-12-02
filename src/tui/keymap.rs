//! The browser's keys, set the way Ghostty's are: `keybind = trigger=action`
//! in the config file. A trigger is a key with any modifiers (`ctrl+d`), or
//! keys pressed one after the other (`g>g`). The defaults are vim's.
//!
//! As in Ghostty, a later binding wins: binding a sequence frees its first
//! keys (`j>j` takes `j` away from Down), and binding a key frees the
//! sequences it started (`g` alone ends `gg`). The exception is `copy` and
//! `cut`, which wait for a move anyway, so keys can follow them (`y>p`).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// One key and its modifiers. A letter carries Shift in its case, so `G`
/// and `shift+g` are the same key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub mods: KeyModifiers,
}

const MODS: KeyModifiers = KeyModifiers::CONTROL
    .union(KeyModifiers::ALT)
    .union(KeyModifiers::SUPER)
    .union(KeyModifiers::SHIFT);

impl Key {
    pub fn new(code: KeyCode, mods: KeyModifiers) -> Key {
        let mut mods = mods & MODS;
        let shift = mods.contains(KeyModifiers::SHIFT);
        let code = match code {
            KeyCode::Char(c) => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::Char(if shift { c.to_ascii_uppercase() } else { c })
            }
            KeyCode::BackTab => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            KeyCode::Tab if shift => {
                mods.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            }
            code => code,
        };
        // Most terminals send Ctrl-i, Ctrl-m and Ctrl-[ as Tab, Enter and
        // Esc, so they are those keys everywhere.
        if mods == KeyModifiers::CONTROL {
            let same = match code {
                KeyCode::Char('i') => Some(KeyCode::Tab),
                KeyCode::Char('m') => Some(KeyCode::Enter),
                KeyCode::Char('[') => Some(KeyCode::Esc),
                _ => None,
            };
            if let Some(code) = same {
                return Key {
                    code,
                    mods: KeyModifiers::NONE,
                };
            }
        }
        Key { code, mods }
    }

    pub fn char(c: char) -> Key {
        Key::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    /// A character typed with no modifiers other than Shift.
    pub fn plain(self) -> Option<char> {
        match self.code {
            KeyCode::Char(c) if self.mods.is_empty() => Some(c),
            _ => None,
        }
    }

    /// How the key is shown: `j`, `Ctrl-d`, `Ctrl-Shift-f`, `Enter`.
    pub fn label(self) -> String {
        let (mods, name) = self.parts();
        let mut s = String::new();
        for m in mods {
            s.push_str(match m {
                "ctrl" => "Ctrl-",
                "alt" => "Alt-",
                "super" if cfg!(target_os = "macos") => "Cmd-",
                "super" => "Super-",
                _ => "Shift-",
            });
        }
        s.push_str(&match name {
            KeyName::Char(' ') => "Space".to_string(),
            KeyName::Char(c) => c.to_string(),
            KeyName::Named(n) => display(n).to_string(),
            KeyName::F(n) => format!("F{n}"),
        });
        s
    }

    /// How the key is written in the config: `j`, `ctrl+d`, `enter`.
    pub fn name(self) -> String {
        let (mods, name) = self.parts();
        let mut s = String::new();
        for m in mods {
            s.push_str(m);
            s.push('+');
        }
        s.push_str(&match name {
            KeyName::Char(' ') => "space".to_string(),
            KeyName::Char(c) => c.to_string(),
            KeyName::Named(n) => n.to_string(),
            KeyName::F(n) => format!("f{n}"),
        });
        s
    }

    /// The modifiers by name, and the key. A capital letter with Ctrl, Alt
    /// or Cmd shows its Shift.
    fn parts(self) -> (Vec<&'static str>, KeyName) {
        let mut mods = Vec::new();
        let has = |m| self.mods.contains(m);
        if has(KeyModifiers::CONTROL) {
            mods.push("ctrl");
        }
        if has(KeyModifiers::ALT) {
            mods.push("alt");
        }
        if has(KeyModifiers::SUPER) {
            mods.push("super");
        }
        if has(KeyModifiers::SHIFT) {
            mods.push("shift");
        }
        let name = match self.code {
            KeyCode::Char(c) if c.is_ascii_uppercase() && !mods.is_empty() => {
                mods.push("shift");
                KeyName::Char(c.to_ascii_lowercase())
            }
            KeyCode::Char(c) => KeyName::Char(c),
            KeyCode::F(n) => KeyName::F(n),
            KeyCode::BackTab => {
                mods.push("shift");
                KeyName::Named("tab")
            }
            code => KeyName::Named(
                NAMED
                    .iter()
                    .find(|(_, c)| *c == code)
                    .map_or("unknown", |(n, _)| n),
            ),
        };
        (mods, name)
    }
}

impl From<KeyEvent> for Key {
    fn from(k: KeyEvent) -> Key {
        Key::new(k.code, k.modifiers)
    }
}

enum KeyName {
    Char(char),
    Named(&'static str),
    F(u8),
}

/// Keys by their names in the config, the first name of each the one lsd
/// writes. The arrows take Ghostty's newer names too.
const NAMED: &[(&str, KeyCode)] = &[
    ("enter", KeyCode::Enter),
    ("return", KeyCode::Enter),
    ("escape", KeyCode::Esc),
    ("esc", KeyCode::Esc),
    ("tab", KeyCode::Tab),
    ("backspace", KeyCode::Backspace),
    ("delete", KeyCode::Delete),
    ("insert", KeyCode::Insert),
    ("up", KeyCode::Up),
    ("arrow_up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("arrow_down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("arrow_left", KeyCode::Left),
    ("right", KeyCode::Right),
    ("arrow_right", KeyCode::Right),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("page_up", KeyCode::PageUp),
    ("page_down", KeyCode::PageDown),
];

fn display(name: &str) -> &'static str {
    match name {
        "enter" => "Enter",
        "escape" => "Esc",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "up" => "↑",
        "down" => "↓",
        "left" => "←",
        "right" => "→",
        "home" => "Home",
        "end" => "End",
        "page_up" => "PgUp",
        "page_down" => "PgDn",
        _ => "?",
    }
}

/// Keys as shown: run together when each is a plain character (`gg`),
/// else apart (`g Enter`).
pub fn label(keys: &[Key]) -> String {
    if keys.iter().all(|k| k.plain().is_some_and(|c| c != ' ')) {
        return keys.iter().filter_map(|k| k.plain()).collect();
    }
    let labels: Vec<String> = keys.iter().map(|k| k.label()).collect();
    labels.join(" ")
}

/// Keys as written in the config: `g>g`, `ctrl+d`.
pub fn name(keys: &[Key]) -> String {
    let names: Vec<String> = keys.iter().map(|k| k.name()).collect();
    names.join(">")
}

/// A trigger from the config: keys apart by `>`, each with its modifiers
/// before it, joined by `+`. A `>` or `+` where a key goes is that key.
/// A trigger that can be bound: digits start counts, so keys can't.
pub fn keys_for(trigger: &str) -> Result<Vec<Key>, String> {
    let keys = parse(trigger.trim())?;
    if let Some(d @ '1'..='9') = keys[0].plain() {
        return Err(format!("{d} starts a count, so it can’t start a key"));
    }
    Ok(keys)
}

pub fn parse(trigger: &str) -> Result<Vec<Key>, String> {
    let mut steps = Vec::new();
    let mut step = String::new();
    for c in trigger.chars() {
        if c == '>' && !step.is_empty() && !step.ends_with('+') {
            steps.push(std::mem::take(&mut step));
        } else {
            step.push(c);
        }
    }
    steps.push(step);
    steps.iter().map(|s| parse_key(s.trim())).collect()
}

fn parse_key(s: &str) -> Result<Key, String> {
    if s.is_empty() {
        return Err("a key is missing".into());
    }
    let (mods, key) = if s == "+" {
        ("", "+")
    } else if let Some(mods) = s.strip_suffix("++") {
        (mods, "+")
    } else {
        s.rsplit_once('+').unwrap_or(("", s))
    };
    let mut m = KeyModifiers::NONE;
    for name in mods.split('+').filter(|n| !n.is_empty()) {
        m |= match name.to_ascii_lowercase().as_str() {
            "shift" => KeyModifiers::SHIFT,
            "ctrl" | "control" => KeyModifiers::CONTROL,
            "alt" | "opt" | "option" => KeyModifiers::ALT,
            "super" | "cmd" | "command" => KeyModifiers::SUPER,
            _ => return Err(format!("no modifier is called “{name}”")),
        };
    }
    let mut chars = key.chars();
    let code = match (chars.next(), chars.next()) {
        (Some(c), None) => KeyCode::Char(c),
        _ => {
            let lower = key.to_ascii_lowercase();
            match NAMED.iter().find(|(n, _)| *n == lower) {
                Some(&(_, code)) => code,
                None if lower == "space" => KeyCode::Char(' '),
                None => match lower.strip_prefix('f').and_then(|n| n.parse().ok()) {
                    Some(n @ 1..=24) => KeyCode::F(n),
                    _ => return Err(format!("no key is called “{key}”")),
                },
            }
        }
    };
    Ok(Key::new(code, m))
}

/// The groups of the `?` list and the settings screen, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Move,
    Go,
    Find,
    Files,
    View,
    Tabs,
}

impl Group {
    pub const ALL: [Group; 6] = [
        Group::Move,
        Group::Go,
        Group::Find,
        Group::Files,
        Group::View,
        Group::Tabs,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Group::Move => "Move",
            Group::Go => "Go",
            Group::Find => "Find",
            Group::Files => "Files",
            Group::View => "View",
            Group::Tabs => "Tabs",
        }
    }
}

/// Everything a key can do in the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Down,
    Up,
    Left,
    Right,
    First,
    Last,
    RowStart,
    RowEnd,
    HalfPageDown,
    HalfPageUp,
    PageDown,
    PageUp,
    ScreenTop,
    ScreenMiddle,
    ScreenBottom,
    JumpToLetter,
    NextLetter,
    PreviousLetter,
    ScrollDown,
    ScrollUp,
    Open,
    OpenDefault,
    Parent,
    Back,
    Forward,
    Home,
    PickPlace,
    Storage,
    Zoxide,
    CommandLine,
    Settings,
    Filter,
    NextMatch,
    PreviousMatch,
    FindFiles,
    SearchText,
    FindHome,
    Clear,
    QuickLook,
    Copy,
    Cut,
    CopySelection,
    CutSelection,
    Paste,
    CopyPath,
    CopyName,
    Visual,
    OtherEnd,
    Mark,
    Rename,
    RenameStart,
    RenameEnd,
    ReplaceName,
    ReplaceAll,
    RenameMany,
    NewFolder,
    Extract,
    Compress,
    CopyTo,
    /// Picks one of your own actions for the items.
    Actions,
    /// One of your own actions, by its place in `Keymap::scripts`.
    Script(u16),
    Trash,
    EmptyTrash,
    PutBack,
    Undo,
    Redo,
    Tasks,
    Reveal,
    Tags,
    ViewIcons,
    ViewList,
    ViewColumns,
    ViewGallery,
    AlignTop,
    AlignMiddle,
    AlignBottom,
    ToggleHidden,
    ToggleEnvValues,
    TogglePreview,
    ToggleSidebar,
    ToggleMouse,
    Sort,
    ReverseSort,
    ToggleGroups,
    Diff,
    FullDiff,
    Help,
    NewTab,
    NextTab,
    PreviousTab,
    CloseTab,
    Quit,
    QuitStayPut,
}

pub struct Info {
    pub action: Action,
    /// Its name in the config.
    pub name: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// Its keys unless the config says otherwise, the first the one hints show.
    pub keys: &'static [&'static str],
}

const fn a(
    action: Action,
    name: &'static str,
    label: &'static str,
    group: Group,
    keys: &'static [&'static str],
) -> Info {
    Info {
        action,
        name,
        label,
        group,
        keys,
    }
}

use Action as A;
use Group as G;

/// Every action, by group in the order the `?` list shows them.
pub const ACTIONS: &[Info] = &[
    a(A::Down, "down", "Down", G::Move, &["j", "ctrl+n", "down"]),
    a(A::Up, "up", "Up", G::Move, &["k", "up"]),
    a(
        A::Left,
        "left",
        "Left, or out of the folder",
        G::Move,
        &["h", "left"],
    ),
    a(
        A::Right,
        "right",
        "Right, or into the folder",
        G::Move,
        &["l", "right"],
    ),
    a(A::First, "first", "First item", G::Move, &["g>g", "home"]),
    a(A::Last, "last", "Last item", G::Move, &["G", "end"]),
    a(
        A::RowStart,
        "row_start",
        "Start of the row",
        G::Move,
        &["0", "^"],
    ),
    a(A::RowEnd, "row_end", "End of the row", G::Move, &["$"]),
    a(
        A::HalfPageDown,
        "half_page_down",
        "Half page down",
        G::Move,
        &["ctrl+d"],
    ),
    a(
        A::HalfPageUp,
        "half_page_up",
        "Half page up",
        G::Move,
        &["ctrl+u"],
    ),
    a(
        A::PageDown,
        "page_down",
        "Page down",
        G::Move,
        &["page_down"],
    ),
    a(
        A::PageUp,
        "page_up",
        "Page up",
        G::Move,
        &["ctrl+b", "page_up"],
    ),
    a(
        A::ScreenTop,
        "screen_top",
        "Top of the screen",
        G::Move,
        &["H"],
    ),
    a(
        A::ScreenMiddle,
        "screen_middle",
        "Middle of the screen",
        G::Move,
        &["M"],
    ),
    a(
        A::ScreenBottom,
        "screen_bottom",
        "Bottom of the screen",
        G::Move,
        &["L"],
    ),
    a(
        A::JumpToLetter,
        "jump_to_letter",
        "Next name starting with a letter",
        G::Move,
        &["f"],
    ),
    a(
        A::NextLetter,
        "next_letter",
        "Same letter, next",
        G::Move,
        &[";"],
    ),
    a(
        A::PreviousLetter,
        "previous_letter",
        "Same letter, previous",
        G::Move,
        &[","],
    ),
    a(
        A::ScrollDown,
        "scroll_down",
        "Scroll down",
        G::Move,
        &["ctrl+e"],
    ),
    a(A::ScrollUp, "scroll_up", "Scroll up", G::Move, &["ctrl+y"]),
    a(A::Open, "open", "Open", G::Go, &["enter"]),
    a(
        A::OpenDefault,
        "open_default",
        "Open in default app",
        G::Go,
        &["g>x"],
    ),
    a(
        A::Parent,
        "parent",
        "Enclosing folder",
        G::Go,
        &["-", "backspace"],
    ),
    a(A::Back, "back", "Back", G::Go, &["ctrl+o", "["]),
    a(A::Forward, "forward", "Forward", G::Go, &["tab", "]"]),
    a(A::Home, "home", "Home", G::Go, &["~"]),
    a(
        A::PickPlace,
        "pick_place",
        "Pick a place in the sidebar",
        G::Go,
        &["g>s"],
    ),
    a(A::Storage, "storage", "Storage", G::Go, &["g>f"]),
    a(A::Zoxide, "zoxide", "Jump with zoxide", G::Go, &["g>z"]),
    a(
        A::CommandLine,
        "command_line",
        "Command line",
        G::Go,
        &[":"],
    ),
    a(A::Settings, "settings", "Settings", G::Go, &["g>,"]),
    a(A::Filter, "filter", "Filter", G::Find, &["/"]),
    a(A::NextMatch, "next_match", "Next match", G::Find, &["n"]),
    a(
        A::PreviousMatch,
        "previous_match",
        "Previous match",
        G::Find,
        &["N"],
    ),
    a(
        A::FindFiles,
        "find_files",
        "Find files in the project",
        G::Find,
        &["ctrl+f"],
    ),
    a(
        A::SearchText,
        "search_text",
        "Search inside files",
        G::Find,
        &["ctrl+g"],
    ),
    a(
        A::FindHome,
        "find_home",
        "Find files in home",
        G::Find,
        &["F", "ctrl+shift+f"],
    ),
    a(
        A::Clear,
        "clear",
        "Clear filter, then marks",
        G::Find,
        &["escape"],
    ),
    a(
        A::QuickLook,
        "quick_look",
        "Quick Look",
        G::Files,
        &["space"],
    ),
    a(A::Copy, "copy", "Copy", G::Files, &["y"]),
    a(A::Cut, "cut", "Cut", G::Files, &["d"]),
    a(
        A::CopySelection,
        "copy_selection",
        "Copy the selection",
        G::Files,
        &["Y"],
    ),
    a(
        A::CutSelection,
        "cut_selection",
        "Cut the selection",
        G::Files,
        &["x"],
    ),
    a(A::Paste, "paste", "Paste", G::Files, &["p", "P"]),
    a(A::CopyPath, "copy_path", "Copy path", G::Files, &["y>p"]),
    a(A::CopyName, "copy_name", "Copy name", G::Files, &["y>n"]),
    a(
        A::Visual,
        "select_range",
        "Select a range",
        G::Files,
        &["v", "V"],
    ),
    a(
        A::OtherEnd,
        "other_end",
        "Other end of the range",
        G::Files,
        &["o"],
    ),
    a(A::Mark, "mark", "Mark", G::Files, &["m"]),
    a(A::Rename, "rename", "Rename", G::Files, &["r"]),
    a(
        A::RenameStart,
        "rename_at_start",
        "Rename from the start",
        G::Files,
        &["I"],
    ),
    a(
        A::RenameEnd,
        "rename_at_end",
        "Rename from the end",
        G::Files,
        &["A"],
    ),
    a(
        A::ReplaceName,
        "replace_name",
        "Replace the name",
        G::Files,
        &["c>w"],
    ),
    a(
        A::ReplaceAll,
        "replace_all",
        "Replace name and extension",
        G::Files,
        &["c>c", "C"],
    ),
    a(
        A::RenameMany,
        "rename_many",
        "Rename many in your editor",
        G::Files,
        &["R"],
    ),
    a(A::NewFolder, "new_folder", "New folder", G::Files, &["a"]),
    a(
        A::Extract,
        "extract",
        "Extract an archive",
        G::Files,
        &["X"],
    ),
    a(A::Compress, "compress", "Compress", G::Files, &["B"]),
    a(A::CopyTo, "copy_to", "Copy to…", G::Files, &["T"]),
    a(A::Actions, "actions", "Run an action", G::Files, &["!"]),
    a(
        A::Trash,
        "trash",
        if cfg!(windows) {
            "Move to Recycle Bin"
        } else {
            "Move to Trash"
        },
        G::Files,
        &["D", "delete"],
    ),
    a(
        A::EmptyTrash,
        "empty_trash",
        if cfg!(windows) {
            "Empty the Recycle Bin"
        } else {
            "Empty the Trash"
        },
        G::Files,
        &["E"],
    ),
    a(
        A::PutBack,
        "put_back",
        if cfg!(windows) {
            "Put back from the Recycle Bin"
        } else {
            "Put back from the Trash"
        },
        G::Files,
        &["b"],
    ),
    a(A::Undo, "undo", "Undo", G::Files, &["u"]),
    a(A::Redo, "redo", "Redo", G::Files, &["ctrl+r"]),
    a(
        A::Tasks,
        "tasks",
        "Copies and moves in progress",
        G::Files,
        &["w"],
    ),
    a(A::Reveal, "reveal", super::ui::REVEAL, G::Files, &["O"]),
    a(A::Tags, "tags", "Tags", G::Files, &["#"]),
    a(A::ViewIcons, "view_icons", "Icons", G::View, &["z>i"]),
    a(A::ViewList, "view_list", "List", G::View, &["z>l"]),
    a(A::ViewColumns, "view_columns", "Columns", G::View, &["z>c"]),
    a(A::ViewGallery, "view_gallery", "Gallery", G::View, &["z>g"]),
    a(
        A::AlignTop,
        "align_top",
        "Selection at the top",
        G::View,
        &["z>t"],
    ),
    a(
        A::AlignMiddle,
        "align_middle",
        "Selection in the middle",
        G::View,
        &["z>z"],
    ),
    a(
        A::AlignBottom,
        "align_bottom",
        "Selection at the bottom",
        G::View,
        &["z>b"],
    ),
    a(
        A::ToggleHidden,
        "toggle_hidden",
        "Hidden files",
        G::View,
        &["z>h", "."],
    ),
    a(
        A::ToggleEnvValues,
        "toggle_env_values",
        ".env values",
        G::View,
        &["z>v"],
    ),
    a(
        A::TogglePreview,
        "toggle_preview",
        "Preview pane",
        G::View,
        &["z>p"],
    ),
    a(
        A::ToggleSidebar,
        "toggle_sidebar",
        "Sidebar",
        G::View,
        &["z>s"],
    ),
    a(A::ToggleMouse, "toggle_mouse", "Mouse", G::View, &["z>m"]),
    a(A::Sort, "sort", "Sort by", G::View, &["s"]),
    a(
        A::ReverseSort,
        "reverse_sort",
        "Reverse the order",
        G::View,
        &["S"],
    ),
    a(
        A::ToggleGroups,
        "toggle_groups",
        "Groups",
        G::View,
        &["z>u"],
    ),
    a(A::Diff, "diff", "Diff", G::View, &["g>d"]),
    a(
        A::FullDiff,
        "full_diff",
        "Full-screen diff",
        G::View,
        &["g>D"],
    ),
    a(A::Help, "help", "All keys", G::View, &["?"]),
    a(A::NewTab, "new_tab", "New tab", G::Tabs, &["t"]),
    a(A::NextTab, "next_tab", "Next tab", G::Tabs, &["g>t"]),
    a(
        A::PreviousTab,
        "previous_tab",
        "Previous tab",
        G::Tabs,
        &["g>T"],
    ),
    a(
        A::CloseTab,
        "close_tab",
        "Close tab, quit on the last",
        G::Tabs,
        &["q"],
    ),
    a(A::Quit, "quit", "Quit", G::Tabs, &["Z>Z", "Z>Q"]),
    a(
        A::QuitStayPut,
        "quit_stay_put",
        "Quit, shell stays put",
        G::Tabs,
        &["Q"],
    ),
];

/// What `info` gives for one of your own actions, which aren't in
/// `ACTIONS`: no name in `[keys]` and no keys of their own. Their names come
/// from `Keymap::label`.
static SCRIPT: Info = a(A::Script(0), "", "Your action", G::Files, &[]);

impl Action {
    pub fn info(self) -> &'static Info {
        if let Action::Script(_) = self {
            return &SCRIPT;
        }
        ACTIONS
            .iter()
            .find(|i| i.action == self)
            .expect("every action is in ACTIONS")
    }

    /// Its label. For one of your own actions, `Keymap::label` has the name.
    pub fn label(self) -> &'static str {
        self.info().label
    }

    pub fn from_name(name: &str) -> Option<Action> {
        ACTIONS.iter().find(|i| i.name == name).map(|i| i.action)
    }

    /// Whether it can do anything here. Jumping needs zoxide, and without
    /// it the key stays free and lists leave it out.
    pub fn available(self) -> bool {
        self != Action::Zoxide || crate::zoxide::command().is_some()
    }

    /// `copy` and `cut` wait for a move, as vim's `y` and `d` do.
    pub fn operator(self) -> bool {
        matches!(self, Action::Copy | Action::Cut)
    }

    /// Whether it moves the selection, so it can follow `copy` or `cut`.
    pub fn moves(self) -> bool {
        self.info().group == Group::Move && !matches!(self, Action::ScrollDown | Action::ScrollUp)
    }
}

/// What a sequence of keys typed so far comes to.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Action(Action),
    /// The start of a longer binding: wait for the next key.
    More,
    None,
}

/// Every binding, in the order they were made.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    binds: Vec<(Vec<Key>, Action)>,
    /// Your own actions with keys, which `Action::Script` points into.
    scripts: Vec<Script>,
}

/// One of your own actions with a key, from its `[actions."file"]` table.
#[derive(Clone, Debug, PartialEq)]
struct Script {
    keys: Vec<Key>,
    file: String,
    name: String,
}

impl Default for Keymap {
    fn default() -> Keymap {
        let mut map = Keymap {
            binds: Vec::new(),
            scripts: Vec::new(),
        };
        for info in ACTIONS.iter().filter(|i| i.action.available()) {
            for trigger in info.keys {
                let keys = parse(trigger).expect("the default keys parse");
                map.bind(keys, info.action);
            }
        }
        map
    }
}

impl Keymap {
    /// The defaults with your own actions' keys, which come before `[keys]`
    /// and so can be changed there, but are never written there.
    fn baseline(&self) -> Keymap {
        let mut map = Keymap::default();
        for script in &self.scripts {
            map.bind_script(script.keys.clone(), &script.file, &script.name);
        }
        map
    }

    /// Binds `keys` to your own action in `file`, called `name`.
    pub fn bind_script(&mut self, keys: Vec<Key>, file: &str, name: &str) {
        let i = self.scripts.len() as u16;
        self.scripts.push(Script {
            keys: keys.clone(),
            file: file.to_string(),
            name: name.to_string(),
        });
        self.bind(keys, Action::Script(i));
    }

    /// How your own action in `file` is bound, when it has a key.
    pub fn scripted(&self, file: &str) -> Option<Action> {
        let i = self.scripts.iter().position(|s| s.file == file)?;
        Some(Action::Script(i as u16))
    }

    /// The file of your own action `action`, when it is one.
    pub fn script(&self, action: Action) -> Option<&str> {
        match action {
            Action::Script(i) => self.scripts.get(usize::from(i)).map(|s| s.file.as_str()),
            _ => None,
        }
    }

    /// What `action` is called, your own actions by their names.
    pub fn label(&self, action: Action) -> &str {
        match action {
            Action::Script(i) => self
                .scripts
                .get(usize::from(i))
                .map_or(action.label(), |s| s.name.as_str()),
            _ => action.label(),
        }
    }

    /// Binds `keys` to `action`, freeing what it overlaps as Ghostty does.
    pub fn bind(&mut self, keys: Vec<Key>, action: Action) {
        self.binds.retain(|(t, a)| {
            let starts_it = t.len() < keys.len() && keys.starts_with(t);
            let starts_with_it = keys.len() < t.len() && t.starts_with(&keys);
            *t != keys && !(starts_it && !a.operator()) && !(starts_with_it && !action.operator())
        });
        self.binds.push((keys, action));
    }

    /// Frees `keys` and every sequence they start.
    pub fn unbind(&mut self, keys: &[Key]) {
        self.binds.retain(|(t, _)| !t.starts_with(keys));
    }

    /// Frees exactly `keys`.
    pub fn remove(&mut self, keys: &[Key]) {
        self.binds.retain(|(t, _)| t != keys);
    }

    /// One `[keys]` entry: `trigger=action`, `trigger=unbind` or `clear`,
    /// which frees every key but your own actions'.
    pub fn apply(&mut self, value: &str) -> Result<(), String> {
        if value.trim() == "clear" {
            self.binds.retain(|(_, a)| matches!(a, Action::Script(_)));
            return Ok(());
        }
        let Some((trigger, action)) = value.rsplit_once('=') else {
            return Err(format!("“{value}” isn’t trigger=action"));
        };
        let keys = keys_for(trigger)?;
        match action.trim() {
            "unbind" => self.unbind(&keys),
            name => match Action::from_name(name) {
                Some(action) => self.bind(keys, action),
                None => return Err(format!("no action is called “{name}”")),
            },
        }
        Ok(())
    }

    pub fn lookup(&self, typed: &[Key]) -> Lookup {
        let mut more = false;
        for (t, a) in &self.binds {
            if t == typed {
                return Lookup::Action(*a);
            }
            more |= t.starts_with(typed);
        }
        if more { Lookup::More } else { Lookup::None }
    }

    /// The keys bound to `action`: those the config chose first, then its
    /// defaults, each in the order they were bound. Hints show the first.
    pub fn triggers(&self, action: Action) -> impl Iterator<Item = &[Key]> {
        let default = move |t: &[Key]| {
            let defaults = action.info().keys.iter();
            defaults.filter_map(|d| parse(d).ok()).any(|d| d == t)
        };
        let of = move |defaults: bool| {
            self.binds
                .iter()
                .filter(move |(t, a)| *a == action && default(t) == defaults)
                .map(|(t, _)| t.as_slice())
        };
        of(false).chain(of(true))
    }

    /// The first keys of `action`, as shown, for hints.
    pub fn first(&self, action: Action) -> Option<String> {
        self.triggers(action).next().map(label)
    }

    /// What can follow `typed`: each next key, with what it does, or None
    /// when more keys must follow it.
    pub fn next(&self, typed: &[Key]) -> Vec<(Key, Option<Action>)> {
        let mut next: Vec<(Key, Option<Action>)> = Vec::new();
        for (t, a) in &self.binds {
            if t.len() <= typed.len() || !t.starts_with(typed) {
                continue;
            }
            let key = t[typed.len()];
            let does = (t.len() == typed.len() + 1).then_some(*a);
            match next.iter_mut().find(|(k, _)| *k == key) {
                Some(entry) => entry.1 = entry.1.or(does),
                None => next.push((key, does)),
            }
        }
        next
    }

    /// The `[keys]` entries that turn the defaults into this keymap: frees
    /// first, then bindings. When those don't give it back exactly, it is
    /// written whole after a `clear`.
    pub fn lines(&self) -> Vec<String> {
        let baseline = self.baseline();
        let mine = || {
            let binds = self.binds.iter();
            binds.filter(|(_, a)| !matches!(a, Action::Script(_)))
        };
        let mut lines = Vec::new();
        for (t, _) in &baseline.binds {
            if self.action(t).is_none() {
                lines.push(format!("{}=unbind", name(t)));
            }
        }
        for (t, a) in mine() {
            if !baseline.binds.contains(&(t.clone(), *a)) {
                lines.push(format!("{}={}", name(t), a.info().name));
            }
        }
        let mut check = baseline;
        for line in &lines {
            let _ = check.apply(line);
        }
        if check.same(self) {
            return lines;
        }
        let mut whole = vec!["clear".to_string()];
        whole.extend(mine().map(|(t, a)| format!("{}={}", name(t), a.info().name)));
        whole
    }

    /// The same bindings, in any order.
    fn same(&self, other: &Keymap) -> bool {
        self.binds.len() == other.binds.len() && self.binds.iter().all(|b| other.binds.contains(b))
    }

    /// Why `keys` can't be bound to `action` without breaking other keys:
    /// they start keys already bound, or begin with keys that do something
    /// on their own. Digits are counts. `copy` and `cut` can be followed.
    pub fn clash(&self, keys: &[Key], action: Action) -> Option<String> {
        if let Some(d @ '1'..='9') = keys[0].plain() {
            return Some(format!("{d} starts a count. Pick another key"));
        }
        for (t, a) in &self.binds {
            if t.len() < keys.len() && keys.starts_with(t) && !a.operator() {
                return Some(format!("“{}” already does {}", label(t), self.label(*a)));
            }
            if keys.len() < t.len() && t.starts_with(keys) && !action.operator() {
                return Some(format!(
                    "“{}” starts other keys, like {}",
                    label(keys),
                    label(t)
                ));
            }
        }
        None
    }

    /// What `keys` do now, if anything.
    pub fn action(&self, keys: &[Key]) -> Option<Action> {
        self.binds.iter().find(|(t, _)| t == keys).map(|(_, a)| *a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(trigger: &str) -> Vec<Key> {
        parse(trigger).unwrap()
    }

    #[test]
    fn triggers_read_like_ghostty() {
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(keys("ctrl+d"), [Key::new(KeyCode::Char('d'), ctrl)]);
        assert_eq!(keys("g>g"), [Key::char('g'), Key::char('g')]);
        // Shift is in a letter's case.
        assert_eq!(keys("shift+g"), keys("G"));
        assert_eq!(keys("ctrl+shift+f"), [Key::new(KeyCode::Char('F'), ctrl)]);
        assert_eq!(
            keys("shift+tab"),
            [Key::new(KeyCode::BackTab, KeyModifiers::NONE)]
        );
        // Ctrl-i is Tab, as terminals send it.
        assert_eq!(keys("ctrl+i"), keys("tab"));
        assert_eq!(keys("arrow_up"), keys("up"));
        assert_eq!(keys("Space")[0].plain(), Some(' '));
        // `>` and `+` where a key goes are those keys.
        assert_eq!(keys("g>>"), [Key::char('g'), Key::char('>')]);
        assert_eq!(keys("ctrl++")[0].code, KeyCode::Char('+'));
        assert!(parse("hyper+x").is_err());
        assert!(parse("g>").is_err());
        assert!(parse("pgup").is_err());
    }

    #[test]
    fn keys_show_and_write_back() {
        for (trigger, shown) in [
            ("g>g", "gg"),
            ("ctrl+d", "Ctrl-d"),
            ("ctrl+shift+f", "Ctrl-Shift-f"),
            ("shift+tab", "Shift-Tab"),
            ("space", "Space"),
            ("g>enter", "g Enter"),
            ("page_down", "PgDn"),
            ("f5", "F5"),
            ("G", "G"),
        ] {
            let k = keys(trigger);
            assert_eq!(label(&k), shown);
            assert_eq!(name(&k), trigger, "{trigger} is written as read");
        }
    }

    #[test]
    fn later_bindings_win_like_ghostty() {
        let mut map = Keymap::default();
        assert_eq!(map.lookup(&keys("g")), Lookup::More);
        assert_eq!(map.lookup(&keys("g>g")), Lookup::Action(Action::First));
        // A sequence frees its first key.
        map.apply("j>j=last").unwrap();
        assert_eq!(map.lookup(&keys("j")), Lookup::More);
        assert_eq!(map.first(Action::Down).as_deref(), Some("Ctrl-n"));
        // A key frees the sequences it started.
        map.apply("g=home").unwrap();
        assert_eq!(map.lookup(&keys("g")), Lookup::Action(Action::Home));
        assert_eq!(map.first(Action::First).as_deref(), Some("Home"));
        // Copy and cut keep what follows them.
        map.apply("y=copy").unwrap();
        assert_eq!(map.lookup(&keys("y>p")), Lookup::Action(Action::CopyPath));
        map.apply("unbind").unwrap_err();
        map.apply("z=unbind").unwrap();
        assert!(
            map.next(&keys("z")).is_empty(),
            "unbinding z frees zi and the rest"
        );
        map.apply("clear").unwrap();
        assert_eq!(map.lookup(&keys("k")), Lookup::None);
        assert!(map.apply("x=nope").is_err());
        assert!(map.apply("2=down").is_err(), "digits are counts");
    }

    #[test]
    fn lines_rebuild_the_keymap() {
        let mut map = Keymap::default();
        assert!(map.lines().is_empty());
        map.apply("x=down").unwrap();
        map.remove(&keys("j"));
        map.apply("D=undo").unwrap();
        map.apply("space>f=find_files").unwrap();
        let lines = map.lines();
        // The sequence took space from Quick Look.
        assert_eq!(
            lines,
            [
                "j=unbind",
                "space=unbind",
                "x=down",
                "D=undo",
                "space>f=find_files"
            ]
        );
        let mut again = Keymap::default();
        for line in &lines {
            again.apply(line).unwrap();
        }
        assert!(again.same(&map));
        // Copy alone gone, with copy path kept, can't be said with frees
        // and bindings alone, so it is written whole.
        let mut map = Keymap::default();
        map.remove(&keys("y"));
        let lines = map.lines();
        assert_eq!(lines[0], "clear");
        let mut again = Keymap::default();
        for line in &lines {
            again.apply(line).unwrap();
        }
        assert!(again.same(&map));
    }

    #[test]
    fn clashes_are_named() {
        let map = Keymap::default();
        assert_eq!(
            map.clash(&keys("g"), Action::Home).as_deref(),
            Some("“g” starts other keys, like gg")
        );
        assert_eq!(
            map.clash(&keys("j>k"), Action::Home).as_deref(),
            Some("“j” already does Down")
        );
        assert!(map.clash(&keys("y>c"), Action::CopyName).is_none());
        assert!(
            map.clash(&keys("D"), Action::Home).is_none(),
            "taking a key is fine"
        );
        assert!(map.clash(&keys("5"), Action::Home).is_some());
    }

    #[test]
    fn your_actions_keys_stay_out_of_the_keys_table() {
        let mut map = Keymap::default();
        // `x` cuts the selection by default, and `[keys]` needn’t free it.
        map.bind_script(keys("x"), "to-png.sh", "Convert to PNG");
        let png = map.action(&keys("x")).unwrap();
        assert_eq!(map.script(png), Some("to-png.sh"));
        assert_eq!(map.label(png), "Convert to PNG");
        assert_eq!(map.scripted("to-png.sh"), Some(png));
        assert!(map.lines().is_empty());
        // `[keys]` can take it back, and `clear` leaves it.
        let mut taken = map.clone();
        taken.apply("x=cut_selection").unwrap();
        assert_eq!(taken.lines(), ["x=cut_selection"]);
        map.apply("clear").unwrap();
        assert_eq!(map.action(&keys("x")), Some(png));
        assert_eq!(map.action(&keys("j")), None);
    }

    #[test]
    fn every_action_has_a_unique_name() {
        let mut names: Vec<&str> = ACTIONS.iter().map(|i| i.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), ACTIONS.len());
        assert!(ACTIONS.iter().all(|i| i.action.info().name == i.name));
    }
}
