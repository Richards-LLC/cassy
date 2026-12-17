import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { test, expect, journeyPart } from "./journey";
import { SCOPES, type LaunchWorld, type Machine } from "./hub-double";
import { PELICAN } from "./world";
import type { Locator, Page } from "@playwright/test";

// A row is named "<project> on <machine>, …"; the row's own controls are not.
const casSrcRow = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^cas-src on / });
const newSession = (page: Page) => page.getByRole("button", { name: "New session", exact: true });
// The sheet's own state hooks: the machine line, the rail's three steps and the supervisor step's accounts.
const machineLine = (sheet: Locator) => sheet.getByTestId("launch-machine");
const railStep = (sheet: Locator, step: 1 | 2 | 3) => sheet.getByTestId("launch-rail").locator(`li[data-step="${step}"]`);
const accounts = (sheet: Locator) => sheet.locator("[data-launch-accounts]");
const footer = (sheet: Locator, name: "Cancel" | "Back" | "Next" | "Start") => sheet.getByRole("button", { name, exact: true });
const closeSheet = (sheet: Locator) => sheet.getByRole("button", { name: "Close new session", exact: true });
// A refusal and an unavailable machine have no border: only a fill unlike the sheet's makes them a card.
const fill = (node: Locator) => node.evaluate(el => getComputedStyle(el).backgroundColor);
const expectCard = async (sheet: Locator, card: Locator) => expect(await fill(card), "card fill differs from the sheet").not.toBe(await fill(sheet));

/** Atlas with one live supervisor on cas-src; ledger-api and old-notes are idle projects. */
const ATLAS: Machine = {
  id: "atlas",
  label: "Atlas · Linux",
  sessions: [{ name: PELICAN, supervisor: PELICAN, project_dir: "/home/dev/cas-src", workers: [], liveness: "live" }],
};

const target = (id: string) => ({ kind: "project", id });

function atlasLaunch(): LaunchWorld {
  return {
    projects: [
      { id: "p-old", name: "old-notes", path: "/home/dev/old-notes", last_touched_at: "2026-03-01T09:00:00Z", touch_count: 2, running_session: null, target: target("p-old") },
      { id: "p-cas", name: "cas-src", path: "/home/dev/cas-src", last_touched_at: "2026-09-27T18:00:00Z", touch_count: 90, running_session: PELICAN, target: target("p-cas") },
      { id: "p-ledger", name: "ledger-api", path: "/home/dev/ledger-api", last_touched_at: "2026-09-28T08:00:00Z", touch_count: 12, running_session: null, target: target("p-ledger") },
    ],
    browse_roots: [{ id: "root-code", name: "code", path: "/home/dev/code" }],
    browse: {
      "root-code:": { path: "", entries: [{ name: "clients", path: "clients", launchable: false, project_id: null, target: null }] },
      "root-code:clients": { path: "clients", entries: [{ name: "acme-portal", path: "clients/acme-portal", launchable: true, project_id: null, target: { kind: "browse", root_id: "root-code", path: "clients/acme-portal" } }] },
    },
    refuse: { "p-old": { status: 422, error: "not_logged_in", detail: "claude: not logged in for profile main (run `claude /login`)" } },
    // cas-9666: every Claude account on the machine, one logged out, one a long address.
    profiles: {
      claude: { installed: true, profiles: [
        { name: "main", logged_in: true, is_default: true },
        { name: "support@petrastella.io", logged_in: true, is_default: false },
        { name: "customer-success-escalations@petrastella-international.example", logged_in: true, is_default: false },
        { name: "old@petrastella.io", logged_in: false, is_default: false },
      ] },
      codex: { installed: true, profiles: [{ name: "main", logged_in: true, is_default: true }] },
      grok: { installed: true, profiles: [] },
    },
    defaultCli: "claude",
    names: ["bright-heron-21", "quiet-fox-5"],
    bootPolls: 2,
  };
}

test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

