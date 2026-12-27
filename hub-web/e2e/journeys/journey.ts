import { test as base, errors, expect, type Page, type Response } from "@playwright/test";
import { writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { HubDouble, type DoubleOptions } from "./hub-double";
import { JOURNEY_NOW, JOURNEY_TIMEZONE, startJourneyClock, stopJourneyClock } from "./clock";
import { captureMask, captureStageScreenshot, claimReceiptDirectory, receiptPartName, showRecordingChapter } from "./receipt-directory.mjs";

export { expect };

// The default receipt root sits inside the Playwright output directory
// (JOURNEY_OUTPUT or e2e/.results), which Playwright empties at the start of
// every run, so a rerun never finds the previous run's receipt claims.
// journey-eval.sh passes its own fresh JOURNEY_RECEIPTS directory.
export const RECEIPTS = resolve(process.env.JOURNEY_RECEIPTS ?? join(process.env.JOURNEY_OUTPUT ?? fileURLToPath(new URL("../.results", import.meta.url)), "journeys"));

export const RECORD = process.env.JOURNEY_RECORD !== undefined
  ? process.env.JOURNEY_RECORD === "1"
  : process.env.JOURNEY_RECEIPTS !== undefined || !process.env.CI;

const CAPTURE_MASK = captureMask(process.env.JOURNEY_CAPTURE_MASK);
const CAPTURE_HTML_BYTES = process.env.JOURNEY_CAPTURE_MAX_HTML_BYTES === undefined
  ? undefined : Number(process.env.JOURNEY_CAPTURE_MAX_HTML_BYTES);
if (CAPTURE_HTML_BYTES !== undefined && (!Number.isSafeInteger(CAPTURE_HTML_BYTES) || CAPTURE_HTML_BYTES <= 0)) {
  throw new Error("JOURNEY_CAPTURE_MAX_HTML_BYTES must be a positive integer");
}

type Stage = { title: string; slug: string; ms: number; screenshot?: string; capture?: {
  url: string; state: string; sha256: string; generatedAt: string;
  scheme: string; viewport: { width: number; height: number };
  source_sha: string; dist_sha256: string; observedAssets: { index: string; main: string };
} };

export type Journey = {
  id: string;
  stage(title: string, body: () => Promise<void>): Promise<void>;
  hub(options: DoubleOptions): Promise<HubDouble>;
  open(): Promise<void>;
};

export const JOURNEY_PART = { type: "journey-part", description: "one part of a catalog journey run as several tests" } as const;
export const journeyPart = { annotation: JOURNEY_PART };

function slug(text: string): string {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 48);
}

export type JourneyPlatform = "linux" | "mac";

const PLATFORM_NAMES: Record<JourneyPlatform, { platform: string; uaPlatform: string }> = {
  linux: { platform: "Linux x86_64", uaPlatform: "Linux" },
  mac: { platform: "MacIntel", uaPlatform: "macOS" },
};

export function startJourneyRecording(page: Page, path: string, size: { width: number; height: number }) {
  // Full-size VP9 at Playwright's default 25 fps can queue more encoding than
  // the host can drain before context teardown. Ten fps keeps three frames of
  // each 300 ms action annotation; stage screenshots retain the exact pixels.
  return page.screencast.start({ path, size, fps: 10 });
}

