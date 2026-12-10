import { test, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { currentModel, sessionUsage } from "./controls-world";
test.use({ viewport: { width: 1280, height: 800 } });
test("HUB-J27 debug header", journeyPart, async ({ page, journey }) => {
  const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const, ...currentModel("claude"), usage: sessionUsage("claude"), mcp_version: "9.99.1", installed_version: "9.99.2" })) };
  await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
  await journey.open();
  await page.getByRole("button", { name: /^cas-src on / }).click();
  await page.waitForTimeout(1500);
  await page.screenshot({ path: "/mnt/rewind/cas/scratch/1449/header-1280.png", clip: { x: 0, y: 0, width: 1280, height: 140 } });
  const rects = await page.evaluate(() => Object.fromEntries(["[data-testid=conversation-cassy]", "[data-testid=conversation-header-actions]", ".conversation-model", ".host-where", ".conversation-identity", ".conversation-host"].map(s => { const r = document.querySelector(s)?.getBoundingClientRect(); return [s, r && [Math.round(r.left), Math.round(r.right), Math.round(r.top), Math.round(r.bottom)]]; })));
  console.log(JSON.stringify(rects));
  console.log(await page.evaluate(() => document.querySelector(".conversation-host")?.outerHTML.slice(0, 700)));
  console.log(await page.evaluate(() => [...document.querySelectorAll("#conversation-more-menu > *")].map(e => e.id).join(",")));
});
