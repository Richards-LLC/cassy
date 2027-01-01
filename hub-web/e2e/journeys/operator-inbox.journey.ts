import type { Locator, Page } from "@playwright/test";
import { createHash } from "node:crypto";
import { test, expect, journeyPart, type Journey } from "./journey";
import { journeyDay, journeyNow } from "./clock";
import { HubDouble } from "./hub-double";
import { journalRows } from "./commander-journal-storage";
import { openConversation, showConversationList } from "./responsive-goals";
import { OPERATOR_CLOUD, operatorCloudDouble, routeOperatorCloud } from "./operator-cloud-route";

const SESSION = "cas-src-amber-fox-29";
const HUB = "hub-soundwave";
const PROJECT = "github.com/richards-llc/cassy";
const sessionId = `s_${createHash("sha256").update(SESSION).digest("base64url")}`;

const machineRow = (inbox: Locator, label = "soundwave") => inbox.getByRole("list", { name: "Monitored machines" }).getByRole("listitem").filter({ has: inbox.page().getByText(label, { exact: true }) });
const component = (row: Locator, name: string) => row.locator(`[data-component="${name}"]`);
async function expectComponentState(row: Locator, name: string, state: string) {
  await expect(component(row, name)).toHaveAttribute("data-state", state);
  await expect(component(row, name)).toBeVisible();
}
const alertHistory = (inbox: Locator) => inbox.getByRole("list", { name: "Machine alert history" });
const recoveredNotice = (notices: Locator) => notices.locator("[data-presence-event][data-ref-event]");
const outageNotice = (notices: Locator) => notices.locator("[data-presence-event]:not([data-ref-event])");
const alertCheckWarning = (inbox: Locator) => inbox.getByRole("region", { name: "Machine alerts" }).getByRole("status").and(inbox.getByTestId("operator-inbox-warning"));
const commandState = (inbox: Locator) => inbox.getByTestId("operator-inbox-command-state");
const readOnlyLine = (inbox: Locator) => inbox.getByTestId("operator-inbox-composer").getByRole("paragraph").first();
const nextReplay = (page: Page) => page.clock.fastForward(5_000);

async function expectMachineState(row: Locator, state: { monitoring: string; presence?: string }, options?: { timeout?: number }) {
  await expect(row).toHaveAttribute("data-monitoring", state.monitoring, options);
  if (state.presence) await expect(row).toHaveAttribute("data-presence", state.presence, options);
  await expect(row).toBeVisible();
}
async function expectRequestStatus(inbox: Locator, status: string, options?: { timeout?: number }) {
  const composer = inbox.getByTestId("operator-inbox-composer");
  await expect(composer).toHaveAttribute("data-request-status", status, options);
  await expect(composer.getByRole("status")).toBeVisible();
}

async function machineAlerts(page: Page) {
  const cloud = operatorCloudDouble();
  const commandKey = (await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  const soundwave = await cloud.enrollMachine(HUB, [PROJECT], new Uint8Array(await crypto.subtle.exportKey("raw", commandKey.publicKey)), "soundwave");
  cloud.presence.set(soundwave.id, { monitoring: "disabled", monitoring_generation: "0" });
  await routeOperatorCloud(page.context(), cloud);
  await page.setViewportSize({ width: 390, height: 844 });
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });
  const row = machineRow(inbox);
  const notices = alertHistory(inbox);
  const refresh = async () => inbox.getByRole("button", { name: "Refresh machine status" }).click();
  const report = () => ({
    monitoring: "enabled", monitoring_generation: "1", presence: "observed", last_report_at: new Date(journeyNow()).toISOString(),
    lease_expires_at: new Date(journeyNow() + 180_000).toISOString(), deadline_at: new Date(journeyNow() + 240_000).toISOString(),
    components: [
      { component: "hub", state: "up", observed_at: new Date(journeyNow()).toISOString() },
      { component: "serve", state: "degraded", observed_at: new Date(journeyNow()).toISOString() },
      { component: "factory", state: "unknown", observed_at: new Date(journeyNow()).toISOString() },
    ],
  });
  return { cloud, soundwave, inbox, row, notices, refresh, report };
}

async function enrollAlertPhone(page: Page, journey: Journey, cloud: Awaited<ReturnType<typeof machineAlerts>>["cloud"]) {
  await journey.open();
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });
  await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
  await inbox.getByLabel("Name this browser").fill("Presence phone");
  await inbox.getByRole("button", { name: "Sign in" }).click();
  const code = (await inbox.getByLabel("Sign-in code").textContent())!.trim();
  await cloud.approve(code, { capabilities: ["feed:read", "account:manage"] });
  await expectMachineState(machineRow(inbox), { monitoring: "enabled", presence: "observed" }, { timeout: 15_000 });
}

