//! Copy to… (`T`): sends the picked items to a folder on this computer or on
//! a server in `~/.ssh/config`, chosen by browsing rather than typing. It
//! runs as a task, so the bottom line shows its speed and time left.

use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Hit, Mode, describe_items};
use super::extract::tilde;
use super::theme::Theme;
use super::ui::{fill, glyph, keys_at, text};
use super::work::Msg;
use super::{hints, tasks};
use crate::entry::Entry;
use crate::places::Place;
use crate::{fmt, remote};

pub struct Picker {
    paths: Vec<PathBuf>,
    /// 0 is this computer, then the servers in the sidebar's order.
    machine: usize,
    /// The folder shown, or None while connecting.
    dir: Option<PathBuf>,
    sel: usize,
    /// The first folder row shown.
    top: usize,
    error: Option<String>,
}

/// Where a click in the picker lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Click {
    Machine(usize),
    Folder(usize),
    /// The path line: up one folder.
    Up,
}

const HERE: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This computer"
};

/// The host for a machine number, None for this computer.
fn host(servers: &[Place], machine: usize) -> Option<&str> {
    machine
        .checked_sub(1)
        .and_then(|i| servers.get(i))
        .map(|s| s.name.as_str())
}

fn local_home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// `T`: opens the picker where the last items went, or at home.
pub fn open(app: &mut App) {
    let paths = app.targets();
    if paths.is_empty() || app.read_only("send items") {
        return;
    }
    let last = app.sent_to.clone().and_then(|dir| {
        let machine = match remote::host(&dir) {
            None => 0,
            Some(h) => 1 + app.servers.iter().position(|s| s.name == h)?,
        };
        Some((machine, dir))
    });
    let (machine, dir) = last.unwrap_or_else(|| (0, local_home()));
    app.mode = Mode::Send(Picker {
        paths,
        machine,
        dir: Some(dir),
        sel: 0,
        top: 0,
        error: None,
    });
}

fn picker(app: &mut App) -> Option<&mut Picker> {
    match &mut app.mode {
        Mode::Send(p) => Some(p),
        _ => None,
    }
}

fn show(p: &mut Picker, dir: PathBuf) {
    p.dir = Some(dir);
    p.sel = 0;
    p.top = 0;
    p.error = None;
}

/// Switches to a machine, at its login folder.
fn switch(app: &mut App, machine: usize) {
    let host = host(&app.servers, machine).map(str::to_string);
    let Some(p) = picker(app) else { return };
    p.machine = machine;
    let Some(host) = host else {
        return show(p, local_home());
    };
    p.dir = None;
    p.error = None;
    let tx = app.tx.clone();
    std::thread::spawn(move || {
        let home = remote::home(&host);
        let _ = tx.send(Msg::Connected(host, home, true));
    });
}

/// A host the picker waited for is connected: shows its login folder.
/// False when the picker has moved on.
pub fn arrive(app: &mut App, home: PathBuf) -> bool {
    let Mode::Send(p) = &mut app.mode else {
        return false;
    };
    let waiting = p.dir.is_none() && host(&app.servers, p.machine) == remote::host(&home);
    if waiting {
        show(p, home);
    }
    waiting
}

/// Connecting to `host` failed: says so in the picker, if it still waits.
pub fn failed(app: &mut App, name: &str, error: String) -> bool {
    let Mode::Send(p) = &mut app.mode else {
        return false;
    };
    let waiting = p.dir.is_none() && host(&app.servers, p.machine) == Some(name);
    if waiting {
        p.error = Some(error);
    }
    waiting
}

/// Whether the picker shows `dir`.
pub fn showing(app: &App, dir: &Path) -> bool {
    matches!(&app.mode, Mode::Send(p) if p.dir.as_deref() == Some(dir))
}

/// A folder the picker shows could not be listed.
pub fn on_error(app: &mut App, dir: &Path, error: String) {
    if let Some(p) = picker(app)
        && p.dir.as_deref() == Some(dir)
    {
        p.error = Some(error);
    }
}

/// The folders in the folder shown, or None while it loads.
fn folders(app: &mut App) -> Option<Vec<Entry>> {
    let dir = picker(app)?.dir.clone()?;
    let hidden = app.hidden;
    let list = app.dir(&dir)?;
    Some(
        list.entries
            .iter()
            .filter(|e| e.is_dir && !e.name.ends_with(".app"))
            .filter(|e| hidden || !e.name.starts_with('.'))
            .cloned()
            .collect(),
    )
}

