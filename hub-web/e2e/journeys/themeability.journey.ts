import { expect, test } from "@playwright/test";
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
  const table = JSON.parse(readFileSync(path, "utf8")) as { knobs: Record<string, unknown>; parts: Record<string, { selector: string }> };
  const turned = Object.keys((probeTheme as { surface?: Record<string, unknown> }).surface ?? {});
  expect(Object.keys(table.knobs).filter(knob => !turned.includes(knob)), "surface knobs fixtures/probe-theme.json leaves at their default").toEqual([]);
  expect(Object.fromEntries(Object.entries(PARTS).map(([part, { selector }]) => [part, selector])), "PARTS in theme-probe.ts and the `parts` of surface-tokens.json").toEqual(
    Object.fromEntries(Object.entries(table.parts).map(([part, { selector }]) => [part, selector])));
});
