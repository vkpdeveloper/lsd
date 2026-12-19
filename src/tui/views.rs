//! The four views (Icons, List, Columns, Gallery), the preview pane and Quick
//! Look. Only visible rows are drawn, and thumbnails are requested for those
//! plus about a page ahead.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Clear, Widget};

use super::app::{self, App, Clip, Hit, Mode};
use super::db;
use super::git;
use super::groups::{Group, Heights, Layout, Row};
use super::tags;
use super::theme::Theme;
use super::ui::{
    Ctx, centered, fill, glyph, glyph_in, keys_at, keys_width, rename_field, text, text_right,
};
use super::work::{Listing, Lookup, PRIO_PREVIEW, PRIO_VISIBLE};
use crate::config::{ColorRows, ColorRules};
use crate::doc::Line;
use crate::entry::{Entry, SortKey};
use crate::fmt;
use crate::git::{Change, Status};
use crate::glyph::{self, Class, Icons};
use crate::meta::{self, Info};
use crate::thumb::{self, Mode as ThumbMode, Thumb};

const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

/// Columns before an item's icon: the selection's edge, then the item's dot.
const GUTTER: u16 = 2;

/// The dot before an item: the accent when marked, green when copied, red
/// when cut. Marks win, as they are what the next command acts on.
struct Dots<'a> {
    marks: &'a HashSet<PathBuf>,
    clip: HashSet<&'a Path>,
    cut: bool,
    accent: Style,
}

impl<'a> Dots<'a> {
    fn new(marks: &'a HashSet<PathBuf>, clip: Option<&'a Clip>, th: &Theme) -> Dots<'a> {
        Dots {
            marks,
            clip: clip
                .iter()
                .flat_map(|c| &c.paths)
                .map(PathBuf::as_path)
                .collect(),
            cut: clip.is_some_and(|c| c.cut),
            accent: th.accent,
        }
    }

    fn get(&self, path: &Path) -> Option<Style> {
        if self.marks.contains(path) {
            Some(self.accent)
        } else if self.clip.contains(path) {
            Some(Style::new().fg(if self.cut { Color::Red } else { Color::Green }))
        } else {
            None
        }
    }
}

/// The gutter at `x`: the selection's accent edge, then the item's dot.
fn gutter(buf: &mut Buffer, x: u16, y: u16, selected: bool, dot: Option<Style>, th: &Theme) {
    // A plain theme's selection is reversed text, which an edge would notch.
    if let (true, Some(bg)) = (selected, th.sel.bg) {
        text(buf, x, y, "▌", 1, th.accent.bg(bg));
    }
    if let Some(dot) = dot {
        text(buf, x + 1, y, "●", 1, dot);
    }
}

/// Columns a name's tag dots take, with the space before them.
fn tags_width(colors: &[crate::tags::Color]) -> u16 {
    if colors.is_empty() {
        0
    } else {
        colors.len() as u16 + 1
    }
}

/// A Nerd Font glyph's color, so folders, code and pictures stand apart at a
/// glance. Emoji bring colors of their own.
fn icon_style(e: &Entry, icons: Icons, th: &Theme) -> Style {
    if icons != Icons::Nerd {
        return Style::new();
    }
    let color = match glyph::class(e) {
        Class::Folder => return th.accent,
        Class::Code => Color::Yellow,
        Class::Image => Color::Green,
        Class::Text | Class::Pdf => Color::Cyan,
        _ if matches!(e.ext().as_str(), "db" | "sqlite" | "sqlite3" | "db3") => Color::Magenta,
        _ => return Style::new(),
    };
    Style::new().fg(color)
}

/// Name and metadata in List and Columns. A selection (including the
/// enclosing folder in Columns) and git dimming take precedence.
fn row_styles(
    th: &Theme,
    mode: ColorRows,
    colors: &ColorRules,
    e: &Entry,
    highlight: Option<Style>,
    dim: bool,
) -> (Style, Style) {
    if let Some(style) = highlight {
        return (style.patch(BOLD), style);
    }
    if dim {
        return (th.dim, th.dim);
    }
    if mode != ColorRows::None
        && let Some(color) = th.file_color(e, colors)
    {
        let name = Style::new().fg(color);
        let details = if mode == ColorRows::Row { name } else { th.dim };
        return (name, details);
    }
    (Style::new(), th.dim)
}

/// What an empty listing says: still loading, nothing matches the filter, or
/// nothing there. Calm and centered, the same in every view.
pub fn empty(buf: &mut Buffer, area: Rect, app: &App, th: &Theme) {
    let msg = if app.is_loading() {
        "Loading"
    } else if !app.filter.is_empty() {
        "No matches"
    } else {
        "Empty folder"
    };
    centered(buf, area, msg, th.faint);
}

/// Icon grid geometry: columns spread across the width like Finder's.
#[derive(Debug, PartialEq, Eq)]
pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    pub tile_w: u16,
}

pub fn grid(width: u16, height: u16, min_tile_w: u16, tile_h: u16) -> Grid {
    let cols = (width / min_tile_w.max(1)).max(1);
    Grid {
        cols: cols as usize,
        rows: (height / tile_h.max(1)).max(1) as usize,
        tile_w: (width / cols).max(1),
    }
}

