import { activate, phoneLayout, showConversationList } from "./responsive-goals";
import { test, expect, journeyPart } from "./journey";
import { ATLAS, STUDIO } from "./world";
import { SCOPES } from "./hub-double";
import type { Locator, Page } from "@playwright/test";

const pairDialog = (page: Page) => page.getByRole("dialog", { name: "Pair a machine", exact: true });
const technicalDetails = (dialog: Locator) => dialog.getByTestId("pair-technical");
const technicalSummary = (dialog: Locator) => technicalDetails(dialog).getByText("Technical details", { exact: true });
const pairedMachine = (machines: Locator, label: string) => machines.getByTestId("paired-machine").filter({ has: machines.page().getByRole("heading", { name: label, exact: true }) });
const permission = (page: Page, machine: Locator, kind: "operate" | "manage") => machine.getByTestId("fleet-permission").and(page.locator(`[data-permission="${kind}"]`));

const EARLIER_TOKEN = "Zq3VbXo8Zt1nA4wLr9cYp2KdJ6sHf0uEiMgTxBvNyRa";

test("HUB-J2 pair a link that grants factory:manage, and see a pairing without it named (cas-d382)", journeyPart, async ({ page, journey }) => {
  const phone = await phoneLayout(page);
  const hub = await journey.hub({ machines: [ATLAS, STUDIO], paired: ["studio"], scopes: { studio: SCOPES } });
  const dialog = pairDialog(page);
  const MANAGE_TOKEN = "M3VbXo8Zt1nA4wLr9cYp2KdJ6sHf0uEiMgTxBvNyRaQ";
  await journey.stage("Open a link that grants factory:manage", async () => {
    await journey.open();
    await page.evaluate((hash) => { location.hash = hash; }, `pair=${MANAGE_TOKEN}&hub=atlas&hub_url=https%3A%2F%2Fatlas.test&machine=Atlas%20%C2%B7%20Linux&scopes=machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt,factory:manage`);
    await expect(dialog.getByRole("textbox", { name: "Machine's hub address", exact: true })).toBeVisible();
    await expect(dialog.getByTestId("pair-lead").first()).toBeVisible();
    if (!phone) {
      await technicalSummary(dialog).click();
      await expect(dialog.getByRole("checkbox", { name: "factory:manage", exact: true })).toBeChecked();
    }
    await dialog.getByRole("textbox", { name: "Your name" }).fill("Daniel");
  });
  await journey.stage("Pair, and the pairing holds factory:manage", async () => {
    await activate(page, dialog.getByRole("button", { name: "Pair", exact: true }));
    await expect(dialog).toBeHidden();
    expect(hub.exchanges).toHaveLength(1);
    expect(hub.exchanges[0]?.requested_scopes).toEqual(["machine-read", "session-read", "pane-read", "pane-input", "message-send", "pane-interrupt", "factory-manage"]);
  });
  await journey.stage("Paired machines names each pairing's fleet permissions", async () => {
    await showConversationList(page);
    await activate(page, page.getByRole("button", { name: /^2 paired machines / }));
    const machines = page.getByRole("dialog", { name: "Paired machines", exact: true });
    await expect(machines).toBeVisible();
    const atlas = pairedMachine(machines, ATLAS.label);
    const studio = pairedMachine(machines, STUDIO.label);
    await expect(permission(page, atlas, "manage").getByTestId("fleet-permission-state")).toBeVisible();
    await expect(permission(page, atlas, "manage").getByTestId("fleet-permission-name")).toBeVisible();
    const manage = permission(page, studio, "manage");
    const copy = manage.getByRole("button", { name: "Copy command" });
    if (phone) await activate(page, copy);
    else {
      await copy.focus();
      await page.keyboard.press("Enter");
    }
    expect(await page.evaluate(() => navigator.clipboard.readText())).toMatch(/--scopes machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt,factory:manage$/);
    const allow = permission(page, studio, "operate").getByRole("button", { name: "Allow managing workers" });
    await activate(page, allow);
    await expect(allow).toBeVisible();
    await activate(page, allow);
    await expect(permission(page, studio, "operate").getByTestId("fleet-permission-state")).toBeVisible();
  });
});

for (const scheme of ["light", "dark"] as const) {
  test.describe(`phone touch ${scheme}`, () => {
    test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true, colorScheme: scheme });

    test(`HUB-J2 a tap opens Technical details on a scrolled invitation form, phone ${scheme} (cas-207a)`, journeyPart, async ({ page, journey }) => {
      await journey.hub({ machines: [ATLAS, STUDIO] });
      const dialog = pairDialog(page);
      const form = dialog.locator("#pair-form");
      const name = dialog.getByRole("textbox", { name: "Your name" });
      const summary = technicalSummary(dialog);

      await journey.stage("Scroll the focused invitation form and tap Technical details", async () => {
        await page.goto(`./#pair=${EARLIER_TOKEN}&hub=studio&hub_url=https%3A%2F%2Fstudio.test&machine=Studio%20Mac&scopes=machine:read,session:read,pane:read`);
        await expect(dialog.getByRole("textbox", { name: /Machine name/ })).toHaveValue("Studio Mac");
        await expect(name).toBeFocused();
        await summary.scrollIntoViewIfNeeded();
        const scrolled = await form.evaluate((element) => element.scrollTop);
        expect(scrolled, "the disclosure sits below the form's first screen").toBeGreaterThan(0);

        await summary.tap();

        await expect(technicalDetails(dialog)).toHaveAttribute("open", "");
        await page.clock.runFor(100);
        await expect(technicalDetails(dialog)).toHaveAttribute("open", "");
        for (const scope of ["machine:read", "session:read", "pane:read"]) {
          await expect(dialog.getByRole("checkbox", { name: scope, exact: true })).toBeChecked();
        }
        await expect(dialog.getByRole("checkbox", { name: "message:send not granted by this invitation", exact: true })).toBeDisabled();
        expect(await form.evaluate((element) => element.scrollTop), "form scroll after the tap").toBeGreaterThanOrEqual(scrolled);
        await expect(summary).toBeInViewport();
        await expect(name).not.toBeFocused();
        expect(new URL(page.url()).hash, "the secret leaves the address bar").toBe("");
      });
    });
  });
}
