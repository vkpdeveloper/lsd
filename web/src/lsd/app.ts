// lsd's state and what every key and click does to it. Drawing is in
// draw.ts. This follows the real browser (src/tui/app.rs and input.rs), on a
// pretend disk.

import {
  HOME,
  LOGIN,
  TRASH,
  Disk,
  baseName,
  copyOf,
  diffOf,
  ext,
  hidden,
  holds,
  hostOf,
  isTable,
  join,
  kindOf,
  makeDisk,
  newFolder,
  parentOf,
  parseCsv,
  sizeOf,
  type Node,
  type Table,
  type Value,
} from "./fs";
import { MOVES, info, lookup, type Action } from "./keymap";

export type View = "icons" | "list" | "columns" | "gallery";
export const VIEWS: View[] = ["icons", "list", "columns", "gallery"];
export type SortKey = "name" | "kind" | "date" | "size";
const SORTS: SortKey[] = ["name", "kind", "date", "size"];

export interface Tab {
  cwd: string;
  sel: number;
  scroll: number;
  view: View;
  sort: { key: SortKey; reverse: boolean };
  filter: string;
  back: string[];
  fwd: string[];
  /// Marked items, by id.
  marks: Set<number>;
  storage: boolean;
}

export interface Grid {
  name: string;
  head: string[];
  types?: string[];
  rows: Value[][];
  numeric: boolean[];
  /// Row order after sorting.
  order: number[];
  sort?: { col: number; down: boolean };
  r: number;
  c: number;
  top: number;
  left: number;
}

export interface MenuItem {
  label: string;
  key: string;
  action: Action;
}

export interface Send {
  ids: number[];
  what: string;
  machine: number;
  /// The folder shown on each machine.
  at: string[];
  sel: number;
  typing?: string;
}

export interface Place {
  name: string;
  kind: "folder" | "trash" | "storage" | "server";
  path: string;
}

export interface Junk {
  name: string;
  detail: string;
  bytes: number;
  picked: boolean;
}

export type Mode =
  | { kind: "normal" }
  | { kind: "visual"; anchor: number }
  | { kind: "filter" }
  | { kind: "command"; line: string }
  | { kind: "rename"; id: number; text: string[]; cursor: number }
  | { kind: "confirm"; what: "trash" | "delete" | "empty" | "clear"; paths: string[] }
  | { kind: "help" }
  | { kind: "quicklook" }
  | { kind: "table"; grid: Grid; help: boolean }
  | { kind: "db"; name: string; tables: Table[]; t: number; grid: Grid; inList: boolean; help: boolean }
  | { kind: "diff"; full: boolean; top: number }
  | { kind: "sidebar"; at: number }
  | { kind: "menu"; x: number; y: number; items: MenuItem[]; at: number }
  | { kind: "send"; send: Send }
  | { kind: "settings"; at: number }
  | { kind: "shell"; cwd: string };

export type Hit =
  | { kind: "item"; i: number }
  | { kind: "background" }
  | { kind: "go"; path: string }
  | { kind: "reveal"; path: string }
  | { kind: "server"; host: string }
  | { kind: "storage" }
  | { kind: "view"; view: View }
  | { kind: "sort"; key: SortKey }
  | { kind: "tab"; i: number }
  | { kind: "close"; i: number }
  | { kind: "keys"; keys: string[] }
  | { kind: "act"; action: Action }
  | { kind: "menu"; i: number }
  | { kind: "cell"; r: number; c: number }
  | { kind: "table"; i: number }
  | { kind: "pick"; i: number }
  | { kind: "machine"; i: number }
  | { kind: "junk"; i: number }
  | { kind: "pane" }
  | { kind: "block" };

interface Step {
  label: string;
  undo: () => void;
  redo: () => void;
}

interface Status {
  text: string;
  error: boolean;
  undo: boolean;
}

const SERVERS = ["web", "backup"];
const WHICH_KEY_DELAY = 200;
const DOUBLE_CLICK = 400;

export const SETTINGS = [
  "View",
  "Hidden files",
  "Sort by",
  "Reverse order",
  "Folders first",
  "Group by",
  "Preview pane",
  "Sidebar",
  "Mouse",
  "Text icons",
  "Usage stats",
] as const;

const cap = (s: string): string => s[0].toUpperCase() + s.slice(1);

export function sortLabel(sort: Tab["sort"]): string {
  const names: Record<SortKey, [string, string]> = {
    name: ["Name, A to Z", "Name, Z to A"],
    kind: ["Kind, A to Z", "Kind, Z to A"],
    date: ["Date Modified, newest first", "Date Modified, oldest first"],
    size: ["Size, largest first", "Size, smallest first"],
  };
  return names[sort.key][sort.reverse ? 1 : 0];
}

/// “photo.png” or "3 items".
export const describe = (names: string[]): string => (names.length === 1 ? `“${names[0]}”` : `${names.length} items`);

export class App {
  readonly now = Date.now();
  disk = new Disk(makeDisk(this.now));
  tabs: Tab[] = [];
  tab = 0;
  mode: Mode = { kind: "normal" };
  clip?: { ids: number[]; cut: boolean };
  status?: Status;
  keys = { count: "", seq: [] as string[], op: undefined as "copy" | "cut" | undefined, letter: false, open: false };
  sidebar = true;
  preview = true;
  hidden = false;
  /// Whether .env values show.
  reveal = false;
  mouse = true;
  foldersFirst = false;
  groupBy = 0;
  textIcons = 0;
  usageStats = false;
  recent: string[] = [];
  /// What the folder shows, after hidden files, the filter and the sort.
  items: Node[] = [];
  /// Set while drawing: how many items a page is, and the icon grid's width.
  page = 10;
  gridCols = 1;
  /// How many times taller than wide a cell is, so pictures keep their shape.
  ratio = 2;
  /// Asks the next frame to scroll the selection into view.
  follow = true;
  paneTop = 0;
  help = { search: "", typing: false, top: 0 };
  junk: Junk[] = makeJunk();
  junkAt = 0;
  private undoSteps: Step[] = [];
  private redoSteps: Step[] = [];
  private lastLetter = "";
  private lastFilter = "";
  private lastClick = { at: 0, i: -1 };
  private timer?: ReturnType<typeof setTimeout>;
  /// Called after anything changes, to draw again.
  onChange: () => void = () => {};
  /// Called with what was just done, for the page around the terminal.
  onDo: (what: string) => void = () => {};
  /// Called to run lsd again, on a clean disk, after it quit.
  onRestart: () => void = () => {};

  constructor() {
    this.tabs = [this.newTab(`${HOME}/Pictures`)];
    this.recent = [`${HOME}/Pictures`];
    this.refresh();
  }

  private newTab(cwd: string, from?: Tab): Tab {
    return {
      cwd,
      sel: from?.sel ?? 0,
      scroll: 0,
      view: from?.view ?? "icons",
      sort: from ? { ...from.sort } : { key: "name", reverse: false },
      filter: "",
      back: [],
      fwd: [],
      marks: new Set(),
      storage: false,
    };
  }

  get t(): Tab {
    return this.tabs[this.tab];
  }

  get current(): Node | undefined {
    return this.items[this.t.sel];
  }

  pathOf(node: Node): string {
    return join(this.t.cwd, node.name);
  }

  get inTrash(): boolean {
    return this.t.cwd === TRASH || this.t.cwd.startsWith(`${TRASH}/`);
  }

  get remote(): boolean {
    return hostOf(this.t.cwd) !== "";
  }

  get readOnly(): boolean {
    return this.disk.readOnly(this.t.cwd);
  }

  places(): Place[] {
    const folder = (path: string): Place => ({ name: this.placeName(path), kind: "folder", path });
    return [
      ...["Desktop", "Developer", "Documents", "Downloads"].map((n) => folder(`${HOME}/${n}`)),
      { name: "Home", kind: "folder", path: HOME },
      folder(`${HOME}/Pictures`),
      ...this.recent.map(folder),
      { name: "Mac", kind: "folder", path: "/" },
      { name: "Trash", kind: "trash", path: TRASH },
      { name: "Storage", kind: "storage", path: "" },
      ...SERVERS.map((host): Place => ({ name: host, kind: "server", path: LOGIN[host] })),
    ];
  }

