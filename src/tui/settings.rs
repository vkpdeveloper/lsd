//! The settings screen (`g,`): the config file's settings and every key,
//! changed in place. Each change takes effect at once and is written to the
//! file straight away, touching only its own lines.

use std::path::Path;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Widget};

use super::app::{App, Handoff, Hit, Mode};
use super::extract::tilde;
use super::hints;
use super::keymap::{self, ACTIONS, Action, Key, Keymap};
use super::theme::Theme;
use super::ui::{fill, keys_at, text, text_right};
use crate::config::{self, Loaded, Opt, Prefs};
use crate::{editor, fmt};

/// A row that can be picked: a setting, or an action and its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Opt(Opt),
    Keys(Action),
}

impl Row {
    fn group(self) -> &'static str {
        match self {
            Row::Opt(_) => "General",
            Row::Keys(a) => a.info().group.name(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Row::Opt(o) => o.label(),
            Row::Keys(a) => a.label(),
        }
    }
}

/// The settings, then every action, in the groups of the `?` list.
fn rows() -> Vec<Row> {
    Opt::ALL
        .into_iter()
        .map(Row::Opt)
        .chain(
            ACTIONS
                .iter()
                .filter(|i| i.action.available())
                .map(|i| Row::Keys(i.action)),
        )
        .collect()
}

/// A line of the list: a row, or a group's heading and the gap before it.
enum Line {
    Gap,
    Head(&'static str),
    Row(usize),
}

fn lines(rows: &[Row]) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut group = "";
    for (i, row) in rows.iter().enumerate() {
        if row.group() != group {
            group = row.group();
            if !lines.is_empty() {
                lines.push(Line::Gap);
            }
            lines.push(Line::Head(group));
        }
        lines.push(Line::Row(i));
    }
    lines
}

#[derive(Default)]
pub struct Screen {
    /// The row picked.
    sel: usize,
    /// The key picked in a row of keys.
    chip: usize,
    /// Lines of the list scrolled off the top.
    top: usize,
    /// Lines the list showed last, for paging.
    shown: usize,
    /// Where the panel was drawn, so a click outside closes it.
    rect: Rect,
    recording: Option<Recording>,
    /// What the last change did, or why it couldn't, until the next key.
    note: Option<(String, bool)>,
}

/// New keys for the picked action, as they are pressed.
struct Recording {
    keys: Vec<Key>,
    /// The keys they take the place of, or None to add them.
    replaces: Option<Vec<Key>>,
}

impl Screen {
    /// Picks row `to`, held to the last, and its first key.
    fn pick(&mut self, to: usize) {
        let to = to.min(rows().len() - 1);
        if to != self.sel {
            self.sel = to;
            self.chip = 0;
        }
    }
}

pub fn open(app: &mut App) {
    app.mode = Mode::Settings(Box::default());
}

// Reading the config

/// Puts the config to use as the browser starts. Hidden files, the sort and
/// the icons come through `main`, where the command line can change them.
pub fn configure(app: &mut App, mut loaded: Loaded) {
    let note = loaded.note.take();
    let errors = take(app, loaded);
    for opt in [
        Opt::View,
        Opt::Group,
        Opt::Preview,
        Opt::Sidebar,
        Opt::Mouse,
    ] {
        apply(app, opt);
    }
    report(app, &errors, None);
    // That the old file moved, said once.
    if let Some((text, error)) = note
        && errors.is_empty()
    {
        say(app, text, error);
    }
}

/// After the editor closes on the file: reads it again and puts what
/// changed to use.
pub fn edited(app: &mut App, result: Result<(), String>) {
    if let Err(why) = result {
        return say(app, why, true);
    }
    let path = app.config.path().map(Path::to_path_buf);
    let before = app.prefs;
    let errors = take(app, config::read(path));
    for opt in Opt::ALL {
        if before.get(opt) != app.prefs.get(opt) {
            apply(app, opt);
        }
    }
    report(app, &errors, Some("Reloaded the config"));
}

