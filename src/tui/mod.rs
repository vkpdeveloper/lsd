//! The interactive browser (`lsd`): a Finder window in the terminal.
//!
//! One thread draws. Input, folder reads, thumbnails and metadata arrive as
//! messages on one channel; each burst of messages leads to at most one frame,
//! and nothing redraws unless something changed.

mod actions;
mod app;
mod compress;
mod db;
mod extract;
mod feedback;
mod field;
mod find;
mod fixes;
mod git;
mod groups;
mod here;
mod hints;
mod input;
mod jump;
mod keymap;
mod menu;
mod pics;
mod send;
mod settings;
mod sizes;
mod storage;
mod table;
mod tabs;
mod tags;
mod tasks;
mod theme;
mod ui;
mod undo;
mod views;
mod work;

use std::io::{self, BufWriter, Stdout, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::Thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::terminal::{
    self as cterm, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::crossterm::{cursor, execute};
use ratatui::layout::Rect;

use crate::config::Loaded;
use crate::entry::Sort;
use crate::glyph::Icons;
use crate::term::Term;
use crate::{editor, leaf};
pub use app::View;
use app::{App, Handoff};
pub use groups::GroupBy;
use pics::Pics;
use theme::Theme;
use work::{Loader, Msg};

pub struct Options {
    pub start: PathBuf,
    pub show_hidden: bool,
    pub sort: Sort,
    pub icons: Icons,
    /// The config file, read already for the settings above, which take the
    /// command line into account.
    pub config: Loaded,
    /// When set, the directory the user ended in is written here on quit, so a
    /// shell function can `cd` to it.
    pub cwd_file: Option<PathBuf>,
    /// Opens on Storage instead of the folder (`lsd --df`).
    pub storage: bool,
    /// `--picker`: Enter on a file picks it, and `run` returns what was
    /// picked.
    pub picker: bool,
}

type Backend = CrosstermBackend<BufWriter<Stdout>>;

/// Returns what was picked with `--picker`: nothing if you quit without
/// picking, or when not picking.
pub fn run(term: &Term, opts: Options) -> anyhow::Result<Vec<PathBuf>> {
    // Picking a file doesn't move the shell.
    let cwd_file = opts.cwd_file.filter(|_| !opts.picker);
    let start =
        dunce::canonicalize(&opts.start).with_context(|| format!("{}", opts.start.display()))?;
    let (dir, select) = if start.is_dir() {
        (start, None)
    } else {
        let name = start.file_name().map(|n| n.to_string_lossy().into_owned());
        (start.parent().map(PathBuf::from).unwrap_or(start), name)
    };

    // Before raw mode and before anything reads input.
    let answers = crate::term::ask(Duration::from_millis(100));
    let theme = Theme::detect(answers.colors, term.truecolor);

    let (tx, rx) = mpsc::channel();
    let mut app = App::new(dir, select, opts.sort, opts.show_hidden, tx.clone());
    app.icons = opts.icons;
    settings::configure(&mut app, opts.config);
    // The first time, after anything the config has to say.
    if crate::usage::opened(app.prefs.usage, app.status.is_none()) {
        app.say("lsd counts users anonymously (off in g,)");
    }
    app.fixes = fixes::Fixes::start(term.tmux_hint);
    if opts.picker {
        app.picker = true;
        app.say("Enter picks a file, or the marked ones. q cancels.");
    }
    if opts.storage {
        app.show_storage();
    }
    let load = Loader::new(&tx);
    let input = Input::spawn(tx.clone());
    let visits = here::Visits::new(&app.cwd);

    let mut terminal = setup(answers.kitty_keys)?;
    let mut tui = Tui {
        app,
        load,
        input,
        kitty_keys: answers.kitty_keys,
        pics: Pics::new(term),
        theme,
        clicks: input::Clicks::default(),
        mouse: true,
        area: Rect::default(),
        frames: Vec::new(),
        visits,
    };
    let result = tui.run(&mut terminal, rx);
    let mut cleanup = tui.pics.cleanup();
    // The terminal heard of every folder lsd showed. Unless the shell follows
    // lsd there (`--cwd-file`), it hears the shell's own folder again.
    if cwd_file.is_none() || tui.app.stay_put {
        cleanup.extend(here::back_to_shell());
    }
    restore(&mut terminal, &cleanup, tui.kitty_keys);

    if std::env::var_os("LSD_FRAME_STATS").is_some() {
        tui.report_frames();
        tui.app.git.report();
        tui.app.sizes.report();
        tui.app.finder.report();
    }
    // After `Q`, nothing is written, so the shell stays where it was.
    if let Some(file) = &cwd_file
        && !tui.app.stay_put
    {
        // A shell can't cd into an archive, only next to it.
        let cwd = tui.app.arc.outside(&tui.app.cwd);
        std::fs::write(file, cwd.as_os_str().as_encoded_bytes())
            .with_context(|| format!("{}", file.display()))?;
    }
    result.map(|()| tui.app.picked)
}

/// With `kitty_keys`, the terminal said it speaks the kitty keyboard protocol,
/// so it's asked to tell apart keys it otherwise sends the same, like
/// Ctrl-Shift-f and Ctrl-f. That's turned off again before anything else gets
/// the terminal.
fn setup(kitty_keys: bool) -> anyhow::Result<Terminal<Backend>> {
    enable_raw_mode()?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if kitty_keys {
            let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = paste_whole(&mut io::stdout(), false);
        let _ = execute!(
            io::stdout(),
            DisableMouseCapture,
            LeaveAlternateScreen,
            cursor::Show
        );
        let _ = disable_raw_mode();
        hook(info);
    }));
    let mut out = BufWriter::with_capacity(1 << 16, io::stdout());
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    paste_whole(&mut out, true)?;
    execute!(out, cursor::Hide)?;
    if kitty_keys {
        execute!(out, PUSH_KEYS)?;
    }
    Ok(Terminal::new(CrosstermBackend::new(out))?)
}