for (const [width, colorScheme, phone] of [[1280, "light", false], [390, "dark", true]] as const) {
  test.describe(`Field errors at ${width}`, () => {
    test.use({ viewport: { width, height: 844 }, colorScheme, isMobile: phone, hasTouch: phone });
    test(`HUB-J13 makes account confirmation and a missing project actionable at ${width}`, journeyPart, async ({ page, journey }) => {
      const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "session-launch", "factory-manage"] }, launch: { atlas: atlasLaunch() } });
      const headers = { "access-control-allow-origin": "*", "access-control-allow-headers": "authorization,dpop,content-type", "access-control-allow-methods": "GET,POST,OPTIONS" };
      const accounts = [{ key: "claude:work", provider: "claude", name: "work", display_name: "work", login_state: "logged_in", disabled: false, duplicate_of: null, is_default: false, recommendation: null, windows: [], usage_observed_at: null, capabilities: { remove: null, disable: null, enable: "Already enabled", rename: null, set_default: null } }];
      const mutations: unknown[] = [];
      await page.route(/^https:\/\/atlas\.test\/v1\/accounts$/, route => route.fulfill({ headers, json: { accounts } }));
      await page.route(/^https:\/\/atlas\.test\/v1\/accounts\/operations$/, route => {
        if (route.request().method() === "OPTIONS") return route.fulfill({ status: 204, headers });
        mutations.push(route.request().postDataJSON());
        return route.fulfill({ status: 400, headers, json: { error: "unexpected_operation" } });
      });
      await journey.open();
      const editor = page.getByRole("dialog", { name: "Accounts", exact: true }).getByTestId("accounts-editor");
      const confirmation = editor.getByRole("textbox");
      await journey.stage("Wrong capitalization gets an error in the account card", async () => {
        await page.getByRole("button", { name: "Accounts", exact: true }).click();
        const dialog = page.getByRole("dialog", { name: "Accounts", exact: true });
        await dialog.getByRole("button", { name: "More actions for work", exact: true }).click();
        await dialog.getByRole("menu", { name: "More actions for work", exact: true })
          .getByRole("menuitem", { name: "Remove", exact: true }).click();
        await confirmation.fill("Claude:work");
        if (phone) await editor.getByRole("button", { name: "Confirm", exact: true }).click();
        else await confirmation.press("Enter");
        await expect(confirmation).toHaveAttribute("aria-invalid", "true");
        await expect(confirmation).toBeFocused();
        const alert = editor.getByRole("alert");
        await expect(alert).toBeVisible();
        await expect(confirmation).toHaveAccessibleDescription((await alert.textContent())!);
        expect(mutations).toEqual([]);
      });
      await confirmation.fill(accounts[0]!.key);
      await expect(confirmation).toHaveAttribute("aria-invalid", "false");
      await page.getByRole("button", { name: "Close accounts" }).click();
      const sheet = page.getByRole("dialog", { name: "New session", exact: true });
      const projects = sheet.locator('[data-launch-list="known"]');
      await journey.stage("Next without a project stays on step 1 and says so beside the list", async () => {
        await newSession(page).click();
        // Nothing to start yet, so Start is off; Next is the press that can be wrong.
        await expect(footer(sheet, "Start")).toBeDisabled();
        await expect(projects.getByRole("radio").first()).toBeVisible();
        await footer(sheet, "Next").click();
        await expect(projects).toHaveAttribute("aria-invalid", "true");
        await expect(projects.getByRole("radio").first()).toBeFocused();
        const alert = sheet.locator(`[id="${await projects.getAttribute("aria-describedby")}"]`);
        await expect(alert).toHaveAttribute("role", "alert");
        await expect(alert).toBeVisible();
        await expect(railStep(sheet, 1)).toHaveAttribute("data-state", "current");
        await expect(railStep(sheet, 1)).toHaveAttribute("data-warn");
        expect(hub.launches).toEqual([]);
      });
      await projects.getByRole("radio").first().check();
      await expect(projects).toHaveAttribute("aria-invalid", "false");
      await expect(footer(sheet, "Start")).toBeEnabled();
    });
  });
}