test("HUB-J19 enable and disable machine alerts without a hub", journeyPart, async ({ page, journey, browser }) => {
  const { cloud, soundwave, inbox, row, notices, refresh, report } = await machineAlerts(page);
  const peer = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  try {
    const desk = await peer.newPage();
    await desk.clock.install({ time: journeyNow() });
    await routeOperatorCloud(peer, cloud);
    const deskInbox = desk.getByRole("dialog", { name: "Operator inbox" });
    await journey.stage("Enable alerts and confirm the first machine report", async () => {
      await journey.open();
      await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
      await inbox.getByLabel("Name this browser").fill("Presence phone");
      await inbox.getByRole("button", { name: "Sign in" }).click();
      const code = (await inbox.getByLabel("Sign-in code").textContent())!.trim();
      await cloud.approve(code, { capabilities: ["feed:read", "account:manage"] });
      await expectMachineState(row, { monitoring: "disabled" }, { timeout: 15_000 });
      expect(cloud.presence.get(soundwave.id)?.monitoring).toBe("disabled");
      const settings = row.getByLabel("Monitoring settings for soundwave", { exact: true });
      await expect(settings).toBeVisible();
      await expect(settings).toHaveAccessibleName(/\S/);
      const chevron = settings.getByTestId("machine-presence-chevron");
      await expect(chevron).toBeVisible();
      const closedMarker = await chevron.evaluate((node) => getComputedStyle(node).transform);
      await settings.focus();
      await settings.press("Enter");
      await expect(row.getByRole("group").getByRole("paragraph").first()).toContainText("90");
      expect(await chevron.evaluate((node) => getComputedStyle(node).transform)).not.toBe(closedMarker);
      await expect(row.getByRole("code")).toHaveText("cas hub restart");
      const enable = row.getByRole("button", { name: "Enable alerts for soundwave", exact: true });
      await expect(enable).toContainText(/\S/);
      await page.emulateMedia({ forcedColors: "active" });
      expect(await page.evaluate(() => matchMedia("(forced-colors: active)").matches)).toBe(true);
      for (const button of [enable, inbox.getByRole("button", { name: "Refresh machine status" }), inbox.getByRole("button", { name: "Sign out of the inbox", exact: true })]) {
        const edges = await button.evaluate((node) => {
          const style = getComputedStyle(node);
          return ["Top", "Right", "Bottom", "Left"].map((side) => ({
            width: parseFloat(style.getPropertyValue(`border-${side.toLowerCase()}-width`)),
            style: style.getPropertyValue(`border-${side.toLowerCase()}-style`),
            color: style.getPropertyValue(`border-${side.toLowerCase()}-color`),
          }));
        });
        for (const edge of edges) {
          expect(edge.width).toBeGreaterThan(0);
          expect(edge.style).toBe("solid");
          expect(edge.color).not.toBe("rgba(0, 0, 0, 0)");
        }
      }
      if (process.env.QA_ARTIFACTS) {
        await enable.scrollIntoViewIfNeeded();
        await page.screenshot({ path: `${process.env.QA_ARTIFACTS}/presence-enable-forced-colors.png` });
      }
      await page.emulateMedia({ forcedColors: null });
      await enable.focus();
      await enable.press("Enter");
      await expectMachineState(row, { monitoring: "enabled", presence: "pending_first_report" });
      expect(cloud.presence.get(soundwave.id)?.monitoring_generation).toBe("1");
      cloud.presence.set(soundwave.id, report());
      await refresh();
      await expectMachineState(row, { monitoring: "enabled", presence: "observed" });
      await expectComponentState(row, "serve", "degraded");
      await expectComponentState(row, "factory", "unknown");
      const reported = row.getByRole("paragraph").getByRole("time");
      await expect(reported).toBeVisible(); await expect(reported).toHaveAttribute("datetime", /\S/);
      await expect(reported).toHaveText(/^(?:now|\d+[smhd] ago)$/);
      await expect(inbox.getByTestId("operator-inbox-bubble")).toHaveCount(0);
    });
    await journey.stage("Keep a signed recovered notice while changing monitoring", async () => {
      const outage = await cloud.appendObserverNotice(soundwave, "machine_unobserved");
      await cloud.appendObserverNotice(soundwave, "machine_recovered", { refEventId: outage.eventId });
      await refresh();
      await nextReplay(page);
      await expect(recoveredNotice(notices)).toBeVisible();
      await desk.goto(page.url());
      await desk.getByRole("button", { name: "Operator inbox", exact: true }).click();
      await deskInbox.getByLabel("Name this browser").fill("Presence desk");
      await deskInbox.getByRole("button", { name: "Sign in" }).click();
      const code = (await deskInbox.getByLabel("Sign-in code").textContent())!.trim();
      await cloud.approve(code);
      await expectMachineState(machineRow(deskInbox), { monitoring: "enabled", presence: "observed" }, { timeout: 15_000 });
      await expect(deskInbox.getByRole("button", { name: /Enable alerts|Disable alerts/ })).toHaveCount(0);
    });
    await journey.stage("The phone disables alerts while the hub is unreachable", async () => {
      await page.emulateMedia({ forcedColors: null, contrast: null, reducedMotion: null });
      const settings = row.getByLabel("Monitoring settings for soundwave", { exact: true });
      if (!(await row.getByRole("group").evaluate((node) => (node as HTMLDetailsElement).open))) {
        await settings.focus();
        await settings.press("Enter");
      }
      const disable = row.getByRole("button", { name: "Disable alerts for soundwave", exact: true });
      await expect(disable).toContainText(/\S/);
      await disable.focus();
      await disable.press("Enter");
      await expectMachineState(row, { monitoring: "disabled" });
      expect(cloud.presence.get(soundwave.id)?.monitoring_generation).toBe("2");
      await deskInbox.getByRole("button", { name: "Refresh machine status" }).click();
      await expectMachineState(machineRow(deskInbox), { monitoring: "disabled" });
      await expect(recoveredNotice(notices)).toHaveCount(1);
      await expect(row.getByRole("button", { name: /^(?:Enable|Disable) alerts for / })).toHaveCount(1);
      if (process.env.QA_ARTIFACTS) await page.screenshot({ path: `${process.env.QA_ARTIFACTS}/keyboard-disable.png` });
    });
  } finally {
    await peer.close();
  }
});

test("HUB-J19 machine alerts reach a separate device with no hub online (cas-e3dd)", journeyPart, async ({ page, journey, browser }) => {
  const { cloud, soundwave, inbox, row, notices, refresh, report } = await machineAlerts(page);
  cloud.presence.set(soundwave.id, report());
  const peer = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  try {
    const desk = await peer.newPage();
    await desk.clock.install({ time: journeyNow() });
    await routeOperatorCloud(peer, cloud);
    const deskInbox = desk.getByRole("dialog", { name: "Operator inbox" });
    let outageId = "";
    await journey.stage("Sign in on a phone with machine monitoring already enabled", async () => {
      await enrollAlertPhone(page, journey, cloud);
    });
    await journey.stage("A separate profile sees the status and signed outage without pairing", async () => {
      await desk.goto(page.url());
      await desk.getByRole("button", { name: "Operator inbox", exact: true }).click();
      await deskInbox.getByLabel("Name this browser").fill("Presence desk");
      await deskInbox.getByRole("button", { name: "Sign in" }).click();
      const code = (await deskInbox.getByLabel("Sign-in code").textContent())!.trim();
      await cloud.approve(code);
      await expectMachineState(machineRow(deskInbox), { monitoring: "enabled", presence: "observed" }, { timeout: 15_000 });
      await expect(deskInbox.getByRole("button", { name: /Enable alerts|Disable alerts/ })).toHaveCount(0);
      const outage = await cloud.appendObserverNotice(soundwave, "machine_unobserved");
      outageId = outage.eventId;
      cloud.presence.set(soundwave.id, { ...report(), presence: "unobserved", open_outage: { outage_epoch: "1", opened_at: new Date(journeyNow()).toISOString(), unobserved_event_id: outageId } });
      await refresh();
      await nextReplay(page);
      await expect(outageNotice(notices)).toBeVisible({ timeout: 15_000 });
      await expect(inbox.getByRole("heading", { name: "Alert history", exact: true })).toBeVisible();
      expect(await inbox.getByRole("region", { name: "Alert history" }).evaluate((node) => parseFloat(getComputedStyle(node).borderTopWidth))).toBeGreaterThan(0);
      await nextReplay(desk);
      await expect(outageNotice(alertHistory(deskInbox))).toBeVisible({ timeout: 15_000 });
      const phone = [...cloud.devices.values()].find((device) => device.label === "Presence phone")!;
      const desktop = [...cloud.devices.values()].find((device) => device.label === "Presence desk")!;
      await expect.poll(() => cloud.acks.get(phone.id)?.size ?? 0).toBe(1);
      await expect.poll(() => cloud.acks.get(desktop.id)?.size ?? 0).toBe(1);
      await expect(inbox.getByTestId("operator-inbox-bubble")).toHaveCount(0);
    });
    await journey.stage("Reload preserves the outage, recovery, and observer state", async () => {
      await page.reload();
      await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
      await expect(outageNotice(notices)).toHaveAttribute("data-presence-event", outageId);
      await expect(outageNotice(notices)).toBeVisible();
      await expect(inbox.getByRole("button", { name: "Sign in", exact: true })).toHaveCount(0);
      const recovery = await cloud.appendObserverNotice(soundwave, "machine_recovered", { refEventId: outageId });
      cloud.presence.set(soundwave.id, report());
      await refresh();
      await nextReplay(page);
      await expect(recoveredNotice(notices)).toBeVisible({ timeout: 15_000 });
      await expect(recoveredNotice(notices)).toHaveAttribute("data-presence-event", recovery.eventId); await expect(recoveredNotice(notices)).toHaveAttribute("data-ref-event", outageId);
      await expect(outageNotice(notices)).toHaveCount(1);
      await nextReplay(desk);
      await expect(recoveredNotice(alertHistory(deskInbox))).toBeVisible({ timeout: 15_000 });
      const phone = [...cloud.devices.values()].find((device) => device.label === "Presence phone")!;
      await expect.poll(() => cloud.acks.get(phone.id)?.size ?? 0).toBe(2);
      await expect(inbox.getByTestId("operator-inbox-bubble")).toHaveCount(0);
      cloud.observerStatus = "unavailable";
      await refresh();
      await expect(alertCheckWarning(inbox)).toBeVisible();
      await expectMachineState(row, { monitoring: "enabled", presence: "observed" });
    });
  } finally {
    await peer.close();
  }
});

