import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { clickConversationHeaderAction, test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { currentModel, sessionUsage } from "./controls-world";
import { journeyStamp } from "./clock";
import type { FleetWorld, Machine, WorkWorld } from "./hub-double";
import type { Page } from "@playwright/test";

// cas-4f27a099: a loaded Codex supervisor as the hub reports it, with a model,
// weekly usage, Show work, a worker and enough history to scroll: the header,
// rail and thread a short desktop window has to fit.
const CODEX: Machine = { ...ATLAS, sessions: [{ ...ATLAS.sessions[0]!, harness: "codex", ...currentModel("codex"), usage: sessionUsage("codex"), mcp_version: "5.28.0", installed_version: "5.28.0", mcp_loaded_at: journeyStamp(-3_600_000) }] };
const work = (): WorkWorld => ({ supervisor: PELICAN, events: [{ id: "t:sup:1:0", kind: "thinking", session: PELICAN, agent: PELICAN, at: journeyStamp(-170_000), label: "Checking the lane", has_detail: false }], details: {} });
const fleet = (): FleetWorld => ({ agents: [{ name: "young-otter-14", status: "active", current_task: "cas-42", generation: 1 }], tasks: [{ id: "cas-42", title: "Ship the stream", status: "in_progress", assignee: "young-otter-14", updated_at: journeyStamp(-200_000) }], epics: [], focused_epic: null, spawnNames: [] });
const history = () => ({ [PELICAN]: [{ has_earlier: false, messages: [], replies: Array.from({ length: 12 }, (_, index) => (
  { notification_id: 700 + index, reply_to: null, message: `Lane note ${index + 1}: the review moved another step, in a line long enough to wrap in a narrow reading column.`, summary: "", device_id: "journey-device", kind: "answer", attachments: [], at: journeyStamp(-180_000 + index * 5_000) })) }] });

// A row is named "<project> on <machine>, …"; the row's own controls are not.
const conversationRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
// The slot is only ever created as the stage's sole child (ensureConversationStage).
const threadSlot = (page: Page) => page.getByTestId("conversation-thread-slot");

for (const colorScheme of ["light", "dark"] as const) {
  test.describe(colorScheme, () => {
    test.use({ viewport: { width: 390, height: 800 }, colorScheme });
    test(`HUB-J9 nothing beside the thread widens or covers the ${colorScheme} conversation cas_ff3d`, journeyPart, async ({ page, journey }, testInfo) => {
      const hub = await journey.hub({ machines: [CODEX], paired: ["atlas"], commands: [PELICAN], history: history(), work: { [PELICAN]: work() }, fleet: { [PELICAN]: fleet() } });
      await journey.stage("Read the phone conversation, the only thing in its stage", async () => {
        await journey.open();
        await conversationRow(page).click();
        const thread = page.getByTestId("conversation-thread");
        await expect(thread).toBeVisible();
        // cas-f285: the thread mounts straight into the stage.
        await expect(threadSlot(page)).toBeVisible();
        hub.supervisorSays(PELICAN, "The phone conversation stays readable.");
        await expect(page.getByRole("log").getByText("The phone conversation stays readable.")).toBeVisible();
        expect(await page.locator("body").ariaSnapshot(), "no terminal in the accessibility tree").not.toContain("The supervisor is ready.");
        const geometry = await page.locator('#conversation-stage > [data-testid="conversation-thread-slot"]').evaluate((slot) => {
          const box = (node: Element) => {
            const r = node.getBoundingClientRect();
            const s = getComputedStyle(node);
            return { tag: node.tagName, className: node.className, x: r.x, y: r.y, width: r.width, height: r.height, scrollWidth: node.scrollWidth, clientWidth: node.clientWidth, display: s.display, visibility: s.visibility, position: s.position, pointerEvents: s.pointerEvents };
          };
          const thread = slot.querySelector<HTMLElement>(".conversation-reading")!;
          const r = thread.getBoundingClientRect();
          const hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
          return { slot: box(slot), thread: box(thread), grid: box(slot.parentElement!), stageChildren: slot.parentElement!.children.length, hitInReadingSurface: !!hit && thread.contains(hit), pageWidth: document.documentElement.scrollWidth, viewport: innerWidth };
        });
        mkdirSync(testInfo.outputDir, { recursive: true });
        writeFileSync(join(testInfo.outputDir, "geometry.json"), JSON.stringify(geometry, null, 2));
        expect(geometry.hitInReadingSurface, "the reader receives the hit").toBe(true);
        expect(geometry.stageChildren, "the thread's slot is the stage's only child").toBe(1);
        expect(geometry.thread.scrollWidth).toBeLessThanOrEqual(geometry.thread.clientWidth + 1);
        expect(geometry.pageWidth).toBeLessThanOrEqual(geometry.viewport);
        expect(geometry.grid.scrollWidth, "nothing widens the conversation").toBeLessThanOrEqual(geometry.grid.clientWidth + 1);
        expect(geometry.slot.scrollWidth, "nothing in the thread slot overflows it").toBeLessThanOrEqual(geometry.slot.clientWidth + 1);
      });
      await journey.stage("Open Raw output and return to the same readable conversation", async () => {
        const raw = page.getByRole("button", { name: "Raw output", exact: true });
        await raw.click();
        const drawer = page.getByRole("dialog", { name: "Raw output" });
        await expect(drawer).toBeVisible();
        await expect(drawer.getByRole("log", { name: "Raw output" })).toContainText("The supervisor is ready.");
        // On a phone it is a bottom sheet across the width, inside the page.
        const sheet = (await drawer.boundingBox())!;
        expect(Math.round(sheet.x + sheet.width), "the sheet spans the width").toBe(390);
        expect(Math.round(sheet.y + sheet.height), "the sheet sits on the bottom edge").toBe(800);
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
        await drawer.getByRole("button", { name: "Close raw output" }).click();
        await expect(drawer).toBeHidden();
        await expect(raw).toBeFocused();
        await expect(page.getByRole("log").getByText("The phone conversation stays readable.")).toBeVisible();
        const grid = page.locator("#conversation-stage");
        expect(await grid.evaluate((node) => node.scrollWidth <= node.clientWidth + 1)).toBe(true);
      });
      await journey.stage("In a short desktop window, read and scroll the thread with a draft and Send in view, and reach both panels", async () => {
        const draft = page.getByRole("textbox", { name: "Your message" });
        const send = page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true });
        const list = page.getByRole("navigation", { name: "Choose a supervisor" });
        const log = page.getByRole("log");
        // Begun on the phone and finished in each desktop window: the draft is kept and still takes typing.
        let text = "Hold the";
        await draft.fill(text);
        const bounds: Record<string, unknown> = {};
        for (const [height, more] of [[500, " Mac"], [600, " lane."]] as const) {
          await page.setViewportSize({ width: 849, height });
          await expect(list).toBeVisible();
          await expect(draft).toHaveValue(text);
          await draft.pressSequentially(more);
          text += more;
          await expect(draft).toHaveValue(text);
          // cas-4f27a099: at 849 x 500 the pane measured 227 x 0 and Send ended 12px under the window.
          await expect.poll(async () => {
            const measured = await page.evaluate(() => {
              const box = (selector: string) => { const r = document.querySelector(selector)!.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height, bottom: r.bottom }; };
              return { pane: box('[data-testid="conversation-thread"]'), draft: box("#message-text"), send: box("#message-send"), composer: box(".conversation-composer") };
            });
            bounds[`849x${height}`] = measured;
            return { paneWide: measured.pane.width >= 448, paneTall: measured.pane.height >= 160, draftInView: measured.draft.y >= measured.pane.bottom && measured.draft.bottom <= height, sendInView: measured.send.y >= measured.pane.bottom && measured.send.bottom <= measured.composer.bottom && measured.composer.bottom <= height };
          }, { message: `the thread pane, draft and Send keep their room at 849 x ${height} in ${colorScheme}` }).toEqual({ paneWide: true, paneTall: true, draftInView: true, sendInView: true });
          await expect(log.getByText("The phone conversation stays readable.")).toBeInViewport({ ratio: 1 });
          await log.hover();
          await page.mouse.wheel(0, -20_000);
          await expect(log.getByText("No earlier history")).toBeInViewport({ ratio: 1 });
          await expect(log.getByText(/^Lane note 1:/)).toBeInViewport();
          await page.mouse.wheel(0, 20_000);
          await expect(log.getByText("The phone conversation stays readable.")).toBeInViewport({ ratio: 1 });
        }
        writeFileSync(join(testInfo.outputDir, "desktop-bounds.json"), JSON.stringify(bounds, null, 2));
        // The rail is folded to its track here; its button opens it over the thread.
        const rail = page.getByRole("complementary", { name: "Conversation context" });
        const fold = page.getByRole("button", { name: "Tasks & progress", exact: true });
        await expect(fold).toHaveAttribute("aria-expanded", "false");
        await expect(rail.getByRole("heading", { name: "Tasks & progress" })).toBeHidden();
        await fold.click();
        await expect(rail.getByRole("heading", { name: "Tasks & progress" })).toBeInViewport({ ratio: 1 });
        await expect(rail.getByText("young-otter-14")).toBeVisible();
        // Forced colours drop the shadow and the panel tone: the open rail still covers the thread and keeps an edge.
        await page.emulateMedia({ forcedColors: "active" });
        const cover = await rail.evaluate((node) => { const style = getComputedStyle(node); return { fill: style.backgroundColor, edge: style.borderLeftStyle, line: style.borderLeftColor }; });
        expect(cover.fill, `the open rail is opaque in forced colours, ${colorScheme}`).not.toMatch(/rgba\(.*, 0\)|transparent/);
        expect(cover.edge, `the open rail keeps an edge in forced colours, ${colorScheme}`).toBe("solid");
        expect(cover.line, `the edge stands out from the fill in forced colours, ${colorScheme}`).not.toBe(cover.fill);
        await page.emulateMedia({ forcedColors: null });
        await page.keyboard.press("Escape");
        await expect(fold).toBeFocused();
        await expect(rail.getByRole("heading", { name: "Tasks & progress" })).toBeHidden();
        // One pixel narrower is the phone: the same draft, the list behind Back, the tasks in their sheet.
        await page.setViewportSize({ width: 848, height: 500 });
        await expect(draft).toHaveValue("Hold the Mac lane.");
        await expect(page.getByRole("button", { name: "Conversations", exact: true })).toBeVisible();
        await clickConversationHeaderAction(page, "#conversation-fleet");
        const sheet = page.getByRole("dialog", { name: "Tasks & progress" });
        await expect(sheet.getByText("young-otter-14")).toBeVisible();
        await page.keyboard.press("Escape");
        await expect(sheet).toBeHidden();
        await page.setViewportSize({ width: 849, height: 500 });
        await expect(list).toBeVisible();
        await expect(draft).toHaveValue("Hold the Mac lane.");
        const sent = hub.nextSend();
        await send.click();
        expect(await sent).toMatchObject({ machine: "atlas", target: PELICAN, text: "Hold the Mac lane." });
        hub.answerLatest(PELICAN, "Holding the Mac lane.");
        await expect(log.getByText("Holding the Mac lane.")).toBeInViewport({ ratio: 1 });
        await expect(draft).toHaveValue("");
      });
    });
  });
}
