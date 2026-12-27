import { activate, phoneLayout, phoneAsk, showConversationList, openConversation } from "./responsive-goals";
import { test, expect, journeyPart } from "./journey";
import { journeyNow, journeyStamp } from "./clock";
import type { Locator, Page } from "@playwright/test";
import { ATLAS, STUDIO, PELICAN, OTTER } from "./world";
import { SCOPES } from "./hub-double";

const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
const conversationRow = (page: Page, project: string) => conversationList(page).getByRole("button", { name: new RegExp(`^${project} on `) });
const waitingOnYou = (page: Page) => page.getByRole("complementary", { name: "Conversation context", includeHidden: true }).getByTestId("context-waiting");
const waitingJumps = (page: Page, kind: "ask" | "blocker" | "secret") => waitingOnYou(page).getByTestId("context-jump").and(page.locator(`[data-kind="${kind}"]`));
const threadObject = (page: Page, text: string) => page.getByRole("log").getByTestId("conversation-turn").filter({ hasText: text });
const pinnedAsk = (page: Page) => page.getByRole("region", { name: `Waiting on you: question from ${PELICAN}`, exact: true });
const pinnedBar = (page: Page) => pinnedAsk(page).getByRole("button", { name: /^Waiting on you:/ });
const turnTimes = (page: Page) => page.getByRole("log").getByRole("group").getByRole("time", { includeHidden: true });
const clockAhead = (page: Page) => page.getByRole("log").getByTestId("clock-ahead");
const daySeparators = (page: Page) => page.getByRole("log").getByTestId("day");

async function lastSend(page: Page): Promise<{ label: string; day: string }> {
  return page.evaluate(() => {
    const groups = [...document.querySelectorAll<HTMLElement>('.msgs [role="group"][aria-label^="You, "]')];
    const group = groups.at(-1)!;
    let day = "";
    for (let node: Element | null = group; node; node = node.previousElementSibling) if (node.classList.contains("day")) { day = node.textContent ?? ""; break; }
    return { label: group.getAttribute("aria-label") ?? "", day };
  });
}
async function threadOrder(page: Page): Promise<string[]> {
  return page.getByRole("log").evaluate((log) => [...log.children].filter((node) => node.matches(".day, .session-divider, [role=group]")).map((node) => node.getAttribute("role") === "group" ? node.getAttribute("aria-label") ?? "" : node.textContent ?? ""));
}
async function swipeAway(target: Locator, dx: number): Promise<void> {
  await target.evaluate((element, dx) => {
    const box = element.getBoundingClientRect();
    const y = box.top + Math.min(24, box.height / 2);
    const x0 = box.left + box.width / 2;
    const fire = (type: string, x: number) => element.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, pointerType: "touch", pointerId: 7, isPrimary: true, clientX: x, clientY: y }));
    fire("pointerdown", x0);
    for (let step = 1; step <= 6; step += 1) fire("pointermove", x0 + (dx * step) / 6);
    fire("pointerup", x0 + dx);
  }, dx);
}
function youNow(): string[] {
  // Browser and Node clocks advance independently; tolerate a minute boundary
  // during the send while keeping both anchored to the injected UTC instant.
  return [-60_000, 0, 60_000].map((offset) => {
    const d = new Date(journeyNow() + offset);
    return `You, ${d.getUTCHours() % 12 || 12}:${String(d.getUTCMinutes()).padStart(2, "0")} ${d.getUTCHours() < 12 ? "AM" : "PM"}`;
  });
}

