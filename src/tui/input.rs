//! Keys and mouse. Keys follow vim (counts, motions, the `y` and `d`
//! operators, visual mode, `:` commands) on top of Finder's Enter, Space,
//! arrows and Delete.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;

use super::actions;
use super::app::{self, Align, App, Hit, Mode, RenameAt, View};
use super::compress;
use super::extract;
use super::feedback;
use super::field::{self, Field};
use super::find::{self, Kind, Scope};
use super::fixes;
use super::git;
use super::jump;
use super::keymap::{self, Action, Key, Lookup};
use super::menu;
use super::send;
use super::settings;
use super::storage;
use super::table::Outcome;
use super::tabs;
use super::tags;
use super::tasks;
use crate::archive;

/// Last left click, for double clicks.
#[derive(Default)]
pub struct Clicks {
    last: Option<(Instant, Hit)>,
}

const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Counts past this are clamped, so a held key cannot overflow them.
const MAX_COUNT: usize = 9999;

/// A vim command typed so far: `2d3` waits for a move, `g` for the key
/// after it.
#[derive(Clone, Default)]
pub struct Pending {
    count: usize,
    /// `copy` or `cut` (`y`, `d`) waiting for a move, with the count typed
    /// before it and the keys that started it.
    op: Option<(Action, usize, Vec<Key>)>,
    /// Keys typed toward a binding of several, like the `g` of `gg`.
    seq: Vec<Key>,
    /// `f` waiting for its letter: the keys that started it.
    letter: Option<Vec<Key>>,
    /// When its first key was typed.
    since: Option<Instant>,
    /// The which-key panel, listing what can follow, is open.
    pub open: bool,
}

/// How long a half-typed command waits before the which-key panel opens, so
/// typing `gg` at speed shows nothing.
const WHICH_KEY_DELAY: Duration = Duration::from_millis(200);

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.count == 0 && self.op.is_none() && self.seq.is_empty() && self.letter.is_none()
    }

    /// When the which-key panel should open, while it is still closed.
    pub fn due(&self) -> Option<Instant> {
        let since = self.since.filter(|_| !self.open)?;
        Some(since + WHICH_KEY_DELAY)
    }

    /// The keys typed toward a binding of several.
    pub fn seq(&self) -> &[Key] {
        &self.seq
    }

    /// The operator waiting for a move, and its keys.
    pub fn op(&self) -> Option<(Action, &[Key])> {
        self.op.as_ref().map(|(op, _, keys)| (*op, keys.as_slice()))
    }

    /// Whether `f` waits for its letter.
    pub fn letter(&self) -> bool {
        self.letter.is_some()
    }

    /// Both counts multiplied, as in vim: `2d3j` acts on six moves.
    fn total(&self) -> Option<usize> {
        let before = self.op.as_ref().map_or(0, |(_, n, _)| *n);
        (before > 0 || self.count > 0).then(|| before.max(1) * self.count.max(1))
    }

    /// The keys as typed, for the corner of the status bar (vim's showcmd).
    pub fn show(&self) -> String {
        let mut s = String::new();
        if let Some((_, n, keys)) = &self.op {
            if *n > 0 {
                s.push_str(&n.to_string());
            }
            s.push_str(&keymap::label(keys));
        }
        if self.count > 0 {
            s.push_str(&self.count.to_string());
        }
        s.push_str(&keymap::label(&self.seq));
        if let Some(keys) = &self.letter {
            s.push_str(&keymap::label(keys));
        }
        s
    }
}

/// Where a motion moves the selection. With an operator, everything from the
/// selection to there is acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Down,
    Up,
    Left,
    Right,
    /// `gg`, or the item a count names.
    First,
    /// `G`, or the item a count names.
    Last,
    RowStart,
    RowEnd,
    /// Half pages (Ctrl-d, Ctrl-u) or whole ones (Page Down, Ctrl-b), down
    /// when positive.
    Page {
        halves: isize,
    },
    /// `H`, `M`, `L`.
    Screen(Align),
    /// The next name starting with a letter: `f`, `;`, `,`.
    Find {
        c: char,
        back: bool,
    },
    /// The next name containing the last filter: `n`, `N`.
    Match {
        back: bool,
    },
}

/// Applies one input event. Returns true when the screen may have changed.
pub fn handle(app: &mut App, clicks: &mut Clicks, event: Event) -> bool {
    match event {
        Event::Key(k) if k.kind != KeyEventKind::Release => {
            key(app, as_always(k));
            true
        }
        Event::Mouse(m) => mouse(app, clicks, m),
        Event::Paste(text) => {
            paste(app, &text);
            true
        }
        Event::Resize(..) => true,
        _ => false,
    }
}

/// Pasted text. The SQL editor takes it whole, so its normal mode doesn't
/// read it as commands; everywhere else it's typed, as it was before
/// terminals marked pastes.
fn paste(app: &mut App, text: &str) {
    if let Mode::Db(x) = &mut app.mode
        && x.paste(text)
    {
        return;
    }
    for c in text.replace("\r\n", "\n").chars() {
        let code = match c {
            '\n' | '\r' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            c if c.is_control() => continue,
            c => KeyCode::Char(c),
        };
        key(app, KeyEvent::new(code, KeyModifiers::NONE));
    }
}

