import type { Page } from "@playwright/test";
import rose from "../../fixtures/solved-rose.json" with { type: "json" };
import type { SolvedTheme } from "../../src/theme";
import { journeyStamp } from "./clock";
import { test, expect, holdPageClock, journeyPart } from "./journey";
import { SUPERVISOR, ThemeDouble } from "./theme-double";
import { ATLAS, STUDIO } from "./world";

/** Counts every firework surface the page mounts, from the first script of each load. */
const watchShows = (page: Page) => page.addInitScript(() => {
  let seen = 0;
  new MutationObserver(records => {
    for (const record of records) for (const node of record.addedNodes) {
      if (node instanceof HTMLElement && node.dataset.testid === "firework-show") {
        document.documentElement.dataset.observedFireworks = String(++seen);
      }
    }
  }).observe(document, { childList: true, subtree: true });
});
const shownCount = (page: Page) => page.evaluate(() => Number(document.documentElement.dataset.observedFireworks ?? 0));

/** Pixels the show has painted: the rocket is a few hundred, a burst is thousands. */
const painted = (page: Page) => page.getByTestId("firework-show").evaluate(surface => {
  const canvas = surface as HTMLCanvasElement;
  const pixels = canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height).data;
  let lit = 0;
  for (let at = 3; at < pixels.length; at += 4) if (pixels[at]) lit++;
  return lit;
});
const BURST_PIXELS = 1500;

/**
 * The show stops itself when its frames come slower than its budget, which a
 * loaded host makes them (src/firework-show.ts). The journey draws it on a held
 * page clock instead: one frame every 16 ms whatever the host, up to its burst.
 */
const drawBurst = async (page: Page) => {
  await expect(page.getByTestId("firework-show")).toBeAttached();
  await page.clock.runFor(1200);
};

test("HUB-J3 the first visit and later releases each celebrate once", journeyPart, async ({ page, journey }) => {
  const versions = { atlas: "3.87.0", studio: "3.86.0" };
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await journey.hub({ machines: [ATLAS, STUDIO], paired: [ATLAS.id, STUDIO.id], versions });
  await watchShows(page);

  const connected = () => expect(page.getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);
  const openMachines = async () => {
    await connected();
    await page.locator("#paired-machines-toggle").click();
  };
  const seen = () => shownCount(page);
  const readVersion = async (machine: keyof typeof versions) => {
    const row = page.locator("#paired-machines-dialog").locator(`[data-machine-id="${machine}"]`);
    await expect(row.getByTestId("paired-machine-runtime")).toContainText(versions[machine]);
    await page.evaluate(() => navigator.locks.request("commander.release-firework", () => {}));
  };
  const settle = async () => {
    await page.clock.fastForward(30_000);
    await page.evaluate(() => navigator.locks.request("commander.release-firework", () => {}));
  };
  const finish = async () => {
    await page.clock.fastForward(8_000);
    await expect(page.getByTestId("firework-show")).toHaveCount(0);
  };
  const report = async (machine: keyof typeof versions, version: string) => {
    await connected();
    versions[machine] = version;
    await page.evaluate((host) => {
      (window as unknown as { __journeyResetEvents: (host: string) => void }).__journeyResetEvents(host);
    }, `${machine}.test`);
    await readVersion(machine);
  };
  const upgrade = async (machine: keyof typeof versions, version: string) => {
    await report(machine, version);
    await settle();
  };

  await journey.open();
  await openMachines();
  await readVersion("atlas");
  await readVersion("studio");
  expect(await seen()).toBe(0);
  await settle();
  expect(await seen()).toBe(1);
  await finish();

  await page.reload();
  await openMachines();
  await readVersion("atlas");
  await readVersion("studio");
  await settle();
  expect(await seen()).toBe(0);

  await upgrade("atlas", "3.88.0");
  expect(await seen()).toBe(1);
  await finish();
  await upgrade("studio", "3.88.0");
  expect(await seen()).toBe(1);

  await report("studio", "3.89.0");
  await page.clock.fastForward(10_000);
  expect(await seen()).toBe(1);
  await page.reload();
  await openMachines();
  await readVersion("studio");
  expect(await seen()).toBe(0);
  await settle();
  expect(await seen()).toBe(1);
  await finish();

  await page.emulateMedia({ reducedMotion: "reduce" });
  await upgrade("atlas", "3.90.0");
  expect(await seen()).toBe(1);
});