test("HUB-J19 machine alerts across accessibility modes", journeyPart, async ({ page, journey }) => {
  const { cloud, soundwave, inbox, row, notices, report } = await machineAlerts(page);
  cloud.presence.set(soundwave.id, report());
  const outage = await cloud.appendObserverNotice(soundwave, "machine_unobserved");
  await cloud.appendObserverNotice(soundwave, "machine_recovered", { refEventId: outage.eventId });
  cloud.observerStatus = "unavailable";
  await journey.stage("Sign in and read a signed recovered alert", async () => {
    await enrollAlertPhone(page, journey, cloud);
    await expect(recoveredNotice(notices)).toBeVisible();
    await expect(alertCheckWarning(inbox)).toBeVisible();
  });
  const cells = [
    { name: "phone-light", width: 390, height: 844, scheme: "light" as const },
    { name: "phone-dark", width: 390, height: 844, scheme: "dark" as const },
    { name: "desktop-light", width: 1280, height: 800, scheme: "light" as const },
    { name: "desktop-dark", width: 1280, height: 800, scheme: "dark" as const },
    { name: "forced-colors", width: 390, height: 844, scheme: "light" as const, media: { forcedColors: "active" as const }, query: "(forced-colors: active)" },
    { name: "more-contrast", width: 390, height: 844, scheme: "light" as const, media: { contrast: "more" as const }, query: "(prefers-contrast: more)" },
    { name: "reduced-motion", width: 390, height: 844, scheme: "light" as const, media: { reducedMotion: "reduce" as const }, query: "(prefers-reduced-motion: reduce)" },
  ];
  await journey.stage("Check machine alerts across accessibility modes", async () => {
    for (const cell of cells) {
      await page.setViewportSize({ width: cell.width, height: cell.height});
      await page.emulateMedia({ colorScheme: cell.scheme, forcedColors: null, contrast: null, reducedMotion: null, ...("media" in cell ? cell.media : {})});
      await page.evaluate((scheme) => { document.documentElement.dataset.scheme = scheme; }, cell.scheme);
      if ("query" in cell) expect(await page.evaluate((query) => matchMedia(query).matches, cell.query!)).toBe(true);
      await expectComponentState(row, "serve", "degraded");
      await expect(recoveredNotice(notices)).toBeVisible();
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      if (cell.name === "forced-colors") {
        await row.getByLabel("Monitoring settings for soundwave", { exact: true }).click();
        const disable = row.getByRole("button", { name: "Disable alerts for soundwave", exact: true});
        await expect(disable).toBeVisible();
        expect(await disable.evaluate((node) => parseFloat(getComputedStyle(node).borderTopWidth))).toBeGreaterThan(0);
        if (process.env.QA_ARTIFACTS) {
          await disable.scrollIntoViewIfNeeded();
          await page.screenshot({ path: `${process.env.QA_ARTIFACTS}/presence-disable-forced-colors.png`});
        }
        await inbox.getByRole("button", { name: "Refresh machine status" }).scrollIntoViewIfNeeded();
      }
      if (process.env.QA_ARTIFACTS) await page.screenshot({ path: `${process.env.QA_ARTIFACTS}/presence-${cell.name}.png`});
    }
    if (process.env.QA_ARTIFACTS) {
      const { readFile, writeFile } = await import("node:fs/promises");
      const css = await readFile(new URL("../../dist/app.css", import.meta.url), "utf8");
      const dialog = await inbox.evaluate((node) => node.outerHTML);
      await writeFile(`${process.env.QA_ARTIFACTS}/presence.html`, `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Machine alerts</title><style>${css}</style></head><body>${dialog}</body></html>`);
    }
 });
});

function supervisorTurn(promptId: number, prompt: string, at: string) {
  return {
    type: "cas.operator.turn",
    v: 1,
    event_id: `evt-${promptId}`,
    session_name: SESSION,
    snapshot: { schema_version: 1, prompt_id: promptId, source: "supervisor", target: "operator", prompt, summary: "", kind: "answer", created_at: at, factory_session: SESSION, attachments: [] },
  };
}

