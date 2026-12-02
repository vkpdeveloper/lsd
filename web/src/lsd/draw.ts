// Draws lsd's screen into a grid of cells. The layout follows the real
// browser (src/tui/ui.rs and views.rs): the same columns, gaps and labels.

import { SETTINGS, VIEWS, type App, type Grid, type Hit, type Send, type SortKey } from "./app";
import {
  ACCENT,
  BOLD,
  Buffer,
  DIM,
  FAINT,
  NONE,
  SEL,
  SOFT,
  ellipsizeEnd,
  ellipsizeMiddle,
  labelLines,
  rect,
  width,
  type Rect,
  type Style,
} from "./buffer";
import * as fmt from "./fmt";
import {
  HOME,
  TRASH,
  changedInside,
  diffOf,
  ext,
  hidden,
  holds,
  hostOf,
  iconOf,
  isTable,
  join,
  kindOf,
  langOf,
  sizeOf,
  split,
  type Diff,
  type Node,
} from "./fs";
import { highlight, markdown, type Span } from "./highlight";
import { info, keyLabel, keyList, keyOf, next } from "./keymap";
import { icon, picture } from "./pictures";

type B = Buffer<Hit>;
/// A key, what it does, and the keys a click on it sends.
type Hint = [key: string, label: string, keys: string[]];

const GAP = 3;
const SIDEBAR_W = 22;
const RED: Style = { fg: "red" };
const GREEN: Style = { fg: "green" };
const ACCENT_BOLD: Style = { fg: "accent", bold: true };
const SEL_BOLD: Style = { bg: "sel", bold: true };

const clamp = (v: number, lo: number, hi: number): number => Math.max(lo, Math.min(v, hi));
const thumb = (node: Node): string => (node.pic ? picture(node.pic).src : icon(iconOf(node)).src);
const tilde = (path: string): string => (path === HOME || path.startsWith(`${HOME}/`) ? `~${path.slice(HOME.length)}` : path);
const count = (n: number, one: string): string => `${n} ${one}${n === 1 ? "" : "s"}`;

export function draw(app: App, cols: number, rows: number): B {
  const b: B = new Buffer(cols, rows);
  if (cols < 40 || rows < 10) {
    b.centered(b.area, "Make the window larger", DIM);
    return b;
  }
  const mode = app.mode;
  switch (mode.kind) {
    case "shell":
      shell(b, tilde(mode.cwd));
      return b;
    case "quicklook":
      quickLook(b, app);
      return b;
    case "table":
      tableScreen(b, app, mode.grid, mode.help);
      return b;
    case "db":
      dbScreen(b, app, mode);
      return b;
    case "settings":
      settings(b, app, mode.at);
      return b;
    case "diff":
      if (mode.full) {
        fullDiff(b, app, mode.top);
        return b;
      }
      break;
    default:
      break;
  }
  browser(b, app);
  return b;
}

// The browser: top bar, sidebar, files, preview, footer.

function browser(b: B, app: App): void {
  const { cols, rows } = b;
  const t = app.t;
  const sidebar = app.sidebar && cols >= 72;
  const top = app.tabs.length > 1 ? 3 : 2;
  const x = sidebar ? SIDEBAR_W + 1 : 0;
  const body = rect(x, top, cols - x, rows - 1 - top);
  if (sidebar) drawSidebar(b, app, top);
  topBar(b, app, sidebar ? SIDEBAR_W + 2 : 8);
  if (app.tabs.length > 1) tabBar(b, app, sidebar ? SIDEBAR_W + 2 : 2);

  if (t.storage) {
    storage(b, app, body);
  } else {
    const paned = app.preview && (t.view === "icons" || t.view === "list") && body.w >= 64;
    const paneW = paned ? clamp(Math.round(body.w * 0.3), 30, 44) : 0;
    const main = rect(body.x, body.y, body.w - paneW, body.h);
    b.hits.push([main, { kind: "background" }]);
    if (app.items.length === 0) {
      b.centered(main, t.filter ? `No names match “${t.filter}”` : "This folder is empty", DIM);
      app.page = 1;
    } else if (t.view === "icons") icons(b, app, main);
    else if (t.view === "list") list(b, app, main);
    else if (t.view === "columns") columns(b, app, main);
    else gallery(b, app, main);
    if (paned) pane(b, app, rect(body.x + body.w - paneW, body.y, paneW, body.h));
  }

  footer(b, app);
  const mode = app.mode;
  if (app.keys.open) whichKey(b, app);
  if (mode.kind === "help") {
    b.hits.push([rect(0, 0, cols, rows - 1), { kind: "block" }]);
    helpPanel(b, app);
  } else if (mode.kind === "menu") menu(b, mode);
  else if (mode.kind === "send") sendPanel(b, app, mode.send);
}

function crumbs(app: App): { name: string; path: string }[] {
  const { host, parts } = split(app.t.cwd);
  const root = host ? `${host}:/` : "/";
  const out = [{ name: host || "Mac", path: root }];
  let path = root;
  for (const part of parts) {
    path = join(path, part);
    out.push({ name: app.placeName(path), path });
  }
  return out;
}

function topBar(b: B, app: App, crumbX: number): void {
  const { cols } = b;
  const t = app.t;
  b.text(2, 0, "‹", 1, t.back.length > 0 ? NONE : FAINT);
  b.text(4, 0, "›", 1, t.fwd.length > 0 ? NONE : FAINT);
  b.hits.push([rect(1, 0, 2, 1), { kind: "act", action: "back" }], [rect(3, 0, 3, 1), { kind: "act", action: "forward" }]);
  if (t.storage) {
    b.text(crumbX, 0, "Storage", cols, BOLD);
    return;
  }

  const parts = crumbs(app);
  const branch = hostOf(t.cwd) ? undefined : app.disk.repo(t.cwd)?.branch;
  const least = width(parts[parts.length - 1].name) + (parts.length > 1 ? 6 : 0);
  const full = VIEWS.reduce((sum, v) => sum + v.length + 2, 0);
  // What gives way as the window narrows: short view names, then the
  // branch, then the filter field, then the views.
  const tries = [
    { views: full, branch: true, filter: true },
    { views: 12, branch: true, filter: true },
    { views: 12, branch: false, filter: true },
    { views: 12, branch: false, filter: false },
    { views: 0, branch: false, filter: false },
  ];
  const branchW = branch ? GAP + width(branch) : 0;
  const fit =
    tries.find((o) => crumbX + least + (o.branch ? branchW : 0) + 2 + o.views + (o.filter ? 12 + GAP : 0) + 2 <= cols) ??
    tries[tries.length - 1];

  let right = cols - 2;
  if (fit.filter) {
    const x = right - 12;
    const typing = app.mode.kind === "filter";
    b.text(x, 0, "/", 1, typing || t.filter ? ACCENT : FAINT);
    if (typing || t.filter) {
      const end = b.text(x + 3, 0, ellipsizeEnd(t.filter, 8), 8);
      if (typing) b.cursor(end, 0);
    } else b.text(x + 3, 0, "Filter", 9, FAINT);
    b.hits.push([rect(x, 0, 12, 1), { kind: "keys", keys: ["/"] }]);
    right = x - GAP;
  }
  if (fit.views > 0) {
    let x = right - fit.views;
    for (const v of VIEWS) {
      const name = fit.views === full ? ` ${v[0].toUpperCase()}${v.slice(1)} ` : ` ${v[0].toUpperCase()} `;
      b.hits.push([rect(x, 0, name.length, 1), { kind: "view", view: v }]);
      x = b.text(x, 0, name, name.length, v === t.view ? { bg: "soft", bold: true } : DIM);
    }
    right -= fit.views + 2;
  }

  const room = right - crumbX - (fit.branch ? branchW : 0);
  let shown = parts;
  const total = (list: typeof parts) => list.reduce((sum, p) => sum + width(p.name), 0) + (list.length - 1) * 5 + (list.length < parts.length ? 6 : 0);
  while (shown.length > 1 && total(shown) > room) shown = shown.slice(1);
  let x = crumbX;
  if (shown.length < parts.length) x = b.text(b.text(x, 0, "…", 1, DIM), 0, "  ›  ", 5, FAINT);
  shown.forEach((p, i) => {
    const last = i === shown.length - 1;
    const name = last ? ellipsizeMiddle(p.name, Math.max(4, right - x)) : p.name;
    if (!last) b.hits.push([rect(x, 0, width(name), 1), { kind: "go", path: p.path }]);
    x = b.text(x, 0, name, width(name), last ? BOLD : DIM);
    if (!last) x = b.text(x, 0, "  ›  ", 5, FAINT);
  });
  if (fit.branch && branch) b.text(x + GAP, 0, branch, width(branch), DIM);
}

