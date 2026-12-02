// A pretend disk: one Mac and two servers, held in memory. Nothing here
// reads or writes a real file.

import type { IconName, PicName } from "./pictures";

export type Lang = "rust" | "js" | "css" | "html" | "toml" | "sh" | "env" | "markdown" | "plain";
export type Change = "M" | "A" | "U" | "ignored";
export type Value = string | number | null;

export interface Table {
  name: string;
  cols: { name: string; type: string }[];
  rows: Value[][];
}

export interface Node {
  id: number;
  name: string;
  dir: boolean;
  /// What a folder holds, or an archive when you look inside it.
  children?: Node[];
  archive?: boolean;
  /// Bytes, for files that say so. Text files count their own.
  bytes?: number;
  modified: number;
  created: number;
  text?: string;
  /// The text at the last commit, when git sees a change.
  was?: string;
  pic?: PicName;
  dims?: [number, number];
  db?: Table[];
  git?: Change;
  /// The branch, on a repository's top folder.
  repo?: string;
  /// Where a trashed item came from.
  origin?: string;
}

export const HOME = "/Users/you";
export const TRASH = `${HOME}/.Trash`;

let nextId = 1;

interface Opts {
  days?: number;
  hour?: number;
  minute?: number;
  bytes?: number;
  git?: Change;
  was?: string;
  repo?: string;
  origin?: string;
  dims?: [number, number];
}

