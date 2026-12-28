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
const conversationRow = (page: Page, spokenStart: string) => conversationList(page).getByRole("button", { name: new RegExp(`^${escapeRegExp(spokenStart)}`) });
const conversationRows = (page: Page, projects: readonly string[]) => conversationList(page).getByRole("button", { name: new RegExp(`^(?:${projects.map(escapeRegExp).join("|")}) on `), includeHidden: true });
const projectCards = (page: Page) => conversationList(page).getByTestId("project-card");
const projectCardNames = (page: Page) => projectCards(page).getByTestId("project-card-name");
const machineLane = (page: Page, machineId: string) => conversationList(page).locator(`[data-lane-state][data-machine="${machineId}"]`);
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
  await expect.poll(() => page.evaluate(() => JSON.parse(localStorage.getItem("commander.latest-release.v1") ?? "null")?.version)).toBe("3.88.0");
  const initialChecks = checks;
  const atlas = machineLane(page, "atlas");
  const studio = machineLane(page, "studio");
  await expect(atlas).toHaveAttribute("data-hub-lag", "3.9.0");
  await expect(atlas).toContainText("3.88.0");
  await expect(studio).toHaveAttribute("data-version-shown", "false");
  await expect(webBuild(page)).toHaveText(/^Web \d+\.\d+\.\d+ · [a-f0-9]{8}$/);
  const atlasSupervisor = conversationRow(page, `cas-src on Atlas, ${PELICAN},`).getByTestId("conversation-word");
  const studioSupervisor = conversationRow(page, `gabber-studio on Studio Mac, ${OTTER},`).getByTestId("conversation-word");
  await journey.stage("Read each supervisor's MCP version and the installed upgrade (cas-8125)", async () => {
    await expect(atlasSupervisor).toHaveAttribute("data-build-state", "behind");
    await expect(atlasSupervisor).toHaveAttribute("data-build-version", "3.80.0");
    await expect(studioSupervisor).toHaveCount(0);
    await expect(conversationRow(page, `cas-src on Atlas, ${PELICAN},`).getByTestId("conversation-account")).toHaveText("(operator@example.test)");
    await expect(conversationRow(page, `gabber-studio on Studio Mac, ${OTTER},`).getByTestId("conversation-account")).toHaveCount(0);
  });
  const captureVersions = async (name: string) => {
    if (!process.env.VERSION_QA) return;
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
    const restart = atlas.getByRole("button", { name: "Restart hub" });
    await expect(restart).toHaveAttribute("data-hub-restart", "idle");
    await restart.click();
    await expect(atlas.locator("[data-hub-restart]")).toHaveAttribute("data-hub-restart", "restarting");
    expect(hub.hubRestarts).toEqual([{ machine: "atlas", scopes: [...SCOPES, "factory-manage"] }]);
    await page.reload();
    await expect(atlas).toHaveAttribute("data-version-shown", "false");
    await expect(atlas.locator("[data-hub-restart]")).toHaveCount(0);

    await machinesToggle(page).click();
    await expect(pairedMachine(page, ATLAS.label).getByTestId("paired-machine-runtime")).toBeVisible();
    await closePairedMachines(page).click();
  });
});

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
  test.setTimeout(240_000);
  const atlas: Machine = { ...ATLAS, sessions: ATLAS.sessions.map((session) => ({ ...session })) };
  const atlasSession = atlas.sessions[0]!;
  const history: NonNullable<DoubleOptions["history"]> = {
    [PELICAN]: [{
      messages: [], has_earlier: false,
      replies: [{ notification_id: 999, reply_to: null, message: "The bank feed for October is ready. Should I reconcile it against the statement now?", summary: "", device_id: "journey-device", kind: "answer", attachments: [], session: PELICAN, at: journeyStamp(-1_000) }],
    }],
  };
  const studio: Machine = { ...STUDIO, sessions: STUDIO.sessions.map((session) => ({ ...session, harness: "claude" })) };
  const hub = await journey.hub({ machines: [atlas, studio, FORGE], paired: ["atlas", "studio", "forge"], history });
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const search = page.getByRole("searchbox", { name: "Search conversations" });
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
  const openPaletteFromKeyboard = async () => {
    if (!await search.evaluate(element => element === document.activeElement)) {
      await page.keyboard.press("ControlOrMeta+k");
      await expect(search).toBeFocused();
    }
    await page.keyboard.press("ControlOrMeta+k");
    await expect(filter).toBeFocused();
  };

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
    await expectOneRowHeading();
    firstWelcome = await welcomeLayout();
    expect(firstWelcome).toMatchObject({ contextOpen: false, railWidth: 0, mainRight: 1280, centred: true });
    await expect(projectCardNames(page)).toHaveText(["cas-src", "gabber-studio", "lighthouse"]);
    expect(await list.locator("[data-lane-state]").evaluateAll(nodes => nodes.map(node => (node as HTMLElement).dataset.machine))).toEqual(["atlas", "studio", "forge"]);
    await expect(search).toBeVisible();
    await expect(search).toHaveAttribute("placeholder", /Ctrl K/);
  });

  await journey.stage("Each row's time is its own session's activity", async () => {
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
    await Promise.all([hub.announceCatalog("atlas"), hub.announceCatalog("studio"), hub.announceCatalog("forge")]);
    expect(await times()).toEqual(before);
  });

  await journey.stage("Notice a new reply while away", async () => {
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
    await expect(page.getByRole("button", { name: "Conversations", exact: true })).toBeHidden();
    await conversationRow(page, "gabber-studio on ").click();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    hub.supervisorSays(PELICAN, "The staging deploy finished; nothing needs you yet.", { kind: "status" });
    await expect(conversationRow(page, "cas-src on ").getByLabel("1 unread")).toBeVisible();
  });

  await journey.stage("Find the conversation through the list search", async () => {
    await search.fill("gabber");
    await expect(rows).toHaveCount(1);
    await expect(projectCardNames(page)).toHaveText(["gabber-studio"]);
    await search.fill("atlas");
    await expect(rows).toHaveCount(1);
    await expect(projectCardNames(page)).toHaveText(["cas-src"]);
    await expect(listEnterTarget(page).getByLabel("1 unread")).toBeVisible();
    const covered = await listEnterTarget(page).getByLabel("1 unread").evaluate((badge) => {
      const box = badge.getBoundingClientRect();
      const points = [[0.5, 0.5], [0.15, 0.2], [0.85, 0.2], [0.15, 0.8], [0.85, 0.8]].map(([x, y]) => [box.left + box.width * x, box.top + box.height * y]);
      return points.filter(([x, y]) => { const hit = document.elementFromPoint(x, y); return hit !== badge && !badge.contains(hit); }).length;
    });
    expect.soft(covered, "points of the unread count covered by the Enter hint").toBe(0);
    const hinted = '.conversation-sidebar .conversation-row[data-enter-target="true"]';
    expect(await spokenName(hinted), "the row's spoken name").not.toContain("Enter");
    expect(await listEnterTarget(page).ariaSnapshot(), "the row's aria snapshot").not.toContain("Enter");
    await search.fill(OTTER);
    await expect(rows).toHaveCount(1);
    await expect(projectCardNames(page)).toHaveText(["gabber-studio"]);
    await search.fill("no-such-project");
    await expect(rows).toHaveCount(0);
    await expect(page.getByTestId("conversation-empty")).toBeVisible();
    await search.press("Escape");
    await expect(search).toHaveValue("");
    await expect(rows).toHaveCount(3);
    await search.fill("gabber-studio");
    const target = listEnterTarget(page);
    await expect(target).toHaveCount(1);
    await expect(target).toHaveAccessibleName(/gabber-studio/);
    await expect(search).toHaveAttribute("aria-activedescendant", (await target.getAttribute("id"))!);
    await conversationRow(page, "gabber-studio on ").click();
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await expect(headerTitle(page)).toHaveText("gabber-studio");
    await expect(conversationHeading(page).getByTitle(`${STUDIO.label} · ${OTTER}`, { exact: true })).toContainText(`Studio Mac · macOS · ${OTTER}`);
    await expect(search).toHaveValue("");
    await expect(rows).toHaveCount(3);
    await expect(search).not.toHaveAttribute("aria-activedescendant");
  });

  await journey.stage("An empty thread's card also leads with the project, with machine and codename beneath it", async () => {
    const card = emptyCard(page);
    await expect(card).toBeVisible();
    const title = card.getByTitle("gabber-studio", { exact: true });
    await expect(title).toHaveText("gabber-studio");
    await expect(title).not.toHaveClass(/codename/);
    await expect(card.getByTestId("proj2")).toHaveText(`Studio Mac · macOS · ${OTTER}`);
    await expect(card.getByTestId("proj2").getByTestId("codename")).toHaveText(OTTER);
    await expect(page.getByTestId("conversation-identity").getByTestId("conversation-avatar")).toHaveAttribute("data-harness", "claude");
    await expect(card.getByTestId("mono")).toHaveAttribute("data-harness", "claude");
  });

  await journey.stage("Find the conversation from the keyboard", async () => {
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
    await filter.press("Tab");
    await expect(paletteCommands(page).first()).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await expect(filter).toBeFocused();
    const palette = commandPalette(page);
    await expect(paletteHeadings(page).filter({ visible: true })).toHaveText(["Conversations", "Machines", "Appearance", "Supervisors", "Advanced"]);
    await expect(palette.getByTestId("palette-commands").locator('[data-palette-group="conversations"] button:not([data-palette-session])')).toHaveCount(0);
    await expect(palette.getByTestId("palette-commands").locator('[data-palette-group="machines"]')).toContainText(/\S/);
    await expect(palette.getByRole("menuitem", { name: /Dismiss all info/ })).toHaveCount(0);
    await expect(palette.getByRole("menuitem", { name: /terminal|worker panes|control/i, includeHidden: true })).toHaveCount(0);
    await expect(palette.locator('[data-palette-group="advanced"]').getByRole("menuitem", { includeHidden: true })).toHaveText([/^Show dormant sessions/]);
    await filter.fill("dormant");
    await expect(palette.getByRole("menuitem", { name: /Show dormant sessions/ })).toBeVisible();
    await filter.fill("light");
    const enterTarget = paletteEnterTarget(page);
    await expect(enterTarget).toHaveCount(1);
    await expect(enterTarget).toBeVisible();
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
    const rows = paletteCommands(page);
    await filter.fill("gabber");
    await expect(rows.visible()).toHaveCount(1);
    await expect(rows.visible().first()).toContainText("gabber-studio");
    await expect(rows.visible().first()).toContainText(String(OTTER));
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
    await expect(page.getByRole("textbox", { name: "Your message" })).toBeFocused();
    await openPaletteFromKeyboard();
    await expect(paletteHeadings(page)).toHaveText(["Conversations", "Machines", "Appearance", "Supervisors", "Advanced"]);
    await expect(filter).toHaveAttribute("placeholder", /\S/);
    await page.keyboard.press("Escape");
  });

  await journey.stage("Jump to a supervisor from the keyboard", async () => {
    await page.getByRole("textbox", { name: "Your message" }).fill("Half a thought");
    await openPaletteFromKeyboard();
    await filter.fill(PELICAN);
    await filter.dispatchEvent("keydown", { key: "Enter", isComposing: true });
    await expect(filter).toBeFocused();
    await filter.dispatchEvent("keydown", { key: "Enter", keyCode: 229 });
    await expect(filter).toBeFocused();
    await filter.press("Enter");
    await expect(commandPalette(page)).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(headerTitle(page)).toHaveText("cas-src");
    const composer = page.getByRole("textbox", { name: "Your message" });
    await expect(composer).toBeFocused();
    await expect(composer).toHaveValue("");
    await page.keyboard.type("On it");
    await expect(composer).toHaveValue("On it");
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
    hub.supervisorSays(OTTER, "Still here.", { kind: "status" });
    await expect(conversationHeading(page).getByTitle(`${STUDIO.label} · ${OTTER}`, { exact: true })).toBeVisible();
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
    await page.goto("./");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await openPaletteFromKeyboard();
    all = await commands.visible().count();
    expect(all).toBeGreaterThan(0);
    await filter.fill("zzzz");
    await expect(noMatch).toBeVisible();
    await page.getByRole("button", { name: "Close command palette" }).click();
    await expect(palette).toBeHidden();
    await expect(page.getByRole("searchbox", { name: "Search conversations" })).toBeFocused();
    await reopen();
    await filter.fill("Appearance · Light");
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    await reopen();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await filter.fill(PELICAN);
    await filter.press("Enter");
    await expect(palette).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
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
    await reopen();
    await expect(current).toContainText("gabber-studio");
    await expect(enterTarget).toContainText("cas-src");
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
    await filter.fill("4 notices");
    await expect(dismiss).toBeHidden();
    await expect(filter).not.toHaveAttribute("aria-activedescendant");
    await filter.press("Enter");
    await expect(palette).toBeVisible();
    await filter.fill("dismiss");
    await expect(enterTarget).toContainText("Dismiss all info");
    await announced();
    expect(await enterTarget.evaluate((row) => {
      const box = row.getBoundingClientRect(), label = row.querySelector("span")!.getBoundingClientRect();
      return Math.abs(label.top + label.height / 2 - (box.top + box.height / 2));
    }), "label off the row's centre").toBeLessThanOrEqual(1);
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
    const palette = commandPalette(page);
    const paired = pairedMachines(page);
    if (await palette.isVisible()) await page.getByRole("button", { name: "Close command palette" }).click();
    await expect(palette).toBeHidden();
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    await expect(palette).toBeVisible();
    await palette.getByRole("menuitem", { name: /Paired machines/ }).click();
    await expect(paired).toBeVisible();
    await expect(palette).toBeHidden();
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
    await conversationRow(page, "cas-src on ").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(palette).toBeHidden();
  });

  await journey.stage("Open a conversation over a slow relay: one calm line, and the footer stays Connected", async () => {
    const footerState = hubStatus(page).getByTestId("machine-badge-state");
    await expect(hubStatus(page).getByTestId("pairing-dot")).toHaveClass(/\bconnected\b/);
    await page.evaluate(() => {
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
          requestAnimationFrame(() => {
            if (!line.offsetParent) return;
            const box = line.getBoundingClientRect();
            seen.centres.add(`${Math.round(box.x + box.width / 2)},${Math.round(box.y + box.height / 2)}`);
          });
        }
        const header = document.querySelector<HTMLElement>("#conversation-connection")?.dataset.label;
        const row = document.querySelector<HTMLElement>('.conversation-row[aria-current="true"] .conversation-preview');
        if (header) seen.status.add(`header:${header}`);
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
    const dot = opening.locator("i").first();
    expect(parseInt(await dot.evaluate((element) => element.style.animationDelay), 10), "motion waits after the open").toBeGreaterThanOrEqual(500);
    expect(await dot.evaluate((element) => element.getAnimations().map((animation) => (animation as CSSAnimation).animationName)), "the quiet pulse that follows").toEqual(["opening-dots"]);
    await expect(page.getByRole("button", { name: "Send to the lighthouse supervisor", exact: true })).toBeVisible();
    await expect(emptyCard(page).getByTitle("lighthouse", { exact: true })).toHaveText("lighthouse", { timeout: 10_000 });
    const seen = await page.evaluate(() => {
      const { footer, pane, looks, centres, status, composer, details } = (window as unknown as { __attachSeen: Record<string, Set<string | number>> }).__attachSeen;
      return { footer: [...footer], pane: [...pane], looks: [...looks], centres: [...centres], status: [...status], composer: [...composer], details: [...details] };
    });
    expect(seen.details, "Details while it opened").toEqual(["closed"]);
    expect(seen.looks, "loading looks while it opened").toEqual(["loading-line"]);
    expect(seen.centres, "where the opening line sat").toHaveLength(1);
    const slot = (await conversationPane(page).boundingBox())!;
    const [cx, cy] = String(seen.centres[0]).split(",").map(Number);
    expect(Math.abs(cx - (slot.x + slot.width / 2)), "line centred across the reading area").toBeLessThan(4);
    expect(Math.abs(cy - (slot.y + slot.height / 2)), "line centred down the reading area").toBeLessThan(4);
    const settled = await connection(page).evaluate((node) => ({ label: node.dataset.label, phase: node.dataset.phase }));
    expect(settled.phase, "the opened conversation is live").toBe("live");
    expect(seen.status.filter((text) => String(text).startsWith("header:")), "the header kept its live state while it opened").toEqual([`header:${settled.label}`]);
    expect(seen.status.filter((text) => String(text).startsWith("row-note:") && !/\bdraft\b/.test(String(text))), "the selected row never shows a connection note while it opened").toEqual([]);
    expect(seen.composer, "composer widths while it opened").toHaveLength(1);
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
    await page.addInitScript(() => {
      const seen = { footer: [] as string[], pane: [] as string[], connected: false };
      (window as unknown as { __retrySeen: typeof seen }).__retrySeen = seen;
      const sample = () => {
        const footer = String(Boolean(document.querySelector("#hub-footer-badges .pairing-dot.connected")));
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

test("HUB-J3 project cards and supervisor rows keep their places while two machines stay active (cas-ade2)", journeyPart, async ({ page, journey }) => {
  const atlas: Machine = { ...ATLAS, sessions: [
    { ...ATLAS.sessions[0]!, name: "amber-otter-5", supervisor: "amber-otter-5", project_dir: "/projects/widget" },
    { ...ATLAS.sessions[0]!, name: "zesty-heron-3", supervisor: "zesty-heron-3", project_dir: "/projects/cas-src" },
  ] };
  const studio: Machine = { ...STUDIO, sessions: [{ ...STUDIO.sessions[0]!, name: "bright-robin-2", supervisor: "bright-robin-2", project_dir: "/projects/cas-src" }] };
  const stamp = (tick: number) => {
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