function tabBar(b: B, app: App, x0: number): void {
  let x = x0;
  app.tabs.forEach((tab, i) => {
    const name = ellipsizeMiddle(tab.storage ? "Storage" : app.placeName(tab.cwd), 18);
    if (x + width(name) + 2 >= b.cols) return;
    b.hits.push([rect(x, 1, width(name), 1), { kind: "tab", i }], [rect(x + width(name), 1, 3, 1), { kind: "close", i }]);
    x = b.text(x, 1, name, width(name), i === app.tab ? BOLD : DIM);
    x = b.text(x + 1, 1, "×", 1, FAINT) + GAP;
  });
}

function drawSidebar(b: B, app: App, top: number): void {
  const t = app.t;
  const bottom = b.rows - 1;
  b.fill(rect(0, 0, SIDEBAR_W, bottom), { bg: "chrome" });
  b.hits.push([rect(0, 1, SIDEBAR_W, bottom - 1), { kind: "block" }]);
  const places = app.places();
  const picked = app.mode.kind === "sidebar" ? app.mode.at : -1;
  const here = places.findIndex((p) => (t.storage ? p.kind === "storage" : p.kind !== "storage" && p.path === t.cwd));
  let y = top;
  let i = 0;
  for (const [title, n] of app.placeGroups()) {
    if (y >= bottom) return;
    b.text(3, y++, title, SIDEBAR_W - 4, DIM);
    if (n === 0 && y < bottom) b.text(3, y++, "empty", SIDEBAR_W - 4, FAINT);
    for (let k = 0; k < n && y < bottom; k++, i++, y++) {
      const place = places[i];
      const row = rect(1, y, SIDEBAR_W - 2, 1);
      if (i === picked) b.fill(row, SEL);
      if (i === here) b.text(1, y, "▎", 1, ACCENT);
      b.text(3, y, ellipsizeMiddle(place.name, SIDEBAR_W - 5), SIDEBAR_W - 5, i === here ? ACCENT_BOLD : NONE);
      const hit: Hit =
        place.kind === "server"
          ? { kind: "server", host: place.name }
          : place.kind === "storage"
            ? { kind: "storage" }
            : { kind: "go", path: place.path };
      b.hits.push([rect(0, y, SIDEBAR_W, 1), hit]);
    }
    y += 1;
  }
}

// The four views.

/// Keeps the selection on screen, `at` being its row.
function scrollTo(app: App, at: number, visible: number, total: number): void {
  const t = app.t;
  if (app.follow) {
    if (at < t.scroll) t.scroll = at;
    else if (at >= t.scroll + visible) t.scroll = at - visible + 1;
  }
  t.scroll = clamp(t.scroll, 0, Math.max(0, total - visible));
}

function inRange(app: App, i: number): boolean {
  if (app.mode.kind !== "visual") return false;
  const [a, z] = [Math.min(app.mode.anchor, app.t.sel), Math.max(app.mode.anchor, app.t.sel)];
  return i >= a && i <= z;
}

/// The dot beside an item: marked, or waiting on the clipboard.
function dot(app: App, node: Node): Style | undefined {
  if (app.clip?.ids.includes(node.id) && app.clipFrom === app.t.cwd) return app.clip.cut ? RED : GREEN;
  return app.t.marks.has(node.id) ? ACCENT : undefined;
}

function badge(node: Node): [string, Style] | undefined {
  if (node.dir) return changedInside(node) ? ["•", { fg: "yellow" }] : undefined;
  if (node.git === "M") return ["M", { fg: "yellow" }];
  if (node.git === "A") return ["A", GREEN];
  if (node.git === "U") return ["U", GREEN];
  return undefined;
}

const faded = (node: Node): boolean => hidden(node) || node.git === "ignored";

/// The name being typed over an item, with its cursor.
function renaming(b: B, app: App, node: Node, x: number, y: number, w: number): boolean {
  const mode = app.mode;
  if (mode.kind !== "rename" || mode.id !== node.id) return false;
  const from = Math.max(0, mode.cursor - w + 1);
  b.fill(rect(x, y, w, 1), { bg: "sel", bold: false });
  b.text(x, y, mode.text.slice(from, from + w).join(""), w, NONE);
  b.cursor(x + mode.cursor - from, y);
  return true;
}

function icons(b: B, app: App, area: Rect): void {
  const t = app.t;
  const [boxW, boxH] = [10, 5];
  const tileH = boxH + 3;
  const inner = rect(area.x + 1, area.y, area.w - 2, area.h);
  const per = Math.max(1, Math.floor(inner.w / 18));
  const tileW = Math.floor(inner.w / per);
  const visible = Math.max(1, Math.floor((inner.h + 1) / tileH));
  app.gridCols = per;
  app.page = per * visible;
  scrollTo(app, Math.floor(t.sel / per), visible, Math.ceil(app.items.length / per));

  for (let i = t.scroll * per; i < app.items.length; i++) {
    const node = app.items[i];
    const y = inner.y + (Math.floor(i / per) - t.scroll) * tileH;
    if (y + boxH + 1 > inner.y + inner.h) break;
    const tile = rect(inner.x + (i % per) * tileW, y, tileW, tileH);
    const box = rect(tile.x + Math.floor((tile.w - boxW) / 2), y, boxW, boxH);
    const selected = i === t.sel;
    b.hits.push([rect(tile.x, y, tile.w, Math.min(tileH - 1, inner.y + inner.h - y)), { kind: "item", i }]);
    if (selected) b.fill(rect(box.x - 1, y, boxW + 2, boxH), SOFT);
    b.picture(box, thumb(node), "bottom", selected ? "soft" : undefined);
    const mark = dot(app, node);
    if (mark) b.text(box.x - 2, y + boxH - 1, "●", 1, mark);
    const git = badge(node);
    if (git) b.text(box.x + boxW + 1, y + boxH - 1, git[0], 1, git[1]);

    const max = Math.max(4, tile.w - 4);
    if (renaming(b, app, node, tile.x + 1, y + boxH, tile.w - 2)) continue;
    labelLines(node.name, max).forEach((line, k) => {
      const ly = y + boxH + k;
      if (ly >= inner.y + inner.h) return;
      const w = width(line);
      const x = tile.x + Math.floor((tile.w - w) / 2);
      if (selected || inRange(app, i)) b.fill(rect(x - 1, ly, w + 2, 1), SEL);
      b.text(x, ly, line, w, selected ? BOLD : faded(node) ? DIM : NONE);
    });
  }
}

