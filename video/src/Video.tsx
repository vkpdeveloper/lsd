import React from "react";
import { AbsoluteFill, Easing, interpolate, useCurrentFrame } from "remotion";
import type { Run } from "../../web/src/lsd/buffer";
import { picture, type PicName } from "../../web/src/lsd/pictures";
import { LOOKS, Nerd, type Mouth } from "./Nerd";
import { BAR, BEAT, CW, LH, STEPS, at, shell, stepAt, type Snap } from "./replay";
import { Term, frameSize } from "./Term";
import "./term.css";
import T from "./timeline.json";

// A 20 second trip, 12 bars at 144 BPM. Every scene is a pure function of
// `t`, in seconds, and every cut and key press sits on the beat grid that
// gen_music.py reads from the same timeline.json.

const W = 1920;
const H = 1080;
const B = (bar: number, beat = 0): number => at([bar, beat]);
const DROP = at(T.drop);
const END = at(T.end);

const EO = Easing.bezier(0.16, 1, 0.3, 1);
const EIO = Easing.bezier(0.65, 0, 0.35, 1);
const EIN = Easing.bezier(0.55, 0, 1, 0.45);
const BACK = Easing.bezier(0.2, 1.5, 0.4, 1);
const LIN = (x: number): number => x;
const prog = (t: number, from: number, dur: number, ease: (x: number) => number = EO): number =>
  interpolate(t, [from, from + dur], [0, 1], { extrapolateLeft: "clamp", extrapolateRight: "clamp", easing: ease });
const lerp = (a: number, b: number, p: number): number => a + (b - a) * p;
const { sin, cos, PI } = Math;

// The trip's three dials.
const hueAt = (t: number): number => (t < DROP ? 217 : 217 + (t - DROP) * 36);
const tripAt = (t: number): number => (t < DROP ? 0 : t < END ? 0.22 + 0.78 * prog(t, DROP, B(9) - DROP, LIN) : 0.8);
/// How far down the tunnel we are. It speeds up through bar 10.
const depthAt = (t: number): number => (t < DROP ? 0 : (t - DROP) * 0.8 + 4 * prog(t, B(10), BAR, Easing.in(Easing.quad)));
/// 1 on each kick, falling to 0 before the next. A nudge, never a flash.
const kickAt = (t: number): number => (t < DROP || t >= B(12) ? 0 : Math.exp(-5 * ((t / BEAT) % 1)));

const HOT = ["#ff3d9a", "#ff8a1f", "#ffe14a", "#7dff6a", "#35e0ff", "#8f5bff"];
const TERM = frameSize({ cols: 112, rows: 27, runs: [], pictures: [] }, CW, LH);

// ---------- backdrop ----------

/// The site's pools of light, with a tunnel of its rings running through them.
const Backdrop: React.FC<{ t: number; cx?: number; cy?: number; strength?: number; reach?: number }> = ({
  t,
  cx = W / 2,
  cy = H / 2,
  strength = 1,
  reach,
}) => {
  const mask = reach ? `radial-gradient(circle ${reach}px at ${cx}px ${cy}px, #000 30%, transparent 96%)` : undefined;
  const trip = tripAt(t);
  const hue = hueAt(t);
  const sat = Math.min(1, trip * 5) * 95;
  const depth = depthAt(t);
  const n = 15;
  const pool = (x: string, d: number, a: number) =>
    `radial-gradient(${x}, hsl(${hue + d} ${sat}% 55% / ${a}), transparent 70%)`;
  return (
    <AbsoluteFill style={{ background: "#0b0a10" }}>
      <AbsoluteFill
        style={{
          background: [
            pool("60vw 55vh at 8% -8%", 70, 0.08 + trip * 0.36),
            pool("55vw 60vh at 100% 6%", 160, 0.06 + trip * 0.3),
            pool("80vw 60vh at 50% 112%", -60, 0.05 + trip * 0.3),
          ].join(","),
        }}
      />
      <div
        style={{
          position: "absolute",
          left: cx - 1600,
          top: cy - 1600,
          width: 3200,
          height: 3200,
          opacity: trip * 0.16 * strength,
          background: `repeating-conic-gradient(from ${t * 14}deg, hsl(${hue + 40} 90% 60%) 0 9deg, transparent 9deg 30deg)`,
          maskImage: "radial-gradient(closest-side, transparent 8%, #000 30%, transparent 78%)",
          display: reach ? "none" : undefined,
        }}
      />
      <svg viewBox={`0 0 ${W} ${H}`} style={{ position: "absolute", inset: 0, maskImage: mask }}>
        {Array.from({ length: n }, (_, i) => {
          const z = (((i + depth) % n) + n) % n / n;
          const r = 26 * Math.exp(z * 4.4);
          const fade = Math.min(1, z * 8) * (1 - Math.max(0, z - 0.85) / 0.15);
          return (
            <circle
              key={i}
              cx={cx}
              cy={cy}
              r={r}
              fill="none"
              strokeWidth={r * (i % 2 ? 0.07 : 0.12)}
              stroke={`hsl(${hue + 60 + i * 31} ${sat}% 60%)`}
              opacity={(0.07 + trip * 0.5) * fade * strength}
            />
          );
        })}
      </svg>
    </AbsoluteFill>
  );
};