test("HUB-J19 read my inbox on a new phone while the machine is off", async ({ page, journey, browser }) => {
  const cloud = operatorCloudDouble();
  const commandKey = (await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  const soundwave = await cloud.enrollMachine(HUB, [PROJECT], new Uint8Array(await crypto.subtle.exportKey("raw", commandKey.publicKey)), "soundwave");
  for (const [id, text, at] of [
    [101, "Started the release epic. Three lanes.", journeyDay(20, 9)],
    [102, "Lane two is blocked on the cloud contract.", journeyDay(9, 15)],
    [103, "Cloud half shipped. Ready for your go.", journeyDay(1, 18)],
  ] as const) {
    await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: supervisorTurn(id, text, at) });
  }
  await routeOperatorCloud(page.context(), cloud);
  await page.setViewportSize({ width: 390, height: 844 });
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });

  await journey.stage("Sign in on a brand-new phone with no machine paired", async () => {
    await journey.open();
    await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
    await expect(inbox.getByTestId("operator-inbox-disclosure")).toBeVisible();
    await inbox.getByLabel("Name this browser").fill("Pixel 9");
    await inbox.getByLabel("Name this browser").press("Enter");
    await expect(inbox.getByLabel("Sign-in code")).toHaveText(/^[A-HJ-NP-Z2-9]{4}-[A-HJ-NP-Z2-9]{4}$/);
    await expect(inbox.getByRole("link", { name: "Approve on Cassy Cloud" })).toHaveAttribute("href", /\/operator\/approve\?code=/);
    await expect(inbox.getByTestId("operator-inbox-lead")).toBeVisible();
  });

  await journey.stage("Approve it from the account; the weeks of messages are there", async () => {
    const code = (await inbox.getByLabel("Sign-in code").textContent())!.trim();
    await cloud.approve(code, { scopes: [{ hub_id: HUB, project_id: PROJECT, session_id: null, operations: ["operator_message"] }] });
    const thread = inbox.getByRole("button", { name: /soundwave · amber-fox-29/ });
    await expect(thread).toBeVisible({ timeout: 15_000 });
    await thread.click();
    for (const text of ["Started the release epic. Three lanes.", "Lane two is blocked on the cloud contract.", "Cloud half shipped. Ready for your go."]) {
      await expect(inbox.getByText(text)).toBeVisible();
    }
    const phone = [...cloud.devices.values()].find((device) => device.label === "Pixel 9")!;
    await expect.poll(() => cloud.acks.get(phone.id)?.size ?? 0).toBe(3);
  });

  await journey.stage("Reply while soundwave is off: it waits for soundwave", async () => {
    await inbox.getByLabel(/Reply — soundwave gets it when it’s back/).fill("Go. Cut the release.");
    await inbox.getByRole("button", { name: "Queue reply" }).click();
    await expect(commandState(inbox)).toHaveAttribute("data-state", /^(?:pending_machine|reserved)$/); await expect(commandState(inbox)).toBeVisible();
    const look = await inbox.evaluate((dialog) => {
      const style = (selector: string) => getComputedStyle(dialog.querySelector(selector)!);
      const supervisor = style(".operator-inbox-reply .operator-inbox-bubble");
      const mine = style(".operator-inbox-command .operator-inbox-bubble");
      const author = style(".operator-inbox-author");
      const state = dialog.querySelector(".operator-inbox-command-state")!;
      return {
        supervisorInk: supervisor.color,
        supervisorFill: supervisor.backgroundColor,
        mineInk: mine.color,
        mineFill: mine.backgroundColor,
        authorInk: author.color,
        stateWeight: Number(getComputedStyle(state).fontWeight),
        stateInk: getComputedStyle(state).color,
        stateKind: state.getAttribute("data-state"),
      };
    });
    expect(look.supervisorInk).not.toBe(look.authorInk);
    expect(look.supervisorFill).not.toBe("rgba(0, 0, 0, 0)");
    expect(look.mineFill).not.toBe(look.supervisorFill);
    expect(look.mineInk).not.toBe(look.authorInk);
    expect(look.stateWeight).toBeGreaterThanOrEqual(600);
    expect(look.stateInk).not.toBe(look.authorInk);
    expect(look.stateKind).toBe("pending_machine");
    expect([...cloud.commands.values()].map((command) => [command.machineId, command.status])).toEqual([[soundwave.id, "pending_machine"]]);
  });

  await journey.stage("A second browser profile sees the history and the queued reply", async () => {
    const desktop = await browser.newContext({ viewport: { width: 1280, height: 800 }, timezoneId: "UTC" });
    const other = await desktop.newPage();
    await other.clock.install({ time: journeyNow() });
    await routeOperatorCloud(desktop, cloud);
    await other.goto(page.url());
    await other.getByRole("button", { name: "Operator inbox", exact: true }).click();
    const otherInbox = other.getByRole("dialog", { name: "Operator inbox" });
    await otherInbox.getByLabel("Name this browser").fill("Desk");
    await otherInbox.getByRole("button", { name: "Sign in" }).click();
    const code = (await otherInbox.getByLabel("Sign-in code").textContent())!.trim();
    await cloud.approve(code);
    await otherInbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click({ timeout: 15_000 });
    await expect(otherInbox.getByText("Cloud half shipped. Ready for your go.")).toBeVisible();
    await expect(otherInbox.getByText("Go. Cut the release.")).toBeVisible();
    await expect(readOnlyLine(otherInbox)).toBeVisible();
    const desk = [...cloud.devices.values()].find((device) => device.label === "Desk")!;
    expect(cloud.acks.get(desk.id)?.size).toBe(4);
    await desktop.close();
  });

  const qa = process.env.QA_ARTIFACTS;
  if (qa) {
    const { readFile, writeFile } = await import("node:fs/promises");
    for (const size of [{ name: "desktop", width: 1280, height: 800 }, { name: "phone", width: 390, height: 844 }]) {
      for (const scheme of ["light", "dark"] as const) {
        await page.setViewportSize(size);
        await page.emulateMedia({ colorScheme: scheme });
        await page.evaluate((value) => { document.documentElement.dataset.scheme = value; }, scheme);
        await expect(commandState(inbox)).toHaveAttribute("data-state", /^(?:pending_machine|reserved)$/); await expect(commandState(inbox)).toBeVisible();
        expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "no sideways scroll").toBe(true);
        await page.screenshot({ path: `${qa}/inbox-${scheme}-${size.name}.png` });
      }
    }
    await page.setViewportSize({ width: 390, height: 844 });
    await page.emulateMedia({ colorScheme: "light" });
    await page.evaluate(() => { delete document.documentElement.dataset.scheme; });
    const css = await readFile(new URL("../../dist/app.css", import.meta.url), "utf8");
    const dialog = await inbox.evaluate((node) => node.outerHTML);
    await writeFile(`${qa}/inbox.html`, `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Operator inbox</title><style>${css}</style></head><body>${dialog}</body></html>`);
    const modes: Array<[string, string, Parameters<typeof page.emulateMedia>[0]]> = [
      ["forced-colors", "(forced-colors: active)", { forcedColors: "active", reducedMotion: null, contrast: null }],
      ["reduced-motion", "(prefers-reduced-motion: reduce)", { forcedColors: null, reducedMotion: "reduce", contrast: null }],
      ["contrast-more", "(prefers-contrast: more)", { forcedColors: null, reducedMotion: null, contrast: "more" }],
    ];
    for (const [name, query, media] of modes) {
      await page.emulateMedia(media);
      expect(await page.evaluate((q) => matchMedia(q).matches, query)).toBe(true);
      await expect(commandState(inbox)).toHaveAttribute("data-state", /^(?:pending_machine|reserved)$/); await expect(commandState(inbox)).toBeVisible();
      await page.screenshot({ path: `${qa}/a11y-${name}.png` });
    }
    await page.emulateMedia({ forcedColors: null, reducedMotion: null, contrast: null });
  }

  await journey.stage("soundwave returns and accepts the reply; a reload keeps everything", async () => {
    const [command] = cloud.commands.keys();
    cloud.acceptCommand(command);
    await nextReplay(page);
    await expect(commandState(inbox)).toHaveAttribute("data-state", "accepted", { timeout: 15_000 }); await expect(commandState(inbox)).toBeVisible();
    await page.reload();
    await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
    await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
    await expect(inbox.getByText("Started the release epic. Three lanes.")).toBeVisible();
    await expect(commandState(inbox)).toHaveAttribute("data-state", "accepted"); await expect(commandState(inbox)).toBeVisible();
    expect(cloud.enrollments.size).toBe(2);
  });
});

test("HUB-J19 a message that can't be verified is named, never shown (cas-9b7d QA F03)", journeyPart, async ({ page, journey }) => {
  const cloud = operatorCloudDouble();
  const commandKey = (await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  await cloud.enrollMachine(HUB, [PROJECT], new Uint8Array(await crypto.subtle.exportKey("raw", commandKey.publicKey)), "soundwave");
  await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: supervisorTurn(201, "Genuine message one.", journeyDay(3, 9)) });
  await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: supervisorTurn(202, "TAMPERED-SECRET should never render.", journeyDay(2, 9)) });
  const tampered = cloud.events[1];
  tampered.ciphertext = new Uint8Array(tampered.ciphertext);
  tampered.ciphertext[tampered.ciphertext.length - 5] ^= 0x41;
  await routeOperatorCloud(page.context(), cloud);
  await page.setViewportSize({ width: 390, height: 844 });
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });

  await journey.stage("Sign in; the genuine message shows and the refused one is named", async () => {
    await journey.open();
    await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
    await inbox.getByLabel("Name this browser").fill("QA phone");
    await inbox.getByRole("button", { name: "Sign in" }).click();
    const code = (await inbox.getByLabel("Sign-in code").textContent())!.trim();
    await cloud.approve(code);
    await expect(inbox.getByTestId("operator-inbox-withheld")).toBeVisible({ timeout: 15_000 });
    await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
    await expect(inbox.getByText("Genuine message one.")).toBeVisible();
    await expect(inbox.getByTestId("operator-inbox-withheld")).toBeVisible();
    await expect(page.getByText(/TAMPERED-SECRET/)).toHaveCount(0);
    const phone = [...cloud.devices.values()].find((device) => device.label === "QA phone")!;
    expect([...(cloud.acks.get(phone.id) ?? [])].map((value) => String(Array.isArray(value) ? value[0] : value))).not.toContain(tampered.eventId);
  });
});

