//! Your own actions in the browser: in the right-click menu, in the menu
//! `!` opens at the selection, and on keys of their own. `crate::actions`
//! reads and runs the scripts.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;

use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::{cursor, execute, terminal};
use ratatui::layout::{Position, Rect};

use super::app::{App, Handoff, Hit, Mode, describe_items};
use super::extract::tilde;
use super::menu::{self, Line, Menu};
use super::work::Done;
use crate::actions::{self, Action, Run};
use crate::fsops;

#[derive(Default)]
pub struct Actions {
    /// The actions folder, next to the config file. None with no config
    /// file, as in tests.
    pub dir: Option<PathBuf>,
    /// What config.toml says of each, by file name.
    pub config: HashMap<String, actions::Settings>,
    /// As the folder was last read.
    pub list: Vec<Action>,
    /// Scripts that aren't executable yet.
    idle: Vec<String>,
}

impl Actions {
    /// Reads the folder again, as scripts come and go while lsd runs.
    pub fn refresh(&mut self) {
        let found = match &self.dir {
            Some(dir) => actions::scan(dir, &self.config),
            None => actions::Found::default(),
        };
        self.list = found.actions;
        self.idle = found.idle;
    }

    /// The name of the action in `file`, for its key's hint.
    pub fn name_of<'a>(&'a self, file: &'a str) -> &'a str {
        let action = self.list.iter().find(|a| a.file == file);
        action.map_or(file, |a| a.name.as_str())
    }
}

/// A script running in the terminal, in place of lsd.
pub struct Job {
    action: Action,
    dir: PathBuf,
    items: Vec<PathBuf>,
}

/// The items an action runs on: the marked ones, else the selected one,
/// each with whether it is a folder. Every action gets its items here.
/// Inside an archive or on a server there are none, as there is no file
/// here to give a script.
pub fn chosen(app: &App) -> Vec<(PathBuf, bool)> {
    if app.arc.inside(&app.cwd) || crate::remote::is_remote(&app.cwd) {
        return Vec::new();
    }
    let shown = app.visible.iter().map(|&i| &app.list.entries[i]);
    let picked: Vec<_> = if app.marks.is_empty() {
        app.current().into_iter().collect()
    } else {
        shown.filter(|e| app.marks.contains(&e.path)).collect()
    };
    picked
        .into_iter()
        .map(|e| (e.path.clone(), e.is_dir))
        .collect()
}

/// The menu entries for the actions that fit the chosen items.
pub fn entries(app: &mut App) -> Vec<Line> {
    app.actions.refresh();
    let items = chosen(app);
    let fit = app.actions.list.iter().enumerate();
    fit.filter(|(_, a)| a.fits(&items))
        .map(|(i, _)| Line::Entry(menu::Action::User(i)))
        .collect()
}

/// `!`: a menu of the actions that fit the chosen items, at the selection.
pub fn pick(app: &mut App) {
    if app.read_only("run actions") || app.local_only("run actions") {
        return;
    }
    let lines = entries(app);
    if lines.is_empty() {
        return say_none(app);
    }
    let at = app
        .hits
        .iter()
        .find(|(_, hit)| *hit == Hit::Item(app.sel))
        .map_or(Position::default(), |(r, _)| Position::new(r.x, r.bottom()));
    app.mode = Mode::Menu(Menu {
        lines,
        sel: Some(0),
        at,
        rect: Rect::default(),
        dragged: false,
    });
}

/// Why `!` has nothing to offer.
fn say_none(app: &mut App) {
    let items: Vec<PathBuf> = chosen(app).into_iter().map(|(p, _)| p).collect();
    let text = if items.is_empty() {
        NOTHING.to_string()
    } else if !app.actions.list.is_empty() {
        format!("No actions for {}", describe_items(&items))
    } else if let Some(idle) = app.actions.idle.first() {
        if cfg!(windows) {
            format!("{idle} can’t run on Windows. Make it a .ps1, .cmd or .bat file")
        } else {
            format!("{idle} can’t run yet. Make it executable: chmod +x {idle}")
        }
    } else if let Some(dir) = &app.actions.dir {
        format!("No actions yet. Put scripts in {}", tilde(dir))
    } else {
        "No actions yet".to_string()
    };
    app.say(text);
}

/// Runs action `i` of the list, as the menu shows it.
pub fn run(app: &mut App, i: usize) {
    if let Some(action) = app.actions.list.get(i).cloned() {
        start(app, action);
    }
}