// ---------- type ----------

/// The site's headline: heavy letters with five colored echoes behind them.
const echo = (size: number, t: number, spread = 1): string => {
  const trip = tripAt(t);
  const hue = hueAt(t);
  const sat = Math.min(1, trip * 5) * 95;
  const reach = size * (0.014 + trip * 0.03) * spread;
  const ex = sin(t * 1.9) * reach * 0.7;
  const ey = reach + cos(t * 1.3) * reach * 0.3;
  return [1, 2, 3, 4, 5]
    .map((k) => `${(ex * k).toFixed(1)}px ${(ey * k).toFixed(1)}px 0 hsl(${hue + 50 + k * 50} ${sat}% ${62 - k * 2}%)`)
    .join(",");
};

const Caption: React.FC<{
  t: number;
  from: number;
  to: number;
  text: string;
  hot?: string[];
  x?: number;
  y?: number;
  size?: number;
  /// The hot word's color, when the page's own would be gray.
  color?: string;
}> = ({ t, from, to, text, hot = [], x = W / 2, y = 960, size = 80, color }) => {
  if (t < from || t >= to) return null;
  const out = prog(t, to - 0.16, 0.16, EIN);
  const hue = hueAt(t);
  const sat = Math.min(1, tripAt(t) * 5) * 95;
  return (
    <div
      style={{
        position: "absolute",
        left: x - 900,
        width: 1800,
        top: y - size * 0.6,
        display: "flex",
        justifyContent: "center",
        gap: "0.5em",
        fontSize: size,
        fontWeight: 900,
        lineHeight: 1.2,
        letterSpacing: "-0.045em",
        whiteSpace: "pre",
        textShadow: echo(size, t),
        opacity: 1 - out,
      }}
    >
      {text.split(" ").map((word, i) => {
        const p = prog(t, from + i * 0.055, 0.4, BACK);
        return (
          <span
            key={i}
            style={{
              display: "inline-block",
              transform: `translateY(${(1 - p) * 70 + sin(t * 4 + i) * 3}px) rotate(${(1 - p) * -8 + sin(t * 3 + i * 2) * 1.2}deg)`,
              opacity: Math.min(1, p * 3),
              color: hot.includes(word) ? (color ?? `hsl(${hue + 100} ${sat}% 74%)`) : undefined,
            }}
          >
            {word}
          </span>
        );
      })}
    </div>
  );
};

/// What a nerd says. A prompt, because of course it is.
const Bubble: React.FC<{ t: number; from: number; to: number; x: number; y: number; text: string; tail?: "left" | "right" }> = ({
  t,
  from,
  to,
  x,
  y,
  text,
  tail = "left",
}) => {
  if (t < from || t >= to) return null;
  const p = prog(t, from, 0.3, BACK);
  const out = prog(t, to - 0.12, 0.12, EIN);
  return (
    <div
      style={{
        position: "absolute",
        left: x,
        top: y,
        transform: `scale(${p}) rotate(${sin(t * 3) * 1.5}deg)`,
        transformOrigin: tail === "left" ? "10% 130%" : "90% 130%",
        opacity: 1 - out,
        padding: "14px 24px",
        border: "2px solid var(--hot)",
        borderRadius: 18,
        background: "#130b26",
        fontSize: 34,
        fontWeight: 700,
        whiteSpace: "pre",
      }}
    >
      <span style={{ color: "var(--hot)" }}>{"> "}</span>
      {text}
      <div
        style={{
          position: "absolute",
          bottom: -13,
          [tail]: 46,
          width: 22,
          height: 22,
          background: "#130b26",
          borderRight: "2px solid var(--hot)",
          borderBottom: "2px solid var(--hot)",
          transform: "rotate(45deg)",
        }}
      />
    </div>
  );
};

