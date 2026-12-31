import type { Locator, Page } from "@playwright/test";
import { test, expect, journeyPart } from "./journey";
import { SCOPES, type HubDouble, type PaneWorld } from "./hub-double";
import { ATLAS, STUDIO, PELICAN } from "./world";


async function tabTo(page: Page, target: Locator, max = 60): Promise<number> {
  for (let presses = 0; presses <= max; presses++) {
    if (await target.evaluate((node) => node === document.activeElement)) return presses;
    await page.keyboard.press("Tab");
  }
  throw new Error(`Tab did not reach ${target} in ${max} presses`);
}

const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
const conversationRow = (page: Page, project: string) => conversationList(page).getByRole("button", { name: new RegExp(`^${project} on `) });
const toastOf = (page: Page) => page.getByRole("status", { name: "Notice" });
const commandPalette = (page: Page) => page.getByRole("dialog", { name: "Commands", exact: true });
const conversationTitle = (page: Page) => page.getByTestId("conversation-heading").getByRole("heading", { level: 1 });
const controlHolder = (page: Page) => page.getByTestId("conversation-control");

const interrupts = (hub: HubDouble) => hub.frames.filter((frame) => frame.kind === "InterruptPane");

async function expectOnlyTheThread(page: Page): Promise<void> {
  await expect(page.getByTestId("conversation-thread-slot")).toBeVisible();
  await expect(page.getByTestId("conversation-thread")).toBeVisible();
  expect(await page.locator("body").ariaSnapshot(), "the pane's text is not in the accessibility tree").not.toContain("The supervisor is ready.");
  await expect(page.getByRole("button", { name: /terminal/i, includeHidden: true })).toHaveCount(0);
  await expect(page.getByRole("link", { name: /terminal/i })).toHaveCount(0);
}

async function readRawOutput(page: Page, hub: HubDouble, sheet: boolean): Promise<void> {
  const raw = page.getByRole("button", { name: "Raw output", exact: true });
  await raw.focus();
  await expect(raw).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Enter");
  const drawer = page.getByRole("dialog", { name: "Raw output" });
  await expect(drawer).toBeVisible();
  await expect(raw).toHaveAttribute("aria-expanded", "true");
  await expect(drawer).toHaveAccessibleDescription(/\S/);
  const transcript = drawer.getByRole("log", { name: "Raw output" });
  await expect(transcript).toBeVisible();
  await expect(transcript).toContainText("The supervisor is ready.");
  await expect(drawer.getByRole("status")).toBeHidden();
  expect(await drawer.evaluate((dialog) => dialog.contains(document.activeElement))).toBe(true);
  await expect(drawer.locator("input, textarea, [contenteditable]:not([contenteditable=false])")).toHaveCount(0);
  await expect(drawer.getByRole("textbox")).toHaveCount(0);
  const sends = hub.sends.length;
  const before = hub.frames.length;
  await transcript.focus();
  await page.keyboard.type("q");
  await page.keyboard.press("Control+c");
  expect(hub.sends.length, "typing in Raw output sends no message").toBe(sends);
  expect(hub.frames.slice(before).filter((frame) => !["ScrollbackRequest", "ConversationHistoryRequest", "GetState"].includes(frame.kind)), "typing in Raw output reaches no pane").toEqual([]);
  const box = (await drawer.boundingBox())!;
  const viewport = page.viewportSize()!;
  if (sheet) {
    expect(Math.round(box.width), "a bottom sheet across the phone").toBe(viewport.width);
    expect(Math.round(box.y + box.height), "on the bottom edge").toBe(viewport.height);
  } else {
    expect(Math.round(box.x + box.width), "a drawer on the right edge").toBe(viewport.width);
    expect(box.width).toBeLessThan(viewport.width);
  }
  await page.keyboard.press("Escape");
  await expect(drawer).toBeHidden();
  await expect(raw).toBeFocused();
  await expect(raw).toHaveAttribute("aria-expanded", "false");
}

