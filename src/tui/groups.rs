//! Finder's Use Groups: the icon and list views split their items into
//! groups by kind, date, size or first letter, each under a header.
//!
//! Groups are runs of `App::visible`, made when the listing or a setting
//! changes. A `Layout` turns them into the rows a view shows (headers, then
//! items a row at a time), so drawing and moving share one picture of the
//! screen. With no groups it is one run without a header: the plain grid.

use std::cmp::Reverse;
use std::ops::Range;
use std::time::SystemTime;

use super::app;
use crate::entry::Entry;
use crate::fmt::Local;
use crate::glyph::{self, Class};
use crate::thumb;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    None,
    Kind,
    Date,
    Size,
    Name,
}

impl GroupBy {
    pub const ALL: [GroupBy; 5] = [
        GroupBy::None,
        GroupBy::Kind,
        GroupBy::Date,
        GroupBy::Size,
        GroupBy::Name,
    ];

    pub fn label(self) -> &'static str {
        match self {
            GroupBy::None => "None",
            GroupBy::Kind => "Kind",
            GroupBy::Date => "Date Modified",
            GroupBy::Size => "Size",
            GroupBy::Name => "Name",
        }
    }
}

/// A run of `visible` under one header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub start: usize,
    pub len: usize,
}

/// The groups of each kind, in the order they show: folders first, the rest
/// A to Z as in Finder, and Other last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Folders,
    Applications,
    Archives,
    Code,
    DiskImages,
    Documents,
    Images,
    Movies,
    Music,
    Pdf,
    Presentations,
    Spreadsheets,
    Other,
}

/// How long ago, newest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Age {
    Today,
    Yesterday,
    Week,
    Month,
    /// Earlier this year, by month.
    In(Reverse<u8>),
    /// Earlier years.
    Year(Reverse<i64>),
    Undated,
}

/// The group an item falls in. Groups show in this order, whatever the sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Bucket {
    Kind(Kind),
    Date(Age),
    /// Index into `SIZES`, largest first.
    Size(usize),
    Letter(char),
}

/// Size groups: the smallest size in each, then its name. Folders not
/// measured yet come last.
const SIZES: [(u64, &str); 8] = [
    (1_000_000_000, "Over 1 GB"),
    (100_000_000, "100 MB to 1 GB"),
    (10_000_000, "10 to 100 MB"),
    (1_000_000, "1 to 10 MB"),
    (100_000, "100 KB to 1 MB"),
    (10_000, "10 to 100 KB"),
    (1, "Under 10 KB"),
    (0, "Zero bytes"),
];

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

impl Bucket {
    fn name(self) -> String {
        match self {
            Bucket::Kind(k) => match k {
                Kind::Folders => "Folders",
                Kind::Applications => "Applications",
                Kind::Archives => "Archives",
                Kind::Code => "Code",
                Kind::DiskImages => "Disk Images",
                Kind::Documents => "Documents",
                Kind::Images => "Images",
                Kind::Movies => "Movies",
                Kind::Music => "Music",
                Kind::Pdf => "PDF Documents",
                Kind::Presentations => "Presentations",
                Kind::Spreadsheets => "Spreadsheets",
                Kind::Other => "Other",
            }
            .into(),
            Bucket::Date(age) => match age {
                Age::Today => "Today".into(),
                Age::Yesterday => "Yesterday".into(),
                Age::Week => "Previous 7 Days".into(),
                Age::Month => "Previous 30 Days".into(),
                Age::In(Reverse(m)) => MONTHS[usize::from(m - 1)].into(),
                Age::Year(Reverse(y)) => y.to_string(),
                Age::Undated => "No Date".into(),
            },
            Bucket::Size(i) => SIZES.get(i).map_or("Folders", |s| s.1).into(),
            Bucket::Letter(c) => c.into(),
        }
    }
}

