/**
 * Draws a firework show onto a canvas at any moment of it. `paint` is a pure
 * function of the show and the time since it started, so a frame is the same
 * frame whenever it is drawn: the player only has to ask for the next one.
 */
import { LAUNCH_MS, ROLES, glowOf, positionOf, radiusOf, sparksOf, type Show, type Spark } from "./firework-pattern";

/** How readable a colour must be against the page: spark colours are moved in lightness until they are this clear of it. */
const MIN_CONTRAST = 2;
const FALLBACK_COLOUR = "#8a8f98";

type Rgb = [number, number, number];

function parseColour(text: string): Rgb | undefined {
  const value = text.trim().toLowerCase();
  const hex = /^#([0-9a-f]{3}|[0-9a-f]{6})$/.exec(value)?.[1];
  if (hex) {
    const full = hex.length === 3 ? [...hex].map(digit => digit + digit).join("") : hex;
    return [0, 2, 4].map(at => parseInt(full.slice(at, at + 2), 16)) as Rgb;
  }
  const channels = /^rgba?\(\s*(\d+(?:\.\d+)?)[\s,]+(\d+(?:\.\d+)?)[\s,]+(\d+(?:\.\d+)?)/.exec(value);
  return channels ? [Number(channels[1]), Number(channels[2]), Number(channels[3])] : undefined;
}

const linear = (channel: number) => { const share = channel / 255; return share <= 0.04045 ? share / 12.92 : ((share + 0.055) / 1.055) ** 2.4; };
const encode = (share: number) => Math.round(255 * Math.min(1, Math.max(0, share <= 0.0031308 ? share * 12.92 : 1.055 * share ** (1 / 2.4) - 0.055)));
const luminance = ([r, g, b]: Rgb) => 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
const contrast = (a: Rgb, b: Rgb) => { const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number]; return (high + 0.05) / (low + 0.05); };
const hex = ([r, g, b]: Rgb) => `#${[r, g, b].map(channel => Math.round(channel).toString(16).padStart(2, "0")).join("")}`;

/** OKLab: lightness `l` and the two colour axes, so lightness can move on its own. */
function toOklab([r, g, b]: Rgb): [number, number, number] {
  const [red, green, blue] = [linear(r), linear(g), linear(b)];
  const long = Math.cbrt(0.4122214708 * red + 0.5363325363 * green + 0.0514459929 * blue);
  const medium = Math.cbrt(0.2119034982 * red + 0.6806995451 * green + 0.1073969566 * blue);
  const short = Math.cbrt(0.0883024619 * red + 0.2817188376 * green + 0.6299787005 * blue);
  return [
    0.2104542553 * long + 0.793617785 * medium - 0.0040720468 * short,
    1.9779984951 * long - 2.428592205 * medium + 0.4505937099 * short,
    0.0259040371 * long + 0.7827717662 * medium - 0.808675766 * short,
  ];
}

function fromOklab([lightness, a, b]: [number, number, number]): Rgb {
  const long = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const medium = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const short = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    encode(4.0767416621 * long - 3.3077115913 * medium + 0.2309699292 * short),
    encode(-1.2684380046 * long + 2.6097574011 * medium - 0.3413193965 * short),
    encode(-0.0041960863 * long - 0.7034186147 * medium + 1.707614701 * short),
  ];
}

/** `colour` moved in lightness only, away from `page`, until it reads against it. */
function readable(colour: Rgb, page: Rgb): Rgb {
  if (contrast(colour, page) >= MIN_CONTRAST) return colour;
  const [lightness, a, b] = toOklab(colour);
  const step = luminance(page) > 0.4 ? -0.02 : 0.02;
  let moved = colour;
  for (let next = lightness + step; next >= 0 && next <= 1 && contrast(moved, page) < MIN_CONTRAST; next += step) moved = fromOklab([next, a, b]);
  return moved;
}

/** The colours of a show as this page shows them. */
export type Look = { dark: boolean; colour(spec: string): string };

/**
 * `read` returns a computed custom property of the page. Theme roles take the
 * page's own value, so a show follows the active theme; every colour is moved
 * in lightness, never hue, until it reads against the page background.
 */
export function lookOf(read: (property: string) => string, scheme: "light" | "dark"): Look {
  const dark = scheme === "dark";
  const page = parseColour(read("--bg-root")) ?? (dark ? [22, 26, 32] : [229, 233, 239]);
  const seen = new Map<string, string>();
  return {
    dark,
    colour(spec) {
      let colour = seen.get(spec);
      if (colour === undefined) {
        const role = Object.hasOwn(ROLES, spec) ? ROLES[spec]!.replace("{scheme}", scheme) : undefined;
        const parsed = parseColour(role ? read(role) : spec);
        colour = parsed ? hex(readable(parsed, page)) : FALLBACK_COLOUR;
        seen.set(spec, colour);
      }
      return colour;
    },
  };
}

type Burst = { sparks: Spark[]; byColour: number[][]; colours: string[]; radius: number; x: number; y: number; at: number; gravity: number; trailMs: number };
/** A show ready to draw into a window of this size. */
export type Prepared = { bursts: Burst[]; width: number; height: number; dark: boolean };