// Independent goals have their own budget; each still enters through Commander.
test("HUB-J13 grant launch and keep the permission across a reload", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], launch: { atlas: atlasLaunch() } });
  const sheet = page.getByRole("dialog", { name: "New session" });

  await journey.stage("A paired controller enables launch from Commander", async () => {
    await journey.open();
    await expect(casSrcRow(page)).toBeVisible();
    // cas-865c: New session is named by its goal before the permission too; it
    // opens the sheet, whose machine line explains what is asked.
    const toggle = newSession(page);
    await expect(toggle).toBeVisible();
    await expect(toggle).toHaveAttribute("data-launch-grant", "true");
    await toggle.tap();
    await expect(sheet).toBeVisible();
    await expect(machineLine(sheet)).toHaveAttribute("data-state", "grant");
    await expect(sheet.getByRole("button", { name: "Allow starting sessions on Atlas · Linux" })).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Allow starting sessions on Atlas · Linux" })).toBeFocused();
    await sheet.getByRole("button", { name: "Allow starting sessions on Atlas · Linux" }).tap();
    // cas-e123: this single deliberate Allow grants the named machine.
    // A second consent would leave the project picker hidden.
    await expect(sheet.getByRole("button", { name: /^Allow starting sessions/ })).toHaveCount(0);
    await expect(machineLine(sheet)).toHaveAttribute("data-state", "ok");
    await expect(sheet.getByRole("radio", { name: /ledger-api/ })).toBeVisible();
    await expect(sheet.getByRole("searchbox", { name: "Filter projects" })).toBeFocused();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "no sideways scrolling").toBe(true);
    await footer(sheet, "Cancel").tap();
    await expect(sheet).toBeHidden();
  });

  await journey.stage("The granted scope stays available", async () => {
    await hub.seedPaired();
    await page.reload();
    await expect(page.getByRole("button", { name: "New session", exact: true })).toBeVisible();
    await expect(newSession(page)).not.toHaveAttribute("data-launch-grant", "true");
  });
});

test("HUB-J13 attach to an already running project", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "session-launch"] }, launch: { atlas: atlasLaunch() } });
  const sheet = page.getByRole("dialog", { name: "New session" });
  const back = page.getByRole("button", { name: "Conversations", exact: true });
  await journey.open();

  await journey.stage("A running project attaches instead of starting again", async () => {
    await page.getByRole("button", { name: "New session", exact: true }).tap();
    // One session per project: a running one is not a choice in the list, it is opened.
    const open = sheet.getByRole("button", { name: "Open cas-src", exact: true });
    await expect(open).toBeVisible();
    await expect(sheet.locator('input[name="launch-project"][value="p-cas"]')).toHaveCount(0);
    await open.tap();
    await expect(sheet).toBeHidden();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await back.tap();
    expect(hub.launches).toEqual([]);
  });
});

test("HUB-J13 recover from a refused launch by browsing a folder", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "session-launch"] }, launch: { atlas: atlasLaunch() } });
  const sheet = page.getByRole("dialog", { name: "New session" });
  await journey.open();

  await journey.stage("A launch refused by the machine stays on the step that caused it, with a button", async () => {
    await page.getByRole("button", { name: "New session", exact: true }).tap();
    await sheet.getByRole("radio", { name: /old-notes/ }).check();
    // The project's accounts are in before Start, so the launch names the default account.
    await expect(accounts(sheet)).toHaveAttribute("data-state", "list");
    await expect(railStep(sheet, 1)).toHaveAttribute("data-state", "current");
    await footer(sheet, "Start").tap();
    const note = sheet.locator('[data-launch-note="2"]');
    await expect(note).toBeVisible();
    await expectCard(sheet, note);
    await expect(railStep(sheet, 2)).toHaveAttribute("data-state", "current");
    await expect(railStep(sheet, 2)).toHaveAttribute("data-warn");
    await expect(machineLine(sheet)).toHaveAttribute("data-state", "ok");
    await expect(note.locator('[data-launch-action="sign-in"]')).toBeFocused();
    await expect(note.locator('[data-launch-action="use-account"]')).toHaveAttribute("data-account", "support@petrastella.io");
    await expect(sheet.locator('input[name="launch-account"][value="main"]')).toHaveCount(0);
    await expect(sheet.locator("code, pre")).toHaveCount(0);
    await expect(sheet).not.toContainText("claude /login");
    expect(hub.launches.at(-1)?.body).toEqual({ target: target("p-old"), supervisor_cli: "claude", profile: "main" });
    await footer(sheet, "Back").tap();
    await expect(sheet.getByRole("radio", { name: /old-notes/ })).toBeChecked();
  });

  await journey.stage("Browse a launch folder and start a repository in it", async () => {
    await sheet.getByRole("button", { name: "Browse folders", exact: true }).tap();
    await expect(footer(sheet, "Start")).toBeEnabled();
    await sheet.getByRole("button", { name: /clients/ }).tap();
    await expect(sheet.getByRole("navigation", { name: "Folder", exact: true })).toContainText("clients");
    await sheet.getByRole("radio", { name: /acme-portal/ }).check();
    await expect(accounts(sheet)).toHaveAttribute("data-state", "list");
    await footer(sheet, "Start").tap();
    await expect(sheet).toBeHidden({ timeout: 15_000 });
    await expect(page.getByRole("button", { name: "Send to the acme-portal supervisor", exact: true })).toBeVisible();
    // The account the machine just refused stays out for the next project too; the recommended one goes instead.
    expect(hub.launches.at(-1)?.body).toEqual({ target: { kind: "browse", root_id: "root-code", path: "clients/acme-portal" }, supervisor_cli: "claude", profile: "support@petrastella.io" });
    // cas-64fb9: the landed launch told the machine how long the dialog took, click to accepted and click to close.
    await expect.poll(() => hub.launchTimings.length).toBe(1);
    const { machine, body } = hub.launchTimings[0]!;
    expect([machine, body.session, Object.keys(body).sort()]).toEqual(["atlas", "bright-heron-21", ["click_to_accepted_ms", "click_to_close_ms", "session"]]);
    expect(Number.isInteger(body.click_to_accepted_ms) && Number(body.click_to_accepted_ms) <= Number(body.click_to_close_ms)).toBe(true);
  });
});

