import { once } from "node:events";
import { mkdirSync, readFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import type { Download, Locator, Page } from "@playwright/test";
import { PAGE_SANDBOX } from "./hub-double";
import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { journeyNow } from "./clock";

const file = (id: string, name: string, mime: string) => ({ artifact_id: id, name, mime, size_bytes: 1024, sha256: "9f".repeat(32) });
const patch = ["--- a/launch.ts", "+++ b/launch.ts", "@@ -1,25 +1,25 @@", "-launchWithoutEvidence()", "+launchWithEvidence()", ...Array.from({ length: 24 }, (_, i) => ` context ${i}`)].join("\n");
const variants = [
  { name: "desktop light", width: 1280, height: 800, scheme: "light" },
  { name: "desktop dark", width: 1280, height: 800, scheme: "dark" },
  { name: "phone light", width: 390, height: 844, scheme: "light" },
  { name: "phone dark", width: 390, height: 844, scheme: "dark" },
] as const;

const HUB_CSP = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data: blob: https:; media-src 'self'; font-src 'self'; connect-src 'self' https: wss: http://127.0.0.1:* ws://127.0.0.1:* https://petra-stella-cloud.vercel.app/api/operator/; frame-src 'self' https: http://127.0.0.1:*; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; worker-src 'self'; manifest-src 'self'";
const underHubPolicy = async (page: Page, origin: string) => {
  if (process.env.HUB_RICH_HUB_URL) return;
  await page.route(`${origin}/commander/`, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, headers: { ...response.headers(), "content-security-policy": HUB_CSP } });
  });
};

const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
const connection = (page: Page) => page.getByRole("status", { name: "Connection", exact: true, includeHidden: true });
const readingThread = (page: Page) => page.getByTestId("conversation-thread");
const holdReplyStorage = (page: Page) => page.evaluate(() => new Promise<void>((ready, fail) => {
  const open = indexedDB.open("cas-commander-delivery-v2", 1);
  open.onerror = () => fail(open.error);
  open.onsuccess = () => {
    const db = open.result;
    const store = db.transaction("replies", "readwrite").objectStore("replies");
    let held = true;
    (window as unknown as { releaseReplyStorage: () => void }).releaseReplyStorage = () => { held = false; };
    const spin = () => { if (held) store.get("held").onsuccess = spin; };
    spin(); ready();
  };
}));
const literal = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const attachmentLink = (scope: Page | Locator, name: string) => scope.getByRole("link", { name: new RegExp(`^${literal(name)}[,.]`) });
const attachmentCard = (page: Page, name: string) => page.getByRole("log").getByTestId("rich-attachment").filter({ has: attachmentLink(page, name) });
const previewNote = (link: Locator) => link.getByRole("status", { name: "Preview status", exact: true });
const codeFrames = (page: Page) => page.getByRole("log").getByTestId("code-frame");
const codeFrame = (page: Page, label: string) => codeFrames(page).filter({ has: page.getByRole("button", { name: `Copy source from ${label}`, exact: true }) });
const diagram = (scope: Page | Locator) => scope.getByRole("figure", { includeHidden: true });

for (const variant of variants) {
  test.describe(`chart fences · ${variant.name}`, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme });
    test(`HUB-J22 chart fences show exact CI data and keep invalid source · ${variant.name}`, journeyPart, async ({ page, journey }, testInfo) => {
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
      const log = page.getByRole("log");
      const requests: string[] = [];
      page.on("request", request => { if (/chunk-rich-chart/.test(request.url())) requests.push(request.url()); });
      const frame = (name: string) => codeFrame(page, name);
      const duration = {
        kind: "line", title: "CI duration fell over 7 days", xLabel: "Day", yLabel: "Minutes",
        labels: ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
        series: [{ name: "Build", values: [12, 11, 13, 9, 8, 7, 6] }, { name: "Tests", values: [9, 8, 10, 8, 7, 6, 5] }],
      };
      const stages = { kind: "bar", title: "Build is the largest CI stage", xLabel: "Stage", yLabel: "Minutes", labels: ["Build", "Unit", "Browser"], series: [{ name: "Monday", values: [12, 8, 6] }, { name: "Sunday", values: [6, 5, 4] }] };
      const screenshot = async (scope: Locator, name: string) => {
        const filename = `chart-${name}-${variant.width}-${variant.scheme}.png`;
        await scope.screenshot({ path: testInfo.outputPath(filename) });
        if (process.env.REPLY_CHART_QA) {
          mkdirSync(process.env.REPLY_CHART_QA, { recursive: true });
          await scope.screenshot({ path: `${process.env.REPLY_CHART_QA}/${filename}` });
        }
      };
      await journey.stage("Open a plain reply before loading chart rendering", async () => {
        await journey.open(); await conversationRow(page).click();
        await expect(connection(page)).toHaveAttribute("data-phase", "live");
        await hub.socketOpen(PELICAN);
        hub.supervisorSays(PELICAN, "CI durations are ready to compare.");
        await expect(log.getByText("CI durations are ready to compare.", { exact: true })).toBeVisible();
        expect(requests).toEqual([]);
      });
      await journey.stage("Read the line chart and inspect every value by keyboard", async () => {
        hub.supervisorSays(PELICAN, `\`\`\`chart ci-line\n${JSON.stringify(duration)}\n\`\`\``);
        const chart = frame("ci-line");
        await expect(chart.getByRole("img", { name: /^CI duration fell over 7 days/ })).toBeVisible();
        await expect(chart.getByRole("list", { name: "Chart series" })).toContainText("Build");
        await expect(chart.getByRole("list", { name: "Chart series" })).toContainText("Tests");
        await screenshot(chart, "line");
        const data = chart.getByText("Data table", { exact: true });
        await data.focus(); await page.keyboard.press("Enter");
        const table = chart.getByRole("table");
        await expect(table).toBeVisible();
        await expect(table.getByRole("row")).toHaveCount(8);
        await expect(table.getByRole("row", { name: "Sun 6 5", exact: true })).toBeVisible();
        expect(await chart.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
        await data.press("Enter");
        await chart.getByRole("button", { name: "Show source from ci-line", exact: true }).click();
        await expect(chart.getByRole("code")).toHaveText(JSON.stringify(duration), { useInnerText: false });
        await chart.getByRole("button", { name: "Show preview from ci-line", exact: true }).click();
        await expect(chart.getByRole("img")).toBeVisible();
      });
      await journey.stage("Compare grouped bars without scrolling sideways", async () => {
        hub.supervisorSays(PELICAN, `\`\`\`chart ci-bar\n${JSON.stringify(stages)}\n\`\`\``);
        const chart = frame("ci-bar");
        await expect(chart.getByRole("img", { name: /^Build is the largest CI stage/ })).toBeVisible();
        await expect(chart.getByRole("list", { name: "Chart series" })).toContainText("Left: Monday");
        await expect(chart.getByRole("list", { name: "Chart series" })).toContainText("Right: Sunday");
        await screenshot(chart, "bar");
        expect(await chart.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        expect(requests.length).toBeGreaterThan(0);
      });
      await journey.stage("A malformed chart stays readable source", async () => {
        hub.supervisorSays(PELICAN, "```chart invalid-chart\n{broken chart\n```");
        const source = frame("invalid-chart").getByTestId("markdown-code");
        await expect(source).toHaveAttribute("data-rich-state", "fallback");
        await expect(source).toBeVisible();
        await expect(source).toHaveText("{broken chart");
      });
    });
  });
}

test("HUB-J22 a cached failed thumbnail recovers after an offscreen reconnect", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const log = page.getByRole("log");
  const cachedLink = attachmentLink(log, "Cached image.png");
  const preview = cachedLink.getByTestId("rich-media");
  let attempts = 0;
  let recover = false;
  let beforeReconnect = 0;
  await page.route(`**/v1/sessions/${PELICAN}/artifacts/art-cached-image/ticket`, async route => {
    attempts++;
    if (!recover) await route.fulfill({ status: 503, json: { error: "temporarily_unavailable" } });
    else await route.fallback();
  });
  await page.route(`**/v1/sessions/${PELICAN}/artifacts/art-cached-image/content?*`, route => route.fulfill({
    contentType: "image/png", body: readFileSync(new URL("../media/evidence.png", import.meta.url)),
  }));
  await journey.stage("A failed image keeps its box and says why inside it", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
    await hub.socketOpen(PELICAN);
    hub.supervisorSays(PELICAN, "Keep this image while reading later updates.", { attachments: [file("art-cached-image", "Cached image.png", "image/png")] });
    await expect(preview).toHaveAttribute("data-preview-state", "waiting");
    await expect(preview).toBeVisible();
    await expect(previewNote(preview)).toBeVisible();
  });
  const cached = (await preview.elementHandle())!;
  await journey.stage("Scroll the failed card out of the DOM, then reconnect the machine", async () => {
    for (let i = 0; i < 84; i++) hub.supervisorSays(PELICAN, `Later update ${i + 1}: the operator is reading the latest work.`);
    const thread = readingThread(page);
    await thread.evaluate(node => { node.scrollTop = node.scrollHeight; node.dispatchEvent(new Event("scroll")); });
    await expect(preview).toHaveCount(0);
    expect(await cached.evaluate(node => node.isConnected)).toBe(false);
    beforeReconnect = attempts;
    expect(beforeReconnect).toBeGreaterThan(0);
    hub.hold(PELICAN); hub.drop(PELICAN);
    await expect(connection(page)).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    hub.release(PELICAN);
    await expect(connection(page)).toContainText("Live", { timeout: 30_000 });
    expect(attempts).toBe(beforeReconnect);
  });
  await journey.stage("Scroll back to the same cached card and decode its recovered image", async () => {
    recover = true;
    await readingThread(page).evaluate(node => { node.scrollTop = 0; node.dispatchEvent(new Event("scroll")); });
    await expect(preview).toHaveCount(1);
    expect(await cached.evaluate(node => node.isConnected)).toBe(true);
    const image = preview.getByRole("img", { name: "Cached image.png", exact: true });
    await expect(image).toBeVisible();
    await expect.poll(() => image.evaluate((node: HTMLImageElement) => node.naturalWidth)).toBe(640);
    await expect(previewNote(preview)).toHaveCount(0);
    expect(attempts).toBe(beforeReconnect + 1);
  });
});

