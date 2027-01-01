import type { Locator, Page } from "@playwright/test";
import { test, expect, journeyPart, holdPageClock } from "./journey";
import { ATLAS, STUDIO, PELICAN, OTTER } from "./world";
import { HubDouble, SCOPES } from "./hub-double";
import { ProtocolClock } from "./protocol-clock";
import { journalRows } from "./commander-journal-storage";

const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
const conversationRow = (page: Page) => conversationList(page).getByRole("button", { name: /^cas-src on / });
const connectionHeader = (page: Page) => page.getByRole("status", { name: "Connection", exact: true, includeHidden: true });
const messageStatus = (page: Page) => page.getByTestId("message-status");
const outageBanner = (page: Page) => page.getByTestId("terminal-disconnected-banner");
const outageWords = (page: Page) => page.getByRole("status", { name: "Outage", exact: true });
const staleNotice = (page: Page) => page.getByRole("status", { name: "Status freshness", exact: true }).filter({ visible: true });
const footerBadge = (page: Page) => page.getByTestId("machine-badge-state");
const footerMeta = (page: Page) => page.getByTestId("hub-footer-meta");
const pairedMachinesToggle = (page: Page) => page.getByRole("complementary", { name: "Supervisor conversations" }).getByRole("button", { name: /^Atlas · Linux/ });
const pairDialog = (page: Page) => page.getByRole("dialog", { name: /^(?:Pair a machine|Machine authorized)$/ });
const toast = (page: Page) => page.getByRole("status", { name: "Notice", exact: true });
const turns = (page: Page) => page.getByRole("log").getByTestId("conversation-turn");
const sentTurn = (page: Page, text: string) => turns(page).filter({ hasText: text });
const heldLine = (page: Page) => page.getByRole("log").getByTestId("conversation-held");
const sendingLines = (page: Page) => page.getByRole("log").getByTestId("conversation-delivery").or(heldLine(page));
async function expectDelivered(page: Page, text: string): Promise<void> {
  await expect(sentTurn(page, text)).toHaveAttribute("data-state", "delivered");
  await expect(sentTurn(page, text).getByTestId("conversation-delivered")).toBeVisible();
}
const attentionCard = (scope: Page | Locator, id: string) => scope.locator(`[data-attention-id="${id}"]`);
const opening = (page: Page) => page.getByRole("status", { name: "Opening conversation", exact: true });

const pageErrors = new WeakMap<Page, string[]>();
test.beforeEach(async ({ page }) => {
  const errors: string[] = [];
  pageErrors.set(page, errors);
  page.on("pageerror", error => errors.push(error.message));
});
test.afterEach(async ({ page }) => { expect(pageErrors.get(page)).toEqual([]); });

test("HUB-J12 switch networks without losing the conversation", async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], multiplex: true });
  await journey.stage("Open the conversation", async () => {
    await journey.open();
    await chooseConversation(page);
    await expect(connectionHeader(page)).toHaveAttribute("data-phase", "live"); await expect(connectionHeader(page)).toHaveAttribute("data-degraded", "false");
    await hub.waitFor(() => hub.machineSocketOpens.has("atlas"));
    expect(hub.machineSocketOpens.get("atlas")).toBe(1);
  });
  await journey.stage("The route changes under the page", async () => {
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await expect(connectionHeader(page)).toHaveAttribute("data-phase", "live"); await expect(connectionHeader(page)).toHaveAttribute("data-degraded", "false");
    const accepted = hub.nextSend();
    await sendNow(page, "After the route change");
    expect((await accepted).text).toBe("After the route change");
    expect(hub.machineSocketOpens.get("atlas")).toBeGreaterThan(1);
    hub.deliverLatest(PELICAN);
    await expectDelivered(page, "After the route change");
    expect(sentTimes(hub, "After the route change")).toBe(1);
  });
});

async function chooseConversation(page: Page): Promise<void> {
  await conversationRow(page).click();
}
async function sendNow(page: Page, text: string): Promise<void> {
  await page.getByRole("textbox", { name: "Your message" }).fill(text);
  await page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }).click();
}
async function holdJournalWrites(page: Page): Promise<void> {
  await page.evaluate(() => new Promise<void>((resolve, reject) => {
    const request = indexedDB.open("cas-commander-delivery-v1", 1);
    request.onupgradeneeded = () => request.transaction?.abort();
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const db = request.result;
      const tx = db.transaction("blocks", "readwrite");
      const sends = tx.objectStore("blocks");
      let held = true;
      (window as unknown as { releaseJournal?: () => void }).releaseJournal = () => { held = false; };
      const keepAlive = () => { if (held) sends.get("held").onsuccess = keepAlive; };
      sends.get("held").onsuccess = () => { resolve(); keepAlive(); };
      tx.oncomplete = () => db.close();
      tx.onerror = () => reject(tx.error);
    };
  }));
}
async function releaseJournalWrites(page: Page): Promise<void> {
  await page.evaluate(() => (window as unknown as { releaseJournal?: () => void }).releaseJournal?.());
}
function sentTimes(hub: HubDouble, text: string): number { return hub.sends.filter(m => m.text === text).length; }

async function connected(page: Page, multiplex = true, machines = [ATLAS]) {
  const clock = new ProtocolClock(page);
  const hub = new HubDouble(page, { machines, paired: machines.map(machine => machine.id), multiplex, time: clock });
  await page.addInitScript(() => { Math.random = () => 0.5; });
  await hub.install();
  await page.goto("./");
  await hub.seedPaired();
  await clock.start();
  await page.goto("./");
  await chooseConversation(page);
  const header = connectionHeader(page);
  const held = heldLine(page);
  await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
  await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000 }).toBe(true);
  return { hub, clock, header, held };
}

async function accepted(page: Page, hub: HubDouble, text: string): Promise<void> {
  const next = hub.nextSend();
  await sendNow(page, text);
  expect((await next).text).toBe(text);
}

async function legacyRefusalHoldsBothSends(page: Page, journey: { stage(name: string, body: () => Promise<void>): Promise<void> }, slowJournal: boolean): Promise<void> {
  await journey.stage("On a legacy socket, a second message sent before the refusal arrives waits too", async () => {
    const { hub, clock, header, held } = await connected(page, false);
    hub.upstreamLost(PELICAN, { refusalDelayMs: 1_500 });
    if (slowJournal) await holdJournalWrites(page);
    await sendNow(page, "First on legacy");
    await sendNow(page, "Second before the refusal");
    if (slowJournal) await releaseJournalWrites(page);
    await hub.waitFor(() => hub.upstreamRefusals.length > 0);
    await expect(page.getByRole("textbox", { name: "Your message" })).toHaveValue("");
    await clock.advance(1_499);
    await expect(held).toHaveCount(0);
    expect(hub.sends).toHaveLength(0);
    expect(hub.deliveredRefusals).toHaveLength(0);
    await clock.advance(1);
    expect(hub.deliveredRefusals).toHaveLength(1);
    await expect(held).toHaveCount(2);
    await expect(outageWords(page)).toBeVisible();
    await expect(messageStatus(page)).toBeVisible();
    hub.upstreamBack(PELICAN);
    const next = hub.nextSend();
    await clock.advance(1_000);
    expect((await next).text).toBe("First on legacy");
    await expect(held).toHaveCount(0);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    expect(hub.sends.map(m => m.text)).toEqual(["First on legacy", "Second before the refusal"]);
    await expect(messageStatus(page)).toBeHidden();
    hub.deliverLatest(PELICAN);
    await expectDelivered(page, "Second before the refusal");
    await expect(messageStatus(page)).toBeHidden();
  });
}

test("HUB-J12 network switch: delayed legacy refusal holds both sends in order", journeyPart, async ({ page, journey }) => {
  await legacyRefusalHoldsBothSends(page, journey, false);
});

