#!/usr/bin/env node
// Frame strips of the firework renderer, one PNG per shape plus one for the
// knobs (size, spread, rotation, gravity, colour, delay), written to
// docs/design/commander/2026-12-07-firework-shows/. Every frame is drawn by the
// real src/firework-paint.ts at a chosen moment of a show, in a headless
// Chromium, so a strip is the renderer's own output and reruns identically:
//   node scripts/firework-strips.mjs [outDir]
import { build } from "esbuild";
import { chromium } from "@playwright/test";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const root = fileURLToPath(new URL("..", import.meta.url));
const out = process.argv[2] ?? join(root, "../docs/design/commander/2026-12-07-firework-shows");
const table = JSON.parse(readFileSync(join(root, "firework-show.json"), "utf8"));
const LAUNCH = table.timing.launch_ms;

const bundle = await build({
  stdin: { contents: 'export * from "./src/firework-paint"; export * from "./src/firework-pattern";', resolveDir: root, loader: "ts" },
  bundle: true, format: "iife", globalName: "fw", write: false,
});

// The default colourway's own values (hub-web/DESIGN.md), so roles resolve as they do on the page.
const TOKENS = {
  light: { "--bg-root": "#e5e9ef", "--color-action": "#2450b8", "--color-verdict": "#2149a8", "--state-ok": "#256f37", "--light-you": "#d6e0f7" },
  dark: { "--bg-root": "#161a20", "--color-action": "#8fb0ff", "--color-verdict": "#8fb0ff", "--state-ok": "#7ccb86", "--dark-you": "#233457" },
};

const shape = (name, extra = {}) => {
  const defaults = table.shapes[name];
  return {
    shape: name, x: 0.5, y: 0.45, delay: 0, size: 1, sparks: defaults.sparks ?? 24, spread: 360, rotation: 0,
    gravity: defaults.gravity, trail: defaults.trail, fade: defaults.fade, colours: defaults.colours, ...extra,
  };
};
const custom = [[0, 1], [72, 1], [144, 1], [216, 1], [288, 1], [36, 0.5], [108, 0.5], [180, 0.5], [252, 0.5], [324, 0.5], [0, 0.2], [90, 0.2], [180, 0.2], [270, 0.2]];
const one = name => ({ shells: [name === "custom" ? shape(name, { sparks: custom.length, custom }) : shape(name)] });

// Each shape at five moments of its own life, in both schemes.
const strips = Object.keys(table.shapes).map(name => {
  const show = one(name);
  const fade = show.shells[0].fade;
  return { file: `${name}.png`, title: `${name}: ${table.shapes[name].about}`, cell: [340, 280], columns: 5,
    rows: ["light", "dark"].map(scheme => ({ scheme, frames: [0.06, 0.2, 0.4, 0.6, 0.8].map(share => ({ show, ms: LAUNCH + share * fade })) })) };
});

// Each knob: the shape as it is, then with the knob turned, at one moment.
const AGE = LAUNCH + 650;
const pair = (name, base, turned, ms = AGE) => ({
  label: name, frames: [{ show: { shells: [base] }, ms }, { show: { shells: [turned] }, ms }],
});
const knobs = {
  file: "knobs.png", title: "knobs, left as the shape is, right with the knob turned (dark page)", cell: [420, 320], columns: 2,
  rows: [
    { scheme: "dark", ...pair("size 1 -> 1.4", shape("peony", { sparks: 80 }), shape("peony", { sparks: 80, size: 1.4 })) },
    { scheme: "dark", ...pair("spread 360 -> 120", shape("willow", { y: 0.62 }), shape("willow", { y: 0.62, spread: 120 }), LAUNCH + 450) },
    { scheme: "dark", ...pair("rotation 0 -> 36", shape("star"), shape("star", { rotation: 36 })) },
    { scheme: "dark", ...pair("gravity 0 -> 2.5", shape("peony", { gravity: 0, fade: 2400 }), shape("peony", { gravity: 2.5, fade: 2400 }), LAUNCH + 1000) },
    { scheme: "dark", ...pair("colours action,link -> #f14b78,#12aeb6", shape("ring", { sparks: 56 }), shape("ring", { sparks: 56, colours: ["#f14b78", "#12aeb6"] })) },
    { scheme: "dark", ...pair("delay 0 -> 900 ms, the same moment: the second is still in the air", shape("heart"), shape("heart", { delay: 900 }), LAUNCH + 550) },
  ],
};

const browser = await chromium.launch({ headless: true });
const page = await browser.newPage();
await page.setContent('<!doctype html><meta charset="utf-8"><body style="margin:0">');
await page.addScriptTag({ content: bundle.outputFiles[0].text });
mkdirSync(out, { recursive: true });

for (const sheet of [...strips, knobs]) {
  const png = await page.evaluate(({ sheet, TOKENS }) => {
    const [width, height] = sheet.cell;
    const gap = 34;
    const sheetCanvas = document.createElement("canvas");
    sheetCanvas.width = width * sheet.columns;
    sheetCanvas.height = sheet.rows.length * (height + gap) + 40;
    const sheetCtx = sheetCanvas.getContext("2d");
    sheetCtx.fillStyle = "#101216";
    sheetCtx.fillRect(0, 0, sheetCanvas.width, sheetCanvas.height);
    sheetCtx.font = "15px system-ui, sans-serif";
    sheetCtx.fillStyle = "#c8cdd6";
    sheetCtx.fillText(sheet.title, 12, 26);
    sheet.rows.forEach((row, rowIndex) => {
      const top = 40 + rowIndex * (height + gap);
      const look = fw.lookOf(property => TOKENS[row.scheme][property] ?? "", row.scheme);
      sheetCtx.fillStyle = "#c8cdd6";
      sheetCtx.fillText(`${row.label ?? row.scheme}`, 12, top + 20);
      row.frames.forEach((frame, column) => {
        const cell = document.createElement("canvas");
        cell.width = width;
        cell.height = height;
        fw.paint(cell.getContext("2d"), fw.prepare(frame.show, look, width, height), frame.ms);
        // The page shows the transparent canvas over its own colour: so does the strip.
        const flat = document.createElement("canvas");
        flat.width = width;
        flat.height = height;
        const flatCtx = flat.getContext("2d");
        flatCtx.fillStyle = TOKENS[row.scheme]["--bg-root"];
        flatCtx.fillRect(0, 0, width, height);
        flatCtx.drawImage(cell, 0, 0);
        sheetCtx.drawImage(flat, column * width, top + 28);
      });
    });
    return sheetCanvas.toDataURL("image/png").split(",")[1];
  }, { sheet, TOKENS });
  writeFileSync(join(out, sheet.file), Buffer.from(png, "base64"));
  console.log(`wrote ${sheet.file}`);
}
await browser.close();