test("HUB-J18 interrupt or read the supervisor from its conversation", async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS, STUDIO], paired: ["atlas", "studio"], scopes: { atlas: [...SCOPES, "hub-admin"] } });
  const interrupt = page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true });
  const toast = toastOf(page);

  await journey.stage("Open a conversation; only the thread shows", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(interrupt).toBeVisible();
    await expect(interrupt).toHaveText("Interrupt");
    await expect(page.getByRole("button", { name: "Raw output", exact: true })).toBeVisible();
    for (const action of [interrupt, page.getByRole("button", { name: "Raw output", exact: true })]) await expect(action).not.toHaveAttribute("aria-disabled", "true");
    await expectOnlyTheThread(page);
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await expect(commandPalette(page)).toBeVisible();
    await expect(commandPalette(page).getByRole("menuitem", { name: /terminal/i, includeHidden: true })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await expect(commandPalette(page)).toBeHidden();
  });

  await journey.stage("Interrupt the supervisor from the keyboard", async () => {
    await page.getByRole("searchbox", { name: "Search conversations" }).focus();
    await page.keyboard.press("Tab");
    const skip = page.getByRole("button", { name: "Skip to the conversation", exact: true });
    await expect(skip).toBeFocused();
    await expect(skip).toBeVisible();
    const ring = (locator: Locator) => locator.evaluate((node) => { const style = getComputedStyle(node); return style.outlineStyle !== "none" && parseFloat(style.outlineWidth) > 0; });
    await expect.poll(() => ring(skip), { message: "the skip link shows its focus ring" }).toBe(true);
    await page.keyboard.press("Enter");
    const raw = page.getByRole("button", { name: "Raw output", exact: true });
    await expect(raw).toBeFocused();
    await expect.poll(() => ring(raw), { message: "Raw output shows its focus ring" }).toBe(true);
    expect(await tabTo(page, interrupt)).toBe(1);
    await expect.poll(() => ring(interrupt), { message: "Interrupt shows its focus ring" }).toBe(true);
    await expect(interrupt).toBeFocused();
    await page.keyboard.press("Enter");
    await hub.waitFor(() => interrupts(hub).length === 1);
    expect(interrupts(hub)[0]).toEqual({ machine: "atlas", session: PELICAN, kind: "InterruptPane", body: { pane_id: "supervisor" } });
    await expect(toast).toContainText("cas-src");
    await expect(interrupt).toBeFocused();
    expect(hub.leaseTakes.filter((take) => take.force), "this browser already held control: nothing forced").toEqual([]);
  });

  await journey.stage("Take control from another device to interrupt", async () => {
    hub.holdLease(PELICAN, "Studio iPad");
    await conversationRow(page, "gabber-studio").click();
    await expect(conversationTitle(page)).toHaveText("gabber-studio");
    await conversationRow(page, "cas-src").click();
    await expect(conversationTitle(page)).toHaveText("cas-src");
    await expect(controlHolder(page)).toBeVisible();
    await expect(interrupt).not.toHaveAttribute("aria-disabled", "true");
    await interrupt.click();
    await expect(toast).toBeVisible();
    expect(hub.leaseTakes.filter((take) => take.force)).toEqual([{ machine: "atlas", session: PELICAN, force: true, status: 200 }]);
    await expect.poll(() => interrupts(hub).length).toBe(2);
  });

  await journey.stage("Read the raw output from the keyboard", async () => {
    const released = page.waitForResponse((response) => response.request().method() === "DELETE" && new URL(response.url()).pathname === `/v1/sessions/${PELICAN}/lease`);
    await readRawOutput(page, hub, false);
    expect((await released).status()).toBe(204);
    await expectOnlyTheThread(page);
  });

  await journey.stage("Leaving a conversation releases its input control", async () => {
    await interrupt.click();
    await hub.waitFor(() => interrupts(hub).length === 3);
    const released = page.waitForRequest((request) => request.method() === "DELETE" && new URL(request.url()).pathname === `/v1/sessions/${PELICAN}/lease`);
    await conversationRow(page, "gabber-studio").click();
    await released;
    await expect(conversationTitle(page)).toHaveText("gabber-studio");
  });

  await journey.stage("A take that finishes after leaving cannot keep the old conversation", async () => {
    await conversationRow(page, "cas-src").click();
    let resume!: () => void;
    let started!: () => void;
    const waiting = new Promise<void>((resolve) => { started = resolve; });
    const held = new Promise<void>((resolve) => { resume = resolve; });
    const path = `**/v1/sessions/${PELICAN}/lease`;
    await page.route(path, async (route) => {
      if (route.request().method() === "POST") { started(); await held; }
      await route.fallback();
    });
    try {
      await interrupt.click();
      await waiting;
      const released = page.waitForRequest((request) => request.method() === "DELETE" && new URL(request.url()).pathname === `/v1/sessions/${PELICAN}/lease`);
      await conversationRow(page, "gabber-studio").click();
      resume();
      await released;
      expect(interrupts(hub), "the abandoned take must not interrupt the old supervisor").toHaveLength(3);
    } finally {
      resume();
      await page.unroute(path);
    }
  });
});

