//! Asks about terminal settings lsd needs (see `crate::fixes`) in the
//! footer, one at a time, the way the y/n prompts do, and changes them on
//! yes.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::app::{App, Hit, Mode};
use super::extract::tilde;
use super::pics::Pics;
use super::theme::Theme;
use super::ui::{keys_at, keys_width, text};
use crate::fixes::{self, Fix, Store};
use crate::fmt;
use crate::fsops::describe;
use crate::term::Term;

#[derive(Default)]
pub struct Fixes {
    /// The startup check's answer, until it comes.
    incoming: Option<Receiver<Vec<Fix>>>,
    /// Still to ask about, the one asked now first.
    pending: VecDeque<Fix>,
    /// When the question asked now was first drawn.
    shown: Option<Instant>,
    store: Store,
    /// tmux lets pictures through now, so the terminal is looked at again.
    pub redetect: bool,
}

/// The question appears while lsd starts, so keys sooner than this after it
/// shows were typed ahead, like the `y` of `yp`, and are not an answer.
const READ_TIME: Duration = Duration::from_millis(300);

impl Fixes {
    /// Starts the check. It runs tmux and `defaults`, so it runs on its own
    /// thread and the browser opens meanwhile.
    pub fn start(tmux_hint: bool) -> Fixes {
        let store = Store::open();
        let (tx, rx) = mpsc::channel();
        let theirs = store.clone();
        std::thread::spawn(move || {
            let _ = tx.send(fixes::check(tmux_hint, &theirs));
        });
        Fixes {
            incoming: Some(rx),
            store,
            ..Fixes::default()
        }
    }

    /// Takes the check's answer once it's there. True when that gives
    /// something to ask.
    pub fn receive(&mut self) -> bool {
        let Some(rx) = &self.incoming else {
            return false;
        };
        match rx.try_recv() {
            Ok(found) => {
                self.incoming = None;
                self.pending.extend(found);
                !self.pending.is_empty()
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.incoming = None;
                false
            }
        }
    }
}

/// The fix asked about now. Questions wait while another mode, or a command
/// typed halfway, has the keys.
fn asked(app: &App) -> Option<&Fix> {
    if !matches!(app.mode, Mode::Normal) || !app.keys.is_empty() {
        return None;
    }
    app.fixes.pending.front()
}

pub fn asking(app: &App) -> bool {
    asked(app).is_some()
}

/// `y` fixes and `d` never asks again. Any other key leaves it for now and
/// is used up, as in the y/n prompts. Returns false when nothing is asked
/// yet, so the key goes on.
pub fn key(app: &mut App, k: KeyEvent) -> bool {
    let read = app.fixes.shown.is_some_and(|at| at.elapsed() >= READ_TIME);
    if !asking(app) || !read {
        return false;
    }
    let Some(fix) = app.fixes.pending.pop_front() else {
        return false;
    };
    app.fixes.shown = None;
    match k.code {
        KeyCode::Char('y') => apply(app, &fix),
        KeyCode::Char('d') => match app.fixes.store.dismiss(fix.id()) {
            Ok(()) => app.say("lsd won't ask about that again"),
            Err(e) => app.fail(format!("Couldn't save that: {}", describe(&e))),
        },
        _ => {}
    }
    true
}

fn apply(app: &mut App, fix: &Fix) {
    match fix {
        Fix::Passthrough { tmux, conf, .. } => {
            let added = match fixes::add_line(conf) {
                Ok(added) => added,
                Err(e) => {
                    return app.fail(format!("Couldn't change {}: {}", tilde(conf), describe(&e)));
                }
            };
            let saved = if added {
                format!("Added 1 line to {}. ", tilde(conf))
            } else {
                String::new()
            };
            match tmux.allow_passthrough() {
                Ok(()) => {
                    app.fixes.redetect = true;
                    app.say(format!("{saved}tmux lets pictures through now"));
                }
                Err(why) => app.fail(format!("{saved}{why}")),
            }
        }
        Fix::Clipboard(iterm) => match iterm.allow_clipboard() {
            Ok(()) => app.say("iTerm2 lets lsd copy now"),
            Err(why) => app.fail(format!("Couldn't change iTerm2's settings: {why}")),
        },
    }
}