// ---------- the terminal ----------

const phase = (t: number): string => {
  if (t < at(T.sober.enter2)) return "zsh";
  if (t < DROP) return "lsd";
  const s = Math.floor(t - DROP);
  const name = t < B(5) ? "coming up" : t < B(9) ? "peaking" : "gone";
  return `lsd · T+0:${String(s).padStart(2, "0")} · ${name}`;
};

/// lsd, as it stands at `t`, with the screen breathing a little.
const Lsd: React.FC<{ t: number; snap?: Snap; calm?: boolean }> = ({ t, snap, calm = false }) => {
  const step = stepAt(t);
  const since = t - step.t;
  const amp = calm ? 0 : 1.5 + tripAt(t) * 4.5;
  return (
    <Term
      snap={snap ?? step.snap}
      cw={CW}
      lh={LH}
      title={phase(t)}
      wave={amp > 0 ? (row) => sin(t * 5 + row * 0.5) * amp : undefined}
      ring={Math.min(1, since / 0.6)}
      split={step.view ? 1 - prog(t, step.t, 0.42) : (1 - prog(t, step.t, 0.25)) * 0.35}
    />
  );
};

/// Colored ghosts that leave the window on each key press and settle back
/// into it, so the screen is sharp again before the next one.
const Trails: React.FC<{ t: number; amp: number; children: React.ReactNode }> = ({ t, amp, children }) => {
  const kicked = amp * (0.12 + 0.88 * Math.exp(-(t - stepAt(t).t) * 7));
  return (
    <>
      {children}
      {[1, 2].map((k) => (
        <div
          key={k}
          style={{
            position: "absolute",
            inset: 0,
            transform: `translate(${sin(t * 2.1 + k * 2) * kicked * k}px, ${cos(t * 1.7 + k) * kicked * k * 0.7}px) scale(${1 + 0.0012 * k * kicked})`,
            opacity: 0.26,
            filter: `hue-rotate(${k * 80}deg) saturate(1.5)`,
            mixBlendMode: "screen",
          }}
        >
          {children}
        </div>
      ))}
    </>
  );
};

const Placed: React.FC<{ x: number; y: number; scale: number; rotate?: number; children: React.ReactNode }> = ({ x, y, scale, rotate = 0, children }) => (
  <div style={{ position: "absolute", left: x, top: y, width: TERM.w, height: TERM.h, transformOrigin: "0 0", transform: `scale(${scale}) rotate(${rotate}deg)` }}>
    {children}
  </div>
);

// ---------- 1. sober, and the come-up (bars 1 to 4) ----------

const SHELL = { cols: 56, rows: 14, cw: 20, lh: 40, x: 726, y: 190 };
const TAB_ROW = 6;
const TAB_COL = 8;
const LS = [
  ["Dahlia.png", "Moon.jpg", "Sunrise.jpg"],
  ["Lava.png", "Poppy.jpg", "Tunnel.png"],
  ["Spiral.png", "Trip", "Waves.jpg"],
];

function soberScreen(t: number): Snap {
  const s = T.sober;
  const typed = (from: number, gap: number): string => (t >= from + gap ? "ls" : t >= from ? "l" : "");
  const cursor: Run = { text: " ", cls: "rev" };
  const prompt: Run = { text: "  ~ $ ", cls: "f-dim" };
  const lines: Run[][] = [];
  lines[1] = [prompt, { text: typed(at(s.type1), 0.14), cls: "bold" }, ...(t < at(s.enter1) ? [cursor] : [])];
  if (t >= at(s.enter1)) {
    LS.forEach((row, i) => {
      lines[2 + i] = [{ text: `  ${row.map((n) => n.padEnd(16)).join("")}`, cls: "f-dim" }];
    });
  }
  if (t >= at(s.enter1) + 0.1) {
    const landed = t >= at(s.tab);
    lines[TAB_ROW] = [
      prompt,
      { text: typed(at(s.type2), 0.17) + (landed ? "  " : ""), cls: "bold" },
      ...(t < at(s.enter2) ? [cursor] : []),
    ];
  }
  return shell(SHELL.cols, SHELL.rows, lines);
}

