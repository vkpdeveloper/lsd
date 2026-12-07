//! Drawing the explorer: the title, the list of tables, the grid, the SQL
//! editor with its completions, and the line at the bottom.

use std::borrow::Cow;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Widget};
use unicode_width::UnicodeWidthChar;

use super::editor::Mode;
use super::worker::Val;
use super::{Edits, Explorer, Focus, Input, POPUP_ROWS, View};
use crate::fmt;
use crate::tui::table::Cells;
use crate::tui::theme::Theme;
use crate::tui::ui::{centered, edit_line, fill, help, keys, keys_width, text, text_right, vline};

const KEYS: &[(&str, &str)] = &[
    ("h j k l", "Move"),
    ("gg  G", "First, last row"),
    ("0  $", "First, last column"),
    ("Ctrl-d  Ctrl-u", "Half page down, up"),
    ("Ctrl-f  Ctrl-b", "Page down, up"),
    ("J  K", "Next, previous table"),
    ("h", "Tables, from the first column"),
    ("s", "Sort by column, reverse, off"),
    ("/  n  N", "Search, next, previous"),
    ("Enter  i", "Edit the cell"),
    ("Ctrl-n", "Set it to NULL, while editing"),
    ("o", "Add a row"),
    ("dd", "Delete the row, or keep it"),
    ("Ctrl-s", "Save all changes"),
    ("e  E", "SQL editor, hide it"),
    ("Ctrl-r  F5", "Run the statement at the cursor"),
    ("Esc", "Stop typing, then back to rows"),
    ("Enter", "Run, when not typing"),
    ("i a o", "Type, as in vim"),
    ("w b e  f t  %", "Move, as in vim"),
    ("d c y  p  x", "Delete, change, copy, as in vim"),
    ("u  Ctrl-r", "Undo, redo, when not typing"),
    ("v  V", "Select characters, lines"),
    ("Up  Down", "Earlier statements"),
    ("Tab", "Take the completion"),
    ("Ctrl-Space", "Show completions"),
    ("Esc", "Stop the query"),
    ("?", "These keys"),
    ("q  Esc", "Back"),
];

/// A cell on one line: line breaks and tabs become spaces.
pub fn one_line(s: &str) -> Cow<'_, str> {
    if s.contains(['\n', '\r', '\t']) {
        s.replace(['\n', '\r', '\t'], " ").into()
    } else {
        s.into()
    }
}

/// The view on screen with the edits over it, for the grid.
struct Shown<'a> {
    v: &'a View,
    edits: Option<&'a Edits>,
    query: &'a str,
}

impl Shown<'_> {
    fn added(&self) -> &[Vec<Option<Val>>] {
        self.edits.map_or(&[], |e| &e.added)
    }
}

impl Cells for Shown<'_> {
    fn rows(&self) -> usize {
        self.v.len + self.added().len()
    }

    fn cols(&self) -> usize {
        self.v.cols.len()
    }

    fn width(&self, c: usize) -> usize {
        self.v.widths[c]
    }

    fn numeric(&self, c: usize) -> bool {
        self.v.numeric[c]
    }

    fn title(&self, c: usize) -> Cow<'_, str> {
        one_line(&self.v.cols[c].name)
    }

    fn kind(&self, c: usize) -> &str {
        &self.v.cols[c].kind
    }

    fn label(&self, row: usize) -> String {
        if row < self.v.len {
            (row + 1).to_string()
        } else {
            "+".into()
        }
    }

    fn gutter(&self) -> usize {
        self.rows().max(1).to_string().len()
    }

    fn value(&self, row: usize, c: usize, th: &Theme) -> (Cow<'_, str>, Style) {
        if row >= self.v.len {
            return match self
                .added()
                .get(row - self.v.len)
                .and_then(|r| r[c].as_ref())
            {
                Some(v) => shown(v, th.accent, th),
                None => ("default".into(), th.faint.add_modifier(Modifier::ITALIC)),
            };
        }
        let Some(r) = self.v.row(row) else {
            return ("…".into(), th.faint);
        };
        let deleted = self.edits.is_some_and(|e| e.deleted.contains(&r.key));
        let edited = self
            .edits
            .and_then(|e| e.cells.get(&r.key))
            .and_then(|cells| cells.get(&c));
        let (text, style) = match edited {
            Some(v) => shown(v, th.accent, th),
            None => shown(&r.cells[c], Style::new(), th),
        };
        if deleted {
            (text, th.faint.add_modifier(Modifier::CROSSED_OUT))
        } else {
            (text, style)
        }
    }

    fn found(&self, row: usize, c: usize) -> bool {
        !self.query.is_empty()
            && self
                .v
                .row(row)
                .and_then(|r| r.cells.get(c))
                .is_some_and(|v| v.matches(self.query))
    }
}