/// Builds the disk as it is when lsd starts. Dates count back from `now`.
export function makeDisk(now: number): Record<string, Node> {
  const at = (o: Opts): number => {
    const d = new Date(now - (o.days ?? 0) * 86_400_000);
    if (o.days) d.setHours(o.hour ?? 9, o.minute ?? 30, 0, 0);
    else d.setMinutes(d.getMinutes() - (o.minute ?? 12));
    return d.getTime();
  };
  const base = (name: string, dir: boolean, o: Opts): Node => ({
    id: nextId++,
    name,
    dir,
    modified: at(o),
    created: at({ ...o, days: (o.days ?? 0) + 3 }),
    bytes: o.bytes,
    git: o.git,
    was: o.was,
    repo: o.repo,
    origin: o.origin,
    dims: o.dims,
  });
  const dir = (name: string, children: Node[], o: Opts = {}): Node => ({ ...base(name, true, o), children });
  const text = (name: string, body: string, o: Opts = {}): Node => ({ ...base(name, false, o), text: body });
  const img = (name: string, pic: PicName, dims: [number, number], bytes: number, o: Opts = {}): Node => ({
    ...base(name, false, { ...o, bytes, dims }),
    pic,
  });

  const website = [
    dir("website", [
      text("index.html", INDEX_HTML, { days: 9 }),
      text("style.css", STYLE_CSS, { days: 9 }),
      text("app.js", APP_JS, { days: 8 }),
    ], { days: 8 }),
  ];

  const home = dir("you", [
    dir(".config", [dir("lsd", [text("config.toml", CONFIG_TOML, { days: 4 })], { days: 4 })], { days: 4 }),
    dir(".ssh", [text("config", SSH_CONFIG, { days: 40 })], { days: 40 }),
    dir(".Trash", [
      text("Launch draft.txt", "Draft of the launch post.\n\nIt was not good. It is in the Trash.\n", {
        days: 2,
        origin: `${HOME}/Documents/Drafts/Launch draft.txt`,
      }),
      text("mystery.txt", "No record of where this came from.\n", { days: 30 }),
      img("old-logo.png", "old-logo", [1200, 1200], 148_000, { days: 12, origin: `${HOME}/Pictures/old-logo.png` }),
    ], { days: 2 }),
    text(".zshrc", ZSHRC, { days: 20 }),
    dir("Desktop", [
      img("Screenshot.png", "screenshot", [2880, 1800], 1_240_000, { days: 1, hour: 16, minute: 4 }),
      text("todo.txt", "1. Close Finder\n2. Never open it again\n3. Tell the others\n", { days: 1, hour: 8, minute: 15 }),
    ], { days: 1 }),
    dir("Developer", [
      dir("sunroom", [
        text(".env", ENV, { days: 6, git: "ignored" }),
        text(".gitignore", "target\n.env\n", { days: 6 }),
        text("Cargo.toml", CARGO_TOML, { days: 6 }),
        text("notes.txt", "Ask about the release date.\nRename the binary?\n", { minute: 40, git: "U" }),
        text("README.md", README_NEW, { minute: 55, git: "M", was: README_OLD }),
        dir("src", [
          text("colors.rs", COLORS_RS, { minute: 30, git: "A" }),
          text("main.rs", MAIN_NEW, { minute: 22, git: "M", was: MAIN_OLD }),
        ], { minute: 22 }),
      ], { minute: 22, repo: "main ↑2" }),
    ], { minute: 22 }),
    dir("Documents", [
      text("Budget.csv", BUDGET_CSV, { days: 3, hour: 8, minute: 0 }),
      { ...base("garden.db", false, { days: 5, hour: 18, minute: 20, bytes: 12_288 }), db: GARDEN },
      dir("Invoices", [
        text("invoice-1042.csv", "Item,Qty,Price\nHosting,1,24.00\nDomain,1,12.00\n", { days: 18 }),
        text("invoice-1043.csv", "Item,Qty,Price\nHosting,1,24.00\nStickers,200,36.00\n", { days: 11 }),
      ], { days: 11 }),
      text("Notes.md", NOTES_MD, { days: 1, hour: 11, minute: 5 }),
      text("Trip report.md", TRIP_MD, { minute: 48 }),
    ], { minute: 48 }),
    dir("Downloads", [
      text("planets.csv", PLANETS_CSV, { days: 7, hour: 21, minute: 12 }),
      { ...base("website.zip", false, { days: 8, hour: 14, minute: 2, bytes: 48_211 }), archive: true, children: website },
    ], { days: 7 }),
    dir("Pictures", [
      img("Dahlia.png", "dahlia", [2400, 2400], 906_000, { days: 60, hour: 8, minute: 0 }),
      img("Lava.png", "lava", [1600, 2400], 512_000, { days: 22, hour: 23, minute: 41 }),
      img("Moon.jpg", "moon", [3000, 2000], 388_000, { days: 14, hour: 22, minute: 9 }),
      img("Poppy.jpg", "poppy", [3000, 2000], 151_000, { days: 1, hour: 11, minute: 5 }),
      img("Spiral.png", "spiral", [2000, 2000], 204_000, { days: 9, hour: 13, minute: 30 }),
      img("Sunrise.jpg", "sunrise", [3000, 2000], 642_000, { days: 3, hour: 6, minute: 12 }),
      dir("Trip", [
        img("Checker.png", "checker", [2400, 1600], 330_000, { days: 2, hour: 17, minute: 45 }),
        img("Kaleidoscope.png", "kaleidoscope", [2000, 2000], 471_000, { days: 2, hour: 17, minute: 52 }),
      ], { days: 2, hour: 17, minute: 52 }),
      img("Tunnel.png", "tunnel", [2000, 2000], 96_000, { days: 5, hour: 19, minute: 3 }),
      img("Waves.jpg", "waves", [3200, 2000], 273_000, { days: 4, hour: 10, minute: 58 }),
    ], { days: 1 }),
  ], { minute: 5 });

  const mac = dir("Mac", [dir("Users", [home], { days: 200 })], { days: 200 });

  const web = dir("web", [
    dir("home", [
      dir("deploy", [
        text("app.conf", "PORT=8080\nWORKERS=4\nLOG_LEVEL=info\n", { days: 1, hour: 11, minute: 5 }),
        dir("logs", [
          text("access.log", ACCESS_LOG, { minute: 3 }),
          text("error.log", "[warn] worker 3 restarted\n[warn] slow request: GET /gallery 812ms\n", { days: 1 }),
        ], { minute: 3 }),
        dir("www", [
          text("index.html", INDEX_HTML, { days: 9 }),
          text("robots.txt", "User-agent: *\nAllow: /\n", { days: 90 }),
        ], { days: 9 }),
      ], { minute: 3 }),
    ], { days: 300 }),
  ], { days: 300 });

  const backup = dir("backup", [
    dir("home", [
      dir("you", [
        { ...base("photos-2025.tar", false, { days: 120, bytes: 4_812_000_000 }) },
        text("README.txt", "Nightly copies land here at 3 AM.\n", { days: 120 }),
      ], { days: 1 }),
    ], { days: 300 }),
  ], { days: 300 });

  return { "": mac, web, backup };
}

