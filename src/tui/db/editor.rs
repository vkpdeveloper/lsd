//! A small multi-line text editor for SQL, with vim's modes. Typing happens
//! in insert mode, here; `Esc` gives normal and visual mode's keys, in `vim`.

mod vim;

use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// A line and a column, in characters.
pub type Pos = (usize, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Normal,
    /// Selecting from where `v` or `V` was pressed to the cursor, whole
    /// lines with `line`.
    Visual {
        line: bool,
    },
}

pub struct Editor {
    lines: Vec<Vec<char>>,
    pub row: usize,
    /// In characters.
    pub col: usize,
    /// First line on screen, and first column, from the last draw.
    pub top: usize,
    pub left: usize,
    /// Changes with every edit, so whatever is built from the text (its
    /// colors) is built again only when it changed.
    pub version: u64,
    pub mode: Mode,
    /// Normal mode keys typed toward a command that isn't complete yet,
    /// like `d2` or `ci`.
    pending: String,
    /// Where visual mode started.
    anchor: Pos,
    /// The column `j` and `k` keep to, past shorter lines.
    want: Option<usize>,
    /// The last `f`, `t`, `F` or `T`, for `;` and `,`.
    last_find: Option<vim::Find>,
    /// What `d`, `c` and `y` took, for `p`.
    register: Register,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The version when the insert began: one that changed nothing leaves
    /// no undo step.
    insert_from: u64,
}

#[derive(Clone, Default)]
struct Register {
    text: String,
    /// Whole lines, which `p` puts below the cursor's line.
    lines: bool,
}

struct Snapshot {
    lines: Vec<Vec<char>>,
    at: Pos,
}

/// Undo steps kept.
const UNDO: usize = 200;

impl Default for Editor {
    fn default() -> Editor {
        Editor {
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            top: 0,
            left: 0,
            version: 0,
            mode: Mode::Normal,
            pending: String::new(),
            anchor: (0, 0),
            want: None,
            last_find: None,
            register: Register::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            insert_from: 0,
        }
    }
}

impl Editor {
    pub fn text(&self) -> String {
        let lines: Vec<String> = self.lines.iter().map(|l| l.iter().collect()).collect();
        lines.join("\n")
    }

