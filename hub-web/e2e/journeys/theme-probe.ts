// cas-8137: the themeability probe. Renders the theme specimen under the default
// look and under fixtures/probe-theme.json (a theme that changes every colour
// role, every radius and the overlay shadow), then compares what each visible
// element paints. An element that paints a colour, a fill, a border, a radius,
// a shadow or a typeface in the default look and paints the same one under the
// probe theme ignores the theme, and is named by selector. The only exceptions
// are the entries of theme-probe-allowlist.json, each with its reason: an element
// by selector (provider marks, transcript colours) or a colour by token (the status
// colours, which no theme moves).
import type { Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import type { ViewName } from "../../fixtures/fixture-names";
import allowlist from "../../theme-probe-allowlist.json" with { type: "json" };
import { JOURNEY_NOW } from "./clock";
import fixtureTheme from "../../fixtures/probe-theme.json" with { type: "json" };

/** The theme the probe renders: the fixture, or the solved theme at the absolute path in CAS_PROBE_THEME, to probe a real theme. */
const probeTheme: object = process.env.CAS_PROBE_THEME ? JSON.parse(readFileSync(process.env.CAS_PROBE_THEME, "utf8")) : fixtureTheme;

const SIDES = ["Top", "Right", "Bottom", "Left"] as const;
const GROUPS = ["color", "background", "border", "radius", "font", "shadow"] as const;
type Group = typeof GROUPS[number];

interface Look {
  tag: string;
  own: boolean;
  color: string;
  font: string;
  fill: string;
  stroke: string;
  /** What a native radio, checkbox, range or progress bar is drawn in; `auto` is the browser's own blue. */
  accent: string;
  background: string;
  borders: string[];
  radius: string;
  shadow: string;
  /** Whether it paints a fill, a border or a shadow, held colours included. */
  painted: boolean;
  /** Indexes of the selector entries of the allowlist that match this element. */
  allowed: number[];
}

/**
 * An element by selector (`properties` limits what is excused), or a colour by token.
 * `until` names the task that makes the element follow the theme; `view` is the view
 * that shows it. The journey fails once the element does follow, so the entry cannot outlive its fix.
 */
type ByElement = { reason: string; selector: string; properties?: readonly Group[]; until?: string; view?: ViewName };
type Exception = ByElement | { reason: string; paints: readonly string[] };
export const exceptions = allowlist.entries as ReadonlyArray<Exception>;
export const exceptionName = (entry: Exception) => "selector" in entry ? entry.selector : entry.paints.join(", ");
const byElement = exceptions.filter((entry): entry is ByElement => "selector" in entry);
/** The entries that excuse an element until a named task fixes it. */
export const transitional = byElement.filter(entry => entry.until);
/** Custom properties (or colours) that no theme moves; a paint of exactly one of them is not compared. */
const heldTokens = exceptions.flatMap(entry => "paints" in entry ? entry.paints : []);

/**
 * The typeface and the pill radius are compared only once the probe theme turns
 * them (surface knobs `type.*` and `radius.pill`): until then no element could
 * follow, and the report would list every text node and every button.
 */
const surface = (probeTheme as { surface?: Record<string, unknown> }).surface ?? {};
const FONT_TURNED = ["type.ui", "type.mono", "type.display"].some(knob => knob in surface);
const PILL_TURNED = "radius.pill" in surface;

/** A radius a pixel token can move: a rounded corner, not a circle (a percentage) and not a pill unless pills are turned. */
function radiusFollowsTokens(radius: string): boolean {
  if (radius.includes("%")) return false;
  const px = Math.max(...radius.split(" ").map(parseFloat));
  return px >= 1 && (px < 99 || PILL_TURNED);
}

/**
 * The parts of Commander a theme may restyle, as slice 2's registry names them
 * (hub-web/surface-tokens.json `parts`), each with a view of the specimen page
 * that shows it. The journey fails when one stops being visible there, and when
 * the registry and this table disagree.
 */
export const PARTS: Readonly<Record<string, { selector: string; view: ViewName }>> = {
  "list": { selector: ".conversation-sidebar", view: "theme-specimen" },
  "list-row": { selector: ".conversation-row", view: "theme-specimen" },
  "project-card": { selector: ".project-card", view: "theme-specimen" },
  "badge.unread": { selector: ".conversation-unread", view: "theme-specimen" },
  "chip.status": { selector: ".status-chip", view: "conversation" },
  "chip": { selector: ".chip", view: "theme-specimen" },
  "button": { selector: ".btn", view: "theme-specimen" },
  "icon-button": { selector: ".icon-button, .btn-icon", view: "theme-specimen" },
  "header": { selector: ".conversation-heading", view: "theme-specimen" },
  "context-rail": { selector: ".conversation-context", view: "theme-specimen" },
  "thread": { selector: ".thread", view: "theme-specimen" },
  "bubble.supervisor": { selector: ".thread .turn:not(.you) .bub", view: "theme-specimen" },
  "bubble.operator": { selector: ".thread .turn.you .bub", view: "theme-specimen" },
  "composer": { selector: ".conversation-composer", view: "theme-specimen" },
  "field": { selector: ".field-control", view: "theme-specimen" },
  "ask": { selector: ".obj.t-a, .pinned-ask", view: "theme-specimen" },
  "attention": { selector: ".attention-item", view: "attention-notice-details" },
  "work-row": { selector: ".work-row", view: "conversation-show-work" },
  "code-frame": { selector: ".code-frame", view: "theme-specimen" },
  "rich-content": { selector: ".rich-media, .rich-diagram, .rich-attachment, .rich-diff", view: "conversation-rich-content" },
  "palette": { selector: ".command-palette", view: "command-palette" },
  "dialog": { selector: "dialog", view: "pairing-step-1" },
  "sheet": { selector: ".launch-sheet, .accounts-sheet, .appearance-sheet, .quality-sheet", view: "launch-open" },
  "menu": { selector: ".accounts-menu, .fleet-ops-menu-items", view: "fleet-ops-menu" },
  "toast": { selector: "#toast", view: "toast" },
  "emoji-picker": { selector: ".emoji-picker", view: "emoji-picker" },
  "image-viewer": { selector: ".image-viewer", view: "image-viewer" },
  "team": { selector: ".team-panel", view: "team-tab" },
  "release-firework": { selector: ".firework-show", view: "release-firework" },
  "theme-chip": { selector: ".theme-chip", view: "theme-specimen" },
  "crown": { selector: ".project-card-crown, .team-crown", view: "team-tab" },
  "empty-state": { selector: ".conversation-empty, .attention-empty, .launch-empty, .empty-pane-slot", view: "conversations-unpaired" },
  "progress": { selector: ".release-progress", view: "team-tab" },
  "loading": { selector: ".conversation-loading, .conversation-skeleton, .launch-skeleton", view: "conversation-opening" },
};

/** Reads every visible element's painted look; runs in the page. The result lines up with document order. */
function readLooks([selectors, tokens]: readonly [string[], string[]]): (Look | null)[] {
  const sides = ["Top", "Right", "Bottom", "Left"] as const;
  const clear = (colour: string) => colour === "transparent" || /^(?:rgba?|color)\(.*(?:,\s*0|\/\s*0%?)\)$/.test(colour);
  const held = new Set(tokens.map(token => {
    const swatch = document.body.appendChild(document.createElement("i"));
    swatch.style.backgroundColor = token.startsWith("--") ? `var(${token})` : token;
    const colour = getComputedStyle(swatch).backgroundColor;
    swatch.remove();
    return colour;
  }));
  const free = (colour: string) => held.has(colour) ? "" : colour;
  /** A shape that fills no area (a line, an open path) paints no fill, whatever its fill property says. */
  const fills = (element: Element) => !(element instanceof SVGGeometryElement) || (() => {
    const box = element.getBBox();
    for (let x = 0; x < 9; x += 1) for (let y = 0; y < 9; y += 1) {
      if (element.isPointInFill(new DOMPoint(box.x + box.width * (x + 0.5) / 9, box.y + box.height * (y + 0.5) / 9))) return true;
    }
    return false;
  })();
  return [...document.querySelectorAll("*")].map((element): Look | null => {
    if (!element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) || element.closest("head")) return null;
    const style = getComputedStyle(element);
    const own = [...element.childNodes].some(node => node.nodeType === Node.TEXT_NODE && /\S/.test(node.nodeValue ?? ""))
      || (element instanceof HTMLInputElement && !/^(?:checkbox|radio|range|color|file|hidden|image)$/.test(element.type) || element instanceof HTMLTextAreaElement) && element.value !== "";
    const shape = element instanceof SVGElement && /^(?:path|rect|circle|ellipse|line|polyline|polygon|text|use)$/.test(element.localName);
    // A gradient is as themed as its stops.
    const paint = (value: string) => {
      const target = /^url\("?#([^")]+)"?\)/.exec(value)?.[1];
      const stops = target ? [...(document.getElementById(target)?.querySelectorAll("stop") ?? [])].map(stop => getComputedStyle(stop).stopColor) : [];
      return stops.length ? `${value} ${stops.join(" ")}` : value;
    };
    const gradient = style.backgroundImage.includes("gradient") ? style.backgroundImage : "";
    const edges = sides.map(side => {
      const edge = style[`border${side}Style` as "borderTopStyle"], width = parseFloat(style[`border${side}Width` as "borderTopWidth"]);
      const colour = style[`border${side}Color` as "borderTopColor"];
      return edge === "none" || edge === "hidden" || !(width > 0) || clear(colour) ? "" : colour;
    });
    return {
      tag: element.tagName,
      own,
      color: own && !clear(style.color) ? free(style.color) : "",
      font: own ? style.fontFamily : "",
      fill: shape && style.fill !== "none" && fills(element) ? free(paint(style.fill)) : "",
      stroke: shape && style.stroke !== "none" ? free(paint(style.stroke)) : "",
      accent: element instanceof HTMLInputElement && /^(?:checkbox|radio|range)$/.test(element.type) || element instanceof HTMLProgressElement ? style.accentColor : "",
      // An element with a colour is judged by that colour: a skin's wash lies over any part, and would make a fixed colour look themed. The skinned-part journey checks the wash itself.
      background: clear(style.backgroundColor) ? (gradient ? `${style.backgroundColor} ${gradient}` : "") : free(style.backgroundColor),
      borders: edges.map(free),
      radius: style.borderRadius,
      shadow: style.boxShadow,
      painted: !clear(style.backgroundColor) || gradient !== "" || edges.some(Boolean) || style.boxShadow !== "none",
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
export async function specimenLooks(page: Page, url: string, themed: boolean, plant?: string): Promise<(Look | null)[]> {
  await page.unroute("**/preview-theme.json");
  if (themed) await page.route("**/preview-theme.json", route => route.fulfill({ json: probeTheme }));
  // cas-b8cc: fixtures stamp turns at today's hours, and a stamp ahead of now adds a clock-ahead hint,
  // so a load either side of a stamp renders another tree. Every load reads one instant; timers still run.
  await page.clock.setFixedTime(JOURNEY_NOW);
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.themeSpecimen !== undefined);
  const state = await page.evaluate(() => document.documentElement.dataset.themeSpecimen);
  if (state !== "ready") throw new Error(`the specimen did not render (themeSpecimen=${state}): ${await page.locator("#app").innerText()}`);
  if (plant) await page.addStyleTag({ content: plant });
  await page.evaluate(async () => {
    await document.fonts.ready;
    // Late chunks (diagrams, highlighting) add elements; wait for the tree to stop changing.
    const settle = () => new Promise<void>(resolve => {
      let timer = setTimeout(done, 250);
      const observer = new MutationObserver(() => { clearTimeout(timer); timer = setTimeout(done, 250); });
      observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      function done() { observer.disconnect(); resolve(); }
    });
    await settle();
    // A preview loads when it first scrolls into view, and a larger theme pushes it out of view: bring each into view so both looks load the same previews.
    // The thread that was at its end goes back to its end, which a loaded preview has moved.
    const scrolled = new Map<Element, number>();
    for (const preview of document.querySelectorAll("commander-media-preview")) {
      for (let box = preview.parentElement; box; box = box.parentElement) if (box.scrollHeight > box.clientHeight && !scrolled.has(box)) scrolled.set(box, box.scrollTop + box.clientHeight >= box.scrollHeight - 1 ? Infinity : box.scrollTop);
      preview.scrollIntoView({ block: "center" });
      // cas-b8cc: a preview whose image fails shows its broken glyph only after the image errors and a probe fetch answers,
      // which can outlast a quiet spell: wait until it ends (failed, waiting, or ready with every image decoded).
      // A preview the fixture never answers stays loading; it reads the same under both looks, so the wait gives up after 5 s.
      // An image with no source (the specimen's screenshot preview) never decodes and never will: it has ended, not 5 s from ending.
      const ended = (box: HTMLElement) => box.dataset.previewState === "failed" || box.dataset.previewState === "waiting"
        || box.dataset.previewState === "ready" && [...box.querySelectorAll("img")].every(image => !image.getAttribute("src") || image.complete && image.naturalWidth > 0);
      for (let tick = 0; tick < 100 && !ended(preview as HTMLElement); tick += 1) await new Promise(resolve => setTimeout(resolve, 50));
    }
    for (const [box, top] of scrolled) box.scrollTop = top === Infinity ? box.scrollHeight : top;
    await settle();
  });
  for (const entry of exceptions) if (!entry.reason.trim()) throw new Error(`theme-probe-allowlist.json: "${exceptionName(entry)}" has no reason`);
  return page.evaluate(readLooks, [byElement.map(entry => entry.selector), heldTokens] as const);
}

type Offence = { index: number; unchanged: string[] };

/** The elements that paint something in `base` and paint the same thing in `themed`; `strict` ignores the transitional entries. */
export function unresponsive(base: (Look | null)[], themed: (Look | null)[], strict = false): Offence[] {
  if (base.length !== themed.length || base.some((look, index) => look?.tag !== themed[index]?.tag)) {
    const at = base.findIndex((look, index) => look?.tag !== themed[index]?.tag);
    throw new Error(`the specimen renders different elements under the probe theme (${base.length} against ${themed.length}${at < 0 ? "" : `, first at ${at}: ${base[at]?.tag} against ${themed[at]?.tag}`}); the comparison needs one tree`);
  }
  const offences: Offence[] = [];
  base.forEach((a, index) => {
    const b = themed[index];
    if (!a || !b) return;
    const same = (group: Group, ...pairs: [string, string][]) =>
      pairs.filter(([was, now]) => was !== "" && was === now && !a.allowed.some(entry => !(strict && byElement[entry].until) && (!byElement[entry].properties || byElement[entry].properties!.includes(group))))
        .map(([, now]) => `${group} ${now}`);
    const unchanged = [
      ...same("color", [a.color, b.color], [a.fill, b.fill], [a.stroke, b.stroke], [a.accent, b.accent]),
      ...same("background", [a.background, b.background]),
      ...same("border", ...SIDES.map((_, side): [string, string] => [a.borders[side], b.borders[side]])),
      ...same("radius", [a.painted && radiusFollowsTokens(a.radius) ? a.radius : "", b.radius]),
      ...same("font", [FONT_TURNED ? a.font : "", b.font]),
      ...same("shadow", [a.shadow === "none" ? "" : a.shadow, b.shadow]),
    ];
    if (unchanged.length) offences.push({ index, unchanged });
  });
  return offences;
}

/** The transitional entries that still excuse an element ignoring the theme in these looks. */
export function stillExcused(base: (Look | null)[], themed: (Look | null)[]): ByElement[] {
  const used = new Set<ByElement>();
  for (const { index, unchanged } of unresponsive(base, themed, true)) {
    for (const entry of base[index]!.allowed) {
      const { properties } = byElement[entry];
      if (!properties || unchanged.some(text => (properties as readonly string[]).includes(text.split(" ")[0]))) used.add(byElement[entry]);
    }
  }
  return transitional.filter(entry => used.has(entry));
}

/** One line per selector that ignored the theme, with what stayed the same. */
export async function describeOffences(page: Page, offences: Offence[]): Promise<string[]> {
  const names = await page.evaluate(nameElements, offences.map(offence => offence.index));
  return offences.map((offence, row) => `${names[row].selector}${names[row].label ? ` "${names[row].label}"` : ""}: ${offence.unchanged.join("; ")}`);
}