test("HUB-J19 terminal question and supervisor answer survive cloud replay on two devices (cas-5c89)", journeyPart, async ({ page, journey, browser }) => {
  const cloud = operatorCloudDouble();
  const commandKey = (await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  await cloud.enrollMachine(HUB, [PROJECT], new Uint8Array(await crypto.subtle.exportKey("raw", commandKey.publicKey)), "soundwave");
  await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: {
    type: "cas.operator.turn", v: 1, session_name: SESSION,
    snapshot: { prompt_id: 301, source: "terminal", target: "terminal-history", prompt: "What changed in Violet today?", operator: null, factory_session: SESSION, created_at: journeyDay(1, 12) },
  } });
  await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: supervisorTurn(302, JSON.stringify({
    schema_version: 2, reply_to: 301, message: "<cas-message-quiet/>\n**Two fixes landed.**", summary: "", device_id: "*", kind: "answer", attachments: [],
  }), journeyDay(1, 13)) });
  await routeOperatorCloud(page.context(), cloud);
  await page.setViewportSize({ width: 390, height: 844 });

  const readThread = async (reader: typeof page, label?: string) => {
    await reader.getByRole("button", { name: "Operator inbox", exact: true }).click();
    const inbox = reader.getByRole("dialog", { name: "Operator inbox" });
    if (label) {
      await inbox.getByLabel("Name this browser").fill(label);
      await inbox.getByRole("button", { name: "Sign in" }).click();
      const code = (await inbox.getByLabel("Sign-in code").textContent())!.trim();
      await cloud.approve(code);
    }
    const thread = inbox.getByRole("button", { name: /soundwave · amber-fox-29/ });
    await expect(thread.locator(".operator-inbox-preview")).toHaveText("**Two fixes landed.**", { timeout: 15_000 });
    await thread.click();
    await expect(inbox.getByTestId("operator-inbox-bubble")).toHaveText(["What changed in Violet today?", "Two fixes landed."]);
    await expect(inbox.getByTestId("operator-inbox-author")).toHaveText(["You", "Supervisor"]);
    await expect(inbox.getByRole("strong")).toHaveText("Two fixes landed.");
  };

  await journey.stage("Read both terminal turns on the phone, then revisit without duplicates", async () => {
    await journey.open();
    await readThread(page, "Terminal phone");
    await page.reload();
    await readThread(page);
  });
  await journey.stage("Read the same question and answer from a fresh desktop profile", async () => {
    const desktop = await browser.newContext({ viewport: { width: 1280, height: 800 }, timezoneId: "UTC" });
    try {
      await routeOperatorCloud(desktop, cloud);
      const reader = await desktop.newPage();
      await reader.clock.install({ time: journeyNow() });
      await reader.goto(page.url());
      await readThread(reader, "Terminal desk");
    } finally {
      await desktop.close();
    }
    expect(cloud.enrollments.size).toBe(2);
  });
});

async function replyUpgradeCloud(enabled = true) {
  const cloud = operatorCloudDouble();
  cloud.replyGrants.enabled = enabled;
  const key = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
  await cloud.enrollMachine(HUB, [PROJECT], new Uint8Array(await crypto.subtle.exportKey("raw", key.publicKey)), "soundwave");
  await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: {
    type: "cas.operator.turn", v: 1, session_name: SESSION,
    snapshot: { prompt_id: 874, source: "terminal", target: "terminal-history", prompt: "Keep this conversation.", operator: null, factory_session: SESSION, created_at: journeyDay(1, 12) },
  } });
  return cloud;
}
async function enrollReplyBrowser(reader: import("@playwright/test").Page, cloud: Awaited<ReturnType<typeof replyUpgradeCloud>>, label: string, owner = false, waitForHistory = true) {
  await reader.getByRole("button", { name: "Operator inbox", exact: true }).click();
  const inbox = reader.getByRole("dialog", { name: "Operator inbox" });
  await inbox.getByLabel("Name this browser").fill(label);
  await inbox.getByRole("button", { name: "Sign in", exact: true }).click();
  await expect(inbox.getByLabel("Sign-in code")).toHaveText(/^[A-HJ-NP-Z2-9]{4}-[A-HJ-NP-Z2-9]{4}$/);
  const code = (await inbox.getByLabel("Sign-in code").textContent())!.trim();
  await cloud.approve(code, { capabilities: ["feed:read", ...(owner ? ["account:manage"] : [])] });
  if (waitForHistory) await expect(inbox.getByRole("button", { name: /^soundwave · amber-fox-29/ })).toBeVisible({ timeout: 15_000 });
  return inbox;
}

async function captureReply(reader: import("@playwright/test").Page, name: string, html = false) {
  const root = process.env.QA_REPLY_ARTIFACTS;
  if (!root) return;
  const { mkdir, readFile, writeFile } = await import("node:fs/promises");
  await mkdir(root, { recursive: true });
  await reader.screenshot({ path: `${root}/${name}.png` });
  if (html) {
    const css = await readFile(new URL("../../dist/app.css", import.meta.url), "utf8");
    const dialog = await reader.getByRole("dialog", { name: "Operator inbox" }).evaluate(el => el.outerHTML);
    await writeFile(`${root}/${name}.html`, `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Reply permission</title><style>${css}</style></head><body>${dialog}</body></html>`);
  }
}

