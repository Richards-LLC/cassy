import { phoneLayout, phoneSwitch, showConversationList } from "./responsive-goals";
import { test, expect, journeyPart } from "./journey";
import { ATLAS, STUDIO, PELICAN, OTTER } from "./world";
import type { Machine } from "./hub-double";
import { journeyStamp } from "./clock";
import type { Page } from "@playwright/test";

const conversationList = (page: Page) => page.getByRole("navigation", { name: "Choose a supervisor" });
const conversationRow = (page: Page, project: string) => conversationList(page).getByRole("button", { name: new RegExp(`^${project} on `) });
const conversationRows = (page: Page) => conversationList(page).getByRole("button", { name: /^\S+ on / });
const heading = (page: Page) => page.getByTestId("conversation-heading");
const headingTitle = (page: Page) => heading(page).getByRole("heading", { level: 1 });
const hostLine = (page: Page, title: string) => heading(page).getByTitle(title, { exact: true });
const commandPalette = (page: Page) => page.getByRole("dialog", { name: "Commands" });
const jumpCommands = (page: Page) => commandPalette(page).getByRole("menuitem", { name: /^Jump to / });

async function within(what: string, events: () => number, allowance: number, ready: () => Promise<boolean>): Promise<void> {
  const start = events();
  let seen = 0;
  let outcome = "waiting";
  await expect.poll(async () => {
    if (await ready()) return (outcome = "ready");
    seen = events() - start;
    return (outcome = seen > allowance ? "over allowance" : "waiting");
  }, { message: what, timeout: 0 }).not.toBe("waiting");
  if (outcome !== "ready") throw new Error(`${what}: still not so after ${seen} protocol events (allowance ${allowance})`);
}

async function actionColour(page: Page): Promise<string> {
  return page.evaluate(() => {
    const probe = document.createElement("i");
    probe.style.color = "var(--color-action)";
    document.body.append(probe);
    const colour = getComputedStyle(probe).color;
    probe.remove();
    return colour;
  });
}

const ALPHA: Machine = {
  id: "alpha",
  label: "Alpha · Linux",
  sessions: [
    { name: "keen-lynx-1", supervisor: "keen-lynx-1", project_dir: "/projects/orion", workers: ["quick-wren-2"], liveness: "live" },
    { name: "lone-heron-2", supervisor: "lone-heron-2", project_dir: "/projects/lighthouse", workers: [], liveness: "live" },
    { name: "stale-owl-3", supervisor: "stale-owl-3", project_dir: "/projects/attic", workers: ["w1"], liveness: "stale_metadata" },
    { name: "headless-5", supervisor: "", project_dir: "/projects/nobody", workers: [], liveness: "live" },
  ] as Machine["sessions"],
};

