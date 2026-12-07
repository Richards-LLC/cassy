/**
 * The one writer of an agent theme's properties (docs/design/hub-web/agent-themes.md §1).
 * A theme is a flat map of allow-listed custom-property names to values whose
 * shape is checked here, never style text. The map lands in an adopted sheet
 * with the single rule `html[data-theme="custom"]`, so it needs no CSP change.
 * `theme-bootstrap.js` repeats the allow-list for the boot cache; theme.test.ts
 * runs both on the same inputs.
 */
import { paintThemeCss, type ThemeLook } from "./theme-css";

export const ROLES = ["canvas", "mark", "surface", "sunken", "line", "edge", "ink", "ink2", "off", "action", "on-action", "link", "select", "you", "on-you"] as const;
export type Role = typeof ROLES[number];
export type ThemeProperties = Readonly<Record<string, string>>;

const CACHE_KEY = "commander.theme";
const LOOK_KEY = "commander.theme.css";
const SELECTOR = 'html[data-theme="custom"]';
const BEZIER_NUMBER = String.raw`\d(?:\.\d+)?`;
// One font family: a quoted name or a generic keyword; the list ends in the default face (surface-tokens.json "fonts").
const FAMILY = String.raw`(?:"[A-Za-z][A-Za-z0-9 .'-]{0,39}"|[a-z][a-z-]{2,20})`;
const RULES: ReadonlyArray<readonly [RegExp, RegExp]> = [
  [new RegExp(`^--(?:light|dark)-(?:${ROLES.join("|")})$`), /^#[0-9a-f]{6}$/i],
  [/^--radius-(?:container|control|tag)$/, /^\d{1,2}px$/],
  [/^--shadow-overlay$/, /^(?:none|0 \d{1,2}px \d{1,2}px rgb\(20 16 10 \/ 0\.\d{1,2}\))$/],
  [/^--overlay-backdrop$/, /^rgb\(20 16 10 \/ 0\.\d{1,2}\)$/],
  [/^--theme-motion-(?:chrome|reveal)$/, /^\d{1,3}ms$/],
  [/^--theme-motion-easing$/, new RegExp(`^cubic-bezier\\(${BEZIER_NUMBER}, ${BEZIER_NUMBER}, ${BEZIER_NUMBER}, ${BEZIER_NUMBER}\\)$`)],
  // The surface knobs (theme-surface.ts checks their bounds; this is the shape a cached value must have).
  [/^--(?:radius-pill|line-width|state-rule-width|focus-ring-width)$/, /^\d{1,3}px$/],
  [/^--(?:type-scale|line-ui|density|icon-weight)$/, /^\d(?:\.\d{1,3})?$/],
  [/^--tracking-label$/, /^-?\d(?:\.\d{1,3})?em$/],
  [/^--weight-(?:regular|medium|semibold)$/, /^[1-9]00$/],
  [/^--line-style$/, /^(?:solid|dashed|dotted|double)$/],
  [/^--shadow-(?:raised|control)$/, /^var\(--shadow-(?:raised|control)-(?:none|soft|standard|firm|hard)\)$/],
  [/^--font-(?:ui|mono|display)$/, new RegExp(`^${FAMILY}(?:, ${FAMILY}){0,5}, var\\(--font-(?:ui|ui-base|mono-base)\\)$`)],
];
const COLOUR_COUNT = ROLES.length * 2;

/** True when a theme may write `name: value`. */
export const allowedProperty = (name: string, value: unknown): value is string =>
  typeof value === "string" && RULES.some(([names, values]) => names.test(name) && values.test(value));

/** The allowed entries of a stored map, or undefined unless every colour role is present. */
function checkedProperties(map: unknown): ThemeProperties | undefined {
  if (typeof map !== "object" || map === null || Array.isArray(map)) return undefined;
  const kept = Object.fromEntries(Object.entries(map).filter(([name, value]) => allowedProperty(name, value)));
  return Object.keys(kept).filter(name => /^--(?:light|dark)-/.test(name)).length === COLOUR_COUNT ? kept as ThemeProperties : undefined;
}

let rule: CSSStyleRule | undefined;
let written: string[] = [];
let active = false;

function ruleStyle(): CSSStyleDeclaration {
  if (rule) return rule.style;
  const adopted = (document as Document & { adoptedStyleSheets?: CSSStyleSheet[] }).adoptedStyleSheets;
  if (!adopted || typeof CSSStyleSheet !== "function") return document.documentElement.style;
  // The boot script may already have adopted the sheet; reuse its rule.
  for (const sheet of adopted) {
    const first = sheet.cssRules[0];
    if (first instanceof CSSStyleRule && first.selectorText === SELECTOR) return (rule = first).style;
  }
  const sheet = new CSSStyleSheet();
  sheet.insertRule(`${SELECTOR} {}`);
  document.adoptedStyleSheets = [...adopted, sheet];
  return (rule = sheet.cssRules[0] as CSSStyleRule).style;
}

export function paintCustom(properties: ThemeProperties | undefined, cache = true, look?: ThemeLook): boolean {
  const checked = checkedProperties(properties);
  if (checked || written.length) {
    const style = ruleStyle();
    for (const name of written) style.removeProperty(name);
    written = [];
    for (const [name, value] of Object.entries(checked ?? {})) { style.setProperty(name, value); written.push(name); }
  }
  active = checked !== undefined;
  paintThemeCss(active ? look : undefined);
  if (cache) {
    try {
      if (checked) localStorage.setItem(CACHE_KEY, JSON.stringify(checked));
      else localStorage.removeItem(CACHE_KEY);
      if (checked && look) localStorage.setItem(LOOK_KEY, JSON.stringify(look));
      else localStorage.removeItem(LOOK_KEY);
    } catch { /* The look lasts for this page. */ }
  }
  return active;
}

function storedLook(): ThemeLook | undefined {
  const look: unknown = JSON.parse(localStorage.getItem(LOOK_KEY) ?? "null");
  if (typeof look !== "object" || look === null) return undefined;
  const { css, still } = look as Record<string, unknown>;
  return typeof css === "string" && typeof still === "boolean" ? { css, still } : undefined;
}

/** Re-apply the boot cache; harmless after theme-bootstrap.js already did. */
export function restoreCustom(): boolean {
  try {
    const stored = localStorage.getItem(CACHE_KEY);
    if (stored) return paintCustom(JSON.parse(stored), false, storedLook());
  } catch { /* A bad cache is no cache. */ }
  return paintCustom(undefined, false);
}

export const customActive = (): boolean => active;
