import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { journalRows } from "./commander-journal-storage";
import type { Page } from "@playwright/test";

const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
const messageStatus = (page: Page) => page.getByTestId("message-status");
const turns = (page: Page) => page.getByRole("log").getByTestId("conversation-turn");
const turn = (page: Page, text: string) => turns(page).filter({ hasText: text });
const deliveryLine = (page: Page, text: string) => turn(page, text).getByTestId("conversation-delivered");

test("HUB-J5 recall sent messages with Up and Down and return to my empty draft (cas-a298)", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const composer = page.getByRole("textbox", { name: "Your message" });
  await journey.stage("Send two messages in this supervisor thread", async () => {
    await journey.open();
    await conversationRow(page).click();
    for (const text of ["Check the build.", "Show the result."]) {
      await composer.fill(text);
      const outbound = hub.nextSend();
      await page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }).click();
      expect((await outbound).text).toBe(text);
      hub.deliverLatest(PELICAN);
      await expect(composer).toHaveValue("");
    }
  });
  await journey.stage("Up twice and Down twice restores the original draft", async () => {
    await composer.focus();
    for (const [key, text] of [["ArrowUp", "Show the result."], ["ArrowUp", "Check the build."], ["ArrowDown", "Show the result."], ["ArrowDown", ""]]) {
      await composer.press(key);
      await expect(composer).toHaveValue(text);
    }
  });
});

test("HUB-J5 Enter repeated while kept messages restore sends one message (cas-0dc9e7ea)", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const composer = page.getByRole("textbox", { name: "Your message" });
  const sent = () => hub.sends.map(send => send.text);
  const kept = async () => (await journalRows(page, "sends")).flatMap(row => row.send ? [row.send.text] : []);
  // Holding the journal's write lock from before the app boots leaves its restore waiting.
  const releaseRestore = () => page.evaluate(() => { (window as unknown as { releaseJournal: boolean }).releaseJournal = true; });
  await journey.stage("Reload with the restore of kept messages held open", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect.poll(() => page.evaluate(async () => (await indexedDB.databases()).some(db => db.name === "cas-commander-delivery-v2"))).toBe(true);
    await page.addInitScript(() => {
      const open = indexedDB.open("cas-commander-delivery-v2");
      open.onsuccess = () => {
        const store = open.result.transaction([...open.result.objectStoreNames], "readwrite").objectStore("sends");
        const hold = () => {
          if ((window as unknown as { releaseJournal?: boolean }).releaseJournal) { open.result.close(); return; }
          store.count().onsuccess = hold;
        };
        hold();
      };
    });
    await page.reload();
    await conversationRow(page).click();
    await expect(composer).toBeEditable();
  });
  await journey.stage("Three Enters on one draft, then an edited draft", async () => {
    await composer.fill("Run the gate once.");
    for (let press = 0; press < 3; press += 1) await composer.press("Enter");
    await expect(composer).toHaveValue("Run the gate once.");
    expect(sent()).toEqual([]);
    await composer.fill("Then tell me the result.");
    await releaseRestore();
    await expect.poll(sent).toEqual(["Run the gate once."]);
    expect(await kept()).toEqual(["Run the gate once."]);
    hub.deliverLatest(PELICAN);
    await expect(turn(page, "Run the gate once.")).toHaveAttribute("data-state", "delivered");
    await expect(composer).toHaveValue("Then tell me the result.");
  });
  await journey.stage("Sending the same words again on purpose is a new message", async () => {
    await composer.fill("Run the gate once.");
    await composer.press("Enter");
    await expect.poll(sent).toEqual(["Run the gate once.", "Run the gate once."]);
    expect(new Set(hub.sends.map(send => send.client_ref)).size).toBe(2);
    await expect(composer).toHaveValue("");
    await expect(turns(page)).toHaveCount(2);
  });
});

test("HUB-J5 message-only pairing sends without taking pane control (cas-d402)", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: ["machine-read", "session-read", "pane-read", "message-send"] } });
  const composer = page.getByRole("textbox", { name: "Your message" });
  const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
  const status = messageStatus(page);
  let taken = false;
  await page.route(/\/v1\/sessions\/[^/]+\/lease$/, (route) => {
    if (route.request().method() === "POST") { taken = true; return route.fallback(); }
    if (!taken) return route.fulfill({ json: { held_by_me: false, controller_label: null } });
    return route.fallback();
  });
  await journey.stage("Send while this device does not hold the session", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(send).toBeVisible();
    await composer.fill("Send this without terminal access.");
    const sent = hub.nextSend();
    await send.click();
    expect((await sent).text).toBe("Send this without terminal access.");
    expect(taken, "semantic send does not acquire pane control").toBe(false);
  });
  await journey.stage("Delivered without taking pane control", async () => {
    hub.deliverLatest(PELICAN);
    await expect(turn(page, "Send this without terminal access.")).toHaveAttribute("data-state", "delivered");
    await expect(deliveryLine(page, "Send this without terminal access.")).toBeVisible();
    await expect(status).toBeHidden();
  });
});