test("HUB-J12 network switch: a second send during a slow first send is held too", journeyPart, async ({ page, journey }) => {
  await legacyRefusalHoldsBothSends(page, journey, true);
});

test("HUB-J12 network switch: half-open machine waits for four failed heartbeats then flushes once", journeyPart, async ({ page, journey }) => {
  await journey.stage("Tailscale goes off, then on again", async () => {
    const { hub, clock, header, held } = await connected(page);
    const rowButton = conversationRow(page);
    const row = rowButton.getByTestId("conversation-preview");
    const footer = footerBadge(page);
    const panel = staleNotice(page);
    await hub.down("atlas");
    const firstProbe = page.waitForEvent("requestfailed", request => request.url() === "https://atlas.test/v1/sessions");
    await clock.advance(5_000);
    await firstProbe;
    for (let beat = 1; beat <= 4; beat++) {
      const failed = page.waitForEvent("requestfailed", request => request.url() === "https://atlas.test/v1/sessions");
      await clock.advance(5_000);
      await failed;
      if (beat === 1) {
        await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
        await page.evaluate(() => {
          const connection = (navigator as Navigator & { connection?: EventTarget }).connection;
          if (!connection) throw new Error("Chromium NetworkInformation is required for this regression");
          for (const [name, value] of Object.entries({ rtt: 250, downlink: 1, effectiveType: "3g" })) {
            Object.defineProperty(connection, name, { value, configurable: true });
          }
          connection.dispatchEvent(new Event("change"));
        });
      }
      if (beat === 2) {
        await expect(header).toHaveAttribute("data-degraded", "true");
        await expect(row).toHaveText("Unsteady");
        await expect(footer).toHaveText("Unsteady");
        await expect(panel).toBeVisible();
        await sendNow(page, "While unsteady");
        await expect(held).toBeVisible();
        await expect(messageStatus(page)).toContainText("2");
        expect(sentTimes(hub, "While unsteady")).toBe(0);
      }
      if (beat === 3) await expect(header).toHaveAttribute("data-degraded", "true");
    }
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await expect(rowButton).toHaveAccessibleName(/While unsteady/);
    await expect(footer).toHaveText("Reconnecting");
    await expect(outageWords(page)).toBeVisible();
    await expect(messageStatus(page)).toBeVisible();
    await sendNow(page, "While Tailscale is off");
    await expect(held).toHaveCount(2);
    await expect(held.last()).toBeVisible();

    await clock.advance(5_000);
    expect(sentTimes(hub, "While unsteady")).toBe(0);
    expect(sentTimes(hub, "While Tailscale is off")).toBe(0);
    await hub.up("atlas");
    const next = hub.nextSend();
    await clock.advance(10_000);
    expect((await next).text).toBe("While unsteady");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(held).toHaveCount(0);
    await expect(messageStatus(page)).toBeHidden();
    expect(hub.sends.map(m => m.text)).toEqual(["While unsteady", "While Tailscale is off"]);
    hub.deliverLatest(PELICAN);
    await expectDelivered(page, "While Tailscale is off");
    expect(sentTimes(hub, "While unsteady")).toBe(1);
    expect(sentTimes(hub, "While Tailscale is off")).toBe(1);
  });
});

test("HUB-J12 network switch: a message sent while unsteady waits, then goes once when heartbeats answer again (cas-a6f0)", journeyPart, async ({ page, journey }) => {
  await journey.stage("The connection wobbles and steadies without a reconnect", async () => {
    const { hub, clock, header, held } = await connected(page);
    const opens = hub.machineSocketOpens.get("atlas");
    hub.healthPongDelayMs = 12_000;
    const pongs = hub.pongs.get("atlas") ?? 0;
    await clock.advance(5_000);
    await expect.poll(() => hub.pongs.get("atlas")).toBe(pongs + 1);
    await clock.advance(10_000);
    await expect(header).toHaveAttribute("data-degraded", "true");
    await sendNow(page, "While it wobbles");
    await expect(held).toHaveCount(1);
    expect(hub.sends).toHaveLength(0);
    hub.healthPongDelayMs = 0;
    const next = hub.nextSend();
    await clock.advance(5_000);
    expect((await next).text).toBe("While it wobbles");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(held).toHaveCount(0);
    await expect(messageStatus(page)).toBeHidden();
    expect(hub.machineSocketOpens.get("atlas"), "steadied, not reconnected").toBe(opens);
    await clock.advance(10_000);
    expect(sentTimes(hub, "While it wobbles")).toBe(1);
  });
});

test("HUB-J12 network switch: offline and online hints bypass the heartbeat and retry clocks", journeyPart, async ({ page, journey }) => {
  await journey.stage("Wi-Fi hands over to cellular", async () => {
    const { hub, clock, header, held } = await connected(page);
    const before = clock.now();
    await page.context().setOffline(true);
    await hub.down("atlas", { sockets: "close" });
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await sendNow(page, "During the handover");
    await expect(held).toHaveCount(1);
    expect(hub.sends).toHaveLength(0);
    await hub.up("atlas");
    const next = hub.nextSend();
    await page.context().setOffline(false);
    expect((await next).text).toBe("During the handover");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(held).toHaveCount(0);
    expect(clock.now(), "online recovers without advancing a backoff deadline").toBe(before);
    await clock.advance(1_000);
    expect(sentTimes(hub, "During the handover")).toBe(1);
  });
});