/// Where each server puts you when you connect.
export const LOGIN: Record<string, string> = { web: "web:/home/deploy", backup: "backup:/home/you" };

// Paths. A server's are written the way scp takes them: `web:/srv/www`.

export function split(path: string): { host: string; parts: string[] } {
  const colon = path.indexOf(":");
  const host = colon > 0 && !path.startsWith("/") ? path.slice(0, colon) : "";
  const rest = host ? path.slice(colon + 1) : path;
  return { host, parts: rest.split("/").filter(Boolean) };
}

const build = (host: string, parts: string[]): string => `${host ? `${host}:` : ""}/${parts.join("/")}`;

export const join = (dir: string, name: string): string => (dir.endsWith("/") ? `${dir}${name}` : `${dir}/${name}`);

export function parentOf(path: string): string | undefined {
  const { host, parts } = split(path);
  if (parts.length === 0) return undefined;
  return build(host, parts.slice(0, -1));
}

export const baseName = (path: string): string => split(path).parts.at(-1) ?? "";

export const hostOf = (path: string): string => split(path).host;

export class Disk {
  constructor(readonly roots: Record<string, Node>) {}

  get(path: string): Node | undefined {
    const { host, parts } = split(path);
    let node: Node | undefined = this.roots[host];
    for (const part of parts) {
      node = node?.children?.find((c) => c.name === part);
    }
    return node;
  }

  /// What a folder, or an archive, holds.
  list(path: string): Node[] {
    return this.get(path)?.children ?? [];
  }

  /// Inside an archive, where nothing can be changed.
  readOnly(path: string): boolean {
    const { host, parts } = split(path);
    let node: Node | undefined = this.roots[host];
    for (const part of parts) {
      node = node?.children?.find((c) => c.name === part);
      if (node?.archive) return true;
    }
    return false;
  }

  /// The top folder of the repository holding `path`, if it is in one.
  repo(path: string): { root: string; branch: string } | undefined {
    for (let p: string | undefined = path; p !== undefined; p = parentOf(p)) {
      const branch = this.get(p)?.repo;
      if (branch) return { root: p, branch };
    }
    return undefined;
  }

  add(dir: string, node: Node): void {
    const folder = this.get(dir);
    if (!folder) return;
    folder.children = [...(folder.children ?? []), node];
  }

  remove(path: string): Node | undefined {
    const dir = parentOf(path);
    const folder = dir === undefined ? undefined : this.get(dir);
    const node = this.get(path);
    if (!folder || !node) return undefined;
    folder.children = (folder.children ?? []).filter((c) => c !== node);
    return node;
  }

  /// Moves an item into `dir` under `name`. Returns its new path.
  move(from: string, dir: string, name: string): string | undefined {
    const node = this.remove(from);
    if (!node) return undefined;
    node.name = name;
    this.add(dir, node);
    return join(dir, name);
  }

  /// A name nothing in `dir` has: `notes.txt`, then `notes 2.txt`.
  freeName(dir: string, name: string): string {
    const taken = new Set(this.list(dir).map((c) => c.name));
    if (!taken.has(name)) return name;
    const dot = name.lastIndexOf(".");
    const [stem, ext] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ""];
    for (let i = 2; ; i++) {
      const next = `${stem} ${i}${ext}`;
      if (!taken.has(next)) return next;
    }
  }

  /// Makes every folder on the way to `dir`.
  ensure(dir: string, now: number): void {
    const { host, parts } = split(dir);
    let at = build(host, []);
    for (const part of parts) {
      if (!this.get(join(at, part))) {
        this.add(at, { id: nextId++, name: part, dir: true, children: [], modified: now, created: now });
      }
      at = join(at, part);
    }
  }
}

