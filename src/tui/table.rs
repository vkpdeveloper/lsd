//! A CSV or TSV file as a full-screen table: scroll it, sort and search it,
//! change cells and rows, and save it back.
//!
//! The whole file is read into memory. Rows that were not changed are saved
//! as the exact bytes they were read from, so a save touches only the edits.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Widget};

use super::app;
use super::theme::Theme;
use super::ui::{centered, edit_line, fill, help, keys, keys_width, text, text_right};
use crate::fmt;

/// Bigger files open in the default app: the table holds all of it in memory.
pub const MAX_BYTES: u64 = 256 << 20;
/// No column is drawn wider than this. The whole cell shows below the table.
const MAX_COL_W: usize = 40;
const BOM: &[u8] = b"\xEF\xBB\xBF";

const KEYS: &[(&str, &str)] = &[
    ("h j k l", "Move"),
    ("gg  G", "First, last row"),
    ("0  $", "First, last column"),
    ("Ctrl-d  Ctrl-u", "Half page down, up"),
    ("Ctrl-f  Ctrl-b", "Page down, up"),
    ("s", "Sort by column, reverse, off"),
    ("/  n  N", "Search, next, previous"),
    ("Enter  i", "Edit the cell"),
    ("Tab", "Save it, edit the next"),
    ("o  O", "Add a row below, above"),
    ("dd", "Delete the row"),
    ("Ctrl-s", "Save the file"),
    ("?", "These keys"),
    ("q  Esc", "Back"),
];

/// Whether a file opens as a table.
pub fn is_table(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("csv" | "tsv"))
}

struct Row {
    cells: Vec<String>,
    /// Where the row was read from in `Table::bytes`, line ending included.
    /// None once it changes.
    raw: Option<Range<usize>>,
}

impl Row {
    fn cell(&self, c: usize) -> &str {
        self.cells.get(c).map_or("", String::as_str)
    }
}

#[derive(Default)]
pub(super) struct Field {
    pub(super) text: Vec<char>,
    pub(super) cursor: usize,
}

impl Field {
    pub(super) fn new(s: &str) -> Field {
        let text: Vec<char> = s.chars().collect();
        Field {
            cursor: text.len(),
            text,
        }
    }

    pub(super) fn value(&self) -> String {
        self.text.iter().collect()
    }

    pub(super) fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
            KeyCode::Char('u') if ctrl => {
                self.text.drain(..self.cursor);
                self.cursor = 0;
            }
            KeyCode::Char('w') if ctrl => {
                let start = super::input::word_start(&self.text[..self.cursor]);
                self.text.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.text.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            KeyCode::Char(c) if !ctrl => {
                self.text.insert(self.cursor, c);
                self.cursor += 1;
            }
            _ => {}
        }
    }
}

/// What the line under the table is doing.
enum Input {
    None,
    Search(Field),
    Edit(Field),
    /// Leaving with unsaved changes: save, discard or stay.
    Leave,
}

/// What a key asks of the browser.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    /// Back to the browser. `saved` when the file changed, so the folder
    /// shows its new size.
    Leave {
        saved: bool,
    },
}

pub struct Table {
    path: PathBuf,
    name: String,
    delim: u8,
    crlf: bool,
    bom: bool,
    /// The file as last read or saved.
    bytes: Vec<u8>,
    mtime: Option<SystemTime>,
    read_only: Option<&'static str>,
    /// The first row is the header.
    rows: Vec<Row>,
    cols: usize,
    widths: Vec<usize>,
    /// Columns whose filled cells are all numbers: right-aligned, sorted by value.
    numeric: Vec<bool>,
    /// Data rows (indices into `rows`, from 1) in the order shown.
    order: Vec<usize>,
    /// The cursor's row is an index into `order`.
    grid: Grid,
    sort: Option<(usize, bool)>,
    query: String,
    input: Input,
    dirty: bool,
    /// Saving over a file that changed on disk takes a second Ctrl-S.
    overwrite: bool,
    status: Option<(String, bool)>,
    pending: Option<char>,
    /// The keys panel is open.
    keys: bool,
}

