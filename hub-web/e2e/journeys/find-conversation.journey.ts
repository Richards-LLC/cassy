import { activate, phoneLayout, phoneFind, showConversationList } from "./responsive-goals";
import { join } from "node:path";
import { test, expect, journeyPart, RECEIPTS } from "./journey";
import { journeyStamp } from "./clock";
import { ATLAS, STUDIO, PELICAN, OTTER } from "./world";
import type { DoubleOptions, Machine } from "./hub-double";
import { LATEST_RELEASE_URL, SCOPES } from "./hub-double";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import type { Page } from "@playwright/test";

const escapeRegExp = (text: string) => text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
const sidebar = (page: Page) => page.getByRole("complementary", { name: "Supervisor conversations", exact: true });
// A row is named "<project> on <machine>, <codename>, …"; the list's other
// controls (project toggles, machine chips, End session, Resume) are not.
const conversationRow = (page: Page, spokenStart: string) => conversationList(page).getByRole("button", { name: new RegExp(`^${escapeRegExp(spokenStart)}`) });
/** Every row of these projects, shown or folded away, as the row class counted them. */
const conversationRows = (page: Page, projects: readonly string[]) => conversationList(page).getByRole("button", { name: new RegExp(`^(?:${projects.map(escapeRegExp).join("|")}) on `), includeHidden: true });
const projectCards = (page: Page) => conversationList(page).getByTestId("project-card");
const projectCardNames = (page: Page) => projectCards(page).getByTestId("project-card-name");
// cas-b01a: a machine's facts sit on its line (the card head when the project runs on one machine).
const machineLane = (page: Page, machineId: string) => conversationList(page).locator(`[data-lane-state][data-machine="${machineId}"]`);
// The row Enter opens has no ARIA state of its own; the search names it as its active descendant.
const listEnterTarget = (page: Page) => conversationList(page).locator('[data-enter-target="true"]');
const conversationHeading = (page: Page) => page.getByTestId("conversation-heading");
const headerTitle = (page: Page) => conversationHeading(page).getByRole("heading", { level: 1 });
const composer = (page: Page) => page.getByRole("textbox", { name: "Your message" });
const connection = (page: Page) => page.getByRole("status", { name: "Connection", exact: true, includeHidden: true });
const thread = (page: Page) => page.getByTestId("conversation-thread");
const emptyCard = (page: Page) => thread(page).getByTestId("empty");
const conversationPane = (page: Page) => page.getByRole("tabpanel", { name: "Conversation", exact: true });
const openingLine = (page: Page) => conversationPane(page).getByRole("status", { name: "Opening conversation", exact: true });
const hubStatus = (page: Page) => page.getByLabel("Hub status", { exact: true });
const machinesToggle = (page: Page) => hubStatus(page).getByRole("button");
const pairedMachines = (page: Page) => page.getByRole("dialog", { name: "Paired machines", exact: true });
const pairedMachine = (page: Page, label: string) => pairedMachines(page).getByTestId("paired-machine").filter({ has: page.getByRole("heading", { name: label, exact: true }) });
const closePairedMachines = (page: Page) => page.getByRole("button", { name: "Close paired machines" });
const webBuild = (page: Page) => page.getByTitle("Web client release and build", { exact: true });
const commandPalette = (page: Page) => page.getByRole("dialog", { name: "Commands", exact: true });
const paletteCommands = (page: Page) => commandPalette(page).getByRole("menuitem").or(commandPalette(page).getByRole("menuitemradio"));
const paletteHeadings = (page: Page) => commandPalette(page).getByTestId("palette-group-heading");
// As in the list, the command Enter runs and the open one are marked only by data attributes.
const paletteEnterTarget = (page: Page) => commandPalette(page).locator('[data-enter-target="true"]');
const paletteCurrent = (page: Page) => commandPalette(page).locator('[data-palette-current="true"]');

