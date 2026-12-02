// The screen as a grid of cells, the way a terminal holds it. lsd draws into
// this, and the page turns it into rows of text with pictures laid over them.

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export const rect = (x: number, y: number, w: number, h: number): Rect => ({
  x,
  y,
  w: Math.max(0, w),
  h: Math.max(0, h),
});

/// Colors are named, not fixed: the page's CSS decides what "accent" is, so
/// the whole terminal follows the theme.
export interface Style {
  fg?: string;
  bg?: string;
  bold?: boolean;
  /// A block cursor.
  rev?: boolean;
}

interface Cell extends Style {
  ch: string;
  /// A picture shows through this cell.
  pic?: boolean;
}

export interface Picture extends Rect {
  src: string;
  /// Pinned to the bottom of its box (icons) or the top (previews).
  align: "top" | "bottom" | "center";
  /// The surface under it, when it sits on a selection.
  under?: string;
}

export interface Run {
  text: string;
  cls: string;
  /// A single cell that isn't plain ASCII, kept to its own column so a
  /// fallback glyph can't push the rest of the row.
  glyph?: boolean;
}

export const BOLD: Style = { bold: true };
export const DIM: Style = { fg: "dim" };
export const FAINT: Style = { fg: "faint" };
export const ACCENT: Style = { fg: "accent" };
export const SEL: Style = { bg: "sel" };
export const SOFT: Style = { bg: "soft" };
export const CHROME: Style = { bg: "chrome" };
export const NONE: Style = {};

export class Buffer<Hit> {
  private cells: Cell[];
  pictures: Picture[] = [];
  /// What a click lands on. Later ones are drawn over earlier ones.
  hits: [Rect, Hit][] = [];

  constructor(
    readonly cols: number,
    readonly rows: number,
  ) {
    this.cells = Array.from({ length: cols * rows }, () => ({ ch: " " }));
  }

  get area(): Rect {
    return rect(0, 0, this.cols, this.rows);
  }

  private at(x: number, y: number): Cell | undefined {
    if (x < 0 || y < 0 || x >= this.cols || y >= this.rows) return undefined;
    return this.cells[y * this.cols + x];
  }

  /// Writes `s` at (x, y), at most `max` columns. Returns the column after it.
  text(x: number, y: number, s: string, max: number, style: Style = NONE): number {
    let cx = x;
    for (const ch of s) {
      if (cx - x >= max) break;
      const cell = this.at(cx, y);
      if (!cell) break;
      cell.ch = ch;
      cell.pic = false;
      patch(cell, style);
      cx += 1;
    }
    return cx;
  }

  /// Writes `s` so it ends just before column `right`.
  textRight(right: number, y: number, s: string, style: Style = NONE): void {
    const w = width(s);
    this.text(Math.max(0, right - w), y, s, w, style);
  }

  centered(area: Rect, msg: string, style: Style = NONE): void {
    const s = ellipsizeEnd(msg, Math.max(0, area.w - 4));
    const x = area.x + Math.floor(Math.max(0, area.w - width(s)) / 2);
    this.text(x, area.y + Math.floor(area.h / 2), s, width(s), style);
  }

  fill(area: Rect, style: Style): void {
    this.each(area, (cell) => patch(cell, style));
  }

  /// Blanks `area`, covering any picture under it.
  clear(area: Rect, bg = "base"): void {
    this.each(area, (cell) => {
      cell.ch = " ";
      cell.fg = undefined;
      cell.bold = false;
      cell.rev = false;
      cell.pic = false;
      cell.bg = bg;
    });
  }

  /// Puts a block cursor on a cell.
  cursor(x: number, y: number): void {
    const cell = this.at(x, y);
    if (cell) cell.rev = true;
  }

  /// A picture over `area`. Its cells go see-through so it shows.
  picture(area: Rect, src: string, align: Picture["align"], under?: string): void {
    if (area.w <= 0 || area.h <= 0) return;
    this.pictures.push({ ...area, src, align, under });
    this.each(area, (cell) => {
      cell.ch = " ";
      cell.pic = true;
      cell.bg = undefined;
    });
  }

  private each(area: Rect, f: (cell: Cell) => void): void {
    for (let y = area.y; y < area.y + area.h; y++) {
      for (let x = area.x; x < area.x + area.w; x++) {
        const cell = this.at(x, y);
        if (cell) f(cell);
      }
    }
  }