function list(b: B, app: App, area: Rect): void {
  const t = app.t;
  const x0 = area.x + 6;
  // Columns give way from the right until the name has room.
  const all: [SortKey, string, number][] = [
    ["date", "Date Modified", 21],
    ["size", "Size", 10],
    ["kind", "Kind", 18],
  ];
  let shown = all;
  const nameW = (cols: typeof all) => area.w - 7 - cols.reduce((sum, c) => sum + c[2] + 2, 0);
  while (shown.length > 0 && nameW(shown) < 24) shown = shown.slice(0, -1);
  const name = nameW(shown);

  const arrow = (key: SortKey): string => {
    if (t.sort.key !== key) return "";
    const down = key === "date" || key === "size" ? !t.sort.reverse : t.sort.reverse;
    return down ? " ▾" : " ▴";
  };
  const heads: [SortKey, string, number][] = [["name", "Name", name], ...shown];
  let hx = x0;
  for (const [key, title, w] of heads) {
    const text = title + arrow(key);
    if (key === "size") b.textRight(hx + w, area.y, text, FAINT);
    else b.text(hx, area.y, text, w, FAINT);
    b.hits.push([rect(hx, area.y, w, 1), { kind: "sort", key }]);
    hx += w + 2;
  }

  const visible = Math.max(1, area.h - 1);
  app.gridCols = 1;
  app.page = visible;
  scrollTo(app, t.sel, visible, app.items.length);
  for (let i = t.scroll; i < Math.min(app.items.length, t.scroll + visible); i++) {
    const node = app.items[i];
    const y = area.y + 1 + i - t.scroll;
    const row = rect(area.x, y, area.w, 1);
    const selected = i === t.sel;
    b.hits.push([row, { kind: "item", i }]);
    if (selected || inRange(app, i)) b.fill(row, SEL);
    else if (i % 2 === 1) b.fill(row, { bg: "stripe" });
    if (selected) b.text(area.x, y, "▌", 1, ACCENT);
    const mark = dot(app, node);
    if (mark) b.text(area.x + 1, y, "●", 1, mark);
    b.picture(rect(area.x + 3, y, 2, 1), thumb(node), "center", selected || inRange(app, i) ? "sel" : i % 2 === 1 ? "stripe" : undefined);
    if (!renaming(b, app, node, x0, y, name)) {
      const git = badge(node);
      const text = ellipsizeMiddle(node.name, name - (git ? 2 : 0));
      const end = b.text(x0, y, text, name, selected ? BOLD : faded(node) ? DIM : NONE);
      if (git) b.text(end + 1, y, git[0], 1, git[1]);
    }
    let x = x0 + name + 2;
    for (const [key, , w] of shown) {
      if (key === "date") b.text(x, y, fmt.date(node.modified, app.now), w, DIM);
      else if (key === "size") b.textRight(x + w, y, node.dir ? "--" : fmt.size(sizeOf(node)), DIM);
      else b.text(x, y, ellipsizeEnd(kindOf(node), w), w, DIM);
      x += w + 2;
    }
  }
}

/// One column of names: an icon, the name, and `›` on what can be opened.
function column(b: B, nodes: Node[], area: Rect, inset: number, each: (i: number, row: Rect) => Style | undefined): void {
  nodes.slice(0, area.h).forEach((node, i) => {
    const y = area.y + i;
    const row = rect(area.x, y, area.w, 1);
    const style = each(i, row);
    b.picture(rect(area.x + inset, y, 2, 1), thumb(node), "center", style?.bg);
    const w = area.w - inset - 6;
    b.text(area.x + inset + 3, y, ellipsizeMiddle(node.name, w), w, { ...style, bg: undefined, fg: faded(node) ? "dim" : undefined });
    if (holds(node)) b.text(area.x + area.w - 2, y, "›", 1, FAINT);
  });
}

function columns(b: B, app: App, area: Rect): void {
  const t = app.t;
  const parent = area.w >= 70 ? app.disk.get(t.cwd) && split(t.cwd).parts.length > 0 : false;
  const parentW = area.w >= 70 ? clamp(Math.floor(area.w / 4), 18, 34) : 0;
  const x = area.x + (parentW ? parentW + 2 : 0);
  const w = Math.min(clamp(Math.round(area.w * 0.3), 22, 44), area.w);
  const current = rect(x, area.y, w, area.h);

  if (parent) {
    const { host, parts } = split(t.cwd);
    const up = `${host ? `${host}:` : ""}/${parts.slice(0, -1).join("/")}`;
    const siblings = app.disk
      .list(up)
      .filter((n) => app.hidden || !hidden(n) || n.name === parts[parts.length - 1])
      .sort((a, z) => a.name.localeCompare(z.name, "en", { numeric: true, sensitivity: "base" }));
    const here = siblings.findIndex((n) => n.name === parts[parts.length - 1]);
    const from = clamp(here - Math.floor(area.h / 2), 0, Math.max(0, siblings.length - area.h));
    column(b, siblings.slice(from), rect(area.x, area.y, parentW, area.h), 1, (i, row) => {
      b.hits.push([row, { kind: "go", path: join(up, siblings[from + i].name) }]);
      if (from + i !== here) return undefined;
      b.fill(row, SOFT);
      return { bg: "soft", bold: true };
    });
  }

  app.gridCols = 1;
  app.page = area.h;
  scrollTo(app, t.sel, area.h, app.items.length);
  column(b, app.items.slice(t.scroll), current, 3, (k, row) => {
    const i = t.scroll + k;
    const node = app.items[i];
    b.hits.push([row, { kind: "item", i }]);
    const selected = i === t.sel;
    if (selected || inRange(app, i)) b.fill(row, SEL);
    if (selected) b.text(row.x, row.y, "▌", 1, ACCENT);
    const mark = dot(app, node);
    if (mark) b.text(row.x + 1, row.y, "●", 1, mark);
    return selected ? SEL_BOLD : inRange(app, i) ? SEL : undefined;
  });
  const node = app.current;
  if (node && app.mode.kind === "rename") renaming(b, app, node, current.x + 6, current.y + t.sel - t.scroll, current.w - 8);

  const rest = rect(current.x + current.w, area.y, area.x + area.w - current.x - current.w, area.h);
  if (rest.w >= 16) pane(b, app, rest);
}

function gallery(b: B, app: App, area: Rect): void {
  const t = app.t;
  const [boxW, boxH, tileW] = [8, 4, 14];
  const stripH = boxH + 2;
  const stripY = area.y + area.h - stripH;
  const nameY = stripY - 2;
  const node = app.current;
  if (node) {
    const big = rect(area.x + 2, area.y + 1, area.w - 4, nameY - area.y - 2);
    if (node.pic || !node.text) b.picture(big, thumb(node), "center");
    else content(b, app, node, rect(big.x + Math.max(0, Math.floor((big.w - 72) / 2)), big.y, Math.min(big.w, 72), big.h), 0);
    const name = ellipsizeMiddle(node.name, area.w - 4);
    if (!renaming(b, app, node, area.x + Math.floor((area.w - 30) / 2), nameY, 30)) {
      b.text(area.x + Math.floor((area.w - width(name)) / 2), nameY, name, width(name), BOLD);
    }
  }

  const per = Math.max(1, Math.floor(area.w / tileW));
  const first = clamp(t.sel - Math.floor(per / 2), 0, Math.max(0, app.items.length - per));
  const x0 = area.x + Math.floor((area.w - Math.min(per, app.items.length) * tileW) / 2);
  app.gridCols = 1;
  app.page = per;
  t.scroll = first;
  for (let i = first; i < Math.min(app.items.length, first + per); i++) {
    const item = app.items[i];
    const tile = rect(x0 + (i - first) * tileW, stripY, tileW, stripH);
    const box = rect(tile.x + Math.floor((tileW - boxW) / 2), stripY, boxW, boxH);
    const selected = i === t.sel;
    b.hits.push([tile, { kind: "item", i }]);
    if (selected) b.fill(rect(box.x - 1, box.y, boxW + 2, boxH), SOFT);
    b.picture(box, thumb(item), "bottom", selected ? "soft" : undefined);
    const mark = dot(app, item);
    if (mark) b.text(box.x - 2, stripY + boxH - 1, "●", 1, mark);
    const name = ellipsizeMiddle(item.name, tileW - 2);
    const x = tile.x + Math.floor((tileW - width(name)) / 2);
    if (selected || inRange(app, i)) b.fill(rect(x - 1, stripY + boxH, width(name) + 2, 1), SEL);
    b.text(x, stripY + boxH, name, width(name), selected ? BOLD : DIM);
  }
}