test("HUB-J19 Ask to reply upgrades the same browser after its owner approves (cas-874b)", journeyPart, async ({ page, journey, browser }) => {
  const cloud = await replyUpgradeCloud();
  await routeOperatorCloud(page.context(), cloud);
  await page.setViewportSize({ width: 390, height: 844 });
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });
  const peer = await browser.newContext({ viewport: { width: 1280, height: 800 } });
  let readerId = "";
  try {
    await journey.stage("The read-only phone asks by keyboard and keeps its conversation", async () => {
      await journey.open();
      await enrollReplyBrowser(page, cloud, "Reader phone");
      await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
      await expect(inbox.getByText("Keep this conversation.", { exact: true })).toBeVisible();
      await expect(inbox.getByRole("button", { name: "Queue reply", exact: true })).toHaveCount(0);
      await captureReply(page, "M01-read-only", true);
      readerId = [...cloud.devices.values()].find(d => d.label === "Reader phone")!.id;
      await inbox.getByRole("button", { name: "Ask to reply", exact: true }).press("Enter");
      await expectRequestStatus(inbox, "pending");
      expect(cloud.devices.get(readerId)!.scopes).toEqual([]);
      await captureReply(page, "M02-pending");
    });
    const owner = await peer.newPage();
    await owner.clock.install({ time: journeyNow() });
    await routeOperatorCloud(peer, cloud);
    await journey.stage("The owner sees the browser, origin and conversation, then allows just this reply scope", async () => {
      await owner.goto(page.url());
      const ownerInbox = await enrollReplyBrowser(owner, cloud, "Owner desktop", true);
      const requests = ownerInbox.getByRole("region", { name: "Reply requests", exact: true });
      await expect(requests.getByRole("paragraph")).toContainText(new RegExp("(?=[\\s\\S]*Reader phone)(?=[\\s\\S]*soundwave)(?=[\\s\\S]*amber-fox-29)"), { timeout: 15_000 });
      await captureReply(owner, "M03-owner", true);
      const allow = requests.getByRole("button", { name: /Allow Reader phone/ });
      const deny = requests.getByRole("button", { name: /Deny Reader phone/ });
      const allowBox = (await allow.boundingBox())!;
      const denyBox = (await deny.boundingBox())!;
      expect(denyBox.x - allowBox.x - allowBox.width).toBeGreaterThanOrEqual(8);
      expect(await allow.evaluate(el => getComputedStyle(el).background)).not.toBe(await deny.evaluate(el => getComputedStyle(el).background));
      await allow.press("Enter");
      await expect(ownerInbox.getByTestId("operator-inbox-status")).toBeVisible();
      expect(cloud.devices.get(readerId)!.scopes).toEqual([{ hub_id: HUB, project_id: PROJECT, session_id: sessionId, operations: ["operator_message"] }]);
    });
    await journey.stage("The existing phone can reply without signing out or pairing again", async () => {
      const reply = inbox.getByRole("textbox", { name: /Reply — soundwave/ });
      await nextReplay(page);
      await expect(reply).toBeVisible({ timeout: 15_000 });
      await page.emulateMedia({ colorScheme: "dark" });
      await page.evaluate(() => { document.documentElement.dataset.scheme = "dark"; });
      const fieldTokens = await reply.evaluate((field) => {
        const expected = document.createElement("textarea");
        expected.style.background = "var(--panel)";
        expected.style.border = "var(--line-width) solid var(--line-strong)";
        expected.style.borderRadius = "var(--radius-tag)";
        expected.style.color = "var(--ink)";
        expected.style.font = getComputedStyle(field).font;
        expected.style.padding = "12px 22px";
        expected.style.lineHeight = "1.55";
        expected.style.resize = "none";
        document.body.append(expected);
        const actualStyle = getComputedStyle(field);
        const expectedStyle = getComputedStyle(expected);
        const matches = {
          background: actualStyle.backgroundColor === expectedStyle.backgroundColor,
          border: actualStyle.borderColor === expectedStyle.borderColor && actualStyle.borderStyle === expectedStyle.borderStyle && actualStyle.borderWidth === expectedStyle.borderWidth,
          radius: actualStyle.borderRadius === expectedStyle.borderRadius,
          color: actualStyle.color === expectedStyle.color,
          padding: actualStyle.padding === expectedStyle.padding,
          lineHeight: actualStyle.lineHeight === expectedStyle.lineHeight,
          resize: actualStyle.resize === expectedStyle.resize,
        };
        expected.remove();
        return matches;
      });
      expect(fieldTokens).toEqual({ background: true, border: true, radius: true, color: true, padding: true, lineHeight: true, resize: true });
      const longReply = [...Array.from({ length: 11 }, (_, i) => `Reply line ${i + 1} stays inset from the rounded field edge.`), `Reply line 12: https://example.test/${"long-text-".repeat(8)}`].join("\n");
      await reply.fill(longReply);
      await expect(reply).toHaveValue(longReply);
      expect(await reply.evaluate(field => field.scrollHeight > field.clientHeight)).toBe(true);
      await captureReply(page, "F01-long-reply");
      await reply.fill("Thanks, I can reply now.");
      await inbox.getByRole("button", { name: "Queue reply", exact: true }).press("Enter");
      await expect(inbox.getByText("Thanks, I can reply now.", { exact: true })).toBeVisible();
      await captureReply(page, "M04-replied", true);
      expect(cloud.commands.size).toBe(1);
      expect(cloud.devices.size).toBe(2);
    });
    await journey.stage("Reload preserves the old history, the upgraded device and one reply", async () => {
      await page.reload();
      await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
      await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
      await expect(inbox.getByText("Keep this conversation.", { exact: true })).toBeVisible();
      await expect(inbox.getByText("Thanks, I can reply now.", { exact: true })).toBeVisible();
      await expect(inbox.getByRole("textbox", { name: /Reply — soundwave/ })).toBeVisible();
      await expect(inbox.getByRole("button", { name: "Queue reply", exact: true })).toBeEnabled();
      await captureReply(page, "M05-reloaded");
      if (process.env.QA_REPLY_ARTIFACTS) {
        for (const [name, query, media] of [
          ["forced-colors", "(forced-colors: active)", { forcedColors: "active" }],
          ["reduced-motion", "(prefers-reduced-motion: reduce)", { reducedMotion: "reduce" }],
          ["contrast-more", "(prefers-contrast: more)", { contrast: "more" }],
        ] as const) {
          await page.emulateMedia(Object.assign({ forcedColors: null, reducedMotion: null, contrast: null }, media));
          expect(await page.evaluate(q => matchMedia(q).matches, query)).toBe(true);
          await expect(inbox.getByRole("textbox", { name: /Reply — soundwave/ })).toBeVisible();
          await captureReply(page, `a11y-${name}`);
        }
        await page.emulateMedia({ forcedColors: null, reducedMotion: null, contrast: null });
      }
      expect(cloud.devices.get(readerId)!.generation).toBe(2n);
      expect(cloud.log.filter(r => r.method === "POST" && r.path === "/api/operator/enrollments")).toHaveLength(2);
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    });
  } finally { await peer.close(); }
});

test("HUB-J19 Ask to reply names denial without granting permission (cas-874b)", journeyPart, async ({ page, journey, browser }) => {
  const cloud = await replyUpgradeCloud();
  await routeOperatorCloud(page.context(), cloud);
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });
  const peer = await browser.newContext();
  try {
    await journey.stage("Reader asks and the owner denies", async () => {
      await journey.open(); await enrollReplyBrowser(page, cloud, "Denied phone");
      await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
      await inbox.getByRole("button", { name: "Ask to reply", exact: true }).click();
      const owner = await peer.newPage(); await owner.clock.install({ time: journeyNow() });
      await routeOperatorCloud(peer, cloud); await owner.goto(page.url());
      const ownerInbox = await enrollReplyBrowser(owner, cloud, "Owner", true);
      await ownerInbox.getByRole("button", { name: /Deny Denied phone/ }).click();
      await nextReplay(page);
      await expectRequestStatus(inbox, "denied", { timeout: 15_000 });
      await expect(inbox.getByRole("button", { name: "Queue reply", exact: true })).toHaveCount(0);
      await captureReply(page, "F01-denied");
    });
    await inbox.getByRole("button", { name: "Ask to reply", exact: true }).click();
    await expectRequestStatus(inbox, "pending");
  } finally { await peer.close(); }
});

test("HUB-J19 Ask to reply names expiry without granting permission (cas-874b)", journeyPart, async ({ page, journey }) => {
  const cloud = await replyUpgradeCloud();
  await routeOperatorCloud(page.context(), cloud);
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });
  await journey.stage("Reader requests permission", async () => {
    await journey.open(); await enrollReplyBrowser(page, cloud, "Expiring phone");
    await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
    await inbox.getByRole("button", { name: "Ask to reply", exact: true }).click();
    await expectRequestStatus(inbox, "pending");
  });
  await journey.stage("An expired request is shown honestly after a reload", async () => {
    const pending = [...cloud.replyGrants.requests.values()].find(r => r.status === "pending")!;
    pending.expires_at = new Date(cloud.now() - 1).toISOString();
    await page.reload(); await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
    await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
    await expectRequestStatus(inbox, "expired");
    await captureReply(page, "F02-expired");
    await expect(inbox.getByRole("button", { name: "Ask to reply", exact: true })).toBeVisible();
    await expect(inbox.getByRole("button", { name: "Queue reply", exact: true })).toHaveCount(0);
  });
});

