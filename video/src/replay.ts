// The lsd on screen is the real one from the website (web/src/lsd), run on its
// pretend disk. The keys in timeline.json are pressed once, up front, and the
// screen after each press is kept, so any frame of the video can be drawn on
// its own.

import type { Picture, Run } from "../../web/src/lsd/buffer";
import { HOME } from "../../web/src/lsd/fs";
import { Lsd } from "../../web/src/lsd/lsd";
import T from "./timeline.json";

export const COLS = 112;
export const ROWS = 27;
export const CW = 15;
export const LH = 32;

export const BEAT = 60 / T.bpm;
export const BAR = BEAT * 4;
/// A [bar, beat] pair from the timeline, in seconds. Bars count from 1.
export const at = ([bar, beat]: number[]): number => ((bar - 1) * 4 + beat) * BEAT;

export interface Snap {
  cols: number;
  rows: number;
  runs: Run[][];
  pictures: Picture[];
}

export interface Step {
  t: number;
  snap: Snap;
  view: boolean;
  tabs: number;
}

// The pretend disk dates its files from "now". Pinned, so every render
// worker draws the same screen.
const NOW = new Date(2026, 11, 3, 9, 41).getTime();

function record(): Step[] {
  const realNow = Date.now;
  Date.now = () => NOW;
  try {
    const lsd = new Lsd();
    lsd.resize(COLS, ROWS, LH / CW);
    const shot = (): Snap => {
      const f = lsd.getFrame();
      if (!f) throw new Error("lsd drew nothing");
      return { cols: f.cols, rows: f.rows, runs: f.runs, pictures: f.pictures };
    };
    const steps: Step[] = [{ t: at(T.drop), snap: shot(), view: false, tabs: 1 }];
    for (const s of T.script) {
      for (const k of s.do) {
        if (k.startsWith("@")) lsd.app.jump(`${HOME}/${k.slice(1)}`);
        else lsd.key(k);
      }
      steps.push({ t: at(s.at), snap: shot(), view: s.view === true, tabs: lsd.app.tabs.length });
    }
    return steps;
  } finally {
    Date.now = realNow;
  }
}

export const STEPS = record();

/// The last thing lsd did at or before `t`.
export function stepAt(t: number): Step {
  let step = STEPS[0];
  for (const s of STEPS) {
    if (s.t <= t + 1e-6) step = s;
  }
  return step;
}

/// A plain shell screen, for before lsd runs.
export function shell(cols: number, rows: number, lines: Run[][]): Snap {
  const runs = Array.from({ length: rows }, (_, y) => lines[y] ?? [{ text: " ", cls: "" }]);
  return { cols, rows, runs, pictures: [] };
}
