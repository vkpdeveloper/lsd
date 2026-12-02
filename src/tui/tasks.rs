//! Copies, moves and moves to the Trash run as tasks, in the background.
//! While one runs, the footer shows how far it got, how fast it goes and the
//! time left, and `w` lists them, where a running one can be stopped. A task
//! that stops or fails keeps the items it finished, and undo takes those back
//! like any other step.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Widget};

use super::app::{App, Hit, describe_items};
use super::hints;
use super::theme::Theme;
use super::ui::{fill, keys_at, keys_width, text, text_right};
use super::undo::{Action, Note, Step};
use super::work::{Done, Msg};
use crate::df::clutter;
use crate::fsops::{self, Progress, Size, Watch};
use crate::{fmt, remote, rename};

/// Progress goes to the screen at most this often, and only once a task has
/// run this long, so work that is over at once never shows a progress line.
const BEAT: Duration = Duration::from_millis(100);

/// How long a paste measures what it copies before it starts. A tree too big
/// to measure in this time is copied without a percentage.
const MEASURE_FOR: Duration = Duration::from_secs(2);

/// Finished tasks kept in the list.
const KEEP: usize = 5;

/// Columns between the parts of the progress line.
const GAP: u16 = 3;

/// What the progress line takes with a short title and all its parts but
/// the bar. The footer keeps this much for it, shortening its other text.
pub const WIDTH: u16 = 84;

/// The speed is an average over about this long, weighted to the newest, so
/// it follows a change without jumping at every report.
const SMOOTH: Duration = Duration::from_secs(3);

/// The speed and time left show once the work has been moving this long,
/// since the first moments say little about the rest.
const SETTLE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Tasks {
    /// Newest first.
    list: Vec<Task>,
    next: u64,
    /// The list is open (`w`), with this task selected.
    open: Option<usize>,
    /// Where the list was last drawn, so a click outside it closes it.
    rect: Rect,
}

struct Task {
    id: u64,
    /// "Copying 3 items".
    title: String,
    /// None until the first report.
    progress: Option<Progress>,
    pace: Pace,
    cancel: Arc<AtomicBool>,
    /// What it said when it ended, and whether that was an error.
    end: Option<(String, bool)>,
}

/// What a task's thread sends back.
pub enum Event {
    Progress(Progress),
    Done(Done),
}

/// How a job reports: told how far it got, it answers whether to go on.
pub type Report<'a> = &'a mut dyn FnMut(&Progress) -> bool;

impl Tasks {
    /// Runs `job` on its own thread, as the task `title`.
    pub fn start(
        &mut self,
        tx: &Sender<Msg>,
        title: String,
        job: impl FnOnce(Report) -> Done + Send + 'static,
    ) {
        let id = self.next;
        self.next += 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.list.insert(
            0,
            Task {
                id,
                title,
                progress: None,
                pace: Pace::default(),
                cancel: cancel.clone(),
                end: None,
            },
        );
        // The selection stays on the task it was on.
        if let Some(sel) = &mut self.open {
            *sel += 1;
        }
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut sent = Instant::now();
            let mut report = |p: &Progress| {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if sent.elapsed() >= BEAT {
                    sent = Instant::now();
                    let _ = tx.send(Msg::Task(id, Event::Progress(p.clone())));
                }
                true
            };
            let done = job(&mut report);
            let _ = tx.send(Msg::Task(id, Event::Done(done)));
        });
    }

    /// Whether a running task has progress to show.
    pub fn busy(&self) -> bool {
        self.shown().is_some()
    }

    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// `w`: opens the list, on the newest task.
    pub fn open(&mut self) {
        self.open = Some(0);
    }

    /// The task the footer shows: the newest running one that has reported.
    fn shown(&self) -> Option<&Task> {
        self.list
            .iter()
            .find(|t| t.end.is_none() && t.progress.is_some())
    }

    fn selected(&self) -> Option<&Task> {
        self.list.get(self.open?)
    }

    fn finish(&mut self, id: u64, done: &Done) {
        if let Some(task) = self.list.iter_mut().find(|t| t.id == id) {
            task.end = Some((done.text.clone(), done.error));
        }
        let mut finished = 0;
        self.list.retain(|t| {
            finished += usize::from(t.end.is_some());
            t.end.is_none() || finished <= KEEP
        });
        if let Some(sel) = &mut self.open {
            *sel = (*sel).min(self.list.len().saturating_sub(1));
        }
    }
}

pub fn on_event(app: &mut App, id: u64, event: Event) {
    match event {
        Event::Progress(p) => {
            if let Some(task) = app.tasks.list.iter_mut().find(|t| t.id == id) {
                task.pace.see(Instant::now(), count(&p, p.done));
                task.progress = Some(p);
            }
        }
        Event::Done(done) => {
            app.tasks.finish(id, &done);
            app.on_done(done);
        }
    }
}

/// Keys while the list is open.
pub fn key(app: &mut App, k: KeyEvent) {
    let tasks = &mut app.tasks;
    let Some(sel) = tasks.open else { return };
    let last = tasks.list.len().saturating_sub(1);
    match k.code {
        KeyCode::Esc | KeyCode::Char('q' | 'w') => tasks.open = None,
        KeyCode::Down | KeyCode::Char('j') => tasks.open = Some((sel + 1).min(last)),
        KeyCode::Up | KeyCode::Char('k') => tasks.open = Some(sel.saturating_sub(1)),
        KeyCode::Char('x') => {
            // It stops at the next file, or the next chunk of a large one.
            if let Some(task) = tasks.selected()
                && task.end.is_none()
            {
                task.cancel.store(true, Ordering::Relaxed);
            }
        }
        _ => {}
    }
}

