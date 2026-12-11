// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ReleaseFirework } from "./release-firework";

describe("release firework", () => {
  beforeEach(() => { localStorage.clear(); vi.useFakeTimers(); });
  afterEach(() => vi.useRealTimers());

  it("is not consumed by a tab that could not play it", async () => {
    let hidden = true;
    const played: boolean[] = [];
    const tab = () => new ReleaseFirework(async () => ({ play: () => { played.push(!hidden); return !hidden; } }));
    const upgrade = async (release: ReleaseFirework, version: string) => {
      release.observe("atlas", version);
      await vi.advanceTimersByTimeAsync(30_000);
    };

    const closed = tab();
    await upgrade(closed, "1.0.0");
    hidden = false;
    await upgrade(closed, "1.0.0");
    expect(played).toEqual([false, true]);

    hidden = true;
    await upgrade(tab(), "1.1.0");
    hidden = false;
    await upgrade(tab(), "1.1.0");
    await upgrade(tab(), "1.1.0");
    expect(played).toEqual([false, true, false, true]);
  });
});
