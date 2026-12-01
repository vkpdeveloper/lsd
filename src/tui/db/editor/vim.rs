//! Normal and visual mode: vim's keys over the editor's text.
//!
//! Keys collect in `pending` until they make a command: an optional count,
//! then a move (`3w`), an operator with a move or a text object (`d2w`,
//! `ci(`, `dd`), or a command of its own (`x`, `p`, `o`).

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{Editor, Mode, Pos, Register};

/// Counts stop here, so `99999p` can't stall the window.
const MAX_COUNT: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Find {
    c: char,
    /// `t` and `T`: stop just before it.
    till: bool,
    back: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Delete,
    Change,
    Yank,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Motion {
    Left,
    Right,
    Up,
    Down,
    Word {
        big: bool,
    },
    Back {
        big: bool,
    },
    End {
        big: bool,
    },
    LineStart,
    FirstChar,
    LineEnd,
    /// `gg`, or the line a count names.
    Top,
    /// `G`, or the line a count names.
    Bottom,
    Find(Find),
    /// `;`, and `,` the other way.
    Repeat {
        reverse: bool,
    },
    /// `%`: the bracket matching the one under or after the cursor.
    Match,
    ParaBack,
    ParaNext,
}

/// How an operator takes the text a move went over.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Up to the target, not including it, like `w`.
    Exclusive,
    /// Including the target, like `e`.
    Inclusive,
    /// Whole lines, like `j`.
    Lines,
}

enum Cmd {
    Move(Motion),
    Op(Op, Target),
    /// `r` and the character to put.
    Replace(char),
    /// Visual mode's `i` or `a`: select a text object.
    Select(Object),
    /// A command of its own, like `x` or `p`.
    Key(char),
}

enum Target {
    Motion(Motion),
    Object(Object),
    /// The operator twice: `dd`, `cc`, `yy`.
    Lines,
}

/// `iw`, `a(`, `i'` and the like.
#[derive(Clone, Copy)]
struct Object {
    kind: char,
    inner: bool,
}

/// What visual mode has selected.
#[derive(Clone, Copy)]
enum Sel {
    /// Characters `a..b` of the text.
    Chars(usize, usize),
    Lines(usize, usize),
}

enum Parse {
    More,
    Bad,
    Done(Option<usize>, Cmd),
}

enum Step<T> {
    More,
    Not,
    Is(T),
}

impl Editor {
    /// A key in normal or visual mode.
    pub fn vim_key(&mut self, k: KeyEvent) {
        let ctrl = k
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let c = match k.code {
            KeyCode::Char('r') if ctrl && self.mode == Mode::Normal && self.pending.is_empty() => {
                self.redo();
                return;
            }
            KeyCode::Char(c) if !ctrl => c,
            KeyCode::Left | KeyCode::Backspace => 'h',
            KeyCode::Right => 'l',
            KeyCode::Up => 'k',
            KeyCode::Down => 'j',
            KeyCode::Home => '0',
            KeyCode::End => '$',
            KeyCode::Delete => 'x',
            _ => {
                self.pending.clear();
                return;
            }
        };
        self.pending.push(c);
        let keys: Vec<char> = self.pending.chars().collect();
        let visual = matches!(self.mode, Mode::Visual { .. });
        match parse(&keys, visual) {
            // However long a count gets, a command never needs more keys.
            Parse::More if keys.len() < 16 => return,
            Parse::Done(count, cmd) => {
                self.pending.clear();
                self.exec(count, cmd);
            }
            _ => {}
        }
        self.pending.clear();
    }

    fn exec(&mut self, count: Option<usize>, cmd: Cmd) {
        let n = count.unwrap_or(1);
        if let (Cmd::Key('u'), Mode::Normal) = (&cmd, self.mode) {
            for _ in 0..n {
                self.undo();
            }
            return;
        }
        if !matches!(cmd, Cmd::Move(Motion::Up | Motion::Down)) {
            self.want = None;
        }
        let before = self.version;
        let saved = self.snapshot();
        match cmd {
            Cmd::Move(m) => self.move_to(m, count),
            Cmd::Op(op, target) => self.operate(op, target, count),
            Cmd::Replace(c) => self.replace_chars(c, n),
            Cmd::Select(o) => self.select(o),
            Cmd::Key(c) if self.mode == Mode::Normal => self.normal_key(c, n),
            Cmd::Key(c) => self.visual_key(c),
        }
        if self.mode == Mode::Insert {
            // Typing from here on is part of the same undo step.
            self.push_undo(saved);
            self.insert_from = before;
            self.want = None;
        } else {
            if self.version != before {
                self.push_undo(saved);
            }
            self.clamp();
        }
    }

