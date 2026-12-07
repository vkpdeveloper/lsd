//! Tabs, like Finder's: several folders open in one window.
//!
//! `App` stays the one live browser and always holds the current tab. Every
//! other tab is a snapshot of the few fields that belong to a tab, swapped in
//! when it is shown and reloaded through the same cached path as going to a
//! folder. Everything else (clipboard, caches, workers, pictures, settings)
//! is shared, so copy in one tab and paste in another just works, and a tab
//! that is not shown costs nothing but its snapshot.
//!
//! Background results need no tab of their own: listings, thumbnails, git
//! status and diffs are cached by path and only shown for the current folder.

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use super::app::{self, App, Hit, Loc, View};
use super::groups::GroupBy;
use super::storage;
use super::theme::Theme;
use super::ui::{self, text};
use super::work::Listing;
use crate::entry::Sort;
use crate::fmt;

pub struct Tabs {
    /// Every tab in order. The current one is None: `App` holds it.
    list: Vec<Option<Tab>>,
    at: usize,
}

impl Default for Tabs {
    fn default() -> Tabs {
        Tabs {
            list: vec![None],
            at: 0,
        }
    }
}

impl Tabs {
    pub fn len(&self) -> usize {
        self.list.len()
    }
}

/// What a tab keeps while another one is shown.
struct Tab {
    cwd: PathBuf,
    /// The selected name, found again after the folder reloads.
    name: Option<String>,
    scroll: usize,
    view: View,
    sort: Sort,
    group: GroupBy,
    hidden: bool,
    filter: String,
    search: String,
    back: Vec<Loc>,
    fwd: Vec<Loc>,
    marks: HashSet<PathBuf>,
    on_storage: bool,
}

/// Opens `dir` in a new tab right after the current one, with the current
/// tab's view, sort and hidden files.
pub fn open(app: &mut App, dir: PathBuf) {
    let at = app.tabs.at;
    app.tabs.list[at] = Some(save(app));
    app.tabs.list.insert(at + 1, None);
    app.tabs.at = at + 1;
    app.back.clear();
    app.fwd.clear();
    app.on_storage = false;
    app.enter(dir);
}

/// Shows tab `to`.
pub fn switch(app: &mut App, to: usize) {
    let at = app.tabs.at;
    if to == at || to >= app.tabs.len() {
        return;
    }
    app.tabs.list[at] = Some(save(app));
    let tab = app.tabs.list[to].take();
    app.tabs.at = to;
    if let Some(tab) = tab {
        restore(app, tab);
    }
}

/// `gt`: the next tab, wrapping, or with a count the tab it names (`3gt`).
pub fn next(app: &mut App, count: Option<usize>) {
    let n = app.tabs.len();
    match count {
        Some(c) => switch(app, c - 1),
        None => switch(app, (app.tabs.at + 1) % n),
    }
}

/// `gT`: the previous tab, wrapping, or that many tabs back (`3gT`).
pub fn prev(app: &mut App, count: Option<usize>) {
    let n = app.tabs.len();
    let back = count.unwrap_or(1) % n;
    switch(app, (app.tabs.at + n - back) % n);
}

/// Closes tab `i`. Closing the last one quits.
pub fn close(app: &mut App, i: usize) {
    let n = app.tabs.len();
    if n == 1 {
        app.quit = true;
        return;
    }
    if i >= n {
        return;
    }
    let at = app.tabs.at;
    if i != at {
        app.tabs.list.remove(i);
        if i < at {
            app.tabs.at -= 1;
        }
        return;
    }
    // Like Finder, the tab to the right shows next, or the left one at the end.
    app.tabs.list.remove(at);
    let to = at.min(n - 2);
    app.tabs.at = to;
    if let Some(tab) = app.tabs.list[to].take() {
        restore(app, tab);
    }
}

/// `q` and `:q`.
pub fn close_current(app: &mut App) {
    close(app, app.tabs.at);
}

fn save(app: &mut App) -> Tab {
    Tab {
        cwd: app.cwd.clone(),
        name: app.current().map(|e| e.name.clone()),
        scroll: app.scroll,
        view: app.view,
        sort: app.sort,
        group: app.group,
        hidden: app.hidden,
        filter: app.filter.value().to_string(),
        search: app.search.clone(),
        back: std::mem::take(&mut app.back),
        fwd: std::mem::take(&mut app.fwd),
        marks: std::mem::take(&mut app.marks),
        on_storage: app.on_storage,
    }
}