test("HUB-J12 network switch: waking probes a half-open socket before sending", journeyPart, async ({ page, journey }) => {
  await journey.stage("The page wakes on a half-open socket", async () => {
    const { hub, clock, header, held } = await connected(page);
    await hub.down("atlas");
    await hub.up("atlas");
    const opens = hub.machineSocketOpens.get("atlas")!;
    const visibility = (value: "hidden" | "visible") => page.evaluate(state => {
      Object.defineProperty(document, "visibilityState", { value: state, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
    }, value);
    await visibility("hidden");
    const heartbeat = page.waitForResponse(response => response.url() === "https://atlas.test/v1/sessions");
    await clock.advance(6_000);
    await heartbeat;
    const probe = page.waitForResponse(response => response.url() === "https://atlas.test/v1/health");
    await visibility("visible");
    await probe;
    await sendNow(page, "Right after waking");
    await expect(held).toHaveCount(1);
    expect(hub.sends).toHaveLength(0);
    await clock.advance(2_999);
    expect(hub.machineSocketOpens.get("atlas")).toBe(opens);
    const next = hub.nextSend();
    await clock.advance(1);
    expect((await next).text).toBe("Right after waking");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    expect(hub.machineSocketOpens.get("atlas")).toBe(opens + 1);
    await accepted(page, hub, "After waking");
    expect(hub.sends.map(m => m.text)).toEqual(["Right after waking", "After waking"]);
  });
});

test("HUB-J12 network switch: slow session attach keeps machine connected and session wording", journeyPart, async ({ page, journey }) => {
  await journey.stage("The session's daemon link drops for a moment", async () => {
    const { hub, clock, header, held } = await connected(page);
    const banner = outageBanner(page);
    const footer = footerBadge(page);
    await expect(footer).toBeVisible();
    await page.evaluate(() => {
      const seen: string[] = [];
      (window as unknown as { __footerSeen: string[] }).__footerSeen = seen;
      const sample = () => {
        const text = document.querySelector<HTMLElement>("#hub-footer-badges .machine-badge-state")?.innerText.trim();
        if (text && seen.at(-1) !== text) seen.push(text);
      };
      new MutationObserver(sample).observe(document.body, { subtree: true, childList: true, characterData: true });
    });
    hub.upstreamLost(PELICAN);
    hub.delayAttach(PELICAN, 5_000);
    const attaches = hub.attaches.length;
    await sendNow(page, "While daemon reconnects");
    await expect(held).toHaveCount(1);
    await banner.getByRole("button", { name: "Connection details" }).click();
    await expect(page.getByTestId("connection-log-summary")).toContainText("1s");
    await page.getByRole("button", { name: "Close connection log" }).click();
    await clock.advance(1_000);
    await hub.waitFor(() => hub.attaches.length > attaches);
    await expect(banner.getByRole("status", { name: "Outage", exact: true })).toContainText("cas-src");
    await clock.advance(3_500);
    await expect(banner.getByRole("status", { name: "Outage", exact: true })).toContainText("cas-src");
    await expect(banner).toHaveAttribute("data-scope", "session");

    await expect(messageStatus(page)).toBeVisible();
    expect(hub.sends).toHaveLength(0);
    hub.upstreamBack(PELICAN);
    const next = hub.nextSend();
    await clock.advance(1_500);
    expect((await next).text).toBe("While daemon reconnects");
    await expect(held).toHaveCount(0);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(banner).toBeHidden();
    const seen = await page.evaluate(() => (window as unknown as { __footerSeen: string[] }).__footerSeen);
    expect(seen.filter(text => text !== "Connected")).toEqual([]);
    expect(sentTimes(hub, "While daemon reconnects")).toBe(1);
  });
});

async function refusalAfter(clock: ProtocolClock, hub: HubDouble, held: Locator, delay: number): Promise<void> {
  const count = hub.upstreamRefusals.length;
  const refusal = hub.waitFor(() => hub.upstreamRefusals.length === count + 1);
  const beforeDeadline = clock.advance(delay - 1);
  const arrivedEarly = await Promise.race([refusal.then(() => true), beforeDeadline.then(() => false)]);
  await beforeDeadline;
  expect(arrivedEarly, "retry must respect its full backoff").toBe(false);
  await clock.advance(1);
  await refusal;
  await expect(held).toHaveCount(1);
}

test("HUB-J12 network switch: legacy upstream backs off and resets after uninterrupted live time", journeyPart, async ({ page, journey }) => {
  await journey.stage("Once the session has stayed live for 10 s, the next drop retries after about 1 s again", async () => {
    const { hub, clock, header, held } = await connected(page, false);
    hub.upstreamLost(PELICAN);
    const firstRefusal = hub.waitFor(() => hub.upstreamRefusals.length === 1);
    await sendNow(page, "Through repeated refusals");
    await expect(held).toHaveCount(1);
    await firstRefusal;
    for (const delay of [1_000, 2_000, 4_000]) await refusalAfter(clock, hub, held, delay);
    expect(hub.upstreamRefusals).toHaveLength(4);
    hub.upstreamBack(PELICAN);
    const next = hub.nextSend();
    await clock.advance(8_000);
    expect((await next).text).toBe("Through repeated refusals");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(held).toHaveCount(0);
    await clock.advance(10_000);
    hub.upstreamLost(PELICAN);
    const refusalAfterReset = hub.waitFor(() => hub.upstreamRefusals.length === 5);
    await sendNow(page, "After healthy session time");
    await expect(held).toHaveCount(1);
    await refusalAfterReset;
    await refusalAfter(clock, hub, held, 1_000);
    hub.upstreamBack(PELICAN);
    const retried = hub.nextSend();
    await clock.advance(2_000);
    expect((await retried).text).toBe("After healthy session time");
    await expect(held).toHaveCount(0);
    expect(hub.sends.map(m => m.text)).toEqual(["Through repeated refusals", "After healthy session time"]);
  });
});

test("HUB-J12 network switch: a reheld send expires at its original two-minute deadline and Retry sends once", journeyPart, async ({ page, journey }) => {
  await journey.stage("Past the two-minute hold, the message reads Not sent with Retry, and Retry sends it once", async () => {
    const { hub, clock, header, held } = await connected(page);
    hub.upstreamLost(PELICAN);
    const firstRefusal = hub.waitFor(() => hub.upstreamRefusals.length === 1);
    await sendNow(page, "While the daemon stays down");
    await expect(held).toHaveCount(1);
    await firstRefusal;
    await expect(held).toBeVisible();
    await expect(messageStatus(page)).toBeVisible();
    await expect(page.getByRole("button", { name: "Cancel waiting message" })).toBeVisible();
    for (const delay of [1_000, 2_000, 4_000]) await refusalAfter(clock, hub, held, delay);
    await clock.advance(112_999);
    await expect(held).toHaveCount(1);
    const log = page.getByRole("log");
    const expired = sentTurn(page, "While the daemon stays down");
    await expect(expired).not.toHaveAttribute("data-state", "error");
    await clock.advance(1);
    await expect(expired).toHaveAttribute("data-state", "error");
    await expect(expired.getByRole("status")).toBeVisible();
    await expect(expired.getByTestId("conversation-refused-next")).toBeVisible();
    await clock.advance(8_000);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(expired).toHaveAttribute("data-state", "error");
    await expect(expired.getByTestId("conversation-refused-next")).toBeVisible();
    await expect(held).toHaveCount(0);

    expect(hub.sends).toHaveLength(0);
    await expect(log.getByRole("button", { name: "Edit message", exact: true })).toBeVisible();
    hub.upstreamBack(PELICAN);
    await clock.advance(8_000);
    expect(hub.sends).toHaveLength(0);
    const next = hub.nextSend();
    await log.getByRole("button", { name: "Retry" }).click();
    await clock.advance(8_000);
    expect((await next).text).toBe("While the daemon stays down");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    expect(sentTimes(hub, "While the daemon stays down")).toBe(1);
  });
});

test("HUB-J12 network switch: stale proofs retry with no re-pair request", journeyPart, async ({ page, journey }) => {
  await journey.stage("A proof refused after a switch retries on its own", async () => {
    const { hub, clock, header } = await connected(page);
    await hub.down("atlas", { sockets: "close" });
    hub.refuseProofs("atlas", 3);
    await hub.up("atlas");
    await clock.advance(1_000);
    await hub.waitFor(() => hub.refusedProofs.length >= 2);
    await clock.advance(2_000);
    await hub.waitFor(() => hub.proofRefusalsLeft("atlas") === 0);
    await clock.advance(10_000);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    expect(hub.refusedProofs.map(refusal => refusal.reason)).toEqual(["stale_proof", "stale_proof", "stale_proof"]);
    await accepted(page, hub, "After a refused proof");
    expect(sentTimes(hub, "After a refused proof")).toBe(1);
  });
});

test("HUB-J12 expired credentials before the first Welcome offer Re-pair on a phone", journeyPart, async ({ page, journey }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const releaseAttach = hub.holdAttach(PELICAN);
  const recovery = page.getByTestId("conversation-stage");
  await journey.stage("Expired credentials leave a named recovery on the phone", async () => {
    await journey.open();
    await chooseConversation(page);
    await expect.poll(() => hub.hasSocket(PELICAN)).toBe(true);
    await expect(opening(page)).toBeVisible();
    await page.route("https://atlas.test/v1/auth/refresh", route => route.fulfill({
      status: 401, json: { error: "unauthorized", reason: "expired", retryable: false },
    }));
    hub.refuseProofs("atlas", 1_000, "expired", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await expect(recovery).toBeVisible();
    await page.screenshot({ path: `${process.env.JOURNEY_RECEIPTS ?? "e2e/.results"}/expired-auth-390.png` });
    const repair = recovery.getByRole("button", { name: "Re-pair Atlas · Linux", exact: true });
    await expect(repair).toBeVisible();
    await expect(repair).toBeInViewport();
    await expect(recovery.getByRole("button", { name: "Retry", exact: true })).toHaveCount(0);
    expect(hub.refusedProofs.some(refusal => refusal.reason === "expired")).toBe(true);
  });
  await journey.stage("The phone recovery opens pairing", async () => {
    await recovery.getByRole("button", { name: "Re-pair Atlas · Linux", exact: true }).click();
    releaseAttach();
    await expect(pairDialog(page)).toBeVisible();
  });
});

test("HUB-J12 network switch: revoked pairing offers accessible Re-pair on desktop and phone", journeyPart, async ({ page, journey }) => {
  await journey.stage("A revoked pairing says so and offers Re-pair, on a phone too", async () => {
    const { hub, clock, header } = await connected(page, true, [ATLAS, STUDIO]);
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await clock.advance(1_000);
    await expect(header).toBeVisible();
    await expect(header).toHaveAttribute("data-phase", "failed");
    await expect.poll(async () => {
      await clock.advance(32);
      return await header.getAttribute("data-phase") === "failed" ? 0 : 1;
    }).toBe(0);
    await page.setViewportSize({ width: 390, height: 844 });
    const banner = outageBanner(page);
    await expect(banner.getByRole("status", { name: "Outage", exact: true })).toBeVisible();
    await expect(banner).not.toContainText("Reconnecting");
    const repair = banner.getByRole("button", { name: "Re-pair Atlas · Linux" });
    await expect(repair).toBeVisible();
    expect((await repair.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    await repair.click();
    await expect(pairDialog(page)).toBeVisible();
  });
});

test("HUB-J12 network switch: a revoked pairing settles waiting sends and is named one way everywhere (cas-a6f0)", journeyPart, async ({ page, journey }) => {
  await journey.stage("The pairing is revoked while messages wait", async () => {
    const { hub, clock, header, held } = await connected(page);
    const log = page.getByRole("log");
    await accepted(page, hub, "On the wire before the revoke");
    await expect(sendingLines(page)).toHaveCount(1);
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await sendNow(page, "Held before the revoke");
    await expect(held).toHaveCount(1);
    await hub.up("atlas");
    await clock.advance(1_000);
    await expect(header).toBeVisible();
    await expect(sendingLines(page)).toHaveCount(0);
    await expect(held).toHaveCount(0);
    const refused = sentTurn(page, "Held before the revoke");
    await expect(refused).toHaveCount(1);
    await expect(refused).toHaveAttribute("data-state", "error");
    await expect(refused).toContainText("Held before the revoke");
    await expect(refused.getByTestId("conversation-refused-reason")).toBeVisible();
    await expect(refused.getByRole("button", { name: "Retry sending" })).toBeVisible();
    await expect(sentTurn(page, "On the wire before the revoke")).toHaveAttribute("data-state", "unconfirmed");
    await expect(messageStatus(page)).toBeVisible();
    await expect(attentionCard(page, "atlas:auth_loss")).toBeVisible();
    await clock.advance(10_000);
    expect(sentTimes(hub, "Held before the revoke")).toBe(0);

    await expect(attentionCard(page, "atlas:auth_loss")).toBeVisible();
    await expect(header).toHaveAttribute("data-phase", "failed");
  });
});

test("HUB-J12 network switch: a machine drop is told by the banner alone, and control comes back with the machine (cas-7b31)", journeyPart, async ({ page, journey }) => {
  await journey.stage("The whole machine drops, then returns", async () => {
    const { hub, clock, header } = await connected(page);
    const transport = attentionCard(page.getByTestId("attention-panel"), "atlas:hub_disconnected");
    const leaseTakes: string[] = [];
    page.on("request", request => { if (request.method() === "POST" && request.url().endsWith("/lease")) leaseTakes.push(request.url()); });
    await hub.down("atlas", { sockets: "close" });
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await expect(outageWords(page)).toBeVisible();
    const interrupt = page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true });
    await expect(interrupt).toHaveAttribute("aria-disabled", "true");
    await expect(interrupt).toHaveAccessibleDescription(/\S/);
    for (let attempt = 0; attempt < 3; attempt++) {
      await clock.advance(5_000);
      await expect(transport).toHaveCount(0);
    }
    expect(leaseTakes).toEqual([]);
    await hub.up("atlas");
    await clock.advance(10_000);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect.poll(() => leaseTakes.length).toBe(1);
    await expect(transport).toHaveCount(0);
    await expect(interrupt).not.toHaveAttribute("aria-disabled", "true");
    await expect(interrupt).toHaveAccessibleDescription("");
  });
});

test("HUB-J12 network switch: a refused pairing leaves no 'connection dropped' notice, and Interrupt says to re-pair (cas-7b31)", journeyPart, async ({ page, journey }) => {
  await journey.stage("A refused pairing leaves no connection-dropped notice, and Interrupt says to re-pair", async () => {
    const { hub, clock } = await connected(page, true);
    const interrupt = page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true });
    const raw = page.getByRole("button", { name: "Raw output", exact: true });
    await expect(interrupt).not.toHaveAttribute("aria-disabled", "true");
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await clock.advance(1_000);
    await expect(outageWords(page)).toContainText("Atlas · Linux");
    await expect(interrupt).toHaveAttribute("aria-disabled", "true");
    const repair = await interrupt.evaluate(node => node.ownerDocument.getElementById(node.getAttribute("aria-describedby") ?? "")?.textContent?.trim() ?? "");
    expect(repair).toContain("Atlas · Linux");
    for (const action of [interrupt, raw]) {
      await expect(action).toHaveAttribute("aria-disabled", "true");
      await expect(action).toHaveAccessibleDescription(repair);
    }
    for (let beat = 0; beat < 3; beat++) await clock.advance(5_000);
    for (const action of [interrupt, raw]) await expect(action).toHaveAccessibleDescription(repair);
    await expect(outageWords(page)).toContainText("Atlas · Linux");
    await expect(connectionHeader(page)).toBeVisible();
    await interrupt.dispatchEvent("click");
    await expect(toast(page)).toHaveText(repair);
    expect(hub.frames.filter((frame) => frame.kind === "InterruptPane")).toEqual([]);
  });
});

test("HUB-J12 network switch: single revoked machine stops promising reconnection (cas-f698)", journeyPart, async ({ page, journey }) => {
  await journey.stage("A single revoked machine stops promising reconnection: Needs pairing, and no message reads working", async () => {
    const { hub, header } = await connected(page);
    await accepted(page, hub, "Before the pairing is revoked");
    hub.deliverLatest(PELICAN);
    await expectDelivered(page, "Before the pairing is revoked");
    const working = page.getByRole("log").getByTestId("working");
    await expect(working).toHaveCount(0);
    hub.send(PELICAN, { Output: { pane_id: "supervisor", data: [46] } });
    await expect(working).toHaveCount(1);
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.emitMachineEvent("atlas", "session_added", PELICAN);
    await expect(header).toBeVisible();
    await expect(footerBadge(page)).toBeVisible();
    await expect(working).toHaveCount(0, { timeout: 1_000 });
  });
});

test("HUB-J12 network switch: Paired machines returns focus to its footer opener across a revoked pairing (cas-460a)", journeyPart, async ({ page, journey }) => {
  const footer = pairedMachinesToggle(page);
  const dialog = page.getByRole("dialog", { name: "Paired machines" });
  let revoke: () => Promise<void> = async () => {};
  await journey.stage("Open Paired machines from the footer by keyboard while the machine is live", async () => {
    const { hub, clock, header } = await connected(page);
    revoke = async () => {
      hub.refuseProofs("atlas", 1_000, "revoked", false);
      await hub.down("atlas", { sockets: "close" });
      await hub.up("atlas");
      await clock.advance(1_000);
      await expect(header).toBeVisible();
    };
    await footer.focus();
    await expect(footer).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(dialog).toBeVisible();
  });
  await journey.stage("The pairing is revoked while it is open; Escape returns to the footer", async () => {
    await revoke();
    await expect(dialog.getByTestId("paired-machine-state")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await expect(pairedMachinesToggle(page)).toBeFocused();
  });
  await journey.stage("Enter on the footer opens it again, and Escape returns there again", async () => {
    await expect(footerBadge(page)).toBeVisible();
    await page.keyboard.press("Enter");
    await expect(dialog).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeHidden();
    await expect(pairedMachinesToggle(page)).toBeFocused();
  });
});

test("HUB-J12 network switch: a revoked pairing leaves no stored draft behind (cas-7752)", journeyPart, async ({ page, journey }) => {
  await journey.stage("A revoked pairing takes its stored draft with it, and nothing typed after is stored", async () => {
    const { hub, clock, header } = await connected(page);
    const stored = () => page.evaluate(() => localStorage.getItem("cas-commander-conversation:drafts:v1") ?? "");
    await page.getByRole("textbox", { name: "Your message" }).fill("A private draft for Atlas");
    await expect.poll(stored, { message: "the draft is stored while the pairing is good" }).toContain("A private draft for Atlas");
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await clock.advance(1_000);
    await expect(header).toBeVisible();
    await clock.advance(15_000);
    expect(await stored()).not.toContain("A private draft for Atlas");
    await page.getByRole("textbox", { name: "Your message" }).pressSequentially(" and more");
    await expect(page.getByRole("textbox", { name: "Your message" })).toHaveValue("A private draft for Atlas and more");
    await clock.advance(15_000);
    expect(await stored()).not.toContain("atlas:");
    const list = page.getByRole("navigation", { name: "Choose a supervisor" });
    const row = list.getByRole("button", { name: /^cas-src on / });
    await expect(row).toBeVisible();
    await expect(row).toHaveAttribute("aria-current", "true");
    await expect(row).toContainText(/\S/);
    await expect(page.getByTestId("conversation-empty")).toBeHidden();
    await expect(footerMeta(page)).toContainText("1");
  });
});

test("HUB-J12 network switch: a waiting and a not-confirmed message survive a reload, and the waiting one goes once (cas-e7b1)", journeyPart, async ({ page, journey }) => {
  const { hub, clock, held } = await connected(page);
  const log = page.getByRole("log");
  const bubble = (text: string) => log.getByTestId("conversation-turn").filter({ hasText: text });
  const stored = async () => JSON.stringify(await journalRows(page, "sends"));
  const waitingSendState = async () => (await journalRows(page, "sends")).find((row) => row.send?.text === "Send this when it's back")?.send?.state;
  let releaseAttach: (() => void) | undefined;
  await journey.stage("One message goes out and its receipt never comes; the next waits for the session", async () => {
    const first = hub.nextSend();
    await sendNow(page, "Did this one land?");
    expect((await first).text).toBe("Did this one land?");
    await clock.advance(15_000);
    await expect(bubble("Did this one land?")).toBeVisible();
    hub.upstreamLost(PELICAN);
    await sendNow(page, "Send this when it's back");
    await expect(held).toBeVisible();
    await expect.poll(waitingSendState, { message: "the waiting send is persisted before the tab reloads" }).toBe("held");
    expect(sentTimes(hub, "Send this when it's back")).toBe(0);
  });
  await journey.stage("The tab reloads: both are still there, saying what they are", async () => {
    const attachesBeforeReload = hub.attaches.filter((session) => session === PELICAN).length;
    releaseAttach = hub.holdAttach(PELICAN);
    await page.reload();
    await chooseConversation(page);
    await hub.waitFor(() => hub.attaches.filter((session) => session === PELICAN).length > attachesBeforeReload);

    await expect(bubble("Send this when it's back")).not.toHaveAttribute("data-state", "delivered");

    await expect(bubble("Did this one land?")).toHaveAttribute("data-state", "unconfirmed");
    expect(sentTimes(hub, "Send this when it's back")).toBe(0);
  });
  await journey.stage("The session is back: the waiting one goes out once, the other is not resent", async () => {
    const next = hub.nextSend();
    hub.upstreamBack(PELICAN);
    releaseAttach!();
    await clock.advance(1_000);
    expect((await next).text).toBe("Send this when it's back");
    await expect(held).toHaveCount(0);
    hub.deliverLatest(PELICAN);
    await expect(bubble("Send this when it's back")).toHaveAttribute("data-state", "delivered");
    await clock.advance(30_000);
    expect(sentTimes(hub, "Send this when it's back")).toBe(1);
    expect(sentTimes(hub, "Did this one land?")).toBe(1);
    expect(await stored()).not.toContain("Send this when it's back");
    expect(await stored()).toContain("Did this one land?");
  });
  await journey.stage("The pairing is revoked: the kept message leaves the disk with it, and stays on screen", async () => {
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await clock.advance(1_000);
    await expect(connectionHeader(page)).toBeVisible();

    await clock.advance(15_000);
    expect(await stored()).not.toContain('"hub":"atlas"');
  });
});

test("HUB-J12 network switch: a reload while the machine is unreachable reopens the last conversation at once (cas-9846)", journeyPart, async ({ page, journey }) => {
  const { hub, clock, header, held } = await connected(page);
  const bubble = (text: string) => turns(page).filter({ hasText: text });
  await journey.stage("The whole machine drops and a message waits", async () => {
    await hub.down("atlas", { sockets: "close" });
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await sendNow(page, "Keep this through the reload");
    await expect(held).toHaveCount(1);
    expect(sentTimes(hub, "Keep this through the reload")).toBe(0);
  });
  await journey.stage("Reload while the whole machine is unreachable", async () => {
    await page.reload();
    await expect(conversationRow(page)).toBeVisible({ timeout: 1_000 });
    await expect.poll(async () => {
      await clock.advance(32);
      return bubble("Keep this through the reload").isVisible();
    }, { timeout: 1_000 }).toBe(true);
    await expect(held).toHaveCount(1, { timeout: 1_000 });
    await expect(bubble("Keep this through the reload")).toBeInViewport();
    const box = (await bubble("Keep this through the reload").boundingBox())!;
    const hit = await page.evaluate(([x, y]) => document.elementFromPoint(x, y)?.closest(".bub")?.textContent ?? "", [box.x + box.width / 2, box.y + box.height / 2]);
    expect(hit).toContain("Keep this through the reload");
    await expect(footerMeta(page)).toBeVisible();
    expect(sentTimes(hub, "Keep this through the reload")).toBe(0);
  });
  await journey.stage("The machine answers: the same conversation attaches and the message goes once", async () => {
    const next = hub.nextSend();
    await hub.up("atlas");
    await clock.advance(10_000);
    expect((await next).text).toBe("Keep this through the reload");
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await clock.advance(30_000);
    expect(sentTimes(hub, "Keep this through the reload")).toBe(1);
  });
});

test("HUB-J12 network switch: an outage past the catalog's freshness keeps the list, footer and conversation in agreement (cas-6c7a)", journeyPart, async ({ page, journey }) => {
  const atlas = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session })) };
  const studio = { ...STUDIO, sessions: STUDIO.sessions.map(session => ({ ...session })) };
  const { hub, clock, header } = await connected(page, true, [atlas, studio]);
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const row = list.getByRole("button", { name: /^cas-src on / });
  const studioRow = list.getByRole("button", { name: /^gabber-studio on / });
  const footer = footerMeta(page);
  const expectFooter = async (count: string) => {
    await expect(footer.getByTestId("hub-footer-sessions")).toHaveText(count);
    await expect(footer.getByTitle("Web client release and build")).toHaveText(/^Web \S/);
  };
  const empty = page.getByTestId("conversation-empty").filter({ visible: true });
  const offlineLine = (conversation: Locator) => conversation.locator('xpath=ancestor::*[contains(concat(" ", normalize-space(@class), " "), " project-card ")]').locator('[data-lane-state="offline"]');
  const expectOutage = async (conversation: Locator) => {
    await expect(offlineLine(conversation)).toBeVisible();
    await expect(conversation).toHaveClass(/machine-off/);
    await expect(conversation.getByTestId("conversation-preview")).toHaveCount(0);
  };
  const outages = [
    ["The machine stays down past its catalog's freshness: the network is gone for both machines, so every row and the whole count are last known", ["atlas", "studio"], { sockets: "close" }, "2 conversations, last known"],
    ["The machine stays down past its catalog's freshness: only Atlas, its hub answering 503 auth_store_unavailable, so only its conversation is last known", ["atlas"], { sockets: "close", http: "auth_store_unavailable" }, "2 conversations · 1 last known"],
  ] as const;
  for (const [stage, down, outage, count] of outages) {
    await journey.stage(stage, async () => {
      for (const id of down) await hub.down(id, outage);
      await expect(header).toHaveAttribute("data-phase", "backoff");
      for (let elapsed = 0; elapsed < 60_000; elapsed += 5_000) await clock.advance(5_000);
      await expect(header).toHaveAttribute("data-phase", "backoff");
      await expectOutage(row);
      await expect(row).not.toContainText(/retry|Reconnecting|message pending/i);
      if (down.length === 1) await expect(offlineLine(studioRow)).toHaveCount(0);
      else await expectOutage(studioRow);
      await expect(empty).toHaveCount(0);
      await expectFooter(count);
    });
    await journey.stage(down.length === 1
      ? "Atlas reconnects — the full conversation count is live again"
      : "Both machines reconnect — the full conversation count is live again", async () => {
      for (const id of down) await hub.up(id);
      await clock.advance(10_000);
      await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
      await expect(list.locator('[data-lane-state="offline"]')).toHaveCount(0);
      await expectFooter("2 conversations");
    });
  }
  const atlasSessions = [...atlas.sessions], studioSessions = [...studio.sessions];
  await journey.stage("Missing catalog entries are unknown and keep both running rows", async () => {
    atlas.sessions.length = 0;
    studio.sessions.length = 0;
    await clock.advance(30_000);
    await expect(row).toHaveCount(1);
    await expect(studioRow).toHaveCount(1);
    await expect(empty).toHaveCount(0);
  });
  await journey.stage("The machines positively confirm both daemons stopped: the list is empty", async () => {
    atlas.sessions = atlasSessions.map(session => ({ ...session, liveness: "stale_metadata" }));
    studio.sessions = studioSessions.map(session => ({ ...session, liveness: "stale_metadata" }));
    await clock.advance(5_000);
    await expect(row).toHaveCount(0);
    await expect(studioRow).toHaveCount(0);
    await expect(empty).toBeVisible();
    await expectFooter("0 conversations");
  });
});