    fn move_to(&mut self, m: Motion, count: Option<usize>) {
        if let Motion::Find(f) = m {
            self.last_find = Some(f);
        }
        if matches!(m, Motion::Up | Motion::Down) {
            self.want.get_or_insert(self.col);
        }
        if let Some((to, _)) = self.target(m, count, false) {
            (self.row, self.col) = to;
        }
        if m == Motion::LineEnd {
            self.want = Some(usize::MAX);
        }
    }

    /// Where a move lands, or None when it can't move. With `op`, `l` may
    /// go past the last character, so `x` takes it.
    fn target(&self, m: Motion, count: Option<usize>, op: bool) -> Option<(Pos, Kind)> {
        let n = count.unwrap_or(1);
        let (row, col) = (self.row, self.col);
        let len = self.lines[row].len();
        let last = self.lines.len() - 1;
        let first = |r: usize| first_char(&self.lines[r]);
        let want = |r: usize| {
            let end = self.lines[r].len().saturating_sub(1);
            self.want.unwrap_or(col).min(end)
        };
        Some(match m {
            Motion::Left if col > 0 => ((row, col.saturating_sub(n)), Kind::Exclusive),
            Motion::Right if op => ((row, (col + n).min(len)), Kind::Exclusive),
            Motion::Right if col + 1 < len => ((row, (col + n).min(len - 1)), Kind::Exclusive),
            Motion::Up if row > 0 => {
                let r = row.saturating_sub(n);
                ((r, want(r)), Kind::Lines)
            }
            Motion::Down if row < last => {
                let r = (row + n).min(last);
                ((r, want(r)), Kind::Lines)
            }
            Motion::Left | Motion::Right | Motion::Up | Motion::Down => return None,
            Motion::Word { big } | Motion::Back { big } | Motion::End { big } => {
                let all = self.chars();
                let mut i = self.index((row, col));
                for _ in 0..n {
                    i = match m {
                        Motion::Word { .. } => word_next(&all, i, big),
                        Motion::Back { .. } => word_back(&all, i, big),
                        _ => word_end(&all, i, big),
                    };
                }
                let kind = match m {
                    Motion::End { .. } => Kind::Inclusive,
                    _ => Kind::Exclusive,
                };
                (self.at(i), kind)
            }
            Motion::LineStart => ((row, 0), Kind::Exclusive),
            Motion::FirstChar => ((row, first(row)), Kind::Exclusive),
            Motion::LineEnd => {
                let r = (row + n - 1).min(last);
                ((r, self.lines[r].len().saturating_sub(1)), Kind::Inclusive)
            }
            Motion::Top | Motion::Bottom => {
                let r = match (count, m) {
                    (Some(n), _) => (n - 1).min(last),
                    (None, Motion::Top) => 0,
                    _ => last,
                };
                ((r, first(r)), Kind::Lines)
            }
            Motion::Find(f) => return self.find(f, n, false),
            Motion::Repeat { reverse } => {
                let f = self.last_find?;
                let f = Find {
                    back: f.back != reverse,
                    ..f
                };
                return self.find(f, n, true);
            }
            Motion::Match => {
                let line = &self.lines[row];
                let from = (col..len).find(|&j| "()[]{}".contains(line[j]))?;
                let all = self.chars();
                let j = matching(&all, self.index((row, from)))?;
                (self.at(j), Kind::Inclusive)
            }
            Motion::ParaNext => {
                let mut r = row;
                for _ in 0..n {
                    match (r + 1..=last).find(|&r| self.lines[r].is_empty()) {
                        Some(next) => r = next,
                        None => return Some(((last, self.lines[last].len()), Kind::Exclusive)),
                    }
                }
                ((r, 0), Kind::Exclusive)
            }
            Motion::ParaBack => {
                let mut r = row;
                for _ in 0..n {
                    r = (0..r)
                        .rev()
                        .find(|&r| self.lines[r].is_empty())
                        .unwrap_or(0);
                }
                ((r, 0), Kind::Exclusive)
            }
        })
    }

    /// `f`, `t`, `F` and `T` on the cursor's line.
    fn find(&self, f: Find, n: usize, again: bool) -> Option<(Pos, Kind)> {
        let line = &self.lines[self.row];
        let col = self.col;
        // `;` after `t` looks past the character it stopped before.
        let skip = usize::from(f.till && again);
        let j = if f.back {
            (0..col.saturating_sub(skip))
                .rev()
                .filter(|&j| line[j] == f.c)
                .nth(n - 1)?
        } else {
            (col + 1 + skip..line.len())
                .filter(|&j| line[j] == f.c)
                .nth(n - 1)?
        };
        let j = match (f.till, f.back) {
            (true, false) => j - 1,
            (true, true) => j + 1,
            _ => j,
        };
        let kind = if f.back {
            Kind::Exclusive
        } else {
            Kind::Inclusive
        };
        Some(((self.row, j), kind))
    }