for (const [index, variant] of variants.entries()) {
  test.describe(variant.name, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme });
    test(`HUB-J22 read diagrams, media and diffs · ${variant.name}`, index === 0 ? {} : journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const origin = new URL(baseURL!).origin;
      await page.addInitScript(() => {
        const violations: Array<{ directive: string; source: string; blocked: string }> = [];
        (window as unknown as { richCspViolations: typeof violations }).richCspViolations = violations;
        addEventListener("securitypolicyviolation", (event) => violations.push({ directive: event.effectiveDirective, source: event.sourceFile, blocked: event.blockedURI }));
      });
      await underHubPolicy(page, origin);
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], baseUrls: { atlas: origin } });
      const richRequests: string[] = [];
      page.on("request", (request) => { if (/chunk-(rich-|pdf-)/.test(request.url())) richRequests.push(request.url()); });
      const content = (id: string) => `${origin}/v1/sessions/${PELICAN}/artifacts/${id}/content?*`;
      const log = page.getByRole("log");

      await journey.stage("Open plain text without loading rich renderers", async () => {
        await journey.open();
        await conversationRow(page).click();
        await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
        await hub.socketOpen(PELICAN);
        hub.supervisorSays(PELICAN, "Evidence is ready to inspect.");
        await expect(log.getByText("Evidence is ready to inspect.")).toBeVisible();
        expect(richRequests).toEqual([]);
      });

      await journey.stage("Copy exact source and wrap a code frame with the keyboard", async () => {
        const source = `// Literal source stays selectable\nconst message = "<script>&amp;雪 ${"long_source_".repeat(18)}";  \n\tconsole.log(message);\n| literal | source |\n| --- | --- |`;
        let release!: () => void;
        const gate = new Promise<void>(resolve => { release = resolve; });
        await page.route("**/chunk-rich-syntax-*.js", async route => { await gate; await route.continue(); });
        hub.supervisorSays(PELICAN, `# Source ready to copy\n\n\`\`\`ts src/example.ts\n${source}\n\`\`\`\n\n~~~unknown\nUnknown languages stay readable.\n~~~`);
        const frame = codeFrame(page, "src/example.ts");
        await expect(frame.getByTestId("code-frame-label")).toHaveText("src/example.ts");
        await expect(frame.getByRole("code")).toHaveText(source, { useInnerText: false });
        await expect(frame.getByTestId("markdown-code")).toHaveAttribute("data-syntax-state", "loading");
        const selected = await frame.getByRole("code").evaluate(code => {
          const selection = getSelection()!;
          selection.setBaseAndExtent(code.firstChild!, 52, code.firstChild!, 8);
          return selection.toString();
        });
        release();
        await expect(frame.getByTestId("markdown-code")).toHaveAttribute("data-syntax-state", "ready");
        await expect(frame.getByTestId("syntax-keyword").first()).toHaveText("const");
        await expect(frame.getByTestId("syntax-comment")).toHaveText("// Literal source stays selectable");
        await expect(frame.getByTestId("syntax-string")).toContainText("<script>");
        expect(await page.evaluate(() => getSelection()!.toString())).toBe(selected);
        hub.supervisorSays(PELICAN, "Source review is still open.");
        await expect(log.getByText("Source review is still open.", { exact: true })).toBeVisible();
        expect(await page.evaluate(() => getSelection()!.toString())).toBe(selected);
        await page.evaluate(() => getSelection()!.removeAllRanges());
        const wrap = frame.getByRole("button", { name: "Wrap lines in src/example.ts" });
        await wrap.focus(); await page.keyboard.press("Enter");
        await expect(wrap).toHaveAttribute("aria-pressed", "true");
        await expect(log.getByRole("button", { name: "Wrap lines in unknown" })).toHaveAttribute("aria-pressed", "false");
        expect(await frame.getByTestId("markdown-code").evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        const copy = frame.getByRole("button", { name: "Copy source from src/example.ts" });
        await copy.focus(); await page.keyboard.press("Enter");
        await expect(frame.getByRole("status")).toBeVisible();
        if (index === 0) expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(source);
        await expect(codeFrame(page, "unknown").getByTestId("code-frame-label")).toHaveText("unknown");
        await page.evaluate(() => { Object.defineProperty(navigator.clipboard, "writeText", { configurable: true, value: () => Promise.reject(new Error("Permission denied")) }); });
        await copy.click();

        await expect(copy).toBeEnabled();
        await page.evaluate(() => { Reflect.deleteProperty(navigator.clipboard, "writeText"); });
      });

      await journey.stage("Read a diagram and inspect its source; bad input stays readable", async () => {
        hub.supervisorSays(PELICAN, "# Evidence flows with the work\n\n```mermaid\nflowchart LR\nA[Build] --> B[Inspect]\nB --> C[Ship]\n```\n\n```mermaid\ninvalid diagram source\n```");
        await expect(log.getByRole("img", { name: "Mermaid diagram", exact: true })).toBeVisible();
        const frame = codeFrames(page).filter({ has: diagram(page) });
        const source = frame.getByRole("button", { name: "Show source from mermaid" });
        await source.focus(); await page.keyboard.press("Enter");
        await expect(frame.getByTestId("markdown-code")).toBeVisible();
        await expect(diagram(frame)).toBeHidden();
        const wrap = frame.getByRole("button", { name: "Wrap lines in mermaid" });
        await expect(wrap).toBeVisible();
        const expand = frame.getByRole("button", { name: /^(?:Expand|Collapse) mermaid$/ });
        await expand.focus(); await page.keyboard.press("Enter");
        await expect(expand).toHaveAttribute("aria-expanded", "true");
        await page.keyboard.press("Enter");
        await expect(expand).toHaveAttribute("aria-expanded", "false");
        await frame.getByRole("button", { name: "Show preview from mermaid" }).focus(); await page.keyboard.press("Enter");
        await expect(diagram(frame)).toBeVisible();
        await expect(expand).toBeHidden();
        await expect(wrap).toBeHidden();
        const fallback = codeFrames(page).filter({ hasText: "invalid diagram source" }).getByTestId("markdown-code");
        await expect(fallback).toHaveAttribute("data-rich-state", "fallback");
        await expect(fallback).toHaveText("invalid diagram source");
        expect(richRequests.some((url) => url.includes("chunk-rich-diagram"))).toBe(true);
        hub.supervisorSays(PELICAN, "```mermaid\nflowchart TD\n  A[Worker parks the task] --> B[Supervisor merges to the epic]\n  B --> C[Merge queue runs the suite]\n  C -->|green| D[main]\n  C -->|red| B\n```");
        const flow = codeFrames(page).filter({ hasText: "mermaid" }).filter({ has: page.getByText("Merge queue runs the suite") });
        const flowchart = diagram(flow).getByRole("img");
        await expect(flowchart).toBeVisible();
        await expect.poll(async () => (await flowchart.boundingBox())?.height ?? 0, { timeout: 5_000 }).toBeGreaterThan(288);
        expect(await flow.getByTestId("code-frame-content").evaluate((node) => node.scrollHeight - node.clientHeight)).toBe(0);
      });

      await journey.stage("Expand a unified diff", async () => {
        hub.supervisorSays(PELICAN, `The launch now requires evidence.\n\n\`\`\`diff\n${patch}\n\`\`\``);
        const summary = log.getByTestId("rich-diff").getByText(/^Show diff · \d+ lines$/);
        await expect(summary).toBeVisible();
        const diffLines = log.getByTestId("rich-diff").getByTestId("diff-line");
        await expect(diffLines).toHaveCount(0);
        await summary.click();
        await expect(diffLines.filter({ hasText: "+launchWithEvidence()" })).toHaveAttribute("data-change", "add");
        await expect(diffLines.filter({ hasText: "-launchWithoutEvidence()" })).toHaveAttribute("data-change", "remove");
        await summary.click();
        await expect.poll(() => page.evaluate(() => {
          const stored = JSON.parse(localStorage.getItem("commander.usage.v1") ?? "null") as { days?: Record<string, Record<string, number>> } | null;
          return Object.values(stored?.days ?? {}).some((actions) => (actions["rich-content.inspect"] ?? 0) >= 2);
        })).toBe(true);
        hub.supervisorSays(PELICAN, "Delivery got faster.\n\n```diff\n- delivered after 11.5 minutes\n+ delivered in about 1 second\n```");
        const handwritten = log.getByTestId("rich-diff").filter({ hasText: "delivered in about 1 second" });
        const tint = (change: string) => handwritten.locator(`[data-change="${change}"]`).evaluate((node) => getComputedStyle(node).backgroundColor);
        const [added, removed] = [await tint("add"), await tint("remove")];
        expect(added).not.toBe(removed);
        expect([added, removed]).not.toContain("rgba(0, 0, 0, 0)");
        await handwritten.screenshot({ path: testInfo.outputPath("handwritten-diff.png") });
      });

      await journey.stage("Decode an inline image without moving its file caption", async () => {
        let releaseImage!: () => void;
        const held = new Promise<void>((resolve) => { releaseImage = resolve; });
        let abortTicket!: () => void;
        const failedTicket = new Promise<void>((resolve) => { abortTicket = resolve; });
        let attempts = 0;
        await page.route(`${origin}/v1/sessions/${PELICAN}/artifacts/art-inline-image/ticket`, async (route) => {
          if (++attempts === 1) { await failedTicket; await route.abort("connectionrefused"); }
          else await route.fallback();
        });
        await page.route(content("art-inline-image"), async (route) => {
          await held;
          await route.fulfill({ contentType: "image/png", body: readFileSync(new URL("../media/evidence.png", import.meta.url)) });
        });
        hub.supervisorSays(PELICAN, "The screenshot is attached.", { attachments: [file("art-inline-image", "Evidence screenshot.png", "image/png")] });
        const image = log.getByRole("img", { name: "Evidence screenshot.png", exact: true });
        try {
          await attachmentCard(page, "Evidence screenshot.png").scrollIntoViewIfNeeded();
          await expect.poll(() => attempts).toBe(1);
          hub.hold(PELICAN); hub.drop(PELICAN);
          await expect(connection(page)).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
          abortTicket();
          const preview = attachmentCard(page, "Evidence screenshot.png").getByTestId("rich-media");
          await expect(previewNote(preview)).toBeVisible();
          await expect(preview).toBeVisible();
          hub.release(PELICAN);
          await expect(connection(page)).toContainText("Live", { timeout: 30_000 });
          await expect(image).toBeAttached(); await image.scrollIntoViewIfNeeded();
          expect(attempts).toBe(2);
          const caption = attachmentLink(log, "Evidence screenshot.png");
          const before = await caption.boundingBox();
          releaseImage();
          await expect.poll(() => image.evaluate((node: HTMLImageElement) => node.naturalWidth)).toBe(640);
          const after = await caption.boundingBox();
          expect(after!.y).toBeCloseTo(before!.y, 0);
          expect(after!.height).toBeCloseTo(before!.height, 0);
        } finally { abortTicket(); hub.release(PELICAN); releaseImage(); }
      });

      await journey.stage("Preview an SVG attachment inline and open it in the Stage", async () => {
        const name = "Release chart.svg";
        const mime = "image/svg+xml";
        await page.route(content("art-svg-chart"), route => route.fulfill({
          contentType: mime,
          body: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 640"><path fill="steelblue" d="M80 580V360h120v220zm160 0V260h120v320zm160 0V60h120v520z"/><path fill="crimson" d="M0 0h40v40H0zM600 0h40v40h-40zM0 600h40v40H0zM600 600h40v40h-40z"/></svg>',
        }));
        hub.supervisorSays(PELICAN, "The release chart is attached.", { attachments: [file("art-svg-chart", name, mime)] });
        const link = attachmentLink(log, name);
        await link.focus();
        await link.scrollIntoViewIfNeeded();
        const image = link.getByRole("img", { name, exact: true });
        await expect.poll(() => image.evaluate((node: HTMLImageElement) => node.naturalWidth)).toBeGreaterThan(0);
        await expect(image).toBeInViewport();
        await page.screenshot({ path: testInfo.outputPath("svg-inline.png") });
        await link.click();
        const viewer = page.getByRole("dialog", { name, exact: true });
        const chart = viewer.getByRole("img", { name, exact: true });
        await expect(chart).toBeVisible();
        await page.screenshot({ path: testInfo.outputPath("svg-viewer.png") });
        const outside = () => chart.evaluate(node => {
          const drawn = node.getBoundingClientRect(), canvas = node.parentElement!.getBoundingClientRect();
          return { near: Math.max(canvas.left - drawn.left, canvas.top - drawn.top), far: Math.max(drawn.right - canvas.right, drawn.bottom - canvas.bottom) };
        });
        const fitted = await outside();
        expect(Math.max(fitted.near, fitted.far)).toBeLessThanOrEqual(1);
        for (let step = 0; step < 4; step++) await viewer.getByRole("button", { name: "Zoom in" }).click();
        const canvas = (await chart.locator("..").boundingBox())!;
        const drag = async (from: number, to: number) => {
          for (let pull = 0; pull < 3; pull++) {
            await page.mouse.move(canvas.x + canvas.width * from, canvas.y + canvas.height * from);
            await page.mouse.down();
            await page.mouse.move(canvas.x + canvas.width * to, canvas.y + canvas.height * to);
            await page.mouse.up();
          }
        };
        await drag(0.95, 0.05);
        expect((await outside()).far, "the far corner comes into view").toBeLessThanOrEqual(1);
        await drag(0.05, 0.95);
        expect((await outside()).near, "the near corner comes into view").toBeLessThanOrEqual(1);
        await viewer.getByRole("button", { name: "Close", exact: true }).click();
        await expect(viewer).toBeHidden();
      });

      await journey.stage("Display an SVG with scripts as an inert image", async () => {
        const name = "Scripted chart.svg";
        const mime = "image/svg+xml";
        const canary = "svg-preview-canary";
        let executed = false;
        page.on("console", message => { if (message.text() === canary) executed = true; });
        await page.route(content("art-scripted-chart"), route => route.fulfill({
          contentType: mime,
          body: `<svg xmlns="http://www.w3.org/2000/svg" id="${canary}" width="640" height="360" onload="console.log('${canary}')"><script>console.log('${canary}')</script><circle cx="320" cy="180" r="100" fill="steelblue"/></svg>`,
        }));
        hub.supervisorSays(PELICAN, "A second chart is attached.", { attachments: [file("art-scripted-chart", name, mime)] });
        const link = attachmentLink(log, name);
        await link.focus();
        await link.scrollIntoViewIfNeeded();
        const preview = link.getByTestId("rich-media");
        await expect(preview.locator("img")).toHaveJSProperty("naturalWidth", 640);
        await expect(preview.locator("svg, script, [onload], object, embed, iframe")).toHaveCount(0);
        await expect(page.locator(`#${canary}`)).toHaveCount(0);
        expect(executed).toBe(false);
      });

      await journey.stage("Play video and audio on demand; unavailable files keep Open", async () => {
        const videoRanges: string[] = [];
        await page.route(content("art-inline-video"), (route) => {
          const request = route.request();
          if (new URL(request.url()).searchParams.get("t")?.endsWith("-1")) return route.fulfill({ status: 401, json: { error: "ticket_expired" } });
          const bytes = readFileSync(new URL("../media/evidence.webm", import.meta.url));
          const range = request.headers().range;
          if (range) {
            videoRanges.push(range);
            const match = /^bytes=(\d+)-(\d*)$/.exec(range)!;
            const start = Number(match[1]), end = match[2] ? Math.min(Number(match[2]), bytes.length - 1) : bytes.length - 1;
            return route.fulfill({ status: 206, contentType: "video/webm", headers: { "accept-ranges": "bytes", "content-range": `bytes ${start}-${end}/${bytes.length}` }, body: bytes.subarray(start, end + 1) });
          }
          return route.fulfill({ contentType: "video/webm", body: bytes });
        });
        await page.route(content("art-inline-audio"), (route) => route.fulfill({ contentType: "audio/wav", body: readFileSync(new URL("../media/evidence.wav", import.meta.url)) }));
        hub.supervisorSays(PELICAN, "The recording and audio are attached.", { attachments: [file("art-inline-video", "Evidence video.webm", "video/webm"), file("art-inline-audio", "Evidence audio.wav", "audio/wav"), file("art-local-preview", "Local screenshot.png", "image/png")] });
        for (const name of ["Evidence video.webm", "Evidence audio.wav"]) {
          const attachment = attachmentCard(page, name);
          const preview = attachment.getByTestId("rich-media");
          const thread = readingThread(page);
          const box = (await thread.boundingBox())!;
          const delta = await preview.evaluate(node => {
            const thread = node.closest<HTMLElement>(".thread")!;
            return node.getBoundingClientRect().top - thread.getBoundingClientRect().top - thread.clientHeight / 4;
          });
          await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
          await page.mouse.wheel(0, delta);
          await expect(preview).toHaveAttribute("data-preview-state", "ready");
          const player = log.getByLabel(name, { exact: true });
          const play = name.endsWith(".wav") ? preview.getByRole("button", { name: "Play", exact: true }) : undefined;
          await expect(play ?? player).toBeVisible();
          await expect.poll(() => player.evaluate((node: HTMLMediaElement) => node.duration)).toBeGreaterThan(0);
          if (play) await play.click();
          else {
            await expect(preview.getByText(/^\d+:\d\d$/)).toBeVisible();
            await player.evaluate((node: HTMLMediaElement) => node.play().catch(() => undefined));
          }
          await expect.poll(() => player.evaluateAll((nodes) => nodes.some((node) => {
            const media = node as HTMLMediaElement;
            return media.readyState > 0 && (!media.paused || media.played.length > 0 || media.ended);
          }))).toBe(true);
          expect(await player.evaluate((node: HTMLMediaElement) => { node.pause(); return node.duration; })).toBeGreaterThan(0);
        }
        expect(videoRanges.some((range) => range.startsWith("bytes="))).toBe(true);
        const unavailable = attachmentCard(page, "Local screenshot.png");
        await unavailable.getByRole("link").focus();
        await unavailable.scrollIntoViewIfNeeded();
        await expect(previewNote(unavailable.getByTestId("rich-media"))).toBeVisible();
        await expect(unavailable.getByRole("link")).toBeVisible();
        for (const id of ["art-inline-image", "art-inline-video", "art-inline-audio", "art-local-preview"]) expect(hub.previewTicketRequests.filter((value) => value === id)).toHaveLength(id === "art-inline-video" ? 2 : 1);
        expect(hub.artifactRequests).toEqual([]);
        const csp = await page.evaluate(() => (window as unknown as { richCspViolations: Array<{ directive: string; source: string; blocked: string }> }).richCspViolations);
        await testInfo.attach("csp-events", { body: JSON.stringify(csp, null, 2), contentType: "application/json" });
        expect(csp.filter((event) => !(event.directive === "style-src-elem" && event.source === ""))).toEqual([]);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      });
    });
  });
}


