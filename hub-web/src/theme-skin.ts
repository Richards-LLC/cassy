// A part's skin (docs/design/hub-web/agent-themes.md §1b): colours, a fill, sprites
// and motion one named part carries beyond the knobs. hub-web/surface-tokens.json
// (`skin`, and each part's `moments`) is the only list of roles, fills, slots,
// moments and bounds; the hub (cas-cli/src/theme/skin.rs) reads the same one, so
// `parseSkin` accepts and refuses what it does. Every value is re-checked here and
// only table text and checked numbers reach a stylesheet. Sprites are data: images
// the theme carries and nothing is fetched. A skin that fails is dropped whole, so
// the part keeps the global tokens.
import table from "../surface-tokens.json";

export type Colour = string | readonly [light: string, dark: string];
export interface Frame { at: number; opacity?: number; x?: number; y?: number; scale?: number; rotate?: number }
export interface Moment { keyframes: readonly Frame[]; duration: number; easing?: string; repeat?: number }
export interface Skin {
  colors?: Readonly<Record<string, Colour>>;
  fill?: {
    gradient?: { kind: string; angle?: number; stops: readonly { at: number; color: Colour }[] };
    pattern?: { name: string; color: Colour; size: number };
  };
  sprites?: Readonly<Record<string, string>>;
  motion?: Readonly<Record<string, Moment>>;
}

const SKIN = table.skin;
const SLOTS = SKIN.sprites.slots as Readonly<Record<string, { position?: string; size?: string; repeat?: string; cursor?: boolean }>>;
const PROPS = SKIN.motion.props as Readonly<Record<string, { min: number; max: number; step?: number; unit?: string }>>;
const MOMENTS = SKIN.motion.moments as Readonly<Record<string, { trigger?: string; loop?: boolean }>>;
const COLOR_TOKENS = SKIN.colors as Readonly<Record<string, readonly string[]>>;
const PART_MOMENTS = table.parts as Readonly<Record<string, { selector: string; moments?: Readonly<Record<string, string>> }>>;
const ADDRESS = new RegExp(SKIN.sprites.address);
const EASE = Object.fromEntries(Object.entries(table.easings).map(([name, curve]) => [name, `cubic-bezier(${curve.join(", ")})`]));
const HEX = /^#[0-9a-fA-F]{6}$/, HEX_ALPHA = /^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/;

const isRecord = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const known = (list: object, name: string): boolean => Object.hasOwn(list, name);
const onlyKeys = (value: Record<string, unknown>, keys: readonly string[]): boolean => Object.keys(value).every(key => keys.includes(key));

/** A finite number within `min..max` on a grid of `step`, the check the hub makes. */
function stepped(value: unknown, min: number, max: number, step = 1): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= min && value <= max && Math.abs(Math.round(value / step) * step - value) <= 1e-6;
}

function colour(value: unknown, alpha: boolean): Colour | undefined {
  const form = alpha ? HEX_ALPHA : HEX;
  if (typeof value === "string") return form.test(value) ? value : undefined;
  return Array.isArray(value) && value.length === 2 && value.every(one => typeof one === "string" && form.test(one)) ? [value[0], value[1]] as const : undefined;
}

/** How many bytes a sprite's address stands for, as the hub counts them. */
export function spriteBytes(address: string): number {
  const comma = address.indexOf(",");
  const head = address.slice(0, comma).toLowerCase(), payload = address.slice(comma + 1);
  if (head.endsWith(";base64")) {
    const text = payload.replace(/%3d/gi, "=").replace(/=+$/, "");
    return Math.floor(text.length * 3 / 4);
  }
  return payload.replace(/%[0-9a-f]{2}/gi, "x").length;
}