// The preview: what the selection holds.

/// Cuts colored text into rows of `max` columns, at a space when one is near.
function wrapSpans(spans: Span[], max: number): Span[][] {
  const cells: { ch: string; style: Style }[] = [];
  for (const s of spans) for (const ch of s.text) cells.push({ ch, style: s.style });
  const rows: Span[][] = [];
  let from = 0;
  do {
    let to = Math.min(cells.length, from + Math.max(1, max));
    if (to < cells.length) {
      for (let i = to; i > from + max * 0.6; i--) {
        if (cells[i].ch === " ") {
          to = i;
          break;
        }
      }
    }
    const row: Span[] = [];
    for (const cell of cells.slice(from, to)) {
      const last = row[row.length - 1];
      if (last && last.style === cell.style) last.text += cell.ch;
      else row.push({ text: cell.ch, style: cell.style });
    }
    rows.push(row);
    from = to < cells.length && cells[to].ch === " " ? to + 1 : to;
  } while (from < cells.length);
  return rows;
}

function spansAt(b: B, x: number, y: number, spans: Span[], max: number): void {
  let cx = x;
  for (const s of spans) cx = b.text(cx, y, s.text, max - (cx - x), s.style);
}

/// A text file as the rows it takes at this width.
function textRows(app: App, node: Node, w: number): Span[][] {
  const lang = langOf(node);
  const lines = (node.text ?? "").replace(/\n$/, "").split("\n");
  const hide = node.name === ".env" && !app.reveal;
  const out: Span[][] = [];
  if (lang === "markdown") {
    for (const line of lines) {
      const md = markdown(line);
      wrapSpans(md.spans, w - width(md.lead)).forEach((row, i) => {
        out.push([{ text: i === 0 ? md.lead : md.rest, style: FAINT }, ...row]);
      });
    }
    return out;
  }
  const digits = String(lines.length).length;
  lines.forEach((line, n) => {
    wrapSpans(highlight(line, lang, hide), w - digits - 2).forEach((row, i) => {
      const number = i === 0 ? String(n + 1).padStart(digits) : " ".repeat(digits);
      out.push([{ text: `${number}  `, style: FAINT }, ...row]);
    });
  });
  return out;
}

function content(b: B, app: App, node: Node, area: Rect, top: number, center = false): void {
  if (area.w <= 0 || area.h <= 0) return;
  if (node.pic) {
    const pic = picture(node.pic);
    const h = Math.min(area.h, Math.ceil((area.w * pic.h) / pic.w / app.ratio));
    b.picture(center ? area : rect(area.x, area.y, area.w, h), pic.src, center ? "center" : "top");
    return;
  }
  if (holds(node)) {
    const inside = (node.children ?? []).filter((n) => app.hidden || !hidden(n));
    if (inside.length === 0) b.text(area.x, area.y, "Nothing in here", area.w, DIM);
    column(b, inside, area, 0, () => undefined);
    return;
  }
  if (node.db) {
    let y = area.y;
    for (const table of node.db) {
      if (y + 1 >= area.y + area.h) break;
      b.text(area.x, y, table.name, area.w - 8, BOLD);
      b.textRight(area.x + area.w, y, count(table.rows.length, "row"), DIM);
      b.text(area.x + 2, y + 1, ellipsizeEnd(table.cols.map((c) => c.name).join(", "), area.w - 2), area.w - 2, DIM);
      y += 3;
    }
    return;
  }
  if (node.text === undefined) {
    b.picture(rect(area.x, area.y, area.w, Math.min(area.h, 8)), thumb(node), center ? "center" : "top");
    return;
  }
  const rows = textRows(app, node, area.w);
  const from = clamp(top, 0, Math.max(0, rows.length - area.h));
  app.paneTop = from;
  rows.slice(from, from + area.h).forEach((row, i) => spansAt(b, area.x, area.y + i, row, area.w));
}

function facts(app: App, node: Node): [string, string][] {
  const out: [string, string][] = [];
  if (node.dims) out.push(["Dimensions", `${node.dims[0]} × ${node.dims[1]}`]);
  if (holds(node)) out.push(["Items", String((node.children ?? []).length)]);
  out.push(["Modified", fmt.day(node.modified, app.now)], ["Created", fmt.day(node.created, app.now)]);
  if (!node.dir) out.push(["Opened", fmt.day(node.modified, app.now)]);
  if (node.git) out.push(["Git", node.git === "M" ? "changed" : node.git === "ignored" ? "ignored" : "new"]);
  return out;
}

const trashBytes = (app: App): number => app.disk.list(TRASH).reduce((sum, n) => sum + sizeOf(n), 0);

const summary = (node: Node): string => (node.dir ? kindOf(node) : `${kindOf(node)} · ${fmt.size(sizeOf(node))}`);

function pane(b: B, app: App, area: Rect): void {
  const x = area.x + 3;
  const w = area.w - 4;
  b.hits.push([area, { kind: "pane" }]);
  const marked = app.items.filter((n) => app.t.marks.has(n.id));
  if (marked.length > 0) {
    b.text(x, area.y, `${marked.length} selected`, w, BOLD);
    const bytes = marked.reduce((sum, n) => sum + sizeOf(n), 0);
    b.text(x, area.y + 1, `${count(marked.length, "item")} · ${fmt.size(bytes)}`, w, DIM);
    return;
  }
  const node = app.current;
  if (!node) return;
  if (app.mode.kind === "diff") {
    const diff = diffOf(node);
    if (diff) return paneDiff(b, node, diff, rect(x, area.y, w, area.h), app.mode.top);
  }
  b.picture(rect(x, area.y, 2, 1), thumb(node), "center");
  b.text(x + 3, area.y, ellipsizeMiddle(node.name, w - 3), w - 3, BOLD);
  b.text(x, area.y + 1, ellipsizeEnd(summary(node), w), w, DIM);

  const list = facts(app, node);
  const room = area.h >= list.length + 8;
  if (room) {
    const label = Math.max(...list.map((f) => f[0].length)) + 2;
    list.forEach(([name, value], i) => {
      const y = area.y + area.h - list.length - 1 + i;
      b.text(x, y, name, label, DIM);
      b.text(x + label, y, value, w - label);
    });
  }
  content(b, app, node, rect(x, area.y + 3, w, area.h - 3 - (room ? list.length + 2 : 0)), app.paneTop);
}

function diffStat(b: B, right: number, y: number, node: Node, diff: Diff): void {
  const what = node.git === "M" ? "Modified" : "New";
  b.textRight(right, y, what, DIM);
  const x = right - what.length - 2;
  b.textRight(x, y, `-${diff.removed}`, RED);
  b.textRight(x - String(diff.removed).length - 3, y, `+${diff.added}`, GREEN);
}

function paneDiff(b: B, node: Node, diff: Diff, area: Rect, top: number): void {
  b.text(area.x, area.y, ellipsizeMiddle(node.name, area.w), area.w, BOLD);
  const added = `+${diff.added}`;
  let x = b.text(area.x, area.y + 1, added, area.w, GREEN) + 2;
  x = b.text(x, area.y + 1, `-${diff.removed}`, area.w, RED) + 2;
  b.text(x, area.y + 1, node.git === "M" ? "Modified" : "New", area.w, DIM);
  diff.lines.slice(top, top + area.h - 3).forEach((line, i) => {
    const y = area.y + 3 + i;
    if (line.kind === "@") {
      b.text(area.x, y, line.text, area.w, FAINT);
      return;
    }
    if (line.kind !== " ") b.fill(rect(area.x, y, area.w, 1), { bg: line.kind === "+" ? "add" : "del" });
    b.text(area.x, y, line.kind, 1, line.kind === "+" ? GREEN : line.kind === "-" ? RED : NONE);
    b.text(area.x + 1, y, line.text, area.w - 1);
  });
}