/// The mouse while the list is open: the footer's keys work, a click outside
/// the list closes it, and nothing behind it moves.
pub fn mouse(app: &mut App, m: MouseEvent) -> bool {
    if !matches!(m.kind, MouseEventKind::Down(_)) {
        return false;
    }
    let pos = Position::new(m.column, m.row);
    let pressed = app.hits.iter().rev().find_map(|(rect, hit)| match hit {
        Hit::Key(code) if rect.contains(pos) => Some(*code),
        _ => None,
    });
    match pressed {
        Some(code) => key(app, KeyEvent::new(code, KeyModifiers::NONE)),
        None if !app.tasks.rect.contains(pos) => app.tasks.open = None,
        None => {}
    }
    true
}

/// The open list, over everything but the footer, which holds its keys.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    if !app.tasks.is_open() {
        return;
    }
    hints::backdrop(buf, area, th);
    let above = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    panel(buf, above, app, th);
}

/// "Copying 3 items   45%   120 MB of 260 MB   48.0 MB/s   about 2 min left
/// ━━━━╸────   w Tasks", dropping what doesn't fit from the right. The bar
/// goes first and the speed and time left next, so `w` stays in reach.
pub fn progress(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &mut App, th: &Theme) {
    let Some(task) = app.tasks.shown() else {
        return;
    };
    let p = task.progress.clone().unwrap_or_default();
    let pace = [task.pace.speed(&p), task.pace.left(&p)];
    let end = x + w;
    let mut at = text(
        buf,
        x,
        y,
        &fmt::ellipsize_end(&task.title, w as usize),
        w,
        Style::new(),
    );
    const HINT: &[(&str, &str)] = &[("w", "Tasks")];
    let hint_w = keys_width(HINT);
    // `keep`: the room it must leave after it.
    let mut part = |at: &mut u16, s: &str, style: Style, keep: u16| {
        let sw = fmt::width(s) as u16;
        if *at + GAP + sw + keep <= end {
            *at = text(buf, *at + GAP, y, s, sw, style);
        }
    };
    let fraction = fraction(&p);
    if let Some(f) = fraction {
        part(
            &mut at,
            &percent(f),
            Style::new().add_modifier(Modifier::BOLD),
            0,
        );
    }
    if let Some(amount) = amount(&p) {
        part(&mut at, &amount, th.dim, 0);
    }
    for s in pace.iter().flatten() {
        part(&mut at, s, th.dim, GAP + hint_w);
    }
    if let Some(f) = fraction {
        let bar_w = end.saturating_sub(at + GAP * 2 + hint_w).min(24);
        if bar_w >= 6 {
            bar(buf, at + GAP, y, bar_w, f, th);
            at += GAP + bar_w;
        }
    }
    if at + GAP + hint_w <= end
        && let Some(rect) = keys_at(buf, at + GAP, y, hint_w, HINT, th).pop()
    {
        app.hits.push((rect, Hit::Key(KeyCode::Char('w'))));
    }
}

/// The footer while the list is open.
pub fn list_keys(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &mut App, th: &Theme) {
    let tasks = &app.tasks;
    let mut pairs = Vec::new();
    if tasks.list.len() > 1 {
        pairs.push(("j k", "Move", None));
    }
    if tasks.selected().is_some_and(|t| t.end.is_none()) {
        pairs.push(("x", "Stop", Some(KeyCode::Char('x'))));
    }
    pairs.push(("Esc", "Close", Some(KeyCode::Esc)));
    let labels: Vec<(&str, &str)> = pairs.iter().map(|&(k, l, _)| (k, l)).collect();
    let drawn = keys_at(buf, x, y, w, &labels, th);
    for (rect, (_, _, code)) in drawn.into_iter().zip(pairs) {
        if let Some(code) = code {
            app.hits.push((rect, Hit::Key(code)));
        }
    }
}

/// The list, centered in `area` on a surface like the key list's, under a
/// "Tasks" heading: a running task takes three rows (title, time left and
/// percent; bar; file, speed and amount), a finished one the line it ended with.
fn panel(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let tasks = &mut app.tasks;
    let sel = tasks
        .open
        .unwrap_or(0)
        .min(tasks.list.len().saturating_sub(1));
    tasks.open = Some(sel);
    tasks.rect = Rect::default();
    let w = area.width.saturating_sub(8).min(60);
    // A blank row above the heading, one below it and one at the bottom,
    // and a row of the dimmed files above and below the panel.
    let room = area.height.saturating_sub(6);
    if w < 24 || room < 3 {
        return;
    }
    let rows = |t: &Task| if t.end.is_none() { 3 } else { 1 };
    // Tasks are a blank row apart.
    let span = |ts: &[Task]| ts.iter().map(rows).sum::<u16>() + ts.len().saturating_sub(1) as u16;
    let mut first = 0;
    while first < sel && span(&tasks.list[first..=sel]) > room {
        first += 1;
    }
    let mut last = first;
    while last < tasks.list.len() && span(&tasks.list[first..=last]) <= room {
        last += 1;
    }
    let shown = &tasks.list[first..last];
    let h = span(shown).max(1) + 4;
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    tasks.rect = rect;
    Clear.render(rect, buf);
    fill(buf, rect, hints::surface(th));
    text(buf, rect.x + 3, rect.y + 1, "Tasks", w - 6, th.dim);
    let inner = Rect::new(rect.x + 3, rect.y + 3, w - 6, h - 4);
    if shown.is_empty() {
        text(buf, inner.x, inner.y, "No tasks", inner.width, th.faint);
        return;
    }
    let mut y = inner.y;
    for (i, task) in shown.iter().enumerate() {
        let n = rows(task);
        if first + i == sel {
            for row in y..y + n {
                text(buf, rect.x + 1, row, "▎", 1, th.accent);
            }
        }
        draw_task(
            buf,
            Rect {
                y,
                height: n,
                ..inner
            },
            task,
            th,
        );
        y += n + 1;
    }
}