function parseFill(value: unknown): Skin["fill"] | undefined {
  if (!isRecord(value) || !onlyKeys(value, ["gradient", "pattern"])) return undefined;
  const fill: NonNullable<Skin["fill"]> = {};
  if (value.gradient !== undefined) {
    const gradient = value.gradient;
    if (!isRecord(gradient) || !onlyKeys(gradient, ["kind", "angle", "stops"]) || typeof gradient.kind !== "string" || !SKIN.gradients.kinds.includes(gradient.kind)) return undefined;
    if (gradient.angle !== undefined && !stepped(gradient.angle, 0, 360)) return undefined;
    const [least, most] = SKIN.gradients.stops;
    if (!Array.isArray(gradient.stops) || gradient.stops.length < least || gradient.stops.length > most) return undefined;
    let last = 0;
    const stops: { at: number; color: Colour }[] = [];
    for (const stop of gradient.stops) {
      if (!isRecord(stop) || !onlyKeys(stop, ["at", "color"]) || !stepped(stop.at, 0, 100) || stop.at < last) return undefined;
      const color = colour(stop.color, true);
      if (!color) return undefined;
      last = stop.at;
      stops.push({ at: stop.at, color });
    }
    fill.gradient = { kind: gradient.kind, ...(gradient.angle === undefined ? {} : { angle: gradient.angle as number }), stops };
  }
  if (value.pattern !== undefined) {
    const pattern = value.pattern;
    if (!isRecord(pattern) || !onlyKeys(pattern, ["name", "color", "size"]) || typeof pattern.name !== "string" || !known(SKIN.patterns, pattern.name)) return undefined;
    const color = colour(pattern.color, true);
    if (!color || !stepped(pattern.size, SKIN.pattern_size.min, SKIN.pattern_size.max)) return undefined;
    fill.pattern = { name: pattern.name, color, size: pattern.size };
  }
  return fill;
}

function parseMoment(part: string, name: string, value: unknown): Moment | undefined {
  const definition = known(MOMENTS, name) ? MOMENTS[name] : undefined;
  if (!definition || !isRecord(value) || !onlyKeys(value, ["keyframes", "duration", "easing", "repeat"])) return undefined;
  if (definition.trigger === undefined && !known(PART_MOMENTS[part].moments ?? {}, name)) return undefined;
  const { keyframes, duration, easing, repeat } = value;
  const { min, max } = SKIN.motion.keyframes;
  if (!Array.isArray(keyframes) || keyframes.length < min || keyframes.length > max) return undefined;
  const frames: Frame[] = [];
  let last = -1;
  for (const [index, frame] of keyframes.entries()) {
    if (!isRecord(frame) || !onlyKeys(frame, ["at", ...Object.keys(PROPS)]) || !stepped(frame.at, 0, 100)) return undefined;
    if (frame.at <= last || (index === 0 && frame.at !== 0) || (index === keyframes.length - 1 && frame.at !== 100)) return undefined;
    last = frame.at;
    for (const [prop, bounds] of Object.entries(PROPS)) if (frame[prop] !== undefined && !stepped(frame[prop], bounds.min, bounds.max, bounds.step)) return undefined;
    frames.push(frame as unknown as Frame);
  }
  const span = definition.loop ? [SKIN.motion.duration.loop_min, SKIN.motion.duration.loop_max] : [SKIN.motion.duration.min, SKIN.motion.duration.max];
  if (!stepped(duration, span[0], span[1])) return undefined;
  if (easing !== undefined && (typeof easing !== "string" || !known(EASE, easing))) return undefined;
  if (repeat !== undefined && (definition.loop || !stepped(repeat, 1, SKIN.motion.repeat.max))) return undefined;
  return { keyframes: frames, duration, ...(easing === undefined ? {} : { easing }), ...(repeat === undefined ? {} : { repeat: repeat as number }) };
}

/** One part's skin, or undefined when anything in it is not in the table or is out of bounds. */
export function parseSkin(part: string, value: unknown): Skin | undefined {
  if (!known(PART_MOMENTS, part) || !isRecord(value) || !onlyKeys(value, ["colors", "fill", "sprites", "motion"])) return undefined;
  const skin: { -readonly [K in keyof Skin]: Skin[K] } = {};
  if (value.colors !== undefined) {
    if (!isRecord(value.colors)) return undefined;
    const colors: Record<string, Colour> = {};
    for (const [role, paint] of Object.entries(value.colors)) {
      const parsed = known(COLOR_TOKENS, role) ? colour(paint, false) : undefined;
      if (!parsed) return undefined;
      colors[role] = parsed;
    }
    skin.colors = colors;
  }
  if (value.fill !== undefined && !(skin.fill = parseFill(value.fill))) return undefined;
  if (value.sprites !== undefined) {
    if (!isRecord(value.sprites)) return undefined;
    const sprites: Record<string, string> = {};
    for (const [slot, address] of Object.entries(value.sprites)) {
      if (!known(SLOTS, slot) || typeof address !== "string" || !ADDRESS.test(address) || spriteBytes(address) > SKIN.sprites.max_bytes) return undefined;
      sprites[slot] = address;
    }
    skin.sprites = sprites;
  }
  if (value.motion !== undefined) {
    if (!isRecord(value.motion)) return undefined;
    const motion: Record<string, Moment> = {};
    for (const [name, spec] of Object.entries(value.motion)) {
      const parsed = parseMoment(part, name, spec);
      if (!parsed) return undefined;
      motion[name] = parsed;
    }
    skin.motion = motion;
  }
  return skin;
}