impl Table {
    pub fn open(path: &Path) -> Result<Table, String> {
        let meta = fs::metadata(path).map_err(|e| e.to_string())?;
        if meta.len() > MAX_BYTES {
            return Err("Too large to open as a table".into());
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut table = Table::parse(path.to_path_buf(), name, bytes)?;
        table.mtime = meta.modified().ok();
        if meta.permissions().readonly() {
            table.read_only = Some("Read only");
        }
        Ok(table)
    }

    fn parse(path: PathBuf, name: String, bytes: Vec<u8>) -> Result<Table, String> {
        let bom = bytes.starts_with(BOM);
        let start = if bom { BOM.len() } else { 0 };
        let body = &bytes[start..];
        let delim = delimiter(&name, body);
        let crlf = body
            .iter()
            .position(|&b| b == b'\n')
            .is_some_and(|i| i > 0 && body[i - 1] == b'\r');
        let read_only = std::str::from_utf8(body)
            .is_err()
            .then_some("Not UTF-8, read only");

        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delim)
            .from_reader(body);
        let mut record = csv::ByteRecord::new();
        let mut rows = Vec::new();
        let mut at = start;
        loop {
            match reader.read_byte_record(&mut record) {
                Ok(true) => {}
                Ok(false) => break,
                Err(err) => return Err(format!("Not a table: {err}")),
            }
            let mut end = start + reader.position().byte() as usize;
            // The reader stops between the \r and \n of a CRLF ending.
            if bytes[..end].ends_with(b"\r") && bytes.get(end) == Some(&b'\n') {
                end += 1;
            }
            let cells = record
                .iter()
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect();
            rows.push(Row {
                cells,
                raw: Some(at..end),
            });
            at = end;
        }
        // Blank lines after the last row stay with it.
        if let Some(Row { raw: Some(r), .. }) = rows.last_mut() {
            r.end = bytes.len();
        }

        let cols = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
        let mut table = Table {
            path,
            name,
            delim,
            crlf,
            bom,
            bytes,
            mtime: None,
            read_only,
            order: (1..rows.len()).collect(),
            rows,
            cols,
            widths: Vec::new(),
            numeric: Vec::new(),
            grid: Grid::new(),
            sort: None,
            query: String::new(),
            input: Input::None,
            dirty: false,
            overwrite: false,
            status: None,
            pending: None,
            keys: false,
        };
        table.widths = (0..cols).map(|c| table.width_of(c)).collect();
        table.numeric = (0..cols).map(|c| table.is_numeric(c)).collect();
        Ok(table)
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    /// The widest cell, and the header with room for a sort arrow.
    fn width_of(&self, c: usize) -> usize {
        let cells = self
            .rows
            .iter()
            .skip(1)
            .map(|r| fmt::width(&shown(r.cell(c))));
        let header = self
            .rows
            .first()
            .map_or(0, |r| fmt::width(&shown(r.cell(c))) + 2);
        cells.max().unwrap_or(0).max(header).clamp(1, MAX_COL_W)
    }

    fn is_numeric(&self, c: usize) -> bool {
        let mut filled = self.rows[1..]
            .iter()
            .map(|r| r.cell(c))
            .filter(|s| !s.trim().is_empty())
            .peekable();
        filled.peek().is_some() && filled.all(|s| number(s).is_some())
    }

    /// The data row under the cursor, as an index into `rows`.
    fn current(&self) -> Option<usize> {
        self.order.get(self.grid.row).copied()
    }

    // Keys

    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        self.grid.follow = true;
        if self.keys {
            self.keys = false;
            return Outcome::Stay;
        }
        if !matches!(self.input, Input::Leave) {
            self.status = None;
        }
        match &mut self.input {
            Input::Search(field) => {
                match k.code {
                    KeyCode::Enter => {
                        self.query = field.value();
                        self.input = Input::None;
                        self.search(false, false);
                    }
                    KeyCode::Esc => self.input = Input::None,
                    _ => field.key(k),
                }
                return Outcome::Stay;
            }
            Input::Edit(field) => {
                match k.code {
                    KeyCode::Enter | KeyCode::Tab => {
                        let value = field.value();
                        self.input = Input::None;
                        self.set(value);
                        if k.code == KeyCode::Tab && self.grid.col + 1 < self.cols {
                            self.grid.col += 1;
                            self.edit();
                        }
                    }
                    KeyCode::Esc => self.input = Input::None,
                    _ => field.key(k),
                }
                return Outcome::Stay;
            }
            Input::Leave => {
                return match k.code {
                    KeyCode::Char('y') | KeyCode::Enter => {
                        if self.save() {
                            Outcome::Leave { saved: true }
                        } else {
                            self.input = Input::None;
                            Outcome::Stay
                        }
                    }
                    KeyCode::Char('n') => Outcome::Leave { saved: false },
                    _ => {
                        self.input = Input::None;
                        Outcome::Stay
                    }
                };
            }
            Input::None => {}
        }

        let pending = self.pending.take();
        let half = (self.grid.page / 2).max(1) as isize;
        let page = self.grid.page.max(1) as isize;
        use KeyCode::*;
        match (k.code, ctrl, pending) {
            (Char('c'), true, _) | (Char('q'), false, _) | (Esc, _, _) => return self.leave(),
            (Char('s'), true, _) => {
                self.save();
            }
            (Char('j'), false, _) | (Down, _, _) | (Char('n'), true, _) => self.down(1),
            (Char('k'), false, _) | (Up, _, _) | (Char('p'), true, _) => self.down(-1),
            (Char('h'), false, _) | (Left, _, _) | (BackTab, _, _) => {
                self.grid.col = self.grid.col.saturating_sub(1)
            }
            (Char('l'), false, _) | (Right, _, _) | (Tab, _, _) => {
                self.grid.col = (self.grid.col + 1).min(self.cols.saturating_sub(1))
            }
            (Char('0' | '^'), false, _) | (Home, _, _) => self.grid.col = 0,
            (Char('$'), false, _) | (End, _, _) => self.grid.col = self.cols.saturating_sub(1),
            (Char('g'), false, Some('g')) => self.grid.row = 0,
            (Char('G'), false, _) => self.grid.row = self.order.len().saturating_sub(1),
            (Char('d'), true, _) => self.down(half),
            (Char('u'), true, _) => self.down(-half),
            (Char('f'), true, _) | (PageDown, _, _) | (Char(' '), false, _) => self.down(page),
            (Char('b'), true, _) | (PageUp, _, _) => self.down(-page),
            (Char('s'), false, _) => self.cycle_sort(),
            (Char('?'), false, _) => self.keys = true,
            (Char('/'), false, _) => self.input = Input::Search(Field::default()),
            (Char('n'), false, _) => self.search(false, true),
            (Char('N'), false, _) => self.search(true, true),
            (Enter, _, _) | (Char('i'), false, _) => self.edit(),
            (Char('o'), false, _) => self.insert(false),
            (Char('O'), false, _) => self.insert(true),
            (Char('d'), false, Some('d')) => self.delete(),
            (Char(c @ ('g' | 'd')), false, None) => self.pending = Some(c),
            _ => {}
        }
        Outcome::Stay
    }

