// Every picture in the demo is drawn here, as SVG. Nothing is borrowed.

export interface Pic {
  src: string;
  w: number;
  h: number;
}

/// A small repeatable random source, so the art is the same on every load.
function seeded(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const n = (v: number): string => v.toFixed(1);

function pic(w: number, h: number, body: string): Pic {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${w} ${h}" width="${w}" height="${h}">${body}</svg>`;
  return { src: `data:image/svg+xml,${encodeURIComponent(svg)}`, w, h };
}

const HOT = ["#ff3d9a", "#ff8a1f", "#ffe14a", "#7dff6a", "#35e0ff", "#8f5bff"];

function dahlia(): Pic {
  let body = `<rect width="400" height="400" fill="#1b0b2e"/>`;
  const rings = [
    { r: 180, count: 22, rx: 30, ry: 62, fill: "#8f5bff" },
    { r: 142, count: 20, rx: 27, ry: 56, fill: "#ff3d9a" },
    { r: 106, count: 16, rx: 24, ry: 48, fill: "#ff8a1f" },
    { r: 70, count: 12, rx: 20, ry: 38, fill: "#ffe14a" },
    { r: 38, count: 9, rx: 13, ry: 24, fill: "#fff3c4" },
  ];
  rings.forEach((ring, k) => {
    for (let i = 0; i < ring.count; i++) {
      const a = (360 / ring.count) * i + k * 9;
      body += `<ellipse cx="200" cy="${200 - ring.r + ring.ry}" rx="${ring.rx}" ry="${ring.ry}" fill="${ring.fill}" stroke="#1b0b2e" stroke-width="3" transform="rotate(${n(a)} 200 200)"/>`;
    }
  });
  body += `<circle cx="200" cy="200" r="16" fill="#ff3d9a"/>`;
  return pic(400, 400, body);
}

function poppy(): Pic {
  let body = `<rect width="480" height="320" fill="#0f6e6e"/>`;
  const rand = seeded(7);
  for (let i = 0; i < 26; i++) {
    const x = rand() * 480;
    body += `<path d="M${n(x)} 320 q ${n(rand() * 30 - 15)} -${n(60 + rand() * 90)} ${n(rand() * 40 - 20)} -${n(120 + rand() * 120)}" stroke="#0a4f52" stroke-width="5" fill="none"/>`;
  }
  const flower = (cx: number, cy: number, r: number) => {
    let out = "";
    for (let i = 0; i < 6; i++) {
      const a = (Math.PI * 2 * i) / 6;
      out += `<circle cx="${n(cx + Math.cos(a) * r * 0.55)}" cy="${n(cy + Math.sin(a) * r * 0.55)}" r="${n(r * 0.62)}" fill="${i % 2 ? "#ff5a36" : "#ff2f4f"}"/>`;
    }
    return `${out}<circle cx="${cx}" cy="${cy}" r="${n(r * 0.3)}" fill="#1b0b2e"/><circle cx="${cx}" cy="${cy}" r="${n(r * 0.12)}" fill="#ffe14a"/>`;
  };
  body += flower(250, 150, 96) + flower(96, 232, 50) + flower(408, 250, 40);
  return pic(480, 320, body);
}

function sunrise(): Pic {
  const bands = ["#3b1f6e", "#7a2a8f", "#c9357f", "#ff5a5f", "#ff8a1f", "#ffc857"];
  let body = "";
  bands.forEach((c, i) => {
    body += `<rect y="${i * 36}" width="480" height="37" fill="${c}"/>`;
  });
  body += `<circle cx="240" cy="210" r="86" fill="#fff3c4"/>`;
  for (let i = 0; i < 5; i++) {
    body += `<rect x="140" y="${n(176 + i * 15)}" width="200" height="${n(3 + i * 1.6)}" fill="${bands[5 - i]}"/>`;
  }
  body += `<polygon points="0,320 0,236 96,176 168,226 250,168 340,232 404,196 480,244 480,320" fill="#5b7cfa"/>`;
  body += `<polygon points="0,320 0,274 120,218 232,290 330,246 480,300 480,320" fill="#3b4fd8"/>`;
  return pic(480, 320, body);
}

function tunnel(): Pic {
  let body = `<rect width="400" height="400" fill="#0b0a10"/>`;
  for (let i = 0; i < 14; i++) {
    const s = 400 - i * 28;
    body += `<rect x="${n(200 - s / 2)}" y="${n(200 - s / 2)}" width="${s}" height="${s}" rx="${n(s * 0.22)}" fill="${HOT[i % HOT.length]}" transform="rotate(${i * 7} 200 200)"/>`;
  }
  return pic(400, 400, body);
}

function waves(): Pic {
  let body = `<rect width="480" height="300" fill="#0b0a10"/>`;
  const colors = [...HOT, ...HOT];
  colors.forEach((c, i) => {
    const y = i * 26 - 8;
    let d = `M-10 ${y}`;
    for (let x = 0; x <= 480; x += 60) {
      const up = (x / 60 + i) % 2 === 0 ? -18 : 18;
      d += ` q 30 ${up} 60 0`;
    }
    body += `<path d="${d} V 320 H -10 Z" fill="${c}"/>`;
  });
  return pic(480, 300, body);
}

function spiral(): Pic {
  let body = `<rect width="400" height="400" fill="#120826"/>`;
  for (let k = 0; k < 6; k++) {
    let d = "";
    for (let t = 0; t < 520; t += 6) {
      const a = (t / 180) * Math.PI + (k * Math.PI) / 3;
      const r = t * 0.36;
      d += `${t === 0 ? "M" : "L"}${n(200 + Math.cos(a) * r)} ${n(200 + Math.sin(a) * r)} `;
    }
    body += `<path d="${d}" stroke="${HOT[k]}" stroke-width="15" stroke-linecap="round" fill="none"/>`;
  }
  body += `<circle cx="200" cy="200" r="13" fill="#fff3c4"/>`;
  return pic(400, 400, body);
}

function lava(): Pic {
  let body = `<rect width="300" height="450" fill="#2a0845"/>`;
  const rand = seeded(42);
  for (let i = 0; i < 16; i++) {
    const r = 26 + rand() * 62;
    body += `<circle cx="${n(rand() * 300)}" cy="${n(rand() * 450)}" r="${n(r)}" fill="${HOT[i % 3]}" opacity="0.86"/>`;
  }
  for (let i = 0; i < 9; i++) {
    body += `<circle cx="${n(rand() * 300)}" cy="${n(rand() * 450)}" r="${n(8 + rand() * 20)}" fill="#ffe14a"/>`;
  }
  return pic(300, 450, body);
}

function moon(): Pic {
  let body = `<rect width="480" height="320" fill="#0d1033"/>`;
  const rand = seeded(11);
  for (let i = 0; i < 70; i++) {
    body += `<circle cx="${n(rand() * 480)}" cy="${n(rand() * 220)}" r="${n(0.6 + rand() * 1.6)}" fill="#fff3c4"/>`;
  }
  body += `<circle cx="350" cy="92" r="52" fill="#fff3c4"/><circle cx="330" cy="80" r="52" fill="#0d1033"/>`;
  body += `<path d="M0 250 q 120 -70 240 -10 t 240 -20 V 320 H 0 Z" fill="#3b2a8f"/>`;
  body += `<path d="M0 286 q 140 -50 280 -6 t 200 -14 V 320 H 0 Z" fill="#8f5bff"/>`;
  return pic(480, 320, body);
}

function kaleidoscope(): Pic {
  let body = `<rect width="400" height="400" fill="#0b0a10"/>`;
  for (let ring = 4; ring >= 1; ring--) {
    for (let i = 0; i < 12; i++) {
      const a0 = (Math.PI * 2 * i) / 12;
      const a1 = (Math.PI * 2 * (i + 1)) / 12;
      const r = ring * 48;
      const mid = (a0 + a1) / 2;
      const tip = r + 20;
      body += `<polygon points="200,200 ${n(200 + Math.cos(a0) * r)},${n(200 + Math.sin(a0) * r)} ${n(200 + Math.cos(mid) * tip)},${n(200 + Math.sin(mid) * tip)} ${n(200 + Math.cos(a1) * r)},${n(200 + Math.sin(a1) * r)}" fill="${HOT[(i + ring) % HOT.length]}" stroke="#0b0a10" stroke-width="2"/>`;
    }
  }
  return pic(400, 400, body);
}

function checker(): Pic {
  let body = `<rect width="480" height="320" fill="#ff3d9a"/><rect width="480" height="150" fill="#120826"/>`;
  body += `<circle cx="240" cy="150" r="70" fill="#ffe14a"/>`;
  for (let row = 0; row < 9; row++) {
    const y0 = 150 + (row * row * 170) / 81;
    const y1 = 150 + ((row + 1) * (row + 1) * 170) / 81;
    for (let col = -8; col < 8; col++) {
      if ((row + col) % 2 === 0) continue;
      const spread = (y: number, c: number) => 240 + c * (18 + (y - 150) * 0.55);
      body += `<polygon points="${n(spread(y0, col))},${n(y0)} ${n(spread(y0, col + 1))},${n(y0)} ${n(spread(y1, col + 1))},${n(y1)} ${n(spread(y1, col))},${n(y1)}" fill="#120826"/>`;
    }
  }
  return pic(480, 320, body);
}

function screenshot(): Pic {
  let body = `<rect width="480" height="300" rx="14" fill="#16141f"/><rect width="480" height="30" rx="14" fill="#262335"/>`;
  ["#ff5f57", "#febc2e", "#28c840"].forEach((c, i) => {
    body += `<circle cx="${20 + i * 20}" cy="15" r="6" fill="${c}"/>`;
  });
  const rand = seeded(3);
  for (let i = 0; i < 11; i++) {
    body += `<rect x="20" y="${48 + i * 22}" width="${n(60 + rand() * 300)}" height="9" rx="3" fill="${i === 3 ? "#8f5bff" : "#4a4660"}"/>`;
  }
  return pic(480, 300, body);
}

function oldLogo(): Pic {
  return pic(
    300,
    300,
    `<rect width="300" height="300" fill="#f4f3ef"/><circle cx="150" cy="150" r="96" fill="#ff6f59"/><circle cx="150" cy="150" r="56" fill="#ffc857"/><circle cx="150" cy="150" r="20" fill="#3b4fd8"/>`,
  );
}

export type PicName =
  | "dahlia"
  | "poppy"
  | "sunrise"
  | "tunnel"
  | "waves"
  | "spiral"
  | "lava"
  | "moon"
  | "kaleidoscope"
  | "checker"
  | "screenshot"
  | "old-logo";

const MAKERS: Record<PicName, () => Pic> = {
  dahlia,
  poppy,
  sunrise,
  tunnel,
  waves,
  spiral,
  lava,
  moon,
  kaleidoscope,
  checker,
  screenshot,
  "old-logo": oldLogo,
};

const made = new Map<string, Pic>();

function once(key: string, make: () => Pic): Pic {
  let p = made.get(key);
  if (!p) {
    p = make();
    made.set(key, p);
  }
  return p;
}

export const picture = (name: PicName): Pic => once(`pic:${name}`, MAKERS[name]);

// File icons: a folder, and a sheet of paper that hints at what is on it.

export type IconName = "folder" | "text" | "code" | "markdown" | "table" | "database" | "archive" | "secret" | "web";

function page(inner: string): string {
  return `<path d="M22 6 h40 l22 22 v62 a4 4 0 0 1 -4 4 h-58 a4 4 0 0 1 -4 -4 v-80 a4 4 0 0 1 4 -4 z" fill="#f4f3ef"/><path d="M62 6 l22 22 h-18 a4 4 0 0 1 -4 -4 z" fill="#c9c6d6"/>${inner}`;
}

const lines = (colors: string[], widths: number[], top = 38): string =>
  widths
    .map((w, i) => `<rect x="28" y="${top + i * 9}" width="${w}" height="4.5" rx="2" fill="${colors[i % colors.length]}"/>`)
    .join("");

const ICONS: Record<IconName, string> = {
  folder: `<path d="M8 24 a6 6 0 0 1 6 -6 h22 l9 9 h41 a6 6 0 0 1 6 6 v6 h-84 z" fill="#3b4fd8"/><rect x="8" y="33" width="84" height="53" rx="6" fill="#5b7cfa"/><rect x="8" y="33" width="84" height="9" rx="4" fill="#7b97ff"/>`,
  text: page(lines(["#8a8799"], [44, 50, 38, 48, 30, 42])),
  code: page(lines(["#8f5bff", "#ff3d9a", "#2aa876", "#ff8a1f"], [30, 46, 38, 50, 26, 40])),
  markdown: page(`<rect x="28" y="36" width="36" height="7" rx="2" fill="#1b0b2e"/>${lines(["#8a8799"], [48, 42, 50, 34], 50)}`),
  table: page(`<g stroke="#2aa876" stroke-width="2.5" fill="none"><rect x="28" y="38" width="46" height="42" rx="2"/><path d="M28 52 h46 M28 66 h46 M43 38 v42 M59 38 v42"/></g><rect x="28" y="38" width="46" height="14" fill="#2aa876" opacity="0.35"/>`),
  database: `<path d="M18 22 v56 c0 9 14 16 32 16 s32 -7 32 -16 v-56 z" fill="#8f5bff"/><ellipse cx="50" cy="22" rx="32" ry="14" fill="#b79bff"/><path d="M18 41 c0 9 14 16 32 16 s32 -7 32 -16 M18 60 c0 9 14 16 32 16 s32 -7 32 -16" stroke="#5a2fd6" stroke-width="3" fill="none"/>`,
  archive: `<rect x="14" y="26" width="72" height="62" rx="6" fill="#d9a65b"/><rect x="14" y="18" width="72" height="18" rx="5" fill="#b9853c"/><g fill="#5a3d12"><rect x="46" y="18" width="8" height="8"/><rect x="46" y="34" width="8" height="8"/><rect x="46" y="50" width="8" height="8"/></g><rect x="44" y="62" width="12" height="16" rx="3" fill="#f4f3ef" stroke="#5a3d12" stroke-width="2.5"/>`,
  secret: page(`<rect x="34" y="54" width="34" height="26" rx="4" fill="#ff8a1f"/><path d="M41 54 v-8 a10 10 0 0 1 20 0 v8" stroke="#ff8a1f" stroke-width="5" fill="none"/><circle cx="51" cy="66" r="4" fill="#1b0b2e"/>`),
  web: page(`<circle cx="51" cy="60" r="20" fill="none" stroke="#35a0ff" stroke-width="3"/><path d="M31 60 h40 M51 40 c-12 12 -12 28 0 40 M51 40 c12 12 12 28 0 40" stroke="#35a0ff" stroke-width="3" fill="none"/>`),
};

export const icon = (name: IconName): Pic => once(`icon:${name}`, () => pic(100, 100, ICONS[name]));