    fn operate(&mut self, op: Op, target: Target, count: Option<usize>) {
        let n = count.unwrap_or(1);
        let from = (self.row, self.col);
        let m = match target {
            Target::Lines => {
                let last = (self.row + n - 1).min(self.lines.len() - 1);
                return self.lines_op(op, self.row, last);
            }
            Target::Object(o) => {
                if let Some((a, b)) = self.object(o) {
                    self.chars_op(op, a, b);
                }
                return;
            }
            Target::Motion(m) => m,
        };
        if let Motion::Find(f) = m {
            self.last_find = Some(f);
        }
        let found = match m {
            Motion::Word { big } if op == Op::Change && !self.on_blank() => {
                Some(self.word_end_here(big, n))
            }
            _ => self.target(m, count, true),
        };
        let Some((mut to, kind)) = found else {
            return;
        };
        match kind {
            Kind::Lines => self.lines_op(op, from.0.min(to.0), from.0.max(to.0)),
            Kind::Inclusive => {
                let (a, b) = (from.min(to), from.max(to));
                let past = usize::from(b.1 < self.lines[b.0].len());
                self.chars_op(op, self.index(a), self.index(b) + past);
            }
            Kind::Exclusive => {
                if to.0 > from.0 {
                    let word = matches!(m, Motion::Word { .. });
                    if (word && to.1 <= first_char(&self.lines[to.0])) || to.1 == 0 {
                        // vim's rules: `dw` on a line's last word stops at
                        // its end, and a move to the start of a line stops
                        // at the end of the one before, taking whole lines
                        // when it started at the start of one.
                        let r = to.0 - 1;
                        if !word && from.1 <= first_char(&self.lines[from.0]) {
                            return self.lines_op(op, from.0, r);
                        }
                        to = (r, self.lines[r].len());
                    }
                }
                let (a, b) = (from.min(to), from.max(to));
                self.chars_op(op, self.index(a), self.index(b));
            }
        }
    }

    /// `cw` changes to the end of the word, not up to the next one.
    fn word_end_here(&self, big: bool, n: usize) -> (Pos, Kind) {
        let all = self.chars();
        let mut i = self.index((self.row, self.col));
        for k in 0..n {
            let at_end = i + 1 >= all.len() || class(all[i + 1], big) != class(all[i], big);
            if k > 0 || !at_end {
                i = word_end(&all, i, big);
            }
        }
        (self.at(i), Kind::Inclusive)
    }

    fn on_blank(&self) -> bool {
        self.lines[self.row]
            .get(self.col)
            .is_none_or(|c| c.is_whitespace())
    }

    fn chars_op(&mut self, op: Op, a: usize, b: usize) {
        let text: String = match op {
            Op::Yank => {
                let all = self.chars();
                all[a.min(all.len())..b.min(all.len())].iter().collect()
            }
            _ => self.cut(a, b),
        };
        if !text.is_empty() {
            self.register = Register { text, lines: false };
        }
        (self.row, self.col) = self.at(a);
        if op == Op::Change {
            self.mode = Mode::Insert;
        }
    }

    fn lines_op(&mut self, op: Op, r1: usize, r2: usize) {
        let text: Vec<String> = self.lines[r1..=r2]
            .iter()
            .map(|l| l.iter().collect())
            .collect();
        self.register = Register {
            text: text.join("\n"),
            lines: true,
        };
        match op {
            Op::Yank => self.row = r1,
            Op::Delete => {
                self.lines.drain(r1..=r2);
                if self.lines.is_empty() {
                    self.lines.push(Vec::new());
                }
                self.row = r1.min(self.lines.len() - 1);
                self.col = first_char(&self.lines[self.row]);
                self.version += 1;
            }
            Op::Change => {
                let indent = indent(&self.lines[r1]);
                self.col = indent.len();
                self.lines.splice(r1..=r2, [indent]);
                self.row = r1;
                self.mode = Mode::Insert;
                self.version += 1;
            }
        }
    }

