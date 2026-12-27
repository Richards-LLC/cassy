// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, expect, it, vi } from "vitest";
import { DEFAULT_LOOK, ThemeController, parseThemeState, themeProperties, type AppliedTheme, type SolvedTheme, type ThemeHost } from "./theme";
import { stubSceneChannels } from "../test/scene-channel";
import { paintThemeChip } from "./theme-chip";
import { COLOURWAYS } from "./scheme";
import { allowedProperty, customActive, paintCustom, restoreCustom, ROLES, type Role } from "./theme-paint";

const root = document.documentElement;
const roles = (hex: string) => Object.fromEntries(ROLES.map(role => [role, hex])) as Record<Role, string>;
const solved = (name: string, hex: string): SolvedTheme => ({
  solver: 1, name, light: roles(hex), dark: roles(hex), radius: { container: 12, control: 8, tag: 4 },
  shadow: "soft", motion: { pace: "brisk", easing: "gentle", effects: ["crossfade"] },
});
const applied = (id: string, hex: string, set_at: string): AppliedTheme => ({ id, choice: { custom: solved(id, hex) }, author: { name: "agile-hawk-33", role: "supervisor" }, intent: "mood", set_at });
const hubState = (revision: number, current: AppliedTheme | null) => ({
  revision, set_at: current?.set_at ?? null, current, owner: "open", mood_themes: true, last_mood_set_at: null, history: current ? [current] : [],
});
const EARLY = "2026-12-06T10:00:00.123456789Z", LATE = "2026-12-06T11:00:00.123456789Z";

/** A host over canned machine states; with `down` its writes reject, as a machine that stopped answering does. */
function fakeHost(states: Record<string, unknown>) {
  const calls: string[] = [];
  const control = { down: false };
  const write = async (call: string, hub: string) => { calls.push(`${call} ${hub}`); if (control.down) throw new Error("unreachable"); return states[hub]; };
  const host: ThemeHost = {
    hubs: () => Object.keys(states),
    read: async hub => { calls.push(`read ${hub}`); return states[hub]; },
    image: async (hub, id) => { calls.push(`image ${hub} ${id}`); return new Blob(); },
    scene: async (hub, id) => { calls.push(`scene ${hub} ${id}`); return `https://${hub}.test/v1/scenes/t/${id}/wrapper`; },
    write: (hub, body) => write(`write ${JSON.stringify(body)}`, hub),
    revert: (hub, to) => write(`revert ${to}`, hub),
    library: async () => ({ themes: [] }),
    libraryChoice: (hub, body) => write(`library ${JSON.stringify(body)}`, hub),
    libraryThumbnail: async () => undefined,
  };
  return { host, calls, states, control };
}