  /// How many of `places` are favorites, recent folders, locations, servers.
  placeGroups(): [string, number][] {
    return [
      ["Favorites", 6],
      ["Recent", this.recent.length],
      ["Locations", 3],
      ["Servers", SERVERS.length],
    ];
  }

  /// What a folder goes by: "Trash" for the Trash, a host for its top.
  placeName(path: string): string {
    if (path === TRASH) return "Trash";
    if (path === "/") return "Mac";
    const host = hostOf(path);
    if (host && parentOf(path) === undefined) return host;
    return baseName(path);
  }

  // Messages on the bottom line.

  say(text: string): void {
    this.status = { text, error: false, undo: false };
  }

  fail(text: string): void {
    this.status = { text, error: true, undo: false };
  }

  private did(text: string, step: Step): void {
    this.undoSteps.push(step);
    this.redoSteps = [];
    this.status = { text, error: false, undo: true };
  }

  private notHere(what: string): void {
    this.say(`${what} needs a real disk. This page is only a taste.`);
  }

  // The listing.

  refresh(keep?: number): void {
    const t = this.t;
    const keepId = keep ?? this.current?.id;
    const filter = t.filter.toLowerCase();
    const items = this.disk
      .list(t.cwd)
      .filter((n) => (this.hidden || !hidden(n)) && n.name.toLowerCase().includes(filter));
    const by: Record<SortKey, (a: Node, b: Node) => number> = {
      name: () => 0,
      kind: (a, b) => kindOf(a).localeCompare(kindOf(b)),
      date: (a, b) => b.modified - a.modified,
      size: (a, b) => sizeOf(b) - sizeOf(a),
    };
    const name = (a: Node, b: Node) => a.name.localeCompare(b.name, "en", { numeric: true, sensitivity: "base" });
    items.sort((a, b) => {
      if (this.foldersFirst && a.dir !== b.dir) return a.dir ? -1 : 1;
      const order = by[t.sort.key](a, b) || name(a, b);
      return t.sort.reverse ? -order : order;
    });
    this.items = items;
    const at = items.findIndex((n) => n.id === keepId);
    t.sel = at >= 0 ? at : Math.min(t.sel, Math.max(0, items.length - 1));
    this.follow = true;
    this.paneTop = 0;
  }

  select(i: number): void {
    const next = Math.max(0, Math.min(i, this.items.length - 1));
    if (next !== this.t.sel) this.paneTop = 0;
    this.t.sel = next;
    this.follow = true;
  }

  private selectName(name: string): void {
    const at = this.items.findIndex((n) => n.name === name);
    if (at >= 0) this.select(at);
  }

  /// Goes to a folder, remembering where it came from.
  go(path: string, select?: string): void {
    const t = this.t;
    if (!this.disk.get(path)) return this.fail(`No such folder: ${path}`);
    if (path !== t.cwd || t.storage) {
      if (!t.storage) t.back.push(t.cwd);
      t.fwd = [];
    }
    this.land(path, select);
  }

  private land(path: string, select?: string): void {
    const t = this.t;
    const wasRemote = hostOf(t.cwd);
    t.cwd = path;
    t.storage = false;
    t.filter = "";
    t.marks.clear();
    t.sel = 0;
    t.scroll = 0;
    this.mode = { kind: "normal" };
    this.refresh(-1);
    if (select) this.selectName(select);
    this.recent = [path, ...this.recent.filter((p) => p !== path)].slice(0, 5);
    const host = hostOf(path);
    if (host && host !== wasRemote) this.onDo("server");
    if (this.disk.readOnly(path)) this.onDo("archive");
    if (path === TRASH) this.onDo("trash-open");
  }

  /// Backs out of whatever is open. For the page's "try this" buttons.
  reset(): void {
    this.resetKeys();
    this.status = undefined;
    this.mode = { kind: "normal" };
    this.t.storage = false;
  }

  /// Selects the item at `path`, showing hidden files if it is one.
  jump(path: string): void {
    const dir = parentOf(path);
    if (dir === undefined) return;
    this.reset();
    if (baseName(path).startsWith(".")) this.hidden = true;
    this.go(dir, baseName(path));
    this.onChange();
  }

  private up(): void {
    const parent = parentOf(this.t.cwd);
    if (parent === undefined) return;
    this.go(parent, baseName(this.t.cwd));
  }

  private history(back: boolean): void {
    const t = this.t;
    const [from, to] = back ? [t.back, t.fwd] : [t.fwd, t.back];
    const path = from.pop();
    if (path === undefined) return;
    if (!t.storage) to.push(t.cwd);
    this.land(path);
  }

  /// `:cd`: `~`, `..`, a path from here, or `web:logs` on a server.
  private cd(arg: string): void {
    const host = hostOf(this.t.cwd);
    const home = host ? LOGIN[host] : HOME;
    let path: string;
    const colon = arg.indexOf(":");
    if (colon > 0 && SERVERS.includes(arg.slice(0, colon))) {
      const rest = arg.slice(colon + 1);
      const login = LOGIN[arg.slice(0, colon)];
      path = rest === "" ? login : rest.startsWith("/") ? `${arg.slice(0, colon)}:${rest}` : join(login, rest);
    } else if (arg === "" || arg === "~") {
      path = home;
    } else if (arg.startsWith("~/")) {
      path = join(home, arg.slice(2));
    } else if (arg.startsWith("/")) {
      path = host ? `${host}:${arg}` : arg;
    } else {
      path = this.t.cwd;
      for (const part of arg.split("/").filter(Boolean)) {
        path = part === ".." ? (parentOf(path) ?? path) : part === "." ? path : join(path, part);
      }
    }
    path = path.length > 1 && path.endsWith("/") && !path.endsWith(":/") ? path.slice(0, -1) : path;
    const node = this.disk.get(path);
    if (!node || !holds(node)) return this.fail(`No such folder: ${arg}`);
    this.go(path);
  }

  private connect(host: string): void {
    if (hostOf(this.t.cwd) === host) return this.go(LOGIN[host]);
    this.say(`Connecting to ${host}…`);
    this.later(450, () => {
      this.status = undefined;
      this.go(LOGIN[host]);
    });
  }

  private later(ms: number, f: () => void): void {
    setTimeout(() => {
      f();
      this.onChange();
    }, ms);
  }

  // Keys.

  /// One key, named the way the keymap names it: `j`, `G`, `ctrl+d`, `enter`.
  key(k: string): void {
    this.press(k);
    this.onChange();
  }

  private press(k: string): void {
    const mode = this.mode;
    switch (mode.kind) {
      case "shell":
        if (k === "enter") this.onRestart();
        return;
      case "filter":
        return this.filterKey(k);
      case "command":
        return this.commandKey(mode, k);
      case "rename":
        return this.renameKey(mode, k);
      case "confirm":
        return this.confirmKey(mode, k);
      case "help":
        return this.helpKey(k);
      case "quicklook":
        return this.lookKey(k);
      case "table":
        this.gridKey(mode, mode.grid, k);
        return;
      case "db":
        return this.dbKey(mode, k);
      case "diff":
        return this.diffKey(mode, k);
      case "sidebar":
        return this.sidebarKey(mode, k);
      case "menu":
        return this.menuKey(mode, k);
      case "send":
        return this.sendKey(mode.send, k);
      case "settings":
        return this.settingsKey(mode, k);
      default:
        if (this.t.storage && this.storageKey(k)) return;
        return this.browseKey(k);
    }
  }

  private resetKeys(): void {
    clearTimeout(this.timer);
    this.keys = { count: "", seq: [], op: undefined, letter: false, open: false };
  }

  /// Opens the which-key panel if the keys typed so far still wait.
  private wait(): void {
    clearTimeout(this.timer);
    if (this.keys.open) return;
    this.timer = setTimeout(() => {
      this.keys.open = true;
      this.onDo("which-key");
      this.onChange();
    }, WHICH_KEY_DELAY);
  }