/// Terminals that report keys the kitty way tell Ctrl-[, Ctrl-i and Ctrl-m
/// apart from Esc, Tab and Enter, which they always were elsewhere. They stay
/// the same keys here.
fn as_always(k: KeyEvent) -> KeyEvent {
    if k.modifiers != KeyModifiers::CONTROL {
        return k;
    }
    let code = match k.code {
        KeyCode::Char('[') => KeyCode::Esc,
        KeyCode::Char('i') => KeyCode::Tab,
        KeyCode::Char('m') => KeyCode::Enter,
        _ => return k,
    };
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn key(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    // Unsaved changes in a table are asked about first. The database
    // explorer uses Ctrl-c itself, to stop a query.
    let unsaved =
        matches!(&app.mode, Mode::Table(t) if t.dirty()) || matches!(app.mode, Mode::Db(_));
    if ctrl && k.code == KeyCode::Char('c') && !unsaved {
        app.quit = true;
        return;
    }
    // Before the message clears, so closing the list shows what a task
    // that ended meanwhile said.
    if app.tasks.is_open() {
        tasks::key(app, k);
        return;
    }
    // A message stays until the next key.
    app.status = None;
    if fixes::key(app, k) {
        return;
    }
    // Storage's own keys come before the keymap's.
    if app.on_storage
        && matches!(app.mode, Mode::Normal)
        && app.keys.is_empty()
        && storage::key(app, k)
    {
        return;
    }
    match &mut app.mode {
        Mode::Normal | Mode::Visual(_) => vim(app, k),
        Mode::Filter => filter(app, k),
        Mode::Command(_) => command_line(app, k),
        Mode::Rename(_) => rename(app, k),
        Mode::Confirm(_) => {
            let Mode::Confirm(confirm) = std::mem::replace(&mut app.mode, Mode::Normal) else {
                return;
            };
            if matches!(k.code, KeyCode::Char('y') | KeyCode::Enter) {
                app.confirmed(confirm);
            }
        }
        Mode::Help => help(app, k),
        Mode::QuickLook => quick_look(app, k),
        Mode::Diff { .. } => git::key(app, k),
        Mode::Sidebar(_) => sidebar(app, k),
        Mode::Table(t) => {
            if let Outcome::Leave { saved } = t.key(k) {
                app.mode = Mode::Normal;
                if saved {
                    app.load(app.cwd.clone());
                }
            }
        }
        Mode::Db(x) => {
            if let Outcome::Leave { saved } = x.key(k) {
                app.mode = Mode::Normal;
                if saved {
                    app.load(app.cwd.clone());
                }
            }
        }
        Mode::Menu(_) => menu::key(app, k),
        Mode::Extract(_) => extract::key(app, k),
        Mode::Compress(_) => compress::key(app, k),
        Mode::Feedback(_) => feedback::key(app, k),
        Mode::Send(_) => send::key(app, k),
        Mode::Find => find::key(app, k),
        Mode::Settings(_) => settings::key(app, k),
        Mode::Jump(_) => jump::key(app, k),
        Mode::Tags(_) => tags::key(app, k),
    }
    // The which-key panel waits from the first key of a command.
    if !app.keys.is_empty() && app.keys.since.is_none() {
        app.keys.since = Some(Instant::now());
    }
}

/// Keys in the `?` list: moves scroll it, `/` searches it, anything else
/// closes it.
fn help(app: &mut App, k: KeyEvent) {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    if app.help_typing {
        return help_search(app, k);
    }
    let by: isize = match k.code {
        KeyCode::Char('j') | KeyCode::Down => 1,
        KeyCode::Char('k') | KeyCode::Up => -1,
        KeyCode::Char('d') if ctrl => 10,
        KeyCode::Char('u') if ctrl => -10,
        KeyCode::PageDown => 20,
        KeyCode::PageUp => -20,
        KeyCode::Char('/') => {
            app.help_typing = true;
            return;
        }
        // Esc takes back a search first.
        KeyCode::Esc if !app.help_search.is_empty() => {
            app.help_search.set("");
            app.help_top = 0;
            return;
        }
        _ => return close_help(app),
    };
    // Drawing holds it to the end of the list.
    app.help_top = app.help_top.saturating_add_signed(by);
}

/// Typing a search in the `?` list, which narrows as it goes.
fn help_search(app: &mut App, k: KeyEvent) {
    match k.code {
        // Done typing, and the list stays narrowed.
        KeyCode::Enter => {
            app.help_typing = false;
            return;
        }
        KeyCode::Down => {
            app.help_top = app.help_top.saturating_add(1);
            return;
        }
        KeyCode::Up => {
            app.help_top = app.help_top.saturating_sub(1);
            return;
        }
        KeyCode::Esc => {
            app.help_search.set("");
            app.help_typing = false;
        }
        // Backspace on nothing typed stops the typing.
        KeyCode::Backspace if app.help_search.is_empty() => app.help_typing = false,
        _ => {
            if app.help_search.key(k) == field::Outcome::Ignored {
                return;
            }
        }
    }
    app.help_top = 0;
}

fn close_help(app: &mut App) {
    app.mode = Mode::Normal;
    app.help_top = 0;
    app.help_search.set("");
    app.help_typing = false;
}

/// Normal and visual mode: keys go through the keymap.
fn vim(app: &mut App, k: KeyEvent) {
    let visual = matches!(app.mode, Mode::Visual(_));
    let mut keys = std::mem::take(&mut app.keys);
    let key = Key::from(k);
    if key.code == KeyCode::Esc && key.mods.is_empty() && !keys.is_empty() {
        // Esc drops a half-typed command and does nothing else.
        return;
    }
    // Digits build a count, unless the keys of a binding are half typed. A
    // lone 0 is a key of its own.
    if let Some(d @ '0'..='9') = key.plain()
        && keys.seq.is_empty()
        && keys.letter.is_none()
        && (d != '0' || keys.count > 0)
    {
        keys.count = (keys.count * 10 + d.to_digit(10).unwrap_or(0) as usize).min(MAX_COUNT);
        app.keys = keys;
        return;
    }
    let count = keys.total();
    let mut op = keys.op.as_ref().map(|(op, _, _)| *op);
    if keys.letter.is_some() {
        if let Some(c) = key.plain() {
            app.find = Some(c);
            moved(app, op, Motion::Find { c, back: false }, count);
        }
        return;
    }
    keys.seq.push(key);
    // Keys bound after the operator's come first, so `yn` copies names
    // instead of yanking to the next match. They do what they're bound to,
    // unless that is the operator again (`yy`).
    let mut found = Lookup::None;
    if let Some((_, _, op_keys)) = &keys.op {
        let after: Vec<Key> = op_keys.iter().chain(&keys.seq).copied().collect();
        found = app.keymap.lookup(&after);
        if let Lookup::Action(action) = found
            && Some(action) != op
        {
            op = None;
            keys.op = None;
        }
    }
    if found == Lookup::None {
        found = app.keymap.lookup(&keys.seq);
    }
    let action = match found {
        Lookup::Action(action) => action,
        Lookup::More => {
            app.keys = keys;
            return;
        }
        // Keys bound to nothing drop what was typed, an operator too.
        Lookup::None => return,
    };
    let typed = std::mem::take(&mut keys.seq);
    // Storage isn't a folder: only going places, tabs and the like work.
    if app.on_storage {
        match action {
            Action::First => app.storage.step(-isize::MAX / 2),
            Action::Last => app.storage.step(isize::MAX / 2),
            _ if storage::allowed(action) => run(app, action, count),
            _ => {}
        }
        return;
    }
    if action == Action::JumpToLetter {
        keys.letter = Some(typed);
        app.keys = keys;
        return;
    }
    if let Some(op) = op {
        // The operator again acts on the selection (`yy`), a move on
        // everything up to where it lands; anything else cancels it.
        if action == op {
            let paths = lines(app, count);
            app.set_clip(paths, op == Action::Cut);
        } else if let Some(m) = motion(app, action) {
            moved(app, Some(op), m, count);
        }
        return;
    }
    if let Some(m) = motion(app, action) {
        moved(app, None, m, count);
        return;
    }
    if visual {
        visual_action(app, action);
        return;
    }
    if action.operator() {
        keys.op = Some((action, keys.count, typed));
        keys.count = 0;
        app.keys = keys;
        return;
    }
    run(app, action, count);
}

/// Where `action` moves the selection, if it is a move here.
fn motion(app: &App, action: Action) -> Option<Motion> {
    use Action as A;
    // In the list and columns, left and right go up and into folders instead.
    let sideways = matches!(app.view, View::Icons | View::Gallery);
    Some(match action {
        A::Down => Motion::Down,
        A::Up => Motion::Up,
        A::Left if sideways => Motion::Left,
        A::Right if sideways => Motion::Right,
        A::First => Motion::First,
        A::Last => Motion::Last,
        A::RowStart => Motion::RowStart,
        A::RowEnd => Motion::RowEnd,
        A::HalfPageDown => Motion::Page { halves: 1 },
        A::HalfPageUp => Motion::Page { halves: -1 },
        A::PageDown => Motion::Page { halves: 2 },
        A::PageUp => Motion::Page { halves: -2 },
        A::ScreenTop => Motion::Screen(Align::Top),
        A::ScreenMiddle => Motion::Screen(Align::Middle),
        A::ScreenBottom => Motion::Screen(Align::Bottom),
        A::NextLetter => Motion::Find {
            c: app.find?,
            back: false,
        },
        A::PreviousLetter => Motion::Find {
            c: app.find?,
            back: true,
        },
        A::NextMatch => Motion::Match { back: false },
        A::PreviousMatch => Motion::Match { back: true },
        _ => return None,
    })
}

/// The visible item a motion lands on, or None when it cannot move.
fn target(app: &App, m: Motion, count: Option<usize>) -> Option<usize> {
    let n = app.visible.len();
    let last = n.checked_sub(1)?;
    let sel = app.sel.min(last);
    let cols = app.cols();
    let layout = app.layout();
    let (row, col) = layout.place(sel);
    let times = count.unwrap_or(1);
    let step = |by: usize, back: bool| {
        if back {
            sel.saturating_sub(by)
        } else {
            sel.saturating_add(by).min(last)
        }
    };
    let to = match m {
        Motion::Down | Motion::Up if cols > 1 => {
            // Row by row in the icon grid, past group headers, until the edge.
            let mut at = None;
            for _ in 0..times {
                match layout.step(at.unwrap_or(sel), m == Motion::Down) {
                    Some(i) => at = Some(i),
                    None => break,
                }
            }
            return at;
        }
        Motion::Down | Motion::Right => step(times, false),
        Motion::Up | Motion::Left => step(times, true),
        Motion::First => count.map_or(0, |c| c - 1).min(last),
        Motion::Last => count.map_or(last, |c| c - 1).min(last),
        Motion::RowStart => layout.items(row)?.start,
        Motion::RowEnd => layout.items(row)?.end - 1,
        Motion::Page { halves } => {
            let rows = app.rows_shown();
            let rows = if halves.abs() == 1 {
                rows.div_ceil(2)
            } else {
                rows
            };
            // By rows on screen, group headers too, in the same column; past
            // the edge, the first or last item.
            let to = if halves > 0 {
                Some(row + rows * times)
            } else {
                row.checked_sub(rows * times)
            };
            match to.and_then(|r| layout.items_near(r, halves < 0)) {
                Some(items) => (items.start + col).min(items.end - 1),
                None if halves > 0 => last,
                None => 0,
            }
        }
        Motion::Screen(at) => {
            let last_row = layout.total() - 1;
            // Inside the scroll margin, so the view does not move, except
            // at the very start or end.
            let m = app::margin(app.rows_shown());
            let top = app.top_row().min(last_row);
            let bottom = (top + app.rows_shown() - 1).min(last_row);
            let (top, bottom) = (
                if top == 0 { 0 } else { (top + m).min(bottom) },
                if bottom == last_row {
                    bottom
                } else {
                    bottom.saturating_sub(m).max(top)
                },
            );
            let row = match at {
                Align::Top => (top + times - 1).min(bottom),
                Align::Middle => top + (bottom - top) / 2,
                Align::Bottom => bottom.saturating_sub(times - 1).max(top),
            };
            let items = layout.items_near(row, at == Align::Bottom)?;
            (items.start + col).min(items.end - 1)
        }
        Motion::Find { c, back } => seek(sel, n, back, times, |i| {
            app.entry(i)
                .and_then(|e| e.name.chars().next())
                .is_some_and(|first| first.to_lowercase().eq(c.to_lowercase()))
        })?,
        Motion::Match { back } => {
            let needle = app.search.to_lowercase();
            seek(sel, n, back, times, |i| {
                app.entry(i)
                    .is_some_and(|e| e.name.to_lowercase().contains(&needle))
            })?
        }
    };
    Some(to)
}

/// The `times`-th item after `from` (before it when `back`) that `hit`
/// accepts, wrapping around the ends.
fn seek(
    from: usize,
    n: usize,
    back: bool,
    times: usize,
    hit: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut at = from;
    for _ in 0..times {
        at = (1..=n)
            .map(|d| if back { (at + n - d) % n } else { (at + d) % n })
            .find(|&i| hit(i))?;
    }
    Some(at)
}

/// Moves the selection, or with an operator, acts on everything from the
/// selection to where the motion lands.
fn moved(app: &mut App, op: Option<Action>, m: Motion, count: Option<usize>) {
    if matches!(m, Motion::Match { .. }) && app.search.is_empty() {
        app.say("Filter with / first");
        return;
    }
    let Some(to) = target(app, m, count) else {
        return;
    };
    match op {
        Some(op) => {
            let paths = app.span(app.sel, to);
            app.select(app.sel.min(to));
            app.set_clip(paths, op == Action::Cut);
        }
        None => {
            app.select(to);
            app.update_visual();
        }
    }
}

/// What `yy`, `dd`, `x` and `D` act on: with a count, that many items from
/// the selection down; otherwise the marked items, or the selection.
fn lines(app: &App, count: Option<usize>) -> Vec<PathBuf> {
    match count {
        Some(n) => app.span(app.sel, app.sel + n - 1),
        None => app.targets(),
    }
}

/// Visual mode acts on the range at once.
fn visual_action(app: &mut App, action: Action) {
    use Action as A;
    match action {
        A::Copy | A::Cut | A::CopySelection | A::CutSelection => {
            let paths = app.targets();
            app.end_visual(false);
            app.set_clip(paths, matches!(action, A::Cut | A::CutSelection));
        }
        A::Trash => {
            let paths = app.targets();
            app.end_visual(false);
            app.ask_trash(paths);
        }
        A::PutBack => {
            let paths = app.targets();
            app.end_visual(false);
            app.put_back(paths);
        }
        A::OtherEnd => app.swap_visual(),
        // On the range, which stays marked.
        A::Actions | A::Script(_) => {
            app.mode = Mode::Normal;
            run(app, action, None);
        }
        A::Compress => app.compress_prompt(),
        A::CopyTo => {
            app.end_visual(false);
            send::open(app);
        }
        A::RenameMany => {
            let paths = app.targets();
            app.end_visual(false);
            app.start_bulk_rename(paths);
        }
        A::Tags => {
            let paths = app.targets();
            app.end_visual(false);
            tags::open(app, paths);
        }
        A::Visual | A::Clear => app.end_visual(true),
        _ => {}
    }
}

/// Does what `action` does in normal mode, `count` times where that means
/// something. Moves and operators are handled before.
fn run(app: &mut App, action: Action, count: Option<usize>) {
    use Action as A;
    let times = count.unwrap_or(1);
    match action {
        A::Open => app.open(),
        A::OpenDefault => app.open_default(),
        A::Diff => git::focus(app, false),
        A::FullDiff => git::focus(app, true),
        A::PickPlace => {
            // Starting at the place you're in, else the first.
            let here = app.places().position(|p| app.is_here(p));
            app.mode = Mode::Sidebar(here.unwrap_or(0));
        }
        // Left in the list and columns, where it isn't a move.
        A::Parent | A::Left => {
            for _ in 0..times {
                app.parent();
            }
        }
        A::Right => {
            // When picking, Enter picks; this only goes into folders.
            let goes_in = app.current().is_some_and(|e| {
                if app.picker {
                    e.is_dir && !e.name.ends_with(".app")
                } else {
                    e.is_dir || archive::kind(&e.name).is_some()
                }
            });
            if goes_in {
                app.open();
            }
        }
        A::Back => {
            for _ in 0..times {
                app.go_back();
            }
        }
        A::Forward => {
            for _ in 0..times {
                app.go_forward();
            }
        }
        A::Home => app.home(),
        A::Storage => app.show_storage(),
        A::Zoxide => jump::open(app),
        A::Filter => app.mode = Mode::Filter,
        A::FindFiles => find::open(app, Scope::Project, Kind::Files),
        A::SearchText => find::open(app, Scope::Project, Kind::Text),
        A::FindHome => find::open(app, Scope::Home, Kind::Files),
        A::CommandLine => app.mode = Mode::Command(Field::new("")),
        A::Settings => settings::open(app),
        A::Clear => {
            if !app.filter.is_empty() {
                app.set_filter(String::new());
            } else {
                app.marks.clear();
            }
        }
        A::ToggleHidden => app.toggle_hidden(),
        A::Sort => app.cycle_sort(),
        A::ReverseSort => app.reverse_sort(),
        A::ToggleGroups => app.toggle_groups(),
        A::TogglePreview => app.preview = !app.preview,
        A::ToggleEnvValues => app.toggle_values(),
        A::ToggleMouse => app.toggle_mouse(),
        A::ToggleSidebar => app.sidebar = !app.sidebar,
        A::ViewIcons | A::ViewList | A::ViewColumns | A::ViewGallery => {
            app.set_view(match action {
                A::ViewIcons => View::Icons,
                A::ViewList => View::List,
                A::ViewColumns => View::Columns,
                _ => View::Gallery,
            });
        }
        A::AlignTop => app.align(Align::Top),
        A::AlignMiddle => app.align(Align::Middle),
        A::AlignBottom => app.align(Align::Bottom),
        A::ScrollDown => app.scroll_by(times as isize),
        A::ScrollUp => app.scroll_by(-(times as isize)),
        A::Reveal => app.show_in_finder(),
        // Bound after another operator's keys, they act like `yy`.
        A::Copy | A::Cut | A::CopySelection | A::CutSelection => {
            let paths = lines(app, count);
            app.set_clip(paths, matches!(action, A::Cut | A::CutSelection));
        }
        A::CopyPath | A::CopyName => {
            let paths = lines(app, count);
            app.copy_text(&paths, action == A::CopyName);
        }
        A::Paste => app.paste(),
        A::Trash => {
            let paths = lines(app, count);
            app.ask_trash(paths);
        }
        A::EmptyTrash => app.ask_empty(),
        A::PutBack => {
            let paths = lines(app, count);
            app.put_back(paths);
        }
        A::Rename => app.start_rename(RenameAt::Extension),
        A::RenameStart => app.start_rename(RenameAt::Start),
        A::RenameEnd => app.start_rename(RenameAt::End),
        A::ReplaceName => app.start_rename(RenameAt::NewStem),
        A::ReplaceAll => app.start_rename(RenameAt::NewName),
        A::NewFolder => app.new_folder(),
        A::Tags => {
            let paths = app.targets();
            tags::open(app, paths);
        }
        A::Extract => app.extract_prompt(),
        A::Compress => app.compress_prompt(),
        A::CopyTo => send::open(app),
        A::RenameMany => {
            // With nothing marked, every item shown.
            let paths = if app.marks.is_empty() {
                app.span(0, usize::MAX)
            } else {
                app.targets()
            };
            app.start_bulk_rename(paths);
        }
        A::Tasks => app.tasks.open(),
        A::Actions => actions::pick(app),
        A::Script(_) => {
            if let Some(file) = app.keymap.script(action).map(String::from) {
                actions::run_keyed(app, &file);
            }
        }
        A::Undo => app.undo(false),
        A::Redo => app.undo(true),
        A::Mark => {
            for _ in 0..times {
                app.toggle_mark();
            }
        }
        A::Visual => app.start_visual(),
        A::QuickLook if app.current().is_some() => app.mode = Mode::QuickLook,
        A::Help => app.mode = Mode::Help,
        A::NewTab => tabs::open(app, app.cwd.clone()),
        A::NextTab => tabs::next(app, count),
        A::PreviousTab => tabs::prev(app, count),
        A::CloseTab => tabs::close_current(app),
        A::Quit => app.quit = true,
        A::QuitStayPut => {
            app.stay_put = true;
            app.quit = true;
        }
        // Moves that can't move here, `f` before its letter, and `o`
        // outside visual mode.
        _ => {}
    }
}

/// Runs a `:` command.
fn ex(app: &mut App, line: &str) {
    let (cmd, arg) = line
        .split_once(' ')
        .map_or((line, ""), |(cmd, arg)| (cmd, arg.trim()));
    if let Ok(n) = cmd.parse::<usize>() {
        app.select(n.saturating_sub(1));
        return;
    }
    match cmd {
        "" => {}
        "q" | "q!" | "quit" | "wq" | "x" => tabs::close_current(app),
        "qa" | "qa!" | "qall" | "wqa" | "xa" => app.quit = true,
        "cd" => app.cd(arg),
        "z" => jump::z(app, arg),
        "h" | "help" => app.mode = Mode::Help,
        "set" | "settings" => settings::open(app),
        "df" | "disk" | "storage" => app.show_storage(),
        "fix" | "feedback" => feedback::open(app, arg),
        _ => app.fail(format!("Unknown command: {line}")),
    }
}

fn command_line(app: &mut App, k: KeyEvent) {
    let Mode::Command(field) = &mut app.mode else {
        return;
    };
    match k.code {
        KeyCode::Esc => app.mode = Mode::Normal,
        KeyCode::Enter => {
            let line = field.value().trim().to_string();
            app.mode = Mode::Normal;
            ex(app, &line);
        }
        // Backspace on nothing typed closes the line.
        KeyCode::Backspace if field.is_empty() => app.mode = Mode::Normal,
        _ => {
            field.key(k);
        }
    }
}

fn filter(app: &mut App, k: KeyEvent) {
    match k.code {
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            app.set_filter(String::new());
        }
        KeyCode::Enter => {
            app.mode = Mode::Normal;
            if app.filter.is_empty() {
                return;
            }
            // Like a search field: Enter on a single match opens it.
            if app.visible.len() == 1 {
                app.open();
            }
        }
        KeyCode::Up => app.move_by(-1),
        KeyCode::Down => app.move_by(1),
        // Backspace on nothing typed leaves the filter.
        KeyCode::Backspace if app.filter.is_empty() => app.mode = Mode::Normal,
        _ => {
            let was = app.filter.value().to_string();
            if app.filter.key(k) == field::Outcome::Edited {
                app.narrow(&was);
            }
        }
    }
}

