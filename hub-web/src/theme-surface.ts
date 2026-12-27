import table from "../surface-tokens.json";
import { MAX_SPRITE_BYTES_TOGETHER, parseSkin, skinRules, skinWeight, type Skin } from "./theme-skin";

export type SurfaceValue = number | string;
export type SurfaceMap = Readonly<Record<string, SurfaceValue>>;
export type PartSettings = { readonly skin?: Skin } & Readonly<Record<string, SurfaceValue | Skin | undefined>>;
export type PartsMap = Readonly<Record<string, PartSettings>>;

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
export const PARTS: Readonly<Record<string, { selector: string; about: string; moments?: Readonly<Record<string, string>> }>> = table.parts;
export const ICON_STROKES: readonly number[] = table.icons.strokes;
export const OVERLAYS: Readonly<Record<string, { shadow: string; backdrop: string }>> = table.overlay;
export const PACES: Readonly<Record<string, readonly [chrome: number, reveal: number]>> = table.paces as unknown as Record<string, [number, number]>;
export const EASINGS: Readonly<Record<string, string>> = Object.fromEntries(Object.entries(table.easings).map(([name, curve]) => [name, `cubic-bezier(${curve.join(", ")})`]));

const FONT_NAME = new RegExp(table.fonts.name);
const FONT_REFUSED = new RegExp(table.fonts.refused, "i");
const GENERICS: readonly string[] = table.fonts.generics;
const PRESETS: Readonly<Record<string, string[]>> = table.fonts.presets;
const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);

function fontNames(value: unknown): string[] | undefined {
  if (typeof value !== "string") return undefined;
  const key = value.trim().toLowerCase();
  const preset = Object.hasOwn(PRESETS, key) ? PRESETS[key] : undefined;
  const names = preset ?? value.split(",").map(name => name.trim().replace(/ +/g, " "));
  if (names.length < 1 || names.length > table.fonts.max_names) return undefined;
  return names.every(name => GENERICS.includes(name) || (FONT_NAME.test(name) && !FONT_REFUSED.test(name))) ? names : undefined;
}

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

export function parseSurface(value: unknown, part = false): SurfaceMap | undefined {
  if (!isRecord(value)) return undefined;
  const entries = Object.entries(value);
  return entries.every(([name, v]) => knobText(name, v) !== undefined && (!part || KNOBS[name].parts)) ? value as SurfaceMap : undefined;
}

export function parseParts(value: unknown): PartsMap | undefined {
  if (!isRecord(value)) return undefined;
  const parts: Record<string, PartSettings> = {};
  let sprites = 0;
  for (const [name, settings] of Object.entries(value)) {
    if (!Object.hasOwn(PARTS, name) || !isRecord(settings)) return undefined;
    const { skin, ...knobs } = settings;
    if (parseSurface(knobs, true) === undefined) return undefined;
    const parsed = skin === undefined ? undefined : parseSkin(name, skin);
    const kept = parsed && sprites + skinWeight(parsed) <= MAX_SPRITE_BYTES_TOGETHER ? parsed : undefined;
    if (kept) sprites += skinWeight(kept);
    parts[name] = { ...knobs as SurfaceMap, ...(kept ? { skin: kept } : {}) };
  }
  return parts;
}

export function surfaceProperties(surface: SurfaceMap | undefined): [string, string][] {
  return Object.entries(surface ?? {}).map(([name, value]) => [KNOBS[name].property, knobText(name, value)!]);
}

export function partsCss(parts: PartsMap | undefined): string {
  const entries = Object.entries(parts ?? {});
  const knobRules = entries.map(([part, { skin: _skin, ...knobs }]) => {
    const body = surfaceProperties(knobs as SurfaceMap).map(([property, text]) => `${property}: ${text};`);
    if (Object.hasOwn(knobs, "type.ui")) body.push("font-family: var(--font-ui);");
    return body.length ? `${PARTS[part].selector} { ${body.join(" ")} }\n` : "";
  }).join("");
  const skins = entries.flatMap(([part, { skin }]) => skin ? [skinRules(part, skin)] : []);
  if (!skins.length) return knobRules;
  const join = (pick: (rules: (typeof skins)[number]) => string) => skins.map(pick).join("");
  const moving = join(rules => rules.motion);
  return `${knobRules}@media (forced-colors: none) {\n${join(rules => rules.paint)}${moving ? `@media (prefers-reduced-motion: no-preference) {\n${moving}}\n` : ""}${join(rules => rules.fade)}}\n`;
}
