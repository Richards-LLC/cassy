import { paintTabIcon } from "./cloud-brand";
import type { ThemeLook } from "./theme-css";
import { customActive, paintCustom, restoreCustom, type ThemeProperties } from "./theme-paint";

export type Scheme = "light" | "dark";
export type SchemePreference = Scheme | "system";
const STORAGE_KEY = "commander.scheme";
let preference: SchemePreference = "system";
let media: MediaQueryList | undefined;

export const COLOURWAYS = [
  { key: "slate", name: "Slate", hint: "Slate with cobalt" },
  { key: "petrol", name: "Petrol", hint: "Sandstone with teal" },
  { key: "graphite", name: "Graphite", hint: "Grey with violet" },
  { key: "midnight", name: "Midnight", hint: "Blue-black with orchid" },
  { key: "moss", name: "Moss", hint: "Sage with pine" },
] as const;
export type Colourway = typeof COLOURWAYS[number]["key"];
const COLOURWAY_KEY = "commander.colourway";
const CALM_KEY = "commander.calm";
let colourway: Colourway = COLOURWAYS[0].key;
export const isColourway = (value: unknown): value is Colourway => COLOURWAYS.some(({ key }) => key === value);
export const DEFAULT_COLOURWAY: Colourway = COLOURWAYS[0].key;

function renderColourway(): void {
  const root = document.documentElement;
  // An agent theme replaces the colourway attribute; the colourway stays chosen underneath.
  if (customActive()) { delete root.dataset.colourway; root.dataset.theme = "custom"; }
  else {
    delete root.dataset.theme;
    if (colourway === COLOURWAYS[0].key) delete root.dataset.colourway;
    else root.dataset.colourway = colourway;
  }
  const style = getComputedStyle(root);
  for (const scheme of ["light", "dark"]) {
    const canvas = style.getPropertyValue(`--${scheme}-canvas`).trim();
    if (canvas) document.querySelector(`meta[name="theme-color"][media="(prefers-color-scheme: ${scheme})"]`)?.setAttribute("content", canvas);
  }
}

/**
 * cas-97d58 F20: a scheme switch is atomic. Colour transitions (row hovers,
 * cards, pills) would otherwise animate every surface through mixed light and
 * dark frames where text is nearly invisible, so they are suspended for the
 * frame that flips the scheme and restored once it has painted.
 */
function holdTransitions(root: HTMLElement, change: () => void): void {
  root.dataset.schemeSwitching = "";
  change();
  // Commit the new colours while transitions are off.
  void getComputedStyle(root).color;
  const restore = () => { delete root.dataset.schemeSwitching; };
  if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => requestAnimationFrame(restore));
  else restore();
}

const switchAtomically = (root: HTMLElement, scheme: Scheme): void => holdTransitions(root, () => { root.dataset.scheme = scheme; });

/** A look change is atomic too, and crossfades only when the theme asks and motion is allowed. */
function repaint(change: () => void, crossfade = false): void {
  const commit = () => holdTransitions(document.documentElement, () => { change(); renderColourway(); renderScheme(); });
  const still = typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (crossfade && !still && "startViewTransition" in document) {
    const transition = (document as Document & { startViewTransition(update: () => void): { ready: Promise<void> } }).startViewTransition(commit);
    transition.ready.catch(() => {});
  } else commit();
}

function renderScheme(): Scheme {
  const scheme = preference === "system" ? (media?.matches ? "dark" : "light") : preference;
  const root = document.documentElement;
  // An unchanged scheme is not written again: every framed page watches the attribute.
  if (!root.dataset.scheme) root.dataset.scheme = scheme;
  else if (root.dataset.scheme !== scheme) switchAtomically(root, scheme);
  paintTabIcon(root);
  document.querySelector('meta[name="color-scheme"]')?.setAttribute(
    "content", preference === "system" ? "light dark" : scheme,
  );
  const override = document.getElementById("theme-color-override");
  if (preference === "system") override?.remove();
  else {
    const schemeMeta = document.querySelector<HTMLMetaElement>(`meta[name="theme-color"][media="(prefers-color-scheme: ${scheme})"]`);
    if (schemeMeta) {
      const theme = override ?? schemeMeta.cloneNode() as HTMLMetaElement;
      theme.setAttribute("content", schemeMeta.content);
      if (!override) {
        theme.removeAttribute("media");
        theme.id = "theme-color-override";
        document.querySelector('meta[name="theme-color"]')?.before(theme);
      }
    }
  }
  return scheme;
}

