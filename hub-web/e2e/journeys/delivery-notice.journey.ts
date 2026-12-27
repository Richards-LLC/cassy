import { openConversationActions, test, expect, expectWholeFocusRing, RECEIPTS, settle, journeyPart } from "./journey";
import { join } from "node:path";
import { journeyDay, journeyStamp } from "./clock";
import type { Machine } from "./hub-double";
import { expectDetailsCopyRow } from "../details-copy-row";
import type { Page } from "@playwright/test";

// cas-e829: the operator's 2026-10-01 Accounting screenshot. The live session
// has a blocker from yesterday, a later message from the operator that does
// not answer it, and a relay-watchdog notice that the supervisor never saw an
// update. The notice is plumbing: it belongs in attention, not the thread.
const SESSION = "Accounting-rapid-gazelle-52";
const SUPERVISOR = "happy-cheetah-1";
const SUBJECT = 3196290;
const ATLAS: Machine = {
  id: "atlas",
  label: "Atlas · Linux",
  sessions: [{ name: SESSION, supervisor: SUPERVISOR, project_dir: "/projects/Accounting", workers: [], liveness: "live" }],
};
const NOTICE_SUMMARY = "Supervisor hasn't seen: worker died: daring-robin-43 (9m)";
const NOTICE_HEADLINE = "The supervisor missed an update: a worker stopped";
const NOTICE_TEXT = "The supervisor (happy-cheetah-1, Codex) was told 9 minutes ago that worker died: daring-robin-43, and the message never reached it.";
// A row is named "<project> on <machine>, …"; End session and Cassy controls are not.
const accountingRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^Accounting\S* on Atlas/ });
// includeHidden: the panel's cards are counted whether or not the phone sheet shows them, as the CSS did.
const noticeCards = (page: Page) => page.getByTestId("attention-panel").getByRole("article", { includeHidden: true }).filter({ hasText: NOTICE_HEADLINE });
// The header's Attention badge is named "Attention: N items for this session"; it may sit in the closed More menu.
const attentionBadge = (page: Page) => page.locator("#conversation-attention");
const moreActions = (page: Page) => page.getByRole("button", { name: /^More conversation actions/ });
const conversationHeading = (page: Page) => page.getByTestId("conversation-heading");
// The rail changes role (complementary, or the phone's dialog), so its state is read through its test id.
const contextRail = (page: Page) => page.getByTestId("conversation-context");
const turnTimes = (page: Page) => page.getByRole("log").getByRole("time", { includeHidden: true });
const notice = (id: number, at: string, resolved = false) => ({
  notification_id: id, reply_to: null, message: NOTICE_TEXT, summary: NOTICE_SUMMARY, device_id: "*", kind: "blocker", attachments: [], session: SESSION, at,
  notice: { source: "relay-watchdog", subject: SUBJECT, resolved },
});