test("HUB-J19 unavailable or unshipped reply permissions never block history (cas-6f38)", journeyPart, async ({ page, journey }) => {
  const cloud = await replyUpgradeCloud(false);
  let grantsUnavailable = true;
  let releaseHistory!: () => void;
  const historyHeld = new Promise<void>(resolve => { releaseHistory = resolve; });
  const handle = cloud.handle.bind(cloud);
  cloud.handle = async request => {
    if (request.path.startsWith("/api/operator/feed?")) await historyHeld;
    const result = await handle(request);
    if (request.path === "/api/operator/grants/me" && result.status === 200) {
      if (grantsUnavailable) { result.status = 500; result.body = { error: "internal_error" }; }
      else delete (result.body as { grant: Record<string, unknown> }).grant.origin;
    }
    return result;
  };
  await routeOperatorCloud(page.context(), cloud);
  await journey.stage("Reply permissions fail but history loads, with no false empty state or dead control", async () => {
    await journey.open(); const inbox = await enrollReplyBrowser(page, cloud, "Read only", false, false);
    await expect(inbox.getByTestId("operator-inbox-empty")).toBeVisible({ timeout: 15_000 });
    releaseHistory();
    await expect(inbox.getByRole("button", { name: /soundwave · amber-fox-29/ })).toBeVisible({ timeout: 15_000 });
    await inbox.getByRole("button", { name: /soundwave · amber-fox-29/ }).click();
    await expect(inbox.getByRole("button", { name: "Ask to reply", exact: true })).toHaveCount(0);
    await expect(readOnlyLine(inbox)).toBeVisible();
    await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId,
      plaintext: supervisorTurn(799, "New history after grant introspection.", journeyDay(1, 13)) });
    await nextReplay(page);
    await expect(inbox.getByText("New history after grant introspection.", { exact: true })).toBeVisible({ timeout: 15_000 });
    await captureReply(page, "M06-grants500");
  });
  await journey.stage("An older Cloud can recover without enabling unsupported replies", async () => {
    grantsUnavailable = false;
    const inbox = page.getByRole("dialog", { name: "Operator inbox" });
    await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId,
      plaintext: supervisorTurn(800, "History after reply-permission recovery.", journeyDay(1, 14)) });
    await nextReplay(page);
    await expect(inbox.getByText("History after reply-permission recovery.", { exact: true })).toBeVisible({ timeout: 15_000 });
    await expect(inbox.getByRole("button", { name: "Ask to reply", exact: true })).toHaveCount(0);
    expect(cloud.log.some(r => r.path === "/api/operator/grants/me")).toBe(true);
    expect(cloud.log.some(r => r.path.includes("reply-grant-requests"))).toBe(false);
    await captureReply(page, "F03-unshipped");
  });
});