/// A value on one line. NULL is dim and slanted, so it never looks like
/// text, and a BLOB shows its size.
fn shown<'a>(v: &'a Val, style: Style, th: &Theme) -> (Cow<'a, str>, Style) {
    match v {
        // A pending edit keeps its color, NULL or not.
        Val::Null if style != Style::new() => ("NULL".into(), style.add_modifier(Modifier::ITALIC)),
        Val::Null => ("NULL".into(), th.faint.add_modifier(Modifier::ITALIC)),
        Val::Blob(_) => (v.text(), th.dim.patch(style)),
        Val::Text(s) => (one_line(s), style),
        _ => (v.text(), style),
    }
}

impl Explorer {
    pub fn draw(&mut self, buf: &mut Buffer, area: Rect, th: &Theme) {
        Clear.render(area, buf);
        self.areas = Default::default();
        self.title(buf, Rect { height: 1, ..area }, th);
        let mut body = Rect {
            y: area.y + 2,
            height: area.height.saturating_sub(3),
            ..area
        };
        if let Some(err) = &self.error {
            centered(buf, body, err, th.error);
            self.bottom(
                buf,
                Rect {
                    y: area.bottom() - 1,
                    height: 1,
                    ..area
                },
                th,
            );
            return;
        }
        if self.schema.is_none() {
            centered(buf, body, "Opening", th.faint);
            return;
        }

        // The list, when there is room for it and something in it.
        let objects = self.objects();
        if area.width >= 70 && !objects.is_empty() {
            let widest = objects
                .iter()
                .map(|o| {
                    let n = self
                        .counts
                        .get(&o.name)
                        .map_or(0, |&n| super::count(n).len());
                    fmt::width(&o.name) + n + 4
                })
                .max()
                .unwrap_or(0);
            let w = (widest as u16).clamp(16, area.width / 4);
            let list = Rect { width: w, ..body };
            self.list(buf, list, th);
            body.x += w + 1;
            body.width -= w + 1;
        }

        if self.show_editor {
            let h = (body.height * 2 / 5).clamp(5.min(body.height), 16);
            let editor = Rect {
                y: body.bottom() - h,
                height: h,
                ..body
            };
            body.height -= h;
            self.draw_editor(buf, editor, th);
        }
        self.areas.grid = body;
        self.draw_grid(buf, body, th);
        self.bottom(
            buf,
            Rect {
                y: area.bottom() - 1,
                height: 1,
                ..area
            },
            th,
        );
        if self.show_editor && self.focus == Focus::Editor {
            self.draw_popup(buf, area, th);
        }
        if self.keys {
            help(buf, area, KEYS, th);
        }
        self.request_pages();
    }

    fn title(&self, buf: &mut Buffer, area: Rect, th: &Theme) {
        let x = text(buf, area.x + 1, area.y, "▎ ", 2, th.accent);
        let room = area.right().saturating_sub(x + 2);
        let name = fmt::ellipsize_middle(&self.name, (room / 3) as usize);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut x = text(buf, x, area.y, &name, room, bold);
        let changes: usize = self.edits.values().map(Edits::count).sum();
        if changes > 0 {
            let s = if changes == 1 { "" } else { "s" };
            x = text(buf, x + 1, area.y, "●", 1, th.accent);
            x = text(
                buf,
                x + 1,
                area.y,
                &format!("{changes} change{s}"),
                room,
                th.accent,
            );
        }
        let mut about = Vec::new();
        if let Some(v) = &self.view {
            about.push(one_line(&v.title).into_owned());
            let rows = self.shown_rows();
            match (v.exact, rows) {
                (true, 1) => about.push("1 row".into()),
                (true, n) => about.push(format!("{} rows", super::count(n as u64))),
                (false, n) if n > 1 => about.push(format!("{}+ rows", super::count(n as u64 - 1))),
                (false, _) => {}
            }
            if let Some(why) = v.fixed
                && v.table.is_some()
            {
                about.push(why.into());
            }
        }
        let about = about.join(" · ");
        text(
            buf,
            x + 2,
            area.y,
            &about,
            area.right().saturating_sub(x + 3),
            th.dim,
        );
    }