test("HUB-J15 see a delivery problem as attention, not conversation", async ({ page, journey }) => {
  // Ten stages, two of them waiting out a catalog heartbeat: give it the same
  // headroom HUB-J3 has under a loaded factory host.
  test.setTimeout(120_000);
  const hub = await journey.hub({
    machines: [ATLAS],
    paired: ["atlas"],
    history: {
      [SESSION]: [{ has_earlier: false,
        messages: [{ notification_id: 3196200, target: SUPERVISOR, text: "Did the bank feed reconcile?\nPlease check the ledger.", state: "acknowledged", stamped: true, device_id: "journey-device", session: "Accounting-wise-lion-31", at: journeyDay(1, 16, 50) }, { notification_id: 902, target: SUPERVISOR, text: "Looking at the ledger import now.", state: "acknowledged", stamped: true, device_id: "journey-device", operator_label: "Pixel 10", session: SESSION, at: journeyStamp(-60 * 60_000) }],
        replies: [
          { notification_id: 900, reply_to: null, message: "The ledger import is red: 3 rows failed validation.", summary: "", device_id: "journey-device", kind: "blocker", attachments: [], session: SESSION, at: journeyDay(1, 17, 20) },
          notice(901, journeyDay(1, 17, 49)),
        ] }],
    },
  });
  const log = page.getByRole("log");
  const attentionItems = noticeCards(page);

  await journey.stage("Open the session: only its conversation", async () => {
    await journey.open();
    await accountingRow(page).click();
    await expect(log).toContainText("The ledger import is red");
    await expect(log).toContainText("Looking at the ledger import now.");
    await expect(log).not.toContainText("never reached it");
    // Yesterday's turn shows its date, not a bare clock time.
    // The thread's first turn time: order is the contract.
    await expect(turnTimes(page).first()).toContainText("Sep 29, 5:20 PM");
  });

  await journey.stage("A blocker I never answered does not say I replied", async () => {
    const blocker = log.getByTestId("conversation-turn").filter({ hasText: "The ledger import is red" });
    const handled = blocker.getByTestId(/^blk-(handled|later)$/);
    await expect(handled).toBeVisible();

    await expect(handled.getByRole("img", { includeHidden: true })).toHaveCount(0);
  });

  await journey.stage("The delivery problem is one attention item", async () => {
    await expect(attentionItems).toHaveCount(1);
    const receiptIds = () => hub.frames.filter(frame => frame.kind === "OperatorNoticePersisted")
      .map(frame => (frame.body as { notification_id: number }).notification_id);
    await expect.poll(receiptIds, { message: "attention commit sends its own persistence receipt" }).toEqual([901]);
    expect(hub.persistedReplies.some(reply => reply.notification_id === 901)).toBe(false);
    // The watchdog raises it again (a repeat and a live replay): still one.
    const repeat = hub.supervisorSays(SESSION, NOTICE_TEXT, { kind: "blocker", summary: NOTICE_SUMMARY, device_id: "*", notice: { source: "relay-watchdog", subject: SUBJECT, resolved: false } });
    // The page has handled the repeat before it is counted, rather than after
    // a fixed pause a loaded host can outrun (cas-c4b2).
    await hub.received(repeat);
    await expect.poll(receiptIds).toEqual([901, repeat]);
    await settle(page);
    await expect(attentionItems).toHaveCount(1);
    await expect(log).not.toContainText("never reached it");
    // cas-5c22: the item carries the notice's own time, not when this page heard of it.
    await expect(attentionItems.getByRole("time")).toContainText(new RegExp("(?=[\\s\\S]*29)(?=[\\s\\S]*5)(?=[\\s\\S]*49)"));
    await expect(attentionItems.getByTestId("attention-title")).toHaveText(NOTICE_HEADLINE);
    await expect(attentionItems.getByTestId("attention-detail")).toContainText("daring-robin-43");
    await expect(page.getByTestId("attention-group-label")).toContainText("happy-cheetah-1");
    await expect(page.getByRole("button", { name: "Dismiss group", exact: true, includeHidden: true })).toHaveCount(0);
  });

  const desktop = page.viewportSize()!;
  await journey.stage("On a phone, the delivery problem is one tap from the conversation", async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    const badge = attentionBadge(page);
    await openConversationActions(page);
    await expect(badge).toBeVisible();
    await expect(badge.getByTestId("conversation-attention-count")).toHaveText("1");
    // cas-a929: a visible warning must not push any header control off-screen.
    for (const colorScheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme });
      for (const [selector, controls] of [
        ["#conversation-back", page.getByRole("button", { name: "Conversations", exact: true })],
        ["#conversation-attention", badge],
        [".conversation-identity", page.getByTestId("conversation-identity")],
        // includeHidden: every header action, as the CSS listed them, must be on screen.
        [".conversation-header-actions button", page.getByTestId("conversation-header-actions").locator("button").filter({ visible: true })],
      ] as const) {
        for (const element of await controls.all()) {
          await expect(element).toBeVisible();
          const bounds = (await element.boundingBox())!;
          expect(bounds.x, `${colorScheme} ${selector} left edge`).toBeGreaterThanOrEqual(0);
          expect(bounds.x + bounds.width, `${colorScheme} ${selector} right edge`).toBeLessThanOrEqual(390);
        }
      }
      await expect(page.getByRole("button", { name: "Raw output", exact: true })).toBeVisible();
      await expect(page.getByRole("menuitemcheckbox", { name: "Show work", exact: true })).toBeVisible();
    }
    await page.emulateMedia({ colorScheme: "light" });
    const headerHeight = await conversationHeading(page).evaluate(node => node.getBoundingClientRect().height);
    expect(headerHeight).toBeLessThanOrEqual(64);
    await expect(conversationHeading(page).getByRole("status", { name: "Connection", exact: true, includeHidden: true })).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "no sideways scroll").toBe(true);
    await page.screenshot({ path: join(RECEIPTS, "phone-header-attention-390.png") });
    await openConversationActions(page); await badge.click();
    const sheet = page.getByRole("dialog", { name: "Attention for this session" });
    await expect(sheet).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Close attention" })).toBeFocused();
    await expect(sheet.getByRole("article").filter({ hasText: NOTICE_HEADLINE })).toBeVisible();
    await expect(sheet.getByRole("article").filter({ hasText: NOTICE_HEADLINE }).getByRole("time")).toContainText(new RegExp("(?=[\\s\\S]*29)(?=[\\s\\S]*5)(?=[\\s\\S]*49)"));
  });

  await journey.stage("Keyboard stays in the sheet", async () => {
    const sheet = page.getByRole("dialog", { name: "Attention for this session" });
    // cas-a5c6, cas-9169: the sheet is a native modal dialog; nothing behind it is reachable. The browser may
    // hand focus to its own chrome at either end, which leaves the page on <body>, never on what the sheet covers.
    const inSheet = () => page.evaluate(() => document.activeElement === document.body || Boolean(document.activeElement?.closest("dialog.context-sheet")));
    // Each element gets a stable tag the first time it is focused, so two
    // controls with the same words still count as two stops.
    const focused = () => page.evaluate(() => {
      const node = document.activeElement as HTMLElement | null;
      if (!node) return "";
      const counter = window as unknown as { __stop?: number };
      node.dataset.stop ??= String((counter.__stop = (counter.__stop ?? 0) + 1));
      // Stops are named by element and class, never by their visible text.
      const stop = node.matches("summary") ? "summary" : `${node.tagName.toLowerCase()}.${node.className.split(" ")[0]}`;
      return node.matches("button.context-sheet-close, summary") ? stop : `${stop}#${node.dataset.stop}`;
    });
    // QA F01: Shift+Tab from Close really moves, and never onto what the sheet covers.
    await page.keyboard.press("Shift+Tab");
    expect(await inSheet(), "Shift+Tab from Close stays in the sheet").toBe(true);
    // Tab walks every stop once and comes back round to Close.
    const stops: string[] = [];
    for (let step = 0; step < 12; step += 1) {
      await page.keyboard.press("Tab");
      expect(await inSheet(), `Tab ${step + 1} stays in the sheet`).toBe(true);
      stops.push(await focused());
    }
    const close = "button.context-sheet-close";
    expect(stops[0], "Tab from the last stop comes back to Close").toBe(close);
    const lap = stops.indexOf(close, 1);
    expect(lap, `Tab comes back round to Close: ${stops.join(" → ")}`).toBeGreaterThan(1);
    expect(new Set(stops.slice(0, lap)).size, `each Tab moves on: ${stops.join(" → ")}`).toBe(lap);
    // QA F03: a heartbeat redraw (every 5 s) never moves the keyboard user.
    while (!(await focused()).startsWith("button.attention-dismiss")) await page.keyboard.press("Tab");
    const resting = await focused();
    // A catalog refetch and redraw is driven by a machine event (cas-9772), not waited out.
    await hub.announceCatalog("atlas");
    await hub.announceCatalog("atlas");
    expect(await focused(), "focus stays put across a heartbeat").toBe(resting);
    // QA round 3 F02/F03: a minute rollover (the cards' ages change) is not a
    // redraw either. Open the notice's Details, rest on its Copy, cross a
    // minute on the page clock: the same element keeps focus, Details stays open.
    const notice = sheet.getByRole("article").first();
    // cas-b56b: while Details is closed its Copy is not laid out at all, so
    // no "Copy" box sits below the rail's scroll range for a layout check
    // (the strict visual inspector) to find. Opening Details brings it back.
    expect(await notice.getByRole("button", { name: "Copy", exact: true, includeHidden: true }).evaluate((node) => node.getBoundingClientRect().height), "a closed notice's Copy has no box").toBe(0);
    await notice.getByText("Details", { exact: true }).click();
    await expectDetailsCopyRow(notice, "Copy has its own row, above the full Details text at390px");
    await expect(notice.locator("pre")).toContainText("9");
    // cas-ed87: Details reads as the message, never as a {summary, message} object.
    await expect(notice.locator("pre"), "Details is the message as text at 390px").toHaveText(`${NOTICE_SUMMARY}\n\n${NOTICE_TEXT}`);
    await notice.getByText("Details", { exact: true }).focus();
    await page.keyboard.press("Tab");
    await expectWholeFocusRing(notice.getByRole("button", { name: "Copy" }), { vertical: true });
    const copy = await focused();
    await page.clock.fastForward(61_000);
    await hub.announceCatalog("atlas");
    expect(await focused(), "focus stays on Copy across a minute").toBe(copy);
    await expect(notice.getByRole("group")).toHaveAttribute("open", "");
    await notice.getByRole("button", { name: "Copy", exact: true }).click();
    expect(await page.evaluate(() => navigator.clipboard.readText()), "Copy still copies the displayed Details after refresh").toBe(await notice.locator("pre").textContent());
    // cas-f486: a phone that wakes after ten minutes, with the session list
    // changed meanwhile, rebuilds the whole page. The rebuilt sheet has the
    // same Details open and the same Copy focused, in new elements.
    await page.evaluate(() => document.querySelector(".conversation-heading")!.setAttribute("data-before-wake", ""));
    const atlas = hub.machine("atlas").sessions;
    atlas.push({ name: "Accounting-calm-wren-4", supervisor: "calm-wren-4", project_dir: "/projects/Payroll", workers: [], liveness: "live" });
    await page.clock.fastForward(600_000);
    await hub.announceCatalog("atlas");
    await expect(page.locator(".conversation-heading")).not.toHaveAttribute("data-before-wake");
    const sameControl = (label: string) => label.replace(/#\d+$/, "");
    await expect.poll(async () => sameControl(await focused()), { message: "focus is on Copy again after the page is rebuilt" }).toBe(sameControl(copy));
    await expect(sheet.getByRole("article").first().getByRole("group")).toHaveAttribute("open", "");
    atlas[atlas.length - 1]!.liveness = "stale_metadata";
    await hub.announceCatalog("atlas");
    await expect.poll(async () => sameControl(await focused())).toBe(sameControl(copy));
    await sheet.getByRole("button", { name: /^Dismiss \w+ event$/ }).focus();
    // The sheet is the page's modal dialog, so the conversation behind it cannot take a key or a tap.
    expect(await sheet.evaluate((node) => node.matches(":modal")), "the sheet is a native modal dialog").toBe(true);
    await expect(sheet).toBeVisible();
  });

  await journey.stage("A palette opened over the sheet closes first", async () => {
    const sheet = page.getByRole("dialog", { name: "Attention for this session" });
    const palette = page.getByRole("dialog", { name: "Commands", includeHidden: true });
    // A phone turned sideways: the sheet is short and scrolls, and it keeps its place under the palette.
    await page.setViewportSize({ width: 844, height: 390 });
    const scroller = sheet.locator(".conversation-context");
    const scrolled = () => scroller.evaluate((node) => Math.round(node.scrollTop));
    await expect(sheet).toBeVisible();
    await scroller.evaluate((node) => { node.scrollTop = node.scrollHeight; });
    const before = await scrolled();
    expect(before, "the sheet is scrolled down").toBeGreaterThan(0);
    // QA F02: the topmost layer owns Escape.
    await page.keyboard.press("ControlOrMeta+k");
    if (!(await palette.evaluate((node) => (node as HTMLDialogElement).open))) await page.keyboard.press("ControlOrMeta+k");
    await expect(palette).toHaveAttribute("open", "");
    await expect(page.getByRole("searchbox", { name: "Filter commands" })).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(palette).not.toHaveAttribute("open", "");
    await expect(sheet).toBeVisible();
    // Focus is back in the sheet, on the control it left (Dismiss notice).
    await expect(sheet.getByRole("button", { name: /^Dismiss \w+ event$/ })).toBeFocused();
    await expect.poll(scrolled, { message: "the sheet keeps its scroll through the palette" }).toBe(before);
    await page.setViewportSize({ width: 390, height: 844 });
  });

  await journey.stage("Close it and keep reading", async () => {
    const sheet = page.getByRole("dialog", { name: "Attention for this session" });
    // Escape closes it from anywhere, even with focus dropped to the page.
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await page.keyboard.press("Escape");
    await expect(sheet).toBeHidden();
    const badge = attentionBadge(page);
    await expect(moreActions(page)).toBeFocused();
    // A catalog change rebuilds the shell, and the fresh badge starts hidden
    // until its region shows it: focus must still land back on it.
    const sessions = hub.machine("atlas").sessions;
    sessions.push({ name: "Accounting-quiet-otter-3", supervisor: "quiet-otter-3", project_dir: "/projects/Ledger", workers: [], liveness: "live" });
    await hub.announceCatalog("atlas");
    // Rows only: "<project> on Atlas, …"; "End session <codename> on Atlas" has a space before "on".
    await expect(page.getByRole("navigation", { name: "Choose a supervisor", includeHidden: true }).getByRole("button", { name: /^\S+ on Atlas/, includeHidden: true })).toHaveCount(2);
    sessions[sessions.length - 1]!.liveness = "stale_metadata";
    await expect(moreActions(page)).toBeFocused();
    await expect(log).toContainText("The ledger import is red");
  });

  await journey.stage("A sheet left open on a phone is a plain rail on a desktop", async () => {
    const badge = attentionBadge(page);
    await openConversationActions(page);
    hub.machine("atlas").sessions[0]!.project_dir = "/projects/Accounting-refreshed";
    await hub.announceCatalog("atlas");
    await expect(conversationHeading(page).getByRole("heading", { level: 1 })).toHaveText("Accounting-refreshed");
    await expect(page.getByRole("menu", { name: "Conversation actions", exact: true })).toBeVisible();
    await badge.click();
    await expect(page.getByRole("dialog", { name: "Attention for this session" })).toBeVisible();
    // cas-a5c6: the phone turns into a desktop (rotation, or a window resize).
    await page.setViewportSize(desktop);
    const rail = contextRail(page);
    await expect(rail).not.toHaveAttribute("role", "dialog");
    await expect(rail).not.toHaveAttribute("aria-modal", "true");
    await expect(rail).toHaveAttribute("aria-label", /\S/);
    await expect(attentionBadge(page)).toHaveAttribute("aria-expanded", "false");
    // Nothing the operator can see is left inert (cas-f285: no hidden pane
    // host remains to exempt).
    await expect(page.locator("[inert]:not(dialog)")).toHaveCount(0);
    await expect(attentionItems).toHaveCount(1);
  });

  await journey.stage("It retires once the update gets through", async () => {
    await page.setViewportSize(desktop);
    // cas-94b6: force the catalog redraw that previously landed during Copy's
    // boundingBox call. A retained node loses its box, while the current
    // Details stays open and must still satisfy the same layout assertion.
    const staleCopy = await attentionItems.getByRole("button", { name: "Copy" }).elementHandle();
    const sessions = hub.machine("atlas").sessions;
    sessions.push({ name: "Accounting-bright-lark-8", supervisor: "bright-lark-8", project_dir: "/projects/Audit", workers: [], liveness: "live" });
    await hub.announceCatalog("atlas");
    await expect.poll(() => staleCopy!.evaluate((node) => node.isConnected)).toBe(false);
    expect(await staleCopy!.boundingBox(), "the replaced Copy has no geometry").toBeNull();
    await expect(attentionItems.getByRole("group")).toHaveAttribute("open", "");
    await expectDetailsCopyRow(attentionItems, "Copy has its own row at1280px too after a catalog redraw");
    sessions[sessions.length - 1]!.liveness = "stale_metadata";
    await hub.announceCatalog("atlas");
    await expectDetailsCopyRow(attentionItems, "Copy keeps its row after the catalog settles");
    await expect(attentionItems.locator("pre"), "Details is the message as text at 1280px").toHaveText(`${NOTICE_SUMMARY}\n\n${NOTICE_TEXT}`);
    // cas-177c: Copy says what it copied, the Details text, not an "event payload".
    await attentionItems.getByRole("button", { name: "Copy" }).click();
    await expect(page.getByRole("status", { name: "Notice" })).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText()), "Copy copies the Details text").toBe(`${NOTICE_SUMMARY}\n\n${NOTICE_TEXT}`);
    const deliveryCount = () => page.evaluate(() => {
      const stored = JSON.parse(localStorage.getItem("commander.usage.v1") ?? "null") as { days?: Record<string, Record<string, number>> } | null;
      return Object.values(stored?.days ?? {}).reduce((sum, actions) => sum + (actions["attention.delivery"] ?? 0), 0);
    });
    const beforeResolution = await deliveryCount();
    const resolved = hub.supervisorSays(SESSION, NOTICE_TEXT, { kind: "blocker", summary: NOTICE_SUMMARY, device_id: "*", notice: { source: "relay-watchdog", subject: SUBJECT, resolved: true } });
    await hub.received(resolved);
    await expect(attentionItems).toHaveCount(0);
    await expect.poll(deliveryCount, { message: "a self-resolved notice records attention.delivery once" }).toBe(beforeResolution + 1);
    hub.send(SESSION, { OperatorNoticeResolved: { notification_id: 901, subject: SUBJECT } });
    await expect(attentionItems).toHaveCount(0);
    // After a reload the resolved notice does not come back.
    await page.reload();
    await accountingRow(page).click();
    await expect(log).toContainText("The ledger import is red");
    await expect(attentionItems).toHaveCount(0);
    expect(await deliveryCount(), "resolved history and explicit resolution do not count twice").toBe(beforeResolution + 1);
    // cas-d043 G03: yesterday's blocker reads as the visit showed it; the time
    // this browser stored it is not a machine stamp to measure a clock by.
    await expect(turnTimes(page).first()).toHaveText("Sep 29, 5:20 PM");
    // cas-b113: resolved watchdog notices must not return from the device
    // journal as conversation blockers, nor make the rail wait on me.
    await expect(log.getByTestId("conversation-turn").filter({ hasText: NOTICE_TEXT })).toHaveCount(0);
    await expect(log).not.toContainText("never reached it");
    await expect(contextRail(page).getByTestId("context-jump").and(page.locator('[data-kind="blocker"]'))).toHaveCount(0);
    const waiting = contextRail(page).getByTestId("context-waiting");
    await expect(waiting).toBeHidden();
    await expect(waiting.getByRole("listitem", { includeHidden: true })).toHaveCount(0);
    // Hidden static headings do not represent a waiting state. The spoken
    // rail must contain neither a waiting heading nor a waiting region.
    expect(await contextRail(page).ariaSnapshot()).not.toMatch(/Waiting on you/);
    await expect(page.getByRole("region", { name: /Waiting on you/ })).toHaveCount(0);
  });

  await journey.stage("An answer to an earlier session's question stays here", async () => {
    // The supervisor answers a question asked in yesterday's ended session:
    // it arrives in this thread, naming the session it answers.
    hub.supervisorSays(SESSION, "The bank feed reconciled overnight.", { reply_to: 3196200, reply_to_session: "Accounting-wise-lion-31" });
    const answer = log.getByTestId("conversation-turn").filter({ hasText: "The bank feed reconciled overnight." });
    await expect(answer.getByTestId("reply-quote")).toContainText("wise-lion-31");
    await expect(answer).toHaveAttribute("data-reply-to", "3196200");
    // An open earlier session shows its turn list; a collapsed one hides it.
    await expect(page.getByRole("region", { name: "Earlier sessions" }).getByRole("group").getByRole("list")).toHaveCount(0);
  });
});