fn kind(e: &Entry) -> Kind {
    let class = glyph::class(e);
    match class {
        Class::Folder => return Kind::Folders,
        Class::App if e.is_dir => return Kind::Applications,
        _ => {}
    }
    let ext = e.ext();
    // Finer than the icon classes first, then those, then the wider lists
    // of pictures and movies that thumbnails know.
    match ext.as_str() {
        "dmg" | "iso" | "img" | "sparseimage" | "sparsebundle" => return Kind::DiskImages,
        "ppt" | "pptx" | "key" | "odp" => return Kind::Presentations,
        "xls" | "xlsx" | "numbers" | "ods" | "csv" | "tsv" => return Kind::Spreadsheets,
        "odt" | "epub" | "tex" | "org" | "rst" | "adoc" => return Kind::Documents,
        _ => {}
    }
    match class {
        Class::Image => Kind::Images,
        Class::Video => Kind::Movies,
        Class::Audio => Kind::Music,
        Class::Pdf => Kind::Pdf,
        Class::Archive => Kind::Archives,
        Class::Code => Kind::Code,
        Class::Text => Kind::Documents,
        _ => match thumb::class_of(&ext) {
            Some(thumb::Class::Image) => Kind::Images,
            Some(thumb::Class::Video) => Kind::Movies,
            Some(thumb::Class::Web) => Kind::Code,
            _ => Kind::Other,
        },
    }
}

fn age(t: Option<SystemTime>, today: Option<Local>) -> Age {
    let (Some(t), Some(today)) = (t.and_then(Local::at), today) else {
        return Age::Undated;
    };
    match today.day_number() - t.day_number() {
        // The future too: a clock set wrong, or a file from another zone.
        ..=0 => Age::Today,
        1 => Age::Yesterday,
        2..=7 => Age::Week,
        8..=30 => Age::Month,
        _ if t.year == today.year => Age::In(Reverse(t.month)),
        _ => Age::Year(Reverse(t.year)),
    }
}

fn size(bytes: Option<u64>) -> usize {
    match bytes {
        Some(b) => SIZES
            .iter()
            .position(|s| b >= s.0)
            .unwrap_or(SIZES.len() - 1),
        None => SIZES.len(),
    }
}

/// The first letter, or "#" for names that start with a digit or a sign.
fn letter(name: &str) -> char {
    match name.chars().next() {
        Some(c) if c.is_alphabetic() => c.to_uppercase().next().unwrap_or(c),
        _ => '#',
    }
}

/// Puts `visible` in group order and returns its groups, or none for
/// `GroupBy::None`. Inside a group items keep the order they had, so the
/// sort applies there. `total` gives a folder's measured size.
pub fn group(
    visible: &mut [usize],
    entries: &[Entry],
    by: GroupBy,
    now: SystemTime,
    total: impl Fn(&Entry) -> Option<u64>,
) -> Vec<Group> {
    if by == GroupBy::None {
        return Vec::new();
    }
    let today = Local::at(now);
    let bucket = |e: &Entry| match by {
        GroupBy::Kind => Bucket::Kind(kind(e)),
        GroupBy::Date => Bucket::Date(age(e.modified, today)),
        GroupBy::Size => Bucket::Size(size(if e.is_dir { total(e) } else { Some(e.size) })),
        GroupBy::Name => Bucket::Letter(letter(&e.name)),
        GroupBy::None => unreachable!("returned above"),
    };
    let mut keyed: Vec<(Bucket, usize)> =
        visible.iter().map(|&i| (bucket(&entries[i]), i)).collect();
    // Stable, so the sort order holds inside each group.
    keyed.sort_by_key(|k| k.0);
    let mut groups: Vec<Group> = Vec::new();
    for (k, &(b, i)) in keyed.iter().enumerate() {
        visible[k] = i;
        match groups.last_mut() {
            Some(g) if keyed[k - 1].0 == b => g.len += 1,
            _ => groups.push(Group {
                name: b.name(),
                start: k,
                len: 1,
            }),
        }
    }
    groups
}

