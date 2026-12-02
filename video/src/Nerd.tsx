import React from "react";

// The cast. Each nerd is drawn here from a handful of shapes, in the site's
// colors. Sober they are gray (the video does that), tripping they are not.

export interface Look {
  skin: string;
  hair: string;
  top: string;
  cut: "spikes" | "bowl" | "curls" | "bun" | "beanie" | "bald";
  frame: "round" | "square";
  extra?: "phones" | "beard" | "stache" | "freckles";
}

export const LOOKS: Look[] = [
  { skin: "#ffd166", hair: "#8f5bff", top: "#ff3d9a", cut: "spikes", frame: "round" },
  { skin: "#7ee8fa", hair: "#ff8a1f", top: "#8f5bff", cut: "curls", frame: "square", extra: "phones" },
  { skin: "#ff9ecb", hair: "#3b4fd8", top: "#7dff6a", cut: "bowl", frame: "round", extra: "freckles" },
  { skin: "#b8ff9f", hair: "#ff3d9a", top: "#35e0ff", cut: "bun", frame: "round" },
  { skin: "#c9b6ff", hair: "#ffe14a", top: "#ff8a1f", cut: "bald", frame: "square", extra: "beard" },
  { skin: "#ffb38a", hair: "#35e0ff", top: "#5b7cfa", cut: "beanie", frame: "round", extra: "stache" },
];

const INK = "#17131f";
const shade = (c: string, by = 22): string => `color-mix(in srgb, ${c} ${100 - by}%, #2a1030)`;

/// The drawing is 480 by 430, with the middle of the face at (150, 150).
export const NERD = { w: 480, h: 430, x: -90, y: -70, eyes: [114, 186], eyeY: 150, lens: 33 };

// One arm of the spiral that replaces a pupil.
const SPIRAL = (() => {
  let d = "";
  for (let i = 0; i <= 90; i++) {
    const a = (i / 90) * Math.PI * 5;
    const r = (i / 90) * 34;
    d += `${i ? "L" : "M"}${(Math.cos(a) * r).toFixed(1)} ${(Math.sin(a) * r).toFixed(1)}`;
  }
  return d;
})();

const Hair: React.FC<{ look: Look; lift: number }> = ({ look, lift }) => {
  const c = look.hair;
  switch (look.cut) {
    case "spikes":
      return (
        <g transform={`translate(0 118) scale(1 ${1 + lift * 0.3}) translate(0 -118)`}>
          <path d="M66 122 L56 62 L88 88 L98 36 L124 78 L148 22 L170 76 L196 34 L208 86 L242 58 L234 122 Q150 66 66 122 Z" fill={c} />
        </g>
      );
    case "bowl":
      return <path d="M62 136 Q54 44 150 42 Q246 44 238 136 Q150 96 62 136 Z" fill={c} />;
    case "curls":
      return (
        <g fill={c}>
          {Array.from({ length: 9 }, (_, i) => {
            const a = Math.PI + (i / 8) * Math.PI;
            return <circle key={i} cx={150 + Math.cos(a) * 82} cy={128 + Math.sin(a) * (76 + lift * 10)} r={27} />;
          })}
          {Array.from({ length: 5 }, (_, i) => (
            <circle key={`f${i}`} cx={98 + i * 26} cy={78 - (i === 2 ? 4 : 0)} r={20} />
          ))}
        </g>
      );
    case "bun":
      return (
        <g fill={c}>
          <circle cx={150} cy={32 - lift * 8} r={27} />
          <path d="M64 130 Q58 48 150 46 Q242 48 236 130 Q196 92 150 104 Q104 92 64 130 Z" />
        </g>
      );
    case "beanie":
      return (
        <g>
          <circle cx={150} cy={32 - lift * 8} r={15} fill="#f4f3ef" />
          <path d="M62 112 Q60 40 150 40 Q240 40 238 112 Z" fill={c} />
          <rect x={56} y={98} width={188} height={26} rx={11} fill={shade(c, 30)} />
        </g>
      );
    case "bald":
      return <path d="M104 78 Q124 62 150 62" stroke="#fff" strokeWidth={6} strokeLinecap="round" fill="none" opacity={0.45} />;
  }
};

