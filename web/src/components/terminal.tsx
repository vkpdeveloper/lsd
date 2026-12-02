"use client";

import { memo, useEffect, useRef, useSyncExternalStore } from "react";
import { track } from "@/lib/analytics";
import type { Run } from "@/lsd/buffer";
import { lsd } from "@/lsd/lsd";
import { calm, onFresh } from "@/lsd/trip";

// The field a phone types into. It always holds this one character, so a
// backspace on an "empty" field still reaches us.
const HELD = "x";
let field: HTMLInputElement | null = null;
let screen: HTMLDivElement | null = null;

/// Shows the phone's keyboard while lsd wants text, and puts it away after.
/// Has to run inside the tap that asked, or iOS won't open the keyboard.
function keyboard(): void {
  if (!field) return;
  const typing = lsd.getFrame()?.typing === true;
  if (typing && window.matchMedia("(pointer: coarse)").matches) field.focus({ preventScroll: true });
  else if (!typing && document.activeElement === field) field.blur();
}

/// Sends keys to lsd from a button on the page.
export function press(keys: string[]): void {
  lsd.keys(keys);
  keyboard();
}

/// Brings the terminal on screen after a button below it changed it.
export function reveal(): void {
  screen?.scrollIntoView({ block: "nearest", behavior: calm() ? "auto" : "smooth" });
  keyboard();
}

const NAMED: Record<string, string> = {
  Enter: "enter",
  Escape: "escape",
  Backspace: "backspace",
  Delete: "delete",
  " ": "space",
  ArrowUp: "up",
  ArrowDown: "down",
  ArrowLeft: "left",
  ArrowRight: "right",
  Home: "home",
  End: "end",
  PageUp: "page_up",
  PageDown: "page_down",
};

/// A key press, named the way lsd's keymap names it.
function keyOf(e: React.KeyboardEvent): string | undefined {
  if (e.key === "Tab") return e.shiftKey ? "shift+tab" : "tab";
  const named = NAMED[e.key];
  const key = named ?? (e.key.length === 1 ? e.key : undefined);
  if (key === undefined) return undefined;
  if (!e.ctrlKey) return key;
  return `ctrl+${e.shiftKey ? "shift+" : ""}${named ?? key.toLowerCase()}`;
}

// OpenMono draws these two cells wide. A terminal gives them one, so they are
// set smaller to fit theirs.
const WIDE = new Set("●○↑↓←→▴▾■◫");
const DOTS = "…";

function cellClass(run: Run): string | undefined {
  if (!run.glyph) return run.cls || undefined;
  if (run.text === DOTS) return `g dots ${run.cls}`;
  if (WIDE.has(run.text)) return `g wide ${run.cls}`;
  // Box-drawing lines have to reach the rows above and below.
  const code = run.text.charCodeAt(0);
  return code >= 0x2500 && code <= 0x257f ? `g box ${run.cls}` : `g ${run.cls}`;
}

const Row = memo(function Row({ runs }: { runs: Run[] }) {
  return (
    <div className="row">
      {runs.map((run, i) => (
        <span
          key={i}
          className={cellClass(run)}
          style={run.glyph ? undefined : { width: `calc(${run.text.length} * var(--cw))` }}
        >
          {run.text}
        </span>
      ))}
    </div>
  );
}, same);

function same(a: { runs: Run[] }, b: { runs: Run[] }): boolean {
  return a.runs.length === b.runs.length && a.runs.every((run, i) => run.text === b.runs[i].text && run.cls === b.runs[i].cls);
}