test("HUB-J7 answer a question in the thread", async ({ page, journey }) => {
  if (await phoneLayout(page)) { await phoneAsk(page, journey); return; }
  const ahead = journeyStamp(300_000);
  const dayAhead = journeyStamp(86_400_000);
  const hub = await journey.hub({
    machines: [ATLAS, STUDIO],
    paired: ["atlas", "studio"],
    clockAheadMs: { [PELICAN]: 300_000, [OTTER]: 86_400_000 },
    history: {
      [PELICAN]: [{ has_earlier: false, messages: [], replies: [
        { notification_id: 899, reply_to: null, message: "All waves are done; the full suite passes.\n\n- **Ask:** open the PR to main and cut a release?", summary: "", device_id: "journey-device", kind: "ask", attachments: [], session: "patient-pelican-8", at: journeyStamp(-60_000) },
        { notification_id: 900, reply_to: null, message: "The release gate went red; the train is held.", summary: "", device_id: "journey-device", kind: "blocker", attachments: [], at: ahead },
      ] }],
      [OTTER]: [{ has_earlier: false, messages: [], replies: [{ notification_id: 901, reply_to: null, message: "Mac build is queued behind the nightly.", summary: "", device_id: "journey-device", kind: "answer", attachments: [], at: dayAhead }] }],
    },
  });
  const waiting = waitingOnYou(page);
  const pinned = pinnedAsk(page);
  let ask = 0;

  await journey.stage("Open the conversation", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
  });

  await journey.stage("A question from an ended session does not wait", async () => {
    await expect(page.getByRole("log")).not.toContainText("open the PR to main and cut a release?");
    const earlier = page.getByRole("region", { name: "Earlier sessions" }).getByRole("group");
    await expect(earlier.locator("summary")).toContainText("patient-pelican-8");
    await expect(earlier).not.toHaveAttribute("open", /.*/);
    await earlier.locator("summary").click();
    await expect(earlier).toContainText("open the PR to main and cut a release?");
    await expect(earlier.getByRole("listitem").getByText("patient-pelican-8", { exact: true })).toHaveText("patient-pelican-8");
    await expect(earlier.getByRole("button")).toHaveCount(0);
    await earlier.locator("summary").click();
    await expect(pinned).toBeHidden();
    await expect(waiting.getByRole("listitem", { includeHidden: true })).toHaveCount(1);
    await expect(waitingJumps(page, "ask")).toHaveCount(0);
  });

  await journey.stage("The supervisor asks a question", async () => {
    ask = hub.supervisorSays(PELICAN, "The gate failed on one clippy warning. Fix it in the train, or ship with it allowlisted?", { kind: "ask", options: ["Fix in-train", "Ship with allowlist"] });
    await expect(pinned).toBeVisible();
    await expect(page.getByRole("log").getByRole("button", { name: "Fix in-train" })).toBeVisible();
    const question = threadObject(page, "Fix it in the train, or ship with it allowlisted?");
    await expect(question).toContainText("Fix it in the train, or ship with it allowlisted?");
    await expect(question.getByRole("button")).toHaveCount(2);
    await expect(pinned.getByRole("group")).toHaveCount(0);
    await expect(waiting.getByRole("listitem", { includeHidden: true })).toHaveCount(1);
    await expect(waitingJumps(page, "blocker")).toHaveCount(1);
    await expect(waitingJumps(page, "ask")).toHaveCount(0);
    await expect(page.getByRole("log").getByTestId("conversation-turn").filter({ has: page.getByTestId("blk-hint") })).toHaveAttribute("data-waiting", "true");
    await expect(page.getByRole("log").getByTestId("blk-hint")).toContainText(/\S/);
    await expect(waitingJumps(page, "blocker").getByTestId("context-hint")).toBeVisible();
    const order = await threadOrder(page);
    const blockerAt = order.findIndex((label) => label.startsWith("cas-src supervisor, ") && label.endsWith(", machine clock ahead"));
    expect(blockerAt, `blocker marked clock-ahead in ${JSON.stringify(order)}`).toBeGreaterThanOrEqual(0);
    expect(order.filter((label) => label.startsWith("session ")), "the thread is this session's: no session line").toEqual([]);
    await expect(page.getByRole("log").getByRole("group", { name: `Blocker from ${PELICAN}` }).filter({ hasText: "The release gate went red" })).toHaveCount(1);
    await expect(clockAhead(page)).toHaveCount(1);
    const times = await turnTimes(page).evaluateAll((nodes) => nodes.map((node) => node.firstChild?.textContent ?? ""));
    expect(times, "times read in order down the thread").toEqual([...times].sort());
  });

  await journey.stage("Answer with one tap", async () => {
    const sent = hub.nextSend();
    await page.getByRole("log").getByRole("button", { name: "Fix in-train" }).click();
    expect(await sent).toMatchObject({ text: "Fix in-train", in_reply_to: ask });
    await expect(pinned).toBeHidden();
    const reply = page.getByRole("log").getByRole("group", { name: `Question from ${PELICAN}` }).filter({ hasText: "clippy warning" });
    await expect(reply.getByRole("group", { name: "You replied: Fix in-train" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Ship with allowlist" })).toHaveCount(0);
    const answered = threadObject(page, "clippy warning");
    await expect(answered).toHaveAttribute("data-answered", "true");
    const quiet = await answered.evaluate((object) => {
      const probe = document.createElement("span"); probe.style.background = "var(--sup-bg)"; object.append(probe);
      const supervisor = getComputedStyle(probe).backgroundColor; probe.remove();
      const body = getComputedStyle(object.querySelector(".obj-body")!);
      return { body: body.backgroundColor, edge: body.borderLeftWidth, supervisor };
    });
    expect(quiet.body, "answered question background").toBe(quiet.supervisor);
    expect(quiet.edge, "no attention edge").toBe("0px");
    await expect(answered.getByTestId("sent").getByRole("img", { includeHidden: true })).toBeVisible();
    await expect(page.getByRole("log").getByTestId("blk-hint")).toHaveCount(0);
    const handled = page.getByRole("log").getByRole("group", { name: `Blocker from ${PELICAN}, you've written since` });
    const handledLine = handled.getByTestId("blk-later");
    await expect(handledLine).toBeVisible();
    await expect(handledLine.getByRole("img", { includeHidden: true })).toHaveCount(0);
    expect(await handled.evaluate((object) => {
      const probe = document.createElement("span"); probe.style.background = "var(--sup-bg)"; object.append(probe);
      const supervisor = getComputedStyle(probe).backgroundColor; probe.remove();
      return getComputedStyle(object.querySelector(".obj-body")!).backgroundColor === supervisor;
    }), "acknowledged blocker background").toBe(true);
    await expect(waiting).toBeHidden();
    const sent5 = await lastSend(page);
    expect(youNow()).toContain(sent5.label);
    expect(sent5.day).toBe("Today");
  });

  await journey.stage("See the supervisor act on the answer", async () => {
    hub.answerLatest(PELICAN, "Fixing the warning in the train now.");
    await expect(page.getByRole("log").getByText("Fixing the warning in the train now.")).toBeVisible();
    hub.supervisorSays(PELICAN, "A second gate went red; the train is still held.", { kind: "blocker" });
    await expect(waiting.getByRole("listitem", { includeHidden: true })).toHaveCount(1);
    await expect(waiting).toContainText("A second gate went red");
    await expect(waiting.getByTestId("context-hint")).toBeVisible();
    await expect(threadObject(page, "A second gate went red")).toHaveAttribute("data-waiting", "true");
    await expect(page.getByRole("log").getByTestId("blk-hint")).toHaveCount(1);
  });

  await journey.stage("Jump to a long question and dismiss its bookmark", async () => {
    const composer = page.getByRole("textbox", { name: "Your message" });
    const release = hub.supervisorSays(PELICAN, "Every lane is merged and the gate is green.\n\n- 21 tasks closed.\n- The diff is 579 files.\n- The audit docs ship with it.\n- **Ask:** open the PR to main and cut a release?", { kind: "ask", options: ["Open PR", "Hold release"] });
    const copy = threadObject(page, "Every lane is merged and the gate is green.");
    const bar = pinnedBar(page);
    await expect(copy.getByRole("button", { name: "Open PR", exact: true })).toBeVisible();
    hub.supervisorSays(PELICAN, "FYI: the Mac tests are still running.");
    hub.supervisorSays(PELICAN, "Gate 2 of 3 is going.", { kind: "status" });
    await expect(page.getByRole("log").getByText("FYI: the Mac tests are still running.")).toBeVisible();
    await expect(copy).not.toHaveAttribute("data-retired", /.+/);
    await expect(bar).toBeVisible();
    await expect(pinned.getByRole("button", { name: "Open PR", exact: true })).toHaveCount(0);
    const desktop = page.viewportSize()!;
    await page.emulateMedia({ colorScheme: "dark" }); await page.setViewportSize({ width: 390, height: 844 });
    await composer.focus();
    const barBox = (await bar.boundingBox())!;
    expect(barBox.height).toBeLessThanOrEqual(48); expect(barBox.height).toBeGreaterThanOrEqual(44);
    await page.setViewportSize({ width: 390, height: 440 });
    const thread = page.getByTestId("conversation-thread");
    const room = await thread.evaluate(element => ({ height: element.clientHeight, line: parseFloat(getComputedStyle(element.querySelector(".msgs .bub p, .msgs .obj p")!).lineHeight) }));
    expect(room.height).toBeGreaterThanOrEqual(3 * room.line);
    await bar.click();
    await expect(copy).toBeFocused();
    await expect(pinned.getByRole("group")).toHaveCount(0);
    await page.setViewportSize({ width: 390, height: 844 });
    await swipeAway(pinned, -260);
    await expect(pinned).toBeHidden();
    await expect(copy).toHaveAttribute("data-retired", "dismissed");
    await expect(copy.getByTestId("ask-retired")).toBeVisible();
    await expect(copy.getByRole("button", { name: "Open PR", exact: true })).toBeVisible();
    await page.emulateMedia({ colorScheme: "light" }); await page.setViewportSize(desktop);
  });

  await journey.stage("Reply to a machine a day ahead", async () => {
    await conversationRow(page, "gabber-studio").click();
    await expect(page.getByRole("log").getByText("Mac build is queued behind the nightly.")).toBeVisible();
    const composer = page.getByRole("textbox", { name: "Your message" });
    await composer.fill("Thanks — ping me when it starts.");
    const sent = hub.nextSend();
    await page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true }).click();
    await sent;
    const reply = await lastSend(page);
    expect(youNow()).toContain(reply.label);
    expect(reply.day).toBe("Today");
    await expect(daySeparators(page)).toHaveText(["Today"]);
    const order = await threadOrder(page);
    const machineTurn = order.findIndex((label) => label.startsWith("gabber-studio supervisor, ") && label.endsWith(", machine clock ahead"));
    expect(machineTurn, `machine turn marked clock-ahead in ${JSON.stringify(order)}`).toBeGreaterThanOrEqual(0);
    expect(order.lastIndexOf(reply.label), "the send sits below the machine's turn").toBeGreaterThan(machineTurn);
    expect(order.filter((label) => label.startsWith("session ")), JSON.stringify(order)).toEqual([]);
  });

  await journey.stage("Reopen the page", async () => {
    const shape = (labels: string[]) => labels.map((label) => label.replace(/\d{1,2}:\d{2}/g, "HH:MM"));
    await conversationRow(page, "cas-src").click();
    await expect(page.getByRole("log").getByText("A second gate went red; the train is still held.")).toBeVisible();
    const before = await threadOrder(page);
    await page.clock.fastForward(180_000);
    await page.reload();
    await conversationRow(page, "cas-src").click();
    await expect(page.getByRole("log").getByText("A second gate went red; the train is still held.")).toBeVisible();
    const after = await threadOrder(page);
    expect(shape(after), JSON.stringify({ before, after })).toEqual(shape(before));
    expect(after, "the same times, not only the same order").toEqual(before);
    await expect(daySeparators(page)).toHaveText(["Today"]);
    const times = await turnTimes(page).evaluateAll((nodes) => nodes.map((node) => node.firstChild?.textContent ?? ""));
    expect(times, "times read in order down the thread").toEqual([...times].sort());
  });
});

