import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { openConversation } from "./responsive-goals";

test("HUB-J4 long replies and consecutive updates stay complete offline and on reconnect", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
  const message = "確認中。".repeat(6_000) + "\n\nFinal line of the report.";
  const log = page.getByRole("log");
  const turns = log.getByTestId("conversation-turn");
  const check = async () => {
    await expect(turns).toHaveText([message, "First progress update", "Second progress update"], { useInnerText: true });
    await expect(turns.getByText("Final line of the report.", { exact: true })).toBeVisible();
    expect(await turns.evaluateAll(nodes => nodes.every(node => node.scrollHeight <= node.clientHeight + 1))).toBe(true);
  };
  await journey.stage("Read through the last line on desktop and phone", async () => {
    await journey.open();
    await openConversation(page, "cas-src");
    await hub.socketOpen(PELICAN);
    hub.supervisorSays(PELICAN, message);
    hub.supervisorSays(PELICAN, "First progress update", { kind: "status" });
    hub.supervisorSays(PELICAN, "Second progress update", { kind: "status" });
    await expect.poll(() => hub.persistedReplies.length).toBe(3);
    await check();
    await page.setViewportSize({ width: 390, height: 844 });
    await check();
  });
  await journey.stage("Reload offline and reconnect without duplicating a turn", async () => {
    await hub.down("atlas", { sockets: "close" });
    await page.reload();
    await check();
    const requests = hub.historyRequests.length;
    await hub.up("atlas");
    await expect.poll(() => hub.historyRequests.length, { timeout: 30_000 }).toBeGreaterThan(requests);
    await check();
  });
});