export function Terminal() {
  const frame = useSyncExternalStore(lsd.subscribe, lsd.getFrame, () => undefined);
  const box = useRef<HTMLDivElement>(null);
  const ring = useRef<HTMLDivElement>(null);
  const cell = useRef({ w: 9, h: 19 });

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    // The stylesheet sets the cell, and changes it with the width of the page.
    const measure = () => {
      const style = getComputedStyle(el);
      const w = parseFloat(style.getPropertyValue("--cw"));
      const h = parseFloat(style.lineHeight);
      if (!(w > 0) || !(h > 0)) return;
      cell.current = { w, h };
      lsd.resize(Math.floor(el.clientWidth / w), Math.round(el.clientHeight / h), h / w);
    };
    const watcher = new ResizeObserver(measure);
    watcher.observe(el);

    // The wheel belongs to lsd only while lsd has the keyboard. Otherwise
    // it scrolls the page, as it should.
    let carried = 0;
    const wheel = (e: WheelEvent) => {
      if (!el.contains(document.activeElement)) return;
      e.preventDefault();
      carried += e.deltaMode === WheelEvent.DOM_DELTA_LINE ? e.deltaY * 30 : e.deltaY;
      const rows = Math.trunc(carried / 30);
      if (rows === 0) return;
      carried -= rows * 30;
      const [x, y] = at(e);
      lsd.wheel(x, y, rows);
    };
    const at = (e: MouseEvent): [number, number] => {
      const r = (screen ?? el).getBoundingClientRect();
      return [Math.floor((e.clientX - r.left) / cell.current.w), Math.floor((e.clientY - r.top) / cell.current.h)];
    };
    el.addEventListener("wheel", wheel, { passive: false });

    // One ring out from the window for each new thing found, and the colors
    // split for a moment when the view changes. Both run once and stop.
    const stopFresh = onFresh((what) => {
      // :fix is lsd's feedback line. Here it sends nothing, not even a count.
      if (what !== "fix") track("demo_used", { what });
      if (calm()) return;
      ring.current?.animate(
        [
          { opacity: 0.9, transform: "scale(1)" },
          { opacity: 0, transform: "scale(1.045)" },
        ],
        { duration: 700, easing: "cubic-bezier(.2,.7,.2,1)" },
      );
    });
    const stopDo = lsd.onDo((what) => {
      if (calm() || !what.startsWith("view:")) return;
      screen?.animate(
        [{ textShadow: "-3px 0 #ff3d9a, 3px 0 #35e0ff" }, { textShadow: "0 0 transparent, 0 0 transparent" }],
        { duration: 420, easing: "ease-out" },
      );
    });
    return () => {
      watcher.disconnect();
      el.removeEventListener("wheel", wheel);
      stopFresh();
      stopDo();
    };
  }, []);

  const cellAt = (e: React.MouseEvent): [number, number] => {
    const r = (screen ?? e.currentTarget).getBoundingClientRect();
    return [Math.floor((e.clientX - r.left) / cell.current.w), Math.floor((e.clientY - r.top) / cell.current.h)];
  };

  return (
    <div className="term-frame">
      <div ref={ring} className="term-ring" aria-hidden />
      <div className="term-bar" aria-hidden>
        <span className="term-dots">
          <i />
          <i />
          <i />
        </span>
        <span>lsd</span>
      </div>
      <div
        ref={box}
        className="term"
        tabIndex={0}
        role="application"
        aria-label="lsd, a file manager, running on a pretend disk. Press ? for its keys."
        onKeyDown={(e) => {
          // A phone's keyboard hides what was typed here. The field hears it.
          if (e.metaKey || e.altKey || e.key === "Unidentified" || e.key === "Process") return;
          const k = keyOf(e);
          if (k === undefined) return;
          if (!lsd.takes(k)) return;
          e.preventDefault();
          lsd.key(k);
          keyboard();
        }}
        onClick={(e) => {
          const [x, y] = cellAt(e);
          lsd.click(x, y, 0, e.metaKey || e.ctrlKey);
          keyboard();
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          const [x, y] = cellAt(e);
          lsd.click(x, y, 2);
        }}
      >
        {frame && (
          <div
            ref={(el) => {
              screen = el;
            }}
            className="term-screen"
            style={{ width: `calc(${frame.cols} * var(--cw))` }}
            aria-hidden
          >
            {frame.pictures.map((p, i) => (
              <div
                key={i}
                className={p.under ? `pic b-${p.under}` : "pic"}
                style={{
                  left: `calc(${p.x} * var(--cw))`,
                  top: `calc(${p.y} * var(--lh))`,
                  width: `calc(${p.w} * var(--cw))`,
                  height: `calc(${p.h} * var(--lh))`,
                  backgroundImage: `url("${p.src}")`,
                  backgroundPosition: p.align === "center" ? "center" : `center ${p.align}`,
                }}
              />
            ))}
            <div className="rows">
              {frame.runs.map((runs, y) => (
                <Row key={y} runs={runs} />
              ))}
            </div>
          </div>
        )}
        <input
          ref={(el) => {
            field = el;
          }}
          className="term-field"
          defaultValue={HELD}
          tabIndex={-1}
          aria-hidden
          autoCapitalize="off"
          autoCorrect="off"
          autoComplete="off"
          spellCheck={false}
          enterKeyHint="done"
          onClick={(e) => e.stopPropagation()}
          onInput={(e) => {
            const el = e.currentTarget;
            if (el.value.length < HELD.length) lsd.key("backspace");
            else for (const ch of el.value.slice(HELD.length)) lsd.key(ch === " " ? "space" : ch);
            el.value = HELD;
            keyboard();
          }}
        />
      </div>
    </div>
  );
}