test("HUB-J5 a revoked send keeps its text and draft and points to re-pairing (cas-5e60)", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const composer = page.getByRole("textbox", { name: "Your message" });
  const bubble = turn(page, "Keep the refused message.");
  await journey.stage("A correlated revoked send names pairing while a new draft survives", async () => {
    await journey.open();
    await conversationRow(page).click();
    await composer.fill("Keep the refused message.");
    const outbound = hub.nextSend();
    await page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }).click();
    const sent = await outbound;
    await composer.fill("Keep my newer draft too.");
    hub.send(PELICAN, { Error: { client_ref: sent.client_ref, message: "This device's pairing is no longer accepted. Pair this device again, then retry." } });
    await expect(bubble).toHaveAttribute("data-state", "error");
    await expect(bubble).toContainText("Keep the refused message.");
    await expect(bubble.getByRole("status")).toBeVisible();
    await expect(bubble.getByRole("button", { name: "Take control of the session", exact: true })).toHaveCount(0);
    await expect(composer).toHaveValue("Keep my newer draft too.");
    await bubble.getByRole("button", { name: "Edit message", exact: true }).click();
    await expect(composer).toHaveValue("Keep my newer draft too.");
    await expect(messageStatus(page)).toBeVisible();

    await composer.fill("");
    const chooser = page.waitForEvent("filechooser");
    await page.getByRole("button", { name: "Attach files", exact: true }).click();
    await (await chooser).setFiles({ name: "newer-draft.txt", mimeType: "text/plain", buffer: Buffer.from("Keep my newer file.") });
    const remove = page.getByRole("button", { name: "Remove newer-draft.txt", exact: true });
    await expect(remove).toBeVisible();
    await bubble.getByRole("button", { name: "Edit message", exact: true }).click();

    await expect(composer).toHaveValue("");
    await expect(remove).toBeVisible();
    await expect(bubble).toContainText("Keep the refused message.");
    await remove.click();
    await expect(remove).toHaveCount(0);
    await composer.fill("Keep my newer draft too.");
  });
  await journey.stage("The header offers usable Re-pair while Edit still recovers the refused text", async () => {
    hub.refuseProofs("atlas", 1_000, "revoked", false);
    await hub.down("atlas", { sockets: "close" });
    await hub.up("atlas");
    await page.clock.fastForward(1_000);
    const repair = page.getByRole("button", { name: "Re-pair Atlas · Linux", exact: true }).first();
    await expect(repair).toBeVisible();
    await expect(bubble).toHaveAttribute("data-state", "error");
    await expect(bubble.getByRole("status")).toContainText(/\S/);

    await expect(composer).toHaveValue("Keep my newer draft too.");
    await composer.fill("");
    await bubble.getByRole("button", { name: "Edit message", exact: true }).click();
    await expect(composer).toHaveValue("Keep the refused message.");
    await repair.click();
    await expect(page.getByRole("dialog", { name: "Pair a machine", exact: true })).toBeVisible();
  });
});

test("HUB-J5 Send again delivers without taking pane control (cas-d402)", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const composer = page.getByRole("textbox", { name: "Your message" });
  const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
  const status = messageStatus(page);
  let lapsed = false;
  let taken = false;
  await page.route(/\/v1\/sessions\/[^/]+\/lease$/, (route) => {
    if (route.request().method() === "POST") { if (lapsed) taken = true; return route.fallback(); }
    return route.fulfill({ json: { held_by_me: false, controller_label: lapsed ? "Studio Mac" : null } });
  });
  await journey.stage("A message whose receipt never came settles as Not confirmed", async () => {
    await journey.open();
    await conversationRow(page).click();
    await expect(send).toBeVisible();
    await composer.fill("Did the Mac tests start?");
    const unreceipted = hub.nextSend();
    await send.click();
    expect((await unreceipted).text).toBe("Did the Mac tests start?");
    hub.supervisorSays(PELICAN, "Gate run 3 of 3 is going.");
    await expect(page.getByRole("log")).toContainText("Gate run 3 of 3 is going.");
    await page.clock.fastForward(5_000);
    hub.supervisorSays(PELICAN, "Tests are running on the Mac.");
    const bubble = turn(page, "Did the Mac tests start?");
    await expect(bubble).toHaveAttribute("data-state", "unconfirmed");
    await expect(bubble).toHaveAttribute("data-settled", "true");
  });
  await journey.stage("The lease lapses; Send again delivers without taking control", async () => {
    lapsed = true;
    await page.clock.fastForward(30_000);
    await expect.poll(() => taken || page.evaluate(() => document.querySelector(".conversation-send-again") !== null)).toBe(true);
    const resent = hub.nextSend();
    await page.getByRole("button", { name: "Send again: this message" }).click();
    expect((await resent).text).toBe("Did the Mac tests start?");
    expect(taken, "Send again does not acquire pane control").toBe(false);
    hub.deliverLatest(PELICAN);
    await expect(deliveryLine(page, "Did the Mac tests start?")).toBeVisible();
    await expect(page.getByRole("log").getByText("Did the Mac tests start?")).toHaveCount(1);
    await expect(status).toBeHidden();
  });
});