  /// Normal and visual mode: counts, keys in a row, and `y` and `d` with a move.
  private browseKey(k: string): void {
    const ks = this.keys;
    this.status = undefined;
    if (ks.letter) {
      this.resetKeys();
      if (k.length === 1) {
        this.lastLetter = k;
        this.letter(k, 1);
      }
      return;
    }
    const pending = ks.count !== "" || ks.seq.length > 0 || ks.op !== undefined;
    if (k === "escape" && pending) return this.resetKeys();
    if (ks.seq.length === 0 && (/^[1-9]$/.test(k) || (k === "0" && ks.count !== ""))) {
      ks.count += k;
      return;
    }
    const count = ks.count === "" ? undefined : Number(ks.count);
    if (ks.op && ks.seq.length === 0) {
      const opKey = info(ks.op).keys[0][0];
      // The operator again: `yy` and `dd` take the selection.
      if (k === opKey) {
        const op = ks.op;
        this.resetKeys();
        return this.setClip(this.targets(count), op === "cut");
      }
      const after = lookup([opKey, k]);
      if (after.kind === "action") {
        this.resetKeys();
        return this.run(after.action, count);
      }
    }
    ks.seq.push(k);
    const found = lookup(ks.seq);
    if (found.kind === "prefix") return this.wait();
    if (found.kind === "none") return this.resetKeys();
    const action = found.action;
    if (ks.op) {
      const op = ks.op;
      this.resetKeys();
      if (!MOVES.has(action) || action === "left" || action === "right") return;
      const from = this.t.sel;
      const to = this.target(action, count) ?? from;
      const [a, b] = [Math.min(from, to), Math.max(from, to)];
      return this.setClip(this.items.slice(a, b + 1), op === "cut");
    }
    if ((action === "copy" || action === "cut") && this.mode.kind === "normal") {
      ks.op = action;
      ks.seq = [];
      return this.wait();
    }
    if (action === "jump_to_letter") {
      ks.letter = true;
      ks.seq = [];
      return this.wait();
    }
    this.resetKeys();
    this.run(action, count);
  }

  /// Where a move lands, or nothing when it can't move here.
  private target(action: Action, count?: number): number | undefined {
    const t = this.t;
    const n = this.items.length;
    if (n === 0) return undefined;
    const by = count ?? 1;
    const grid = t.view === "icons" ? this.gridCols : 1;
    const side = t.view === "icons" || t.view === "gallery";
    const clamp = (i: number) => Math.max(0, Math.min(i, n - 1));
    switch (action) {
      case "down":
        return clamp(t.sel + by * grid);
      case "up":
        return clamp(t.sel - by * grid);
      case "left":
        return side ? clamp(t.sel - by) : undefined;
      case "right":
        return side ? clamp(t.sel + by) : undefined;
      case "first":
        return clamp((count ?? 1) - 1);
      case "last":
        return count === undefined ? n - 1 : clamp(count - 1);
      case "row_start":
        return t.sel - (t.sel % grid);
      case "row_end":
        return clamp(t.sel - (t.sel % grid) + grid - 1);
      case "half_page_down":
        return clamp(t.sel + Math.max(1, Math.floor(this.page / 2)) * by);
      case "half_page_up":
        return clamp(t.sel - Math.max(1, Math.floor(this.page / 2)) * by);
      case "page_down":
        return clamp(t.sel + this.page * by);
      case "page_up":
        return clamp(t.sel - this.page * by);
      case "screen_top":
        return clamp(t.scroll * grid);
      case "screen_middle":
        return clamp(t.scroll * grid + Math.floor(this.page / 2));
      case "screen_bottom":
        return clamp(t.scroll * grid + this.page - 1);
      default:
        return undefined;
    }
  }

  private letter(ch: string, dir: 1 | -1): void {
    const n = this.items.length;
    for (let step = 1; step <= n; step++) {
      const i = (this.t.sel + dir * step + n * step) % n;
      if (this.items[i].name.toLowerCase().startsWith(ch.toLowerCase())) return this.select(i);
    }
  }

  /// What a command acts on: the marked items, else the selection.
  private targets(count?: number): Node[] {
    const marked = this.items.filter((n) => this.t.marks.has(n.id));
    if (marked.length > 0) return marked;
    return this.items.slice(this.t.sel, this.t.sel + (count ?? 1));
  }

  private visualRange(): Node[] {
    if (this.mode.kind !== "visual") return [];
    const [a, b] = [Math.min(this.mode.anchor, this.t.sel), Math.max(this.mode.anchor, this.t.sel)];
    return this.items.slice(a, b + 1);
  }

  private run(action: Action, count?: number): void {
    const t = this.t;
    const visual = this.mode.kind === "visual";
    const moved = this.target(action, count);
    if (MOVES.has(action) && moved !== undefined) return this.select(moved);
    const picked = (): Node[] => {
      if (!visual) return this.targets(count);
      const range = this.visualRange();
      this.mode = { kind: "normal" };
      return range;
    };
    switch (action) {
      case "left":
        return this.up();
      case "right": {
        const e = this.current;
        if (e && holds(e)) this.open();
        return;
      }
      case "next_letter":
      case "previous_letter":
        if (this.lastLetter) this.letter(this.lastLetter, action === "next_letter" ? 1 : -1);
        return;
      case "scroll_down":
      case "scroll_up":
        return this.scrollBy(action === "scroll_down" ? 1 : -1);
      case "open":
        return this.open();
      case "open_default":
        return this.say(`On your machine, “${this.current?.name ?? ""}” opens in its app`);
      case "parent":
        return this.up();
      case "back":
        return this.history(true);
      case "forward":
        return this.history(false);
      case "home":
        return this.go(this.remote ? LOGIN[hostOf(t.cwd)] : HOME);
      case "pick_place": {
        const at = this.places().findIndex((p) => p.kind !== "storage" && p.path === t.cwd);
        this.mode = { kind: "sidebar", at: Math.max(0, at) };
        return;
      }
      case "storage":
        return this.showStorage();
      case "zoxide":
        return this.notHere("zoxide");
      case "command_line":
        this.mode = { kind: "command", line: "" };
        return;
      case "settings":
        this.mode = { kind: "settings", at: 0 };
        this.onDo("settings");
        return;
      case "filter":
        this.mode = { kind: "filter" };
        return;
      case "next_match":
      case "previous_match":
        return this.again(action === "next_match" ? 1 : -1);
      case "find_files":
      case "search_text":
      case "find_home":
        return this.notHere("Find");
      case "clear":
        if (visual) this.mode = { kind: "normal" };
        else if (t.filter !== "") this.setFilter("");
        else t.marks.clear();
        return;
      case "quick_look":
        if (!this.current) return;
        this.mode = { kind: "quicklook" };
        this.paneTop = 0;
        this.onDo("quicklook");
        return;
      case "copy":
      case "copy_selection":
        return this.setClip(picked(), false);
      case "cut":
      case "cut_selection":
        return this.setClip(picked(), true);
      case "paste":
        return this.paste();
      case "copy_path":
      case "copy_name": {
        const names = action === "copy_name";
        const list = this.targets(count).map((n) => (names ? n.name : this.pathOf(n)));
        if (list.length === 0) return;
        void navigator.clipboard?.writeText(list.join("\n")).catch(() => {});
        const what = names ? "name" : "path";
        return this.say(list.length === 1 ? `Copied ${what}` : `Copied ${list.length} ${what}s`);
      }
      case "select_range":
        this.mode = visual ? { kind: "normal" } : { kind: "visual", anchor: t.sel };
        return;
      case "other_end":
        if (this.mode.kind === "visual") {
          const anchor = this.mode.anchor;
          this.mode.anchor = t.sel;
          this.select(anchor);
        }
        return;
      case "mark":
        for (const n of this.items.slice(t.sel, t.sel + (count ?? 1))) {
          if (!t.marks.delete(n.id)) t.marks.add(n.id);
        }
        this.onDo("mark");
        return this.select(t.sel + (count ?? 1));
      case "rename":
        return this.startRename("extension");
      case "rename_at_start":
        return this.startRename("start");
      case "rename_at_end":
        return this.startRename("end");
      case "replace_name":
        return this.startRename("name");
      case "replace_all":
        return this.startRename("all");
      case "rename_many":
        return this.notHere("Renaming many in your editor");
      case "new_folder":
        return this.makeFolder();
      case "extract":
        return this.extract();
      case "compress":
        return this.notHere("Compress");
      case "copy_to":
        return this.openSend();
      case "actions":
        return this.notHere("Your own actions");
      case "trash":
        return this.askTrash(picked());
      case "empty_trash": {
        const all = this.disk.list(TRASH);
        if (all.length === 0) return this.say("The Trash is empty");
        this.mode = { kind: "confirm", what: "empty", paths: all.map((n) => join(TRASH, n.name)) };
        return;
      }
      case "put_back":
        return this.putBack(picked());
      case "undo":
      case "redo":
        return this.undoRedo(action === "redo");
      case "tasks":
        return this.say("No copies or moves running");
      case "reveal":
        return this.say("No Finder in a browser tab");
      case "tags":
        return this.notHere("Tags");
      case "view_icons":
      case "view_list":
      case "view_columns":
      case "view_gallery":
        return this.setView(action.slice(5) as View);
      case "align_top":
        t.scroll = Math.floor(t.sel / (t.view === "icons" ? this.gridCols : 1));
        this.follow = false;
        return;
      case "align_middle":
      case "align_bottom": {
        const rows = Math.max(1, Math.floor(this.page / (t.view === "icons" ? this.gridCols : 1)));
        const row = Math.floor(t.sel / (t.view === "icons" ? this.gridCols : 1));
        t.scroll = Math.max(0, row - (action === "align_middle" ? Math.floor(rows / 2) : rows - 1));
        this.follow = false;
        return;
      }
      case "toggle_hidden":
        this.hidden = !this.hidden;
        this.refresh();
        this.onDo("hidden");
        return this.say(this.hidden ? "Showing hidden files" : "Hiding hidden files");
      case "toggle_env_values":
        this.reveal = !this.reveal;
        this.onDo("env");
        return this.say(this.reveal ? "Showing .env values" : "Hiding .env values");
      case "toggle_preview":
        this.preview = !this.preview;
        return;
      case "toggle_sidebar":
        this.sidebar = !this.sidebar;
        return;
      case "toggle_mouse":
        this.mouse = !this.mouse;
        return this.say(this.mouse ? "Mouse on" : "Mouse off");
      case "sort":
        return this.sortBy(SORTS[(SORTS.indexOf(t.sort.key) + 1) % SORTS.length]);
      case "reverse_sort":
        t.sort.reverse = !t.sort.reverse;
        this.refresh();
        return this.say(`Sorted by ${sortLabel(t.sort)}`);
      case "toggle_groups":
        return this.notHere("Groups");
      case "diff":
      case "full_diff": {
        const e = this.current;
        if (e?.dir) return this.say("Folders have no diff");
        if (!e || !diffOf(e)) return this.say("No changes to show");
        this.mode = { kind: "diff", full: action === "full_diff", top: 0 };
        this.onDo("diff");
        return;
      }
      case "help":
        this.mode = { kind: "help" };
        this.help = { search: "", typing: false, top: 0 };
        this.onDo("help");
        return;
      case "new_tab":
        this.tabs.splice(this.tab + 1, 0, this.newTab(t.cwd, t));
        this.tab += 1;
        this.refresh(-1);
        this.select(t.sel);
        this.onDo("tab");
        return;
      case "next_tab":
        return this.showTab(count === undefined ? (this.tab + 1) % this.tabs.length : count - 1);
      case "previous_tab":
        return this.showTab((this.tab - (count ?? 1) + this.tabs.length * (count ?? 1)) % this.tabs.length);
      case "close_tab":
        return this.closeTab(this.tab);
      case "quit":
        return this.quitTo(t.cwd);
      case "quit_stay_put":
        return this.quitTo(HOME);
      default:
        return;
    }
  }

