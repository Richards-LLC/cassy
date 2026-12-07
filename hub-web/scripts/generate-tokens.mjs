#!/usr/bin/env node
// Mapping contract: docs/design/hub-web/token-map.md. No runtime dependencies.
import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const here = (path) => fileURLToPath(new URL(path, import.meta.url));
const { values } = parseArgs({ options: {
  source: { type: "string", default: here("../../docs/design/design-tokens.json") },
  strata: { type: "string", default: here("../design-tokens.json") },
  surface: { type: "string", default: here("../surface-tokens.json") },
  output: { type: "string", default: here("../src/tokens.css") },
  check: { type: "boolean", default: false },
} });

try {
  const lookup = (document) => (path) => {
    const value = path.split(".").reduce((node, key) => node?.[key], document);
    if (value === undefined || value === null) throw new Error(`Missing required token path: ${path}`);
    return value;
  };
  const house = lookup(JSON.parse(readFileSync(values.source, "utf8")));
  const strata = lookup(JSON.parse(readFileSync(values.strata, "utf8")));
  const surface = JSON.parse(readFileSync(values.surface, "utf8"));
  const token = (path) => house(`${path}.$value`);
  const type = (step, field) => house(`typography.scale.${step}.$value.${field}`);
  const family = (role) => token(`typography.family.${role}`).map((name) => name.includes(" ") ? `"${name}"` : name).join(", ");

  const SCHEMES = ["light", "dark"];
  const NEUTRAL = ["canvas", "mark", "surface", "sunken", "line", "edge", "ink", "ink2", "off"];
  const ACCENT = ["action", "on-action", "link", "select", "you", "on-you"];
  const STATUS = ["needs", "on-needs", "needs-ink", "needs-mark", "ok", "danger", "idle"];
  const colourways = Object.keys(strata("colourway")).filter((key) => !key.startsWith("$"));
  const rolePath = (key, scheme, role) => (STATUS.includes(role) ? `status.${scheme}.${role}` : `colourway.${key}.${scheme}.${role}`);
  const hex = (path) => {
    const value = strata(`${path}.$value`);
    if (!/^#[0-9A-Fa-f]{6}$/.test(value)) throw new Error(`Not a six-digit hex colour: ${path}.$value`);
    return value;
  };

  // One pair list, shared with the cas theme solver (cas-cli/src/theme): the
  // floors, the pairs, the status washes and the machine accents.
  const contrast = strata("$contrast");
  const accents = contrast["machine-accents"];
  const machineAccents = accents.accents;
  const washes = contrast.washes;
  const luminance = (value) => [1, 3, 5].map((at) => parseInt(value.slice(at, at + 2), 16) / 255)
    .map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4))
    .reduce((sum, c, index) => sum + c * [0.2126, 0.7152, 0.0722][index], 0);
  const ratio = (a, b) => { const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x); return (hi + 0.05) / (lo + 0.05); };
  const mix = (top, base, percent) => `#${[1, 3, 5].map((at) => Math.round((parseInt(top.slice(at, at + 2), 16) * percent + parseInt(base.slice(at, at + 2), 16) * (100 - percent)) / 100).toString(16).padStart(2, "0")).join("")}`;
  const failures = [];
  for (const key of colourways) for (const scheme of SCHEMES) {
    const at = (role) => rolePath(key, scheme, role);
    const measure = (fgName, fg, bgName, bg, floor) => {
      const measured = ratio(fg, bg);
      if (measured < floor) failures.push(`${fgName} on ${bgName}: ${measured.toFixed(2)}:1 is under ${floor}:1`);
    };
    for (const { fg, on, floor } of contrast.pairs) for (const bg of on) measure(at(fg), hex(at(fg)), at(bg), hex(at(bg)), contrast.floors[floor]);
    for (const accent of machineAccents) measure(at(accents.fg), hex(at(accents.fg)), `machine accent ${accent.name} (${scheme})`, accent[scheme], contrast.floors[accents.floor]);
    for (const [role, percent] of Object.entries(washes[scheme])) {
      for (const field of washes.over) measure(at(role), hex(at(role)), `its ${percent}% wash over ${at(field)}`, mix(hex(at(role)), hex(at(field)), percent), contrast.floors[washes.floor]);
    }
  }
  if (failures.length) throw new Error(`Contrast under WCAG AA:\n${failures.join("\n")}`);

  const roleVars = (key) => Object.fromEntries(SCHEMES.flatMap((scheme) => [...NEUTRAL, ...ACCENT].map((role) => [`--${scheme}-${role}`, hex(rolePath(key, scheme, role))])));
  const statusVars = Object.fromEntries(SCHEMES.flatMap((scheme) => STATUS.map((role) => [`--${scheme}-${role}`, hex(rolePath("", scheme, role))])));

  // Every knob in surface-tokens.json has its default written here, so a theme that sets nothing paints what Commander always has. The house tokens say the same thing for the knobs they also name; a table that drifts from them fails the build.
  const knobText = (name) => {
    const knob = surface.knobs[name];
    if (knob.kind === "enum") return knob.values[knob.default];
    if (knob.kind === "font") return knob.fallback;
    return `${knob.default}${knob.unit ?? ""}`;
  };
  const agrees = [
    ["radius.container", strata("radius.container.$value")], ["radius.control", strata("radius.control.$value")], ["radius.tag", strata("radius.tag.$value")],
    ["radius.pill", strata("radius.button.$value")], ["border.width", token("chart.hairline")],
    ["type.weight.regular", String(type("caption", "fontWeight"))], ["type.weight.medium", String(type("hero-number", "fontWeight"))], ["type.weight.semibold", String(type("heading", "fontWeight"))],
    ["type.tracking", type("eyebrow", "letterSpacing")], ["type.leading", (parseFloat(type("caption", "lineHeight")) / parseFloat(type("caption", "fontSize"))).toFixed(2)],
    ["motion.chrome", `${token("motion.chrome")}`.replace(/ms$/, "") + "ms"], ["motion.reveal", `${token("motion.reveal")}`.replace(/ms$/, "") + "ms"],
  ].filter(([name, house]) => knobText(name) !== house).map(([name, house]) => `${name} defaults to ${knobText(name)} in surface-tokens.json but the house tokens say ${house}`);
  if (`${surface.paces.standard[0]}ms` !== `${token("motion.chrome")}` || `${surface.paces.standard[1]}ms` !== `${token("motion.reveal")}`) agrees.push("paces.standard differs from the house motion durations");
  if (surface.easings.standard.join(", ") !== token("motion.easing").join(", ")) agrees.push("easings.standard differs from the house easing");
  if (surface.overlay.standard.shadow !== strata("elevation.overlay.$value")) agrees.push("overlay.standard.shadow differs from the house overlay shadow");
  if (agrees.length) throw new Error(`surface-tokens.json drifted from the house tokens:\n${agrees.join("\n")}`);

  // One unit of type and of space. Every size a component sets is a multiple of one of them, so type.scale and density move all of it; the floors keep what can be pressed pressable.
  const pixels = (value) => {
    const match = /^(\d+(?:\.\d+)?)px$/.exec(value);
    if (!match) throw new Error(`Not a pixel length: ${value}`);
    return match[1];
  };
  const typed = (value) => `calc(${pixels(value)} * var(--type-unit))`;
  const spaced = (value) => `calc(${pixels(value)} * var(--space-unit))`;
  const floored = (floor, value) => `max(${floor}px, ${spaced(value)})`;
  // Declared on :root and again on every named part, so a scale or density a part sets re-resolves inside it.
  const derived = {
    "--type-unit": "calc(1px * var(--type-scale))",
    "--space-unit": "calc(1px * var(--density))",
    "--icon-stroke": "calc(2px * var(--icon-weight))",
    "--fs-xs": typed(type("eyebrow", "fontSize")),
    "--fs-meta": typed("13px"),
    "--fs-base": typed(type("caption", "fontSize")),
    "--fs-terminal": typed("13px"),
    "--fs-md": typed(type("ledger", "fontSize")),
    "--fs-lg": typed(type("lede", "fontSize")),
    "--fs-verdict": `clamp(${typed("24px")}, 3vw, ${typed(type("title", "fontSize"))})`,
    ...Object.fromEntries([1, 2, 3, 4, 6, 8, 12, 16].map((step) => [`--space-${step}`, spaced(token(`space.${step}`))])),
    "--card-padding": spaced("12px"),
    "--card-gap": spaced("8px"),
    "--button-height": floored(28, "40px"),
    "--button-compact-height": floored(28, "28px"),
    "--rail-item-min": floored(44, "44px"),
    "--pill-status-height": spaced("24px"),
    "--pill-action-height": floored(28, "32px"),
  };
  const elevation = Object.fromEntries(["raised", "control"].flatMap((level) => Object.entries(surface.elevation[level]).map(([preset, text]) => [`--shadow-${level}-${preset}`, text])));
  const knobDefaults = Object.fromEntries(Object.entries(surface.knobs).filter(([, knob]) => !knob.property.startsWith("--theme-motion-")).map(([name, knob]) => [knob.property, knobText(name)]));

  const common = {
    "--color-transparent": "transparent",
    "--overlay-backdrop": strata("elevation.scrim.$value"),
    "--tint-base": "transparent",
    "--font-ui-base": family("body"),
    "--font-mono-base": family("mono"),
    ...knobDefaults,
    ...elevation,
    ...derived,
    // On :root only: .btn and its sizes set these on the element, and a part's own rule would outrank them.
    "--btn-h": floored(28, "36px"),
    "--btn-pad": "var(--space-3)",
    "--line-terminal": "1.35",
    "--root-font-size": "16px",
    "--shadow-overlay": strata("elevation.overlay.$value"),
    "--rule-verdict": token("chart.mark-decisive"),
    "--rule-hero": "3px",
    "--machine-rail-width": "48px",
    "--conversation-rail-width": "382px",
    "--worker-collapsed-width": "240px",
    "--toolbar-height": "72px",
    "--dialog-width": "520px",
    "--terminal-state-width": "360px",
    "--pair-detail-label-width": "140px",
    "--mobile-pane-min-width": "260px",
    "--mobile-attention-label-width": "200px",
    // The button system's properties (styles.css "Buttons"): the quiet default-size button. `.btn` restates them on itself, so a dark well's inks reach it.
    "--btn-bg": "var(--color-transparent)",
    "--btn-fg": "var(--ink)",
    "--btn-edge": "var(--color-transparent)",
    "--btn-tone": "var(--bg-raised)",
    "--avatar-size": "42px",
    "--avatar-mark": "24px",
    "--avatar-lane-size": "32px",
    "--avatar-lane-mark": "18px",
    "--status-dot": "10px",
    "--browser-notice-height": "32px",
    // Layout viewport height; the visualViewport fallback overrides it inline while a phone keyboard is up (cas-edc9).
    "--keyboard-viewport-height": "100dvh",
    // The thread's room above its first line for the outage banner; main.ts sets it on the pane grid while the banner shows (cas-d043 G14).
    "--outage-banner-space": "0px",
    "--attention-payload-max-height": "180px",
    "--connection-log-max-height": "60dvh",
  };
  function colours(scheme) {
    const role = (name) => `var(--${scheme}-${name})`;
    return {
      "--bg-root": role("canvas"), "--bg-panel": role("surface"), "--bg-raised": role("sunken"),
      "--bg-hover": role("mark"), "--bg-active": role("select"),
      "--line-subtle": role("line"), "--line-strong": role("edge"),
      "--text-hi": role("ink"), "--text-mid": role("ink2"),
      "--state-ok": role("ok"), "--state-warn": role("needs-ink"), "--state-crit": role("danger"),
      "--state-idle": role("idle"), "--state-off": role("off"), "--color-series-neutral": role("off"),
      "--tint-warn": `color-mix(in srgb, ${role("needs-ink")} ${washes[scheme]["needs-ink"]}%, var(--tint-base))`,
      "--tint-crit": `color-mix(in srgb, ${role("danger")} ${washes[scheme].danger}%, var(--tint-base))`,
      "--color-verdict": role("link"), "--color-action": role("action"), "--color-focus": role("action"),
    };
  }
  function thread(scheme) {
    const role = (name) => `var(--${scheme}-${name})`;
    return {
      "--bg-terminal": "var(--dark-sunken)",
      "--canvas": "transparent", "--panel": role("surface"), "--sheet-bg": role("surface"), "--fold": role("line"),
      "--ink": role("ink"), "--ink-mid": role("ink2"), "--ink-soft": role("ink2"),
      "--accent": role("action"), "--accent-fg": role("on-action"), "--accent-soft": role("select"),
      "--you-bg": role("action"), "--you-fg": role("on-action"),
      "--you-bubble-bg": role("you"), "--you-bubble-fg": role("on-you"),
      "--sup-bg": role("surface"), "--sup-fg": role("ink"),
      "--ask-bg": role("needs"), "--ask-fg": role("on-needs"), "--ask-deep": role("needs"),
      "--ask-tint": role("needs"), "--ask-tint-fg": role("on-needs"), "--ask-tint-deep": role("needs"),
      "--tray-chip-bg": role("surface"), "--tray-chip-fg": role("ink"), "--tray-chip-line": "transparent",
      "--pin-chip-bg": role("surface"), "--pin-chip-fg": role("ink"), "--pin-chip-hover": "var(--bg-hover)", "--tray-focus": role("on-needs"),
      "--warn-text": role("needs-ink"),
      "--crit-bg": role("danger"), "--crit-fg": role(scheme === "light" ? "surface" : "sunken"),
      "--crit-tint": role("surface"), "--crit-tint-fg": role("ink"),
    };
  }
  // A theme sets --theme-motion-*; the house durations and easing are the fallbacks. Reduced motion beats any theme.
  const motion = { "--motion-chrome": `var(--theme-motion-chrome, ${token("motion.chrome")})`, "--motion-reveal": `var(--theme-motion-reveal, ${token("motion.reveal")})`, "--motion-easing": `var(--theme-motion-easing, cubic-bezier(${token("motion.easing").join(", ")}))`, "--attention-motion-duration": "var(--motion-reveal)" };
  const declarations = (props) => Object.entries(props).map(([name, value]) => `  ${name}: ${value};`).join("\n");
  const block = (selector, props, scheme = "light dark") => `${selector} {\n  color-scheme: ${scheme};\n${declarations(props)}\n}\n`;
  const plain = (selector, props) => `${selector} {\n${declarations(props)}\n}\n`;
  const indent = (text) => text.trimEnd().split("\n").map((line) => `  ${line}`).join("\n");
  const WELLS = ".terminal-mount:not(.conversation-active), .transcript, .terminal-search input, .attention-payload pre,\n.connection-log pre";
  const light = { ...common, ...colours("light"), ...thread("light") };
  const dark = { ...common, ...colours("dark"), ...thread("dark") };
  const accentBlocks = machineAccents.map((set, index) => `/* ${index}: ${set.name} */\n`
    + plain(`.machine-accent-${index}`, { "--accent": set.light })
    + "@media (prefers-color-scheme: dark) {\n" + indent(plain(`.machine-accent-${index}`, { "--accent": set.dark })) + "\n}\n"
    + plain(`html[data-scheme="light"] .machine-accent-${index}`, { "--accent": set.light })
    + plain(`html[data-scheme="dark"] .machine-accent-${index}`, { "--accent": set.dark })).join("\n");
  // What a theme's CSS may not repaint (agent-themes.md §4): the status primitives and the fill and ink of an
  // open needs-you card. An important declaration in the first cascade layer outranks every later layer and all
  // unlayered CSS, and an anonymous layer cannot be reopened, so the theme's adopted sheet can never win here.
  // The card selector skips the quiet states styles.css paints in the supervisor's colour.
  const ASK = '.obj.t-a:not(.blk, [data-answered="true"], [data-retired], .ask-collapsed) :is(.obj-body, .obj-foot)';
  const [askFill, askInk] = ["needs", "on-needs"].map((role) => {
    if (hex(`status.light.${role}`) !== hex(`status.dark.${role}`)) throw new Error(`The needs-you card rail is one rule: status.light.${role} and status.dark.${role} must match.`);
    return hex(`status.light.${role}`);
  });
  const rails = "@layer {\n"
    + indent(plain("html[data-theme-css]", Object.fromEntries(Object.entries(statusVars).map(([name, value]) => [name, `${value} !important`])))) + "\n"
    + indent(plain(`html[data-theme-css] ${ASK}`, {
      "--ask-rail-fill": `${askFill} !important`, "--ask-rail-ink": `${askInk} !important`,
      background: "var(--ask-rail-fill) !important", color: "var(--ask-rail-ink) !important",
    })) + "\n}\n\n";
  // The named parts (surface-tokens.json "parts"): derived tokens again on each, so a part's own scale or density re-resolves inside it; the part's depth; every line icon's stroke.
  const parts = Object.values(surface.parts);
  const anyOf = (selectors) => `:is(${selectors.join(", ")})`;
  const depth = ["raised", "control"].map((level) => [level, parts.filter((part) => part.shadow === level).map((part) => part.selector)]).filter(([, selectors]) => selectors.length);
  const strokes = surface.icons.strokes.map((width) => `svg[stroke-width="${width}"]:not(.rich-diagram svg),\nsvg :is(path, circle, line)[stroke-width="${width}"]:not(.rich-diagram *) {\n  stroke-width: calc(${width} * var(--icon-weight));\n}\n`);
  const surfaceRules = `/* Parts: a theme may set any knob on one of these (surface-tokens.json "parts"). */\n${plain(anyOf(parts.map((part) => part.selector)), derived)}\n`
    + depth.map(([level, selectors]) => plain(anyOf(selectors), { "box-shadow": `var(--shadow-${level})` })).join("")
    + `\n/* Line icons: the stroke each icon's markup names, times the theme's icon weight (lint-markup refuses a value not listed). */\n${strokes.join("")}\n`;
  const output = "/* Generated by hub-web/scripts/generate-tokens.mjs. Do not edit.\n * Source: hub-web/design-tokens.json (Strata colour, radius, elevation) + docs/design/design-tokens.json (type, space, motion).\n */\n\n"
    + rails
    + plain("html", { ...statusVars, ...roleVars(colourways[0]) })
    + colourways.slice(1).map((key) => plain(`html[data-colourway="${key}"]`, roleVars(key))).join("") + "\n"
    + plain("html", motion)
    + "@media (prefers-reduced-motion: reduce) {\n" + indent(plain("html", { "--motion-chrome": "0ms", "--motion-reveal": "0ms" })) + "\n}\n\n"
    + block(":root", light)
    + "\n@media (prefers-color-scheme: dark) {\n" + indent(block(":root", dark)) + "\n}\n\n"
    + block('html[data-scheme="light"]', light, "light") + "\n"
    + block('html[data-scheme="dark"]', dark, "dark") + "\n"
    + surfaceRules
    + "@media (max-width: 53rem), (max-height: 30rem) and (pointer: coarse) {\n" + indent(plain(":root, html:root[data-scheme]", { "--conversation-rail-width": "374px" })) + "\n}\n\n"
    + accentBlocks + "\n"
    // Dialog inputs are not wells: the pairing fields are --panel fields with a
    // --line-strong edge in both schemes (styles.css dialog input).
    + `${WELLS} {\n  color-scheme: dark;\n`
    + declarations(colours("dark")) + "\n}\n\n"
    + "@media print {\n"
    + indent(block(":root, html:root[data-scheme]", { ...colours("light"), ...thread("light"), "--bg-terminal": "var(--light-sunken)" }, "light")) + "\n"
    + machineAccents.map((set, index) => indent(plain(`.machine-accent-${index}, html[data-scheme] .machine-accent-${index}`, { "--accent": set.light }))).join("\n") + "\n"
    + indent(block(WELLS, colours("light"), "light")) + "\n}\n\n"
    + "@media (prefers-contrast: more) {\n" + indent(plain(":root, html:root[data-scheme]", {
      "--ink-mid": "color-mix(in srgb, var(--ink) 84%, var(--bg-panel))",
      "--text-mid": "color-mix(in srgb, var(--ink) 84%, var(--bg-panel))",
      "--line-subtle": "var(--line-strong)",
    })) + "\n}\n"
    + "@media (prefers-contrast: more), (prefers-reduced-transparency: reduce) {\n" + indent(plain(":root, html:root[data-scheme]", { "--tint-base": "var(--bg-panel)" })) + "\n}\n";
  if (values.check) {
    if (readFileSync(values.output, "utf8") !== output) throw new Error("Generated tokens.css has drifted; run npm run tokens and commit the result.");
  } else {
    writeFileSync(values.output, output);
  }
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