export function copyOf(node: Node, now: number): Node {
  return {
    ...node,
    id: nextId++,
    modified: node.modified,
    created: now,
    origin: undefined,
    children: node.children?.map((c) => copyOf(c, now)),
  };
}

export const newFolder = (name: string, now: number): Node => ({
  id: nextId++,
  name,
  dir: true,
  children: [],
  modified: now,
  created: now,
});

export const hidden = (node: Node): boolean => node.name.startsWith(".");

/// A folder, or an archive: something Enter goes into.
export const holds = (node: Node): boolean => node.dir || node.archive === true;

/// The bytes in a file, or in everything a folder holds.
export function sizeOf(node: Node): number {
  if (node.dir) return (node.children ?? []).reduce((sum, c) => sum + sizeOf(c), 0);
  if (node.bytes !== undefined) return node.bytes;
  return node.text === undefined ? 0 : new TextEncoder().encode(node.text).length;
}

/// A folder with a change somewhere inside it.
export const changedInside = (node: Node): boolean =>
  (node.children ?? []).some((c) => (c.git !== undefined && c.git !== "ignored") || (c.dir && changedInside(c)));

export const ext = (name: string): string => {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : "";
};

const KINDS: Record<string, string> = {
  png: "PNG image",
  jpg: "JPEG image",
  md: "Markdown Document",
  txt: "Plain Text Document",
  csv: "comma-separated values",
  db: "SQLite Database",
  zip: "ZIP archive",
  tar: "tar archive",
  rs: "Rust source code",
  js: "JavaScript source",
  css: "CSS style sheet",
  html: "HTML document",
  toml: "TOML document",
  log: "Log File",
  conf: "Configuration file",
};

export const kindOf = (node: Node): string => (node.dir ? "Folder" : (KINDS[ext(node.name)] ?? "Document"));

export function langOf(node: Node): Lang {
  if (node.name === ".env") return "env";
  const langs: Record<string, Lang> = {
    rs: "rust",
    js: "js",
    css: "css",
    html: "html",
    toml: "toml",
    conf: "env",
    md: "markdown",
  };
  if (node.name === ".zshrc" || node.name === "config") return "sh";
  return langs[ext(node.name)] ?? "plain";
}

export const isTable = (node: Node): boolean => !node.dir && ext(node.name) === "csv" && node.text !== undefined;

export function iconOf(node: Node): IconName {
  if (node.dir) return "folder";
  if (node.archive || ext(node.name) === "tar") return "archive";
  if (node.db) return "database";
  if (isTable(node)) return "table";
  switch (langOf(node)) {
    case "markdown":
      return "markdown";
    case "html":
      return "web";
    case "env":
      return node.name === ".env" ? "secret" : "code";
    case "plain":
      return "text";
    default:
      return "code";
  }
}

// Diffs: the file as it is against the last commit.

export interface DiffLine {
  kind: " " | "+" | "-" | "@";
  text: string;
  old?: number;
  new?: number;
}

export interface Diff {
  added: number;
  removed: number;
  lines: DiffLine[];
}

const linesOf = (s: string): string[] => (s.endsWith("\n") ? s.slice(0, -1) : s).split("\n");