    /// Returns whether the table changed: the terminal also reports every
    /// move of the pointer, which should not cost a frame.
    pub fn mouse(&mut self, m: MouseEvent) -> bool {
        if self.keys {
            if let MouseEventKind::Down(_) = m.kind {
                self.keys = false;
                return true;
            }
            return false;
        }
        self.grid.follow = false;
        let before = (self.grid.row, self.grid.col);
        match m.kind {
            MouseEventKind::ScrollDown => self.down(3),
            MouseEventKind::ScrollUp => self.down(-3),
            MouseEventKind::ScrollRight => {
                self.grid.col = (self.grid.col + 1).min(self.cols.saturating_sub(1))
            }
            MouseEventKind::ScrollLeft => self.grid.col = self.grid.col.saturating_sub(1),
            MouseEventKind::Down(MouseButton::Left)
                if matches!(self.input, Input::None)
                    && !self.grid.click(m.column, m.row, self.order.len()) =>
            {
                return false;
            }
            _ => {}
        }
        (self.grid.row, self.grid.col) != before
    }

    fn down(&mut self, by: isize) {
        self.grid.down(by, self.order.len());
    }

    fn leave(&mut self) -> Outcome {
        if self.dirty {
            self.input = Input::Leave;
            Outcome::Stay
        } else {
            Outcome::Leave { saved: false }
        }
    }

    fn cycle_sort(&mut self) {
        if self.cols == 0 {
            return;
        }
        let c = self.grid.col;
        self.sort = match self.sort {
            Some((s, false)) if s == c => Some((c, true)),
            Some((s, true)) if s == c => None,
            _ => Some((c, false)),
        };
        self.resort();
    }

    /// Puts the rows in the order `sort` asks for and goes to the first.
    /// Empty cells go last either way; ties keep file order.
    fn resort(&mut self) {
        self.grid.row = 0;
        let rows = &self.rows;
        let all = 1..rows.len();
        self.order = match self.sort {
            None => all.collect(),
            Some((c, desc)) if self.numeric[c] => sorted(
                all.map(|r| (number(rows[r].cell(c)), r)).collect(),
                desc,
                f64::total_cmp,
            ),
            Some((c, desc)) => sorted(
                all.map(|r| {
                    let s = rows[r].cell(c).trim();
                    ((!s.is_empty()).then(|| s.to_lowercase()), r)
                })
                .collect(),
                desc,
                Ord::cmp,
            ),
        };
    }

    // Search

    /// Smart case: lowercase queries ignore case.
    fn matches(&self, cell: &str) -> bool {
        if self.query.is_empty() {
            false
        } else if self.query.chars().any(char::is_uppercase) {
            cell.contains(&self.query)
        } else {
            cell.to_lowercase().contains(&self.query)
        }
    }

    /// Moves to the next cell that matches, reading across then down, from
    /// the cursor (`skip` past it) and wrapping around.
    fn search(&mut self, back: bool, skip: bool) {
        if self.query.is_empty() || self.cols == 0 || self.order.is_empty() {
            return;
        }
        let total = self.order.len() * self.cols;
        let here = self.grid.row * self.cols + self.grid.col;
        let found = (0..total)
            .map(|i| {
                let step = i + usize::from(skip);
                if back {
                    (here + total - step % total) % total
                } else {
                    (here + step) % total
                }
            })
            .find(|&p| self.matches(self.rows[self.order[p / self.cols]].cell(p % self.cols)));
        match found {
            Some(p) => {
                self.grid.row = p / self.cols;
                self.grid.col = p % self.cols;
                if !skip {
                    let count = self.order.iter().fold(0, |n, &r| {
                        n + (0..self.cols)
                            .filter(|&c| self.matches(self.rows[r].cell(c)))
                            .count()
                    });
                    let s = if count == 1 { "" } else { "es" };
                    self.say(format!("{count} match{s}"), false);
                }
            }
            None => self.say(format!("Not found: {}", self.query), true),
        }
    }