/// `visible.retain(keep)` that keeps `groups` in step, dropping the ones
/// left empty. Narrowing the filter uses it instead of grouping again.
pub fn retain(
    visible: &mut Vec<usize>,
    groups: &mut Vec<Group>,
    mut keep: impl FnMut(usize) -> bool,
) {
    if groups.is_empty() {
        visible.retain(|&i| keep(i));
        return;
    }
    // Items only move down, so the kept ones are written over in place.
    let mut out = 0;
    groups.retain_mut(|g| {
        let start = out;
        for k in g.start..g.start + g.len {
            let i = visible[k];
            if keep(i) {
                visible[out] = i;
                out += 1;
            }
        }
        g.start = start;
        g.len = out - start;
        g.len > 0
    });
    visible.truncate(out);
}

/// One row of a view.
#[derive(Debug, PartialEq, Eq)]
pub enum Row<'a> {
    Head(&'a Group),
    /// Items of `visible`, the `nth` row of their group.
    Items {
        items: Range<usize>,
        nth: usize,
    },
}

/// Lines on screen for a header and for a row of items.
#[derive(Clone, Copy)]
pub struct Heights {
    pub head: usize,
    pub items: usize,
}

/// The rows of a view: each group's header, then its items `cols` to a row.
#[derive(Clone, Copy)]
pub struct Layout<'a> {
    groups: &'a [Group],
    len: usize,
    cols: usize,
}

impl<'a> Layout<'a> {
    /// `len` items of `visible` in rows of `cols`, under `groups` if any.
    pub fn new(groups: &'a [Group], len: usize, cols: usize) -> Layout<'a> {
        Layout {
            groups,
            len,
            cols: cols.max(1),
        }
    }

    /// Each group's header, first item and count; one part without a header
    /// when there are no groups.
    fn parts(&self) -> impl Iterator<Item = (Option<&'a Group>, usize, usize)> {
        let whole = self.groups.is_empty().then_some((None, 0, self.len));
        let groups = self.groups.iter().map(|g| (Some(g), g.start, g.len));
        whole.into_iter().chain(groups)
    }

    pub fn total(&self) -> usize {
        self.parts()
            .map(|(head, _, len)| usize::from(head.is_some()) + len.div_ceil(self.cols))
            .sum()
    }

    pub fn row(&self, mut r: usize) -> Option<Row<'a>> {
        for (head, start, len) in self.parts() {
            if let Some(g) = head {
                if r == 0 {
                    return Some(Row::Head(g));
                }
                r -= 1;
            }
            let rows = len.div_ceil(self.cols);
            if r < rows {
                let from = start + r * self.cols;
                let to = (from + self.cols).min(start + len);
                return Some(Row::Items {
                    items: from..to,
                    nth: r,
                });
            }
            r -= rows;
        }
        None
    }

    /// The items on row `r`, if it holds items.
    pub fn items(&self, r: usize) -> Option<Range<usize>> {
        match self.row(r)? {
            Row::Items { items, .. } => Some(items),
            Row::Head(_) => None,
        }
    }

    /// The row and column of item `i`.
    pub fn place(&self, i: usize) -> (usize, usize) {
        let mut row = 0;
        for (head, start, len) in self.parts() {
            row += usize::from(head.is_some());
            if i < start + len {
                let k = i.saturating_sub(start);
                return (row + k / self.cols, k % self.cols);
            }
            row += len.div_ceil(self.cols);
        }
        (row.saturating_sub(1), 0)
    }

    /// One row down or up from item `i`, past any header, in the nearest
    /// column: the same one, or the last item of a shorter row.
    pub fn step(&self, i: usize, down: bool) -> Option<usize> {
        let (mut r, col) = self.place(i);
        loop {
            r = if down { r + 1 } else { r.checked_sub(1)? };
            if let Row::Items { items, .. } = self.row(r)? {
                return Some((items.start + col).min(items.end - 1));
            }
        }
    }

