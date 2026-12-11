import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { openConversation } from "./responsive-goals";

test.use({ viewport: { width: 390, height: 844 } });

test("HUB-J4 a long older reply keeps its answer and expands on the phone without losing your place", journeyPart, async ({ page, journey }, testInfo) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const answer = "Ready to ship. The release checks are green.";
  const message = [answer, ...Array.from({ length: 16 }, (_, i) => `Evidence ${i + 1}: the release gate recorded this result and the reviewer can inspect the complete report.`), "[Read the complete report](https://example.org/report)"].join("\n\n");
  const reply = page.getByRole("log").getByTestId("conversation-turn").filter({ hasText: answer });
  const thread = page.getByTestId("conversation-thread");
  const artifacts = process.env.REPLY_FOLD_QA ?? testInfo.outputPath("reply-fold");
  mkdirSync(artifacts, { recursive: true });

  await journey.stage("The newest reply stays open; an older reply keeps its answer above Show all", async () => {
    await journey.open();
    await openConversation(page, "cas-src");
    await hub.socketOpen(PELICAN);
    hub.supervisorSays(PELICAN, message);
    await expect(reply).toBeVisible();
    await expect(reply.getByRole("button", { name: "Show all", exact: true })).toHaveCount(0);
    hub.supervisorSays(PELICAN, "The latest update stays open.");
    const show = reply.getByRole("button", { name: "Show all", exact: true });
    await expect(show).toHaveAttribute("aria-expanded", "false");
    await show.focus();
    await reply.evaluate(node => {
      const thread = node.closest<HTMLElement>(".thread")!;
      thread.scrollTop += node.getBoundingClientRect().top - thread.getBoundingClientRect().top;
    });
    await expect(reply.getByText(answer, { exact: true })).toBeInViewport();
    await expect(show).toBeInViewport();
    await expect(reply.getByRole("link", { name: "Read the complete report" })).toHaveCount(0);
    await page.screenshot({ path: join(artifacts, "phone-folded.png") });
  });

  await journey.stage("Keyboard expansion keeps the reading position and reveals the complete accessible reply", async () => {
    const show = reply.getByRole("button", { name: "Show all", exact: true });
    await expect(show).toBeFocused();
    const before = await thread.evaluate(node => node.scrollTop);
    await page.keyboard.press("Enter");
    const less = reply.getByRole("button", { name: "Show less", exact: true });
    await expect(less).toHaveAttribute("aria-expanded", "true");
    await expect.poll(() => thread.evaluate(node => node.scrollTop)).toBeCloseTo(before, 0);
    await expect(reply.getByRole("link", { name: "Read the complete report" })).toHaveCount(1);
    await page.screenshot({ path: join(artifacts, "phone-expanded.png") });
  });

  await journey.stage("Reload keeps this message expanded on the same device", async () => {
    await page.reload();
    await openConversation(page, "cas-src");
    await expect(reply.getByRole("button", { name: "Show less", exact: true })).toHaveAttribute("aria-expanded", "true");
    await expect(reply.getByRole("link", { name: "Read the complete report" })).toHaveCount(1);
  });
});