/// A unified diff with three lines of context, by longest common subsequence.
export function diffOf(node: Node): Diff | undefined {
  if (node.text === undefined || node.git === undefined || node.git === "ignored") return undefined;
  const a = node.was === undefined ? [] : linesOf(node.was);
  const b = linesOf(node.text);
  const lcs = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    }
  }
  const all: DiffLine[] = [];
  let [i, j] = [0, 0];
  while (i < a.length || j < b.length) {
    if (i < a.length && j < b.length && a[i] === b[j]) {
      all.push({ kind: " ", text: a[i], old: ++i, new: ++j });
    } else if (i < a.length && (j >= b.length || lcs[i + 1][j] >= lcs[i][j + 1])) {
      all.push({ kind: "-", text: a[i], old: ++i });
    } else {
      all.push({ kind: "+", text: b[j], new: ++j });
    }
  }
  // Keep each change with three lines around it, under a hunk header.
  const keep = all.map((_, k) => all.slice(Math.max(0, k - 3), k + 4).some((l) => l.kind !== " "));
  const lines: DiffLine[] = [];
  for (let k = 0; k < all.length; k++) {
    if (!keep[k]) continue;
    if (k === 0 || !keep[k - 1]) {
      let end = k;
      while (end < all.length && keep[end]) end++;
      const hunk = all.slice(k, end);
      const olds = hunk.filter((l) => l.kind !== "+");
      const news = hunk.filter((l) => l.kind !== "-");
      const from = olds[0]?.old ?? 0;
      const to = news[0]?.new ?? 0;
      lines.push({ kind: "@", text: `@@ -${from},${olds.length} +${to},${news.length} @@` });
    }
    lines.push(all[k]);
  }
  return {
    added: all.filter((l) => l.kind === "+").length,
    removed: all.filter((l) => l.kind === "-").length,
    lines,
  };
}

/// A CSV file as rows of cells.
export function parseCsv(body: string): string[][] {
  return linesOf(body)
    .filter((line) => line.length > 0)
    .map((line) => line.split(","));
}

// What is in the files.

const NOTES_MD = `# Launch notes

Things to do before Friday.

- Close Finder
- Never open it again
- Tell the others

> Keep it simple.

## Later

Run \`lsd --df\` on the laptop. It is full again.
`;

const TRIP_MD = `# Trip report

Took one tab at 9:41 AM. Then another. By lunch I had six
tabs open and every folder made sense.

## What I saw

- Thumbnails, in a terminal
- A zip that opened like a folder
- My Trash, with a Put Back

## Side effects

None. \`u\` undid the one mistake I made.

> Would trip again.
`;

const BUDGET_CSV = `Month,Rent,Food,Fun,Saved
Jan,1200,410,95,300
Feb,1200,385,120,310
Mar,1200,402,80,340
Apr,1200,455,210,150
May,1200,398,60,380
Jun,1200,420,140,260
Jul,1250,440,300,40
Aug,1250,415,90,290
Sep,1250,390,75,330
Oct,1250,405,110,280
Nov,1250,460,160,190
Dec,1250,520,420,0
`;

const PLANETS_CSV = `Planet,Moons,Diameter km,Day hours,Rings
Mercury,0,4879,4222.6,no
Venus,0,12104,2802.0,no
Earth,1,12756,24.0,no
Mars,2,6792,24.7,no
Jupiter,95,142984,9.9,yes
Saturn,146,120536,10.7,yes
Uranus,28,51118,17.2,yes
Neptune,16,49528,16.1,yes
`;

const GARDEN: Table[] = [
  {
    name: "harvests",
    cols: [
      { name: "id", type: "INTEGER" },
      { name: "plant_id", type: "INT" },
      { name: "picked_on", type: "TEXT" },
      { name: "grams", type: "REAL" },
    ],
    rows: [
      [1, 2, "2026-07-14", 412.5],
      [2, 2, "2026-07-21", 630],
      [3, 4, "2026-07-22", 88.2],
      [4, 1, "2026-08-02", 1240],
      [5, 6, "2026-08-09", null],
      [6, 2, "2026-08-11", 501.3],
      [7, 3, "2026-09-01", 2210],
    ],
  },
  {
    name: "plants",
    cols: [
      { name: "id", type: "INTEGER" },
      { name: "name", type: "TEXT" },
      { name: "sun", type: "TEXT" },
      { name: "water_days", type: "INT" },
      { name: "height_cm", type: "REAL" },
    ],
    rows: [
      [1, "Zucchini", "full", 2, 61.5],
      [2, "Tomato", "full", 2, 142],
      [3, "Pumpkin", "full", 3, 48],
      [4, "Basil", "part", 1, 33.4],
      [5, "Mint", "shade", 1, null],
      [6, "Chili", "full", 3, 57],
    ],
  },
];

