//! A small multi-line text editor for SQL.

use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
}

impl Default for Editor {
    fn default() -> Editor {
        Editor {
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            top: 0,
            left: 0,
            version: 0,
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

    pub fn set_text(&mut self, s: &str) {
        self.lines = s.split('\n').map(|l| l.chars().collect()).collect();
        self.row = self.lines.len() - 1;
        self.col = self.lines[self.row].len();
        self.version += 1;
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
        let mut text = self.text();
        let end = range.start + with.len();
        text.replace_range(range, with);
        self.lines = text.split('\n').map(|l| l.chars().collect()).collect();
        (self.row, self.col) = self.position(end);
        self.version += 1;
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

    /// Editing and moving keys. False when the key is not one of them.
    pub fn key(&mut self, k: KeyEvent) -> bool {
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

    fn up(&mut self, n: usize) {
        self.row = self.row.saturating_sub(n);
        self.col = self.col.min(self.lines[self.row].len());
    }

    fn down(&mut self, n: usize) {
        self.row = (self.row + n).min(self.lines.len() - 1);
        self.col = self.col.min(self.lines[self.row].len());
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

    /// Moves the cursor to a line and column on screen.
    pub fn click(&mut self, row: usize, col: usize) {
        self.row = row.min(self.lines.len() - 1);
        self.col = col.min(self.lines[self.row].len());
    }

    pub fn at_first_line(&self) -> bool {
        self.row == 0
    }

    pub fn at_last_line(&self) -> bool {
        self.row + 1 == self.lines.len()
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
        e.replace(7..9, "name");
        assert_eq!(e.text(), "select name,\n  x\nfrom t");
        assert_eq!((e.row, e.col), (0, 11));
        e.row = 1;
        e.col = 3;
        e.insert('\n');
        assert_eq!(e.text(), "select name,\n  x\n  \nfrom t");
    }
}