pub fn icons(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let images = cx.pics.images();
    let (box_w, box_h) = if images {
        (10, cx.pics.square_rows(10))
    } else {
        (2, 1)
    };
    let tile_h = box_h + 3;
    let inner = Rect {
        x: area.x + 1,
        width: area.width.saturating_sub(2),
        ..area
    };
    let g = grid(
        inner.width,
        inner.height,
        if images { 18 } else { 16 },
        tile_h,
    );
    app.grid_cols = g.cols;
    let n = app.visible.len();
    let layout = Layout::new(&app.groups, n, g.cols);
    // A header is its line and a blank one before the pictures.
    let h = Heights {
        head: 2,
        items: tile_h.into(),
    };
    let lines = inner.height.into();
    app.scroll = if app.follow {
        layout.follow(app.scroll, layout.place(app.sel).0, lines, h)
    } else {
        app.scroll.min(layout.last_top(lines, h))
    };
    app.follow = false;
    let fit = layout.fit(app.scroll, lines, h);
    app.page = g.cols * fit;

    // Where each item on screen goes, drawing the headers between them.
    let mut tiles = Vec::new();
    let mut y = inner.y;
    for r in app.scroll..app.scroll + fit {
        match layout.row(r) {
            Some(Row::Head(group)) => {
                heading(buf, Rect { y, ..inner }, group, cx.th);
                y += h.head as u16;
            }
            Some(Row::Items { items, .. }) => {
                for (col, i) in items.enumerate() {
                    let x = inner.x + col as u16 * g.tile_w;
                    tiles.push((i, Rect::new(x, y, g.tile_w, tile_h)));
                }
                y += tile_h;
            }
            None => break,
        }
    }

    let list = app.list.clone();
    let px = cx.pics.px((box_w, box_h));
    let end = tiles.last().map_or(0, |&(i, _)| i + 1);
    let mut field = None;
    let dots = Dots::new(&app.marks, app.clip.as_ref(), cx.th);
    for (i, tile) in tiles {
        let e = &list.entries[app.visible[i]];
        let selected = i == app.sel;
        let th = cx.th;

        let icon = Rect::new(tile.x + (tile.width - box_w) / 2, tile.y, box_w, box_h);
        tile_icon(buf, cx, icon, e, selected, px);
        let look = git::look(cx.git.as_deref(), &e.path);
        tile_marks(buf, icon, dots.get(&e.path), look.badge);

        let label_w = tile.width - 2;
        let y = tile.y + box_h;
        if let Mode::Rename(r) = &app.mode
            && r.path == e.path
        {
            // Like Finder, the field grows past the tile to fit a long name.
            // It is drawn last so the next tiles do not cover it.
            let w = (edit_width(&r.field.chars()) + 3).clamp(label_w, inner.width);
            let x = (tile.x + tile.width / 2)
                .saturating_sub(w / 2)
                .clamp(inner.x, inner.right() - w);
            field = Some(Rect::new(x, y, w, 1));
        } else {
            // Tag dots end the label: after its last line when they fit,
            // else on a line of their own under a one-line name.
            let tagged = app.tags.dots(&e.path);
            let n = tagged.len() as u16;
            let max = label_w as usize - 2;
            let mut lines = fmt::label_lines(&e.name, max);
            let crowded = lines
                .last()
                .is_some_and(|line| fmt::width(line) + tags_width(&tagged) as usize > max);
            if crowded && lines.len() == 1 {
                lines.push(String::new());
            } else if crowded {
                lines[1] = fmt::ellipsize_middle(&lines[1], max - tags_width(&tagged) as usize);
            }
            for (k, line) in lines.iter().enumerate() {
                let text_w = fmt::width(line) as u16;
                let dots_w = if k + 1 == lines.len() && n > 0 {
                    n + u16::from(text_w > 0)
                } else {
                    0
                };
                let w = text_w + dots_w;
                let x = tile.x + (tile.width - w) / 2;
                let y = y + k as u16;
                let style = if selected {
                    fill(buf, Rect::new(x - 1, y, w + 2, 1), th.sel);
                    th.sel.patch(BOLD)
                } else if look.dim {
                    th.dim
                } else {
                    Style::new()
                };
                text(buf, x, y, line, text_w, style);
                if dots_w > 0 {
                    let base = if selected { th.sel } else { Style::new() };
                    tags::dots(buf, x + w - n, y, &tagged, base, th);
                }
            }
        }
        app.hits.push((tile, Hit::Item(i)));
    }
    if let (Some(rect), Mode::Rename(r)) = (field, &app.mode) {
        rename_field(buf, rect, r, cx.th);
    }
    if images {
        for i in end..(end + g.cols * g.rows).min(n) {
            cx.load
                .prefetch(&list.entries[app.visible[i]], px, ThumbMode::Icon);
        }
    }
}

/// A group's header: its name, how many items, then a faint rule to the
/// edge, all on the first line of `area`.
fn heading(buf: &mut Buffer, area: Rect, group: &Group, th: &Theme) {
    let (y, right) = (area.y, area.right());
    let room = |x: u16| right.saturating_sub(x);
    let x = text(
        buf,
        area.x,
        y,
        &group.name,
        room(area.x),
        th.dim.patch(BOLD),
    );
    let x = text(buf, x + 2, y, &group.len.to_string(), room(x + 2), th.faint);
    let rule = "─".repeat(room(x + 1).into());
    text(buf, x + 1, y, &rule, room(x + 1), th.faint);
}

fn edit_width(text: &[char]) -> u16 {
    use unicode_width::UnicodeWidthChar;
    text.iter().map(|c| c.width().unwrap_or(0) as u16).sum()
}

/// An item's picture in an icon box, standing on the label below it like in
/// Finder. A selected item gets a soft surface that hugs the picture.
fn tile_icon(buf: &mut Buffer, cx: &mut Ctx, icon: Rect, e: &Entry, selected: bool, px: u32) {
    let thumb = if cx.pics.images() {
        cx.load.thumb(e, px, ThumbMode::Icon, PRIO_VISIBLE)
    } else {
        Lookup::Failed
    };
    let shape = match &thumb {
        Lookup::Ready(t) => {
            let fit = cx.pics.fit(icon, t);
            Rect {
                y: icon.bottom() - fit.height,
                ..fit
            }
        }
        // A glyph sits in a small box of its own, on the same baseline.
        _ => {
            let (w, h) = (icon.width.min(4), icon.height.min(3));
            Rect::new(icon.x + (icon.width - w) / 2, icon.bottom() - h, w, h)
        }
    };
    let bg = if selected {
        let th = cx.th;
        fill(
            buf,
            Rect {
                x: shape.x - 1,
                width: shape.width + 2,
                ..shape
            },
            th.soft,
        );
        Theme::bg_of(th.soft)
    } else {
        Color::Reset
    };
    match thumb {
        Lookup::Ready(t) if cx.pics.draw(buf, cx.load, shape, &t, bg) => {}
        Lookup::Pending => {}
        _ => {
            glyph_in(buf, shape, e, cx.icons);
            fill(buf, shape, icon_style(e, cx.icons, cx.th));
        }
    }
}

/// A tile's dot before its picture and git badge after it, on the
/// picture's bottom row.
fn tile_marks(buf: &mut Buffer, icon: Rect, dot: Option<Style>, badge: Option<(&str, Style)>) {
    let y = icon.bottom() - 1;
    if let Some(dot) = dot {
        text(buf, icon.x.saturating_sub(2), y, "●", 1, dot);
    }
    if let Some((badge, style)) = badge {
        text(buf, icon.right() + 1, y, badge, 1, style);
    }
}

/// Widths of the list view columns; 0 hides one. Narrow windows drop Kind,
/// then Size, then Date Modified.
#[derive(Debug, PartialEq, Eq)]
pub struct ListCols {
    pub name: u16,
    pub date: u16,
    pub size: u16,
    pub kind: u16,
}

const GAP: u16 = 2;