test("HUB-J3 machine versions distinguish installed runtimes, cached updates and the web build", journeyPart, async ({ page, journey }) => {
  let checks = 0, unavailable = false;
  await page.route(LATEST_RELEASE_URL, route => {
    checks++;
    return unavailable ? route.abort() : route.fulfill({ json: { tag_name: "v3.88.0" } });
  });
  const versions = { atlas: "3.9.0", studio: "3.88.0" };
  const installedVersions: Record<string, string> = {};
  const supervisors: Machine[] = [
    { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude", account_email: "operator@example.test", mcp_version: "3.80.0", installed_version: "3.88.0" })) },
    { ...STUDIO, sessions: STUDIO.sessions.map(session => ({ ...session, harness: "codex", mcp_version: "3.88.0", installed_version: "3.88.0" })) },
  ];
  const hub = await journey.hub({ machines: supervisors, paired: ["atlas", "studio"], versions, installedVersions, scopes: { atlas: [...SCOPES, "factory-manage"] } });
  await journey.open();
  // seedPaired clears localStorage during fixture setup. Measure the cache
  // after the real returning-user navigation, independently of that warm-up.
  await expect.poll(() => page.evaluate(() => JSON.parse(localStorage.getItem("commander.latest-release.v1") ?? "null")?.version)).toBe("3.88.0");
  const initialChecks = checks;
  const atlas = machineLane(page, "atlas");
  const studio = machineLane(page, "studio");
  // Atlas's hub still runs the binary from before 3.88.0 was installed.
  await expect(atlas).toHaveAttribute("data-hub-lag", "3.9.0");
  await expect(atlas).toContainText("3.88.0");
  // cas-da546: a version shows only on skew.
  await expect(studio).toHaveAttribute("data-version-shown", "false");
  await expect(webBuild(page)).toHaveText(/^Web \d+\.\d+\.\d+ · [a-f0-9]{8}$/);
  const atlasSupervisor = conversationRow(page, `cas-src on Atlas, ${PELICAN},`).getByTestId("conversation-word");
  const studioSupervisor = conversationRow(page, `gabber-studio on Studio Mac, ${OTTER},`).getByTestId("conversation-word");
  await journey.stage("Read each supervisor's MCP version and the installed upgrade (cas-8125)", async () => {
    await expect(atlasSupervisor).toHaveAttribute("data-build-state", "behind");
    await expect(atlasSupervisor).toHaveAttribute("data-build-version", "3.80.0");
    // In step with its machine: no word on the row (cas-da546).
    await expect(studioSupervisor).toHaveCount(0);
    // The account email is the row's second line in parentheses; a row without one has none.
    await expect(conversationRow(page, `cas-src on Atlas, ${PELICAN},`).getByTestId("conversation-account")).toHaveText("(operator@example.test)");
    await expect(conversationRow(page, `gabber-studio on Studio Mac, ${OTTER},`).getByTestId("conversation-account")).toHaveCount(0);
  });
  const captureVersions = async (name: string) => {
    if (!process.env.VERSION_QA) return;
    // Preserve the real production DOM and CSS for the strict visual polish
    // inspector; only asset URLs are inlined, with no replacement markup.
    mkdirSync(process.env.VERSION_QA, { recursive: true });
    const css = readFileSync("dist/app.css", "utf8").replace(/url\((?:["']?)([^)'"\s]+\.woff2)(?:["']?)\)/g, (_match, url: string) =>
      `url(data:font/woff2;base64,${readFileSync(`dist/${url.split("/").at(-1)}`).toString("base64")})`);
    const html = await page.evaluate(() => {
      const root = document.documentElement.cloneNode(true) as HTMLElement;
      root.querySelectorAll("script, link").forEach(node => node.remove());
      return `<!doctype html>${root.outerHTML}`;
    });
    writeFileSync(`${process.env.VERSION_QA}/machine-versions-${name}.html`, html.replace("</head>", `<style>${css}</style></head>`));
  };
  for (const width of [1280, 390]) for (const colorScheme of ["light", "dark"] as const) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
    await page.emulateMedia({ colorScheme });
    await journey.stage(`Read installed and available versions at ${width} in ${colorScheme}`, async () => {
      await expect(atlas).toBeVisible();
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      await expect(webBuild(page)).toBeVisible();
    });
    await captureVersions(`${width}-${colorScheme}`);
  }
  await journey.stage("The machine register repeats the installed and target versions", async () => {
    await machinesToggle(page).click();
    await expect(pairedMachine(page, ATLAS.label).getByTestId("paired-machine-runtime")).toContainText("3.88.0");
    await expect(pairedMachine(page, STUDIO.label).getByTestId("paired-machine-runtime")).toContainText("3.88.0");
    await closePairedMachines(page).click();
  });
  await journey.stage("Reloads and unknown machine versions do not invent update warnings or extra checks", async () => {
    versions.studio = "unknown";
    supervisors[1]!.sessions[0]!.mcp_version = undefined;
    await page.reload();
    await expect(studio).toBeVisible();
    await expect(studio).toHaveAttribute("data-version-shown", "false");
    await expect(studioSupervisor).toHaveCount(0);
    await expect(atlas).toContainText("3.88.0");
    expect(checks).toBe(initialChecks);
  });
  await journey.stage("An hourly failed check retains the last known release without retrying on reload", async () => {
    unavailable = true;
    await page.clock.fastForward(60 * 60_000 + 1);
    await expect.poll(() => checks).toBe(initialChecks + 1);
    await expect(atlas).toContainText("3.88.0");
    await page.reload();
    await expect(atlas).toContainText("3.88.0");
    expect(checks).toBe(initialChecks + 1);
  });
  await journey.stage("A hub older than its installed binary is restarted from its machine line (cas-d786, cas-b01a)", async () => {
    installedVersions.atlas = "3.88.0";
    await page.reload();
    // Studio's pairing may not manage the machine; Atlas's may.
    const restart = atlas.getByRole("button", { name: "Restart hub" });
    await expect(restart).toHaveAttribute("data-hub-restart", "idle");
    await restart.click();
    await expect(atlas.locator("[data-hub-restart]")).toHaveAttribute("data-hub-restart", "restarting");
    expect(hub.hubRestarts).toEqual([{ machine: "atlas", scopes: [...SCOPES, "factory-manage"] }]);
    // The restarted hub runs the installed binary; its reconnect re-reads that (a reload stands in for it here).
    await page.reload();
    await expect(atlas).toHaveAttribute("data-version-shown", "false");
    await expect(atlas.locator("[data-hub-restart]")).toHaveCount(0);

    await machinesToggle(page).click();
    await expect(pairedMachine(page, ATLAS.label).getByTestId("paired-machine-runtime")).toBeVisible();
    await closePairedMachines(page).click();
  });
});

// A third machine with a 40-character name (cas-1ca1): its row must ellipsise
// the name and keep the time stamp readable.
const FORGE: Machine = {
  id: "forge",
  label: "Forge build box with an unusual hostname · Linux",
  sessions: [{ name: "quiet-heron-7", supervisor: "quiet-heron-7", project_dir: "/projects/lighthouse", workers: ["swift-lark-3"], liveness: "live", last_activity_at: journeyStamp(-3 * 3_600_000), last_activity: "supervisor → swift-lark-3" }],
};

for (const width of [1280, 390]) for (const long of [true, false]) {
  test(`HUB-J3 a ${long ? "wrapped" : "short"} footer name keeps its status dot on the first line at ${width} (cas-94eb)`, journeyPart, async ({ page, journey }) => {
    const label = long ? "soundwave — a very long personal workstation name with several extra words and anunbrokentailthatneedstowrap" : "Atlas · Linux";
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
    await journey.hub({ machines: [{ ...ATLAS, label }], paired: [ATLAS.id] });
    await journey.stage("Read the machine name and its connection together", async () => {
      await journey.open();
      const footer = machinesToggle(page);
      await expect(footer.getByTestId("machine-badge-state")).toBeVisible();
      await expect(footer.getByText(label, { exact: true })).toHaveAttribute("title", label);
      const geometry = await footer.evaluate((button) => {
        const name = button.children[1] as HTMLElement;
        const range = document.createRange();
        range.setStart(name.firstChild!, 0); range.setEnd(name.firstChild!, 1);
        const first = range.getBoundingClientRect();
        const dot = button.children[0]!.getBoundingClientRect();
        const state = button.children[2]!.getBoundingClientRect();
        const bounds = button.getBoundingClientRect();
        return { firstTop: first.top, firstBottom: first.bottom, nameHeight: name.getBoundingClientRect().height,
          dotCentre: dot.top + dot.height / 2, dotRight: dot.right, nameLeft: first.left, stateCentre: state.top + state.height / 2,
          stateRight: state.right, right: bounds.right, textFits: name.scrollWidth <= name.clientWidth + 1 };
      });
      expect(geometry.dotCentre, "status dot belongs to the label's first line").toBeGreaterThanOrEqual(geometry.firstTop);
      expect(geometry.dotCentre, "status dot belongs to the label's first line").toBeLessThanOrEqual(geometry.firstBottom);
      expect(geometry.dotRight).toBeLessThan(geometry.nameLeft);
      expect(geometry.stateRight).toBeLessThanOrEqual(geometry.right);
      if (width === 1280 && long) {
        expect(geometry.nameHeight).toBeGreaterThan(geometry.firstBottom - geometry.firstTop);
        expect(geometry.textFits, "the full desktop machine name wraps inside the footer").toBe(true);
      }
      if (!long) {
        expect(geometry.stateCentre, "short names keep their state on the same row").toBeGreaterThanOrEqual(geometry.firstTop);
        expect(geometry.stateCentre).toBeLessThanOrEqual(geometry.firstBottom);
      }
      await footer.focus(); await page.keyboard.press("Enter");
      await expect(pairedMachines(page).getByRole("heading", { level: 3 })).toHaveText(label);
      await closePairedMachines(page).click();
      await expect(footer).toBeFocused();
    });
  });
}

test("HUB-J3 find the conversation that needs me", async ({ page, journey }) => {
  if (await phoneLayout(page)) { await phoneFind(page, journey); return; }
  // Fourteen stages, two searches, three page loads and the palette. On a
  // quiet host the test takes about 72 s (50 s of stages); on the loaded
  // merge-queue host its passing runs took up to 2.2 min and 6 of 10 at
  // --workers=2 ran past a 120 s budget in the late palette stages (cas-dff1).
  // Every wait inside is event-driven (hub double, DOM, page clock), so the
  // whole-test budget is sized from that loaded runtime with headroom.
  test.setTimeout(240_000);
  const atlas: Machine = { ...ATLAS, sessions: ATLAS.sessions.map((session) => ({ ...session })) };
  const atlasSession = atlas.sessions[0]!;
  const history: NonNullable<DoubleOptions["history"]> = {
    [PELICAN]: [{
      messages: [], has_earlier: false,
      replies: [{ notification_id: 999, reply_to: null, message: "The bank feed for October is ready. Should I reconcile it against the statement now?", summary: "", device_id: "journey-device", kind: "answer", attachments: [], session: PELICAN, at: journeyStamp(-1_000) }],
    }],
  };
  // cas-36cb: gabber-studio reports its harness, so its empty card wears the same mark as its header.
  const studio: Machine = { ...STUDIO, sessions: STUDIO.sessions.map((session) => ({ ...session, harness: "claude" })) };
  const hub = await journey.hub({ machines: [atlas, studio, FORGE], paired: ["atlas", "studio", "forge"], history });
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const search = page.getByRole("searchbox", { name: "Search conversations" });
  /** "Conversations" and its New session control sit on one line (cas-865c). */
  const expectOneRowHeading = async () => {
    const heading = sidebar(page).getByRole("heading", { name: "Conversations", level: 1, exact: true });
    const control = sidebar(page).getByRole("button", { name: "New session", exact: true });
    await expect(control).toBeVisible();
    const [h1, button] = await Promise.all([heading.boundingBox(), control.boundingBox()]);
    expect(Math.abs((h1!.y + h1!.height / 2) - (button!.y + button!.height / 2)), "heading and New session on one row").toBeLessThan(6);
    await expect(sidebar(page).getByRole("button", { name: "Pair a machine", exact: true })).toBeVisible();
  };
  const filter = page.getByRole("searchbox", { name: "Filter commands" });
  const rows = conversationRows(page, ["cas-src", "gabber-studio", "lighthouse"]);
  /**
   * cas-d4a9: the name Chromium's accessibility tree gives a node, which is
   * what a screen reader speaks. CSS generated content counts toward it unless
   * it carries empty alternative text.
   */
  const spokenName = async (selector: string) => {
    const cdp = await page.context().newCDPSession(page);
    try {
      const { root } = await cdp.send("DOM.getDocument", { depth: 0 });
      const { nodeId } = await cdp.send("DOM.querySelector", { nodeId: root.nodeId, selector });
      const { nodes } = await cdp.send("Accessibility.getPartialAXTree", { nodeId, fetchRelatives: false });
      return String(nodes[0]?.name?.value ?? "");
    } finally {
      await cdp.detach();
    }
  };
  // Ctrl/Cmd+K lands in the list search; pressed again from there, it opens
  // the command palette.
  const openPaletteFromKeyboard = async () => {
    if (!await search.evaluate(element => element === document.activeElement)) {
      await page.keyboard.press("ControlOrMeta+k");
      await expect(search).toBeFocused();
    }
    await page.keyboard.press("ControlOrMeta+k");
    await expect(filter).toBeFocused();
  };

  // The no-selection canvas: no context column (not even the folded strip),
  // the welcome centred in the canvas (journey F15, cas-9225).
  const welcomeLayout = () => page.evaluate(() => {
    const shell = document.querySelector<HTMLElement>(".conversation-shell")!;
    const main = document.querySelector<HTMLElement>(".conversation-main")!.getBoundingClientRect();
    const welcome = document.querySelector<HTMLElement>(".conversation-welcome h2")!.getBoundingClientRect();
    const rail = document.querySelector<HTMLElement>(".conversation-context");
    return {
      contextOpen: shell.classList.contains("context-open"),
      railWidth: rail ? Math.round(rail.getBoundingClientRect().width) : 0,
      mainRight: Math.round(main.right),
      welcomeLeft: Math.round(welcome.left),
      centred: Math.abs((welcome.left + welcome.right) / 2 - (main.left + main.right) / 2) <= 1,
    };
  });
  let firstWelcome: Awaited<ReturnType<typeof welcomeLayout>> | undefined;

  await journey.stage("See every machine's supervisors in one list", async () => {
    await journey.open();
    await expect(rows).toHaveCount(3);
    // cas-865c: the heading and New session share one row; nothing wraps.
    await expectOneRowHeading();
    firstWelcome = await welcomeLayout();
    expect(firstWelcome).toMatchObject({ contextOpen: false, railWidth: 0, mainRight: 1280, centred: true });
    // cas-ade2: project cards sort by name (cas-src, gabber-studio, lighthouse); each row names its role (cas-da546).
    await expect(projectCardNames(page)).toHaveText(["cas-src", "gabber-studio", "lighthouse"]);
    // cas-b01a: each one-machine project names its machine in the card head.
    expect(await list.locator("[data-lane-state]").evaluateAll(nodes => nodes.map(node => (node as HTMLElement).dataset.machine))).toEqual(["atlas", "studio", "forge"]);
    await expect(search).toBeVisible();
    await expect(search).toHaveAttribute("placeholder", /Ctrl K/);
  });

  await journey.stage("Each row's time is its own session's activity", async () => {
    // cas-6acf: a time comes only from the session's own activity, in words for
    // assistive tech, and never the catalog check every poll refreshes to "now".
    const lighthouse = conversationRow(page, "lighthouse on ");
    await expect(lighthouse.getByTestId("conversation-when")).toHaveText("3h");
    await expect(lighthouse).toHaveAccessibleName(/3 hours ago/);
    await expect(lighthouse).not.toHaveAccessibleName(/\b3h\b/);
    const times = () => rows.evaluateAll((rows) => rows.map((node) => {
      const time = node.querySelector<HTMLElement>(".conversation-when");
      return time ? `${time.textContent}|${time.title}` : "none";
    }));
    const before = await times();
    expect(before.some((entry) => entry.includes("Catalog checked")), before.join(", ")).toBe(false);
    // Across a catalog poll nothing turns "now" and nothing runs backwards.
    // the catalog refetch is driven by a machine event (cas-9772), not waited out.
    await Promise.all([hub.announceCatalog("atlas"), hub.announceCatalog("studio"), hub.announceCatalog("forge")]);
    expect(await times()).toEqual(before);
  });

  await journey.stage("Notice a new reply while away", async () => {
    // A new device knows only the session catalog. When the supervisor queues
    // a reply, it must fetch that thread's first history page before the row
    // can show the unread count and preview.
    atlasSession.last_activity_at = journeyStamp(-1_000);
    atlasSession.last_activity = "supervisor → Commander";
    await hub.announceCatalog("atlas");
    const unopened = conversationRow(page, "cas-src on ");
    await expect(unopened.getByLabel("1 unread")).toBeVisible();
    await expect(unopened).toHaveAccessibleName(/The bank feed for October is ready\./);
  });

  await journey.stage("Open the conversation, then notice its next reply", async () => {
    await conversationRow(page, "cas-src on ").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(conversationRow(page, "cas-src on ").getByLabel("1 unread")).toHaveCount(0);
    // The list is on screen beside the thread, so there is no back step (F17):
    // moving to another conversation is one click on its row.
    await expect(page.getByRole("button", { name: "Conversations", exact: true })).toBeHidden();
    await conversationRow(page, "gabber-studio on ").click();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    hub.supervisorSays(PELICAN, "The staging deploy finished; nothing needs you yet.", { kind: "status" });
    await expect(conversationRow(page, "cas-src on ").getByLabel("1 unread")).toBeVisible();
  });

  await journey.stage("Find the conversation through the list search", async () => {
    // A project name leaves its conversation as the only row.
    await search.fill("gabber");
    await expect(rows).toHaveCount(1);
    await expect(projectCardNames(page)).toHaveText(["gabber-studio"]);
    // The machine and the supervisor codename find it too.
    await search.fill("atlas");
    await expect(rows).toHaveCount(1);
    await expect(projectCardNames(page)).toHaveText(["cas-src"]);
    // cas-786a (journey F29): the row Enter opens carries its "Enter ↵" hint
    // and its unread count side by side, never one drawn over the other. Every
    // point of the count is the count's own, not the hint painted on top.
    await expect(listEnterTarget(page).getByLabel("1 unread")).toBeVisible();
    const covered = await listEnterTarget(page).getByLabel("1 unread").evaluate((badge) => {
      const box = badge.getBoundingClientRect();
      const points = [[0.5, 0.5], [0.15, 0.2], [0.85, 0.2], [0.15, 0.8], [0.85, 0.8]].map(([x, y]) => [box.left + box.width * x, box.top + box.height * y]);
      return points.filter(([x, y]) => { const hit = document.elementFromPoint(x, y); return hit !== badge && !badge.contains(hit); }).length;
    });
    expect.soft(covered, "points of the unread count covered by the Enter hint").toBe(0);
    // cas-d4a9: the "Enter ↵" hint is for the eye. The row is still heard by
    // its own name and unread count, not "… Enter ↵ 1 unread"; the field's
    // aria-activedescendant already says which row Enter opens.
    const hinted = '.conversation-sidebar .conversation-row[data-enter-target="true"]';
    expect(await spokenName(hinted), "the row's spoken name").not.toContain("Enter");
    expect(await listEnterTarget(page).ariaSnapshot(), "the row's aria snapshot").not.toContain("Enter");
    await search.fill(OTTER);
    await expect(rows).toHaveCount(1);
    await expect(projectCardNames(page)).toHaveText(["gabber-studio"]);
    await search.fill("no-such-project");
    await expect(rows).toHaveCount(0);
    await expect(page.getByTestId("conversation-empty")).toBeVisible();
    // Escape brings the whole list back.
    await search.press("Escape");
    await expect(search).toHaveValue("");
    await expect(rows).toHaveCount(3);
    await search.fill("gabber-studio");
    // cas-537f: the row Enter would open is marked, and named to assistive
    // tech as the field's active descendant.
    const target = listEnterTarget(page);
    await expect(target).toHaveCount(1);
    await expect(target).toHaveAccessibleName(/gabber-studio/);
    await expect(search).toHaveAttribute("aria-activedescendant", (await target.getAttribute("id"))!);
    await conversationRow(page, "gabber-studio on ").click();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    // The header names the project once; machine and codename sit beneath it.
    await expect(headerTitle(page)).toHaveText("gabber-studio");
    await expect(conversationHeading(page).getByTitle(`${STUDIO.label} · ${OTTER}`, { exact: true })).toContainText(`Studio Mac · macOS · ${OTTER}`);
    // cas-537f: opening a result clears the search, as Enter does; the whole
    // list (and every other row's unread count) is back.
    await expect(search).toHaveValue("");
    await expect(rows).toHaveCount(3);
    await expect(search).not.toHaveAttribute("aria-activedescendant");
  });

  // Catalog step titles verbatim (docs/qa/journeys.md HUB-J3, cas-0e5c).
  await journey.stage("An empty thread's card also leads with the project, with machine and codename beneath it", async () => {
    // gabber-studio is open with no turns yet: its card is titled by the
    // project, as the header and the row are, with machine · codename beneath
    // and the codename as its own identifier (cas-1ca1).
    const card = emptyCard(page);
    await expect(card).toBeVisible();
    // The card's title carries its own name as its tooltip.
    const title = card.getByTitle("gabber-studio", { exact: true });
    await expect(title).toHaveText("gabber-studio");
    await expect(title).not.toHaveClass(/codename/);
    await expect(card.getByTestId("proj2")).toHaveText(`Studio Mac · macOS · ${OTTER}`);
    await expect(card.getByTestId("proj2").getByTestId("codename")).toHaveText(OTTER);
    await expect(page.getByTestId("conversation-identity").getByTestId("conversation-avatar")).toHaveAttribute("data-harness", "claude");
    await expect(card.getByTestId("mono")).toHaveAttribute("data-harness", "claude");
  });

  await journey.stage("Find the conversation from the keyboard", async () => {
    // Ctrl+K from anywhere lands in the search; Enter opens the leading match
    // with the reply box focused, and the list is whole again.
    await page.keyboard.press("ControlOrMeta+k");
    await expect(search).toBeFocused();
    await page.keyboard.type("cas-src");
    await expect(rows).toHaveCount(1);
    await page.keyboard.press("Enter");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(headerTitle(page)).toHaveText("cas-src");
    await expect(page.getByRole("textbox", { name: "Your message" })).toBeFocused();
    await expect(search).toHaveValue("");
    await expect(rows).toHaveCount(3);
  });

  await journey.stage("A 40-character machine name wraps in its project header and stays separate from session times", async () => {
    const project = list.getByRole("group", { name: /^lighthouse ·/ });
    const chip = project.getByRole("button", { name: "Filter conversations on Forge build box with an unusual hostname, online", exact: true });
    // Project cards move the machine identity out of the row's timestamp
    // column. Its complete name wraps in the chip at both viewport widths.
    const clearOfRows = () => project.evaluate((node) => {
      const chip = node.querySelector<HTMLElement>(".project-machine-chip")!;
      const name = chip.getBoundingClientRect();
      const card = node.getBoundingClientRect();
      const row = node.querySelector(".conversation-row")!.getBoundingClientRect();
      return { whole: chip.scrollWidth <= chip.clientWidth + 1, contained: name.left >= card.left && name.right <= card.right, separate: name.bottom <= row.top };
    });
    await expect(chip).toContainText("Forge build box with an unusual hostname");
    expect(await clearOfRows()).toEqual({ whole: true, contained: true, separate: true });
    await chip.focus();
    await page.keyboard.press("Shift+Tab");
    await page.keyboard.press("Tab");
    await expect(chip).toBeFocused();
    await expect(chip).toHaveCSS("outline-style", "solid");
    await page.screenshot({ path: join(RECEIPTS, journey.id, "long-machine-focused.png") });
    await page.setViewportSize({ width: 390, height: 844 });
    await page.getByRole("button", { name: "Conversations", exact: true }).click();
    await expect(chip).toBeVisible();
    await expectOneRowHeading();
    expect(await clearOfRows()).toEqual({ whole: true, contained: true, separate: true });
    await page.screenshot({ path: join(RECEIPTS, journey.id, "long-machine-phone.png") });
    await page.setViewportSize({ width: 1280, height: 720 });
    await expect(page.getByTestId("conversation-welcome")).toBeVisible();
    expect(await welcomeLayout()).toEqual(firstWelcome);
  });

  await journey.stage("Jump to a supervisor by name", async () => {
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    // cas-a103: Tab reaches the list at once, before a live update or a filter refreshes it.
    await filter.press("Tab");
    await expect(paletteCommands(page).first()).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await expect(filter).toBeFocused();
    // Commands are grouped; the debugging switches wait, collapsed, in Advanced.
    const palette = commandPalette(page);
    // Commands sit with what they act on: Paired machines with the
    // machines, and "Dismiss all info" only when there is something to
    // dismiss (3.30.0 journey F4).
    await expect(paletteHeadings(page).filter({ visible: true })).toHaveText(["Conversations", "Machines", "Appearance", "Supervisors", "Advanced"]);
    // Only session commands sit under Conversations; groups carry no test id, so their data-palette-group names them.
    await expect(palette.getByTestId("palette-commands").locator('[data-palette-group="conversations"] button:not([data-palette-session])')).toHaveCount(0);
    await expect(palette.getByTestId("palette-commands").locator('[data-palette-group="machines"]')).toContainText(/\S/);
    await expect(palette.getByRole("menuitem", { name: /Dismiss all info/ })).toHaveCount(0);
    // cas-0546: Conversations is the only surface. No command opens a
    // terminal, shows worker panes or takes control; Advanced holds only the
    // dormant-session switch.
    await expect(palette.getByRole("menuitem", { name: /terminal|worker panes|control/i, includeHidden: true })).toHaveCount(0);
    // Advanced is the palette's one disclosure group.
    await expect(palette.locator('[data-palette-group="advanced"]').getByRole("menuitem", { includeHidden: true })).toHaveText([/^Show dormant sessions/]);
    await filter.fill("dormant");
    await expect(palette.getByRole("menuitem", { name: /Show dormant sessions/ })).toBeVisible();
    await filter.fill("light");
    const enterTarget = paletteEnterTarget(page);
    await expect(enterTarget).toHaveCount(1);
    await expect(enterTarget).toBeVisible();
    // The hint is drawn with empty alternative text, so it is seen and not
    // read into the command's name (cas-d4a9).
    expect(await enterTarget.evaluate((node) => getComputedStyle(node, "::after").content), "the Enter hint").toBe('"Enter ↵" / ""');
    expect(await spokenName('#command-palette .palette-command[data-enter-target="true"]'), "the command's spoken name").not.toContain("Enter");
    expect(await enterTarget.ariaSnapshot(), "the command's aria snapshot").not.toContain("Enter");
    const choices = paletteCommands(page);
    await filter.press("ArrowDown");
    await expect(enterTarget).toBeFocused();
    await page.keyboard.press("End");
    await expect(choices.last()).toBeFocused();
    await page.keyboard.press("Home");
    await expect(choices.nth(0)).toBeFocused();
    await page.keyboard.press("ArrowDown");
    await expect(choices.nth(1)).toBeFocused();
    await page.keyboard.press("ArrowUp");
    await page.keyboard.press("ArrowUp");
    await expect(filter).toBeFocused();
    // A project name finds its session too, and the row names that project.
    const rows = paletteCommands(page);
    await filter.fill("gabber");
    await expect(rows.visible()).toHaveCount(1);
    await expect(rows.visible().first()).toContainText("gabber-studio");
    await expect(rows.visible().first()).toContainText(String(OTTER));
    // Every word must match, not the whole phrase, as in the list search.
    await filter.fill("gabber studio");
    await expect(rows.visible()).toHaveCount(1);
    await expect(rows.visible().first()).toContainText("gabber-studio");
    await filter.fill(OTTER);
    const commands = paletteCommands(page);
    await expect(commands.visible()).toHaveCount(1);
    await expect(commands.visible().first()).toContainText("gabber-studio");
    await expect(page.getByRole("menuitemradio", { name: /Appearance · Dark/ })).toBeHidden();
    await page.getByRole("menuitem", { name: /Jump to gabber-studio/ }).click();
    await expect(commandPalette(page)).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await expect(headerTitle(page)).toHaveText("gabber-studio");
    // A mouse jump lands in the opened conversation's composer too. With a
    // conversation open the palette keeps the same groups: its actions
    // (Raw output, Interrupt) are in the conversation header, and the
    // palette speaks of conversations, not sessions (cas-0546).
    await expect(page.getByRole("textbox", { name: "Your message" })).toBeFocused();
    await openPaletteFromKeyboard();
    await expect(paletteHeadings(page)).toHaveText(["Conversations", "Machines", "Appearance", "Supervisors", "Advanced"]);
    await expect(filter).toHaveAttribute("placeholder", /\S/);
    await page.keyboard.press("Escape");
  });

  await journey.stage("Jump to a supervisor from the keyboard", async () => {
    // Mid-draft in the composer: closing the palette hands focus back to it,
    // which must not hold the switch back either.
    await page.getByRole("textbox", { name: "Your message" }).fill("Half a thought");
    await openPaletteFromKeyboard();
    await filter.fill(PELICAN);
    await filter.dispatchEvent("keydown", { key: "Enter", isComposing: true });
    await expect(filter).toBeFocused();
    await filter.dispatchEvent("keydown", { key: "Enter", keyCode: 229 });
    await expect(filter).toBeFocused();
    await filter.press("Enter");
    // Enter in the filter picks the leading "Jump to" row; the palette must
    // close with it rather than keep the modal up over the opened session.
    await expect(commandPalette(page)).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(headerTitle(page)).toHaveText("cas-src");
    // Focus lands in the opened conversation's composer, so the next keystroke
    // is part of the reply; the other conversation's draft stays its own.
    const composer = page.getByRole("textbox", { name: "Your message" });
    await expect(composer).toBeFocused();
    await expect(composer).toHaveValue("");
    await page.keyboard.type("On it");
    await expect(composer).toHaveValue("On it");
    // From the focused composer, arrowing onto the row must keep the filter:
    // opening the palette mid-draft owes a rebuild that must not land here.
    await openPaletteFromKeyboard();
    await filter.fill(OTTER);
    await filter.press("ArrowDown");
    await expect(page.getByRole("menuitem", { name: /Jump to gabber-studio/ })).toBeFocused();
    await expect(filter).toHaveValue(OTTER);
    await page.keyboard.press("Enter");
    await expect(commandPalette(page)).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await expect(composer).toBeFocused();
    await expect(composer).toHaveValue("Half a thought");
  });

  await journey.stage("A live update while a palette row is focused", async () => {
    // Land on a first visit and type straight away, so the conversation's
    // status and lease load while the reply box is busy and a rebuild is owed.
    const composer = page.getByRole("textbox", { name: "Your message" });
    await page.goto("./");
    await expect(page.getByRole("searchbox", { name: "Search conversations" })).toBeVisible();
    await openPaletteFromKeyboard();
    await filter.fill(OTTER);
    await filter.press("Enter");
    await expect(composer).toBeFocused();
    await page.keyboard.type("hi");
    await openPaletteFromKeyboard();
    await filter.fill(PELICAN);
    await filter.press("ArrowDown");
    const row = page.getByRole("menuitem", { name: /Jump to cas-src/ });
    await expect(row).toBeFocused();
    // Any render while the row has focus must leave the palette alone.
    hub.supervisorSays(OTTER, "Still here.", { kind: "status" });
    await expect(conversationHeading(page).getByTitle(`${STUDIO.label} · ${OTTER}`, { exact: true })).toBeVisible();
    // The render the update causes has happened (cas-dff1: on the turn itself, not 300 ms).
    await expect(thread(page)).toContainText("Still here.");
    await expect(filter).toHaveValue(PELICAN);
    await expect(row).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(commandPalette(page)).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(composer).toBeFocused();
  });

  await journey.stage("Reopen the palette to the full list", async () => {
    const palette = commandPalette(page);
    const commands = paletteCommands(page);
    const noMatch = palette.getByRole("status", { name: "No match", exact: true });
    let all = 0;
    const reopen = async () => {
      await openPaletteFromKeyboard();
      await expect(filter).toHaveValue("");
      await expect(commands.visible()).toHaveCount(all);
      await expect(noMatch).toBeHidden();
    };
    // Start with focus outside any field (a fresh load), so no deferred
    // rebuild happens to replace the dialog on close and hide the bug.
    await page.goto("./");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    // Close with ×, which does not rebuild the shell: the dialog comes back.
    await openPaletteFromKeyboard();
    // The full list is every command on screen, Advanced still collapsed.
    all = await commands.visible().count();
    expect(all).toBeGreaterThan(0);
    await filter.fill("zzzz");
    await expect(noMatch).toBeVisible();
    await page.getByRole("button", { name: "Close command palette" }).click();
    await expect(palette).toBeHidden();
    await expect(page.getByRole("searchbox", { name: "Search conversations" })).toBeFocused();
    await reopen();
    // A setting row closes it the same way.
    await filter.fill("Appearance · Light");
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    await reopen();
    // So does jumping to the conversation that is already open.
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await filter.fill(PELICAN);
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    // cas-786a (journey F30): with no filter, Enter goes to the next
    // conversation that needs the operator, never the one already open, and
    // the open one says so. gabber-studio gets a reply while cas-src is open
    // (visited once since the reload, so its machine is attached).
    await conversationRow(page, "gabber-studio on ").click();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await expect.poll(() => hub.hasSocket(OTTER)).toBe(true);
    await conversationRow(page, "cas-src on ").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    hub.supervisorSays(OTTER, "The Mac tests are green.", { kind: "status" });
    await expect(conversationRow(page, "gabber-studio on ").getByLabel("1 unread")).toBeVisible();
    await reopen();
    const current = paletteCurrent(page);
    await expect(current).toHaveCount(1);
    await expect(current).toContainText("cas-src");
    await expect(current).toHaveAttribute("aria-current", "true");
    const enterTarget = paletteEnterTarget(page);
    await expect(enterTarget).toHaveCount(1);
    await expect(enterTarget).toContainText("gabber-studio");
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    // Nothing waits now: Enter offers the first other conversation, here cas-src.
    await reopen();
    await expect(current).toContainText("gabber-studio");
    await expect(enterTarget).toContainText("cas-src");
    // Typing after the reopen filters from scratch.
    await filter.pressSequentially(OTTER.slice(0, 6));
    await expect(commands.visible().first()).toContainText("gabber-studio");
    await page.keyboard.press("Escape");
  });

  await journey.stage("Dismiss all info takes only the notices it counted, and Enter never runs a hidden command", async () => {
    const notice = (id: string, machine: Machine, kind = "session_removed") => ({ id, machineId: machine.id, machineLabel: machine.label, session: id, kind, message: id, createdAt: journeyStamp(-60_000) });
    const attentionStore = (add: ReturnType<typeof notice>[] = []) => page.evaluate((add) => new Promise<{ id: string; acknowledgedAt?: string }[]>((resolve, reject) => {
      const open = indexedDB.open("cas-commander-v1", 2);
      open.onerror = () => reject(open.error);
      open.onsuccess = () => {
        const db = open.result, tx = db.transaction("attention", "readwrite"), store = tx.objectStore("attention");
        for (const item of add) store.put(item);
        const all = store.getAll();
        tx.oncomplete = () => { db.close(); resolve(all.result); };
        tx.onerror = () => { db.close(); reject(tx.error); };
      };
    }), add);
    const acknowledged = async () => (await attentionStore()).filter((item) => item.acknowledgedAt).map((item) => item.id).sort();
    const earlier = await acknowledged();
    const offered = [notice("ended-1", atlas), notice("ended-2", atlas), notice("ended-4", studio), notice("ended-5", studio)];
    await attentionStore([...offered, notice("crashed-1", studio, "daemon_disconnected")]);
    await page.reload();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await openPaletteFromKeyboard();
    const palette = commandPalette(page);
    const dismiss = palette.getByRole("menuitem", { name: /Dismiss all info/ });
    const enterTarget = paletteEnterTarget(page);
    const announced = async () => expect(filter).toHaveAttribute("aria-activedescendant", (await enterTarget.getAttribute("id"))!);
    await expect(dismiss).toContainText("4 notices on 2 machines; warnings stay");
    // The count is not a way to find the command.
    await filter.fill("4 notices");
    await expect(dismiss).toBeHidden();
    await expect(filter).not.toHaveAttribute("aria-activedescendant");
    await filter.press("Enter");
    await expect(palette).toBeVisible();
    await filter.fill("dismiss");
    await expect(enterTarget).toContainText("Dismiss all info");
    await announced();
    // Label and Enter hint share the row's centre line.
    expect(await enterTarget.evaluate((row) => {
      const box = row.getBoundingClientRect(), label = row.querySelector("span")!.getBoundingClientRect();
      return Math.abs(label.top + label.height / 2 - (box.top + box.height / 2));
    }), "label off the row's centre").toBeLessThanOrEqual(1);
    // A fifth notice lands with the command already marked.
    await hub.emitMachineEvent("studio", "session_removed", "ended-3");
    await expect.poll(async () => (await attentionStore()).some((item) => item.id.startsWith("studio:event:"))).toBe(true);
    await expect(dismiss).toContainText("4 notices");
    if (RECEIPTS) await page.screenshot({ path: join(RECEIPTS, "HUB-J3", "palette-late-arrival.png") });
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    const dismissed = [...earlier, ...offered.map((item) => item.id)].sort();
    await expect.poll(acknowledged).toEqual(dismissed);
    await page.reload();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    expect(await acknowledged(), "the late notice and the warning are still open").toEqual(dismissed);
    await openPaletteFromKeyboard();
    await expect(dismiss).toContainText("1 notice on 1 machine; warnings stay");
    // Wheel the marked jump out of view with the filter still focused: Enter
    // brings it back and runs nothing; the next Enter runs it.
    const viewport = page.viewportSize()!;
    await page.setViewportSize({ width: 1440, height: 500 });
    await expect(enterTarget).toContainText("Jump to cas-src");
    await palette.getByTestId("palette-commands").hover();
    await page.mouse.wheel(0, 5_000);
    await expect(enterTarget).not.toBeInViewport();
    await expect(filter).toBeFocused();
    await filter.press("Enter");
    await expect(enterTarget).toBeInViewport({ ratio: 0.95 });
    await expect(palette).toBeVisible();
    if (RECEIPTS) await page.screenshot({ path: join(RECEIPTS, "HUB-J3", "palette-hidden-enter-held.png") });
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true, includeHidden: true })).toHaveCount(1);
    await announced();
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await page.setViewportSize(viewport);
  });

  await journey.stage("Open Paired machines from the palette, then a conversation", async () => {
    // Paired machines replaces the palette; the palette must stay closed
    // afterwards, not come back over the next conversation opened (cas-dfc8).
    const palette = commandPalette(page);
    const paired = pairedMachines(page);
    // The last stage's Escape only cleared the filter; close the palette first.
    if (await palette.isVisible()) await page.getByRole("button", { name: "Close command palette" }).click();
    await expect(palette).toBeHidden();
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await expect(palette).toBeVisible();
    await palette.getByRole("menuitem", { name: /Paired machines/ }).click();
    await expect(paired).toBeVisible();
    await expect(palette).toBeHidden();
    // cas-5e8b: the chips clear the description, Close is a 40px circle and
    // the installations control has an action pill's edge.
    const hint = (await paired.getByTestId("machine-register-hint").boundingBox())!;
    const chips = (await paired.locator("#paired-machine-filters").boundingBox())!;
    expect(chips.y - (hint.y + hint.height)).toBeGreaterThanOrEqual(12);
    expect(await closePairedMachines(page).evaluate((node) => {
      const box = node.getBoundingClientRect();
      return [box.width, box.height, parseFloat(getComputedStyle(node).borderTopLeftRadius) >= box.height / 2];
    })).toEqual([40, 40, true]);
    expect(await paired.getByRole("button", { name: /^Browser installations on / }).first().evaluate((node) => parseFloat(getComputedStyle(node).borderTopWidth))).toBeGreaterThan(0);
    await closePairedMachines(page).click();
    await expect(paired).toBeHidden();
    await conversationRow(page, "gabber-studio on ").click();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await expect(palette).toBeHidden();
    // And once more from the other conversation: still closed.
    await conversationRow(page, "cas-src on ").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(palette).toBeHidden();
  });

  await journey.stage("Open a conversation over a slow relay: one calm line, and the footer stays Connected", async () => {
    // Journey F3: opening a conversation used to flash "ATTEMPT 1 · dialing
    // the relay" and drop the footer to Reconnecting / "2 connected" while the
    // machine itself stayed connected. The double holds the attach for 2 s,
    // as a real relay does, and every frame of the footer and the pane is
    // recorded while it opens.
    const footerState = hubStatus(page).getByTestId("machine-badge-state");
    await expect(hubStatus(page).getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);
    await page.evaluate(() => {
      // cas-813a: also every loading look, where its line sits, the header
      // and row words, and the composer's width, frame by frame.
      const seen = { footer: new Set<string>(), pane: new Set<string>(), looks: new Set<string>(), centres: new Set<string>(), status: new Set<string>(), composer: new Set<number>(), details: new Set<string>() };
      (window as unknown as { __attachSeen: typeof seen }).__attachSeen = seen;
      const sample = () => {
        const footer = document.querySelector<HTMLElement>("#hub-footer-badges .machine-badge-state");
        if (footer) seen.footer.add(String(Boolean(document.querySelector("#hub-footer-badges .pairing-dot.connected"))));
        const pane = document.querySelector<HTMLElement>(".conversation-pane-slot");
        if (pane) seen.pane.add(pane.innerText.trim());
        if (!pane) return;
        for (const details of pane.querySelectorAll<HTMLDetailsElement>(".connection-details")) seen.details.add(details.open ? "open" : "closed");
        for (const verdict of pane.querySelectorAll(".terminal-state")) if ((verdict as HTMLElement).offsetParent) seen.looks.add("verdict card");
        for (const line of pane.querySelectorAll<HTMLElement>(".conversation-loading")) {
          if (!line.offsetParent) continue;
          seen.looks.add("loading-line");
          // Where a frame draws it: the header is fitted to its pane in the frame's own callback, after the
          // mutation that built it and before the paint (cas-c4bbb3f7), so this callback alone also sees a place
          // no frame showed.
          requestAnimationFrame(() => {
            if (!line.offsetParent) return;
            const box = line.getBoundingClientRect();
            seen.centres.add(`${Math.round(box.x + box.width / 2)},${Math.round(box.y + box.height / 2)}`);
          });
        }
        // The header's visible state is its rendered label, not the attach
        // phase underneath it (auth, dialing and attaching all read as Live).
        const header = document.querySelector<HTMLElement>("#conversation-connection")?.dataset.label;
        const row = document.querySelector<HTMLElement>('.conversation-row[aria-current="true"] .conversation-preview');
        if (header) seen.status.add(`header:${header}`);
        // A live row has no second line; any note it shows names its class.
        if (row) seen.status.add(`row-note:${row.className}`);
        const composer = document.querySelector<HTMLElement>("#message-text");
        if (composer?.offsetParent) seen.composer.add(Math.round(composer.getBoundingClientRect().width));
      };
      new MutationObserver(sample).observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
    });
    hub.delayAttach("quiet-heron-7", 2_000);
    await conversationRow(page, "lighthouse on ").click();
    const opening = openingLine(page);
    await expect(opening).toBeVisible();
    // cas-813a: still for the first second, then a quiet pulse.
    const dot = opening.locator("i").first();
    // Its first frames are still: the pulse is scheduled about a second after the open.
    expect(parseInt(await dot.evaluate((element) => element.style.animationDelay), 10), "motion waits after the open").toBeGreaterThanOrEqual(500);
    expect(await dot.evaluate((element) => element.getAnimations().map((animation) => (animation as CSSAnimation).animationName)), "the quiet pulse that follows").toEqual(["opening-dots"]);
    await expect(page.getByRole("button", { name: "Send to the lighthouse supervisor", exact: true })).toBeVisible();
    await expect(emptyCard(page).getByTitle("lighthouse", { exact: true })).toHaveText("lighthouse", { timeout: 10_000 });
    const seen = await page.evaluate(() => {
      const { footer, pane, looks, centres, status, composer, details } = (window as unknown as { __attachSeen: Record<string, Set<string | number>> }).__attachSeen;
      return { footer: [...footer], pane: [...pane], looks: [...looks], centres: [...centres], status: [...status], composer: [...composer], details: [...details] };
    });
    // Past the quiet window the attempt and stage were offered behind Details, closed.
    expect(seen.details, "Details while it opened").toEqual(["closed"]);
    // cas-813a: one loading look, in one place, centred in the reading area;
    // the header and row stay Live and the composer keeps its width.
    expect(seen.looks, "loading looks while it opened").toEqual(["loading-line"]);
    expect(seen.centres, "where the opening line sat").toHaveLength(1);
    const slot = (await conversationPane(page).boundingBox())!;
    const [cx, cy] = String(seen.centres[0]).split(",").map(Number);
    expect(Math.abs(cx - (slot.x + slot.width / 2)), "line centred across the reading area").toBeLessThan(4);
    expect(Math.abs(cy - (slot.y + slot.height / 2)), "line centred down the reading area").toBeLessThan(4);
    const settled = await connection(page).evaluate((node) => ({ label: node.dataset.label, phase: node.dataset.phase }));
    expect(settled.phase, "the opened conversation is live").toBe("live");
    expect(seen.status.filter((text) => String(text).startsWith("header:")), "the header kept its live state while it opened").toEqual([`header:${settled.label}`]);
    // Only a parked draft may give the live row a second line; a connection
    // note (outage, interrupted or unreachable) never appears while it opens.
    expect(seen.status.filter((text) => String(text).startsWith("row-note:") && !/\bdraft\b/.test(String(text))), "the selected row never shows a connection note while it opened").toEqual([]);
    expect(seen.composer, "composer widths while it opened").toHaveLength(1);
    // cas-766c: on a phone the empty card's machine · codename line keeps
    // the 40-character machine name (at least 16ch, its OS word dropped, never
    // cut mid-word) and the generated codename yields first.
    // The header's host line, at desktop and phone: the machine is on it, and
    // its OS word is whole or gone, never "· Lin…" (cas-766c).
    const headerHost = () => conversationHeading(page).getByTitle(`${FORGE.label} · ${FORGE.sessions[0]!.supervisor}`, { exact: true }).evaluate((line) => {
      const machine = line.querySelector<HTMLElement>(".host-machine")!;
      const ch = parseFloat(getComputedStyle(machine).fontSize) * 0.6;
      return { machineChars: machine.getBoundingClientRect().width / ch, osCut: (machine.querySelector<HTMLElement>(".host-os")?.getBoundingClientRect().width ?? 0) > 1 && machine.scrollWidth > machine.clientWidth + 1 };
    });
    for (const header of [await headerHost()]) { expect(header.machineChars, "machine on the header at 1280").toBeGreaterThanOrEqual(15.5); expect(header.osCut, "OS word cut at 1280").toBe(false); }
    await page.setViewportSize({ width: 390, height: 844 });
    for (const header of [await headerHost()]) { expect(header.machineChars, "machine on the header at 390").toBeGreaterThanOrEqual(4); expect(header.osCut, "OS word cut at 390").toBe(false); }
    const meta = emptyCard(page).getByTestId("proj2");
    const measureFit = () => meta.evaluate((line) => {
      const machine = line.querySelector<HTMLElement>(".proj2-machine")!;
      const ch = parseFloat(getComputedStyle(machine).fontSize) * 0.6;
      return { machineChars: machine.getBoundingClientRect().width / ch, os: (machine.querySelector<HTMLElement>(".host-os")?.getBoundingClientRect().width ?? 0) > 1, title: line.getAttribute("title") };
    });
    // Viewport resizing resolves before ResizeObserver has necessarily fitted the line.
    await expect.poll(measureFit, { message: "the phone metadata finishes fitting after resize" }).toMatchObject({ os: false });
    const fitted = await measureFit();
    expect(fitted.machineChars, "the machine keeps 16ch at 390px").toBeGreaterThanOrEqual(15.5);
    expect(fitted.os, "the OS word goes before the name is cut").toBe(false);
    expect(fitted.title).toBe("Forge build box with an unusual hostname · Linux · quiet-heron-7");
    await page.setViewportSize({ width: 1280, height: 720 });
    expect(seen.footer, "the footer while the conversation opened").toEqual(["true"]);
    expect(seen.looks).not.toContain("verdict card");
    await expect(hubStatus(page).getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);
  });

  await journey.stage("A first open that misses the 3-second mark retries calmly, and the footer stays Connected", async () => {
    // cas-28df: a conversation whose first attach sends no session state
    // within 3 s retries. On a live machine that used to drop the footer to
    // "1 connected" and flash an unavailable notice and the full retry
    // timeline. A fresh visit reopens lighthouse; the double answers its first
    // attach only after 3.5 s, so the first try times out and the retry opens it.
    await page.addInitScript(() => {
      const seen = { footer: [] as string[], pane: [] as string[], connected: false };
      (window as unknown as { __retrySeen: typeof seen }).__retrySeen = seen;
      const sample = () => {
        const footer = String(Boolean(document.querySelector("#hub-footer-badges .pairing-dot.connected")));
        // Machines come up one by one on load; watch the footer once all are.
        if (footer === "true") seen.connected = true;
        if (seen.connected && footer && seen.footer.at(-1) !== footer) seen.footer.push(footer);
        const pane = document.querySelector(".conversation-pane-slot .conversation-loading") ? "loading-line" : document.querySelector(".conversation-pane-slot .terminal-state") ? "verdict-card" : "thread";
        if (pane && seen.pane.at(-1) !== pane) seen.pane.push(pane);
      };
      document.addEventListener("DOMContentLoaded", () => new MutationObserver(sample).observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true }));
    });
    hub.delayAttach("quiet-heron-7", 3_500);
    await page.reload();
    const opening = openingLine(page);

    await expect(emptyCard(page).getByTitle("lighthouse", { exact: true })).toHaveText("lighthouse", { timeout: 15_000 });
    const seen = await page.evaluate(() => (window as unknown as { __retrySeen: { footer: string[]; pane: string[] } }).__retrySeen);
    expect(seen.pane).toContain("loading-line");
    expect(seen.footer, "the footer once every machine was up").toEqual(["true"]);
    expect(seen.pane).not.toContain("verdict-card");
    await expect(hubStatus(page).getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);
  });
});

