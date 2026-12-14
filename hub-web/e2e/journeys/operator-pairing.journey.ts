import { test, expect, holdPageClock, journeyPart } from "./journey";
import { SCOPES } from "./hub-double";
import { ATLAS } from "./world";
import type { Page } from "@playwright/test";

// A row is named "<project> on <machine>, …"; the row's own controls are not.
const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
// The palette stays in the DOM when closed, so its rows are read with includeHidden.
const palette = (page: Page) => page.getByRole("dialog", { name: "Commands", includeHidden: true });
const pairingEntry = (page: Page) => palette(page).locator('[data-palette-action="pairing-link"]');
// With the list's search field on screen, the first Control+k goes to it (journey F8) and the second opens the palette.
const openCommands = async (page: Page) => {
  await page.keyboard.press("Control+k");
  if (!(await palette(page).isVisible())) await page.keyboard.press("Control+k");
};
const dialog = (page: Page) => page.getByRole("dialog", { name: "Create a pairing link", exact: true });
const card = (page: Page) => page.getByTestId("pairing-card");

// cas-b5c8: the operator makes a read-only pairing link from Commander, with
// no terminal. `cas hub pair` refuses an agent's context; this asks the hub
// from the verified operator device, after a confirm that names the origin and
// the scopes. The hub double answers like POST /v1/operator/pairings; the Rust
// hub tests own the guard, the audit rows and the QR encoding.
for (const [width, colorScheme, part] of [[1280, "light", false], [390, "dark", true], [390, "light", true], [1280, "dark", true]] as const) {
  test.describe(`pairing link ${width} ${colorScheme} cas_b5c8`, () => {
    test.use({ viewport: { width, height: 844 }, colorScheme });
    const body = async ({ page, journey }: { page: Page; journey: any }) => {
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
      await journey.stage("Open Commands on a conversation", async () => {
        await journey.open();
        await expect(conversationRow(page)).toBeVisible();
        const holdCompactClick = width === 390 && colorScheme === "light";
        if (holdCompactClick) await holdPageClock(page);
        try {
          // Replay CI's click and Ctrl+K sequence before the compact mouse
          // click's deferred paint can run.
          await conversationRow(page).click();
          await openCommands(page);
          await expect(palette(page)).toBeVisible();
          await expect(pairingEntry(page)).toBeVisible();
          await expect(pairingEntry(page)).toContainText("A read-only link for another device");
        } finally {
          if (holdCompactClick) await page.clock.resume();
        }
      });
      await journey.stage("The confirm names the origin and the scopes", async () => {
        await pairingEntry(page).click();
        await expect(dialog(page)).toBeVisible();
        await expect(dialog(page).getByRole("textbox", { name: /Open the link on/ })).toHaveValue(/^http/);
        await expect(dialog(page)).toContainText("machine:read, session:read, pane:read");
        await expect(dialog(page)).toContainText("Atlas · Linux");
        await expect(dialog(page).getByRole("button")).toHaveText(["Cancel", "Create link"]);
      });
      await journey.stage("Escape sends nothing", async () => {
        await page.keyboard.press("Escape");
        await expect(dialog(page)).toHaveCount(0);
        await expect(page.getByTestId("conversation-heading").getByRole("heading", { name: "cas-src", exact: true })).toBeVisible();
        expect(hub.operatorPairings).toHaveLength(0);
      });
      await journey.stage("A bad address says so and sends nothing", async () => {
        await openCommands(page);
        await pairingEntry(page).click();
        const origin = dialog(page).getByRole("textbox", { name: /Open the link on/ });
        const real = await origin.inputValue();
        await origin.fill("laptop");
        await dialog(page).getByRole("button", { name: "Create link" }).click();
        await expect(origin).toHaveAttribute("aria-invalid", "true");
        await expect(origin).toBeFocused();
        expect(hub.operatorPairings).toHaveLength(0);
        await origin.fill(`${real}/`);
        await expect(origin).toHaveAttribute("aria-invalid", "false");
      });
      await journey.stage("Create link shows the link and its QR in the thread", async () => {
        await dialog(page).getByRole("button", { name: "Create link" }).click();
        await expect(dialog(page)).toHaveCount(0);
        await expect(card(page)).toBeVisible();
        await expect(card(page).getByRole("heading", { name: "Read-only pairing link" })).toBeVisible();
        await expect(card(page).getByTestId("pairing-link")).toContainText("#pair=journey-token-1");
        await expect(card(page).getByRole("img", { name: "QR code for the pairing link" })).toBeVisible();
        await expect(card(page).getByRole("button", { name: "Copy link" })).toBeFocused();
        expect(hub.operatorPairings.map((call: any) => [call.status, call.body.scopes, /^https?:\/\/[^/]+$/.test(call.body.origin)]))
          .toEqual([[200, ["machine-read", "session-read", "pane-read"], true]]);
        await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
      });
      await journey.stage("An expired link says so and offers a new one", async () => {
        await page.clock.fastForward(11 * 60_000);
        await expect(card(page)).toContainText("Expired");
        await expect(card(page).getByTestId("pairing-link")).toHaveCount(0);
        await expect(card(page).getByRole("img")).toHaveCount(0);
        await card(page).getByRole("button", { name: "Create a new link" }).click();
        await expect(dialog(page)).toBeVisible();
        await dialog(page).getByRole("button", { name: "Cancel" }).click();
        expect(hub.operatorPairings).toHaveLength(1);
        await card(page).getByRole("button", { name: "Dismiss" }).click();
        await expect(card(page)).toHaveCount(0);
      });
    };
    if (part) test(`HUB-J29 pairing link ${width} ${colorScheme} cas_b5c8`, journeyPart, body);
    else test(`HUB-J29 pairing link ${width} ${colorScheme} cas_b5c8`, body);
  });
}

test.describe("pairing link without pane:input cas_b5c8", () => {
  test.use({ viewport: { width: 1280, height: 844 }, colorScheme: "light" });
  test("HUB-J29 a read-only pairing is not offered the action", journeyPart, async ({ page, journey }) => {
    const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: SCOPES.filter((scope) => scope !== "pane-input") } });
    await journey.stage("A pairing without pane:input", async () => {
      await journey.open();
      await conversationRow(page).click();
      await expect(page.getByTestId("conversation-heading").getByRole("heading", { name: "cas-src", exact: true })).toBeVisible();
      await openCommands(page);
      await expect(palette(page)).toBeVisible();
      await expect(pairingEntry(page)).toHaveCount(0);
      expect(hub.operatorPairings).toHaveLength(0);
    });
  });
});