fn draw_task(buf: &mut Buffer, area: Rect, task: &Task, th: &Theme) {
    let (x, y, w) = (area.x, area.y, area.width);
    if let Some((said, error)) = &task.end {
        let style = if *error { th.error } else { th.dim };
        text(buf, x, y, &fmt::ellipsize_end(said, w as usize), w, style);
        return;
    }
    let p = task.progress.clone().unwrap_or_default();
    let fraction = fraction(&p);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let top = if task.cancel.load(Ordering::Relaxed) {
        vec![("Stopping".to_string(), th.dim)]
    } else {
        let left = task.pace.left(&p).map(|s| (s, th.dim));
        let percent = fraction.map(|f| (percent(f), bold));
        let mut top: Vec<_> = left.into_iter().chain(percent).collect();
        // Short of room, the time left says more than the percent the bar shows.
        if top.len() > 1 && !fits(&top, w) {
            top.pop();
        }
        top
    };
    let room = row(buf, x, y, w, &top);
    let title = fmt::ellipsize_end(&task.title, room as usize);
    text(buf, x, y, &title, room, Style::new());
    bar(buf, x, y + 1, w, fraction.unwrap_or(0.0), th);
    let bottom: Vec<_> = [task.pace.speed(&p), amount(&p)]
        .into_iter()
        .flatten()
        .map(|s| (s, th.dim))
        .collect();
    let room = row(buf, x, y + 2, w, &bottom);
    let file = fmt::ellipsize_middle(&p.file, room as usize);
    text(buf, x, y + 2, &file, room, th.dim);
}

/// Draws `parts` GAP apart at the end of the row, and returns the room left
/// for a name before them, GAP short of the first. The first parts are
/// dropped when they would leave less than a short name's room; the last
/// always shows.
fn row(buf: &mut Buffer, x: u16, y: u16, w: u16, parts: &[(String, Style)]) -> u16 {
    let mut parts = parts;
    while parts.len() > 1 && !fits(parts, w) {
        parts = &parts[1..];
    }
    let mut end = x + w;
    for (s, style) in parts.iter().rev() {
        text_right(buf, end, y, s, *style);
        end = end.saturating_sub(fmt::width(s) as u16 + GAP);
    }
    end.saturating_sub(x)
}

/// Whether `parts` leave a short name's room in a row `w` wide.
fn fits(parts: &[(String, Style)], w: u16) -> bool {
    const NAME: u16 = 16;
    let width: u16 = parts.iter().map(|(s, _)| fmt::width(s) as u16 + GAP).sum();
    width + NAME <= w
}

/// A thin bar `w` cells wide with `f` of it in the accent color, to half a cell.
fn bar(buf: &mut Buffer, x: u16, y: u16, w: u16, f: f64, th: &Theme) {
    let halves = (f * f64::from(w) * 2.0).floor() as u16;
    for i in 0..w {
        let (s, style) = match halves.saturating_sub(i * 2) {
            0 => ("─", th.faint),
            1 => ("╸", th.accent),
            _ => ("━", th.accent),
        };
        text(buf, x + i, y, s, 1, style);
    }
}

/// Whether a task is counted by files, because it has no bytes to count
/// (empty files, the Trash). Otherwise it is counted by bytes.
fn by_files(p: &Progress) -> bool {
    p.total.is_some_and(|t| t.bytes == 0)
}

/// `size` in what `p` is counted by.
fn count(p: &Progress, size: Size) -> u64 {
    if by_files(p) { size.files } else { size.bytes }
}

/// How much of the total is done.
fn fraction(p: &Progress) -> Option<f64> {
    let (done, all) = (count(p, p.done), count(p, p.total?));
    (all > 0).then(|| done.min(all) as f64 / all as f64)
}

/// How fast a task goes, worked out from how its progress changes as reports
/// come in, so it works the same for any task that reports.
#[derive(Default)]
struct Pace {
    /// When the last report came, and how much was done by then.
    last: Option<(Instant, u64)>,
    /// When the work started to move.
    since: Option<Instant>,
    /// Exponential moving averages of the speed and of 1, both starting at
    /// zero: their ratio is the average without the pull toward zero that
    /// starting there gives.
    speed: f64,
    weight: f64,
}