fn up(app: &mut App) {
    let Some(p) = picker(app) else { return };
    let Some(dir) = p.dir.clone() else { return };
    let top = match remote::split(&dir) {
        Some((_, at)) => at == Path::new("/"),
        None => dir.parent().is_none(),
    };
    if top {
        return;
    }
    let child = dir.file_name().map(|n| n.to_string_lossy().into_owned());
    show(p, dir.parent().unwrap_or(&dir).to_path_buf());
    // Back on the folder it came out of.
    if let (Some(child), Some(list)) = (child, folders(app))
        && let Some(i) = list.iter().position(|e| e.name == child)
        && let Some(p) = picker(app)
    {
        p.sel = i;
    }
}

fn enter(app: &mut App) {
    let Some(list) = folders(app) else { return };
    let Some(p) = picker(app) else { return };
    if let Some(e) = list.get(p.sel) {
        show(p, e.path.clone());
    }
}

fn send(app: &mut App, cut: bool) {
    let Some(p) = picker(app) else { return };
    let Some(dest) = p.dir.clone() else { return };
    let paths = std::mem::take(&mut p.paths);
    app.mode = Mode::Normal;
    for path in &paths {
        app.marks.remove(path);
    }
    let verb = if cut { "Moving" } else { "Copying" };
    let to = match (dest.file_name(), remote::split(&dest)) {
        (_, Some((host, at))) if at == Path::new("/") => host.to_string(),
        (Some(name), _) => format!("“{}”", name.to_string_lossy()),
        (None, _) => "/".to_string(),
    };
    let title = format!("{verb} {} to {to}", describe_items(&paths));
    app.sent_to = Some(dest.clone());
    app.tasks.start(&app.tx, title, move |report| {
        tasks::paste(&paths, &dest, cut, report)
    });
}

pub fn key(app: &mut App, k: KeyEvent) {
    let machines = app.servers.len() + 1;
    let Some(p) = picker(app) else { return };
    match k.code {
        KeyCode::Esc | KeyCode::Char('q') => app.mode = Mode::Normal,
        KeyCode::Down | KeyCode::Char('j') => p.sel += 1,
        KeyCode::Up | KeyCode::Char('k') => p.sel = p.sel.saturating_sub(1),
        KeyCode::Home | KeyCode::Char('g') => p.sel = 0,
        KeyCode::End | KeyCode::Char('G') => p.sel = usize::MAX,
        KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => enter(app),
        KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h' | '-') => up(app),
        KeyCode::Tab => {
            let next = (p.machine + 1) % machines;
            switch(app, next);
        }
        KeyCode::BackTab => {
            let prev = (p.machine + machines - 1) % machines;
            switch(app, prev);
        }
        KeyCode::Char('~') => {
            let machine = p.machine;
            switch(app, machine);
        }
        KeyCode::Char('c') => send(app, false),
        KeyCode::Char('m') => send(app, true),
        _ => {}
    }
}

pub fn click(app: &mut App, click: Click, double: bool) {
    match click {
        Click::Machine(i) => switch(app, i),
        Click::Up => up(app),
        Click::Folder(i) => {
            if let Some(p) = picker(app) {
                p.sel = i;
            }
            if double {
                enter(app);
            }
        }
    }
}

