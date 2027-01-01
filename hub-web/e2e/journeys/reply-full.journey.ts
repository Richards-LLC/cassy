import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { openConversation } from "./responsive-goals";

test.use({ viewport: { width: 390, height: 844 } });

test("HUB-J4 a long older reply and consecutive status updates show in full on the phone", journeyPart, async ({ page, journey }, testInfo) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const answer = "Ready to ship. The release checks are green.";
  const message = [answer, ...Array.from({ length: 60 }, (_, i) => `Evidence ${i + 1}: the release gate recorded this result and the reviewer can inspect the complete report.`), "[Read the complete report](https://example.org/report)"].join("\n\n");
  const status = "The Linux lane is green and the Mac lane is still running its last browser journey before the release can be cut.";
  const log = page.getByRole("log");
  const artifacts = process.env.REPLY_FULL_QA ?? testInfo.outputPath("reply-full");
  mkdirSync(artifacts, { recursive: true });

  await journey.stage("An older long reply and each status stay whole, live and after a reload", async () => {
    await journey.open();
    await openConversation(page, "cas-src");
    await hub.socketOpen(PELICAN);
    hub.supervisorSays(PELICAN, message);
    hub.supervisorSays(PELICAN, `First. ${status}`, { kind: "status" });
    hub.supervisorSays(PELICAN, `Second. ${status}`, { kind: "status" });
    for (const state of ["live", "reloaded"]) {
      if (state === "reloaded") await page.reload();
      for (const text of [answer, `First. ${status}`, `Second. ${status}`]) {
        const turn = log.getByTestId("conversation-turn").filter({ hasText: text });
        await expect(turn).toBeVisible();
        expect(await turn.evaluate(node => [node, ...node.querySelectorAll<HTMLElement>("*")].every(part =>
          part.scrollHeight <= part.clientHeight + 1 || getComputedStyle(part).overflowY === "visible")), `${state}: nothing clips "${text.slice(0, 7)}"`).toBe(true);
      }
      await expect(log.getByRole("link", { name: "Read the complete report" })).toHaveCount(1);
      await expect(log.getByRole("button", { name: /^Show (all|less|full update)$/ })).toHaveCount(0);
      await page.screenshot({ path: join(artifacts, `phone-statuses-${state}.png`) });
      await log.getByRole("link", { name: "Read the complete report" }).scrollIntoViewIfNeeded();
      await page.screenshot({ path: join(artifacts, `phone-long-reply-end-${state}.png`) });
    }
  });
});