fn rename(app: &mut App, k: KeyEvent) {
    match k.code {
        KeyCode::Enter => {
            app.commit_rename();
            return;
        }
        KeyCode::Esc => {
            app.mode = Mode::Normal;
            return;
        }
        // A slash would make a path, not a name.
        KeyCode::Char('/') if k.modifiers.is_empty() => return,
        _ => {}
    }
    let Mode::Rename(r) = &mut app.mode else {
        return;
    };
    r.field.key(k);
}

fn quick_look(app: &mut App, k: KeyEvent) {
    match k.code {
        KeyCode::Char(' ') | KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
        KeyCode::Up | KeyCode::Left | KeyCode::Char('k') | KeyCode::Char('h') => app.move_by(-1),
        KeyCode::Down | KeyCode::Right | KeyCode::Char('j') | KeyCode::Char('l') => app.move_by(1),
        KeyCode::Enter => {
            app.mode = Mode::Normal;
            app.open();
        }
        _ => {}
    }
}

/// Keys in the sidebar, after `gs`.
fn sidebar(app: &mut App, k: KeyEvent) {
    let Mode::Sidebar(at) = app.mode else {
        return;
    };
    let last = app.places().count().saturating_sub(1);
    match k.code {
        KeyCode::Down | KeyCode::Char('j') => app.mode = Mode::Sidebar((at + 1).min(last)),
        KeyCode::Up | KeyCode::Char('k') => app.mode = Mode::Sidebar(at.saturating_sub(1)),
        KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
            app.mode = Mode::Normal;
            let place = app.places().nth(at).cloned();
            if let Some(place) = place {
                app.visit(&place);
            }
        }
        KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => app.mode = Mode::Normal,
        _ => {}
    }
}

