// The running demo: one lsd, its screen, and whoever is watching it. Lives
// outside React, which only shows the frame and passes keys and clicks in.

import { App, type Hit } from "./app";
import type { Buffer, Picture, Run } from "./buffer";
import { draw } from "./draw";

export interface Frame {
  cols: number;
  rows: number;
  runs: Run[][];
  pictures: Picture[];
  /// Which text field has the keyboard, so a phone can show its own.
  typing: boolean;
  quit: boolean;
}

export class Lsd {
  app = new App();
  private cols = 0;
  private rows = 0;
  private buffer?: Buffer<Hit>;
  private frame?: Frame;
  private watchers = new Set<() => void>();
  private doers = new Set<(what: string) => void>();

  constructor() {
    this.wire();
  }

  private wire(): void {
    this.app.onChange = () => this.redraw();
    this.app.onDo = (what) => this.doers.forEach((f) => f(what));
    this.app.onRestart = () => {
      const ratio = this.app.ratio;
      this.app = new App();
      this.app.ratio = ratio;
      this.wire();
      this.doers.forEach((f) => f("start"));
    };
  }

  private redraw(): void {
    if (this.cols === 0) return;
    const buffer = draw(this.app, this.cols, this.rows);
    const kind = this.app.mode.kind;
    this.buffer = buffer;
    this.frame = {
      cols: this.cols,
      rows: this.rows,
      runs: buffer.runs(),
      pictures: buffer.shown(),
      typing: kind === "filter" || kind === "command" || kind === "rename" || (kind === "help" && this.app.help.typing),
      quit: kind === "shell",
    };
    this.watchers.forEach((f) => f());
  }

  subscribe = (f: () => void): (() => void) => {
    this.watchers.add(f);
    return () => this.watchers.delete(f);
  };

  /// Hears what was just done: "view:list", "trash", "quit"...
  onDo(f: (what: string) => void): () => void {
    this.doers.add(f);
    return () => this.doers.delete(f);
  }

  getFrame = (): Frame | undefined => this.frame;

  /// `ratio` is how many times taller than wide a cell is, for pictures.
  resize(cols: number, rows: number, ratio: number): void {
    if (cols === this.cols && rows === this.rows && ratio === this.app.ratio) return;
    this.cols = cols;
    this.rows = rows;
    this.app.ratio = ratio;
    this.redraw();
  }

  key(k: string): void {
    this.app.key(k);
  }

  keys(list: string[]): void {
    list.forEach((k) => this.app.key(k));
  }

  click(x: number, y: number, button = 0, mark = false): void {
    this.app.click(this.buffer?.hit(x, y), { x, y, button, mark });
  }

  wheel(x: number, y: number, rows: number): void {
    this.app.wheel(this.buffer?.hit(x, y), rows);
  }

  /// Whether lsd has a use for a key. Tab goes back to the page when it
  /// doesn't, and Shift-Tab nearly always, so the keyboard is never stuck
  /// in here. Esc stays: people who use vim press it without thinking.
  takes(k: string): boolean {
    const app = this.app;
    const kind = app.mode.kind;
    if (k === "tab") return kind === "send" || kind === "table" || kind === "db" || (kind === "normal" && app.t.fwd.length > 0);
    if (k === "shift+tab") return kind === "send";
    return true;
  }

  /// The screen as text, for tests.
  text(): string {
    return this.buffer?.plain() ?? "";
  }
}

export const lsd = new Lsd();