/// The d: a pink tab that drops onto the prompt. The only color in a gray world.
const Tab: React.FC<{ t: number }> = ({ t }) => {
  const land = at(T.sober.tab);
  const enter = at(T.sober.enter2);
  if (t < land - 0.55 || t >= DROP) return null;
  const fall = prog(t, land - 0.55, 0.55, Easing.in(Easing.quad));
  const squash = t >= land ? Math.exp(-(t - land) * 16) : 0;
  const gone = prog(t, enter, DROP - enter, EIO);
  const cx = SHELL.x + 7 + (TAB_COL + 1) * SHELL.cw;
  const cy = SHELL.y + 31 + (TAB_ROW + 0.5) * SHELL.lh;
  const size = lerp(170, 40, fall) * (1 + gone * 0.5);
  return (
    <>
      <div
        style={{
          position: "absolute",
          left: cx - size / 2,
          top: lerp(-220, cy, fall) - size / 2,
          width: size,
          height: size,
          borderRadius: size * 0.16,
          background: "#ff3d9a",
          boxShadow: `0 0 ${40 + gone * 120}px ${6 + gone * 30}px #ff3d9a88`,
          color: "#130b26",
          fontSize: size * 0.86,
          fontWeight: 900,
          lineHeight: `${size * 0.92}px`,
          textAlign: "center",
          transform: `rotate(${lerp(-50, 5, fall)}deg) scale(${1 + squash * 0.5}, ${1 - squash * 0.4})`,
        }}
      >
        d
      </div>
      {t >= enter && (
        <div
          style={{
            position: "absolute",
            left: cx - 30,
            top: cy - 30,
            width: 60,
            height: 60,
            borderRadius: "50%",
            border: "3px solid #ff3d9a",
            transform: `scale(${1 + gone * 34})`,
            opacity: 0.7 * (1 - gone),
          }}
        />
      )}
    </>
  );
};

const FULL = { x: (W - TERM.w * 0.93) / 2, y: 26, scale: 0.93 };

const ComeUp: React.FC<{ t: number }> = ({ t }) => {
  const s = T.sober;
  const move = prog(t, B(3, 1), B(4) - B(3, 1), EIO);
  const small = (SHELL.cols * SHELL.cw + 14) / TERM.w;
  const trip = prog(t, DROP - 0.1, 0.9);
  const awake = prog(t, at(s.tab), 0.25);
  const mouth: Mouth = t < at(s.enter2) ? "flat" : t < DROP + 0.25 ? "o" : "grin";
  const bob = kickAt(t) * 16;
  return (
    <>
      <div
        style={{
          position: "absolute",
          left: -140 - move * 950,
          top: 182 + bob + move * 120,
          transform: `rotate(${t < DROP ? 0 : sin((t / BEAT) * PI) * 3}deg)`,
          transformOrigin: "50% 90%",
        }}
      >
        <Nerd id="n0" look={LOOKS[0]} width={1000} trip={trip} brow={Math.max(awake, trip)} mouth={mouth} gaze={1 - trip} spin={t * 260} />
      </div>
      {t < DROP ? (
        <div style={{ position: "absolute", left: SHELL.x, top: SHELL.y, transform: `scale(${1 + prog(t, at(s.enter2), DROP - at(s.enter2), EIN) * 0.012})` }}>
          <Term snap={soberScreen(t)} cw={SHELL.cw} lh={SHELL.lh} title={phase(t)} />
        </div>
      ) : (
        <Placed x={lerp(SHELL.x, FULL.x, move)} y={lerp(SHELL.y, FULL.y, move)} scale={lerp(small, FULL.scale, move)} rotate={sin(t * 1.4) * 0.5 * move}>
          <Trails t={t} amp={5 + move * 6}>
            <Lsd t={t} />
          </Trails>
        </Placed>
      )}
      <Bubble t={t} from={0.95} to={at(s.tab) - 0.12} x={150} y={236} text={"files. as text.\nlike an animal."} />
      <Bubble t={t} from={DROP + 0.2} to={B(3, 2.6)} x={380} y={300} text="whoa." />
      <Caption t={t} from={B(1, 2.3)} to={at(s.tab) - 0.05} x={SHELL.x + 567} y={900} size={64} text="Your terminal, sober." />
      <Caption t={t} from={B(4)} to={B(5)} text="You see pictures in a terminal" hot={["pictures"]} />
    </>
  );
};

// ---------- 2. the glasses (bar 5) ----------