impl Pace {
    /// A report came `at`, with `done` done, counted as `count` counts.
    fn see(&mut self, at: Instant, done: u64) {
        let Some((then, before)) = self.last else {
            self.last = Some((at, done));
            return;
        };
        if self.since.is_none() && done == before {
            // Not moving yet, while a paste measures what it copies: that
            // wait isn't part of the speed.
            self.last = Some((at, done));
            return;
        }
        let dt = at.saturating_duration_since(then).as_secs_f64();
        if dt <= 0.0 {
            // Too close to tell; the next report counts this one's work.
            return;
        }
        self.since.get_or_insert(then);
        // Weighted by the time it covers, so reports that come unevenly, or
        // queue up and arrive together, don't throw it.
        let a = 1.0 - (-dt / SMOOTH.as_secs_f64()).exp();
        let speed = done.saturating_sub(before) as f64 / dt;
        self.speed += a * (speed - self.speed);
        self.weight += a * (1.0 - self.weight);
        self.last = Some((at, done));
    }

    /// How much a second, once the work has moved long enough to tell.
    fn per_second(&self) -> Option<f64> {
        let (since, (last, _)) = (self.since?, self.last?);
        let settled = last.saturating_duration_since(since) >= SETTLE && self.weight > 0.0;
        settled.then(|| self.speed / self.weight)
    }

    /// "48.0 MB/s", for a task counted by bytes.
    fn speed(&self, p: &Progress) -> Option<String> {
        let bytes = self.per_second()? as u64;
        (!by_files(p) && bytes > 0).then(|| format!("{}/s", fmt::size(bytes)))
    }

    /// "about 2 min left", when the total is known.
    fn left(&self, p: &Progress) -> Option<String> {
        let rest = count(p, p.total?).saturating_sub(count(p, p.done));
        let secs = rest as f64 / self.per_second()?;
        // A stall gives no useful guess. Rounded up, so it never says
        // nothing is left before the end.
        (secs < 100.0 * 3600.0).then(|| time_left(secs.ceil() as u64))
    }
}

/// "about 3 s left", "about 15 s left", "about 4 min left", "about 1 h 20
/// min left". From 10 s up, seconds go by fives, so the number doesn't tick
/// at every report.
fn time_left(secs: u64) -> String {
    if secs < 55 {
        let secs = if secs < 10 {
            secs.max(1)
        } else {
            (secs + 2) / 5 * 5
        };
        return format!("about {secs} s left");
    }
    let mins = (secs + 30) / 60;
    match (mins / 60, mins % 60) {
        (0, m) => format!("about {m} min left"),
        (h, 0) => format!("about {h} h left"),
        (h, m) => format!("about {h} h {m} min left"),
    }
}

/// Rounded down, so it never says 100% before the end.
fn percent(f: f64) -> String {
    format!("{}%", (f * 100.0).floor())
}

/// "120 MB of 260 MB", "2 of 5", or just "120 MB" when the total is unknown.
fn amount(p: &Progress) -> Option<String> {
    match p.total {
        Some(t) if t.bytes > 0 => Some(format!(
            "{} of {}",
            fmt::size(p.done.bytes.min(t.bytes)),
            fmt::size(t.bytes)
        )),
        Some(t) if t.files > 0 => Some(format!("{} of {}", p.done.files.min(t.files), t.files)),
        _ if p.done.bytes > 0 => Some(fmt::size(p.done.bytes)),
        _ => None,
    }
}

/// "Stopped after copying 2 of 3 items", or "Stopped, nothing copied".
fn stopped_text(done: usize, of: usize, ing: &str, ed: &str) -> String {
    if done == 0 {
        format!("Stopped, nothing {ed}")
    } else {
        format!("Stopped after {ing} {done} of {of} items")
    }
}

