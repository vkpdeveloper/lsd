//! `:fix`: a popup to say what's wrong or missing. It goes through
//! `crate::usage`, with nothing that says who sent it. The popup stays open
//! until it's sent, so a dropped connection doesn't lose what was typed.

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Clear, Widget};

use super::app::{App, Mode};
use super::field::Field;
use super::hints;
use super::theme::Theme;
use super::ui::{edit_line, fill, keys, text};
use super::views::wrap;
use super::work::Msg;
use crate::{fmt, usage};

/// What the `Mode::Feedback` popup holds.
pub struct Prompt {
    field: Field,
    sending: bool,
    /// Why the last try didn't go.
    error: Option<String>,
}

/// Opens the popup, with `text` typed already, as in `:fix previews are blank`.
pub fn open(app: &mut App, text: &str) {
    if !usage::available() {
        return app
            .fail("This build can’t send feedback. Open an issue on github.com/vkpdeveloper/lsd");
    }
    app.mode = Mode::Feedback(Prompt {
        field: Field::new(text),
        sending: false,
        error: None,
    });
}

pub fn key(app: &mut App, k: KeyEvent) {
    let Mode::Feedback(p) = &mut app.mode else {
        return;
    };
    match k.code {
        // It still goes if it was sending, and says so when it has.
        KeyCode::Esc => app.mode = Mode::Normal,
        _ if p.sending => {}
        KeyCode::Enter => {
            let text = p.field.value().trim().to_string();
            if text.is_empty() {
                return;
            }
            p.sending = true;
            p.error = None;
            let tx = app.tx.clone();
            std::thread::spawn(move || {
                let sent = usage::feedback(&text).map_err(|err| err.to_string());
                let _ = tx.send(Msg::Sent(sent));
            });
        }
        _ => {
            p.field.key(k);
        }
    }
}

/// The answer to a send: the popup closes once it went, and stays with the
/// reason when it didn't.
pub fn sent(app: &mut App, result: Result<(), String>) {
    // Closed while it was sending, the popup may be something else by now.
    let waiting = matches!(&app.mode, Mode::Feedback(p) if p.sending);
    match (result, &mut app.mode) {
        (Ok(()), _) => {
            if waiting {
                app.mode = Mode::Normal;
            }
            app.say("Sent. Thanks");
        }
        (Err(why), Mode::Feedback(p)) if waiting => {
            p.sending = false;
            p.error = Some(format!("Couldn’t send: {why}"));
        }
        (Err(why), _) => app.fail(format!("Couldn’t send feedback: {why}")),
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let Mode::Feedback(p) = &app.mode else {
        return;
    };
    let w = area.width.saturating_sub(8).clamp(20, 72).min(area.width);
    let (note, style) = match &p.error {
        _ if p.sending => ("Sending…", th.dim),
        Some(why) => (why.as_str(), th.error),
        None => (
            "Sends this with lsd’s version and your OS, nothing else",
            th.faint,
        ),
    };
    // On a phone it takes two lines, and none of it is cut off.
    let note = wrap(note, w.saturating_sub(4) as usize);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + area.height / 3,
        w,
        3 + note.len() as u16,
    )
    .intersection(area);
    hints::backdrop(buf, area, th);
    Clear.render(rect, buf);
    fill(buf, rect, th.chrome);
    let title = " What should we fix? ";
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(th.faint)
        .title(fmt::ellipsize_end(title, w.saturating_sub(4) as usize))
        .title_style(th.dim)
        .render(rect, buf);
    let inner = rect.inner(Margin::new(2, 1));
    let field = Rect { height: 1, ..inner };
    if p.field.is_empty() {
        let hint = "A bug, or something missing";
        text(buf, field.x, field.y, hint, field.width, th.faint);
    }
    edit_line(
        buf,
        field,
        &p.field.chars(),
        p.field.at(),
        !p.sending,
        Style::new(),
    );
    for (line, y) in note.iter().zip(inner.y + 1..inner.bottom()) {
        text(buf, inner.x, y, line, inner.width, style);
    }
}

pub fn hints(buf: &mut Buffer, x: u16, y: u16, w: u16, app: &App, th: &Theme) {
    let Mode::Feedback(p) = &app.mode else {
        return;
    };
    let pairs: &[(&str, &str)] = if p.sending {
        &[("Esc", "Close")]
    } else {
        &[("Enter", "Send"), ("Esc", "Cancel")]
    };
    keys(buf, x, y, w, pairs, th);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::Sort;
    use crate::fsops::tests::TempDir;

    fn sending(text: &str) -> Prompt {
        Prompt {
            field: Field::new(text),
            sending: true,
            error: None,
        }
    }

    #[test]
    fn a_failed_send_keeps_what_was_typed_and_a_late_one_closes_nothing_else() {
        let tmp = TempDir::new();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut app = App::new(tmp.path().to_path_buf(), None, Sort::default(), false, tx);

        app.mode = Mode::Feedback(sending("previews are blank"));
        sent(&mut app, Err("no connection".into()));
        let Mode::Feedback(p) = &app.mode else {
            panic!("the popup closed");
        };
        assert_eq!(p.field.value(), "previews are blank");
        assert!(!p.sending);
        assert_eq!(p.error.as_deref(), Some("Couldn’t send: no connection"));

        app.mode = Mode::Feedback(sending("previews are blank"));
        sent(&mut app, Ok(()));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.status.as_ref().unwrap().text, "Sent. Thanks");

        // Closed while sending, then the keys screen opened.
        app.mode = Mode::Help;
        sent(&mut app, Ok(()));
        assert!(matches!(app.mode, Mode::Help));
    }
}