/** Apply the stored preference at boot; track OS changes while system is selected. */
export function applyScheme(): Scheme {
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    preference = stored === "light" || stored === "dark" ? stored : "system";
    const storedColourway = localStorage.getItem(COLOURWAY_KEY);
    colourway = isColourway(storedColourway) ? storedColourway : COLOURWAYS[0].key;
    document.documentElement.toggleAttribute("data-calm", localStorage.getItem(CALM_KEY) === "on");
  } catch {
    preference = "system";
  }
  restoreCustom();
  renderColourway();
  media?.removeEventListener?.("change", renderScheme);
  media = typeof window.matchMedia === "function" ? window.matchMedia("(prefers-color-scheme: dark)") : undefined;
  media?.addEventListener("change", renderScheme);
  return renderScheme();
}

/** Persist an Appearance choice. Storage denial still allows this page to change. */
export function setScheme(next: SchemePreference): Scheme {
  preference = next;
  try { localStorage.setItem(STORAGE_KEY, next); } catch { /* Preference lasts for this page. */ }
  return renderScheme();
}

export function setColourway(next: Colourway): void {
  colourway = next;
  try { localStorage.setItem(COLOURWAY_KEY, next); } catch {}
  repaint(() => { paintCustom(undefined); });
}

/** Paint an agent theme's allow-listed properties over the chosen colourway. */
export function setCustomTheme(properties: ThemeProperties, crossfade = false, look?: ThemeLook): void {
  repaint(() => { paintCustom(properties, true, look); }, crossfade);
}

/** This device's calm switch: a theme's motion becomes a fade (theme-skin.ts). */
export function calmPreference(): boolean {
  return document.documentElement.hasAttribute("data-calm");
}

export function setCalm(on: boolean): void {
  document.documentElement.toggleAttribute("data-calm", on);
  try { localStorage.setItem(CALM_KEY, on ? "on" : "off"); } catch { /* Calm lasts for this page. */ }
}

export function colourwayPreference(): Colourway {
  return colourway;
}

/** The stored Appearance choice (not the resolved scheme): "system" stays "system". */
export function schemePreference(): SchemePreference {
  return preference;
}

const APPEARANCE_HINT: Record<SchemePreference, string> = { system: "Follow this device", light: "Use this scheme", dark: "Use this scheme" };

/**
 * Mark the Appearance row that is in effect (journey F20): a check before its
 * name, "Current" as its description, and aria-checked for assistive tech.
 * Rows are updated in place, so the mark follows a choice without a rebuild.
 */
export function markAppearanceCommands(root: ParentNode, current: SchemePreference = preference): void {
  for (const row of root.querySelectorAll<HTMLElement>("[data-palette-scheme]")) {
    const scheme = row.dataset.paletteScheme as SchemePreference;
    const active = scheme === current;
    row.setAttribute("aria-checked", String(active));
    const hint = row.querySelector<HTMLElement>("small");
    if (hint) hint.textContent = active ? (scheme === "system" ? "Current · follows this device" : "Current") : APPEARANCE_HINT[scheme];
  }
  for (const row of root.querySelectorAll<HTMLElement>("[data-palette-colourway]")) {
    const active = !customActive() && row.dataset.paletteColourway === colourway;
    row.setAttribute("aria-checked", String(active));
    const hint = row.querySelector<HTMLElement>("small");
    if (hint) hint.textContent = active ? "Current" : COLOURWAYS.find(({ key }) => key === row.dataset.paletteColourway)?.hint ?? "";
  }
}