  private scrollBy(rows: number): void {
    this.t.scroll = Math.max(0, this.t.scroll + rows);
    this.follow = false;
  }

  private setView(view: View): void {
    this.t.view = view;
    this.t.scroll = 0;
    this.follow = true;
    this.onDo(`view:${view}`);
  }

  private sortBy(key: SortKey): void {
    const t = this.t;
    t.sort = { key, reverse: t.sort.key === key ? !t.sort.reverse : false };
    if (t.sort.key !== key) t.sort.reverse = false;
    this.refresh();
    this.say(`Sorted by ${sortLabel(t.sort)}`);
  }

  private showTab(i: number): void {
    if (i < 0 || i >= this.tabs.length) return;
    this.tab = i;
    this.mode = { kind: "normal" };
    const sel = this.t.sel;
    this.refresh(-1);
    this.select(sel);
  }

  private closeTab(i: number): void {
    if (this.tabs.length === 1) return this.quitTo(this.t.cwd);
    this.tabs.splice(i, 1);
    this.showTab(Math.min(this.tab > i ? this.tab - 1 : this.tab, this.tabs.length - 1));
  }

  private quitTo(cwd: string): void {
    this.resetKeys();
    this.mode = { kind: "shell", cwd: hostOf(cwd) ? HOME : cwd };
    this.onDo("quit");
  }

  /// Enter: into folders and archives, tables and databases in their own
  /// screens. The rest would open in an editor or an app.
  private open(): void {
    const e = this.current;
    if (!e) return;
    if (holds(e)) return this.go(this.pathOf(e));
    if (isTable(e)) {
      const [head, ...rows] = parseCsv(e.text ?? "");
      this.mode = { kind: "table", grid: makeGrid(e.name, head, rows), help: false };
      this.onDo("table");
      return;
    }
    if (e.db) {
      const tables = e.db;
      this.mode = { kind: "db", name: e.name, tables, t: 0, grid: tableGrid(tables[0]), inList: false, help: false };
      this.onDo("db");
      return;
    }
    const where = e.pic ? "in its app" : ext(e.name) === "md" ? "in Leaf, right in the terminal" : "in your editor";
    this.say(`On your machine, “${e.name}” opens ${where}. Space shows it here.`);
  }

  // The filter and the command line.

  private setFilter(text: string): void {
    this.t.filter = text;
    this.refresh();
    this.t.sel = Math.min(this.t.sel, Math.max(0, this.items.length - 1));
  }

  /// The keys of a one-line field. Returns the new text, or nothing when
  /// the key isn't for the field.
  private edit(text: string, k: string): string | undefined {
    if (k === "backspace") return text.slice(0, -1);
    if (k === "ctrl+u") return "";
    if (k === "ctrl+w") return text.replace(/\S+\s*$/, "");
    if (k === "space") return `${text} `;
    if (k.length === 1) return text + k;
    return undefined;
  }

  private filterKey(k: string): void {
    const t = this.t;
    if (k === "escape") {
      this.setFilter("");
      this.mode = { kind: "normal" };
      return;
    }
    if (k === "enter") {
      this.mode = { kind: "normal" };
      if (t.filter !== "") {
        this.lastFilter = t.filter;
        this.onDo("filter");
      }
      return;
    }
    const text = this.edit(t.filter, k);
    if (text !== undefined) this.setFilter(text);
  }

  /// `n` and `N`: the next item the last filter matches.
  private again(dir: 1 | -1): void {
    const word = (this.t.filter || this.lastFilter).toLowerCase();
    const n = this.items.length;
    if (!word || n === 0) return;
    for (let step = 1; step <= n; step++) {
      const i = (this.t.sel + dir * step + n * step) % n;
      if (this.items[i].name.toLowerCase().includes(word)) return this.select(i);
    }
  }

  private commandKey(mode: { kind: "command"; line: string }, k: string): void {
    if (k === "escape" || (k === "backspace" && mode.line === "")) {
      this.mode = { kind: "normal" };
      return;
    }
    if (k === "enter") {
      this.mode = { kind: "normal" };
      return this.ex(mode.line.trim());
    }
    const text = this.edit(mode.line, k);
    if (text !== undefined) mode.line = text;
  }

  private ex(line: string): void {
    const space = line.indexOf(" ");
    const [cmd, arg] = space < 0 ? [line, ""] : [line.slice(0, space), line.slice(space + 1).trim()];
    if (/^\d+$/.test(cmd)) return this.select(Number(cmd) - 1);
    switch (cmd) {
      case "":
        return;
      case "q":
      case "q!":
      case "quit":
      case "wq":
      case "x":
        return this.closeTab(this.tab);
      case "qa":
      case "qa!":
      case "qall":
      case "wqa":
      case "xa":
        return this.quitTo(this.t.cwd);
      case "cd":
        this.onDo("cd");
        return this.cd(arg);
      case "z":
        return this.notHere("zoxide");
      case "h":
      case "help":
        return this.run("help");
      case "set":
      case "settings":
        return this.run("settings");
      case "df":
      case "disk":
      case "storage":
        return this.showStorage();
      case "fix":
      case "feedback":
        this.onDo("fix");
        return this.say("This page sends nothing. Open an issue on github.com/vkpdeveloper/lsd");
      default:
        return this.fail(`Unknown command: ${line}`);
    }
  }

