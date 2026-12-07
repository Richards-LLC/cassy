/**
 * What a firework show is made of, and where each spark goes. Pure numbers: no
 * canvas, no clock. `firework-show.json` is the one table behind it, the same
 * one cas-cli/src/theme/show.rs checks a supervisor's show against, so a bound,
 * shape default, colour role or preset is written there and nowhere else.
 */
import table from "../firework-show.json";

/** One burst as the hub stores it, every field filled in. */
export type Shell = {
  shape: string; x: number; y: number; delay: number; size: number; sparks: number;
  spread: number; rotation: number; gravity: number; trail: number; fade: number;
  colours: string[]; custom?: [number, number][];
};
export type Show = { name?: string; shells: Shell[] };

type Limit = { min: number; max: number };
const LIMITS = table.limits as unknown as Record<string, Limit>;
const SHAPES = table.shapes as unknown as Record<string, { weight: number }>;
export const ROLES = table.roles as unknown as Record<string, string>;
export const PRESETS = table.presets as unknown as Record<string, Show>;
export const LAUNCH_MS = table.timing.launch_ms;
export const FRAME_BUDGET_MS = table.timing.frame_budget_ms;

const NUMBERS = ["x", "y", "delay", "size", "sparks", "spread", "rotation", "gravity", "trail", "fade"] as const;

const within = (name: string, value: unknown): value is number =>
  typeof value === "number" && Number.isFinite(value) && value >= LIMITS[name]!.min && value <= LIMITS[name]!.max;