fn mouse(app: &mut App, clicks: &mut Clicks, m: MouseEvent) -> bool {
    // With capture off the terminal sends none, but a sequence can still be
    // typed or pasted in.
    if !app.mouse {
        return false;
    }
    if let Mode::Table(t) = &mut app.mode {
        return t.mouse(m);
    }
    if let Mode::Db(x) = &mut app.mode {
        return x.mouse(m);
    }
    if matches!(app.mode, Mode::Find) {
        return find::mouse(app, m);
    }
    if matches!(app.mode, Mode::Jump(_)) {
        return jump::mouse(app, m);
    }
    if matches!(app.mode, Mode::Settings(_)) {
        return settings::mouse(app, m);
    }
    if matches!(app.mode, Mode::Tags(_)) {
        return tags::mouse(app, m);
    }
    if app.tasks.is_open() {
        return tasks::mouse(app, m);
    }
    let pos = Position::new(m.column, m.row);
    let hit = app
        .hits
        .iter()
        .rev()
        .find(|(rect, _)| rect.contains(pos))
        .map(|(_, hit)| hit.clone());
    if matches!(app.mode, Mode::Menu(_)) {
        return menu::mouse(app, m, hit);
    }
    match m.kind {
        // A folder in a new tab, like a link in a browser.
        MouseEventKind::Down(MouseButton::Middle) if matches!(app.mode, Mode::Normal) => {
            let dir = match hit {
                Some(Hit::Item(i)) => app
                    .entry(i)
                    .filter(|e| e.is_dir && !e.name.ends_with(".app"))
                    .map(|e| e.path.clone()),
                Some(Hit::Go(path)) => Some(path),
                Some(Hit::Reveal(path)) if path.is_dir() => Some(path),
                _ => None,
            };
            match dir {
                Some(dir) => {
                    tabs::open(app, dir);
                    true
                }
                None => false,
            }
        }
        MouseEventKind::Down(button @ (MouseButton::Left | MouseButton::Right)) => {
            app.status = None;
            app.keys = Pending::default();
            match hit {
                // A key hint does what its key does, in whatever mode drew it.
                Some(Hit::Key(code)) => {
                    key(app, KeyEvent::new(code, KeyModifiers::NONE));
                    return true;
                }
                Some(Hit::Act(action)) => {
                    run(app, action, None);
                    return true;
                }
                _ => {}
            }
            match app.mode {
                Mode::Help => {
                    close_help(app);
                    return true;
                }
                Mode::Confirm(_) | Mode::Extract(_) | Mode::Compress(_) => {
                    app.mode = Mode::Normal;
                    return true;
                }
                // A stray click mustn't lose what was typed.
                Mode::Feedback(_) => return false,
                // A click outside the picker closes it.
                Mode::Send(_) if !matches!(hit, Some(Hit::Send(_))) => {
                    app.mode = Mode::Normal;
                    return true;
                }
                Mode::Rename(_) => app.commit_rename(),
                Mode::Filter | Mode::Command(_) => app.mode = Mode::Normal,
                Mode::Visual(_) => app.end_visual(true),
                Mode::Diff { .. } | Mode::Sidebar(_) => app.mode = Mode::Normal,
                _ => {}
            }
            let Some(hit) = hit else { return true };
            if button == MouseButton::Right {
                clicks.last = None;
                match hit {
                    Hit::Item(i) => menu::open(app, Some(i), pos),
                    Hit::Background => menu::open(app, None, pos),
                    _ => {}
                }
                return true;
            }
            // Shift or Ctrl marks without opening anything.
            if m.modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL)
            {
                clicks.last = None;
                if let Hit::Item(i) = hit {
                    app.pick(i);
                    toggle_mark_here(app);
                }
                return true;
            }
            let now = Instant::now();
            let double = clicks
                .last
                .as_ref()
                .is_some_and(|(at, prev)| *prev == hit && now - *at < DOUBLE_CLICK);
            clicks.last = (!double).then(|| (now, hit.clone()));
            click(app, hit, double);
            true
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            let up = m.kind == MouseEventKind::ScrollUp;
            if matches!(app.mode, Mode::Help) {
                app.help_top = app.help_top.saturating_add_signed(if up { -3 } else { 3 });
                return true;
            }
            if matches!(app.mode, Mode::Send(_)) {
                send::wheel(app, up);
                return true;
            }
            // Nothing behind a prompt or a menu moves.
            if matches!(
                app.mode,
                Mode::Confirm(_)
                    | Mode::Rename(_)
                    | Mode::Extract(_)
                    | Mode::Compress(_)
                    | Mode::Feedback(_)
            ) {
                return false;
            }
            if matches!(app.mode, Mode::Diff { .. }) || hit == Some(Hit::Diff) {
                app.git.view.scroll(if up { -3 } else { 3 });
                return true;
            }
            if hit == Some(Hit::Text) {
                app.scroll_text(if up { -3 } else { 3 });
                return true;
            }
            if app.on_storage {
                storage::wheel(app, up);
                return true;
            }
            let quick_look = matches!(app.mode, Mode::QuickLook);
            if !quick_look && matches!(app.view, View::Icons | View::List) {
                app.scroll_by(if up { -1 } else { 1 } * if app.view == View::List { 3 } else { 1 });
            } else {
                app.move_by(if up { -1 } else { 1 });
                app.update_visual();
            }
            true
        }
        _ => false,
    }
}