const Glasses: React.FC<{ t: number }> = ({ t }) => {
  const s = 5.2;
  const eyeY = 400;
  const ox = W / 2 - (150 + 90) * s;
  const oy = eyeY - (150 + 70) * s;
  const r = 149;
  const lensScale = 0.6;
  const bob = kickAt(t) * 18;
  const zoom = 1 + prog(t, B(5), BAR, LIN) * 0.05;
  return (
    <>
      <div style={{ position: "absolute", inset: 0, transformOrigin: `${W / 2}px ${eyeY}px`, transform: `translateY(${bob}px) rotate(${sin((t / BEAT) * PI) * 1.6}deg) scale(${zoom})` }}>
        <div style={{ position: "absolute", left: ox, top: oy }}>
          <Nerd id="n0" look={LOOKS[0]} width={480 * s} trip={1} brow={1} mouth="o" spin={t * 260} />
        </div>
        {[-1, 1].map((side) => {
          const cx = W / 2 + side * 36 * s;
          return (
            <div key={side} style={{ position: "absolute", left: cx - r, top: eyeY - r, width: r * 2, height: r * 2, borderRadius: "50%", overflow: "hidden", background: "#130b26" }}>
              <div
                style={{
                  position: "absolute",
                  // The names column, a third of the way down the screen.
                  left: r - 640 * lensScale - side * 24,
                  top: r - 290 * lensScale,
                  width: TERM.w,
                  transformOrigin: "0 0",
                  transform: `scale(${lensScale})`,
                }}
              >
                <Lsd t={t} calm />
              </div>
              <div style={{ position: "absolute", inset: 0, borderRadius: "50%", boxShadow: "inset 0 0 50px 18px #130b26" }} />
              <div
                style={{
                  position: "absolute",
                  inset: 0,
                  opacity: 0.2,
                  mixBlendMode: "screen",
                  background: `conic-gradient(from ${t * 200 * side}deg, ${HOT.join(",")}, ${HOT[0]})`,
                  maskImage: "radial-gradient(closest-side, transparent 55%, #000 100%)",
                }}
              />
              <div style={{ position: "absolute", left: 40, top: 26, width: 110, height: 34, borderRadius: "50%", background: "#fff", opacity: 0.22, transform: "rotate(-32deg)" }} />
            </div>
          );
        })}
      </div>
      <Bubble t={t} from={B(5, 0.3)} to={B(6) - 0.05} x={1440} y={150} text="i can see the files" tail="left" />
      <Caption t={t} from={B(5, 0.15)} to={B(6)} y={985} text="You stop opening Finder" hot={["Finder"]} />
    </>
  );
};

// ---------- 3. the spreadsheet (bar 6) ----------

const Table: React.FC<{ t: number }> = ({ t }) => {
  const pop = prog(t, B(6), 0.4, BACK);
  return (
    <>
      <Placed x={56 - prog(t, B(6), BAR, LIN) * 30} y={40} scale={1.2} rotate={sin(t * 1.4) * 0.4}>
        <Trails t={t} amp={9}>
          <Lsd t={t} />
        </Trails>
      </Placed>
      <div style={{ position: "absolute", left: 1130, top: 330 + (1 - pop) * 700 + kickAt(t) * 16, transform: `rotate(${sin((t / BEAT) * PI) * 4}deg)`, transformOrigin: "50% 90%" }}>
        <Nerd id="n2" look={LOOKS[2]} width={840} mouth="grin" spin={t * 260} arms={pop} wave={(t / BEAT) * PI} />
      </div>
      <Bubble t={t} from={B(6, 0.6)} to={B(7) - 0.05} x={1010} y={250} text="nice cells." />
      <Caption t={t} from={B(6, 0.15)} to={B(7)} x={700} y={975} size={72} text="Spreadsheets seem reasonable" hot={["reasonable"]} />
    </>
  );
};

// ---------- 4. it comes in tabs (bars 7 and 8) ----------

// Who pops up for which tab, from the middle out.
const SEATS = [2, 3, 1, 4, 0, 5];