afterEach(() => {
  paintCustom(undefined);
  localStorage.clear();
  root.removeAttribute("style");
  for (const name of ["theme", "colourway", "scheme"]) delete root.dataset[name];
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("reads the hub's nanosecond state strictly and turns a solved theme into allow-listed properties only", () => {
  expect(parseThemeState(hubState(3, applied("night", "#102030", EARLY)))?.current?.id).toBe("night");
  const props = themeProperties(solved("night", "#102030"));
  expect(Object.keys(props).length).toBe(ROLES.length * 2 + 8);
  expect(Object.entries(props).every(([name, value]) => allowedProperty(name, value))).toBe(true);

  const badColour = applied("night", "#102030", EARLY);
  (badColour.choice as { custom: SolvedTheme }).custom.light.ink = "url(https://x.test/a.png)";
  expect(parseThemeState(hubState(3, badColour))).toBeUndefined();
  expect(parseThemeState({ ...hubState(3, null), owner: "nobody" })).toBeUndefined();
});

it("carries a theme's surface and parts through the hub's state and refuses a bad knob or an unknown part", () => {
  const withSurface = (extra: Record<string, unknown>) => applied("night", "#102030", EARLY) && { ...applied("night", "#102030", EARLY), choice: { custom: { ...solved("night", "#102030"), ...extra } } };
  const surface = { "type.scale": 1.2, "border.style": "dotted" }, parts = { "badge.unread": { "radius.tag": 4 } };
  const current = parseThemeState(hubState(3, withSurface({ surface, parts })))?.current?.choice;
  expect(current && "custom" in current ? [current.custom.surface, current.custom.parts] : undefined).toEqual([surface, parts]);
  const props = themeProperties({ ...solved("night", "#102030"), surface: { ...surface, "radius.container": 0 }, motion: { pace: "still", easing: "standard", effects: [] } });
  expect([props["--type-scale"], props["--line-style"], props["--radius-container"]]).toEqual(["1.2", "dotted", "0px"]);
  expect(Object.entries(props).every(([name, value]) => allowedProperty(name, value))).toBe(true);
  const still = themeProperties({ ...solved("night", "#102030"), surface: { "motion.reveal": 800 }, motion: { pace: "still", easing: "standard", effects: [] } });
  expect(still["--theme-motion-reveal"]).toBe("0ms");
  for (const bad of [{ surface: { "type.scale": 0.5 } }, { surface: { "nope": 1 } }, { parts: { "no.such.part": {} } }, { parts: { button: { "motion.chrome": 100 } } }, { parts: ["button"] }]) {
    expect(parseThemeState(hubState(3, withSurface(bad))), JSON.stringify(bad)).toBeUndefined();
  }
});

it("applies each revision once and lets the newest set_at across machines win", async () => {
  const { host, calls } = fakeHost({ a: hubState(1, applied("older", "#111111", EARLY)), b: hubState(1, applied("newer", "#222222", LATE)) });
  const stores = vi.spyOn(Storage.prototype, "setItem");
  const themes = new ThemeController(host);
  await themes.sync("a");
  await themes.sync("b");
  expect(root.style.getPropertyValue("--light-canvas")).toBe("#222222");
  // The same revision announced again is not read, and not painted, again.
  await themes.sync("b", { revision: 1 });
  await themes.sync("a", { revision: 1 });
  expect(calls).toEqual(["read a", "read b"]);
  expect(stores.mock.calls.filter(([key]) => key === "commander.theme").length).toBe(2);
  expect(themes.snapshot().look?.id).toBe("newer");
});

it("keeps a theme's CSS for the next boot and fetches its backgrounds from the machine that holds the theme", async () => {
  const css = ".conversation-shell { background-image: var(--theme-background-image); }";
  const waves = applied("waves", "#222222", LATE);
  Object.assign((waves.choice as { custom: SolvedTheme }).custom, { css, background: { light: { id: "0123456789abcdef", media_type: "image/webp" }, dark: { id: "fedcba9876543210", media_type: "image/png" } } });
  const { host, calls } = fakeHost({ a: hubState(1, applied("older", "#111111", EARLY)), b: hubState(1, waves) });
  const image = host.image;
  let failing = true;
  host.image = async (hub, id) => { const blob = await image(hub, id); if (failing && id === "fedcba9876543210") throw new Error("HTTP 500"); return blob; };
  // jsdom has no object URLs.
  let made = 0;
  Object.assign(URL, { createObjectURL: () => `blob:waves-${++made}`, revokeObjectURL: () => undefined });
  const themes = new ThemeController(host);
  await themes.sync("a");
  await themes.sync("b");
  const shown = () => ["light", "dark"].map(scheme => root.style.getPropertyValue(`--theme-background-image-${scheme}`));
  await vi.waitFor(() => expect(calls).toContain("image b fedcba9876543210"));
  await new Promise(resolve => setTimeout(resolve));
  expect(shown(), "one failed half shows neither").toEqual(["", ""]);
  failing = false;
  await themes.sync("b");
  await vi.waitFor(() => expect(shown()).toEqual(['url("blob:waves-1")', 'url("blob:waves-2")']));
  expect(calls.filter(call => call.startsWith("image"))).toEqual(Array(2).fill(["image b 0123456789abcdef", "image b fedcba9876543210"]).flat());
  await themes.sync("b");
  expect(calls.filter(call => call.startsWith("image")), "a loaded pair is not fetched again").toHaveLength(4);
  expect(JSON.parse(localStorage.getItem("commander.theme.css")!)).toEqual({ css, still: false });

  const halfPair = structuredClone(waves);
  Object.assign((halfPair.choice as { custom: SolvedTheme }).custom, { background: { light: { id: "0123456789abcdef", media_type: "image/webp" } } });
  expect(parseThemeState(hubState(2, halfPair))).toBeUndefined();
  (waves.choice as { custom: SolvedTheme }).custom.css = "a".repeat(100_001);
  expect(parseThemeState(hubState(2, waves))).toBeUndefined();
});

it("restores the default at once when the machine cannot be told, and its older agent theme cannot undo it", async () => {
  const { host, calls, states, control } = fakeHost({ a: hubState(1, applied("night", "#111111", EARLY)) });
  const themes = new ThemeController(host);
  await themes.sync("a");
  expect(root.dataset.theme).toBe("custom");

  control.down = true;
  await themes.restoreDefault();
  expect(root.dataset.theme).toBeUndefined();
  expect(root.dataset.colourway).toBeUndefined();
  expect(localStorage.getItem("commander.theme")).toBeNull();

  // The machine comes back still holding its older theme: the shortcut is the newer choice.
  states.a = hubState(2, applied("night", "#111111", EARLY));
  await themes.sync("a", { revision: 2 });
  expect(root.dataset.theme).toBeUndefined();
  expect(calls.filter(call => call.startsWith("revert default"))).toEqual(["revert default a", "revert default a"]);
});

it("offers Revert for a first agent theme, which the machine reverts to the default, but not for the default alone", async () => {
  const slate: AppliedTheme = { id: "colourway:slate", choice: { colourway: "slate" }, author: { name: "operator", role: "operator" }, intent: "manual", set_at: EARLY };
  const { host, states } = fakeHost({ a: hubState(1, applied("night", "#111111", EARLY)) });
  const themes = new ThemeController(host);
  await themes.sync("a");
  expect(themes.snapshot().canRevert).toBe(true);

  states.a = hubState(2, slate);
  await themes.sync("a", { revision: 2 });
  expect(themes.snapshot().canRevert).toBe(false);
});

it("boots the cached theme through theme-bootstrap.js exactly as theme-paint.ts restores it", () => {
  const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "theme-bootstrap.js"), "utf8");
  const valid = themeProperties(solved("night", "#102030"));
  const extreme = themeProperties({ ...solved("night", "#102030"), surface: { "radius.pill": 0, "border.width": 3, "border.style": "dashed", "type.scale": 1.25, "type.weight.semibold": 800, "type.tracking": -0.01, "type.display": "typewriter", "type.ui": "Comic Sans MS, cursive", "density": 0.9, "shadow.raised": "hard", "shadow.control": "firm", "icon.weight": 1.5, "motion.chrome": 0 } });
  const inputs = [valid, { ...valid, "--evil": "1px" }, { ...valid, "--light-ink": "red" }, { ...valid, "--shadow-overlay": "0 0 0 url(x)" },
    extreme, { ...extreme, "--line-style": "groove" }, { ...extreme, "--font-ui": "Inter; background: url(x)" }, { ...extreme, "--shadow-raised": "0 0 9px red" },
    { ...extreme, "--type-scale": "1.2.3" }, { ...extreme, "--weight-medium": "850" }, { ...extreme, "--font-display": '"a", "b", "c", "d", "e", "f", "g", var(--font-ui)' }];
  const clear = () => { paintCustom(undefined); root.removeAttribute("style"); delete root.dataset.theme; };
  for (const cache of inputs) {
    clear();
    localStorage.setItem("commander.theme", JSON.stringify(cache));
    const viaModule = { cssText: (restoreCustom(), root.style.cssText), custom: customActive() };
    clear();
    localStorage.setItem("commander.theme", JSON.stringify(cache));
    new Function(source)();
    expect({ cssText: root.style.cssText, custom: root.dataset.theme === "custom" }).toEqual(viaModule);
    expect(root.style.cssText).not.toContain("--evil");
  }
});