function fullDiff(b: B, app: App, top: number): void {
  const node = app.current;
  const diff = node && diffOf(node);
  if (!node || !diff) return;
  const { cols, rows } = b;
  b.text(1, 0, "▎", 1, ACCENT);
  b.text(3, 0, node.name, cols - 30, BOLD);
  diffStat(b, cols - 2, 0, node, diff);
  const digits = String(Math.max(...diff.lines.map((l) => Math.max(l.old ?? 0, l.new ?? 0)))).length;
  diff.lines.slice(top, top + rows - 3).forEach((line, i) => {
    const y = 2 + i;
    if (line.kind === "@") {
      b.text(1, y, line.text, cols - 2, FAINT);
      return;
    }
    if (line.kind !== " ") b.fill(rect(0, y, cols, 1), { bg: line.kind === "+" ? "add" : "del" });
    b.text(1, y, String(line.old ?? "").padStart(digits), digits, FAINT);
    b.text(2 + digits, y, String(line.new ?? "").padStart(digits), digits, FAINT);
    const x = 3 + digits * 2;
    b.text(x, y, line.kind, 1, line.kind === "+" ? GREEN : line.kind === "-" ? RED : NONE);
    spansAt(b, x + 2, y, highlight(line.text, langOf(node)), cols - x - 3);
  });
  hints(b, 2, rows - 1, cols - 2, [
    ["j k", "Scroll", ["j"]],
    ["n N", "Next, previous change", ["n"]],
    ["Enter", "Pane", ["enter"]],
    ["Esc", "Back", ["escape"]],
  ]);
}

function quickLook(b: B, app: App): void {
  const node = app.current;
  if (!node) return;
  const { cols, rows } = b;
  b.text(1, 0, "▎", 1, ACCENT);
  const info = summary(node);
  b.text(3, 0, ellipsizeMiddle(node.name, cols - width(info) - 8), cols, BOLD);
  b.textRight(cols - 2, 0, info, DIM);
  const wide = node.pic || node.text === undefined ? cols - 4 : Math.min(cols - 4, 100);
  content(b, app, node, rect(2 + Math.floor((cols - 4 - wide) / 2), 2, wide, rows - 4), app.paneTop, true);
  const list: Hint[] = [
    ["↑↓", "prev/next", ["down"]],
    ["Enter", "open", ["enter"]],
    ["Space/Esc", "close", ["escape"]],
  ];
  const w = list.reduce((sum, [k, l]) => sum + width(k) + 1 + l.length, 0) + (list.length - 1) * GAP;
  hints(b, Math.max(1, Math.floor((cols - w) / 2)), rows - 1, cols, list);
  b.hits.push([rect(0, 1, cols, rows - 2), { kind: "pane" }]);
}

// The bottom line.

/// Draws as many hints as fit before `right`. Returns the column after them.
function hints(b: B, x: number, y: number, right: number, list: Hint[]): number {
  let cx = x;
  for (const [key, label, keys] of list) {
    const w = width(key) + 1 + width(label);
    if (cx + w > right) break;
    b.hits.push([rect(cx - 1, y, w + 2, 1), { kind: "keys", keys }]);
    b.text(cx, y, key, width(key), BOLD);
    b.text(cx + width(key) + 1, y, label, width(label), DIM);
    cx += w + GAP;
  }
  return cx - GAP;
}

const hint = (action: Parameters<typeof info>[0], label: string): Hint => {
  const keys = info(action).keys[0];
  const doubled = action === "copy" || action === "cut";
  return [keyOf(action), label, doubled ? [...keys, ...keys] : keys];
};

function openLabel(node: Node): string {
  if (node.dir) return "Open";
  if (node.archive) return "Look inside";
  if (isTable(node)) return "Open";
  if (node.db) return "Explore";
  if (ext(node.name) === "md") return "Read";
  return node.text === undefined ? "Open" : "Edit";
}

function browseHints(app: App): Hint[] {
  const node = app.current;
  const marked = app.t.marks.size;
  if (app.mode.kind === "visual") {
    return [
      ["y", "Copy", ["y"]],
      ["d", "Cut", ["d"]],
      hint("trash", "Trash"),
      hint("other_end", "Other end"),
      ["Esc", "Cancel", ["escape"]],
    ];
  }
  if (marked > 0) {
    return [hint("copy", "Copy"), hint("cut", "Cut"), hint("trash", "Trash"), ["Esc", "Clear", ["escape"]]];
  }
  if (!node) return [hint("new_folder", "New folder"), hint("parent", "Up")];
  const out: Hint[] = [];
  if (app.t.cwd === TRASH) out.push(hint("put_back", "Put Back"), hint("empty_trash", "Empty Trash"));
  if (node.archive) out.push(hint("extract", "Extract"));
  out.push(hint("open", openLabel(node)));
  if (!node.dir && diffOf(node)) out.push(hint("diff", "Diff"));
  out.push(hint("quick_look", "Quick Look"), hint("rename", "Rename"), hint("help", "Keys"));
  return out;
}

function footer(b: B, app: App): void {
  const { cols } = b;
  const y = b.rows - 1;
  const mode = app.mode;
  const t = app.t;
  const fixed: Partial<Record<typeof mode.kind, Hint[]>> = {
    rename: [
      ["Enter", "Rename", ["enter"]],
      ["Esc", "Cancel", ["escape"]],
    ],
    sidebar: [
      ["j k", "Move", ["j"]],
      ["Enter", "Go", ["enter"]],
      ["Esc", "Back", ["escape"]],
    ],
    menu: [
      ["j k", "Move", ["j"]],
      ["Enter", "Choose", ["enter"]],
      ["Esc", "Close", ["escape"]],
    ],
    filter: [
      ["Enter", "Done", ["enter"]],
      ["Esc", "Clear", ["escape"]],
    ],
    send: [
      ["c", "Copy here", ["c"]],
      ["m", "Move here", ["m"]],
      ["/", "Type a path", ["/"]],
      ["Tab", "Machine", ["tab"]],
      ["Esc", "Cancel", ["escape"]],
    ],
    diff: [
      ["j k", "Scroll", ["j"]],
      ["n N", "Next, previous change", ["n"]],
      ["Enter", "Full screen", ["enter"]],
      ["Esc", "Back", ["escape"]],
    ],
  };

  if (mode.kind === "command") {
    b.cursor(b.text(2, y, `:${mode.line}`, cols - 4), y);
    return;
  }
  if (mode.kind === "help") {
    if (app.help.typing) {
      const end = b.text(2, y, `/${app.help.search}`, cols - 4);
      b.cursor(end, y);
      hints(b, end + 1 + GAP, y, cols - 2, [
        ["Enter", "Done", ["enter"]],
        ["Esc", "Clear", ["escape"]],
      ]);
    } else {
      hints(b, 2, y, cols - 2, [
        ["/", "Search", ["/"]],
        ["j k", "Scroll", ["j"]],
        ["Esc", "Close", ["escape"]],
      ]);
    }
    return;
  }
  if (mode.kind === "confirm") {
    const names = mode.paths.map((p) => split(p).parts.at(-1) ?? "");
    const what = names.length === 1 ? `“${names[0]}”` : `${names.length} items`;
    const picked = app.junk.filter((j) => j.picked);
    const [ask, yes] =
      mode.what === "trash"
        ? [`Move ${what} to the Trash?`, "Move"]
        : mode.what === "delete"
          ? [`Delete ${what} for good? It can't be put back.`, "Delete"]
          : mode.what === "empty"
            ? [`Empty the Trash, ${count(names.length, "item")}, ${fmt.size(trashBytes(app))}? They can't be put back.`, "Empty"]
            : [`Clear ${count(picked.length, "thing")}, ${fmt.size(picked.reduce((s, j) => s + j.bytes, 0))}?`, "Clear"];
    const end = b.text(2, y, ellipsizeEnd(ask, cols - 26), cols - 4);
    hints(b, end + GAP, y, cols - 1, [
      ["y", yes, ["y"]],
      ["n", "Cancel", ["n"]],
    ]);
    return;
  }

  // The right side: the clipboard, then how much there is and how much room.
  let right = cols - 2;
  const free = `${((106.08e9 + app.freed) / 1e9).toFixed(2)} GB free`;
  const items = fmt.items(app.items.length);
  const tally = t.storage ? free : app.remote ? items : `${items} · ${free}`;
  const left = app.status ? [] : app.keys.open ? [] : (fixed[mode.kind] ?? (t.storage ? [] : browseHints(app)));
  const leftW = app.status
    ? width(app.status.text) + 12
    : left.reduce((sum, [k, l]) => sum + width(k) + 1 + width(l) + GAP, 0);
  for (const text of [tally, items]) {
    if (2 + leftW + width(text) + 2 > cols && text !== tally) continue;
    if (2 + Math.min(leftW, 42) + width(text) + 2 > cols) continue;
    b.textRight(right, y, text, FAINT);
    right -= width(text) + GAP;
    break;
  }
  if (app.clip && !app.status && right - leftW > 24) {
    const paste = app.pasteHere();
    const n = app.clip.ids.length;
    const chip = ` ◫ ${n} ${app.clip.cut ? "cut" : "copied"} `;
    const tail = paste ? `p ${app.clip.cut ? "Move here" : "Paste here"}` : "";
    const x = right - width(chip) - (tail ? width(tail) + GAP : 0);
    b.text(x, y, chip, width(chip), { fg: "accent", bg: "chip" });
    if (tail) {
      b.text(x + width(chip) + GAP, y, "p", 1, BOLD);
      b.text(x + width(chip) + GAP + 2, y, tail.slice(2), tail.length, DIM);
      b.hits.push([rect(x + width(chip) + GAP - 1, y, width(tail) + 2, 1), { kind: "keys", keys: ["p"] }]);
    }
    right = x - GAP;
  }

  if (app.status) {
    const end = b.text(2, y, ellipsizeEnd(app.status.text, right - 2), right - 2, app.status.error ? RED : NONE);
    if (app.status.undo) hints(b, end + GAP, y, right, [["u", "Undo", ["u"]]]);
    return;
  }
  if (app.keys.open) {
    hints(b, 2, y, right, [["Esc", "Cancel", ["escape"]]]);
    return;
  }
  if (t.storage) {
    hints(b, 2, y, right, [
      ["Space", "Pick", ["space"]],
      ["c", "Clear", ["c"]],
      ["j k", "Move", ["j"]],
      ["Esc", "Back", ["escape"]],
    ]);
    return;
  }
  let x = 2;
  if (mode.kind === "filter" && b.cols < 72) x = b.text(2, y, `/${t.filter}`, 20) + GAP;
  const marked = t.marks.size;
  if (marked > 0 && mode.kind === "normal") x = b.text(x, y, `${marked} selected`, 20) + GAP;
  hints(b, x, y, right, left);
}