/// Takes the keys, settings, actions and text of `loaded`. Returns what is
/// wrong in it, by line.
fn take(app: &mut App, loaded: Loaded) -> Vec<(usize, String)> {
    let mut errors = loaded.errors;
    let file = loaded.file.path();
    app.actions.dir = file.and_then(Path::parent).map(|dir| dir.join("actions"));
    app.actions.config = loaded.actions;
    app.actions.refresh();
    // Your actions' keys first, so `[keys]` can change them.
    let mut map = Keymap::default();
    for (n, file, trigger) in &loaded.action_keys {
        match keymap::keys_for(trigger) {
            Ok(keys) => map.bind_script(keys, file, app.actions.name_of(file)),
            Err(why) => errors.push((*n, why)),
        }
    }
    for (n, value) in &loaded.keybinds {
        if let Err(why) = map.apply(value) {
            errors.push((*n, why));
        }
    }
    errors.sort();
    app.keymap = map;
    app.prefs = loaded.prefs;
    app.colors = loaded.colors;
    app.config = loaded.file;
    errors
}

/// The first thing wrong in the file, and how many more there are, or
/// `fine` when nothing is.
fn report(app: &mut App, errors: &[(usize, String)], fine: Option<&str>) {
    match errors {
        [] => {
            if let Some(fine) = fine {
                say(app, fine, false);
            }
        }
        [(n, why), rest @ ..] => {
            let more = match rest.len() {
                0 => String::new(),
                k => format!(" (and {k} more)"),
            };
            say(app, format!("Config line {n}: {why}{more}"), true);
        }
    }
}

/// Says `text` on the settings screen, or in the footer when it's closed.
fn say(app: &mut App, text: impl Into<String>, error: bool) {
    let text = text.into();
    match &mut app.mode {
        Mode::Settings(s) => s.note = Some((text, error)),
        _ if error => app.fail(text),
        _ => app.say(text),
    }
}

/// Makes the browser show `opt` as the settings have it.
fn apply(app: &mut App, opt: Opt) {
    let p = app.prefs;
    match opt {
        Opt::View => app.set_view(p.view),
        Opt::Hidden => {
            if app.hidden != p.hidden {
                app.toggle_hidden();
            }
        }
        Opt::Sort => {
            app.sort.key = p.sort;
            app.resort();
        }
        Opt::Reverse => {
            app.sort.reverse = p.reverse;
            app.resort();
        }
        Opt::FoldersFirst => {
            app.sort.dirs_first = p.folders_first;
            app.resort();
        }
        Opt::Group => app.set_group(p.group),
        Opt::Preview => app.preview = p.preview,
        Opt::Sidebar => app.sidebar = p.sidebar,
        Opt::Mouse => app.mouse = p.mouse,
        Opt::Icons => app.icons = p.icons,
        // The views read this directly from the preferences.
        Opt::ColorRows => {}
        // Read when lsd starts.
        Opt::Usage => {}
    }
}

// Changing it

pub fn key(app: &mut App, k: KeyEvent) {
    let Mode::Settings(s) = &mut app.mode else {
        return;
    };
    s.note = None;
    if s.recording.is_some() {
        return record(app, k);
    }
    let row = rows()[s.sel];
    let half = (s.shown / 2).max(1);
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Char('j') | KeyCode::Down => s.pick(s.sel + 1),
        KeyCode::Char('k') | KeyCode::Up => s.pick(s.sel.saturating_sub(1)),
        KeyCode::Char('d') if ctrl => s.pick(s.sel + half),
        KeyCode::Char('u') if ctrl => s.pick(s.sel.saturating_sub(half)),
        KeyCode::PageDown => s.pick(s.sel + half * 2),
        KeyCode::PageUp => s.pick(s.sel.saturating_sub(half * 2)),
        KeyCode::Char('g') | KeyCode::Home => s.pick(0),
        KeyCode::Char('G') | KeyCode::End => s.pick(usize::MAX),
        KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
        KeyCode::Char('e') => edit(app),
        KeyCode::Char('r') => reset(app, row),
        KeyCode::Char('h') | KeyCode::Left => match row {
            Row::Opt(opt) => change(app, opt, -1),
            Row::Keys(_) => s.chip = s.chip.saturating_sub(1),
        },
        KeyCode::Char('l') | KeyCode::Right => match row {
            Row::Opt(opt) => change(app, opt, 1),
            Row::Keys(a) => {
                let n = app.keymap.triggers(a).count();
                s.chip = (s.chip + 1).min(n.saturating_sub(1));
            }
        },
        KeyCode::Enter | KeyCode::Char(' ') => match row {
            Row::Opt(opt) => change(app, opt, 1),
            // With no key to replace, a new one is added.
            Row::Keys(a) => {
                let replaces = app.keymap.triggers(a).nth(s.chip).map(<[Key]>::to_vec);
                s.recording = Some(Recording {
                    keys: Vec::new(),
                    replaces,
                });
            }
        },
        KeyCode::Char('a') if matches!(row, Row::Keys(_)) => {
            s.recording = Some(Recording {
                keys: Vec::new(),
                replaces: None,
            });
        }
        KeyCode::Char('x') | KeyCode::Delete | KeyCode::Backspace => {
            if let Row::Keys(a) = row {
                remove(app, a);
            }
        }
        _ => {}
    }
}

