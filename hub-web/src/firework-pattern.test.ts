import { describe, expect, it } from "vitest";
import table from "../firework-show.json";
import { PRESETS, checkedShow, durationOf, sparksOf, type Shell } from "./firework-pattern";

type Row = { weight: number; sparks?: number; fade: number; gravity: number; trail: number; colours: string[] };

/** A shell of `shape` as the hub stores it: the table's defaults for everything not given. */
function shellOf(shape: string, more: Partial<Shell> = {}): Shell {
  const row = (table.shapes as Record<string, Row>)[shape]!;
  return {
    shape, x: 0.5, y: 0.36, delay: 0, size: 1, sparks: row.sparks ?? 3, spread: 360, rotation: 0,
    gravity: row.gravity, trail: row.trail, fade: row.fade, colours: row.colours,
    ...(shape === "custom" ? { custom: [[0, 0.5], [120, 1], [240, 0.8]] as [number, number][] } : {}),
    ...more,
  };
}

describe("firework patterns", () => {
  it.each(Object.keys(table.shapes))("%s makes exactly the sparks the hub counts for it", shape => {
    const shell = shellOf(shape);
    const row = (table.shapes as Record<string, Row>)[shape]!;
    const sparks = sparksOf(shell);
    expect(sparks.length).toBe(shape === "custom" ? shell.custom!.length : row.weight * shell.sparks);
    expect(sparks.every(spark => spark.life > 0 && spark.reach > 0 && spark.colour < shell.colours.length)).toBe(true);
    expect(sparksOf(shell)).toEqual(sparks);
  });

  it("takes the release preset and the hub's own limits, and refuses a show it cannot draw whole", () => {
    const release = PRESETS.release!;
    expect(checkedShow(release)).toBe(release);
    expect(durationOf(release)).toBe(3300 + 700 + 1800);

    const shell = release.shells[0]!;
    const refused = (mutated: unknown) => expect(checkedShow(mutated)).toBeUndefined();
    refused({ shells: [{ ...shell, shape: "constructor" }] });
    refused({ shells: [{ ...shell, size: 9 }] });
    refused({ shells: [{ ...shell, colours: ["red"] }] });
    refused({ shells: [{ ...shell, custom: [[0, 1], [10, 1], [20, 1]] }] });
    refused({ shells: Array.from({ length: 13 }, () => shell) });
    refused({ shells: Array.from({ length: 12 }, () => ({ ...shellOf("crossette"), sparks: 20 })) });
    refused(null);
  });
});