export const test = base.extend<{ journey: Journey; journeyPlatform: JourneyPlatform }>({
  journeyPlatform: ["linux", { option: true }],
  page: async ({ page, journeyPlatform }, use) => {
    await page.addInitScript(({ platform, uaPlatform }) => {
      const real = (navigator as unknown as { userAgentData?: object }).userAgentData;
      const data = real
        ? new Proxy(real, { get: (target, key) => key === "platform" ? uaPlatform : Reflect.get(target, key, target) })
        : { platform: uaPlatform, mobile: false, brands: [] };
      // On the navigator itself, so it shadows whatever the host's Chromium
      // puts on Navigator.prototype (or leaves off it).
      Object.defineProperty(navigator, "platform", { get: () => platform, configurable: true });
      Object.defineProperty(navigator, "userAgentData", { get: () => data, configurable: true });
    }, PLATFORM_NAMES[journeyPlatform]);
    await page.clock.install({ time: startJourneyClock() });
    try {
      await use(page);
    } finally {
      stopJourneyClock();
    }
  },
  journey: async ({ page }, use, testInfo) => {
    const id = /^([A-Z]+-J[0-9]+)\b/.exec(testInfo.title)?.[1];
    if (!id) throw new Error(`journey test titles must start with a catalog id: "${testInfo.title}"`);
    const identity = { project: testInfo.project.name, titlePath: testInfo.titlePath };
    const part = testInfo.annotations.some((annotation) => annotation.type === JOURNEY_PART.type)
      ? receiptPartName(testInfo.title, identity)
      : undefined;
    const root = testInfo.repeatEachIndex > 0 ? join(RECEIPTS, `repeat-${testInfo.repeatEachIndex + 1}`) : RECEIPTS;
    const dir = part ? join(root, id, "parts", part) : join(root, id);
    claimReceiptDirectory(dir, testInfo.title, identity);
    const stages: Stage[] = [];
    let documentResponse: Response | undefined;
    const scripts = new Map<string, Response>();
    page.on("response", (response) => {
      if (!response.ok()) return;
      if (response.request().isNavigationRequest() && response.frame() === page.mainFrame()) documentResponse = response;
      if (response.request().resourceType() === "script") scripts.set(response.url(), response);
    });
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const viewport = page.viewportSize() ?? { width: 1280, height: 800 };
    // Full-size frames need trace `screenshots: false` (see playwright.config.ts).
    if (RECORD) {
      await startJourneyRecording(page, join(dir, "receipt.webm"), viewport);
      await page.screencast.showActions({ position: "top-right", duration: 300 });
    }
    let double: HubDouble | undefined;
    const frames = await watchConversationFrames(page);

    const journey: Journey = {
      id,
      async stage(title, body) {
        await test.step(title, async () => {
          if (RECORD) await showRecordingChapter(page, title, { duration: 1000 });
          const started = performance.now();
          await body();
          const ms = performance.now() - started;
          if (!RECORD) {
            stages.push({ title, slug: slug(title), ms });
            return;
          }
          const screenshot = `J${String(stages.length + 1).padStart(2, "0")}.png`;
          await settle(page);
          if (CAPTURE_MASK === undefined && CAPTURE_HTML_BYTES === undefined) {
            await page.screenshot({ path: join(dir, screenshot) });
          } else {
            await captureStageScreenshot(page, join(dir, screenshot), CAPTURE_MASK, CAPTURE_HTML_BYTES);
          }
          const entry = await page.evaluate(() => [...document.querySelectorAll<HTMLScriptElement>('script[type="module"][src]')].map(script => script.src));
          const main = entry.length === 1 ? scripts.get(entry[0]) : undefined;
          let capture: Stage["capture"];
          if (documentResponse && main) {
            const document = documentResponse;
            const headers = document.headers();
            const source = headers["x-cassy-source-sha"];
            const dist = headers["x-cassy-dist-sha256"];
            if (source && dist && main.headers()["x-cassy-source-sha"] === source && main.headers()["x-cassy-dist-sha256"] === dist
              && new URL(main.url()).origin === new URL(document.url()).origin
              && document.url().split("#")[0] === page.url().split("#")[0]) {
              const hash = (bytes: Buffer) => createHash("sha256").update(bytes).digest("hex");
              capture = {
                url: page.url(), state: `step-${stages.length + 1}`,
                sha256: hash(await readFile(join(dir, screenshot))),
                generatedAt: new Date(performance.timeOrigin + performance.now()).toISOString(),
                scheme: await page.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light"),
                viewport: page.viewportSize() ?? viewport,
                source_sha: source, dist_sha256: dist,
                observedAssets: { index: hash(await document.body()), main: hash(await main.body()) },
              };
            }
          }
          stages.push({ title, slug: slug(title), ms, screenshot, ...(capture ? { capture } : {}) });
        }, { subtitle: id });
      },
      async hub(options) {
        double = new HubDouble(page, options);
        await double.install();
        if (options.paired?.length) {
          await page.goto("./");
          await double.seedPaired();
        }
        return double;
      },
      async open() {
        await page.goto("./");
      },
    };

    await use(journey);

    let aria = "";
    try { aria = await page.locator("body").ariaSnapshot(); } catch (error) { aria = `# aria snapshot failed: ${String(error)}`; }
    writeFileSync(join(dir, "final.aria.yml"), aria + "\n");
    let ariaJson: unknown = null;
    try { ariaJson = await page.locator("body").ariaSnapshotJSON(); } catch (error) { ariaJson = { error: String(error) }; }
    writeFileSync(join(dir, "final.aria.json"), JSON.stringify(ariaJson, null, 2) + "\n");
    if (RECORD) await test.step("Finalize journey recording", () => page.screencast.stop().catch(() => undefined));
    const status = testInfo.status === "passed" && testInfo.expectedStatus === "passed" && errors.length === 0 && frames.length === 0 ? "PASS" : "FAIL";
    writeFileSync(join(dir, "result.json"), JSON.stringify({
      id,
      title: testInfo.title.replace(/^[A-Z]+-J[0-9]+\s*/, ""),
      status,
      label: "real-bundle, protocol-double",
      project: testInfo.project.name,
      title_path: testInfo.titlePath,
      viewport,
      ...(CAPTURE_MASK === undefined ? {} : {
        masked: CAPTURE_MASK,
        color_scheme: await page.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light"),
      }),
      clock: { now: new Date(JOURNEY_NOW).toISOString(), timezone: JOURNEY_TIMEZONE },
      stages,
      page_errors: errors,
      frame_defects: frames,
      output_dir: testInfo.outputDir,
    }, null, 2) + "\n");
    expect(errors, "the page threw while the journey ran").toEqual([]);
    expect(frames, "a conversation showed the terminal frame or a bare panel").toEqual([]);
  },
});