test("HUB-J22 a missing viewer chunk offers Reload and restores the unsent draft", journeyPart, async ({ page, journey }, info) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const composer = page.getByRole("textbox", { name: "Your message", exact: true });
  await journey.open();
  await conversationRow(page).click();
  await hub.socketOpen(PELICAN);
  await composer.fill("Keep these words through the update.");
  await page.route("**/chunk-rich-media-*.js", route => route.fulfill({ status: 404, body: "" }));
  hub.supervisorSays(PELICAN, "The screenshot is attached.", { attachments: [file("art-inline-image", "Evidence screenshot.png", "image/png")] });
  const notice = page.getByRole("status", { name: "Notice", exact: true });
  await expect(notice).toContainText("Commander was updated. Reload to see images.");
  await page.screenshot({ path: info.outputPath("stale-viewer-reload.png") });
  await page.unroute("**/chunk-rich-media-*.js");
  await Promise.all([
    page.waitForEvent("domcontentloaded"),
    notice.getByRole("button", { name: "Reload", exact: true }).click(),
  ]);
  await expect(composer).toHaveValue("Keep these words through the update.");
});

test("HUB-J22 unavailable syntax color retains source and reading controls", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  await page.route("**/chunk-rich-syntax-*.js", route => route.abort("failed"));
  await journey.stage("Open source when its color chunk is unavailable", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
    const source = 'const unsafe = "<script>still text</script>"; // no colors';
    await hub.socketOpen(PELICAN);
    hub.supervisorSays(PELICAN, `\`\`\`ts fallback.ts\n${source}\n\`\`\``);
    const frame = codeFrames(page);
    await expect(frame.getByTestId("markdown-code")).toHaveAttribute("data-syntax-state", "plain");
    await expect(frame.getByRole("code")).toHaveText(source, { useInnerText: false });
    await expect(frame.getByTestId("code-syntax-status")).toBeVisible();
    await expect(frame.locator("script")).toHaveCount(0);
    const wrap = frame.getByRole("button", { name: "Wrap lines in fallback.ts" });
    await wrap.focus(); await page.keyboard.press("Enter");
    await expect(wrap).toHaveAttribute("aria-pressed", "true");
    await frame.getByRole("button", { name: "Copy source from fallback.ts" }).click();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(source);
    await expect(frame.getByRole("status")).toBeVisible();
  });
});

for (const variant of variants) {
  test.describe(`inline reply images ${variant.name}`, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme });
    test(`HUB-J22 inline reply images · ${variant.name}`, journeyPart, async ({ page, journey }, testInfo) => {
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
      const png = readFileSync(new URL("../media/evidence.png", import.meta.url));
      const shown = "/repo/qa/desktop.png", relative = "cas-85bfb/after/desktop.png", spaced = "/repo/qa/Screenshot (1) phone.png";
      const admitted = [`file-${Buffer.from(shown).toString("base64url")}`, `local-${Buffer.from(relative).toString("base64url")}`, `file-${Buffer.from(spaced).toString("base64url")}`];
      const tickets: string[] = [];
      await page.route(`**/v1/sessions/${PELICAN}/artifacts/*/ticket`, route => {
        const id = decodeURIComponent(new URL(route.request().url()).pathname.split("/")[5]!);
        tickets.push(id);
        return admitted.includes(id) ? route.fulfill({ json: { ticket: "fixture-local", expires_at: new Date(journeyNow() + 60_000).toISOString() } }) : route.fulfill({ status: 404, json: { error: "not_found" } });
      });
      let releaseBytes!: () => void;
      const bytesHeld = new Promise<void>(resolve => { releaseBytes = resolve; });
      for (const id of admitted) await page.route(`**/v1/sessions/${PELICAN}/artifacts/${id}/content?*`, async route => { await bytesHeld; await route.fulfill({ contentType: "image/png", body: png, headers: { "cache-control": "private, no-store" } }); });
      await page.route("https://example.com/phone.svg", route => route.fulfill({ contentType: "image/svg+xml", body: '<svg xmlns="http://www.w3.org/2000/svg" width="390" height="844"><rect width="390" height="844" fill="steelblue"/><circle cx="195" cy="120" r="60" fill="white"/></svg>' }));
      const log = page.getByRole("log");
      await journey.stage("A supervisor reply shows its screenshot inline and names the refused image", async () => {
        await journey.open();
        await conversationRow(page).click();
        await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
        await hub.socketOpen(PELICAN);
        hub.supervisorSays(PELICAN, `Epic progress, ready for review.\n\n![Epic progress at desktop width](${shown})\n\n![Outside the write roots](/etc/shadow.png)\n\n![Remote](http://example.com/x.png)\n\n![Phone screen](https://example.com/phone.svg)`);
        const image = log.getByRole("img", { name: "Epic progress at desktop width" });
        await expect(image).toBeVisible();
        await expect(log.getByRole("button", { name: "Epic progress at desktop width. Enlarge image" })).toHaveAttribute("data-state", "loading");
        await page.screenshot({ path: testInfo.outputPath(`inline-reply-image-${variant.width}-${variant.scheme}-before-load.png`) });
        releaseBytes();
        await expect(log.getByRole("button", { name: "Epic progress at desktop width. Enlarge image" })).toHaveAttribute("data-state", "ready");
        expect(await image.evaluate(node => (node as HTMLImageElement).naturalWidth)).toBeGreaterThan(0);
        await expect(log.getByText(/^\/etc\/shadow\.png · Preview unavailable/)).toBeVisible();
        await expect(log).not.toContainText("![Outside the write roots]");
        await expect(log).toContainText("![Remote](http://example.com/x.png)");
        const phone = log.getByRole("button", { name: "Phone screen. Enlarge image" });
        await expect(phone).toHaveAttribute("data-state", "ready");
        const shape = (await phone.boundingBox())!;
        expect(shape.width / shape.height).toBeCloseTo(390 / 844, 1);
        expect(shape.height).toBeLessThanOrEqual(variant.height * 0.8 + 1);
        expect(tickets.filter(id => id.includes("example.com"))).toEqual([]);
        const box = (await image.boundingBox())!;
        expect(box.width).toBeLessThanOrEqual(variant.width);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        await page.screenshot({ path: testInfo.outputPath(`inline-reply-image-${variant.width}-${variant.scheme}.png`) });
        if (process.env.REPLY_IMAGE_QA) await page.screenshot({ path: `${process.env.REPLY_IMAGE_QA}/inline-reply-image-${variant.width}-${variant.scheme}.png` });
      });
      await journey.stage("Read quotes, rules, struck text, tasks and a four-level list", async () => {
        hub.supervisorSays(PELICAN, "The plan, as agreed.\n\n> Ship the hub route first.\n>> Agreed, then the cards.\n\n---\n\n~~Three renderers~~ One renderer.\n\n- [x] Hub route\n- [ ] Cards\n  - Images\n    - Compare\n      - Swipe and side by side");
        const reply = log.locator(".conversation-turn").filter({ hasText: "The plan, as agreed." });
        await expect(reply.getByRole("blockquote").first()).toContainText("Ship the hub route first.");
        await expect(reply.getByRole("blockquote")).toHaveCount(2);
        await expect(reply.getByRole("separator")).toBeVisible();
        await expect(reply.getByRole("deletion")).toHaveText("Three renderers");
        await expect(reply.getByRole("img", { name: "Done", exact: true })).toBeVisible();
        await expect(reply.getByRole("img", { name: "To do", exact: true })).toBeVisible();
        const indents = await Promise.all(["Cards", "Images", "Compare", "Swipe and side by side"].map(async text => (await reply.getByText(text, { exact: false }).last().boundingBox())!.x));
        expect(indents).toEqual([...indents].sort((a, b) => a - b));
        expect(new Set(indents).size, "every level is indented from the last").toBe(4);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        await reply.screenshot({ path: testInfo.outputPath(`markdown-blocks-${variant.width}-${variant.scheme}.png`) });
      });
      await journey.stage("Tap the image to enlarge it, then close back to the reply", async () => {
        const opener = log.getByRole("button", { name: "Epic progress at desktop width. Enlarge image" });
        await opener.click();
        const viewer = page.getByRole("dialog", { name: "Epic progress at desktop width", exact: true });
        await expect(viewer).toBeVisible();
        if (process.env.REPLY_IMAGE_QA) await page.screenshot({ path: `${process.env.REPLY_IMAGE_QA}/inline-reply-image-${variant.width}-${variant.scheme}-enlarged.png` });
        await page.keyboard.press("Escape");
        await expect(viewer).toBeHidden();
        await expect(opener).toBeFocused();
      });
      await journey.stage("See three pictures, then read each refused contact-sheet path and open the remaining picture", async () => {
        hub.supervisorSays(PELICAN, `Three concepts\n\n![Concept A](file://${shown})\n![Concept B](<${spaced}>)\n![Concept C](/repo/qa/desktop.png)`);
        const concepts = log.locator(".conversation-turn").filter({ hasText: "Three concepts" });
        for (const name of ["Concept A", "Concept B", "Concept C"]) {
          const concept = concepts.getByRole("button", { name: `${name}. Enlarge image` });
          await concept.scrollIntoViewIfNeeded();
          await expect(concept).toHaveAttribute("data-state", "ready");
          expect((await concept.boundingBox())!.width).toBeGreaterThanOrEqual(120);
        }
        await concepts.screenshot({ path: testInfo.outputPath("contact-sheet-three.png") });
        const refused = ["![Gone one](/repo/a.png)", "![Gone two](/repo/b.png)", "![Gone three](/repo/c.png)"];
        const unavailable = (line: string) => `${line.slice(line.indexOf("(") + 1, -1)} · Preview unavailable. Check file access or reload to try again.`;
        for (const mixed of [false, true]) {
          const title = mixed ? "One picture available" : "All pictures refused";
          const lines = mixed ? [refused[0]!, `![Remaining picture](${relative})`, refused[2]!] : refused;
          hub.supervisorSays(PELICAN, `${title}\n\n${lines.join("\n")}`);
          const reply = log.locator(".conversation-turn").filter({ hasText: title });
          const remaining = reply.getByRole("button", { name: "Remaining picture. Enlarge image" });
          const refusedLines = lines.filter(line => refused.includes(line));
          for (const line of refusedLines) await expect(reply).toContainText(unavailable(line));
          await expect(reply).not.toContainText("![");
          await expect(reply.locator(".markdown-image")).toHaveCount(mixed ? 1 : 0);
          if (mixed) await expect(remaining).toHaveAttribute("data-state", "ready");
          await reply.screenshot({ path: testInfo.outputPath(`contact-sheet-${mixed ? "mixed" : "refused"}.png`) });
          const groups = reply.getByRole("group", { name: /^\d+ images?$/ });
          await expect(groups).toHaveCount(mixed ? 1 : 0);
          if (mixed) await expect(groups).toHaveAccessibleName("1 image");

          let bottom = -Infinity;
          for (const line of refusedLines) {
            const source = reply.getByText(unavailable(line), { exact: true });
            await expect(source).toBeVisible();
            const box = (await source.boundingBox())!;
            expect(box.y).toBeGreaterThanOrEqual(bottom);
            bottom = box.y + box.height;
            expect(await source.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
          }
          if (mixed) {
            await remaining.click();
            const stage = page.getByRole("dialog", { name: "Remaining picture", exact: true });
            await expect(stage.getByRole("img", { name: "Remaining picture", exact: true })).toBeVisible();
            await page.keyboard.press("Escape");
            await expect(remaining).toBeFocused();
          }
        }
      });
    });
  });
}

