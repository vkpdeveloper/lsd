//! A one-line text field: what was typed, where the cursor sits in it, and
//! the keys that edit it. Every bar and prompt in lsd types through here, so
//! a key added to one is a key added to all of them.
//!
//! The keys are the ones a text field has everywhere else: arrows move a
//! character, Option or Ctrl with an arrow moves a word, Cmd with one goes to
//! the end of the line, and Ctrl-w or Option-Delete removes a word. A
//! terminal that treats Option as Meta (Terminal.app, iTerm2, Ghostty) sends
//! Option-Left as `ESC b`, which arrives as Alt-b, and one that speaks the
//! kitty protocol sends Left with Alt held: both move a word.

use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// What a key did to a field, so a field that narrows a list knows whether to
/// look again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not an editing key; the screen decides what it means.
    Ignored,
    /// Moved the cursor, or had nothing to move over.
    Moved,
    /// Changed the text.
    Edited,
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Field {
    text: String,
    /// A byte offset into `text`, always on a character boundary.
    cursor: usize,
}

impl Field {
    pub fn new(text: &str) -> Field {
        Field {
            text: text.to_string(),
            cursor: text.len(),
        }
    }

    pub fn value(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Where the cursor is, in characters, which is what drawing takes.
    pub fn at(&self) -> usize {
        self.text[..self.cursor].chars().count()
    }

    /// The text as characters, which is what drawing takes.
    pub fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }

    /// Replaces the text, with the cursor at its end.
    pub fn set(&mut self, text: &str) {
        self.text.clear();
        self.text.push_str(text);
        self.cursor = self.text.len();
    }

    /// Puts the cursor `at` characters in.
    pub fn seek(&mut self, at: usize) {
        self.cursor = offset(&self.text, at);
    }

    /// The same, for building one where the cursor goes somewhere other
    /// than the end.
    pub fn seeked(mut self, at: usize) -> Field {
        self.seek(at);
        self
    }

    /// The text before the cursor, which completes a typed path.
    pub fn before(&self) -> &str {
        &self.text[..self.cursor]
    }

    /// Replaces the text before the cursor, leaving the cursor after it.
    pub fn replace_before(&mut self, text: &str) {
        self.text.replace_range(..self.cursor, text);
        self.cursor = text.len();
    }

    /// One key's worth of editing.
    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let cmd = k.modifiers.contains(KeyModifiers::SUPER);
        // Option and Ctrl both cross a word, the one a Mac uses and the one
        // every other system does.
        let word = ctrl || alt;
        match k.code {
            KeyCode::Left if word => self.to(left_word(&self.chars(), self.at())),
            KeyCode::Right if word => self.to(right_word(&self.chars(), self.at())),
            KeyCode::Left if cmd => self.to(0),
            KeyCode::Right if cmd => self.to(usize::MAX),
            KeyCode::Left => self.back_one(),
            KeyCode::Right => self.forward_one(),
            KeyCode::Home => self.to(0),
            KeyCode::End => self.to(usize::MAX),
            KeyCode::Char('a') if ctrl => self.to(0),
            KeyCode::Char('e') if ctrl => self.to(usize::MAX),
            // The readline bindings the same papercut comes from.
            KeyCode::Char('b') if alt => self.to(left_word(&self.chars(), self.at())),
            KeyCode::Char('f') if alt => self.to(right_word(&self.chars(), self.at())),
            KeyCode::Char('u') if ctrl => self.cut(0..self.cursor),
            KeyCode::Char('k') if ctrl => self.cut(self.cursor..self.text.len()),
            KeyCode::Char('w') if ctrl => self.cut_word_back(),
            KeyCode::Backspace if word => self.cut_word_back(),
            KeyCode::Delete if word => {
                let at = offset(&self.text, right_word(&self.chars(), self.at()));
                self.cut(self.cursor..at)
            }
            KeyCode::Backspace if self.cursor > 0 => {
                let from = prev(&self.text, self.cursor);
                self.cut(from..self.cursor)
            }
            KeyCode::Backspace => Outcome::Moved,
            KeyCode::Delete => {
                let to = next(&self.text, self.cursor);
                self.cut(self.cursor..to)
            }
            // Shift is in the character's case.
            KeyCode::Char(c) if !ctrl && !alt && !cmd => {
                self.text.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                Outcome::Edited
            }
            _ => Outcome::Ignored,
        }
    }

    /// The cursor `at` characters in, or at the end.
    fn to(&mut self, at: usize) -> Outcome {
        self.cursor = offset(&self.text, at);
        Outcome::Moved
    }

    fn back_one(&mut self) -> Outcome {
        if let Some((at, _)) = self.text[..self.cursor].char_indices().next_back() {
            self.cursor = at;
        }
        Outcome::Moved
    }

    fn forward_one(&mut self) -> Outcome {
        if let Some(c) = self.text[self.cursor..].chars().next() {
            self.cursor += c.len_utf8();
        }
        Outcome::Moved
    }

    /// Removes the word before the cursor.
    fn cut_word_back(&mut self) -> Outcome {
        let at = offset(&self.text, left_word(&self.chars(), self.at()));
        self.cut(at..self.cursor)
    }

    fn cut(&mut self, range: Range<usize>) -> Outcome {
        if range.is_empty() {
            return Outcome::Moved;
        }
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        Outcome::Edited
    }
}

