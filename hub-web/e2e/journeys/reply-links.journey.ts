import { test, expect, journeyPart } from "./journey";
import { activate, openConversation } from "./responsive-goals";
import { ATLAS, PELICAN } from "./world";
import type { FleetWorld } from "./hub-double";

for (const [zone, clock] of [["America/New_York", "10:30 AM"], ["America/Los_Angeles", "7:30 AM"]] as const) {
  test.describe(`reply links in ${zone}`, () => {
    test.use({ viewport: { width: 390, height: 844 }, timezoneId: zone });
    test("HUB-J7 reply chips answer once, tasks stay live and times follow the phone", journeyPart, async ({ page, journey }) => {
      const fleet: FleetWorld = {
        agents: [],
        tasks: [{ id: "cas-1234", title: "Docs lane", status: "in_progress", assignee: PELICAN, updated_at: "2026-12-10T15:00:00Z" }],
        epics: [], focused_epic: null, spawnNames: [],
      };
      const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], fleet: { [PELICAN]: fleet } });
      let question = 0;
      const log = page.getByRole("log");
      const options = log.locator(".reply-option");

      await journey.stage("A reply offers choices, live work and the phone's local time", async () => {
        await journey.open();
        await openConversation(page, "cas-src");
        await expect.poll(() => hub.hasSocket(PELICAN), { timeout: 15_000 }).toBe(true);
        question = hub.supervisorSays(PELICAN, "Choose the next step.\n\n[Ship](reply:Ship%20it%20%26%20watch) [Hold](reply:Hold) [Review](reply:Review)\n\n[Docs lane](task:cas-1234) · [Release](time:2026-12-10T15:30:00Z)\n\n[Unknown](task:cas-dead) [Bad time](time:tomorrow) [Bad answer](reply:%ZZ)");
        await expect(options).toHaveCount(3);
        await expect(log.getByRole("button", { name: "Docs lane · In progress", exact: true })).toBeVisible();
        await expect(log.locator('time[datetime="2026-12-10T15:30:00Z"]')).toHaveText(clock);
        await expect(log).toContainText("Unknown Bad time Bad answer");
        expect(hub.sends).toHaveLength(0);
      });

      await journey.stage("One tap sends the exact answer and settles every choice", async () => {
        const sent = hub.nextSend();
        await activate(page, log.getByRole("button", { name: "Ship it & watch", exact: true }));
        expect(await sent).toMatchObject({ target: PELICAN, text: "Ship it & watch", in_reply_to: question });
        hub.queueLatest(PELICAN);
        await expect(options).toHaveCount(3);
        for (const option of await options.all()) {
          await expect(option).toBeDisabled();
          await expect(option).toHaveAttribute("data-answered", "true");
        }
        await expect(options.nth(0)).toHaveAttribute("data-chosen", "true");
        await expect(options.nth(1)).not.toHaveAttribute("data-chosen");
        await expect(options.nth(2)).not.toHaveAttribute("data-chosen");
        expect(hub.sends).toHaveLength(1);
        await expect(log).toContainText("Ship it & watch");
      });

      await journey.stage("The task changes state without a reload and opens its progress row", async () => {
        fleet.tasks[0]!.status = "awaiting_merge";
        await hub.emitMachineEvent("atlas", "fleet_changed", PELICAN);
        const task = log.getByRole("button", { name: "Docs lane · Awaiting merge", exact: true });
        await expect(task).toBeVisible();
        await activate(page, task);
        const row = page.getByTestId("status-task").filter({ hasText: "Docs lane" });
        await expect(row).toBeVisible();
        await expect(row).toContainText("Awaiting merge");
        await expect(row).toBeFocused();
      });

      await journey.stage("A reload keeps the choices answered and the clock local", async () => {
        await page.reload();
        await openConversation(page, "cas-src");
        await expect(options).toHaveCount(3);
        for (const option of await options.all()) {
          await expect(option).toBeDisabled();
          await expect(option).toHaveAttribute("data-answered", "true");
        }
        await expect(options.nth(0)).toHaveAttribute("data-chosen", "true");
        await expect(options.nth(1)).not.toHaveAttribute("data-chosen");
        await expect(options.nth(2)).not.toHaveAttribute("data-chosen");
        await expect(log.locator('time[datetime="2026-12-10T15:30:00Z"]')).toHaveText(clock);
        expect(hub.sends).toHaveLength(1);
      });
    });
  });
}