  // Copy, cut and paste.

  private setClip(nodes: Node[], cut: boolean): void {
    if (nodes.length === 0) return;
    if (cut && this.cantChange("cut")) return;
    this.t.marks.clear();
    this.mode = { kind: "normal" };
    this.clip = { ids: nodes.map((n) => n.id), cut };
    this.clipFrom = this.t.cwd;
    this.say(`${cut ? "Cut" : "Copied"} ${describe(nodes.map((n) => n.name))}`);
    this.onDo("copy");
  }

  /// The folder the clipboard's items are in.
  clipFrom = "";

  /// Whether `p` would put the clipboard somewhere new.
  pasteHere(): boolean {
    return this.clip !== undefined && this.clipFrom !== this.t.cwd && !this.readOnly;
  }

  private cantChange(what: string): boolean {
    if (this.readOnly) {
      this.fail(`Can't ${what} inside an archive. Copy items out with yy.`);
      return true;
    }
    return false;
  }

  private paste(): void {
    const clip = this.clip;
    if (!clip) return this.say("Nothing to paste");
    if (this.cantChange("paste")) return;
    const from = this.clipFrom;
    const to = this.t.cwd;
    const nodes = this.disk.list(from).filter((n) => clip.ids.includes(n.id));
    if (nodes.length === 0) {
      this.clip = undefined;
      return this.say("Nothing to paste");
    }
    const names = nodes.map((n) => n.name);
    if (clip.cut) {
      if (from === to) return;
      const moves = nodes.map((n) => ({ old: n.name, name: this.disk.freeName(to, n.name) }));
      const forth = () => moves.forEach((m) => this.disk.move(join(from, m.old), to, m.name));
      forth();
      this.clip = undefined;
      this.did(`Moved ${describe(names)}`, {
        label: `move of ${describe(names)}`,
        undo: () => moves.forEach((m) => this.disk.move(join(to, m.name), from, m.old)),
        redo: forth,
      });
    } else {
      const copies = nodes.map((n) => {
        const copy = copyOf(n, Date.now());
        copy.name = this.disk.freeName(to, n.name);
        if (this.disk.repo(to)) copy.git = "U";
        this.disk.add(to, copy);
        return copy;
      });
      this.did(`Copied ${describe(names)}`, {
        label: `copy of ${describe(names)}`,
        undo: () => copies.forEach((c) => this.disk.remove(join(to, c.name))),
        redo: () => copies.forEach((c) => this.disk.add(to, c)),
      });
      this.refresh(copies[0].id);
    }
    this.refresh();
    this.onDo("paste");
  }

  // Rename and new folder.

  private startRename(at: "extension" | "start" | "end" | "name" | "all"): void {
    const e = this.current;
    if (!e || this.cantChange("rename")) return;
    const name = Array.from(e.name);
    const dot = e.dir ? -1 : e.name.lastIndexOf(".");
    const stem = dot > 0 ? dot : name.length;
    const [text, cursor] =
      at === "start"
        ? [name, 0]
        : at === "end"
          ? [name, name.length]
          : at === "name"
            ? [name.slice(stem), 0]
            : at === "all"
              ? [[], 0]
              : [name, stem];
    this.mode = { kind: "rename", id: e.id, text, cursor };
  }

  private renameKey(mode: { kind: "rename"; id: number; text: string[]; cursor: number }, k: string): void {
    const { text } = mode;
    if (k === "escape") {
      this.mode = { kind: "normal" };
      return;
    }
    if (k === "enter") return this.rename(mode.id, text.join("").trim());
    if (k === "left" || k === "ctrl+b") mode.cursor = Math.max(0, mode.cursor - 1);
    else if (k === "right" || k === "ctrl+f") mode.cursor = Math.min(text.length, mode.cursor + 1);
    else if (k === "home" || k === "ctrl+a") mode.cursor = 0;
    else if (k === "end" || k === "ctrl+e") mode.cursor = text.length;
    else if (k === "backspace") {
      if (mode.cursor > 0) text.splice(--mode.cursor, 1);
    } else if (k === "delete") text.splice(mode.cursor, 1);
    else if (k === "ctrl+u") {
      text.splice(0, mode.cursor);
      mode.cursor = 0;
    } else if (k === "space" || k.length === 1) {
      const ch = k === "space" ? " " : k;
      if (ch !== "/") text.splice(mode.cursor++, 0, ch);
    }
  }

  private rename(id: number, name: string): void {
    this.mode = { kind: "normal" };
    const dir = this.t.cwd;
    const node = this.items.find((n) => n.id === id);
    if (!node || name === "" || name === node.name) return;
    if (this.disk.list(dir).some((n) => n.name === name)) return this.fail(`Could not rename: “${name}” is taken`);
    const old = node.name;
    const set = (to: string) => {
      const found = this.disk.list(dir).find((n) => n.id === id);
      if (found) found.name = to;
    };
    set(name);
    this.did(`Renamed to “${name}”`, { label: `rename of “${old}”`, undo: () => set(old), redo: () => set(name) });
    this.refresh(id);
    this.onDo("rename");
  }

  private makeFolder(): void {
    if (this.cantChange("make folders")) return;
    const dir = this.t.cwd;
    const folder = newFolder(this.disk.freeName(dir, "untitled folder"), Date.now());
    this.disk.add(dir, folder);
    if (this.t.filter !== "") this.t.filter = "";
    this.undoSteps.push({
      label: `new folder “${folder.name}”`,
      undo: () => this.disk.remove(join(dir, folder.name)),
      redo: () => this.disk.add(dir, folder),
    });
    this.refresh(folder.id);
    this.startRename("end");
    this.onDo("folder");
  }

  /// `X`: unpacks an archive into a new folder next to it.
  private extract(): void {
    const e = this.current;
    if (!e?.archive) return this.say("Select an archive to extract");
    if (this.cantChange("extract")) return;
    if (this.remote) return this.fail("Extract works on this computer, not on a server");
    const dir = this.t.cwd;
    const inside = e.children ?? [];
    // An archive that holds a single folder gives that folder's contents.
    const source = inside.length === 1 && inside[0].dir ? (inside[0].children ?? []) : inside;
    const folder = newFolder(this.disk.freeName(dir, e.name.replace(/\.[^.]+$/, "")), Date.now());
    folder.children = source.map((n) => copyOf(n, Date.now()));
    this.disk.add(dir, folder);
    this.did(`Extracted “${e.name}”`, {
      label: `extract of “${e.name}”`,
      undo: () => this.disk.remove(join(dir, folder.name)),
      redo: () => this.disk.add(dir, folder),
    });
    this.refresh(folder.id);
    this.onDo("extract");
  }

  // The Trash, and undo.

  private askTrash(nodes: Node[]): void {
    if (nodes.length === 0 || this.cantChange("delete")) return;
    const paths = nodes.map((n) => this.pathOf(n));
    // In the Trash and on a server, there is nowhere to put it back from.
    const forGood = this.inTrash || this.remote;
    this.mode = { kind: "confirm", what: forGood ? "delete" : "trash", paths };
  }

  private confirmKey(mode: { kind: "confirm"; what: string; paths: string[] }, k: string): void {
    this.mode = { kind: "normal" };
    if (k !== "y" && k !== "enter") return;
    const names = mode.paths.map(baseName);
    if (mode.what === "clear") return this.clearJunk();
    if (mode.what === "trash") {
      const moves = mode.paths.map((from) => {
        const name = this.disk.freeName(TRASH, baseName(from));
        return { from, name };
      });
      const forth = () =>
        moves.forEach((m) => {
          const node = this.disk.get(m.from);
          if (node) node.origin = m.from;
          this.disk.move(m.from, TRASH, m.name);
        });
      forth();
      this.t.marks.clear();
      this.did(`Moved ${describe(names)} to the Trash`, {
        label: `move to the Trash of ${describe(names)}`,
        undo: () => moves.forEach((m) => this.disk.move(join(TRASH, m.name), parentOf(m.from) ?? "/", baseName(m.from))),
        redo: forth,
      });
      this.onDo("trash");
    } else {
      mode.paths.forEach((p) => this.disk.remove(p));
      this.t.marks.clear();
      this.say(mode.what === "empty" ? "Emptied the Trash" : `Deleted ${describe(names)}`);
      this.onDo("delete");
    }
    this.refresh();
  }