    /// Row `r`, or the item row next to it when it is a header: the one
    /// above when `up` and there is one, else the one below.
    pub fn items_near(&self, r: usize, up: bool) -> Option<Range<usize>> {
        match self.row(r)? {
            Row::Items { items, .. } => Some(items),
            Row::Head(_) if up && r > 0 => self.items(r - 1),
            Row::Head(_) => self.items(r + 1),
        }
    }

    fn height(&self, r: usize, h: Heights) -> usize {
        // Rows past the end count as items, so a short folder's page holds
        // as many rows as a long one's.
        let lines = match self.row(r) {
            Some(Row::Head(_)) => h.head,
            _ => h.items,
        };
        lines.max(1)
    }

    /// How many rows from `top` fit in `lines`, at least one.
    pub fn fit(&self, top: usize, lines: usize, h: Heights) -> usize {
        let (mut n, mut used) = (0, 0);
        loop {
            used += self.height(top + n, h);
            if used > lines {
                return n.max(1);
            }
            n += 1;
        }
    }

    /// The highest top row that still shows row `r` at the bottom.
    fn top_for(&self, r: usize, lines: usize, h: Heights) -> usize {
        let (mut top, mut used) = (r, self.height(r, h));
        while top > 0 {
            used += self.height(top - 1, h);
            if used > lines {
                break;
            }
            top -= 1;
        }
        top
    }

    /// The top row that shows the last row at the bottom.
    pub fn last_top(&self, lines: usize, h: Heights) -> usize {
        match self.total() {
            0 => 0,
            n => self.top_for(n - 1, lines, h),
        }
    }

    /// Like `app::follow`, for rows of mixed heights: keeps row `sel` on
    /// screen with a margin, and shows a group's header when coming up to
    /// its first row.
    pub fn follow(&self, scroll: usize, sel: usize, lines: usize, h: Heights) -> usize {
        let total = self.total();
        let margin = app::margin(lines / h.items.max(1));
        let mut lo = sel.saturating_sub(margin);
        if lo > 0 && matches!(self.row(lo - 1), Some(Row::Head(_))) {
            lo -= 1;
        }
        let hi = (sel + margin).min(total.saturating_sub(1));
        let mut scroll = scroll.min(self.last_top(lines, h));
        if lo < scroll {
            scroll = lo;
        } else if hi >= scroll + self.fit(scroll, lines, h) {
            scroll = self.top_for(hi, lines, h);
        }
        // A short window may not hold the header and the selection both.
        if sel >= scroll + self.fit(scroll, lines, h) {
            scroll = self.top_for(sel, lines, h);
        }
        scroll
    }