test("HUB-J19 two projects sharing a session name keep their own replies", journeyPart, async ({ page, journey, context }) => {
  const other = "github.com/richards-llc/storefront", third = "github.com/richards-llc/warehouse";
  const cloud = operatorCloudDouble();
  const commandKey = (await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"])) as CryptoKeyPair;
  await cloud.enrollMachine(HUB, [PROJECT, other, third], new Uint8Array(await crypto.subtle.exportKey("raw", commandKey.publicKey)), "soundwave");
  await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: { ...supervisorTurn(901, "Cassy answer.", journeyDay(1, 9)), checkout_id: "cassy" } });
  const long = Buffer.from(JSON.stringify({ ...supervisorTurn(901, `${"Storefront detail. ".repeat(3_000)}Storefront answer.`, journeyDay(1, 10)), checkout_id: "storefront", event_id: "long" }));
  const size = 32 * 1024, parts = Math.ceil(long.length / size);
  for (let part = 0; part < parts; part += 1) {
    await cloud.appendSessionEvent({ hubId: HUB, projectId: other, sessionId, plaintext: { type: "cas.operator.turn.part", v: 1, event_id: "long", part, parts, data: long.subarray(part * size, (part + 1) * size).toString("base64url") } });
  }
  await routeOperatorCloud(page.context(), cloud);
  const world = () => ({ paired: [HUB], machines: [{ id: HUB, label: "soundwave", sessions: [
    { name: SESSION, supervisor: SESSION, project_dir: "/projects/cassy", cloud_project_id: PROJECT, operator_project_id: PROJECT, operator_checkout_id: "cassy", workers: [], liveness: "live" as const, started_at: journeyDay(1, 8) },
  ] }] });
  const first = world();
  const hub = await journey.hub(first);
  const late = await context.newPage();
  await late.clock.install({ time: journeyNow() });
  const lateHub = new HubDouble(late, world());
  await lateHub.install();
  const storefront = { cloud_project_id: other, operator_project_id: other, operator_checkout_id: "storefront", project_dir: "/projects/storefront" };
  const keptReplies = async () => (await journalRows(page, "replies")).map((row) => `${row.reply!.notification_id} ${row.reply!.message}`).sort();
  const inbox = page.getByRole("dialog", { name: "Operator inbox" });
  const log = page.getByRole("log");

  await journey.stage("The inbox lists one conversation for each project", async () => {
    await journey.open();
    await page.getByRole("button", { name: "Operator inbox", exact: true }).click();
    await inbox.getByLabel("Name this browser").fill("Shared name phone");
    await inbox.getByRole("button", { name: "Sign in" }).click();
    await cloud.approve((await inbox.getByLabel("Sign-in code").textContent())!.trim());
    await expect(inbox.getByRole("button", { name: /soundwave · amber-fox-29/ })).toHaveCount(2, { timeout: 15_000 });
    await page.keyboard.press("Escape");
  });
  await journey.stage("Main Commander shows only the running project's replies", async () => {
    await openConversation(page, "cassy");
    await expect(log).toContainText("Cassy answer.");
    hub.supervisorSays(SESSION, "Cassy live reply.", { notification_id: 902 });
    await expect(log).toContainText("Cassy live reply.");
    await expect(log).not.toContainText("Storefront answer.");
  });
  await journey.stage("The project's cloud ID changes: its conversation and inbox replies stay", async () => {
    first.machines[0]!.sessions[0]!.cloud_project_id = "github.com/richards-llc/renamed";
    await hub.announceCatalog(HUB, { added: [SESSION] });
    await cloud.appendSessionEvent({ hubId: HUB, projectId: PROJECT, sessionId, plaintext: { ...supervisorTurn(903, "Cassy after the rename.", journeyDay(0, 1)), checkout_id: "cassy" } });
    await nextReplay(page);
    await expect(log).toContainText("Cassy after the rename.", { timeout: 15_000 });
    await expect(log).toContainText("Cassy answer.");
    await expect(log).toContainText("Cassy live reply.");
  });
  await journey.stage("The name moves to the other project: its replies take their place", async () => {
    await late.goto(page.url());
    await openConversation(late, "cassy");
    await lateHub.waitFor(() => lateHub.hasSocket(SESSION));
    hub.moveToProject(HUB, SESSION, storefront);
    await hub.waitFor(() => hub.hasSocket(SESSION));
    hub.supervisorSays(SESSION, "Storefront live reply.", { notification_id: 902 });
    await expect(log).toContainText("Storefront answer.");
    await expect(log).toContainText("Storefront live reply.");
    await expect(log).not.toContainText("Cassy");
    await expect.poll(keptReplies).toEqual(["902 Cassy live reply.", "902 Storefront live reply."]);
  });
  await journey.stage("A second tab learns of the move late; no project loses a reply", async () => {
    lateHub.moveToProject(HUB, SESSION, storefront);
    await lateHub.waitFor(() => lateHub.hasSocket(SESSION));
    lateHub.supervisorSays(SESSION, "Storefront late reply.", { notification_id: 904 });
    await expect(late.getByRole("log")).toContainText("Storefront late reply.");
    await expect(late.getByRole("log")).toContainText("Storefront live reply.");
    await expect(late.getByRole("log")).not.toContainText("Cassy");
    await expect.poll(keptReplies).toEqual(["902 Cassy live reply.", "902 Storefront live reply.", "904 Storefront late reply."]);
    const filed = (await journalRows(page, "replies")).filter((row) => row.scope.project?.checkout === "storefront");
    expect(filed.map((row) => row.reply!.notification_id).sort()).toEqual([902, 904]);
    await late.close();
  });
  await journey.stage("A reload keeps the running project's replies", async () => {
    await page.reload();
    await openConversation(page, "storefront");
    for (const reply of ["Storefront answer.", "Storefront live reply.", "Storefront late reply."]) await expect(log).toContainText(reply);
    await expect(log).not.toContainText("Cassy");
  });
  await journey.stage("Moving the database keeps the same replies after reload", async () => {
    hub.moveToProject(HUB, SESSION, { ...storefront, project_dir: "/projects/moved" });
    await hub.waitFor(() => hub.hasSocket(SESSION));
    await page.reload();
    await openConversation(page, "moved");
    for (const reply of ["Storefront answer.", "Storefront live reply.", "Storefront late reply."]) await expect(log).toContainText(reply);
  });
  await journey.stage("A third project reuses the folder and the numbers: each reply shows once", async () => {
    for (const [checkout, text] of [["another", "Other checkout."], ["warehouse", "Warehouse answer."]] as const) {
      await cloud.appendSessionEvent({ hubId: HUB, projectId: third, sessionId, plaintext: {
        ...supervisorTurn(901, text, journeyDay(0, 1)), event_id: checkout, checkout_id: checkout,
      } });
    }
    hub.moveToProject(HUB, SESSION, { ...storefront, cloud_project_id: third, operator_project_id: third, operator_checkout_id: "warehouse" });
    await hub.waitFor(() => hub.hasSocket(SESSION));
    hub.supervisorSays(SESSION, "Warehouse live reply.", { notification_id: 902 });
    await nextReplay(page);
    for (const reply of ["Warehouse answer.", "Warehouse live reply."]) await expect(log.getByText(reply, { exact: true })).toHaveCount(1, { timeout: 15_000 });
    await expect(log).not.toContainText("Storefront");
    await expect(log).not.toContainText("Other checkout.");
    await expect.poll(keptReplies).toEqual(["902 Cassy live reply.", "902 Storefront live reply.", "902 Warehouse live reply.", "904 Storefront late reply."]);
  });
  const large = "界".repeat(69_997) + "end";
  const earlier = page.getByRole("region", { name: "Earlier sessions" }).getByRole("group");
  await journey.stage("A long reply is acknowledged before the feed detaches and a new session reuses its number", async () => {
    hub.supervisorSays(SESSION, large, { notification_id: 905 });
    const acknowledgments = () => hub.persistedReplies.filter(row => row.notification_id === 905).length;
    await expect.poll(acknowledgments).toBeGreaterThan(0);
    hub.moveToProject(HUB, SESSION, { ...storefront, cloud_project_id: third, operator_project_id: undefined, operator_checkout_id: "warehouse" });
    await hub.waitFor(() => hub.hasSocket(SESSION));
    const before = acknowledgments();
    hub.supervisorSays(SESSION, "New local answer.", { notification_id: 905 });
    await expect(log).toContainText("New local answer.");
    await expect.poll(acknowledgments).toBeGreaterThan(before);
  });
  await journey.stage("Offline, earlier sessions keep both detached and pre-enrollment replies", async () => {
    const legacy = (await journalRows(page, "replies")).find(item => item.reply?.message === "Cassy live reply.")!;
    await page.evaluate(row => new Promise<void>((resolve, reject) => {
      const request = indexedDB.open("cas-commander-delivery-v1", 1);
      request.onsuccess = () => {
        const tx = request.result.transaction("replies", "readwrite");
        const { project, ...scope } = row.scope;
        const key = JSON.stringify([JSON.stringify([scope.hub, scope.baseUrl, scope.device, scope.session]), 902]);
        tx.objectStore("replies").put({ key, scope, reply: row.reply, persistedAt: row.persistedAt });
        tx.oncomplete = () => { request.result.close(); resolve(); };
        tx.onabort = () => reject(tx.error);
      };
    }), legacy);
    await hub.down(HUB, { sockets: "close" });
    await page.context().unroute(`${OPERATOR_CLOUD}/api/operator/**`);
    await page.reload();
    await showConversationList(page);
    await page.getByRole("navigation", { name: "Choose a supervisor" }).getByRole("button", { name: /^storefront on / }).and(page.locator(".conversation-row")).click();
    await earlier.locator("summary").click();
    await expect(earlier).toContainText("Cassy live reply.");
    await expect(earlier).toContainText(large);
    await expect(earlier).toContainText("Warehouse answer.");
    await expect(earlier).not.toContainText("Other checkout.");
    await expect(log).toContainText("New local answer.");
    await expect(log).not.toContainText("Cassy");
    await expect(log).not.toContainText("Warehouse answer.");
  });
  await journey.stage("Reconnecting keeps the new reply separate from the detached history", async () => {
    await hub.up(HUB);
    await page.reload();
    await openConversation(page, "storefront");
    await hub.waitFor(() => hub.hasSocket(SESSION));
    await expect(log.getByText("New local answer.", { exact: true })).toHaveCount(1);
    await expect(log).not.toContainText("Warehouse answer.");
    await earlier.locator("summary").click();
    await expect(earlier).toContainText(large);
    await expect(earlier).toContainText("Warehouse answer.");
    await expect(earlier).not.toContainText("Other checkout.");
  });
  await journey.stage("A different database at the same path and feed owns its own numbers", async () => {
    hub.moveToProject(HUB, SESSION, { ...storefront, cloud_project_id: third, operator_project_id: third, operator_checkout_id: "another" });
    await hub.waitFor(() => hub.hasSocket(SESSION));
    const count = () => hub.persistedReplies.filter(row => row.notification_id === 905).length;
    const before = count();
    hub.supervisorSays(SESSION, "Replacement reply.", { notification_id: 905 });
    await expect.poll(count).toBeGreaterThan(before);
    await page.reload();
    await openConversation(page, "storefront");
    for (const reply of ["Other checkout.", "Replacement reply."]) await expect(log.getByText(reply, { exact: true })).toHaveCount(1);
    await expect(log).not.toContainText("New local answer.");
    await expect(log).not.toContainText("Warehouse answer.");
    await earlier.locator("summary").click();
    await expect(earlier).not.toContainText(large);
    await expect(earlier).not.toContainText("Warehouse answer.");
  });
});
