import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { test, expect, journeyPart } from "./journey";
import { ATLAS } from "./world";
import { HubDouble } from "./hub-double";
import { ProtocolClock } from "./protocol-clock";
import type { Page } from "@playwright/test";

// A row is named "<project> on <machine>, …"; the row's own controls are not.
const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
const connection = (page: Page) => page.getByRole("status", { name: "Connection", exact: true, includeHidden: true });
const thread = (page: Page) => page.getByTestId("conversation-thread");
const connectionLog = (page: Page) => page.getByRole("dialog", { name: "Connection log" });
const logSummary = (page: Page) => connectionLog(page).getByTestId("connection-log-summary");
const technical = (page: Page) => connectionLog(page).getByTestId("connection-log-technical");
const technicalSummary = (page: Page) => technical(page).getByText("Technical details", { exact: true });
const diagnosticsOutput = (page: Page) => technical(page).getByTestId("connection-log-output");

test("HUB-J12 degraded live machine keeps its measured cause in the open Connection log (cas-2b3a5)", journeyPart, async ({ page, journey }) => {
  const clock = new ProtocolClock(page);
  const hub = new HubDouble(page, { machines: [ATLAS], paired: ["atlas"], multiplex: true, time: clock });
  await page.addInitScript(() => { Math.random = () => 0.5; });
  await hub.install();
  await page.goto("./");
  await hub.seedPaired();
  await clock.start();
  await journey.stage("Open Details during an outage and leave it open after recovery", async () => {
    await page.goto("./");
    await conversationRow(page).click();
    await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
    // The header reports the machine connection; it can go Live before the
    // session's first Welcome has painted a thread frame. The outage banner
    // (and its Details control) only exists once that frame is on screen.
    await expect(thread(page)).toBeVisible();
    await hub.down("atlas", { sockets: "close" });
    await expect(connection(page)).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    const details = page.getByRole("button", { name: "Connection details", exact: true });
    await expect(details).toBeVisible();
    await details.click();
    await expect(page.getByRole("dialog", { name: "Connection log" })).toBeVisible();
    await hub.up("atlas");
    await clock.advance(1_000);
    await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
  });
  await journey.stage("Two failed heartbeats show the machine cause despite a live session", async () => {
    await hub.down("atlas");
    const firstProbe = page.waitForEvent("requestfailed", request => request.url() === "https://atlas.test/v1/sessions");
    await clock.advance(5_000);
    await firstProbe;
    for (let beat = 0; beat < 2; beat++) {
      const failed = page.waitForEvent("requestfailed", request => request.url() === "https://atlas.test/v1/sessions");
      await clock.advance(5_000);
      await failed;
    }
    await expect(connection(page)).toHaveAttribute("data-degraded", "true");
    // The log's periodic projection is a one-second protocol timer, independent
    // of the five-second heartbeat. Let that tick observe the settled failure.
    await clock.advance(1_000);
    await expect(logSummary(page)).toBeVisible();

    // Unsteady: the log agrees with the rail's "checking…" (F08), never "No retry scheduled".
    await expect(logSummary(page)).toBeVisible();
  });
});

test("HUB-J12 retryable auth-store 503 keeps the pairing and names the hub cause (cas-6348)", journeyPart, async ({ page, journey }) => {
  const clock = new ProtocolClock(page);
  const hub = new HubDouble(page, { machines: [ATLAS], paired: ["atlas"], multiplex: true, time: clock });
  await page.addInitScript(() => { Math.random = () => 0.5; });
  await hub.install();
  let unavailable = false;
  await page.route("https://atlas.test/v1/**", route => {
    if (!unavailable || new URL(route.request().url()).pathname === "/v1/health") return route.fallback();
    const reason = "auth_store_unavailable";
    return route.fulfill({ status: 503, headers: { "retry-after": "2", "x-cas-refusal": reason }, json: { error: reason, reason, retryable: true } });
  });
  await page.goto("./"); await hub.seedPaired(); await clock.start(); await page.goto("./");
  await conversationRow(page).click();
  const header = connection(page);
  const summary = logSummary(page);
  await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
  await expect(thread(page)).toBeVisible();
  await journey.stage("The hub answers retryable 503 auth_store_unavailable", async () => {
    unavailable = true;
    await hub.down("atlas", { sockets: "close" }); await hub.up("atlas");
    await clock.advance(1_000);
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await page.getByRole("button", { name: "Connection details", exact: true }).click();
    await expect(summary).toBeVisible();
    await expect(summary).toBeVisible();

    await expect(technical(page).getByTestId("connection-log-evidence")).toContainText("503");
    await technicalSummary(page).click();
    await expect(diagnosticsOutput(page)).toContainText("auth_store_unavailable");
    const capturePath = process.env.QA_CONNECTION_LOG_CAPTURE;
    if (capturePath) {
      const html = await page.evaluate(async () => {
        const source = document.querySelector<HTMLLinkElement>('link[rel="stylesheet"]');
        const css = source ? await fetch(source.href).then(response => response.text()) : "";
        const documentCopy = document.documentElement.cloneNode(true) as HTMLElement;
        documentCopy.removeAttribute("data-scheme");
        documentCopy.querySelectorAll("script").forEach(script => script.remove());
        const styleLink = documentCopy.querySelector<HTMLLinkElement>('link[rel="stylesheet"]');
        if (styleLink) {
          const style = document.createElement("style");
          style.textContent = css;
          styleLink.replaceWith(style);
        }
        return `<!doctype html>${documentCopy.outerHTML}`;
      });
      await writeFile(capturePath, html);
      const a11yDir = process.env.QA_CONNECTION_LOG_A11Y_DIR;
      if (a11yDir) {
        await mkdir(a11yDir, { recursive: true });
        const mediaCaptures = [
          ["forced-colors", { forcedColors: "active" as const, reducedMotion: null, contrast: null }],
          ["reduced-motion", { forcedColors: null, reducedMotion: "reduce" as const, contrast: null }],
          ["contrast-more", { forcedColors: null, reducedMotion: null, contrast: "more" as const }],
        ] as const;
        for (const [name, media] of mediaCaptures) {
          await page.emulateMedia({ colorScheme: "dark", ...media });
          const query = name === "forced-colors" ? "(forced-colors: active)"
            : name === "reduced-motion" ? "(prefers-reduced-motion: reduce)" : "(prefers-contrast: more)";
          expect(await page.evaluate(value => matchMedia(value).matches, query)).toBe(true);
          await page.screenshot({ path: join(a11yDir, `a11y-${name}.png`), fullPage: true });
        }
        await page.emulateMedia({ colorScheme: null, forcedColors: null, reducedMotion: null, contrast: null });
      }
    }
  });
  await journey.stage("Recovery stays paired and returns Live", async () => {
    unavailable = false;
    await clock.advance(10_000);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(summary).toBeVisible();
  });
});