const Eye: React.FC<{ id: string; look: Look; cx: number; trip: number; brow: number; spin: number; gaze: number }> = ({
  id,
  look,
  cx,
  trip,
  brow,
  spin,
  gaze,
}) => {
  const cy = NERD.eyeY;
  const r = NERD.lens;
  // Sober: a small pupil under a heavy lid. Then it dilates, then it spins.
  const pupil = 6 + 22 * Math.min(1, trip * 2.2);
  const spiral = Math.max(0, Math.min(1, (trip - 0.35) * 3));
  const lid = (1 - brow) * (1 - Math.min(1, trip * 3)) * 0.55;
  const shape =
    look.frame === "round" ? (
      <circle cx={cx} cy={cy} r={r} />
    ) : (
      <rect x={cx - r} y={cy - r + 4} width={r * 2} height={r * 2 - 8} rx={11} />
    );
  return (
    <g>
      <clipPath id={id}>{shape}</clipPath>
      <g clipPath={`url(#${id})`}>
        <rect x={cx - r} y={cy - r} width={r * 2} height={r * 2} fill="#eef0f4" />
        <circle cx={cx + gaze * 9} cy={cy + 3} r={pupil} fill={INK} />
        <circle cx={cx + gaze * 9 - pupil * 0.3} cy={cy + 3 - pupil * 0.3} r={pupil * 0.22} fill="#fff" opacity={0.9} />
        {spiral > 0 && (
          <g opacity={spiral}>
            <rect x={cx - r} y={cy - r} width={r * 2} height={r * 2} fill="#130b26" />
            <g transform={`translate(${cx} ${cy}) rotate(${spin})`} fill="none" strokeWidth={6.5} strokeLinecap="round">
              <path d={SPIRAL} stroke="#ff3d9a" />
              <path d={SPIRAL} stroke="#35e0ff" transform="rotate(120)" />
              <path d={SPIRAL} stroke="#ffe14a" transform="rotate(240)" />
            </g>
          </g>
        )}
        {lid > 0.01 && <rect x={cx - r} y={cy - r} width={r * 2} height={r * 2 * lid} fill={shade(look.skin, 12)} />}
        <path d={`M${cx - r * 0.62} ${cy - r * 0.2} Q${cx - r * 0.5} ${cy - r * 0.62} ${cx - r * 0.1} ${cy - r * 0.7}`} stroke="#fff" strokeWidth={4} strokeLinecap="round" fill="none" opacity={0.55} />
      </g>
      <g fill="none" stroke={INK} strokeWidth={9}>
        {shape}
      </g>
    </g>
  );
};

export type Mouth = "flat" | "o" | "grin";