pub fn wheel(app: &mut App, up: bool) {
    if let Some(p) = picker(app) {
        p.sel = if up {
            p.sel.saturating_sub(1)
        } else {
            p.sel + 1
        };
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    if !matches!(app.mode, Mode::Send(_)) {
        return;
    }
    let list = folders(app);
    let servers = app.servers.clone();
    let icons = app.icons;
    let mut hits = Vec::new();
    let Some(p) = picker(app) else { return };

    let w = area.width.saturating_sub(8).clamp(24, 72).min(area.width);
    let h = area.height.saturating_sub(4).min(22);
    if h < 8 {
        return;
    }
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    hints::backdrop(buf, area, th);
    Clear.render(rect, buf);
    fill(buf, rect, th.chrome);
    let title = format!(" Copy {} to ", describe_items(&p.paths));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(fmt::ellipsize_end(&title, w.saturating_sub(4) as usize))
        .title_style(th.dim)
        .render(rect, buf);
    let inner = rect.inner(Margin::new(2, 1));

    // Machines, as pills, scrolled to keep the chosen one in view.
    let names: Vec<&str> = std::iter::once(HERE)
        .chain(servers.iter().map(|s| s.name.as_str()))
        .collect();
    let width = |name: &str| fmt::width(name) as u16 + 2;
    let mut first = 0;
    while first < p.machine
        && names[first..=p.machine]
            .iter()
            .map(|n| width(n) + 1)
            .sum::<u16>()
            > inner.width
    {
        first += 1;
    }
    let mut x = inner.x;
    for (i, name) in names.iter().enumerate().skip(first) {
        let nw = width(name);
        if x + nw > inner.right() {
            break;
        }
        let style = if i == p.machine {
            th.soft.add_modifier(Modifier::BOLD)
        } else {
            th.dim
        };
        text(buf, x, inner.y, &format!(" {name} "), nw, style);
        hits.push((Rect::new(x, inner.y, nw, 1), Click::Machine(i)));
        x += nw + 1;
    }

    // Where it is.
    let path_y = inner.y + 1;
    if let Some(dir) = &p.dir {
        let shown = match remote::is_remote(dir) {
            true => remote::display(dir),
            false => tilde(dir),
        };
        let shown = fmt::ellipsize_middle(&shown, inner.width as usize);
        let sw = fmt::width(&shown) as u16;
        text(buf, inner.x, path_y, &shown, sw, th.dim);
        hits.push((Rect::new(inner.x, path_y, sw, 1), Click::Up));
    }

    // Its folders.
    let rows = Rect::new(
        inner.x,
        inner.y + 3,
        inner.width,
        inner.height.saturating_sub(3),
    );
    let note = match (&p.error, &p.dir, &list) {
        (Some(err), ..) => Some((fmt::ellipsize_end(err, rows.width as usize), th.error)),
        (None, None, _) => Some(("Connecting…".to_string(), th.faint)),
        (None, Some(_), None) => Some(("Loading…".to_string(), th.faint)),
        (None, Some(_), Some(l)) if l.is_empty() => Some(("No folders".to_string(), th.faint)),
        _ => None,
    };
    if let Some((note, style)) = note {
        text(buf, rows.x, rows.y, &note, rows.width, style);
    }
    let list = list.unwrap_or_default();
    if p.error.is_none() && !list.is_empty() {
        p.sel = p.sel.min(list.len() - 1);
        let n = rows.height as usize;
        if p.sel < p.top {
            p.top = p.sel;
        } else if p.sel >= p.top + n {
            p.top = p.sel + 1 - n;
        }
        p.top = p.top.min(list.len().saturating_sub(n));
        for (i, e) in list.iter().enumerate().skip(p.top).take(n) {
            let y = rows.y + (i - p.top) as u16;
            let row = Rect::new(rect.x + 1, y, rect.width - 2, 1);
            if i == p.sel {
                fill(buf, row, th.sel);
            }
            let line = format!("{} {}", glyph(e, icons), e.name);
            text(
                buf,
                rows.x,
                y,
                &fmt::ellipsize_end(&line, rows.width as usize),
                rows.width,
                Style::new(),
            );
            hits.push((row, Click::Folder(i)));
        }
    }
    app.hits
        .extend(hits.into_iter().map(|(rect, c)| (rect, Hit::Send(c))));
}

/// The bottom line while the picker is open.
pub fn hints(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &mut App, th: &Theme) {
    let mut pairs = vec![
        ("c", "Copy here", KeyCode::Char('c')),
        ("m", "Move here", KeyCode::Char('m')),
    ];
    if !app.servers.is_empty() {
        pairs.push(("Tab", "Machine", KeyCode::Tab));
    }
    pairs.push(("Esc", "Cancel", KeyCode::Esc));
    let labels: Vec<(&str, &str)> = pairs.iter().map(|&(k, l, _)| (k, l)).collect();
    let drawn = keys_at(buf, x, y, w, &labels, th);
    for (rect, (_, _, code)) in drawn.into_iter().zip(pairs) {
        app.hits.push((rect, Hit::Key(code)));
    }
}