  private putBack(nodes: Node[]): void {
    if (this.t.cwd !== TRASH) return this.say("Only items in the Trash itself can be put back");
    if (nodes.length === 0) return;
    const known = nodes.filter((n) => n.origin !== undefined);
    if (known.length === 0) return this.say(`lsd doesn't know where “${nodes[0].name}” came from`);
    const moves = known.map((n) => {
      const dir = parentOf(n.origin ?? "") ?? HOME;
      this.disk.ensure(dir, Date.now());
      return { trashed: n.name, dir, name: this.disk.freeName(dir, baseName(n.origin ?? n.name)) };
    });
    const forth = () => moves.forEach((m) => this.disk.move(join(TRASH, m.trashed), m.dir, m.name));
    forth();
    const names = known.map((n) => n.name);
    this.t.marks.clear();
    this.did(`Put back ${describe(names)}`, {
      label: `put back of ${describe(names)}`,
      undo: () => moves.forEach((m) => this.disk.move(join(m.dir, m.name), TRASH, m.trashed)),
      redo: forth,
    });
    this.refresh();
    this.onDo("putback");
  }

  private undoRedo(redo: boolean): void {
    const [from, to] = redo ? [this.redoSteps, this.undoSteps] : [this.undoSteps, this.redoSteps];
    const step = from.pop();
    if (!step) return this.say(redo ? "Nothing to redo" : "Nothing to undo");
    if (redo) step.redo();
    else step.undo();
    to.push(step);
    this.refresh();
    this.say(`${redo ? "Redid" : "Undid"} ${step.label}`);
    this.onDo("undo");
  }

  // The `?` list, Quick Look, and the diff.

  private helpKey(k: string): void {
    const h = this.help;
    if (h.typing) {
      if (k === "enter") h.typing = false;
      else if (k === "escape") {
        h.typing = false;
        h.search = "";
      } else {
        const text = this.edit(h.search, k);
        if (text !== undefined) {
          h.search = text;
          h.top = 0;
          if (text.length >= 2) this.onDo("help-search");
        }
      }
      return;
    }
    if (k === "/") h.typing = true;
    else if (k === "j" || k === "down" || k === "ctrl+e") h.top += 1;
    else if (k === "k" || k === "up" || k === "ctrl+y") h.top = Math.max(0, h.top - 1);
    else if (k === "ctrl+d" || k === "page_down" || k === "space") h.top += 10;
    else if (k === "ctrl+u" || k === "page_up") h.top = Math.max(0, h.top - 10);
    else if (k === "g") h.top = 0;
    else if (k === "G") h.top = 999;
    else if (k === "escape" && h.search !== "") h.search = "";
    else if (k === "escape" || k === "q" || k === "?") this.mode = { kind: "normal" };
  }

  private lookKey(k: string): void {
    if (k === "space" || k === "escape" || k === "q") this.mode = { kind: "normal" };
    else if (k === "down" || k === "j" || k === "right" || k === "l") this.select(this.t.sel + 1);
    else if (k === "up" || k === "k" || k === "left" || k === "h") this.select(this.t.sel - 1);
    else if (k === "ctrl+d") this.paneTop += 8;
    else if (k === "ctrl+u") this.paneTop = Math.max(0, this.paneTop - 8);
    else if (k === "enter") {
      this.mode = { kind: "normal" };
      this.open();
    }
  }

  private diffKey(mode: { kind: "diff"; full: boolean; top: number }, k: string): void {
    const e = this.current;
    const lines = (e && diffOf(e)?.lines) || [];
    const hunk = (from: number, dir: 1 | -1): number => {
      for (let i = from + dir; i >= 0 && i < lines.length; i += dir) {
        if (lines[i].kind === "@") return i;
      }
      return from;
    };
    if (k === "j" || k === "down") mode.top += 1;
    else if (k === "k" || k === "up") mode.top = Math.max(0, mode.top - 1);
    else if (k === "ctrl+d" || k === "ctrl+f") mode.top += 8;
    else if (k === "ctrl+u" || k === "ctrl+b") mode.top = Math.max(0, mode.top - 8);
    else if (k === "g") mode.top = 0;
    else if (k === "G") mode.top = lines.length;
    else if (k === "n" || k === "]") mode.top = hunk(mode.top, 1);
    else if (k === "N" || k === "[") mode.top = hunk(mode.top, -1);
    else if (k === "enter") mode.full = !mode.full;
    else if (k === "escape" || k === "q" || k === "d") this.mode = { kind: "normal" };
    mode.top = Math.min(mode.top, Math.max(0, lines.length - 1));
  }

  // Tables and databases.

  private gridKey(mode: { help: boolean }, g: Grid, k: string): boolean {
    if (mode.help) {
      mode.help = false;
      return true;
    }
    const rows = g.rows.length;
    const cols = g.head.length;
    const half = Math.max(1, Math.floor(this.page / 2));
    const clamp = (v: number, max: number) => Math.max(0, Math.min(v, max - 1));
    switch (k) {
      case "j":
      case "down":
        g.r = clamp(g.r + 1, rows);
        break;
      case "k":
      case "up":
        g.r = clamp(g.r - 1, rows);
        break;
      case "l":
      case "right":
      case "tab":
        g.c = clamp(g.c + 1, cols);
        break;
      case "h":
      case "left":
        g.c = clamp(g.c - 1, cols);
        break;
      case "g":
        g.r = 0;
        break;
      case "G":
        g.r = rows - 1;
        break;
      case "0":
        g.c = 0;
        break;
      case "$":
        g.c = cols - 1;
        break;
      case "ctrl+d":
      case "ctrl+f":
        g.r = clamp(g.r + half, rows);
        break;
      case "ctrl+u":
      case "ctrl+b":
        g.r = clamp(g.r - half, rows);
        break;
      case "s":
        sortGrid(g);
        break;
      case "?":
        mode.help = true;
        break;
      case "enter":
      case "i":
      case "o":
      case "O":
        this.say("Editing cells is in the real lsd. Nothing here is saved.");
        break;
      case "q":
      case "escape":
        this.mode = { kind: "normal" };
        break;
      default:
        return false;
    }
    return true;
  }

  private dbKey(mode: Extract<Mode, { kind: "db" }>, k: string): void {
    const show = (t: number) => {
      mode.t = (t + mode.tables.length) % mode.tables.length;
      mode.grid = tableGrid(mode.tables[mode.t]);
    };
    this.status = undefined;
    if (mode.help) {
      mode.help = false;
      return;
    }
    if (k === "J") return show(mode.t + 1);
    if (k === "K") return show(mode.t - 1);
    if (k === "e" || k === "E") return this.say("The SQL editor, with completion, is in the real lsd");
    if (mode.inList) {
      if (k === "j" || k === "down") show(mode.t + 1);
      else if (k === "k" || k === "up") show(mode.t - 1);
      else if (k === "l" || k === "right" || k === "enter") mode.inList = false;
      else if (k === "q" || k === "escape") this.mode = { kind: "normal" };
      else if (k === "?") mode.help = true;
      return;
    }
    if ((k === "h" || k === "left") && mode.grid.c === 0) {
      mode.inList = true;
      return;
    }
    this.gridKey(mode, mode.grid, k);
  }

  // The sidebar, picked with `gs`.

  private sidebarKey(mode: { kind: "sidebar"; at: number }, k: string): void {
    const places = this.places();
    if (k === "j" || k === "down") mode.at = Math.min(mode.at + 1, places.length - 1);
    else if (k === "k" || k === "up") mode.at = Math.max(0, mode.at - 1);
    else if (k === "g") mode.at = 0;
    else if (k === "G") mode.at = places.length - 1;
    else if (k === "escape" || k === "q") this.mode = { kind: "normal" };
    else if (k === "enter" || k === "l") {
      this.mode = { kind: "normal" };
      this.visit(places[mode.at]);
    }
  }