test("HUB-J7 a machine clock ahead: the first visit and a reload agree, and the row ages (cas-9e33, cas-24fe)", journeyPart, async ({ page, journey }) => {
  let skipped = 0;
  const time = { now: () => journeyNow() + skipped, delay: (callback: () => void, ms: number) => void setTimeout(callback, ms) };
  const skip = async (ms: number) => { await page.clock.fastForward(ms); skipped += ms; };
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], clockAheadMs: { [PELICAN]: 300_000 }, time });
  const list = conversationList(page);
  const log = page.getByRole("log");
  let before: string[] = [];

  await journey.stage("The supervisor answers live", async () => {
    await journey.open();
    await openConversation(page, "cas-src");
    await page.getByRole("textbox", { name: "Your message" }).fill("Is the gate green?");
    const sent = hub.nextSend();
    await activate(page, page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }));
    await sent;
    hub.answerLatest(PELICAN, "Yes, the gate is green.");
    await expect(log.getByText("Yes, the gate is green.")).toBeVisible();
    await expect(clockAhead(page)).toHaveCount(0);
    before = await threadOrder(page);
    await showConversationList(page);
    await expect(list.getByTestId("conversation-when")).toHaveText("now");
  });

  await journey.stage("Reload three minutes later", async () => {
    await skip(180_000);
    await page.reload();
    await openConversation(page, "cas-src");
    await expect(log.getByText("Yes, the gate is green.")).toBeVisible();
    await expect(clockAhead(page)).toHaveCount(0);
    expect(await threadOrder(page), "the reload shows the thread the visit showed").toEqual(before);
    await showConversationList(page);
    await expect(list.getByTestId("conversation-when")).toHaveText("3m");
  });

  await journey.stage("Come back five minutes later", async () => {
    await skip(300_000);
    await expect(list.getByTestId("conversation-when")).toHaveText("8m");
    await openConversation(page, "cas-src");
    hub.answerLatest(PELICAN, "Tagging 3.26.0 now.");
    await expect(log.getByText("Tagging 3.26.0 now.")).toBeVisible();
    await expect(clockAhead(page)).toHaveCount(1);
    await showConversationList(page);
    await expect(list.getByTestId("conversation-when")).toHaveText("now");
  });
});

