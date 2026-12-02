// How far gone the page is. Each thing done in the demo for the first time
// turns the colors a little further, once: the page moves when you do
// something and then holds still.

import { lsd } from "./lsd";

const NONE: readonly string[] = [];
let seen: readonly string[] = NONE;
const watchers = new Set<() => void>();
const fresh = new Set<(what: string) => void>();

function paint(sober: boolean): void {
  const root = document.documentElement.style;
  root.setProperty("--hue", String(217 + seen.length * 47));
  root.setProperty("--trip", sober ? "0" : Math.min(1, 0.2 + seen.length * 0.06).toFixed(2));
}

if (typeof document !== "undefined") {
  lsd.onDo((what) => {
    if (what === "start") return paint(false);
    if (!seen.includes(what)) {
      seen = [...seen, what];
      watchers.forEach((f) => f());
      fresh.forEach((f) => f(what));
    }
    // Quitting is the comedown: the color drains until lsd runs again.
    paint(what === "quit");
  });
}

export const subscribe = (f: () => void): (() => void) => {
  watchers.add(f);
  return () => watchers.delete(f);
};

export const getSeen = (): readonly string[] => seen;
export const getNone = (): readonly string[] => NONE;

/// Hears each thing the first time it is done.
export function onFresh(f: (what: string) => void): () => void {
  fresh.add(f);
  return () => fresh.delete(f);
}

export const calm = (): boolean => window.matchMedia("(prefers-reduced-motion: reduce)").matches;
