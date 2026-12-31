import { expect, test, type Page } from "@playwright/test";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import probeTheme from "../../fixtures/probe-theme.json" with { type: "json" };
import { VIEW_NAMES } from "../../fixtures/fixture-names";
import { FOREST } from "./theme-double";
import { PARTS, describeOffences, exceptionName, exceptions, specimenLooks, stillExcused, transitional, unresponsive } from "./theme-probe";


test.describe.configure({ mode: "parallel" });

const SCHEMES = ["light", "dark"] as const;
const specimenUrl = (view: string, scheme: string, themed: boolean) => `theme-specimen.html?view=${view}&scheme=${scheme}${themed ? "&theme=served" : "&chip=1"}`;

for (const view of VIEW_NAMES) {
  test(`HUB-J10 every element of ${view} follows an agent's theme`, async ({ page }) => {
    const ignored: string[] = [];
    for (const scheme of SCHEMES) {
      const base = await specimenLooks(page, specimenUrl(view, scheme, false), false);
      const themed = await specimenLooks(page, specimenUrl(view, scheme, true), true);
      if (scheme === "light") {
        for (const [part, { selector, view: shown }] of Object.entries(PARTS)) {
          if (shown !== view) continue;
          const visible = await page.evaluate(sel => [...document.querySelectorAll(sel)].some(element =>
            element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) && element.getBoundingClientRect().height > 0), selector);
          expect(visible, `${view} shows no visible ${part} (${selector})`).toBe(true);
        }
      }
      ignored.push(...(await describeOffences(page, unresponsive(base, themed))).map(line => `${scheme}: ${line}`));
    }
    expect(ignored, `elements of ${view} that paint the same under the probe theme`).toEqual([]);
  });
}

test("HUB-J10 the probe names an element that keeps its own colour", async ({ page }) => {
  const plant = ".conversation-unread { background: #226845 !important; }";
  const base = await specimenLooks(page, specimenUrl("theme-specimen", "light", false), false, plant);
  const themed = await specimenLooks(page, specimenUrl("theme-specimen", "light", true), true, plant);
  const named = await describeOffences(page, unresponsive(base, themed, true));
  expect(named.filter(line => /conversation-unread.*background/.test(line))).not.toEqual([]);
});

test("HUB-J10 progress and work text brings its own field over a theme's backdrop, and the preview measures it (cas-3e43d58e)", async ({ page }) => {
  // The backdrop is the far pole of the scheme, as daylight is behind a dark page.
  const css = 'html .conversation-shell { background: #FFFFFF !important; } html[data-scheme="light"] .conversation-shell { background: #000000 !important; }';
  await page.route("**/preview-theme.json", route => route.fulfill({ json: { ...FOREST, css } }));
  // The two views every preview of a free-painting theme measures: a line that leaves the screen leaves the check.
  const shown = Object.entries({
    "theme-specimen": [".turn.you .bub p", ".turn:not(.you) .bub p", ".markdown-link", ".syntax-keyword", ".obj.t-a p", ".chip", ".turn > time"],
    "conversation-show-work": [".turn.you .bub p", ".bub.progress p", ".work-summary > span", ".work-time", ".work-row-text", ".work-row-failed", ".work-record", ".turn > time"],
  });
  for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
    await page.setViewportSize(viewport);
    for (const scheme of SCHEMES) for (const [view, rows] of shown) {
      await page.goto(`${specimenUrl(view, scheme, true)}&check=ink`);
      await page.waitForFunction(() => document.documentElement.dataset.themeSpecimen === "ready");
      const unsafe = await page.evaluate(selectors => {
        const luminance = (color: string) => color.match(/[\d.]+/g)!.slice(0, 3).map(Number).map(part => part / 255)
          .map(part => part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4)
          .reduce((sum, part, index) => sum + part * [0.2126, 0.7152, 0.0722][index]!, 0);
        const probes = document.documentElement.dataset.themeProbes!.split("|").slice(1).map(probe => probe.split(" ").map(Number));
        return selectors.flatMap(selector => {
          const line = document.querySelector<HTMLElement>(`.thread ${selector}`)!;
          const measured = [...document.querySelectorAll(`.thread ${selector}`)].map(match => match.getBoundingClientRect()).some(box => probes.some(([left, top, width, height]) => left! + width! / 2 > box.left && left! + width! / 2 < box.right && top! + height! / 2 > box.top && top! + height! / 2 < box.bottom));
          let field: Element = line;
          while (getComputedStyle(field).backgroundColor === "rgba(0, 0, 0, 0)") field = field.parentElement!;
          const [low, high] = [luminance(getComputedStyle(line).color), luminance(getComputedStyle(field).backgroundColor)].sort((a, b) => a - b);
          const ratio = (high! + 0.05) / (low! + 0.05);
          return measured && ratio >= 4.5 ? [] : [`${selector}: ${measured ? `${ratio.toFixed(2)}:1` : "not measured"}`];
        });
      }, rows);
      expect(unsafe, `${view} ${viewport.width}px ${scheme}`).toEqual([]);
    }
  }
});

test("HUB-J10 a part's own knob reaches that part's elements and no others", async ({ page }) => {
  await specimenLooks(page, specimenUrl("theme-specimen", "light", true), true);
  const radii = await page.evaluate(() => ({
    badge: getComputedStyle(document.querySelector(".conversation-unread")!).borderRadius,
    field: getComputedStyle(document.querySelector(".conversation-search input")!).borderRadius,
  }));
  expect(radii, "the unread badge takes its part's tag radius; a field keeps the surface's").toEqual({ badge: "2px", field: "16px" });
});