/// Keys while recording: each is part of the new binding, but Esc, which
/// cancels, and Enter after the first key, which saves. Enter as the first
/// key is recorded, so it can be bound too.
fn record(app: &mut App, k: KeyEvent) {
    let Mode::Settings(s) = &mut app.mode else {
        return;
    };
    let Some(rec) = &mut s.recording else {
        return;
    };
    let key = Key::from(k);
    let plain = key.mods.is_empty();
    match key.code {
        KeyCode::Esc if plain => s.recording = None,
        KeyCode::Enter if plain && !rec.keys.is_empty() => {
            let Row::Keys(action) = rows()[s.sel] else {
                return;
            };
            if let Some(rec) = s.recording.take() {
                bind(app, action, rec);
            }
        }
        // Shift, Ctrl and the like alone, from terminals that report them.
        KeyCode::Modifier(_) => {}
        _ => rec.keys.push(key),
    }
}

/// Binds the recorded keys to `action`, in place of the keys they replace,
/// unless they would break other keys. Keys another action had are taken
/// from it, which is said.
fn bind(app: &mut App, action: Action, rec: Recording) {
    let mut map = app.keymap.clone();
    if let Some(old) = &rec.replaces {
        map.remove(old);
    }
    if let Some(why) = map.clash(&rec.keys, action) {
        return say(app, why, true);
    }
    let shown = keymap::label(&rec.keys);
    let had = map.action(&rec.keys).filter(|&a| a != action);
    map.bind(rec.keys.clone(), action);
    let chip = map.triggers(action).position(|t| t == rec.keys);
    app.keymap = map;
    if let Mode::Settings(s) = &mut app.mode {
        s.chip = chip.unwrap_or(0);
    }
    save_keys(app);
    if let Some(had) = had {
        let had = app.keymap.label(had);
        let text = format!("“{shown}” now does {}, not {had}", action.label());
        say(app, text, false);
    }
}

/// Frees the picked key of `action`.
fn remove(app: &mut App, action: Action) {
    let Mode::Settings(s) = &mut app.mode else {
        return;
    };
    let Some(keys) = app.keymap.triggers(action).nth(s.chip).map(<[Key]>::to_vec) else {
        return;
    };
    app.keymap.remove(&keys);
    let left = app.keymap.triggers(action).count();
    s.chip = s.chip.min(left.saturating_sub(1));
    save_keys(app);
}

/// Puts a row back as it is by default. Default keys another action has
/// now are taken back.
fn reset(app: &mut App, row: Row) {
    let action = match row {
        Row::Opt(opt) => {
            app.prefs.set(opt, Prefs::default().get(opt));
            apply(app, opt);
            app.config.set(opt, None);
            return save(app);
        }
        Row::Keys(action) => action,
    };
    let mut map = app.keymap.clone();
    let mine: Vec<Vec<Key>> = map.triggers(action).map(<[Key]>::to_vec).collect();
    for keys in &mine {
        map.remove(keys);
    }
    let mut taken = None;
    for trigger in action.info().keys {
        let Ok(keys) = keymap::parse(trigger) else {
            continue;
        };
        if let Some(other) = map.action(&keys).filter(|&a| a != action) {
            taken.get_or_insert((keymap::label(&keys), other));
        }
        map.bind(keys, action);
    }
    app.keymap = map;
    if let Mode::Settings(s) = &mut app.mode {
        s.chip = 0;
    }
    save_keys(app);
    if let Some((shown, other)) = taken {
        let other = app.keymap.label(other);
        let text = format!("“{shown}” now does {}, not {other}", action.label());
        say(app, text, false);
    }
}

