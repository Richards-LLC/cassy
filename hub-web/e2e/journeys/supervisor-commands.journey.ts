import { test, expect, journeyPart } from "./journey";
import { ATLAS, PELICAN } from "./world";
import { commandList, currentModel, modelReceipt, sessionUsage } from "./controls-world";
import { SCOPES, type Machine } from "./hub-double";
import { journeyStamp } from "./clock";
import { mkdirSync, writeFileSync } from "node:fs";
import type { Page } from "@playwright/test";

// Located by role and accessible name (cas-81e3): the command palette is the
// "Supervisor commands" region, and each command button is named "/<id> · <label>".
const commandPalette = (page: Page) => page.getByRole("region", { name: "Supervisor commands", exact: true });
const commandButton = (page: Page, id: string) => commandPalette(page).getByRole("menuitem", { name: new RegExp(`^/${id} · `) });
const commandButtons = (page: Page) => commandPalette(page).getByRole("menuitem", { name: /^\/[a-z]+ · / });
const composer = (page: Page) => page.getByRole("textbox", { name: "Your message", exact: true });
const sendButton = (page: Page) => page.getByRole("button", { name: /^Send to the .+ supervisor$/ });
const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
// A row is named "<project> on <machine>, …"; the row's own controls are not.
const conversationRow = (page: Page) => conversationList(page).getByRole("button", { name: /^cas-src on / });
const receiptRegion = (page: Page) => page.getByRole("region", { name: "Supervisor command receipts", exact: true });
const commandReceipts = (page: Page) => receiptRegion(page).getByRole("article");
const conversationLog = (page: Page) => page.getByRole("log");
const toast = (page: Page, text: string) => page.getByRole("status").filter({ hasText: text });

/** cas-9ad9: a command receipt card sits wholly inside the conversation's scroll box, not below its fold. */
const receiptInView = (page: Page) => page.evaluate(() => {
  const card = document.querySelector(".supervisor-command-receipts article")!.getBoundingClientRect();
  const thread = document.querySelector('[data-testid="conversation-thread"]')!.getBoundingClientRect();
  return card.top >= thread.top && card.bottom <= thread.bottom;
});

/** cas-0d58: an element's visible ink box. Text is measured by its own range,
 * clipped by every overflow-clipping box around it, so text that spills past a
 * shrunk box counts and text an ellipsis hides does not. */
async function inkBox(page: Page, selector: string) {
  return page.evaluate((selector) => {
    const el = document.querySelector(selector);
    if (!el) throw new Error(`missing ${selector}`);
    const range = document.createRange(); range.selectNodeContents(el);
    const text = range.getBoundingClientRect(), box = el.getBoundingClientRect();
    let { left, top, right, bottom } = { left: Math.min(text.left, box.left), top: Math.min(text.top, box.top), right: Math.max(text.right, box.right), bottom: Math.max(text.bottom, box.bottom) };
    for (let node: Element | null = el; node && node !== document.body; node = node.parentElement) {
      if (getComputedStyle(node).overflowX === "visible") continue;
      const clip = node.getBoundingClientRect();
      left = Math.max(left, clip.left); right = Math.min(right, clip.right); top = Math.max(top, clip.top); bottom = Math.min(bottom, clip.bottom);
    }
    return { left, top, right, bottom };
  }, selector);
}

/** cas-0d58: whether two elements' visible ink overlaps. */
async function inkOverlaps(page: Page, a: string, b: string): Promise<boolean> {
  const [x, y] = [await inkBox(page, a), await inkBox(page, b)];
  return x.left < x.right && y.left < y.right && x.left < y.right - 0.5 && y.left < x.right - 0.5 && x.top < y.bottom - 0.5 && y.top < x.bottom - 0.5;
}

/** cas-d289: each pair of the composer's field and controls whose visible ink overlaps. */
async function composerOverlaps(page: Page): Promise<string[]> {
  const parts = ["#message-text", "#message-attach", "#message-mic", "#message-emoji", "#message-send"];
  const clashes: string[] = [];
  for (const [index, a] of parts.entries()) for (const b of parts.slice(index + 1)) if (await inkOverlaps(page, a, b)) clashes.push(`${a} over ${b}`);
  return clashes;
}

/** cas-4aaf: the width of an element still drawn after every clip around it; clipped to nothing is 0. */
async function inkWidth(page: Page, selector: string): Promise<number> {
  const box = await inkBox(page, selector);
  return Math.max(0, box.right - box.left);
}

/** cas-0d58: a badge is read whole: nothing clipped or ellipsised, and inside the viewport. */
async function wholeInView(page: Page, selector: string): Promise<boolean> {
  return page.locator(selector).evaluate(el => {
    const box = el.getBoundingClientRect();
    return el.scrollWidth <= el.clientWidth && box.width > 0 && box.left >= 0 && box.right <= window.innerWidth;
  });
}