  private visit(place: Place): void {
    if (place.kind === "storage") this.showStorage();
    else if (place.kind === "server") this.connect(place.name);
    else this.go(place.path);
  }

  // The right-click menu.

  private openMenu(x: number, y: number, onItem: boolean): void {
    const e = this.current;
    const item = (action: Action, label = info(action).label): MenuItem => ({
      label,
      action,
      key: info(action).keys[0].length === 1 && (action === "copy" || action === "cut") ? `${info(action).keys[0][0]}${info(action).keys[0][0]}` : info(action).keys[0].join(""),
    });
    const items: MenuItem[] = [];
    if (onItem && e) {
      if (this.t.cwd === TRASH) items.push(item("put_back", "Put Back"));
      items.push(item("open"), item("quick_look"));
      if (e.archive) items.push(item("extract", "Extract to…"));
      items.push(item("copy"), item("cut"));
      if (this.clip) items.push(item("paste"));
      items.push(item("copy_to"), item("copy_path"), item("copy_name"), item("rename"), item("trash"));
    } else {
      items.push(item("new_folder"));
      if (this.clip) items.push(item("paste"));
      items.push(item("toggle_hidden", this.hidden ? "Hide hidden files" : "Show hidden files"), item("sort"), item("new_tab"));
    }
    this.mode = { kind: "menu", x, y, items, at: 0 };
    this.onDo("menu");
  }

  private menuKey(mode: Extract<Mode, { kind: "menu" }>, k: string): void {
    if (k === "j" || k === "down") mode.at = (mode.at + 1) % mode.items.length;
    else if (k === "k" || k === "up") mode.at = (mode.at - 1 + mode.items.length) % mode.items.length;
    else if (k === "escape" || k === "q") this.mode = { kind: "normal" };
    else if (k === "enter") {
      this.mode = { kind: "normal" };
      const action = mode.items[mode.at].action;
      if (action === "copy" || action === "cut") this.setClip(this.targets(), action === "cut");
      else this.run(action);
    }
  }

  // Copy to: a folder picked by browsing, here or on a server.

  private openSend(): void {
    const nodes = this.targets();
    if (nodes.length === 0) return;
    this.sendFrom = this.t.cwd;
    this.mode = {
      kind: "send",
      send: {
        ids: nodes.map((n) => n.id),
        what: describe(nodes.map((n) => n.name)),
        machine: 0,
        at: [HOME, ...SERVERS.map((h) => LOGIN[h])],
        sel: 0,
      },
    };
    this.onDo("copy-to");
  }

  private sendFrom = "";

  readonly machines = ["This Mac", ...SERVERS];

  sendFolders(s: Send): Node[] {
    return this.disk.list(s.at[s.machine]).filter((n) => n.dir && !hidden(n));
  }

  private sendKey(s: Send, k: string): void {
    const folders = this.sendFolders(s);
    const here = s.at[s.machine];
    if (s.typing !== undefined) {
      if (k === "escape") s.typing = undefined;
      else if (k === "enter") {
        const typed = s.typing;
        s.typing = undefined;
        const home = s.machine === 0 ? HOME : LOGIN[SERVERS[s.machine - 1]];
        const host = hostOf(home);
        const path = typed.startsWith("~") ? home + typed.slice(1) : `${host ? `${host}:` : ""}${typed}`;
        const clean = path.length > 1 && path.endsWith("/") ? path.slice(0, -1) : path;
        if (this.disk.get(clean)?.dir) {
          s.at[s.machine] = clean;
          s.sel = 0;
        } else this.fail(`No such folder: ${typed}`);
      } else {
        const text = this.edit(s.typing, k);
        if (text !== undefined) s.typing = text;
      }
      return;
    }
    const into = (path: string) => {
      s.at[s.machine] = path;
      s.sel = 0;
    };
    if (k === "escape" || k === "q") this.mode = { kind: "normal" };
    else if (k === "tab") {
      s.machine = (s.machine + 1) % this.machines.length;
      s.sel = 0;
    } else if (k === "shift+tab") {
      s.machine = (s.machine - 1 + this.machines.length) % this.machines.length;
      s.sel = 0;
    } else if (k === "j" || k === "down") s.sel = Math.min(s.sel + 1, Math.max(0, folders.length - 1));
    else if (k === "k" || k === "up") s.sel = Math.max(0, s.sel - 1);
    else if ((k === "l" || k === "enter" || k === "right") && folders[s.sel]) into(join(here, folders[s.sel].name));
    else if (k === "h" || k === "-" || k === "left" || k === "backspace") {
      const parent = parentOf(here);
      if (parent !== undefined) into(parent);
    } else if (k === "/" || k === "~") s.typing = k;
    else if (k === "c" || k === "m") this.send(s, k === "m");
  }

  private send(s: Send, move: boolean): void {
    const from = this.sendFrom;
    const to = s.at[s.machine];
    this.mode = { kind: "normal" };
    if (from === to) return this.say("They are already in that folder");
    const nodes = this.disk.list(from).filter((n) => s.ids.includes(n.id));
    const names = nodes.map((n) => n.name);
    const made = nodes.map((n) => {
      const name = this.disk.freeName(to, n.name);
      if (move) {
        this.disk.move(join(from, n.name), to, name);
        return { old: n.name, name };
      }
      const copy = copyOf(n, Date.now());
      copy.name = name;
      this.disk.add(to, copy);
      return { old: n.name, name };
    });
    const where = this.placeName(to);
    const step: Step = move
      ? {
          label: `move of ${describe(names)}`,
          undo: () => made.forEach((m) => this.disk.move(join(to, m.name), from, m.old)),
          redo: () => made.forEach((m) => this.disk.move(join(from, m.old), to, m.name)),
        }
      : {
          label: `copy of ${describe(names)}`,
          undo: () => made.forEach((m) => this.disk.remove(join(to, m.name))),
          redo: () => {},
        };
    this.t.marks.clear();
    this.did(`${move ? "Moved" : "Copied"} ${describe(names)} to ${where}`, step);
    this.refresh();
    this.onDo("sent");
  }

  // Settings: how the browser starts. Changes apply right away.

  settingValue(i: number): string {
    const onOff = (v: boolean) => (v ? "On" : "Off");
    const t = this.t;
    return [
      cap(t.view),
      onOff(this.hidden),
      cap(t.sort.key),
      onOff(t.sort.reverse),
      onOff(this.foldersFirst),
      ["None", "Kind", "Date", "Size", "Name"][this.groupBy],
      onOff(this.preview),
      onOff(this.sidebar),
      onOff(this.mouse),
      ["Emoji", "Nerd", "None"][this.textIcons],
      onOff(this.usageStats),
    ][i];
  }

  private settingsKey(mode: { kind: "settings"; at: number }, k: string): void {
    const t = this.t;
    this.status = undefined;
    const cycle = <T>(list: T[], now: T, dir: number): T => list[(list.indexOf(now) + dir + list.length) % list.length];
    if (k === "j" || k === "down") mode.at = Math.min(mode.at + 1, SETTINGS.length - 1);
    else if (k === "k" || k === "up") mode.at = Math.max(0, mode.at - 1);
    else if (k === "g") mode.at = 0;
    else if (k === "escape" || k === "q") this.mode = { kind: "normal" };
    else if (k === "e" || k === "enter" || k === "r" || k === "a" || k === "x") {
      this.say("Keys and the config file can be changed in the real lsd");
    } else if (k === "h" || k === "l" || k === "left" || k === "right" || k === "space") {
      const dir = k === "h" || k === "left" ? -1 : 1;
      switch (mode.at) {
        case 0:
          t.view = cycle(VIEWS, t.view, dir);
          break;
        case 1:
          this.hidden = !this.hidden;
          break;
        case 2:
          t.sort.key = cycle(SORTS, t.sort.key, dir);
          break;
        case 3:
          t.sort.reverse = !t.sort.reverse;
          break;
        case 4:
          this.foldersFirst = !this.foldersFirst;
          break;
        case 5:
          this.groupBy = (this.groupBy + dir + 5) % 5;
          break;
        case 6:
          this.preview = !this.preview;
          break;
        case 7:
          this.sidebar = !this.sidebar;
          break;
        case 8:
          this.mouse = !this.mouse;
          break;
        case 9:
          this.textIcons = (this.textIcons + dir + 3) % 3;
          break;
        default:
          this.usageStats = !this.usageStats;
          this.say("This page counts nothing, whatever this says");
      }
      this.refresh();
    }
  }