test("HUB-J8 switch between machines without losing my place", async ({ page, journey }) => {
  if (await phoneLayout(page)) { await phoneSwitch(page, journey); return; }
  test.setTimeout(180_000);
  const hub = await journey.hub({ machines: [ATLAS, STUDIO, ALPHA], paired: ["atlas", "studio"] });
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const composer = page.getByRole("textbox", { name: "Your message" });
  const back = page.getByRole("button", { name: "Conversations", exact: true });

  await journey.stage("Start a draft on the Linux machine", async () => {
    await journey.open();
    const avatar = (project: string) => conversationRow(page, project).getByTestId("conversation-avatar");
    const action = await actionColour(page);
    await expect(avatar("cas-src")).toHaveText("A");
    await expect(avatar("gabber-studio")).toHaveText("S");
    await expect(avatar("cas-src")).toHaveCSS("background-color", action);
    await expect(avatar("gabber-studio")).toHaveCSS("background-color", action);
    await conversationRow(page, "cas-src").click();
    await expect(headingTitle(page)).toHaveText("cas-src");
    await expect(heading(page).getByTestId("conversation-avatar")).toHaveCSS("background-color", action);
    await expect(hostLine(page, `Atlas · Linux · ${PELICAN}`)).toContainText(`Atlas · Linux · ${PELICAN}`);
    await composer.fill("Draft: ask about the flaky pairing test");
  });

  await journey.stage("Switch to the Mac and send there", async () => {
    await expect(back).toBeHidden();
    await conversationRow(page, "gabber-studio").click();
    await expect(headingTitle(page)).toHaveText("gabber-studio");
    await expect(hostLine(page, `Studio Mac · macOS · ${OTTER}`)).toContainText(`Studio Mac · macOS · ${OTTER}`);
    await expect(composer).toHaveValue("");
    await composer.fill("Is the Mac build green?");
    const sent = hub.nextSend();
    await page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true }).click();
    expect(await sent).toMatchObject({ machine: "studio", target: OTTER, text: "Is the Mac build green?" });
  });

  await journey.stage("Come back to the draft", async () => {
    await conversationRow(page, "cas-src").click();
    await expect(hostLine(page, `Atlas · Linux · ${PELICAN}`)).toBeVisible();
    await expect(composer).toHaveValue("Draft: ask about the flaky pairing test");
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
  });

  await journey.stage("Name the palette chord one way on every surface", async () => {
    const search = page.getByRole("searchbox", { name: "Search conversations" });
    await expect(search).toHaveAttribute("placeholder", /Ctrl K/);
    await expect(page.getByRole("button", { name: "Appearance & commands", exact: true })).toHaveAttribute("title", "Appearance & commands (Ctrl K twice)");
    await expect(page).toHaveTitle(`cas-src ${PELICAN} — Cassy Cloud`);
    await expect(page.getByRole("button", { name: /terminal/i })).toHaveCount(0);
    await composer.focus();
    await page.keyboard.press("ControlOrMeta+k");
    await expect(search).toBeFocused();
    await page.keyboard.press("ControlOrMeta+k");
    const palette = commandPalette(page);
    await expect(palette).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();
    await expect(headingTitle(page)).toHaveText("cas-src");
    await expect(composer).toHaveValue("Draft: ask about the flaky pairing test");
  });

  await journey.stage("Keyboard focus lands somewhere real on every route", async () => {
    await conversationRow(page, "gabber-studio").focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("button", { name: "Send to the gabber-studio supervisor", exact: true })).toBeVisible();
    await expect(composer).toBeFocused();
    await conversationRow(page, "cas-src").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(composer).toBeFocused();
    await conversationRow(page, "gabber-studio").click();
    const raw = page.getByRole("button", { name: "Raw output", exact: true });
    await raw.focus();
    await hub.waitFor(() => hub.attaches.includes(OTTER));
    const settled = hub.catalogFetchCount("studio");
    await hub.waitFor(() => hub.catalogFetchCount("studio") >= settled + 1);
    await expect(raw).toBeFocused();
    await page.keyboard.press("ControlOrMeta+k");
    await page.keyboard.press("ControlOrMeta+k");
    await page.getByRole("searchbox", { name: "Filter commands" }).fill("cas-src");
    await page.keyboard.press("Enter");
    await expect(commandPalette(page)).toBeHidden();
    await expect(headingTitle(page)).toHaveText("cas-src");
    await expect.poll(() => page.evaluate(() => document.activeElement !== document.body && document.activeElement !== null)).toBe(true);
  });

  await journey.stage("Pair a third machine; the others keep their place", async () => {
    await expect(composer).toBeVisible();
    const avatar = (project: string) => conversationRow(page, project).getByTestId("conversation-avatar");
    const action = await actionColour(page);
    await page.goto("about:blank");
    await page.goto(`./#pair=A1pha0xZt1nA4wLr9cYp2KdJ6sHf0uEiMgTxBvNyRaQ&hub=alpha&hub_url=${encodeURIComponent("https://alpha.test")}&machine=${encodeURIComponent("Alpha · Linux")}&scopes=machine:read,session:read,pane:read,pane:input,message:send,pane:interrupt`);
    const dialog = page.getByRole("dialog", { name: /^(?:Pair a machine|Machine authorized)$/ });
    await dialog.getByRole("textbox", { name: /Your name/ }).fill("Daniel");
    await dialog.getByRole("button", { name: "Pair", exact: true }).click();
    await expect(dialog).toBeHidden();
    const back = page.getByRole("button", { name: "Conversations", exact: true });
    if (await back.isVisible().catch(() => false)) await back.click();
    await within("the paired machine's sessions are listed", () => hub.catalogFetchCount("alpha"), 3, () => conversationRow(page, "orion").isVisible());
    await expect(avatar("cas-src"), "Atlas keeps its initial").toHaveText("A");
    await expect(avatar("gabber-studio"), "Studio keeps its initial").toHaveText("S");
    await expect(avatar("orion"), "the new machine wears the theme's action colour").toHaveCSS("background-color", action);
    await page.reload();
    await expect(conversationRow(page, "orion")).toBeVisible();
    await expect(avatar("cas-src"), "Atlas keeps its initial and colour after a reload").toHaveText("A");
    await expect(avatar("cas-src")).toHaveCSS("background-color", action);
    await expect(avatar("gabber-studio"), "Studio keeps its initial and colour after a reload").toHaveText("S");
    await expect(avatar("gabber-studio")).toHaveCSS("background-color", action);
    await conversationRow(page, "cas-src").click();
    await expect(composer).toHaveValue("Draft: ask about the flaky pairing test");
    const sent = hub.nextSend();
    await page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true }).click();
    expect(await sent).toMatchObject({ machine: "atlas", target: PELICAN, text: "Draft: ask about the flaky pairing test" });
    await expect(composer).toHaveValue("");
    await page.reload();
    await conversationRow(page, "cas-src").click();
    await expect(page.getByRole("button", { name: "Send to the cas-src supervisor", exact: true })).toBeVisible();
    await expect(composer).toHaveValue("");
  });

  await journey.stage("Know each conversation and machine by name", async () => {
    await conversationRow(page, "cas-src").click();
    await expect(headingTitle(page)).toHaveText("cas-src");
    await expect(hostLine(page, `Atlas · Linux · ${PELICAN}`)).toContainText(`Atlas · Linux · ${PELICAN}`);
    await expect(heading(page).getByTestId("conversation-avatar")).toHaveText("A");
    for (const [project, machine] of [["cas-src", "Atlas"], ["gabber-studio", "Studio Mac"], ["orion", "Alpha"], ["lighthouse", "Alpha"]]) {
      await expect(list.getByRole("button", { name: new RegExp(`^${project} on ${machine}`) }), `${project} leads its row`).toHaveCount(1);
    }
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    const palette = commandPalette(page);
    await expect(palette).toBeVisible();
    const jump = (project: string) => jumpCommands(page).filter({ hasText: `Jump to ${project}` });
    const beneath = (project: string, line: RegExp) => jump(project).getByText(line);
    await expect(jump("gabber-studio").getByText("Jump to gabber-studio", { exact: true })).toContainText("gabber-studio");
    await expect(beneath("gabber-studio", new RegExp(`^${OTTER} · Studio Mac · macOS`))).toHaveText(new RegExp(`^${OTTER} · Studio Mac · macOS`));
    await expect(beneath("cas-src", new RegExp(`^${PELICAN} · Atlas · Linux`))).toHaveText(new RegExp(`^${PELICAN} · Atlas · Linux`));
    await expect(beneath("orion", /^keen-lynx-1 · Alpha · Linux/)).toHaveText(/^keen-lynx-1 · Alpha · Linux/);
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();
  });

  await journey.stage("A supervisor with no workers yet is listed everywhere", async () => {
    await expect(conversationRow(page, "lighthouse")).toBeVisible();
    const listRows = await conversationRows(page).count();
    await page.getByRole("button", { name: "Appearance & commands" }).click();
    const palette = commandPalette(page);
    await expect(palette).toBeVisible();
    const jumps = jumpCommands(page);
    await expect(jumps.filter({ hasText: "Jump to lighthouse" })).toHaveCount(1);
    const jumpSessions = (await jumps.evaluateAll((rows) => rows.map((row) => (row as HTMLElement).dataset.paletteSession ?? ""))).sort();
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();
    expect(jumpSessions, "palette Jump rows").toHaveLength(4);
    expect(listRows, "conversation list rows").toBe(jumpSessions.length);
    for (const hidden of ["attic", "nobody"]) await expect(conversationRow(page, hidden)).toHaveCount(0);
  });

  await journey.stage("Hear the open conversation as the page heading", async () => {
    await conversationRow(page, "cas-src").click();
    await expect(page.locator("body")).toMatchAriaSnapshot(`- heading "cas-src" [level=1]`);
    await expect(page).toHaveTitle(`cas-src ${PELICAN} — Cassy Cloud`);
  });
});