// Panels over the browser.

function whichKey(b: B, app: App): void {
  const { cols, rows } = b;
  const ks = app.keys;
  let typed = ks.seq.map(keyLabel).join("");
  let title = "";
  let list: [string, string, string][] = [];
  if (ks.letter) {
    typed = "f";
    title = "Jump to a name";
    list = [["a-z", "The next name starting with that letter", "escape"]];
  } else if (ks.op && ks.seq.length === 0) {
    const key = info(ks.op).keys[0][0];
    const verb = ks.op === "copy" ? "Copy" : "Cut";
    typed = key;
    title = verb;
    list = [
      [key, verb, key],
      ["j", `${verb} this and the next`, "j"],
      ["G", `${verb} to the last item`, "G"],
    ];
    for (const [k, action] of next([key])) if (action) list.push([keyLabel(k), info(action).label, k]);
  } else {
    title = { g: "Go", z: "View", c: "Rename", Z: "Quit" }[ks.seq[0]] ?? "";
    list = next(ks.seq).map(([k, action]) => [keyLabel(k), action ? info(action).label : "…", k]);
  }
  const colW = Math.min(cols - 4, Math.max(...list.map(([k, l]) => width(k) + 1 + width(l))) + GAP);
  const per = Math.max(1, Math.floor((cols - 4) / colW));
  const height = Math.ceil(list.length / per);
  const area = rect(0, rows - 1 - height - 3, cols, height + 3);
  b.clear(area, "soft");
  b.hits.push([area, { kind: "block" }]);
  const end = b.text(2, area.y + 1, typed, 12, ACCENT_BOLD);
  b.text(end + 2, area.y + 1, title, 30, DIM);
  list.forEach(([key, label, k], i) => {
    const x = 2 + Math.floor(i / height) * colW;
    const y = area.y + 2 + (i % height);
    b.text(x, y, key, width(key), BOLD);
    b.text(x + width(key) + 1, y, ellipsizeEnd(label, colW - width(key) - 2), colW, NONE);
    b.hits.push([rect(x, y, colW - 1, 1), { kind: "keys", keys: [k] }]);
  });
}

/// A panel of keys by group, in as many columns as fit. Returns nothing;
/// `top` is clamped so the last line stays reachable.
function keyPanel(b: B, groups: [string, [string, string][]][], top: number, empty: string): number {
  const { cols, rows } = b;
  const pairs = groups.flatMap(([, list]) => list);
  if (pairs.length === 0) {
    const w = Math.min(cols - 4, width(empty) + 6);
    const area = rect(Math.floor((cols - w) / 2), Math.floor(rows / 2) - 2, w, 3);
    b.clear(area, "soft");
    b.centered(area, empty, DIM);
    return 0;
  }
  const keyW = Math.max(...pairs.map(([k]) => width(k)));
  const colW = Math.min(cols - 8, keyW + 2 + Math.max(...pairs.map(([, l]) => width(l))));
  const per = clamp(Math.floor((cols - 8 + GAP) / (colW + GAP)), 1, Math.min(4, groups.length));
  const total = groups.reduce((sum, [, list]) => sum + list.length + 2, 0);
  const columns: (typeof groups)[] = [[]];
  let filled = 0;
  for (const group of groups) {
    const last = columns[columns.length - 1];
    last.push(group);
    filled += group[1].length + 2;
    if (filled >= total / per && columns.length < per) {
      columns.push([]);
      filled = 0;
    }
  }
  const used = columns.filter((c) => c.length > 0);
  const tallest = Math.max(...used.map((c) => c.reduce((sum, [, list]) => sum + list.length + 2, 0))) - 1;
  const h = Math.min(rows - 3, tallest + 2);
  const w = used.length * colW + (used.length - 1) * GAP + 4;
  const area = rect(Math.floor((cols - w) / 2), Math.max(1, Math.floor((rows - 1 - h) / 2)), w, h);
  const from = clamp(top, 0, Math.max(0, tallest - (h - 2)));
  b.clear(area, "soft");
  used.forEach((groupsIn, c) => {
    const x = area.x + 2 + c * (colW + GAP);
    let line = -from;
    const put = (f: (y: number) => void) => {
      if (line >= 0 && line < h - 2) f(area.y + 1 + line);
      line += 1;
    };
    for (const [name, list] of groupsIn) {
      put((y) => b.text(x, y, name, colW, DIM));
      for (const [key, label] of list) {
        put((y) => {
          b.text(x, y, key, keyW, BOLD);
          b.text(x + keyW + 2, y, ellipsizeEnd(label, colW - keyW - 2), colW - keyW - 2);
        });
      }
      line += 1;
    }
  });
  if (tallest > h - 2) b.text(area.x + area.w - 2, area.y + h - 1, from < tallest - (h - 2) ? "↓" : "↑", 1, FAINT);
  return from;
}