fn restore(app: &mut App, tab: Tab) {
    // Cached listings are all in the current sort. With a new one, only the
    // folder about to show is sorted again here; the rest reload when needed.
    if !app::same_sort(app.sort, tab.sort) {
        let keep = app.dirs.remove(&tab.cwd);
        app.dirs.clear();
        if let Some(list) = keep {
            let mut entries = list.entries.clone();
            app.sizes.sort(&mut entries, tab.sort);
            let list = Listing {
                entries,
                mtime: list.mtime,
                sort: tab.sort,
            };
            app.dirs.insert(tab.cwd.clone(), Rc::new(list));
        }
    }
    app.sort = tab.sort;
    app.view = tab.view;
    app.group = tab.group;
    app.hidden = tab.hidden;
    app.back = tab.back;
    app.fwd = tab.fwd;
    if let Some(name) = tab.name {
        app.memory.insert(tab.cwd.clone(), name);
    }
    // A hold from the tab before must not delay this one.
    app.defer = None;
    app.enter(tab.cwd);
    if !tab.filter.is_empty() {
        app.set_filter(tab.filter);
    }
    app.search = tab.search;
    app.marks = tab.marks;
    app.scroll = tab.scroll;
    app.follow = true;
    app.on_storage = tab.on_storage;
}