test("HUB-J12 network switch: re-pairing by code says plainly that starting sessions must be allowed again (cas-0e14)", journeyPart, async ({ page, journey }) => {
  test.setTimeout(120_000);
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: [...SCOPES, "session-launch"] }, relay: { machine: "atlas", claimAfter: 1, authorizeAfter: 2 } });
  const releaseAttach = hub.holdAttach(PELICAN);
  const dialog = pairDialog(page);
  const header = connectionHeader(page);

  await journey.stage("A pairing that could start sessions is revoked", async () => {
    await journey.open();
    await chooseConversation(page);
    await expect.poll(() => hub.hasSocket(PELICAN)).toBe(true);
    await expect(opening(page)).toBeVisible();
    await expect(page.getByRole("button", { name: "New session", exact: true })).toBeVisible();
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await expect(header).toHaveAttribute("data-phase", "failed", { timeout: 30_000 });
  });

  await journey.stage("Re-pair says starting sessions won't come with a code, and how to keep it", async () => {
    const recovery = page.getByTestId("conversation-stage");
    await expect(recovery).toBeVisible();
    await recovery.getByRole("button", { name: "Re-pair Atlas · Linux", exact: true }).click();
    releaseAttach();
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole("status", { name: "Pairing status", exact: true })).toBeVisible();
    const command = "cas hub pair --origin " + new URL(page.url()).origin + " --scopes machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt,session:launch";
    await expect(dialog.getByRole("status", { name: "Pairing status", exact: true })).not.toContainText("cas hub pair");
    await expect(dialog.getByTestId("pair-repair-command")).toHaveText(command);
    const splitWords = () => dialog.getByTestId("pair-repair-command").evaluate((code) => {
      const chars: Array<{ char: string; top: number }> = [];
      const walker = document.createTreeWalker(code, NodeFilter.SHOW_TEXT);
      const range = document.createRange();
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        const text = node.textContent ?? "";
        for (let index = 0; index < text.length; index += 1) {
          range.setStart(node, index); range.setEnd(node, index + 1);
          chars.push({ char: text[index]!, top: Math.round(range.getClientRects()[0]?.top ?? 0) });
        }
      }
      return chars.flatMap((item, index) => index > 0 && item.top !== chars[index - 1]!.top && item.char !== " " && chars[index - 1]!.char !== " " ? [`${chars[index - 1]!.char}|${item.char}@${index}`] : []);
    });
    const sweep = async (phase: string, label?: string) => {
      for (const width of [360, 390, 420, 440, 450, 460, 470, 480, 500, 530, 560, 600, 640, 700, 768, 900, 1024, 1280, 1440]) {
        await page.setViewportSize({ width, height: 844 });
        if (label) await dialog.getByRole("button", { name: /^(?:Copy command|Copied)$/ }).evaluate((button, text) => { button.textContent = text; }, label);
        expect(await splitWords(), `no word split at ${width} px (${phase})`).toEqual([]);
      }
    };
    await sweep("before Copy");
    await page.setViewportSize({ width: 1280, height: 720 });
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    const copy = dialog.getByRole("button", { name: "Copy command", exact: true });
    await holdPageClock(page);
    await copy.click();
    await expect(dialog.getByRole("button", { name: "Copied", exact: true })).toBeVisible();
    await page.clock.runFor(50);
    await expect(dialog.getByRole("status", { name: "Copy status", exact: true })).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(command);
    await sweep("while Copy reads Copied", "Copied");
    await dialog.getByRole("button", { name: /^(?:Copy command|Copied)$/ }).evaluate((button) => { button.textContent = "Copy command"; });
    await page.clock.resume();
    await page.setViewportSize({ width: 1280, height: 720 });
    await expect(dialog.getByRole("button", { name: "Copy command", exact: true })).toBeVisible({ timeout: 5_000 });
    await dialog.getByRole("status", { name: "Copy status", exact: true }).evaluate((status) => {
      const seen: string[] = [];
      (window as unknown as { __copyAnnouncements: string[] }).__copyAnnouncements = seen;
      new MutationObserver(() => seen.push(status.textContent ?? "")).observe(status, { childList: true, characterData: true, subtree: true });
      const button = status.parentElement!.querySelector("button") as HTMLButtonElement;
      button.click();
      setTimeout(() => button.click(), 400);
    });
    const announcements = () => page.evaluate(() => (window as unknown as { __copyAnnouncements: string[] }).__copyAnnouncements);
    await expect.poll(async () => (await announcements()).filter((text) => text === "Command copied").length, { message: "both copies are spoken" }).toBe(2);
  });

  await journey.stage("Re-pair with a code anyway", async () => {
    hub.refuseProofs("atlas", 0);
    hub.setScopes("atlas", [...SCOPES]);
    await dialog.getByRole("button", { name: "Create pairing code" }).click();
    await expect(dialog.getByRole("heading", { name: "Machine authorized" })).toBeVisible({ timeout: 15_000 });
    await dialog.getByRole("textbox", { name: "Your name" }).fill("Daniel");
    await dialog.getByRole("button", { name: "Pair", exact: true }).click();
    await expect(dialog).toBeHidden();
    await expect(footerBadge(page)).toHaveText("Connected", { timeout: 30_000 });
    await expect(header).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
    await expect(conversationRow(page)).toHaveAttribute("aria-current", "true");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
  });

  await journey.stage("Told plainly that starting sessions needs allowing again, even after a reload (cas-093d)", async () => {
    await page.reload();
    await chooseConversation(page);
    await expect(header).toHaveAttribute("data-phase", "live", { timeout: 30_000 });
    const notice = attentionCard(page.getByTestId("attention-panel"), "atlas:launch_dropped").filter({ visible: true });
    await expect(notice).toBeVisible();
    await expect(page.getByTestId("attention-panel")).toBeVisible();
    const toggle = page.getByRole("button", { name: "New session", exact: true });
    await expect(toggle).toHaveAttribute("data-launch-grant", "true");
    await expect(toggle).toBeVisible();
    await toggle.click();
    const sheet = page.getByRole("dialog", { name: "New session" });
    await expect(sheet.getByTestId("launch-machine")).toHaveAttribute("data-state", "grant");
  });

  await journey.stage("Allowing it again settles the notice", async () => {
    const sheet = page.getByRole("dialog", { name: "New session" });
    await sheet.getByRole("button", { name: "Allow starting sessions on Atlas · Linux" }).click();
    await expect(sheet.getByTestId("launch-machine")).toHaveAttribute("data-state", "ok");
    await sheet.getByRole("button", { name: "Cancel", exact: true }).click();
    await expect(attentionCard(page, "atlas:launch_dropped")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "New session", exact: true })).toBeVisible();
    expect(await page.evaluate(() => localStorage.getItem("cas-commander-launch-dropped:v1"))).toBeNull();
  });
});

