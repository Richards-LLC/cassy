import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";
import { KNOBS, PARTS, knobText, parseParts, parseSurface, partsCss, surfaceProperties } from "./theme-surface";
import { allowedProperty } from "./theme-paint";
import table from "../surface-tokens.json";

const here = dirname(fileURLToPath(import.meta.url));
const source = (suffix: string) => readdirSync(here).filter(name => name.endsWith(suffix) && !name.endsWith(".test.ts")).map(name => readFileSync(join(here, name), "utf8")).join("\n");
const numeric = Object.entries(KNOBS).filter(([, knob]) => knob.min !== undefined);

it("refuses only what would make Commander unreadable, unusable or broken", () => {
  const refused: [string, unknown][] = [
    ["type.scale", 0.5], ["type.scale", 2], ["density", 0.3], ["density", 3], ["border.width", 0], ["border.width", 9], ["focus.width", 1],
    ["type.weight.regular", 150], ["type.weight.regular", 100], ["type.leading", 1], ["icon.weight", 0.2], ["motion.reveal", 5000], ["motion.chrome", -1],
    ["radius.container", 40], ["radius.control", 1.5], ["radius.pill", "round"], ["border.style", "groove"], ["shadow.raised", "glow"],
    ["type.ui", "Wingdings"], ["type.ui", "Font Awesome 6 Free"], ["type.mono", "Noto Emoji"], ["type.display", "a, b, c, d, e, f, g"],
    ["type.ui", "Inter; background: url(x)"], ["type.ui", 'Inter", "evil'], ["type.ui", ""], ["type.scale", "1.2"], ["type.scale", Number.NaN], ["nope", 1],
  ];
  for (const [name, value] of refused) expect(knobText(name, value), `${name} = ${String(value)}`).toBeUndefined();
});

it("accepts every taste a theme can have, however extreme, inside those bounds", () => {
  const accepted: [string, unknown, string][] = [
    ["radius.container", 0, "0px"], ["radius.pill", 0, "0px"], ["radius.pill", 6, "6px"], ["border.width", 4, "4px"], ["border.style", "dashed", "dashed"],
    ["border.style", "double", "double"], ["shadow.raised", "hard", "var(--shadow-raised-hard)"], ["shadow.control", "hard", "var(--shadow-control-hard)"],
    ["type.scale", 1.5, "1.5"], ["density", 0.8, "0.8"], ["type.weight.regular", 900, "900"], ["type.tracking", 0.2, "0.2em"], ["type.leading", 2, "2"],
    ["motion.chrome", 0, "0ms"], ["motion.reveal", 800, "800ms"], ["icon.weight", 2, "2"],
    ["type.display", "typewriter", '"Courier Prime", "Courier New", monospace, var(--font-ui)'],
    ["type.ui", "Comic Sans MS, cursive", '"Comic Sans MS", cursive, var(--font-ui-base)'],
  ];
  for (const [name, value, text] of accepted) expect(knobText(name, value), `${name} = ${String(value)}`).toBe(text);
});

it("holds every numeric knob at exactly its table bounds", () => {
  expect(numeric.length).toBeGreaterThan(10);
  for (const [name, knob] of numeric) {
    const step = knob.kind === "weight" ? 100 : knob.kind === "int" ? 1 : 0.01;
    expect(knobText(name, knob.min), `${name} min`).toBeDefined();
    expect(knobText(name, knob.max), `${name} max`).toBeDefined();
    expect(knobText(name, knob.min! - step), `${name} below min`).toBeUndefined();
    expect(knobText(name, knob.max! + step), `${name} above max`).toBeUndefined();
  }
});

it("hands the cached-theme check text it will accept for every knob, so a reload keeps the look", () => {
  const values: [string, unknown][] = Object.entries(KNOBS).flatMap(([name, knob]) => {
    if (knob.kind === "enum") return Object.keys(knob.values!).map(value => [name, value] as [string, unknown]);
    if (knob.kind === "font") return [[name, "serif"], [name, "Comic Sans MS, cursive"], [name, "typewriter"]] as [string, unknown][];
    return [[name, knob.min], [name, knob.max], [name, knob.default]] as [string, unknown][];
  });
  for (const [name, value] of values) {
    expect(allowedProperty(KNOBS[name].property, knobText(name, value)!), `${name} = ${String(value)}`).toBe(true);
  }
});