  /// The hit under a cell, topmost first.
  hit(x: number, y: number): Hit | undefined {
    for (let i = this.hits.length - 1; i >= 0; i--) {
      const [r, hit] = this.hits[i];
      if (x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h) return hit;
    }
    return undefined;
  }

  /// Pictures that still show: one that a panel covers whole is dropped.
  shown(): Picture[] {
    return this.pictures.filter((p) => {
      for (let y = p.y; y < p.y + p.h; y++) {
        for (let x = p.x; x < p.x + p.w; x++) {
          if (this.at(x, y)?.pic) return true;
        }
      }
      return false;
    });
  }

  /// Each row as runs of cells that share a style.
  runs(): Run[][] {
    const out: Run[][] = [];
    for (let y = 0; y < this.rows; y++) {
      const row: Run[] = [];
      let last: Run | undefined;
      for (let x = 0; x < this.cols; x++) {
        const cell = this.cells[y * this.cols + x];
        const cls = classOf(cell);
        const glyph = cell.ch.charCodeAt(0) > 126;
        if (last && !glyph && !last.glyph && last.cls === cls) {
          last.text += cell.ch;
        } else {
          last = { text: cell.ch, cls, glyph: glyph || undefined };
          row.push(last);
        }
      }
      out.push(row);
    }
    return out;
  }

  /// The screen as plain text, for tests.
  plain(): string {
    const lines: string[] = [];
    for (let y = 0; y < this.rows; y++) {
      let line = "";
      for (let x = 0; x < this.cols; x++) line += this.cells[y * this.cols + x].ch;
      lines.push(line.trimEnd());
    }
    return lines.join("\n");
  }
}

function patch(cell: Cell, style: Style): void {
  if (style.fg !== undefined) cell.fg = style.fg;
  if (style.bg !== undefined) {
    cell.bg = style.bg;
    cell.pic = false;
  }
  if (style.bold !== undefined) cell.bold = style.bold;
  if (style.rev !== undefined) cell.rev = style.rev;
}

function classOf(cell: Cell): string {
  let cls = "";
  if (cell.fg) cls += ` f-${cell.fg}`;
  if (cell.bg) cls += ` b-${cell.bg}`;
  if (cell.bold) cls += " bold";
  if (cell.rev) cls += " rev";
  return cls.trimStart();
}

/// One style over another: what `over` sets wins.
export const over = (base: Style, top: Style): Style => ({ ...base, ...top });

// Text helpers. Every character lsd draws here is one column wide.

const chars = (s: string): string[] => Array.from(s);

export const width = (s: string): number => chars(s).length;

export function ellipsizeEnd(s: string, max: number): string {
  const cs = chars(s);
  if (cs.length <= max) return s;
  if (max <= 1) return max === 1 ? "…" : "";
  return `${cs.slice(0, max - 1).join("")}…`;
}

/// Keeps the start and the end, so an extension stays readable.
export function ellipsizeMiddle(s: string, max: number): string {
  const cs = chars(s);
  if (cs.length <= max) return s;
  if (max <= 1) return max === 1 ? "…" : "";
  const tail = Math.min(4, Math.floor((max - 1) / 2));
  const head = max - 1 - tail;
  return `${cs.slice(0, head).join("")}…${cs.slice(cs.length - tail).join("")}`;
}

/// A name on at most two lines, the way Finder labels an icon.
export function labelLines(name: string, max: number): string[] {
  if (max <= 0) return [""];
  const cs = chars(name);
  if (cs.length <= max) return [name];
  // Break at a space or a dash when there is one near the edge.
  let cut = max;
  for (let i = max; i > max / 2; i--) {
    if (cs[i] === " " || cs[i - 1] === "-" || cs[i - 1] === "_") {
      cut = i;
      break;
    }
  }
  const first = cs.slice(0, cut).join("").trimEnd();
  const rest = cs.slice(cut).join("").trimStart();
  return [first, ellipsizeMiddle(rest, max)];
}

/// Wraps `s` to lines of `max` columns, breaking at spaces when it can.
export function wrap(s: string, max: number): string[] {
  if (max <= 0) return [s];
  const out: string[] = [];
  let line = chars(s);
  while (line.length > max) {
    let cut = max;
    for (let i = max; i > max * 0.6; i--) {
      if (line[i] === " ") {
        cut = i;
        break;
      }
    }
    out.push(line.slice(0, cut).join(""));
    line = line.slice(cut);
    if (line[0] === " ") line = line.slice(1);
  }
  out.push(line.join(""));
  return out;
}