for (const variant of variants) {
  const isPhone = variant.name.startsWith("phone");
  const slug = variant.name.replaceAll(" ", "-");
  test.describe(`reply screenshot comparison · ${variant.name}`, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme, hasTouch: isPhone });
    test(`HUB-J22 before and after screenshots compare by drag, keyboard and side by side · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], baseUrls: { atlas: new URL(baseURL!).origin } });
      const before = readFileSync(new URL("../media/evidence.png", import.meta.url));
      const after = Buffer.from(await page.evaluate(async data => {
        const image = new Image(); image.src = data; await image.decode();
        const canvas = document.createElement("canvas"); canvas.width = 320; canvas.height = 360;
        canvas.getContext("2d")!.drawImage(image, 0, 0, 320, 360);
        return canvas.toDataURL("image/png").split(",")[1]!;
      }, `data:image/png;base64,${before.toString("base64")}`), "base64");
      const refs = isPhone ? ["/repo/before.png", "/repo/after.png"] : ["cas-d7e6/before.png", "artifact:art-compare-after"];
      const ids = refs.map(ref => ref.startsWith("artifact:") ? ref.slice(9) : `${ref.startsWith("/") ? "file" : "local"}-${Buffer.from(ref).toString("base64url")}`);
      let releaseBytes!: () => void;
      const held = new Promise<void>(resolve => { releaseBytes = resolve; });
      await page.route(`**/v1/sessions/${PELICAN}/artifacts/*/ticket`, route => {
        const id = decodeURIComponent(new URL(route.request().url()).pathname.split("/")[5]!);
        return ids.includes(id) ? route.fulfill({ json: { ticket: "compare-ticket", expires_at: new Date(journeyNow() + 60_000).toISOString(), name: id === ids[0] ? "Before.png" : "After.png", mime: "image/png" } }) : route.fulfill({ status: 404, json: { error: "not_found" } });
      });
      for (let index = 0; index < ids.length; index++) await page.route(`**/v1/sessions/${PELICAN}/artifacts/${ids[index]}/content?*`, async route => {
        await held; await route.fulfill({ contentType: "image/png", body: index === 0 ? before : after });
      });
      const log = page.getByRole("log");
      const compare = log.getByRole("group", { name: "Before and after screenshots" });
      const slider = compare.getByRole("slider", { name: "Before and after divider" });
      const capture = async (suffix: string) => {
        const filename = `compare-${slug}-${suffix}.png`;
        await page.screenshot({ path: testInfo.outputPath(filename) });
        if (process.env.REPLY_COMPARE_QA) {
          mkdirSync(process.env.REPLY_COMPARE_QA, { recursive: true });
          await page.screenshot({ path: `${process.env.REPLY_COMPARE_QA}/${filename}` });
        }
      };
      await journey.stage("Read one comparison while different-sized screenshots load without moving the reply", async () => {
        await journey.open(); await conversationRow(page).click();
        await expect(connection(page)).toHaveAttribute("data-phase", "live"); await hub.socketOpen(PELICAN);
        await expect(readingThread(page).getByTestId("empty")).toHaveAttribute("data-state", "empty");
        hub.supervisorSays(PELICAN, `Review the change.\n\n![Before: conversation](${refs[0]})\n\n![After: conversation](${refs[1]})\n\nThe next line stays in place.`);
        await expect(compare).toBeVisible();
        const following = log.getByText("The next line stays in place.", { exact: true });
        await expect(following).toBeVisible();
        let top: number | undefined;
        await expect.poll(async () => top = (await following.boundingBox())?.y).toBeDefined();
        releaseBytes();
        for (const name of ["Before: conversation", "After: conversation"]) await expect(compare.getByRole("button", { name: `${name}. Enlarge image` })).toHaveAttribute("data-state", "ready");
        await expect.poll(async () => {
          const box = await following.boundingBox();
          return box ? Math.abs(box.y - top!) : Infinity;
        }).toBeLessThanOrEqual(1);
        expect(await compare.getByRole("img", { name: "Before: conversation" }).evaluate((image: HTMLImageElement) => [image.naturalWidth, image.naturalHeight])).toEqual([640, 360]);
        expect(await compare.getByRole("img", { name: "After: conversation" }).evaluate((image: HTMLImageElement) => [image.naturalWidth, image.naturalHeight])).toEqual([320, 360]);
      });
      await journey.stage("Drag the divider with mouse or touch, then use the keyboard", async () => {
        const handle = compare.locator(".image-compare-handle");
        const stageEl = compare.locator(".image-compare-stage");
        const beforeBadge = compare.locator('.image-compare-pane[data-side="before"] > .image-compare-badge');
        const afterBadge = compare.locator('.image-compare-pane[data-side="after"] > .image-compare-badge');
        const stage = (await stageEl.boundingBox())!;
        const sampleStage = async (fx: number, fy: number) => {
          const shot = await stageEl.screenshot();
          return page.evaluate(async ([data, px, py]: [string, number, number]) => {
            const img = new Image(); img.src = data; await img.decode();
            const canvas = document.createElement("canvas");
            canvas.width = img.naturalWidth; canvas.height = img.naturalHeight;
            const ctx = canvas.getContext("2d")!;
            ctx.drawImage(img, 0, 0);
            const [r, g, b] = ctx.getImageData(Math.round(img.naturalWidth * px), Math.round(img.naturalHeight * py), 1, 1).data;
            return [r!, g!, b!] as const;
          }, [`data:image/png;base64,${shot.toString("base64")}`, fx, fy] as [string, number, number]);
        };
        const isPurple = ([r, g, b]: readonly [number, number, number]) => b - g > 80 && r < 150;
        const isGreen = ([r, g, b]: readonly [number, number, number]) => g - r > 35 && g - b > 20;
        const isNeutralBar = ([r, g, b]: readonly [number, number, number]) => Math.max(r, g, b) - Math.min(r, g, b) <= 25;

        const start = (await handle.boundingBox())!;
        const x = stage.x + stage.width * 0.75, y = start.y + start.height / 2;
        if (isPhone) {
          const touch = await page.context().newCDPSession(page);
          await touch.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: start.x + start.width / 2, y }] });
          await touch.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x, y }] });
          await touch.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
          await touch.detach();
        } else {
          await page.mouse.move(start.x + start.width / 2, y); await page.mouse.down();
          await page.mouse.move(x, y); await page.mouse.up();
        }
        await expect(slider).toHaveValue("75");
        await expect(slider).toHaveAttribute("aria-valuetext", "75% After, 25% Before");
        const moved = (await handle.boundingBox())!;
        expect(Math.abs(moved.x + moved.width / 2 - x)).toBeLessThanOrEqual(1);
        await slider.focus(); await page.keyboard.press("Home");
        await expect(slider).toHaveValue("0");
        await expect(slider).toHaveAttribute("aria-valuetext", "0% After, 100% Before");
        expect(isPurple(await sampleStage(0.12, 0.75))).toBe(true);
        expect(isGreen(await sampleStage(0.88, 0.75))).toBe(true);
        await capture("swipe-0");
        await page.keyboard.press("End");
        await expect(slider).toHaveValue("100");
        await expect(slider).toHaveAttribute("aria-valuetext", "100% After, 0% Before");
        expect(isNeutralBar(await sampleStage(0.12, 0.75))).toBe(true);
        expect(isNeutralBar(await sampleStage(0.88, 0.75))).toBe(true);
        await capture("swipe-100");
        await page.keyboard.press("ArrowLeft"); await expect(slider).toHaveValue("99");
        await page.keyboard.press("Home");
        for (let step = 0; step < 5; step++) await page.keyboard.press("PageUp");
        await expect(slider).toHaveValue("50");
        await expect(slider).toHaveAttribute("aria-valuetext", "50% After, 50% Before");
        expect(isNeutralBar(await sampleStage(0.12, 0.75))).toBe(true);
        expect(isGreen(await sampleStage(0.88, 0.75))).toBe(true);
        await expect(beforeBadge).toBeVisible(); await expect(beforeBadge).toHaveText("Before");
        await expect(afterBadge).toBeVisible(); await expect(afterBadge).toHaveText("After");
        const afterSwipeBox = (await afterBadge.boundingBox())!;
        const beforeSwipeBox = (await beforeBadge.boundingBox())!;
        const centerHandle = (await handle.boundingBox())!;
        expect(afterSwipeBox.x).toBeGreaterThanOrEqual(stage.x);
        expect(afterSwipeBox.x + afterSwipeBox.width).toBeLessThan(centerHandle.x);
        expect(beforeSwipeBox.x).toBeGreaterThan(centerHandle.x + centerHandle.width);
        expect(beforeSwipeBox.x + beforeSwipeBox.width).toBeLessThanOrEqual(stage.x + stage.width);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        await capture("swipe");
      });
      await journey.stage("Choose 2-up, onion skin and difference, tap an image, and close the Stage", async () => {
        const toggle = compare.getByRole("button", { name: "2-up", exact: true });
        const height = (await compare.boundingBox())!.height;
        await toggle.click(); await expect(toggle).toHaveAttribute("aria-pressed", "true");
        const left = (await compare.getByRole("img", { name: "Before: conversation" }).boundingBox())!;
        const right = (await compare.getByRole("img", { name: "After: conversation" }).boundingBox())!;
        expect(Math.abs(left.width - right.width)).toBeLessThanOrEqual(1);
        expect(left.width / left.height).toBeCloseTo(640 / 360, 1);
        const beforeSideBadge = compare.locator('.image-compare-pane[data-side="before"] > .image-compare-badge');
        const afterSideBadge = compare.locator('.image-compare-pane[data-side="after"] > .image-compare-badge');
        await expect(beforeSideBadge).toBeVisible(); await expect(beforeSideBadge).toHaveText("Before");
        await expect(afterSideBadge).toBeVisible(); await expect(afterSideBadge).toHaveText("After");
        const beforeSideBox = (await beforeSideBadge.boundingBox())!;
        const afterSideBox = (await afterSideBadge.boundingBox())!;
        expect(beforeSideBox.x).toBeGreaterThanOrEqual(left.x);
        expect(beforeSideBox.x + beforeSideBox.width).toBeLessThan(left.x + left.width);
        expect(afterSideBox.x).toBeGreaterThanOrEqual(right.x);
        expect(afterSideBox.x + afterSideBox.width).toBeLessThan(right.x + right.width);
        expect(Math.abs(left.x - right.x)).toBeLessThanOrEqual(1);
        expect(Math.abs(left.y + left.height - right.y)).toBeLessThanOrEqual(1);
        expect(beforeSideBox.y + beforeSideBox.height).toBeLessThan(afterSideBox.y);
        expect((await compare.boundingBox())!.height, "two full-width pictures stand taller than one").toBeGreaterThan(height);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        await capture("side");

        const stageEl = compare.locator(".image-compare-stage");
        const sample = async (fx: number, fy: number, target = stageEl) => {
          const shot = await target.screenshot();
          return page.evaluate(async ([data, px, py]: [string, number, number]) => {
            const img = new Image(); img.src = data; await img.decode();
            const canvas = document.createElement("canvas"); canvas.width = img.naturalWidth; canvas.height = img.naturalHeight;
            const ctx = canvas.getContext("2d")!; ctx.drawImage(img, 0, 0);
            const [r, g, b] = ctx.getImageData(Math.round(img.naturalWidth * px), Math.round(img.naturalHeight * py), 1, 1).data;
            return [r!, g!, b!] as const;
          }, [`data:image/png;base64,${shot.toString("base64")}`, fx, fy] as [string, number, number]);
        };
        const afterPicture = compare.locator('.image-compare-pane[data-side="after"] > .markdown-image');
        const onion = compare.getByRole("button", { name: "Onion skin", exact: true });
        await onion.click(); await expect(onion).toHaveAttribute("aria-pressed", "true"); await expect(toggle).toHaveAttribute("aria-pressed", "false");
        await expect(slider).toBeEnabled(); await expect(slider).toHaveValue("50");
        expect((await compare.boundingBox())!.height).toBe(height);
        await expect(slider).toHaveAttribute("aria-valuetext", "After at 50% over Before");
        await expect(afterPicture).toHaveCSS("opacity", "0.5");
        await slider.focus(); await page.keyboard.press("Home");
        await expect(afterPicture).toHaveCSS("opacity", "0");
        await page.keyboard.press("End");
        await expect(afterPicture).toHaveCSS("opacity", "1");
        for (let step = 0; step < 5; step++) await page.keyboard.press("PageDown");
        await expect(slider).toHaveValue("50");
        await capture("onion");

        const difference = compare.getByRole("button", { name: "Difference", exact: true });
        await difference.click(); await expect(difference).toHaveAttribute("aria-pressed", "true"); await expect(onion).toHaveAttribute("aria-pressed", "false");
        await expect(compare.locator(".image-compare-slider")).toBeDisabled();
        await expect(afterPicture).toHaveCSS("mix-blend-mode", "difference");
        await expect(afterPicture).toHaveCSS("opacity", "1");
        expect(Math.max(...await sample(0.4, 0.75)), "equal pixels cancel to black").toBeLessThan(40);
        const outside = await sample(0.12, 0.75);
        expect(outside[2] - outside[1], "Before alone keeps its purple").toBeGreaterThan(80);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        await capture("difference");

        const opener = compare.getByRole("button", { name: "After: conversation. Enlarge image" });
        if (isPhone) await opener.tap(); else await opener.click();
        const viewer = page.getByRole("dialog", { name: "Before: conversation / After: conversation", exact: true });
        await expect(viewer).toBeVisible(); await expect(viewer.getByRole("img", { name: "After: conversation" })).toBeVisible();
        const large = viewer.getByRole("group", { name: "Before and after screenshots" });
        for (const mode of ["2-up", "Onion skin", "Difference"]) await expect(large.getByRole("button", { name: mode, exact: true })).toHaveAttribute("aria-pressed", "false");
        const largeStage = large.locator(".image-compare-stage");
        const room = (await largeStage.boundingBox())!;
        const [beforeWide, afterWide] = [640, 320].map(width => width * Math.min(room.width / width, room.height / 360)) as [number, number];
        if (beforeWide - afterWide > 40) {
          const between = 0.5 - (beforeWide + afterWide) / 4 / room.width;
          const largeSlider = large.getByRole("slider", { name: "Before and after divider" });
          await largeSlider.focus(); await page.keyboard.press("Home");
          const alone = await sample(between, 0.75, largeStage);
          expect(alone[2] - alone[1], "with After swiped away the point is Before's purple").toBeGreaterThan(80);
          await page.keyboard.press("End");
          const bar = await sample(between, 0.75, largeStage);
          expect(Math.max(...bar) - Math.min(...bar), "After's bar hides Before").toBeLessThanOrEqual(25);
        }
        await large.getByRole("button", { name: "2-up", exact: true }).click();
        const [largeBefore, largeAfter] = [(await large.getByRole("img", { name: "Before: conversation" }).boundingBox())!, (await large.getByRole("img", { name: "After: conversation" }).boundingBox())!];
        if (isPhone) expect(Math.abs(largeBefore.y + largeBefore.height - largeAfter.y)).toBeLessThanOrEqual(1);
        else expect(Math.abs(largeBefore.x + largeBefore.width - largeAfter.x)).toBeLessThanOrEqual(1);
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        await capture("stage");
        await page.keyboard.press("Escape"); await expect(viewer).toBeHidden(); await expect(opener).toBeFocused();
        await difference.click(); await expect(difference).toHaveAttribute("aria-pressed", "false"); await expect(slider).toBeEnabled();
      });
    });
  });
}

const evidence = (name: string) => readFileSync(new URL(`../media/${name}`, import.meta.url)).toString("base64");
const REPORT = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="color-scheme" content="light dark"><title>Report</title>
<style>
/* Design tokens. Paste this <style> block into a page to reuse them. */
:root { color-scheme: light dark; --paper: rgb(247, 244, 238); --ink: rgb(27, 29, 35); }
@media (prefers-color-scheme: dark) { :root { --paper: rgb(21, 23, 29); --ink: rgb(242, 240, 234); } }
body { margin: 0; padding: 16px; background: var(--paper); color: var(--ink); font-family: sans-serif; }
.steps { display: flex; flex-wrap: wrap; gap: 2rem; }
img, svg, video { max-width: 100%; height: auto; }
</style></head>
<body><h1 style="letter-spacing: 2px">HTML report ready</h1>
<div class="steps"><span>Shop</span><span>Orders</span><span>Refunds</span></div>
<svg role="img" aria-label="Lane diagram" width="40" height="40" viewBox="0 0 40 40"><circle cx="20" cy="20" r="18" fill="navy"/></svg>
<img alt="Inline chart" width="1328" height="664" src="data:image/png;base64,${evidence("evidence.png")}">
<video aria-label="Before clip" controls muted playsinline src="data:video/webm;base64,${evidence("evidence.webm")}"></video>
<video aria-label="After clip" controls muted playsinline src="data:video/webm;base64,${evidence("evidence.webm")}"></video>
<p><button type="button">Count</button> <output>loading</output></p><canvas width="40" height="40"></canvas>
<script src="./assets/app.js"></script>
</body></html>`;
const REPORT_FILES = {
  "assets/app.js": { mime: "text/javascript", body: `
    const pen = document.querySelector("canvas").getContext("2d"), output = document.querySelector("output");
    fetch("./data.json").then(answer => answer.json()).then(({ colour, start }) => {
      pen.fillStyle = colour; pen.fillRect(0, 0, 40, 40); output.value = start;
      document.querySelector("button").onclick = () => { output.value = Number(output.value) + 1; };
    });` },
  "data.json": { mime: "application/json", body: '{"colour":"rgb(47, 111, 222)","start":41}' },
};
type ServedFile = { path: string; name: string; mime: string; body: Buffer; id: string };
const REPORT_PAPER = { light: "rgb(247, 244, 238)", dark: "rgb(21, 23, 29)" } as const;
const REPORT_INK = { light: "rgb(27, 29, 35)", dark: "rgb(242, 240, 234)" } as const;

const replyFiles = async (page: Page, journey: Parameters<Parameters<typeof test>[2]>[0]["journey"], origin: string) => {
  const files = [
    { path: "/repo/.cas/worktrees/worker/QA screenshot.png", name: "QA screenshot.png", mime: "image/png", body: readFileSync(new URL("../media/evidence.png", import.meta.url)) },
    { path: "/Downloads/Report.pdf", name: "Report.pdf", mime: "application/pdf", body: readFileSync(new URL("../media/evidence.pdf", import.meta.url)) },
    { path: "/repo/docs/report.html", name: "report.html", mime: "text/html", body: Buffer.from(REPORT) },
    { path: "/repo/docs/notes.md", name: "notes.md", mime: "text/markdown", body: Buffer.from("# Markdown report ready\n\n**Reviewed** on the owning machine.\n\n- [x] Checked\n\n![Evidence beside the notes](../evidence.png)") },
  ].map(file => ({ ...file, id: `file-${Buffer.from(file.path).toString("base64url")}` }));
  const report = files[2]!;
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], baseUrls: { atlas: origin }, visualPages: { [report.id]: { mime: "text/html; charset=utf-8", body: REPORT }, ...REPORT_FILES } });
  const later = { ...files[0]!, path: "/repo/later.png", name: "Later screenshot.png", id: `file-${Buffer.from("/repo/later.png").toString("base64url")}` };
  const named = { ...files[0]!, path: "/repo/evidence.png", name: "evidence.png", id: `file-${Buffer.from("/repo/evidence.png").toString("base64url")}` };
  const previews = [...files, later, named];
  const tickets: string[] = [];
  await page.route(`**/v1/sessions/${PELICAN}/artifacts/*/ticket`, route => {
    const id = decodeURIComponent(new URL(route.request().url()).pathname.split("/")[5]!);
    tickets.push(id);
    const file = previews.find(file => file.id === id);
    return file ? route.fulfill({ json: { ticket: "file-card-ticket", expires_at: new Date(journeyNow() + 60_000).toISOString(), name: file.name, mime: file.mime } }) : route.fulfill({ status: 404, json: { error: "not_found" } });
  });
  for (const file of previews) await page.route(`**/v1/sessions/${PELICAN}/artifacts/${file.id}/content?*`, route => route.fulfill({ contentType: file.mime.startsWith("text/") ? "text/plain; charset=utf-8" : file.mime, body: file.body }));
  return { hub, files, report, later, named, tickets };
};

