import { activate, showConversationList, openConversation } from "./responsive-goals";
import { test, expect } from "./journey";
import { journeyStamp } from "./clock";
import { ATLAS, STUDIO, PELICAN } from "./world";
import type { Page } from "@playwright/test";

const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
const conversationRow = (page: Page) => conversationList(page).getByRole("button", { name: /^cas-src on / });
const connectionChip = (page: Page) => page.getByRole("status", { name: "Connection", exact: true, includeHidden: true });
const messageStatus = (page: Page) => page.getByTestId("message-status");
const conversationLog = (page: Page) => page.getByRole("log");
const heldNotice = (page: Page) => conversationLog(page).getByTestId("conversation-held");
const turn = (page: Page, text: string) => conversationLog(page).getByTestId("conversation-turn").filter({ hasText: text });
const workingLine = (page: Page) => conversationLog(page).getByTestId("working");
const attentionCount = (page: Page) => page.getByTestId("conversation-attention-count");

const RETRY_CONTRACT_MS = 10_000;
const RECOVERY_TIMEOUT_MS = RETRY_CONTRACT_MS + 20_000;

test("HUB-J11 the connection drops mid-conversation and recovers", async ({ page, journey }) => {
  test.setTimeout(150_000);
  const originalViewport = page.viewportSize()!;
  const hub = await journey.hub({ machines: [ATLAS, STUDIO], paired: ["atlas", "studio"] });
  const composer = page.getByRole("textbox", { name: "Your message" });

  await journey.stage("Open the conversation", async () => {
    await journey.open();
    await openConversation(page, "cas-src");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
  });

  const header = connectionChip(page);
  const row = conversationRow(page);
  const pairingDot = page.getByTestId("pairing-dot");
  const banner = page.getByTestId("terminal-disconnected-banner");
  const SAID = ["Are you there?", "Are we back?", "Back. Nothing was lost."];
  const turnOrder = () => page.getByRole("log").evaluate((log, said) => {
    const text = log.textContent ?? "";
    return said.map((line) => ({ line, at: text.indexOf(line) })).filter(({ at }) => at >= 0).sort((a, b) => a.at - b.at).map(({ line }) => line);
  }, SAID);
  const threadOrder = () => conversationLog(page).evaluate((log) => [...log.children].filter((node) => node.matches(".day, .session-divider, [role=group]")).map((node) => node.getAttribute("role") === "group" ? node.getAttribute("aria-label") ?? "" : node.textContent ?? ""));
  let beforeOutage: string[] = [];
  const listen = () => page.evaluate(() => {
    const w = window as unknown as { __said: Array<{ words: string; source: "banner" | "other" }>; __listening?: boolean };
    w.__said = [];
    if (w.__listening) return;
    w.__listening = true;
    const last = new WeakMap<Element, string>();
    const region = (node: Node): HTMLElement | null => {
      for (let element = node instanceof Element ? node : node.parentElement; element; element = element.parentElement) {
        const live = element.getAttribute("aria-live");
        if (live === "off") return null;
        if (live || ["status", "alert", "log"].includes(element.getAttribute("role") ?? "")) return element as HTMLElement;
      }
      return null;
    };
    new MutationObserver((records) => {
      for (const record of records) {
        const speaker = region(record.target);
        if (!speaker || !speaker.isConnected || !speaker.checkVisibility()) continue;
        const words = speaker.innerText.trim();
        if (!words || last.get(speaker) === words) continue;
        last.set(speaker, words);
        w.__said.push({ words, source: speaker.closest(".terminal-disconnected-banner") ? "banner" : "other" });
      }
    }).observe(document.body, { subtree: true, childList: true, characterData: true });
  });
  const heard = () => page.evaluate(() => (window as unknown as { __said: Array<{ words: string; source: "banner" | "other" }> }).__said);

  await journey.stage("The network drops", async () => {
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await listen();
    hub.hold(PELICAN);
    hub.drop(PELICAN);
    const together = await page.waitForFunction(() => {
      const text = (selector: string) => document.querySelector<HTMLElement>(selector)?.innerText ?? "";
      const seen = {
        banner: text(".terminal-disconnected-banner .banner-text"),
        header: document.querySelector<HTMLElement>("#conversation-connection")?.dataset.phase ?? "",
        row: text('#conversation-list [data-thread-key="atlas:patient-pelican-9"]'),
        footer: text("#hub-footer-badges"),
      };
      return seen.banner && /^(?:backoff|resolving|dialing|auth|attaching|failed)$/.test(seen.header) ? seen : false;
    });
    const seen = await together.jsonValue() as Record<string, string>;
    expect(seen.banner).toContain("Atlas · Linux");
    expect(seen.header).toMatch(/^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await expect(row.getByTestId("conversation-preview")).toBeVisible();
    await expect(row.getByTestId("conversation-preview")).toHaveClass(/\binterrupted\b/);
    await page.clock.runFor(1_500);
    expect((await heard()).filter(entry => entry.source === "banner").map(entry => entry.words), "the outage is announced once").toEqual([expect.stringContaining("Atlas · Linux")]);
    await expect(header).toHaveAttribute("aria-live", "off");
    await expect(banner.getByRole("status")).toContainText("Atlas · Linux");
    await expect(banner.getByRole("button", { name: "Connection details" })).toBeVisible();
    expect(seen.footer).toContain("Atlas");
    await expect(pairingDot).toHaveClass("pairing-dot partial");
    const readingOpacity = await page.getByTestId("conversation-thread").evaluate((element) => {
      let product = 1;
      for (let node: Element | null = element; node; node = node.parentElement) {
        product *= Number(getComputedStyle(node).opacity);
      }
      return product;
    });
    expect(readingOpacity, "the conversation reading view is not faded during an outage").toBe(1);
    await composer.fill("Are you there?");
    await activate(page, page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }));
    await expect(messageStatus(page)).toBeVisible();
    await expect(composer).toHaveValue("");
    await expect(heldNotice(page)).toHaveCount(1);
    expect(hub.sends.filter((m) => m.text === "Are you there?")).toHaveLength(0);
    await expect(workingLine(page)).toHaveCount(0);
    const rail = page.getByTestId("attention-panel");
    await expect(rail).toBeAttached();
    await expect(rail.getByRole("button", { name: "Open conversation" })).toHaveCount(0);
    const railCounts = await rail.evaluate((element) => {
      const summary = element.querySelector<HTMLElement>(".attention-panel-summary");
      const stated = summary && !summary.hidden ? Number.parseInt(summary.textContent ?? "0", 10) : 0;
      const grouped = [...element.querySelectorAll(".attention-group-count")].reduce((total, count) => total + Number(count.textContent), 0);
      return { stated, grouped };
    });
    expect(railCounts.grouped, "the rail's group counts add up to its summary").toBe(railCounts.stated);
  });

  await journey.stage("It reconnects on its own", async () => {
    hub.release(PELICAN);
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: RECOVERY_TIMEOUT_MS }).toBe(true);
    await expect(banner).toBeHidden({ timeout: 15_000 });
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect(header).toHaveAttribute("aria-live", "polite");
    await showConversationList(page);
    await expect(row).not.toContainText("Reconnecting");
    await openConversation(page, "cas-src");
    await expect(pairingDot).toHaveClass("pairing-dot connected");
    await expect.poll(() => hub.sends.filter((m) => m.text === "Are you there?").length, { timeout: 10_000 }).toBe(1);
    await expect(messageStatus(page)).toBeHidden();
    await expect(heldNotice(page)).toHaveCount(0);
    await expect(workingLine(page)).toHaveCount(0);
    hub.deliverLatest(PELICAN);
    await expect(turn(page, "Are you there?")).toHaveAttribute("data-state", "delivered");
    await expect(turn(page, "Are you there?").getByTestId("conversation-delivered")).toBeVisible();
    await expect(workingLine(page)).toHaveCount(0);
    await page.clock.runFor(1_000);
    await page.evaluate(() => 0);
    expect(hub.sends.filter((m) => m.text === "Are you there?"), "sent once, not again").toHaveLength(1);
  });

  await journey.stage("Sending works again", async () => {
    await composer.fill("Are we back?");
    const sent = hub.nextSend();
    await activate(page, page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }));
    expect((await sent).text).toBe("Are we back?");
    hub.answerLatest(PELICAN, "Back. Nothing was lost.");
    await expect(page.getByRole("log").getByText("Back. Nothing was lost.")).toBeVisible();
    beforeOutage = await threadOrder();
    expect(beforeOutage.filter((line) => line.startsWith("session ")), "no session line in the session's own thread").toEqual([]);
    const today = beforeOutage.indexOf("Today");
    expect(today, "the day line is painted").toBeGreaterThanOrEqual(0);
    expect(today, "the day line comes before the first message").toBeLessThan(beforeOutage.findIndex((line) => line.startsWith("You, ")));
    expect(await turnOrder(), "turns in the order they were said").toEqual(SAID);
  });

  await journey.stage("On a phone, the banner stays readable through an outage", async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor" })).toBeVisible();
    await page.evaluate(() => {
      const w = window as unknown as { __covered: string[] };
      w.__covered = [];
      const tick = () => {
        const banner = document.querySelector<HTMLElement>(".terminal-disconnected-banner");
        const toast = document.querySelector<HTMLElement>("#toast.visible");
        if (banner && toast) {
          const b = banner.getBoundingClientRect(), t = toast.getBoundingClientRect();
          if (t.left < b.right && t.right > b.left && t.top < b.bottom && t.bottom > b.top) w.__covered.push(toast.innerText);
        }
        if (w.__covered !== undefined) requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
    });
    hub.hold(PELICAN);
    hub.drop(PELICAN);
    await expect(banner.getByRole("status")).toContainText("Atlas · Linux");
    await page.setViewportSize({ width: 390, height: 760 });
    await page.setViewportSize({ width: 390, height: 844 });
    for (const scheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: scheme });
      await page.clock.runFor(1_600);
      const onTop = await banner.evaluate((el) => { const r = el.getBoundingClientRect(); const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return !!hit && (hit === el || el.contains(hit)); });
      expect(onTop, `banner unobscured (${scheme})`).toBe(true);
    }
    expect(await page.evaluate(() => (window as unknown as { __covered: string[] }).__covered), "a toast covered the banner").toEqual([]);
    hub.release(PELICAN);
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: RECOVERY_TIMEOUT_MS }).toBe(true);
    await expect(banner).toBeHidden({ timeout: 15_000 });
    await page.emulateMedia({ colorScheme: null });
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: RECOVERY_TIMEOUT_MS }).toBe(true);
    await expect.poll(threadOrder, { message: "thread order after the reconnect" }).toEqual(beforeOutage);
    await expect.poll(turnOrder, { message: "turns in the order they were said, after the reconnect" }).toEqual(SAID);
  });

  await journey.stage("During an outage, Interrupt and Raw output say why they wait", async () => {
    await page.setViewportSize(originalViewport);
    const interrupt = page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true });
    const raw = page.getByRole("button", { name: "Raw output", exact: true });
    const rail = () => page.evaluate(() => { const node = document.querySelector("#attention-panel .attention-empty"); return { empty: Boolean(node), outage: node?.classList.contains("outage") ?? false }; });
    for (const action of [interrupt, raw]) await expect(action).not.toHaveAttribute("aria-disabled", "true");
    await expect.poll(rail).toEqual({ empty: true, outage: false });
    await listen();
    hub.hold(PELICAN);
    hub.drop(PELICAN);

    await expect(banner.getByRole("button", { name: "Connection details", exact: true })).toBeVisible();
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    await expect.poll(rail).toEqual({ empty: true, outage: true });
    await expect(interrupt).toHaveAccessibleDescription(/Atlas · Linux/);
    const outage = await interrupt.evaluate(node => node.ownerDocument.getElementById(node.getAttribute("aria-describedby") ?? "")?.textContent?.trim() ?? "");
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: width === 390 ? 844 : 720 });
      for (const action of [interrupt, raw]) {
        await expect(action, `on screen at ${width}`).toBeVisible();
        await expect(action).toHaveAttribute("aria-disabled", "true");
        await expect(action).toHaveAccessibleDescription(outage);
      }
    }
    await page.clock.runFor(1_000);
    expect((await heard()).filter(entry => entry.source === "banner").map(entry => entry.words), "the outage is announced once").toEqual([expect.stringContaining("Atlas · Linux")]);
    const interruptsBefore = hub.frames.filter((frame) => frame.kind === "InterruptPane").length;
    await interrupt.dispatchEvent("click");
    await expect(page.getByRole("status", { name: "Notice" })).toHaveText(outage);
    await raw.dispatchEvent("click");
    await expect(page.getByRole("dialog", { name: "Raw output" })).toBeHidden();
    expect(hub.frames.filter((frame) => frame.kind === "InterruptPane"), "no interrupt during the outage").toHaveLength(interruptsBefore);
    await expect(page.getByRole("log").getByText("Back. Nothing was lost.")).toBeVisible();
    await page.setViewportSize(originalViewport);
    hub.release(PELICAN);
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: RECOVERY_TIMEOUT_MS }).toBe(true);
    await expect(banner).toBeHidden({ timeout: 15_000 });
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    await expect.poll(rail, { timeout: 15_000 }).toEqual({ empty: true, outage: false });
    for (const action of [interrupt, raw]) {
      await expect(action).not.toHaveAttribute("aria-disabled", "true");
      await expect(action).toHaveAccessibleDescription("");
    }
    await expect(page.getByText(outage)).toHaveCount(0);
  });
  await journey.stage("A replacement Live session retires its outage attention and keeps history", async () => {
    hub.hold(PELICAN);
    hub.drop(PELICAN);
    await expect(header).toHaveAttribute("data-phase", /^(?:backoff|resolving|dialing|auth|attaching|failed)$/);
    const base = { revision: 0, session: PELICAN, pane_id: null, at: journeyStamp() };
    const diagnostic = { cause: { kind: "transport_lost" }, next_action: "Inspect the factory daemon log and session metadata." };
    const events = [
      { ...base, kind: "daemon_disconnected", sequence: 1, diagnostic },
      { ...base, kind: "session_removed", sequence: 2 },
      { ...base, kind: "daemon_error", sequence: 3, payload: { message: "Keep this diagnostic" }, enrichment_pending: true },
      { ...base, kind: "daemon_disconnected", sequence: 4, session: "another-session", diagnostic },
    ];
    const stored = () => page.evaluate(async () => {
      const db = await new Promise<IDBDatabase>((resolve, reject) => {
        const request = indexedDB.open("cas-commander-v1", 2);
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      const rows = await new Promise<{ id: string; acknowledgedAt?: string }[]>((resolve, reject) => {
        const request = db.transaction("attention").objectStore("attention").getAll();
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      db.close();
      return rows.filter(row => row.id.startsWith("atlas:event:")).sort((a, b) => a.id.localeCompare(b.id))
        .map(row => ({ id: row.id, resolved: !!row.acknowledgedAt }));
    });
    await hub.sendMachineEvents("atlas", events);
    await expect.poll(stored).toEqual(events.map(event => ({ id: `atlas:event:${event.sequence}`, resolved: false })));
    hub.release(PELICAN);
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: RECOVERY_TIMEOUT_MS }).toBe(true);
    await expect(header).toHaveAttribute("data-phase", "live"); await expect(header).toHaveAttribute("data-degraded", "false");
    const recovered = events.map(event => ({ id: `atlas:event:${event.sequence}`, resolved: event.sequence <= 2 }));
    await expect.poll(stored, { message: "Live resolves only its outage notices, retaining all four rows" }).toEqual(recovered);

    await expect(attentionCount(page)).toHaveText("1");
    await hub.sendMachineEvents("atlas", events.slice(0, 2));
    await expect.poll(stored).toEqual(recovered);
    await expect(attentionCount(page)).toHaveText("1");
  });
});