// More than one daemon batch, absent from the bounded conversation history.
test("HUB-J15 pending attention notices drain once across reconnect", journeyPart, async ({ page, journey }) => {
  const pending = Array.from({ length: 12 }, (_, index) => ({
    ...notice(20_000 + index, journeyStamp(-60_000)),
    notice: { source: "relay-watchdog", subject: 10_000 + index, resolved: index === 11 },
  }));
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], multiplex: true, pendingReplies: { [SESSION]: pending } });
  const noticeIds = () => hub.frames.filter(frame => frame.kind === "OperatorNoticePersisted")
    .map(frame => (frame.body as { notification_id: number }).notification_id);
  const stored = () => page.evaluate(() => new Promise<Array<{ acknowledgedAt?: string }>>((resolve, reject) => {
    const open = indexedDB.open("cas-commander-v1");
    open.onsuccess = () => {
      const db = open.result, tx = db.transaction("attention");
      const request = tx.objectStore("attention").getAll();
      tx.oncomplete = () => { db.close(); resolve(request.result); };
      tx.onerror = () => { db.close(); reject(tx.error); };
    };
    open.onerror = () => reject(open.error);
  }));
  const choose = async () => {
    await accountingRow(page).click();
  };
  await journey.stage("Offline notices commit only to attention and drain every pending batch", async () => {
    await journey.open(); await choose();
    await expect.poll(() => hub.pendingReplies.get(SESSION)?.length).toBe(0);
    expect(noticeIds().sort()).toEqual(pending.map(row => row.notification_id).sort());
    expect(hub.persistedReplies).toEqual([]);
    const rows = await stored();
    expect(rows).toHaveLength(12);
    expect(rows.filter(row => row.acknowledgedAt)).toHaveLength(1);
    await expect(page.getByRole("log").getByRole("group").filter({ hasText: "never reached it" })).toHaveCount(0);
  });
  await journey.stage("A fresh attach retains attention without resending drained notices", async () => {
    const requests = hub.historyRequests.length;
    await page.reload(); await choose();
    await expect.poll(() => hub.historyRequests.length).toBeGreaterThan(requests);
    expect(hub.pendingReplies.get(SESSION)).toEqual([]);
    expect(hub.pendingReplyForwards).toHaveLength(12);
    expect(noticeIds()).toHaveLength(12);
    expect(await stored()).toHaveLength(12);
    await expect(noticeCards(page)).toHaveCount(11);
  });
});