it("takes a part only by its table name and only a knob a part may turn", () => {
  expect(parseParts({ "badge.unread": { "radius.tag": 4 }, button: { "type.weight.medium": 800, "shadow.control": "hard" } })).toBeDefined();
  expect(parseParts({ "badge.nope": { "radius.pill": 4 } })).toBeUndefined();
  expect(parseParts({ button: { "motion.chrome": 100 } })).toBeUndefined();
  expect(parseParts({ button: { "radius.pill": 99999 } })).toBeUndefined();
  expect(parseParts({ constructor: { "radius.pill": 4 } })).toBeUndefined();
  expect(parseSurface({ "type.scale": 1.2, "motion.chrome": 100 })).toBeDefined();
  expect(parseSurface({ "type.scale": 1.2, "motion.chrome": 9000 })).toBeUndefined();
  expect(parseSurface(["type.scale"])).toBeUndefined();
});

it("writes a surface as properties and a part as one rule on the part's own selector", () => {
  expect(surfaceProperties({ "type.scale": 1.2, "border.style": "dashed" })).toEqual([["--type-scale", "1.2"], ["--line-style", "dashed"]]);
  const css = partsCss({ "badge.unread": { "radius.tag": 4 }, button: { "type.ui": "serif" } });
  expect(css).toContain(".conversation-unread { --radius-tag: 4px; }");
  expect(css).toContain(".btn { --font-ui:");
  expect(css).toContain("font-family: var(--font-ui);");
  expect(partsCss(undefined)).toBe("");
});

it("names only parts whose elements exist, and the generated tokens reach every part and every knob", () => {
  const text = source(".ts") + source(".css");
  const tokens = readFileSync(join(here, "tokens.css"), "utf8");
  expect(Object.keys(PARTS).length).toBeGreaterThanOrEqual(30);
  for (const [name, part] of Object.entries(PARTS)) {
    for (const [, id] of part.selector.matchAll(/[.#]([A-Za-z][\w-]*)/g)) expect(text, `${name}: .${id} appears in no component`).toContain(id);
    expect(tokens, `${name}: tokens.css re-declares the derived tokens on ${part.selector}`).toContain(part.selector);
  }
  for (const [name, knob] of Object.entries(KNOBS).filter(([, knob]) => knob.property.startsWith("--") && !knob.property.startsWith("--theme-"))) {
    expect(tokens, `${name}: tokens.css declares ${knob.property}`).toContain(`${knob.property}:`);
  }
  // A part's rule outranks its components' own, so it may declare only what no component sets for itself. It once redeclared --btn-h, which put every button at 36px: the composer's 46px and the touch floor of 44px were lost.
  const partRule = /^:is\(\.conversation-sidebar[^{]*\{([^}]*)\}/m.exec(tokens)![1];
  const components = readdirSync(here).filter(name => name.endsWith(".css") && name !== "tokens.css").map(name => readFileSync(join(here, name), "utf8")).join("\n");
  for (const [, property] of partRule.matchAll(/(--[\w-]+):/g)) expect(components, `${property} is set by a component, so a part's rule must not redeclare it`).not.toMatch(new RegExp(`${property}\\s*:`));
});

it("lists every knob and part in the design doc's inventory", () => {
  const doc = readFileSync(join(here, "../../docs/design/hub-web/agent-themes.md"), "utf8");
  for (const name of [...Object.keys(KNOBS), ...Object.keys(PARTS)]) expect(doc, `agent-themes.md section 1a lists ${name}`).toContain(`\`${name}\``);
  const { colors, sprites, motion, patterns } = table.skin;
  for (const name of [...Object.keys(colors), ...Object.keys(sprites.slots), ...Object.keys(motion.moments), ...Object.keys(motion.props), ...Object.keys(patterns), ...Object.keys(table.parts).flatMap(part => Object.keys((table.parts as Record<string, { moments?: object }>)[part].moments ?? {}))]) {
    expect(doc, `agent-themes.md section 1b lists the skin hook ${name}`).toContain(`\`${name}\``);
  }
});