/// Moves a setting `by` choices, round the end.
fn change(app: &mut App, opt: Opt, by: isize) {
    let n = opt.choices().len() as isize;
    let i = (app.prefs.get(opt) as isize + by).rem_euclid(n);
    app.prefs.set(opt, i as usize);
    apply(app, opt);
    // A setting back at its default leaves the file.
    app.config.set(opt, app.prefs.written(opt));
    save(app);
}

fn save_keys(app: &mut App) {
    let lines = app.keymap.lines();
    app.config.set_keys(&lines);
    save(app);
}

fn save(app: &mut App) {
    if let Err(why) = app.config.save() {
        say(app, why, true);
    }
}

/// Opens the file in the editor, writing it first if it's new, so it starts
/// with how it's written.
fn edit(app: &mut App) {
    let Some(path) = app.config.path().map(Path::to_path_buf) else {
        return say(app, "There’s no home folder to keep the config in", true);
    };
    let Some(editor) = editor::command() else {
        return say(app, "Set $EDITOR to edit the config", true);
    };
    if !path.exists() {
        save(app);
        if !path.exists() {
            return;
        }
    }
    app.handoff = Some(Handoff::Config { editor, path });
}

// The mouse

/// The wheel moves the pick, a click picks a row or a key, a second click
/// on a setting changes it, and a click outside closes the screen.
pub fn mouse(app: &mut App, m: MouseEvent) -> bool {
    let pos = Position::new(m.column, m.row);
    let hit = app
        .hits
        .iter()
        .rev()
        .find(|(rect, _)| rect.contains(pos))
        .map(|(_, hit)| hit.clone());
    let Mode::Settings(s) = &mut app.mode else {
        return false;
    };
    match m.kind {
        MouseEventKind::ScrollDown if s.recording.is_none() => s.pick(s.sel + 3),
        MouseEventKind::ScrollUp if s.recording.is_none() => s.pick(s.sel.saturating_sub(3)),
        MouseEventKind::Down(MouseButton::Left) => match hit {
            Some(Hit::Key(code)) => key(app, KeyEvent::new(code, KeyModifiers::NONE)),
            Some(Hit::Setting(i, chip)) if s.recording.is_none() => {
                let again = s.sel == i;
                s.pick(i);
                if let Some(c) = chip {
                    s.chip = c;
                }
                if again && let Row::Opt(opt) = rows()[i] {
                    change(app, opt, 1);
                }
            }
            // Outside, a click stops recording, else closes the screen.
            _ if s.rect.contains(pos) => {}
            _ if s.recording.is_some() => s.recording = None,
            _ => app.mode = Mode::Normal,
        },
        _ => return false,
    }
    true
}

// Drawing