// cas-2a33: the journeys above run on a browser that declares Linux, so they
// read "Ctrl K". On a Mac every surface names the palette chord "⌘K" instead,
// never both, and ⌘K reaches the search and then the palette.
test.describe("on a Mac", () => {
  test.use({ journeyPlatform: "mac" });

  test("HUB-J3 on a Mac, every surface names the palette chord ⌘K (cas-2a33)", journeyPart, async ({ page, journey }) => {
    await journey.stage("On a Mac, the search and the Appearance & commands control say ⌘K, and ⌘K opens them", async () => {
      await journey.hub({ machines: [ATLAS], paired: ["atlas"] });
      await journey.open();
      const phone = await phoneLayout(page);
      const search = page.getByRole("searchbox", { name: "Search conversations" });
      await expect(search).toHaveAttribute("placeholder", phone ? /^(?!.*⌘K).+$/ : /⌘K/);
      if (phone) await activate(page, page.getByRole("button", { name: "Appearance & commands", exact: true }));
      else {
        await page.keyboard.press("Meta+k");
        await expect(search).toBeFocused();
        await page.keyboard.press("Meta+k");
      }
      await expect(page.getByRole("searchbox", { name: "Filter commands" })).toBeFocused();
      if (phone) await activate(page, page.getByRole("button", { name: "Close command palette", exact: true }));
      else await page.keyboard.press("Escape");
      await activate(page, conversationRow(page, "cas-src on "));
      await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
      await showConversationList(page);
      // The list returns through Back on phone; its
      // Appearance & commands control names the same chord in its tooltip.
      await expect(page.getByRole("button", { name: "Appearance & commands", exact: true })).toHaveAttribute("title", /⌘K/);
      await expect(search).toHaveAttribute("placeholder", phone ? /^(?!.*⌘K).+$/ : /⌘K/);

      expect(await page.evaluate(() => [...document.querySelectorAll("[title], [placeholder], [aria-label]")].map((node) => `${node.getAttribute("title") ?? ""} ${node.getAttribute("placeholder") ?? ""} ${node.getAttribute("aria-label") ?? ""}`).filter((text) => text.includes("Ctrl K")))).toEqual([]);
    });
  });
});

