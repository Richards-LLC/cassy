import { test, expect, journeyPart } from "./journey";
import { ATLAS, STUDIO, PELICAN, OTTER } from "./world";
import { openConversation, showConversationList } from "./responsive-goals";
import { journalRows } from "./commander-journal-storage";

for (const viewport of [{ width: 390, height: 844 }, { width: 1280, height: 800 }]) {
  test.describe(`Width ${viewport.width}`, () => {
    test.use({ viewport });
    test(`HUB-J4 complete replies survive storage failure and reconnect at ${viewport.width}`, journeyPart, async ({ page, journey }) => {
      const atlas = structuredClone(ATLAS);
      const session = atlas.sessions[0]!;
      session.database_id = "db-atlas";
      const hub = await journey.hub({ machines: [atlas, STUDIO], paired: ["atlas", "studio"], multiplex: true });
      const log = page.getByRole("log");
      const message = "検証済みの結果です。".repeat(6600) + "END";
      const texts = [message, "First status", "Second status", "First progress", "Second progress"];
      const turns = log.getByTestId("conversation-turn");
      const complete = async () => {
        await expect.poll(async () => (await turns.allTextContents()).map((text, i) => text === texts[i])).toEqual(texts.map(() => true));
        await expect(log.getByRole("button", { name: "Show all" })).toHaveCount(0);
        expect(await turns.filter({ hasText: "END" }).evaluate(node => node.scrollHeight <= node.clientHeight + 1)).toBe(true);
      };
      await journey.stage("A failed commit withholds the receipt until Retry saving succeeds", async () => {
        await journey.open();
        await openConversation(page, "gabber-studio");
        await hub.socketOpen(OTTER);
        const other = hub.supervisorSays(OTTER, "Other machine");
        await expect.poll(() => hub.persistedReplies.some(row => row.notification_id === other)).toBe(true);
        await openConversation(page, "cas-src");
        await hub.socketOpen(PELICAN);
        await page.evaluate(() => {
          const put = IDBObjectStore.prototype.put;
          IDBObjectStore.prototype.put = function(...args) {
            const request = put.apply(this, args);
            if (this.name === "replies") {
              IDBObjectStore.prototype.put = put;
              this.transaction.abort();
            }
            return request;
          };
        });
        const id = hub.supervisorSays(PELICAN, message);
        const retry = log.getByRole("button", { name: "Retry saving" });
        await expect(retry).toBeVisible();
        expect(hub.persistedReplies.some(row => row.notification_id === id)).toBe(false);
        await retry.click();
        await expect.poll(() => hub.persistedReplies.some(row => row.notification_id === id)).toBe(true);
        for (const text of texts.slice(1)) session.notification_head = hub.supervisorSays(PELICAN, text, { kind: text.endsWith("status") ? "status" : "progress" });
        await expect.poll(() => hub.persistedReplies.filter(row => row.session === PELICAN).length).toBe(texts.length);
        await complete();
      });
      await journey.stage("Binding and detaching a feed leaves the live conversation intact", async () => {
        for (const project of ["bound-project", undefined]) {
          session.feed_project_id = project;
          await hub.announceCatalog("atlas", { added: [PELICAN] });
          await complete();
        }
      });
      await journey.stage("An offline reload and hub replay each show every update once in order", async () => {
        await hub.down("atlas", { sockets: "close" });
        await page.reload();
        await complete();
        const before = hub.persistedReplies.length;
        await hub.up("atlas");
        await page.evaluate(() => window.dispatchEvent(new Event("online")));
        await expect.poll(() => hub.persistedReplies.length, { timeout: 20_000 }).toBeGreaterThan(before);
        await complete();
      });
      await journey.stage("Removing and pairing again keeps only new replies and preserves the other machine", async () => {
        await showConversationList(page);
        await page.getByRole("complementary", { name: "Supervisor conversations" }).getByRole("button", { name: /^2 paired machines/i }).click();
        const row = page.getByTestId("paired-machine").filter({ hasText: "Atlas" });
        await row.getByRole("button", { name: "Remove from this browser" }).click();
        await row.getByRole("button", { name: "Confirm removal" }).click();
        await expect(row).toHaveCount(0);
        expect((await journalRows(page, "replies")).map(row => row.reply?.message)).toEqual(["Other machine"]);
        await hub.seedPaired();
        await page.reload();
        await openConversation(page, "cas-src");
        await hub.socketOpen(PELICAN);
        const id = hub.supervisorSays(PELICAN, "After pairing");
        await expect.poll(() => hub.persistedReplies.some(row => row.notification_id === id)).toBe(true);
        await expect(turns).toHaveText(["After pairing"]);
        expect((await journalRows(page, "replies")).map(row => row.reply?.message)).toEqual(["After pairing", "Other machine"]);
      });
    });
  });
}