/** What a skin's sprites weigh, for the theme-wide budget. */
export const skinWeight = (skin: Skin): number => Object.values(skin.sprites ?? {}).reduce((sum, address) => sum + spriteBytes(address), 0);
export const MAX_SPRITE_BYTES_TOGETHER: number = SKIN.sprites.max_total_bytes;

const paint = (value: Colour): string => typeof value === "string" ? value : value[0] === value[1] ? value[0] : `light-dark(${value[0]}, ${value[1]})`;

/** A pattern as the background layers that draw it: [image, position, size, repeat]. */
function patternLayers(name: string, color: string, size: number): [string, string, string, string][] {
  const half = size / 2, dot = size / 4;
  switch (name) {
    case "stripes": return [[`repeating-linear-gradient(45deg, ${color} 0 ${half}px, transparent ${half}px ${size}px)`, "0 0", "auto", "repeat"]];
    case "dots": return [[`radial-gradient(circle at 50% 50%, ${color} 0 ${dot}px, transparent ${dot + 0.5}px)`, "0 0", `${size}px ${size}px`, "repeat"]];
    case "grid": return [
      [`linear-gradient(${color} 0 1px, transparent 1px)`, "0 0", `${size}px ${size}px`, "repeat"],
      [`linear-gradient(90deg, ${color} 0 1px, transparent 1px)`, "0 0", `${size}px ${size}px`, "repeat"],
    ];
    default: return [[`repeating-conic-gradient(${color} 0 25%, transparent 0 50%)`, "0 0", `${size}px ${size}px`, "repeat"]];
  }
}

function gradientImage(gradient: NonNullable<NonNullable<Skin["fill"]>["gradient"]>): string {
  const stops = gradient.stops.map(stop => `${paint(stop.color)} ${stop.at}%`).join(", ");
  const head = gradient.kind === "linear" ? `${gradient.angle ?? 180}deg, ` : gradient.kind === "conic" ? `from ${gradient.angle ?? 0}deg, ` : "";
  return `${gradient.kind}-gradient(${head}${stops})`;
}

const slug = (part: string): string => part.replace(/\./g, "-");
const animation = (part: string, moment: string, spec: Moment): string => {
  const count = MOMENTS[moment].loop ? "infinite" : String(spec.repeat ?? 1);
  // An enter ends where the part rests: held after it, an enter's opacity would show a toast between notices and undim a disabled button.
  return `sk-${slug(part)}-${moment} ${spec.duration}ms ${EASE[spec.easing ?? "standard"]} ${count} ${MOMENTS[moment].loop ? "none" : moment === "enter" ? "backwards" : "both"}`;
};

function keyframes(part: string, moment: string, spec: Moment): string {
  const frames = spec.keyframes.map(frame => {
    const body: string[] = [];
    if (frame.opacity !== undefined) body.push(`opacity: ${frame.opacity};`);
    if (frame.x !== undefined || frame.y !== undefined) body.push(`translate: ${frame.x ?? 0}px ${frame.y ?? 0}px;`);
    if (frame.scale !== undefined) body.push(`scale: ${frame.scale};`);
    if (frame.rotate !== undefined) body.push(`rotate: ${frame.rotate}deg;`);
    return `${frame.at}% { ${body.join(" ")} }`;
  });
  return `@keyframes sk-${slug(part)}-${moment} { ${frames.join(" ")} }\n`;
}