pub fn list_cols(width: u16) -> ListCols {
    let mut c = ListCols {
        name: 0,
        date: 21,
        size: 10,
        kind: 18,
    };
    let used = |c: &ListCols| {
        [c.date, c.size, c.kind]
            .iter()
            .filter(|&&w| w > 0)
            .map(|w| w + GAP)
            .sum::<u16>()
    };
    for drop in [2, 1, 0] {
        if width.saturating_sub(used(&c)) >= 24 {
            break;
        }
        match drop {
            2 => c.kind = 0,
            0 => c.date = 0,
            _ => c.size = 0,
        }
    }
    c.name = width.saturating_sub(used(&c));
    c
}

pub fn list(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let th = cx.th;
    // Gutter, a space, icon, a space, then the columns, with one column of
    // padding on the right.
    let x0 = area.x + GUTTER + 4;
    let cols = list_cols(area.width.saturating_sub(GUTTER + 5));
    let date_x = x0 + cols.name + GAP;
    let size_x = date_x + if cols.date > 0 { cols.date + GAP } else { 0 };
    let kind_x = size_x + if cols.size > 0 { cols.size + GAP } else { 0 };

    // Header.
    let arrow = |key: SortKey| {
        if app.sort.key != key {
            return "";
        }
        // Name and Kind run A to Z, Date and Size newest and largest first.
        let descending = matches!(key, SortKey::Date | SortKey::Size) != app.sort.reverse;
        if descending { " ▾" } else { " ▴" }
    };
    let y = area.y;
    let head = [
        ("Name", SortKey::Name, x0, cols.name, false),
        ("Date Modified", SortKey::Date, date_x, cols.date, false),
        ("Size", SortKey::Size, size_x, cols.size, true),
        ("Kind", SortKey::Kind, kind_x, cols.kind, false),
    ];
    for (label, key, x, w, right) in head {
        if w == 0 {
            continue;
        }
        let s = format!("{label}{}", arrow(key));
        if right {
            text_right(buf, x + w, y, &s, th.faint);
        } else {
            text(buf, x, y, &s, w, th.faint);
        }
        app.hits.push((Rect::new(x, y, w, 1), Hit::Sort(key)));
    }

    let body = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    let page = body.height as usize;
    let n = app.visible.len();
    app.page = page;
    let layout = Layout::new(&app.groups, n, 1);
    let h = Heights { head: 1, items: 1 };
    app.scroll = if app.follow {
        layout.follow(app.scroll, layout.place(app.sel).0, page, h)
    } else {
        app.scroll.min(layout.last_top(page, h))
    };
    app.follow = false;

    let list = app.list.clone();
    let images = cx.pics.images();
    let px = cx.pics.px((2, 1));
    let dots = Dots::new(&app.marks, app.clip.as_ref(), th);
    let mut end = 0;
    for r in 0..page {
        let row = Rect::new(area.x, body.y + r as u16, area.width, 1);
        // A header lines up with the icons; each group's stripes start
        // afresh under it.
        let (i, nth) = match layout.row(app.scroll + r) {
            Some(Row::Items { items, nth }) => (items.start, nth),
            Some(Row::Head(group)) => {
                let x = area.x + GUTTER + 1;
                let at = Rect::new(x, row.y, area.right().saturating_sub(x + 1), 1);
                heading(buf, at, group, th);
                continue;
            }
            None => break,
        };
        end = i + 1;
        let e = &list.entries[app.visible[i]];
        let selected = i == app.sel;
        // Stripes end with the items, so the space below stays plain.
        let surface = if selected {
            th.sel
        } else if nth % 2 == 1 {
            th.stripe
        } else {
            Style::new()
        };
        fill(buf, row, surface);
        let look = git::look(cx.git.as_deref(), &e.path);
        let (name_style, details) = row_styles(
            th,
            app.prefs.color_rows,
            &app.colors,
            e,
            selected.then_some(th.sel),
            look.dim,
        );
        let y = row.y;
        gutter(buf, area.x, y, selected, dots.get(&e.path), th);
        let bg = Theme::bg_of(surface);
        small_icon(buf, cx, area.x + GUTTER + 1, y, e, bg, PRIO_VISIBLE);

        match &app.mode {
            Mode::Rename(rn) if rn.path == e.path => {
                rename_field(buf, Rect::new(x0 - 1, y, cols.name + 2, 1), rn, th);
            }
            _ => {
                let tagged = app.tags.dots(&e.path);
                let room = cols
                    .name
                    .saturating_sub(if look.badge.is_some() { 2 } else { 0 })
                    .saturating_sub(tags_width(&tagged));
                let name = fmt::ellipsize_middle(&e.name, room as usize);
                let mut end = text(buf, x0, y, &name, room, name_style);
                if let Some((badge, style)) = look.badge {
                    end = text(buf, end + 1, y, badge, 1, style);
                }
                let base = if selected { th.sel } else { Style::new() };
                tags::dots(buf, end + 1, y, &tagged, base, th);
            }
        }
        if cols.date > 0 {
            let date = e.modified.map(fmt::date).unwrap_or_else(|| "--".into());
            text(buf, date_x, y, &date, cols.date, details);
        }
        if cols.size > 0 {
            let size = match (e.is_dir, app.sizes.get(e)) {
                (false, _) => fmt::size(e.size),
                (true, Some(total)) => fmt::size(total.bytes),
                (true, None) => "--".into(),
            };
            text_right(buf, size_x + cols.size, y, &size, details);
        }
        if cols.kind > 0 {
            let kind = fmt::ellipsize_end(&meta::kind(e), cols.kind as usize);
            text(buf, kind_x, y, &kind, cols.kind, details);
        }
        app.hits.push((row, Hit::Item(i)));
    }
    if images {
        for i in end..(end + page).min(n) {
            cx.load
                .prefetch(&list.entries[app.visible[i]], px, ThumbMode::Icon);
        }
    }
}

/// A one-row icon two columns wide: a tiny thumbnail, or a glyph.
fn small_icon(buf: &mut Buffer, cx: &mut Ctx, x: u16, y: u16, e: &Entry, bg: Color, prio: u8) {
    if cx.pics.images() {
        let px = cx.pics.px((2, 1));
        match cx.load.thumb(e, px, ThumbMode::Icon, prio) {
            Lookup::Ready(t) => {
                let rect = cx.pics.fit(Rect::new(x, y, 2, 1), &t);
                if cx.pics.draw(buf, cx.load, rect, &t, bg) {
                    return;
                }
            }
            Lookup::Pending => return,
            Lookup::Failed => {}
        }
    }
    let style = icon_style(e, cx.icons, cx.th);
    text(buf, x, y, glyph(e, cx.icons), 2, style);
}