test("HUB-J12 network switch: three unconfirmed messages read as one notice (cas-b00c)", journeyPart, async ({ page, journey }) => {
  await journey.stage("Three unconfirmed messages read as one notice", async () => {
    const { hub, clock } = await connected(page);
    const log = page.getByRole("log");
    const row = conversationRow(page);
    const when = row.getByTestId("conversation-when");
    const whenBefore = (await when.count()) ? await when.textContent() : null;
    for (const text of ["Is the gate green?", "Did the Mac tests start?", "Ship it if both are green"]) {
      const next = hub.nextSend();
      await sendNow(page, text);
      expect((await next).text).toBe(text);
    }
    await clock.advance(15_000);
    const notice = log.getByTestId("conversation-unconfirmed");
    await expect(notice).toHaveCount(1);
    await expect(notice).toContainText(new RegExp("(?=[\\s\\S]*cas\\-src)(?=[\\s\\S]*3)"));
    await expect(log.getByRole("button", { name: "Retry sending" })).toHaveCount(0);
    await expect(log.getByRole("button", { name: /^Dismiss/ })).toHaveCount(0);
    await expect(row).toHaveAccessibleName(/Ship it if both are green/);
    if (whenBefore === null) await expect(when).toHaveCount(0); else await expect(when).toHaveText(whenBefore);
    const review = log.getByRole("button", { name: "Review 3 messages not confirmed", exact: true });
    await review.click();
    await expect(log.getByRole("button", { name: "Retry sending" })).toHaveCount(3);
    await expect(log.getByRole("button", { name: "Retry sending" }).first()).toBeFocused();
    await expect(log.getByRole("button", { name: "Dismiss this notice", exact: true })).toHaveCount(3);
    await log.getByRole("button", { name: "Show less", exact: true }).click();
    await expect(review).toBeFocused();
    expect(hub.sends).toHaveLength(3);
    await review.click();
    await expect(log.getByRole("button", { name: "Retry sending" })).toHaveCount(3);
    const delivered = hub.nextSend();
    await sendNow(page, "Status, please");
    expect((await delivered).text).toBe("Status, please");
    hub.deliverLatest(PELICAN);
    for (const text of ["Gate still red?", "Hold the train"]) {
      const next = hub.nextSend();
      await sendNow(page, text);
      expect((await next).text).toBe(text);
    }
    await clock.advance(15_000);
    await expect(log.getByRole("button", { name: "Review 2 messages not confirmed", exact: true })).toHaveAttribute("aria-expanded", "false");
    await expect(log.getByRole("button", { name: "Retry sending" }), "only the first run's three are open").toHaveCount(3);
    for (let index = 0; index < 3; index += 1) await log.getByRole("button", { name: "Dismiss this notice", exact: true }).first().click();
    const chip = page.getByRole("button", { name: "Show 3 dismissed messages, not confirmed", exact: true });
    await expect(chip).toHaveAttribute("data-tone", "caution");
    await expect(chip).toBeVisible();
    await expect(chip).toContainText("3 dismissed");
    await expect(notice.getByTestId("conversation-unconfirmed-count")).toContainText("2");
    const counts = await page.evaluate(() => {
      const said = [document.body.innerText, ...[...document.querySelectorAll("[aria-label]")].map((node) => node.getAttribute("aria-label") ?? "")].join("\n");
      return [...said.matchAll(/(\d+) (?:messages?|dismissed)[^\n]*?not (?:sent or not )?confirmed/g)].map((match) => `${match[0].includes("dismissed") ? "dismissed" : "thread"}:${match[1]}`);
    });
    expect([...new Set(counts.filter((said) => said.startsWith("thread:")))], "every count of the thread's not-confirmed messages agrees").toEqual(["thread:2"]);
    expect([...new Set(counts.filter((said) => said.startsWith("dismissed:")))], "every count of the dismissed ones agrees").toEqual(["dismissed:3"]);
  });
});