test("HUB-J3 the firework demo follows the active theme on desktop and phone", journeyPart, async ({ page, journey }, testInfo) => {
  const theme = new ThemeDouble(ATLAS.id);
  await journey.hub({ machines: [ATLAS], paired: [ATLAS.id], theme });
  await journey.open();
  await expect(page.getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);

  const root = page.locator("html");
  const firework = page.getByTestId("firework-show");
  for (const appearance of ["default", "rose"] as const) {
    if (appearance === "rose") {
      theme.agentSets(rose as SolvedTheme, SUPERVISOR);
      await expect(root).toHaveAttribute("data-theme", "custom");
    }
    for (const [device, width, height] of [["desktop", 1280, 800], ["phone", 390, 844]] as const) {
      await page.setViewportSize({ width, height });
      for (const colorScheme of ["light", "dark"] as const) {
        await page.emulateMedia({ colorScheme });
        await holdPageClock(page);
        await page.goto("?celebrate=1");
        // The release show is the table's preset: draw to its burst, not the rocket before it.
        await drawBurst(page);
        expect(await painted(page)).toBeGreaterThan(BURST_PIXELS);
        await expect(firework).toHaveCSS("pointer-events", "none");
        await page.screenshot({ path: testInfo.outputPath(`release-firework-${device}-${appearance}-${colorScheme}.png`) });
        await expect(root).toHaveAttribute("data-scheme", colorScheme);
        if (appearance === "rose") await expect(root).toHaveAttribute("data-theme", "custom");
        else await expect(root).not.toHaveAttribute("data-theme");
        await page.clock.resume();
      }
    }
  }
});

test("HUB-J3 a supervisor's live show plays on the open page, and a hub's replay of it plays nothing", journeyPart, async ({ page, journey }, testInfo) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  const hub = await journey.hub({ machines: [ATLAS], paired: [ATLAS.id] });
  await watchShows(page);

  const heartThenWillow = {
    name: "journey",
    shells: [
      { shape: "heart", x: 0.5, y: 0.4, delay: 0, size: 1.3, sparks: 72, spread: 360, rotation: 8, gravity: 0.5, trail: 0.15, fade: 1700, colours: ["#f14b78", "#ff7a9c"] },
      { shape: "willow", x: 0.25, y: 0.3, delay: 600, size: 1.2, sparks: 64, spread: 140, rotation: 35, gravity: 1.6, trail: 1, fade: 2600, colours: ["#f5a623", "#ffd27a"] },
    ],
  };
  const row = (sequence: number) => ({
    sequence, revision: 0, kind: "show_fired", session: null, pane_id: null, at: journeyStamp(),
    payload: { seq: sequence, author: SUPERVISOR, fired_at: journeyStamp(), show: heartThenWillow },
  });
  const connected = () => expect(page.getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);
  const show = page.getByTestId("firework-show");

  const streamOpen = () => expect.poll(() => page.evaluate(
    host => (window as unknown as { __journeyEventStreamOpens: Record<string, number> }).__journeyEventStreamOpens[host] ?? 0, `${ATLAS.id}.test`,
  )).toBeGreaterThan(0);
  /** Delivers hub events and waits until the page has handled them: its catalog read follows every event. */
  const send = async (events: Parameters<typeof hub.sendMachineEvents>[1]) => {
    await streamOpen();
    const before = hub.catalogFetchCount(ATLAS.id);
    expect(await hub.sendMachineEvents(ATLAS.id, events)).toBeGreaterThan(0);
    await hub.waitFor(() => hub.catalogFetchCount(ATLAS.id) > before);
  };

  await journey.open();
  await connected();
  await holdPageClock(page);
  await send([row(1)]);
  await expect(show).toBeAttached({ timeout: 2000 });
  await expect(show).toHaveCSS("pointer-events", "none");
  await drawBurst(page);
  expect(await painted(page)).toBeGreaterThan(BURST_PIXELS);
  await page.screenshot({ path: testInfo.outputPath("supervisor-show-mid-burst.png") });
  expect(await shownCount(page)).toBe(1);
  await page.clock.resume();

  // A new page is sent the hub's retained rows first, then live ones: only a live row plays.
  await page.reload();
  await connected();
  await send([{ kind: "stream_metadata", epoch: "journey", oldest_sequence: 1, latest_sequence: 1, retained: 1 }, row(1), { kind: "replay_complete" }]);
  await send([row(2)]);
  expect(await shownCount(page)).toBe(1);

  // Reduced motion plays nothing; the next show after it still does.
  await page.emulateMedia({ reducedMotion: "reduce" });
  await send([row(3)]);
  expect(await shownCount(page)).toBe(1);
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await send([row(4)]);
  expect(await shownCount(page)).toBe(2);
});