/// Miller columns: the enclosing folder, this folder, then the selected
/// folder's contents or the selected file's preview. Space, not lines,
/// sets them apart.
pub fn columns(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    const SPACE: u16 = 2;
    let th = cx.th;
    let parent = app.arc.up(&app.cwd);
    let show_parent = area.width >= 70 && parent.is_some();
    let pw = if show_parent {
        (area.width / 4).clamp(18, 34)
    } else {
        0
    };
    let cw = (area.width * 3 / 10).clamp(22, 44).min(area.width - pw);
    let parent_rect = Rect { width: pw, ..area };
    let cur = Rect {
        x: area.x + pw + if show_parent { SPACE } else { 0 },
        width: cw,
        ..area
    };
    let child = Rect {
        x: cur.right() + SPACE,
        width: area.right().saturating_sub(cur.right() + SPACE),
        ..area
    };

    if let (true, Some((parent, name))) = (show_parent, &parent)
        && let Some(list) = app.dir(parent)
    {
        let name = Some(name.as_str());
        column(buf, cx, parent_rect, &list, name, app);
    }

    // This folder, with a gutter for the selection's edge and the dots.
    let page = cur.height as usize;
    let n = app.visible.len();
    app.page = page;
    app.scroll = if app.follow {
        app::follow(app.scroll, app.sel, page, n)
    } else {
        app.scroll.min(n.saturating_sub(page))
    };
    app.follow = false;
    let list = app.list.clone();
    let dots = Dots::new(&app.marks, app.clip.as_ref(), th);
    for r in 0..page.min(n.saturating_sub(app.scroll)) {
        let i = app.scroll + r;
        let e = &list.entries[app.visible[i]];
        let row = Rect::new(cur.x, cur.y + r as u16, cur.width, 1);
        let selected = i == app.sel;
        let style = if selected { th.sel } else { Style::new() };
        fill(buf, row, style);
        gutter(buf, row.x, row.y, selected, dots.get(&e.path), th);
        let item = Rect {
            x: row.x + GUTTER,
            width: row.width.saturating_sub(GUTTER),
            ..row
        };
        let tagged = app.tags.dots(&e.path);
        column_row(buf, cx, item, e, style, &tagged, app);
        if let Mode::Rename(rn) = &app.mode
            && rn.path == e.path
        {
            let field = Rect::new(item.x + 3, row.y, item.width.saturating_sub(3), 1);
            rename_field(buf, field, rn, th);
        }
        app.hits.push((row, Hit::Item(i)));
    }
    if n == 0 {
        empty(buf, cur, app, th);
    }

    // The marked items, else the selection.
    let inner = Rect {
        x: child.x + 1,
        y: child.y,
        width: child.width.saturating_sub(2),
        height: child.height.saturating_sub(1),
    };
    if summarize_marks(buf, inner, app, cx) {
        return;
    }
    let Some(e) = app.current().cloned() else {
        return;
    };
    if e.is_dir && !e.name.ends_with(".app") {
        // While the selection moves fast, only folders already read show:
        // reading each one passed over is wasted work.
        let list = if cx.settled {
            app.dir(&e.path)
        } else {
            app.dirs.get(&e.path).cloned()
        };
        if let Some(list) = list
            && !column(buf, cx, child, &list, None, app)
        {
            centered(buf, child, "Empty folder", th.faint);
        }
    } else {
        preview(buf, child, inner, app, &e, cx);
    }
}

/// A read-only column of another folder, with the item named `highlight`
/// marked. Clicking
/// an item goes there. False when nothing in it shows.
///
/// It walks only as far as the rows it draws: the folder may be huge and this
/// runs every frame.
fn column(
    buf: &mut Buffer,
    cx: &mut Ctx,
    area: Rect,
    list: &Listing,
    highlight: Option<&str>,
    app: &mut App,
) -> bool {
    let hidden = app.hidden;
    let rows = || list.entries.iter().filter(|e| hidden || !e.is_hidden());
    let page = area.height as usize;
    // Names, not paths: comparing paths goes component by component, and in
    // a huge folder that alone took milliseconds a frame.
    let mut walk = rows();
    let at = highlight.and_then(|name| walk.position(|e| e.name == name));
    // Rows after the highlight, as far as the last page could need.
    let after = walk.take(page).count();
    let scroll = match at {
        Some(h) if h >= page => (h + 1 - page / 2).min((h + 1 + after).saturating_sub(page)),
        _ => 0,
    };
    for (r, e) in rows().skip(scroll).take(page).enumerate() {
        let row = Rect::new(area.x, area.y + r as u16, area.width, 1);
        let s = if at == Some(scroll + r) {
            cx.th.soft
        } else {
            Style::new()
        };
        let tagged = app.tags.dots(&e.path);
        column_row(buf, cx, row, e, s, &tagged, app);
        app.hits.push((row, Hit::Reveal(e.path.clone())));
    }
    rows().next().is_some()
}

/// An item in a column: icon, name, its git badge right after the name, its
/// tags, and an arrow at the end when it is a folder. A highlighted name is
/// bold.
fn column_row(
    buf: &mut Buffer,
    cx: &mut Ctx,
    row: Rect,
    e: &Entry,
    style: Style,
    tagged: &[crate::tags::Color],
    app: &App,
) {
    let th = cx.th;
    fill(buf, row, style);
    let bg = Theme::bg_of(style);
    small_icon(buf, cx, row.x + 1, row.y, e, bg, PRIO_VISIBLE);
    let folder = e.is_dir && !e.name.ends_with(".app");
    let look = git::look(cx.git.as_deref(), &e.path);
    let highlighted = style != Style::new();
    let badge_w = if look.badge.is_some() { 2 } else { 0 };
    let name_w = row.width.saturating_sub(7 + badge_w + tags_width(tagged));
    let name = fmt::ellipsize_middle(&e.name, name_w as usize);
    let (name_style, _) = row_styles(
        th,
        app.prefs.color_rows,
        &app.colors,
        e,
        highlighted.then_some(style),
        look.dim,
    );
    let mut end = text(buf, row.x + 4, row.y, &name, name_w, name_style);
    if let Some((badge, badge_style)) = look.badge {
        end = text(buf, end + 1, row.y, badge, 1, badge_style);
    }
    tags::dots(buf, end + 1, row.y, tagged, style, th);
    if folder {
        let arrow = if highlighted { style } else { th.dim };
        text(buf, row.right().saturating_sub(2), row.y, "›", 1, arrow);
    }
}