test("HUB-J12 network switch: an oversized stored waiting message is not sent after a reload (cas-8f19)", journeyPart, async ({ page, journey }) => {
  await journey.stage("An oversized stored waiting message is dropped on reload and never sent", async () => {
    const { hub, clock, header, held } = await connected(page);
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    const now = clock.now();
    await page.evaluate(([key, target, now]) => {
      localStorage.setItem("cas-commander-conversation:sends:v1", JSON.stringify({ [key]: { value: [{ id: "planted", target, text: "x".repeat(2_000_000), state: "held", at: now, heldAt: now }], updatedAt: now } }));
    }, [`atlas:${PELICAN}`, PELICAN, now] as const);
    await page.reload();
    await chooseConversation(page);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(held).toHaveCount(0);
    await clock.advance(15_000);
    expect(hub.sends, "nothing was sent on the operator's behalf").toHaveLength(0);
    expect(errors).toEqual([]);
  });
});

test("HUB-J12 network switch: kept messages show before the session attaches after a reload (cas-fc2c)", journeyPart, async ({ page, journey }) => {
  await journey.stage("Kept messages show before attach, then send once without moving the reader", async () => {
    const { hub, clock, held } = await connected(page);
    const refusalCount = hub.upstreamRefusals.length;
    const releaseAttach = hub.holdAttach(PELICAN);
    hub.upstreamLost(PELICAN);
    await sendNow(page, "Kept while the session is away");
    await expect(held).toBeVisible();
    const persistedState = async () => (await journalRows(page, "sends")).find((row) => row.send?.text === "Kept while the session is away")?.send?.state;
    const sendId = (await journalRows(page, "sends")).find((row) => row.send?.text === "Kept while the session is away")?.send?.id;
    expect(sendId).toBeTruthy();
    await hub.waitFor(() => hub.upstreamRefusals.slice(refusalCount).includes(sendId!));
    await expect.poll(persistedState, { message: "the waiting message's refusal is committed before this tab reloads" }).toBe("held");
    const attachesBeforeReload = hub.attaches.filter((session) => session === PELICAN).length;
    await page.reload();
    await chooseConversation(page);
    await hub.waitFor(() => hub.attaches.filter((session) => session === PELICAN).length > attachesBeforeReload);
    await expect(page.getByTestId("conversation-thread-slot")).toHaveCount(0);
    await expect.poll(persistedState, { message: "the saved waiting message remains held while Welcome is withheld" }).toBe("held");

    await expect(turns(page).filter({ hasText: "Kept while the session is away" })).not.toHaveAttribute("data-state", "delivered");
    expect(sentTimes(hub, "Kept while the session is away")).toBe(0);
    await page.getByTestId("conversation-thread").focus();
    hub.upstreamBack(PELICAN);
    const next = hub.nextSend();
    releaseAttach();
    await clock.advance(1_000);
    expect((await next).text).toBe("Kept while the session is away");
    await expect(held).toHaveCount(0);
    await expect.poll(async () => {
      await clock.advance(32);
      return page.getByTestId("conversation-thread").evaluate(node => node === document.activeElement);
    }).toBe(true);
    await expect(page.getByRole("log")).toHaveCount(1);
    await expect(turns(page).filter({ hasText: "Kept while the session is away" })).toHaveCount(1);
    await clock.advance(15_000);
    expect(sentTimes(hub, "Kept while the session is away")).toBe(1);
  });
});