    fn normal_key(&mut self, c: char, n: usize) {
        let row = self.row;
        let len = self.lines[row].len();
        let motion = |m| Target::Motion(m);
        match c {
            'x' => self.operate(Op::Delete, motion(Motion::Right), Some(n)),
            'X' => self.operate(Op::Delete, motion(Motion::Left), Some(n)),
            's' => self.operate(Op::Change, motion(Motion::Right), Some(n)),
            'S' => self.operate(Op::Change, Target::Lines, Some(n)),
            'C' => self.operate(Op::Change, motion(Motion::LineEnd), Some(n)),
            'D' => self.operate(Op::Delete, motion(Motion::LineEnd), Some(n)),
            'Y' => self.operate(Op::Yank, Target::Lines, Some(n)),
            'p' | 'P' => self.put_register(c == 'p', n),
            'J' => self.join(row, n.max(2) - 1),
            '~' => {
                let end = (self.col + n).min(len);
                let a = self.index((row, self.col));
                self.recase(a, a + end - self.col, '~');
                self.col = end;
            }
            'i' => self.mode = Mode::Insert,
            'a' => {
                self.col = (self.col + 1).min(len);
                self.mode = Mode::Insert;
            }
            'I' => {
                self.col = first_char(&self.lines[row]);
                self.mode = Mode::Insert;
            }
            'A' => {
                self.col = len;
                self.mode = Mode::Insert;
            }
            'o' | 'O' => {
                let indent = indent(&self.lines[row]);
                let at = if c == 'o' { row + 1 } else { row };
                self.col = indent.len();
                self.lines.insert(at, indent);
                self.row = at;
                self.version += 1;
                self.mode = Mode::Insert;
            }
            'v' | 'V' => {
                self.anchor = (row, self.col);
                self.mode = Mode::Visual { line: c == 'V' };
            }
            _ => {}
        }
    }

    fn replace_chars(&mut self, c: char, n: usize) {
        let line = &mut self.lines[self.row];
        if self.col + n > line.len() {
            return;
        }
        line[self.col..self.col + n].fill(c);
        self.col += n - 1;
        self.version += 1;
    }

    /// `p` puts what was taken after the cursor, `P` before it: whole lines
    /// below or above the cursor's line.
    fn put_register(&mut self, after: bool, n: usize) {
        let reg = self.register.clone();
        if reg.text.is_empty() && !reg.lines {
            return;
        }
        let sep = if reg.lines { "\n" } else { "" };
        let text = vec![reg.text.as_str(); n].join(sep);
        if reg.lines {
            let at = if after { self.row + 1 } else { self.row };
            let new = text.split('\n').map(|l| l.chars().collect::<Vec<_>>());
            self.lines.splice(at..at, new);
            self.row = at;
            self.col = first_char(&self.lines[at]);
            self.version += 1;
        } else {
            let empty = self.lines[self.row].is_empty();
            let i = self.index((self.row, self.col)) + usize::from(after && !empty);
            self.put(i, &text);
            let k = text.chars().count();
            (self.row, self.col) = if text.contains('\n') {
                self.at(i)
            } else {
                self.at(i + k - 1)
            };
        }
    }

    /// `J`: the next line onto this one, `times` times, with one space between.
    fn join(&mut self, row: usize, times: usize) {
        self.row = row;
        for _ in 0..times {
            if row + 1 >= self.lines.len() {
                break;
            }
            let next = self.lines.remove(row + 1);
            let next: Vec<char> = next.into_iter().skip_while(|c| c.is_whitespace()).collect();
            let line = &mut self.lines[row];
            self.col = line.len();
            let bare = line.is_empty() || line.ends_with(&[' ']);
            if !bare && next.first().is_some_and(|c| *c != ')') {
                line.push(' ');
            }
            line.extend(next);
            self.version += 1;
        }
    }

    /// `~` swaps the case of characters `a..b`, `u` lowers it, `U` raises it.
    fn recase(&mut self, a: usize, b: usize, how: char) {
        let mut all = self.chars();
        let mut changed = false;
        let b = b.min(all.len());
        for c in &mut all[a..b] {
            let to: Vec<char> = match how {
                'u' => c.to_lowercase().collect(),
                'U' => c.to_uppercase().collect(),
                _ if c.is_lowercase() => c.to_uppercase().collect(),
                _ => c.to_lowercase().collect(),
            };
            // Letters whose other case is longer, like ß, stay.
            if let [one] = to[..]
                && one != *c
            {
                *c = one;
                changed = true;
            }
        }
        if changed {
            self.set_chars(&all);
        }
    }

    // Visual mode

    fn selected(&self) -> Option<Sel> {
        let (a, b, line) = self.selection()?;
        Some(if line {
            Sel::Lines(a.0, b.0)
        } else {
            // Through the last character, and the line's end on an empty line.
            let end = (self.index(b) + 1).min(self.chars().len());
            Sel::Chars(self.index(a), end)
        })
    }

