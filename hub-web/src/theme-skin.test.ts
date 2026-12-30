import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { parseParts, partsCss } from "./theme-surface";
import { parseSkin, spriteBytes } from "./theme-skin";

const dot = "data:image/svg+xml,%3Csvg xmlns=%27http://www.w3.org/2000/svg%27/%3E".replace(/ /g, "%20");
const skin = {
  colors: { surface: ["#fff4e0", "#2a1f14"], ink: "#201810" },
  fill: { gradient: { kind: "linear", angle: 90, stops: [{ at: 0, color: "#ffffff" }, { at: 100, color: ["#ffe9c4", "#3a2a18cc"] }] }, pattern: { name: "dots", color: "#00000010", size: 12 } },
  sprites: { mascot: dot, cursor: dot },
  motion: {
    enter: { keyframes: [{ at: 0, opacity: 0, y: 12, scale: 0.9 }, { at: 100, opacity: 1, y: 0, scale: 1 }], duration: 240, easing: "springy" },
    hover: { keyframes: [{ at: 0, rotate: 0 }, { at: 100, rotate: 2 }], duration: 120 },
    idle: { keyframes: [{ at: 0, y: 0 }, { at: 50, y: -2 }, { at: 100, y: 0 }], duration: 3000 },
  },
};
const without = (key: string) => ({ ...skin, [key]: undefined });

it("refuses a skin that would fetch, outweigh, overreach or leave the table, and keeps the rest of the theme", () => {
  const motion = (name: string, spec: object) => ({ motion: { [name]: spec } });
  const frames = [{ at: 0, opacity: 0 }, { at: 100, opacity: 1 }];
  const refused: unknown[] = [
    { sprites: { mascot: "https://example.com/m.png" } }, { sprites: { mascot: "/files/m.png" } }, { sprites: { mascot: "data:text/html,%3Cb%3E" } },
    { sprites: { mascot: `data:image/png;base64,${"A".repeat(24_000)}` } }, { sprites: { wings: dot } },
    { colors: { accent: "#ffffff" } }, { colors: { ink: "red" } }, { colors: { ink: "url(x)" } },
    { fill: { gradient: { kind: "linear", stops: [{ at: 0, color: "#ffffff" }] } } }, { fill: { pattern: { name: "plaid", color: "#000000", size: 8 } } },
    motion("exit", { keyframes: frames, duration: 200 }), motion("success", { keyframes: frames, duration: 200 }), motion("enter", { keyframes: frames, duration: 9000 }),
    motion("enter", { keyframes: [{ at: 0, opacity: 0 }, { at: 90, opacity: 1 }], duration: 200 }), motion("enter", { keyframes: [{ at: 0, margin: 4 }, { at: 100 }], duration: 200 }),
    motion("enter", { keyframes: [{ at: 0, x: 900 }, { at: 100 }], duration: 200 }), motion("idle", { keyframes: frames, duration: 200 }), motion("enter", { keyframes: frames, duration: 200, repeat: 9 }),
    { layout: { width: 4 } },
  ];
  for (const bad of refused) expect(parseSkin("button", bad), JSON.stringify(bad).slice(0, 80)).toBeUndefined();
  expect(parseSkin("toast", motion("success", { keyframes: frames, duration: 200 }))).toBeDefined();
  expect(parseSkin("button", skin)).toBeDefined();
  const parts = parseParts({ button: { "radius.pill": 4, skin: { ...skin, sprites: { mascot: "https://example.com/m.png" } } }, chip: { skin } });
  expect(parts?.button).toEqual({ "radius.pill": 4 });
  expect(parts?.chip.skin).toBeDefined();
  expect(parseParts({ button: { skin: "paint it red" } })?.button).toEqual({});
  expect(parseParts({ button: { "radius.pill": 99999, skin } })).toBeUndefined();
  const heavy = { sprites: { tile: `data:image/png;base64,${"A".repeat(20_000)}` } };
  const names = ["button", "chip", "badge.unread"];
  const weighed = parseParts(Object.fromEntries(names.map(name => [name, { skin: heavy }])));
  expect(names.map(name => weighed?.[name].skin !== undefined)).toEqual([true, true, false]);
  expect(spriteBytes(heavy.sprites.tile)).toBe(15_000);
});

it("paints a skin only where colour is the theme's to set and moves it only where motion is welcome", () => {
  const css = partsCss({ button: { skin: parseSkin("button", skin) } });
  const scope = ":root :is(.btn)";
  expect(css).toMatch(/^@media \(forced-colors: none\) \{/);
  expect(css).toContain(`${scope} { --bg-panel: light-dark(#fff4e0, #2a1f14);`);
  expect(css).toContain("--ink: #201810;");
  expect(css).toMatch(/background-image: url\("data:image\/svg\+xml,[^"]*"\), radial-gradient\(circle[^)]*\), linear-gradient\(90deg, #ffffff 0%, light-dark\(#ffe9c4, #3a2a18cc\) 100%\) !important;/);
  expect(css).toContain("background-size: auto 56px, 12px 12px, auto !important;");
  expect(css).toMatch(/cursor: url\("data:image\/svg\+xml,[^"]*"\) 0 0, auto !important;/);
  expect(css).toMatch(/@media \(prefers-reduced-motion: no-preference\) \{\n@keyframes sk-button-enter \{ 0% \{ opacity: 0; translate: 0px 12px; scale: 0.9; \} 100% \{ opacity: 1; translate: 0px 0px; scale: 1; \} \}/);
  expect(css).toContain("--sk-enter: sk-button-enter 240ms cubic-bezier(0.34, 1.56, 0.64, 1) 1 backwards;");
  const toast = partsCss({ toast: { skin: parseSkin("toast", { motion: { enter: skin.motion.enter } }) } });
  expect(toast).toContain(":root:not([data-calm]) :is(#toast.visible) { --sk-enter: sk-toast-enter 240ms");
  expect(toast).not.toMatch(/:is\(#toast\) \{[^}]*--sk-enter: sk-/);
  expect(toast).toContain(":root[data-calm] :is(#toast.visible) { animation: var(--sk-fade); }");
  expect(css).toContain(":root:not([data-calm]) :is(.btn):hover { --sk-hover: sk-button-hover 120ms cubic-bezier(0.2, 0, 0, 1) 1 both; }");
  expect(css).toContain("--sk-idle: sk-button-idle 3000ms cubic-bezier(0.2, 0, 0, 1) infinite none;");
  expect(css).toContain(`${scope} { --sk-fade: skin-fade 200ms linear 1 backwards; }\n:root[data-calm] :is(.btn) { animation: var(--sk-fade); }\n@media (prefers-reduced-motion: reduce) { ${scope} { animation: var(--sk-fade); } }`);
  expect(css).not.toMatch(/margin|padding|\bwidth|\bheight|display|[^-]position:|@import/);
  expect([...css.matchAll(/url\(([^)]*)\)/g)].every(found => found[1].startsWith('"data:image/'))).toBe(true);
  expect(partsCss({ chip: { skin: parseSkin("chip", without("motion")) } })).not.toMatch(/@keyframes|--sk-/);
  expect(partsCss({ chip: { skin: parseSkin("chip", { motion: { hover: skin.motion.hover } }) } })).not.toContain("--sk-fade");
  expect(partsCss({ "project-card": { skin: parseSkin("project-card", { sprites: { seal: dot } }) } })).toContain("--sk-project-card-seal: 28px;");
  expect(readFileSync(new URL("./styles.css", import.meta.url), "utf8")).toMatch(/\.project-card-head \{[^}]*padding-right: var\(--sk-project-card-seal, 0px\)/);
});