    fn say(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error));
    }

    // Changes

    fn writable(&mut self) -> bool {
        match self.read_only {
            Some(why) => {
                self.say(why, true);
                false
            }
            None => true,
        }
    }

    fn edit(&mut self) {
        let Some(r) = self.current() else { return };
        if self.cols == 0 || !self.writable() {
            return;
        }
        self.input = Input::Edit(Field::new(self.rows[r].cell(self.grid.col)));
    }

    /// Sets the cell under the cursor. The order stays as it is until the
    /// next sort, so the row does not jump away while it is being edited.
    fn set(&mut self, value: String) {
        let Some(r) = self.current() else { return };
        let (c, row) = (self.grid.col, &mut self.rows[r]);
        if row.cell(c) == value {
            return;
        }
        if row.cells.len() <= c {
            row.cells.resize(c + 1, String::new());
        }
        let w = fmt::width(&shown(&value)).min(MAX_COL_W);
        row.cells[c] = value;
        row.raw = None;
        self.widths[c] = self.widths[c].max(w);
        self.numeric[c] = self.is_numeric(c);
        self.dirty = true;
    }

    /// Adds an empty row below the cursor, or above, and starts editing it.
    fn insert(&mut self, above: bool) {
        if self.cols == 0 || !self.writable() {
            return;
        }
        let at = match self.current() {
            Some(r) if above => r,
            Some(r) => r + 1,
            None => self.rows.len(),
        };
        self.rows.insert(
            at,
            Row {
                cells: vec![String::new(); self.cols],
                raw: None,
            },
        );
        for r in &mut self.order {
            if *r >= at {
                *r += 1;
            }
        }
        let pos = if above || self.order.is_empty() {
            self.grid.row
        } else {
            self.grid.row + 1
        };
        self.order.insert(pos, at);
        self.grid.row = pos;
        self.grid.col = 0;
        self.dirty = true;
        self.edit();
    }

    fn delete(&mut self) {
        let Some(r) = self.current() else { return };
        if !self.writable() {
            return;
        }
        self.rows.remove(r);
        self.order.remove(self.grid.row);
        for o in &mut self.order {
            if *o > r {
                *o -= 1;
            }
        }
        self.down(0);
        self.dirty = true;
        self.say("Row deleted", false);
    }

    // Saving

    /// The file's new contents, and where each row ended up in them.
    fn contents(&self) -> (Vec<u8>, Vec<Range<usize>>) {
        let mut out = Vec::with_capacity(self.bytes.len());
        if self.bom {
            out.extend_from_slice(BOM);
        }
        let end: &[u8] = if self.crlf { b"\r\n" } else { b"\n" };
        let mut ranges = Vec::with_capacity(self.rows.len());
        for (i, row) in self.rows.iter().enumerate() {
            let start = out.len();
            match &row.raw {
                Some(raw) => out.extend_from_slice(&self.bytes[raw.clone()]),
                None => {
                    let mut w = csv::WriterBuilder::new()
                        .delimiter(self.delim)
                        .terminator(if self.crlf {
                            csv::Terminator::CRLF
                        } else {
                            csv::Terminator::Any(b'\n')
                        })
                        .from_writer(&mut out);
                    // Writing to memory cannot fail.
                    let _ = w.write_record(&row.cells);
                    let _ = w.flush();
                }
            }
            // A last line without an ending gets one when a row follows it.
            if i + 1 < self.rows.len() && !out.ends_with(b"\n") {
                out.extend_from_slice(end);
            }
            ranges.push(start..out.len());
        }
        (out, ranges)
    }

    /// Writes the table back, through a temporary file renamed over the
    /// original so a failed save leaves the old file whole.
    fn save(&mut self) -> bool {
        if !self.writable() {
            return false;
        }
        if !self.dirty {
            self.say("No changes", false);
            return true;
        }
        let now = fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok());
        if now != self.mtime && !self.overwrite {
            self.overwrite = true;
            self.say(
                "The file changed since it was opened. Ctrl-S again to overwrite",
                true,
            );
            return false;
        }
        let (out, ranges) = self.contents();
        match write(&self.path, &out) {
            Ok(mtime) => {
                self.bytes = out;
                for (row, range) in self.rows.iter_mut().zip(ranges) {
                    row.raw = Some(range);
                }
                self.mtime = mtime;
                self.dirty = false;
                self.overwrite = false;
                self.say(format!("Saved {}", self.name), false);
                true
            }
            Err(err) => {
                self.say(format!("Could not save: {err}"), true);
                false
            }
        }
    }

    // Drawing

    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, th: &Theme) {
        Clear.render(area, buf);
        let x = text(buf, area.x + 1, area.y, "▎ ", 2, th.accent);
        let mut about = format!(
            "{} · {}",
            plural(self.order.len(), "row"),
            plural(self.cols, "column")
        );
        if let Some(why) = self.read_only {
            about = format!("{about} · {why}");
        }
        let room = area.right().saturating_sub(x + 2);
        let name = fmt::ellipsize_middle(&self.name, (room / 2) as usize);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut x = text(buf, x, area.y, &name, room, bold);
        if self.dirty {
            x = text(buf, x + 1, area.y, "●", 1, th.accent);
        }
        text(
            buf,
            x + 2,
            area.y,
            &about,
            area.right().saturating_sub(x + 3),
            th.dim,
        );

        self.draw_line(
            buf,
            Rect {
                y: area.bottom() - 1,
                height: 1,
                ..area
            },
            th,
        );

        let grid = Rect {
            y: area.y + 2,
            height: area.height.saturating_sub(4),
            ..area
        };
        if self.rows.is_empty() {
            centered(buf, grid, "Empty file", th.faint);
        } else {
            // Out for the draw, which reads the rest of the table.
            let mut g = std::mem::take(&mut self.grid);
            g.draw(buf, grid, th, self, self.sort);
            self.grid = g;
        }
        if self.keys {
            help(buf, area, KEYS, th);
        }
    }

    /// The bottom line: on the left the field being typed, a message, or the
    /// whole of the cell under the cursor; on the right the keys that apply.
    fn draw_line(&self, buf: &mut Buffer, area: Rect, th: &Theme) {
        let position = format!("Row {} of {}", self.grid.row + 1, self.order.len());
        let pairs: &[(&str, &str)] = match self.input {
            Input::Edit(_) => &[
                ("Enter", "Save cell"),
                ("Tab", "Next cell"),
                ("Esc", "Cancel"),
            ],
            Input::Search(_) => &[("Enter", "Search"), ("Esc", "Cancel")],
            Input::Leave => &[("y", "Save"), ("n", "Discard"), ("Esc", "Stay")],
            Input::None => &[("?", "Keys")],
        };
        let mut right = area.right() - 2 - keys_width(pairs);
        keys(buf, right, area.y, keys_width(pairs), pairs, th);
        if matches!(self.input, Input::None) && !self.order.is_empty() {
            right -= fmt::width(&position) as u16 + 3;
            let x = text(buf, right, area.y, &position, area.width, th.dim);
            text(buf, x, area.y, " · ", 3, th.faint);
        }
        let inner = Rect {
            x: area.x + 2,
            width: right.saturating_sub(area.x + 4),
            ..area
        };
        // A label, then the rest of the line from where it ended.
        let label = |s: &str, style: Style, buf: &mut Buffer| {
            let x = text(buf, inner.x, inner.y, s, inner.width / 3, style);
            Rect {
                x: x + 2,
                width: inner.right().saturating_sub(x + 2),
                ..inner
            }
        };
        match &self.input {
            Input::Search(f) => {
                let field = label("/", th.accent, buf);
                let field = Rect {
                    x: field.x - 1,
                    width: field.width + 1,
                    ..field
                };
                edit_line(buf, field, &f.text, f.cursor, true, Style::new());
            }
            Input::Edit(f) => {
                let style = th.accent.add_modifier(Modifier::BOLD);
                let field = label(&self.header(self.grid.col), style, buf);
                edit_line(buf, field, &f.text, f.cursor, true, Style::new());
            }
            Input::Leave => {
                let ask = format!("Save changes to {}?", self.name);
                text(
                    buf,
                    inner.x,
                    inner.y,
                    &ask,
                    inner.width,
                    Style::new().add_modifier(Modifier::BOLD),
                );
            }
            Input::None => {
                if let Some((msg, error)) = &self.status {
                    let style = if *error { th.error } else { Style::new() };
                    text(buf, inner.x, inner.y, msg, inner.width, style);
                } else if let Some(r) = self.current()
                    && self.cols > 0
                {
                    let field = label(&self.header(self.grid.col), th.dim, buf);
                    let value = shown(self.rows[r].cell(self.grid.col));
                    text(buf, field.x, field.y, &value, field.width, Style::new());
                }
            }
        }
    }

    fn header(&self, c: usize) -> String {
        match self.rows.first().map(|r| r.cell(c).trim()) {
            Some(h) if !h.is_empty() => shown(h).into_owned(),
            _ => format!("Column {}", c + 1),
        }
    }
}