    fn visual_key(&mut self, c: char) {
        let Mode::Visual { line } = self.mode else {
            return;
        };
        let Some(sel) = self.selected() else { return };
        match c {
            'o' => {
                let here = (self.row, self.col);
                (self.row, self.col) = self.anchor;
                self.anchor = here;
                return;
            }
            'v' | 'V' => {
                let lines = c == 'V';
                self.mode = if lines == line {
                    Mode::Normal
                } else {
                    Mode::Visual { line: lines }
                };
                return;
            }
            _ => {}
        }
        self.mode = Mode::Normal;
        let (a, b) = match sel {
            Sel::Chars(a, b) => (a, b),
            Sel::Lines(r1, r2) => (self.index((r1, 0)), self.index((r2, self.lines[r2].len()))),
        };
        match (c, sel) {
            ('d' | 'x', Sel::Chars(a, b)) => self.chars_op(Op::Delete, a, b),
            ('d' | 'x', Sel::Lines(r1, r2)) => self.lines_op(Op::Delete, r1, r2),
            ('y', Sel::Chars(a, b)) => self.chars_op(Op::Yank, a, b),
            ('y', Sel::Lines(r1, r2)) => self.lines_op(Op::Yank, r1, r2),
            ('c' | 's', Sel::Chars(a, b)) => self.chars_op(Op::Change, a, b),
            ('c' | 's', Sel::Lines(r1, r2)) => self.lines_op(Op::Change, r1, r2),
            ('J', _) => {
                let (r1, r2) = (self.at(a).0, self.at(b).0);
                self.join(r1, (r2 - r1).max(1));
            }
            ('~' | 'u' | 'U', _) => {
                self.recase(a, b, c);
                (self.row, self.col) = self.at(a);
            }
            ('p' | 'P', sel) => self.put_over(sel),
            _ => self.mode = Mode::Visual { line },
        }
    }

    /// Visual `p`: what was taken replaces the selection.
    fn put_over(&mut self, sel: Sel) {
        let reg = self.register.clone();
        if reg.text.is_empty() && !reg.lines {
            return;
        }
        match sel {
            Sel::Lines(r1, r2) => {
                self.lines_op(Op::Delete, r1, r2);
                let new: Vec<Vec<char>> =
                    reg.text.split('\n').map(|l| l.chars().collect()).collect();
                if self.is_empty() {
                    self.lines = new;
                } else {
                    self.lines.splice(r1..r1, new);
                }
                self.row = r1.min(self.lines.len() - 1);
                self.col = first_char(&self.lines[self.row]);
                self.version += 1;
            }
            Sel::Chars(a, b) => {
                self.chars_op(Op::Delete, a, b);
                let text = if reg.lines {
                    format!("\n{}\n", reg.text)
                } else {
                    reg.text
                };
                self.put(a, &text);
                (self.row, self.col) = self.at((a + text.chars().count()).saturating_sub(1));
            }
        }
    }

    /// Visual `iw`, `a(` and the like select the object.
    fn select(&mut self, o: Object) {
        if let Some((a, b)) = self.object(o)
            && b > a
        {
            self.anchor = self.at(a);
            (self.row, self.col) = self.at(b - 1);
            self.mode = Mode::Visual { line: false };
        }
    }

    // Text objects, as characters `a..b` of the text

    fn object(&self, o: Object) -> Option<(usize, usize)> {
        match o.kind {
            'w' | 'W' => self.word_object(o.kind == 'W', o.inner),
            '\'' | '"' | '`' => self.quote_object(o.kind, o.inner),
            k => {
                let (open, close) = match k {
                    '(' | ')' | 'b' => ('(', ')'),
                    '[' | ']' => ('[', ']'),
                    _ => ('{', '}'),
                };
                let all = self.chars();
                let i = self.index((self.row, self.col));
                let start = if all.get(i) == Some(&open) {
                    i
                } else {
                    unmatched(&all, i, false, open, close)?
                };
                let end = unmatched(&all, start, true, open, close)?;
                Some(if o.inner {
                    (start + 1, end)
                } else {
                    (start, end + 1)
                })
            }
        }
    }

    /// `iw` is the run of word characters, other characters, or white space
    /// under the cursor. `aw` adds the white space after it, or else before it.
    fn word_object(&self, big: bool, inner: bool) -> Option<(usize, usize)> {
        let line = &self.lines[self.row];
        if line.is_empty() {
            return None;
        }
        let col = self.col.min(line.len() - 1);
        let kind = class(line[col], big);
        let run = |mut j: usize, k: u8| {
            while j < line.len() && class(line[j], big) == k {
                j += 1;
            }
            j
        };
        let mut s = col;
        while s > 0 && class(line[s - 1], big) == kind {
            s -= 1;
        }
        let mut e = run(col, kind);
        if !inner {
            if kind == 0 {
                if let Some(&c) = line.get(e) {
                    e = run(e, class(c, big));
                }
            } else if e < line.len() && class(line[e], big) == 0 {
                e = run(e, 0);
            } else {
                while s > 0 && class(line[s - 1], big) == 0 {
                    s -= 1;
                }
            }
        }
        let base = self.index((self.row, 0));
        Some((base + s, base + e))
    }

