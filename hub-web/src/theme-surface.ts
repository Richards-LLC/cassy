// A theme's surface beyond colour (docs/design/hub-web/agent-themes.md §1a): the
// knobs in hub-web/surface-tokens.json, turned into CSS custom properties. That
// file is the only list of knobs, bounds and parts (the hub reads the same one),
// so nothing here names a knob. Every value is re-checked against its bounds, and
// only table text reaches a stylesheet, never text from the hub.
import table from "../surface-tokens.json";

export type SurfaceValue = number | string;
export type SurfaceMap = Readonly<Record<string, SurfaceValue>>;
export type PartsMap = Readonly<Record<string, SurfaceMap>>;

interface Knob {
  kind: "int" | "number" | "weight" | "enum" | "font";
  min?: number;
  max?: number;
  unit?: string;
  default: SurfaceValue;
  property: string;
  parts: boolean;
  values?: Record<string, string>;
  fallback?: string;
}

export const KNOBS: Readonly<Record<string, Knob>> = table.knobs as Record<string, Knob>;
export const PARTS: Readonly<Record<string, { selector: string; about: string }>> = table.parts;
export const ICON_STROKES: readonly number[] = table.icons.strokes;
export const OVERLAYS: Readonly<Record<string, { shadow: string; backdrop: string }>> = table.overlay;
export const PACES: Readonly<Record<string, readonly [chrome: number, reveal: number]>> = table.paces as unknown as Record<string, [number, number]>;
export const EASINGS: Readonly<Record<string, string>> = Object.fromEntries(Object.entries(table.easings).map(([name, curve]) => [name, `cubic-bezier(${curve.join(", ")})`]));

const FONT_NAME = new RegExp(table.fonts.name);
const FONT_REFUSED = new RegExp(table.fonts.refused, "i");
const GENERICS: readonly string[] = table.fonts.generics;
const PRESETS: Readonly<Record<string, string[]>> = table.fonts.presets;
const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

/** The family names a font value stands for, or undefined when it is not allowed. */
function fontNames(value: unknown): string[] | undefined {
  if (typeof value !== "string") return undefined;
  const key = value.trim().toLowerCase();
  const preset = Object.hasOwn(PRESETS, key) ? PRESETS[key] : undefined;
  const names = preset ?? value.split(",").map(name => name.trim().replace(/ +/g, " "));
  if (names.length < 1 || names.length > table.fonts.max_names) return undefined;
  return names.every(name => GENERICS.includes(name) || (FONT_NAME.test(name) && !FONT_REFUSED.test(name))) ? names : undefined;
}

/** The CSS text of one knob's value, or undefined when the knob or the value is not allowed. */
export function knobText(name: string, value: unknown): string | undefined {
  const knob = Object.hasOwn(KNOBS, name) ? KNOBS[name] : undefined;
  if (!knob) return undefined;
  switch (knob.kind) {
    case "enum": return typeof value === "string" && Object.hasOwn(knob.values!, value) ? knob.values![value] : undefined;
    case "font": {
      const names = fontNames(value);
      return names && [...names.map(family => GENERICS.includes(family) ? family : `"${family}"`), knob.fallback!].join(", ");
    }
    default: {
      if (typeof value !== "number" || !Number.isFinite(value) || value < knob.min! || value > knob.max!) return undefined;
      if (knob.kind !== "number" && !Number.isInteger(value)) return undefined;
      if (knob.kind === "weight" && value % 100 !== 0) return undefined;
      if (knob.kind === "number" && Math.abs(Math.round(value * 1000) - value * 1000) > 1e-6) return undefined;
      return `${value}${knob.unit ?? ""}`;
    }
  }
}

/** A surface or one part's knobs, or undefined when any entry is not an allowed knob and value. */
export function parseSurface(value: unknown, part = false): SurfaceMap | undefined {
  if (!isRecord(value)) return undefined;
  const entries = Object.entries(value);
  return entries.every(([name, v]) => knobText(name, v) !== undefined && (!part || KNOBS[name].parts)) ? value as SurfaceMap : undefined;
}

/** Every named part with allowed knobs, or undefined when any is not. */
export function parseParts(value: unknown): PartsMap | undefined {
  if (!isRecord(value)) return undefined;
  return Object.entries(value).every(([name, knobs]) => Object.hasOwn(PARTS, name) && parseSurface(knobs, true) !== undefined) ? value as PartsMap : undefined;
}

/** The custom properties a surface writes on the page. */
export function surfaceProperties(surface: SurfaceMap | undefined): [string, string][] {
  return Object.entries(surface ?? {}).map(([name, value]) => [KNOBS[name].property, knobText(name, value)!]);
}

/**
 * One rule per part that rebinds the same tokens on the part's own elements. The
 * derived tokens (`--fs-*`, `--space-*`, heights) are declared again on every part
 * in tokens.css, so a scale or density set here re-resolves inside the part.
 */
export function partsCss(parts: PartsMap | undefined): string {
  return Object.entries(parts ?? {}).map(([part, knobs]) => {
    const body = surfaceProperties(knobs).map(([property, text]) => `${property}: ${text};`);
    // Text takes its family from the element, not from the token, so the part states it.
    if (Object.hasOwn(knobs, "type.ui")) body.push("font-family: var(--font-ui);");
    return body.length ? `${PARTS[part].selector} { ${body.join(" ")} }\n` : "";
  }).join("");
}