async function captureReload(page: Page, name: string, width: number): Promise<void> {
  const dir = process.env.QA_ARTIFACTS;
  if (!dir) return;
  mkdirSync(dir, { recursive: true });
  const cssUrl = new URL("app.css", page.url());
  let css = await (await page.request.get(cssUrl.href)).text();
  for (const match of [...css.matchAll(/url\(([^)]+)\)/g)]) {
    const path = match[1].replace(/["\']/g, "");
    if (path.startsWith("data:") || path.startsWith("#")) continue;
    const response = await page.request.get(new URL(path, cssUrl).href);
    css = css.replaceAll(match[0], `url(data:${response.headers()["content-type"] ?? "application/octet-stream"};base64,${(await response.body()).toString("base64")})`);
  }
  const html = await page.evaluate(() => {
    const clone = document.documentElement.cloneNode(true) as HTMLElement;
    clone.removeAttribute("data-scheme");
    clone.querySelectorAll("script, link, style").forEach(node => node.remove());
    return clone.outerHTML;
  });
  writeFileSync(`${dir}/${name}-${width}.html`, "<!doctype html>" + html.replace("</head>", `<style>${css}</style></head>`));
  await page.screenshot({ path: `${dir}/${name}-${width}.png` });
}


const controlTap = (kind: "model" | "effort" | "speed", value: string, payload: Record<string, string>, refused = false) => ({ target: `[data-pick="${kind}"][data-value="${value}"]`, payload, refused });
const CONTROL_CASES = [
  { harness: "claude", pill: "53% left this week", windows: 2, scope: "Also becomes the default for new Claude Code sessions", taps: [controlTap("model", "claude-sonnet-5-5", { id: "claude-sonnet-5-5" }), controlTap("effort", "low", { effort: "low" })] },
  { harness: "codex", pill: "88% left this week", windows: 2, scope: "This session only", taps: [controlTap("model", "gpt-6-luna", { id: "gpt-6-luna" }, true), controlTap("speed", "priority", { id: "gpt-6-sol", effort: "high", speed: "priority" })] },
  { harness: "grok", pill: "100% left this week", windows: 1, scope: "Also becomes the default for new Grok sessions", taps: [controlTap("model", "grok-5-fast", { id: "grok-5-fast" })] },
  { harness: "agy", pill: "39% left this week", windows: 4, scope: "Also becomes the default for new Antigravity sessions", taps: [controlTap("model", "gemini-4-helium", { id: "gemini-4-helium", effort: "medium" })] },
] as const;

for (const viewport of [{ width: 1280, height: 800 }, { width: 390, height: 844 }]) {
  test.describe(`${viewport.width}`, () => {
    test.use({ viewport, colorScheme: viewport.width === 390 ? "dark" : "light" });
    // cas-bcf0: a phone header keeps Commands in its overflow menu.
    const phone = viewport.width === 390;
    const openCommands = async (page: Page) => {
      if (phone) await page.getByRole("button", { name: "More conversation actions", exact: true }).click();
      await page.getByRole(phone ? "menuitem" : "button", { name: "Supervisor commands", exact: true }).click();
    };
    test("HUB-J27 autocomplete Finish clears the composer like the Commands menu", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      const input = composer(page);
      const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
      await journey.stage("Run Finish from the header menu", async () => {
        await journey.open();
        await conversationRow(page).click();
        const trigger = page.locator(phone ? "#conversation-more" : "#conversation-commands");
        await expect(trigger).toHaveAttribute("aria-haspopup", "menu");
        await expect(trigger).toHaveAttribute("aria-expanded", "false");
        await trigger.focus();
        await page.keyboard.press("Enter");
        if (phone) {
          // Model and Usage lead the sheet, then Commands: the first rows the thumb reaches.
          const [model, usage, commands] = ["model-row", "usage-row", "commands"].map(id => page.locator(`#conversation-${id}`));
          await expect(model).toBeFocused();
          // Commands is an icon button in the desktop header and a labelled row here: every row shares one type size.
          expect(new Set(await page.locator("#conversation-more-menu button:visible").evaluateAll((rows) => rows.map((row) => getComputedStyle(row).fontSize))).size).toBe(1);
          await page.keyboard.press("End");
          await expect(page.locator("#conversation-fleet")).toBeFocused();
          await page.keyboard.press("Home");
          await expect(model).toBeFocused();
          await page.keyboard.press("ArrowDown");
          await expect(usage).toBeFocused();
          await page.keyboard.press("ArrowDown");
          await expect(commands).toBeFocused();
          await page.keyboard.press("ArrowDown");
          await expect(page.getByRole("menuitemcheckbox")).toBeFocused();
          await page.keyboard.press("Home");
          await expect(model).toBeFocused();
          await page.keyboard.press("Escape");
          await expect(trigger).toBeFocused();
          await page.keyboard.press("ArrowDown");
          await page.keyboard.press("ArrowDown");
          await page.keyboard.press("ArrowDown");
          await page.keyboard.press("Enter");
        }
        const items = commandButtons(page);
        await expect(items.nth(0)).toBeFocused();
        await page.keyboard.press("End");
        await expect(items.last()).toBeFocused();
        await page.keyboard.press("ArrowDown");
        await expect(items.nth(0)).toBeFocused();
        await page.keyboard.press("ArrowDown");
        await expect(items.nth(1)).toBeFocused();
        await page.keyboard.press("Home");
        await expect(items.nth(0)).toBeFocused();
        await page.keyboard.press("Escape");
        await expect(trigger).toBeFocused();
        await expect(trigger).toHaveAttribute("aria-expanded", "false");
        await trigger.press("ArrowDown");
        if (phone) { await page.keyboard.press("ArrowDown"); await page.keyboard.press("ArrowDown"); await page.keyboard.press("Enter"); }
        else {
          await page.keyboard.press("Shift+Tab");
          await expect(trigger).toBeFocused();
          await expect(commandPalette(page)).toBeHidden();
          await trigger.press("ArrowDown");
        }
        await page.keyboard.press("End");
        await page.keyboard.press("Tab");
        await expect(commandPalette(page)).toBeHidden();
        await openCommands(page);
        await commandButton(page, "finish").click();
        await page.getByRole("alertdialog").getByRole("button", { name: "Finish", exact: true }).click();
        await expect.poll(() => mutations().length).toBe(1);
        const request = mutations()[0].body as { client_ref: string; command: string };
        expect(request.command).toBe("finish");
        const receipt = commandReceipts(page);
        await expect(receipt).toHaveAttribute("data-phase", "submitted");
        if (!phone) {
          const [status, transcript] = await Promise.all([receipt.boundingBox(), receiptRegion(page).boundingBox()]);
          expect(status!.width).toBeLessThan(transcript!.width * 0.9);
        }
        await captureReload(page, "finish-menu-requested", viewport.width);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "observed", detail: "Completed", output: "", interactive: false } } });
        await expect(commandReceipts(page)).toHaveCount(0);
      });
      await journey.stage("Pick Finish from /fin autocomplete and settle its outcome", async () => {
        await input.fill("/fin");
        await commandButton(page, "finish").click();
        await page.getByRole("alertdialog").getByRole("button", { name: "Finish", exact: true }).click();
        await expect.poll(() => mutations().length).toBe(2);
        const request = mutations()[1].body as { client_ref: string; command: string; confirmed: boolean };
        expect(request).toMatchObject({ command: "finish", confirmed: true });
        expect(hub.sends).toHaveLength(0);
        await captureReload(page, "finish-autocomplete-requested", viewport.width);
        await expect(input).toHaveValue("");
        await expect(commandPalette(page)).toBeHidden();
        const statusReads = () => hub.frames.filter(frame => frame.kind === "SupervisorCommandStatus" && (frame.body as { client_ref: string }).client_ref === request.client_ref).length;
        // Replay the daemon's short timeout before the incident's 103-second completion.
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "unconfirmed", detail: "Outcome not observed yet", output: "", interactive: false } } });
        await expect(commandReceipts(page)).toHaveAttribute("data-phase", "unconfirmed");
        const before = statusReads();
        await expect.poll(statusReads).toBeGreaterThan(before);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "observed", detail: "Completed", output: "", interactive: false } } });
        await expect(commandReceipts(page)).toHaveCount(0);
        expect(mutations()).toHaveLength(2);
        await captureReload(page, "finish-autocomplete-completed", viewport.width);
      });
    });
    // cas-0699: /standby parks the session, the row says Standby, and Resume brings it back. The page drives
    // the real command path; the double answers as the daemon and the supervisor's hook would.
    test("HUB-J27 standby shows the badge and Resume clears it (cas-0699)", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      const row = conversationRow(page);
      const standbyBadge = conversationList(page).getByText("Standby", { exact: true });
      const resume = conversationList(page).getByRole("button", { name: "Resume", exact: true });
      await journey.stage("Go on standby from the header menu", async () => {
        await journey.open();
        await conversationRow(page).click();
        await expect(standbyBadge).toHaveCount(0);
        await openCommands(page);
        await commandButton(page, "standby").click();
        await page.getByRole("alertdialog").getByRole("button", { name: "Standby", exact: true }).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommand").length).toBe(1);
        expect(hub.frames.find(frame => frame.kind === "SupervisorCommand")!.body).toMatchObject({ command: "standby", confirmed: true });
        if (viewport.width < 600) await page.getByRole("button", { name: "Conversations", exact: true }).click();
        await expect(row.getByText("Standby", { exact: true })).toBeVisible();
        await expect(resume).toBeVisible();
      });
      await journey.stage("Resume clears the badge", async () => {
        await resume.click();
        await expect.poll(() => hub.sends.length).toBe(1);
        expect(hub.sends[0]).toMatchObject({ session: PELICAN, target: machine.sessions[0]!.supervisor });
        await expect(standbyBadge).toHaveCount(0);
        await expect(resume).toHaveCount(0);
      });
    });
    test("HUB-J27 a supervisor reads Updating during an install, never Build unverified (cas-bacf)", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const, mcp_version: "9.99.1", installed_version: "9.99.2", mcp_reload_needed: true, supervisor_build: { state: "updating" as const, version: "9.99.2" } })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      // cas-b01a: the update is the machine's fact, on its line; the row keeps one quiet word.
      const lane = () => conversationList(page).locator('[data-lane-state][data-machine="atlas"]');
      const word = () => conversationRow(page).getByTestId("conversation-word");
      await journey.stage("Mid-install the machine line states the update and the row its place in it", async () => {
        await journey.open();
        await expect(lane()).toHaveAttribute("data-lane-state", "updating");
        await expect(lane()).toHaveAttribute("data-update-version", "9.99.2");
        await expect(word()).toHaveAttribute("data-build-state", "next");
      });
      // cas-cc14: a supervisor that is always mid-turn keeps its old server after the install ends.
      await journey.stage("Once the install is over, a supervisor still on the old server is named, not left updating", async () => {
        Object.assign(machine.sessions[0]!, { installed_at: journeyStamp(-5 * 60_000), supervisor_build: { state: "restart_needed" as const, version: "9.99.1" } });
        await hub.announceCatalog("atlas", { added: [PELICAN] });
        await expect(lane()).toHaveAttribute("data-lane-state", "reload");
        await expect(lane().getByTestId("lane-state")).toHaveText("1 supervisor needs Reload Cassy");
        await expect(word()).toHaveText("needs Reload Cassy");
      });
      await journey.stage("The card settles on the new build once its MCP registers", async () => {
        Object.assign(machine.sessions[0]!, { mcp_version: "9.99.2", mcp_reload_needed: false, mcp_loaded_at: "2026-12-05T14:03:00Z", supervisor_build: { state: "current" as const, version: "9.99.2" } });
        await hub.announceCatalog("atlas", { added: [PELICAN] });
        await expect(lane()).toHaveAttribute("data-lane-state", "steady");
        await expect(word()).toHaveCount(0);
      });
    });
    test("HUB-J27 completed Claude turn accepts commands once and shows a compact native command receipt (cas-99e7)", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN],
        fleet: { [PELICAN]: { agents: [], tasks: [], epics: [], focused_epic: null, spawnNames: [],
          supervisor_phase: { event_id: "completed-turn", kind: "notice", lifecycle: { id: "prior-turn", stage: "end", outcome: "success" }, observed_at: journeyStamp(), stale: false } } },
        history: { [PELICAN]: [{ has_earlier: false, replies: [], messages: [{ notification_id: 9907, target: "terminal-history", device_id: "terminal", operator_label: "Terminal", stamped: false, state: "acknowledged", at: journeyStamp(-1000),
          text: "<command-name>/mcp</command-name><command-message>mcp</command-message><command-args>reconnect cas</command-args>" }] }] },
      });
      await journey.stage("Read the completed turn and a native command receipt without XML", async () => {
        await journey.open();
        await conversationRow(page).click();
        await expect(conversationLog(page).getByRole("status")).toHaveAttribute("data-active", "false");
        // The terminal's command reads as one compact line, not a sent bubble "from Terminal".
        await expect(conversationLog(page).getByText("/mcp reconnect cas", { exact: true })).toBeVisible();
        await expect(conversationLog(page)).not.toContainText("<command-name>");
        await expect(conversationLog(page).getByText("from Terminal")).toHaveCount(0);
      });
      await journey.stage("Reload Cassy once from the idle Claude supervisor", async () => {
        const input = composer(page);
        await input.fill("/mcp");
        await expect(commandButton(page, "mcp")).toBeVisible();
        await input.press("Enter");
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommand").length).toBe(1);
        const frames = hub.frames.filter(frame => frame.kind === "SupervisorCommand");
        expect(frames).toHaveLength(1);
        const request = frames[0]!.body as { client_ref: string; command: string };
        expect(request.command).toBe("mcp");
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "observed", detail: "Cassy reloaded: PID 2202, version 9.99.2 (previous PID 1101).", output: "", interactive: false } } });
        // A finished command leaves a self-clearing toast, not a card (cas-95ea).
        await expect(toast(page, "Cassy reloaded: PID 2202")).toBeVisible();
        await expect(commandReceipts(page)).toHaveCount(0);
        await expect(toast(page, "Cassy reloaded: PID 2202")).toHaveCount(0, { timeout: 5_000 });
        expect(hub.sends).toHaveLength(0);
      });
      await journey.stage("Dismiss a stuck queued Finish through the daemon before Exit (cas-f1a2)", async () => {
        const input = composer(page);
        await input.fill("/finish"); await input.press("Enter");
        await page.getByRole("alertdialog").getByRole("button", { name: "Finish", exact: true }).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommand").length).toBe(2);
        const request = hub.frames.filter(frame => frame.kind === "SupervisorCommand")[1]!.body as { client_ref: string; command: string };
        expect(request.command).toBe("finish");
        const receipt = commandReceipts(page).filter({ hasText: "/finish" });
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "queued", detail: "Waiting for an empty prompt", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "queued");
        // Esc does not release it. Interrupt claims only that it was sent and repeats the last
        // reported hold (cas-47995).
        await page.getByRole("button", { name: "Interrupt the cas-src supervisor", exact: true }).click();
        await expect(toast(page, "Interrupt sent").filter({ hasText: "Waiting for an empty prompt" })).toBeVisible();
        await expect(toast(page, "Interrupted")).toHaveCount(0);
        await receipt.getByRole("button", { name: "Dismiss command status", exact: true }).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommandCancel").length).toBe(1);
        expect(hub.frames.find(frame => frame.kind === "SupervisorCommandCancel")!.body).toEqual({ client_ref: request.client_ref });
        await expect(receipt).toBeVisible();
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "cancelled", detail: "Cancelled before submission", output: "", interactive: false } } });
        await expect(receipt).toHaveCount(0);
        expect(hub.sends).toHaveLength(0);
      });
      await journey.stage("Exit once after the native turn has completed", async () => {
        const input = composer(page);
        await input.fill("/exit"); await input.press("Enter");
        await page.getByRole("alertdialog").getByRole("button", { name: "Exit", exact: true }).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommand").length).toBe(3);
        const frames = hub.frames.filter(frame => frame.kind === "SupervisorCommand");
        expect(frames).toHaveLength(3);
        expect(frames[2]!.body).toMatchObject({ command: "exit", confirmed: true });
        expect(hub.sends).toHaveLength(0);
      });
    });
    test("HUB-J27 reload Claude's Cassy server and read its replacement process", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const, mcp_version: "9.99.1", installed_version: "9.99.2", mcp_reload_needed: true })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
      // cas-b01a: a supervisor behind its machine's build says so in one word; a current one says nothing.
      const rowWord = () => page.getByRole("navigation", { name: "Choose a supervisor", includeHidden: true })
        .getByRole("button", { name: /^cas-src on /, includeHidden: true }).getByTestId("conversation-word");
      await journey.stage("See Reload Cassy on the older supervisor card without opening a menu", async () => {
        await journey.open();
        await expect(conversationList(page).getByRole("button", { name: "Reload Cassy", exact: true })).toBeVisible();
        await expect(conversationRow(page).getByText("9.99.1")).toBeVisible();
        await captureReload(page, "card", viewport.width);
      });
      await journey.stage("Reload from the card and wait for the replacement receipt and catalog", async () => {
        await conversationList(page).getByRole("button", { name: "Reload Cassy", exact: true }).click();
        await expect.poll(() => mutations().length).toBe(1);
        const request = mutations()[0].body as { client_ref: string; command: string };
        expect(request.command).toBe("mcp");
        const receipt = commandReceipts(page);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "queued", detail: "Reload is queued until this turn ends.", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "queued");
        // cas-8c4f: a busy supervisor shows the wait instead of a refusal.
        await expect(receipt.locator(".reload-wait")).toBeVisible();
        await captureReload(page, "waiting", viewport.width);
        // A phone now shows the conversation; the list row behind it keeps the old version.
        await expect(rowWord()).toHaveAttribute("data-build-version", "9.99.1");
        machine.sessions[0]!.mcp_version = "9.99.2";
        machine.sessions[0]!.mcp_reload_needed = false;
        (machine.sessions[0] as { mcp_loaded_at?: string }).mcp_loaded_at = "2026-11-23T22:44:00Z";
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "observed", detail: "Cassy reloaded: PID 2202, version 9.99.2 (previous PID 1101).", output: "", interactive: false } } });
        await expect(toast(page, "Cassy reloaded: PID 2202")).toBeVisible();
        await expect(receipt).toHaveCount(0);
        await captureReload(page, "reloaded-toast", viewport.width);
        // cas-8c4f: the open conversation keeps the loaded build and its Eastern load time; the row goes quiet.
        await expect(rowWord()).toHaveCount(0);
        await expect(page.getByTestId("conversation-cassy")).toContainText("9.99.2");
        await expect(page.getByTestId("conversation-cassy")).toContainText("5:44 PM");
        await captureReload(page, "loaded-badge", viewport.width);
        await expect(conversationList(page).getByRole("button", { name: "Reload Cassy", exact: true })).toBeHidden();
        expect(hub.sends).toHaveLength(0);
      });
      await journey.stage("The loaded-build badge survives a Commander refresh", async () => {
        await page.reload();
        await expect(rowWord()).toHaveCount(0);
        // A phone restores the open conversation over the list; a desktop shows both.
        if (await conversationRow(page).isVisible()) await conversationRow(page).click();
        await expect(page.getByTestId("conversation-cassy")).toContainText("9.99.2");
        // cas-0d58: the badges stay in their own columns, clear of the label and actions.
        expect(await inkOverlaps(page, "[data-testid=conversation-cassy]", "[data-testid=conversation-header-actions]")).toBe(false);
        expect(await inkOverlaps(page, "[data-testid=conversation-cassy]", "[data-testid=host-machine]")).toBe(false);
        expect(await wholeInView(page, "[data-testid=conversation-cassy]")).toBe(true);
        // cas-4aaf: at every desktop width the machine and the badge keep drawn width (not an ellipsis alone), clear of the actions, in both schemes.
        if (!phone) {
          for (const scheme of ["light", "dark"] as const) {
            await page.emulateMedia({ colorScheme: scheme });
            for (const width of [849, 1024, 1440]) {
              await page.setViewportSize({ width, height: viewport.height });
              await expect.poll(async () => ({
                machine: (await inkWidth(page, "[data-testid=host-machine]")) > 24,
                badge: (await inkWidth(page, "[data-testid=conversation-cassy]")) > 24,
                clear: !(await inkOverlaps(page, "[data-testid=conversation-cassy]", "[data-testid=conversation-header-actions]")),
              }), { message: `machine and badge are drawn clear of the actions at ${width}px in ${scheme}` }).toEqual({ machine: true, badge: true, clear: true });
              // cas-d289: the composer's controls and field each keep their own box; none draws over another.
              await expect.poll(() => composerOverlaps(page), { message: `composer controls overlap at ${width}px in ${scheme}` }).toEqual([]);
            }
          }
          await page.setViewportSize(viewport);
        }
        if (phone) {
          await expect.poll(() => page.getByTestId("host-machine").evaluate(machine => {
            const name = document.createRange();
            name.selectNode(machine.firstChild!);
            const visibleRight = Math.min(machine.getBoundingClientRect().right, machine.parentElement!.getBoundingClientRect().right);
            return name.getBoundingClientRect().right <= visibleRight + 0.5;
          })).toBe(true);
        }
        if (phone) await page.getByRole("button", { name: "Conversations", exact: true }).click();
        await expect(rowWord()).toHaveCount(0);
        await captureReload(page, "badges-clear", viewport.width);
        if (phone) await conversationRow(page).click();
      });
      await journey.stage("Open the header dropdown beside its button, then submit typed reload-cassy without chat", async () => {
        // On a phone the palette opens under the overflow toggle it was chosen from.
        const toggle = page.getByRole("button", { name: phone ? "More conversation actions" : "Supervisor commands", exact: true });
        await openCommands(page);
        const palette = commandPalette(page);
        await expect(commandButton(page, "mcp")).toContainText(/\S/);
        await expect(commandButton(page, "mcp")).toBeVisible();
        const [buttonBox, paletteBox] = await Promise.all([toggle.boundingBox(), palette.boundingBox()]);
        if (!buttonBox || !paletteBox) throw new Error("Supervisor command dropdown is not laid out");
        expect(paletteBox.y).toBeGreaterThanOrEqual(buttonBox.y + buttonBox.height);
        expect(paletteBox.y - buttonBox.y - buttonBox.height).toBeLessThan(24);
        expect(paletteBox.x).toBeGreaterThanOrEqual(0);
        expect(paletteBox.x + paletteBox.width).toBeLessThanOrEqual(viewport.width);
        await captureReload(page, "dropdown", viewport.width);
        await page.keyboard.press("Escape");
        await expect(toggle).toBeFocused();
        const input = composer(page);
        // cas-8c4f: /reload-cassy is the same semantic command as /mcp.
        await input.fill("/reload-cassy");
        await expect(commandButton(page, "mcp")).toContainText(/\S/);
        await input.press("Enter");
        await expect.poll(() => mutations().length).toBe(2);
        const request = mutations()[1].body as { client_ref: string; command: string };
        expect(request.command).toBe("mcp");
        expect(hub.sends).toHaveLength(0);
        // A second Enter must not reload again: the alias leaves the composer.
        await expect(input).toHaveValue("");
        const receipt = commandReceipts(page);
        await expect(receipt).toHaveAttribute("data-phase", "submitted");
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "observed", detail: "Cassy reloaded: PID 3303, version 9.99.2 (previous PID 2202).", output: "", interactive: false } } });
        await expect(toast(page, "PID 3303, version 9.99.2")).toBeVisible();
        await expect(receipt).toHaveCount(0);
        expect(mutations()).toHaveLength(2);
      });
    });
    test("HUB-J27 reload Cassy on a Codex supervisor only after confirming its restart", journeyPart, async ({ page, journey }) => {
      const machine: Machine = { ...ATLAS, sessions: [{ ...ATLAS.sessions[0]!, harness: "codex", mcp_version: "9.99.2", installed_version: "9.99.2", mcp_reload_needed: true, supervisor_build: { state: "restart_needed", version: "9.99.2" }, ws_port: 48101 }] };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
      await journey.stage("The Codex card names the restart before anything is sent", async () => {
        await journey.open();
        // The card asks in the words its supervisor's own command list carries, so that list has to have arrived (cas-fdec).
        await conversationRow(page).click();
        await hub.waitFor(() => hub.attaches.includes(PELICAN));
        await expect(page.getByRole("status", { name: "Connection", exact: true, includeHidden: true })).toHaveAttribute("data-phase", "live");
        if (phone) await page.getByRole("button", { name: "Conversations", exact: true }).click();
        await conversationList(page).getByRole("button", { name: "Reload Cassy", exact: true }).click();
        await expect(conversationList(page).getByRole("button", { name: "Restart and reload", exact: true })).toBeVisible();
        expect(mutations()).toHaveLength(0);
        // The question reads above its actions, and the confirming action is the primary one.
        const control = page.locator(".conversation-reload.confirming");
        const question = (await control.locator(".conversation-reload-receipt").boundingBox())!;
        const cancel = (await control.getByRole("button", { name: "Cancel", exact: true }).boundingBox())!;
        const restart = (await control.getByRole("button", { name: "Restart and reload", exact: true }).boundingBox())!;
        expect(question.y + question.height).toBeLessThanOrEqual(Math.min(cancel.y, restart.y));
        expect(restart.x).toBeGreaterThan(cancel.x);
        await expect(control.getByRole("button", { name: "Restart and reload", exact: true })).toHaveClass(/\bprimary\b/);
        await captureReload(page, "codex-confirm", viewport.width);
      });
      await journey.stage("Confirming sends one confirmed reload and shows the wait, then a mismatch names the next step", async () => {
        await conversationList(page).getByRole("button", { name: "Restart and reload", exact: true }).click();
        await expect.poll(() => mutations().length).toBe(1);
        const request = mutations()[0].body as { client_ref: string; command: string; confirmed: boolean };
        expect(request.command).toBe("mcp");
        expect(request.confirmed).toBe(true);
        const receipt = commandReceipts(page);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "submitted", detail: "Restarting the Codex supervisor on the installed build; workers keep running.", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "submitted");
        await expect(receipt.locator(".reload-wait")).toBeVisible();
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "unconfirmed", detail: "Cassy reconnected but runs 9.99.2 (c140f3f), not the installed 9.99.2 (d140f3f). Check which cas is first on PATH, then Reload Cassy again.", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "unconfirmed");
        await expect(receipt.locator(".reload-wait")).toHaveCount(0);
        await captureReload(page, "codex-mismatch", viewport.width);
        expect(hub.sends).toHaveLength(0);
      });
      await journey.stage("A verified current build clears a card's restart confirmation on catalog refresh", async () => {
        if (phone) await page.getByRole("button", { name: "Conversations", exact: true }).click();
        const list = conversationList(page);
        await expect(conversationRow(page).getByTestId("conversation-word")).toBeVisible();
        await list.getByRole("button", { name: "Reload Cassy", exact: true }).click();
        const restart = list.getByRole("button", { name: "Restart and reload", exact: true });
        await expect(restart).toBeVisible();

        // The verified backend is current even while the old front leaves the flag set.
        machine.sessions[0]!.supervisor_build = { state: "current", version: "9.99.2" };
        await hub.emitMachineEvent(machine.id, "fleet_changed", PELICAN);
        await expect(conversationRow(page).getByTestId("conversation-word")).toHaveCount(0);
        await expect(restart).toBeHidden();
        await expect(list.getByRole("button", { name: /^(Reload Cassy|Cancel)$/ })).toHaveCount(0);
        expect(mutations()).toHaveLength(1);
        if (phone) await conversationRow(page).click();
      });
      const reload = page.locator('[data-command-confirm="mcp"]');
      if (phone) await journey.stage("Escape dismisses a header confirmation and returns to the Commands toggle", async () => {
        await openCommands(page); await commandButton(page, "mcp").click();
        await expect(reload).toBeVisible();
        await expect(reload.locator("xpath=ancestor::dialog[@open]")).toHaveCount(1);
        await page.keyboard.press("Escape");
        await expect(reload).toHaveCount(0);
        expect(mutations()).toHaveLength(1);
      });
      await journey.stage("Typed Reload Cassy keeps its focused action when the session list changes", async () => {
        hub.releaseOwnLease(PELICAN);
        await page.reload();
        const input = composer(page);
        await input.fill("/reload-cassy");
        await expect(commandButton(page, "mcp")).toBeVisible();
        await input.press("Enter");
        await expect(reload).toBeVisible();
        await page.keyboard.press("Tab");
        await expect(reload).toBeFocused();
        const peer = { ...machine.sessions[0]!, name: "calm-wren-2", supervisor: "calm-wren-2", project_dir: "/projects/peer-project", workers: [], ws_port: 48102, started_at: journeyStamp(-30_000) };
        machine.sessions.push(peer);
        await hub.announceCatalog(machine.id, { added: [peer.name] });
        const navigation = page.getByRole("navigation", { name: "Choose a supervisor", includeHidden: true });
        const peerRow = navigation.getByRole("button", { name: /^peer-project on /, includeHidden: true });
        await expect(peerRow).toHaveCount(1);
        await expect(reload).toBeFocused();
        await captureReload(page, "typed-confirm-after-catalog", viewport.width);
        await reload.hover();
        await page.mouse.down();
        const arriving = { ...peer, name: "bright-robin-3", supervisor: "bright-robin-3", project_dir: "/projects/arriving-project", ws_port: 48103, started_at: journeyStamp(-10_000) };
        machine.sessions.push(arriving);
        await hub.announceCatalog(machine.id, { added: [arriving.name] });
        await expect(navigation.getByRole("button", { name: /^arriving-project on /, includeHidden: true })).toHaveCount(1);
        expect(mutations()).toHaveLength(1);
        const leaseTake = hub.holdNextLeaseTake(PELICAN);
        try {
          await page.mouse.up();
          await leaseTake.started;
          const incoming = { ...peer, name: "settled-swift-4", supervisor: "settled-swift-4", project_dir: "/projects/incoming-project", ws_port: 48104, started_at: journeyStamp() };
          machine.sessions.push(incoming);
          await hub.announceCatalog(machine.id, { added: [incoming.name] });
          await expect(navigation.getByRole("button", { name: /^incoming-project on /, includeHidden: true })).toHaveCount(1);
        } finally {
          leaseTake.release();
        }
        await expect.poll(() => mutations().length).toBe(2);
        expect(mutations()[1].body).toMatchObject({ command: "mcp", confirmed: true });
        await expect(input).toHaveValue("");
        await expect(input).toBeFocused();
        expect(hub.sends).toHaveLength(0);
      });
      await journey.stage("A refused take names the pane controller without sending Reload", async () => {
        hub.holdLease(PELICAN, "Studio iPad");
        await page.reload();
        const input = composer(page);
        await expect(input).toHaveValue("");
        await input.fill("/reload-cassy");
        await expect(commandButton(page, "mcp")).toBeVisible();
        await input.press("Enter");
        await reload.click();
        await expect(commandPalette(page).getByRole("status")).toContainText("Studio iPad");
        await openCommands(page);
        await expect(page.locator("#conversation-commands")).toHaveAttribute("aria-expanded", "true");
        await expect(commandButton(page, "mcp")).toBeVisible();
        await expect(input).toHaveValue("/reload-cassy");
        expect(mutations()).toHaveLength(2);
        await captureReload(page, "codex-refused-then-commands", viewport.width);
      });
    });
    test("HUB-J27 dismiss reload refusal and resolve a later observed receipt", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      await journey.stage("Dismiss a refused busy reload without sending chat or retrying it", async () => {
        await journey.open();
        await conversationRow(page).click();
        await composer(page).fill("/mcp");
        // Until the session reports command support the palette says so and
        // Send runs nothing; wait for the command to be offered, as a user would.
        await expect(commandButton(page, "mcp")).toBeVisible();
        await sendButton(page).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommand").length).toBe(1);
        const request = hub.frames.find(frame => frame.kind === "SupervisorCommand")!.body as { client_ref: string };
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "refused", detail: "The supervisor is busy or its empty prompt is not confirmed. Wait until its turn ends.", output: "", interactive: false } } });
        const receipt = commandReceipts(page);
        await expect(receipt).toHaveAttribute("data-phase", "refused");
        await receipt.getByRole("button", { name: "Dismiss command status" }).click();
        await expect(receipt).toHaveCount(0);
        expect(hub.sends).toHaveLength(0);
        expect(hub.frames.filter(frame => frame.kind === "SupervisorCommand")).toHaveLength(1);
      });
      await journey.stage("A later queued reload resolves and leaves no stale busy panel", async () => {
        await composer(page).fill("/mcp");
        await sendButton(page).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommand").length).toBe(2);
        const request = hub.frames.filter(frame => frame.kind === "SupervisorCommand")[1].body as { client_ref: string };
        const receipt = commandReceipts(page);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "queued", detail: "Reload queued for the end of this turn.", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "queued");
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "mcp", phase: "observed", detail: "Cassy reloaded: PID 2202, version 9.99.2.", output: "", interactive: false } } });
        await expect(toast(page, "Cassy reloaded: PID 2202")).toBeVisible();
        await expect(receipt).toHaveCount(0);
        expect(hub.sends).toHaveLength(0);
      });
    });
    // cas-fdec: Grok and agy list Reload Cassy in the Commands menu, so the list row offers it too, asking the same question.
    for (const harness of ["grok", "agy"] as const) {
      test(`HUB-J27 reload Cassy from the list row of a ${harness} supervisor, asked as the Commands menu asks`, journeyPart, async ({ page, journey }) => {
        const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness, mcp_version: "9.99.1", installed_version: "9.99.2", mcp_reload_needed: true })) };
        const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
        const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
        const reload = conversationList(page).getByRole("button", { name: "Reload Cassy", exact: true });
        const asked = () => page.getByRole("alertdialog").locator("p");
        const cancel = () => page.getByRole("alertdialog").getByRole("button", { name: "Cancel", exact: true }).click();
        let question = "";
        await journey.stage("An unopened row offers Reload, and opening it asks the supervisor's own question", async () => {
          await journey.open();
          await expect(reload).toBeEnabled();
          await expect(conversationList(page).getByText(/requires Claude Code or Codex/)).toHaveCount(0);
          await reload.click();
          await expect(asked()).toBeVisible();
          question = (await asked().textContent())!;
          expect(question).toMatch(/\S/);
          expect(mutations()).toHaveLength(0);
          await cancel();
          await expect(asked()).toHaveCount(0);
        });
        await journey.stage("The Commands menu asks the same question", async () => {
          await openCommands(page); await commandButton(page, "mcp").click();
          await expect(asked()).toHaveText(question);
          await cancel();
        });
        await journey.stage("Once opened, the row asks it itself and sends one confirmed reload", async () => {
          if (phone) await page.getByRole("button", { name: "Conversations", exact: true }).click();
          await reload.click();
          await expect(conversationList(page).locator(".conversation-reload-receipt")).toHaveText(question);
          expect(mutations()).toHaveLength(0);
          await conversationList(page).getByRole("button", { name: "Restart and reload", exact: true }).click();
          await expect.poll(() => mutations().length).toBe(1);
          expect(mutations()[0].body).toMatchObject({ command: "mcp", confirmed: true });
          expect(hub.sends).toHaveLength(0);
        });
      });
    }
    test("HUB-J27 a ! line runs in Claude's shell mode and its output stays on a card (cas-4039)", journeyPart, async ({ page, journey }) => {
      // cas-9ad9: the header's model and usage pills shorten the thread, and a dozen turns already scroll it, so
      // the card lands under a thread that is following its tail.
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const, ...currentModel("claude"), usage: sessionUsage("claude") })) };
      const replies = Array.from({ length: 12 }, (_, index) => ({ notification_id: index + 1, reply_to: null, message: `Turn ${index + 1}: the build is green.`, summary: "", device_id: "journey-device", kind: "answer", at: journeyStamp((index - 12) * 60_000) }));
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN], history: { [PELICAN]: [{ has_earlier: false, messages: [], replies }] } });
      const input = composer(page);
      const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
      let ref = "";
      await journey.stage("Send ! echo hi as one shell command, not as a message", async () => {
        await journey.open();
        await conversationRow(page).click();
        // cas-b8cc: until the conversation starts attaching (its status and lease load first) the header shows the
        // machine's Live, and only the session's welcome offers commands. Wait for the attach, then its Live.
        await hub.waitFor(() => hub.attaches.includes(PELICAN));
        await expect(page.getByRole("status", { name: "Connection", exact: true, includeHidden: true })).toHaveAttribute("data-phase", "live");
        expect(await page.getByTestId("conversation-thread").evaluate(thread => thread.scrollHeight > thread.clientHeight)).toBe(true);
        await input.fill("! echo hi");
        await input.press("Enter");
        await expect.poll(() => mutations().length).toBe(1);
        const request = mutations()[0].body as { client_ref: string; command: string; confirmed: boolean; input: string };
        expect(request).toMatchObject({ command: "shell", confirmed: false, input: "echo hi" });
        ref = request.client_ref;
        await expect(input).toHaveValue("");
        await expect(commandReceipts(page)).toHaveAttribute("data-phase", "submitted");
        expect(hub.sends).toHaveLength(0);
      });
      await journey.stage("Read the command's output on a card that stays open", async () => {
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: ref, command: "shell", phase: "observed", detail: "The harness ran the shell command. Its output is below.", output: "hi\n<untrusted>", interactive: false } } });
        const receipt = commandReceipts(page);
        await expect(receipt).toHaveAttribute("data-phase", "observed");
        await expect(receipt).toContainText("! command · Observed");
        await expect(receipt.getByRole("group")).toContainText("<untrusted>");
        await expect(receipt.locator("pre")).toBeVisible();
        // cas-9ad9: the card follows the thread's tail like a new message does.
        await expect.poll(() => receiptInView(page)).toBe(true);
        await expect(page.getByRole("button", { name: "Jump to latest" })).toBeHidden();
        expect(mutations()).toHaveLength(1);
        expect(hub.sends).toHaveLength(0);
      });
    });
    test("HUB-J27 run a supervisor command and read its actual outcome", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "codex" as const })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      const input = composer(page);
      const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
      let ref = "";
      await journey.stage("Choose Compact from the slash palette with the keyboard", async () => {
        // Type before the conversation's socket is live: the palette lists the
        // command the moment it connects, without the text changing.
        const releaseAttach = hub.holdAttach(PELICAN);
        await journey.open();
        await conversationRow(page).click();
        await expect(page.getByRole("button", { name: phone ? "More conversation actions" : "Supervisor commands", exact: true })).toBeVisible();
        await input.fill("/com");
        await expect(commandPalette(page)).toBeVisible();
        await expect(commandButtons(page)).toHaveCount(0);
        releaseAttach();
        await expect(commandButtons(page)).toHaveCount(1);
        await expect(input).toHaveAttribute("aria-expanded", "true");
        await input.press("ArrowDown");
        await page.keyboard.press("Escape");
        await expect(input).toBeFocused();
        await expect(input).toHaveAttribute("aria-expanded", "false");
        await input.press("Backspace");
        await input.press("m");
        await input.press("ArrowDown");
        await expect(commandButton(page, "compact")).toBeFocused();
        await page.keyboard.press("Enter");
        await expect.poll(() => mutations().length).toBe(1);
        const request = mutations()[0].body as { client_ref: string; command: string; confirmed: boolean };
        expect(request.command).toBe("compact"); ref = request.client_ref;
        await expect(commandReceipts(page)).toHaveAttribute("data-phase", "submitted");
        expect(hub.sends).toHaveLength(0);
        await expect(input).toBeFocused();
        expect(await page.evaluate(() => {
          const days: Record<string, Record<string, number>> = JSON.parse(localStorage.getItem("commander.usage.v1") ?? "{}").days ?? {};
          return Object.values(days).reduce((sum, day) => sum + (day["supervisor.command"] ?? 0), 0);
        })).toBe(1);
      });
      await journey.stage("Read the observed native result without resending the command", async () => {
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: ref, command: "compact", phase: "observed", detail: "Compacted the conversation.", output: "", interactive: false } } });
        await expect(toast(page, "Compacted the conversation.")).toBeVisible();
        await expect(commandReceipts(page)).toHaveCount(0);
        expect(mutations()).toHaveLength(1);
      });
      await journey.stage("Refuse a ! line before sending, naming a harness with no shell mode (cas-4039)", async () => {
        await input.fill("! echo hi");
        // Until the supervisor's welcome says it takes commands, Enter says so
        // and sends nothing. The header turns Live right after the welcome, so
        // wait for it, as a user would (the "/" tests wait for the palette).
        await expect(page.getByRole("status", { name: "Connection", exact: true, includeHidden: true })).toHaveAttribute("data-phase", "live");
        await input.press("Enter");
        await expect(commandPalette(page).getByRole("status")).toContainText("This supervisor runs codex");
        await expect(input).toHaveValue("! echo hi");
        expect(mutations()).toHaveLength(1);
        expect(hub.sends).toHaveLength(0);
        await input.fill("");
      });
      await journey.stage("Send pasted paths and unknown slash text as messages (cas-62ea)", async () => {
        const messages = ["/home/pippenz/notes.md", "/mnt/notes.md review this", "/shell whoami", "//usage"];
        for (const [index, text] of messages.entries()) {
          await input.fill(text);
          await expect(commandPalette(page)).toBeHidden();
          if (index % 2 === 0) await input.press("Enter");
          else await sendButton(page).click();
          await expect.poll(() => hub.sends.length).toBe(index + 1);
          expect(hub.sends[index].text).toBe(text);
          await expect(input).toHaveValue("");
        }
        expect(mutations()).toHaveLength(1);
      });
      await journey.stage("Open Model from its typed token, then submit an exact Compact token (cas-62ea)", async () => {
        await input.fill("/model");
        await sendButton(page).click();
        await expect(page.getByRole("region", { name: "Model", exact: true })).toBeVisible();
        expect(mutations()).toHaveLength(1);
        await page.keyboard.press("Escape");
        await input.fill("/compact");
        await sendButton(page).click();
        await expect.poll(() => mutations().length).toBe(2);
        const request = mutations()[1].body as { client_ref: string; command: string };
        expect(request.command).toBe("compact");
        expect(hub.sends).toHaveLength(4);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "compact", phase: "observed", detail: "Compacted again.", output: "", interactive: false } } });
        await expect(toast(page, "Compacted again.")).toBeVisible();
      });
      await journey.stage("Cancel Finish by keyboard from a right-aligned confirmation (cas-c009)", async () => {
        await input.fill("/finish"); await input.press("Enter");
        const dialog = page.getByRole("alertdialog", { name: "the cas-src supervisor" });
        const cancel = dialog.getByRole("button", { name: "Cancel", exact: true });
        const finish = dialog.getByRole("button", { name: "Finish", exact: true });
        await expect(cancel).toBeFocused();
        const [sheet, left, right] = await Promise.all([dialog.boundingBox(), cancel.boundingBox(), finish.boundingBox()]);
        if (!sheet || !left || !right) throw new Error("confirmation is not laid out");
        if (viewport.width > 500) {
          // Content-width actions side by side, primary last at the right edge.
          expect(Math.abs(left.y - right.y)).toBeLessThan(2);
          expect(right.x).toBeGreaterThan(left.x + left.width);
          expect(sheet.x + sheet.width - (right.x + right.width)).toBeLessThan(24);
          expect(left.width + right.width).toBeLessThan(sheet.width / 2);
        } else {
          // A phone stacks full-width actions, the primary above Cancel.
          expect(right.y + right.height).toBeLessThanOrEqual(left.y + 1);
          expect(left.width).toBeGreaterThan(sheet.width * 0.8);
        }
        await page.keyboard.press("Tab");
        await expect(finish).toBeFocused();
        await page.keyboard.press("Shift+Tab");
        await expect(cancel).toBeFocused();
        await page.keyboard.press("Escape");
        await expect(dialog).toBeHidden();
        await expect(input).toBeFocused();
        await expect(input).toHaveValue("/finish");
        await input.fill("");
        expect(mutations()).toHaveLength(2);
      });
      await journey.stage("Finish keeps polling after a refused Cancel, then its reply reaches the conversation (cas-5b23)", async () => {
        await input.fill("/finish"); await input.press("Enter");
        await page.getByRole("alertdialog").getByRole("button", { name: "Finish", exact: true }).click();
        await expect.poll(() => mutations().length).toBe(3);
        const request = mutations()[2].body as { client_ref: string; command: string; confirmed: boolean };
        expect(request).toMatchObject({ command: "finish", confirmed: true });
        const receipt = commandReceipts(page).filter({ hasText: "/finish" });
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "queued", detail: "Finish is queued until the supervisor's current turn ends and its prompt is empty. Nothing has been typed yet.", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "queued");
        await expect(receipt).toContainText("Nothing has been typed yet");
        expect(mutations()).toHaveLength(3);
        await receipt.getByRole("button", { name: "Dismiss command status" }).click();
        await expect.poll(() => hub.frames.filter(frame => frame.kind === "SupervisorCommandCancel").length).toBe(1);
        const cancelFailure = "supervisor command failed: already submitted";
        hub.send(PELICAN, { Error: { client_ref: request.client_ref, message: cancelFailure } });
        // The daemon's error payload must reach the row before counting polls.
        await expect(receipt.getByRole("paragraph")).toHaveText(cancelFailure);
        const statusReads = () => hub.frames.filter(frame => frame.kind === "SupervisorCommandStatus" && (frame.body as { client_ref: string }).client_ref === request.client_ref).length;
        const before = statusReads();
        await expect.poll(statusReads).toBeGreaterThan(before);
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "submitted", detail: "Command submitted; harness execution is not confirmed yet.", output: "", interactive: false } } });
        await expect(receipt).toHaveAttribute("data-phase", "submitted");
        hub.send(PELICAN, { OperatorReply: { notification_id: 88001, reply_to: null, message: "Handoff saved and background monitor stopped.", summary: "Finish reply", device_id: "journey-device", kind: "answer", session: PELICAN } });
        await expect(conversationLog(page)).toContainText("Handoff saved and background monitor stopped.");
        hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "finish", phase: "observed", detail: "The harness completed the Finish request. Review its reply for the wrap-up result; this does not imply the session exited.", output: "", interactive: false } } });
        await expect(toast(page, "The harness completed the Finish request.")).toBeVisible();
        await expect(receipt).toHaveCount(0);
        expect(mutations()).toHaveLength(3);
      });
      await journey.stage("Cancel Clear, then confirm Exit for the named supervisor", async () => {
        await openCommands(page);
        await commandButton(page, "clear").click();
        const dialog = page.getByRole("alertdialog");
        await expect(dialog).toContainText("cas-src");
        const clearConsequence = await dialog.getByRole("paragraph").innerText();
        expect(clearConsequence).toMatch(/default model/);
        await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
        expect(mutations()).toHaveLength(3);
        // Cancel hands focus back to the control that opened the confirmation.
        await expect(page.getByRole("button", { name: phone ? "More conversation actions" : "Supervisor commands", exact: true })).toBeFocused();
        await input.fill("/exit"); await input.press("Enter");
        await expect(dialog).toBeVisible();
        // Exit states its own consequence (not Clear's), and the dialog is described by it.
        const exitConsequence = dialog.getByRole("paragraph");
        await expect(exitConsequence).toHaveText(/\S/);
        expect(await exitConsequence.innerText()).not.toBe(clearConsequence);
        await expect(dialog).toHaveAccessibleDescription(await exitConsequence.innerText());
        await expect(dialog).toContainText("cas-src");
        await expect(dialog.getByRole("button", { name: "Exit", exact: true })).toBeVisible();
        await expect(dialog.getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
        await page.keyboard.press("ArrowRight");
        await expect(dialog.getByRole("button", { name: "Exit", exact: true })).toBeFocused();
        await page.keyboard.press("ArrowLeft");
        await expect(dialog.getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
        await page.keyboard.press("Tab");
        await expect(dialog.getByRole("button", { name: "Exit", exact: true })).toBeFocused();
        await page.keyboard.press("Enter");
        await expect.poll(() => mutations().length).toBe(4);
        expect(mutations()[3].body).toMatchObject({ command: "exit", confirmed: true });
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(viewport.width);
      });
      await journey.stage("Remove the stopped session after Exit without claiming an unobserved command result", async () => {
        const request = mutations()[3].body as { client_ref: string };
        const receipt = commandReceipts(page).filter({ hasText: "/exit" });
        hub.send(PELICAN, { Error: { client_ref: request.client_ref, message: "The session's daemon connection is reconnecting, so the message was not sent. Retry once the session is live again." } });
        await expect(receipt).toHaveAttribute("data-phase", "unconfirmed");
        const session = machine.sessions[0]!;
        const endedAt = journeyStamp();
        session.ended = { at: endedAt, reason: "prompt_input_exit", workers_stopped: [...session.workers], worker_states: ["young-otter-14: tasks=unknown; dirty_files=unknown; unpushed_commits=unknown (registration unavailable); stopped; recovered_tasks=0"], orphans: [], unverified: [] };
        session.liveness = "stale_metadata"; session.workers = [];
        session.ws_port = null;
        session.machine_online = false;
        session.last_activity_at = endedAt;
        session.last_activity = "Session ended";
        await hub.announceCatalog(machine.id);
        await expect(conversationRow(page)).toHaveCount(0);
        await expect(composer(page)).toBeHidden();
        // No banner reports the stopped session's machine connection as lost.
        await expect(page.getByRole("status").filter({ hasText: machine.label })).toHaveCount(0);
        // The catalog's stop removes navigation, without inferring harness
        // execution from a missing row or displaying an endless command retry.
        expect(mutations()).toHaveLength(4);
      });
    });
    const control = (page: Page, kind: "model" | "usage") => page.locator(phone ? `#conversation-${kind}-row` : `#conversation-${kind}-pill`);
    const openControl = async (page: Page, kind: "model" | "usage") => {
      if (phone) await page.getByRole("button", { name: "More conversation actions", exact: true }).click();
      await control(page, kind).click();
    };
    for (const harness of CONTROL_CASES) {
      test(`HUB-J27 ${harness.harness}: pick a model and read usage from the header`, journeyPart, async ({ page, journey }) => {
        // The Codex header is a loaded one: its build badge shares the machine line with the pills.
        const loaded = harness.harness === "codex" ? { mcp_version: "9.99.2", mcp_loaded_at: "2026-11-23T22:44:00Z" } : {};
        const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: harness.harness, ...currentModel(harness.harness), usage: sessionUsage(harness.harness), ...loaded })) };
        const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
        const mutations = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
        const panel = (name: "Model" | "Usage") => page.getByRole("region", { name, exact: true });
        await journey.stage("Read the model and usage controls where the viewport keeps them", async () => {
          await journey.open();
          await conversationRow(page).click();
          await expect(control(page, "model")).toBeAttached();
          if (phone) {
            await page.getByRole("button", { name: "More conversation actions", exact: true }).click();
            const rows = page.locator("#conversation-more-menu button:visible");
            await expect(rows.nth(0)).toHaveAttribute("id", "conversation-model-row");
            await expect(rows.nth(1)).toHaveAttribute("id", "conversation-usage-row");
            await expect(page.locator("#conversation-model-pill")).toBeHidden();
            await page.keyboard.press("Escape");
          } else {
            const [model, usage] = await Promise.all([page.locator("#conversation-model-pill").boundingBox(), page.locator("#conversation-usage-pill").boundingBox()]);
            expect(usage!.x >= model!.x + model!.width - 1 || usage!.y >= model!.y + model!.height - 1).toBe(true);
          }
          await expect(control(page, "usage")).toHaveAttribute("aria-label", `Usage: ${harness.pill}`);
          await captureReload(page, `controls-${harness.harness}-header`, viewport.width);
        });
        await journey.stage("Pick by keyboard and by tap; one command per pick, the harness's own line back", async () => {
          let first = true;
          for (const tap of harness.taps) {
            const before = mutations().length;
            await openControl(page, "model");
            const region = panel("Model");
            await expect(region.locator('[data-pick="model"][aria-current="true"]')).toHaveCount(1);
            await expect(region.locator(".controls-scope")).toContainText(harness.scope);
            if (first) {
              await captureReload(page, `controls-${harness.harness}-model`, viewport.width);
              await expect(region.locator('[aria-current="true"]').first()).toBeFocused();
              await page.keyboard.press("ArrowDown");
              await expect(region.locator(tap.target)).toBeFocused();
              await page.keyboard.press("Enter");
            } else await region.locator(tap.target).click();
            first = false;
            await expect.poll(() => mutations().length).toBe(before + 1);
            const sent = mutations().at(-1)!.body as { command: string; confirmed: boolean; model: unknown };
            expect(sent).toMatchObject({ command: "model", confirmed: false });
            expect(sent.model).toEqual(tap.payload);
            await expect(region).toBeHidden();
            if (tap.refused) {
              const receipt = commandReceipts(page).filter({ hasText: "Not changed" });
              await expect(receipt).toHaveAttribute("data-phase", "rejected");
              await expect(receipt).toContainText("unavailable");
              await captureReload(page, `controls-${harness.harness}-not-changed`, viewport.width);
              await receipt.getByRole("button", { name: "Dismiss command status" }).click();
              await expect(receipt).toHaveCount(0);
            } else await expect(toast(page, modelReceipt(harness.harness, tap.payload).detail)).toBeVisible();
          }
          expect(hub.sends).toHaveLength(0);
        });
        await journey.stage("Escape returns focus to the control that opened the picker", async () => {
          await openControl(page, "model");
          await expect(panel("Model")).toBeVisible();
          await page.keyboard.press("Escape");
          await expect(panel("Model")).toBeHidden();
          await expect(page.locator(phone ? "#conversation-more" : "#conversation-model-pill")).toBeFocused();
        });
        await journey.stage("Read each usage window with its Eastern reset and source", async () => {
          await openControl(page, "usage");
          const region = panel("Usage");
          await expect(region.locator(".meter")).toHaveCount(harness.windows);
          await expect(region.locator(".meter").first()).toContainText(/resets .* ET/);
          await expect(region.locator(".controls-read")).toContainText(/^Read .* ET from /);
          const own = viewport.width === 390 ? "dark" : "light";
          for (const scheme of [own === "dark" ? "light" : "dark", own] as const) {
            await page.emulateMedia({ colorScheme: scheme });
            if (scheme !== own) await captureReload(page, `controls-${harness.harness}-usage-${scheme}`, viewport.width);
          }
          await captureReload(page, `controls-${harness.harness}-usage`, viewport.width);
          const count = mutations().length;
          if (harness.harness === "grok") {
            await region.getByRole("button", { name: "Read from Grok", exact: true }).click();
            await expect.poll(() => mutations().length).toBe(count + 1);
            const request = mutations().at(-1)!.body as { client_ref: string; command: string };
            expect(request.command).toBe("usage");
            hub.send(PELICAN, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref: request.client_ref, command: "usage", phase: "observed", detail: "Usage displayed by the supervisor's harness.", output: "Weekly limit: 0% used\n<untrusted>", interactive: false } } });
            const receipt = commandReceipts(page);
            await expect(receipt).toHaveAttribute("data-phase", "observed");
            await receipt.getByText("Harness output", { exact: true }).click();
            await expect(receipt.getByRole("group")).toContainText("<untrusted>");
          } else {
            await expect(region.getByRole("button", { name: "Refresh", exact: true })).toBeVisible();
            expect(mutations()).toHaveLength(count);
            if (harness.harness === "agy") {
              await page.getByTestId("conversation-heading").getByRole("heading", { level: 1 }).click();
              await expect(region).toBeHidden();
            }
          }
        });
        await journey.stage("The Commands menu lists Usage beside the pill's numbers and opens the same card", async () => {
          const region = panel("Usage");
          if (await region.isVisible()) await page.keyboard.press("Escape");
          await expect(region).toBeHidden();
          const count = mutations().length;
          await openCommands(page);
          const usage = commandButton(page, "usage");
          await expect(usage).not.toHaveAttribute("aria-disabled", "true");
          await expect(usage).not.toContainText("Unavailable");
          await captureReload(page, `controls-${harness.harness}-commands`, viewport.width);
          await usage.click();
          await expect(region).toBeVisible();
          await expect(region.locator(".meter")).toHaveCount(harness.windows);
          await expect(control(page, "usage")).toHaveAttribute("aria-label", `Usage: ${harness.pill}`);
          if (harness.harness === "agy") {
            const refresh = region.getByRole("button", { name: "Refresh", exact: true });
            await expect(refresh).toBeFocused();
            const session = machine.sessions.find(item => item.name === PELICAN)!;
            session.usage = { ...session.usage!, source: "Antigravity's refreshed account reading" };
            await hub.announceCatalog(machine.id, { added: [PELICAN] });
            await expect(region.getByText(/from Antigravity's refreshed account reading/)).toBeVisible();
            await expect(region.locator(".meter")).toHaveCount(harness.windows);
            await expect(refresh).toBeFocused();
            await page.keyboard.press("Escape");
            await expect(region).toBeHidden();
            await expect(page.locator(phone ? "#conversation-more" : "#conversation-usage-pill")).toBeFocused();
          }
          expect(mutations()).toHaveLength(count);
        });
        // cas-c4bbb3f7: one pixel of width (1418 to 1419) brought the actions' words back, which cost a row and the
        // session name; at 1262 the actions came back beside the identity and stacked the pills, a row taller; the
        // machine sat 14px above the pills beside it; and a 480px-tall window kept both pills as tab stops inside a
        // clipped line. The rail's grip widened the pane with no refit, and a card open while the window shrank kept
        // hanging from its hidden pill.
        if (!phone && harness.harness === "codex") await journey.stage("Resize the window: the header keeps its session, its line and a visible way to Usage", async () => {
          if (await panel("Usage").isVisible()) await page.keyboard.press("Escape");
          const heading = page.getByTestId("conversation-heading");
          const session = page.getByTestId("conversation-identity").getByTestId("codename");
          const laidOut = () => page.evaluate(() => new Promise<void>(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))));
          const textCentre = (selector: string) => page.locator(selector).evaluate(el => {
            const range = document.createRange(); range.selectNodeContents(el);
            const box = range.getBoundingClientRect();
            return box.top + box.height / 2;
          });
          const focusDrawn = () => page.evaluate(() => {
            const el = document.activeElement!, box = el.getBoundingClientRect();
            const hit = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
            return box.width > 1 && box.height > 1 && !!hit && el.contains(hit);
          });
          for (const scheme of ["dark", "light"] as const) {
            await page.emulateMedia({ colorScheme: scheme });
            let rows = Infinity;
            for (const width of [1240, 1280, 1366, 1418, 1419, 1536, 1920]) {
              await page.setViewportSize({ width, height: 800 });
              await laidOut();
              await expect.poll(async () => ({
                session: await session.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().width > 24),
                noTaller: (await heading.boundingBox())!.height <= rows,
              }), { message: `a wider header keeps the session name and adds no row at ${width}px in ${scheme}` }).toEqual({ session: true, noTaller: true });
              rows = (await heading.boundingBox())!.height;
            }
            // Wide enough for everything: the words are back on the actions, and the line shares one centre.
            await expect(page.locator("#conversation-raw-output .action-label")).toBeVisible();
            const centres = await Promise.all(["#conversation-model-pill .pill-text", "#conversation-usage-pill .pill-text", "[data-testid=host-machine]", "[data-testid=conversation-identity] [data-testid=codename]", "[data-testid=conversation-cassy]"].map(textCentre));
            expect(Math.max(...centres) - Math.min(...centres), `model, usage, machine, session and version share a centre line in ${scheme}: ${centres.join(", ")}`).toBeLessThanOrEqual(2);
            // The rail's grip widens the pane with no window resize: the same promise holds in the frame that drew
            // it, not once a later catalog read happens to refit the header.
            await page.setViewportSize({ width: 1418, height: 800 });
            await laidOut();
            const grip = page.getByRole("separator", { name: "Resize tasks and progress" });
            await grip.focus();
            rows = (await heading.boundingBox())!.height;
            for (const key of ["ArrowRight", "ArrowRight", "ArrowRight", "ArrowLeft", "ArrowLeft", "ArrowLeft"]) {
              const pane = (await heading.boundingBox())!.width;
              await page.keyboard.press(key);
              await laidOut();
              const now = (await heading.boundingBox())!;
              expect({
                resized: now.width !== pane,
                session: await session.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().width > 24),
                noTaller: key === "ArrowLeft" || now.height <= rows,
              }, `the grip's ${key} resizes the pane, keeps the session name and adds no row to a wider header in ${scheme}`).toEqual({ resized: true, session: true, noTaller: true });
              rows = now.height;
            }
            const raw = page.getByRole("button", { name: "Raw output", exact: true });
            const commands = page.getByRole("button", { name: "Supervisor commands", exact: true });
            const underCommands = async (name: "Model" | "Usage") => {
              const [card, toggle] = [(await panel(name).boundingBox())!, (await commands.boundingBox())!];
              return card.y >= toggle.y + toggle.height && card.y + card.height <= 480 && card.x + card.width <= 1280 && card.x + card.width > toggle.x;
            };
            // A card that is open when the window gets short follows to the control that is still drawn, at once.
            await page.setViewportSize({ width: 1280, height: 800 });
            await laidOut();
            await page.locator("#conversation-usage-pill").click();
            await expect(panel("Usage").locator(".meter")).toHaveCount(harness.windows);
            await page.setViewportSize({ width: 1280, height: 480 });
            await laidOut();
            await expect(page.locator("#conversation-model-pill")).toBeHidden();
            await expect(page.locator("#conversation-usage-pill")).toBeHidden();
            expect(await underCommands("Usage"), `the open usage card moves under Supervisor commands in ${scheme}`).toBe(true);
            await page.keyboard.press("Escape");
            await expect(panel("Usage")).toBeHidden();
            await expect(commands).toBeFocused();
            await raw.focus();
            await page.keyboard.press("Shift+Tab");
            expect(await focusDrawn(), `the stop before Raw output is a control on screen in ${scheme}`).toBe(true);
            await page.keyboard.press("Tab");
            await expect(raw).toBeFocused();
            await page.keyboard.press("Tab");
            expect(await focusDrawn(), `Interrupt is on screen in ${scheme}`).toBe(true);
            await page.keyboard.press("Tab");
            await expect(commands).toBeFocused();
            await page.keyboard.press("Tab");
            await expect(page.getByRole("button", { name: "Show work", exact: true })).toBeFocused();
            expect(await focusDrawn(), `Show work is on screen in ${scheme}`).toBe(true);
            await page.keyboard.press("Shift+Tab");
            await expect(commands).toBeFocused();
            for (const [name, id] of [["Model", "model"], ["Usage", "usage"]] as const) {
              await page.keyboard.press("Enter");
              await expect(commandButton(page, "model")).toBeFocused();
              if (id === "usage") await page.keyboard.press("ArrowDown");
              await expect(commandButton(page, id)).toBeFocused();
              await page.keyboard.press("Enter");
              await expect(panel(name)).toBeVisible();
              if (id === "usage") await expect(panel("Usage").locator(".meter")).toHaveCount(harness.windows);
              else await expect(panel("Model").locator('[aria-current="true"]').first()).toBeFocused();
              await expect.poll(() => underCommands(name), { message: `the ${id} card opens under Supervisor commands, inside the window, in ${scheme}` }).toBe(true);
              await page.keyboard.press("Escape");
              await expect(panel(name)).toBeHidden();
              await expect(commands).toBeFocused();
            }
          }
          await page.setViewportSize(viewport);
        });
      });
    }
    test("HUB-J27 OpenCode offers its own commands and names what it lacks", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "opencode" as const, usage: { source: "OpenCode's session record", windows: [{ name: "Context", used_percent: 20, resets_at: null }] } })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      await journey.stage("Read OpenCode's list, with no model control", async () => {
        await journey.open();
        await conversationRow(page).click();
        await expect(page.locator(".conversation-model")).toContainText("OpenCode");
        await hub.waitFor(() => hub.attaches.includes(PELICAN));
        await openCommands(page);
        for (const id of ["usage", "compact", "mcp", "rewind", "finish", "standby", "exit", "shell"]) await expect(commandButton(page, id)).not.toHaveAttribute("aria-disabled", "true");
        for (const id of ["model", "clear"]) {
          await expect(commandButton(page, id)).toHaveAttribute("aria-disabled", "true");
          await expect(commandButton(page, id)).toContainText("Unavailable");
        }
        await expect(page.locator("#conversation-model-pill, #conversation-model-row")).toHaveCount(0);
        await captureReload(page, "controls-opencode", viewport.width);
      });
      await journey.stage("Usage reads how much of the session's context is left", async () => {
        await commandButton(page, "usage").click();
        const region = page.getByRole("region", { name: "Usage", exact: true });
        await expect(region.locator(".meter")).toHaveCount(1);
        await expect(region.locator(".meter")).toContainText("Context");
        await expect(region.locator(".meter")).toContainText("80% left");
        await expect(control(page, "usage")).toHaveAttribute("aria-label", "Usage: 80% left of context");
        await captureReload(page, "controls-opencode-usage", viewport.width);
      });
    });
    test("HUB-J27 a harness nobody measured keeps a plain label and says so", journeyPart, async ({ page, journey }) => {
      const machine = { ...ATLAS, sessions: ATLAS.sessions.map(({ harness: _harness, ...session }) => ({ ...session, model: "claude-opus-5-5", mcp_version: "9.99.2", mcp_loaded_at: "2026-11-23T22:44:00Z" })) };
      const hub = await journey.hub({ machines: [machine], paired: ["atlas"], commands: [PELICAN] });
      await journey.stage("Read one sentence in place of commands and no pills", async () => {
        await journey.open();
        await conversationRow(page).click();
        await hub.waitFor(() => hub.attaches.includes(PELICAN));
        await openCommands(page);
        await expect(commandPalette(page).getByRole("status")).toContainText("has not measured");
        await expect(commandButtons(page)).toHaveCount(0);
        await expect(page.locator("#conversation-model-pill, #conversation-usage-pill, #conversation-model-row, #conversation-usage-row")).toHaveCount(0);
      });
      // cas-c4bbb3f7: a plain label has no pills to stack, so the actions came back beside the identity one pixel past
      // a 30rem pane and squeezed the session name out; in a narrower pane the label returned from aside and took the
      // session's place.
      if (!phone) await journey.stage("Widen the pane: a plain model label never takes the session's place or a row", async () => {
        await page.keyboard.press("Escape");
        const header = () => page.evaluate(() => new Promise<{ pane: number; shown: number; height: number; label: boolean }>(done => requestAnimationFrame(() => requestAnimationFrame(() => done({
          pane: document.querySelector("[data-testid=conversation-heading]")!.clientWidth,
          shown: document.querySelector(".conversation-host .host-where")!.clientWidth,
          height: document.querySelector("[data-testid=conversation-heading]")!.getBoundingClientRect().height,
          label: document.querySelector(".conversation-host .conversation-model")!.getBoundingClientRect().width > 24,
        })))));
        // The header is fitted to its pane, and a wider window does not always mean a wider pane (the rail unfolds at
        // 60rem), so the promise is read in the order of the pane's width.
        const seen: (Awaited<ReturnType<typeof header>> & { width: number })[] = [];
        for (let width = 900; width <= 1440; width += 20) {
          await page.setViewportSize({ width, height: 800 });
          seen.push({ width, ...await header() });
        }
        seen.sort((a, b) => a.pane - b.pane);
        for (const [index, now] of seen.entries()) {
          const last = seen[index - 1] ?? { pane: 0, shown: 0, height: Infinity, width: 0 };
          expect({ label: now.label, session: now.shown >= last.shown, rows: now.height <= last.height || now.shown > last.shown }, `from a ${last.pane}px pane (${last.width}px window) to a ${now.pane}px pane (${now.width}px window) the label is drawn, and the header shows no less of its machine and session (${last.shown} to ${now.shown}) and is no taller (${last.height} to ${now.height}) unless it shows more`).toEqual({ label: true, session: true, rows: true });
        }
        await page.setViewportSize(viewport);
      });
    });
  });
}