    /// Quotes pair up from the start of the line; the cursor's pair, or the
    /// next one after it.
    fn quote_object(&self, q: char, inner: bool) -> Option<(usize, usize)> {
        let line = &self.lines[self.row];
        let quotes: Vec<usize> = (0..line.len()).filter(|&j| line[j] == q).collect();
        let (open, close) = quotes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[open, close]| (open, close))
            .find(|&(_, close)| self.col <= close)?;
        let (mut s, mut e) = if inner {
            (open + 1, close)
        } else {
            (open, close + 1)
        };
        if !inner {
            let end = e;
            while e < line.len() && line[e] == ' ' {
                e += 1;
            }
            if e == end {
                while s > 0 && line[s - 1] == ' ' {
                    s -= 1;
                }
            }
        }
        let base = self.index((self.row, 0));
        Some((base + s, base + e))
    }
}

fn parse(keys: &[char], visual: bool) -> Parse {
    let (count, rest) = count(keys);
    let Some((&c, after)) = rest.split_first() else {
        return Parse::More;
    };
    let cmd = match c {
        'd' | 'c' | 'y' if !visual => {
            let op = match c {
                'd' => Op::Delete,
                'c' => Op::Change,
                _ => Op::Yank,
            };
            let (count2, after) = self::count(after);
            let count = match (count, count2) {
                (Some(a), Some(b)) => Some((a * b).min(MAX_COUNT)),
                (a, b) => a.or(b),
            };
            let Some((&m, tail)) = after.split_first() else {
                return Parse::More;
            };
            let target = if m == c {
                Target::Lines
            } else if m == 'i' || m == 'a' {
                match tail.first() {
                    None => return Parse::More,
                    Some(&kind) if is_object(kind) => Target::Object(Object {
                        kind,
                        inner: m == 'i',
                    }),
                    Some(_) => return Parse::Bad,
                }
            } else {
                match motion(after) {
                    Step::Is(m) => Target::Motion(m),
                    Step::More => return Parse::More,
                    Step::Not => return Parse::Bad,
                }
            };
            return Parse::Done(count, Cmd::Op(op, target));
        }
        'r' if !visual => match after.first() {
            None => return Parse::More,
            Some(&with) => Cmd::Replace(with),
        },
        'i' | 'a' if visual => match after.first() {
            None => return Parse::More,
            Some(&kind) if is_object(kind) => Cmd::Select(Object {
                kind,
                inner: c == 'i',
            }),
            Some(_) => return Parse::Bad,
        },
        _ => match motion(rest) {
            Step::Is(m) => Cmd::Move(m),
            Step::More => return Parse::More,
            Step::Not if after.is_empty() && is_key(c, visual) => Cmd::Key(c),
            Step::Not => return Parse::Bad,
        },
    };
    Parse::Done(count, cmd)
}

/// A count before a command. A lone 0 is the move to the line's start.
fn count(keys: &[char]) -> (Option<usize>, &[char]) {
    let digits = keys
        .iter()
        .enumerate()
        .take_while(|&(i, c)| c.is_ascii_digit() && (i > 0 || *c != '0'))
        .count();
    if digits == 0 {
        return (None, keys);
    }
    let n = keys[..digits].iter().fold(0, |n, c| {
        (n * 10 + c.to_digit(10).unwrap_or(0) as usize).min(MAX_COUNT)
    });
    (Some(n), &keys[digits..])
}

fn motion(keys: &[char]) -> Step<Motion> {
    let Some(&c) = keys.first() else {
        return Step::More;
    };
    Step::Is(match c {
        'h' => Motion::Left,
        'l' | ' ' => Motion::Right,
        'j' => Motion::Down,
        'k' => Motion::Up,
        'w' | 'W' => Motion::Word { big: c == 'W' },
        'b' | 'B' => Motion::Back { big: c == 'B' },
        'e' | 'E' => Motion::End { big: c == 'E' },
        '0' => Motion::LineStart,
        '^' => Motion::FirstChar,
        '$' => Motion::LineEnd,
        'G' => Motion::Bottom,
        '%' => Motion::Match,
        '{' => Motion::ParaBack,
        '}' => Motion::ParaNext,
        ';' => Motion::Repeat { reverse: false },
        ',' => Motion::Repeat { reverse: true },
        'g' => match keys.get(1) {
            None => return Step::More,
            Some('g') => Motion::Top,
            Some(_) => return Step::Not,
        },
        'f' | 'F' | 't' | 'T' => match keys.get(1) {
            None => return Step::More,
            Some(&find) => Motion::Find(Find {
                c: find,
                till: matches!(c, 't' | 'T'),
                back: matches!(c, 'F' | 'T'),
            }),
        },
        _ => return Step::Not,
    })
}