    fn list(&mut self, buf: &mut Buffer, area: Rect, th: &Theme) {
        self.areas.list = area;
        vline(buf, area.right(), area, th.faint);
        let h = area.height as usize;
        let n = self.objects().len();
        self.pick = self.pick.min(n.saturating_sub(1));
        self.list_top = crate::tui::app::follow(self.list_top, self.pick, h, n);
        let open = self.view.as_ref().and_then(|v| v.table.as_deref());
        for (i, o) in self
            .objects()
            .iter()
            .enumerate()
            .skip(self.list_top)
            .take(h)
        {
            let y = area.y + (i - self.list_top) as u16;
            let row = Rect::new(area.x, y, area.width, 1);
            let here = open == Some(o.name.as_str());
            if i == self.pick && self.focus == Focus::Tables {
                fill(buf, row, th.sel);
            } else if here {
                fill(buf, row, th.soft);
            }
            let count = match self.counts.get(&o.name) {
                Some(&n) => super::count(n),
                None if o.view => "view".into(),
                None => String::new(),
            };
            let cw = fmt::width(&count) as u16;
            let room = area.width.saturating_sub(cw + 3) as usize;
            let style = if here {
                Style::new().add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            let style = if o.view {
                style.add_modifier(Modifier::ITALIC)
            } else {
                style
            };
            text(
                buf,
                area.x + 1,
                y,
                &fmt::ellipsize_end(&o.name, room),
                area.width,
                style,
            );
            text_right(buf, area.right() - 1, y, &count, th.dim);
        }
    }

    fn draw_grid(&mut self, buf: &mut Buffer, area: Rect, th: &Theme) {
        let Some(mut v) = self.view.take() else {
            let msg = if self.objects().is_empty() {
                "No tables yet"
            } else {
                "Pick a table"
            };
            centered(buf, area, msg, th.faint);
            return;
        };
        if v.cols.is_empty() {
            centered(buf, area, "No columns", th.faint);
        } else {
            let edits = v.table.as_ref().and_then(|t| self.edits.get(t));
            let mut g = std::mem::take(&mut v.grid);
            let shown = Shown {
                v: &v,
                edits,
                query: &self.query,
            };
            if self.focus != Focus::Grid {
                // Only the focused pane shows the selection's accent.
                let dim = Theme {
                    chrome: th.chrome,
                    soft: th.soft,
                    stripe: th.stripe,
                    sel: th.soft,
                    accent: th.accent,
                    dim: th.dim,
                    faint: th.faint,
                    error: th.error,
                    add: th.add,
                    del: th.del,
                    parts: th.parts,
                };
                g.draw(buf, area, &dim, &shown, v.sort);
            } else {
                g.draw(buf, area, th, &shown, v.sort);
            }
            if shown.rows() == 0 && v.exact {
                centered(
                    buf,
                    Rect {
                        y: area.y + 3,
                        height: area.height.saturating_sub(3),
                        ..area
                    },
                    "No rows",
                    th.faint,
                );
            }
            v.grid = g;
        }
        self.view = Some(v);
    }

    fn draw_editor(&mut self, buf: &mut Buffer, area: Rect, th: &Theme) {
        self.areas.editor = area;
        let focused = self.focus == Focus::Editor;
        let rule = if focused { th.accent } else { th.faint };
        text(
            buf,
            area.x,
            area.y,
            &"─".repeat(area.width as usize),
            area.width,
            th.faint,
        );
        let label = if self.running {
            " SQL, running "
        } else {
            " SQL "
        };
        text(buf, area.x + 1, area.y, label, area.width, rule);
        if focused {
            // The mode and any half-typed command, where vim shows them.
            let mode = match self.editor.mode {
                Mode::Insert => " INSERT ",
                Mode::Normal => "",
                Mode::Visual { line: false } => " VISUAL ",
                Mode::Visual { line: true } => " VISUAL LINE ",
            };
            let right = area.right().saturating_sub(1);
            text_right(buf, right, area.y, mode, th.accent);
            let pending = self.editor.pending();
            if !pending.is_empty() {
                let right = right.saturating_sub(fmt::width(mode) as u16 + 1);
                text_right(buf, right, area.y, &format!(" {pending} "), Style::new());
            }
        }

        let lines = self.editor.lines();
        let gutter = lines.to_string().len() as u16;
        let body = Rect {
            x: area.x + gutter + 2,
            y: area.y + 1,
            width: area.width.saturating_sub(gutter + 2),
            height: area.height.saturating_sub(1),
        };
        self.areas.text = body;
        if body.width == 0 || body.height == 0 {
            return;
        }
        // Keeps the cursor on screen.
        let (h, w) = (body.height as usize, body.width as usize);
        let e = &mut self.editor;
        e.top = e.top.min(e.row).max((e.row + 1).saturating_sub(h));
        e.left = e.left.min(e.col).max((e.col + 1).saturating_sub(w));

        if self.editor.is_empty() && !focused {
            text(buf, body.x, body.y, "e to write SQL", body.width, th.faint);
            return;
        }
        let version = self.editor.version;
        if self.colored.as_ref().is_none_or(|(v, _)| *v != version) {
            let src = self.editor.text();
            let sql = crate::doc::code::syntax_for_token("sql");
            let lines: Vec<_> = crate::doc::code::highlight(&src, sql).collect();
            self.colored = Some((version, lines));
        }
        let colored = self.colored.as_ref().map_or(&[][..], |(_, l)| l.as_slice());
        let e = &self.editor;
        let sel = e.selection();
        let selected = |row: usize, col: usize| match sel {
            Some((a, b, true)) => (a.0..=b.0).contains(&row),
            Some((a, b, false)) => a <= (row, col) && (row, col) <= b,
            None => false,
        };
        for (i, row) in (e.top..lines).take(h).enumerate() {
            let y = body.y + i as u16;
            let here = row == e.row;
            let num_style = if here && focused { th.dim } else { th.faint };
            text_right(buf, area.x + gutter, y, &(row + 1).to_string(), num_style);
            // Each character with its color, then the error under it.
            let mut chars: Vec<(char, Style)> = Vec::with_capacity(e.line(row).len());
            for span in colored.get(row).into_iter().flatten() {
                chars.extend(span.text.chars().map(|c| (c, span.style)));
            }
            // Coloring turns tabs into spaces; the editor has none, but
            // whatever does not line up falls back to plain text.
            if chars.len() != e.line(row).len() {
                chars = e.line(row).iter().map(|&c| (c, Style::new())).collect();
            }
            if let Some(err) = &self.error_at {
                let mut at = e.offset(row, 0);
                for (c, style) in &mut chars {
                    if err.contains(&at) {
                        *style = th.error.add_modifier(Modifier::UNDERLINED);
                    }
                    at += c.len_utf8();
                }
            }
            let mut x = body.x;
            let mut whole = true;
            for (col, (c, style)) in chars.iter().enumerate().skip(e.left) {
                let cw = c.width().unwrap_or(0) as u16;
                if x + cw > body.right() {
                    whole = false;
                    break;
                }
                let mut style = *style;
                if selected(row, col) {
                    style = style.patch(th.sel);
                }
                if here && col == e.col && focused {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                buf.set_string(x, y, c.to_string(), style);
                x += cw;
            }
            // The line's end, selected or under the cursor.
            let end = Position::new(x, y);
            if whole && x < body.right() && selected(row, chars.len()) {
                buf.set_string(x, y, " ", th.sel);
            }
            if here
                && focused
                && e.col >= chars.len()
                && x < body.right()
                && let Some(cell) = buf.cell_mut(end)
            {
                cell.set_symbol(" ");
                cell.modifier.insert(Modifier::REVERSED);
            }
        }
        if self.editor.is_empty() && focused {
            let tip = match self.editor.mode {
                Mode::Insert => "Ctrl-r runs the statement at the cursor",
                _ => "i to type, Enter runs the statement",
            };
            text(
                buf,
                body.x + 2,
                body.y,
                tip,
                body.width.saturating_sub(2),
                th.faint,
            );
        }
    }

    /// The completions, under the cursor or above it when there is no room.
    fn draw_popup(&mut self, buf: &mut Buffer, area: Rect, th: &Theme) {
        let Some(p) = &self.popup else { return };
        let e = &self.editor;
        let t = self.areas.text;
        if e.row < e.top || e.row >= e.top + t.height as usize {
            return;
        }
        let line = e.line(e.row);
        let (word_row, word_col) = e.position(p.word.start);
        let start = if word_row == e.row { word_col } else { e.col };
        let before: usize = line[e.left.min(start)..start]
            .iter()
            .map(|c| c.width().unwrap_or(0))
            .sum();
        let label_w = p
            .items
            .iter()
            .map(|i| fmt::width(&i.label))
            .max()
            .unwrap_or(0);
        let detail_w = p
            .items
            .iter()
            .map(|i| fmt::width(&i.detail))
            .max()
            .unwrap_or(0);
        let w = ((label_w + detail_w + 5) as u16).min(60).min(area.width);
        let h = p.items.len().min(POPUP_ROWS) as u16;
        let cy = t.y + (e.row - e.top) as u16;
        let y = if cy + 1 + h <= area.bottom().saturating_sub(1) {
            cy + 1
        } else {
            cy.saturating_sub(h)
        };
        let x = (t.x + before as u16)
            .saturating_sub(1)
            .min(area.right().saturating_sub(w));
        let rect = Rect::new(x, y, w, h);
        let top = p.sel.saturating_sub(POPUP_ROWS - 1);
        self.areas.popup = rect;
        self.areas.popup_top = top;
        Clear.render(rect, buf);
        fill(buf, rect, th.chrome);
        for (i, item) in p.items.iter().enumerate().skip(top).take(h as usize) {
            let y = rect.y + (i - top) as u16;
            let row = Rect::new(rect.x, y, rect.width, 1);
            let base = if i == p.sel { th.sel } else { th.chrome };
            fill(buf, row, base);
            let dw = fmt::width(&item.detail) as u16;
            let room = rect.width.saturating_sub(dw + 3);
            let label = fmt::ellipsize_end(&item.label, room as usize);
            text(buf, rect.x + 1, y, &label, room, base);
            text_right(buf, rect.right() - 1, y, &item.detail, base.patch(th.dim));
        }
    }

    /// On the left the field being typed, a message, or the whole cell under
    /// the cursor; on the right the keys that apply.
    fn bottom(&self, buf: &mut Buffer, area: Rect, th: &Theme) {
        let pairs: &[(&str, &str)] = match self.input {
            Input::Edit(_) => &[
                ("Enter", "Save cell"),
                ("Ctrl-n", "NULL"),
                ("Esc", "Cancel"),
            ],
            Input::Search(_) => &[("Enter", "Search"), ("Esc", "Cancel")],
            Input::Leave => &[("y", "Save"), ("n", "Discard"), ("Esc", "Stay")],
            Input::None if self.running => &[("Esc", "Stop")],
            Input::None if self.focus == Focus::Editor => match self.editor.mode {
                Mode::Insert => &[("Ctrl-r", "Run"), ("Esc", "Stop typing")],
                Mode::Normal => &[("Enter", "Run"), ("i", "Type"), ("Esc", "Back to rows")],
                Mode::Visual { .. } => &[
                    ("d", "Delete"),
                    ("y", "Copy"),
                    ("c", "Change"),
                    ("Esc", "Cancel"),
                ],
            },
            Input::None => &[("e", "SQL"), ("?", "Keys")],
        };
        let kw = keys_width(pairs);
        let right = area.right().saturating_sub(2 + kw);
        keys(buf, right, area.y, kw, pairs, th);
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
        let column = self
            .view
            .as_ref()
            .and_then(|v| v.cols.get(v.grid.col))
            .map_or(String::new(), |c| one_line(&c.name).into_owned());
        match &self.input {
            Input::Search(f) => {
                let field = label("/", th.accent, buf);
                let field = Rect {
                    x: field.x - 1,
                    width: field.width + 1,
                    ..field
                };
                edit_line(buf, field, &f.chars(), f.at(), true, Style::new());
            }
            Input::Edit(f) => {
                let field = label(&column, th.accent.add_modifier(Modifier::BOLD), buf);
                edit_line(buf, field, &f.chars(), f.at(), true, Style::new());
            }
            Input::Leave => {
                let n: usize = self.edits.values().map(Edits::count).sum();
                let s = if n == 1 { "" } else { "s" };
                let ask = format!("Save {n} change{s} to {}?", self.name);
                let bold = Style::new().add_modifier(Modifier::BOLD);
                text(buf, inner.x, inner.y, &ask, inner.width, bold);
            }
            Input::None => {
                if let Some((msg, error)) = &self.status {
                    let style = if *error { th.error } else { Style::new() };
                    text(buf, inner.x, inner.y, &one_line(msg), inner.width, style);
                } else if self.running {
                    text(buf, inner.x, inner.y, "Running", inner.width, th.dim);
                } else if self.searching {
                    text(buf, inner.x, inner.y, "Searching", inner.width, th.dim);
                } else if let Some(value) = self.shown_value() {
                    let field = label(&column, th.dim, buf);
                    let (s, style) = shown(&value, Style::new(), th);
                    text(buf, field.x, field.y, &s, field.width, style);
                }
            }
        }
    }

    /// The value under the grid's cursor as it shows, edits included.
    fn shown_value(&self) -> Option<Val> {
        let v = self.view.as_ref()?;
        let (pos, c) = (v.grid.row, v.grid.col);
        if c >= v.cols.len() {
            return None;
        }
        if pos >= v.len {
            let row = self.added(v).get(pos - v.len)?;
            return row[c].clone();
        }
        let row = v.row(pos)?;
        let edited = v
            .table
            .as_ref()
            .and_then(|t| self.edits.get(t))
            .and_then(|e| e.cells.get(&row.key))
            .and_then(|cells| cells.get(&c));
        Some(edited.unwrap_or(&row.cells[c]).clone())
    }
}