const Crowd: React.FC<{ t: number }> = ({ t }) => {
  const tabs = STEPS.filter((_, i) => T.script[i - 1]?.tab).map((s) => s.t);
  const trashed = STEPS.find((_, i) => T.script[i - 1]?.trash)?.t ?? 0;
  const undone = STEPS.find((_, i) => T.script[i - 1]?.undo)?.t ?? 0;
  const gasp = t >= trashed && t < undone;
  const scale = 0.66;
  return (
    <>
      <Placed x={(W - TERM.w * scale) / 2} y={150 + kickAt(t) * 5} scale={scale} rotate={sin(t * 1.4) * 0.5}>
        <Trails t={t} amp={12}>
          <Lsd t={t} />
        </Trails>
      </Placed>
      {SEATS.map((seat, i) => {
        const from = i === 0 ? B(7) - 0.2 : tabs[i - 1];
        const pop = prog(t, from, 0.38, BACK);
        if (pop <= 0) return null;
        const cx = 190 + seat * 308;
        const up = prog(t, from + 0.1, 0.3, BACK);
        return (
          <div
            key={seat}
            style={{
              position: "absolute",
              left: cx - 200,
              top: 706 + (1 - pop) * 420 + kickAt(t) * (14 + (seat % 2) * 6),
              transform: `rotate(${sin((t / BEAT) * PI + seat) * 5}deg)`,
              transformOrigin: "50% 90%",
            }}
          >
            <Nerd id={`c${seat}`} look={LOOKS[seat]} width={400} mouth={gasp ? "o" : "grin"} spin={t * 260 + seat * 40} arms={gasp ? 0.55 : up} wave={(t / BEAT) * PI + seat * 1.1} />
          </div>
        );
      })}
      <Bubble t={t} from={trashed} to={undone} x={1180} y={640} text="oops." />
      <Bubble t={t} from={undone} to={B(9) - 0.04} x={560} y={640} text="u. phew." />
      <Caption t={t} from={B(7)} to={B(8)} y={78} size={76} text="It comes in tabs" hot={["tabs"]} />
      <Caption t={t} from={B(8)} to={B(9)} y={78} size={76} text="Mistakes wear off" hot={["wear", "off"]} />
    </>
  );
};

// ---------- 5. gone (bars 9 and 10) ----------

const WEDGES = 12;
const ART: PicName[] = ["dahlia", "spiral", "kaleidoscope", "tunnel", "waves", "lava"];
const TODO = ["1. Close Finder", "2. Never open it again", "3. Tell the others"];

