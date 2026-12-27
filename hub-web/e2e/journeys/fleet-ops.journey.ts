import { openConversationActions, clickConversationHeaderAction, test, expect, journeyPart, type Journey } from "./journey";
import type { Locator, Page, Route } from "@playwright/test";
import { SCOPES, type FleetWorld, type Machine } from "./hub-double";
import { ATLAS, STUDIO, PELICAN, OTTER } from "./world";

// Located by role, name or test id (cas-9fcc). A list row is named
// "<project> on <machine>, …"; the fleet rail's rows are articles with test ids.
const conversationRow = (page: Page, project: string) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: new RegExp(`^${project} on `) });
const statusRail = (page: Page) => page.getByTestId("status-view");
const agentRow = (page: Page, name: string) => statusRail(page).getByTestId("status-agent").filter({ hasText: name });
const actionSheet = (page: Page) => page.getByTestId("fleet-action-sheet");
const taskRow = (page: Page, id: string) => statusRail(page).getByTestId("status-task").filter({ hasText: id });
/** The one live region every fleet result is spoken in. */
const fleetResults = (page: Page) => page.getByRole("status", { name: "Fleet results" });
/** A row's inline Stop confirmation. */
const stopConfirm = (row: Locator) => row.getByTestId("fleet-ops-confirm");
const phoneNotice = (page: Page) => page.getByTestId("fleet-phone-undo");
/** Whose tasks the phone sheet shows; it is the sheet's description. */
const sheetWhere = (page: Page) => page.getByTestId("context-sheet-where");

// cas-a474 (fleet-operations brief S5): the desktop rail runs the fleet. The
// hub double serves the brief's operations endpoint (op_id dedupe, 409 stale,
// FleetChanged), and every result is announced in one live region.
const fleet = (): FleetWorld => ({
  agents: [
    { name: "swift-lark-3", status: "active", current_task: "cas-1234", generation: 2, latest_activity: { summary: "Writing the docs lane" } },
    { name: "quiet-owl-7", status: "idle", current_task: null, generation: 1 },
    { name: "brisk-wren-9", status: "active", current_task: "cas-1500", generation: 4 },
  ],
  tasks: [
    { id: "cas-1234", title: "Docs lane", epic_id: "cas-f29b", status: "in_progress", assignee: "swift-lark-3", updated_at: "2026-10-03T11:00:00Z" },
    { id: "cas-1500", title: "Release notes", epic_id: "cas-f29b", status: "in_progress", assignee: "brisk-wren-9", updated_at: "2026-10-03T11:10:00Z" },
    { id: "cas-2001", title: "Footer copy", epic_id: "cas-f29b", status: "open", assignee: null, updated_at: "2026-10-03T11:20:00Z" },
    { id: "cas-1999", title: "Pairing wording", epic_id: "cas-f29b", status: "awaiting_merge", assignee: "brisk-wren-9", updated_at: "2026-10-03T11:30:00Z", tip: "9ffb3897", branch: "factory/wren-cas-1999" },
  ],
  epics: [{ id: "cas-f29b", title: "Docs release", status: "in_progress", assignee: PELICAN }, { id: "cas-c4d3", title: "Commander polish", status: "open", assignee: PELICAN }],
  focused_epic: "cas-f29b",
  spawnNames: ["amber-heron-11", "copper-fox-2"],
});

// The catalog is the roster; fleet status supplies each worker's details.
// Clone the shared worlds so later spawn/stop operations can update the roster
// without leaking one journey's workers into another machine or test.
const fleetMachine = (machine: Machine): Machine => ({
  ...machine,
  sessions: machine.sessions.map(session => ({
    ...session, workers: fleet().agents.map(agent => agent.name),
  })),
});

