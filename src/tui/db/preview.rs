//! The preview pane for a database: its tables, their row counts and columns.
//! Reading the header and the schema happens on a thread of its own.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::SystemTime;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::worker::{self, Brief};
use crate::entry::Entry;
use crate::fmt;
use crate::tui::theme::Theme;
use crate::tui::ui::text;
use crate::tui::work::Msg;

/// A file as it is now: a change to it previews it again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

pub enum Look {
    Loading,
    /// Not a database.
    Other,
    Ready(Result<Vec<Brief>, String>),
}

pub struct Previews {
    tx: Sender<Msg>,
    looks: HashMap<Key, Look>,
}

impl Previews {
    pub fn new(tx: Sender<Msg>) -> Previews {
        Previews {
            tx,
            looks: HashMap::new(),
        }
    }

    /// The tables of `e` once they are read, or None while it is not known
    /// to be a database.
    pub fn look(&mut self, e: &Entry) -> Option<&Result<Vec<Brief>, String>> {
        if !super::maybe(e) {
            return None;
        }
        let key = Key {
            path: e.path.clone(),
            size: e.size,
            modified: e.modified,
        };
        if !self.looks.contains_key(&key) {
            if self.looks.len() > 64 {
                self.looks.clear();
            }
            self.looks.insert(key.clone(), Look::Loading);
            let tx = self.tx.clone();
            let k = key.clone();
            std::thread::spawn(move || {
                let look = if super::is_sqlite(&k.path) {
                    Look::Ready(worker::brief(&k.path))
                } else {
                    Look::Other
                };
                let _ = tx.send(Msg::DbPreview(k, look));
            });
        }
        match self.looks.get(&key) {
            Some(Look::Ready(r)) => Some(r),
            _ => None,
        }
    }

    pub fn store(&mut self, key: Key, look: Look) {
        self.looks.insert(key, look);
    }
}

/// Each table on a line with its row count, and its columns under it.
pub fn draw_brief(buf: &mut Buffer, area: Rect, brief: &Result<Vec<Brief>, String>, th: &Theme) {
    let list = match brief {
        Ok(list) => list,
        Err(err) => {
            text(buf, area.x, area.y, err, area.width, th.error);
            return;
        }
    };
    if list.is_empty() {
        text(buf, area.x, area.y, "No tables", area.width, th.faint);
        return;
    }
    let w = area.width as usize;
    let mut y = area.y;
    for (i, b) in list.iter().enumerate() {
        // Leaves the last line to say what did not fit.
        if y + 1 >= area.bottom() && i + 1 < list.len() {
            let more = format!("{} more", list.len() - i);
            text(buf, area.x, y, &more, area.width, th.faint);
            return;
        }
        let rows = match (b.view, b.rows) {
            (true, _) => "view".to_string(),
            (false, Some(n)) => super::count(n),
            (false, None) => String::new(),
        };
        let rw = fmt::width(&rows);
        let name = fmt::ellipsize_end(&b.name, w.saturating_sub(rw + 1));
        text(
            buf,
            area.x,
            y,
            &name,
            area.width,
            Style::new().add_modifier(Modifier::BOLD),
        );
        crate::tui::ui::text_right(buf, area.right(), y, &rows, th.dim);
        y += 1;
        if y < area.bottom() && !b.cols.is_empty() {
            let cols = fmt::ellipsize_end(&b.cols.join(", "), w.saturating_sub(2));
            text(buf, area.x + 2, y, &cols, area.width - 2, th.dim);
            y += 1;
        }
    }
}
