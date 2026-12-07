import { mkdir } from "node:fs/promises";
import { join } from "node:path";
import { test, expect } from "./journey";
import { journeyStamp } from "./clock";
import { SCOPES, type FleetWorld, type Machine } from "./hub-double";

// cas-da09: one project led from two machines. Atlas's supervisor holds the
// crown; Prowl's two do not. The operator sees who leads, passes the crown to
// Prowl from the keyboard, and later sees it counting down when Prowl goes
// silent.
const FIRST = "agile-hawk-33";
const NEXT = "calm-otter-4";
const THIRD = "brisk-lark-5";
const MINUTE = 60_000;
const session = (supervisor: string): Machine["sessions"][number] => ({
  name: supervisor, supervisor, project_dir: "/projects/cas-src", workers: [], liveness: "live", machine_online: true,
  last_activity_at: journeyStamp(-MINUTE), last_activity: "supervisor → worker",
  crown: { holder: FIRST, machine: "Atlas", renewed_at: journeyStamp(-30_000), passes_at: journeyStamp(15 * MINUTE - 30_000), held_by_session: supervisor === FIRST },
});
/** A fresh world per run: bestow_crown moves the crown in it. */
const machines = (): Machine[] => [
  { id: "atlas", label: "Atlas · Linux", sessions: [session(FIRST)] },
  { id: "prowl", label: "Prowl · macOS", sessions: [session(NEXT), session(THIRD)] },
];
const FLEET: FleetWorld = { agents: [], tasks: [], epics: [], focused_epic: null, spawnNames: [] };
const MANAGE = [...SCOPES, "factory-manage"];

