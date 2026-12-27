import type { Page } from "@playwright/test";
import { readFileSync } from "node:fs";
import type { ViewName } from "../../fixtures/fixture-names";
import allowlist from "../../theme-probe-allowlist.json" with { type: "json" };
import { JOURNEY_NOW } from "./clock";
import fixtureTheme from "../../fixtures/probe-theme.json" with { type: "json" };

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
  accent: string;
  background: string;
  borders: string[];
  radius: string;
  shadow: string;
  painted: boolean;
  allowed: number[];
}

type ByElement = { reason: string; selector: string; properties?: readonly Group[]; until?: string; view?: ViewName };
type Exception = ByElement | { reason: string; paints: readonly string[] };
export const exceptions = allowlist.entries as ReadonlyArray<Exception>;
export const exceptionName = (entry: Exception) => "selector" in entry ? entry.selector : entry.paints.join(", ");
const byElement = exceptions.filter((entry): entry is ByElement => "selector" in entry);
export const transitional = byElement.filter(entry => entry.until);
const heldTokens = exceptions.flatMap(entry => "paints" in entry ? entry.paints : []);

const surface = (probeTheme as { surface?: Record<string, unknown> }).surface ?? {};
const FONT_TURNED = ["type.ui", "type.mono", "type.display"].some(knob => knob in surface);
const PILL_TURNED = "radius.pill" in surface;

function radiusFollowsTokens(radius: string): boolean {
  if (radius.includes("%")) return false;
  const px = Math.max(...radius.split(" ").map(parseFloat));
  return px >= 1 && (px < 99 || PILL_TURNED);
}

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
      background: clear(style.backgroundColor) ? (gradient ? `${style.backgroundColor} ${gradient}` : "") : free(style.backgroundColor),
      borders: edges.map(free),
      radius: style.borderRadius,
      shadow: style.boxShadow,
      painted: !clear(style.backgroundColor) || gradient !== "" || edges.some(Boolean) || style.boxShadow !== "none",
      allowed: selectors.flatMap((selector, index) => element.matches(selector) ? [index] : []),
    };
  });
}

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

export async function specimenLooks(page: Page, url: string, themed: boolean, plant?: string): Promise<(Look | null)[]> {
  await page.unroute("**/preview-theme.json");
  if (themed) await page.route("**/preview-theme.json", route => route.fulfill({ json: probeTheme }));
  await page.clock.setFixedTime(JOURNEY_NOW);
  await page.goto(url);
  await page.waitForFunction(() => document.documentElement.dataset.themeSpecimen !== undefined);
  const state = await page.evaluate(() => document.documentElement.dataset.themeSpecimen);
  if (state !== "ready") throw new Error(`the specimen did not render (themeSpecimen=${state}): ${await page.locator("#app").innerText()}`);
  if (plant) await page.addStyleTag({ content: plant });
  await page.evaluate(async () => {
    await document.fonts.ready;
    const settle = () => new Promise<void>(resolve => {
      let timer = setTimeout(done, 250);
      const observer = new MutationObserver(() => { clearTimeout(timer); timer = setTimeout(done, 250); });
      observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
      function done() { observer.disconnect(); resolve(); }
    });
    await settle();
    const scrolled = new Map<Element, number>();
    for (const preview of document.querySelectorAll("commander-media-preview")) {
      for (let box = preview.parentElement; box; box = box.parentElement) if (box.scrollHeight > box.clientHeight && !scrolled.has(box)) scrolled.set(box, box.scrollTop + box.clientHeight >= box.scrollHeight - 1 ? Infinity : box.scrollTop);
      preview.scrollIntoView({ block: "center" });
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

export async function describeOffences(page: Page, offences: Offence[]): Promise<string[]> {
  const names = await page.evaluate(nameElements, offences.map(offence => offence.index));
  return offences.map((offence, row) => `${names[row].selector}${names[row].label ? ` "${names[row].label}"` : ""}: ${offence.unchanged.join("; ")}`);
}