/// The screen, over the browser, which is dimmed but for the footer.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let Mode::Settings(s) = &mut app.mode else {
        return;
    };
    hints::backdrop(buf, area, th);
    let above = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    let w = above.width.saturating_sub(4).min(76);
    let h = above.height.saturating_sub(2);
    s.rect = Rect::default();
    if w < 30 || h < 8 {
        return;
    }
    let rect = Rect::new(
        above.x + (above.width - w) / 2,
        above.y + (above.height - h) / 2,
        w,
        h,
    );
    s.rect = rect;
    Clear.render(rect, buf);
    fill(buf, rect, hints::surface(th));
    let x = rect.x + 3;
    let inner_w = w - 6;
    text(buf, x, rect.y + 1, "Settings", inner_w, th.dim);
    if let Some(path) = app.config.path() {
        let path = tilde(path);
        if fmt::width(&path) as u16 + 12 <= inner_w {
            text_right(buf, x + inner_w, rect.y + 1, &path, th.faint);
        }
    }

    // A blank line, the heading and a blank line above; a blank line, the
    // line for the row and a blank line below.
    let rows = rows();
    let lines = lines(&rows);
    let room = (h - 6) as usize;
    let at = lines
        .iter()
        .position(|l| matches!(l, Line::Row(i) if *i == s.sel))
        .unwrap_or(0);
    s.top = s.top.min(at);
    if at >= s.top + room {
        s.top = at + 1 - room;
    }
    // A group's first row brings its heading.
    if s.top == at && at > 0 && matches!(lines[at - 1], Line::Head(_)) {
        s.top = at - 1;
    }
    s.top = s.top.min(lines.len().saturating_sub(room));
    s.shown = room;

    let label_w = (inner_w / 2).min(34);
    let value_x = x + label_w;
    let value_w = inner_w - label_w;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    for (line, y) in lines.iter().skip(s.top).zip(rect.y + 3..) {
        if y >= rect.y + 3 + room as u16 {
            break;
        }
        let i = match *line {
            Line::Gap => continue,
            Line::Head(name) => {
                text(buf, x, y, name, inner_w, th.dim);
                continue;
            }
            Line::Row(i) => i,
        };
        let row = rows[i];
        let picked = i == s.sel;
        let row_rect = Rect::new(rect.x + 1, y, w - 2, 1);
        if picked {
            fill(buf, row_rect, th.sel);
        }
        app.hits.push((row_rect, Hit::Setting(i, None)));
        let label = fmt::ellipsize_end(row.label(), label_w.saturating_sub(2) as usize);
        text(buf, x, y, &label, label_w, Style::new());
        let action = match row {
            Row::Opt(opt) => {
                // The value starts a column in, in line with the keys.
                let value = opt.choices()[app.prefs.get(opt)].1;
                if picked {
                    let value = format!("‹ {value} ›");
                    text(buf, value_x - 1, y, &value, value_w + 1, Style::new());
                } else {
                    text(buf, value_x + 1, y, value, value_w, Style::new());
                }
                continue;
            }
            Row::Keys(action) => action,
        };
        // Keys as caps, the picked one in reverse, and keys being recorded
        // in the accent where they will go.
        let rec = s.recording.as_ref().filter(|_| picked);
        let recorded = |rec: &Recording| match rec.keys.as_slice() {
            [] => "…".to_string(),
            keys => keymap::label(keys),
        };
        let rec_style = th.accent.add_modifier(Modifier::REVERSED | Modifier::BOLD);
        let mut chips = Vec::new();
        for (c, t) in app.keymap.triggers(action).enumerate() {
            if let Some(rec) = rec
                && rec.replaces.as_deref() == Some(t)
            {
                chips.push((recorded(rec), rec_style, None));
                continue;
            }
            let style = if picked && rec.is_none() && c == s.chip {
                bold.add_modifier(Modifier::REVERSED)
            } else {
                bold
            };
            chips.push((keymap::label(t), style, Some(c)));
        }
        if let Some(rec) = rec
            && rec.replaces.is_none()
        {
            chips.push((recorded(rec), rec_style, None));
        }
        if chips.is_empty() {
            text(buf, value_x + 1, y, "No key", value_w, th.faint);
        }
        let end = value_x + value_w;
        let mut cx = value_x;
        for (label, style, c) in chips {
            let cw = fmt::width(&label) as u16 + 2;
            if cx + cw > end {
                text(buf, cx.min(end - 1), y, "…", 1, th.dim);
                break;
            }
            text(buf, cx, y, &format!(" {label} "), cw, style);
            if let Some(c) = c {
                app.hits
                    .push((Rect::new(cx, y, cw, 1), Hit::Setting(i, Some(c))));
            }
            cx += cw + 1;
        }
    }

    // Below the list: what was just said, else the line the row is in the
    // file, so the file is easy to write by hand.
    let row = rows[s.sel];
    let (line, style) = match (&s.note, &s.recording, row) {
        (Some((note, error)), _, _) => {
            let style = if *error { th.error } else { Style::new() };
            (note.clone(), style)
        }
        (None, Some(rec), Row::Keys(action)) if rec.keys.is_empty() => {
            (format!("Press the keys for “{}”", action.label()), th.dim)
        }
        (None, Some(rec), Row::Keys(action)) => {
            let name = keymap::name(&rec.keys);
            let line = config::key_line(&name, action.info().name);
            (format!("[keys] {line}"), th.faint)
        }
        (None, _, Row::Keys(action)) => {
            let name = match app.keymap.triggers(action).nth(s.chip) {
                Some(t) => keymap::name(t),
                None => "…".to_string(),
            };
            let line = config::key_line(&name, action.info().name);
            (format!("[keys] {line}"), th.faint)
        }
        (None, _, Row::Opt(opt)) => {
            let value = opt.choices()[app.prefs.get(opt)].0;
            (config::line(opt, value), th.faint)
        }
    };
    let line = fmt::ellipsize_end(&line, inner_w as usize);
    text(buf, x, rect.bottom() - 2, &line, inner_w, style);
}