/// Marks or unmarks the selection, which stays put, unlike `m`.
fn toggle_mark_here(app: &mut App) {
    if let Some(path) = app.current().map(|e| e.path.clone())
        && !app.marks.remove(&path)
    {
        app.marks.insert(path);
    }
}

fn click(app: &mut App, hit: Hit, double: bool) {
    match hit {
        Hit::Item(i) => {
            app.pick(i);
            if double {
                if matches!(app.mode, Mode::QuickLook) {
                    app.mode = Mode::Normal;
                }
                app.open();
            }
        }
        Hit::Go(path) => app.go(path),
        Hit::Reveal(path) => {
            app.reveal(&path);
            if double {
                app.open();
            }
        }
        Hit::Back => app.go_back(),
        Hit::Forward => app.go_forward(),
        Hit::View(v) => app.set_view(v),
        Hit::Filter => app.mode = Mode::Filter,
        Hit::Sort(key) => app.sort_by(key),
        // A click puts the keys in the diff; a double click goes full screen.
        Hit::Diff => git::focus(app, double),
        Hit::Tab(i) => tabs::switch(app, i),
        Hit::CloseTab(i) => tabs::close(app, i),
        Hit::Storage(hit) => storage::click(app, hit, double),
        Hit::Tag(name) => tags::show(app, &name),
        Hit::Server(host) => app.connect_to(host, PathBuf::new()),
        Hit::Send(c) => send::click(app, c, double),
        Hit::Text
        | Hit::Key(_)
        | Hit::Act(_)
        | Hit::Setting(..)
        | Hit::Menu(_)
        | Hit::Background
        | Hit::Found(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::entry::{Entry, Sort};
    use crate::fsops::tests::TempDir;
    use crate::places::{Place, PlaceKind};
    use crate::tui::app::Confirm;
    use crate::tui::work::Listing;

    const DIR: &str = "/lsd-input-test";

    /// A browser showing `names` (already in sorted order) in the list view,
    /// four rows to a screen.
    fn app(names: &[&str]) -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        let dir = PathBuf::from(DIR);
        let mut app = App::new(dir.clone(), None, Sort::default(), false, tx);
        let entries = names
            .iter()
            .map(|name| Entry {
                name: name.to_string(),
                path: dir.join(name),
                is_dir: false,
                is_symlink: false,
                size: 0,
                modified: None,
                created: None,
                mode: 0o644,
                hidden_attr: false,
            })
            .collect();
        let sort = Sort::default();
        app.on_dir(
            dir,
            Ok(Listing {
                entries,
                mtime: None,
                sort,
            }),
        );
        app.view = View::List;
        app.page = 4;
        app
    }

    /// Types keys: plain characters, or `<Esc>`, `<CR>`, `<PageDown>`,
    /// `<C-x>`, `<A-Left>`.
    fn press(app: &mut App, keys: &str) {
        let mut rest = keys;
        while let Some(c) = rest.chars().next() {
            let (code, mods, len) = match rest.find('>') {
                Some(end) if c == '<' => {
                    let (code, mods) = match &rest[1..end] {
                        "Esc" => (KeyCode::Esc, KeyModifiers::NONE),
                        "CR" => (KeyCode::Enter, KeyModifiers::NONE),
                        "PageDown" => (KeyCode::PageDown, KeyModifiers::NONE),
                        name => {
                            let (mods, name) = match name.split_once('-') {
                                Some(("C", rest)) => (KeyModifiers::CONTROL, rest),
                                Some(("A", rest)) => (KeyModifiers::ALT, rest),
                                _ => (KeyModifiers::NONE, name),
                            };
                            let code = match name {
                                "Left" => KeyCode::Left,
                                "Right" => KeyCode::Right,
                                "Home" => KeyCode::Home,
                                "End" => KeyCode::End,
                                "Backspace" => KeyCode::Backspace,
                                "Delete" => KeyCode::Delete,
                                c => KeyCode::Char(c.chars().next().unwrap()),
                            };
                            (code, mods)
                        }
                    };
                    (code, mods, end + 1)
                }
                _ => (KeyCode::Char(c), KeyModifiers::NONE, c.len_utf8()),
            };
            key(app, KeyEvent::new(code, mods));
            rest = &rest[len..];
        }
    }

    fn names(paths: &[PathBuf]) -> Vec<&str> {
        paths
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect()
    }

    fn clip(app: &App) -> (Vec<&str>, bool) {
        let clip = app.clip.as_ref().expect("nothing copied or cut");
        (names(&clip.paths), clip.cut)
    }

    const ABC: &[&str] = &["a", "b", "c", "d", "e", "f", "g", "h"];

    #[test]
    fn counts_and_motions() {
        let mut app = app(ABC);
        press(&mut app, "5j");
        assert_eq!(app.sel, 5);
        press(&mut app, "2k");
        assert_eq!(app.sel, 3);
        press(&mut app, "G");
        assert_eq!(app.sel, 7);
        press(&mut app, "gg");
        assert_eq!(app.sel, 0);
        press(&mut app, "3G");
        assert_eq!(app.sel, 2);
        press(&mut app, "10j");
        assert_eq!(app.sel, 7);
        // Half a screen of four rows.
        press(&mut app, "gg<C-d>");
        assert_eq!(app.sel, 2);
        press(&mut app, "<PageDown>");
        assert_eq!(app.sel, 6);
        // H, M and L use the rows on screen: c to f.
        app.scroll = 2;
        press(&mut app, "H");
        assert_eq!(app.sel, 2);
        press(&mut app, "L");
        assert_eq!(app.sel, 5);
        press(&mut app, "2H");
        assert_eq!(app.sel, 3);
    }

    #[test]
    fn operators_take_counts_and_motions() {
        let mut app = app(ABC);
        press(&mut app, "jyy");
        assert_eq!(clip(&app), (vec!["b"], false));
        press(&mut app, "3dd");
        assert_eq!(clip(&app), (vec!["b", "c", "d"], true));
        press(&mut app, "dj");
        assert_eq!(clip(&app), (vec!["b", "c"], true));
        // Counts on both sides multiply: 2 * 2 moves up from f.
        press(&mut app, "4j2y2k");
        assert_eq!(clip(&app), (vec!["b", "c", "d", "e", "f"], false));
        assert_eq!(app.sel, 1, "the selection goes to the top of the range");
        press(&mut app, "yG");
        assert_eq!(clip(&app), (vec!["b", "c", "d", "e", "f", "g", "h"], false));
        press(&mut app, "2x");
        assert_eq!(clip(&app), (vec!["b", "c"], true));
        // Esc drops a half-typed operator, and the next key is a plain move.
        app.clip = None;
        press(&mut app, "d<Esc>j");
        assert!(app.clip.is_none());
        assert_eq!(app.sel, 2);
        // Without a count, yy takes the marked items.
        press(&mut app, "ggmmjmyy");
        assert_eq!(clip(&app), (vec!["a", "b", "d"], false));
    }

    #[test]
    fn yank_path_and_name_go_to_the_clipboard() {
        let mut app = app(ABC);
        press(&mut app, "2yn");
        assert!(app.clip.is_none());
        assert_eq!(app.status.as_ref().unwrap().text, "Copied 2 names");
        // OSC 52, after the OSC 7 that told the terminal the folder.
        assert!(app.osc.windows(5).any(|w| w == b"\x1b]52;"));
        press(&mut app, "yp");
        assert_eq!(app.status.as_ref().unwrap().text, "Copied path");
    }

    #[test]
    fn visual_mode_selects_a_range() {
        let mut app = app(ABC);
        press(&mut app, "jvjj");
        assert!(matches!(app.mode, Mode::Visual(_)));
        assert_eq!(app.marks.len(), 3);
        // o jumps to the other end; the range stays the same.
        press(&mut app, "o");
        assert_eq!(app.sel, 1);
        press(&mut app, "k");
        assert_eq!(app.marks.len(), 4);
        press(&mut app, "d");
        assert_eq!(clip(&app), (vec!["a", "b", "c", "d"], true));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.marks.is_empty());
        // Esc cancels and puts the marks from before back.
        press(&mut app, "Gm");
        press(&mut app, "ggVjj<Esc>");
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.marks.len(), 1);
        assert!(app.marks.contains(Path::new(DIR).join("h").as_path()));
    }

    #[test]
    fn find_and_repeat() {
        let mut app = app(&["alpha", "beta", "Bravo", "charlie", "delta"]);
        press(&mut app, "fb");
        assert_eq!(app.sel, 1);
        press(&mut app, ";");
        assert_eq!(app.sel, 2, "letters match either case");
        press(&mut app, ",");
        assert_eq!(app.sel, 1);
        press(&mut app, "ggfd");
        assert_eq!(app.sel, 4);
        press(&mut app, "gg,");
        assert_eq!(app.sel, 4, "searching back wraps around");
        // n and N repeat the last filter after it was cleared.
        app.set_filter("ta".into());
        app.set_filter(String::new());
        press(&mut app, "ggn");
        assert_eq!(app.sel, 1);
        press(&mut app, "n");
        assert_eq!(app.sel, 4);
        press(&mut app, "N");
        assert_eq!(app.sel, 1);
    }

    #[test]
    fn sidebar_keys() {
        let mut app = app(&["a"]);
        let place = |name: &str| Place {
            name: name.into(),
            path: PathBuf::from("/").join(name),
            kind: PlaceKind::Home,
        };
        app.favorites = vec![place("one"), place("two")];
        app.recent.clear();
        app.locations = vec![place("three")];
        // Favorites, then Recent with /four, then Locations.
        app.go(PathBuf::from("/four"));
        press(&mut app, "gsjjj<CR>");
        assert_eq!(app.cwd, Path::new("/three"), "stops at the last place");
        assert!(matches!(app.mode, Mode::Normal));
        press(&mut app, "gsk<Esc>");
        assert_eq!(app.cwd, Path::new("/three"), "Esc leaves without going");
        press(&mut app, "gskl");
        assert_eq!(app.cwd, Path::new("/four"), "starts at the place you're in");
        press(&mut app, "gsk<CR>");
        assert_eq!(app.cwd, Path::new("/two"));
        let recent: Vec<_> = app.recent.iter().map(|p| p.path.as_path()).collect();
        assert_eq!(
            recent,
            [Path::new("/four")],
            "places are not recent folders"
        );
    }

    /// What the field being typed in holds, and where its cursor is.
    fn typed_field(app: &App) -> (String, usize) {
        match &app.mode {
            Mode::Filter => (app.filter.value().to_string(), app.filter.at()),
            Mode::Rename(r) => (r.field.value().to_string(), r.field.at()),
            _ => panic!("not typing in a field"),
        }
    }

    #[test]
    fn option_arrows_cross_a_word_and_type_nothing() {
        // Terminal.app, iTerm2 and Ghostty, with Option as Meta, send
        // Option-Left as ESC b, which crossterm reports as Alt-b. A terminal
        // speaking the kitty protocol sends Left with Alt. Both cross a word.
        let mut app = app(&["notes one.txt"]);
        press(&mut app, "r");
        assert_eq!(typed_field(&app), ("notes one.txt".into(), 9));
        press(&mut app, "<A-b>");
        assert_eq!(typed_field(&app), ("notes one.txt".into(), 6));
        press(&mut app, "<A-Left>");
        assert_eq!(typed_field(&app), ("notes one.txt".into(), 0));
        press(&mut app, "<C-Right>");
        assert_eq!(typed_field(&app), ("notes one.txt".into(), 5));
        press(&mut app, "<A-Right>");
        assert_eq!(typed_field(&app), ("notes one.txt".into(), 9));
        press(&mut app, "<A-Backspace>");
        assert_eq!(typed_field(&app), ("notes .txt".into(), 6));

        // The same in the filter, which could only append before.
        press(&mut app, "<Esc>/ab");
        assert_eq!(typed_field(&app), ("ab".into(), 2));
        press(&mut app, "<A-Left><C-Left>");
        assert_eq!(typed_field(&app), ("ab".into(), 0));
        press(&mut app, "<A-Right><A-f>");
        assert_eq!(typed_field(&app), ("ab".into(), 2));
        press(&mut app, "x");
        assert_eq!(typed_field(&app), ("abx".into(), 3));
    }

    #[test]
    fn rename_variants() {
        let mut app = app(&["notes.txt"]);
        let field = |app: &App| match &app.mode {
            Mode::Rename(r) => (r.field.value().to_string(), r.field.at()),
            _ => panic!("not renaming"),
        };
        for (keys, text, cursor) in [
            ("r", "notes.txt", 5),
            ("I", "notes.txt", 0),
            ("A", "notes.txt", 9),
            ("cw", ".txt", 0),
            ("cc", "", 0),
        ] {
            press(&mut app, keys);
            assert_eq!(field(&app), (text.to_string(), cursor), "{keys}");
            press(&mut app, "<Esc>");
        }
        press(&mut app, "A<C-w>");
        assert_eq!(field(&app), ("notes.".to_string(), 6));
    }

    #[test]
    fn colon_commands() {
        let mut app = app(ABC);
        press(&mut app, ":5<CR>");
        assert_eq!(app.sel, 4);
        press(&mut app, ":nope<CR>");
        assert!(app.status.as_ref().unwrap().error);
        assert!(!app.quit);
        press(&mut app, ":q<CR>");
        assert!(app.quit);
    }

    #[test]
    fn q_and_shift_q_quit() {
        let mut quit = app(ABC);
        press(&mut quit, "q");
        assert!(quit.quit && !quit.stay_put);
        let mut stay = app(ABC);
        press(&mut stay, "Q");
        assert!(stay.quit && stay.stay_put, "the shell stays where it was");
    }

    #[test]
    fn picker_picks_the_file_or_the_marked_ones() {
        let mut one = app(ABC);
        one.picker = true;
        press(&mut one, "j<CR>");
        assert!(one.quit);
        assert_eq!(one.picked, [Path::new(DIR).join(ABC[1])]);

        let mut marked = app(ABC);
        marked.picker = true;
        press(&mut marked, "mmk<CR>");
        assert_eq!(
            marked.picked,
            [Path::new(DIR).join(ABC[0]), Path::new(DIR).join(ABC[1])]
        );

        let mut cancel = app(ABC);
        cancel.picker = true;
        press(&mut cancel, "q");
        assert!(cancel.quit && cancel.picked.is_empty());
    }

    #[test]
    fn grid_moves_by_rows() {
        let mut app = app(ABC);
        app.view = View::Icons;
        app.grid_cols = 3;
        app.page = 6;
        press(&mut app, "2j");
        assert_eq!(app.sel, 6);
        press(&mut app, "l$");
        assert_eq!(app.sel, 7, "the last row is short");
        press(&mut app, "0k");
        assert_eq!(app.sel, 3);
    }

    #[test]
    fn groups_keep_the_selection_and_rows() {
        let mut app = app(&["a.md", "b.png", "c.md", "d.png", "e.png"]);
        app.view = View::Icons;
        app.grid_cols = 2;
        app.page = 6;
        let name = |app: &App| app.current().unwrap().name.clone();
        app.select(2);
        press(&mut app, "zu");
        assert_eq!(app.status.as_ref().unwrap().text, "Grouped by Kind");
        // Documents: a.md c.md, then Images: b.png d.png / e.png.
        assert_eq!(name(&app), "c.md");
        assert_eq!(app.sel, 1);
        press(&mut app, "j");
        assert_eq!(name(&app), "d.png", "past the header, same column");
        press(&mut app, "j");
        assert_eq!(name(&app), "e.png", "into the short row");
        press(&mut app, "kk");
        assert_eq!(name(&app), "a.md");
        press(&mut app, "$");
        assert_eq!(name(&app), "c.md", "rows end with their group");
        // Half of three rows on screen: two rows, one of them a header.
        press(&mut app, "<C-d>");
        assert_eq!(name(&app), "d.png");
        press(&mut app, "k");

        // The list goes item by item across headers.
        press(&mut app, "zl");
        press(&mut app, "j");
        assert_eq!(name(&app), "b.png");

        // Narrowing the filter drops the emptied group.
        app.set_filter("png".into());
        assert_eq!(app.groups.len(), 1);
        assert_eq!((app.groups[0].start, app.groups[0].len), (0, 3));

        // Off again, the order is the sort's and the selection stays.
        app.set_filter(String::new());
        press(&mut app, "zu");
        assert!(app.groups.is_empty());
        assert_eq!((name(&app), app.sel), ("b.png".into(), 1));
    }

    #[test]
    fn ctrl_w_deletes_a_word() {
        let start = |s: &str| {
            crate::tui::field::left_word(&s.chars().collect::<Vec<_>>(), s.chars().count())
        };
        assert_eq!(start("my notes"), 3);
        assert_eq!(start("my notes  "), 3);
        assert_eq!(start("report-2026"), 7);
        // Punctuation is crossed with the word it follows, as in a text field
        // everywhere else.
        assert_eq!(start("a.."), 0);
        assert_eq!(start(""), 0);
    }

    /// One mouse event over a single clickable region, or over nothing.
    fn mouse_on(app: &mut App, kind: MouseEventKind, mods: KeyModifiers, hit: Option<Hit>) {
        app.hits = hit
            .map(|h| (ratatui::layout::Rect::new(0, 0, 10, 1), h))
            .into_iter()
            .collect();
        let m = MouseEvent {
            kind,
            column: 1,
            row: 0,
            modifiers: mods,
        };
        mouse(app, &mut Clicks::default(), m);
    }

    const LEFT: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
    const NONE: KeyModifiers = KeyModifiers::NONE;

    #[test]
    fn zm_turns_the_mouse_off_and_on() {
        let mut app = app(ABC);
        press(&mut app, "zm");
        assert!(!app.mouse);
        assert_eq!(app.status.as_ref().unwrap().text, "Mouse off");
        mouse_on(&mut app, LEFT, NONE, Some(Hit::Item(3)));
        assert_eq!(app.sel, 0, "clicks are ignored while off");
        press(&mut app, "zm");
        assert_eq!(app.status.as_ref().unwrap().text, "Mouse on");
        mouse_on(&mut app, LEFT, NONE, Some(Hit::Item(3)));
        assert_eq!(app.sel, 3);
    }

    #[test]
    fn wheel_scrolls_what_is_under_it() {
        let mut app = app(ABC);
        let a = Path::new(DIR).join("a");
        for _ in 0..2 {
            mouse_on(&mut app, MouseEventKind::ScrollDown, NONE, Some(Hit::Text));
        }
        mouse_on(&mut app, MouseEventKind::ScrollUp, NONE, Some(Hit::Text));
        assert_eq!(app.text_top(&a), 3);
        assert_eq!((app.sel, app.scroll), (0, 0), "the files stay put");
        // Back on a file after the preview showed another, it starts at the top.
        app.previewing(&Path::new(DIR).join("b"));
        app.previewing(&a);
        assert_eq!(app.text_top(&a), 0);
        mouse_on(&mut app, MouseEventKind::ScrollDown, NONE, None);
        assert_eq!(app.scroll, 3, "elsewhere the list scrolls");
    }

    #[test]
    fn shift_and_ctrl_clicks_mark() {
        let mut app = app(ABC);
        mouse_on(&mut app, LEFT, KeyModifiers::SHIFT, Some(Hit::Item(2)));
        mouse_on(&mut app, LEFT, KeyModifiers::CONTROL, Some(Hit::Item(4)));
        assert_eq!(names(&app.targets()), ["c", "e"]);
        assert_eq!(app.sel, 4, "the selection stays on the clicked item");
        mouse_on(&mut app, LEFT, KeyModifiers::SHIFT, Some(Hit::Item(2)));
        assert_eq!(names(&app.targets()), ["e"]);
    }

    fn entries(app: &App) -> Vec<menu::Action> {
        match &app.mode {
            Mode::Menu(m) => m
                .lines
                .iter()
                .filter_map(|line| match line {
                    menu::Line::Entry(a) => Some(*a),
                    _ => None,
                })
                .collect(),
            _ => panic!("no menu"),
        }
    }

    /// The line `action` is on in the open menu.
    fn line_of(app: &App, action: menu::Action) -> usize {
        match &app.mode {
            Mode::Menu(m) => m
                .lines
                .iter()
                .position(|l| *l == menu::Line::Entry(action))
                .expect("the entry"),
            _ => panic!("no menu"),
        }
    }

    const RIGHT: MouseEventKind = MouseEventKind::Down(MouseButton::Right);

    #[test]
    fn right_click_menu() {
        use menu::Action;
        let mut app = app(ABC);
        // On a marked item the menu acts on every marked item.
        press(&mut app, "mm");
        mouse_on(&mut app, RIGHT, NONE, Some(Hit::Item(1)));
        assert_eq!(app.sel, 1);
        assert_eq!(entries(&app)[0], Action::Open);
        assert!(entries(&app).contains(&Action::RenameMany));
        assert!(!entries(&app).contains(&Action::Paste), "nothing to paste");
        // j skips the line between the groups.
        press(&mut app, "jjjjj<CR>");
        assert_eq!(clip(&app), (vec!["a", "b"], true), "the fifth entry is Cut");
        // On an unmarked item, only on that one.
        press(&mut app, "m");
        mouse_on(&mut app, RIGHT, NONE, Some(Hit::Item(5)));
        assert!(app.marks.is_empty());
        assert!(entries(&app).contains(&Action::Paste));
        assert!(!entries(&app).contains(&Action::RenameMany));
        // A left click outside closes it without doing anything.
        mouse_on(&mut app, LEFT, NONE, Some(Hit::Item(0)));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.sel, 5);
        // Empty space gets the folder's entries.
        mouse_on(&mut app, RIGHT, NONE, Some(Hit::Background));
        let folder = entries(&app);
        assert!(folder.contains(&Action::Hidden) && !folder.contains(&Action::Open));
        let at = line_of(&app, Action::Hidden);
        mouse_on(&mut app, LEFT, NONE, Some(Hit::Menu(at)));
        assert!(app.hidden);
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn the_menu_stays_open_until_something_is_chosen() {
        use menu::Action;
        let mut app = app(ABC);
        let up = MouseEventKind::Up(MouseButton::Right);
        let drag = MouseEventKind::Drag(MouseButton::Right);
        mouse_on(&mut app, RIGHT, NONE, Some(Hit::Item(2)));
        let Mode::Menu(menu) = &mut app.mode else {
            panic!("no menu")
        };
        // It opens with a corner under the pointer.
        menu.rect = ratatui::layout::Rect::new(1, 0, 20, 10);
        // Letting go where it opened, or clicking its edge, keeps it open.
        mouse_on(&mut app, up, NONE, None);
        mouse_on(&mut app, LEFT, NONE, None);
        mouse_on(&mut app, RIGHT, NONE, None);
        assert!(matches!(app.mode, Mode::Menu(_)));
        // Letting go on an entry without moving there keeps it open too.
        let copy = line_of(&app, Action::Copy);
        mouse_on(&mut app, up, NONE, Some(Hit::Menu(copy)));
        assert!(matches!(app.mode, Mode::Menu(_)));
        // Moving there with the button held, then letting go, chooses it.
        mouse_on(&mut app, drag, NONE, Some(Hit::Menu(copy)));
        mouse_on(&mut app, up, NONE, Some(Hit::Menu(copy)));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(clip(&app), (vec!["c"], false));
    }

    #[test]
    fn in_the_trash_d_asks_to_delete_for_good() {
        let mut app = app(ABC);
        app.trash = Some(PathBuf::from(DIR));
        press(&mut app, "D");
        assert!(matches!(app.mode, Mode::Confirm(Confirm::Delete(_))));
        press(&mut app, "n");
        assert!(matches!(app.mode, Mode::Normal));
        // The Trash folder itself goes to the Trash like any other folder.
        app.trash = Some(PathBuf::from(DIR).join("a"));
        press(&mut app, "D");
        assert!(matches!(app.mode, Mode::Confirm(Confirm::Trash(_))));
    }

    #[test]
    fn e_asks_before_emptying_the_trash() {
        let tmp = TempDir::new();
        let trash = tmp.path().join(".Trash");
        std::fs::create_dir(&trash).unwrap();
        let mut app = app(ABC);
        app.trash = Some(trash.clone());
        press(&mut app, "E");
        assert_eq!(
            app.status.as_ref().unwrap().text,
            format!("The {} is empty", crate::fsops::TRASH)
        );

        for name in ["x", "y", ".DS_Store"] {
            std::fs::write(trash.join(name), name).unwrap();
        }
        press(&mut app, "E");
        let Mode::Confirm(Confirm::Empty { items, .. }) = &app.mode else {
            panic!("no confirmation");
        };
        assert_eq!(items.len(), 2, "Finder's .DS_Store isn't counted");
        press(&mut app, "n");
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 3);
    }

    #[test]
    fn key_hints_can_be_clicked() {
        let mut app = app(ABC);
        press(&mut app, "D");
        assert!(matches!(app.mode, Mode::Confirm(_)));
        mouse_on(&mut app, LEFT, NONE, Some(Hit::Key(KeyCode::Char('n'))));
        assert!(matches!(app.mode, Mode::Normal));
        press(&mut app, " ");
        assert!(matches!(app.mode, Mode::QuickLook));
        mouse_on(&mut app, LEFT, NONE, Some(Hit::Key(KeyCode::Esc)));
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[cfg(unix)]
    #[test]
    fn file_keys_do_nothing_on_storage() {
        let mut app = app(&["a", "b", "c"]);
        app.storage = storage::Storage::scanned();
        app.show_storage();
        // Cut, trash and rename would act on the folder behind Storage.
        press(&mut app, "ddDr");
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.clip.is_none());
        press(&mut app, "<Esc>");
        assert!(!app.on_storage, "Esc goes back to the folder");
        assert_eq!(app.cwd, Path::new(DIR));
    }
}