const Gone: React.FC<{ t: number }> = ({ t }) => {
  const zoom = prog(t, at(T.zoom), BAR, Easing.in(Easing.cubic));
  const spin = (t - B(9)) * 16;
  const R = 1250;
  const snap = stepAt(B(9)).snap;
  return (
    <>
      <div style={{ position: "absolute", left: W / 2 - R, top: H / 2 - R, width: R * 2, height: R * 2, transform: `rotate(${spin}deg) scale(${1 + zoom * 1.4})`, opacity: 0.85 * (1 - zoom * 0.6) }}>
        {Array.from({ length: WEDGES }, (_, i) => (
          <div
            key={i}
            style={{
              position: "absolute",
              inset: 0,
              clipPath: "polygon(50% 50%, 150% 23.2%, 150% 76.8%)",
              transform: `rotate(${(i * 360) / WEDGES}deg) scaleY(${i % 2 ? -1 : 1})`,
            }}
          >
            <div
              style={{
                position: "absolute",
                left: R + 150 + sin(t * 0.9) * 60,
                top: R - 520 + cos(t * 0.7) * 120,
                width: TERM.w,
                transformOrigin: "0 0",
                transform: `rotate(${12 + sin(t * 0.6) * 10}deg)`,
              }}
            >
              <Term snap={snap} cw={CW} lh={LH} title="lsd" />
            </div>
          </div>
        ))}
      </div>
      <AbsoluteFill style={{ background: "radial-gradient(closest-side, #0b0a10 22%, #0b0a10cc 45%, transparent 85%)", opacity: 1 - zoom }} />
      {ART.map((name, i) => {
        // Pictures from the demo's own disk, flying out of the tunnel.
        const z = (((t - B(9)) * 0.5 + i / ART.length) % 1 + 1) % 1;
        const a = i * 2.4 + t * 0.5;
        const d = 120 + z * z * 1500;
        const size = 40 + z * z * 520;
        return (
          <img
            key={name}
            src={picture(name).src}
            style={{
              position: "absolute",
              left: W / 2 + cos(a) * d - size / 2,
              top: H / 2 + sin(a) * d * 0.62 - size / 2,
              width: size,
              height: size,
              objectFit: "cover",
              borderRadius: size * 0.12,
              opacity: Math.min(1, z * 5) * (1 - Math.max(0, z - 0.8) / 0.2) * 0.9,
              transform: `rotate(${a * 40}deg)`,
            }}
          />
        );
      })}
      {LOOKS.map((look, i) => {
        const a = (i / LOOKS.length) * PI * 2 + (t - B(9)) * 0.55 + zoom * 5;
        const pull = 1 - zoom;
        const size = 330 * (0.25 + 0.75 * pull);
        return (
          <div
            key={i}
            style={{
              position: "absolute",
              left: W / 2 + cos(a) * 790 * pull - size / 2,
              top: H / 2 + 20 + sin(a) * 420 * pull - size * 0.45 + kickAt(t) * 14,
              transform: `rotate(${sin((t / BEAT) * PI + i) * 9 + zoom * 360}deg)`,
              opacity: 1 - prog(t, END - 0.35, 0.3),
            }}
          >
            <Nerd id={`g${i}`} look={look} width={size} mouth={i % 2 ? "o" : "grin"} spin={t * 320 + i * 40} arms={1} wave={(t / BEAT) * PI + i} />
          </div>
        );
      })}
      <div
        style={{
          position: "absolute",
          left: W / 2 - 250,
          top: H / 2 - 175,
          transform: `scale(${0.02 + zoom * 1.25}) rotate(${(1 - zoom) * -200}deg)`,
          opacity: prog(t, at(T.zoom) + 0.2, 0.4),
          filter: `drop-shadow(0 0 60px hsl(${hueAt(t) + 100} 95% 60%))`,
        }}
      >
        <Logo height={350} />
      </div>
      <div
        style={{
          position: "absolute",
          left: W / 2 - 560,
          top: 318,
          width: 1120,
          transform: `scale(${1 + zoom * 3}) rotate(${sin(t * 2) * 1.2}deg)`,
          opacity: 1 - prog(t, at(T.zoom), 0.7),
        }}
      >
        <div style={{ marginBottom: 20, fontSize: 30, color: "var(--color-muted)" }}>
          <span style={{ color: "var(--hot)" }}>~/Desktop $</span> lsd todo.txt
        </div>
        {TODO.map((line, i) => {
          const p = prog(t, at(T.todo[i]), 0.4, BACK);
          return (
            <div
              key={line}
              style={{
                fontSize: 84,
                fontWeight: 900,
                lineHeight: 1.42,
                letterSpacing: "-0.045em",
                whiteSpace: "pre",
                textShadow: echo(84, t, 0.8),
                opacity: Math.min(1, p * 3),
                transform: `translateX(${(1 - p) * -80}px)`,
                color: i === 2 ? `hsl(${hueAt(t) + 100} 95% 76%)` : undefined,
              }}
            >
              {line}
            </div>
          );
        })}
      </div>
    </>
  );
};

// ---------- 6. the end card (bars 11 and 12) ----------

const Logo: React.FC<{ height: number }> = ({ height }) => (
  <svg viewBox="0 0 382 268" height={height} style={{ display: "block" }}>
    <defs>
      <linearGradient id="logo-sky" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0" stopColor="#FFC857" />
        <stop offset="1" stopColor="#FF6F59" />
      </linearGradient>
      <clipPath id="logo-bowl">
        <circle cx="278" cy="184" r="84" />
      </clipPath>
    </defs>
    <g clipPath="url(#logo-bowl)">
      <rect x="194" y="100" width="168" height="168" fill="url(#logo-sky)" />
      <circle cx="288.1" cy="157.1" r="21.8" fill="#FFF3C4" />
      <polygon points="185.6,276.4 254.5,187.4 294.8,224.3 328.4,200.8 370.4,237.8 370.4,276.4" fill="#5B7CFA" />
      <polygon points="185.6,276.4 241,217.6 304.9,276.4" fill="#3B4FD8" />
    </g>
    <g fill="none" stroke="#F4F3EF" strokeWidth="40" strokeLinecap="round">
      <line x1="20" y1="20" x2="20" y2="248" />
      <path d="M160 138 C 152 126, 138 120, 120 120 C 98 120, 84 132, 84 151 C 84 193, 162 173, 162 214 C 162 235, 144 248, 120 248 C 100 248, 84 240, 76 228" />
      <line x1="362" y1="20" x2="362" y2="248" />
    </g>
  </svg>
);

const HEADLINE = ["Get", "Your", "LSD", "Today"];