/** The slots a part's moment writes, in the order the part's `animation` lists them. */
const SLOT_PROPERTIES: Readonly<Record<string, string>> = { enter: "--sk-enter", idle: "--sk-idle", hover: "--sk-hover", press: "--sk-press", "new-message": "--sk-new", success: "--sk-success" };

export interface SkinRules {
  /** Colours, fill, sprites and cursor: nothing here moves. */
  paint: string;
  /** Keyframes and the rules that play them; only where motion is welcome. */
  motion: string;
  /** The fade a part's `enter` becomes under reduced motion and the calm switch. */
  fade: string;
}

/** The rules of one part's skin. Each is scoped `:root :is(<part selector>)`; the wash and cursor are `!important` so the components' own rules cannot reset them. */
export function skinRules(part: string, skin: Skin): SkinRules {
  const selector = PART_MOMENTS[part].selector, scope = `:root :is(${selector})`;
  const declarations: string[] = [];
  for (const [role, value] of Object.entries(skin.colors ?? {})) for (const token of COLOR_TOKENS[role]) declarations.push(`${token}: ${paint(value)};`);
  const layers: [image: string, position: string, size: string, repeat: string][] = [];
  let cursor = "";
  for (const slot of Object.keys(SLOTS)) {
    const address = skin.sprites?.[slot];
    if (address === undefined) continue;
    if (SLOTS[slot].cursor) cursor = `cursor: url("${address}") 0 0, auto;`;
    else layers.push([`url("${address}")`, SLOTS[slot].position!, SLOTS[slot].size!, SLOTS[slot].repeat!]);
  }
  const { pattern, gradient } = skin.fill ?? {};
  if (pattern) layers.push(...patternLayers(pattern.name, paint(pattern.color), pattern.size));
  if (gradient) layers.push([gradientImage(gradient), "0 0", "auto", "no-repeat"]);
  // The wash is important: a component's own `background: ...` at higher specificity (`.obj.t-a .obj-foot .chip`) would otherwise reset the image to none. The rails still outrank it (first layer, important).
  if (layers.length) {
    for (const [property, at] of [["image", 0], ["position", 1], ["size", 2], ["repeat", 3]] as const) declarations.push(`background-${property}: ${layers.map(layer => layer[at]).join(", ")} !important;`);
  }
  if (cursor) declarations.push(cursor.replace(";", " !important;"));

  // The element a moment plays on when the table names one (a toast rests hidden and `.visible` is what shows it), else the part itself.
  const named = (moment: string): string | undefined => PART_MOMENTS[part].moments?.[moment];
  const onPart = (moment: string): boolean => (moment === "enter" || moment === "idle") && named(moment) === undefined;
  const entering = named("enter") ?? selector;
  const moments = Object.entries(skin.motion ?? {});
  const slots = Object.keys(SLOT_PROPERTIES).map(moment => `${SLOT_PROPERTIES[moment]}: none;`);
  const calm = ":root:not([data-calm])";
  let motion = moments.map(([moment, spec]) => keyframes(part, moment, spec)).join("");
  if (moments.length) {
    const list = Object.values(SLOT_PROPERTIES).map(property => `var(${property})`).join(", ");
    const playing = moments.filter(([moment]) => onPart(moment)).map(([moment, spec]) => `${SLOT_PROPERTIES[moment]}: ${animation(part, moment, spec)};`);
    motion += `${calm} :is(${selector}) { ${[...slots, ...playing, `animation: ${list};`].join(" ")} }\n`;
    for (const [moment, spec] of moments) {
      if (onPart(moment)) continue;
      const where = named(moment) === undefined ? `${calm} :is(${selector})${MOMENTS[moment].trigger}` : `${calm} :is(${named(moment)})`;
      motion += `${where} { ${SLOT_PROPERTIES[moment]}: ${animation(part, moment, spec)}; }\n`;
    }
  }
  const fade = skin.motion?.enter
    ? `${scope} { --sk-fade: skin-fade 200ms linear 1 backwards; }\n:root[data-calm] :is(${entering}) { animation: var(--sk-fade); }\n@media (prefers-reduced-motion: reduce) { :root :is(${entering}) { animation: var(--sk-fade); } }\n`
    : "";
  return { paint: declarations.length ? `${scope} { ${declarations.join(" ")} }\n` : "", motion, fade };
}