export async function expectWholeFocusRing(field: import("@playwright/test").Locator, options: { vertical?: boolean } = {}): Promise<void> {
  await expect(field).toBeFocused();
  const ring = await field.evaluate((el, vertical) => {
    const style = getComputedStyle(el);
    const extent = parseFloat(style.outlineWidth) + parseFloat(style.outlineOffset);
    const box = el.getBoundingClientRect();
    let clip = el.parentElement;
    while (clip && !/auto|scroll|hidden|clip/.test(getComputedStyle(clip).overflowX + (vertical ? getComputedStyle(clip).overflowY : ""))) clip = clip.parentElement;
    if (!clip) return { outline: style.outlineStyle, fits: true };
    const bounds = clip.getBoundingClientRect();
    const clipStyle = getComputedStyle(clip);
    const left = bounds.left + parseFloat(clipStyle.borderLeftWidth);
    const right = bounds.right - parseFloat(clipStyle.borderRightWidth);
    const top = bounds.top + parseFloat(clipStyle.borderTopWidth);
    const bottom = bounds.bottom - parseFloat(clipStyle.borderBottomWidth);
    const across = box.left - extent >= left - 0.5 && box.right + extent <= right + 0.5;
    const down = !vertical || (box.top - extent >= top - 0.5 && box.bottom + extent <= bottom + 0.5);
    return { outline: style.outlineStyle, fits: across && down };
  }, options.vertical === true);
  expect(ring, "the focused field shows its whole focus ring").toEqual({ outline: "solid", fits: true });
}

export async function holdPageClock(page: Page, leadMs = 250): Promise<void> {
  for (let attempt = 1; ; attempt += 1) {
    const attemptStartedAt = performance.now();
    const pageNow = await page.evaluate(() => performance.timeOrigin + performance.now());
    try {
      await page.clock.pauseAt(pageNow + leadMs);
      return;
    } catch (error) {
      if (attempt === 3 || !String(error).includes("Cannot fast-forward to the past")) throw error;
      const roundTripMs = performance.now() - attemptStartedAt;
      leadMs = Math.max(leadMs, 2 * roundTripMs);
    }
  }
}

export async function settle(page: Page): Promise<void> {
  // Playwright polls native browser frames even while the page clock holds the app's animation callbacks.
  const painted = await page.waitForFunction((state) => ++state.frames === 3,
    { frames: 0 }, { polling: "raf", timeout: 250 }).catch((error: unknown) => {
      if (!(error instanceof errors.TimeoutError)) throw error;
    });
  if (!painted) return;
  await painted.dispose();
}

async function watchConversationFrames(page: Page): Promise<string[]> {
  const defects: string[] = [];
  await page.exposeFunction("__journeyFrameDefect", (defect: string) => { if (!defects.includes(defect)) defects.push(defect); });
  await page.addInitScript(() => {
    const report = (window as unknown as { __journeyFrameDefect: (defect: string) => void }).__journeyFrameDefect;
    let bareSince: number | undefined;
    let changed = true;
    let queued = false;
    const watch = () => {
      if (queued) return;
      queued = true;
      requestAnimationFrame(tick);
    };
    const touched = () => { changed = true; watch(); };
    const tick = (now: number) => {
      queued = false;
      if (changed) {
        changed = false;
        const slot = document.querySelector<HTMLElement>(".conversation-pane-slot");
        if (slot) {
          for (const canvas of slot.querySelectorAll("canvas")) {
            const box = canvas.getBoundingClientRect();
            if (getComputedStyle(canvas).visibility === "visible" && box.width > 0 && box.height > 0) report("terminal canvas visible in the conversation");
          }
          if (!slot.innerText.trim()) bareSince ??= now;
          else bareSince = undefined;
        } else bareSince = undefined;
      }
      if (bareSince === undefined) return;
      if (now - bareSince > 250) report("conversation panel bare for over 250 ms");
      watch();
    };
    new MutationObserver(touched).observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
    for (const event of ["resize", "transitionrun", "transitionend", "animationstart", "animationend"]) addEventListener(event, touched, true);
    watch();
  });
  return defects;
}

export async function openConversationActions(page: Page): Promise<void> {
  const more = page.locator("#conversation-more");
  await more.waitFor({ state: "attached" });
  if (await more.isVisible() && !await page.locator("#conversation-more-menu").isVisible()) await more.click();
}
export async function clickConversationHeaderAction(page: Page, selector: string): Promise<void> {
  const action = page.locator(selector);
  if (!await action.isVisible()) await openConversationActions(page);
  await action.click();
}