test("HUB-J18 Interrupt recovers when the first lease read is still pending", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: [...SCOPES, "hub-admin"] } });
  hub.holdLease(PELICAN, "Studio iPad");
  const leaseRead = hub.holdNextLeaseRead(PELICAN);
  const interrupt = page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true });
  const toast = toastOf(page);

  try {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect(interrupt).toBeVisible();
    await leaseRead.started;

    await interrupt.click();
    await hub.waitFor(() => hub.leaseTakes.length >= 1);
    expect(hub.leaseTakes[0]).toMatchObject({ session: PELICAN, force: false, status: 409 });
    leaseRead.release();

    await expect(toast).toBeVisible();
    expect(hub.leaseTakes).toEqual([
      { machine: "atlas", session: PELICAN, force: false, status: 409 },
      { machine: "atlas", session: PELICAN, force: true, status: 200 },
    ]);
    expect(interrupts(hub)).toHaveLength(1);
  } finally {
    leaseRead.release();
  }
});

for (const [width, colorScheme] of [[390, "light"], [1280, "dark"]] as const) {
  test.describe(`${width} ${colorScheme}`, () => {
    test.use({ viewport: { width, height: width === 390 ? 844 : 800 }, colorScheme });
    test(`HUB-J18 ${width} ${colorScheme}: interrupt and read the raw output by keyboard`, journeyPart, async ({ page, journey }) => {
      const phone = width === 390;
      const admin = !(phone && colorScheme === "light");
      const pane: PaneWorld = { rows: [...Array.from({ length: 39 }, (_, index) => `earlier line ${index + 1}`), "The supervisor is ready."], announcedEndRow: 5_000 };
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: admin ? [...SCOPES, "hub-admin"] : SCOPES.filter((scope) => scope !== "message-send") }, panes: { [PELICAN]: pane } });
      const interrupt = page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true });
      const raw = page.getByRole("button", { name: "Raw output", exact: true });
      const toast = toastOf(page);

      await journey.stage(`Open the conversation at ${width} in ${colorScheme}`, async () => {
        await journey.open();
        await conversationRow(page, "cas-src").click();
        await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
        await expectOnlyTheThread(page);
        if (!admin) {
          const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
          const reason = page.getByTestId("message-status");
          await expect(send).toHaveAttribute("aria-disabled", "true");
          await expect(send).toHaveAttribute("aria-describedby", "message-status");
          await expect(reason).toBeVisible();
          await expect(reason).toBeVisible();
          await expect(send).toHaveAccessibleDescription(await reason.innerText());
        }
        for (const action of [interrupt, raw]) {
          await expect(action).toBeInViewport({ ratio: 1 });
          const box = (await action.boundingBox())!;
          expect(box.height, "a full-size target").toBeGreaterThanOrEqual(phone ? 44 : 36);
        }
        await expect(interrupt).toHaveAccessibleName(/\S/);
        await expect(raw).toHaveAccessibleName(/\S/);
        const colours = await Promise.all([interrupt, raw].map((action) => action.evaluate((node) => getComputedStyle(node).color)));
        expect(colours[0], "Interrupt is drawn in its own tone").not.toBe(colours[1]);
      });

      await journey.stage(`Interrupt by keyboard at ${width} in ${colorScheme}`, async () => {
        if (phone) await page.getByRole("button", { name: "Conversations", exact: true }).focus();
        else await page.getByRole("searchbox", { name: "Search conversations" }).focus();
        await tabTo(page, interrupt);
        await page.keyboard.press("Enter");
        await hub.waitFor(() => interrupts(hub).length === 1);
        expect(interrupts(hub)[0]).toMatchObject({ machine: "atlas", session: PELICAN, body: { pane_id: "supervisor" } });
        await expect(toast).toContainText("cas-src");
        await expect(interrupt).toBeFocused();
      });

      await journey.stage(`Another device in control at ${width} in ${colorScheme}`, async () => {
        hub.holdLease(PELICAN, "Studio iPad");
        await page.reload();
        const back = page.getByRole("button", { name: "Conversations", exact: true });
        if (phone) await back.click();
        await conversationRow(page, "cas-src").click();
        await expect(interrupt).toBeVisible();
        await expect(controlHolder(page)).toBeVisible();
        await expect(controlHolder(page)).toBeVisible();
        await interrupt.focus();
        await page.keyboard.press("Enter");
        if (admin) {
          await expect(toast).toBeVisible();
          await hub.waitFor(() => interrupts(hub).length === 2);
        } else {
          await expect(toast).toContainText("Studio iPad");
          await expect(toast.getByRole("button", { name: "Dismiss notice" }), "a refusal stays until dismissed").toBeVisible();
          expect(interrupts(hub), "nothing interrupted while another device holds control").toHaveLength(1);
        }
        expect(hub.leaseTakes.filter((take) => take.status !== 200 || take.force).at(-1)).toMatchObject({ session: PELICAN, force: admin, status: admin ? 200 : 409 });
      });

      await journey.stage(`Read the raw output at ${width} in ${colorScheme}`, async () => {
        await readRawOutput(page, hub, phone);
        await expectOnlyTheThread(page);
      });

      const drawer = page.getByRole("dialog", { name: "Raw output" });
      const notice = drawer.getByRole("status");
      const transcript = drawer.getByRole("log", { name: "Raw output" });
      const openDrawer = async () => { await raw.focus(); await page.keyboard.press("Enter"); await expect(drawer).toBeVisible(); };

      await journey.stage(`Click Raw output again to close it at ${width} in ${colorScheme}`, async () => {
        // The modal drawer covers the page, so the pointer goes where the button is seen.
        const centre = async (target: Locator) => { const box = (await target.boundingBox())!; return [box.x + box.width / 2, box.y + box.height / 2] as const; };
        // At 1280 the drawer covers the button; a wider desktop leaves it in view.
        const viewport = page.viewportSize()!;
        if (!phone) await page.setViewportSize({ width: 1920, height: 1080 });
        const button = await centre(raw);
        const interrupted = interrupts(hub).length;
        for (const round of ["first", "second"]) {
          await page.mouse.click(...button);
          await expect(drawer, `${round} open`).toBeVisible();
          await expect(raw).toHaveAttribute("aria-expanded", "true");
          await expect(transcript).toContainText("The supervisor is ready.");
          await page.mouse.click(...await centre(transcript));
          await page.mouse.click(...await centre(interrupt));
          await page.mouse.move(...await centre(transcript));
          await page.mouse.down();
          await page.mouse.move(...button);
          await page.mouse.up();
          await expect(drawer, "reading, Interrupt's place and a drag out of the text leave it open").toBeVisible();
          await page.mouse.click(...button);
          await expect(drawer, `${round} close`).toBeHidden();
          await expect(raw).toHaveAttribute("aria-expanded", "false");
          await expect(raw).toBeFocused();
        }
        expect(interrupts(hub), "nothing behind the drawer was pressed").toHaveLength(interrupted);
        await page.mouse.click(...button);
        await drawer.getByRole("button", { name: "Close raw output" }).click();
        await expect(drawer).toBeHidden();
        await expect(raw).toBeFocused();
        await page.setViewportSize(viewport);
      });

      await journey.stage(`A page that never comes back is said to be unanswered at ${width} in ${colorScheme}`, async () => {
        pane.silent = true;
        await openDrawer();
        await expect(notice).toHaveText("Reading the terminal…");
        await expect(notice).toBeInViewport({ ratio: 1 });
        await page.clock.fastForward(6_000);
        await expect(notice).toHaveText("The terminal has not answered. Asking again…");
      });

      await journey.stage(`The quiet terminal is read once it answers at ${width} in ${colorScheme}`, async () => {
        pane.silent = false;
        await page.clock.fastForward(6_000);
        await expect(transcript).toContainText("The supervisor is ready.");
        await expect(notice).toBeHidden();
        pane.epoch = 1;
        pane.rows = ["The supervisor restarted."];
        hub.announce(PELICAN);
        await expect(transcript).toContainText("The supervisor restarted.");
        await expect(transcript).not.toContainText("The supervisor is ready.");
      });

      await journey.stage(`A blank terminal says so at ${width} in ${colorScheme}`, async () => {
        await page.keyboard.press("Escape");
        await expect(drawer).toBeHidden();
        pane.rows = Array.from({ length: 28 }, () => "");
        await openDrawer();
        await expect(notice).toHaveText("The terminal shows no text right now.");
        await expect(transcript.getByRole("paragraph")).toHaveCount(0);
        await page.keyboard.press("Escape");
        await expect(drawer).toBeHidden();
      });
    });
  });
}