it("names an operator's pick \"you\" in the header chip and an unset look \"default\" (cas-ada6)", () => {
  const chip = document.createElement("div");
  const picked: AppliedTheme = { id: "moss", choice: { colourway: "moss" }, author: { name: "operator", role: "operator" }, intent: "manual", set_at: EARLY };
  paintThemeChip(chip, picked, { open: () => {} });
  expect(chip.hidden).toBe(false);
  expect(chip.textContent).toContain("Moss");
  expect(chip.querySelector(".theme-chip-by")?.textContent).toBe("you · manual");
  for (const unset of [undefined, DEFAULT_LOOK]) {
    paintThemeChip(chip, unset, { open: () => {} });
    expect(chip.hidden).toBe(false);
    expect(chip.querySelector(".theme-chip-by")?.textContent).toBe("default");
  }
});

it("puts a theme's scene behind the panels, and any other look, Revert included, takes it away", async () => {
  const channels = stubSceneChannels();
  const dusk = applied("dusk", "#222222", LATE);
  const scene = "<!doctype html><title>dusk</title>";
  Object.assign((dusk.choice as { custom: SolvedTheme }).custom, { scene, scene_assets: { mesh: { id: "1234567890abcdef", media_type: "application/octet-stream", bytes: 14 } } });
  expect(parseThemeState(hubState(1, dusk))?.current?.choice).toMatchObject({ custom: { scene, hasSceneAssets: true } });
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: () => undefined, removeEventListener: () => undefined }));
  const { host, calls } = fakeHost({ a: hubState(1, dusk) });
  const themes = new ThemeController(host);
  themes.setSceneNeedsYou(2);
  await themes.sync("a");
  await vi.waitFor(() => expect(document.querySelector("iframe.scene-frame")?.getAttribute("src")).toBe("https://a.test/v1/scenes/t/dusk/wrapper"));
  expect(calls).toContain("scene a dusk");

  // A scene that navigates itself is taken away and the header says so, until the look changes.
  const frame = document.querySelector<HTMLIFrameElement>("iframe.scene-frame")!;
  const hello = vi.spyOn(frame.contentWindow!, "postMessage").mockImplementation(() => {});
  frame.dispatchEvent(new Event("load"));
  expect(hello).toHaveBeenCalledOnce();
  const post = channels[0]!.port1.postMessage;
  expect(post).toHaveBeenCalledWith({ scene: "signal", version: 1, type: "needs-you", count: 2 });
  themes.setSceneNeedsYou(0);
  expect(post).toHaveBeenLastCalledWith({ scene: "signal", version: 1, type: "needs-you", count: 0 });
  const epics = (at: string | null) => [{ id: "private-epic", progress: { total: 2, merged: at ? 1 : 0, last_merged_at: at, merges_per_hour: 0 } }];
  themes.observeSceneMerges("a", epics(EARLY), []);
  post.mockClear();
  themes.observeSceneMerges("a", epics(EARLY), []);
  themes.observeSceneMerges("a", epics(LATE), []);
  themes.observeSceneMerges("a", epics(EARLY), []);
  themes.observeSceneMerges("a", epics(LATE), []);
  expect(post.mock.calls).toEqual([[{ scene: "signal", version: 1, type: "merge-landed" }]]);
  post.mockClear();
  themes.observeSceneMerges("a", [], [{ id: "standalone" }]);
  themes.observeSceneMerges("a", [], [{ id: "standalone", delivery_state: "merged" }]);
  themes.observeSceneMerges("a", [], [{ id: "standalone", delivery_state: "merged" }]);
  expect(post.mock.calls).toEqual([[{ scene: "signal", version: 1, type: "merge-landed" }]]);
  post.mockClear();
  themes.observeSceneMerges("a", [], Array.from({ length: 1024 }, (_, i) => ({ id: `departed-${i}` })));
  themes.observeSceneMerges("a", [], [{ id: "standalone", delivery_state: "merged" }]);
  expect(post).not.toHaveBeenCalled(); // Evicted receipts seed silently on reappearance.
  frame.dispatchEvent(new Event("load"));
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
  expect(themes.snapshot().scenePaused).toBe(true);

  await themes.chooseColourway(COLOURWAYS[0].key);
  expect(themes.snapshot().scenePaused).toBe(false);
  expect(document.querySelector("iframe.scene-frame")).toBeNull();
});
