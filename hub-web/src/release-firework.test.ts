// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { FireworkShows } from "./firework-show";
import { ReleaseFirework } from "./release-firework";

describe("release firework", () => {
  beforeEach(() => { localStorage.clear(); vi.useFakeTimers(); });
  afterEach(() => vi.useRealTimers());

  it("is not consumed by a tab that could not play it", () => {
    let hidden = true;
    const played: boolean[] = [];
    const tab = () => new ReleaseFirework({ play: () => { played.push(!hidden); return !hidden; } } as unknown as FireworkShows);
    const upgrade = (release: ReleaseFirework, version: string) => { release.observe("atlas", version); vi.advanceTimersByTime(30_000); };

    const closed = tab();
    upgrade(closed, "1.0.0");
    hidden = false;
    upgrade(closed, "1.0.0");
    expect(played).toEqual([false, true]);

    hidden = true;
    upgrade(tab(), "1.1.0");
    hidden = false;
    upgrade(tab(), "1.1.0");
    upgrade(tab(), "1.1.0");
    expect(played).toEqual([false, true, false, true]);
  });
});