    /// The first item on or after row `r`.
    pub fn first_at(&self, r: usize) -> usize {
        self.items_near(r, false)
            .map_or(self.len, |items| items.start)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;

    /// A file, or a folder when `name` ends with "/".
    fn entry(name: &str) -> Entry {
        let file = name.trim_end_matches('/');
        Entry {
            name: file.into(),
            path: PathBuf::from("/x").join(file),
            is_dir: file != name,
            is_symlink: false,
            size: 0,
            modified: None,
            created: None,
            mode: 0o644,
            hidden_attr: false,
        }
    }

    /// Groups `entries` (already sorted) and names each item's group.
    fn grouped(entries: &[Entry], by: GroupBy, now: SystemTime) -> Vec<(String, Vec<&str>)> {
        let mut visible: Vec<usize> = (0..entries.len()).collect();
        let groups = group(&mut visible, entries, by, now, |_| None);
        groups
            .iter()
            .map(|g| {
                let names = visible[g.start..g.start + g.len]
                    .iter()
                    .map(|&i| entries[i].name.as_str())
                    .collect();
                (g.name.clone(), names)
            })
            .collect()
    }

    fn names(groups: &[(String, Vec<&str>)]) -> Vec<String> {
        groups.iter().map(|g| g.0.clone()).collect()
    }

    #[test]
    fn kinds_show_folders_first_then_a_to_z() {
        let entries: Vec<Entry> = [
            "b.png",
            "notes.md",
            "Projects/",
            "a.pdf",
            "main.rs",
            "clip.mov",
            "x.zip",
            "a.png",
            "Mail.app/",
            "song.mp3",
            "deck.key",
            "disk.dmg",
            "data.csv",
            "odd.xyz",
        ]
        .into_iter()
        .map(entry)
        .collect();
        let groups = grouped(&entries, GroupBy::Kind, SystemTime::now());
        assert_eq!(
            names(&groups),
            [
                "Folders",
                "Applications",
                "Archives",
                "Code",
                "Disk Images",
                "Documents",
                "Images",
                "Movies",
                "Music",
                "PDF Documents",
                "Presentations",
                "Spreadsheets",
                "Other",
            ]
        );
        // Inside a group the sort order holds.
        let images = groups.iter().find(|g| g.0 == "Images").unwrap();
        assert_eq!(images.1, ["b.png", "a.png"]);
    }

    #[test]
    fn dates_group_from_today_back() {
        // Noon local time, so whole days back land on calendar days.
        let at = |days: i64| {
            let noon = SystemTime::UNIX_EPOCH + Duration::from_secs(1_780_000_000);
            let t = Local::at(noon).unwrap();
            let noon = noon - Duration::from_secs(u64::from(t.hour) * 3600)
                + Duration::from_secs(12 * 3600);
            if days >= 0 {
                noon - Duration::from_secs(days as u64 * 86_400)
            } else {
                noon + Duration::from_secs(days.unsigned_abs() * 86_400)
            }
        };
        let now = at(0);
        let today = Local::at(now).unwrap();
        let e = |name: &str, days: Option<i64>| Entry {
            modified: days.map(at),
            ..entry(name)
        };
        let entries = vec![
            e("future.txt", Some(-2)),
            e("now.txt", Some(0)),
            e("yesterday.txt", Some(1)),
            e("week.txt", Some(6)),
            e("month.txt", Some(20)),
            e("long-ago.txt", Some(3000)),
            e("undated.txt", None),
        ];
        let groups = grouped(&entries, GroupBy::Date, now);
        assert_eq!(groups[0], ("Today".into(), vec!["future.txt", "now.txt"]));
        assert_eq!(
            names(&groups),
            [
                "Today",
                "Yesterday",
                "Previous 7 Days",
                "Previous 30 Days",
                &Local::at(at(3000)).unwrap().year.to_string(),
                "No Date",
            ]
        );

        // Earlier this year shows months, newest first. The fixed day is
        // in late May, so January to March are all well over 30 days back.
        assert_eq!((today.month, today.day > 20), (5, true));
        let entries = vec![
            e("jan.txt", Some(130)),
            e("mar.txt", Some(70)),
            e("feb.txt", Some(100)),
        ];
        assert_eq!(
            names(&grouped(&entries, GroupBy::Date, now)),
            ["March", "February", "January"]
        );
    }

    #[test]
    fn sizes_and_letters() {
        let sized = |name: &str, size: u64| Entry {
            size,
            ..entry(name)
        };
        let entries = vec![
            sized("empty.txt", 0),
            sized("small.txt", 500),
            sized("big.mov", 2_000_000_000),
            entry("Folder/"),
        ];
        assert_eq!(
            names(&grouped(&entries, GroupBy::Size, SystemTime::now())),
            ["Over 1 GB", "Under 10 KB", "Zero bytes", "Folders"]
        );
        let entries: Vec<Entry> = ["banana.txt", "2024.txt", "apple.txt", "Avocado.txt"]
            .into_iter()
            .map(entry)
            .collect();
        assert_eq!(
            grouped(&entries, GroupBy::Name, SystemTime::now()),
            [
                ("#".into(), vec!["2024.txt"]),
                ("A".into(), vec!["apple.txt", "Avocado.txt"]),
                ("B".into(), vec!["banana.txt"]),
            ]
        );
    }

    #[test]
    fn filtering_keeps_groups_in_step() {
        let mut visible = vec![10, 11, 12, 13, 14];
        let mut groups = vec![
            Group {
                name: "A".into(),
                start: 0,
                len: 2,
            },
            Group {
                name: "B".into(),
                start: 2,
                len: 3,
            },
        ];
        retain(&mut visible, &mut groups, |i| i != 10 && i != 11 && i != 13);
        assert_eq!(visible, [12, 14]);
        assert_eq!(
            groups,
            [Group {
                name: "B".into(),
                start: 0,
                len: 2,
            }]
        );
    }

    #[test]
    fn grid_moves_like_finder() {
        // 10 items in rows of 4, no groups: the last row holds 8 and 9.
        let plain = Layout::new(&[], 10, 4);
        assert_eq!(plain.step(1, true), Some(5));
        assert_eq!(plain.step(6, true), Some(9)); // into the short row
        assert_eq!(plain.step(9, true), None);
        assert_eq!(plain.step(2, false), None);
        assert_eq!(plain.step(9, false), Some(5));
    }

    #[test]
    fn grid_moves_across_groups() {
        // Two groups, 6 and 3 items, in rows of 4:
        //   0 head A
        //   1 items 0 1 2 3
        //   2 items 4 5
        //   3 head B
        //   4 items 6 7 8
        let groups = [
            Group {
                name: "A".into(),
                start: 0,
                len: 6,
            },
            Group {
                name: "B".into(),
                start: 6,
                len: 3,
            },
        ];
        let l = Layout::new(&groups, 9, 4);
        assert_eq!(l.total(), 5);
        assert_eq!(l.row(3), Some(Row::Head(&groups[1])));
        assert_eq!(l.place(7), (4, 1));
        assert_eq!(l.step(3, true), Some(5), "into the short last row");
        assert_eq!(l.step(5, true), Some(7), "past B's header, same column");
        assert_eq!(l.step(4, true), Some(6));
        assert_eq!(l.step(7, false), Some(5));
        assert_eq!(l.step(2, false), None);
        assert_eq!(l.step(8, true), None);
        // A header is skipped to the row below, or above when going up.
        assert_eq!(l.items_near(3, false), Some(6..9));
        assert_eq!(l.items_near(3, true), Some(4..6));
        assert_eq!(l.first_at(0), 0);
    }

    #[test]
    fn follow_shows_the_header_of_the_first_row() {
        let groups = [
            Group {
                name: "A".into(),
                start: 0,
                len: 20,
            },
            Group {
                name: "B".into(),
                start: 20,
                len: 20,
            },
        ];
        // One item a row: A's head is row 0, B's head row 21, B's items 22 on.
        let l = Layout::new(&groups, 40, 1);
        let h = Heights { head: 1, items: 1 };
        assert_eq!(l.follow(0, 1, 10, h), 0);
        // Coming back up to B's first item shows B's header, even with no
        // margin on a short screen.
        assert_eq!(l.follow(30, 22, 5, h), 21);
        // Down to the end: the last row sits at the bottom.
        assert_eq!(l.follow(0, 41, 10, h), 32);
        // Taller headers take more of the screen.
        let tall = Heights { head: 2, items: 4 };
        assert_eq!(l.fit(0, 10, tall), 3);
        assert_eq!(l.fit(1, 10, tall), 2);
        // Without groups it is `app::follow`.
        let plain = Layout::new(&[], 40, 1);
        for (scroll, sel, lines) in [
            (0, 3, 18),
            (0, 15, 18),
            (10, 12, 18),
            (22, 39, 18),
            (0, 7, 5),
        ] {
            assert_eq!(
                plain.follow(scroll, sel, lines, h),
                app::follow(scroll, sel, lines, 40)
            );
        }
    }
}