impl Cells for Table {
    fn rows(&self) -> usize {
        self.order.len()
    }

    fn cols(&self) -> usize {
        self.cols
    }

    fn width(&self, c: usize) -> usize {
        self.widths[c]
    }

    fn numeric(&self, c: usize) -> bool {
        self.numeric[c]
    }

    fn title(&self, c: usize) -> Cow<'_, str> {
        shown(self.rows[0].cell(c))
    }

    fn label(&self, row: usize) -> String {
        self.order[row].to_string()
    }

    fn gutter(&self) -> usize {
        (self.rows.len().max(2) - 1).to_string().len()
    }

    fn value(&self, row: usize, c: usize, _: &Theme) -> (Cow<'_, str>, Style) {
        (shown(self.rows[self.order[row]].cell(c)), Style::new())
    }

    fn found(&self, row: usize, c: usize) -> bool {
        self.matches(self.rows[self.order[row]].cell(c))
    }
}

/// What a [`Grid`] shows: a CSV file's rows, or a database's.
pub trait Cells {
    /// Rows, in the order shown.
    fn rows(&self) -> usize;
    fn cols(&self) -> usize;
    /// Columns drawn for `c`, at most [`MAX_COL_W`].
    fn width(&self, c: usize) -> usize;
    /// Right-aligned.
    fn numeric(&self, c: usize) -> bool;
    fn title(&self, c: usize) -> Cow<'_, str>;
    /// Dimmed after the title when there is room, like a column's type.
    fn kind(&self, _c: usize) -> &str {
        ""
    }
    /// The row's number in the gutter.
    fn label(&self, row: usize) -> String;
    /// Digits of the widest label.
    fn gutter(&self) -> usize;
    /// A cell on one line, and its style when it is not selected.
    fn value(&self, row: usize, c: usize, th: &Theme) -> (Cow<'_, str>, Style);
    /// Matches the search.
    fn found(&self, row: usize, c: usize) -> bool;
}

/// The cursor and scroll position of a table on screen, and where its last
/// draw put things. The CSV viewer and the database explorer share it.
#[derive(Default)]
pub struct Grid {
    pub row: usize,
    pub col: usize,
    top: usize,
    left: usize,
    /// The view follows the cursor with a margin. Off after a click, so the
    /// row under the pointer does not move away.
    pub follow: bool,
    /// From the last draw: rows on screen, where the body starts, and the
    /// span of each column drawn, for scrolling and clicks.
    pub page: usize,
    body: Rect,
    spans: Vec<(u16, u16, usize)>,
}

impl Grid {
    pub fn new() -> Grid {
        Grid {
            follow: true,
            page: 1,
            ..Grid::default()
        }
    }