for (const variant of variants) {
  test.describe(`reply file cards ${variant.name}`, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme });
    test(`HUB-J22 reply paths show file previews with Open and Copy path · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const origin = new URL(baseURL!).origin;
      await underHubPolicy(page, origin);
      const { hub, files, report, later, named, tickets } = await replyFiles(page, journey, origin);
      const readReport = async (frame: Locator, scheme: "light" | "dark" = variant.scheme) => {
        await expect(frame).toHaveAttribute("sandbox", PAGE_SANDBOX);
        await expect(frame).toHaveAttribute("allow", "");
        await expect(frame).toHaveAttribute("referrerpolicy", "no-referrer");
        await expect(frame).toHaveAttribute("src", new RegExp(`/v1/pages/ticket-\\d+-x+/${report.id}\\?theme=${scheme}$`));
        const inside = frame.contentFrame();
        const body = inside.locator("body");
        await expect(inside.getByRole("heading", { name: "HTML report ready" })).toBeVisible();
        await expect(body).toHaveCSS("background-color", REPORT_PAPER[scheme]);
        await expect(body).toHaveCSS("color", REPORT_INK[scheme]);
        await expect(inside.locator(".steps")).toHaveCSS("display", "flex");
        await expect(inside.getByRole("heading", { name: "HTML report ready" })).toHaveCSS("letter-spacing", "2px");
        const drawing = await inside.getByRole("img", { name: "Lane diagram" }).boundingBox();
        expect(Math.min(drawing!.width, drawing!.height)).toBeGreaterThan(0);
        await expect.poll(() => inside.getByRole("img", { name: "Inline chart" }).evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0);
        for (const clip of ["Before clip", "After clip"]) {
          const video = inside.getByLabel(clip, { exact: true });
          await video.evaluate((node: HTMLVideoElement) => node.play());
          await expect.poll(() => video.evaluate((node: HTMLVideoElement) => node.error === null && node.played.length > 0), { message: `${clip} plays` }).toBe(true);
        }
        expect(await inside.locator("html").evaluate(root => root.scrollWidth <= root.clientWidth), "the report fits its frame").toBe(true);
        const count = inside.getByRole("status");
        await expect(count).toHaveText(/^4[12]$/);
        expect(await inside.locator("canvas").evaluate((canvas: HTMLCanvasElement) => [...canvas.getContext("2d")!.getImageData(20, 20, 1, 1).data])).toEqual([47, 111, 222, 255]);
        expect(await body.evaluate(() => { try { return parent.document.body.textContent; } catch { return "blocked"; } })).toBe("blocked");
      };
      const log = page.getByRole("log");
      await journey.stage("Read four admitted path previews; refused paths remain text", async () => {
        await journey.open(); await conversationRow(page).click();
        await expect(connection(page)).toHaveAttribute("data-phase", "live");
        await hub.socketOpen(PELICAN);
        await holdReplyStorage(page);
        hub.supervisorSays(PELICAN, `Files ready to review.\n\n\`${files[0]!.path}\`\n\n${files[1]!.path}\n\n[HTML report](${files[2]!.path})\n\n${files[3]!.path}\n\n\`/outside/refused.png\`\n\n/repo/.env`);
        await expect(log.locator(".reply-file-card")).toHaveCount(4);
        const handles = await log.locator(".reply-file-card").elementHandles();
        await page.evaluate(() => (window as unknown as { releaseReplyStorage: () => void }).releaseReplyStorage());
        await expect(log.locator(".conversation-turn", { has: page.locator(".reply-file-card") })).toHaveAttribute("data-stored", "true");
        expect(await Promise.all(handles.map(handle => handle.evaluate(node => node.isConnected)))).toEqual([true, true, true, true]);
        for (const file of files) {
          const card = log.locator(".reply-file-card").filter({ has: page.getByRole("button", { name: `Open ${file.name}`, exact: true }) });
          await card.evaluate(node => node.scrollIntoView({ block: "center" }));
          await expect(card.getByTestId("rich-media")).toHaveAttribute("data-preview-state", "ready");
          await expect(card.getByRole("button", { name: `Copy path for ${file.name}` })).toBeVisible();
          if (file.mime.startsWith("image/")) await expect.poll(() => card.getByRole("img", { name: file.name }).evaluate((node: HTMLImageElement) => node.naturalWidth)).toBeGreaterThan(0);
          await card.screenshot({ animations: "disabled", path: testInfo.outputPath(`file-card-${variant.name}-${file.name}.png`) });
          if (process.env.REPLY_FILE_QA) await card.screenshot({ animations: "disabled", path: `${process.env.REPLY_FILE_QA}/file-card-${variant.name}-${file.name}.png` });
        }
        const reportCard = log.locator('iframe[title="report.html preview"]');
        await readReport(reportCard);
        await reportCard.contentFrame().getByRole("button", { name: "Count" }).click();
        await expect(reportCard.contentFrame().getByRole("status")).toHaveText("42");
        const content = await reportCard.contentFrame().locator("html").evaluate(root => Math.ceil(root.getBoundingClientRect().height));
        await expect.poll(() => reportCard.evaluate(frame => frame.getBoundingClientRect().height), { message: "the card is as tall as the report, up to 80% of the screen" }).toBeCloseTo(Math.min(content, variant.height * 0.8), 0);
        await expect.poll(() => log.getByRole("img", { name: "Evidence beside the notes" }).evaluate((image: HTMLImageElement) => image.naturalWidth), { message: "the notes show the picture they name" }).toBeGreaterThan(0);
        await expect(page.locator("iframe[srcdoc]")).toHaveCount(0);
        await expect(log.getByText(/\/outside\/refused\.png.*Preview unavailable/)).toBeVisible();
        await expect(log.getByRole("button", { name: "Open refused.png" })).toHaveCount(0);
        await expect(log).toContainText("/repo/.env");
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      });
      await journey.stage("Scroll an eagerly loaded file into view without losing its Copy path control", async () => {
        const firstCopy = log.getByRole("button", { name: `Copy path for ${files[0]!.name}`, exact: true });
        await readingThread(page).hover();
        await page.mouse.wheel(0, -1200);
        await firstCopy.scrollIntoViewIfNeeded();
        await expect(firstCopy).toBeInViewport();
        const report = log.locator('iframe[title="report.html preview"]').contentFrame().locator("html");
        await report.evaluate(() => { (window as unknown as { kept: boolean }).kept = true; });
        hub.supervisorSays(PELICAN, `Later screenshot to inspect.\n\n\`${later.path}\``);
        await expect(log.getByText("Later screenshot to inspect.", { exact: true })).toBeAttached();
        await expect(log.getByRole("button", { name: "Show all", exact: true })).toHaveCount(0);
        expect(await report.evaluate(() => (window as unknown as { kept?: boolean }).kept === true)).toBe(true);
        await firstCopy.evaluate(node => node.scrollIntoView({ block: "end" }));
        const card = log.locator(".reply-file-card").filter({ has: page.getByRole("button", { name: `Open ${later.name}`, exact: true }) });
        await expect(card.getByTestId("rich-media")).toHaveAttribute("data-preview-state", "ready");
        await expect(card).not.toBeInViewport();
        expect(tickets.filter(id => id === later.id)).toHaveLength(1);
        await card.evaluate(node => node.scrollIntoView({ block: "center" }));
        await expect.poll(() => card.getByRole("img", { name: later.name }).evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0);
        const copy = card.getByRole("button", { name: `Copy path for ${later.name}`, exact: true });
        await expect(copy).toBeInViewport();
        await copy.click();
        await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(later.path);
        expect(tickets.filter(id => id === later.id)).toHaveLength(1);
      });
      await journey.stage("Copy the machine path and open every type full-screen", async () => {
        for (const file of files) {
          const copy = log.getByRole("button", { name: `Copy path for ${file.name}`, exact: true });
          await copy.click();
          await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(file.path);
          const opener = log.getByRole("button", { name: `Open ${file.name}`, exact: true });
          await opener.click();
          const viewer = page.getByRole("dialog", { name: file.name, exact: true });
          await expect(viewer).toBeVisible();
          if (file.mime.startsWith("image/")) await expect(viewer.getByRole("img", { name: file.name })).toBeVisible();
          else if (file.mime === "application/pdf") {
            await expect(viewer.getByRole("img", { name: /Report.pdf · Page 1 of/ })).toBeVisible();
            const search = viewer.getByRole("searchbox", { name: "Search this PDF" });
            await search.focus();
            await expect(search).toBeFocused();
            await page.screenshot({ animations: "disabled", path: testInfo.outputPath(`pdf-search-focus-${variant.width}-${variant.scheme}.png`) });
            const ring = await search.evaluate(input => {
              const field = input.getBoundingClientRect();
              const well = input.closest(".stage-well")!.getBoundingClientRect();
              const style = getComputedStyle(input);
              const width = parseFloat(style.outlineWidth);
              const outset = width + parseFloat(style.outlineOffset);
              return {
                width,
                clearance: Math.min(field.top - well.top, well.right - field.right, well.bottom - field.bottom, field.left - well.left) - outset,
              };
            });
            expect(ring.width, "focused search has a visible outline").toBeGreaterThan(0);
            expect(ring.clearance, "all four outline edges fit inside the Stage well").toBeGreaterThanOrEqual(0);
          }
          else if (file.mime === "text/html") {
            const opened = viewer.locator("iframe");
            await readReport(opened);
            if (variant.width > 850) {
              const width = await opened.evaluate(node => node.clientWidth);
              await page.setViewportSize({ width: variant.width - (width - 850), height: variant.height });
              expect(await opened.evaluate(node => node.clientWidth)).toBe(850);
              await readReport(opened);
              await page.setViewportSize({ width: variant.width, height: variant.height });
            }
            const other = variant.scheme === "light" ? "dark" : "light";
            await page.emulateMedia({ colorScheme: other });
            await readReport(opened, other);
            await readReport(log.locator('iframe[title="report.html preview"]'), other);
            await page.emulateMedia({ colorScheme: variant.scheme });
            await readReport(opened);
          }
          else await expect(viewer.getByRole("heading", { name: "Markdown report ready" })).toBeVisible();
          await page.screenshot({ animations: "disabled", path: testInfo.outputPath(`file-card-${variant.name}-${file.name}-open.png`) });
          if (process.env.REPLY_FILE_QA) await page.screenshot({ animations: "disabled", path: `${process.env.REPLY_FILE_QA}/file-card-${variant.name}-${file.name}-open.png` });
          await page.keyboard.press("Escape"); await expect(viewer).toBeHidden(); await expect(opener).toBeFocused();
        }
      });
    });
    test(`HUB-J22 a quiet report opens both documents live, and after a reload that finds the machine down · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const origin = new URL(baseURL!).origin;
      await underHubPolicy(page, origin);
      const { hub, files, report, named } = await replyFiles(page, journey, origin);
      const log = page.getByRole("log");
      await journey.open(); await conversationRow(page).click();
      await expect(connection(page)).toHaveAttribute("data-phase", "live");
      await hub.socketOpen(PELICAN);
      await journey.stage("Read a quiet report and open both documents live and after reload", async () => {
        const pdf = files[1]!;
        const media = `![Report preview](${named.path})\n${pdf.path}\n${report.path}`;
        const short = `Bundle ready.\n![Preview [PNG]](${named.path})\n[Report [PDF]](file://${pdf.path})\n[Page [HTML]](file://${report.path})`;
        expect(short.length).toBeGreaterThanOrEqual(120);
        expect(short.length).toBeLessThanOrEqual(140);
        hub.supervisorSays(PELICAN, "Building the report", { kind: "status" });
        for (const [layout, body, match] of [
          ["block", `**Review bundle**\n\n- Ready for review\n\n${media}`, "Ready for review"],
          ["short", short, "Bundle ready."],
        ] as const) {
          await hub.socketOpen(PELICAN);
          hub.supervisorSays(PELICAN, `<cas-message-quiet/>\n${body}`, { kind: "status" });
          const turn = log.getByTestId("conversation-turn").filter({ hasText: match });
          for (const state of ["live", "reloaded"]) {
            if (state === "reloaded" && layout === "short") await page.reload();
            else if (state === "reloaded") {
              await hub.down("atlas", { sockets: "close" });
              await page.reload();
              await expect(turn.getByText(/No connection to the machine right now/)).toHaveCount(3);
              await expect(turn).not.toContainText("cas-message-quiet");
              await page.screenshot({ animations: "disabled", path: testInfo.outputPath(`report-${layout}-before-live.png`) });
              await hub.up("atlas");
            }
            await expect(connection(page)).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
            await expect(log.getByText("Building the report", { exact: true })).toBeVisible();
            if (layout === "block") {
              await expect(turn.locator("strong")).toHaveText("Review bundle");
              await expect(turn.getByRole("listitem")).toHaveText("Ready for review");
            }
            await expect(turn).not.toContainText("cas-message-quiet");
            const image = turn.getByRole("img", { name: layout === "short" ? "Preview [PNG]" : "Report preview", exact: true });
            await expect.poll(() => image.evaluate((node: HTMLImageElement) => { node.scrollIntoView({ block: "center" }); return node.naturalWidth; })).toBe(640);
            await expect(turn.locator(".reply-file-card")).toHaveCount(2);
            await page.screenshot({ animations: "disabled", path: testInfo.outputPath(`report-${layout}-${state}.png`) });
            for (const file of [pdf, report]) {
              await turn.getByRole("button", { name: `Open ${file.name}`, exact: true }).click();
              const viewer = page.getByRole("dialog", { name: file.name, exact: true });
              if (file === pdf) await expect(viewer.getByRole("img", { name: /Report.pdf · Page 1 of/ })).toBeVisible();
              else await expect(viewer.frameLocator("iframe").getByRole("heading", { name: "HTML report ready" })).toBeVisible();
              await page.keyboard.press("Escape");
              await expect(viewer).toBeHidden();
            }
          }
        }
      });
    });
    test(`HUB-J22 reply files download byte for byte, and a file with no viewer gets a card · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const origin = new URL(baseURL!).origin;
      await underHubPolicy(page, origin);
      // A download is read from the machine over the network, so the browser asks for Local Network Access first,
      // as it does for a paired machine. The operator has allowed it here; headless Chromium refuses the prompt.
      await page.context().grantPermissions(["local-network-access"]);
      const [pdf, workbook] = [
        { path: "/Downloads/Report.pdf", name: "Report.pdf", mime: "application/pdf", body: readFileSync(new URL("../media/evidence.pdf", import.meta.url)) },
        { path: "/repo/out/check-list.xlsx", name: "check-list.xlsx", mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", body: Buffer.from([0x50, 0x4b, 0x03, 0x04, 0x00, 0xff, 0xfe, 0x0d, 0x0a, 0x80]) },
      ].map(file => ({ ...file, id: `file-${Buffer.from(file.path).toString("base64url")}` })) as [ServedFile, ServedFile];
      const published: ServedFile = { path: "", name: "Task list.csv", mime: "text/csv", body: Buffer.from("task,state\ncas-1,done\n"), id: "art-task-list" };
      const outside = `file-${Buffer.from("/outside/plan.xlsx").toString("base64url")}`;
      const served = [pdf, workbook, published];
      // The machine is a real listener on another origin, as a paired machine is. Its PDF answers after the pause
      // between two saves has passed, so Download all starts the workbook only once the PDF has arrived.
      let ticket = "file-card-ticket";
      const machine = createServer((request, response) => {
        const asked = new URL(request.url!, "http://machine");
        const file = served.find(file => decodeURIComponent(asked.pathname) === `/v1/sessions/${PELICAN}/artifacts/${file.id}/content`);
        if (!file || asked.searchParams.get("t") !== ticket) { response.writeHead(file ? 401 : 404, { "access-control-allow-origin": "*" }).end(); return; }
        setTimeout(() => response.writeHead(200, { "access-control-allow-origin": "*", "content-type": file.mime, ...(asked.searchParams.get("download") === "1" ? { "content-disposition": `attachment; filename="${file.name}"` } : {}) }).end(file.body), file === pdf ? 800 : 0);
      });
      machine.listen(0, "127.0.0.1"); await once(machine, "listening");
      try {
        const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], baseUrls: { atlas: `http://127.0.0.1:${(machine.address() as AddressInfo).port}` } });
        await page.route(`**/v1/sessions/${PELICAN}/artifacts/*/ticket`, route => {
          const id = decodeURIComponent(new URL(route.request().url()).pathname.split("/")[5]!);
          const file = served.find(file => file.id === id);
          if (id === outside) return route.fulfill({ status: 403, json: { error: "outside_write_roots" } });
          return file ? route.fulfill({ json: { ticket, expires_at: new Date(journeyNow() + 60_000).toISOString(), name: file.name, mime: file.mime, size_bytes: file.body.length } }) : route.fulfill({ status: 404, json: { error: "not_found" } });
        });
        for (const file of served) await page.route(`**/v1/sessions/${PELICAN}/artifacts/${file.id}/content?*`, route => new URL(route.request().url()).searchParams.get("download") === "1"
          ? route.continue()
          : route.fulfill({ contentType: file.mime.startsWith("text/") ? "text/plain; charset=utf-8" : file.mime, body: file.body }));
        const saves = async (press: Locator, count = 1) => {
          const landed: Download[] = [];
          const collect = (download: Download) => { landed.push(download); };
          page.on("download", collect);
          await press.click();
          await expect.poll(() => landed.length, { message: `${count} file(s) reach the device` }).toBe(count);
          page.off("download", collect);
          return Promise.all(landed.map(async download => `${download.suggestedFilename()} ${readFileSync(await download.path()).toString("hex")}`));
        };
        const original = (file: ServedFile) => `${file.name} ${file.body.toString("hex")}`;
        const log = page.getByRole("log");
        await journey.stage("Download a PDF and a workbook byte for byte: one by one, all at once, from the Stage and from a published sheet", async () => {
          await journey.open(); await conversationRow(page).click();
          await expect(connection(page)).toHaveAttribute("data-phase", "live");
          await hub.socketOpen(PELICAN);
          hub.supervisorSays(PELICAN, `Deliverables to send on.\n\n${pdf.path}\n\n[Check list](${workbook.path})\n\n\`/outside/plan.xlsx\``, { attachments: [{ artifact_id: published.id, name: published.name, mime: published.mime, size_bytes: published.body.length, sha256: "9f".repeat(32) }] });
          const turn = log.getByTestId("conversation-turn").filter({ hasText: "Deliverables to send on." });
          const card = turn.locator(".reply-file-deliverable");
          await card.evaluate(node => node.scrollIntoView({ block: "center" }));
          await expect(card).toContainText("check-list.xlsx");
          await expect(card).toContainText("Check list · 10 B");
          await expect(card.getByRole("button")).toHaveText(["Download", "Copy path"]);
          await expect(turn.locator(".preview-note").filter({ hasText: "/outside/plan.xlsx" })).toContainText("Refused: ");
          for (const button of await turn.getByRole("button", { name: /^(Download|Copy path)/ }).all()) expect((await button.boundingBox())!.height, "every file action is a 44px target").toBeGreaterThanOrEqual(44);

          expect(await saves(turn.getByRole("button", { name: "Download Report.pdf", exact: true }))).toEqual([original(pdf)]);
          expect(await saves(card.getByRole("button", { name: "Download check-list.xlsx", exact: true }))).toEqual([original(workbook)]);
          const all = turn.getByRole("button", { name: "Download all (3)", exact: true });
          expect(await saves(all, 3)).toEqual([original(pdf), original(workbook), original(published)]);
          await expect(turn.getByText("3 downloads started.")).toBeVisible();
          const preview = turn.locator(".reply-file-card commander-media-preview");
          await turn.getByRole("button", { name: "Hide Report.pdf", exact: true }).click();
          await expect(preview).toBeHidden();
          expect(await saves(turn.getByRole("button", { name: "Download Report.pdf", exact: true })), "a hidden file still saves").toEqual([original(pdf)]);
          expect(await saves(all, 3), "Download all counts hidden files").toEqual([original(pdf), original(workbook), original(published)]);
          ticket = "ticket-after-the-hub-restarted";
          hub.hold(PELICAN); hub.drop(PELICAN);
          await expect(connection(page)).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
          hub.release(PELICAN);
          await expect(connection(page)).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
          await expect(preview, "a reconnect leaves hidden media hidden").toBeHidden();
          expect(await saves(all, 3), "a restarted hub hands over the same files").toEqual([original(pdf), original(workbook), original(published)]);
          await turn.getByRole("button", { name: "Show Report.pdf", exact: true }).click();
          await expect(preview).toBeVisible();
          expect(await saves(log.getByRole("button", { name: "Download Task list.csv", exact: true }))).toEqual([original(published)]);
          await all.evaluate(node => node.scrollIntoView({ block: "center" }));
          expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "the cards fit the screen").toBe(true);
          await page.screenshot({ animations: "disabled", path: testInfo.outputPath(`file-download-${variant.name}.png`) });
          if (process.env.REPLY_FILE_QA) await page.screenshot({ animations: "disabled", path: `${process.env.REPLY_FILE_QA}/file-download-${variant.name}.png` });

          await turn.getByRole("button", { name: "Open Report.pdf", exact: true }).click();
          const viewer = page.getByRole("dialog", { name: "Report.pdf", exact: true });
          await expect(viewer.getByRole("img", { name: /Report.pdf · Page 1 of/ })).toBeVisible();
          expect(await saves(viewer.getByRole("button", { name: "Download", exact: true }))).toEqual([original(pdf)]);
          expect(await viewer.evaluate(node => node.scrollWidth <= node.clientWidth), "the Stage head fits its three actions").toBe(true);
          await page.screenshot({ animations: "disabled", path: testInfo.outputPath(`file-download-${variant.name}-stage.png`) });
          if (process.env.REPLY_FILE_QA) await page.screenshot({ animations: "disabled", path: `${process.env.REPLY_FILE_QA}/file-download-${variant.name}-stage.png` });
          await page.keyboard.press("Escape"); await expect(viewer).toBeHidden();
        });
      } finally { machine.closeAllConnections(); machine.close(); }
    });
  });
}