/// Runs the action in `file`, from its own key.
pub fn run_keyed(app: &mut App, file: &str) {
    if app.read_only("run actions") || app.local_only("run actions") {
        return;
    }
    app.actions.refresh();
    match app.actions.list.iter().find(|a| a.file == file).cloned() {
        Some(action) => start(app, action),
        None => {
            let folder = app.actions.dir.as_deref().map(tilde).unwrap_or_default();
            app.fail(format!("No action “{file}” in {folder}"));
        }
    }
}

const NOTHING: &str = "Nothing to run an action on";

fn start(app: &mut App, action: Action) {
    let chosen = chosen(app);
    if chosen.is_empty() {
        return app.say(NOTHING);
    }
    let items: Vec<PathBuf> = chosen.iter().map(|(p, _)| p.clone()).collect();
    if !action.fits(&chosen) {
        let text = format!("{} isn’t for {}", action.name, describe_items(&items));
        return app.fail(text);
    }
    if let Some(problem) = &action.problem {
        return app.fail(format!("{} {problem}", action.file));
    }
    let dir = app.cwd.clone();
    match action.run {
        Run::Background => {
            let title = format!("{} on {}", action.name, describe_items(&items));
            app.tasks.start(&app.tx, title, move |report| {
                let (text, error) = actions::run_in_background(&action, &dir, &items, report);
                Done {
                    text,
                    error,
                    select: None,
                    journal: None,
                }
            });
        }
        Run::Terminal => app.handoff = Some(Handoff::Action(Job { action, dir, items })),
    }
}

/// Runs the job in the terminal lsd gave up, then waits for a key, so what
/// it wrote can be read. Errs with why it failed.
pub fn run_in_terminal(job: &Job) -> Result<(), String> {
    let name = &job.action.name;
    let _ctrl_c = CtrlC::for_the_script();
    // The screen is clear, but the cursor is where lsd last drew.
    let _ = execute!(io::stdout(), cursor::MoveTo(0, 0));
    let mut failed = None;
    for mut cmd in job.action.commands(&job.dir, &job.items) {
        match cmd.status() {
            // Ctrl-C stops them all, not just the one running.
            Ok(status) if interrupted(status) => {
                wait_for_key();
                return Err(format!("Stopped {name}"));
            }
            Ok(status) if status.success() => {}
            Ok(status) => failed = Some(actions::ended(status)),
            Err(err) => {
                failed = Some(fsops::describe(&err));
                break;
            }
        }
    }
    wait_for_key();
    match failed {
        None => Ok(()),
        Some(why) => Err(format!("{name} failed: {why}")),
    }
}

/// After a job ran in the terminal: says how it went, and reads the folder
/// again, as it may have changed.
pub fn ran(app: &mut App, job: &Job, result: Result<(), String>) {
    match result {
        Ok(()) => app.say(format!("{} done", job.action.name)),
        Err(why) => app.fail(why),
    }
    app.load(app.cwd.clone());
}

fn wait_for_key() {
    let mut out = io::stdout();
    let _ = write!(out, "\nPress any key to go back");
    let _ = out.flush();
    // Raw, so a single key does it. lsd turns it on again anyway.
    if terminal::enable_raw_mode().is_err() {
        return;
    }
    loop {
        match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

/// Whether Ctrl-C ended the script.
fn interrupted(status: std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGINT)
    }
    #[cfg(windows)]
    {
        crate::win::ctrl_c_came()
            || status.code() == Some(windows_sys::Win32::Foundation::STATUS_CONTROL_C_EXIT)
    }
}

/// While a script has the terminal, Ctrl-C stops it and must not end lsd,
/// which gets it too. A handler that does nothing, rather than ignoring the
/// signal, as the script would inherit being deaf to it.
#[cfg(unix)]
struct CtrlC(libc::sighandler_t);

#[cfg(unix)]
impl CtrlC {
    fn for_the_script() -> CtrlC {
        extern "C" fn nothing(_: libc::c_int) {}
        let handler = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler does nothing, so it is safe at any moment.
        CtrlC(unsafe { libc::signal(libc::SIGINT, handler) })
    }
}

#[cfg(unix)]
impl Drop for CtrlC {
    fn drop(&mut self) {
        // SAFETY: puts back the handler that was there before.
        unsafe {
            libc::signal(libc::SIGINT, self.0);
        }
    }
}

#[cfg(windows)]
struct CtrlC;

#[cfg(windows)]
impl CtrlC {
    fn for_the_script() -> CtrlC {
        crate::win::survive_ctrl_c(true);
        CtrlC
    }
}