test("HUB-J13 a read-only pairing is offered Pair again on a phone", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], scopes: { atlas: ["machine-read", "session-read"] }, launch: { atlas: atlasLaunch() } });
  const sheet = page.getByRole("dialog", { name: "New session" });

  await journey.stage("A read-only pairing cannot allow launch from here: the machine line offers Pair again, with no command", async () => {
    // cas-cee5 (journey F31) kept the grant command on whole tokens at 390px.
    // The sheet no longer shows a command at all: a pairing without control
    // gets one button, which opens Pair a machine for this machine.
    await journey.open();
    await expect(newSession(page)).toHaveAttribute("data-launch-grant", "true");
    await newSession(page).tap();
    await expect(machineLine(sheet)).toHaveAttribute("data-state", "invite");
    await expectCard(sheet, machineLine(sheet));
    await expect(sheet.getByRole("button", { name: /^Allow starting sessions/ })).toHaveCount(0);
    await expect(sheet.locator("code, pre")).toHaveCount(0);
    // Nothing can be chosen or started until the machine allows it.
    await expect(footer(sheet, "Start")).toBeDisabled();
    await expect(footer(sheet, "Next")).toBeDisabled();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "no sideways scrolling").toBe(true);
    const pairAgain = machineLine(sheet).locator('[data-launch-action="pair-again"]');
    await expect(pairAgain).toBeFocused();
    await pairAgain.tap();
    await expect(page.locator("#pair-dialog")).toBeVisible();
    expect(hub.scopesFor("atlas")).not.toContain("session-launch");
    expect(hub.launches).toEqual([]);
  });
});