const LIVE = `<!doctype html>
<meta charset="utf-8">
<style>:root { color-scheme: light dark; } body { margin: 0; padding: 12px; background: Canvas; color: CanvasText; font: 14px system-ui; }</style>
<h1>Latency explorer</h1>
<canvas width="120" height="60" aria-label="Latency sketch"></canvas>
<p><button id="grow">Show more</button></p>
<p role="status"></p>
<div id="more"></div>
<script>
  const context = document.querySelector("canvas").getContext("2d");
  context.fillStyle = "rgb(47, 111, 222)"; context.fillRect(0, 0, 120, 60);
  const probe = read => { try { read(); return "open"; } catch { return "blocked"; } };
  document.querySelector("[role=status]").textContent = "storage " + probe(() => localStorage.length) + ", parent " + probe(() => parent.document.body);
  document.getElementById("grow").onclick = () => { document.getElementById("more").style.height = "300px"; };
</script>`;
const LIVE_SANDBOX = "allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads";

for (const variant of variants) {
  const isPhone = variant.width === 390;
  test.describe(`decks, live HTML and fences in the Stage · ${variant.name}`, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme, hasTouch: isPhone });
    const shot = async (page: Page, testInfo: { outputPath: (name: string) => string }, name: string) => {
      const filename = `stage-${name}-${variant.width}-${variant.scheme}.png`;
      await page.screenshot({ animations: "disabled", path: testInfo.outputPath(filename) });
      if (process.env.REPLY_STAGE_QA) { mkdirSync(process.env.REPLY_STAGE_QA, { recursive: true }); await page.screenshot({ animations: "disabled", path: `${process.env.REPLY_STAGE_QA}/${filename}` }); }
    };
    const open = async (page: Page, journey: { open: () => Promise<unknown> }, hub: { socketOpen: (session: string) => Promise<unknown> }) => {
      await journey.open(); await conversationRow(page).click();
      await expect(connection(page)).toHaveAttribute("data-phase", "live");
      await hub.socketOpen(PELICAN);
    };
    const fits = (page: Page) => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);

    test(`HUB-J22 a five-item deck plays start to finish with captions and a progress rail · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const origin = new URL(baseURL!).origin;
      await underHubPolicy(page, origin);
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], baseUrls: { atlas: origin } });
      const files = [
        { path: "/repo/qa/header.png", name: "header.png", mime: "image/png", body: readFileSync(new URL("../media/evidence.png", import.meta.url)) },
        { path: "/repo/qa/report.pdf", name: "report.pdf", mime: "application/pdf", body: readFileSync(new URL("../media/evidence.pdf", import.meta.url)) },
      ].map(file => ({ ...file, id: `file-${Buffer.from(file.path).toString("base64url")}` }));
      await page.route(`**/v1/sessions/${PELICAN}/artifacts/*/ticket`, route => {
        const found = files.find(file => file.id === decodeURIComponent(new URL(route.request().url()).pathname.split("/")[5]!));
        return found ? route.fulfill({ json: { ticket: "deck-ticket", expires_at: new Date(journeyNow() + 60_000).toISOString(), name: found.name, mime: found.mime } }) : route.fulfill({ status: 404, json: { error: "not_found" } });
      });
      for (const found of files) await page.route(`**/v1/sessions/${PELICAN}/artifacts/${found.id}/content?*`, route => route.fulfill({ contentType: found.mime, body: found.body }));
      const deck = [
        { src: files[0]!.path, title: "The header today", caption: "It wraps to two lines on a phone." },
        { kind: "chart", title: "CI got faster", caption: "Seven days of build minutes.", source: { kind: "line", title: "CI duration fell over 7 days", xLabel: "Day", yLabel: "Minutes", labels: ["Mon", "Tue", "Wed"], series: [{ name: "Build", values: [12, 9, 6] }] } },
        { kind: "diagram", title: "How the fix lands", caption: "One worker, one merge.", source: "flowchart LR\n  A[Worker] --> B[Epic] --> C[main]" },
        { kind: "diff", title: "The change", caption: "One call swapped.", source: patch },
        { src: files[1]!.path, title: "The full report", caption: "Every page of the evidence." },
      ];
      const log = page.getByRole("log");
      await journey.stage("Read the deck's card in the reply", async () => {
        await open(page, journey, hub);
        hub.supervisorSays(PELICAN, `The walkthrough is ready.\n\n\`\`\`deck Release walkthrough\n${JSON.stringify(deck)}\n\`\`\``);
        const card = log.getByTestId("rich-deck");
        await expect(card).toContainText("Release walkthrough");
        await expect(card).toContainText("5 items");
        await expect(card.getByRole("listitem")).toHaveText(deck.map((item, at) => `${at + 1}${item.title}${item.caption}`));
        expect(await fits(page)).toBe(true);
        await card.screenshot({ animations: "disabled", path: testInfo.outputPath(`deck-card-${variant.width}-${variant.scheme}.png`) });
        if (process.env.REPLY_STAGE_QA) { mkdirSync(process.env.REPLY_STAGE_QA, { recursive: true }); await card.screenshot({ animations: "disabled", path: `${process.env.REPLY_STAGE_QA}/deck-card-${variant.width}-${variant.scheme}.png` }); }
      });
      await journey.stage("Play the deck from its first item to its last", async () => {
        const play = log.getByRole("button", { name: "Play deck: Release walkthrough, 5 items", exact: true });
        await play.click();
        const stage = page.locator("dialog.stage");
        const rail = stage.getByRole("group", { name: "Deck progress" });
        await expect(rail.getByRole("button")).toHaveCount(5);
        const drawn = [
          () => expect.poll(() => stage.getByRole("img", { name: "The header today" }).evaluate((image: HTMLImageElement) => image.naturalWidth)).toBeGreaterThan(0),
          () => expect(stage.getByRole("img", { name: /^CI duration fell over 7 days/ })).toBeVisible(),
          () => expect(stage.getByRole("figure", { name: "Zoomable diagram" }).getByRole("img", { name: "Mermaid diagram" })).toBeVisible(),
          () => expect(stage.getByTestId("rich-diff").getByText("launchWithEvidence()")).toBeVisible(),
          () => expect(stage.getByRole("img", { name: /Page 1 of/ })).toBeVisible(),
        ];
        const next = () => isPhone ? stage.locator(".stage-deck").evaluate(bar => {
          const { top, width } = bar.getBoundingClientRect();
          const touch = (type: string, x: number) => bar.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerId: 1, pointerType: "touch", clientX: x, clientY: top + 4 }));
          touch("pointerdown", width * 0.8); touch("pointerup", width * 0.2);
        }) : page.keyboard.press("ArrowRight");
        for (const [at, item] of deck.entries()) {
          await expect(page.getByRole("dialog", { name: item.title, exact: true })).toBeVisible();
          await expect(stage.locator(".stage-position")).toHaveText(`${at + 1} / 5`);
          await expect(stage.locator(".stage-caption")).toHaveText(item.caption);
          await expect(stage).toHaveAttribute("data-state", "ready");
          await drawn[at]!();
          await expect(rail.getByRole("button", { name: `${item.title}, ${at + 1} of 5`, exact: true })).toHaveAttribute("aria-current", "true");
          expect(await fits(page)).toBe(true);
          await shot(page, testInfo, `deck-${at + 1}`);
          await next();
        }
        await expect(stage.locator(".stage-position")).toHaveText("5 / 5");
        await rail.getByRole("button", { name: "The header today, 1 of 5", exact: true }).click();
        await expect(stage.locator(".stage-position")).toHaveText("1 / 5");
        await stage.getByRole("button", { name: "Close", exact: true }).click();
        await expect(stage).toBeHidden(); await expect(play).toBeFocused();
      });
    });

    test(`HUB-J22 live HTML runs in the reply behind the page wall and opens in the Stage · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      const origin = new URL(baseURL!).origin;
      await underHubPolicy(page, origin);
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], baseUrls: { atlas: origin } });
      const log = page.getByRole("log");
      const uploads: string[] = [];
      page.on("request", request => { if (request.method() !== "GET" && /\/artifacts\//.test(request.url())) uploads.push(`${request.method()} ${new URL(request.url()).pathname.split("/").slice(-2).join("/")} ${request.postData() ?? ""}`); });
      const runs = async (frame: Locator) => {
        await expect(frame).toHaveAttribute("sandbox", LIVE_SANDBOX);
        await expect(frame).toHaveAttribute("allow", "");
        await expect(frame).toHaveAttribute("src", /\/v1\/pages\/ticket-\d+-x+\/stage-live$/);
        const inside = frame.contentFrame();
        await expect(inside.getByRole("heading", { name: "Latency explorer" })).toBeVisible();
        expect(await inside.locator("canvas").evaluate((canvas: HTMLCanvasElement) => [...canvas.getContext("2d")!.getImageData(20, 20, 1, 1).data])).toEqual([47, 111, 222, 255]);
        await expect(inside.getByRole("status")).toHaveText("storage blocked, parent blocked");
        expect(await inside.locator("body").evaluate(() => { try { return String(parent.document.body); } catch { return "blocked"; } })).toBe("blocked");
        expect(await inside.locator("body").evaluate(() => { try { return String(localStorage.length); } catch { return "blocked"; } })).toBe("blocked");
      };
      const scheme = (frame: Locator) => frame.contentFrame().locator("html").evaluate(root => root.style.getPropertyValue("color-scheme"));
      await journey.stage("Run the fence's HTML in the reply", async () => {
        await open(page, journey, hub);
        hub.supervisorSays(PELICAN, `Try the explorer.\n\n\`\`\`html live Latency explorer\n${LIVE}\n\`\`\``);
        const card = codeFrame(page, "Latency explorer");
        const frame = card.locator("iframe");
        await runs(frame);
        expect(uploads).toEqual(["POST stage-live/page "]);
        await expect(page.locator("iframe[srcdoc], iframe[src^='blob:'], iframe[src^='data:']")).toHaveCount(0);
        const height = () => frame.evaluate(node => node.getBoundingClientRect().height);
        const content = () => frame.contentFrame().locator("html").evaluate(root => Math.ceil(root.getBoundingClientRect().height));
        const before = await content();
        await expect.poll(height).toBeCloseTo(Math.min(before, variant.height * 0.8), 0);
        await frame.contentFrame().getByRole("button", { name: "Show more" }).click();
        await expect.poll(content).toBeGreaterThan(before + 250);
        await expect.poll(height).toBeCloseTo(Math.min(await content(), variant.height * 0.8), 0);
        const other = variant.scheme === "light" ? "dark" : "light";
        await expect.poll(() => scheme(frame)).toBe(variant.scheme);
        await page.emulateMedia({ colorScheme: other });
        await expect.poll(() => scheme(frame)).toBe(other);
        await page.emulateMedia({ colorScheme: variant.scheme });
        await expect.poll(() => scheme(frame)).toBe(variant.scheme);
        expect(await fits(page)).toBe(true);
        await card.screenshot({ animations: "disabled", path: testInfo.outputPath(`live-card-${variant.width}-${variant.scheme}.png`) });
        if (process.env.REPLY_STAGE_QA) { mkdirSync(process.env.REPLY_STAGE_QA, { recursive: true }); await card.screenshot({ animations: "disabled", path: `${process.env.REPLY_STAGE_QA}/live-card-${variant.width}-${variant.scheme}.png` }); }
      });
      await journey.stage("The page keeps running while the thread and the shell around it change", async () => {
        const inside = codeFrame(page, "Latency explorer").locator("iframe").contentFrame().locator("html");
        await inside.evaluate(() => { (window as unknown as { kept: boolean }).kept = true; });
        const kept = () => inside.evaluate(() => (window as unknown as { kept?: boolean }).kept === true);
        const header = page.locator(".conversation-heading");
        await header.evaluate(node => { node.setAttribute("data-before", ""); });
        await readingThread(page).hover();
        await page.mouse.wheel(0, -2000);
        const jump = page.getByRole("button", { name: "Jump to latest", exact: true });
        await jump.focus();
        machine.sessions.push({ ...machine.sessions[0]!, name: "calm-peer-7", supervisor: "calm-peer-7", project_dir: "/projects/peer" });
        await hub.emitMachineEvent("atlas", "session_added", "calm-peer-7");
        await expect(page.locator(".conversation-heading[data-before]")).toHaveCount(0);
        await expect(header).toHaveCount(1);
        await expect(jump).toBeFocused();
        expect(await kept()).toBe(true);
        await page.keyboard.press("Enter");
        for (let turn = 1; turn <= 3; turn++) hub.supervisorSays(PELICAN, `Update ${turn}.`);
        await expect(log.getByText("Update 3.")).toBeVisible();
        expect(await kept()).toBe(true);
      });
      await journey.stage("Read its source, then open it in the Stage", async () => {
        const card = codeFrame(page, "Latency explorer");
        await card.getByRole("button", { name: "Show source from Latency explorer", exact: true }).click();
        await expect(card.getByRole("code")).toHaveText(LIVE, { useInnerText: false });
        await expect(card.locator("iframe")).toBeHidden();
        await card.getByRole("button", { name: "Show preview from Latency explorer", exact: true }).click();
        const opener = card.getByRole("button", { name: "Open in Stage: Latency explorer", exact: true });
        await opener.click();
        const viewer = page.getByRole("dialog", { name: "Latency explorer", exact: true });
        await expect(viewer).toBeVisible();
        await runs(viewer.locator("iframe"));
        await expect(viewer.getByRole("button", { name: "Open original" })).toBeHidden();
        await shot(page, testInfo, "live");
        await page.keyboard.press("Escape"); await expect(viewer).toBeHidden(); await expect(opener).toBeFocused();
      });
      await journey.stage("The other names for the fence run too; plain html stays code", async () => {
        hub.supervisorSays(PELICAN, "```artifact-html Second page\n<h1>Second page</h1><script>document.querySelector('h1').textContent += ' ran'</script>\n```\n\n```html plain.html\n<h1>Only source</h1>\n```");
        await expect(codeFrame(page, "Second page").locator("iframe").contentFrame().getByRole("heading", { name: "Second page ran" })).toBeVisible();
        await expect(codeFrame(page, "plain.html").getByRole("code")).toHaveText("<h1>Only source</h1>");
        await expect(codeFrame(page, "plain.html").locator("iframe")).toHaveCount(0);
      });
    });

    test(`HUB-J22 a diagram, a chart and a diff open in the Stage with the reply's other items · ${variant.name}`, journeyPart, async ({ page, journey }, testInfo) => {
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
      const log = page.getByRole("log");
      const chart = { kind: "bar", title: "Build is the largest CI stage", xLabel: "Stage", yLabel: "Minutes", labels: ["Build", "Unit"], series: [{ name: "Monday", values: [12, 8] }] };
      await journey.stage("Open the diagram from its frame and walk to the chart and the diff", async () => {
        await open(page, journey, hub);
        hub.supervisorSays(PELICAN, `Three views of the change.\n\n\`\`\`mermaid merge-flow\nflowchart LR\n  A[Worker] --> B[Epic] --> C[main]\n\`\`\`\n\n\`\`\`chart ci-stages\n${JSON.stringify(chart)}\n\`\`\`\n\n\`\`\`diff launch.diff\n${patch}\n\`\`\``);
        const opener = log.getByRole("button", { name: "Open in Stage: merge-flow", exact: true });
        await opener.click();
        const stage = page.locator("dialog.stage");
        const tiles = stage.getByRole("group", { name: "Items in this turn" }).getByRole("button");
        await expect(tiles).toHaveText(["DIAGRAM", "CHART", "DIFF"]);
        await expect(page.getByRole("dialog", { name: "merge-flow", exact: true })).toBeVisible();
        await expect(stage.getByRole("figure", { name: "Zoomable diagram" }).getByRole("img", { name: "Mermaid diagram" })).toBeVisible();
        const well = (await stage.locator(".stage-well").boundingBox())!, drawing = (await stage.getByRole("img", { name: "Mermaid diagram" }).boundingBox())!;
        expect(drawing.height).toBeGreaterThan(well.height * 0.5);
        await expect(stage.getByRole("button", { name: "Open original" })).toBeHidden();
        await shot(page, testInfo, "diagram");
        await tiles.nth(1).click();
        await expect(page.getByRole("dialog", { name: "ci-stages", exact: true })).toBeVisible();
        await expect(stage.getByRole("img", { name: /^Build is the largest CI stage/ })).toBeVisible();
        await shot(page, testInfo, "chart");
        await tiles.nth(2).click();
        await expect(page.getByRole("dialog", { name: "launch.diff", exact: true })).toBeVisible();
        await expect(stage.getByTestId("rich-diff").getByText("launchWithEvidence()")).toBeVisible();
        expect(await fits(page)).toBe(true);
        await shot(page, testInfo, "diff");
        await stage.getByRole("button", { name: "Close", exact: true }).click();
        await expect(stage).toBeHidden(); await expect(opener).toBeFocused();
      });
      await journey.stage("Each frame opens the Stage at its own item", async () => {
        await log.getByRole("button", { name: "Open in Stage: launch.diff", exact: true }).click();
        await expect(page.getByRole("dialog", { name: "launch.diff", exact: true })).toBeVisible();
        await expect(page.locator("dialog.stage .stage-position")).toHaveText("3 / 3");
        await page.keyboard.press("Escape");
        await log.getByRole("button", { name: "Open in Stage: ci-stages", exact: true }).click();
        await expect(page.locator("dialog.stage .stage-position")).toHaveText("2 / 3");
        await page.keyboard.press("Escape");
        await expect(page.locator("dialog.stage")).toBeHidden();
        expect(await fits(page)).toBe(true);
      });
    });
  });
}