test("HUB-J12 explain a machine connection that cannot retry (cas-99d7)", journeyPart, async ({ page, journey }) => {
  await journey.stage("The stopped connection explains what to do", async () => {
    const { hub, clock, header } = await connected(page);
    await page.evaluate(() => { Object.defineProperty(AbortSignal, "timeout", { value: undefined, configurable: true }); });
    await hub.down("atlas", { sockets: "close" });
    await clock.advance(2_000);
    const banner = outageWords(page);
    const recovery = "This browser is missing a feature Cassy Cloud needs. Update to Chrome 103, Edge 103, Firefox 100, or Safari 16 or newer. Then reload this page.";
    await expect(banner).toContainText(String(recovery));
    await expect(header).toBeVisible();
    await expect(header).toHaveAttribute("data-phase", "failed");
    await expect(attentionCard(page, "atlas:hub_disconnected")).toHaveCount(1);
    await expect(footerBadge(page)).toBeVisible();
    for (const name of ["Interrupt the cas-src supervisor", "Raw output"]) {
      const action = page.getByRole("button", { name, exact: true });
      await expect(action).toHaveAttribute("aria-disabled", "true");
      await expect(action).toHaveAccessibleDescription(/\S/);
    }
    await expect(banner).toMatchAriaSnapshot(`- text: This browser can't connect to Atlas · Linux. ${recovery}`);
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await page.getByRole("dialog", { name: "Commands" }).getByRole("menuitem", { name: /^Paired machines/ }).click();
    await expect(page.getByRole("dialog", { name: "Paired machines" }).getByTestId("paired-machine-state")).toContainText(String(recovery));
  });
});