/// Copies or moves `paths` into `dest`, one at a time, so what was done
/// before an error or a stop can still be undone.
pub fn paste(paths: &[PathBuf], dest: &Path, cut: bool, report: Report) -> Done {
    let mut watch = Watch::new(report);
    let remote = remote::is_remote(dest) || paths.iter().any(|p| remote::is_remote(p));
    // A move within one volume, or one server, is a rename, which is
    // instant, so only what will be copied is measured.
    let copied: Vec<PathBuf> = paths
        .iter()
        .filter(|p| {
            !cut || if remote {
                !remote::same_machine(p, dest)
            } else {
                fsops::crosses_devices(p, dest)
            }
        })
        .cloned()
        .collect();
    let until = Instant::now() + MEASURE_FOR;
    watch.progress.total = if remote {
        remote::measure(&copied, until, &mut watch)
    } else {
        fsops::measure(&copied, until, &mut watch)
    };
    let mut done = Vec::new();
    let mut failed = None;
    for src in paths {
        if !watch.go_on() {
            break;
        }
        let one = std::slice::from_ref(src);
        let result = match (remote, cut) {
            (false, false) => fsops::copy_into(one, dest, &mut watch),
            (false, true) => fsops::move_into(one, dest, &mut watch),
            (true, false) => remote::copy_into(one, dest, &mut watch),
            (true, true) => remote::move_into(one, dest, &mut watch),
        };
        match result {
            Ok(new) => done.extend(new.into_iter().map(|new| (src.clone(), new))),
            Err(_) if watch.stopped() => break,
            Err(err) => {
                failed = Some(err);
                break;
            }
        }
    }
    let stopped = watch.stopped();
    let finished = done.len();
    let select = done
        .first()
        .and_then(|(_, new)| new.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    // An item moved into the folder it was in stayed put.
    done.retain(|(src, new)| src != new);
    // Undo only knows this machine's files and Trash.
    let journal = (!done.is_empty() && !remote).then(|| {
        let srcs: Vec<_> = done.iter().map(|(src, _)| src.clone()).collect();
        let (kind, action) = if cut {
            let back = done.into_iter().map(|(src, new)| (new, src)).collect();
            ("move", Action::Move(back))
        } else {
            (
                "copy",
                Action::Trash(done.into_iter().map(|(_, new)| new).collect()),
            )
        };
        Note::Did(Step {
            label: format!("{kind} of {}", describe_items(&srcs)),
            action,
        })
    });
    let (ing, ed) = if cut {
        ("moving", "moved")
    } else {
        ("copying", "copied")
    };
    match failed {
        Some(err) => Done {
            text: format!("Could not paste: {}", fsops::describe(&err)),
            error: true,
            select: None,
            journal,
        },
        None => Done {
            text: if stopped {
                stopped_text(finished, paths.len(), ing, ed)
            } else {
                let what = describe_items(paths);
                format!("{} {what}", if cut { "Moved" } else { "Copied" })
            },
            error: false,
            select,
            journal,
        },
    }
}

/// Moves `paths` to the Trash one at a time, so what went before an error or
/// a stop can be put back.
pub fn trash(paths: &[PathBuf], report: Report) -> Done {
    let mut progress = Progress {
        total: Some(Size {
            bytes: 0,
            files: paths.len() as u64,
        }),
        ..Progress::default()
    };
    // (in the Trash, where it was), for undo.
    let mut done = Vec::new();
    let mut failed = None;
    let mut stopped = false;
    for path in paths {
        progress.file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !report(&progress) {
            stopped = true;
            break;
        }
        match fsops::trash(path) {
            Ok(trashed) => done.push((trashed, path.clone())),
            Err(err) => {
                failed = Some(err);
                break;
            }
        }
        progress.done.files += 1;
    }
    let finished = done.len();
    let journal = (!done.is_empty()).then(|| {
        let originals: Vec<_> = done.iter().map(|(_, path)| path.clone()).collect();
        Note::Did(Step {
            label: format!(
                "move to the {} of {}",
                fsops::TRASH,
                describe_items(&originals)
            ),
            action: Action::PutBack(done),
        })
    });
    let (text, error) = match failed {
        Some(err) => (
            format!(
                "Could not move to the {}: {}",
                fsops::TRASH,
                fsops::describe(&err)
            ),
            true,
        ),
        None if stopped => (
            format!(
                "{} to the {}",
                stopped_text(finished, paths.len(), "moving", "moved"),
                fsops::TRASH
            ),
            false,
        ),
        None => (
            format!("Moved {} to the {}", describe_items(paths), fsops::TRASH),
            false,
        ),
    };
    Done {
        text,
        error,
        select: None,
        journal,
    }
}

/// Deletes items on a server for good, one at a time: servers have no Trash.
pub fn delete_remote(paths: &[PathBuf], report: Report) -> Done {
    let mut progress = Progress {
        total: Some(Size {
            bytes: 0,
            files: paths.len() as u64,
        }),
        ..Progress::default()
    };
    let mut deleted = 0;
    let mut failed = None;
    for path in paths {
        progress.file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !report(&progress) {
            break;
        }
        if let Err(err) = remote::delete(path) {
            failed = Some(err);
            break;
        }
        deleted += 1;
        progress.done.files += 1;
    }
    let (text, error) = match failed {
        Some(err) => (format!("Could not delete: {}", fsops::describe(&err)), true),
        None if deleted < paths.len() => (
            stopped_text(deleted, paths.len(), "deleting", "deleted"),
            false,
        ),
        None => (format!("Deleted {}", describe_items(paths)), false),
    };
    Done {
        text,
        error,
        select: None,
        journal: None,
    }
}

/// Puts items in the Trash back where they came from, one at a time, so
/// what went back before an error or a stop can be undone. Items whose
/// origin is unknown stay in the Trash.
pub fn put_back(paths: &[PathBuf], report: Report) -> Done {
    let mut progress = Progress {
        total: Some(Size {
            bytes: 0,
            files: paths.len() as u64,
        }),
        ..Progress::default()
    };
    // (where it came from, where it went), which differ when that name
    // was taken.
    let mut done = Vec::new();
    let mut unknown = Vec::new();
    let mut failed = None;
    let mut stopped = false;
    for path in paths {
        progress.file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !report(&progress) {
            stopped = true;
            break;
        }
        match fsops::origin(path) {
            None => unknown.push(path.clone()),
            Some(origin) => match fsops::put_back(path, &origin) {
                Ok(dest) => done.push((origin, dest)),
                Err(err) => {
                    failed = Some(err);
                    break;
                }
            },
        }
        progress.done.files += 1;
    }
    let back: Vec<PathBuf> = done.iter().map(|(_, dest)| dest.clone()).collect();
    let journal = (!back.is_empty()).then(|| {
        Note::Did(Step {
            label: format!("put back of {}", describe_items(&back)),
            action: Action::Trash(back.clone()),
        })
    });
    let renamed = done.iter().filter(|(from, to)| from != to).count();
    let mut text = match (&failed, &done[..]) {
        (Some(err), _) => format!("Could not put back: {}", fsops::describe(err)),
        _ if stopped => stopped_text(done.len(), paths.len(), "putting back", "put back"),
        (None, []) => String::new(),
        (None, [(from, to)]) if from != to => format!(
            "Put back {} as “{}”",
            describe_items(std::slice::from_ref(from)),
            rename::name(to)
        ),
        (None, _) if renamed > 0 => {
            format!("Put back {}, {renamed} renamed", describe_items(&back))
        }
        (None, _) => format!("Put back {}", describe_items(&back)),
    };
    if !unknown.is_empty() {
        let sep = if text.is_empty() { "" } else { ". " };
        text += &format!(
            "{sep}Don't know where {} came from",
            describe_items(&unknown)
        );
    }
    Done {
        text,
        error: failed.is_some() || !unknown.is_empty(),
        select: None,
        journal,
    }
}

/// Deletes `paths`, which are in the Trash already, for good, one at a time.
/// Nothing goes in the journal: they can't be put back.
pub fn delete(paths: &[PathBuf], emptying: bool, home: &Path, report: Report) -> Done {
    let mut progress = Progress {
        total: Some(Size {
            bytes: 0,
            files: paths.len() as u64,
        }),
        ..Progress::default()
    };
    let mut freed = 0;
    let mut deleted = 0;
    let mut left = Vec::new();
    let mut stopped = false;
    for path in paths {
        progress.file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !report(&progress) {
            stopped = true;
            break;
        }
        freed += clutter::delete(path, home);
        if std::fs::symlink_metadata(path).is_ok() {
            left.push(path.clone());
        } else {
            fsops::untrashed(path);
            deleted += 1;
        }
        progress.done.files += 1;
    }
    let freed = if freed > 0 {
        format!(", freed {}", fmt::size(freed))
    } else {
        String::new()
    };
    let text = if !left.is_empty() {
        format!("Could not delete {}", describe_items(&left))
    } else if stopped {
        stopped_text(deleted, paths.len(), "deleting", "deleted") + &freed
    } else if emptying {
        format!("Emptied the {}{freed}", fsops::TRASH)
    } else {
        format!("Deleted {}{freed}", describe_items(paths))
    };
    Done {
        text,
        error: !left.is_empty(),
        select: None,
        journal: None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::fsops::tests::TempDir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A folder `src` holding `items`, each a file named for its contents,
    /// and an empty `dest`.
    fn setup(tmp: &TempDir, items: &[&str]) -> (Vec<PathBuf>, PathBuf) {
        let (src, dest) = (tmp.path().join("src"), tmp.path().join("dest"));
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        let paths = items
            .iter()
            .map(|name| {
                let path = src.join(name);
                fs::write(&path, name).unwrap();
                path
            })
            .collect();
        (paths, dest)
    }

    #[cfg(unix)]
    #[test]
    fn put_back_places_what_it_can_and_never_overwrites() {
        let tmp = TempDir::new();
        let docs = tmp.path().join("docs");
        fs::create_dir(&docs).unwrap();
        fs::write(docs.join("b.txt"), "newer b").unwrap();
        let gone = tmp.path().join("gone/deeper");
        let mut paths = crate::fsops::tests::fake_trash(
            tmp.path(),
            &[
                ("a.txt", &gone.join("a.txt")),
                ("b.txt", &docs.join("b.txt")),
                // A record that climbs out of its folder is not trusted.
                ("c.txt", &docs.join("../c.txt")),
            ],
        );
        let trash = paths[0].parent().unwrap().to_path_buf();
        // No record of where it came from.
        fs::write(trash.join("d.txt"), "d.txt").unwrap();
        paths.push(trash.join("d.txt"));
        let in_trash = || {
            let mut names = names(&trash);
            names.retain(|n| n != ".DS_Store");
            names
        };

        let done = put_back(&paths, &mut |_| true);
        assert_eq!(
            done.text,
            "Put back 2 items, 1 renamed. Don't know where 2 items came from"
        );
        assert!(done.error);
        // Its folder was gone, so it was made again.
        assert_eq!(fs::read_to_string(gone.join("a.txt")).unwrap(), "a.txt");
        // Its name was taken, so it got a free one.
        assert_eq!(fs::read_to_string(docs.join("b.txt")).unwrap(), "newer b");
        assert_eq!(fs::read_to_string(docs.join("b 2.txt")).unwrap(), "b.txt");
        assert!(!tmp.path().join("c.txt").exists());
        assert_eq!(in_trash(), ["c.txt", "d.txt"]);
        let Some(Note::Did(step)) = done.journal else {
            panic!("nothing for undo");
        };
        let Action::Trash(back) = step.action else {
            panic!("undo of a put back moves it to the Trash");
        };
        assert_eq!(back, [gone.join("a.txt"), docs.join("b 2.txt")]);

        let done = put_back(&[trash.join("d.txt")], &mut |_| true);
        assert_eq!(done.text, "Don't know where “d.txt” came from");
        assert!(done.error);
        assert!(done.journal.is_none());
        assert_eq!(in_trash(), ["c.txt", "d.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn emptying_the_trash_deletes_what_is_in_it_and_nothing_a_link_points_to() {
        let tmp = TempDir::new();
        let home = tmp.path().join("home");
        let trash = home.join(".Trash");
        let album = trash.join("album");
        fs::create_dir_all(album.join("locked")).unwrap();
        fs::write(album.join("locked/1.jpg"), vec![7; 9000]).unwrap();
        fs::set_permissions(album.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
        fs::write(trash.join("song.mp3"), "la").unwrap();
        fs::write(home.join("keep.txt"), "keep").unwrap();
        symlink(home.join("keep.txt"), trash.join("link")).unwrap();

        let paths = [album, trash.join("song.mp3"), trash.join("link")];
        let done = delete(&paths, true, &home, &mut |_| true);

        assert!(!done.error, "{}", done.text);
        assert!(
            done.text.starts_with("Emptied the Trash, freed "),
            "{}",
            done.text
        );
        assert!(done.journal.is_none(), "nothing to undo");
        assert!(names(&trash).is_empty());
        assert_eq!(fs::read_to_string(home.join("keep.txt")).unwrap(), "keep");
    }

    #[test]
    fn deleting_stops_between_items() {
        let tmp = TempDir::new();
        let home = tmp.path().join("home");
        let trash = home.join(".Trash");
        fs::create_dir_all(&trash).unwrap();
        let paths: Vec<_> = ["a", "b"].map(|n| trash.join(n)).into();
        for path in &paths {
            fs::write(path, "x").unwrap();
        }

        let done = delete(&paths, false, &home, &mut |p| p.done.files < 1);
        assert!(done.text.starts_with("Stopped after deleting 1 of 2 items"));
        assert_eq!(names(&trash), ["b"]);
    }

    #[test]
    fn stopping_keeps_finished_items_for_undo() {
        let tmp = TempDir::new();
        let (paths, dest) = setup(&tmp, &["a", "b", "c"]);
        // Asked to stop once the first file is in.
        let mut report = |p: &Progress| p.done.files < 1;
        let done = paste(&paths, &dest, false, &mut report);

        assert!(!done.error);
        assert_eq!(done.text, "Stopped after copying 1 of 3 items");
        assert_eq!(done.select.as_deref(), Some("a"));
        assert_eq!(names(&dest), ["a"]);
        let Some(Note::Did(step)) = done.journal else {
            panic!("nothing for undo");
        };
        assert_eq!(step.label, "copy of “a”");
        let Action::Trash(made) = step.action else {
            panic!("undo of a copy moves it to the Trash");
        };
        assert_eq!(made, [dest.join("a")]);
    }

    #[test]
    fn stopping_inside_a_folder_removes_the_half_copied_folder() {
        let tmp = TempDir::new();
        let (mut paths, dest) = setup(&tmp, &["z"]);
        let album = tmp.path().join("src/album");
        fs::create_dir(&album).unwrap();
        fs::write(album.join("1"), "one").unwrap();
        fs::write(album.join("2"), "two").unwrap();
        paths.insert(0, album.clone());

        let mut report = |p: &Progress| p.done.files < 1;
        let done = paste(&paths, &dest, false, &mut report);

        assert_eq!(done.text, "Stopped, nothing copied");
        assert!(done.journal.is_none());
        assert!(names(&dest).is_empty());
        assert_eq!(names(&album), ["1", "2"]);
    }

    #[test]
    fn a_move_reports_totals_only_for_what_it_copies() {
        let tmp = TempDir::new();
        let (paths, dest) = setup(&tmp, &["a", "bb"]);
        let mut seen = Vec::new();
        let mut report = |p: &Progress| {
            seen.push(p.clone());
            true
        };
        let done = paste(&paths, &dest, true, &mut report);
        assert_eq!(done.text, "Moved 2 items");
        // One volume: renames, nothing measured or counted.
        assert!(seen.iter().all(|p| p.total == Some(Size::default())));
        assert!(seen.iter().all(|p| p.done == Size::default()));
        let Some(Note::Did(step)) = done.journal else {
            panic!("nothing for undo");
        };
        let Action::Move(back) = step.action else {
            panic!("undo of a move moves it back");
        };
        assert_eq!(back[0], (dest.join("a"), paths[0].clone()));

        // A copy counts everything.
        let (paths, dest) = (
            vec![dest.join("a"), dest.join("bb")],
            tmp.path().join("src"),
        );
        let mut last = Progress::default();
        let mut report = |p: &Progress| {
            last = p.clone();
            true
        };
        paste(&paths, &dest, false, &mut report);
        let total = Size { bytes: 3, files: 2 };
        assert_eq!(last.total, Some(total));
        assert_eq!(
            last.done.files, 1,
            "the last report is during the last file"
        );
        assert_eq!(last.file, "bb");
    }

    #[test]
    fn progress_reads_as_percent_and_amount() {
        let p = Progress {
            done: Size {
                bytes: 120_000_000,
                files: 2,
            },
            total: Some(Size {
                bytes: 260_000_000,
                files: 3,
            }),
            file: String::new(),
        };
        assert_eq!(percent(fraction(&p).unwrap()), "46%");
        assert_eq!(amount(&p).unwrap(), "120.0 MB of 260.0 MB");
        // Nothing but empty files: counted by files.
        let empty = Progress {
            total: Some(Size { bytes: 0, files: 4 }),
            done: Size { bytes: 0, files: 1 },
            ..p.clone()
        };
        assert_eq!(percent(fraction(&empty).unwrap()), "25%");
        assert_eq!(amount(&empty).unwrap(), "1 of 4");
        // Too big to measure: no percent, the bytes so far.
        let unknown = Progress { total: None, ..p };
        assert_eq!(fraction(&unknown), None);
        assert_eq!(amount(&unknown).unwrap(), "120.0 MB");
    }

    /// Feeds `pace` a report every 100 ms from `from` ms on, `per_beat` more
    /// done each time, and returns where it got to.
    fn beats(pace: &mut Pace, t0: Instant, from: u64, beats: u64, done: u64, per_beat: u64) -> u64 {
        for i in 1..=beats {
            pace.see(
                t0 + Duration::from_millis(from + i * 100),
                done + i * per_beat,
            );
        }
        done + beats * per_beat
    }

    #[test]
    fn speed_and_time_left_wait_for_the_copy_to_settle() {
        let t0 = Instant::now();
        let mut pace = Pace::default();
        let p = |bytes| Progress {
            done: Size { bytes, files: 0 },
            total: Some(Size {
                bytes: 980_000_000,
                files: 9,
            }),
            file: String::new(),
        };
        // Measuring first, for 2 s: nothing moves, and that doesn't count.
        beats(&mut pace, t0, 0, 20, 0, 0);
        // Then 50 MB/s.
        let done = beats(&mut pace, t0, 2000, 15, 0, 5_000_000);
        assert_eq!(pace.speed(&p(done)), None, "too soon to say");
        assert_eq!(pace.left(&p(done)), None);
        let done = beats(&mut pace, t0, 3500, 15, done, 5_000_000);
        assert_eq!(pace.speed(&p(done)).unwrap(), "50.0 MB/s");
        // 830 MB to go: 16.6 s.
        assert_eq!(pace.left(&p(done)).unwrap(), "about 15 s left");
        let near_end = p(done + 700_000_000);
        assert_eq!(pace.left(&near_end).unwrap(), "about 3 s left");

        // Unknown total: the speed, but no time left.
        let unknown = Progress {
            total: None,
            ..p(done)
        };
        assert_eq!(pace.speed(&unknown).unwrap(), "50.0 MB/s");
        assert_eq!(pace.left(&unknown), None);
    }

    #[test]
    fn speed_is_smoothed_and_follows_a_change() {
        let t0 = Instant::now();
        let mut pace = Pace::default();
        let p = Progress::default();
        let rate = |pace: &Pace| pace.per_second().unwrap() / 1e6;
        // Uneven reports: 30 and 70 MB/s by turns, 50 on average.
        let mut done = 0;
        for i in 0..40 {
            let per_beat = if i % 2 == 0 { 3_000_000 } else { 7_000_000 };
            done = beats(&mut pace, t0, i * 100, 1, done, per_beat);
            if i >= 20 {
                assert!((45.0..55.0).contains(&rate(&pace)), "{}", rate(&pace));
            }
        }
        // The screen was busy for half a second, then its reports came at
        // once: together they still say 50 MB/s.
        let at = t0 + Duration::from_millis(4500);
        for k in 0..5 {
            done += 5_000_000;
            pace.see(at + Duration::from_micros(k), done);
        }
        assert!((45.0..55.0).contains(&rate(&pace)), "{}", rate(&pace));
        // On to a slower disk at 10 MB/s: most of the way there in 3 s.
        let done = beats(&mut pace, t0, 4500, 30, done, 1_000_000);
        assert!(rate(&pace) < 25.0, "{}", rate(&pace));
        beats(&mut pace, t0, 7500, 170, done, 1_000_000);
        assert_eq!(pace.speed(&p).unwrap(), "10.0 MB/s");
    }

    #[test]
    fn a_task_without_bytes_gets_time_left_by_files() {
        let t0 = Instant::now();
        let mut pace = Pace::default();
        // Moving to the Trash, 2 items a second, 100 items.
        for i in 0..=30 {
            pace.see(t0 + Duration::from_millis(i * 500), i);
        }
        let p = Progress {
            done: Size {
                bytes: 0,
                files: 30,
            },
            total: Some(Size {
                bytes: 0,
                files: 100,
            }),
            file: String::new(),
        };
        assert_eq!(pace.speed(&p), None, "items a second aren't a speed");
        assert_eq!(pace.left(&p).unwrap(), "about 35 s left");
        // A stall: nothing to go on.
        let mut stalled = Pace::default();
        for i in 0..30 {
            stalled.see(t0 + Duration::from_secs(i), u64::from(i >= 1));
        }
        assert_eq!(stalled.left(&p), None);
    }

    #[test]
    fn time_left_reads_plainly() {
        assert_eq!(time_left(0), "about 1 s left");
        assert_eq!(time_left(7), "about 7 s left");
        assert_eq!(time_left(17), "about 15 s left");
        assert_eq!(time_left(54), "about 55 s left");
        assert_eq!(time_left(70), "about 1 min left");
        assert_eq!(time_left(100), "about 2 min left");
        assert_eq!(time_left(3599), "about 1 h left");
        assert_eq!(time_left(4800), "about 1 h 20 min left");
    }
}