type Worn = [part: string, worn: { image: string; animation: string } | null][];
const wear = (page: Page, parts: [string, string][]) => page.evaluate(entries => entries.map(([part, selector]) => {
  const element = [...document.querySelectorAll(selector)].find(match =>
    match.checkVisibility({ visibilityProperty: true }) && match.getBoundingClientRect().height > 0);
  const style = element && getComputedStyle(element);
  return [part, style ? { image: style.backgroundImage, animation: style.animationName } : null];
}), parts) as Promise<Worn>;

for (const view of new Set(Object.values(PARTS).map(({ view: shown }) => shown))) {
  test(`HUB-J10 every skinned part of ${view} wears its skin, and fades under reduced motion and calm`, async ({ page }) => {
    const url = specimenUrl(view, "light", true);
    await specimenLooks(page, url, true);
    const parts = Object.entries(PARTS).filter(([, { view: shown }]) => shown === view).map(([part, { selector }]): [string, string] => [part, selector]);
    const slug = (part: string) => part.replace(/\./g, "-");
    const names = (worn: Worn) => worn.map(([part, now]) => [part, now?.animation.split(", ")[0]]);
    const painted = (worn: Worn) => worn.filter(([, now]) => !now?.image.includes("linear-gradient")).map(([part]) => part);

    const moving = await wear(page, parts);
    expect(painted(moving), `parts of ${view} that do not paint their skin's gradient`).toEqual([]);
    expect(names(moving), "each part plays its enter moment").toEqual(parts.map(([part]) => [part, `sk-${slug(part)}-enter`]));

    await page.emulateMedia({ reducedMotion: "reduce" });
    await specimenLooks(page, url, true);
    const shown = parts.filter(([part]) => part !== "release-firework");
    const reduced = await wear(page, shown);
    expect(painted(reduced), "reduced motion keeps the paint").toEqual([]);
    expect(names(reduced), "reduced motion replaces the enter moment with a fade").toEqual(shown.map(([part]) => [part, "skin-fade"]));

    await page.emulateMedia({ reducedMotion: "no-preference" });
    await specimenLooks(page, `${url}&calm=on`, true);
    const calm = await wear(page, parts);
    expect(names(calm), "the calm switch replaces the enter moment with a fade").toEqual(parts.map(([part]) => [part, "skin-fade"]));
  });
}

test("HUB-J10 a skin Commander cannot use leaves its part on the global look, and forced colours paint no skin", async ({ page }) => {
  const broken = { ...probeTheme, parts: { ...probeTheme.parts, button: { "radius.pill": 8, skin: { fill: { gradient: { kind: "linear", stops: [{ at: 0, color: "red" }, { at: 100, color: "blue" }] } } } } } };
  await page.route("**/preview-theme.json", route => route.fulfill({ json: broken }));
  await page.goto(specimenUrl("theme-specimen", "light", true));
  await page.waitForFunction(() => document.documentElement.dataset.themeSpecimen === "ready");
  const read = () => page.evaluate(() => Object.fromEntries([".btn", ".conversation-row"].map(selector => {
    const style = getComputedStyle(document.querySelector(selector)!);
    return [selector, { image: style.backgroundImage, animation: style.animationName }];
  })));
  const worn = await read();
  expect(worn[".btn"], "the part with the broken skin keeps no skin").toEqual({ image: "none", animation: "none" });
  expect(worn[".conversation-row"].image, "the other parts keep theirs").toContain("linear-gradient");
  await page.emulateMedia({ forcedColors: "active" });
  expect((await read())[".conversation-row"].image, "forced colours paint no skin").not.toContain("linear-gradient");
});

for (const view of new Set(transitional.map(entry => entry.view))) {
  test(`HUB-J10 the excuses for ${view} are still needed`, async ({ page }) => {
    const base = await specimenLooks(page, specimenUrl(view!, "light", false), false);
    const themed = await specimenLooks(page, specimenUrl(view!, "light", true), true);
    const needed = stillExcused(base, themed);
    expect(transitional.filter(entry => entry.view === view && !needed.includes(entry)).map(entry => `${entry.selector} (${entry.until})`),
      `delete these entries from theme-probe-allowlist.json: the task that fixed them has landed`).toEqual([]);
  });
}

test("HUB-J10 the probe theme turns every knob and the allowlist gives a reason for each exception", async () => {
  expect(exceptions.filter(entry => !entry.reason.trim()).map(exceptionName), "allowlist entries without a reason").toEqual([]);
  expect(new Set(exceptions.map(exceptionName)).size, "an allowlist selector appears twice").toBe(exceptions.length);
  expect(transitional.filter(entry => !entry.view).map(entry => entry.selector), "transitional entries without the view that shows them").toEqual([]);
  const path = fileURLToPath(new URL("../../surface-tokens.json", import.meta.url));
  if (!existsSync(path)) return;
  const table = JSON.parse(readFileSync(path, "utf8")) as { knobs: Record<string, unknown>; parts: Record<string, { selector: string; view?: string }> };
  const turned = Object.keys((probeTheme as { surface?: Record<string, unknown> }).surface ?? {});
  expect(Object.keys(table.knobs).filter(knob => !turned.includes(knob)), "surface knobs fixtures/probe-theme.json leaves at their default").toEqual([]);
  expect(Object.fromEntries(Object.entries(PARTS).map(([part, { selector, view }]) => [part, [selector, view]])), "PARTS in theme-probe.ts and the `parts` of surface-tokens.json (a part with no view is on the specimen)").toEqual(
    Object.fromEntries(Object.entries(table.parts).map(([part, { selector, view }]) => [part, [selector, view ?? "theme-specimen"]])));
});