test("HUB-J12 peer clean exit and retained replay preserve healthy legacy attaches (cas-49cc)", journeyPart, async ({ page, journey }) => {
  await journey.stage("Two healthy machines survive another session's clean exit and its replay", async () => {
    const peer = "removed-peer";
    const atlas = { ...ATLAS, sessions: [...ATLAS.sessions, { ...ATLAS.sessions[0]!, name: peer, supervisor: peer, project_dir: "/projects/peer" }] };
    const { hub, clock, header } = await connected(page, false, [atlas, STUDIO]);
    const nav = page.getByRole("navigation", { name: "Choose a supervisor" });
    await nav.getByRole("button", { name: /^peer on / }).click();
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await nav.getByRole("button", { name: /^gabber-studio on / }).click();
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await chooseConversation(page);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    const before = [hub.legacySocketOpens.get(PELICAN), hub.legacySocketOpens.get(OTTER)];
    await clock.advance(1);
    const replayStarted = clock.now();
    const catalogsBeforeReplay = hub.catalogFetchCount("atlas");
    const controlReads: string[] = [];
    page.on("request", request => {
      const path = new URL(request.url()).pathname;
      if (path === `/v1/sessions/${PELICAN}/status` || path === `/v1/sessions/${PELICAN}/lease`) controlReads.push(path);
    });
    atlas.sessions = [...ATLAS.sessions];
    hub.hold(peer);
    hub.drop(peer);
    const base = { revision: 0, session: peer, pane_id: null, at: new Date(clock.now()).toISOString() };
    const prior = Array.from({ length: 1021 }, (_, index) => ({ ...base, kind: "pane_added", sequence: 4180 + index, pane_id: `worker-${index}` }));
    const tail = [
      { ...base, kind: "pane_exited", sequence: 5201, pane_id: "worker-0", payload: { exit_code: 0 } },
      { ...base, kind: "daemon_disconnected", sequence: 5202, diagnostic: { cause: { kind: "clean_exit", code: 0 }, next_action: "Inspect the factory daemon log and session metadata; do not infer a cause from a closed socket alone." } },
      { ...base, kind: "session_removed", sequence: 5203 },
    ];
    const metadata = { kind: "stream_metadata", epoch: "peer-reset", oldest_sequence: 4180, latest_sequence: 5200, retained: prior.length };
    const complete = { kind: "replay_complete" };
    await hub.sendMachineEvents("atlas", [metadata, ...prior, complete, ...tail]);
    await hub.waitFor(() => hub.catalogFetchCount("atlas") > catalogsBeforeReplay);
    await clock.advance(1);
    expect(controlReads.length, "peer replay must not reload the open session's controls").toBe(0);
    for (let step = 0; step < 12; step++) {
      await clock.advance(1_000);
      await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
      expect([hub.legacySocketOpens.get(PELICAN), hub.legacySocketOpens.get(OTTER)]).toEqual(before);
    }
    const maxHeartbeatPairs = Math.ceil((clock.now() - replayStarted) / 5_000);
    const statusReads = controlReads.filter(path => path.endsWith("/status")).length;
    const leaseReads = controlReads.filter(path => path.endsWith("/lease")).length;
    expect(statusReads).toBeGreaterThan(0);
    expect(statusReads).toBeLessThanOrEqual(maxHeartbeatPairs);
    expect(leaseReads).toBe(0);
    controlReads.length = 0;
    await hub.emitMachineEvent("atlas", "pane_added", PELICAN, "worker");
    await clock.advance(1);
    expect(controlReads.sort()).toEqual([`/v1/sessions/${PELICAN}/lease`, `/v1/sessions/${PELICAN}/status`]);
    hub.send(PELICAN, { Output: { pane_id: "supervisor", data: [] } });
    hub.send(OTTER, { Output: { pane_id: "supervisor", data: [] } });
    await clock.advance(1);
    await page.evaluate(() => window.dispatchEvent(new Event("online")));
    await clock.advance(1_000);
    expect([hub.legacySocketOpens.get(PELICAN), hub.legacySocketOpens.get(OTTER)]).toEqual(before);
    for (let second = 0; second < 30; second++) {
      hub.send(PELICAN, { Output: { pane_id: "supervisor", data: [] } });
      hub.send(OTTER, { Output: { pane_id: "supervisor", data: [] } });
      await page.evaluate(() => {
        const wire = window as unknown as { __journeyResetEvents: (host: string) => void };
        wire.__journeyResetEvents("atlas.test");
        wire.__journeyResetEvents("studio.test");
      });
      await clock.advance(1_000);
      await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
      expect([hub.legacySocketOpens.get(PELICAN), hub.legacySocketOpens.get(OTTER)]).toEqual(before);
    }
    const streams = await page.evaluate(() => (window as unknown as {
      __journeyEventStreamOpens: Record<string, number>;
    }).__journeyEventStreamOpens);
    expect(streams["atlas.test"]).toBeLessThanOrEqual(6);
    expect(streams["studio.test"]).toBeLessThanOrEqual(6);
    await expect(footerBadge(page)).toBeVisible();
    await expect(page.getByRole("button", { name: "2 paired machines Connected", exact: true })).toBeVisible();
    await expect(staleNotice(page)).toHaveCount(0);
    console.info("cas-49cc native flap proof", { seconds: 30, streams,
      healthyAttaches: [hub.legacySocketOpens.get(PELICAN), hub.legacySocketOpens.get(OTTER)] });
    await nav.getByRole("button", { name: /^gabber-studio on / }).click();
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
  });
});
