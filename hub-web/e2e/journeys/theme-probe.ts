// cas-8137: the themeability probe. Renders the theme specimen under the default
// look and under fixtures/probe-theme.json (a theme that changes every colour
// role, every radius and the overlay shadow), then compares what each visible
// element paints. An element that paints a colour, a fill, a border, a radius,
// a shadow or a typeface in the default look and paints the same one under the
// probe theme ignores the theme, and is named by selector. The only exceptions
// are the entries of theme-probe-allowlist.json, each with its reason.
import type { Page } from "@playwright/test";
import allowlist from "../../theme-probe-allowlist.json" with { type: "json" };
import probeTheme from "../../fixtures/probe-theme.json" with { type: "json" };

const SIDES = ["Top", "Right", "Bottom", "Left"] as const;
export const GROUPS = ["color", "background", "border", "radius", "font", "shadow"] as const;
type Group = typeof GROUPS[number];

interface Look {
  tag: string;
  own: boolean;
  color: string;
  font: string;
  fill: string;
  stroke: string;
  background: string;
  borders: string[];
  radius: string;
  shadow: string;
  /** Indexes of the allowlist entries whose selector matches this element. */
  allowed: number[];
}

export const exceptions = allowlist.entries as ReadonlyArray<{ selector: string; reason: string; properties?: readonly Group[] }>;

/** Reads every visible element's painted look; runs in the page. The result lines up with document order. */
function readLooks(selectors: string[]): (Look | null)[] {
  const sides = ["Top", "Right", "Bottom", "Left"] as const;
  const clear = (colour: string) => colour === "transparent" || /^(?:rgba?|color)\(.*(?:,\s*0|\/\s*0%?)\)$/.test(colour);
  return [...document.querySelectorAll("*")].map((element): Look | null => {
    if (!element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) || element.closest("head")) return null;
    const style = getComputedStyle(element);
    const own = [...element.childNodes].some(node => node.nodeType === Node.TEXT_NODE && /\S/.test(node.nodeValue ?? ""))
      || (element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement) && element.value !== "";
    const shape = element instanceof SVGElement && /^(?:path|rect|circle|ellipse|line|polyline|polygon|text|use)$/.test(element.localName);
    // A gradient is as themed as its stops.
    const paint = (value: string) => {
      const target = /^url\("?#([^")]+)"?\)/.exec(value)?.[1];
      const stops = target ? [...(document.getElementById(target)?.querySelectorAll("stop") ?? [])].map(stop => getComputedStyle(stop).stopColor) : [];
      return stops.length ? `${value} ${stops.join(" ")}` : value;
    };
    const gradient = style.backgroundImage.includes("gradient") ? style.backgroundImage : "";
    return {
      tag: element.tagName,
      own,
      color: own && !clear(style.color) ? style.color : "",
      font: own ? style.fontFamily : "",
      fill: shape && style.fill !== "none" ? paint(style.fill) : "",
      stroke: shape && style.stroke !== "none" ? paint(style.stroke) : "",
      background: clear(style.backgroundColor) && !gradient ? "" : `${style.backgroundColor} ${gradient}`,
      borders: sides.map(side => {
        const edge = style[`border${side}Style` as "borderTopStyle"], width = parseFloat(style[`border${side}Width` as "borderTopWidth"]);
        const colour = style[`border${side}Color` as "borderTopColor"];
        return edge === "none" || edge === "hidden" || !(width > 0) || clear(colour) ? "" : colour;
      }),
      radius: style.borderRadius,
      shadow: style.boxShadow,
      allowed: selectors.flatMap((selector, index) => element.matches(selector) ? [index] : []),
    };
  });
}