/// The byte offset of the `at`th character, or the end of `text`.
pub(super) fn offset(text: &str, at: usize) -> usize {
    text.char_indices().nth(at).map_or(text.len(), |(at, _)| at)
}

fn prev(text: &str, at: usize) -> usize {
    text[..at]
        .char_indices()
        .next_back()
        .map_or(0, |(at, _)| at)
}

fn next(text: &str, at: usize) -> usize {
    text[at..]
        .chars()
        .next()
        .map_or(text.len(), |c| at + c.len_utf8())
}

/// The start of the word before `at`: back over spaces and punctuation, then
/// over the letters and digits before them. In `photo.png` that is the `p` of
/// `png` first, then the `p` of `photo`.
pub(super) fn left_word(chars: &[char], at: usize) -> usize {
    let mut at = at.min(chars.len());
    while at > 0 && !chars[at - 1].is_alphanumeric() {
        at -= 1;
    }
    while at > 0 && chars[at - 1].is_alphanumeric() {
        at -= 1;
    }
    at
}

/// The end of the word after `at`: forward over spaces and punctuation, then
/// over the letters and digits after them.
pub(super) fn right_word(chars: &[char], at: usize) -> usize {
    let mut at = at.min(chars.len());
    while at < chars.len() && !chars[at].is_alphanumeric() {
        at += 1;
    }
    while at < chars.len() && chars[at].is_alphanumeric() {
        at += 1;
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn text(name: &str) -> (Vec<char>, usize) {
        (name.chars().collect(), name.chars().count())
    }

    #[test]
    fn words_are_run_of_letters_or_of_punctuation() {
        let (foo_bar, end) = text("foo, bar");
        // Back from the end is the start of `bar`, then of `foo`.
        assert_eq!(left_word(&foo_bar, end), 5);
        assert_eq!(left_word(&foo_bar, 5), 0);
        // Forward from a word's start is its end, then the next one's.
        assert_eq!(right_word(&foo_bar, 0), 3);
        assert_eq!(right_word(&foo_bar, 3), end);
        // Punctuation is crossed on the way, not stopped on.
        let (png, end) = text("photo.png");
        assert_eq!(left_word(&png, end), 6);
        assert_eq!(left_word(&png, 6), 0);
        assert_eq!(right_word(&png, 0), 5);
    }

    #[test]
    fn every_word_start_comes_back_to_itself() {
        for name in [
            "photo.png",
            "  leading space",
            "trailing space  ",
            "a--b",
            "Ärger über alles",
            "one",
            "",
        ] {
            let (chars, end) = text(name);
            for start in 0..end {
                let letters = chars[start].is_alphanumeric();
                if !letters || (start > 0 && chars[start - 1].is_alphanumeric()) {
                    continue;
                }
                let word = right_word(&chars, start);
                assert!(word > start, "{name}: no end for the word at {start}");
                assert_eq!(left_word(&chars, word), start, "{name}: {start}");
            }
            assert_eq!(left_word(&chars, 0), 0);
            assert_eq!(right_word(&chars, end), end);
        }
    }

    #[test]
    fn option_letters_type_nothing() {
        let mut f = Field::new("");
        assert_eq!(f.key(alt(KeyCode::Char('b'))), Outcome::Moved);
        assert_eq!(f.key(alt(KeyCode::Char('f'))), Outcome::Moved);
        assert_eq!(f.value(), "");
        assert_eq!(
            f.key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
            Outcome::Edited
        );
        assert_eq!(f.value(), "b");
    }

    #[test]
    fn cmd_goes_to_the_ends_and_home_and_end_too() {
        let mut f = Field::new("photo.png");
        let cmd = KeyEvent::new(KeyCode::Left, KeyModifiers::SUPER);
        assert_eq!(f.key(cmd), Outcome::Moved);
        assert_eq!(f.at(), 0);
        let cmd = KeyEvent::new(KeyCode::Right, KeyModifiers::SUPER);
        assert_eq!(f.key(cmd), Outcome::Moved);
        assert_eq!(f.at(), 9);
        assert_eq!(f.key(KeyEvent::from(KeyCode::Home)), Outcome::Moved);
        assert_eq!(f.at(), 0);
        assert_eq!(f.key(KeyEvent::from(KeyCode::End)), Outcome::Moved);
        assert_eq!(f.at(), 9);
    }

    #[test]
    fn deleting_a_word_back_leaves_the_rest() {
        for k in [
            ctrl(KeyCode::Char('w')),
            alt(KeyCode::Backspace),
            ctrl(KeyCode::Backspace),
        ] {
            let mut f = Field::new("photo final.png");
            f.seek(11);
            assert_eq!(f.key(k), Outcome::Edited);
            assert_eq!(f.value(), "photo .png");
            assert_eq!(f.at(), 6);
        }
    }

    #[test]
    fn deleting_forward_removes_the_next_word() {
        let mut f = Field::new("photo final.png");
        f.seek(0);
        assert_eq!(f.key(alt(KeyCode::Delete)), Outcome::Edited);
        assert_eq!(f.value(), " final.png");
        assert_eq!(f.at(), 0);
    }

    #[test]
    fn cutting_to_the_ends_leaves_the_cursor_where_it_was() {
        let mut f = Field::new("photo.png");
        f.seek(5);
        assert_eq!(f.key(ctrl(KeyCode::Char('u'))), Outcome::Edited);
        assert_eq!(f.value(), ".png");
        assert_eq!(f.at(), 0);
        assert_eq!(f.key(ctrl(KeyCode::Char('u'))), Outcome::Moved);
        assert_eq!(f.key(ctrl(KeyCode::Char('k'))), Outcome::Edited);
        assert_eq!(f.value(), "");
    }

    #[test]
    fn typing_goes_in_where_the_cursor_is() {
        let mut f = Field::new("phoo.png");
        f.seek(3);
        assert_eq!(f.key(KeyEvent::from(KeyCode::Char('t'))), Outcome::Edited);
        assert_eq!(f.value(), "photo.png");
        assert_eq!(f.at(), 4);
        // Beyond the last character, and on letters that need two bytes.
        f.set("Ärger");
        f.seek(0);
        f.key(KeyEvent::from(KeyCode::Right));
        assert_eq!(f.key(KeyEvent::from(KeyCode::Backspace)), Outcome::Edited);
        assert_eq!(f.value(), "rger");
    }
}