    pub fn down(&mut self, by: isize, rows: usize) {
        let last = rows.saturating_sub(1);
        self.row = self.row.saturating_add_signed(by).min(last);
    }

    /// The first row and the rows on screen at the last draw.
    pub fn shown(&self) -> std::ops::Range<usize> {
        self.top..self.top + self.page
    }

    /// Moves the cursor to the cell under a click. False when the click is
    /// outside the rows.
    pub fn click(&mut self, x: u16, y: u16, rows: usize) -> bool {
        if !self.body.contains(Position::new(x, y)) {
            return false;
        }
        let row = self.top + (y - self.body.y) as usize;
        if row < rows {
            self.row = row;
        }
        if let Some(&(_, _, c)) = self
            .spans
            .iter()
            .find(|(sx, w, _)| (*sx..sx + w).contains(&x))
        {
            self.col = c;
        }
        true
    }

    /// Row numbers, then the table in a frame: the header, a rule, the rows,
    /// and the bottom edge once the last row is on screen. The frame stays
    /// open on the right while columns go on past the window.
    pub fn draw(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        th: &Theme,
        cells: &dyn Cells,
        sort: Option<(usize, bool)>,
    ) {
        let (rows, cols) = (cells.rows(), cells.cols());
        // The frame's top, header, rule and bottom.
        self.page = area.height.saturating_sub(4).max(1) as usize;
        self.row = self.row.min(rows.saturating_sub(1));
        self.col = self.col.min(cols.saturating_sub(1));
        self.top = if self.follow {
            app::follow(self.top, self.row, self.page, rows)
        } else {
            self.top
                .min(self.row)
                .max((self.row + 1).saturating_sub(self.page))
        };

        let gutter = cells.gutter() as u16;
        let left = area.x + gutter + 2;
        let x0 = left + 2;
        let room = area.right().saturating_sub(x0 + 1) as usize;
        // Width of columns `from..=to` drawn side by side.
        let span =
            |from: usize, to: usize| (from..=to).map(|c| cells.width(c) + 3).sum::<usize>() - 3;
        // Scroll sideways until the cursor's column fits, whole if it can.
        if self.col < self.left {
            self.left = self.col;
        }
        while self.left < self.col && span(self.left, self.col) > room {
            self.left += 1;
        }

        self.spans.clear();
        let mut x = x0;
        for c in self.left..cols {
            if x + 1 >= area.right() {
                break;
            }
            let w = (cells.width(c) as u16).min(area.right() - 1 - x);
            self.spans.push((x, w, c));
            x += w + 3;
        }
        let last = self.spans.last().copied();
        let closed = last.is_some_and(|(x, w, c)| {
            c + 1 == cols && w == cells.width(c) as u16 && x + w + 1 < area.right()
        });
        let right = match last {
            Some((x, w, _)) if closed => x + w + 1,
            _ => area.right(),
        };

        let end = (self.top + self.page).min(rows);
        let shown_rows = (end - self.top) as u16;
        let (top_y, head_y, rule_y) = (area.y, area.y + 1, area.y + 2);
        self.body = Rect {
            x: area.x,
            y: area.y + 3,
            width: area.width,
            height: self.page as u16,
        };
        let bottom_y = (end == rows).then_some(self.body.y + shown_rows);

        // The frame's lines.
        let line = |buf: &mut Buffer, y: u16, (l, mid, r): (&str, &str, &str)| {
            let w = right.saturating_sub(left);
            text(buf, left, y, &"─".repeat(w as usize), w, th.faint);
            text(buf, left, y, l, 1, th.faint);
            for &(x, _, _) in self.spans.iter().skip(1) {
                text(buf, x - 2, y, mid, 1, th.faint);
            }
            if closed {
                text(buf, right, y, r, 1, th.faint);
            }
        };
        line(buf, top_y, ("┌", "┬", "┐"));
        line(buf, rule_y, ("├", "┼", "┤"));
        if let Some(y) = bottom_y {
            line(buf, y, ("└", "┴", "┘"));
        }
        let walls = |buf: &mut Buffer, y: u16| {
            text(buf, left, y, "│", 1, th.faint);
            for &(x, _, _) in self.spans.iter().skip(1) {
                text(buf, x - 2, y, "│", 1, th.faint);
            }
            if closed {
                text(buf, right, y, "│", 1, th.faint);
            }
        };

        // The header, with arrows where columns are off screen.
        walls(buf, head_y);
        if self.left > 0 {
            text(buf, left - 2, head_y, "‹", 1, th.dim);
        }
        if !closed {
            text(buf, area.right() - 1, head_y, "›", 1, th.dim);
        }
        for &(x, w, c) in &self.spans {
            let arrow = match sort {
                Some((s, false)) if s == c => " ▲",
                Some((s, true)) if s == c => " ▼",
                _ => "",
            };
            let lw = (w as usize).saturating_sub(fmt::width(arrow));
            let title = fmt::ellipsize_end(&cells.title(c), lw);
            // The type only when it fits whole after the title.
            let kind = cells.kind(c);
            let kind = if !kind.is_empty() && fmt::width(&title) + 1 + fmt::width(kind) <= lw {
                format!(" {kind}")
            } else {
                String::new()
            };
            let style = if c == self.col {
                th.accent
            } else {
                Style::new()
            };
            let style = style.add_modifier(Modifier::BOLD);
            let total = (fmt::width(&title) + fmt::width(&kind) + fmt::width(arrow)) as u16;
            let mut hx = if cells.numeric(c) {
                x + w.saturating_sub(total)
            } else {
                x
            };
            let end = x + w;
            hx = text(buf, hx, head_y, &title, end.saturating_sub(hx), style);
            hx = text(buf, hx, head_y, &kind, end.saturating_sub(hx), th.dim);
            text(buf, hx, head_y, arrow, end.saturating_sub(hx), style);
        }

        // The rows.
        for (i, pos) in (self.top..end).enumerate() {
            let y = self.body.y + i as u16;
            let here = pos == self.row;
            if here {
                fill(
                    buf,
                    Rect::new(left + 1, y, right.saturating_sub(left + 1), 1),
                    th.soft.remove_modifier(Modifier::BOLD),
                );
            }
            walls(buf, y);
            let style = if here {
                th.accent.add_modifier(Modifier::BOLD)
            } else {
                th.faint
            };
            text_right(buf, left - 1, y, &cells.label(pos), style);
            for &(x, w, c) in &self.spans {
                let (value, base) = cells.value(pos, c, th);
                let style = if here && c == self.col {
                    fill(buf, Rect::new(x - 1, y, w + 2, 1), th.sel);
                    th.sel
                        .add_modifier(Modifier::BOLD)
                        .add_modifier(base.add_modifier)
                } else if cells.found(pos, c) {
                    th.accent.add_modifier(Modifier::BOLD)
                } else {
                    base
                };
                let value = fmt::ellipsize_end(&value, w as usize);
                cell(buf, Rect::new(x, y, w, 1), &value, cells.numeric(c), style);
            }
        }
    }
}

/// `s` in a column `area` wide, against its right edge for numbers.
fn cell(buf: &mut Buffer, area: Rect, s: &str, right: bool, style: Style) {
    let w = fmt::width(s) as u16;
    let x = if right {
        area.x + area.width.saturating_sub(w)
    } else {
        area.x
    };
    text(buf, x, area.y, s, area.width, style);
}

/// Writes `bytes` to `path` (through a symlink to its target), keeping its
/// permissions. Returns the new modification time.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<Option<SystemTime>> {
    let real = dunce::canonicalize(path)?;
    let dir = real.parent().unwrap_or(Path::new("/"));
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.lsd-save"));
    let perms = fs::metadata(&real)?.permissions();
    let result = fs::write(&tmp, bytes)
        .and_then(|()| fs::set_permissions(&tmp, perms))
        .and_then(|()| fs::rename(&tmp, &real));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    Ok(fs::metadata(&real).ok().and_then(|m| m.modified().ok()))
}

