import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";
import { COLOURWAYS } from "./scheme";

const app = fileURLToPath(new URL("..", import.meta.url));
const read = (path: string) => readFileSync(join(app, path), "utf8");
const refs = (text: string) => [...text.matchAll(/(?:var\(\s*|getPropertyValue\(["'])(--[\w-]+)/g)].map((match) => match[1]);

function scopes() {
  return [...read("src/tokens.css").replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((match) => ({
    selector: match[1].trim(),
    colorScheme: match[2].match(/color-scheme:\s*([^;]+);/)?.[1],
    properties: Object.fromEntries([...match[2].matchAll(/(--[\w-]+):\s*([^;]+);/g)].map((decl) => [decl[1], decl[2].trim()])),
  }));
}

const RUNTIME = new Set(["--theme-motion-chrome", "--theme-motion-reveal", "--theme-motion-easing", "--theme-background-image", "--theme-background-image-light", "--theme-background-image-dark", "--sk-fade", "--compare-position", "--compare-panes", "--page-height", "--media-ratio", "--media-width"]);

function assertResolved(properties: Record<string, string>, names: string[], chain: string[] = []) {
  for (const name of names) {
    if (RUNTIME.has(name)) continue;
    if (!properties[name]) throw new Error(`Undefined token: ${name}`);
    if (chain.includes(name)) throw new Error(`Cyclic token: ${[...chain, name].join(" -> ")}`);
    assertResolved(properties, refs(properties[name]), [...chain, name]);
  }
}

it("regenerates the committed palette byte-for-byte from the vendored tokens", () => {
  const dir = mkdtempSync(join(tmpdir(), "commander-tokens-"));
  try {
    const output = join(dir, "tokens.css");
    execFileSync(process.execPath, ["scripts/generate-tokens.mjs", "--output", output], { cwd: app });
    expect(readFileSync(output, "utf8")).toBe(readFileSync(join(app, "src/tokens.css"), "utf8"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

it("defines every CSS and TypeScript token consumer in both schemes and dark wells", () => {
  const runtimeSources = readdirSync(join(app, "src"), { recursive: true })
    .filter((name): name is string => typeof name === "string" && name.endsWith(".ts") && !name.endsWith(".test.ts"));
  const consumed = refs([read("src/styles.css"), ...runtimeSources.map((path) => read(`src/${path}`))].join("\n"));
  expect(consumed.length).toBeGreaterThan(800);
  const blocks = scopes();
  const roles = Object.assign({}, ...blocks.filter((block) => block.selector === "html").map((block) => block.properties)) as Record<string, string>;
  const light = { ...roles, ...blocks.find((block) => block.selector === 'html[data-scheme="light"]')!.properties };
  const dark = { ...roles, ...blocks.find((block) => block.selector === 'html[data-scheme="dark"]')!.properties };
  expect(Object.keys(light).sort()).toEqual(Object.keys(dark).sort());
  for (const properties of [light, dark]) assertResolved(properties, [...consumed, ...Object.keys(properties)]);
  const well = blocks.find((block) => block.selector.includes(".terminal-mount"))!.properties;
  for (const properties of [light, dark]) assertResolved({ ...properties, ...well }, [...consumed, ...Object.keys(well)]);
  const colourway = strata().colourway[COLOURWAYS[0].key];
  expect(shipped().light["--bg-root"]).toBe(colourway.light.canvas.$value);
  expect(shipped().dark["--bg-root"]).toBe(colourway.dark.canvas.$value);
  for (const properties of [light, dark]) expect(resolved({ ...properties, ...well })["--text-hi"]).toBe(colourway.dark.ink.$value);
  expect(blocks.filter((block) => block.selector.endsWith(":root"))).toHaveLength(2);
  expect(read("src/tokens.css")).toContain("@media (prefers-color-scheme: dark)");
  expect(read("src/styles.css")).not.toContain(":root {");
  for (const retired of ["--text-lo", "--fs-sm", "--space-5", "--space-10", "--state-info", "--fleet-card-min-width", "--connection-spin-duration"]) {
    expect(consumed).not.toContain(retired);
    expect(light).not.toHaveProperty(retired);
  }
});

it("forces native control schemes along with explicit palette overrides", () => {
  expect(scopes().find((block) => block.selector === 'html[data-scheme="light"]')!.colorScheme).toBe("light");
  expect(scopes().find((block) => block.selector === 'html[data-scheme="dark"]')!.colorScheme).toBe("dark");
});

it("names an undefined CSS consumer instead of silently accepting a fallback", () => {
  const properties = scopes().find((block) => block.selector === 'html[data-scheme="light"]')!.properties;
  expect(() => assertResolved(properties, refs(".example { color: var(--missing-colour); }"))).toThrow(Error);
});

it("fails generation with the missing source path named and leaves the output intact", () => {
  const dir = mkdtempSync(join(tmpdir(), "commander-tokens-"));
  try {
    const source = JSON.parse(read("../docs/design/design-tokens.json"));
    delete source.space["4"];
    const input = join(dir, "source.json");
    const output = join(dir, "tokens.css");
    writeFileSync(input, JSON.stringify(source));
    writeFileSync(output, "previous output");
    const result = spawnSync(process.execPath, ["scripts/generate-tokens.mjs", "--source", input, "--output", output], { cwd: app, encoding: "utf8" });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("space.4");
    expect(readFileSync(output, "utf8")).toBe("previous output");
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

it("refuses a colourway whose text falls under AA, naming the pair, and leaves the output intact", () => {
  const dir = mkdtempSync(join(tmpdir(), "commander-tokens-"));
  try {
    const source = strata();
    source.colourway.graphite.dark.ink2.$value = source.colourway.graphite.dark.canvas.$value;
    const input = join(dir, "strata.json");
    const output = join(dir, "tokens.css");
    writeFileSync(input, JSON.stringify(source));
    writeFileSync(output, "previous output");
    const result = spawnSync(process.execPath, ["scripts/generate-tokens.mjs", "--strata", input, "--output", output], { cwd: app, encoding: "utf8" });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("colourway.graphite.dark.ink2");
    expect(readFileSync(output, "utf8")).toBe("previous output");
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

it("refuses an action colour that reads under 4.5:1 on a field, because tabs, badges and links are text in it", () => {
  const dir = mkdtempSync(join(tmpdir(), "commander-tokens-"));
  try {
    const source = strata();
    source.colourway.graphite.dark.action.$value = "#867BBF";
    const input = join(dir, "strata.json");
    const output = join(dir, "tokens.css");
    writeFileSync(input, JSON.stringify(source));
    writeFileSync(output, "previous output");
    const result = spawnSync(process.execPath, ["scripts/generate-tokens.mjs", "--strata", input, "--output", output], { cwd: app, encoding: "utf8" });
    expect(result.status).toBe(1);
    expect(result.stderr).toContain("colourway.graphite.dark.action");
    expect(readFileSync(output, "utf8")).toBe("previous output");
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

it("ships every Appearance colourway from the token source, the first as the default", () => {
  const keys = Object.keys(strata().colourway).filter((key) => !key.startsWith("$"));
  expect(COLOURWAYS.map(({ key }) => key)).toEqual(keys);
  const selectors = scopes().map((block) => block.selector);
  expect(selectors.filter((selector) => selector.startsWith("html[data-colourway="))).toEqual(keys.slice(1).map((key) => `html[data-colourway="${key}"]`));
});

it("keeps the default look to one overlay shadow and four radii, with no blur; a theme's shadow levels start at none", () => {
  const declared = [...new Set(scopes().flatMap((block) => Object.keys(block.properties)))];
  // --shadow-raised and --shadow-control are the knobs a theme turns (surface-tokens.json); their presets are named values, not use.
  expect(declared.filter((name) => /shadow|lift|glow/.test(name) && !/^--shadow-(?:raised|control)(?:-(?:none|soft|standard|firm|hard))?$/.test(name))).toEqual(["--shadow-overlay"]);
  const root = scopes().find((block) => "--shadow-raised" in block.properties)!.properties;
  expect([root["--shadow-raised"], root["--shadow-control"]]).toEqual(["var(--shadow-raised-none)", "var(--shadow-control-none)"]);
  expect(declared.filter((name) => name.startsWith("--radius-")).sort()).toEqual(["--radius-container", "--radius-control", "--radius-pill", "--radius-tag"]);
  expect(declared.filter((name) => /blur|gradient|glass|look|aurora/.test(name))).toEqual([]);
  const sheets = readdirSync(join(app, "src")).filter((name) => name.endsWith(".css")).map((name) => read(`src/${name}`)).join("\n");
  const shadows = [...sheets.matchAll(/box-shadow:\s*([^;}]+)/g)].flatMap((match) => match[1].split(/,(?![^(]*\))/)).map((part) => part.trim());
  expect(shadows.filter((part) => !["none", "var(--shadow-overlay)", "var(--shadow-raised)", "var(--shadow-control)"].includes(part))).toEqual([]);
  expect(sheets).not.toMatch(/backdrop-filter|blur\(/);
});

it("detects committed-file drift without overwriting it before the test runs", () => {
  const dir = mkdtempSync(join(tmpdir(), "commander-tokens-"));
  try {
    const output = join(dir, "tokens.css");
    writeFileSync(output, `${read("src/tokens.css")}\n/* drift */\n`);
    const result = spawnSync(process.execPath, ["scripts/generate-tokens.mjs", "--check", "--output", output], { cwd: app, encoding: "utf8" });
    expect(result.status).toBe(1);
    expect(readFileSync(output, "utf8")).toContain("/* drift */");
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

/** The flat `key: value` tree of a DESIGN.md frontmatter (the subset of YAML those files use). */
function frontmatter(path: string): Record<string, unknown> {
  const root: Record<string, unknown> = {};
  const stack: { indent: number; node: Record<string, unknown> }[] = [{ indent: -1, node: root }];
  for (const line of read(path).split(/^---$/m)[1].split("\n")) {
    const entry = line.match(/^( *)("[^"]+"|[\w.-]+): ?(.*)$/);
    if (!entry) continue;
    const [, space, rawKey, rawValue] = entry;
    while (stack.at(-1)!.indent >= space.length) stack.pop();
    const key = rawKey.replace(/^"|"$/g, "");
    if (rawValue === "") {
      const node: Record<string, unknown> = {};
      stack.at(-1)!.node[key] = node;
      stack.push({ indent: space.length, node });
    } else {
      stack.at(-1)!.node[key] = rawValue.startsWith("'") ? rawValue.slice(1, -1).replace(/''/g, "'") : rawValue.startsWith('"') ? JSON.parse(rawValue) : rawValue;
    }
  }
  return root;
}

type Role = { $value: string };
function strata(): { colourway: Record<string, Record<"light" | "dark", Record<string, Role>>> } {
  return JSON.parse(read("design-tokens.json"));
}

function resolved(properties: Record<string, string>): Record<string, string> {
  const resolve = (value: string): string => {
    const name = value.match(/^var\((--[\w-]+)\)$/)?.[1];
    return name && properties[name] ? resolve(properties[name]) : value;
  };
  return Object.fromEntries(Object.entries(properties).map(([name, value]) => [name, resolve(value)]));
}

function shipped(): Record<"light" | "dark", Record<string, string>> {
  const blocks = scopes();
  const roles = blocks.find((block) => block.selector === "html")!.properties;
  const scheme = (name: string) => resolved({ ...roles, ...blocks.find((block) => block.selector === `html[data-scheme="${name}"]`)!.properties });
  return { light: scheme("light"), dark: scheme("dark") };
}

const same = (value: string) => value.replace(/\s+/g, "").toLowerCase();
/** A size at the default theme: `calc(21 * var(--type-unit))` is 21px while type.scale and density are 1. */
const atDefault = (value: string) => same(value).replace(/calc\((-?[\d.]+)\*var\(--(?:type|space)-unit\)\)/g, "$1px");

it("documents the shipped tokens in DESIGN.md frontmatter by name and value", () => {
  const { light, dark } = shipped();
  const design = frontmatter("DESIGN.md");
  const maps = design.maps as Record<string, string>;
  expect(design.source).toContain("hub-web/design-tokens.json");
  let checked = 0;
  // Every colour names the CSS variable that carries it; the plain key is light, `-dark` is dark.
  for (const [role, value] of Object.entries(design.colors as Record<string, string>)) {
    const base = role.replace(/-dark$/, "");
    const name = maps[base];
    expect(name, `maps.${base}`).toMatch(/^--[\w-]+$/);
    expect(same(value), `colors.${role} (${name})`).toBe(same((role === base ? light : dark)[name]));
    if (role === base) expect(design.colors, `colors.${role}-dark`).toHaveProperty(`${role}-dark`);
    checked += 1;
  }
  // Typography levels list each property's variable; rounded and spacing steps name theirs.
  for (const [level, properties] of Object.entries(design.typography as Record<string, Record<string, string>>)) {
    const named = Object.fromEntries(maps[`typography.${level}`].split(", ").map((pair) => pair.split(" ")));
    expect(Object.keys(named).sort(), `typography.${level}`).toEqual(Object.keys(properties).sort());
    for (const [property, value] of Object.entries(properties)) expect(same(value), `typography.${level}.${property}`).toBe(atDefault(light[named[property]]));
    checked += 1;
  }
  for (const group of ["rounded", "spacing"]) {
    for (const [step, value] of Object.entries(design[group] as Record<string, string>)) {
      expect(same(value), `${group}.${step}`).toBe(atDefault(light[maps[`${group}.${step}`] ?? `--${step}`]));
      checked += 1;
    }
  }
  expect(checked).toBeGreaterThan(60);
});

it("gives the repo one brand that inherits the hub's tokens without a second palette", () => {
  const { light, dark } = shipped();
  const root = read("../DESIGN.md");
  const design = frontmatter("../DESIGN.md");
  expect(design.inherits).toBe("hub-web/DESIGN.md");
  expect(design).not.toHaveProperty("colors");
  const head = root.split(/^---$/m)[1];
  expect(head).not.toMatch(/#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(|oklch\(/i);
  const named = [...head.matchAll(/--[a-z][\w-]*/g)].map((match) => match[0]);
  expect(named.length).toBeGreaterThan(10);
  for (const name of named) {
    expect(light, name).toHaveProperty(name);
    expect(dark, name).toHaveProperty(name);
  }
});