test("HUB-J13 allow launch with a long machine name on a phone", journeyPart, async ({ page, journey }) => {
  const machine: Machine = { ...structuredClone(ATLAS), label: "soundwave — a very long personal workstation name with several extra words and anunbrokentailthatneedstowrap", sessions: [...ATLAS.sessions, { name: "bright-heron-21", supervisor: "bright-heron-21", project_dir: "/home/dev/ledger-api", workers: [], liveness: "live" }] };
  const launch = atlasLaunch();
  launch.projects.find((project) => project.id === "p-ledger")!.running_session = "bright-heron-21";
  const hub = await journey.hub({ machines: [machine], paired: ["atlas"], launch: { atlas: launch } });
  const sheet = page.getByRole("dialog", { name: "New session" });

  await journey.stage("A long machine name fits the phone consent", async () => {
    await journey.open();
    await expect(newSession(page)).toHaveAttribute("data-launch-grant", "true");
    await newSession(page).tap();
    const allow = sheet.getByRole("button", { name: `Allow starting sessions on ${machine.label}` });
    await expect(allow).toBeVisible();
    await expect(footer(sheet, "Cancel")).toBeVisible();
    expect(await allow.evaluate((button) => button.getBoundingClientRect().right <= innerWidth), "the long button fits the viewport").toBe(true);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "no sideways scroll").toBe(true);
    // cas-84a2: on a loaded queue runner the tap's touch dispatch never came
    // back while the sheet was still settling after the reload. Tap only once
    // every finite time-based animation on the page has finished (the sheet's
    // own state, not a wall-clock wait; a scroll-driven one never finishes,
    // cas-6c0d), and give the tap its own deadline so a stall names the tap
    // instead of eating the whole test timeout.
    await page.evaluate(() => Promise.all(document.getAnimations()
      .filter((animation) => animation.timeline === document.timeline && animation.effect?.getComputedTiming().iterations !== Infinity)
      .map((animation) => animation.finished.catch(() => undefined))));
    await allow.tap({ timeout: 15_000 });
    // The machine already runs ledger-api: consent must reveal its live
    // supervisor, rather than an idle-project radio.
    await expect(sheet.getByRole("button", { name: "Open ledger-api", exact: true })).toBeVisible();
    await expect(sheet.locator('input[name="launch-project"][value="p-ledger"]')).toHaveCount(0);
    await expect(sheet.getByRole("searchbox", { name: "Filter projects" })).toBeFocused();
    await expect(sheet.getByRole("button", { name: /^Allow starting sessions/ })).toHaveCount(0);
    await footer(sheet, "Cancel").tap();
  });
});