    pub fn lines(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, row: usize) -> &[char] {
        &self.lines[row]
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    /// Replaces all the text, as one undo step, with the cursor at its end.
    pub fn set_text(&mut self, s: &str) {
        self.change();
        self.lines = s.split('\n').map(|l| l.chars().collect()).collect();
        self.row = self.lines.len() - 1;
        self.col = self.lines[self.row].len();
        self.version += 1;
        self.clamp();
    }

    /// The cursor as a byte offset into `text()`.
    pub fn cursor(&self) -> usize {
        self.offset(self.row, self.col)
    }

    pub fn offset(&self, row: usize, col: usize) -> usize {
        let before: usize = self.lines[..row].iter().map(|l| bytes(l) + 1).sum();
        before + bytes(&self.lines[row][..col.min(self.lines[row].len())])
    }

    /// The line and column of a byte offset into `text()`.
    pub fn position(&self, mut at: usize) -> (usize, usize) {
        for (row, line) in self.lines.iter().enumerate() {
            let len = bytes(line);
            if at <= len {
                let mut col = 0;
                let mut b = 0;
                while col < line.len() && b + line[col].len_utf8() <= at {
                    b += line[col].len_utf8();
                    col += 1;
                }
                return (row, col);
            }
            at -= len + 1;
        }
        let row = self.lines.len() - 1;
        (row, self.lines[row].len())
    }

    /// Replaces bytes `range` of `text()` with `with`, and puts the cursor after it.
    pub fn replace(&mut self, range: Range<usize>, with: &str) {
        self.change();
        let mut text = self.text();
        let end = range.start + with.len();
        text.replace_range(range, with);
        self.lines = text.split('\n').map(|l| l.chars().collect()).collect();
        (self.row, self.col) = self.position(end);
        self.version += 1;
        self.clamp();
    }

    pub fn insert(&mut self, c: char) {
        if c == '\n' {
            // A new line keeps the indent of this one.
            let line = &mut self.lines[self.row];
            let rest = line.split_off(self.col);
            let indent: Vec<char> = line.iter().take_while(|c| **c == ' ').copied().collect();
            self.col = indent.len();
            self.row += 1;
            self.lines.insert(self.row, [indent, rest].concat());
        } else {
            self.lines[self.row].insert(self.col, c);
            self.col += 1;
        }
        self.version += 1;
    }

    /// Text pasted in one piece, which goes in as it is in any mode. Outside
    /// insert mode it's one undo step, and the cursor ends on its last character.
    pub fn paste(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .chars()
            .flat_map(|c| match c {
                '\r' => vec!['\n'],
                // SQL needs no tabs, and the drawing assumes there are none.
                '\t' => vec![' ', ' '],
                c if c.is_control() && c != '\n' => vec![],
                c => vec![c],
            })
            .collect();
        let n = text.chars().count();
        if n == 0 {
            return;
        }
        self.pending.clear();
        let at = self.index((self.row, self.col));
        if self.mode == Mode::Insert {
            self.put(at, &text);
            (self.row, self.col) = self.at(at + n);
        } else {
            self.mode = Mode::Normal;
            self.change();
            self.put(at, &text);
            (self.row, self.col) = self.at(at + n - 1);
            self.clamp();
        }
    }

    /// Insert mode's editing and moving keys. False when the key is not one of them.
    pub fn insert_key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let len = self.lines[self.row].len();
        match k.code {
            KeyCode::Left if ctrl || alt => self.word_left(),
            KeyCode::Right if ctrl || alt => self.word_right(),
            KeyCode::Char('b') if alt => self.word_left(),
            KeyCode::Char('f') if alt => self.word_right(),
            KeyCode::Left if self.col > 0 => self.col -= 1,
            KeyCode::Left if self.row > 0 => {
                self.row -= 1;
                self.col = self.lines[self.row].len();
            }
            KeyCode::Right if self.col < len => self.col += 1,
            KeyCode::Right if self.row + 1 < self.lines.len() => {
                self.row += 1;
                self.col = 0;
            }
            KeyCode::Up if self.row > 0 => self.up(1),
            KeyCode::Down if self.row + 1 < self.lines.len() => self.down(1),
            KeyCode::PageUp => self.up(10),
            KeyCode::PageDown => self.down(10),
            KeyCode::Home => self.col = 0,
            KeyCode::Char('a') if ctrl => self.col = 0,
            KeyCode::End => self.col = len,
            KeyCode::Char('e') if ctrl => self.col = len,
            KeyCode::Char('u') if ctrl => {
                self.lines[self.row].drain(..self.col);
                self.col = 0;
                self.version += 1;
            }
            KeyCode::Char('k') if ctrl => {
                if self.col < len {
                    self.lines[self.row].truncate(self.col);
                } else if self.row + 1 < self.lines.len() {
                    let next = self.lines.remove(self.row + 1);
                    self.lines[self.row].extend(next);
                }
                self.version += 1;
            }
            KeyCode::Char('w') if ctrl => {
                let start = crate::tui::input::word_start(&self.lines[self.row][..self.col]);
                if start == self.col && self.col == 0 {
                    self.backspace();
                } else {
                    self.lines[self.row].drain(start..self.col);
                    self.col = start;
                    self.version += 1;
                }
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete if self.col < len => {
                self.lines[self.row].remove(self.col);
                self.version += 1;
            }
            KeyCode::Delete if self.row + 1 < self.lines.len() => {
                let next = self.lines.remove(self.row + 1);
                self.lines[self.row].extend(next);
                self.version += 1;
            }
            KeyCode::Char(c) if !ctrl && !alt => self.insert(c),
            KeyCode::Enter => self.insert('\n'),
            // Two spaces: SQL needs no tabs.
            KeyCode::Tab => {
                self.insert(' ');
                self.insert(' ');
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Delete => {}
            _ => return false,
        }
        true
    }

    /// Starts typing, as `i` does, unless already typing.
    pub fn start_insert(&mut self) {
        if self.mode == Mode::Insert {
            return;
        }
        self.pending.clear();
        self.want = None;
        self.push_undo(self.snapshot());
        self.insert_from = self.version;
        self.mode = Mode::Insert;
    }

    /// Esc: stops typing, ends visual mode, or drops half-typed keys. False
    /// in normal mode with nothing typed, where Esc leaves the editor.
    pub fn escape(&mut self) -> bool {
        match self.mode {
            Mode::Insert => {
                if self.version == self.insert_from {
                    self.undo.pop();
                }
                self.mode = Mode::Normal;
                self.col = self.col.saturating_sub(1);
                self.clamp();
            }
            Mode::Visual { .. } => {
                self.mode = Mode::Normal;
                self.pending.clear();
            }
            Mode::Normal if !self.pending.is_empty() => self.pending.clear(),
            Mode::Normal => return false,
        }
        true
    }

    /// Normal mode keys typed so far, like vim's showcmd.
    pub fn pending(&self) -> &str {
        &self.pending
    }

    /// In visual mode, the first and last positions selected, in order, and
    /// whether whole lines are.
    pub fn selection(&self) -> Option<(Pos, Pos, bool)> {
        let Mode::Visual { line } = self.mode else {
            return None;
        };
        let here = (self.row, self.col);
        Some((self.anchor.min(here), self.anchor.max(here), line))
    }

    fn up(&mut self, n: usize) {
        self.row = self.row.saturating_sub(n);
        self.col = self.col.min(self.lines[self.row].len());
    }

    fn down(&mut self, n: usize) {
        self.row = (self.row + n).min(self.lines.len() - 1);
        self.col = self.col.min(self.lines[self.row].len());
    }

    /// Moves the cursor `n` lines, down when positive, as the mouse wheel does.
    pub fn scroll(&mut self, n: isize) {
        if n < 0 {
            self.up(n.unsigned_abs());
        } else {
            self.down(n as usize);
        }
        self.clamp();
    }

    fn backspace(&mut self) {
        if self.col > 0 {
            self.col -= 1;
            self.lines[self.row].remove(self.col);
        } else if self.row > 0 {
            let line = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.lines[self.row].len();
            self.lines[self.row].extend(line);
        } else {
            return;
        }
        self.version += 1;
    }

    fn word_left(&mut self) {
        let line = &self.lines[self.row];
        let mut c = self.col;
        while c > 0 && !line[c - 1].is_alphanumeric() {
            c -= 1;
        }
        while c > 0 && line[c - 1].is_alphanumeric() {
            c -= 1;
        }
        self.col = c;
    }

    fn word_right(&mut self) {
        let line = &self.lines[self.row];
        let mut c = self.col;
        while c < line.len() && !line[c].is_alphanumeric() {
            c += 1;
        }
        while c < line.len() && line[c].is_alphanumeric() {
            c += 1;
        }
        self.col = c;
    }

    /// Moves the cursor to a line and column on screen. A click ends visual mode.
    pub fn click(&mut self, row: usize, col: usize) {
        if let Mode::Visual { .. } = self.mode {
            self.mode = Mode::Normal;
        }
        self.pending.clear();
        self.row = row.min(self.lines.len() - 1);
        self.col = col.min(self.lines[self.row].len());
        self.clamp();
    }

    pub fn at_first_line(&self) -> bool {
        self.row == 0
    }

    pub fn at_last_line(&self) -> bool {
        self.row + 1 == self.lines.len()
    }

    /// Outside insert mode the cursor sits on a character, not after the last.
    fn clamp(&mut self) {
        let len = self.lines[self.row].len();
        self.col = match self.mode {
            Mode::Insert => self.col.min(len),
            _ => self.col.min(len.saturating_sub(1)),
        };
    }

    // Undo

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            lines: self.lines.clone(),
            at: (self.row, self.col),
        }
    }