#[cfg(windows)]
impl Drop for CtrlC {
    fn drop(&mut self) {
        crate::win::survive_ctrl_c(false);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::super::input::{self, Clicks};
    use super::super::tasks;
    use super::super::work::{Listing, Msg};
    use super::*;
    use crate::entry::{Entry, Sort};
    use crate::fsops::tests::TempDir;

    /// A browser on `dir`, with your actions in `actions`.
    fn app(dir: &Path, actions: &Path) -> (App, Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = App::new(dir.to_path_buf(), None, Sort::default(), false, tx);
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let entries = names
            .into_iter()
            .map(|name| Entry {
                path: dir.join(&name),
                is_dir: dir.join(&name).is_dir(),
                name,
                is_symlink: false,
                size: 0,
                modified: None,
                created: None,
                mode: 0o644,
                hidden_attr: false,
            })
            .collect();
        let listing = Listing {
            entries,
            mtime: None,
            sort: Sort::default(),
        };
        app.on_dir(dir.to_path_buf(), Ok(listing));
        app.actions.dir = Some(actions.to_path_buf());
        (app, rx)
    }

    fn script(dir: &Path, file: &str, text: &str) {
        let path = dir.join(file);
        fs::write(&path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn press(app: &mut App, code: KeyCode) {
        let k = KeyEvent::new(code, KeyModifiers::NONE);
        input::handle(app, &mut Clicks::default(), Event::Key(k));
    }

    /// The names the open menu offers.
    fn offered(app: &App) -> Vec<String> {
        let Mode::Menu(menu) = &app.mode else {
            return Vec::new();
        };
        let user = menu.lines.iter().filter_map(|line| match line {
            Line::Entry(menu::Action::User(i)) => Some(app.actions.list[*i].name.clone()),
            _ => None,
        });
        user.collect()
    }

    #[test]
    fn only_actions_that_fit_are_offered_and_one_runs_in_the_background() {
        let tmp = TempDir::new();
        let (dir, actions) = (tmp.path().join("notes"), tmp.path().join("actions"));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir(&actions).unwrap();
        for name in ["a.txt", "b.txt", "photo.jpg"] {
            fs::write(dir.join(name), name).unwrap();
        }
        if cfg!(windows) {
            script(
                &actions,
                "shout.ps1",
                "# files: *.txt\n# run: background\n\
                 foreach ($f in $args) { (Get-Content -Raw $f).ToUpper() | \
                 Set-Content -NoNewline \"$f.loud\" }\n",
            );
            script(&actions, "zip-it.cmd", ":: takes: folders\r\n");
        } else {
            script(
                &actions,
                "shout.sh",
                "#!/bin/sh\n# files: *.txt\n# run: background\n\
                 for f in \"$@\"; do tr a-z A-Z < \"$f\" > \"$f.loud\"; done\n",
            );
            script(&actions, "zip-it", "#!/bin/sh\n# takes: folders\n");
        }
        let (mut app, rx) = app(&dir, &actions);

        // `!` on two text files offers only what takes them.
        let a = dir.join("a.txt");
        app.marks.extend([a.clone(), dir.join("b.txt")]);
        press(&mut app, KeyCode::Char('!'));
        assert_eq!(offered(&app), ["Shout"]);

        press(&mut app, KeyCode::Enter);
        // PowerShell can take many seconds to start on a busy machine.
        let deadline = Instant::now() + Duration::from_secs(60);
        let done = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left).expect("the action never finished") {
                Msg::Task(_, tasks::Event::Done(done)) => break done,
                _ => continue,
            }
        };
        assert_eq!((done.text.as_str(), done.error), ("Shout done", false));
        assert_eq!(fs::read_to_string(dir.join("a.txt.loud")).unwrap(), "A.TXT");
        assert_eq!(fs::read_to_string(dir.join("b.txt.loud")).unwrap(), "B.TXT");

        // The right-click menu on the folder has the other.
        app.marks.clear();
        let src = app
            .visible
            .iter()
            .position(|&i| app.list.entries[i].name == "src");
        menu::open(&mut app, src, Position::default());
        assert_eq!(offered(&app), ["Zip it"]);

        // And a photo has none, which `!` says.
        app.mode = Mode::Normal;
        let photo = app
            .visible
            .iter()
            .position(|&i| app.list.entries[i].name == "photo.jpg");
        app.pick(photo.unwrap());
        press(&mut app, KeyCode::Char('!'));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(
            app.status.as_ref().unwrap().text,
            "No actions for “photo.jpg”"
        );
    }
}