fn is_key(c: char, visual: bool) -> bool {
    if visual {
        "dxycsJ~uUpPovV".contains(c)
    } else {
        "xXsSCDYpPJ~uiaIAoOvV".contains(c)
    }
}

fn is_object(c: char) -> bool {
    "wW()b[]{}B'\"`".contains(c)
}

/// 0 for white space, 1 for word characters (or, with `big`, anything
/// else), 2 for the other characters.
fn class(c: char, big: bool) -> u8 {
    if c.is_whitespace() {
        0
    } else if big || c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// At the start of an empty line, which `w` and `b` stop at.
fn empty_line(all: &[char], i: usize) -> bool {
    all.get(i) == Some(&'\n') && (i == 0 || all[i - 1] == '\n')
}

fn word_next(all: &[char], start: usize, big: bool) -> usize {
    let n = all.len();
    let mut i = start;
    if i >= n {
        return n;
    }
    let k = class(all[i], big);
    if k != 0 {
        while i < n && class(all[i], big) == k {
            i += 1;
        }
    }
    while i < n && class(all[i], big) == 0 {
        if i != start && empty_line(all, i) {
            break;
        }
        i += 1;
    }
    i
}

fn word_back(all: &[char], start: usize, big: bool) -> usize {
    if start == 0 || all.is_empty() {
        return 0;
    }
    let mut i = start.min(all.len()) - 1;
    while i > 0 && class(all[i], big) == 0 && !empty_line(all, i) {
        i -= 1;
    }
    let k = class(all[i], big);
    if k != 0 {
        while i > 0 && class(all[i - 1], big) == k {
            i -= 1;
        }
    }
    i
}

fn word_end(all: &[char], start: usize, big: bool) -> usize {
    let n = all.len();
    let mut i = start + 1;
    while i < n && class(all[i], big) == 0 {
        i += 1;
    }
    if i >= n {
        return start;
    }
    let k = class(all[i], big);
    while i + 1 < n && class(all[i + 1], big) == k {
        i += 1;
    }
    i
}

/// The bracket matching the one at `i`.
fn matching(all: &[char], i: usize) -> Option<usize> {
    let (open, close) = match all[i] {
        '(' | ')' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        _ => ('{', '}'),
    };
    unmatched(all, i, all[i] == open, open, close)
}

/// The first `close` after `from` that isn't closing a pair opened after
/// it, or going back, the first such `open` before it.
fn unmatched(all: &[char], from: usize, forward: bool, open: char, close: char) -> Option<usize> {
    let (want, other) = if forward {
        (close, open)
    } else {
        (open, close)
    };
    let mut depth = 0usize;
    let mut check = |j: usize| {
        if all[j] == other {
            depth += 1;
        } else if all[j] == want {
            if depth == 0 {
                return true;
            }
            depth -= 1;
        }
        false
    };
    if forward {
        (from + 1..all.len()).find(|&j| check(j))
    } else {
        (0..from.min(all.len())).rev().find(|&j| check(j))
    }
}

/// Where a line's text starts after its indent, or its end when it's blank.
fn first_char(line: &[char]) -> usize {
    line.iter()
        .position(|c| !c.is_whitespace())
        .unwrap_or(line.len())
}

fn indent(line: &[char]) -> Vec<char> {
    line.iter().take_while(|c| **c == ' ').copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor in normal mode holding `text`, the cursor at `at`.
    fn ed(text: &str, at: Pos) -> Editor {
        let mut e = Editor::default();
        e.set_text(text);
        e.undo.clear();
        (e.row, e.col) = at;
        e
    }

    /// Types keys in whatever mode the editor is in. `<` is Esc and `^` is
    /// Ctrl-r: neither comes up in these tests otherwise.
    fn press(e: &mut Editor, keys: &str) {
        for c in keys.chars() {
            match c {
                '<' => {
                    e.escape();
                }
                '^' => e.vim_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
                c if e.mode == Mode::Insert => {
                    e.insert_key(KeyEvent::from(KeyCode::Char(c)));
                }
                c => e.vim_key(KeyEvent::from(KeyCode::Char(c))),
            }
        }
    }

    fn at(e: &Editor) -> Pos {
        (e.row, e.col)
    }

    #[test]
    fn moves_with_counts() {
        let mut e = ed("select a.id, name from users\nwhere id = 1", (0, 0));
        press(&mut e, "w");
        assert_eq!(at(&e), (0, 7));
        press(&mut e, "4w");
        assert_eq!(at(&e), (0, 13), "a . id , each a word");
        press(&mut e, "e");
        assert_eq!(at(&e), (0, 16));
        press(&mut e, "B");
        assert_eq!(at(&e), (0, 13));
        press(&mut e, "$");
        assert_eq!(at(&e), (0, 27));
        press(&mut e, "j");
        assert_eq!(at(&e), (1, 11), "$ keeps to the end of each line");
        press(&mut e, "0fi");
        assert_eq!(at(&e), (1, 6));
        press(&mut e, ";");
        assert_eq!(at(&e), (1, 6), "no second i on the line");
        press(&mut e, "ggtu");
        assert_eq!(at(&e), (0, 22));
        press(&mut e, "2G^");
        assert_eq!(at(&e), (1, 0));
        press(&mut e, "w");
        assert_eq!(at(&e), (1, 6));
        press(&mut e, "b");
        assert_eq!(at(&e), (1, 0));
        press(&mut e, "b");
        assert_eq!(at(&e), (0, 23), "back over the line break");
    }

    #[test]
    fn operators_follow_vims_rules() {
        let mut e = ed("select name from users", (0, 7));
        press(&mut e, "dw");
        assert_eq!(e.text(), "select from users");
        press(&mut e, "$dw");
        assert_eq!(e.text(), "select from user", "dw on the last character");

        let mut e = ed("select name,\n  nick from t", (0, 7));
        press(&mut e, "dw");
        assert_eq!(e.text(), "select ,\n  nick from t");
        press(&mut e, "dw");
        assert_eq!(
            e.text(),
            "select \n  nick from t",
            "dw stops at the end of the line"
        );

        let mut e = ed("select name from t", (0, 7));
        press(&mut e, "cwnick<");
        assert_eq!(e.text(), "select nick from t", "cw keeps the space after");
        press(&mut e, "0dtf");
        assert_eq!(e.text(), "from t");
        press(&mut e, "D");
        assert_eq!(e.text(), "");

        let mut e = ed("a\nb\nc\nd", (1, 0));
        press(&mut e, "2ddp");
        assert_eq!(e.text(), "a\nd\nb\nc", "lines go below");
        press(&mut e, "ggyyP");
        assert_eq!(e.text(), "a\na\nd\nb\nc");
        press(&mut e, "Gdgg");
        assert_eq!(e.text(), "");
    }

    #[test]
    fn text_objects() {
        let mut e = ed("select count(id, 'a b') from t", (0, 14));
        press(&mut e, "ci(x<");
        assert_eq!(e.text(), "select count(x) from t");
        let mut e = ed("where name = 'a b' and x", (0, 15));
        press(&mut e, "di'");
        assert_eq!(e.text(), "where name = '' and x");
        press(&mut e, "da'");
        assert_eq!(e.text(), "where name = and x", "with the space after");
        press(&mut e, "0wdaw");
        assert_eq!(e.text(), "where = and x");
        press(&mut e, "$ciwy<");
        assert_eq!(e.text(), "where = and y");
        let mut e = ed("(a (b) c)", (0, 0));
        press(&mut e, "%");
        assert_eq!(at(&e), (0, 8));
        press(&mut e, "hhhdi(");
        assert_eq!(e.text(), "(a () c)");
    }

    #[test]
    fn undo_and_redo() {
        let mut e = ed("select a", (0, 7));
        press(&mut e, "ciwname<");
        press(&mut e, "x");
        assert_eq!(e.text(), "select nam");
        press(&mut e, "u");
        assert_eq!(e.text(), "select name");
        press(&mut e, "u");
        assert_eq!(e.text(), "select a", "an insert is one step");
        press(&mut e, "^^");
        assert_eq!(e.text(), "select nam");
        press(&mut e, "i<");
        press(&mut e, "u");
        assert_eq!(e.text(), "select name", "an empty insert leaves no step");
    }

    #[test]
    fn visual_mode() {
        let mut e = ed("select a,\n  b\nfrom t", (0, 7));
        press(&mut e, "vjd");
        assert_eq!(e.text(), "select \nfrom t");
        assert_eq!(e.mode, Mode::Normal);
        press(&mut e, "VyGp");
        assert_eq!(e.text(), "select \nfrom t\nselect ");
        press(&mut e, "kviwU");
        assert_eq!(e.text(), "select \nFROM t\nselect ");
        press(&mut e, "ggyiwjviwp");
        assert_eq!(e.text(), "select \nselect t\nselect ");
    }
}