    fn push_undo(&mut self, s: Snapshot) {
        if self.undo.len() == UNDO {
            self.undo.remove(0);
        }
        self.undo.push(s);
        self.redo.clear();
    }

    /// Before a change from outside the keys (completion, history): its own
    /// undo step, unless an insert already holds one.
    fn change(&mut self) {
        if self.mode != Mode::Insert {
            self.push_undo(self.snapshot());
        }
    }

    fn restore(&mut self, s: Snapshot) -> Snapshot {
        let now = self.snapshot();
        self.lines = s.lines;
        (self.row, self.col) = s.at;
        self.row = self.row.min(self.lines.len() - 1);
        self.version += 1;
        self.clamp();
        now
    }

    fn undo(&mut self) {
        if let Some(s) = self.undo.pop() {
            let now = self.restore(s);
            self.redo.push(now);
        }
    }

    fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            let now = self.restore(s);
            self.undo.push(now);
        }
    }

    // The text as one run of characters, lines ending in '\n'

    fn chars(&self) -> Vec<char> {
        let mut all = Vec::with_capacity(self.lines.iter().map(|l| l.len() + 1).sum());
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                all.push('\n');
            }
            all.extend_from_slice(line);
        }
        all
    }

    fn index(&self, (row, col): Pos) -> usize {
        let before: usize = self.lines[..row].iter().map(|l| l.len() + 1).sum();
        before + col.min(self.lines[row].len())
    }

    fn at(&self, mut i: usize) -> Pos {
        for (row, line) in self.lines.iter().enumerate() {
            if i <= line.len() {
                return (row, i);
            }
            i -= line.len() + 1;
        }
        let row = self.lines.len() - 1;
        (row, self.lines[row].len())
    }

    fn set_chars(&mut self, all: &[char]) {
        self.lines = all.split(|c| *c == '\n').map(<[char]>::to_vec).collect();
        self.version += 1;
    }

    /// Takes out characters `a..b` and returns them.
    fn cut(&mut self, a: usize, b: usize) -> String {
        let mut all = self.chars();
        let b = b.min(all.len());
        if a >= b {
            return String::new();
        }
        let taken = all.drain(a..b).collect();
        self.set_chars(&all);
        taken
    }

    fn put(&mut self, i: usize, s: &str) {
        let mut all = self.chars();
        let i = i.min(all.len());
        all.splice(i..i, s.chars());
        self.set_chars(&all);
    }
}

fn bytes(line: &[char]) -> usize {
    line.iter().map(|c| c.len_utf8()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_and_positions_agree_across_lines() {
        let mut e = Editor::default();
        e.set_text("select é,\n  x\nfrom t");
        assert_eq!(e.position(e.offset(1, 3)), (1, 3));
        assert_eq!(e.offset(2, 0), "select é,\n  x\n".len());
        e.start_insert();
        e.replace(7..9, "name");
        assert_eq!(e.text(), "select name,\n  x\nfrom t");
        assert_eq!((e.row, e.col), (0, 11));
        e.row = 1;
        e.col = 3;
        e.insert('\n');
        assert_eq!(e.text(), "select name,\n  x\n  \nfrom t");
    }

    #[test]
    fn a_paste_goes_in_whole_and_undoes_in_one_step() {
        let mut e = Editor::default();
        e.set_text("select ;");
        e.paste("a,\r\n\tb");
        assert_eq!(e.text(), "select a,\n  b;", "before the cursor, like P");
        assert_eq!(e.mode, Mode::Normal, "pasting doesn't start typing");
        assert_eq!((e.row, e.col), (1, 2), "on the last character pasted");
        e.undo();
        assert_eq!(e.text(), "select ;");
    }
}