// cas-e123: the consent is the only permission decision, across input and
// display modes. Keep cancellation and read-only invitations explicit.
const consentCells = [
  { id: "M01", width: 1280, dark: false },
  { id: "M02", width: 390, dark: false, long: true },
  { id: "M03", width: 1280, dark: true, cancel: true },
  { id: "M04", width: 390, dark: true, cancel: true },
  { id: "M05", width: 390, dark: false, forced: true },
  { id: "M06", width: 1280, dark: false, contrast: true },
  { id: "M07", width: 390, dark: false, motion: true },
  { id: "M08", width: 1280, dark: false, readonly: true },
];
for (const cell of consentCells) {
  test(`HUB-J13 one launch consent ${cell.id} (cas-e123)`, journeyPart, async ({ page, journey }) => {
    await page.setViewportSize({ width: cell.width, height: 844 });
    await page.emulateMedia({ colorScheme: cell.dark ? "dark" : "light", forcedColors: cell.forced ? "active" : "none", contrast: cell.contrast ? "more" : "no-preference", reducedMotion: cell.motion ? "reduce" : "no-preference" });
    const machine = { ...ATLAS, label: cell.long ? "soundwave — a very long personal workstation name with several extra words and anunbrokentailthatneedstowrap" : ATLAS.label };
    const scopes = cell.readonly ? ["machine-read", "session-read", "pane-read"] : [...SCOPES];
    const hub = await journey.hub({ machines: [machine], paired: ["atlas"], scopes: { atlas: scopes }, launch: { atlas: atlasLaunch() } });
    const sheet = page.getByRole("dialog", { name: "New session" });
    await journey.open();
    await journey.stage(`${cell.id} the machine permission is readable before consent`, async () => {
      await page.getByRole("button", { name: "New session", exact: true }).click();
      await expect(sheet).toBeVisible();
      // The machine line names the machine and what it asks: the consent, or pairing again for a read-only pairing.
      await expect(machineLine(sheet)).toHaveAttribute("data-state", cell.readonly ? "invite" : "grant");
      await expect(machineLine(sheet)).toContainText(machine.label);
      expect(hub.scopesFor("atlas")).not.toContain("session-launch");
      const allow = sheet.getByRole("button", { name: `Allow starting sessions on ${machine.label}` });
      if (cell.readonly) {
        await expect(allow).toHaveCount(0);
        // No command to run on the machine: one button opens Pair a machine.
        await expect(sheet.locator("code, pre")).toHaveCount(0);
        await expect(machineLine(sheet).locator('[data-launch-action="pair-again"]')).toBeFocused();
      } else {
        await expect(allow).toBeFocused();
        expect(await allow.evaluate((el) => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
      }
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      if (process.env.DELIVERY_QA && cell.id === "M01") {
        mkdirSync(process.env.DELIVERY_QA, { recursive: true });
        writeFileSync(join(process.env.DELIVERY_QA, "consent.html"), `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>${readFileSync("dist/app.css", "utf8")}</style></head><body>${await sheet.evaluate(node => node.outerHTML)}</body></html>`);
      }
    });
    await journey.stage(`${cell.id} cancel keeps permission, or one Allow opens projects`, async () => {
      if (cell.readonly) {
        await footer(sheet, "Cancel").click();
        await expect(sheet).toBeHidden();
        expect(hub.scopesFor("atlas")).not.toContain("session-launch");
        return;
      }
      if (cell.cancel) {
        if (cell.width === 390) await page.keyboard.press("Escape");
        else await closeSheet(sheet).click();
        await expect(sheet).toBeHidden();
        expect(hub.scopesFor("atlas")).not.toContain("session-launch");
        await page.getByRole("button", { name: "New session", exact: true }).click();
      }
      const allow = sheet.getByRole("button", { name: `Allow starting sessions on ${machine.label}` });
      await expect(allow).toBeFocused();
      await page.keyboard.press("Enter");
      const search = sheet.getByRole("searchbox", { name: "Filter projects" });
      await expect(search).toBeFocused();
      await expect(sheet.getByRole("radio", { name: /ledger-api/ })).toBeVisible();
      await expect(sheet.getByRole("button", { name: /^Allow starting sessions/ })).toHaveCount(0);
      await expect(machineLine(sheet)).toHaveAttribute("data-state", "ok");
      // Allowing starts nothing and chooses nothing: Start waits for a project.
      await expect(footer(sheet, "Start")).toBeDisabled();
      await expect(search).toHaveAccessibleName(/\S/);
      expect(hub.scopesFor("atlas")).toContain("session-launch");
      expect(hub.launches).toEqual([]);
      if (process.env.DELIVERY_QA && cell.id === "M01") writeFileSync(join(process.env.DELIVERY_QA, "projects.html"), `<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>${readFileSync("dist/app.css", "utf8")}</style></head><body>${await sheet.evaluate(node => node.outerHTML)}</body></html>`);
    });
  });
}

// The usage check lives in Accounts; New session shows each account's reading
// and never switches the account because of a check. Provider data is a fixture.
test("HUB-J13 check native account usage before starting without switching", journeyPart, async ({ page, journey }) => {
  const launch = atlasLaunch();
  const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "session-launch", "factory-manage"] }, launch: { atlas: launch } });
  const headers = { "access-control-allow-origin": "*", "access-control-allow-headers": "authorization,dpop,content-type", "access-control-allow-methods": "GET,OPTIONS" };
  const calls: string[] = [];
  await page.route(/^https:\/\/atlas\.test\/v1\/accounts$/, route => route.fulfill({ headers, json: { accounts: ["claude", "codex"].map(provider => ({ key: `${provider}:main`, provider, name: "main", display_name: `${provider} main`, login_state: "logged_in", disabled: false, duplicate_of: null, is_default: true, recommendation: null, windows: [], usage_observed_at: null, capabilities: { remove: "Protected", disable: null, enable: "Already enabled", rename: "Protected", set_default: null } })) } }));
  await page.route(/^https:\/\/atlas\.test\/v1\/accounts\/usage\?/, async route => {
    if (route.request().method() === "OPTIONS") return route.fulfill({ status: 204, headers });
    expect(route.request().method()).toBe("GET");
    const account = new URL(route.request().url()).searchParams.get("account")!; calls.push(account);
    return route.fulfill({ headers, json: { checked_at: "2026-11-03T17:00:00Z", observed_at: "2026-11-03T16:00:00Z", source: "native snapshot", windows: [{ name: "5h", used_percent: 23, resets_at: "2050-11-03T20:00:00Z" }, { name: "weekly", used_percent: 44, resets_at: "2050-11-08T16:57:00Z" }], reason: "Snapshot is stale. Open a session on this account to refresh." } });
  });
  await journey.open();
  for (const width of [1280, 390]) for (const colorScheme of ["light", "dark"] as const) {
    await page.setViewportSize({ width, height: 900 }); await page.emulateMedia({ colorScheme });
    await journey.stage(`Native usage in Accounts at ${width} ${colorScheme}`, async () => {
      await page.getByRole("button", { name: "Accounts", exact: true }).click();
      const dialog = page.getByRole("dialog", { name: "Accounts", exact: true });
      for (const provider of ["claude", "codex"]) {
        const trigger = dialog.getByRole("button", { name: `More actions for ${provider} main`, exact: true });
        const menu = dialog.getByRole("menu", { name: `More actions for ${provider} main`, exact: true });
        const first = menu.getByRole("menuitem", { name: width === 390 ? "Refresh usage" : "Set default", exact: true });
        await trigger.press("ArrowDown");
        await expect(first).toBeFocused();
        await page.keyboard.press("End");
        await expect(menu.getByRole("menuitem", { name: "Disable", exact: true })).toBeFocused();
        await page.keyboard.press("Home");
        await expect(first).toBeFocused();
        await page.keyboard.press("Escape");
        await expect(trigger).toBeFocused();
        await expect(menu).toBeHidden();
        // A phone row keeps its width for the name: the check sits in the ⋯ menu there.
        if (width === 390) {
          await trigger.press("Enter");
          await first.press("Enter");
        } else await dialog.getByRole("button", { name: `Check usage for ${provider}:main`, exact: true }).click();
        // The check's windows land on the row's meters as "% left"; its reason reaches the status.
        const row = dialog.locator(`[data-account-key="${provider}:main"]`);
        await expect(row.locator('[data-testid="account-meter"][data-window="5h"]')).toHaveAttribute("data-left", "77");
        await expect(row.locator('[data-testid="account-meter"][data-window="week"]')).toHaveAttribute("data-left", "56");
        await expect(dialog.locator(`[data-usage-account="${provider}:main"] [data-testid="account-usage-status"]`)).toContainText("Snapshot is stale");
      }
      expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    });
    await page.getByRole("button", { name: "Close accounts" }).click();
    await journey.stage(`New session keeps its default account at ${width} ${colorScheme}`, async () => {
      await page.getByRole("button", { name: "New session", exact: true }).click();
      const dialog = page.getByRole("dialog", { name: "New session", exact: true });
      await dialog.getByRole("radio", { name: /ledger-api/ }).check();
      await footer(dialog, "Next").click();
      await expect(railStep(dialog, 2)).toHaveAttribute("data-state", "current");
      await expect(accounts(dialog)).toHaveAttribute("data-state", "list");
      // The check in Accounts did not move the choice, and the sheet has no check of its own.
      await expect(dialog.locator('input[name="launch-account"][value="main"]')).toBeChecked();
      await expect(dialog.locator('input[name="launch-account"][value="old@petrastella.io"]')).toHaveCount(0);
      await expect(dialog.locator('[data-account="old@petrastella.io"] [data-launch-action="sign-in"]')).toBeVisible();
      await expect(dialog.getByRole("button", { name: /^Check usage for / })).toHaveCount(0);
      expect(hub.launches).toEqual([]);
      expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    });
    await closeSheet(page.getByRole("dialog", { name: "New session", exact: true })).click();
  }
  expect(calls).toContain("claude:main"); expect(calls).toContain("codex:main");
});

