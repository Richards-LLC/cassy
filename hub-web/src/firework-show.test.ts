import { describe, expect, it } from "vitest";
import { recordingCanvas } from "../test/recording-canvas";
import { lookOf } from "./firework-paint";
import { PRESETS, durationOf } from "./firework-pattern";
import { FireworkShows, type Host } from "./firework-show";

/** A page that draws on the test's schedule: `run` delivers animation frames `step` milliseconds apart. */
function page(options: { reduced?: boolean; hidden?: boolean } = {}) {
  const queue: ((now: number) => void)[] = [];
  const state = { reduced: options.reduced ?? false, hidden: options.hidden ?? false, mounted: 0, removed: 0, painted: 0 };
  const host: Host = {
    reducedMotion: () => state.reduced,
    hidden: () => state.hidden,
    look: () => lookOf(() => "", "dark"),
    mount() {
      state.mounted++;
      const { ctx, calls } = recordingCanvas();
      // One clearRect opens each painted frame.
      return { ctx, width: 1280, height: 800, scale: 1, remove: () => { state.painted += calls.filter(call => call.startsWith("clearRect")).length; state.removed++; } };
    },
    requestFrame: callback => queue.push(callback),
    cancelFrame: id => { queue[id - 1] = () => {}; },
  };
  let now = 1000;
  const run = (step: number, frames = 1000) => {
    for (let frame = 0; frame < frames && queue.length > 0; frame++) { now += step; queue.shift()!(now); }
    return now;
  };
  return { host, state, run, pending: () => queue.length };
}

const RELEASE = PRESETS.release!;

describe("firework shows", () => {
  it("play to their end, then take their surface away", () => {
    const { host, state, run } = page();
    expect(new FireworkShows(host).play(RELEASE)).toBe(true);
    run(16);
    expect(state).toMatchObject({ mounted: 1, removed: 1 });
    expect(state.painted).toBeGreaterThan(durationOf(RELEASE) / 16 - 2);
    expect(state.painted).toBeLessThanOrEqual(Math.ceil(durationOf(RELEASE) / 16));
  });

  it("play nothing under reduced motion or in a hidden tab, and stop when either turns on mid-show", () => {
    for (const quiet of [{ reduced: true }, { hidden: true }]) {
      const { host, state } = page(quiet);
      expect(new FireworkShows(host).play(RELEASE)).toBe(false);
      expect(state.mounted).toBe(0);
    }
    const { host, state, run } = page();
    new FireworkShows(host).play(RELEASE);
    run(16, 10);
    state.hidden = true;
    run(16, 1);
    expect(state.removed).toBe(1);
  });

  it("end the moment the page cannot keep up: slow frames, or a long gap", () => {
    const slow = page();
    new FireworkShows(slow.host).play(RELEASE);
    slow.run(60);
    expect(slow.state.removed).toBe(1);
    expect(slow.state.painted).toBeLessThanOrEqual(11);

    const gap = page();
    new FireworkShows(gap.host).play(RELEASE);
    gap.run(16, 5);
    gap.run(1500, 1);
    expect(gap.state.removed).toBe(1);
  });

  it("let a new show replace the one playing, and play only a hub's whole announcement", () => {
    const { host, state, run } = page();
    const shows = new FireworkShows(host);
    expect(shows.announced({ seq: 1, show: { shells: [{ ...RELEASE.shells[0], size: 9 }] } })).toBe(false);
    expect(shows.announced(null)).toBe(false);
    expect(state.mounted).toBe(0);

    expect(shows.announced({ seq: 2, author: "supervisor", show: RELEASE })).toBe(true);
    run(16, 5);
    expect(shows.play(RELEASE)).toBe(true);
    expect(state).toMatchObject({ mounted: 2, removed: 1 });
    run(16);
    expect(state.removed).toBe(2);
  });
});