const SOUNDWAVE: Machine = {
  id: "soundwave",
  label: "soundwave · Linux",
  sessions: [
    { name: "true-panda-85", supervisor: "true-panda-85", project_dir: "/projects/violet_ps", workers: ["quick-ant-1"], liveness: "live" },
    { name: "keen-fox-5", supervisor: "keen-fox-5", project_dir: "/projects/accounting", workers: ["slow-elk-2"], liveness: "live" },
  ],
};
const PROWL: Machine = {
  id: "prowl",
  label: "prowl · Linux",
  sessions: [
    { name: "jolly-wolf-99", supervisor: "jolly-wolf-99", project_dir: "/projects/gabber-studio", workers: ["able-yak-3"], liveness: "live", last_activity_at: journeyStamp(-3_600_000) },
    { name: "calm-raven-72", supervisor: "calm-raven-72", project_dir: "/projects/gabber-studio", workers: ["deft-owl-4"], liveness: "live", last_activity_at: journeyStamp(-3_700_000) },
  ],
};
const PASSING = { name: "brisk-elk-6", supervisor: "brisk-elk-6", project_dir: "/projects/aardvark", workers: ["tame-gnu-7"], liveness: "live" as const };

for (const width of [1280, 390]) {
  test.describe(`HUB-J8 at ${width}`, () => {
    test.use(width === 390 ? { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true } : { viewport: { width: 1280, height: 1200 } });
    test(`HUB-J8 every tap opens its conversation while the list re-renders under the finger at ${width} (cas-4646)`, journeyPart, async ({ page, journey }) => {
      test.setTimeout(240_000);
      const soundwave = structuredClone(SOUNDWAVE);
      const prowl = structuredClone(PROWL);
      const tapped = [...soundwave.sessions, ...prowl.sessions];
      const hub = await journey.hub({ machines: [soundwave, prowl], paired: ["soundwave", "prowl"] });
      await journey.open();
      const list = page.getByRole("navigation", { name: "Choose a supervisor" });
      await expect(conversationRows(page)).toHaveCount(4);
      const input = await page.context().newCDPSession(page);
      let at = { x: 0, y: 0 };
      const press = async (x: number, y: number) => {
        at = { x, y };
        if (width === 390) await input.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y }] });
        else {
          await input.send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
          await input.send("Input.dispatchMouseEvent", { type: "mousePressed", x, y, button: "left", buttons: 1, clickCount: 1 });
        }
      };
      const release = async () => {
        if (width === 390) await input.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
        else await input.send("Input.dispatchMouseEvent", { type: "mouseReleased", ...at, button: "left", buttons: 0, clickCount: 1 });
      };
      const opens = async (key: string, supervisor: string, what: string) => {
        const highlighted = await page.evaluate(() => new Promise<string | undefined>((resolve) => requestAnimationFrame(() =>
          resolve(document.querySelector<HTMLElement>('.conversation-row[aria-current="true"]')?.dataset.threadKey))));
        expect(highlighted, `${what} on ${key}: highlighted`).toBe(key);
        const opened = await page.evaluate((name) => new Promise<number>((resolve) => {
          const start = performance.now();
          const check = () => {
            if (document.querySelector(".conversation-host .codename")?.textContent?.trim() === name) resolve(performance.now() - start);
            else if (performance.now() - start > 2_000) resolve(Infinity);
            else requestAnimationFrame(check);
          };
          check();
        }), supervisor);
        expect(opened, `${what}: ${supervisor} opened`).toBeLessThanOrEqual(150);
      };
      const rowOf = (owner: Machine, session: { supervisor: string; project_dir: string }) =>
        list.getByRole("button", { name: new RegExp(`^${session.project_dir.split("/").at(-1)} on ${owner.label.split(" · ")[0]}, ${session.supervisor}(?:,|$)`) });
      let stamp = -3_600_000;
      let last = "";
      await journey.stage("Every tap opens the conversation it pressed, while the list is changing", async () => {
        for (let tap = 0; tap < 16; tap++) {
          const target = tapped[[0, 2, 1, 3][tap % 4]!]!;
          const owner = soundwave.sessions.includes(target) ? soundwave : prowl;
          const key = `${owner.id}:${target.name}`;
          last = key;
          if (width === 390) await showConversationList(page);
          const row = rowOf(owner, target);
          await row.scrollIntoViewIfNeeded();
          const box = (await row.boundingBox())!;
          const point = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
          const pressed = (await row.elementHandle())!;
          await press(point.x, point.y);
          try {
            const [, other] = [...prowl.sessions].sort((a, b) => Date.parse(b.last_activity_at!) - Date.parse(a.last_activity_at!));
            stamp += 61_000;
            other!.last_activity_at = journeyStamp(stamp);
            const beforeActivity = hub.catalogFetchCount(prowl.id);
            await hub.emitMachineEvent(prowl.id, "fleet_changed", other!.name);
            await hub.waitFor(() => hub.catalogFetchCount(prowl.id) > beforeActivity);
            await expect(list.getByRole("button", { name: /^\S+ on prowl, / }).first(),
              `tap ${tap}: activity never re-sorts the prowl group`).toHaveAttribute("data-thread-key", `${prowl.id}:calm-raven-72`);
            if (soundwave.sessions.some((session) => session.name === PASSING.name && session.liveness === "live")) {
              soundwave.sessions = soundwave.sessions.map((session) => session.name === PASSING.name ? { ...session, liveness: "stale_metadata" as const } : session);
              await hub.announceCatalog(soundwave.id, { removed: [PASSING.name] });
            } else {
              soundwave.sessions = [PASSING, ...soundwave.sessions.filter((session) => session.name !== PASSING.name)];
              await hub.announceCatalog(soundwave.id, { added: [PASSING.name] });
            }
            await expect(rowOf(soundwave, PASSING),
              `tap ${tap}: the catalog rendered the session start/end`).toHaveCount(soundwave.sessions.some(session => session.name === PASSING.name && session.liveness === "live") ? 1 : 0);
            await expect.poll(() => pressed.evaluate((node, { x, y }) => node.ownerDocument.elementFromPoint(x, y)?.closest(".conversation-row") !== node, point),
              { message: `tap ${tap}: the row under the finger was replaced or moved` }).toBe(true);
          } finally {
            await release();
            await pressed.dispose();
          }
          await opens(key, target.supervisor, `tap ${tap}`);
        }
      });
      await journey.stage("A machine that has gone quiet still opens its conversations at once", async () => {
        await hub.down(soundwave.id);
        for (const target of soundwave.sessions.filter((session) => session.name !== PASSING.name)) {
          const key = `${soundwave.id}:${target.name}`;
          last = key;
          if (width === 390) await showConversationList(page);
          const row = rowOf(soundwave, target);
          await row.scrollIntoViewIfNeeded();
          const box = (await row.boundingBox())!;
          await press(box.x + box.width / 2, box.y + box.height / 2);
          await release();
          await opens(key, target.supervisor, `quiet ${target.name}`);
        }
      });
      await expect(heading(page).getByTestId("codename")).toHaveText(last.split(":")[1]!);
      if (width !== 390) await expect(list.locator('[aria-current="true"]')).toHaveAttribute("data-thread-key", last);
    });
  });
}