function helpPanel(b: B, app: App): void {
  const words = app.help.search.toLowerCase().split(/\s+/).filter(Boolean);
  const groups = keyList()
    .map(([group, list]): [string, [string, string][]] => [
      group,
      list.filter(([key, label]) => words.every((w) => `${group} ${key} ${label}`.toLowerCase().includes(w))),
    ])
    .filter(([, list]) => list.length > 0);
  app.help.top = keyPanel(b, groups, app.help.top, `No keys match “${app.help.search}”`);
}

function menu(b: B, mode: Extract<App["mode"], { kind: "menu" }>): void {
  const w = Math.max(...mode.items.map((i) => width(i.label) + width(i.key))) + 7;
  const area = rect(clamp(mode.x, 0, b.cols - w - 1), clamp(mode.y + 1, 1, Math.max(1, b.rows - 2 - mode.items.length)), w, mode.items.length);
  b.clear(area, "soft");
  mode.items.forEach((item, i) => {
    const y = area.y + i;
    if (i === mode.at) b.fill(rect(area.x, y, w, 1), SEL);
    b.text(area.x + 2, y, item.label, w, i === mode.at ? BOLD : NONE);
    b.textRight(area.x + w - 2, y, item.key.split("").map(keyLabel).join(""), DIM);
    b.hits.push([rect(area.x, y, w, 1), { kind: "menu", i }]);
  });
}

function sendPanel(b: B, app: App, s: Send): void {
  const { cols, rows } = b;
  const w = Math.min(cols - 4, 64);
  const h = Math.min(rows - 4, 16);
  const area = rect(Math.floor((cols - w) / 2), Math.floor((rows - 1 - h) / 2), w, h);
  b.clear(area);
  b.hits.push([rect(0, 0, cols, rows - 1), { kind: "block" }]);
  const line = "─".repeat(w - 2);
  b.text(area.x, area.y, `╭${line}╮`, w, FAINT);
  b.text(area.x, area.y + h - 1, `╰${line}╯`, w, FAINT);
  for (let y = area.y + 1; y < area.y + h - 1; y++) {
    b.text(area.x, y, "│", 1, FAINT);
    b.text(area.x + w - 1, y, "│", 1, FAINT);
  }
  b.text(area.x + 2, area.y, ` ${ellipsizeMiddle(`Copy ${s.what} to`, w - 8)} `, w - 4, BOLD);
  let x = area.x + 3;
  app.machines.forEach((name, i) => {
    b.hits.push([rect(x - 1, area.y + 1, width(name) + 2, 1), { kind: "machine", i }]);
    x = b.text(x, area.y + 1, name, width(name), i === s.machine ? ACCENT_BOLD : DIM) + GAP;
  });
  const path = s.typing ?? tilde(s.at[s.machine]);
  const end = b.text(area.x + 3, area.y + 3, ellipsizeMiddle(path, w - 7), w - 6, s.typing === undefined ? NONE : BOLD);
  if (s.typing !== undefined) b.cursor(end, area.y + 3);
  const folders = app.sendFolders(s);
  const room = h - 6;
  const from = clamp(s.sel - room + 1, 0, Math.max(0, folders.length - room));
  if (folders.length === 0) b.text(area.x + 3, area.y + 5, "No folders in here", w - 6, DIM);
  folders.slice(from, from + room).forEach((node, k) => {
    const i = from + k;
    const y = area.y + 5 + k;
    const row = rect(area.x + 1, y, w - 2, 1);
    if (i === s.sel) b.fill(row, SEL);
    b.picture(rect(area.x + 3, y, 2, 1), thumb(node), "center", i === s.sel ? "sel" : "base");
    b.text(area.x + 6, y, ellipsizeMiddle(node.name, w - 12), w - 12, i === s.sel ? BOLD : NONE);
    b.text(area.x + w - 4, y, "›", 1, FAINT);
    b.hits.push([row, { kind: "pick", i }]);
  });
}

// Screens of their own.

function shell(b: B, cwd: string): void {
  b.text(2, 1, "The trip is over. You are back in your shell.", b.cols - 4, DIM);
  let x = b.text(2, 3, cwd, b.cols - 4, ACCENT);
  x = b.text(x + 1, 3, "$", 1, DIM);
  x = b.text(x + 1, 3, "lsd", 3, BOLD);
  b.cursor(x, 3);
  hints(b, 2, 5, b.cols - 2, [["Enter", "Go again", ["enter"]]]);
  b.hits.push([b.area, { kind: "keys", keys: ["enter"] }]);
}

function settings(b: B, app: App, at: number): void {
  const { cols, rows } = b;
  b.text(2, 0, "Settings", 20, BOLD);
  if (cols >= 60) b.textRight(cols - 2, 0, "~/.config/lsd/config.toml", DIM);
  b.text(2, 2, "General", 20, DIM);
  SETTINGS.forEach((name, i) => {
    const y = 3 + i;
    if (y >= rows - 2) return;
    const value = app.settingValue(i);
    if (i === at) b.fill(rect(1, y, Math.min(cols - 2, 46), 1), SEL);
    b.text(4, y, name, 20, i === at ? BOLD : NONE);
    b.text(24, y, i === at ? `‹ ${value} ›` : `  ${value}`, 20, i === at ? NONE : DIM);
  });
  if (rows > SETTINGS.length + 7) b.text(2, SETTINGS.length + 4, "Every key can be changed too, in the real lsd.", cols - 4, FAINT);
  if (app.status) b.text(2, rows - 1, app.status.text, cols - 4);
  else {
    hints(b, 2, rows - 1, cols - 2, [
      ["j k", "Move", ["j"]],
      ["h l", "Change", ["l"]],
      ["Esc", "Close", ["escape"]],
    ]);
  }
}

const PARTS: [string, number][] = [
  ["System", 104.21],
  ["Developer", 96.4],
  ["Photos", 61.18],
  ["Documents", 38.9],
  ["Caches", 28.64],
  ["Downloads", 21.47],
  ["Music", 18.34],
  ["Apps", 12.76],
  ["Other", 6.4],
];
const DISK_GB = 494.38;

function storage(b: B, app: App, body: Rect): void {
  const x = body.x + 2;
  const w = body.w - 4;
  const freed = app.freed / 1e9;
  // What was cleared comes out of the build folders and the caches.
  const parts = PARTS.map(([name, gb]): [string, number] => [name, name === "Developer" ? gb - freed * 0.8 : name === "Caches" ? gb - freed * 0.2 : gb]);
  const used = parts.reduce((sum, [, gb]) => sum + gb, 0);
  b.text(x, body.y, `${used.toFixed(2)} GB of ${DISK_GB} GB used`, w, BOLD);
  if (w >= 56) b.textRight(x + w, body.y, `${(DISK_GB - used).toFixed(2)} GB free`, DIM);
  let cx = x;
  parts.forEach(([, gb], i) => {
    const cells = Math.max(1, Math.round((gb / DISK_GB) * w));
    cx = b.text(cx, body.y + 2, "█".repeat(cells), x + w - cx, { fg: `p${i}` });
  });
  b.text(cx, body.y + 2, "░".repeat(Math.max(0, x + w - cx)), w, FAINT);
  let [lx, ly] = [x, body.y + 4];
  parts.forEach(([name, gb], i) => {
    const text = `${name} ${gb.toFixed(2)} GB`;
    if (lx + width(text) + 2 > x + w) [lx, ly] = [x, ly + 1];
    b.text(lx, ly, "■", 1, { fg: `p${i}` });
    b.text(lx + 2, ly, name, name.length);
    b.text(lx + 3 + name.length, ly, `${gb.toFixed(2)} GB`, 12, DIM);
    lx += width(text) + 2 + GAP;
  });

  const top = ly + 2;
  b.text(x, top, "Cleanup", 20, DIM);
  const picked = app.junk.filter((j) => j.picked);
  b.textRight(x + w, top, `${fmt.size(picked.reduce((sum, j) => sum + j.bytes, 0))} picked`, DIM);
  if (app.junk.length === 0) b.text(x, top + 2, "Nothing left to clear. Tidy.", w, DIM);
  app.junk.forEach((junk, i) => {
    const y = top + 1 + i;
    if (y >= body.y + body.h) return;
    const row = rect(body.x + 1, y, body.w - 2, 1);
    if (i === app.junkAt) b.fill(row, SEL);
    b.text(x, y, junk.picked ? "●" : "○", 1, junk.picked ? ACCENT : FAINT);
    const end = b.text(x + 2, y, junk.name, w - 14, i === app.junkAt ? BOLD : NONE);
    if (w >= 60) b.text(end + GAP, y, junk.detail, w - (end - x) - 16, DIM);
    b.textRight(x + w, y, fmt.size(junk.bytes), DIM);
    b.hits.push([row, { kind: "junk", i }]);
  });
}

