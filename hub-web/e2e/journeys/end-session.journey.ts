import { test, expect, holdPageClock, journeyPart } from "./journey";
import { journeyStamp } from "./clock";
import { SCOPES, type Machine } from "./hub-double";

// cas-d6bf: seven live gabber-studio sessions on one machine, on the
// operator's phone. Before the fix, an Exit line under every row left
// room for about three and a half sessions. With a conversation open, End
// session also emptied the list for about 4.4 s and dropped focus to the page.
const NAMES = ["calm-puma-34", "wild-shark-68", "noble-cheetah-84", "quiet-otter-12", "brave-lynx-7", "swift-heron-51", "amber-fox-29"];
// Rows sort by supervisor name, so this is the bottom row of the list. Its
// confirmation has the least room, and ending it moves focus to the row above.
const LAST = "wild-shark-68";
const ATLAS: Machine = {
  id: "atlas",
  label: "Atlas · Linux",
  sessions: NAMES.map((supervisor, index) => ({
    name: `gabber-studio-${supervisor}`, supervisor, project_dir: "/projects/gabber-studio", workers: [], liveness: "live" as const,
    last_activity_at: journeyStamp(-(index + 1) * 7 * 60_000), last_activity: "supervisor → worker",
  })),
};

test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

test("HUB-J16 end a session from my phone", journeyPart, async ({ page, journey }) => {
  const hub = await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-manage"] } });
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  // A row is named "gabber-studio on Atlas, <codename>, …"; Exit controls are not.
  const rows = list.getByRole("button", { name: /^gabber-studio on / });
  const row = (codename: string) => rows.filter({ hasText: codename });
  // Rows sort by supervisor name, so the last End control belongs to LAST (asserted below).
  const lastEnd = () => list.getByTestId("conversation-end").last();
  /** Rows whose whole box is inside the list's visible area. */
  const rowsInView = () => list.evaluate((nav) => {
    const box = nav.getBoundingClientRect();
    const rows = [...nav.querySelectorAll(".conversation-row")].map((node) => { const r = node.getBoundingClientRect(); return { top: r.top, bottom: r.bottom, height: r.height }; });
    return { count: rows.filter((r) => r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5).length, top: box.top, bottom: box.bottom, rows };
  });

  await journey.stage("See six sessions at once", async () => {
    await journey.open();
    await expect(list.getByTestId("conversation-group-head")).toContainText("7");
    await expect(rows).toHaveCount(7);
    const bounds = await rowsInView();
    expect(bounds.count, `at least six sessions fit the phone list: ${JSON.stringify(bounds)}`).toBeGreaterThanOrEqual(6);
    // Exit is in each row's corner, not a line of its own.
    await expect(list.getByRole("button", { name: "Exit calm-puma-34 on Atlas" })).toBeVisible();
    // cas-339a: each row's time belongs to the row, and End is its own 44px column.
    const hits = await list.evaluate((nav) => [...nav.querySelectorAll<HTMLElement>(".conversation-row")].map((node) => {
      const time = node.querySelector(".conversation-when")!.getBoundingClientRect();
      const end = node.nextElementSibling!.querySelector(".conversation-end-ask")!.getBoundingClientRect();
      const atTime = document.elementFromPoint(time.left + time.width / 2, time.top + time.height / 2);
      const atEnd = document.elementFromPoint(end.left + end.width / 2, end.top + end.height / 2);
      return { time: atTime?.closest(".conversation-row") === node, end: Boolean(atEnd?.closest(".conversation-end-ask")), tall: end.height >= 44, apart: end.left >= time.right };
    }));
    expect(hits.slice(0, 6)).toEqual(Array(6).fill({ time: true, end: true, tall: true, apart: true }));
  });

  await journey.stage("Tap a session's time to open it, then come back", async () => {
    await row("swift-heron-51").getByTestId("conversation-when").tap();
    const back = page.getByRole("button", { name: "Conversations", exact: true });
    await expect(back).toBeVisible();
    // The list rebuilt by the back tap restores its place in the next frame. Held
    // here, that frame runs after Exit's confirmation, as it does on a slow host.
    await holdPageClock(page);
    await back.tap();
    await expect(rows).toHaveCount(7);
  });

  await journey.stage("Exit asks at once, focused on Cancel", async () => {
    const last = lastEnd();
    // The confirmation is there in the same task as the tap: no wait for a catalog poll.
    const at = await last.evaluate((control) => {
      control.querySelector<HTMLButtonElement>(".conversation-end-ask")!.click();
      const nav = control.closest("nav")!;
      const box = nav.getBoundingClientRect();
      const inView = [...control.querySelectorAll("button")].every((button) => { const r = button.getBoundingClientRect(); return r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5; });
      return {
        question: control.querySelector(".conversation-end-question")?.textContent,
        focused: document.activeElement?.textContent,
        rows: nav.querySelectorAll(".conversation-row").length,
        inView,
      };
    });
    expect(at).toEqual({ question: `End ${LAST} on Atlas? Its supervisor and workers stop.`, focused: "Cancel", rows: 7, inView: true });
    await page.clock.runFor(100);
    await page.clock.resume();
    await expect(last.getByRole("button", { name: "Cancel" })).toBeFocused();
    await expect(last.getByRole("button", { name: "Exit", exact: true })).toBeInViewport({ ratio: 1 });
    await expect(last.getByRole("button", { name: "Cancel" })).toBeInViewport({ ratio: 1 });
  });

  await journey.stage("A failed Exit keeps its row and returns focus for retry (cas-a549)", async () => {
    const last = lastEnd();
    // One refused request, then the normal protocol double handles the retry.
    await page.route(`**/v1/sessions/gabber-studio-${LAST}?*`, async (route) => {
      if (route.request().method() !== "DELETE") return route.fallback();
      await route.fulfill({ status: 500, json: { error: "internal_error" } });
    }, { times: 1 });
    // cas-9ae6: what a screen reader says. Each change of text is attributed
    // to its nearest live region (role status/alert/log or aria-live, an
    // aria-live="off" ancestor silencing it); the control focus lands on is
    // read with its description.
    await page.evaluate(() => {
      const w = window as unknown as { __heard: string[] };
      w.__heard = [];
      const region = (node: Node): Element | null => {
        for (let element = node instanceof Element ? node : node.parentElement; element; element = element.parentElement) {
          const live = element.getAttribute("aria-live");
          if (live === "off") return null;
          if (live || ["status", "alert", "log"].includes(element.getAttribute("role") ?? "")) return element;
        }
        return null;
      };
      new MutationObserver((records) => {
        const seen = new Map<Element, string>();
        for (const record of records) {
          for (const node of record.type === "characterData" ? [record.target] : [...record.addedNodes]) {
            const speaker = region(node);
            const words = node.textContent?.trim() ?? "";
            if (!speaker || !words || seen.get(speaker) === words) continue;
            seen.set(speaker, words);
            w.__heard.push(words);
          }
        }
      }).observe(document.body, { subtree: true, childList: true, characterData: true });
      document.addEventListener("focusin", (event) => {
        const target = event.target as HTMLElement;
        const described = (target.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean).map((id) => document.getElementById(id)?.textContent?.trim() ?? "").join(" ");
        if (described) w.__heard.push(described);
      });
    });
    await page.keyboard.press("Tab");
    await page.keyboard.press("Enter");
    const failure = `Could not confirm that ${LAST} on Atlas stopped. Check the session before trying Exit again.`;
    await expect(last.getByTestId("conversation-end-error")).toHaveText(failure);
    await expect(last.getByRole("button", { name: `Exit ${LAST} on Atlas` })).toBeFocused();
    // Focus came back to Exit, which reads the failure as its
    // description, so the failure is not also an alert: said once (cas-9ae6).
    // The page clock runs half a second of the app's own timers at once, so a
    // late second announcement is caught however loaded the host (cas-c4b2).
    await page.clock.runFor(500);
    const heard = await page.evaluate(() => (window as unknown as { __heard: string[] }).__heard);
    expect(heard.filter((words) => words.includes("Could not confirm")), "the failure is said once").toEqual([failure]);
    await expect(row(LAST)).toHaveCount(1);
    await expect(rows).toHaveCount(7);
    expect(hub.ends).toEqual([]);
    // Enter on the returned control deliberately opens a fresh confirmation.
    await page.keyboard.press("Enter");
    await expect(last.getByRole("button", { name: "Cancel" })).toBeFocused();
  });

  await journey.stage("Cancel, then end it from the keyboard", async () => {
    const last = lastEnd();
    await last.getByRole("button", { name: "Cancel" }).tap();
    await expect(last.getByRole("button", { name: `Exit ${LAST} on Atlas` })).toBeFocused();
    expect(hub.ends).toEqual([]);
    // cas-e634: keyboard only — Enter on End, Tab from Cancel to confirm, Enter.
    // cas-f60a: Cancel comes first, so the confirm is the next stop.
    await page.keyboard.press("Enter");
    await expect(last.getByRole("button", { name: "Cancel" })).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(last.getByRole("button", { name: "Exit", exact: true })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(row(LAST)).toHaveCount(0);
    // The ended row was the last: focus lands on the row before it, never on the page.
    await expect(row("swift-heron-51")).toBeFocused();
    expect(hub.ends).toEqual([{ machine: "atlas", session: `gabber-studio-${LAST}`, scopes: [...SCOPES, "factory-manage"] }]);
    await expect(list.getByTestId("conversation-group-head")).toContainText("6");
    // cas-f60a: told it ended, on screen where the row was and to a screen reader.
    await expect(list.getByTestId("conversation-ended")).toContainText(String(LAST));
    await expect(list.getByTestId("conversation-ended")).toBeInViewport();
    await expect(page.getByRole("status", { name: "Session ended", exact: true })).toContainText(String(LAST));
  });
});

test("HUB-J16 Finish and Exit target only the owner with a remote worker host", journeyPart, async ({ page, journey }) => {
  const owner = { ...ATLAS.sessions[0]!, harness: "claude" as const, started_at: journeyStamp(-60_000) };
  const host = { ...owner, name: "remote", dormant: true, workers: ["worker-1"],
    worker_host: { machine: "atlas", name: owner.supervisor, session: owner.name } };
  const scopes = [...SCOPES, "factory-manage"];
  const hub = await journey.hub({
    machines: [{ ...ATLAS, sessions: [owner] }, { id: "boreal", label: "Boreal", sessions: [host] }],
    paired: ["atlas", "boreal"], scopes: { atlas: scopes, boreal: scopes }, commands: [owner.name],
  });
  const list = page.getByRole("navigation", { name: "Choose a supervisor" });
  const rows = list.getByRole("button", { name: /^gabber-studio on / });
  const finish = list.getByRole("button", { name: /^Finish / });
  const exit = list.getByRole("button", { name: /^Exit / });
  const target = `${owner.supervisor} on Atlas`;
  const confirmExit = async () => {
    await exit.tap();
    await list.getByRole("button", { name: "Exit", exact: true }).tap();
  };
  await journey.stage("Only the owner offers session controls", async () => {
    await journey.open();
    await expect.poll(() => hub.catalogFetchCount("boreal")).toBeGreaterThan(0);
    await expect(rows).toHaveCount(1);
    await expect(list).toContainText("1 worker");
    host.workers = [];
    await hub.announceCatalog("boreal", { removed: ["worker-1"] });
    await expect(list).toContainText("no workers");
    await expect(rows).toHaveCount(1);
    await expect(finish).toHaveAccessibleName(`Finish ${target}`);
    await expect(finish).toHaveAttribute("title", `Finish · Wrap up ${target}`);
    await expect(exit).toHaveAccessibleName(`Exit ${target}`);
    await expect(exit).toHaveAttribute("title", `Exit · Stop ${target} and its workers`);
  });
  await journey.stage("Finish reports refusal and then completion on Atlas", async () => {
    const commands = () => hub.frames.filter(frame => frame.kind === "SupervisorCommand");
    for (const [phase, detail, label] of [["refused", "Supervisor busy", "Finish failed"], ["observed", "Wrap-up completed", "Finish"]] as const) {
      const before = commands().length;
      await finish.tap();
      await page.getByRole("alertdialog").getByRole("button", { name: "Finish", exact: true }).tap();
      await expect.poll(() => commands().length).toBe(before + 1);
      const request = commands().at(-1)!;
      expect(request).toMatchObject({ machine: "atlas", session: owner.name, body: { command: "finish", confirmed: true } });
      const { client_ref } = request.body as { client_ref: string };
      hub.send(owner.name, { SupervisorCommandReceipt: { receipt: { device_id: "journey-device", client_ref, command: "finish", phase, detail, output: "", interactive: false } } });
      await page.getByRole("button", { name: "Conversations", exact: true }).tap();
      await expect(list.getByRole("status").filter({ hasText: `${label} · ${detail}` })).toBeVisible();
    }
    expect(hub.ends).toEqual([]);
  });
  await journey.stage("An Exit receipt cannot hide a still-running session", async () => {
    await page.route(`**/v1/sessions/${owner.name}?*`, async route => {
      if (route.request().method() !== "DELETE") return route.fallback();
      await route.fulfill({ json: { session: owner.name, outcome: "ended" } });
    }, { times: 1 });
    await confirmExit();
    await expect(list.getByTestId("conversation-end-error")).toContainText(`${target} is still running`);
    await expect(rows).toHaveCount(1);
    await expect(exit).toBeFocused();
  });
  await journey.stage("Exit stays confirmed after refresh and reconnect", async () => {
    await confirmExit();
    await expect(rows).toHaveCount(0);
    expect(hub.ends).toEqual([{ machine: "atlas", session: owner.name, scopes }]);
    for (const action of ["refresh", "reconnect"]) {
      const before = ["atlas", "boreal"].map(id => hub.catalogFetchCount(id));
      if (action === "refresh") await page.reload();
      else {
        for (const id of ["atlas", "boreal"]) await hub.down(id, { sockets: "close" });
        await page.context().setOffline(true);
        for (const id of ["atlas", "boreal"]) await hub.up(id);
        await page.context().setOffline(false);
      }
      for (const [index, id] of ["atlas", "boreal"].entries()) await expect.poll(() => hub.catalogFetchCount(id)).toBeGreaterThan(before[index]!);
      await expect(rows).toHaveCount(0);
      await expect(list.getByTestId("conversation-end")).toHaveCount(0);
    }
  });
});