// cas-d50a2: independent outcomes own fresh worlds and their own existing
// test budget. Seven recorded stages in one case exhausted it under load.
async function openFailureFleet(page: Page, journey: Journey, width: number) {
  await journey.hub({ machines: [fleetMachine(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-operate", "factory-manage"] }, fleet: { [PELICAN]: fleet() } });
  const row = agentRow(page, "swift-lark-3");
  const panel = () => width === 390 ? actionSheet(page) : row;
  const result = fleetResults(page);
  await journey.stage("Open the fleet", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    if (width === 390) await clickConversationHeaderAction(page, "#conversation-fleet");
    await expect(row).toBeVisible();
  });
  return { row, panel, result };
}

for (const width of [390, 1280]) for (const colorScheme of ["light", "dark"] as const) {
  test.describe(`fleet failure copy ${width} ${colorScheme} cas_a348`, () => {
    test.use({ viewport: { width, height: 844 }, colorScheme });
    test(`HUB-J17 fleet failure copy ${width} ${colorScheme} cas_a348: worker failure and recovery`, journeyPart, async ({ page, journey }) => {
      const { row, panel, result } = await openFailureFleet(page, journey, width);
      await journey.stage("A server failure names the worker and offers a next step", async () => {
        await page.route("**/v1/sessions/*/operations", (route) => route.fulfill({ status: 500, contentType: "text/html", body: "Internal Server Error" }));
        await row.getByRole("button", { name: "Actions for swift-lark-3" }).click();
        await panel().getByRole("menuitem", { name: "Stop…" }).click();
        await panel().getByRole("button", { name: "Cancel", exact: true }).focus();
        await page.keyboard.press("ArrowRight");
        await expect(panel().getByRole("button", { name: "Stop", exact: true })).toBeFocused();
        await page.keyboard.press("ArrowLeft");
        await expect(panel().getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
        await panel().getByRole("button", { name: "Stop", exact: true }).click();
        const text = "Could not stop swift-lark-3: the machine returned an error. Try again.";
        await expect(result).toHaveText(text);
        await expect(row.getByTestId("fleet-ops-note")).toHaveText(text);
        expect(await row.evaluate((element) => {
          const trigger = element.querySelector(".fleet-ops-trigger")!.getBoundingClientRect();
          const range = document.createRange(); range.selectNodeContents(element.querySelector(".fleet-ops-note")!);
          return Array.from(range.getClientRects()).every((rect) => rect.bottom <= trigger.top || rect.top >= trigger.bottom || rect.right <= trigger.left);
        }), "the action button does not cover error text").toBe(true);
        // cas-d2df: the note's text uses the row's full content width, not a
        // column narrowed by the trigger's width on every line.
        expect(await row.evaluate((element) => {
          const style = getComputedStyle(element);
          const content = element.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
          const note = element.querySelector<HTMLElement>(".fleet-ops-note")!;
          return Math.round(note.clientWidth - parseFloat(getComputedStyle(note).paddingRight) - content);
        }), "the failure note spans the row").toBe(0);
        // cas-d2df: the note names its row in the row header's mono face.
        await expect(row.getByTestId("fleet-ops-note").getByText("swift-lark-3", { exact: true })).toHaveText("swift-lark-3");
        expect(await row.evaluate((element) => getComputedStyle(element.querySelector(".fleet-ops-note-subject")!).fontFamily
          === getComputedStyle(element.querySelector(".status-line .status-identifier")!).fontFamily), "same face as the row header").toBe(true);
        if (width === 390) await expect(phoneNotice(page)).toContainText(text);
        await expect(row.getByTestId("status-chip")).toBeVisible();
      });
      await journey.stage("A successful retry clears failure feedback and offers Undo", async () => {
        await page.unroute("**/v1/sessions/*/operations");
        await row.getByRole("button", { name: "Actions for swift-lark-3" }).click();
        await panel().getByRole("menuitem", { name: "Pause" }).click();
        await expect(result).toContainText("swift-lark-3");
        await expect(row.getByTestId("fleet-ops-note")).toHaveCount(0);

        await expect(page.getByRole("button", { name: "Undo", exact: true })).toBeVisible();
      });
    });
    test(`HUB-J17 fleet failure copy ${width} ${colorScheme} cas_a348: assignment failure`, journeyPart, async ({ page, journey }) => {
      const { result } = await openFailureFleet(page, journey, width);
      await journey.stage("A failed assignment names the task before its assignee", async () => {
        await page.unroute("**/v1/sessions/*/operations");
        await page.route("**/v1/sessions/*/operations", (route) => route.fulfill({ status: 500, contentType: "text/html", body: "Internal Server Error" }));
        const task = taskRow(page, "cas-2001");
        if (width === 390) {
          await task.getByRole("button", { name: "Actions for cas-2001" }).click();
          await actionSheet(page).getByRole("button", { name: "Assign…" }).click();
        } else await task.getByRole("button", { name: "Assign cas-2001" }).click();
        const menu = width === 390 ? actionSheet(page) : task;
        await menu.getByRole(width === 390 ? "button" : "menuitem", { name: "Assign to quiet-owl-7" }).click();
        const text = "Could not assign cas-2001 to quiet-owl-7: the machine returned an error. Try again.";
        await expect(result).toHaveText(text);
        await expect(task.getByTestId("fleet-ops-note")).toHaveText(text);
        if (width === 390) await expect(phoneNotice(page)).toContainText(text);
      });
    });
  });
}

for (const colorScheme of ["light", "dark"] as const) {
  test.describe(`phone fleet feedback ${colorScheme} cas_c2e7`, () => {
    test.use({ viewport: { width: 390, height: 844 }, colorScheme });
    test("HUB-J17 phone feedback clears the composer and task rows and can be dismissed", journeyPart, async ({ page, journey }) => {
      const atlas = fleetMachine(ATLAS);
      const world = fleet();
      const hub = await journey.hub({ machines: [atlas], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-operate", "factory-manage"] }, fleet: { [PELICAN]: world } });
      await page.route("**/v1/sessions/*/operations", (route) => route.fulfill({ status: 500, json: { error: "unavailable" } }));
      const rail = statusRail(page);
      const agent = agentRow(page, "swift-lark-3");
      const notice = page.getByTestId("fleet-phone-undo");
      const open = () => clickConversationHeaderAction(page, "#conversation-fleet");
      /** Both boxes, once laid out: a status refresh redraws the notice, so a one-shot read can see it mid-replacement (cas-9fcc). */
      const boxes = async (...targets: Locator[]) => {
        const all = await Promise.all(targets.map((target) => target.boundingBox()));
        return all.every(Boolean) ? all as NonNullable<(typeof all)[number]>[] : undefined;
      };
      await journey.stage("A refused Stop leaves the final task readable at rest", async () => {
        await journey.open();
        await conversationRow(page, "cas-src").click();
        await open();
        await agent.getByRole("button", { name: "Actions for swift-lark-3" }).click();
        await actionSheet(page).getByRole("menuitem", { name: "Stop…" }).click();
        await actionSheet(page).getByRole("button", { name: "Stop", exact: true }).click();
        await expect(notice).toBeVisible();
        const task = rail.getByTestId("status-task").last();
        await expect.poll(async () => {
          const laid = await boxes(task, notice);
          return laid && laid[0].y + laid[0].height <= laid[1].y;
        }, { message: "feedback reserves space after the last task" }).toBe(true);
        // A status refresh replaces the row; each poll reads the current one.
        await expect.poll(() => task.evaluate((row) => {
          row.scrollIntoView({ block: "nearest" });
          const r = row.getBoundingClientRect();
          return row.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
        }, undefined, { timeout: 1_000 }).catch(() => false), { message: "the final task receives pointer input" }).toBe(true);
      });
      await journey.stage("Close the sheet; dismiss feedback by keyboard without losing the row's error", async () => {
        await page.getByRole("button", { name: "Close tasks & progress" }).click();
        const composer = page.getByRole("textbox", { name: "Your message" });
        await expect(notice).toBeVisible();
        await expect.poll(async () => {
          const laid = await boxes(notice, composer);
          return laid && laid[0].y + laid[0].height <= laid[1].y;
        }, { message: "feedback stays above the composer pill" }).toBe(true);
        const dismiss = notice.getByRole("button", { name: "Dismiss fleet notice", exact: true });
        await dismiss.focus(); await expect(dismiss).toBeFocused();
        // Real status and shell replacements must retain this keyboard stop.
        world.tasks[0]!.title = "Docs lane refreshed";
        await hub.emitMachineEvent("atlas", "fleet_changed", PELICAN);
        await expect(rail.getByTestId("status-task").filter({ hasText: "cas-1234" })).toContainText("Docs lane refreshed");
        await expect(dismiss).toBeFocused();
        atlas.sessions[0]!.project_dir = "/projects/cas-src-refreshed";
        await hub.announceCatalog("atlas");
        await expect(page.getByTestId("conversation-heading").getByRole("heading", { level: 1 })).toHaveText("cas-src-refreshed");
        await expect(dismiss).toBeFocused(); await page.keyboard.press("Enter");
        await expect(notice).toHaveCount(0);
        await expect(page.getByRole("button", { name: "More conversation actions", exact: true })).toBeFocused();
        await open(); await expect(agent.getByTestId("fleet-ops-note")).toBeVisible();
        await page.getByRole("button", { name: "Close tasks & progress" }).click();
        await expect(notice, "redrawing the same result does not undo Dismiss").toHaveCount(0);
      });
    });
    test("HUB-J17 phone pickers visibly identify the task and current epic", journeyPart, async ({ page, journey }) => {
      const world = fleet();
      const catalog = [...world.epics,
        { id: "train", title: "Release train next", status: "open", assignee: PELICAN, auto_cut_paused: false, priority: 1 },
        { id: "foreign", title: "Foreign release", status: "open", assignee: "another-lead" },
        ...Array.from({ length: 30 }, (_, index) => ({ id: `historical-${index}`, title: `Historical ${index}`, status: index % 2 ? "cancelled" : "closed", assignee: PELICAN })),
      ];
      world.epics = catalog;
      const hub = await journey.hub({ machines: [fleetMachine(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-operate", "factory-manage"] }, fleet: { [PELICAN]: world } });
      const sheet = actionSheet(page);
      const namedWorkers = async () => {
        const rail = statusRail(page);
        await expect(rail.getByTestId("status-agent")).toHaveCount(world.agents.length);
        for (const agent of world.agents) {
          // The row header's name: the only element in the row whose whole text is the worker's name.
          await expect(agentRow(page, agent.name).getByText(agent.name, { exact: true })).toBeVisible();
        }
      };
      await journey.stage("cas-e466c: read every worker header on phone without opening Team", async () => {
        await journey.open();
        await conversationRow(page, "cas-src").click();
        await clickConversationHeaderAction(page, "#conversation-fleet");
        await namedWorkers();
      });
      await journey.stage("Choose an assignee while seeing the task being assigned", async () => {
        await taskRow(page, "cas-2001").getByRole("button", { name: "Actions for cas-2001" }).click();
        await sheet.getByRole("button", { name: "Assign…" }).click();
        await expect(sheet.getByRole("heading", { name: "Assign cas-2001 to", exact: true })).toBeVisible();
        await expect(sheet.getByRole("searchbox")).toBeFocused();
        await sheet.getByRole("searchbox").fill("absent");
        await expect(sheet.getByRole("status")).toBeVisible();
        await expect(sheet.getByRole("heading")).toBeVisible();
        await page.keyboard.press("Escape");
        await expect(sheet).toHaveCount(0);
        await expect(taskRow(page, "cas-2001").getByRole("button", { name: "Actions for cas-2001" })).toBeFocused();
      });
      await journey.stage("Choose a new focus while seeing the current epic", async () => {
        await statusRail(page).getByRole("button", { name: "Focus epic…" }).click();
        await expect(sheet.getByRole("heading", { name: "Focus epic", exact: true })).toBeVisible();
        await expect(sheet.getByTestId("fleet-picker-context")).toContainText(world.epics[0]!.title!);
        await expect(sheet.getByRole("searchbox")).toBeFocused();
        const items = sheet.getByRole("group", { name: "Focus epic", exact: true }).getByRole("button");
        await expect(items).toHaveCount(2);
        expect(await items.evaluateAll(nodes => nodes.map(node => (node as HTMLElement).dataset.fleetFocus))).toEqual(["header:item:focus:train", "header:item:focus:cas-c4d3"]);
        await expect(items.nth(0)).toContainText(world.epics.find(epic => epic.id === "train")!.title!);
        await expect(items.nth(1)).toContainText(world.epics[1]!.title!);
      });
      await journey.stage("cas-e466c: read every worker header on desktop without opening Team", async () => {
        await page.keyboard.press("Escape");
        await expect(statusRail(page).getByRole("button", { name: "Focus epic…" })).toBeFocused();
        await page.getByRole("button", { name: "Close tasks & progress", exact: true }).click();
        await page.setViewportSize({ width: 1280, height: 800 });
        await namedWorkers();
      });
      await journey.stage("cas-b200: desktop offers the same named live choices", async () => {
        const rail = statusRail(page);
        const trigger = rail.getByRole("button", { name: "Focus epic…", exact: true });
        await trigger.press("ArrowDown");
        const menu = rail.getByRole("menu", { name: "Focus epic", exact: true });
        const items = menu.getByRole("menuitem");
        await expect(items).toHaveCount(2);
        await expect(items.nth(0)).toBeFocused();
        await page.keyboard.press("End");
        await expect(items.nth(1)).toBeFocused();
        await page.keyboard.press("Escape");
        await expect(trigger).toBeFocused();
        await trigger.press("Enter");
        await expect(items.first()).toContainText(world.epics.find(epic => epic.id === "train")!.title!);
        const box = (await menu.boundingBox())!;
        expect(box.height).toBeLessThanOrEqual(400);
      });
      await journey.stage("Focus sends the exact epic identity and reports its title", async () => {
        const rail = statusRail(page);
        await rail.getByRole("menu", { name: "Focus epic", exact: true }).getByRole("menuitem").first().click();
        await expect.poll(() => hub.operations.at(-1)?.body).toMatchObject({ op: { kind: "focus_epic", epic_id: "train" }, expected: { epic_id: "cas-f29b" } });
        await expect(rail.getByTestId("fleet-ops-undo")).toContainText(world.epics.find(epic => epic.id === "train")!.title!);
      });
    });
  });
}

// These desktop goals share an entry, not a whole-test budget. Each gets a
// fresh fleet; the merge/permission goal keeps its cross-machine request.
async function openDesktopFleet(page: Page, journey: Journey) {
  const hub = await journey.hub({
    machines: [fleetMachine(ATLAS), fleetMachine(STUDIO)],
    paired: ["atlas", "studio"],
    scopes: { atlas: [...SCOPES, "factory-operate", "factory-manage"], studio: SCOPES },
    fleet: { [PELICAN]: fleet(), [OTTER]: fleet() },
  });
  const rail = statusRail(page);
  const announcer = fleetResults(page);
  const row = (name: string) => agentRow(page, name);
  const task = (id: string) => taskRow(page, id);
  /** Operations the double received for a session, by kind and status. */
  const sent = (session: string) => hub.operations.filter((call) => call.session === session).map((call) => `${String((call.body.op as Record<string, unknown>).kind)}:${call.status}`);

  await journey.stage("Open the conversation; the rail lists the fleet", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await expect(row("swift-lark-3")).toBeVisible();
    await expect(rail.getByRole("button", { name: "Add worker…" })).toBeVisible();
    await expect(rail.getByRole("button", { name: "Focus epic…" })).toBeVisible();
  });

  return { hub, rail, announcer, row, task, sent };
}

test("HUB-J17 run the fleet from a conversation", async ({ page, journey }) => {
  const { hub, rail, announcer, row, task, sent } = await openDesktopFleet(page, journey);
  await journey.stage("Pause a worker and undo it", async () => {
    const trigger = row("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" });
    await trigger.click();
    const menu = row("swift-lark-3").getByRole("menu", { name: "Actions for swift-lark-3" });
    await expect(menu.getByRole("menuitem")).toHaveCount(3);
    await expect(menu.getByRole("menuitem").nth(0)).toHaveAttribute("data-fleet-focus", /:item:pause:/);
    await expect(menu.getByRole("menuitem").nth(1)).toHaveAttribute("data-fleet-focus", /:item:restart:/);
    await expect(menu.getByRole("menuitem").nth(2)).toHaveAttribute("data-fleet-focus", /:item:stop:/);
    await expect(trigger).toBeFocused();
    await trigger.press("ArrowDown");
    await expect(menu.getByRole("menuitem").nth(0)).toBeFocused();
    await page.keyboard.press("End");
    await expect(menu.getByRole("menuitem").nth(2)).toBeFocused();
    await page.keyboard.press("Home");
    await page.keyboard.press("ArrowDown");
    await expect(menu.getByRole("menuitem").nth(1)).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(trigger).toBeFocused();
    await expect(trigger).toHaveAttribute("aria-expanded", "false");
    await trigger.press("Enter");
    await menu.getByRole("menuitem", { name: "Pause" }).click();
    await expect(announcer).toContainText("swift-lark-3");
    await expect(row("swift-lark-3").getByTestId("status-chip")).toBeVisible();
    await expect(rail.getByTestId("fleet-ops-undo")).toContainText("swift-lark-3");
    await rail.getByRole("button", { name: "Undo" }).click();
    await expect(announcer).toContainText("swift-lark-3");

    expect(sent(PELICAN)).toEqual(["set_worker_hold:200", "set_worker_hold:200"]);
  });

  await journey.stage("Assign a ready task to an idle worker", async () => {
    const trigger = task("cas-2001").getByRole("button", { name: "Assign cas-2001" });
    await trigger.press("ArrowDown");
    const menu = task("cas-2001").getByRole("menu", { name: "Assign cas-2001 to" });
    await expect(menu.getByRole("menuitem")).toHaveText([/quiet-owl-7/]);
    await expect(menu.getByRole("menuitem")).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(trigger).toHaveAttribute("aria-expanded", "false");
    await trigger.press("Enter");
    await page.keyboard.press("Enter");
    await expect(announcer).toContainText(new RegExp("(?=[\\s\\S]*cas\\-2001)(?=[\\s\\S]*quiet\\-owl\\-7)"));
    // cas-943b: the card shows the task title and keeps the id in its title attribute.
    await expect(row("quiet-owl-7").getByTitle("cas-2001", { exact: true })).toBeVisible();
    expect(hub.operations.at(-1)?.body).toMatchObject({ op: { kind: "assign_task", task_id: "cas-2001", assignee: "quiet-owl-7" }, expected: { assignee: null, updated_at: "2026-10-03T11:20:00Z" } });
  });

  await journey.stage("Add worker… opens a titled panel whose labelled fields stay inside the rail", async () => {
    // cas-5d53: the panel reads like Write access: a heading, labels, and nothing past the rail's edge.
    const toggle = rail.getByRole("button", { name: "Add worker…" });
    await toggle.click();
    const panel = rail.getByRole("form", { name: "Add workers" });
    await expect(panel.getByRole("heading", { name: "Add workers" })).toBeVisible();
    const edge = (await rail.boundingBox())!;
    for (const field of [panel.getByRole("group", { name: "How many" }), panel.getByLabel("Start on")]) {
      const box = (await field.boundingBox())!;
      expect(box.x + box.width).toBeLessThanOrEqual(edge.x + edge.width);
    }
    await toggle.click();
    await expect(panel).toHaveCount(0);
  });

  await journey.stage("Stop another worker after confirming", async () => {
    await row("brisk-wren-9").getByRole("button", { name: "Actions for brisk-wren-9" }).click();
    await row("brisk-wren-9").getByRole("menuitem", { name: "Stop…" }).click();
    const confirm = stopConfirm(row("brisk-wren-9"));
    const question = new RegExp("(?=[\\s\\S]*cas\\-1500)(?=[\\s\\S]*brisk\\-wren\\-9)");
    await expect(confirm.getByText(question)).toContainText(question);
    await expect(confirm.getByRole("button", { name: "Cancel" })).toBeFocused();
    // Escape closes it, back to the opener; nothing was sent.
    await page.keyboard.press("Escape");
    await expect(confirm).toHaveCount(0);
    await expect(row("brisk-wren-9").getByRole("button", { name: "Actions for brisk-wren-9" })).toBeFocused();
    const before = hub.operations.length;
    await page.keyboard.press("Enter");
    await row("brisk-wren-9").getByRole("menuitem", { name: "Stop…" }).click();
    await stopConfirm(row("brisk-wren-9")).getByRole("button", { name: "Stop", exact: true }).click();
    await expect(announcer).toContainText("brisk-wren-9");
    await expect(row("brisk-wren-9")).toHaveCount(0);
    // cas-97d58 F12: the row is gone, so its result shows where an Undo would,
    // in view and focused (never <body>, QA N1), and without an Undo.
    const result = rail.getByTestId("fleet-ops-result");
    await expect(result).toContainText("brisk-wren-9");
    await expect(result).toBeFocused();
    await expect(result).toBeInViewport();
    expect(hub.operations.length).toBe(before + 1);
    expect(hub.operations.at(-1)?.body).toMatchObject({ op: { kind: "shutdown_workers", workers: ["brisk-wren-9"] }, expected: { worker: "brisk-wren-9", generation: 4 } });
    // No Undo for a destructive action.
    await expect(rail.getByTestId("fleet-ops-undo")).toHaveCount(0);
    // cas-d043 G15: the task's chip says the word the confirmation promised.
    await expect(task("cas-1500").getByTestId("status-chip")).toBeVisible();
  });

  await journey.stage("Stopping a row hands focus to the next row", async () => {
    await row("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" }).click();
    await row("swift-lark-3").getByRole("menuitem", { name: "Stop…" }).click();
    await stopConfirm(row("swift-lark-3")).getByRole("button", { name: "Stop", exact: true }).click();
    await expect(announcer).toBeVisible();
    await expect(row("swift-lark-3")).toHaveCount(0);
    await expect(row("quiet-owl-7").getByRole("button", { name: "Actions for quiet-owl-7" })).toBeFocused();
    // cas-d043 G06: with a row following, the result line is in view as well.
    await expect(page.getByTestId("conversation-context").getByTestId("fleet-ops-result")).toBeVisible();
    await expect(page.getByTestId("conversation-context").getByTestId("fleet-ops-result")).toBeInViewport();
    await expect(row("quiet-owl-7").getByRole("button", { name: "Actions for quiet-owl-7" })).toBeInViewport();
  });

});

test("HUB-J17 a stale worker generation refuses Stop", journeyPart, async ({ page, journey }) => {
  const { hub, announcer, row, sent } = await openDesktopFleet(page, journey);
  await journey.stage("A stale stop says what changed", async () => {
    // Another device restarted swift-lark-3 since this rail drew it.
    const world = (hub as unknown as { options: { fleet: Record<string, FleetWorld> } }).options.fleet[PELICAN]!;
    world.agents.find((agent) => agent.name === "swift-lark-3")!.generation = 3;
    await row("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" }).click();
    await row("swift-lark-3").getByRole("menuitem", { name: "Stop…" }).click();
    await stopConfirm(row("swift-lark-3")).getByRole("button", { name: "Stop", exact: true }).click();
    await expect(row("swift-lark-3").getByTestId("fleet-ops-note")).toContainText("swift-lark-3");
    await expect(announcer).toContainText("swift-lark-3");
    expect(sent(PELICAN).at(-1)).toBe("shutdown_workers:409");
    await expect(row("swift-lark-3")).toBeVisible();
  });

});

test("HUB-J17 a merge request stays on its machine and permissions explain refusal", journeyPart, async ({ page, journey }) => {
  const { hub, rail, announcer, row, task } = await openDesktopFleet(page, journey);
  await journey.stage("Ask the supervisor to merge, after seeing the exact message", async () => {
    await task("cas-1999").getByRole("button", { name: "Ask supervisor to merge" }).click();
    const preview = task("cas-1999").getByRole("group", { name: "Message to the supervisor", exact: true });
    await expect(preview.getByRole("blockquote")).toContainText("/wren-cas-1999");
    await expect(preview.getByRole("button", { name: "Cancel" })).toBeFocused();
    await preview.getByRole("button", { name: "Send" }).click();
    await expect(announcer).toContainText("cas-1999");
    await expect(task("cas-1999").getByTestId("fleet-ops-asked")).toHaveText(/^Asked (just now|\d+[smh] ago)$/);
    expect(hub.operations.filter((call) => (call.body.op as Record<string, unknown>).kind === "request_merge")).toHaveLength(1);
  });

  await journey.stage("A pairing without factory:manage", async () => {
    await conversationRow(page, "gabber-studio").click();
    await expect(row("swift-lark-3")).toBeVisible();
    // cas-d043 G13: the merge was asked on cas-src; the same task id here is another task.
    await expect(task("cas-1999")).toBeVisible();
    await expect(task("cas-1999").getByTestId("fleet-ops-asked")).toHaveCount(0);
    await row("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" }).click();
    const stop = row("swift-lark-3").getByRole("menuitem", { name: "Stop…" });
    await expect(stop).toHaveAttribute("aria-disabled", "true");
    const reason = row("swift-lark-3").locator(`#${await stop.getAttribute("aria-describedby")}`);
    await expect(reason).toBeVisible();
    // cas-97d58 F06: by what it allows, with one remedy; the command and its
    // scope ids live in Paired machines (with Copy), never in a menu a 720px
    // viewport cuts off.
    await expect(reason).toBeVisible();
    await expect(reason).not.toContainText(/factory:|--scopes/);
    // Pause needs factory:operate, which this control pairing may allow itself.
    await expect(row("swift-lark-3").getByRole("menuitem", { name: "Pause" })).toHaveAttribute("aria-disabled", "true");
    await expect(row("swift-lark-3").getByTestId("fleet-ops-reason").first()).toBeVisible();
    const header = statusRail(page).getByTestId("fleet-ops-header");
    await expect(header.getByRole("button")).toHaveCount(0);
    const permissions = header.getByTestId("fleet-permissions");
    const before = hub.operations.length;
    await stop.click({ force: true });
    expect(hub.operations.length, "a disabled item sends nothing").toBe(before);
    await expect(permissions.getByTestId("fleet-permissions-summary")).toBeVisible();
    await permissions.getByTestId("fleet-permissions-summary").click();
    await expect(permissions).toBeVisible();
    await expect(stop).toHaveCount(0);
    // The footer opener reads "<n> paired machines <state>" with two machines paired.
    await page.getByRole("complementary", { name: "Supervisor conversations" }).getByRole("button", { name: /^2 paired machines\b/ }).click();
    const paired = page.getByRole("dialog", { name: "Paired machines", exact: true });
    await expect(paired).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(paired).toBeHidden();
  });

  // cas-a103: a conversation opened on a phone draws no footer, so the link cannot lean on its button.
  await journey.stage("On a phone, the permissions link opens Paired machines", async () => {
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("button", { name: "Conversations", exact: true }).click();
    await conversationRow(page, "gabber-studio").click();
    await clickConversationHeaderAction(page, "#conversation-fleet");
    const permissions = statusRail(page).getByTestId("fleet-permissions");
    const link = permissions.getByRole("link", { name: "Open Paired machines" });
    if (!(await link.isVisible())) await permissions.getByTestId("fleet-permissions-summary").click();
    await link.click();
    const paired = page.getByRole("dialog", { name: "Paired machines", exact: true });
    await expect(paired).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(paired).toBeHidden();
    await expect(link).toBeFocused();
  });
});

// Keep machine-switch routing together; Undo and picker interactions are a
// separate goal with their own fresh fleet and entry through the first sheet.
async function openPhoneFleet(page: Page, journey: Journey) {
  const hub = await journey.hub({ machines: [fleetMachine(ATLAS), fleetMachine(STUDIO)], paired: ["atlas", "studio"], scopes: { atlas: [...SCOPES, "factory-operate", "factory-manage"], studio: [...SCOPES, "factory-operate", "factory-manage"] }, fleet: { [PELICAN]: fleet(), [OTTER]: fleet() } });
  const rail = statusRail(page);
  const agent = (name: string) => agentRow(page, name);
  const task = (id: string) => taskRow(page, id);
  const actions = () => actionSheet(page);
  const result = fleetResults(page);
  const openFleet = () => clickConversationHeaderAction(page, "#conversation-fleet");
  const target = async (control: ReturnType<typeof page.getByRole>) => {
    await expect(control).toBeVisible(); const box = await control.boundingBox();
    expect(box!.width).toBeGreaterThanOrEqual(44); expect(box!.height).toBeGreaterThanOrEqual(44);
  };
  await journey.stage("Open the first machine's Tasks & progress sheet", async () => {
    await journey.open();
    await conversationRow(page, "cas-src").click();
    await openConversationActions(page); await target(page.getByRole("menuitem", { name: "Tasks & progress", exact: true })); await openFleet();
    await expect(page.getByRole("dialog", { name: "Tasks & progress", exact: true })).toBeVisible();
    // cas-d043 G01: the sheet covers the header, so it names whose tasks these are.
    await expect(sheetWhere(page)).toBeVisible();
    await expect(sheetWhere(page)).toBeVisible();
    await expect(page.getByRole("dialog", { name: "Tasks & progress", exact: true })).toHaveAccessibleDescription(/\S/);
    await expect(agent("swift-lark-3")).toBeVisible();
  });
  return { hub, rail, agent, task, actions, result, openFleet, target };
}

for (const viewport of [{ width: 390, height: 844 }, { width: 844, height: 390 }]) {
  test.describe(`phone ${viewport.width}×${viewport.height}`, () => {
    test.use({ viewport });
    test(`HUB-J17 phone ${viewport.width}×${viewport.height}: operate each machine from its own conversation`, journeyPart, async ({ page, journey }) => {
      const { hub, rail, agent, actions, result, openFleet, target } = await openPhoneFleet(page, journey);
      await journey.stage("Add a worker on the first machine", async () => {
        await rail.getByRole("button", { name: "Add worker…" }).click();
        await expect(actions()).toBeVisible();
        await expect(actions().getByRole("heading", { name: "Add workers" })).toBeVisible();
        await expect(actions().getByRole("group", { name: "How many" })).toBeVisible();
        const add = actions().getByRole("button", { name: "Add", exact: true });
        await target(add); await expect(add).toBeFocused(); await page.keyboard.press("Enter");
        await expect(agent("amber-heron-11")).toBeVisible();
        expect(hub.operations.at(-1)).toMatchObject({ machine: "atlas", session: PELICAN, body: { op: { kind: "spawn_workers", count: 1 } }, status: 200 });
      });
      await journey.stage("Switch conversation and confirm Stop on the second machine", async () => {
        await page.getByRole("button", { name: "Close tasks & progress" }).click();
        await page.getByRole("button", { name: "Conversations" }).click();
        await conversationRow(page, "gabber-studio").click(); await openFleet();
        await expect(sheetWhere(page)).toBeVisible();
        const trigger = agent("brisk-wren-9").getByRole("button", { name: "Actions for brisk-wren-9" });
        await trigger.press("Enter");
        const entries = actions().getByRole("menuitem");
        await expect(entries.nth(0)).toBeFocused();
        await page.keyboard.press("End");
        await expect(entries.last()).toBeFocused();
        await page.keyboard.press("Home");
        await expect(entries.nth(0)).toBeFocused();
        await page.keyboard.press("Escape");
        await expect(trigger).toBeFocused();
        await trigger.press("Enter");
        // cas-5d53: the phone sheet names the worker it acts on.
        await expect(actions().getByRole("heading", { name: "Actions for brisk-wren-9" })).toBeVisible();
        await actions().getByRole("menuitem", { name: "Stop…" }).click();
        await expect(actions().getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
        await page.keyboard.press("Tab");
        await expect(actions().getByRole("button", { name: "Stop", exact: true })).toBeFocused();
        await page.keyboard.press("Shift+Tab");
        await expect(actions().getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
        await page.keyboard.press("Tab");
        await expect(actions().getByRole("button", { name: "Stop", exact: true })).toBeFocused();
        await target(actions().getByRole("button", { name: "Stop", exact: true }));
        await actions().getByRole("button", { name: "Stop", exact: true }).click(); await expect(result).toContainText("brisk-wren-9");
        await expect(agent("brisk-wren-9")).toHaveCount(0);
        expect(hub.operations.at(-1)).toMatchObject({ machine: "studio", session: OTTER, body: { op: { kind: "shutdown_workers", workers: ["brisk-wren-9"] } }, status: 200 });
      });
      await journey.stage("A stale Stop explains the second machine's changed generation", async () => {
        await agent("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" }).click();
        await actions().getByRole("menuitem", { name: "Stop…" }).click();
        // Double-only: change backend generation AFTER the operator read this row.
        (hub as any).options.fleet[OTTER].agents.find((worker: any) => worker.name === "swift-lark-3").generation = 3;
        await actions().getByRole("button", { name: "Stop", exact: true }).click();
        await expect(result).toContainText("swift-lark-3"); await expect(agent("swift-lark-3")).toBeVisible();
        expect(hub.operations.at(-1)).toMatchObject({ machine: "studio", session: OTTER, status: 409 });
        // cas-2796a F02: the refusal is in view in the open sheet, landscape included.
        await expect(phoneNotice(page)).toBeVisible();
        await expect(phoneNotice(page)).toBeInViewport();
        await page.keyboard.press("Escape"); await expect(page.getByRole("button", { name: "More conversation actions", exact: true })).toBeFocused();
      });
    });
    test(`HUB-J17 phone ${viewport.width}×${viewport.height}: Undo and searchable fleet pickers`, journeyPart, async ({ page, journey }) => {
      const { rail, agent, task, actions, result, openFleet, target } = await openPhoneFleet(page, journey);
      await journey.stage("Pause then use Undo by keyboard above the composer", async () => {
        const trigger = agent("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" });
        await target(trigger); await trigger.click(); await target(actions().getByRole("menuitem", { name: "Pause" }));
        await actions().getByRole("menuitem", { name: "Pause" }).click(); await expect(result).toContainText("swift-lark-3");
        await page.getByRole("button", { name: "Close tasks & progress" }).click();
        const undo = page.getByRole("button", { name: "Undo", exact: true }); await target(undo);
        // cas-2796a F03: the × says what dismissing does to Undo.
        await expect(phoneNotice(page).getByRole("button", { name: "Dismiss; Undo stays in Tasks & progress", exact: true })).toBeVisible();
        await undo.focus(); await page.keyboard.press("Enter"); await expect(result).toContainText("swift-lark-3");
        await openFleet();
      });
      await journey.stage("Search the full-height Assign and Focus pickers", async () => {
        await task("cas-2001").getByRole("button", { name: "Actions for cas-2001" }).click();
        await actions().getByRole("button", { name: "Assign…" }).click();
        const search = actions().getByRole("searchbox", { name: "Search" });
        // cas-2796a F01: the picker names the task by its title, not its id alone.
        await expect(actions().getByText("Footer copy", { exact: false })).toBeVisible();
        await expect(search).toBeFocused(); await search.fill("absent"); await expect(actions().getByRole("status")).toBeVisible();
        await search.fill("quiet");
        const choice = actions().getByRole("button", { name: "Assign to quiet-owl-7" });
        await search.press("ArrowDown");
        await expect(choice).toBeFocused();
        await page.keyboard.press("ArrowUp");
        await expect(search).toBeFocused();
        await choice.click(); await expect(result).toContainText(new RegExp("(?=[\\s\\S]*cas\\-2001)(?=[\\s\\S]*quiet\\-owl\\-7)"));
        await rail.getByRole("button", { name: "Focus epic…" }).click();
        await expect(actions().getByRole("searchbox", { name: "Search" })).toBeFocused();
        await page.keyboard.press("Escape"); await expect(rail.getByRole("button", { name: "Focus epic…" })).toBeFocused();
      });
    });
    // cas-9169: the sheet is one native dialog that outlives the shell. A catalog
    // change rebuilds the whole shell and its context rail while the sheet is open.
    for (const colorScheme of ["light", "dark"] as const) {
      test(`HUB-J17 phone ${viewport.width}×${viewport.height} ${colorScheme}: the Tasks sheet stays open through a shell redraw`, journeyPart, async ({ page, journey }) => {
        await page.emulateMedia({ colorScheme });
        const { hub, agent } = await openPhoneFleet(page, journey);
        const sheet = page.getByRole("dialog", { name: "Tasks & progress", exact: true });
        const trigger = agent("swift-lark-3").getByRole("button", { name: "Actions for swift-lark-3" });
        const scrolled = () => sheet.locator(".conversation-context").evaluate((node) => Math.round(node.scrollTop));
        let before = 0;
        await journey.stage("A redraw keeps the same modal dialog, its rows, focus and scroll", async () => {
          await trigger.focus();
          await trigger.evaluate((node) => node.scrollIntoView({ block: "start" }));
          before = await scrolled();
          expect(before, "the sheet is scrolled down to the control").toBeGreaterThan(0);
          await page.evaluate(() => {
            document.querySelector("dialog.context-sheet")!.setAttribute("data-before-redraw", "");
            document.querySelector(".conversation-heading")!.setAttribute("data-before-redraw", "");
          });
          hub.machine("atlas").sessions.push({ name: "Accounting-calm-wren-4", supervisor: "calm-wren-4", project_dir: "/projects/Payroll", workers: [], liveness: "live" });
          await hub.announceCatalog("atlas");
          await expect(page.locator(".conversation-heading"), "the shell was rebuilt").not.toHaveAttribute("data-before-redraw");
          await expect(sheet).toHaveAttribute("data-before-redraw", "");
          expect(await sheet.evaluate((node) => (node as HTMLDialogElement).open && node.matches(":modal")), "the same node is still a modal dialog").toBe(true);
          await expect(agent("swift-lark-3")).toBeVisible();
          await expect(sheetWhere(page)).toBeVisible();
          await expect(trigger, "focus stays on the control it was on").toBeFocused();
          await expect.poll(scrolled, { message: "the sheet keeps its scroll position" }).toBe(before);
        });
        await journey.stage("Escape on the command palette over the sheet returns to the control that opened it", async () => {
          const palette = page.getByRole("dialog", { name: "Commands", exact: true });
          await page.keyboard.press("Control+k");
          await expect(palette).toBeVisible();
          await page.keyboard.press("Escape");
          await expect(palette).toBeHidden();
          await expect(sheet, "the sheet is still open").toBeVisible();
          await expect(trigger, "focus is back on the control that opened the palette").toBeFocused();
          await expect.poll(scrolled, { message: "the sheet keeps its scroll position through the palette" }).toBe(before);
          await expect(trigger, "the control is on screen").toBeInViewport();
        });
        await journey.stage("A redraw never moves a sheet scrolled away from the control it left focused", async () => {
          await sheet.locator(".conversation-context").evaluate((node) => { node.scrollTop = node.scrollHeight; });
          before = await scrolled();
          expect(before, "the sheet is scrolled to the bottom").toBeGreaterThan(0);
          await expect(trigger, "the focused control is out of view").not.toBeInViewport();
          hub.machine("atlas").sessions.push({ name: "Accounting-quiet-otter-3", supervisor: "quiet-otter-3", project_dir: "/projects/Ledger", workers: [], liveness: "live" });
          await hub.announceCatalog("atlas");
          await expect(sheet).toBeVisible();
          await expect(trigger, "focus stays on the control").toBeFocused();
          await expect.poll(scrolled, { message: "the redraw leaves the sheet where it was" }).toBe(before);
        });
        await journey.stage("Escape closes the sheet and returns to More", async () => {
          await page.keyboard.press("Escape");
          await expect(sheet).toBeHidden();
          await expect(page.getByRole("button", { name: "More conversation actions", exact: true })).toBeFocused();
        });
      });
    }
  });
}

// M12: retaining async ownership through a real shell replacement must also
// retain usable navigation. Every render replaces the shell, and Raw output
// opens a sheet over the conversation: a pending operation keeps its notice
// through both, and a completion that lands while Raw output is open keeps its
// inline Undo or refusal, reachable by keyboard once the sheet closes.
for (const viewport of [{ width: 390, height: 844 }, { width: 844, height: 390 }]) {
  test.describe(`phone Raw output return ${viewport.width}×${viewport.height}`, () => {
    test.use({ viewport });
    for (const disposition of ["success", "stale"] as const) {
      test(`HUB-J17 phone Raw output return ${viewport.width}×${viewport.height}: pending and ${disposition} remain usable`, journeyPart, async ({ page, journey }) => {
        const machine = fleetMachine(ATLAS);
        const hub = await journey.hub({ machines: [machine], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-operate", "factory-manage"] }, fleet: { [PELICAN]: fleet() } });
        let request: Route | undefined;
        await page.route("**/v1/sessions/*/operations", async (route) => { request = route; });
        const agent = () => agentRow(page, "swift-lark-3");
        const raw = () => page.getByRole("button", { name: "Raw output", exact: true });
        const drawer = () => page.getByRole("dialog", { name: "Raw output" });
        await journey.open();
        await conversationRow(page, "cas-src").click();
        await journey.stage("M12 a pending notice survives a shell rebuild and Raw output", async () => {
          await clickConversationHeaderAction(page, "#conversation-fleet");
          await agent().getByRole("button", { name: "Actions for swift-lark-3" }).click();
          await actionSheet(page).getByRole("menuitem", { name: "Pause" }).click();
          await expect.poll(() => Boolean(request)).toBe(true);
          await page.getByRole("button", { name: "Close tasks & progress" }).click();
          await expect(phoneNotice(page)).toContainText("swift-lark-3");
          // A catalog change re-renders, which replaces the shell.
          await hub.announceCatalog("atlas");
          await expect(phoneNotice(page)).toContainText("swift-lark-3");
          await expect(agent().getByRole("status", { name: "Fleet progress", exact: true, includeHidden: true })).toContainText("swift-lark-3");
          await raw().click();
          await expect(drawer()).toBeVisible();
          await page.keyboard.press("Escape");
          await expect(drawer()).toBeHidden();
          await expect(raw()).toBeFocused();
          await expect(phoneNotice(page)).toContainText("swift-lark-3");
        });
        await journey.stage("M12 a completion under Raw output keeps its feedback and the keyboard return", async () => {
          await raw().click();
          await expect(drawer()).toBeVisible();
          const body = request!.request().postDataJSON();
          await request!.fulfill(disposition === "success"
            ? { json: { op_id: body.op_id, outcome: { kind: "set_worker_hold" } } }
            : { status: 409, json: { error: "stale", current: { worker: "swift-lark-3", generation: 3 } } });
          const text = disposition === "success" ? "swift-lark-3 paused." : "swift-lark-3 already restarted.";
          await expect(fleetResults(page)).toHaveText(text);
          await expect(agent().getByRole("status", { name: "Fleet progress", exact: true, includeHidden: true })).toHaveCount(0);
          // On a phone the Undo sits above the composer, not in the sheet.
          if (disposition === "stale") await expect(agent().getByTestId("fleet-ops-note")).toHaveText(text);
          await page.keyboard.press("Escape");
          await expect(drawer()).toBeHidden();
          await expect(raw()).toBeFocused();
          await expect(phoneNotice(page)).toContainText(text);
          if (disposition === "success") {
            const undo = phoneNotice(page).getByRole("button", { name: "Undo", exact: true });
            await expect(undo).toBeVisible();
            // The real hit target, not force-clicking through a fixed overlay.
            expect(await undo.evaluate((button) => {
              const box = button.getBoundingClientRect();
              return button.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2));
            })).toBe(true);
            await undo.focus();
            await expect(undo).toBeFocused();
            // A new session changes the shell while Undo is the keyboard's
            // next action. Wait for the catalog read-back, then check focus.
            machine.sessions.push({ ...machine.sessions[0]!, name: "calm-wren-2", supervisor: "calm-wren-2", project_dir: "/projects/new-project", workers: [] });
            await hub.announceCatalog("atlas", { added: ["calm-wren-2"] });
            // Only a conversation row's name starts "<project> on <machine>, ".
            await expect(page.getByRole("navigation", { name: "Choose a supervisor", includeHidden: true }).getByRole("button", { name: /^\S+ on Atlas, /, includeHidden: true })).toHaveCount(2);
            await expect(undo).toBeFocused();
          }
        });
      });
    }
  });
}