const ENV = `# Secrets. zv shows them.
API_KEY=sk_live_nice_try
DATABASE_URL=postgres://localhost/sunroom
SESSION_SECRET=correct-horse-battery-staple
DEBUG=true
`;

const CARGO_TOML = `[package]
name = "sunroom"
version = "0.3.0"
edition = "2024"

[dependencies]
ratatui = "0.30"
`;

const README_OLD = `# sunroom

A small terminal clock.

## Run

cargo run
`;

const README_NEW = `# sunroom

A small terminal clock, now in color.

## Run

cargo run

## Colors

Set SUNROOM_HUE to a number from 0 to 360.
`;

const MAIN_OLD = `use std::time::Duration;

fn main() {
    let tick = Duration::from_secs(1);
    loop {
        println!("{}", now());
        std::thread::sleep(tick);
    }
}

fn now() -> String {
    // TODO: local time
    String::from("12:00")
}
`;

const MAIN_NEW = `mod colors;

use std::time::Duration;

fn main() {
    let tick = Duration::from_millis(250);
    let hue = colors::from_env().unwrap_or(280);
    loop {
        println!("{}", colors::paint(&now(), hue));
        std::thread::sleep(tick);
    }
}

fn now() -> String {
    // TODO: local time
    String::from("12:00")
}
`;

const COLORS_RS = `//! Turns a hue into terminal colors.

pub fn from_env() -> Option<u16> {
    std::env::var("SUNROOM_HUE").ok()?.parse().ok()
}

pub fn paint(text: &str, hue: u16) -> String {
    let (r, g, b) = rgb(hue % 360);
    format!("\\x1b[38;2;{r};{g};{b}m{text}\\x1b[0m")
}

fn rgb(hue: u16) -> (u8, u8, u8) {
    let x = (255 * (60 - (hue % 120).abs_diff(60)) / 60) as u8;
    match hue / 60 {
        0 => (255, x, 0),
        1 => (x, 255, 0),
        2 => (0, 255, x),
        3 => (0, x, 255),
        4 => (x, 0, 255),
        _ => (255, 0, x),
    }
}
`;

const INDEX_HTML = `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <title>Sunroom</title>
    <link rel="stylesheet" href="style.css" />
  </head>
  <body>
    <h1>Sunroom</h1>
    <p id="clock">12:00</p>
    <script src="app.js"></script>
  </body>
</html>
`;

const STYLE_CSS = `body {
  margin: 0;
  display: grid;
  place-items: center;
  min-height: 100vh;
  background: #1b0b2e;
  color: #ffe14a;
}

#clock {
  font-size: 96px;
}
`;

const APP_JS = `const clock = document.getElementById("clock");

function tick() {
  const now = new Date();
  // Hours and minutes, padded.
  clock.textContent = now.toTimeString().slice(0, 5);
}

tick();
setInterval(tick, 1000);
`;

const CONFIG_TOML = `view = "icons"
show-hidden-files = false
sort = "name"

[keys]
"ctrl+d" = "half_page_down"
"g>h" = "home"
`;

const SSH_CONFIG = `Host web
  HostName web.example.com
  User deploy

Host backup
  HostName backup.example.com
  User you
`;

const ZSHRC = `export EDITOR=nvim

# End up in the folder you browsed to.
eval "$(lsd --init zsh)"
`;

const ACCESS_LOG = `GET / 200 12ms
GET /style.css 200 3ms
GET /app.js 200 4ms
GET /gallery 200 812ms
GET /favicon.ico 404 1ms
GET / 200 9ms
`;