/// A big preview with a strip of thumbnails below it.
pub fn gallery(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let th = cx.th;
    let images = cx.pics.images();
    let (box_w, box_h) = if images {
        (8, cx.pics.square_rows(8))
    } else {
        (2, 1)
    };
    let tile_w = (box_w + 6).max(14);
    let strip_h = box_h + 2;
    let strip = Rect {
        y: area.bottom().saturating_sub(strip_h + 1),
        height: strip_h,
        ..area
    };
    let big = Rect {
        x: area.x + 2,
        y: area.y + 1,
        width: area.width.saturating_sub(4),
        height: strip.y.saturating_sub(area.y + 4),
    };

    if let Some(e) = app.current().cloned() {
        // The name sits right under the picture, which is centered above it.
        let drawn = if cx.settled {
            picture(buf, cx, big, &e, false)
        } else {
            None
        };
        let y = match drawn {
            Some(drawn) => drawn.bottom() + 1,
            None => big.bottom() + 1,
        };
        match &app.mode {
            Mode::Rename(rn) if rn.path == e.path => {
                let w = 40.min(area.width - 4);
                rename_field(
                    buf,
                    Rect::new(area.x + (area.width - w) / 2, y, w, 1),
                    rn,
                    th,
                );
            }
            _ => {
                let tagged = app.tags.dots(&e.path);
                let tags_w = tags_width(&tagged);
                let room = (area.width - 4).saturating_sub(tags_w);
                let name = fmt::ellipsize_middle(&e.name, room as usize);
                let w = fmt::width(&name) as u16;
                let x = area.x + (area.width - w - tags_w) / 2;
                let end = text(buf, x, y, &name, w, BOLD);
                tags::dots(buf, end + 1, y, &tagged, Style::new(), th);
            }
        }
    }

    let n = app.visible.len();
    let count = ((area.width / tile_w) as usize).max(1);
    app.page = count;
    let first = app
        .sel
        .saturating_sub(count / 2)
        .min(n.saturating_sub(count));
    let used = (count.min(n) as u16) * tile_w;
    let x0 = area.x + area.width.saturating_sub(used) / 2;
    let px = cx.pics.px((box_w, box_h));
    let list = app.list.clone();
    let dots = Dots::new(&app.marks, app.clip.as_ref(), th);
    for (k, i) in (first..(first + count).min(n)).enumerate() {
        let e = &list.entries[app.visible[i]];
        let tile = Rect::new(x0 + k as u16 * tile_w, strip.y, tile_w, strip_h);
        let icon = Rect::new(tile.x + (tile_w - box_w) / 2, tile.y, box_w, box_h);
        tile_icon(buf, cx, icon, e, i == app.sel, px);
        let look = git::look(cx.git.as_deref(), &e.path);
        tile_marks(buf, icon, dots.get(&e.path), look.badge);
        let tagged = app.tags.dots(&e.path);
        let tags_w = tags_width(&tagged);
        let label = fmt::ellipsize_middle(&e.name, (tile_w - 2 - tags_w) as usize);
        let w = fmt::width(&label) as u16;
        let x = tile.x + (tile_w - w - tags_w) / 2;
        let y = icon.bottom();
        let style = if i == app.sel {
            th.sel.patch(BOLD)
        } else if look.dim {
            th.faint
        } else {
            th.dim
        };
        let end = text(buf, x, y, &label, w, style);
        let base = if i == app.sel { th.sel } else { Style::new() };
        tags::dots(buf, end + 1, y, &tagged, base, th);
        app.hits.push((tile, Hit::Item(i)));
    }
}

/// The preview pane beside Icons and List: the selected item, or a summary
/// once items are marked. Space, not a line, sets it apart from the files.
pub fn pane(buf: &mut Buffer, area: Rect, app: &mut App, cx: &mut Ctx) {
    let inner = Rect {
        x: area.x + 3,
        y: area.y,
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(1),
    };
    if summarize_marks(buf, inner, app, cx) {
        return;
    }
    let Some(e) = app.current().cloned() else {
        return;
    };
    preview(buf, area, inner, app, &e, cx);
}

/// The summary of the marked items still shown, which is what commands act
/// on. False when none are, and the selection's preview belongs there.
fn summarize_marks(buf: &mut Buffer, area: Rect, app: &App, cx: &mut Ctx) -> bool {
    let picked: Vec<&Entry> = app
        .visible
        .iter()
        .map(|&i| &app.list.entries[i])
        .filter(|e| app.marks.contains(&e.path))
        .collect();
    if picked.is_empty() {
        return false;
    }
    let tally = Tally::of(&picked, |e| app.sizes.get(e).map(|t| t.bytes));
    summary(buf, area, &picked, &tally, cx);
    true
}

/// What the summary of marked items counts.
#[derive(Debug, PartialEq, Eq)]
struct Tally {
    folders: usize,
    files: usize,
    /// None until every folder among them has been measured.
    bytes: Option<u64>,
}

impl Tally {
    /// `folder_bytes` is a folder's measured size, when it has one.
    fn of(items: &[&Entry], folder_bytes: impl Fn(&Entry) -> Option<u64>) -> Tally {
        let folders = items.iter().filter(|e| e.is_dir).count();
        let bytes = items
            .iter()
            .map(|e| {
                if e.is_dir {
                    folder_bytes(e)
                } else {
                    Some(e.size)
                }
            })
            .sum();
        Tally {
            folders,
            files: items.len() - folders,
            bytes,
        }
    }

    /// "1 folder, 2 files", and the size once it is known.
    fn describe(&self) -> (String, Option<String>) {
        let count = |n: usize, one: &str, many: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {many}"),
        };
        let mut parts = Vec::new();
        if self.folders > 0 {
            parts.push(count(self.folders, "folder", "folders"));
        }
        if self.files > 0 {
            parts.push(count(self.files, "file", "files"));
        }
        (parts.join(", "), self.bytes.map(fmt::size))
    }
}

/// What can be done with every marked item at once, as the keys do it.
const SUMMARY_NOTE: [&str; 2] = ["Copy, cut or trash all.", "R renames in your editor."];