  // Storage: what fills the disk, and what can go.

  private showStorage(): void {
    const t = this.t;
    if (!t.storage) t.back.push(t.cwd);
    t.storage = true;
    this.mode = { kind: "normal" };
    this.onDo("storage");
  }

  private storageKey(k: string): boolean {
    const junk = this.junk;
    this.status = undefined;
    if (k === "j" || k === "down") this.junkAt = Math.min(this.junkAt + 1, junk.length - 1);
    else if (k === "k" || k === "up") this.junkAt = Math.max(0, this.junkAt - 1);
    else if (k === "G") this.junkAt = junk.length - 1;
    else if ((k === "space" || k === "m") && junk[this.junkAt]) junk[this.junkAt].picked = !junk[this.junkAt].picked;
    else if (k === "c") {
      if (!junk.some((j) => j.picked)) this.say("Nothing is picked. Space picks a row.");
      else this.mode = { kind: "confirm", what: "clear", paths: [] };
    } else if (k === "r") {
      this.junk = makeJunk();
      this.junkAt = 0;
    } else if (k === "escape") this.history(true);
    else if (k === "enter" || k === "l" || k === "h" || k === "tab") this.say("Details, your files, apps and Docker are in the real lsd");
    else return false;
    return true;
  }

  private clearJunk(): void {
    const gone = this.junk.filter((j) => j.picked);
    const bytes = gone.reduce((sum, j) => sum + j.bytes, 0);
    this.junk = this.junk.filter((j) => !j.picked);
    this.junkAt = Math.min(this.junkAt, Math.max(0, this.junk.length - 1));
    this.freed += bytes;
    this.say(`Cleared ${(bytes / 1e9).toFixed(2)} GB. On this page, that was pretend.`);
    this.onDo("cleared");
  }

  freed = 0;

  // The mouse.

  /// A click on what `hit` names. `x` and `y` are its cell.
  click(hit: Hit | undefined, at: { x: number; y: number; button: number; mark: boolean }): void {
    this.handleClick(hit, at);
    this.onChange();
  }

  private handleClick(hit: Hit | undefined, at: { x: number; y: number; button: number; mark: boolean }): void {
    if (this.mode.kind === "shell") return this.onRestart();
    if (!hit || hit.kind === "block") return;
    if (!this.mouse && hit.kind !== "keys") return;
    const mode = this.mode;
    this.resetKeys();
    // A click outside a menu or a panel closes it.
    if (mode.kind === "menu" && hit.kind !== "menu") {
      this.mode = { kind: "normal" };
      return;
    }
    this.status = undefined;
    switch (hit.kind) {
      case "keys":
        hit.keys.forEach((k) => this.press(k));
        return;
      case "act":
        return this.run(hit.action);
      case "menu":
        if (mode.kind === "menu") {
          mode.at = hit.i;
          this.menuKey(mode, "enter");
        }
        return;
      case "cell":
        if (mode.kind === "table" || mode.kind === "db") {
          mode.grid.r = hit.r;
          mode.grid.c = hit.c;
          if (mode.kind === "db") mode.inList = false;
        }
        return;
      case "table":
        if (mode.kind === "db") {
          mode.t = hit.i;
          mode.grid = tableGrid(mode.tables[hit.i]);
          mode.inList = true;
        }
        return;
      case "pick":
        if (mode.kind === "send") {
          const folders = this.sendFolders(mode.send);
          if (mode.send.sel === hit.i && folders[hit.i]) this.sendKey(mode.send, "enter");
          else mode.send.sel = hit.i;
        }
        return;
      case "machine":
        if (mode.kind === "send") {
          mode.send.machine = hit.i;
          mode.send.sel = 0;
        }
        return;
      case "junk":
        if (this.junkAt === hit.i && this.junk[hit.i]) this.junk[hit.i].picked = !this.junk[hit.i].picked;
        this.junkAt = hit.i;
        return;
      default:
        break;
    }
    if (mode.kind !== "normal" && mode.kind !== "visual" && mode.kind !== "filter" && mode.kind !== "sidebar") return;
    if (mode.kind !== "normal") this.mode = { kind: "normal" };
    switch (hit.kind) {
      case "item": {
        const node = this.items[hit.i];
        if (!node) return;
        if (at.button === 2) {
          this.select(hit.i);
          return this.openMenu(at.x, at.y, true);
        }
        if (at.mark) {
          if (!this.t.marks.delete(node.id)) this.t.marks.add(node.id);
          return this.select(hit.i);
        }
        const now = Date.now();
        const double = this.lastClick.i === hit.i && now - this.lastClick.at < DOUBLE_CLICK;
        this.lastClick = { at: now, i: double ? -1 : hit.i };
        this.select(hit.i);
        if (double) this.open();
        return;
      }
      case "background":
        if (at.button === 2) this.openMenu(at.x, at.y, false);
        return;
      case "go":
        return this.go(hit.path);
      case "reveal": {
        const dir = parentOf(hit.path);
        if (dir !== undefined) this.go(dir, baseName(hit.path));
        return;
      }
      case "server":
        return this.connect(hit.host);
      case "storage":
        return this.showStorage();
      case "view":
        return this.setView(hit.view);
      case "sort":
        return this.sortBy(hit.key);
      case "tab":
        return this.showTab(hit.i);
      case "close":
        return this.closeTab(hit.i);
      default:
        return;
    }
  }

  /// The wheel scrolls what is under it: the files, or the preview.
  wheel(hit: Hit | undefined, rows: number): void {
    if (!this.mouse) return;
    const mode = this.mode;
    if (mode.kind === "help") this.help.top = Math.max(0, this.help.top + rows);
    else if (mode.kind === "diff") this.diffKey(mode, rows > 0 ? "j" : "k");
    else if (mode.kind === "table" || mode.kind === "db") this.gridKey({ help: false }, mode.grid, rows > 0 ? "j" : "k");
    else if (hit?.kind === "pane" || mode.kind === "quicklook") this.paneTop = Math.max(0, this.paneTop + rows);
    else if (mode.kind === "normal" || mode.kind === "visual") this.scrollBy(rows);
    this.onChange();
  }
}

function makeJunk(): Junk[] {
  const row = (name: string, detail: string, gb: number, picked: boolean): Junk => ({
    name,
    detail,
    bytes: Math.round(gb * 1e9),
    picked,
  });
  return [
    row("Rust build folders", "target, in 6 projects", 18.42, true),
    row("node_modules", "in 11 projects", 9.07, true),
    row("Homebrew cache", "old downloads", 3.61, true),
    row("Xcode simulators", "3 you never opened", 12.8, true),
    row("Browser caches", "they come back on their own", 2.24, true),
    row("Old logs", "older than 30 days", 0.48, true),
    row("Installers", "4 disk images in Downloads", 1.93, false),
  ];
}

function makeGrid(name: string, head: string[], rows: Value[][], types?: string[]): Grid {
  const numeric = head.map((_, c) => rows.length > 0 && rows.every((r) => r[c] === null || r[c] === "" || !Number.isNaN(Number(r[c]))));
  return { name, head, types, rows, numeric, order: rows.map((_, i) => i), r: 0, c: 0, top: 0, left: 0 };
}

const tableGrid = (t: Table): Grid =>
  makeGrid(
    t.name,
    t.cols.map((c) => c.name),
    t.rows,
    t.cols.map((c) => c.type),
  );

/// `s`: up, down, then back to the file's order.
function sortGrid(g: Grid): void {
  const col = g.c;
  if (g.sort?.col !== col) g.sort = { col, down: false };
  else if (!g.sort.down) g.sort.down = true;
  else g.sort = undefined;
  g.order = g.rows.map((_, i) => i);
  const sort = g.sort;
  if (!sort) return;
  const value = (i: number) => g.rows[i][col];
  g.order.sort((a, b) => {
    const [x, y] = [value(a), value(b)];
    const order = g.numeric[col] ? Number(x ?? 0) - Number(y ?? 0) : String(x ?? "").localeCompare(String(y ?? ""));
    return sort.down ? -order : order;
  });
  g.r = 0;
}