const EndCard: React.FC<{ t: number }> = ({ t }) => {
  const o = T.outro;
  const hue = hueAt(t);
  const rise = (from: number): React.CSSProperties => {
    const p = prog(t, from, 0.5);
    return { opacity: p, transform: `translateY(${(1 - p) * 26}px)` };
  };
  const size = 168;
  return (
    <>
      <div style={{ position: "absolute", left: 170, top: 96, ...rise(END) }}>
        <Logo height={76} />
      </div>
      <div style={{ position: "absolute", left: 164, top: 236, display: "flex", gap: "0.42em", fontSize: size, fontWeight: 900, lineHeight: 1, letterSpacing: "-0.045em", textShadow: echo(size, t) }}>
        {HEADLINE.map((word, i) => {
          const p = prog(t, at(T.headline[i]), 0.42, BACK);
          return (
            <span key={word} style={{ display: "inline-block", opacity: Math.min(1, p * 3), transform: `translateY(${(1 - p) * 90}px) rotate(${(1 - p) * -7}deg)`, color: word === "LSD" ? `hsl(${hue + 100} 95% 74%)` : undefined }}>
              {word}
            </span>
          );
        })}
      </div>
      <div style={{ position: "absolute", left: 170, top: 492, fontSize: 40, lineHeight: 1.5, ...rise(at(o.sub)) }}>
        <span style={{ color: `hsl(${hue + 100} 95% 74%)` }}>ls</span> + display. A Finder window in your terminal.
      </div>
      <div
        style={{
          position: "absolute",
          left: 170,
          top: 600,
          padding: "22px 28px",
          border: "1px solid #3a3550",
          borderRadius: 14,
          background: "#07060b",
          fontSize: 28,
          whiteSpace: "pre",
          ...rise(at(o.install)),
        }}
      >
        <span style={{ color: "var(--color-muted)" }}>$ </span>
        {T.install}
      </div>
      <div style={{ position: "absolute", left: 170, top: 734, fontSize: 40, fontWeight: 700, ...rise(at(o.free)) }}>
        The first one is free. <span style={{ color: "var(--color-muted)", fontWeight: 400 }}>So are the rest.</span>
      </div>
      {[3, 0, 5].map((look, i) => {
        const pop = prog(t, END + 0.25 + i * 0.14, 0.45, BACK);
        return (
          <div
            key={look}
            style={{
              position: "absolute",
              left: 1080 + i * 250,
              top: 760 + (1 - pop) * 420 + kickAt(t) * 12 + sin(t * 2 + i) * 4,
              transform: `rotate(${sin((t / BEAT) * PI * 0.5 + i) * 4}deg)`,
              transformOrigin: "50% 90%",
            }}
          >
            <Nerd id={`e${look}`} look={LOOKS[look]} width={340} spin={t * 200 + i * 60} arms={i === 1 ? pop : 0} wave={(t / BEAT) * PI * 0.5} />
          </div>
        );
      })}
    </>
  );
};

// ---------- the cut ----------

export const LsdTrip: React.FC = () => {
  const t = useCurrentFrame() / T.fps;
  // Sober is gray. The color comes back over the first beats of the drop.
  const gray = 1 - prog(t, DROP - 0.05, 1.0, EIO);
  const vars = { "--hue": hueAt(t), "--trip": tripAt(t) } as React.CSSProperties;
  // The rings sit where the site puts them on the end card: up and to the right.
  const [cx, cy] = t >= END ? [1480, 330] : [W / 2, H / 2];
  const bump = 1 + kickAt(t) * 0.012;
  return (
    <AbsoluteFill className="lsdv" style={{ ...vars, background: "#0b0a10", overflow: "hidden" }}>
      <AbsoluteFill style={{ filter: gray > 0.004 ? `grayscale(${gray})` : undefined }}>
        <AbsoluteFill style={{ transform: `scale(${bump})` }}>
          <Backdrop t={t} cx={cx} cy={cy} reach={t >= END ? 760 : undefined} />
        </AbsoluteFill>
        {t < B(5) && <ComeUp t={t} />}
        {t >= B(5) && t < B(6) && <Glasses t={t} />}
        {t >= B(6) && t < B(7) && <Table t={t} />}
        {t >= B(7) && t < B(9) && <Crowd t={t} />}
        {t >= B(9) && t < END && <Gone t={t} />}
        {t >= END && <EndCard t={t} />}
      </AbsoluteFill>
      <Tab t={t} />
      {t < DROP && <Caption t={t} from={at(T.sober.tab)} to={DROP} x={SHELL.x + 567} y={900} size={84} text="ls + d" hot={["d"]} color="#ff3d9a" />}
    </AbsoluteFill>
  );
};
