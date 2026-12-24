import { test, expect, journeyPart } from "./journey";
import { SCOPES } from "./hub-double";
import { ATLAS, STUDIO } from "./world";
import type { Page, Route } from "@playwright/test";

const sheet = (page: Page) => page.locator(".broadcast-sheet");
const openSheet = async (page: Page) => {
  await page.locator("#command-palette-toggle").click();
  await page.locator("[data-palette-action='broadcast']").click();
  await expect(sheet(page).getByLabel("Message")).toBeFocused();
};
const PROJECTS = ["cassy", "gabber-studio", "violet", "a-project-with-a-rather-long-folder-name"];
const SUPERVISORS = PROJECTS.map((project, i) => ({ session: `s${i}`, started_at: null, supervisor: `patient-pelican-${i}`, project }));
const TEXT = "Pause merges until 5 PM. Finish what is in flight.";

// GH #2931: the operator messages all their own live supervisors at once. The
// /v1/broadcast answers are routed here; the Rust hub tests own whose
// supervisors are listed, the audit rows and the client_ref replay.
for (const [width, colorScheme] of [[1280, "light"], [390, "dark"]] as const) {
  test.describe(`broadcast ${width} ${colorScheme}`, () => {
    test.use({ viewport: { width, height: 844 }, colorScheme });
    const body = async ({ page, journey }: { page: Page; journey: any }) => {
      await journey.hub({
        machines: [ATLAS, STUDIO], paired: ["atlas", "studio"],
        scopes: { atlas: [...SCOPES], studio: SCOPES.filter(scope => scope !== "pane-input") },
      });
      const sent: any[] = [];
      let previews = 0;
      await page.route("**/v1/broadcast", async (route: Route) => {
        const headers = { "access-control-allow-origin": "*", "access-control-allow-headers": "*, authorization, dpop, content-type", "access-control-allow-methods": "*" };
        const method = route.request().method();
        if (method === "OPTIONS") return route.fulfill({ status: 204, headers });
        if (method === "GET") {
          previews += 1;
          return route.fulfill({ headers, json: { machine_id: "atlas", ownership: "local_pairing", count: 4, supervisors: SUPERVISORS } });
        }
        const request = route.request().postDataJSON();
        sent.push(request);
        const statuses = ["delivered", "queued", "offline", "failed"];
        return route.fulfill({ headers, json: { client_ref: request.client_ref, recipients: SUPERVISORS.map(({ session }, i) => ({ session, status: statuses[i], ...(i === 3 && { detail: "The message could not be saved for this supervisor." }) })) } });
      });

      await journey.stage("Open Message all your supervisors from Commands", async () => {
        await journey.open();
        await openSheet(page);
      });
      await journey.stage("The sheet lists who it reaches", async () => {
        await expect(sheet(page).getByRole("status")).toHaveText("Goes to 4 live supervisors on 1 machine");
        for (const project of PROJECTS) await expect(sheet(page)).toContainText(project);
        await expect(sheet(page).locator("[data-machine='atlas']")).toContainText("Local pairing, not enrolled in an account");
        await expect(sheet(page).locator("[data-machine='studio']")).toBeVisible();
        await expect(sheet(page).locator("[data-machine='studio'] li")).toHaveCount(0);
        expect(previews).toBe(1);
      });
      await journey.stage("Escape sends nothing", async () => {
        await page.keyboard.press("Escape");
        await expect(sheet(page)).toBeHidden();
        expect(sent).toHaveLength(0);
      });
      await journey.stage("Confirm sends one message to the listed supervisors", async () => {
        await openSheet(page);
        const confirm = sheet(page).getByRole("button", { name: "Confirm and send to 4" });
        await expect(confirm).toHaveAttribute("aria-disabled", "true");
        await sheet(page).getByLabel("Message").fill(TEXT);
        await expect(confirm).toHaveAttribute("aria-disabled", "false");
        await confirm.click();
        await expect(sheet(page).getByRole("button", { name: "Done" })).toBeFocused();
        expect(sent).toEqual([{ client_ref: expect.any(String), text: TEXT, targets: SUPERVISORS.map(({ session, started_at }) => ({ session, started_at })) }]);
      });
      await journey.stage("Each supervisor shows its own status", async () => {
        await expect(sheet(page).locator(".status-chip")).toHaveText(["Delivered", "Queued", "Offline, not sent", "Failed, not sent"]);
        await expect(sheet(page)).toContainText("The message could not be saved for this supervisor.");
        const [inner, outer] = await sheet(page).evaluate(dialog => [dialog.scrollWidth - dialog.clientWidth, dialog.getBoundingClientRect().right - innerWidth]);
        expect(inner).toBeLessThanOrEqual(0);
        expect(outer).toBeLessThanOrEqual(0);
        await sheet(page).getByRole("button", { name: "Done" }).click();
        await expect(sheet(page)).toBeHidden();
      });
    };
    if (width === 390) test(`HUB-J30 broadcast ${width} ${colorScheme}`, journeyPart, body);
    else test(`HUB-J30 broadcast ${width} ${colorScheme}`, body);
  });
}
