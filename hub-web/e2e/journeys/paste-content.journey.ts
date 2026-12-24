import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { HubDouble } from "./hub-double";
import { journeyNow, journeyStamp, JOURNEY_TIMEZONE } from "./clock";
import { readFileSync } from "node:fs";
import { createServer } from "node:https";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";
import type { Page } from "@playwright/test";

// A row is named "<project> on <machine>, …"; the row's own controls are not.
const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
const messageStatus = (page: Page) => page.getByTestId("message-status");
const uploadStrip = (page: Page) => page.getByTestId("composer-uploads");
const uploadError = (page: Page) => page.getByTestId("upload-error");
// A sent or received file's card is a link in the conversation log.
const fileCard = (page: Page, name: string) => page.getByRole("log").getByRole("link").filter({ hasText: name });

const PNG = readFileSync(new URL("../media/evidence.png", import.meta.url)).toString("base64");
for (const [width, height, colorScheme] of [[1440, 800, "light"], [1440, 800, "dark"], [390, 844, "light"], [390, 844, "dark"]] as const) {
  test.describe(`composer paste ${width} ${colorScheme}`, () => {
    test.use({ viewport: { width, height }, colorScheme, ignoreHTTPSErrors: true });
    const run: Parameters<typeof test>[2] = async ({ page, journey, browser, baseURL }) => {
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
      const uploads = new Map<string, { name: string; data: string; path: string }>();
      let interrupted = false;
      const attempts: string[] = [];
      await page.route("https://*.test/v1/sessions/*/uploads/*", async route => {
        const id = route.request().url().split("/").at(-1)!;
        const body = route.request().postDataJSON() as { name: string; data: string };
        if (body.name === "unsupported.bin" || body.name === "orphan.png") {
          const missing = body.name === "orphan.png";
          await route.fulfill({ status: missing ? 403 : 415,
            json: missing ? { error: "session_denied", detail: "This session is not available on this machine." }
              : { error: "unsupported_file", detail: "This file type is not supported." },
            headers: { "access-control-allow-origin": "*" } });
          return;
        }
        attempts.push(id);
        const prior = uploads.get(id);
        if (prior) expect(body).toEqual({ name: prior.name, data: prior.data });
        const stored = prior ?? { ...body, path: `/fixture/project/artifacts/art-${id}/${body.name}` };
        uploads.set(id, stored);
        hub.storeComposerUpload("atlas", PELICAN, `art-${id}`, body.name.endsWith("png") ? "image/png" : "text/plain", Buffer.from(body.data, "base64"));
        if (!interrupted) { interrupted = true; await route.abort("connectionreset"); return; }
        await route.fulfill({ json: { artifact_id: `art-${id}`, path: stored.path, mime: body.name.endsWith("png") ? "image/png" : "text/plain" }, headers: { "access-control-allow-origin": "*" } });
      });
      let sentText = "";
      let queued = 0;
      const field = page.getByRole("textbox", { name: "Your message" });
      const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
      await journey.stage("Paste plain text inline", async () => {
        await journey.open();
        await conversationRow(page).click();
        await field.focus();
        await page.evaluate(() => navigator.clipboard.writeText("A pasted message\nwith a second line"));
        await field.press("ControlOrMeta+V");
        await expect(field).toHaveValue("A pasted message\nwith a second line");
      });
      await journey.stage("Preview a long paste, screenshot and picked file together", async () => {
        await field.evaluate((element, png) => {
          const text = new DataTransfer(); text.setData("text/plain", "Long pasted content ".repeat(1000));
          element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: text, bubbles: true, cancelable: true }));
          const image = new DataTransfer();
          image.items.add(new File([Uint8Array.from(atob(png), c => c.charCodeAt(0))], "screenshot.png", { type: "image/png" }));
          element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: image, bubbles: true, cancelable: true }));
        }, PNG);
        const chooser = page.waitForEvent("filechooser");
        await page.getByRole("button", { name: "Attach files", exact: true }).click();
        await (await chooser).setFiles({ name: "notes.txt", mimeType: "text/plain", buffer: Buffer.from("Project file from the phone picker") });
        await expect(page.getByRole("button", { name: "Remove pasted-text.txt", exact: true })).toBeVisible();
        await expect(page.getByRole("button", { name: "Remove screenshot.png", exact: true })).toBeVisible();
        await expect(page.getByTestId("composer-file-thumbnail")).toBeVisible();
        await expect(page.getByRole("button", { name: "Remove notes.txt", exact: true })).toBeVisible();
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      });
      await journey.stage("A connection loss keeps the files visibly, then reuses the upload identity", async () => {
        await send.click();
        await expect(uploadStrip(page)).toBeVisible();
        await expect(messageStatus(page)).toBeHidden();
        await expect(page.getByRole("button", { name: "Remove screenshot.png", exact: true })).toBeVisible();
        // The route records the interrupted upload after the page has already
        // shown the retained files: wait for it rather than read it once.
        await expect.poll(() => uploads.size).toBe(1);
        const next = hub.nextSend();
        await send.click();
        const message = await next;
        expect(message.text).toContain("A pasted message\nwith a second line");
        expect(uploads.size).toBe(3);
        for (const upload of uploads.values()) expect(message.text).toContain(upload.path);
        expect(attempts[0]).toBe(attempts[1]);
        sentText = message.text;
        queued = hub.deliverLatest(PELICAN);
        await expect(uploadStrip(page)).toBeHidden();
        await expect(messageStatus(page)).toBeHidden();
        await expect(field).toHaveValue("");
        if (colorScheme === "light") {
          await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/sent-attachments-${width}.png` });
        }
      });
      await journey.stage("Sent files show their names and an image preview after reload and on another phone", async () => {
        // cas-195a: a permissive ticket/content double hid the real backend bug.
        const imageId = `art-${[...uploads.entries()].find(([, upload]) => upload.name === "screenshot.png")![0]}`;
        const denied = await page.evaluate(async ({ imageId, session }) => {
          const paths = [
            `/v1/sessions/${session}/artifacts/art-unknown/ticket`,
            `/v1/sessions/foreign-session/artifacts/${imageId}/ticket`,
            `/v1/sessions/${session}/artifacts/${imageId}/content?t=unknown`,
          ];
          return Promise.all(paths.map(async path => (await fetch(`https://atlas.test${path}`, { method: path.includes("/ticket") ? "POST" : "GET" })).status));
        }, { imageId, session: PELICAN });
        expect(denied).toEqual([404, 404, 401]);
        const assertFiles = async (target: typeof page) => {
          const log = target.getByRole("log");
          await expect(log).not.toContainText("/fixture/project/");
          await expect(fileCard(target, "notes.txt")).toBeVisible();
          const image = log.getByRole("img", { name: "screenshot.png", exact: true });
          await image.scrollIntoViewIfNeeded();
          await expect(image).toBeVisible();
          await expect.poll(() => image.evaluate((node: HTMLImageElement) => node.naturalWidth)).toBe(640);
          // The picture is the image card's own content, scaled to the thread, not a 48px thumbnail.
          await expect(fileCard(target, "screenshot.png").getByRole("img", { name: "screenshot.png", exact: true })).toBeVisible();
          expect(await image.evaluate((node) => node.getBoundingClientRect().width)).toBeGreaterThan(48);
          expect(await target.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
        };
        await assertFiles(page);
        await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/sent-attachments-${width}-${colorScheme}.png` });
        await fileCard(page, "screenshot.png").click();
        const viewer = page.getByRole("dialog", { name: "screenshot.png", exact: true });
        await expect(viewer).toBeVisible();
        await expect(viewer.getByRole("img", { name: "screenshot.png", exact: true })).toBeVisible();
        await viewer.getByRole("button", { name: "Close", exact: true }).click();
        await expect(viewer).toHaveCount(0);
        await page.reload();
        await assertFiles(page);
        // A fresh pairing has none of the sender's object URLs or upload state.
        if (width === 1440 && colorScheme === "light") {
          const phone = await browser.newContext({ viewport: { width: 390, height: 844 }, colorScheme, timezoneId: JOURNEY_TIMEZONE });
          try {
            const peer = await phone.newPage();
            await peer.clock.install({ time: journeyNow() });
            const remote = new HubDouble(peer, { machines: [ATLAS], paired: ["atlas"], composerUploads: hub.composerUploads, history: { [PELICAN]: [{
              messages: [{ notification_id: queued, target: "supervisor", text: sentText, state: "delivered", stamped: true, device_id: "sender-device", session: PELICAN, at: journeyStamp() }],
              replies: [], has_earlier: false,
            }] } });
            await remote.install();
            await peer.goto(baseURL!); await remote.seedPaired(); await peer.reload();
            await conversationRow(peer).click();
            await assertFiles(peer);
            await peer.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/sent-attachments-second-phone.png` });
          } finally { await phone.close(); }
        }
      });
      await journey.stage("A missing image says why in its own box", async () => {
        // Forward a real HTTP 404 from this run's static server. The ticket and
        // artifact request still take the normal application path.
        const missing = await page.request.get(`${new URL(baseURL!).origin}/commander/attachment-preview-missing.png`);
        expect(missing.status()).toBe(404);
        await page.route(`https://atlas.test/v1/sessions/${PELICAN}/artifacts/*/content?*`, route => route.fulfill({ response: missing }));
        await page.reload();
        const sent = fileCard(page, "screenshot.png");
        await expect(sent.getByTestId("rich-media").getByRole("status", { name: "Preview status", exact: true })).toBeVisible();
        hub.supervisorSays(PELICAN, "This screenshot is unavailable too.", { attachments: [{ artifact_id: "art-failed-preview", name: "Unavailable.png", mime: "image/png", size_bytes: 2048, sha256: "9f".repeat(32) }] });
        const received = fileCard(page, "Unavailable.png");
        await expect(received.getByTestId("rich-media").getByRole("status", { name: "Preview status", exact: true })).toBeVisible();
        for (const card of [sent, received]) {
          await card.scrollIntoViewIfNeeded();
          // A compact placeholder, not a full image box.
          expect((await card.boundingBox())!.height).toBeLessThan(160);
        }
        await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/unavailable-${width}-${colorScheme}.png` });
      });
      // The slow 10 MiB walk runs once at each width; the dark-scheme progress
      // and Saving states are captured by the conversation-upload-progress
      // Visual QA fixture.
      if (colorScheme === "light") {
        await journey.stage("A slow 10 MiB photo shows byte progress, then Saving, then Delivered", async () => {
          // A real loopback HTTP upload supplies browser byte events. Only storage
          // and message delivery use the hub double; no progress events are injected.
          let releaseSaving!: () => void;
          const saving = new Promise<void>(resolve => { releaseSaving = resolve; });
          let receivedBytes = 0;
          const tls = mkdtempSync(join(tmpdir(), "commander-upload-"));
          execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost", "-days", "1", "-keyout", join(tls, "key.pem"), "-out", join(tls, "cert.pem")], { stdio: "ignore" });
          const server = createServer({ key: readFileSync(join(tls, "key.pem")), cert: readFileSync(join(tls, "cert.pem")) }, async (request, response) => {
            response.setHeader("access-control-allow-origin", "*");
            response.setHeader("access-control-allow-headers", "*");
            if (request.method === "OPTIONS") { response.end(); return; }
            const chunks: Buffer[] = [];
            for await (const chunk of request) chunks.push(Buffer.from(chunk));
            const body = JSON.parse(Buffer.concat(chunks).toString()) as { name: string; data: string };
            const bytes = Buffer.from(body.data, "base64"); receivedBytes = bytes.length;
            hub.storeComposerUpload("atlas", PELICAN, "art-slow-photo", "image/png", bytes);
            await saving;
            response.setHeader("content-type", "application/json");
            response.end(JSON.stringify({ artifact_id: "art-slow-photo", path: "/fixture/project/artifacts/art-slow-photo/slow-photo.png", mime: "image/png" }));
          });
          server.listen(0, "127.0.0.1"); await once(server, "listening");
          const port = (server.address() as { port: number }).port;
          const pattern = "https://*.test/v1/sessions/*/uploads/*";
          const forward = async (route: import("@playwright/test").Route) => {
            if (route.request().postDataJSON()?.name !== "slow-photo.png") return route.fallback();
            return route.continue({ url: `https://127.0.0.1:${port}/upload` });
          };
          const cdp = await page.context().newCDPSession(page);
          try {
            await page.route(pattern, forward);
            await cdp.send("Network.enable");
            // 4 MiB/s keeps the browser walk bounded and still leaves seconds of mid-upload progress to read; the 512 kbit/s + 25%
            // deadline boundary is covered by the deterministic transport test.
            await cdp.send("Network.emulateNetworkConditions", { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: 4 * 1024 * 1024 });
            await field.evaluate((element, png) => {
              const bytes = new Uint8Array(10 * 1024 * 1024);
              bytes.set(Uint8Array.from(atob(png), c => c.charCodeAt(0)));
              const image = new DataTransfer();
              image.items.add(new File([bytes], "slow-photo.png", { type: "image/png" }));
              element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: image, bubbles: true, cancelable: true }));
            }, PNG);
            await expect(page.getByRole("button", { name: "Remove slow-photo.png", exact: true })).toBeVisible();
            const next = hub.nextSend();
            await send.click();
            const progress = page.getByRole("progressbar", { name: "Upload slow-photo.png" });
            await expect(progress).toBeVisible();
            await expect.poll(async () => Number(await progress.getAttribute("aria-valuenow"))).toBeGreaterThan(0);
            expect(Number(await progress.getAttribute("aria-valuenow"))).toBeLessThan(100);
            await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/upload-progress-${width}-${colorScheme}.png` });
            await expect(progress).toHaveAttribute("aria-valuenow", "100", { timeout: 30_000 });
            expect(receivedBytes).toBe(10 * 1024 * 1024);
            await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/upload-saving-${width}-${colorScheme}.png` });
            releaseSaving();
            expect((await next).text).toContain("art-slow-photo/slow-photo.png");
            hub.deliverLatest(PELICAN);
            await expect(uploadStrip(page)).toBeHidden();
            await expect(page.getByRole("log").getByTestId("conversation-turn").filter({ hasText: "slow-photo.png" }).getByTestId("conversation-delivered")).toHaveText("Delivered");
            expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
          } finally {
            releaseSaving();
            await cdp.send("Network.emulateNetworkConditions", { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 }).catch(() => {});
            await cdp.detach().catch(() => {}); await page.unroute(pattern, forward);
            server.closeAllConnections(); await new Promise<void>(resolve => server.close(() => resolve()));
            rmSync(tls, { recursive: true, force: true });
          }
        });
      }
      await journey.stage("A refusal names its file and keeps the hub's reason", async () => {
        const pick = async (files: { name: string; mimeType: string; buffer: Buffer }[]) => {
          const chooser = page.waitForEvent("filechooser");
          await page.getByRole("button", { name: "Attach files", exact: true }).click();
          await (await chooser).setFiles(files);
        };
        await pick([{ name: "notes.txt", mimeType: "text/plain", buffer: Buffer.from("notes") },
          { name: "unsupported.bin", mimeType: "application/octet-stream", buffer: Buffer.from([0, 1, 2]) }]);
        await send.click();
        await expect(uploadError(page)).toBeVisible();
        await expect(uploadError(page)).toContainText("unsupported.bin");
        await expect(messageStatus(page)).toBeHidden();

        await page.getByRole("button", { name: "Remove unsupported.bin", exact: true }).click();
        await pick([{ name: "orphan.png", mimeType: "image/png", buffer: Buffer.from(PNG, "base64") }]);
        await send.click();
        await expect(uploadError(page)).toBeVisible();
        await expect(uploadError(page)).toContainText("orphan.png");
        await expect(messageStatus(page)).toBeHidden();
        await expect(uploadError(page)).toBeVisible();
        await expect(page.getByRole("button", { name: "Remove orphan.png", exact: true })).toBeVisible();
        if (width === 390 && colorScheme === "light") {
          for (const [name, media] of [
            ["forced-colors", { forcedColors: "active" }],
            ["reduced-motion", { reducedMotion: "reduce" }],
            ["contrast-more", { contrast: "more" }],
          ] as const) {
            await page.emulateMedia(media);
            await expect(uploadError(page)).toBeVisible();
            await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/a11y-${name}.png` });
            await page.emulateMedia({ forcedColors: "none", reducedMotion: "no-preference", contrast: "no-preference" });
          }
        }
      });
    };
    if (width === 1440 && colorScheme === "light") test("HUB-J24 paste content into the composer", run);
    else test(`HUB-J24 paste content ${width} ${colorScheme}`, journeyPart, run);
  });
}