test("HUB-J7 double-tapping the bookmark jumps without answering (cas-450b, cas-6e3a)", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  let ask = 0;
  await journey.stage("Read a question on a short phone screen", async () => {
    await page.setViewportSize({ width: 390, height: 440 }); await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000 }).toBe(true);
    ask = hub.supervisorSays(PELICAN, "Open the PR and cut a release?", { kind: "ask", options: ["Open PR", "Hold release"] });
    await expect(pinnedBar(page)).toBeVisible();
  });
  await journey.stage("A double tap jumps without sending", async () => {
    const before = hub.sends.length;
    await pinnedBar(page).dblclick();
    await expect(threadObject(page, "Open the PR and cut a release?")).toBeFocused();
    expect(hub.sends.slice(before)).toEqual([]);
    await expect(pinnedAsk(page).getByRole("group")).toHaveCount(0);
  });
  await journey.stage("Deliberately choose an option in the thread", async () => {
    const sent = hub.nextSend();
    await page.getByRole("log").getByRole("button", { name: "Open PR", exact: true }).click();
    expect(await sent).toMatchObject({ text: "Open PR", in_reply_to: ask });
    await expect(pinnedAsk(page)).toBeHidden();
  });
});

test("HUB-J7 save a secret an agent asked for (cas-1996)", journeyPart, async ({ page, journey }) => {
  const VALUE = "sk_live_journey_7f3a9c";
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-manage"] } });
  let request = 0;
  const card = () => threadObject(page, "Needed to publish the crate.");
  await journey.stage("The supervisor asks for a secret", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000 }).toBe(true);
    request = hub.supervisorSays(PELICAN, "Needed to publish the crate. Create one at crates.io under API Tokens.", { kind: "secret", summary: "CRATES_TOKEN" });
    await expect(card().getByRole("code")).toHaveText("CRATES_TOKEN");
    await expect(card()).toContainText("Needed to publish the crate.");
    await expect(card().getByTestId("secret-scope")).toBeVisible();
    await expect(card().getByLabel("Value for CRATES_TOKEN")).toHaveAttribute("autocomplete", "off");
    await expect(waitingJumps(page, "secret")).toHaveCount(1);
  });
  await journey.stage("Save it securely", async () => {
    const framesBefore = hub.frames.length;
    await card().getByLabel("Value for CRATES_TOKEN").fill(VALUE);
    await card().getByRole("button", { name: "Save securely" }).click();
    await expect(card().getByTestId("sent")).toContainText("/home/operator/.cas/private/creds/cassy/CRATES_TOKEN");
    expect(hub.secrets).toMatchObject([{ session: PELICAN, notification_id: request, body: { value: VALUE }, status: 200 }]);
    expect(JSON.stringify(hub.frames.slice(framesBefore))).not.toContain(VALUE);
    expect(JSON.stringify(hub.sends)).not.toContain(VALUE);
    expect(await page.evaluate(() => JSON.stringify({ ...localStorage }) + JSON.stringify({ ...sessionStorage }))).not.toContain(VALUE);
    await expect(page.getByRole("log")).not.toContainText(VALUE);
    await expect(waitingJumps(page, "secret")).toHaveCount(0);
  });
});