/** Sparks a shell counts toward the show's total: the hub's own rule. */
function weightOf(shell: unknown): number | undefined {
  if (typeof shell !== "object" || shell === null) return undefined;
  const found = shell as Partial<Shell>;
  const shape = typeof found.shape === "string" && Object.hasOwn(SHAPES, found.shape) ? SHAPES[found.shape] : undefined;
  if (!shape) return undefined;
  if (!NUMBERS.every(name => name === "sparks" && found.shape === "custom" || within(name, found[name]))) return undefined;
  if (!Array.isArray(found.colours) || found.colours.length < LIMITS.colours!.min || found.colours.length > LIMITS.colours!.max) return undefined;
  if (!found.colours.every(colour => typeof colour === "string" && (Object.hasOwn(ROLES, colour) || /^#[0-9a-f]{6}$/i.test(colour)))) return undefined;
  if (found.shape !== "custom") return found.custom === undefined ? shape.weight * found.sparks! : undefined;
  const pairs = found.custom;
  const ok = Array.isArray(pairs) && pairs.length >= LIMITS.custom!.min && pairs.length <= LIMITS.custom!.max
    && pairs.every(pair => Array.isArray(pair) && pair.length === 2 && within("custom_angle", pair[0]) && within("custom_speed", pair[1]));
  return ok && found.sparks === pairs.length ? pairs.length : undefined;
}

/**
 * The show a hub announced, or undefined unless every field is inside the
 * table's bounds. A hub is trusted, but a newer or older one may not share this
 * table, and a show is only ever drawn when this page can draw all of it.
 */
export function checkedShow(value: unknown): Show | undefined {
  const shells = (value as { shells?: unknown } | null)?.shells;
  if (!Array.isArray(shells) || shells.length < LIMITS.shells!.min || shells.length > LIMITS.shells!.max) return undefined;
  let total = 0;
  for (const shell of shells) {
    const weight = weightOf(shell);
    if (weight === undefined) return undefined;
    total += weight;
  }
  return total <= LIMITS.total_sparks!.max ? value as Show : undefined;
}

/** One spark of a burst, before gravity: where it flies, when, and for how long. */
export type Spark = {
  /** Degrees clockwise from straight up. */
  angle: number;
  /** How far it flies, as a share of the burst radius. */
  reach: number;
  /** Milliseconds after the burst before it leaves. */
  lag: number;
  /** Milliseconds it glows. */
  life: number;
  /** Share of its life it stays at full brightness before fading. */
  hold: number;
  /** Index into the shell's colours. */
  colour: number;
  /** A crossette's arm: the spark it splits from, leaving where that one ended. */
  parent?: number;
};

/** A repeatable pseudo-random stream for one shell, so a replayed show is the same show. */
function randomOf(shell: Shell): () => number {
  let state = 2166136261;
  for (const letter of JSON.stringify(shell)) state = Math.imul(state ^ letter.charCodeAt(0), 16777619);
  return () => {
    state = (state + 0x6D2B79F5) | 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  };
}

const RAD = Math.PI / 180;
const HEART_SCALE = 16.5;
const STAR_INNER = 0.42;

/** The unit heart: x to the right, y up, centred on the middle of its height. */
const heartAt = (turn: number): [number, number] => [
  16 * Math.sin(turn) ** 3 / HEART_SCALE,
  (13 * Math.cos(turn) - 5 * Math.cos(2 * turn) - 2 * Math.cos(3 * turn) - Math.cos(4 * turn) + 2.65) / HEART_SCALE,
];

/** `count` points evenly spaced along a five-point star's outline, the first tip pointing up after `turn` degrees. */
function starPoints(count: number, scale: number, turn: number): [number, number][] {
  const corners = Array.from({ length: 10 }, (_, corner): [number, number] => {
    const radius = (corner % 2 ? STAR_INNER : 1) * scale;
    const angle = (turn + corner * 36) * RAD;
    return [radius * Math.sin(angle), radius * Math.cos(angle)];
  });
  const sides = corners.map((from, index) => {
    const to = corners[(index + 1) % corners.length]!;
    return { from, to, length: Math.hypot(to[0] - from[0], to[1] - from[1]) };
  });
  const outline = sides.reduce((sum, side) => sum + side.length, 0);
  return Array.from({ length: count }, (_, index) => {
    let walked = index / count * outline;
    for (const side of sides) {
      if (walked <= side.length) return [side.from[0] + (side.to[0] - side.from[0]) * walked / side.length, side.from[1] + (side.to[1] - side.from[1]) * walked / side.length];
      walked -= side.length;
    }
    return corners[0]!;
  });
}

/** The sparks of one shell. A shape's own look comes from here; the shell's knobs bend it. */
export function sparksOf(shell: Shell): Spark[] {
  const random = randomOf(shell);
  const { spread, rotation, fade } = shell;
  const count = shell.shape === "custom" ? shell.custom!.length : shell.sparks;
  const colours = shell.colours.length;
  const make = (angle: number, reach: number, colour: number, extra: { lag?: number; life?: number; hold?: number; parent?: number } = {}): Spark => {
    const lag = extra.lag ?? 0;
    return { angle, reach, lag, life: Math.min(extra.life ?? fade, fade - lag), hold: extra.hold ?? 0.3, colour: colour % colours, ...(extra.parent === undefined ? {} : { parent: extra.parent }) };
  };
  // Radial shapes fan across `spread` degrees centred on `rotation`; a whole circle starts at `rotation`.
  const fan = (index: number, of: number) => spread >= 360 ? rotation + 360 * index / of : rotation + spread * (of > 1 ? index / (of - 1) - 0.5 : 0);
  const wobble = (of: number) => (random() - 0.5) * (spread >= 360 ? 360 : spread) / of * 0.7;
  // Picture shapes (heart, star, custom) are drawn as points; spread squeezes them sideways, rotation turns them.
  const place = (x: number, y: number, colour: number) => {
    const flat = x * Math.min(1, spread / 360);
    return make(Math.atan2(flat, y) / RAD + rotation, Math.hypot(flat, y), colour);
  };
  const each = <T>(length: number, build: (index: number) => T): T[] => Array.from({ length }, (_, index) => build(index));

  switch (shell.shape) {
    case "ring":
      return each(count, index => make(fan(index, count), 1 - 0.015 * random(), index));
    case "willow":
      return each(count, index => make(fan(index, count) + wobble(count), 0.4 + 0.6 * random(), index, { life: fade * (0.8 + 0.2 * random()) }));
    case "palm": {
      const arms = Math.min(8, Math.max(3, Math.round(count / 7)));
      const along = Math.ceil(count / arms);
      return each(count, index => {
        const arm = index % arms;
        const reach = (Math.floor(index / arms) + 1) / along;
        const bend = (arm % 2 ? 1 : -1) * 7 * reach;
        return make(fan(arm, arms) + bend + (random() - 0.5) * 3, 0.22 + 0.78 * reach, arm, { life: fade * (0.75 + 0.25 * reach) });
      });
    }
    case "heart": {
      const outer = Math.ceil(count * 0.62);
      const inner = count - outer;
      return [
        ...each(outer, index => place(...heartAt(2 * Math.PI * index / outer), 0)),
        ...each(inner, index => { const [x, y] = heartAt(2 * Math.PI * (index + 0.5) / inner); return place(x * 0.52, y * 0.52, 1); }),
      ];
    }
    case "star": {
      const outer = Math.ceil(count * 0.65);
      return [
        ...starPoints(outer, 1, 0).map(([x, y]) => place(x, y, 0)),
        ...starPoints(count - outer, 0.5, 36).map(([x, y]) => place(x, y, 1)),
      ];
    }
    case "spiral": {
      const along = Math.ceil(count / 2);
      return each(count, index => {
        const arm = index % 2;
        const reach = along > 1 ? Math.floor(index / 2) / (along - 1) : 1;
        return make(rotation + arm * 180 + reach * spread * 0.85, 0.12 + 0.88 * reach, arm, { lag: reach * 320 });
      });
    }
    case "crossette": {
      const arms = each(count, index => make(fan(index, count), 0.6 + 0.1 * random(), index, { life: fade * 0.4, hold: 1 }));
      const splits = arms.flatMap((arm, index) => each(4, cross => make(arm.angle + 45 + cross * 90, 0.3, arm.colour, { lag: arm.lag + arm.life, life: fade * 0.6, parent: index })));
      return [...arms, ...splits];
    }
    case "custom":
      return shell.custom!.map(([angle, speed], index) => place(Math.sin(angle * RAD) * speed, Math.cos(angle * RAD) * speed, index));
    default:
      // A peony, the classic round shell, and the fallback for a shape this page does not know.
      return each(count, index => make(fan(index, count) + wobble(count), 0.5 + 0.5 * Math.sqrt(random()), index, { life: fade * (0.65 + 0.35 * random()) }));
  }
}

/** How fast a spark's flight slows, per second: it leaves fast and hangs. */
const DRAG = 2.6;
/** The share of a burst radius gravity pulls a spark down each second at gravity 1. */
const FALL = 0.28;

/** Where a spark is `age` milliseconds into its own flight, from where it started, in pixels (y down). */
function flown(spark: Spark, gravity: number, radius: number, age: number): { x: number; y: number } {
  const seconds = Math.max(0, age) / 1000;
  const slowed = 1 - Math.exp(-DRAG * seconds);
  const angle = spark.angle * RAD;
  const distance = spark.reach * radius * slowed;
  return { x: Math.sin(angle) * distance, y: -Math.cos(angle) * distance + gravity * radius * FALL * (seconds - slowed / DRAG) };
}

/** A spark's position relative to its burst's centre, `age` milliseconds after the burst. */
export function positionOf(sparks: readonly Spark[], index: number, gravity: number, radius: number, age: number): { x: number; y: number } {
  const spark = sparks[index]!;
  const own = flown(spark, gravity, radius, age - spark.lag);
  if (spark.parent === undefined) return own;
  const parent = sparks[spark.parent]!;
  const from = flown(parent, gravity, radius, parent.life);
  return { x: from.x + own.x, y: from.y + own.y };
}

/** How bright a spark is `age` milliseconds into its flight, 0 to 1; 0 outside its life. */
export function glowOf(spark: Spark, age: number): number {
  if (age < 0 || age >= spark.life) return 0;
  const used = age / spark.life;
  return used < spark.hold ? 1 : ((1 - used) / (1 - spark.hold)) ** 1.5;
}

/** A burst's radius in pixels: a third of the window's short side, kept between 100 and 190, times its size. */
export const radiusOf = (shell: Shell, width: number, height: number): number =>
  Math.min(190, Math.max(100, 0.34 * Math.min(width, height))) * shell.size;

/** Milliseconds from the start of a show to its last spark going out: the hub's `duration_ms`. */
export const durationOf = (show: Show): number => Math.max(...show.shells.map(shell => shell.delay + LAUNCH_MS + shell.fade));