// Tables: a CSV file, or one table of a database.

function gridAt(b: B, app: App, g: Grid, area: Rect): void {
  const rows = g.order.length;
  const digits = String(Math.max(1, rows)).length;
  const widths = g.head.map((name, c) => {
    const cells = g.rows.map((r) => width(cellText(r[c])));
    const head = width(name) + (g.types ? width(g.types[c]) + 1 : 0) + (g.sort?.col === c ? 2 : 0);
    return Math.min(28, Math.max(head, ...cells));
  });
  const gx = area.x + digits + 1;
  const room = area.x + area.w - gx - 1;
  // Slide sideways until the cell the cursor is on fits.
  g.left = Math.min(g.left, g.c);
  const fits = (left: number): number => {
    let used = 0;
    let n = 0;
    for (let c = left; c < widths.length && used + widths[c] + 3 <= room; c++, n++) used += widths[c] + 3;
    return Math.max(1, n);
  };
  while (g.c >= g.left + fits(g.left)) g.left += 1;
  const shown = Array.from({ length: Math.min(fits(g.left), widths.length - g.left) }, (_, i) => g.left + i);
  const visible = Math.max(1, area.h - 4);
  app.page = visible;
  if (g.r < g.top) g.top = g.r;
  if (g.r >= g.top + visible) g.top = g.r - visible + 1;
  g.top = clamp(g.top, 0, Math.max(0, rows - visible));

  const rule = (y: number, [l, m, r]: string) => {
    b.text(gx, y, l + shown.map((c) => "─".repeat(Math.min(widths[c], room - 3) + 2)).join(m) + r, room + 1, FAINT);
  };
  rule(area.y, "┌┬┐");
  rule(area.y + 2, "├┼┤");
  const line = (y: number, each: (c: number, x: number, w: number) => void) => {
    let x = gx;
    b.text(x, y, "│", 1, FAINT);
    for (const c of shown) {
      const w = Math.min(widths[c], room - 3);
      each(c, x + 2, w);
      x += w + 3;
      b.text(x, y, "│", 1, FAINT);
    }
  };
  line(area.y + 1, (c, x, w) => {
    const end = b.text(x, area.y + 1, ellipsizeEnd(g.head[c], w), w, BOLD);
    if (g.types && end + 1 < x + w) b.text(end + 1, area.y + 1, g.types[c], x + w - end - 1, DIM);
    if (g.sort?.col === c) b.textRight(x + w, area.y + 1, g.sort.down ? "▾" : "▴", ACCENT);
  });
  const last = Math.min(rows, g.top + visible);
  for (let r = g.top; r < last; r++) {
    const y = area.y + 3 + r - g.top;
    b.textRight(gx - 1, y, String(r + 1), r === g.r ? BOLD : FAINT);
    line(y, (c, x, w) => {
      const value = g.rows[g.order[r]][c];
      const text = ellipsizeEnd(cellText(value), w);
      const on = r === g.r && c === g.c;
      if (on) b.fill(rect(x - 1, y, w + 2, 1), SEL);
      const style: Style = on ? BOLD : value === null ? FAINT : NONE;
      if (g.numeric[c]) b.textRight(x + w, y, text, style);
      else b.text(x, y, text, w, style);
      b.hits.push([rect(x - 1, y, w + 2, 1), { kind: "cell", r, c }]);
    });
  }
  if (last === rows && area.y + 3 + last - g.top < area.y + area.h) rule(area.y + 3 + last - g.top, "└┴┘");
}

const cellText = (v: string | number | null): string => (v === null ? "NULL" : String(v));

function gridFooter(b: B, app: App, g: Grid, extra: Hint[]): void {
  const { cols, rows } = b;
  const y = rows - 1;
  const tail: Hint[] = [...extra, ["?", "Keys", ["?"]]];
  const tailW = tail.reduce((sum, [k, l]) => sum + width(k) + 1 + width(l) + GAP, 0);
  hints(b, cols - 1 - tailW, y, cols, tail);
  const at = `Row ${g.r + 1} of ${g.order.length}`;
  if (cols >= 72) b.textRight(cols - tailW - 4, y, at, FAINT);
  if (app.status) {
    b.text(2, y, ellipsizeEnd(app.status.text, cols - tailW - 6), cols, NONE);
    return;
  }
  const value = g.rows[g.order[g.r]]?.[g.c] ?? null;
  const end = b.text(2, y, g.head[g.c] ?? "", 24, DIM);
  b.text(end + 2, y, ellipsizeEnd(cellText(value), cols - end - tailW - 8), cols, value === null ? FAINT : NONE);
}

const TABLE_KEYS: [string, string][] = [
  ["h j k l", "Move"],
  ["g  G", "First, last row"],
  ["0  $", "First, last column"],
  ["Ctrl-d  Ctrl-u", "Half page down, up"],
  ["s", "Sort by column, reverse, off"],
  ["Enter  i", "Edit the cell"],
  ["o  O", "Add a row below, above"],
  ["?", "These keys"],
  ["q  Esc", "Back"],
];

function tableScreen(b: B, app: App, g: Grid, help: boolean): void {
  const { cols, rows } = b;
  b.text(1, 0, "▎", 1, ACCENT);
  const end = b.text(3, 0, ellipsizeMiddle(g.name, cols - 30), cols, BOLD);
  b.text(end + 2, 0, `${count(g.rows.length, "row")} · ${count(g.head.length, "column")}`, cols - end - 3, DIM);
  gridAt(b, app, g, rect(1, 2, cols - 2, rows - 3));
  gridFooter(b, app, g, []);
  if (help) keyPanel(b, [["Table", TABLE_KEYS]], 0, "");
}

function dbScreen(b: B, app: App, mode: Extract<App["mode"], { kind: "db" }>): void {
  const { cols, rows } = b;
  const table = mode.tables[mode.t];
  b.text(1, 0, "▎", 1, ACCENT);
  const end = b.text(3, 0, mode.name, cols, BOLD);
  b.text(end + 2, 0, `${table.name} · ${count(table.rows.length, "row")}`, cols - end - 3, DIM);
  const listW = Math.max(...mode.tables.map((t) => width(t.name) + String(t.rows.length).length)) + 3;
  mode.tables.forEach((t, i) => {
    const y = 2 + i;
    const row = rect(1, y, listW + 1, 1);
    if (i === mode.t) b.fill(row, mode.inList ? SEL : SOFT);
    b.text(2, y, t.name, listW, i === mode.t ? BOLD : NONE);
    b.textRight(1 + listW, y, String(t.rows.length), DIM);
    b.hits.push([row, { kind: "table", i }]);
  });
  for (let y = 2; y < rows - 1; y++) b.text(listW + 3, y, "│", 1, FAINT);
  gridAt(b, app, mode.grid, rect(listW + 4, 2, cols - listW - 5, rows - 3));
  gridFooter(b, app, mode.grid, [["e", "SQL", ["e"]]]);
  if (mode.help) {
    keyPanel(b, [["Database", [["J  K", "Next, previous table"], ["e", "Write SQL"], ...TABLE_KEYS.filter(([k]) => !k.startsWith("o") && !k.startsWith("Enter"))]]], 0, "");
  }
}