/// Marked items in the pane: how many, what they add up to, their names, and
/// what can be done with them all.
fn summary(buf: &mut Buffer, area: Rect, picked: &[&Entry], tally: &Tally, cx: &mut Ctx) {
    let th = cx.th;
    if area.width < 8 || area.height < 4 {
        return;
    }
    let w = area.width as usize;
    let mut y = area.y;
    let title = format!("{} selected", picked.len());
    text(buf, area.x, y, &title, area.width, BOLD);
    y += 1;
    let (counts, size) = tally.describe();
    let line = match &size {
        Some(size) => format!("{counts} · {size}"),
        None => counts.clone(),
    };
    // The size takes a line of its own rather than be cut off.
    let lines = if fmt::width(&line) <= w {
        vec![line]
    } else {
        [Some(counts), size].into_iter().flatten().collect()
    };
    for line in lines {
        text(buf, area.x, y, &line, area.width, th.dim);
        y += 1;
    }
    y += 1;

    let left = area.bottom().saturating_sub(y) as usize;
    let note: Vec<String> = SUMMARY_NOTE.iter().flat_map(|s| wrap(s, w)).collect();
    let note_h = note.len() + 1;
    // The note gives way when it would leave no room for a few names.
    let (rows, note) = if left >= picked.len().min(3) + note_h {
        (left - note_h, note)
    } else {
        (left, Vec::new())
    };
    let shown = if picked.len() <= rows {
        picked.len()
    } else {
        rows.saturating_sub(1)
    };
    for e in &picked[..shown] {
        small_icon(buf, cx, area.x, y, e, Color::Reset, PRIO_PREVIEW);
        let name = fmt::ellipsize_middle(&e.name, w.saturating_sub(3));
        text(buf, area.x + 3, y, &name, area.width - 3, Style::new());
        y += 1;
    }
    if shown < picked.len() && rows > 0 {
        let more = format!("and {} more", picked.len() - shown);
        text(buf, area.x, y, &more, area.width, th.dim);
        y += 1;
    }
    y += 1;
    for line in note {
        text(buf, area.x, y, &line, area.width, th.dim);
        y += 1;
    }
}

