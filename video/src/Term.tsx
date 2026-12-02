import React from "react";
import type { Run } from "../../web/src/lsd/buffer";
import type { Snap } from "./replay";

// OpenMono draws these two cells wide. A terminal gives them one.
const WIDE = new Set("●○↑↓←→▴▾■◫");

function cellClass(run: Run): string | undefined {
  if (!run.glyph) return run.cls || undefined;
  if (run.text === "…") return `g dots ${run.cls}`;
  if (WIDE.has(run.text)) return `g wide ${run.cls}`;
  const code = run.text.charCodeAt(0);
  return code >= 0x2500 && code <= 0x257f ? `g box ${run.cls}` : `g ${run.cls}`;
}

export const frameSize = (snap: Snap, cw: number, lh: number) => ({
  w: snap.cols * cw + 14,
  h: snap.rows * lh + 38,
});

/// One terminal window. `wave` slides each row sideways, in pixels, and
/// `ring` (0 to 1) is the ring that leaves the window when a key lands.
export const Term: React.FC<{
  snap: Snap;
  cw: number;
  lh: number;
  title: string;
  wave?: (row: number) => number;
  ring?: number;
  split?: number;
}> = ({ snap, cw, lh, title, wave, ring = 1, split = 0 }) => (
  <div className="term-frame" style={{ width: frameSize(snap, cw, lh).w }}>
    <div className="term-ring" style={{ opacity: 0.9 * (1 - ring), transform: `scale(${1 + 0.045 * ring})` }} />
    <div className="term-bar">
      <span className="term-dots">
        <i />
        <i />
        <i />
      </span>
      <span>{title}</span>
    </div>
    <div className="term" style={{ "--cw": `${cw}px`, "--lh": `${lh}px`, height: snap.rows * lh } as React.CSSProperties}>
      <div
        className="term-screen"
        style={{
          width: snap.cols * cw,
          textShadow: split > 0.02 ? `${-4 * split}px 0 #ff3d9a, ${4 * split}px 0 #35e0ff` : undefined,
        }}
      >
        {snap.pictures.map((p, i) => (
          <div
            key={i}
            className={p.under ? `pic b-${p.under}` : "pic"}
            style={{
              left: p.x * cw + (wave ? wave(p.y + p.h / 2) : 0),
              top: p.y * lh,
              width: p.w * cw,
              height: p.h * lh,
              backgroundImage: `url("${p.src}")`,
              backgroundPosition: p.align === "center" ? "center" : `center ${p.align}`,
            }}
          />
        ))}
        <div className="rows">
          {snap.runs.map((runs, y) => (
            <div key={y} className="row" style={wave ? { transform: `translateX(${wave(y).toFixed(2)}px)` } : undefined}>
              {runs.map((run, i) => (
                <span key={i} className={cellClass(run)} style={run.glyph ? undefined : { width: run.text.length * cw }}>
                  {run.text}
                </span>
              ))}
            </div>
          ))}
        </div>
      </div>
    </div>
  </div>
);