/// Tabs for .tsv files; otherwise whichever of , ; tab | the first line has most of.
fn delimiter(name: &str, body: &[u8]) -> u8 {
    if name.to_ascii_lowercase().ends_with(".tsv") {
        return b'\t';
    }
    let first = body.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let count = |d: u8| first.iter().filter(|&&b| b == d).count();
    b",;\t|"
        .iter()
        .copied()
        .max_by_key(|&d| (count(d), d == b','))
        .filter(|&d| count(d) > 0)
        .unwrap_or(b',')
}

fn plural(n: usize, what: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {what}{s}")
}

/// A cell's number, if it is one. Words like "inf" do not count.
fn number(s: &str) -> Option<f64> {
    let s = s.trim();
    if !s.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// A cell on one line: line breaks and tabs become spaces.
fn shown(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains(['\n', '\r', '\t']) {
        s.replace(['\n', '\r', '\t'], " ").into()
    } else {
        s.into()
    }
}

/// Row indices ordered by key, rows without one last.
fn sorted<K>(
    mut keyed: Vec<(Option<K>, usize)>,
    desc: bool,
    cmp: impl Fn(&K, &K) -> Ordering,
) -> Vec<usize> {
    keyed.sort_by(|(a, _), (b, _)| match (a, b) {
        (Some(a), Some(b)) if desc => cmp(b, a),
        (Some(a), Some(b)) => cmp(a, b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    keyed.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(src: &str) -> Table {
        Table::parse(
            PathBuf::from("/t.csv"),
            "t.csv".into(),
            src.as_bytes().to_vec(),
        )
        .unwrap()
    }

    fn press(t: &mut Table, keys: &str) {
        for c in keys.chars() {
            let code = match c {
                '\n' => KeyCode::Enter,
                '\x1b' => KeyCode::Esc,
                c => KeyCode::Char(c),
            };
            t.key(KeyEvent::from(code));
        }
    }

    fn saved(t: &Table) -> String {
        String::from_utf8(t.contents().0).unwrap()
    }

    fn column(t: &Table, c: usize) -> Vec<&str> {
        t.order.iter().map(|&r| t.rows[r].cell(c)).collect()
    }

    #[test]
    fn saves_untouched_files_byte_for_byte() {
        for src in [
            "a,b\n1,2\n",
            "\u{feff}name;note\r\nx;\"say \"\"hi\"\"\"\r\n\r\ny;z",
            "a,b\n\"multi\nline\",2\n\n",
            "only,a,header",
        ] {
            assert_eq!(saved(&table(src)), src);
        }
    }

    #[test]
    fn edits_rewrite_only_their_row() {
        let mut t = table("id,name\n1,  'Ann'\n2,\"Bo, B\"\r\n");
        press(&mut t, "jl");
        press(&mut t, "i");
        t.input = Input::Edit(Field::new("Bob, Jr"));
        press(&mut t, "\n");
        assert!(t.dirty());
        assert_eq!(saved(&t), "id,name\n1,  'Ann'\n2,\"Bob, Jr\"\n");
    }

    #[test]
    fn sorts_numbers_by_value_with_empty_cells_last() {
        let mut t = table("n,s\n10,b\n,a\n9,C\n-1,\n");
        assert_eq!(t.numeric, [true, false]);
        press(&mut t, "s");
        assert_eq!(column(&t, 0), ["-1", "9", "10", ""]);
        press(&mut t, "s");
        assert_eq!(column(&t, 0), ["10", "9", "-1", ""]);
        press(&mut t, "s");
        assert_eq!(column(&t, 0), ["10", "", "9", "-1"]);
        // Text ignores case.
        press(&mut t, "ls");
        assert_eq!(column(&t, 1), ["a", "b", "C", ""]);
    }

    #[test]
    fn adds_and_deletes_rows_in_a_sorted_view() {
        let mut t = table("n\n3\n1\n2\n");
        press(&mut t, "s");
        assert_eq!(column(&t, 0), ["1", "2", "3"]);
        // A new row lands under the cursor, in the file right after it.
        press(&mut t, "o");
        t.input = Input::Edit(Field::new("7"));
        press(&mut t, "\n");
        assert_eq!(column(&t, 0), ["1", "7", "2", "3"]);
        assert_eq!(saved(&t), "n\n3\n1\n7\n2\n");
        press(&mut t, "Gdd");
        assert_eq!(column(&t, 0), ["1", "7", "2"]);
        assert_eq!(saved(&t), "n\n1\n7\n2\n");
    }

    #[test]
    fn search_wraps_and_respects_case() {
        let mut t = table("a,b\nfoo,Bar\nbaz,bar\n");
        t.query = "bar".into();
        t.search(false, false);
        assert_eq!((t.grid.row, t.grid.col), (0, 1));
        t.search(false, true);
        assert_eq!((t.grid.row, t.grid.col), (1, 1));
        t.search(false, true);
        assert_eq!((t.grid.row, t.grid.col), (0, 1));
        t.query = "Bar".into();
        t.search(true, true);
        assert_eq!((t.grid.row, t.grid.col), (0, 1));
    }

    #[test]
    fn guesses_the_delimiter() {
        assert_eq!(delimiter("a.csv", b"a;b;c\n1,5;2;3"), b';');
        assert_eq!(delimiter("a.csv", b"a|b\n"), b'|');
        assert_eq!(delimiter("a.csv", b"single\n"), b',');
        assert_eq!(delimiter("a.TSV", b"a,b\n"), b'\t');
    }

    #[test]
    fn saving_asks_twice_when_the_file_changed() {
        let dir = std::env::temp_dir().join(format!("lsd-table-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.csv");
        fs::write(&path, "a\n1\n").unwrap();
        let mut t = Table::open(&path).unwrap();
        press(&mut t, "o");
        t.input = Input::Edit(Field::new("2"));
        press(&mut t, "\n");
        t.mtime = Some(SystemTime::UNIX_EPOCH);
        assert!(!t.save());
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\n1\n");
        assert!(t.save());
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\n1\n2\n");
        assert!(!t.dirty());
        // Leaving after a save needs no question.
        assert_eq!(
            t.key(KeyEvent::from(KeyCode::Char('q'))),
            Outcome::Leave { saved: false }
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