// Home-gateway routing: New session shows the route with the supervisor, carries
// a supported supervisor without a local sign-in, and pins the route on the launch;
// Accounts keeps hub accounts apart from native profiles, read-only.
test("HUB-J13 choose the home gateway for the session and read the hub's accounts", journeyPart, async ({ page, journey }) => {
  const launch = atlasLaunch();
  // The incident: the project's gateway is on and ready, and every Claude account reads signed out.
  launch.profiles!.claude!.profiles = launch.profiles!.claude!.profiles.map(profile => ({ ...profile, logged_in: false }));
  const hub = await journey.hub({ machines: [structuredClone(ATLAS)], paired: ["atlas"], scopes: { atlas: [...SCOPES, "session-launch"] }, launch: { atlas: launch } });
  const headers = { "access-control-allow-origin": "*", "access-control-allow-headers": "authorization,dpop,content-type", "access-control-allow-methods": "GET,OPTIONS" };
  const gateway = { available: true, preselected: "gateway", clients: ["claude", "codex"], supervisor_clients: ["claude", "codex"] };
  await page.route(/^https:\/\/atlas\.test\/v1\/launch\/profiles(?:\?.*)?$/, route => {
    if (route.request().method() === "OPTIONS") return route.fulfill({ status: 204, headers });
    const target = new URL(route.request().url()).searchParams.get("target");
    return route.fulfill({ headers, json: { ...launch.profiles, ...(target ? { gateway } : {}) } });
  });
  await page.route(/^https:\/\/atlas\.test\/v1\/accounts$/, route => route.fulfill({ headers, json: { accounts: [{ key: "claude:main", provider: "claude", name: "main", display_name: "daniel@example.test", login_state: "logged_in", disabled: false, duplicate_of: null, is_default: true, recommendation: null, windows: [], usage_observed_at: null, capabilities: { remove: "Protected", disable: null, enable: "Already enabled", rename: "Protected", set_default: null } }] } }));
  await page.route(/^https:\/\/atlas\.test\/v1\/accounts\/gateway$/, route => route.fulfill({ headers, json: { status: "ready", host: "loopback", inventory: "ok", team_accounts: 0, accounts: [
    { provider: "claude", label: "hel***@example.test", state: "active", recent_requests: 75, recent_failed: 0, recent_minutes: 200 },
    { provider: "codex", label: "sup***@example.test", state: "active", recent_requests: 41, recent_failed: 1, recent_minutes: 200 },
    { provider: "codex", label: "pip***@example.test", state: "disabled", recent_requests: 0, recent_failed: 0, recent_minutes: 200 },
  ] } }));
  await journey.open();
  const sheet = page.getByRole("dialog", { name: "New session", exact: true });
  for (const width of [1280, 390]) for (const colorScheme of ["light", "dark"] as const) {
    await page.setViewportSize({ width, height: width === 390 ? 844 : 800 }); await page.emulateMedia({ colorScheme });
    await journey.stage(`Supervisor route in New session at ${width} ${colorScheme}`, async () => {
      await newSession(page).click();
      const route = sheet.getByTestId("launch-route");
      await expect(route).toBeHidden();
      await sheet.getByRole("radio", { name: /ledger-api/ }).click();
      await footer(sheet, "Next").click();
      await expect(railStep(sheet, 2)).toHaveAttribute("data-state", "current");
      // No workers: the supervisor's route is shown, and a carried supervisor needs no sign-in.
      await expect(route).toBeVisible();
      await expect(route.locator('input[name="launch-route"][value="gateway"]')).toBeChecked();
      await expect(route).toContainText("The Claude supervisor goes through it");
      await expect(sheet.locator('input[name="launch-account"][value="old@petrastella.io"]')).toBeAttached();
      await expect(sheet.locator('[data-launch-action="sign-in"]')).toHaveCount(0);
      // Direct still needs a signed-in account.
      await route.locator("label").filter({ has: page.locator('input[value="direct"]') }).click();
      await expect(sheet.locator('[data-account="old@petrastella.io"] [data-launch-action="sign-in"]')).toBeVisible();
      await expect(sheet.locator('input[name="launch-account"]')).toHaveCount(0);
      await route.scrollIntoViewIfNeeded();
      expect(await sheet.evaluate(el => el.scrollWidth <= el.clientWidth), "no sideways scrolling").toBe(true);
    });
    await closeSheet(sheet).click();
    await journey.stage(`Hub accounts apart from native profiles at ${width} ${colorScheme}`, async () => {
      await page.getByRole("button", { name: "Accounts", exact: true }).click();
      const dialog = page.getByRole("dialog", { name: "Accounts", exact: true });
      const section = dialog.getByTestId("accounts-gateway");
      await section.scrollIntoViewIfNeeded();
      await expect(section.getByRole("listitem")).toHaveCount(3);
      await expect(section.getByRole("button")).toHaveCount(0);
      await expect(section.getByRole("radio")).toHaveCount(0);
      expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth), "no sideways scrolling").toBe(true);
    });
    await page.getByRole("button", { name: "Close accounts" }).click();
  }
  await journey.stage("Start on the project step sends the supervisor through the gateway with no workers", async () => {
    await newSession(page).click();
    await sheet.getByRole("radio", { name: /ledger-api/ }).click();
    await footer(sheet, "Start").click();
    await expect.poll(() => hub.launches.length).toBe(1);
    expect(hub.launches[0].body).toMatchObject({ target: target("p-ledger"), supervisor_cli: "claude", routing: "gateway" });
    expect(hub.launches[0].body).not.toHaveProperty("workers");
  });
});