export function prepare(show: Show, look: Look, width: number, height: number): Prepared {
  const bursts = show.shells.map((shell): Burst => {
    const sparks = sparksOf(shell);
    const byColour = shell.colours.map((): number[] => []);
    sparks.forEach((spark, index) => byColour[spark.colour]!.push(index));
    return {
      sparks, byColour, colours: shell.colours.map(look.colour), radius: radiusOf(shell, width, height),
      x: shell.x * width, y: shell.y * height, at: shell.delay, gravity: shell.gravity, trailMs: 50 + 300 * shell.trail,
    };
  });
  return { bursts, width, height, dark: look.dark };
}

const TRAIL_SEGMENTS = 3;
const FLASH_MS = 220;
const TAIL_SEGMENTS = 6;

/** Draws the show `ms` after it started. `scale` is the canvas's pixels per CSS pixel. */
export function paint(ctx: CanvasRenderingContext2D, show: Prepared, ms: number, scale = 1): void {
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  ctx.clearRect(0, 0, show.width, show.height);
  ctx.lineCap = "round";
  // Sparks glow where they overlap on a dark page; on a light one they just lay down colour.
  ctx.globalCompositeOperation = show.dark ? "lighter" : "source-over";
  for (const burst of show.bursts) {
    const sinceLaunch = ms - burst.at;
    if (sinceLaunch < 0) continue;
    if (sinceLaunch < LAUNCH_MS) rise(ctx, show, burst, sinceLaunch / LAUNCH_MS);
    else burn(ctx, burst, sinceLaunch - LAUNCH_MS);
  }
  ctx.globalAlpha = 1;
}

/** The rocket: a bright head with a short tail, climbing from the bottom edge and slowing toward the burst. */
function rise(ctx: CanvasRenderingContext2D, show: Prepared, burst: Burst, progress: number): void {
  const rocket = burst.colours[0]!;
  const height = (share: number) => show.height + 8 - (show.height + 8 - burst.y) * (1 - (1 - Math.max(0, share)) ** 2.4);
  const sway = (share: number) => burst.x + Math.sin(share * 9) * 2.5 * (1 - share);
  ctx.strokeStyle = rocket;
  ctx.fillStyle = rocket;
  ctx.lineWidth = 2;
  for (let part = 0; part < TAIL_SEGMENTS; part++) {
    ctx.globalAlpha = 0.7 * (1 - part / TAIL_SEGMENTS);
    ctx.beginPath();
    ctx.moveTo(sway(progress - part * 0.03), height(progress - part * 0.03));
    ctx.lineTo(sway(progress - (part + 1) * 0.03), height(progress - (part + 1) * 0.03));
    ctx.stroke();
  }
  ctx.globalAlpha = 1;
  ctx.beginPath();
  ctx.arc(sway(progress), height(progress), 2.4, 0, 2 * Math.PI);
  ctx.fill();
}

/** The burst itself: a soft flash, then every spark with its trail. */
function burn(ctx: CanvasRenderingContext2D, burst: Burst, age: number): void {
  if (age < FLASH_MS) {
    const flash = ctx.createRadialGradient(burst.x, burst.y, 0, burst.x, burst.y, burst.radius * 0.55);
    flash.addColorStop(0, burst.colours[0]!);
    flash.addColorStop(1, `${burst.colours[0]}00`);
    ctx.globalAlpha = 0.4 * (1 - age / FLASH_MS);
    ctx.fillStyle = flash;
    ctx.fillRect(burst.x - burst.radius, burst.y - burst.radius, burst.radius * 2, burst.radius * 2);
  }
  burst.byColour.forEach((indices, colour) => {
    ctx.strokeStyle = burst.colours[colour]!;
    ctx.fillStyle = burst.colours[colour]!;
    for (const index of indices) {
      const spark = burst.sparks[index]!;
      const glow = glowOf(spark, age - spark.lag);
      if (glow === 0) continue;
      const here = (back: number) => {
        const at = positionOf(burst.sparks, index, burst.gravity, burst.radius, Math.max(spark.lag, age - back));
        return [burst.x + at.x, burst.y + at.y] as const;
      };
      ctx.lineWidth = 1 + glow;
      for (let part = 0; part < TRAIL_SEGMENTS; part++) {
        const from = here(part * burst.trailMs / TRAIL_SEGMENTS);
        const to = here((part + 1) * burst.trailMs / TRAIL_SEGMENTS);
        if (from[0] === to[0] && from[1] === to[1]) break;
        ctx.globalAlpha = glow * 0.65 * (1 - part / TRAIL_SEGMENTS);
        ctx.beginPath();
        ctx.moveTo(from[0], from[1]);
        ctx.lineTo(to[0], to[1]);
        ctx.stroke();
      }
      ctx.globalAlpha = glow;
      const head = here(0);
      ctx.beginPath();
      ctx.arc(head[0], head[1], 1.2 + 1.1 * glow, 0, 2 * Math.PI);
      ctx.fill();
    }
  });
}
