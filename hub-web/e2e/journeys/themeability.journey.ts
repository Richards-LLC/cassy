import { expect, test, type Page } from "@playwright/test";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import probeTheme from "../../fixtures/probe-theme.json" with { type: "json" };
import { VIEW_NAMES } from "../../fixtures/fixture-names";
import { PARTS, describeOffences, exceptionName, exceptions, specimenLooks, stillExcused, transitional, unresponsive } from "./theme-probe";

// HUB-J10 step 16. Every view of the theme specimen page is rendered in the
// default look and in the probe theme (fixtures/probe-theme.json), in both
// schemes; an element that paints something and paints the same under the probe
// theme ignores the theme, and the test names it. Exceptions live in
// theme-probe-allowlist.json, each with a reason. The probe is red for any
// component a theme cannot reach yet: that is what it is for.

// One page load per look and view; the views share nothing, so they run apart.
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
        // A view that stops showing the part it stands for would pass for want of anything to compare.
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
  // The reported case: an unread badge painted from a fixed colour instead of the theme's.
  const plant = ".conversation-unread { background: #226845 !important; }";
  const base = await specimenLooks(page, specimenUrl("theme-specimen", "light", false), false, plant);
  const themed = await specimenLooks(page, specimenUrl("theme-specimen", "light", true), true, plant);
  const named = await describeOffences(page, unresponsive(base, themed, true));
  expect(named.filter(line => /conversation-unread.*background/.test(line))).not.toEqual([]);
});

test("HUB-J10 a part's own knob reaches that part's elements and no others", async ({ page }) => {
  await specimenLooks(page, specimenUrl("theme-specimen", "light", true), true);
  const radii = await page.evaluate(() => ({
    badge: getComputedStyle(document.querySelector(".conversation-unread")!).borderRadius,
    field: getComputedStyle(document.querySelector(".conversation-search input")!).borderRadius,
  }));
  expect(radii, "the unread badge takes its part's tag radius; a field keeps the surface's").toEqual({ badge: "2px", field: "16px" });
});

// cas-c89b: the probe theme gives every part a skin (a wash and enter and hover motion). Each part must wear it,
// and must fade instead of moving under reduced motion and the calm switch.
type Worn = [part: string, worn: { image: string; animation: string } | null][];
const wear = (page: Page, parts: [string, string][]) => page.evaluate(entries => entries.map(([part, selector]) => {
  // Not `opacityProperty`: a fade starts at opacity 0, and the part is still there.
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

    // Each setting is in force from the load: a menu or the firework rebuilds itself when it changes under them.
    await page.emulateMedia({ reducedMotion: "reduce" });
    await specimenLooks(page, url, true);
    // The release firework does not play for a reader who prefers reduced motion (firework-show), so there is no part to skin.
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

// An entry that excuses an element until a task fixes it must go when it does: render its view with the
// excuses off and require the element still to ignore the theme.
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
  // Once the surface table has landed, a knob or a part it adds must reach the probe and the specimen.
  const path = fileURLToPath(new URL("../../surface-tokens.json", import.meta.url));
  if (!existsSync(path)) return;
  const table = JSON.parse(readFileSync(path, "utf8")) as { knobs: Record<string, unknown>; parts: Record<string, { selector: string; view?: string }> };
  const turned = Object.keys((probeTheme as { surface?: Record<string, unknown> }).surface ?? {});
  expect(Object.keys(table.knobs).filter(knob => !turned.includes(knob)), "surface knobs fixtures/probe-theme.json leaves at their default").toEqual([]);
  expect(Object.fromEntries(Object.entries(PARTS).map(([part, { selector, view }]) => [part, [selector, view]])), "PARTS in theme-probe.ts and the `parts` of surface-tokens.json (a part with no view is on the specimen)").toEqual(
    Object.fromEntries(Object.entries(table.parts).map(([part, { selector, view }]) => [part, [selector, view ?? "theme-specimen"]])));
});