export const Nerd: React.FC<{
  id: string;
  look: Look;
  /// 0 sober, 1 gone: pupils, spirals and hair follow it.
  trip?: number;
  /// 0 heavy lids and flat brows, 1 brows up.
  brow?: number;
  mouth?: Mouth;
  /// 0 arms down (not drawn), 1 arms in the air.
  arms?: number;
  /// Radians: where the raised arms are in their wave.
  wave?: number;
  /// Degrees the spirals have turned.
  spin?: number;
  /// -1 looking left, 1 looking right.
  gaze?: number;
  width: number;
  style?: React.CSSProperties;
}> = ({ id, look, trip = 1, brow = 1, mouth = "grin", arms = 0, wave = 0, spin = 0, gaze = 0, width, style }) => {
  const [lx, rx] = NERD.eyes;
  const browY = 104 - brow * 13;
  const arm = (side: -1 | 1) => {
    const sx = 150 + side * 96;
    const a = (side === -1 ? Math.PI * 0.68 : Math.PI * 0.32) + Math.sin(wave + (side === 1 ? 1.3 : 0)) * 0.26;
    const len = 210 * arms;
    const hx = sx + Math.cos(a) * len;
    const hy = 300 - Math.sin(a) * len;
    return (
      <g key={side}>
        <line x1={sx} y1={300} x2={hx} y2={hy} stroke={shade(look.top, 14)} strokeWidth={46} strokeLinecap="round" />
        <circle cx={hx} cy={hy} r={25} fill={look.skin} />
      </g>
    );
  };
  return (
    <svg viewBox={`${NERD.x} ${NERD.y} ${NERD.w} ${NERD.h}`} width={width} height={(width * NERD.h) / NERD.w} style={{ display: "block", overflow: "visible", ...style }}>
      {arms > 0.02 && [arm(-1), arm(1)]}
      <path d="M8 362 C 8 296, 58 264, 112 258 L 188 258 C 242 264, 292 296, 292 362 Z" fill={look.top} />
      <rect x={124} y={214} width={52} height={54} rx={10} fill={shade(look.skin)} />
      <path d="M112 258 Q150 296 188 258" fill="none" stroke={shade(look.top, 30)} strokeWidth={12} strokeLinecap="round" />
      <g stroke="#f4f3ef" strokeWidth={5} strokeLinecap="round">
        <line x1={132} y1={284} x2={130} y2={326} />
        <line x1={168} y1={284} x2={170} y2={326} />
      </g>
      <circle cx={70} cy={158} r={17} fill={shade(look.skin, 10)} />
      <circle cx={230} cy={158} r={17} fill={shade(look.skin, 10)} />
      {look.cut === "curls" && <Hair look={look} lift={trip} />}
      <ellipse cx={150} cy={150} rx={80} ry={92} fill={look.skin} />
      {look.cut !== "curls" && <Hair look={look} lift={trip} />}
      {look.cut === "curls" && (
        <g fill={look.hair}>
          {Array.from({ length: 5 }, (_, i) => (
            <circle key={i} cx={98 + i * 26} cy={76} r={19} />
          ))}
        </g>
      )}
      {look.extra === "phones" && (
        <g>
          <path d="M60 150 Q56 22 150 22 Q244 22 240 150" fill="none" stroke={INK} strokeWidth={13} strokeLinecap="round" />
          <rect x={42} y={126} width={34} height={64} rx={14} fill="#ff3d9a" stroke={INK} strokeWidth={6} />
          <rect x={224} y={126} width={34} height={64} rx={14} fill="#ff3d9a" stroke={INK} strokeWidth={6} />
        </g>
      )}
      {look.extra === "beard" && <path d="M72 168 Q72 256 150 258 Q228 256 228 168 Q216 196 190 192 Q150 176 110 192 Q84 196 72 168 Z" fill={look.hair} />}
      {look.extra === "freckles" && (
        <g fill={shade(look.skin, 34)}>
          {[84, 96, 90, 204, 216, 210].map((x, i) => (
            <circle key={i} cx={x} cy={192 + (i % 3 === 2 ? 10 : 0)} r={3.2} />
          ))}
        </g>
      )}
      <g stroke={INK} strokeWidth={9} strokeLinecap="round">
        <line x1={lx - 24} y1={browY + (1 - brow) * 2} x2={lx + 20} y2={browY - brow * 5} />
        <line x1={rx - 20} y1={browY - brow * 5} x2={rx + 24} y2={browY + (1 - brow) * 2} />
        <line x1={lx + NERD.lens} y1={148} x2={rx - NERD.lens} y2={148} />
        <line x1={lx - NERD.lens} y1={146} x2={70} y2={150} />
        <line x1={rx + NERD.lens} y1={146} x2={230} y2={150} />
      </g>
      <Eye id={`${id}-l`} look={look} cx={lx} trip={trip} brow={brow} spin={spin} gaze={gaze} />
      <Eye id={`${id}-r`} look={look} cx={rx} trip={trip} brow={brow} spin={-spin} gaze={gaze} />
      <path d="M150 166 q-9 20 3 24" fill="none" stroke={shade(look.skin, 34)} strokeWidth={5} strokeLinecap="round" />
      {mouth === "flat" && <path d="M130 216 h40" stroke={INK} strokeWidth={6} strokeLinecap="round" />}
      {mouth === "o" && <ellipse cx={150} cy={220} rx={13} ry={17} fill="#2a1030" stroke={INK} strokeWidth={4} />}
      {mouth === "grin" && (
        <g>
          <clipPath id={`${id}-m`}>
            <path d="M112 204 Q150 262 188 204 Z" />
          </clipPath>
          <g clipPath={`url(#${id}-m)`}>
            <rect x={108} y={200} width={84} height={50} fill="#2a1030" />
            <rect x={108} y={200} width={84} height={15} fill="#fff" />
            <g stroke="#9a94ab" strokeWidth={2}>
              {[126, 138, 150, 162, 174].map((x) => (
                <line key={x} x1={x} y1={200} x2={x} y2={215} />
              ))}
              <line x1={108} y1={208} x2={192} y2={208} stroke="#35e0ff" strokeWidth={2.5} />
            </g>
            <ellipse cx={150} cy={240} rx={18} ry={10} fill="#ff6f9f" />
          </g>
          <path d="M112 204 Q150 262 188 204 Z" fill="none" stroke={INK} strokeWidth={5} strokeLinejoin="round" />
        </g>
      )}
      {look.extra === "stache" && <path d="M118 204 Q134 186 150 198 Q166 186 182 204 Q164 200 150 206 Q136 200 118 204 Z" fill={look.hair} />}
    </svg>
  );
};