for (const width of [1280, 390]) {
  test(`HUB-J3 supervisor exit ends the conversation at ${width} (cas-cec1)`, journeyPart, async ({ page, journey }) => {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 });
    const machine: Machine = { ...ATLAS, sessions: [
      { ...ATLAS.sessions[0]!, workers: ["worker-a", "worker-b", "worker-c"] },
      { ...ATLAS.sessions[0]!, name: "second-draft", supervisor: "second-draft" },
    ] };
    const session = machine.sessions[0]!;
    const hub = await journey.hub({ machines: [machine], paired: [machine.id] });
    await journey.open();
    // Rows sort by supervisor name, so this session's row comes before second-draft's.
    await conversationRow(page, `cas-src on Atlas, ${session.supervisor},`).click();
    await expect(composer(page)).toBeVisible();
    await journey.stage("Supervisor and workers are live", async () => {
      await expect(connection(page)).toHaveAttribute("data-phase", "live"); await expect(connection(page)).toHaveAttribute("data-degraded", "false");
      await composer(page).fill("Keep this inactive draft");
      await showConversationList(page);
      await conversationRow(page, "cas-src on Atlas, second-draft,").click();
      await composer(page).fill("Keep this focused draft");
      await expect(composer(page)).toBeFocused();
    });
    machine.sessions[1]!.liveness = "stale_metadata";
    session.ended = { at: journeyStamp(), reason: "prompt_input_exit", workers_stopped: ["worker-a", "worker-b"], worker_states: ["worker-a: stopped", "worker-b: stopped", "worker-c: still running; tasks retained"], orphans: ["worker-c"], unverified: [] };
    session.liveness = "stale_metadata";
    session.workers = ["worker-c"];
    // cas-c095: the hub's events for a deliberate exit, then a crash elsewhere
    // that proves the stream was read. Only the crash becomes attention.
    const base = { revision: 0, session: session.name, pane_id: null, at: journeyStamp() };
    await hub.sendMachineEvents(machine.id, [
      { ...base, kind: "pane_exited", sequence: 9101, pane_id: session.supervisor, payload: { exit_code: 0, role: "supervisor" } },
      { ...base, kind: "daemon_disconnected", sequence: 9102, diagnostic: { cause: { kind: "clean_exit", code: 0 }, next_action: "Inspect the factory daemon log and session metadata." } },
      { ...base, kind: "daemon_disconnected", sequence: 9103, session: "another-session", diagnostic: { cause: { kind: "signal", signal: 9, name: "SIGKILL", core_dumped: null }, next_action: "Inspect the factory daemon log and session metadata." } },
    ]);
    await expect.poll(() => page.evaluate(async () => {
      const db = await new Promise<IDBDatabase>((resolve, reject) => {
        const request = indexedDB.open("cas-commander-v1", 2);
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      const rows = await new Promise<{ id: string }[]>((resolve, reject) => {
        const request = db.transaction("attention").objectStore("attention").getAll();
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      db.close();
      return rows.map(row => row.id).filter(id => id.startsWith("atlas:event:")).sort();
    }), { message: "a deliberate exit files no attention item" }).toEqual(["atlas:event:9103"]);
    await hub.announceCatalog(machine.id);
    await journey.stage("Ended sessions leave navigation without retrying (cas-f8ab)", async () => {
      await expect(conversationRows(page, ["cas-src"])).toHaveCount(0);
      await expect(projectCards(page)).toHaveCount(0);
      await expect(composer(page)).toBeHidden();
      await expect(page.getByTestId("terminal-disconnected-banner")).toHaveCount(0);
      // End evidence and worker accounting remain in the hub's history model.
      expect(session.ended).toMatchObject({ workers_stopped: ["worker-a", "worker-b"], orphans: ["worker-c"] });
      await showConversationList(page);
      await expect(conversationRows(page, ["cas-src"])).toHaveCount(0);
    });
    await journey.stage("Focused and inactive drafts remain in Saved messages after reload (cas-45b8)", async () => {
      const saved = page.getByRole("region", { name: "Saved messages" });
      const readSavedDrafts = async () => {
        await expect(saved.getByRole("article")).toHaveCount(2);
        for (const details of await saved.getByRole("group").all()) {
          if (!await details.evaluate(node => (node as HTMLDetailsElement).open)) await details.getByText("Details", { exact: true }).click();
        }
        await expect(saved).toContainText("Keep this inactive draft");
        await expect(saved).toContainText("Keep this focused draft");
      };
      await readSavedDrafts();
      await page.reload();
      await expect(conversationRows(page, ["cas-src"])).toHaveCount(0);
      await readSavedDrafts();
      // A new supervisor with the same name starts with an empty composer;
      // the archived words stay reachable beside other live conversations.
      session.ended = undefined;
      session.liveness = "live";
      await hub.announceCatalog(machine.id);
      await conversationRow(page, "cas-src on ").click();
      await expect(composer(page)).toHaveValue("");
      await showConversationList(page);
      await readSavedDrafts();
    });
  });
}

// cas-ade2: the register is alphabetical. Two supervisors of one project on
// two machines trade recency on every update; no card or row ever moves.
test("HUB-J3 project cards and supervisor rows keep their places while two machines stay active (cas-ade2)", journeyPart, async ({ page, journey }) => {
  // The catalog lists widget first; the register still puts cas-src first.
  const atlas: Machine = { ...ATLAS, sessions: [
    { ...ATLAS.sessions[0]!, name: "amber-otter-5", supervisor: "amber-otter-5", project_dir: "/projects/widget" },
    { ...ATLAS.sessions[0]!, name: "zesty-heron-3", supervisor: "zesty-heron-3", project_dir: "/projects/cas-src" },
  ] };
  const studio: Machine = { ...STUDIO, sessions: [{ ...STUDIO.sessions[0]!, name: "bright-robin-2", supervisor: "bright-robin-2", project_dir: "/projects/cas-src" }] };
  const stamp = (tick: number) => {
    // Each update makes a different session the newest, as live work does.
    atlas.sessions[0]!.last_activity_at = journeyStamp(-30_000 - tick * 1_000);
    atlas.sessions[1]!.last_activity_at = journeyStamp(tick % 2 ? -1_000 : -90_000);
    studio.sessions[0]!.last_activity_at = journeyStamp(tick % 2 ? -90_000 : -1_000);
  };
  stamp(0);
  const hub = await journey.hub({ machines: [atlas, studio], paired: ["atlas", "studio"] });
  await journey.open();
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const layout = () => list.evaluate((nav) => [...nav.querySelectorAll<HTMLElement>(".project-card")].map((card) => [
    card.querySelector(".project-card-name")?.textContent ?? "",
    ...[...card.querySelectorAll<HTMLElement>(".conversation-row")].map((row) => row.dataset.threadKey ?? ""),
  ]));
  await journey.stage("Cards sort by project name and rows by machine, then supervisor name", async () => {
    await expect(conversationRows(page, ["cas-src", "widget"])).toHaveCount(3);
    expect(await layout()).toEqual([["cas-src", "atlas:zesty-heron-3", "studio:bright-robin-2"], ["widget", "atlas:amber-otter-5"]]);
  });
  const first = await layout();
  // Tag each rendered row so a re-created or moved node is caught too.
  await list.evaluate((nav) => nav.querySelectorAll<HTMLElement>(".conversation-row").forEach((row, index) => { (row as unknown as { ade2?: number }).ade2 = index; }));
  await journey.stage("Repeated activity updates on both machines move nothing", async () => {
    for (let tick = 1; tick <= 4; tick++) {
      stamp(tick);
      await hub.announceCatalog("atlas");
      await hub.announceCatalog("studio");
      expect(await layout(), `update ${tick}`).toEqual(first);
      expect(await list.evaluate((nav) => [...nav.querySelectorAll(".conversation-row")].map((row) => (row as unknown as { ade2?: number }).ade2)), `update ${tick} keeps every row node in place`).toEqual([0, 1, 2]);
    }
  });
});
