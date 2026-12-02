// node stills.mjs 30 110 200 ...  -> out/stills/fNNNN.png (half size) and out/contact.png
import { bundle } from "@remotion/bundler";
import { renderStill, selectComposition } from "@remotion/renderer";
import { execSync } from "node:child_process";
import path from "node:path";

const frames = process.argv.slice(2).map(Number);
const serveUrl = await bundle({ entryPoint: path.resolve("src/index.ts") });
const composition = await selectComposition({ serveUrl, id: "LsdTrip" });
execSync("mkdir -p out/stills && rm -f out/stills/*.png");
for (const f of frames) {
  await renderStill({ composition, serveUrl, frame: f, output: `out/stills/f${String(f).padStart(4, "0")}.png`, scale: Number(process.env.SCALE ?? 0.5) });
}
const rows = Math.ceil(frames.length / 3);
execSync(
  `ffmpeg -v error -y -pattern_type glob -i 'out/stills/f*.png' -filter_complex "scale=640:-1,tile=3x${rows}:padding=4:color=gray" -frames:v 1 out/contact.png`,
);
console.log("out/contact.png");