/// The footer while a fix is asked about: the question, what will change,
/// and the keys. What will change is left out first when the line is short.
pub fn hints(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    let Some(fix) = asked(app) else {
        return;
    };
    let (ask, change, short) = match fix {
        Fix::Passthrough { conf, adds, .. } => (
            "tmux is blocking pictures. Fix it?",
            if *adds {
                format!("Adds 1 line to {}", tilde(conf))
            } else {
                "Turns it on in tmux".to_string()
            },
            "Fix tmux?",
        ),
        Fix::Clipboard(_) => (
            "iTerm2 is blocking copying. Fix it?",
            "Turns on clipboard access".to_string(),
            "Fix iTerm2?",
        ),
    };
    app.fixes.shown.get_or_insert_with(Instant::now);
    let (x, y) = (area.x + 2, area.y);
    let w = area.width.saturating_sub(4);
    let pairs = [("y", "Fix"), ("n", "Not now"), ("d", "Don't ask again")];
    let room = w.saturating_sub(3 + keys_width(&pairs)) as usize;
    let full = format!("{ask} {change}");
    let line = [full.as_str(), ask, short]
        .into_iter()
        .find(|line| fmt::width(line) <= room)
        .unwrap_or(short);
    let x = text(buf, x, y, &format!("{line}   "), w, Style::new());
    let drawn = keys_at(buf, x, y, area.right().saturating_sub(x), &pairs, th);
    for (rect, c) in drawn.into_iter().zip(['y', 'n', 'd']) {
        app.hits.push((rect, Hit::Key(KeyCode::Char(c))));
    }
}

/// Once tmux lets pictures through, looks at the terminal again and shows
/// pictures from the next frame, without restarting lsd. Returns whether
/// pictures came on.
pub fn redetect(pics: &mut Pics) -> bool {
    let term = Term::detect();
    if pics.images() || !term.protocol.has_images() {
        return false;
    }
    let cell = pics.cell;
    *pics = Pics::new(&term);
    pics.cell = cell;
    true
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::crossterm::event::KeyModifiers;

    use super::*;
    use crate::entry::Sort;
    use crate::fixes::Tmux;
    use crate::fsops::tests::TempDir;

    fn press(app: &mut App, c: char) -> bool {
        key(app, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }

    /// Asks about `fix`, shown for `ago` already.
    fn ask(app: &mut App, fix: &Fix, ago: Duration) {
        app.fixes.pending.push_back(fix.clone());
        app.fixes.shown = Some(Instant::now() - ago);
    }

    #[test]
    fn changes_nothing_without_a_yes() {
        let tmp = TempDir::new();
        let conf = tmp.path().join(".tmux.conf");
        let (tx, _rx) = mpsc::channel();
        let mut app = App::new(tmp.path().into(), None, Sort::default(), false, tx);
        app.fixes.store = Store::at(tmp.path().join("fixes"));
        // A socket of the test's own, where no server runs.
        let fix = Fix::Passthrough {
            tmux: Tmux::at(tmp.path().join("no-server")),
            conf: conf.clone(),
            adds: true,
        };

        // A `y` typed before the question could be read goes on as a key.
        ask(&mut app, &fix, Duration::ZERO);
        assert!(!press(&mut app, 'y'));
        assert!(!conf.exists());
        app.fixes.pending.clear();

        // Another key leaves it for now, and does nothing else.
        ask(&mut app, &fix, READ_TIME);
        assert!(press(&mut app, 'j'));
        assert!(!asking(&app));
        assert!(!conf.exists());
        assert!(!press(&mut app, 'j'));

        ask(&mut app, &fix, READ_TIME);
        assert!(press(&mut app, 'd'));
        assert!(app.fixes.store.dismissed(fix.id()));
        assert!(!conf.exists());

        // Yes changes the config, then tmux can't be reached.
        ask(&mut app, &fix, READ_TIME);
        assert!(press(&mut app, 'y'));
        assert!(
            fs::read_to_string(&conf)
                .unwrap()
                .contains("allow-passthrough on")
        );
        assert!(app.status.as_ref().is_some_and(|s| s.error));
        assert!(!app.fixes.redetect);
    }
}