/// Pastes come as one piece of text, not keys, so the SQL editor's normal
/// mode doesn't take them for commands. crossterm reads Windows' console as
/// keys only, so there the mode stays off and a paste is typed.
fn paste_whole(out: &mut impl Write, on: bool) -> io::Result<()> {
    #[cfg(unix)]
    if on {
        execute!(out, event::EnableBracketedPaste)?;
    } else {
        execute!(out, event::DisableBracketedPaste)?;
    }
    #[cfg(windows)]
    let _ = (out, on);
    Ok(())
}

/// Only what tells keys apart: key releases, and keys as codes instead of
/// text, would change what every other key sends.
const PUSH_KEYS: PushKeyboardEnhancementFlags =
    PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES);

fn restore(terminal: &mut Terminal<Backend>, cleanup: &[u8], kitty_keys: bool) {
    let out = terminal.backend_mut();
    let _ = out.write_all(cleanup);
    if kitty_keys {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = paste_whole(out, false);
    let _ = execute!(out, DisableMouseCapture, LeaveAlternateScreen, cursor::Show);
    let _ = disable_raw_mode();
}

/// Reads terminal input on its own thread. It pauses while another program
/// (Leaf) has the terminal, so that program gets every byte, including the
/// replies to its own terminal queries.
struct Input {
    paused: Arc<AtomicBool>,
    parked: Receiver<()>,
    thread: Thread,
}

/// How long the reader waits for input before checking for a pause: the
/// longest a document waits before Leaf starts.
const INPUT_POLL: Duration = Duration::from_millis(50);

impl Input {
    fn spawn(tx: Sender<Msg>) -> Input {
        let paused = Arc::new(AtomicBool::new(false));
        let (parked_tx, parked) = mpsc::channel();
        let flag = paused.clone();
        let handle = std::thread::spawn(move || {
            loop {
                if flag.load(Ordering::Acquire) {
                    let _ = parked_tx.send(());
                    while flag.load(Ordering::Acquire) {
                        std::thread::park();
                    }
                    continue;
                }
                match event::poll(INPUT_POLL) {
                    Ok(false) => {}
                    Ok(true) => {
                        let Ok(ev) = event::read() else { break };
                        if tx.send(Msg::Input(ev)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Input {
            paused,
            parked,
            thread: handle.thread().clone(),
        }
    }

    /// Returns once the reader has stopped reading.
    fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        let _ = self.parked.recv();
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::Release);
        self.thread.unpark();
    }
}

/// Runs each command in the terminal, which may ask for a password, and
/// stops at the first that fails.
fn run_all(commands: &[Vec<String>]) -> Result<(), String> {
    for argv in commands {
        let Some((program, args)) = argv.split_first() else {
            continue;
        };
        let status = std::process::Command::new(program)
            .args(args)
            .status()
            .map_err(|e| format!("Couldn't run {program}: {e}"))?;
        if !status.success() {
            return Err(format!("{} didn't finish", argv.join(" ")));
        }
    }
    Ok(())
}

struct Tui {
    app: App,
    load: Loader,
    input: Input,
    pics: Pics,
    theme: Theme,
    /// Whether keys are reported the kitty way. See `setup`.
    kitty_keys: bool,
    clicks: input::Clicks,
    /// Whether the terminal was last told to capture the mouse.
    mouse: bool,
    /// Size of the last frame, to notice resizes.
    area: Rect,
    /// Time to build each frame, and to build and write it.
    frames: Vec<(Duration, Duration)>,
    /// Folders stayed in, for zoxide.
    visits: here::Visits,
}

const TICK: Duration = Duration::from_secs(1);

/// Bytes of a picture upload written between two looks at the input. Small
/// enough that a key pressed meanwhile is drawn soon over a slow connection.
const UPLOAD_STEP: usize = 32 << 10;

impl Tui {
    fn run(&mut self, terminal: &mut Terminal<Backend>, rx: Receiver<Msg>) -> anyhow::Result<()> {
        let mut dirty = true;
        let mut next_tick = Instant::now() + TICK;
        loop {
            let now = Instant::now();
            let wait = match (dirty, self.app.defer) {
                (true, Some(until)) if until > now => until - now,
                (true, _) => Duration::ZERO,
                (false, _) => next_tick.saturating_duration_since(now),
            };
            let wait = match self.app.settle {
                Some(until) => wait.min(until.saturating_duration_since(now)),
                None => wait,
            };
            let wait = match self.app.sizes.resort_at() {
                Some(at) => wait.min(at.saturating_duration_since(now)),
                None => wait,
            };
            let wait = match self.app.keys.due() {
                Some(at) => wait.min(at.saturating_duration_since(now)),
                None => wait,
            };
            let wait = match self.app.storage.due() {
                Some(at) => wait.min(at.saturating_duration_since(now)),
                None => wait,
            };
            let wait = if self.pics.uploading() {
                Duration::ZERO
            } else {
                wait
            };
            match rx.recv_timeout(wait) {
                Ok(msg) => dirty |= self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            while let Ok(msg) = rx.try_recv() {
                dirty |= self.handle(msg);
            }
            // The check's answer comes by the next tick at the latest.
            dirty |= self.app.fixes.receive();
            if std::mem::take(&mut self.app.fixes.redetect) && fixes::redetect(&mut self.pics) {
                terminal.clear()?;
                dirty = true;
            }
            if self.app.quit {
                break;
            }
            if let Some(handoff) = self.app.handoff.take() {
                self.hand_off(terminal, handoff)?;
                dirty = true;
            }
            let now = Instant::now();
            if now >= next_tick {
                self.app.tick();
                here::tick(&mut self.visits, &self.app, now);
                next_tick = now + TICK;
            }
            dirty |= sizes::resort_if_due(&mut self.app, now);
            if self.app.settle.is_some_and(|until| until <= now) {
                self.app.settle = None;
                dirty = true;
            }
            if self.app.defer.is_some_and(|until| until <= now) {
                self.app.defer = None;
            }
            // Opening it ends the wait, so the loop doesn't spin.
            if self.app.keys.due().is_some_and(|at| at <= now) {
                self.app.keys.open = true;
                dirty = true;
            }
            if self.app.storage.due().is_some_and(|at| at <= now) {
                dirty |= storage::beat(&mut self.app);
            }
            if dirty && self.app.defer.is_none() {
                self.draw(terminal)?;
                dirty = false;
            }
            if self.pics.uploading() {
                let part = self.pics.pump(UPLOAD_STEP);
                let out = terminal.backend_mut();
                out.write_all(&part)?;
                out.flush()?;
            }
        }
        Ok(())
    }

    /// Hands the terminal to Leaf or the editor until it quits, then takes it
    /// back. lsd stays on the alternate screen, so the shell never flashes in
    /// between. The screen is cleared first: Leaf only draws the cells it
    /// fills, so anything left over would show through its pages.
    fn hand_off(&mut self, terminal: &mut Terminal<Backend>, handoff: Handoff) -> io::Result<()> {
        self.input.pause();
        terminal.backend_mut().write_all(&self.pics.halt())?;
        terminal.clear()?;
        // The editor may not understand keys reported the kitty way.
        if self.kitty_keys {
            execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags)?;
        }
        paste_whole(terminal.backend_mut(), false)?;
        execute!(terminal.backend_mut(), DisableMouseCapture, cursor::Show)?;
        disable_raw_mode()?;
        let mut signed = None;
        let result = match &handoff {
            Handoff::Leaf { leaf, path } => leaf::open(leaf, path).map_err(|reason| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                format!("Leaf could not open “{name}”: {reason}")
            }),
            Handoff::Edit { editor, path, line } => editor::open(editor, path, *line),
            Handoff::Rename { editor, list, .. } => editor::open(editor, list, None),
            Handoff::Config { editor, path } => editor::open(editor, path, None),
            Handoff::Run(commands) => run_all(commands),
            Handoff::Action(job) => actions::run_in_terminal(job),
            Handoff::SignIn { host, .. } => {
                execute!(terminal.backend_mut(), cursor::MoveTo(0, 0))?;
                println!("Signing in to {host}…");
                signed = Some(crate::remote::connect(host, true).map(|(_, home)| home));
                Ok(())
            }
        };
        enable_raw_mode()?;
        execute!(terminal.backend_mut(), EnterAlternateScreen)?;
        paste_whole(terminal.backend_mut(), true)?;
        execute!(terminal.backend_mut(), cursor::Hide)?;
        if self.kitty_keys {
            execute!(terminal.backend_mut(), PUSH_KEYS)?;
        }
        if self.app.mouse {
            execute!(terminal.backend_mut(), EnableMouseCapture)?;
        }
        terminal.clear()?;
        self.pics.forget();
        self.input.resume();
        if let Handoff::Rename { list, items, .. } = handoff {
            self.app.finish_bulk_rename(&list, items, result);
            return Ok(());
        }
        if matches!(handoff, Handoff::Config { .. }) {
            settings::edited(&mut self.app, result);
            return Ok(());
        }
        if matches!(handoff, Handoff::Run(_)) {
            storage::ran(&mut self.app, result);
            return Ok(());
        }
        if let Handoff::Action(job) = &handoff {
            actions::ran(&mut self.app, job, result);
            return Ok(());
        }
        if let Handoff::SignIn { host, then } = handoff {
            if let Some(signed) = signed {
                self.app.signed_in(&host, then, signed);
            }
            return Ok(());
        }
        match result {
            Err(msg) => self.app.fail(msg),
            // The file may have changed: new size, date and git status.
            Ok(()) if matches!(handoff, Handoff::Edit { .. }) => {
                self.app.save_opened();
                self.app.load(self.app.cwd.clone())
            }
            Ok(()) => {}
        }
        Ok(())
    }

    fn handle(&mut self, msg: Msg) -> bool {
        let Some(msg) = self.load.receive(msg) else {
            return self.load.take_redraw();
        };
        match msg {
            Msg::Input(ev) => input::handle(&mut self.app, &mut self.clicks, ev),
            Msg::Dir(path, result) => {
                self.app.on_dir(path, result);
                true
            }
            Msg::Checked(check) => self.app.on_check(check),
            Msg::Done(done) => {
                self.app.on_done(done);
                true
            }
            Msg::Status(root, status, changed, took) => {
                self.app.git.on_status(root, status, changed, took);
                true
            }
            Msg::Diff(key, doc) => {
                self.app.git.on_diff(key, doc);
                true
            }
            Msg::Archive(event) => {
                self.app.on_archive(event);
                true
            }
            Msg::Db(id, reply) => self.app.on_db(id, reply),
            Msg::Size(path, measured) => sizes::on_size(&mut self.app, path, measured),
            Msg::Find(reply) => find::on_reply(&mut self.app, reply),
            Msg::TrashSize(bytes) => self.app.on_trash_size(bytes),
            Msg::Task(id, event) => {
                tasks::on_event(&mut self.app, id, event);
                true
            }
            Msg::Connected(host, result, picking) => {
                self.app.on_connected(host, result, picking);
                true
            }
            Msg::SignIn(host, path) => {
                self.app.on_sign_in(host, path);
                true
            }
            Msg::Opened(remote, local, default_app) => {
                self.app.on_opened(remote, local, default_app);
                true
            }
            Msg::Sent(result) => {
                feedback::sent(&mut self.app, result);
                true
            }
            Msg::Thumb(..)
            | Msg::Half(..)
            | Msg::Info(..)
            | Msg::DbPreview(..)
            | Msg::Fetched(..) => true,
        }
    }

    fn draw(&mut self, terminal: &mut Terminal<Backend>) -> io::Result<()> {
        let started = Instant::now();
        terminal.autoresize()?;
        let mut frame = terminal.get_frame();
        let area = frame.area();
        if area != self.area {
            // A resize clears the screen, and the cell size may have changed too.
            self.area = area;
            self.pics.invalidate();
            if let Ok(size) = cterm::window_size()
                && size.width > 0
                && size.columns > 0
            {
                self.pics.cell = (size.width / size.columns, size.height / size.rows.max(1));
            }
        }
        let buf = frame.buffer_mut();
        self.load.reveal = self.app.reveal;
        self.app.git.reveal = self.app.reveal;
        let mut cx = ui::Ctx {
            th: &self.theme,
            pics: &mut self.pics,
            load: &mut self.load,
            icons: self.app.icons,
            git: self.app.git.status(),
            settled: self.app.settle.is_none(),
        };
        ui::draw(buf, area, &mut self.app, &mut cx);
        let post = self.pics.finish(buf);
        let built = started.elapsed();

        let out = terminal.backend_mut();
        if self.mouse != self.app.mouse {
            self.mouse = self.app.mouse;
            if self.mouse {
                execute!(out, EnableMouseCapture)?;
            } else {
                execute!(out, DisableMouseCapture)?;
            }
        }
        out.write_all(&std::mem::take(&mut self.app.osc))?;
        out.write_all(&self.pics.take_pre())?;
        terminal.flush()?;
        terminal.backend_mut().write_all(&post)?;
        terminal.swap_buffers();
        terminal.backend_mut().flush()?;

        self.load.commit();
        sizes::request(&mut self.app);
        for path in std::mem::take(&mut self.app.want_dirs) {
            self.app.load(path);
        }
        self.frames.push((built, started.elapsed()));
        Ok(())
    }

    /// Writing can block on a slow terminal, so it is reported apart from our
    /// own work.
    fn report_frames(&self) {
        if self.frames.is_empty() {
            return;
        }
        let (built, total): (Vec<_>, Vec<_>) = self.frames.iter().copied().unzip();
        eprintln!("lsd: {} frames", self.frames.len());
        for (name, mut times) in [("build", built), ("build and write", total)] {
            times.sort();
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let at = |q: f64| ms(times[((times.len() - 1) as f64 * q) as usize]);
            let sum: Duration = times.iter().sum();
            eprintln!(
                "  {name}: mean {:.2} ms, median {:.2} ms, p95 {:.2} ms, max {:.2} ms",
                ms(sum) / times.len() as f64,
                at(0.5),
                at(0.95),
                at(1.0),
            );
        }
    }
}