/// `s` in lines at most `width` columns wide, broken between words.
pub(super) fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in s.split(' ') {
        match lines.last_mut() {
            Some(line) if fmt::width(line) + 1 + fmt::width(word) <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// The selected file's diff, else its details, in `inner`. The wheel anywhere
/// over `area` scrolls the preview instead of the files beside it.
fn preview(buf: &mut Buffer, area: Rect, inner: Rect, app: &mut App, e: &Entry, cx: &mut Ctx) {
    app.previewing(&e.path);
    let hit = if cx.settled && git::preview(buf, inner, app, e, cx) {
        Hit::Diff
    } else {
        details(buf, inner, app, e, cx);
        Hit::Text
    };
    app.hits.push((area, hit));
}

/// Rows the content keeps above the facts, counting the space between.
const CONTENT_MIN: u16 = 4;

/// Like Leaf: icon and name, "Kind · Size", then what the item holds (text,
/// a web page, a database's tables or a picture), with facts at the bottom.
fn details(buf: &mut Buffer, area: Rect, app: &mut App, e: &Entry, cx: &mut Ctx) {
    let th = cx.th;
    if area.width < 8 || area.height < 4 {
        return;
    }
    let mut y = area.y;
    let name_x = if cx.pics.images() || cx.icons != Icons::None {
        small_icon(buf, cx, area.x, y, e, Color::Reset, PRIO_PREVIEW);
        area.x + 3
    } else {
        area.x
    };
    let name_w = area.right().saturating_sub(name_x);
    for line in fmt::label_lines(&e.name, name_w as usize) {
        text(buf, name_x, y, &line, name_w, BOLD);
        y += 1;
    }
    let info = cx.load.info(e);
    let kind = info
        .as_ref()
        .map(|i| i.kind.clone())
        .unwrap_or_else(|| meta::kind(e));
    let size = if e.is_dir {
        app.sizes.get(e).map(|total| fmt::size(total.bytes))
    } else {
        Some(fmt::size(e.size))
    };
    // A long kind gives way to the size.
    let size = size.map(|s| format!(" · {s}")).unwrap_or_default();
    let kind_w = (area.width as usize).saturating_sub(fmt::width(&size));
    let sub = format!("{}{size}", fmt::ellipsize_end(&kind, kind_w));
    text(buf, area.x, y, &sub, area.width, th.dim);
    y += 2;

    let mut facts = facts(e, info.as_deref(), cx.git.as_deref());
    let tags = app.tags.names(&e.path);
    if !tags.is_empty() {
        let short = match tags.len() {
            1 => None,
            n => Some(format!("{n} tags")),
        };
        facts.insert(
            0,
            Fact {
                short,
                ..Fact::new("Tags", tags.join(", "))
            },
        );
    }
    let (col, mut rows) = fit_facts(&facts, area.width);
    rows.truncate(area.bottom().saturating_sub(y + CONTENT_MIN) as usize);
    let top = area.bottom() - rows.len() as u16;
    for (fy, (fact, value)) in (top..).zip(&rows) {
        text(buf, area.x, fy, fact.label, col, th.dim);
        text(buf, area.x + col, fy, value, area.width - col, fact.style);
    }

    let gap = u16::from(!rows.is_empty());
    let content = Rect {
        y,
        height: top.saturating_sub(y + gap),
        ..area
    };
    if content.is_empty() {
        return;
    }
    let brief = if cx.settled { cx.load.db.look(e) } else { None };
    if let Some(brief) = brief {
        db::draw_brief(buf, content, brief, th);
    } else if cx.settled
        && !page(buf, cx, content, e, true)
        && !scrolled_text(buf, content, app, e, cx)
    {
        picture(buf, cx, content, e, true);
    }
}

/// A row of facts at the bottom of the preview.
struct Fact {
    label: &'static str,
    value: String,
    /// A shorter value, for when `value` does not fit.
    short: Option<String>,
    style: Style,
}

impl Fact {
    fn new(label: &'static str, value: String) -> Fact {
        Fact {
            label,
            value,
            short: None,
            style: Style::new(),
        }
    }

    /// A date, which keeps only the day when narrow: "26 Nov 2026".
    fn date(label: &'static str, t: std::time::SystemTime) -> Fact {
        let value = fmt::date(t);
        let short = value.rsplit_once(", ").map(|(day, _)| day.to_string());
        Fact {
            short,
            ..Fact::new(label, value)
        }
    }
}

fn facts(e: &Entry, info: Option<&Info>, git: Option<&Status>) -> Vec<Fact> {
    let mut facts = Vec::new();
    if let Some(info) = info {
        if let Some((w, h)) = info.dimensions {
            facts.push(Fact::new("Dimensions", format!("{w} × {h}")));
        }
        if let Some(p) = info.pages {
            facts.push(Fact::new("Pages", p.to_string()));
        }
        if let Some(d) = info.duration {
            facts.push(Fact::new("Duration", fmt::duration(d)));
        }
        if e.is_dir
            && let Some(n) = info.items
        {
            facts.push(Fact::new("Items", n.to_string()));
        }
    }
    if let Some(t) = e.modified {
        facts.push(Fact::date("Modified", t));
    }
    if let Some(t) = e.created {
        facts.push(Fact::date("Created", t));
    }
    if let Some(t) = info.and_then(|i| i.last_opened) {
        facts.push(Fact::date("Opened", t));
    }
    if let Some(change) = git.and_then(|s| s.change(&e.path)) {
        let word = match change {
            Change::Modified => "changed",
            Change::Added | Change::Untracked => "new",
            Change::Deleted => "deleted",
            Change::Renamed => "renamed",
            Change::Conflicted => "conflict",
            Change::Ignored => "ignored",
        };
        // In the color of the item's badge.
        let style = git::look(git, &e.path)
            .badge
            .map_or(Style::new(), |(_, style)| style);
        facts.push(Fact {
            style,
            ..Fact::new("Git", word.into())
        });
    }
    facts
}

/// The facts that fit `width` whole, each with the value it shows, and the
/// column the values line up at. A value is never cut: its short form takes
/// its place, else the row is left out.
fn fit_facts(facts: &[Fact], width: u16) -> (u16, Vec<(&Fact, &str)>) {
    let col = |labels: &mut dyn Iterator<Item = &str>| {
        labels.map(fmt::width).max().unwrap_or(0) as u16 + 2
    };
    let room = width.saturating_sub(col(&mut facts.iter().map(|f| f.label))) as usize;
    let rows: Vec<(&Fact, &str)> = facts
        .iter()
        .filter_map(|f| {
            let value = std::iter::once(&f.value)
                .chain(&f.short)
                .find(|v| fmt::width(v) <= room)?;
            Some((f, value.as_str()))
        })
        .collect();
    // Without the rows left out, the values may line up further left.
    (col(&mut rows.iter().map(|(f, _)| f.label)), rows)
}

/// A text file from where the wheel left it. False when it is not text.
fn scrolled_text(buf: &mut Buffer, area: Rect, app: &mut App, e: &Entry, cx: &mut Ctx) -> bool {
    let top = app.text_top(&e.path);
    let rows = area
        .height
        .saturating_add(top.min(u16::MAX as usize) as u16);
    let Some(lines) = cx.load.text(e, area.width, rows) else {
        return false;
    };
    // Past the end, the last screenful stays.
    let top = top.min(lines.len().saturating_sub(area.height as usize));
    app.set_text_top(&e.path, top);
    draw_lines(buf, area, &lines[top..]);
    true
}

/// Styled lines from the top of `area`, cut at its edges.
fn draw_lines(buf: &mut Buffer, area: Rect, lines: &[Line]) {
    for (line, y) in lines.iter().zip(area.top()..area.bottom()) {
        let mut x = area.x;
        for span in line {
            x = text(
                buf,
                x,
                y,
                &span.text,
                area.right().saturating_sub(x),
                span.style,
            );
        }
    }
}

fn items(n: usize) -> String {
    if n == 1 {
        "1 item".into()
    } else {
        format!("{n} items")
    }
}

/// The large picture of an entry: its content when the thumbnailer can render
/// it, else its big icon, else a glyph. Blank while loading. With `top`, it
/// sits on the top edge of `area`, else in the middle. Returns the cells it
/// covers once drawn.
fn picture(buf: &mut Buffer, cx: &mut Ctx, area: Rect, e: &Entry, top: bool) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    let px = cx.pics.px((area.width, area.height));
    let thumb = match cx.load.thumb(e, px, ThumbMode::Preview, PRIO_PREVIEW) {
        Lookup::Ready(t) => Some(t),
        Lookup::Pending => return None,
        Lookup::Failed => match cx.load.thumb(e, px, ThumbMode::Icon, PRIO_PREVIEW) {
            Lookup::Ready(t) => Some(t),
            Lookup::Pending => return None,
            Lookup::Failed => None,
        },
    };
    match thumb {
        Some(t) => place(buf, cx, area, &t, top),
        None => {
            let rect = Rect {
                y: if top {
                    area.y
                } else {
                    area.y + area.height / 2
                },
                height: 1,
                ..area
            };
            glyph_in(buf, rect, e, cx.icons);
            fill(buf, rect, icon_style(e, cx.icons, cx.th));
            Some(rect)
        }
    }
}

/// Draws `t` as large as fits in `area`, on its top edge or in the middle.
/// Returns the cells it covers, or None when it could not be drawn yet.
fn place(buf: &mut Buffer, cx: &mut Ctx, area: Rect, t: &Thumb, top: bool) -> Option<Rect> {
    let rect = cx.pics.fit(area, t);
    let rect = if top {
        Rect { y: area.y, ..rect }
    } else {
        rect
    };
    cx.pics
        .draw(buf, cx.load, rect, t, Color::Reset)
        .then_some(rect)
}

/// A web page as the page itself, once it has been rendered. Until then, or
/// when it cannot be, this draws nothing and returns false, and the caller
/// shows the source as usual. Half blocks are too coarse to read a page, so
/// that needs real images.
fn page(buf: &mut Buffer, cx: &mut Ctx, area: Rect, e: &Entry, top: bool) -> bool {
    if area.is_empty() || !cx.pics.images() || !thumb::page(e) {
        return false;
    }
    let px = cx.pics.px((area.width, area.height));
    match cx.load.thumb(e, px, ThumbMode::Preview, PRIO_PREVIEW) {
        Lookup::Ready(t) => place(buf, cx, area, &t, top).is_some(),
        Lookup::Pending | Lookup::Failed => false,
    }
}

/// What Quick Look shows of `e` in `area`: a web page, text from where the
/// wheel left it, a folder's items, else its picture. For the finder.
pub fn look(buf: &mut Buffer, area: Rect, app: &mut App, e: &Entry, cx: &mut Ctx) {
    app.previewing(&e.path);
    if !cx.settled || page(buf, cx, area, e, false) {
        return;
    }
    if e.is_dir {
        if let Some(list) = app.dir(&e.path)
            && !column(buf, cx, area, &list, None, app)
        {
            centered(buf, area, "Empty folder", cx.th.faint);
        }
    } else if scrolled_text(buf, area, app, e, cx) {
        app.hits.push((area, Hit::Text));
    } else {
        picture(buf, cx, area, e, false);
    }
}

/// Full-window preview. Arrows move between files.
pub fn quick_look(buf: &mut Buffer, area: Rect, app: &mut App, e: &Entry, cx: &mut Ctx) {
    let th = cx.th;
    Clear.render(area, buf);
    let head = Rect { height: 1, ..area };
    let foot = Rect {
        y: area.bottom() - 1,
        height: 1,
        ..area
    };
    text(buf, area.x + 1, head.y, "▎", 1, th.accent);

    let info = cx.load.info(e);
    let mut facts = vec![
        info.as_ref()
            .map(|i| i.kind.clone())
            .unwrap_or_else(|| meta::kind(e)),
    ];
    if !e.is_dir {
        facts.push(fmt::size(e.size));
    }
    if let Some(info) = &info {
        if let Some((w, h)) = info.dimensions {
            facts.push(format!("{w} × {h}"));
        }
        if let Some(d) = info.duration {
            facts.push(fmt::duration(d));
        }
        if let Some(p) = info.pages {
            facts.push(if p == 1 {
                "1 page".into()
            } else {
                format!("{p} pages")
            });
        }
        if e.is_dir
            && let Some(n) = info.items
        {
            facts.push(items(n));
        }
    }
    let facts = facts.join(" · ");
    let fw = (fmt::width(&facts) as u16).min(area.width / 2);
    text_right(
        buf,
        area.right() - 2,
        head.y,
        &fmt::ellipsize_end(&facts, fw as usize),
        th.dim,
    );
    let name_w = area.width.saturating_sub(fw + 7);
    let name = fmt::ellipsize_middle(&e.name, name_w as usize);
    text(
        buf,
        area.x + 3,
        head.y,
        &name,
        name_w,
        Style::new().add_modifier(Modifier::BOLD),
    );

    let pairs = [
        ("↑↓", "prev/next"),
        ("Enter", "open"),
        ("Space/Esc", "close"),
    ];
    let w = keys_width(&pairs);
    let drawn = keys_at(
        buf,
        area.x + area.width.saturating_sub(w) / 2,
        foot.y,
        w,
        &pairs,
        th,
    );
    let presses = [None, Some(KeyCode::Enter), Some(KeyCode::Esc)];
    for (rect, press) in drawn.into_iter().zip(presses) {
        if let Some(code) = press {
            app.hits.push((rect, Hit::Key(code)));
        }
    }

    let pic = Rect {
        x: area.x + 2,
        y: area.y + 2,
        width: area.width.saturating_sub(4),
        height: area.height.saturating_sub(4),
    };
    app.previewing(&e.path);
    if cx.settled && !page(buf, cx, pic, e, false) {
        // Over text the wheel scrolls it; elsewhere it moves between files.
        if scrolled_text(buf, pic, app, e, cx) {
            app.hits.push((pic, Hit::Text));
        } else {
            picture(buf, cx, pic, e, false);
        }
    }
    // Neighbours first, so arrowing through a folder feels instant.
    let px = cx.pics.px((pic.width, pic.height));
    for i in [app.sel + 1, app.sel.wrapping_sub(1)] {
        if let Some(next) = app.entry(i).cloned() {
            cx.load.prefetch(&next, px, ThumbMode::Preview);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_colors_respect_the_mode_selection_and_git() {
        let th = Theme::detect(None, true);
        let file = Entry {
            name: "photo.jpg".into(),
            ..Entry::default()
        };
        let rules = crate::config::parse(None, "[colors]\nimage = \"green\"\n").colors;
        let styles = |mode, highlight, dim| row_styles(&th, mode, &rules, &file, highlight, dim);
        let green = Style::new().fg(Color::Green);
        assert_eq!(styles(ColorRows::None, None, false), (Style::new(), th.dim));
        assert_eq!(styles(ColorRows::Name, None, false), (green, th.dim));
        assert_eq!(styles(ColorRows::Row, None, false), (green, green));
        assert_eq!(styles(ColorRows::Row, None, true), (th.dim, th.dim));
        for highlight in [th.sel, th.soft] {
            assert_eq!(
                styles(ColorRows::Row, Some(highlight), true),
                (highlight.patch(BOLD), highlight)
            );
        }
    }

    #[test]
    fn grid_spreads_tiles_across_the_width() {
        assert_eq!(
            grid(100, 40, 18, 8),
            Grid {
                cols: 5,
                rows: 5,
                tile_w: 20
            }
        );
        // Never zero columns or rows, however small.
        assert_eq!(
            grid(10, 3, 18, 8),
            Grid {
                cols: 1,
                rows: 1,
                tile_w: 10
            }
        );
    }

    #[test]
    fn list_drops_columns_when_narrow() {
        let wide = list_cols(120);
        assert_eq!((wide.date, wide.size, wide.kind), (21, 10, 18));
        assert_eq!(wide.name, 120 - 21 - 10 - 18 - 3 * GAP);
        let mid = list_cols(70);
        assert_eq!((mid.date, mid.size, mid.kind), (21, 10, 0));
        let narrow = list_cols(54);
        assert_eq!((narrow.date, narrow.size, narrow.kind), (21, 0, 0));
        assert!(narrow.name >= 24);
        let tiny = list_cols(30);
        assert_eq!((tiny.date, tiny.size, tiny.kind, tiny.name), (0, 0, 0, 30));
    }

    #[test]
    fn summary_gives_a_size_only_once_every_folder_is_measured() {
        let file = |size| Entry {
            size,
            ..Entry::default()
        };
        let folder = Entry {
            is_dir: true,
            size: 96,
            ..Entry::default()
        };
        let (a, b) = (file(1000), file(24));
        let items = [&folder, &a, &b];
        // A folder's own size is not what it holds, so it never counts.
        let unmeasured = Tally::of(&items, |_| None);
        assert_eq!(
            unmeasured,
            Tally {
                folders: 1,
                files: 2,
                bytes: None
            }
        );
        assert_eq!(unmeasured.describe(), ("1 folder, 2 files".into(), None));
        assert_eq!(Tally::of(&items, |_| Some(7000)).bytes, Some(8024));
        assert_eq!(Tally::of(&[&a], |_| None).describe().0, "1 file");
    }

    #[test]
    fn facts_drop_rows_rather_than_cut_values() {
        let facts = [
            Fact::new("Items", "12".into()),
            Fact {
                short: Some("26 Nov 2026".into()),
                ..Fact::new("Modified", "26 Nov 2026, 3:51 PM".into())
            },
            Fact::new("Dimensions", "1920 × 1080".into()),
        ];
        let shown = |width: u16| {
            let (col, rows) = fit_facts(&facts, width);
            for (_, value) in &rows {
                assert!(
                    col as usize + fmt::width(value) <= width as usize,
                    "{value:?} cut at {width}"
                );
            }
            let rows: Vec<_> = rows.iter().map(|&(f, v)| (f.label, v)).collect();
            (col, rows)
        };
        assert_eq!(
            shown(40),
            (
                12,
                vec![
                    ("Items", "12"),
                    ("Modified", "26 Nov 2026, 3:51 PM"),
                    ("Dimensions", "1920 × 1080")
                ]
            )
        );
        // Narrower, the date keeps only its day.
        assert_eq!(shown(26).1[1], ("Modified", "26 Nov 2026"));
        // Narrower still, what cannot fit goes and the values move left.
        assert_eq!(shown(22), (7, vec![("Items", "12")]));
    }
}
