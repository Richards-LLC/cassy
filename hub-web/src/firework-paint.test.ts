import { describe, expect, it } from "vitest";
import table from "../firework-show.json";
import { framesOf, marksIn } from "../test/recording-canvas";
import { lookOf, paint, prepare } from "./firework-paint";
import { LAUNCH_MS, type Shell } from "./firework-pattern";

const dark = lookOf(property => property === "--bg-root" ? "#161a20" : "", "dark");
const MID_BURST = LAUNCH_MS + 600;

const shellOf = (more: Partial<Shell> = {}): Shell => ({
  shape: "peony", x: 0.5, y: 0.4, delay: 0, size: 1, sparks: 56, spread: 360, rotation: 0,
  gravity: 1, trail: 0.45, fade: 1500, colours: ["#f14b78", "#12aeb6"], ...more,
});

/** What a show's frame at `ms` was told to draw, in a 1280 by 800 window. */
const frameOf = (shells: Shell[], ms = MID_BURST, look = dark): string =>
  framesOf(ctx => paint(ctx, prepare({ shells }, look, 1280, 800), ms));

describe("firework painting", () => {
  it("every shape and every knob visibly changes the burst", () => {
    const base = frameOf([shellOf()]);
    for (const knob of [{ size: 1.8 }, { spread: 120 }, { rotation: 40 }, { gravity: 2 }, { colours: ["#f5a623"] }, { delay: 400 }, { trail: 1 }, { fade: 3000 }]) {
      expect(frameOf([shellOf(knob)]), JSON.stringify(knob)).not.toBe(base);
    }
    const custom: [number, number][] = [[0, 1], [90, 0.6], [180, 1], [270, 0.6]];
    const shapes = Object.keys(table.shapes).map(shape => frameOf([shellOf({ shape, sparks: shape === "custom" ? 4 : 40, ...(shape === "custom" ? { custom } : {}) })]));
    expect(new Set(shapes).size).toBe(shapes.length);
  });

  it("colours follow the page: moved in lightness to read on a light page, left alone on a dark one", () => {
    const light = lookOf(property => property === "--bg-root" ? "#e5e9ef" : "", "light");
    const gold = (look: typeof dark) => look.colour("#f5a623");
    expect(gold(dark)).toBe("#f5a623");
    expect(gold(light)).not.toBe("#f5a623");
    const total = (colour: string) => [1, 3, 5].reduce((sum, at) => sum + parseInt(colour.slice(at, at + 2), 16), 0);
    expect(total(gold(light))).toBeLessThan(total("#f5a623"));

    const asked: string[] = [];
    const themed = lookOf(property => { asked.push(property); return property === "--dark-you" ? "#ffffff" : ""; }, "dark");
    expect(themed.colour("you")).toBe("#ffffff");
    expect(asked).toContain("--dark-you");
  });

  it("the busiest frame the hub allows stays inside the mark budget", () => {
    const MARK_BUDGET = 4000;
    const busiest = Array.from({ length: table.limits.shells.max }, () => shellOf({ sparks: table.limits.total_sparks.max / table.limits.shells.max }));
    const marks = marksIn(frameOf(busiest, LAUNCH_MS + 100));
    expect(marks).toBeGreaterThan(table.limits.total_sparks.max);
    expect(marks).toBeLessThanOrEqual(MARK_BUDGET);
  });
});