for (const variant of variants) {
  test.describe(`media windows hide and show · ${variant.name}`, () => {
    test.use({ viewport: { width: variant.width, height: variant.height }, colorScheme: variant.scheme });
    test(`HUB-J22 every media window hides behind its bar and shows again · ${variant.name}`, journeyPart, async ({ page, journey, baseURL }, testInfo) => {
      // Twelve windows, each hidden and shown, run past the default minute on a loaded host.
      test.setTimeout(120_000);
      const origin = new URL(baseURL!).origin;
      await underHubPolicy(page, origin);
      const media = (name: string) => readFileSync(new URL(`../media/${name}`, import.meta.url));
      const WINDOW_PAGE = '<!doctype html><meta charset="utf-8"><h1>Window page</h1>';
      const files = [
        ...["home", "before", "after", "one", "two", "three", "shot"].map(name => ({ name: `${name}.png`, mime: "image/png", body: media("evidence.png") })),
        { name: "report.pdf", mime: "application/pdf", body: media("evidence.pdf") },
        { name: "notes.md", mime: "text/markdown", body: Buffer.from("# Notes ready") },
        { name: "page.html", mime: "text/html", body: Buffer.from(WINDOW_PAGE) },
        { name: "clip.webm", mime: "video/webm", body: media("evidence.webm") },
        { name: "voice.wav", mime: "audio/wav", body: media("evidence.wav") },
      ].map(file => ({ ...file, path: `/repo/${file.name}`, id: `file-${Buffer.from(`/repo/${file.name}`).toString("base64url")}` }));
      const at = (name: string) => files.find(file => file.name === name)!;
      const served = { mime: "text/html; charset=utf-8", body: WINDOW_PAGE };
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], baseUrls: { atlas: origin }, visualPages: { [at("page.html").id]: served, "art-window-page": served } });
      await page.route(`**/v1/sessions/${PELICAN}/artifacts/*/ticket`, route => {
        const id = decodeURIComponent(new URL(route.request().url()).pathname.split("/")[5]!);
        const found = files.find(file => file.id === id);
        return found ? route.fulfill({ json: { ticket: "window-ticket", expires_at: new Date(journeyNow() + 600_000).toISOString(), name: found.name, mime: found.mime } }) : route.fallback();
      });
      for (const file of files) await page.route(`**/v1/sessions/${PELICAN}/artifacts/${file.id}/content?*`, route => route.fulfill({ contentType: file.mime.startsWith("text/") ? "text/plain; charset=utf-8" : file.mime, body: file.body }));
      await page.route(`${origin}/v1/sessions/${PELICAN}/artifacts/art-window-image/content?*`, route => route.fulfill({ contentType: "image/png", body: media("evidence.png") }));
      // A clip or a sound is read in ranges as it plays; every other load is one request.
      const streamed = [at("clip.webm").id, at("voice.wav").id];
      const loads: string[] = [];
      page.on("request", request => {
        const path = new URL(request.url()).pathname;
        if (/\/artifacts\/|\/v1\/pages\//.test(path) && !streamed.some(id => path.includes(id))) loads.push(`${request.method()} ${path}`);
      });
      const names = ["Home screen", "Before / After", "Images", "shot.png", "report.pdf", "notes.md", "page.html", "clip.webm", "voice.wav", "Explorer", "Attached shot.png", "Attached page.html"];
      const log = page.getByRole("log");
      const windows = log.locator(".media-window, .code-frame:has(.media-window-toggle)");
      const toggles = log.locator(".media-window-toggle");
      const toggleOf = (index: number) => windows.nth(index).locator(".media-window-toggle");
      const mediaOf = (index: number) => windows.nth(index).locator(".markdown-image, commander-media-preview, .visual-frame, .code-frame-content").first();
      const spoken = () => toggles.evaluateAll(nodes => nodes.map(node => node.getAttribute("aria-label")));
      const fits = () => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
      const capture = (state: string) => page.screenshot({ animations: "disabled", path: testInfo.outputPath(`media-windows-${variant.width}-${variant.scheme}-${state}.png`) });

      await journey.stage("A reply shows a picture, a comparison, a contact sheet, six file cards, a live page and two attachments", async () => {
        await journey.open(); await conversationRow(page).click();
        await expect(connection(page)).toHaveAttribute("data-phase", "live");
        await hub.socketOpen(PELICAN);
        await holdReplyStorage(page);
        hub.supervisorSays(PELICAN, [
          "Media to fold away.",
          `![Home screen](${at("home.png").path})`,
          "Then the change:",
          `![Before: list](${at("before.png").path})`,
          `![After: list](${at("after.png").path})`,
          "Then every size:",
          ["one", "two", "three"].map(size => `![Size ${size}](${at(`${size}.png`).path})`).join("\n"),
          ...["shot.png", "report.pdf", "notes.md", "page.html", "clip.webm", "voice.wav"].map(name => at(name).path),
          "```html live Explorer\n<h1>Live window</h1>\n```",
        ].join("\n\n"), { attachments: [file("art-window-image", "Attached shot.png", "image/png"), file("art-window-page", "Attached page.html", "text/html")] });
        await expect(toggles).toHaveCount(names.length);
        expect(await spoken()).toEqual(names.map(name => `Hide ${name}`));
        // Only reader input stops the thread following its newest message while media loads.
        await readingThread(page).hover(); await page.mouse.wheel(0, -10_000);
        for (let index = 0; index < names.length; index++) {
          await windows.nth(index).scrollIntoViewIfNeeded();
          await expect.poll(() => windows.nth(index).evaluate(node => {
            const preview = node.querySelector("commander-media-preview");
            return [...node.querySelectorAll<HTMLElement>(".markdown-image")].every(picture => picture.dataset.state === "ready")
              && (!preview || preview.getAttribute("data-preview-state") === "ready")
              && (!node.matches(".visual-page, .code-frame") || node.querySelector("iframe") !== null);
          }), { message: `${names[index]} loads` }).toBe(true);
        }
        expect(await fits()).toBe(true);
        await capture("shown");
      });

      await journey.stage("Hide each window from the keyboard, then show it again with nothing loaded twice", async () => {
        const settled = loads.length;
        for (let index = 0; index < names.length; index++) {
          const toggle = toggleOf(index), shown = mediaOf(index), name = names[index]!;
          await toggle.scrollIntoViewIfNeeded();
          await expect(toggle).toHaveAttribute("aria-expanded", "true");
          await expect(shown).toBeVisible();
          await shown.evaluate(node => { (node as Element & { kept?: boolean }).kept = true; });
          const size = (await toggle.boundingBox())!;
          expect(size.height, `${name}: a touch target`).toBeGreaterThanOrEqual(44);
          await toggle.focus(); await page.keyboard.press("Enter");
          await expect(toggle).toHaveAttribute("aria-label", `Show ${name}`);
          await expect(toggle).toHaveAttribute("aria-expanded", "false");
          await expect(toggle).toHaveText("Show");
          await expect(shown).toBeHidden();
          await expect(toggle).toBeFocused();
          await expect(toggle).toBeInViewport();
          if (index < 3) expect((await windows.nth(index).boundingBox())!.height, `${name}: a hidden picture is one bar`).toBeLessThanOrEqual(size.height + 16);
          expect(await fits()).toBe(true);
          const folded = (await toggle.boundingBox())!;
          await toggle.click();
          await expect(toggle).toHaveAttribute("aria-label", `Hide ${name}`);
          await expect(toggle).toHaveAttribute("aria-expanded", "true");
          await expect(shown).toBeVisible();
          expect(await shown.evaluate(node => (node as Element & { kept?: boolean }).kept === true), `${name}: the same media comes back`).toBe(true);
          expect(Math.abs((await toggle.boundingBox())!.y - folded.y), `${name}: the button stays where it was pressed`).toBeLessThanOrEqual(1);
        }
        expect(loads.slice(settled), "Show loads nothing again").toEqual([]);
      });

      await journey.stage("A stored reply redraws with every window still hidden", async () => {
        for (let index = 0; index < names.length; index++) await toggleOf(index).click();
        await expect(log.locator('.media-window-toggle[aria-expanded="false"]')).toHaveCount(names.length);
        await page.evaluate(() => (window as unknown as { releaseReplyStorage: () => void }).releaseReplyStorage());
        await expect(log.locator(".conversation-turn", { has: page.locator(".reply-file-card") })).toHaveAttribute("data-stored", "true");
        expect(await spoken()).toEqual(names.map(name => `Show ${name}`));
        await expect(log.locator(".markdown-image, commander-media-preview, .visual-frame, .rich-live").filter({ visible: true })).toHaveCount(0);
        expect(await fits()).toBe(true);
        await capture("hidden");
        await toggleOf(0).click();
        await expect(mediaOf(0)).toBeVisible();
      });
    });
  });
}