/// The footer: the keys for the picked row, or for recording.
pub fn footer(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &mut App, th: &Theme) {
    let Mode::Settings(s) = &app.mode else {
        return;
    };
    let esc = Some(KeyCode::Esc);
    let enter = Some(KeyCode::Enter);
    let ch = |c| Some(KeyCode::Char(c));
    let tail = [
        ("r", "Reset", ch('r')),
        ("e", "Edit file", ch('e')),
        ("Esc", "Close", esc),
    ];
    let pairs: Vec<(&str, &str, Option<KeyCode>)> = match (&s.recording, rows()[s.sel]) {
        (Some(rec), _) if rec.keys.is_empty() => vec![("Esc", "Cancel", esc)],
        (Some(_), _) => vec![("Enter", "Save", enter), ("Esc", "Cancel", esc)],
        (None, Row::Opt(_)) => [("j k", "Move", None), ("h l", "Change", None)]
            .into_iter()
            .chain(tail)
            .collect(),
        (None, Row::Keys(action)) => {
            let mut pairs = vec![("j k", "Move", None)];
            if app.keymap.triggers(action).next().is_some() {
                pairs.push(("Enter", "Change", enter));
                pairs.push(("a", "Add", ch('a')));
                pairs.push(("x", "Remove", ch('x')));
            } else {
                pairs.push(("a", "Add", ch('a')));
            }
            pairs.extend(tail);
            pairs
        }
    };
    let labels: Vec<(&str, &str)> = pairs.iter().map(|&(k, l, _)| (k, l)).collect();
    let drawn = keys_at(buf, x, y, w, &labels, th);
    for (rect, (_, _, code)) in drawn.into_iter().zip(pairs) {
        if let Some(code) = code {
            app.hits.push((rect, Hit::Key(code)));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::crossterm::event::Event;

    use super::super::app::View;
    use super::super::input::{self, Clicks};
    use super::*;
    use crate::entry::Sort;

    fn app() -> App {
        let (tx, _rx) = std::sync::mpsc::channel();
        App::new(
            PathBuf::from("/lsd-settings-test"),
            None,
            Sort::default(),
            false,
            tx,
        )
    }

    /// Types keys: plain characters, or `<Esc>`, `<CR>`.
    fn press(app: &mut App, keys: &str) {
        let mut rest = keys;
        while let Some(c) = rest.chars().next() {
            let (code, len) = match rest.find('>') {
                Some(end) if c == '<' => {
                    let code = match &rest[1..end] {
                        "Esc" => KeyCode::Esc,
                        "CR" => KeyCode::Enter,
                        other => panic!("no key {other}"),
                    };
                    (code, end + 1)
                }
                _ => (KeyCode::Char(c), c.len_utf8()),
            };
            let k = KeyEvent::new(code, KeyModifiers::NONE);
            input::handle(app, &mut Clicks::default(), Event::Key(k));
            rest = &rest[len..];
        }
    }

    /// Opens the screen on the row for `row`.
    fn open_at(app: &mut App, row: Row) {
        press(app, "g,");
        let at = rows().iter().position(|&r| r == row).unwrap();
        let Mode::Settings(s) = &mut app.mode else {
            panic!("no settings screen");
        };
        s.pick(at);
    }

    fn note(app: &App) -> Option<&str> {
        match &app.mode {
            Mode::Settings(s) => s.note.as_ref().map(|(n, _)| n.as_str()),
            _ => None,
        }
    }

    fn keys(trigger: &str) -> Vec<Key> {
        keymap::parse(trigger).unwrap()
    }

    #[test]
    fn a_setting_changes_the_browser_and_the_file() {
        let mut app = app();
        open_at(&mut app, Row::Opt(Opt::View));
        press(&mut app, "l");
        assert_eq!((app.prefs.view, app.view), (View::List, View::List));
        assert_eq!(app.config.text(), "view = \"list\"\n");
        // Back at the default, it leaves the file.
        press(&mut app, "h");
        assert_eq!(app.view, View::Icons);
        assert_eq!(app.config.text(), "");
        open_at(&mut app, Row::Opt(Opt::Hidden));
        press(&mut app, " ");
        assert!(app.hidden);
        assert_eq!(app.config.text(), "show-hidden-files = true\n");
    }

    #[test]
    fn changing_row_colors_preserves_the_color_table() {
        let mut app = app();
        let table = "[colors]\nfolder = \"green\" # mine\n";
        configure(&mut app, config::parse(None, table));
        open_at(&mut app, Row::Opt(Opt::ColorRows));
        assert_eq!(app.prefs.color_rows, config::ColorRows::Name);
        press(&mut app, "h");
        let saved = config::parse(None, &app.config.text());
        assert_eq!(saved.prefs.color_rows, config::ColorRows::None);
        press(&mut app, "ll");
        let saved = config::parse(None, &app.config.text());
        assert_eq!(saved.prefs.color_rows, config::ColorRows::Row);
        assert!(app.config.text().contains(table));
        press(&mut app, "r");
        assert_eq!(app.prefs.color_rows, config::ColorRows::Name);
        assert_eq!(app.config.text().trim(), table.trim());
    }

    #[test]
    fn recorded_keys_replace_the_picked_one() {
        let mut app = app();
        open_at(&mut app, Row::Keys(Action::Down));
        // Enter records in place of `j`; `n` is taken from Next match.
        press(&mut app, "<CR>n<CR>");
        assert_eq!(app.keymap.action(&keys("n")), Some(Action::Down));
        assert_eq!(app.keymap.action(&keys("j")), None);
        assert_eq!(note(&app), Some("“n” now does Down, not Next match"));
        assert_eq!(app.config.text(), "[keys]\nj = \"unbind\"\nn = \"down\"\n");
        // The keys the config sets are shown first.
        assert_eq!(app.keymap.first(Action::Down).as_deref(), Some("n"));

        // Enter as the first key is recorded; a second saves.
        press(&mut app, "a<CR><CR>");
        assert_eq!(app.keymap.action(&keys("enter")), Some(Action::Down));
        // Esc cancels.
        press(&mut app, "aq<Esc>");
        assert_eq!(app.keymap.action(&keys("q")), Some(Action::CloseTab));

        // Back on the browser, the keys work.
        press(&mut app, "<Esc>");
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn keys_that_break_others_are_refused() {
        let mut app = app();
        open_at(&mut app, Row::Keys(Action::Up));
        press(&mut app, "ag<CR>");
        assert_eq!(note(&app), Some("“g” starts other keys, like gg"));
        press(&mut app, "agxx<CR>");
        assert_eq!(note(&app), Some("“gx” already does Open in default app"));
        press(&mut app, "a3<CR>");
        assert_eq!(note(&app), Some("3 starts a count. Pick another key"));
        assert!(app.keymap.lines().is_empty());
        assert_eq!(app.config.text(), "");
    }

    #[test]
    fn remove_and_reset() {
        let mut app = app();
        open_at(&mut app, Row::Keys(Action::Trash));
        press(&mut app, "x");
        assert_eq!(app.keymap.action(&keys("D")), None);
        assert_eq!(app.config.text(), "[keys]\nD = \"unbind\"\n");
        press(&mut app, "r");
        assert!(app.keymap.lines().is_empty());
        assert_eq!(app.config.text(), "");
    }

    #[test]
    fn the_config_is_read_with_its_errors() {
        let mut app = app();
        let mut loaded = config::parse(None, "");
        loaded.keybinds = vec![(2, "ctrl+j=down".into()), (3, "j=nothing".into())];
        loaded.errors = vec![(1, "no setting is called “colour”".into())];
        loaded.prefs.view = View::Gallery;
        configure(&mut app, loaded);
        assert_eq!(app.view, View::Gallery);
        assert_eq!(app.keymap.action(&keys("ctrl+j")), Some(Action::Down));
        let status = app.status.as_ref().unwrap();
        assert!(status.error);
        assert_eq!(
            status.text,
            "Config line 1: no setting is called “colour” (and 1 more)"
        );
    }
}