test("HUB-J28 see who holds the project crown and pass it on", async ({ page, journey }) => {
  const hub = await journey.hub({ machines: machines(), paired: ["atlas", "prowl"], fleet: { [NEXT]: FLEET } });
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const card = list.getByTestId("project-card");
  const row = (supervisor: string) => card.locator(".conversation-row").filter({ hasText: supervisor });
  const crowns = card.getByTestId("project-crown");
  const bestows = card.getByTestId("conversation-bestow");
  /** The Bestow control that follows this supervisor's row. */
  const bestow = card.locator(`.conversation-row:has-text("${NEXT}") + [data-testid="conversation-bestow"]`);
  const countdown = card.getByTestId("crown-countdown");
  /** The row's spoken name says what its crown's label says, and only that row's does. */
  const spoken = async (supervisor: string) => (await row(supervisor).getAttribute("aria-label"))!.toLowerCase();

  await journey.stage("The holder's row wears the one crown", async () => {
    await journey.open();
    await expect(card).toHaveCount(1);
    await expect(crowns).toHaveCount(1);
    await expect(row(FIRST).getByTestId("project-crown")).toBeVisible();
    const label = (await crowns.getAttribute("aria-label"))!.toLowerCase();
    expect(await spoken(FIRST)).toContain(label);
    for (const other of [NEXT, THIRD]) expect(await spoken(other)).not.toContain(label);
    // A holder that renews has no countdown.
    await expect(countdown).toHaveAttribute("data-crown-state", "quiet");
    await expect(countdown).toBeHidden();
    // This pairing has no factory:manage: it is never offered the crown to give.
    await expect(bestows).toHaveCount(0);
  });

  await journey.stage("The operator's pairing is offered Bestow on every other supervisor", async () => {
    hub.setScopes("atlas", MANAGE);
    hub.setScopes("prowl", MANAGE);
    await hub.seedPaired();
    await page.reload();
    await expect(crowns).toHaveCount(1);
    await expect(bestows).toHaveCount(2);
    await expect(bestow).toHaveAttribute("data-state", "idle");
    // Each control is its own target beside its row, at desktop and phone
    // widths: on top at its centre, clear of the row's time and of End
    // session, which stays on the row's own line.
    const targets = () => card.evaluate((node) => [...node.querySelectorAll<HTMLElement>(".conversation-bestow")].map((control) => {
      // The list scrolls under its header (which now always carries the look chip): bring each control on screen before asking what is on top at its centre.
      control.scrollIntoView({ block: "nearest" });
      const target = control.previousElementSibling as HTMLElement;
      const ask = control.querySelector(".conversation-bestow-ask")!.getBoundingClientRect();
      const apart = (other: Element | null | undefined) => { const box = other?.getBoundingClientRect(); return !box || !box.width || ask.right <= box.left || ask.left >= box.right || ask.bottom <= box.top || ask.top >= box.bottom; };
      const hit = document.elementFromPoint(ask.left + ask.width / 2, ask.top + ask.height / 2);
      const line = target.getBoundingClientRect();
      const end = control.nextElementSibling?.querySelector(".conversation-end-ask")?.getBoundingClientRect();
      const oneLine = !end || (end.top + end.height / 2 > line.top && end.top + end.height / 2 < line.bottom);
      return { holder: Boolean(target.querySelector("[data-testid=project-crown]")), hit: Boolean(hit?.closest(".conversation-bestow-ask")), time: apart(target.querySelector(".conversation-when")), end: apart(control.nextElementSibling?.querySelector(".conversation-end-ask")), oneLine };
    }));
    const desktop = page.viewportSize()!;
    for (const size of [desktop, { width: 390, height: 844 }]) {
      await page.setViewportSize(size);
      expect(await targets(), `${size.width}px`).toEqual(Array(2).fill({ holder: false, hit: true, time: true, end: true, oneLine: true }));
    }
    await page.setViewportSize(desktop);
  });

  await journey.stage("Bestow asks once, naming both supervisors, and Cancel keeps the crown", async () => {
    await bestow.getByRole("button").focus();
    await page.keyboard.press("Enter");
    await expect(bestow).toHaveAttribute("data-state", "confirm");
    const question = bestow.getByTestId("conversation-bestow-question");
    await expect(question).toContainText(FIRST);
    await expect(question).toContainText(NEXT);
    // Cancel is first and focused: Enter alone never moves the crown.
    await expect(bestow.locator(".conversation-bestow-cancel")).toBeFocused();
    if (process.env.CROWN_QA) {
      await mkdir(process.env.CROWN_QA, { recursive: true });
      await card.screenshot({ path: join(process.env.CROWN_QA, "crown-confirm-card-desktop-light.png") });
    }
    await page.keyboard.press("Enter");
    await expect(bestow).toHaveAttribute("data-state", "idle");
    await expect(bestow.locator(".conversation-bestow-ask")).toBeFocused();
    expect(hub.operations).toEqual([]);
  });

  await journey.stage("Pass the crown from the keyboard", async () => {
    await page.keyboard.press("Enter");
    await page.keyboard.press("Tab");
    await expect(bestow.locator(".conversation-bestow-confirm")).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(row(NEXT).getByTestId("project-crown")).toBeVisible();
    await expect(crowns).toHaveCount(1);
    await expect(row(FIRST).getByTestId("project-crown")).toHaveCount(0);
    expect(hub.operations.map(({ machine, session, body, status }) => ({ machine, session, op: body.op, status }))).toEqual([{ machine: "prowl", session: NEXT, op: { kind: "bestow_crown" }, status: 200 }]);
    // Focus lands on the new holder; a screen reader is told the crown moved.
    await expect(row(NEXT)).toBeFocused();
    await expect(page.getByTestId("crown-status")).toHaveRole("status");
    await expect(page.getByTestId("crown-status")).toContainText(NEXT);
    // The crown can now be given to either of the others, never to its holder.
    await expect(bestows).toHaveCount(2);
    await expect(bestow).toHaveCount(0);
  });

  await journey.stage("A silent holder counts down, calmly until the last two minutes", async () => {
    await expect(countdown).toHaveAttribute("data-crown-state", "quiet");
    await page.clock.fastForward(5 * MINUTE);
    await expect(countdown).toHaveAttribute("data-crown-state", "counting");
    await expect(countdown).toBeVisible();
    await expect(row(NEXT).getByTestId("conversation-role")).toBeVisible();
    const first = await countdown.textContent();
    expect(first).toMatch(/\d/);
    await page.clock.fastForward(2 * MINUTE);
    await expect(countdown).toHaveAttribute("data-crown-state", "counting");
    await expect(countdown).not.toHaveText(first!);
    if (process.env.CROWN_QA) {
      const qa = process.env.CROWN_QA;
      await mkdir(qa, { recursive: true });
      const original = page.viewportSize()!;
      // The resting list: no focus ring beside the crown.
      await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
      for (const [size, width, height] of [["desktop", 1280, 800], ["phone", 390, 844]] as const) {
        for (const colorScheme of ["light", "dark"] as const) {
          await page.setViewportSize({ width, height }); await page.emulateMedia({ colorScheme });
          await expect(crowns).toBeVisible();
          await page.screenshot({ path: join(qa, `crown-${size}-${colorScheme}.png`) });
          await card.screenshot({ path: join(qa, `crown-card-${size}-${colorScheme}.png`) });
        }
      }
      await page.setViewportSize(original); await page.emulateMedia({ colorScheme: null });
    }
    await page.clock.fastForward(7 * MINUTE);
    await expect(countdown).toHaveAttribute("data-crown-state", "urgent");
  });

  await journey.stage("The crown is named where its holder's row is not", async () => {
    // A search that hides the holder's row leaves the card saying who holds it.
    await page.getByRole("searchbox").fill(FIRST);
    await expect(row(NEXT)).toHaveCount(0);
    await expect(card.getByTestId("project-card-crown")).toContainText(NEXT);
    await expect(crowns).toHaveCount(1);
    await page.getByRole("searchbox").fill("");
    await expect(card.getByTestId("project-card-crown")).toBeHidden();
    // Team, beside the holder's conversation, names the holder too.
    await row(NEXT).click();
    await page.getByRole("tab", { name: "Team", exact: true }).click();
    const team = page.getByTestId("team-crown");
    await expect(team).toContainText(NEXT);
    await expect(team.getByTestId("project-crown")).toBeVisible();
    if (process.env.CROWN_QA) await page.screenshot({ path: join(process.env.CROWN_QA, "crown-team-desktop-light.png") });
  });
});