/** Unique CSS selectors and a text label for the elements at these document positions; runs in the page. */
function nameElements(indexes: number[]): { selector: string; label: string }[] {
  const all = [...document.querySelectorAll("*")];
  const describe = (element: Element) =>
    element.tagName.toLowerCase() + (element.id ? `#${CSS.escape(element.id)}` : "") + [...element.classList].map(name => `.${CSS.escape(name)}`).join("");
  return indexes.map(index => {
    const element = all[index];
    const parts: string[] = [];
    for (let current: Element | null = element; current && current !== document.documentElement; current = current.parentElement) {
      let part = describe(current);
      const siblings = [...(current.parentElement?.children ?? [])];
      if (siblings.filter(sibling => describe(sibling) === part).length > 1) part += `:nth-child(${siblings.indexOf(current) + 1})`;
      parts.unshift(part);
      if (current.id || document.querySelectorAll(parts.join(" > ")).length === 1) break;
    }
    return { selector: parts.join(" > ") || "html", label: (element.textContent ?? "").replace(/\s+/g, " ").trim().slice(0, 30) };
  });
}

/** The specimen at `url`, once its fonts and its DOM have settled: the looks of every visible element. */
export async function specimenLooks(page: Page, url: string, themed: boolean): Promise<(Look | null)[]> {
  await page.unroute("**/preview-theme.json");
  if (themed) await page.route("**/preview-theme.json", route => route.fulfill({ json: probeTheme }));
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.themeSpecimen !== undefined);
  const state = await page.evaluate(() => document.documentElement.dataset.themeSpecimen);
  if (state !== "ready") throw new Error(`the specimen did not render (themeSpecimen=${state}): ${await page.locator("#app").innerText()}`);
  await page.evaluate(async () => {
    await document.fonts.ready;
    // Late chunks (diagrams, highlighting) add elements; wait for the tree to stop changing.
    await new Promise<void>(resolve => {
      let timer = setTimeout(done, 400);
      const observer = new MutationObserver(() => { clearTimeout(timer); timer = setTimeout(done, 400); });
      observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      function done() { observer.disconnect(); resolve(); }
    });
  });
  for (const entry of exceptions) if (!entry.reason.trim()) throw new Error(`theme-probe-allowlist.json: "${entry.selector}" has no reason`);
  return page.evaluate(readLooks, exceptions.map(entry => entry.selector));
}

type Offence = { index: number; unchanged: string[] };

/** The elements that paint something in `base` and paint the same thing in `themed`. */
export function unresponsive(base: (Look | null)[], themed: (Look | null)[]): Offence[] {
  if (base.length !== themed.length || base.some((look, index) => look?.tag !== themed[index]?.tag)) {
    throw new Error("the specimen renders different elements under the probe theme; the comparison needs one tree");
  }
  const offences: Offence[] = [];
  base.forEach((a, index) => {
    const b = themed[index];
    if (!a || !b) return;
    const same = (group: Group, ...pairs: [string, string][]) =>
      pairs.filter(([was, now]) => was !== "" && was === now && !a.allowed.some(entry => !exceptions[entry].properties || exceptions[entry].properties!.includes(group)))
        .map(([, now]) => `${group} ${now}`);
    const painted = a.background !== "" || a.borders.some(Boolean) || a.shadow !== "none";
    const unchanged = [
      ...same("color", [a.color, b.color], [a.fill, b.fill], [a.stroke, b.stroke]),
      ...same("background", [a.background, b.background]),
      ...same("border", ...SIDES.map((_, side): [string, string] => [a.borders[side], b.borders[side]])),
      ...same("radius", [painted && /[1-9]/.test(a.radius) ? a.radius : "", b.radius]),
      ...same("font", [a.font, b.font]),
      ...same("shadow", [a.shadow === "none" ? "" : a.shadow, b.shadow]),
    ];
    if (unchanged.length) offences.push({ index, unchanged });
  });
  return offences;
}

/** One line per selector that ignored the theme, with what stayed the same. */
export async function describeOffences(page: Page, offences: Offence[]): Promise<string[]> {
  const names = await page.evaluate(nameElements, offences.map(offence => offence.index));
  return offences.map((offence, row) => `${names[row].selector}${names[row].label ? ` "${names[row].label}"` : ""}: ${offence.unchanged.join("; ")}`);
}
