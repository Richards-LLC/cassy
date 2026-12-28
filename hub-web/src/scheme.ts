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

function holdTransitions(root: HTMLElement, change: () => void): void {
  root.dataset.schemeSwitching = "";
  change();
  void getComputedStyle(root).color;
  const restore = () => { delete root.dataset.schemeSwitching; };
  if (typeof requestAnimationFrame === "function") requestAnimationFrame(() => requestAnimationFrame(restore));
  else restore();
}

const switchAtomically = (root: HTMLElement, scheme: Scheme): void => holdTransitions(root, () => { root.dataset.scheme = scheme; });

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

export function setScheme(next: SchemePreference): Scheme {
  preference = next;
  try { localStorage.setItem(STORAGE_KEY, next); } catch {  }
  return renderScheme();
}

export function setColourway(next: Colourway): void {
  colourway = next;
  try { localStorage.setItem(COLOURWAY_KEY, next); } catch {}
  repaint(() => { paintCustom(undefined); });
}

export function setCustomTheme(properties: ThemeProperties, crossfade = false, look?: ThemeLook): void {
  repaint(() => { paintCustom(properties, true, look); }, crossfade);
}

export function calmPreference(): boolean {
  return document.documentElement.hasAttribute("data-calm");
}

export function setCalm(on: boolean): void {
  document.documentElement.toggleAttribute("data-calm", on);
  try { localStorage.setItem(CALM_KEY, on ? "on" : "off"); } catch {  }
}

export function colourwayPreference(): Colourway {
  return colourway;
}

export function schemePreference(): SchemePreference {
  return preference;
}

const APPEARANCE_HINT: Record<SchemePreference, string> = { system: "Follow this device", light: "Use this scheme", dark: "Use this scheme" };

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