test("HUB-J27 explain commands without control rights and keep Raw output usable", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [{ ...ATLAS, sessions: ATLAS.sessions.map(session => ({ ...session, harness: "claude" as const })) }], paired: ["atlas"], commands: [PELICAN], scopes: { atlas: SCOPES.filter(scope => scope !== "pane-input") } });
  await journey.stage("Open the quick controls and read the permission explanation", async () => {
    await journey.open();
    await conversationRow(page).click();
    await page.getByRole("button", { name: "Supervisor commands", exact: true }).click();
    // Without command control the palette explains why and offers no command to run.
    const palette = commandPalette(page);
    await expect(palette.getByRole("status")).toHaveText(/\S/);
    await expect(commandButtons(page)).toHaveCount(0);
    expect(hub.frames.filter(frame => frame.kind === "SupervisorCommand")).toHaveLength(0);
    await page.keyboard.press("Escape");
  });
  await journey.stage("Read adjacent Raw output and return by keyboard", async () => {
    const raw = page.getByRole("button", { name: "Raw output", exact: true });
    await raw.click();
    const dialog = page.getByRole("dialog", { name: "Raw output" });
    await expect(dialog.getByRole("log")).toContainText("The supervisor is ready.");
    await page.keyboard.press("Escape");
    await expect(raw).toBeFocused();
  });
});