/// The tab bar, shown only with two or more tabs: each tab's name, bold for
/// the one showing, with its close mark after it. Names shorten so every tab
/// fits.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App, th: &Theme) {
    const GAP: u16 = 3;
    let y = area.y;
    // A name, a space, the close mark and the gap to the next tab.
    let share = area.width.saturating_sub(2) / app.tabs.len() as u16;
    let max = share.saturating_sub(2 + GAP).clamp(1, 24);
    let mut x = area.x + 2;
    for i in 0..app.tabs.len() {
        let (path, on_storage) = match &app.tabs.list[i] {
            Some(tab) => (&tab.cwd, tab.on_storage),
            None => (&app.cwd, app.on_storage),
        };
        let name = if on_storage {
            storage::NAME.to_string()
        } else {
            ui::display_name(app, path)
        };
        let name = fmt::ellipsize_end(&name, max as usize);
        let w = fmt::width(&name) as u16;
        let style = if i == app.tabs.at {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            th.dim
        };
        text(buf, x, y, &name, w, style);
        let close = x + w + 1;
        text(buf, close, y, "×", 1, th.faint);
        app.hits.push((Rect::new(x - 1, y, w + 2, 1), Hit::Tab(i)));
        app.hits
            .push((Rect::new(close - 1, y, 3, 1), Hit::CloseTab(i)));
        x = close + 1 + GAP;
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::entry::SortKey;
    use crate::tui::work::Msg;

    struct Fixture {
        root: PathBuf,
        app: App,
        rx: std::sync::mpsc::Receiver<Msg>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A browser in a fresh folder holding folders `a` and `b`, each with a
    /// few files.
    fn fixture(name: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("lsd-tabs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["a", "b"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            for file in ["1.txt", "2.txt", "3.txt"] {
                std::fs::write(root.join(dir).join(format!("{dir}{file}")), file).unwrap();
            }
        }
        let root = std::fs::canonicalize(&root).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let app = App::new(root.clone(), None, Sort::default(), false, tx);
        let mut f = Fixture { root, app, rx };
        f.settle();
        f
    }

    impl Fixture {
        /// Delivers folder listings until none are pending.
        fn settle(&mut self) {
            while let Ok(msg) = self.rx.recv_timeout(std::time::Duration::from_millis(200)) {
                if let Msg::Dir(path, result) = msg {
                    self.app.on_dir(path, result);
                }
            }
        }

        fn go(&mut self, dir: &str) {
            self.app.go(self.root.join(dir));
            self.settle();
        }

        fn selected(&self) -> &str {
            &self.app.current().unwrap().name
        }
    }

    #[test]
    fn each_tab_keeps_its_own_state() {
        let mut f = fixture("state");
        f.go("a");
        f.app.move_by(2);
        f.app.view = View::List;
        f.app.sort_by(SortKey::Name); // Name again: Z to A
        open(&mut f.app, f.root.clone());
        f.settle();
        assert_eq!(f.app.tabs.len(), 2);
        assert!(f.app.back.is_empty(), "a new tab starts without history");
        assert_eq!(f.app.view, View::List, "a new tab copies the view");
        f.go("b");
        f.app.view = View::Gallery;
        f.app.sort_by(SortKey::Size);
        f.app.set_filter("2".into());

        switch(&mut f.app, 0);
        f.settle();
        assert_eq!(f.app.cwd, f.root.join("a"));
        assert_eq!(f.app.view, View::List);
        assert!(f.app.sort.reverse && f.app.sort.key == SortKey::Name);
        assert!(f.app.filter.is_empty());
        assert_eq!(f.selected(), "a3.txt");
        assert_eq!(f.app.back, [Loc::Dir(f.root.clone())]);

        switch(&mut f.app, 1);
        f.settle();
        assert_eq!(f.app.cwd, f.root.join("b"));
        assert_eq!(f.app.view, View::Gallery);
        assert_eq!(f.app.sort.key, SortKey::Size);
        assert_eq!(f.app.filter.value(), "2");
        assert_eq!(f.app.visible.len(), 1);
        assert_eq!(f.selected(), "b2.txt");
        f.app.go_back();
        assert_eq!(f.app.cwd, f.root, "history goes back within the tab");
    }

    #[cfg(unix)]
    #[test]
    fn a_tab_on_storage_stays_there() {
        let mut f = fixture("storage");
        f.app.storage = storage::Storage::scanned();
        f.app.show_storage();
        open(&mut f.app, f.root.clone());
        f.settle();
        assert!(!f.app.on_storage, "a new tab opens on the folder");
        switch(&mut f.app, 0);
        assert!(f.app.on_storage);
        f.app.go_back();
        assert!(!f.app.on_storage);
        assert_eq!(f.app.cwd, f.root);
    }

    #[test]
    fn the_clipboard_is_shared() {
        let mut f = fixture("clip");
        f.go("a");
        open(&mut f.app, f.root.join("b"));
        f.settle();
        switch(&mut f.app, 0);
        let paths = f.app.targets();
        f.app.set_clip(paths, false);
        next(&mut f.app, None);
        assert_eq!(f.app.cwd, f.root.join("b"));
        let clip = f.app.clip.as_ref().expect("copied in the other tab");
        assert_eq!(clip.paths, [f.root.join("a/a1.txt")]);
    }

    #[test]
    fn a_listing_for_another_tab_never_lands_in_this_one() {
        let mut f = fixture("listing");
        f.go("a");
        open(&mut f.app, f.root.join("b"));
        // Tab 2 starts loading b, then tab 1 shows before it arrives.
        switch(&mut f.app, 0);
        f.settle();
        assert_eq!(f.app.cwd, f.root.join("a"));
        assert!(f.app.visible.iter().all(|&i| {
            let e = &f.app.list.entries[i];
            e.path.parent() == Some(Path::new(&f.root.join("a")))
        }));
        // b's listing was kept, so tab 2 shows at once.
        assert!(f.app.dirs.contains_key(&f.root.join("b")));
        switch(&mut f.app, 1);
        assert_eq!(f.selected(), "b1.txt");
    }

    #[test]
    fn counts_pick_tabs_and_moves_wrap() {
        let mut f = fixture("counts");
        open(&mut f.app, f.root.join("a"));
        open(&mut f.app, f.root.join("b"));
        f.settle();
        assert_eq!(f.app.tabs.at, 2);
        next(&mut f.app, None);
        assert_eq!(f.app.cwd, f.root, "gt wraps to the first tab");
        prev(&mut f.app, None);
        assert_eq!(f.app.cwd, f.root.join("b"), "gT wraps to the last");
        next(&mut f.app, Some(2));
        assert_eq!(f.app.cwd, f.root.join("a"), "2gt is the second tab");
        next(&mut f.app, Some(9));
        assert_eq!(f.app.tabs.at, 1, "there is no ninth tab");
    }

    #[test]
    fn closing_the_last_tab_quits() {
        let mut f = fixture("close");
        open(&mut f.app, f.root.join("a"));
        open(&mut f.app, f.root.join("b"));
        f.settle();
        // Closing a tab before the current one keeps the current one.
        close(&mut f.app, 0);
        assert_eq!(f.app.cwd, f.root.join("b"));
        close_current(&mut f.app);
        assert!(!f.app.quit);
        // The folder written to --cwd-file is the tab left showing.
        assert_eq!(f.app.cwd, f.root.join("a"));
        close_current(&mut f.app);
        assert!(f.app.quit);
        assert_eq!(f.app.cwd, f.root.join("a"));
    }
}
