// @vitest-environment jsdom
import { describe, expect, it, onTestFinished, vi } from "vitest";
import { CONFIRM_CUE_MS, ConversationHistory, RECEIPT_TIMEOUT_MS } from "./conversation-history";
import { ConversationView, registerReplyImageResolver, registerTurnRenderer, renderBody } from "./conversation-view";
import type { OperatorReply, OperatorTurnKind } from "./types";
import ROW_20812 from "./fixtures/hub-row-20812.txt?raw";
import { livePhase } from "./live-phase";
import type { CommandReceipt } from "./supervisor-commands";
import { clockLabel } from "./thread-model";
import { referencePath } from "./reply-images";
import { installAttachmentSheet } from "./attachment-sheet";
import { inlineAttachment } from "./rich-attachment";

const at = (hh: number, mm: number) => new Date(2026, 8, 21, hh, mm).getTime();
function reply(id: number, kind: OperatorTurnKind, message = `m${id}`, reply_to: number | null = null): OperatorReply {
  return { notification_id: id, reply_to, message, summary: "", device_id: "d", kind };
}

describe("long supervisor reply disclosure", () => {
  const long = ["The release is ready.", ...Array.from({ length: 9 }, (_, i) => `Evidence ${i + 1}: review the recorded result.`)].join("\n\n");
  function mount(history: ConversationHistory) {
    const view = new ConversationView(document, history, "sup");
    document.body.replaceChildren(view.element);
    onTestFinished(() => view.dispose());
    view.update();
    return view;
  }
  function bubble(view: ConversationView, id: number) {
    return view.element.querySelector<HTMLElement>(`.conversation-turn[data-key="reply:${id}"]`)!;
  }
  function control(view: ConversationView, id: number) {
    return bubble(view, id).querySelector<HTMLButtonElement>(".reply-fold-toggle");
  }
  function measuredBlocks() {
    // jsdom has no layout: model 100px markdown blocks in a phone viewport.
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.querySelectorAll("p").length * 100;
    });
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      const index = this.tagName === "P" ? [...this.parentElement!.children].indexOf(this) : 0;
      return { top: index * 100, bottom: (index + 1) * 100, height: 100, left: 0, right: 350, width: 350, x: 0, y: index * 100, toJSON() {} };
    });
    localStorage.clear();
    onTestFinished(() => { vi.restoreAllMocks(); localStorage.clear(); });
  }

  it("folds an older long reply, keeps its answer, and remembers expansion after remount", () => {
    measuredBlocks();
    const history = new ConversationHistory();
    history.reply(reply(1, "answer", long), at(9, 0));
    const view = mount(history);
    expect(control(view, 1)).toBeNull();
    history.reply(reply(3, "progress", "Checking the release notes."), at(9, 0));
    view.update();
    expect(control(view, 1), "a progress note leaves the newest answer open").toBeNull();
    history.reply(reply(2, "answer", "The latest answer."), at(9, 1));
    view.update();
    const show = control(view, 1)!;
    expect(show.textContent).toBe("Show all");
    expect(show.getAttribute("aria-expanded")).toBe("false");
    expect(document.getElementById(show.getAttribute("aria-controls")!)!.contains(bubble(view, 1).querySelector("p"))).toBe(true);
    expect(bubble(view, 1).querySelector("p")!.hasAttribute("inert")).toBe(false);
    expect(bubble(view, 1).querySelector("p:last-child")!.getAttribute("aria-hidden")).toBe("true");
    expect(bubble(view, 2).querySelector(".reply-fold-content")).toBeNull();
    show.click();
    expect(show.getAttribute("aria-expanded")).toBe("true");
    expect(bubble(view, 1).querySelector("[inert], [aria-hidden]")).toBeNull();
    view.dispose();
    const reloaded = mount(history);
    expect(control(reloaded, 1)!.getAttribute("aria-expanded")).toBe("true");
    expect(bubble(reloaded, 1).querySelector("[inert]")).toBeNull();
    control(reloaded, 1)!.click();
    expect(control(reloaded, 1)!.getAttribute("aria-expanded")).toBe("false");
  });

  it("folds the reply when only its embedded preview contains code or a warning", () => {
    measuredBlocks();
    const history = new ConversationHistory();
    history.reply(reply(1, "answer", long), at(9, 0));
    const view = mount(history);
    const preview = document.createElement("div");
    preview.innerHTML = '<div class="reply-markdown-document"><span data-file-path="/repo/report.html">report</span></div><div class="code-frame">Preview code</div><aside class="markdown-callout" data-kind="warning">Preview warning</aside><div class="evi">Preview evidence</div>';
    bubble(view, 1).querySelector("p")!.append(preview);
    history.reply(reply(2, "answer", "Latest."), at(9, 1));
    view.update();
    expect(control(view, 1)?.getAttribute("aria-expanded")).toBe("false");
    expect(bubble(view, 1).contains(preview)).toBe(true);
  });

  it.each([
    ["code", `${long}\n\n\`\`\`ts\nconst own = true;\n\`\`\``, "answer"],
    ["table", `${long}\n\n| Check | State |\n| --- | --- |\n| CI | Passed |`, "answer"],
    ["short", "A short answer.", "answer"],
    ["warning", `> [!WARNING]\n> Check the deployment.\n\n${long}`, "answer"],
    ["caution", `> [!CAUTION]\n> Check the deployment.\n\n${long}`, "answer"],
    ["HTML file", `${long}\n\n\`/repo/report.html\``, "answer"],
    ["pending decision", `${long}\n\n[Approve](reply:yes)`, "answer"],
    ["ask", long, "ask"],
    ["blocker", long, "blocker"],
  ] as const)("leaves %s replies fully visible", (_name, message, kind) => {
    measuredBlocks();
    const history = new ConversationHistory();
    history.reply(reply(1, kind, message), at(9, 0));
    history.reply(reply(2, "answer", "Latest."), at(9, 1));
    const view = mount(history);
    expect(control(view, 1)).toBeNull();
    expect(bubble(view, 1).querySelector(".reply-fold-content, [inert]")).toBeNull();
  });
});

describe("ConversationView (Pebble thread)", () => {
  it("shows measured lifecycle phases, freezes unavailable clocks and keeps waiting still", () => {
    const history = new ConversationHistory();
    history.reply(reply(1, "status", "A real lifecycle follows."), at(9, 0));
    let now = 1000;
    let activity = false;
    let state = { connected: true, stale: false, waiting: false, now, receivedAt: now };
    let snapshot = { event_id: "phase", kind: "notice", lifecycle: { id: "turn", stage: "phase", phase: "compacting", started_at: "2026-10-28T12:00:00Z", ended_at: undefined as string | undefined }, observed_at: "2026-10-28T12:00:42Z", stale: false };
    const view = new ConversationView(document, history, { supervisor: "sup", working: () => activity, ...{ phase: () => livePhase(snapshot, { ...state, now }) } });
    onTestFinished(() => view.dispose()); document.body.replaceChildren(view.element); view.update();
    expect(view.element.querySelector(".phase-line")?.textContent).toBeTruthy();
    expect(view.element.querySelector(".phase-clock")?.textContent).toBe("0:42");
    now += 1000; view.refreshWorking();
    expect(view.element.querySelector(".phase-clock")?.textContent).toBe("0:43");
    expect(livePhase(snapshot, { ...state, now, waiting: true })).toMatchObject({ active: true, unavailable: false });
    snapshot = { ...snapshot, lifecycle: { ...snapshot.lifecycle, phase: "waiting_on_you" } };
    state = { ...state, waiting: true }; view.refreshWorking();

    expect(view.element.querySelector(".phase-line")?.getAttribute("data-active")).toBe("false");
    expect(view.element.querySelector(".phase-clock")).toBeNull();
    snapshot = { ...snapshot, lifecycle: { ...snapshot.lifecycle, phase: "compacting" } };
    state = { ...state, waiting: false, stale: true }; view.refreshWorking();

    expect(view.element.querySelector(".phase-clock")?.textContent).toBe("0:42");
    state = { ...state, stale: false, connected: false }; view.refreshWorking();

    expect(view.element.querySelector(".phase-line")?.getAttribute("data-active")).toBe("false");
    state = { ...state, connected: true };
    snapshot = { ...snapshot, lifecycle: { ...snapshot.lifecycle, stage: "end", ended_at: "2026-10-28T12:00:45Z" } };
    view.refreshWorking();
    expect(view.element.querySelector(".phase-clock")?.textContent).toBe("0:45");
    now += 60_000; view.refreshWorking();
    expect(view.element.querySelector(".phase-clock")?.textContent).toBe("0:45");
    snapshot = { ...snapshot, lifecycle: { ...snapshot.lifecycle, ended_at: "2026-10-28T12:00:46Z" } };
    view.update();
    expect(view.element.querySelector(".phase-clock")?.textContent).toBe("0:46");
    const measured = snapshot;
    for (const missing of [null, { ...snapshot, lifecycle: { id: "future", stage: "phase", phase: "unknown" } }]) {
      snapshot = missing as typeof snapshot;
      view.refreshWorking();
      expect(livePhase(snapshot, { ...state, now, working: true })).toBeUndefined();
      expect(view.element.querySelector(".working-turn")).toBeNull();
      activity = true;
      view.refreshWorking();
      expect(view.element.querySelectorAll(".working")).toHaveLength(1);
      expect(view.element.querySelector(".phase-line, .phase-clock")).toBeNull();
      activity = false;
      view.refreshWorking();
      expect(view.element.querySelector(".working-turn")).toBeNull();
    }
    snapshot = measured;
    expect(livePhase({ ...snapshot, lifecycle: { id: "boundary", stage: "phase", phase: "compacted", outcome: "success" } }, { ...state, now })?.active).toBe(false);
  });
  it("keeps a short fenced status as a code frame with exact Copy and retained Wrap", async () => {
    const source = '\tconst literal = "雪";  \r\n| literal | source |\r\n| --- | --- |\r\n\r\n  done();';
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    onTestFinished(() => { Reflect.deleteProperty(navigator, "clipboard"); });
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup");
    document.body.replaceChildren(view.element);
    history.reply(reply(1, "status", `\`\`\`ts\r\n${source}\r\n\`\`\``), at(9, 0));
    view.update();
    const frame = view.element.querySelector<HTMLElement>(".code-frame")!;
    expect(frame).not.toBeNull();
    expect(frame.querySelector("code")?.textContent).toBe(source);
    expect(view.element.querySelector('[role="table"]')).toBeNull();
    frame.querySelector<HTMLButtonElement>('[data-action="copy"]')!.click();
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(source));
    frame.querySelector<HTMLButtonElement>('[data-action="wrap"]')!.click();
    history.reply(reply(2, "answer", "More evidence follows."), at(9, 1));
    view.update();
    expect(view.element.querySelector(".code-frame")).toBe(frame);
    expect(frame.dataset.wrap).toBe("true");
    view.dispose();
  });

  it("coalesces mount requests before paint and ignores one superseded by an immediate update", () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => { frames.push(callback); return frames.length; });
    onTestFinished(() => { vi.unstubAllGlobals(); });
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup");
    document.body.replaceChildren(view.element);
    const update = vi.spyOn(view, "update");
    history.reply(reply(1, "answer", "Ready before paint"), at(9, 0));
    view.requestUpdate(); view.requestUpdate();
    expect(update).not.toHaveBeenCalled();
    for (const callback of frames.splice(0)) callback(0);
    expect(update).toHaveBeenCalledTimes(1);
    expect(view.element.textContent).toContain("Ready before paint");
    view.requestUpdate();
    view.update();
    for (const callback of frames.splice(0)) callback(0);
    expect(update).toHaveBeenCalledTimes(2);
    view.requestUpdate(); view.dispose();
    for (const callback of frames.splice(0)) callback(0);
    expect(update).toHaveBeenCalledTimes(2);
  });
  it("paints operator pebbles right, supervisor pebbles left, grouped corners and one time per group", () => {
    vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(at(12, 0));
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "atlas-sup", machine: "Atlas", project: "cas-src" });
    document.body.replaceChildren(view.element);
    history.submit("a", "atlas-sup", "Merge the lanes.", at(9, 41));
    history.acknowledge({ client_ref: "a", notification_id: 41, target: "atlas-sup", stamped: true });
    history.reply(reply(1, "answer", "On it.", 41), at(9, 44));
    history.reply(reply(2, "receipt", "Both lanes are on the epic branch.", 41), at(9, 47));
    view.update();
    const groups = view.element.querySelectorAll(".msgs > .turn");
    expect(groups).toHaveLength(2);
    expect(groups[0]?.className).toBe("turn you");
    expect(groups[0]?.querySelector<HTMLElement>(".bub")?.dataset.state).toBe("replied");
    expect(groups[0]?.querySelector("time")?.textContent).toBe("9:41 AM");
    const sup = groups[1]!;
    const bubbles = sup.querySelectorAll(".bub");
    expect(bubbles[0]?.classList.contains("group-first")).toBe(true); expect(bubbles[0]?.classList.contains("group-last")).toBe(false);
    expect(bubbles[1]?.classList.contains("group-first")).toBe(false); expect(bubbles[1]?.classList.contains("group-last")).toBe(true);
    expect(bubbles[1]?.classList.contains("receipt")).toBe(true); expect(bubbles[1]?.querySelector(".tick")).not.toBeNull();
    expect(sup.querySelectorAll("time")).toHaveLength(1); expect(sup.querySelector("time")?.textContent).toBe("9:47 AM");
    vi.useRealTimers();
  });
  it("re-derives grouping on incremental updates so a later turn tightens the earlier outer corner", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "answer"), at(9, 44)); view.update();
    const first = view.element.querySelector(".bub")!;
    expect(first.classList.contains("group-last")).toBe(true);
    history.reply(reply(2, "answer"), at(9, 45)); view.update();
    expect(view.element.querySelector(".bub")).toBe(first);
    expect(first.classList.contains("group-first")).toBe(true); expect(first.classList.contains("group-last")).toBe(false);
    expect(view.element.querySelectorAll(".msgs > .turn")).toHaveLength(1);
  });
  it("keeps a focused link connected when another reply joins its group", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "answer", "[Evidence](https://example.org/proof)"), at(9, 44)); view.update();
    const link = view.element.querySelector<HTMLAnchorElement>(".bub a")!;
    link.focus();
    history.reply(reply(2, "answer"), at(9, 45)); view.update();
    expect(document.activeElement).toBe(link);
    expect(view.element.querySelector(".bub a")).toBe(link);
  });
  it("keeps ready images and file cards in place, and every hidden media window hidden, when the device journal confirms the reply and the turn rebuilds", async () => {
    const unregister = registerReplyImageResolver(async (reference) => ({ ok: true, view: { artifact_id: reference, url: "https://machine.test/shot.png?t=1", name: "shot.png", mime: "image/png" } }));
    onTestFinished(unregister);
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply({ ...reply(1, "answer", "Shot ready.\n\n![Home](/repo/home.png)\n\n![Home](/repo/home.png)\n\n![Before](/repo/a.png)\n![After](/repo/b.png)\n\n`/repo/shot.png`\n\n```html live Explorer\n<h1>Hi</h1>\n```"), device_persisted: false }, at(9, 44)); view.update();
    await vi.waitFor(() => expect(view.element.querySelector(".reply-file-card")).not.toBeNull());
    await vi.waitFor(() => expect(view.element.querySelector(".rich-live iframe")).not.toBeNull());
    const frame = view.element.querySelector(".rich-live iframe");
    const card = view.element.querySelector(".reply-file-card")!;
    const bubble = view.element.querySelector(".bub")!;
    const images = [...view.element.querySelectorAll(".markdown-image, .image-compare")];
    const hides = () => [...view.element.querySelectorAll<HTMLButtonElement>(".media-window-toggle")].map(toggle => toggle.getAttribute("aria-label"));
    expect(hides()).toEqual(["Hide Home", "Hide Home", "Hide Before / After", "Hide shot.png", "Hide Explorer"]);
    for (const toggle of [...view.element.querySelectorAll<HTMLButtonElement>(".media-window-toggle")].slice(1)) toggle.click();
    history.markReplyPersisted(1); view.update();
    expect(hides(), "a rebuilt turn keeps what its reader hid").toEqual(["Hide Home", "Show Home", "Show Before / After", "Show shot.png", "Show Explorer"]);
    expect(view.element.querySelector(".bub")).not.toBe(bubble);
    expect([...view.element.querySelectorAll(".markdown-image, .image-compare")].map((node, index) => node === images[index])).toEqual([true, true, true, true, true]);
    expect(view.element.querySelector(".bub")?.getAttribute("data-stored")).toBe("true");
    expect(view.element.querySelectorAll(".reply-file-card")).toHaveLength(1);
    expect(view.element.querySelector(".reply-file-card")).toBe(card);
    expect(view.element.querySelector(".rich-live iframe")).toBe(frame);
    await Promise.resolve();
    expect(view.element.querySelector(".reply-file-pending")).toBeNull();
  });
  it("keeps a Markdown preview's picture and file placeholder separate from identical reply media on redraw", async () => {
    const source = "![Home](/repo/home.png)\n\n/repo/report.pdf";
    const read = vi.spyOn(globalThis, "fetch").mockImplementation(async url => String(url).endsWith("notes.md")
      ? new Response(source) : new Promise<Response>(() => {}));
    onTestFinished(() => read.mockRestore());
    onTestFinished(registerReplyImageResolver(async reference => {
      const name = referencePath(reference)!.split("/").pop()!;
      const mime = name === "notes.md" ? "text/markdown" : name === "report.pdf" ? "application/pdf" : "image/png";
      return { ok: true, view: { artifact_id: reference, name, mime, url: `https://machine.test/${name}` } };
    }));
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    onTestFinished(() => view.dispose());
    history.reply({ ...reply(1, "answer", `/repo/notes.md\n\n${source}`), device_persisted: false }, at(9, 44)); view.update();
    const toggles = () => [...view.element.querySelectorAll<HTMLButtonElement>(".media-window-toggle")];
    const labels = () => toggles().map(button => button.getAttribute("aria-label"));
    await vi.waitFor(() => expect(labels()).toEqual(["Hide notes.md", "Hide Home", "Hide Home", "Hide report.pdf"]));
    const pdf = view.element.querySelector(".reply-file-card[data-file-path='/repo/report.pdf']");
    toggles()[1]!.click();
    history.markReplyStoreFailed(1); view.update();
    expect(labels()).toEqual(["Hide notes.md", "Show Home", "Hide Home", "Hide report.pdf"]);
    toggles()[1]!.click(); toggles()[2]!.click(); toggles()[3]!.click();
    history.markReplyPersisted(1); view.update();
    await vi.waitFor(() => expect(toggles()).toHaveLength(4));
    expect(labels()).toEqual(["Hide notes.md", "Hide Home", "Show Home", "Show report.pdf"]);
    expect(view.element.querySelector(".reply-file-card[data-file-path='/repo/report.pdf']")).toBe(pdf);
    toggles()[2]!.click(); toggles()[3]!.click();
    expect(labels()).toEqual(["Hide notes.md", "Hide Home", "Hide Home", "Hide report.pdf"]);
  });
  it("never takes a live HTML frame off the page when the window shifts or its reply's links change", async () => {
    onTestFinished(registerReplyImageResolver(async (reference) => ({ ok: true, view: { artifact_id: reference, url: "https://machine.test/stage-live", name: "live", mime: "text/html" } })));
    const history = new ConversationHistory();
    let status = "in_progress";
    const view = new ConversationView(document, history, { supervisor: "sup", respond: () => {}, tasks: () => status ? [{ id: "cas-1234", title: "Docs", status }] : [] });
    onTestFinished(() => view.dispose());
    document.body.replaceChildren(view.element);
    const turn = (id: number, message?: string) => {
      if (message === undefined && id % 2) { history.submit(`s${id}`, "sup", `q${id}`, at(9, id)); history.acknowledge({ client_ref: `s${id}`, notification_id: id, target: "sup", stamped: true }); }
      else history.reply(reply(id, "answer", message), at(9, id));
    };
    for (let id = 1; id <= 23; id++) turn(id);
    turn(24, "Try it ([Docs](task:cas-1234)). [Ship](reply:Ship)\n\n```html live Explorer\n<h1>Hi</h1>\n```");
    view.update();
    await vi.waitFor(() => expect(view.element.querySelector(".rich-live iframe")).not.toBeNull());
    const frame = view.element.querySelector(".rich-live iframe")!;
    const oldest = view.element.querySelector<HTMLElement>(".conversation-turn")!;
    const removed: Node[] = [];
    const watch = new MutationObserver(() => {}); watch.observe(document.body, { childList: true, subtree: true });
    const tag = () => frame.closest(".conversation-turn")!.querySelector("p")!.textContent;
    expect(tag()).toContain("(Docs · In progress).");
    for (status of ["closed", "", "blocked"]) view.update();
    expect(tag()).toContain("(Docs · Blocked).");
    turn(25); view.update();
    expect(frame.closest(".conversation-turn")!.querySelector<HTMLButtonElement>(".reply-option")!.disabled).toBe(true);
    turn(26); turn(27); view.update();
    expect(oldest.isConnected).toBe(false);
    for (const record of watch.takeRecords()) removed.push(...record.removedNodes);
    watch.disconnect();
    expect(removed.length).toBeGreaterThan(0);
    expect(removed.filter((node) => node.contains(frame))).toEqual([]);
    expect(frame.isConnected).toBe(true);
  });
  it("keeps a hidden picture independent of its twin and restores hidden sent media after cache eviction", () => {
    onTestFinished(installAttachmentSheet((sheet, file) => inlineAttachment(sheet, file, async () => undefined)));
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup");
    document.body.replaceChildren(view.element);
    onTestFinished(() => view.dispose());
    const picture = "![Home](/repo/home.png)";
    for (let id = 1; id <= 160; id++) history.reply(reply(id, "answer", id === 160 ? picture + "\n\n" + picture : "Older"), at(9, 0) + id * 360_000);
    history.submit("sent", "sup", "Attached file: /repo/art-one/sent.png", at(9, 0) + 161 * 360_000);
    history.acknowledge({ client_ref: "sent", notification_id: 161, target: "sup", stamped: true });
    view.update();
    const toggles = () => [...view.element.querySelectorAll<HTMLButtonElement>(".media-window-toggle")];
    const second = toggles()[1]!;
    second.click();
    const sent = toggles()[2]!;
    sent.click();
    for (const notificationId of [1, 41, 81, 121, 160]) {
      view.element.dispatchEvent(new CustomEvent("conversation-reveal-turn", { detail: { history, notificationId } }));
    }
    expect(toggles()[1]).not.toBe(second);
    expect(toggles()[2]).not.toBe(sent);
    expect(toggles().map(button => button.textContent)).toEqual(["Hide", "Show", "Show"]);
  });
  it("opens a bounded tail and exposes cached older turns before fetching another page", () => {
    const history = new ConversationHistory();
    const fetchEarlier = vi.fn();
    const view = new ConversationView(document, history, { supervisor: "sup", hasEarlier: () => true, loadEarlier: fetchEarlier });
    document.body.replaceChildren(view.element);
    for (let id = 1; id <= 240; id++) history.reply(reply(id, "answer"), at(9, 0) + id * 1000);
    view.update();
    const coldShortCount = view.element.querySelectorAll(".conversation-turn").length;
    expect(coldShortCount).toBeLessThanOrEqual(80);
    expect(view.element.querySelector('[data-key="reply:240"]')).not.toBeNull();
    expect(view.element.querySelector('[data-key="reply:1"]')).toBeNull();
    const first = view.element.querySelector<HTMLElement>(".conversation-turn")!.dataset.key;
    view.element.querySelector<HTMLButtonElement>(".conversation-load-earlier")!.click();
    expect(fetchEarlier).not.toHaveBeenCalled();
    expect(view.element.querySelector('[data-key="reply:1"]')).toBeNull();
    expect(view.element.querySelector<HTMLElement>(".conversation-turn")!.dataset.key).not.toBe(first);
    expect(view.element.querySelectorAll(".conversation-turn").length).toBeLessThanOrEqual(80);
    view.jump.click();
    expect(view.element.querySelector('[data-key="reply:240"]')).not.toBeNull();
    view.dispose();
    const longHistory = new ConversationHistory();
    for (let id = 1; id <= 240; id++) longHistory.reply(reply(id, "answer", "Long release evidence. ".repeat(60)), at(9, 0) + id * 1000);
    const longView = new ConversationView(document, longHistory, "sup");
    document.body.replaceChildren(longView.element); longView.update();
    expect(longView.element.querySelectorAll(".conversation-turn").length).toBeLessThan(coldShortCount);
    expect(longView.element.querySelector('[data-key="reply:240"]')).not.toBeNull();
    longView.dispose();
  });
  it("keeps a covered scroll frame free of thread derivation and row measurements", () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => { frames.push(callback); return frames.length; });
    onTestFinished(() => { vi.unstubAllGlobals(); });
    const history = new ConversationHistory();
    for (let id = 1; id <= 240; id++) history.reply(reply(id, "answer"), at(9, 0) + id * 1000);
    const view = new ConversationView(document, history, "sup");
    document.body.replaceChildren(view.element);
    view.update();
    for (let pass = 0; pass < 3; pass++) for (const frame of frames.splice(0)) frame(0);
    Object.defineProperty(view.element, "clientHeight", { configurable: true, value: 600 });
    Object.defineProperty(view.element, "scrollHeight", { configurable: true, value: 20000 });
    view.update();
    for (let pass = 0; pass < 3; pass++) for (const frame of frames.splice(0)) frame(0);
    view.element.scrollTop = 18000;
    const rows = [...view.element.querySelectorAll<HTMLElement>(".msgs > .turn")];
    const rect = (top: number, bottom: number) => ({ top, bottom, height: bottom - top }) as DOMRect;
    vi.spyOn(view.element, "getBoundingClientRect").mockReturnValue(rect(0, 600));
    const measurements = rows.map((row, index) => vi.spyOn(row, "getBoundingClientRect").mockReturnValue(rect(-1200 + index * 300, -900 + index * 300)));
    const visible = vi.spyOn(history, "visibleEvents");
    view.element.dispatchEvent(new Event("scroll"));
    const before = measurements.map(spy => spy.mock.calls.length);
    for (const frame of frames.splice(0)) frame(0);
    expect(visible).not.toHaveBeenCalled();
    expect(measurements.slice(1, -1).map(spy => spy.mock.calls.length)).toEqual(before.slice(1, -1));
    measurements[0]!.mockReturnValue(rect(20, 320));
    view.element.dispatchEvent(new Event("scroll"));
    for (const frame of frames.splice(0)) frame(0);
    expect(visible, "crossing the rendered edge reuses the history model").not.toHaveBeenCalled();
    expect(measurements[1]!.mock.calls.length).toBeGreaterThan(before[1]!);
    history.reply(reply(241, "answer", "Newly arrived"), at(9, 5));
    view.jump.click();
    expect(visible).toHaveBeenCalledTimes(1);
    expect(view.element.textContent).toContain("Newly arrived");
    view.dispose();
  });
  it("shows session dividers and the no-earlier-history marker", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, {
      supervisor: "sup",
      historyEnd: () => true,
    });
    document.body.replaceChildren(view.element);
    history.submit("a", "sup", "Older", at(9, 0), undefined, "factory-old");
    history.reply(reply(1, "answer", "Reply"), at(9, 1), "factory-old");
    view.update();
    expect(view.element.querySelector(".history-end")?.textContent).toBeTruthy();
    expect(view.element.querySelector(".session-divider")?.textContent).toMatch(new RegExp("(?=[\\s\\S]*9)(?=[\\s\\S]*00)"));
  });
  it("shows the empty state instead of the history marker for an empty loaded page", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "sup", historyEnd: () => true, working: () => true });
    document.body.replaceChildren(view.element);
    view.update();

    expect(view.element.querySelector<HTMLElement>(".empty")?.hidden).toBe(false);
    expect(view.element.querySelector(".said")?.textContent).toBeTruthy();
    expect(view.element.querySelector(".history-end")).toBeNull();
    expect(view.element.querySelector(".working")).toBeNull();
  });
  it("shows a loading line, not the empty state, until the first history page lands (cas-04ee)", () => {
    const history = new ConversationHistory();
    let loading = true;
    const opened = Date.now() - 600;
    const view = new ConversationView(document, history, { supervisor: "sup", loadingHistory: () => loading, openingSince: () => opened });
    document.body.replaceChildren(view.element);
    view.update();
    const empty = view.element.querySelector<HTMLElement>(".empty")!;
    expect(empty.hidden).toBe(false);
    expect(empty.dataset.state).toBe("loading");
    expect(empty.querySelector('[role="status"]')?.textContent).toBeTruthy();
    const delays = [...empty.querySelectorAll<HTMLElement>(".conversation-loading .dots i")].map((dot) => parseInt(dot.style.animationDelay, 10));
    expect(delays).toHaveLength(3);
    expect(delays[0]).toBeGreaterThan(300); expect(delays[0]).toBeLessThanOrEqual(400);
    expect(delays[1] - delays[0]).toBe(200); expect(delays[2] - delays[0]).toBe(400);

    loading = false; view.update();
    expect(empty.dataset.state).toBe("empty");
    expect(empty.querySelector(".said")?.textContent).toBeTruthy();
    loading = true; history.reply(reply(1, "answer", "Ready."), at(9, 0)); view.update();
    expect(empty.hidden).toBe(true);
    expect(view.element.querySelector(".msgs")?.textContent).toContain("Ready.");
  });
  it("coalesces status runs into one quiet line and shows the working indicator while executing", () => {
    const history = new ConversationHistory();
    let working = false;
    const view = new ConversationView(document, history, { supervisor: "sup", working: () => working }); document.body.replaceChildren(view.element);
    history.reply(reply(1, "status", "Gate started"), at(9, 49)); history.reply(reply(2, "status", "gate 11 of 14"), at(9, 55)); view.update();
    const line = view.element.querySelector<HTMLElement>(".coalesce");
    expect(view.element.querySelectorAll(".coalesce")).toHaveLength(1);
    expect(line?.textContent).toContain("gate 11 of 14"); expect(line?.dataset.count).toBe("2");
    expect(view.element.querySelector(".working")).toBeNull();
    working = true; view.refreshWorking();
    expect(view.element.querySelector(".msgs > :last-child .working")?.textContent).toContain("working");
    working = false; view.refreshWorking();
    expect(view.element.querySelector(".working")).toBeNull();
  });
  it("shows each progress note apart from the answer and leaves the question open (cas-8e45)", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.hydrateSend({ notification_id: 1, target: "supervisor", text: "Is the sample build ready?", state: "delivered", stamped: true, device_id: "phone", at: new Date(at(19, 11)).toISOString() });
    history.reply(reply(2, "answer", "The sample build is ready."), at(19, 12));
    history.reply(reply(3, "progress", "Reading the build log for the sample project."), at(19, 13));
    history.reply(reply(4, "progress", "Two checks left before the summary."), at(19, 13)); view.update();
    expect([...view.element.querySelectorAll(".bub.progress")].map((note) => note.textContent)).toEqual(["Reading the build log for the sample project.", "Two checks left before the summary."]);
    expect(view.element.querySelector('.bub[data-kind="answer"]')!.closest(".turn")!.querySelector(".progress")).toBeNull();
    expect(history.awaitingReply()).toBe(true);
  });
  it("renders the operator's real row 20812 as a full supervisor bubble, not the quiet status line", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(20811, "status", "Gate 11 of 14 targets green"), at(13, 20));
    history.reply(reply(20812, "status", ROW_20812.trim()), at(13, 24)); view.update();
    const bubble = view.element.querySelector<HTMLElement>('.bub[data-kind="status"]');
    expect(bubble).not.toBeNull();
    expect(bubble!.closest(".turn")?.className).toBe("turn sup");
    expect(bubble!.querySelector(".markdown-heading")?.textContent).toBe("Status 13:2xZ. WAITING ON YOU:");
    expect([...bubble!.querySelectorAll("ol.markdown-list > li")].map((li) => li.textContent?.slice(0, 13))).toEqual(["mockup shape ", '"post";', '"run it" — th']);
    expect(bubble!.textContent).toContain("IN FLIGHT: recall re-check, dev-pages cleanup PR. Nothing posted.");
    expect(bubble!.closest(".coalesce")).toBeNull();
    const quiet = view.element.querySelectorAll<HTMLElement>(".coalesce");
    expect(quiet).toHaveLength(1);
    expect(quiet[0]!.textContent).toBe("Gate 11 of 14 targets green");
    expect(quiet[0]!.textContent).not.toContain("WAITING ON YOU");
  });
  it("offers Show full update on a folded run, opens every update, keeps it open across repaints, and closes again", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "status", "Gate started"), at(9, 49)); history.reply(reply(2, "status", "gate 11 of 14"), at(9, 55)); view.update();
    const line = view.element.querySelector<HTMLElement>(".coalesce")!;
    const more = view.element.querySelector<HTMLButtonElement>(".coalesce-expand")!;
    expect(more.hidden).toBe(false);
    expect(more.textContent).toBeTruthy();
    expect(more.getAttribute("aria-expanded")).toBe("false");
    expect(more.getAttribute("aria-controls")).toBe(line.id);
    expect(line.dataset.expanded).toBe("false");
    more.click();
    const open = view.element.querySelector<HTMLElement>(".coalesce")!;
    expect(open.dataset.expanded).toBe("true");
    expect([...open.querySelectorAll("p")].map((p) => p.textContent)).toEqual(["Gate started", "gate 11 of 14"]);
    const less = view.element.querySelector<HTMLButtonElement>(".coalesce-expand")!;
    expect(less.textContent).toBeTruthy(); expect(less.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement).toBe(less);
    history.reply(reply(3, "status", "gate 12 of 14"), at(9, 57)); view.update();
    expect([...view.element.querySelectorAll(".coalesce p")].map((p) => p.textContent)).toEqual(["Gate started", "gate 11 of 14", "gate 12 of 14"]);
    view.element.querySelector<HTMLButtonElement>(".coalesce-expand")!.click();
    const closed = view.element.querySelector<HTMLElement>(".coalesce")!;
    expect(closed.dataset.expanded).toBe("false");
    expect(closed.textContent).toContain("gate 12 of 14");
  });
  it("renders a short status's Markdown instead of showing its markers", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "status", "> [!WARNING]\n> **Blocked:** the queue is red."), at(9, 49));
    history.reply(reply(2, "status", "**Merged.** Gate started"), at(9, 50)); history.reply(reply(3, "status", "**Rebased** `main`"), at(9, 51)); view.update();
    const callout = view.element.querySelector<HTMLElement>('.bub[data-kind="status"] .markdown-callout[data-kind="warning"]')!;
    expect(callout.querySelector("p:last-child strong")?.textContent).toBe("Blocked:");
    const line = view.element.querySelector<HTMLElement>(".coalesce")!;
    expect(line.textContent).toContain("Rebased main");
    expect(line.querySelector("strong")?.textContent).toBe("Rebased");
    expect(line.title).toBe("Merged. Gate started\nRebased main");
    view.element.querySelector<HTMLButtonElement>(".coalesce-expand")!.click();
    expect([...view.element.querySelectorAll(".coalesce p strong")].map((strong) => strong.textContent)).toEqual(["Merged.", "Rebased"]);
  });
  it("hides Show full update on a lone short status that nothing clamps", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "status", "Rebasing"), at(9, 49)); view.update();
    expect(view.element.querySelector<HTMLButtonElement>(".coalesce-expand")?.hidden).toBe(true);
  });
  it("keeps Loading earlier readable: aria-busy on the thread and the working mark while a page loads", () => {
    const history = new ConversationHistory();
    let loading = false;
    const loadEarlier = vi.fn();
    const view = new ConversationView(document, history, { supervisor: "sup", hasEarlier: () => true, loadingEarlier: () => loading, loadEarlier });
    document.body.replaceChildren(view.element);
    history.reply(reply(20812, "status", ROW_20812.trim()), at(13, 24)); view.update();
    const button = view.element.querySelector<HTMLButtonElement>(".conversation-load-earlier")!;
    expect(button.hidden).toBe(false); expect(button.disabled).toBe(false);
    expect(button.textContent).toBeTruthy(); expect(button.querySelector(".dots")).toBeNull();
    expect(view.element.hasAttribute("aria-busy")).toBe(false);
    button.click(); expect(loadEarlier).toHaveBeenCalledTimes(1);
    loading = true; view.update();
    expect(view.element.getAttribute("aria-busy")).toBe("true");
    expect(button.disabled).toBe(true); expect(button.dataset.loading).toBe("true");

    const dots = button.querySelector<HTMLElement>(".dots");
    expect(dots?.getAttribute("aria-hidden")).toBe("true"); expect(dots?.querySelectorAll("i")).toHaveLength(3);
    loading = false; view.update();
    expect(view.element.hasAttribute("aria-busy")).toBe(false);
    expect(button.disabled).toBe(false); expect(button.textContent).toBeTruthy(); expect(button.querySelector(".dots")).toBeNull();
  });
  it("keeps the turn on screen in place when Load earlier adds turns above it (journey F7)", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "sup", hasEarlier: () => true, loadEarlier: () => {} });
    document.body.replaceChildren(view.element);
    history.reply(reply(30, "answer", "Is the gate green?"), at(10, 0));
    history.reply(reply(31, "answer", "Yes, all fourteen targets."), at(10, 1));
    view.update();
    const msgs = view.element.querySelector<HTMLElement>(".msgs")!;
    Object.defineProperty(view.element, "clientHeight", { configurable: true, value: 200 });
    const rect = (top: number, height: number) => ({ top, bottom: top + height, height, left: 0, right: 100, width: 100, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
    let bannerOffset = 0;
    const original = Element.prototype.getBoundingClientRect;
    Element.prototype.getBoundingClientRect = function (this: Element) {
      if (this === view.element) return rect(0, 200);
      const index = [...msgs.querySelectorAll("*")].indexOf(this);
      return index >= 0 ? rect(bannerOffset + 40 + index * 50 - view.element.scrollTop, 50) : original.call(this);
    };
    const bubble = (key: string) => [...msgs.querySelectorAll<HTMLElement>("[data-key]")].find((node) => node.dataset.key === key);
    try {
      const key = "reply:30";
      const before = bubble(key)!.getBoundingClientRect().top;
      view.element.querySelector<HTMLButtonElement>(".conversation-load-earlier")!.click();
      history.reply(reply(10, "answer", "Scheduled for 09:00."), at(9, 0));
      history.reply(reply(11, "answer", "Three workers."), at(9, 1));
      view.update();
      expect(view.element.scrollTop).toBeGreaterThan(0);
      expect(bubble(key)!.getBoundingClientRect().top).toBe(before);
      bannerOffset = 76;
      view.update();
      expect(bubble(key)!.getBoundingClientRect().top).toBe(before);
    } finally {
      Element.prototype.getBoundingClientRect = original;
    }
  });
  it("falls back to data-kind bubbles for ask and blocker when nothing is registered", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "ask", "Fix in-train or ship?"), at(9, 58)); history.reply(reply(2, "blocker", "Gate red."), at(9, 59)); view.update();
    const ask = view.element.querySelector<HTMLElement>('[data-kind="ask"]')!;
    expect(ask.classList.contains("bub")).toBe(true); expect(ask.textContent).toBe("Fix in-train or ship?");
    expect(view.element.querySelector<HTMLElement>('[data-kind="blocker"]')?.classList.contains("bub")).toBe(true);
  });
  it("names the earlier session an answer quotes, and keeps it in this thread (cas-e829)", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply({ ...reply(5, "answer", "The import finished overnight.", 3196243), reply_to_session: "acct-wise-lion-31" }, at(9, 40));
    history.reply(reply(6, "answer", "Same-session answer.", 5), at(9, 41));
    view.update();
    const [cross, same] = [...view.element.querySelectorAll<HTMLElement>('.turn.sup .bub[data-kind="answer"]')];
    expect(cross!.querySelector(".reply-quote")?.textContent).toContain("wise-lion-31");
    expect(cross!.querySelector(".reply-quote")?.getAttribute("title")).toBe("acct-wise-lion-31");
    expect(cross!.dataset.replyTo).toBe("3196243");
    expect(cross!.textContent).toContain("The import finished overnight.");
    expect(same!.querySelector(".reply-quote")).toBeNull();
    expect(view.element.querySelector(".earlier-session")).toBeNull();
  });
  it("lets the reader hide pictures in evidence cells independently", () => {
    const [table] = renderBody(document, reply(1, "answer", "| A | B |\n| --- | --- |\n| ![Before](/a.png) | ![After](/b.png) |"));
    const toggles = table!.querySelectorAll<HTMLButtonElement>("td .media-window-toggle");
    expect(toggles).toHaveLength(2);
    toggles[1]!.click();
    expect([...toggles].map(button => button.textContent)).toEqual(["Hide", "Show"]);
  });
  it("renders a markdown table as an evidence table with toned cells", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(1, "answer", "Every pack:\n\n| pack | cases | result |\n| --- | --- | --- |\n| core | **412** | pass |\n| cli | 318 | 1 flake |"), at(9, 30)); view.update();
    const table = view.element.querySelector<HTMLElement>(".evi")!;
    expect(table.dataset.columns).toBe("3");
    expect(table.querySelector("table tbody")).not.toBeNull();
    expect(table.querySelectorAll(".evi-row")).toHaveLength(3);
    expect(table.querySelector("thead th[scope=col]")?.textContent).toBe("pack");
    expect(table.querySelector(".pass")?.textContent).toBe("pass"); expect(table.querySelector(".flake")?.textContent).toBe("1 flake");
    expect([...table.querySelectorAll('td.evi-number')].map(cell => cell.textContent)).toEqual(["412", "pass", "318", "1 flake"]);
    expect(table.querySelector(".evi-number strong")?.textContent).toBe("412");
    expect(view.element.querySelector(".bub p")?.textContent).toBe("Every pack:");
  });
  it("tones rendered status cells from their outcome rather than zero or negated failures", () => {
    const cells = ["✅ 6 green, 0 red", "3 passed, none failed", "❌ 2 failed", "2 passed, 1 failed", "0 failed"];
    const [table] = renderBody(document, reply(1, "answer", ["| result |", "| --- |", ...cells.map(cell => `| ${cell} |`)].join("\n")));
    const rendered = [...table!.querySelectorAll("tbody td")];
    expect(rendered.map(cell => cell.textContent)).toEqual(cells);
    expect(rendered.map(cell => cell.classList.contains("fail"))).toEqual([false, false, true, true, false]);
  });
  it("aligns each column once, from its rule or its cells, so mixed columns and headers line up (cas-72ff)", () => {
    const table = (rule: string): string[][] => {
      const [evi] = renderBody(document, reply(1, "answer", [
        "| gabber supervisor | soundwave | prowl |", rule,
        "| actually working | 17% | **13%** |",
        "| idle with every worker idle | 53% | **61%** |",
        "| biggest single gap | 8.3 h | **9.3 h** (9:51 PM → 7:10 AM, all 7 workers waiting) |",
        "| worker test time | 39% | not measurable cleanly (~9% proxy). one task ordered **5 full-suite runs** for a flake |",
      ].join("\n")));
      const columns = [...evi!.querySelectorAll("tr")].map(row => [...row.cells].map(cell => cell.dataset.align ?? ""));
      return columns[0]!.map((_, index) => [...new Set(columns.map(row => row[index]!))]);
    };
    expect(table("| --- | --- | --- |")).toEqual([["left"], ["left"], ["left"]]);
    expect(table("| :-- | --: | :--: |")).toEqual([["left"], ["right"], ["center"]]);
    const [numeric] = renderBody(document, reply(1, "answer", "| run | share |\n| --- | --- |\n| a | 17% |\n| b | 53% |"));
    expect([...numeric!.querySelectorAll("tr")].map(row => row.cells[1]!.dataset.align)).toEqual(["right", "right", "right"]);
  });
  it("renders a blank corner header as an empty cell, not a nameless column header, with copy attached below (cas-0e5e)", () => {
    const [table] = renderBody(document, reply(1, "answer", "| | time |\n|---|---:|\n| bubble says delivered | 1.05 s |"));
    const head = [...table!.querySelectorAll("thead tr > *")];
    expect(head.map(cell => [cell.tagName, cell.textContent])).toEqual([["TD", ""], ["TH", "time"]]);
    expect(table!.querySelectorAll("th:empty")).toHaveLength(0);
    expect([...table!.children].map(child => child.className)).toEqual(["evi-scroll", "evi-actions", "evi-status"]);
  });
  it.each(["answer", "status"] as const)("copies a %s table as original Markdown or spreadsheet CSV and recovers after a clipboard refusal", async (kind) => {
    const markdown = '| item | note | result |\r\n| --- | --- | --- |\r\n| `a\\|b` | said "ready", now | **pass** |\r\n| /repo/out.xlsx | [Workbook](/repo/out.xlsx) | =1 |';
    onTestFinished(registerReplyImageResolver(async reference => ({ ok: true, view: { artifact_id: reference, url: "https://machine.test/out.xlsx", name: "out.xlsx", mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet", size_bytes: 2048 } })));
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    onTestFinished(() => { Reflect.deleteProperty(navigator, "clipboard"); });
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
    history.reply(reply(0, "status", "Checking evidence"), at(9, 29));
    history.reply(reply(1, kind, markdown), at(9, 30)); view.update();
    expect(view.element.querySelector(".coalesce")?.textContent).toContain("Checking evidence");
    expect([...view.element.querySelectorAll("thead th")].map(cell => cell.textContent)).toEqual(["item", "note", "result"]);
    const table = view.element.querySelector<HTMLElement>(".evi")!;
    await vi.waitFor(() => expect(table.querySelectorAll(".reply-file-card")).toHaveLength(2));
    const buttons = [...table.querySelectorAll<HTMLButtonElement>(".evi-actions button")];
    const status = table.querySelector(".evi-status")!;
    buttons.find(button => button.textContent === "Copy Markdown")!.click();
    await vi.waitFor(() => expect(status.textContent).toEqual("Markdown copied"));
    expect(writeText).toHaveBeenLastCalledWith(markdown);
    const csv = buttons.find(button => button.textContent === "Copy CSV")!;
    csv.click();
    await vi.waitFor(() => expect(status.textContent).toEqual("CSV copied"));
    expect(writeText).toHaveBeenLastCalledWith('item,note,result\r\na|b,"said ""ready"", now",pass\r\n/repo/out.xlsx,Workbook,\'=1');
    writeText.mockRejectedValueOnce(new Error("Permission denied"));
    csv.click();
    await vi.waitFor(() => expect(status.textContent).toContain("Copy failed"));
    expect(csv.disabled).toBe(false);
    csv.click();
    await vi.waitFor(() => expect(status.textContent).toEqual("CSV copied"));
    view.dispose();
  });
  it("clears copy success after its own timeout while preserving a later clipboard refusal (cas-4800)", async () => {
    vi.useFakeTimers();
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    onTestFinished(() => { vi.useRealTimers(); Reflect.deleteProperty(navigator, "clipboard"); });
    const [table] = renderBody(document, reply(1, "answer", "| item | result |\n| value | pass |"));
    document.body.replaceChildren(table!);
    const [markdown, csv] = [...table!.querySelectorAll<HTMLButtonElement>("button")];
    const status = table!.querySelector('[role="status"]')!;
    markdown!.click(); await vi.advanceTimersByTimeAsync(0);
    expect(status.textContent).toBeTruthy();
    await vi.advanceTimersByTimeAsync(1000);
    csv!.click(); await vi.advanceTimersByTimeAsync(0);
    expect(status.textContent).toBeTruthy();
    await vi.advanceTimersByTimeAsync(1000);
    expect(status.textContent).toBeTruthy();
    await vi.advanceTimersByTimeAsync(1000);
    expect(status.textContent).toBe("");
    csv!.click(); await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(1000);
    writeText.mockRejectedValueOnce(new Error("Permission denied"));
    csv!.click(); await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(2000);
    expect(status.textContent).toBeTruthy();
    expect(csv!.disabled).toBe(false);
  });
  it("renders markdown bodies in the thread and a plain-text waiting bookmark", () => {
    const unregister = registerTurnRenderer("ask", (_reply, context) => {
      const object = context.document.createElement("div"); object.className = "obj"; object.append(...context.body()); return object;
    });
    try {
      const history = new ConversationHistory();
      history.hydrateReply({ notification_id: 7, reply_to: null, message: "**Hydrated**\n\n- history", summary: "", device_id: "d", at: "2026-09-21T09:30:00Z" });
      history.reply(reply(8, "ask", "**Pinned**\n\n- choose"), at(9, 31));
      const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element, view.pinned); view.update();
      expect(view.element.querySelector('.turn.sup strong')?.textContent).toBe("Hydrated");
      expect(view.element.querySelector('.turn.sup .markdown-list li')?.textContent).toBe("history");
      expect(view.element.querySelector('.obj strong')?.textContent).toBe("Pinned");
      expect(view.element.querySelector('.obj .markdown-list li')?.textContent).toBe("choose");
      expect(view.pinned.querySelector(".pinned-bar-text")?.textContent).toBe("Pinned");
      expect(view.pinned.querySelector(".obj")).toBeNull();
    } finally { unregister(); }
  });
  it("says what a live send waits for once its receipt is a few seconds late (cas-97d58 F18)", () => {
    vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(at(12, 0));
    try {
      const history = new ConversationHistory();
      const view = new ConversationView(document, history, { supervisor: "sup", machine: "Atlas · Linux" }); document.body.replaceChildren(view.element);
      history.submit("x", "sup", "Ship it", Date.now()); view.update();
      const line = () => view.element.querySelector('.conversation-turn[data-state="sending"] .conversation-delivery')?.textContent;
      expect(line()).toBeTruthy();
      vi.setSystemTime(Date.now() + CONFIRM_CUE_MS - 1); view.update();
      expect(line()).toBeTruthy();
      vi.setSystemTime(Date.now() + 1); view.update();
      expect(line()).toContain("Atlas");
      expect(history.events[0]).toMatchObject({ value: { state: "sending" } });
      expect(history.nextConfirmCue(Date.now() - 2_000)).toBe(2_000);
    } finally { vi.useRealTimers(); }
  });
  it("shows sending and refused states on the operator pebble with an edit affordance", () => {
    const history = new ConversationHistory();
    const edit = vi.fn();
    const view = new ConversationView(document, history, { supervisor: "sup", editMessage: edit }); document.body.replaceChildren(view.element);
    history.submit("x", "sup", "Ship it", at(9, 0)); view.update();
    expect(view.element.querySelector('.conversation-turn[data-state="sending"] .conversation-delivery')?.textContent).toBeTruthy();
    history.reject("x", "forbidden"); view.update();
    const refused = view.element.querySelector<HTMLElement>('.conversation-turn[data-state="error"]')!;
    expect(refused.querySelector(".conversation-delivery")?.textContent).toBeTruthy();
    refused.querySelector("button")!.click(); expect(edit).toHaveBeenCalledWith("Ship it", expect.objectContaining({ id: "x" }));
  });
  it("marks a refused send as not sent: warning glyph, a Not sent lead, the reason, then Edit and Retry (P8, cas-b1ee)", () => {
    const history = new ConversationHistory();
    const edit = vi.fn(); const retry = vi.fn();
    const view = new ConversationView(document, history, { supervisor: "sup", editMessage: edit, retryMessage: retry }); document.body.replaceChildren(view.element);
    history.submit("x", "sup", "Ship it", at(9, 0), 52); history.reject("x", "forbidden"); view.update();
    const refused = view.element.querySelector<HTMLElement>('.turn.you .bub[data-state="error"]')!;
    const label = refused.querySelector<HTMLElement>(".conversation-refused")!;
    expect(label.getAttribute("role")).toBe("status");
    expect(label.querySelector("svg.warn")?.getAttribute("aria-hidden")).toBe("true");
    expect(refused.dataset.state).toBe("error");
    expect(label.querySelector(".conversation-refused-reason")?.firstChild?.textContent).toBeTruthy();
    expect(label.querySelector(".conversation-refused-next")?.textContent).toBeTruthy();
    expect(label.textContent).not.toContain("forbidden");
    const buttons = [...refused.querySelectorAll<HTMLButtonElement>(".conversation-actions button")];
    expect(buttons.map((button) => button.className)).toEqual(["conversation-edit", "conversation-retry"]);
    expect(buttons.every(button => Boolean(button.getAttribute("aria-label")))).toBe(true);
    buttons[0]!.click(); expect(edit).toHaveBeenCalledWith("Ship it", expect.objectContaining({ id: "x" }));
    buttons[1]!.click(); expect(retry).toHaveBeenCalledWith(expect.objectContaining({ id: "x", text: "Ship it", replyTo: 52, state: "error" }));
    const take = vi.fn();
    const controlled = new ConversationView(document, history, { supervisor: "sup", editMessage: edit, retryMessage: retry, takeControl: take }); controlled.update();
    const withControl = [...controlled.element.querySelectorAll<HTMLButtonElement>('.bub[data-state="error"] .conversation-actions button')];
    expect(withControl.map((button) => [button.className, button.type])).toEqual([["conversation-take-control", "button"], ["conversation-edit", "button"], ["conversation-retry", "button"]]);
    expect(withControl.every(button => Boolean(button.getAttribute("aria-label")))).toBe(true);
    withControl[0]!.click(); expect(take).toHaveBeenCalledWith(expect.objectContaining({ id: "x", state: "error" }));
    let held = false;
    const leased = new ConversationView(document, history, { supervisor: "sup", editMessage: edit, retryMessage: retry, takeControl: take, controlHeld: () => held }); document.body.replaceChildren(leased.element); leased.update();
    const leasedBubble = () => leased.element.querySelector<HTMLElement>('.bub[data-state="error"]')!;
    expect(leasedBubble().querySelector(".conversation-take-control")).not.toBeNull();
    leasedBubble().querySelector<HTMLButtonElement>(".conversation-take-control")!.focus();
    held = true; leased.update();
    expect(document.activeElement).toBe(leasedBubble().querySelector(".conversation-retry"));
    expect(leasedBubble().querySelector(".conversation-take-control")).toBeNull();
    expect(leasedBubble().querySelector(".conversation-refused")?.textContent).toBeTruthy();
    expect([...leasedBubble().querySelectorAll(".conversation-actions button")].map((button) => button.className)).toEqual(["conversation-edit", "conversation-retry"]);
    held = false; leased.update();
    expect(leasedBubble().querySelector(".conversation-take-control")).not.toBeNull();
    expect(document.activeElement).toBe(leasedBubble().querySelector(".conversation-retry"));
    expect(leasedBubble().querySelector(".conversation-refused-next")?.textContent).toBeTruthy();
    let holder: string | undefined;
    const contested = new ConversationView(document, history, { supervisor: "sup", editMessage: edit, retryMessage: retry, takeControl: take, controlHolder: () => holder }); document.body.replaceChildren(contested.element); contested.update();
    const contestedBubble = () => contested.element.querySelector<HTMLElement>('.bub[data-state="error"]')!;
    contestedBubble().querySelector<HTMLButtonElement>(".conversation-take-control")!.focus();
    holder = "Studio iPad"; contested.update();
    expect(contestedBubble().querySelector(".conversation-refused-next")?.textContent).toBeTruthy();
    expect(document.activeElement).toBe(contestedBubble().querySelector(".conversation-take-control"));
    const waiting = contestedBubble().querySelector<HTMLButtonElement>(".conversation-take-control")!;
    expect(waiting.textContent).toBeTruthy();
    expect(waiting.getAttribute("aria-label")).toBeTruthy();
    expect(waiting.getAttribute("aria-disabled")).toBe("true");
    const takesBefore = take.mock.calls.length;
    waiting.click();
    expect(take.mock.calls.length, "a waiting control does not ask the hub again").toBe(takesBefore);
    holder = undefined; contested.update();
    expect(contestedBubble().querySelector(".conversation-refused-next")?.textContent).toBeTruthy();
    const released = contestedBubble().querySelector<HTMLButtonElement>(".conversation-take-control")!;
    expect(released.textContent).toBeTruthy();
    expect(released.getAttribute("aria-label")).toBeTruthy();
    expect(released.hasAttribute("aria-disabled")).toBe(false);
    released.click();
    expect(take.mock.calls.length).toBe(takesBefore + 1);
    const other = new ConversationHistory();
    other.submit("z", "sup", "Late answer", at(9, 2), 7); other.reject("z", "semantic message enqueue failed: in_reply_to notification 7 does not exist");
    const stale = new ConversationView(document, other, { supervisor: "sup", editMessage: edit, retryMessage: retry, takeControl: take }); stale.update();
    expect(stale.element.querySelector(".conversation-take-control")).toBeNull();
    expect(stale.element.querySelector(".conversation-retry")).not.toBeNull();
    const bare = new ConversationView(document, history, "sup"); bare.update();
    expect(bare.element.querySelector('.bub[data-state="error"] .conversation-refused')).not.toBeNull();
    expect(bare.element.querySelector(".conversation-actions")).toBeNull();
    history.submit("y", "sup", "Again", at(9, 1)); view.update();
    const sending = view.element.querySelector<HTMLElement>('.bub[data-state="sending"]')!;
    expect(sending.querySelector(".conversation-delivery")?.textContent).toBeTruthy();
    expect(sending.querySelector(".conversation-refused, .conversation-actions")).toBeNull();
  });
  it("turns a send whose receipt never came into Not confirmed with Retry, not Sending… forever (cas-1622)", () => {
    const history = new ConversationHistory();
    const retry = vi.fn();
    const view = new ConversationView(document, history, { supervisor: "sup", project: "cas-src", editMessage: vi.fn(), retryMessage: retry }); document.body.replaceChildren(view.element);
    history.submit("x", "sup", "Is the gate green?", at(9, 0), 52);
    expect(history.unconfirmSilent(at(9, 0) + RECEIPT_TIMEOUT_MS - 1)).toEqual([]);
    view.update();
    expect(view.element.querySelector('.bub[data-state="sending"] .conversation-delivery')).not.toBeNull();
    expect(history.unconfirmSilent(at(9, 0) + RECEIPT_TIMEOUT_MS)).toEqual(["x"]);
    view.update();
    const bubble = view.element.querySelector<HTMLElement>('.turn.you .bub[data-state="unconfirmed"]')!;
    const label = bubble.querySelector<HTMLElement>(".conversation-unconfirmed")!;
    expect(label.getAttribute("role")).toBe("status");
    expect(label.querySelector("svg.warn")?.getAttribute("aria-hidden")).toBe("true");
    expect(label.textContent).toBeTruthy();
    const buttons = [...bubble.querySelectorAll<HTMLButtonElement>(".conversation-actions button")];
    expect(buttons).toHaveLength(1);
    expect(buttons[0].classList.contains("conversation-retry")).toBe(true);
    expect(buttons[0].getAttribute("aria-label")).toBeTruthy();
    buttons[0]!.click(); expect(retry).toHaveBeenCalledWith(expect.objectContaining({ id: "x", text: "Is the gate green?", replyTo: 52, state: "unconfirmed" }));
    expect(history.acknowledge({ client_ref: "x", notification_id: 60, target: "sup", stamped: true })).toBe(true);
    view.update();
    expect(view.element.querySelector(".conversation-unconfirmed")).toBeNull();
    expect(view.element.querySelector(".conversation-delivered")?.textContent).toBeTruthy();
  });
  it("settles a Not confirmed send once the supervisor replies after it: no warning, no Retry, a quiet Send again (journey F10, cas-470e)", () => {
    const history = new ConversationHistory();
    const retry = vi.fn();
    const view = new ConversationView(document, history, { supervisor: "calm-otter-4", retryMessage: retry }); document.body.replaceChildren(view.element);
    history.submit("x", "calm-otter-4", "Kick off the Mac tests.", at(9, 0));
    history.reply(reply(60, "answer", "Still building."), at(9, 0) + 1_000, undefined, undefined, at(9, 0) + 1_000);
    history.unconfirmSilent(at(9, 0) + RECEIPT_TIMEOUT_MS);
    view.update();
    const bubble = () => view.element.querySelector<HTMLElement>('.turn.you .bub[data-state="unconfirmed"]')!;
    expect(bubble().dataset.settled).toBeUndefined();
    expect(bubble().querySelectorAll(".conversation-retry")).toHaveLength(1);
    history.reply(reply(61, "answer", "Tests are running on the Mac."), at(9, 2), undefined, undefined, at(9, 2));
    view.update();
    const settled = bubble();
    expect(settled.dataset.settled).toBe("true");
    const label = settled.querySelector<HTMLElement>(".conversation-unconfirmed.conversation-settled")!;
    expect(label.getAttribute("role")).toBe("status");
    expect(label.textContent).toBeTruthy();
    expect(label.querySelector("svg.warn")).toBeNull();
    expect(settled.querySelector(".conversation-retry")).toBeNull();
    const again = settled.querySelectorAll<HTMLButtonElement>(".conversation-send-again");
    expect(again).toHaveLength(1);
    expect(again[0].textContent).toBeTruthy();
    expect(again[0].getAttribute("aria-label")).toBeTruthy();
    again[0].click();
    expect(retry).toHaveBeenCalledTimes(1);
    expect(retry.mock.calls[0][0]).toMatchObject({ text: "Kick off the Mac tests.", state: "unconfirmed" });
    expect(history.repliedSince(history.events.find((event) => event.kind === "send")!.value as never)).toBe(true);
  });
  it("names each message group's speaker and time for assistive tech (cas-17e3)", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "sup" }); document.body.replaceChildren(view.element);
    history.submit("a", "sup", "Are we back?", at(12, 45));
    history.reply(reply(2, "answer", "Back. Nothing was lost."), at(12, 45));
    history.reply(reply(3, "status", "gate 1 of 3"), at(12, 46)); history.reply(reply(4, "status", "gate 2 of 3"), at(12, 46));
    view.update();
    const groups = [...view.element.querySelectorAll<HTMLElement>('.msgs [role="group"]')];
    expect(groups.map((group) => group.getAttribute("aria-label")?.replace(/(?:[A-Z][a-z]{2} \d{1,2}(?: \d{4})?, )?\d{1,2}:\d{2}\s[AP]M/, "<t>"))).toEqual(["You, <t>", "sup, <t>", "sup, status, <t>"]);
    for (const time of view.element.querySelectorAll(".msgs time")) expect(time.getAttribute("aria-hidden")).toBe("true");
  });
  it("distinguishes queued acceptance from transport delivery across replay until the reply lands (F5, journey F4)", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "sup" }); document.body.replaceChildren(view.element);
    history.submit("a", "sup", "First", at(9, 0)); view.update();
    expect(view.element.querySelector(".conversation-delivered")).toBeNull();
    history.acknowledge({ client_ref: "a", notification_id: 10, target: "sup", stamped: true }); view.update();
    const delivered = view.element.querySelector<HTMLElement>('.bub[data-state="acknowledged"] .conversation-delivered')!;
    expect(delivered.textContent).toBeTruthy();
    expect(delivered.getAttribute("role")).toBe("status");
    expect(delivered.querySelector("svg.tick")?.getAttribute("aria-hidden")).toBeUndefined();
    history.submit("b", "sup", "Second", at(9, 1)); view.update();
    expect(view.element.querySelectorAll(".conversation-delivered")).toHaveLength(1);
    expect(view.element.querySelector('.bub[data-state="sending"] .conversation-delivery')?.textContent).toBeTruthy();
    history.reply({ notification_id: 12, reply_to: null, message: "Gate run 2 of 3 is going.", summary: "", device_id: "d" }, at(9, 2)); view.update();
    expect([...view.element.querySelectorAll(".conversation-delivered")].map((node) => node.closest(".bub")?.querySelector("p")?.textContent)).toEqual(["First"]);
    history.acknowledge({ client_ref: "b", notification_id: 11, target: "sup", stamped: true }); view.update();
    expect([...view.element.querySelectorAll(".conversation-delivered")].map((node) => node.closest(".bub")?.querySelector("p")?.textContent)).toEqual(["First", "Second"]);
    const confirmed = { notification_id: 10, target: "sup", text: "First", state: "delivered" as const, stamped: true, device_id: "phone", at: new Date(at(9, 0)).toISOString() };
    history.hydrateSend(confirmed); view.update();
    expect(view.element.querySelector('.bub[data-state="delivered"] .conversation-delivered')?.textContent).toBeTruthy();
    history.acknowledge({ client_ref: "a", notification_id: 10, target: "sup", stamped: true });
    history.hydrateSend({ ...confirmed, state: "acknowledged" }); view.update();

    const other = new ConversationHistory();
    other.hydrateSend({ ...confirmed, state: "acknowledged" });
    const otherView = new ConversationView(document, other, { supervisor: "sup" }); otherView.update();
    expect(otherView.element.querySelector('.conversation-delivered')?.textContent).toBeTruthy();
    other.hydrateSend({ ...confirmed, state: "acknowledged", pane_hold: "Held: your pane draft is unsent" }); otherView.update();
    expect(otherView.element.querySelector('.conversation-pane-hold')?.textContent).toBe("Held: your pane draft is unsent");
    other.hydrateSend(confirmed); otherView.update();
    expect(otherView.element.querySelector('.conversation-pane-hold')).toBeNull();

    history.reply({ notification_id: 13, reply_to: 10, message: "Done.", summary: "", device_id: "d" }, at(9, 3)); view.update();
    expect([...view.element.querySelectorAll(".conversation-delivered")].map((node) => node.closest(".bub")?.querySelector("p")?.textContent)).toEqual(["Second"]);
    const hydrated = history.events.find((event) => event.kind === "send" && event.value.id === "a")!.value as never as { sentAt?: number; state: string };
    expect(history.showsDeliveryStatus({ ...hydrated, sentAt: undefined, state: "acknowledged" } as never)).toBe(true);
  });
  it("retires a refused send once its edited version is sent: collapsed, no Retry (F6)", () => {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "sup", editMessage: vi.fn(), retryMessage: vi.fn() }); document.body.replaceChildren(view.element);
    history.submit("bad", "sup", "Ship it without the gate.", at(9, 0)); history.reject("bad", "forbidden"); view.update();
    expect(history.preview()).toContain("Ship it without the gate.");
    expect(history.retireRefused("missing")).toBe(false);
    expect(history.retireRefused("bad")).toBe(true);
    history.submit("good", "sup", "Ship it after the gate passes.", at(9, 1)); view.update();
    const retired = view.element.querySelector<HTMLElement>('.bub[data-state="error"]')!;
    expect(retired.dataset.replaced).toBe("true");
    expect(retired.querySelector(".conversation-replaced")?.textContent).toBeTruthy();
    expect(retired.querySelector(".conversation-actions, .conversation-retry, .conversation-edit")).toBeNull();
    expect(history.preview()).toContain("Ship it after the gate passes.");
    expect(history.retireRefused("good")).toBe(false);
  });
  it("never previews unsent text as said, and skips a retired refusal (F6)", () => {
    const history = new ConversationHistory();
    expect(history.preview()).toBeUndefined();
    history.reply({ notification_id: 1, reply_to: null, message: "Ready.", summary: "", device_id: "d" }, at(9, 0));
    history.submit("bad", "sup", "Wrong", at(9, 1)); history.reject("bad", "forbidden");
    expect(history.preview()).toContain("Wrong");
    history.retireRefused("bad");
    expect(history.preview()).toBe("Ready.");
  });
  it("places a new send after every turn already shown, even when the machine's clock runs ahead (cas-ce17)", () => {
    const history = new ConversationHistory();
    const now = Date.now();
    history.hydrateReply({ notification_id: 51, reply_to: null, message: "The gate went red.", summary: "", device_id: "d", kind: "blocker", attachments: [], at: new Date(now + 300_000).toISOString() }, now);
    history.receive({ notification_id: 52, reply_to: null, message: "Fix or ship?", summary: "", device_id: "d", kind: "ask", options: ["Fix", "Ship"] }, now);
    expect(history.waiting().map((reply) => reply.notification_id)).toEqual([51, 52]);
    history.submit("answer", "sup", "Fix", now, 52);
    expect(history.events.at(-1)).toMatchObject({ kind: "send", value: { id: "answer" } });
    expect(history.waiting()).toEqual([]);
    history.receive({ notification_id: 53, reply_to: null, message: "A second gate went red.", summary: "", device_id: "d", kind: "blocker" }, Date.now());
    expect(history.waiting().map((reply) => reply.notification_id)).toEqual([53]);
    expect(history.events.at(-1)).toMatchObject({ kind: "reply", value: { notification_id: 53 } });
  });
  it("marks a turn from a machine clock ahead quietly, at its arrival time, with no future day (cas-1f13)", () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date(2026, 0, 15, 12, 0, 0));
    onTestFinished(() => { vi.useRealTimers(); });
    const history = new ConversationHistory();
    const now = Date.now() - 180_000;
    history.hydrateReply({ notification_id: 61, reply_to: null, message: "Mac build is queued.", summary: "", device_id: "d", kind: "answer", attachments: [], at: new Date(now + 86_400_000).toISOString() }, now);
    const view = new ConversationView(document, history, { supervisor: "calm-otter-4" }); document.body.replaceChildren(view.element); view.update();
    expect([...view.element.querySelectorAll(".day")].map((day) => day.textContent)).toEqual(["Today"]);
    const group = view.element.querySelector<HTMLElement>('.turn.sup[role="group"]')!;
    const clock = clockLabel(now);
    expect(group.getAttribute("aria-label")).toBeTruthy();
    const time = group.querySelector<HTMLElement>(":scope > time")!;
    expect(time.textContent).toContain(String(clock));
    expect(time.querySelector(".clock-ahead")).not.toBeNull();
    expect(time.title).toBeTruthy();
    history.receive({ notification_id: 62, reply_to: null, message: "Started.", summary: "", device_id: "d", kind: "answer" }, now + 60_000);
    history.submit("s", "calm-otter-4", "Thanks", now + 61_000); view.update();
    expect(group.querySelector(".clock-ahead")).not.toBeNull();
    const you = view.element.querySelector<HTMLElement>('.turn.you[role="group"]')!;
    expect(you.querySelector(".clock-ahead")).toBeNull();
  });
  it("discards only a refused send when a retry replaces it", () => {
    const history = new ConversationHistory();
    history.submit("ok", "sup", "Fine", at(9, 0)); history.submit("bad", "sup", "Ship it", at(9, 1)); history.reject("bad", "no access");
    expect(history.discardRefused("ok")).toBe(false);
    expect(history.discardRefused("bad")).toBe(true);
    expect(history.events.map((event) => event.kind === "send" && event.value.id)).toEqual(["ok"]);
    expect(history.discardRefused("bad")).toBe(false);
  });
  it("renders nothing-waiting beside the log with the monogram, the quiet line and the echo, and clears it when a turn arrives", () => {
    const history = new ConversationHistory();
    let echo: string | undefined = "Promoted the hub to production on Monday.";
    const view = new ConversationView(document, history, { supervisor: "calm-heron-5", machine: "Bench", project: "cas-hub-static", echo: () => echo }); document.body.replaceChildren(view.element);
    view.update();
    const empty = view.element.querySelector<HTMLElement>(".empty")!;
    expect(empty.hidden).toBe(false); expect(view.element.querySelector<HTMLElement>(".msgs")?.hidden).toBe(true);
    expect(view.element.querySelector(".msgs")?.children).toHaveLength(0);
    expect(empty.querySelector(".mono")?.textContent).toBe("B");
    expect(empty.querySelector("b")?.textContent).toBe("cas-hub-static");
    expect(empty.querySelector(".proj2")?.textContent).toBe("Bench · calm-heron-5");
    expect(empty.querySelector(".proj2 > .codename")?.textContent).toBe("calm-heron-5");
    expect(empty.querySelector(".said")?.textContent).toContain("cas-hub");
    expect(empty.querySelector(".said .codename")).toBeNull();
    expect(empty.querySelector<HTMLElement>(".proj2")?.title).toBe("Bench · calm-heron-5");
    expect(empty.querySelector("b")?.classList.contains("codename")).toBe(false);
    expect(empty.querySelector(".quiet")?.textContent).toBe("Promoted the hub to production on Monday.");
    echo = undefined; view.update();
    expect(empty.querySelector(".quiet")).toBeNull();
    const bare = new ConversationView(document, new ConversationHistory(), { supervisor: "calm-heron-5", machine: "Bench" });
    bare.update();
    const bareEmpty = bare.element.querySelector<HTMLElement>(".empty")!;
    expect(bareEmpty.querySelector("b.codename")?.textContent).toBe("calm-heron-5");
    expect(bareEmpty.querySelector(".proj2")?.textContent).toBe("Bench");
    history.reply(reply(1, "answer", "Back on it."), at(10, 0)); view.update();
    expect(empty.hidden).toBe(true); expect(view.element.querySelector<HTMLElement>(".msgs")?.hidden).toBe(false);
    expect(empty.children).toHaveLength(0);
  });
  it("lets siblings register kind renderers for ask, blocker and attachment", () => {
    const unregisterAsk = registerTurnRenderer("ask", (reply, ctx) => { const node = ctx.document.createElement("div"); node.className = "obj t-a"; node.append(...ctx.body()); return node; });
    const unregisterSheet = registerTurnRenderer("attachment", (reply, ctx) => { const node = ctx.document.createElement("div"); node.className = "sheet"; node.textContent = ctx.attachment!.name; return node; });
    try {
      const history = new ConversationHistory();
      const view = new ConversationView(document, history, "sup"); document.body.replaceChildren(view.element);
      history.reply({ ...reply(1, "ask", "Fix or ship?"), attachments: [{ artifact_id: "r/1", name: "brief.pdf", mime: "application/pdf", size_bytes: 1, sha256: "a".repeat(64) }] }, at(9, 58));
      history.reply(reply(2, "blocker", "Gate red."), at(9, 59));
      view.update();
      const ask = view.element.querySelector<HTMLElement>('[data-kind="ask"]')!;
      expect(ask.classList.contains("obj")).toBe(true); expect(ask.querySelector("p")?.textContent).toBe("Fix or ship?");
      expect(ask.querySelector(".sheet")?.textContent).toBe("brief.pdf"); expect(ask.querySelector("a")).toBeNull();
      expect(view.element.querySelector<HTMLElement>('[data-kind="blocker"]')?.classList.contains("bub")).toBe(true);
    } finally { unregisterAsk(); unregisterSheet(); }
    const history = new ConversationHistory(); const view = new ConversationView(document, history, "sup");
    history.reply(reply(3, "ask"), at(10, 0)); view.update();
    expect(view.element.querySelector<HTMLElement>('[data-kind="ask"]')?.classList.contains("bub")).toBe(true);
  });
});

describe("earlier reply context (cas-7cb3)", () => {
  it("quotes the question when its history arrives, without opening the earlier session", () => {
    const history = new ConversationHistory(); history.currentSession = "acct-now";
    const view = new ConversationView(document, history, "sup");document.body.replaceChildren(view.element);
    history.reply({ ...reply(8, "answer", "Reconciled overnight.", 700), reply_to_session: "acct-wise-lion-31" }, at(9, 40));view.update();
    expect(view.element.querySelector(".reply-quote")?.textContent).toContain("wise-lion-31");
    history.hydrateSend({notification_id:700,target:"sup",text:"Did the bank feed reconcile?\nPlease check.",state:"acknowledged",stamped:true,device_id:"d",session:"acct-wise-lion-31",at:new Date(at(8,0)).toISOString()});view.update();
    expect(view.element.querySelector(".reply-quote")?.textContent).toContain("wise-lion-31");
    expect(view.element.querySelector(".earlier-session")?.hasAttribute("open")).toBe(false);
    expect(view.element.querySelector(".reply-quote")?.textContent).not.toContain("Please check");
  });
});

describe("a reader scrolling away from the tail is never pinned back (cas-6a9b)", () => {
  function layout(view: ConversationView, content: { height: number }, box: number | (() => number) = 200) {
    let top = 0;
    const height = () => typeof box === "number" ? box : box();
    Object.defineProperty(view.element, "scrollHeight", { configurable: true, get: () => content.height });
    Object.defineProperty(view.element, "clientHeight", { configurable: true, get: height });
    Object.defineProperty(view.element, "scrollTop", {
      configurable: true,
      get: () => top,
      set: (value: number) => { top = Math.max(0, Math.min(value, content.height - height())); },
    });
  }
  function frames() {
    const queue: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => { queue.push(callback); return queue.length; });
    onTestFinished(() => { vi.unstubAllGlobals(); });
    return () => { for (const callback of queue.splice(0)) callback(0); };
  }
  function longThread() {
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, "sup");
    document.body.replaceChildren(view.element);
    const jump = view.element.querySelector<HTMLButtonElement>(".conversation-jump")!;
    return { history, view, jump };
  }
  const readTop = (view: ConversationView) => {
    view.element.scrollTop = 0;
    view.element.dispatchEvent(new Event("scroll"));
  };

  it("keeps the jump row while a reply control is focused, even when scrolling reaches the tail", () => {
    const flush = frames();
    const { history, view, jump } = longThread();
    onTestFinished(() => view.dispose());
    const content = { height: 1400 };
    layout(view, content);
    history.reply(reply(1, "answer", "~~~text\nRead this file\n~~~"), at(10, 0));
    view.update(); flush(); flush();
    readTop(view);
    const control = view.element.querySelector<HTMLButtonElement>(".code-frame button")!;
    control.focus();
    view.element.scrollTop = 1200;
    view.element.dispatchEvent(new Event("scroll"));
    expect(jump.hidden, "hiding the row moves the control during its click").toBe(false);
    content.height = 1500;
    view.update(); flush(); flush();
    expect(view.element.scrollTop).toBe(1200);
    jump.click(); flush(); flush();
    expect(jump.hidden).toBe(true);
    expect(view.element.scrollTop).toBe(1300);
  });

  it("keeps the thread's bottom edge in view when Jump to latest takes its row (cas-239c)", () => {
    const flush = frames();
    const { history, view, jump } = longThread();
    onTestFinished(() => view.dispose());
    layout(view, { height: 1400 }, () => jump.hidden ? 200 : 148);
    history.reply(reply(1, "answer"), at(10, 0));
    view.update(); flush(); flush();
    expect(view.element.scrollTop).toBe(1200);
    view.element.scrollTop = 1160;
    view.element.dispatchEvent(new Event("scroll"));
    expect(jump.hidden).toBe(false);
    expect(view.element.scrollTop + view.element.clientHeight, "the bottom edge stays where the reader left it").toBe(1360);
    view.element.dispatchEvent(new Event("scroll"));
    expect(jump.hidden).toBe(false);
    jump.click(); flush(); flush();
    view.element.dispatchEvent(new Event("scroll"));
    expect(jump.hidden).toBe(true);
    readTop(view);
    expect(jump.hidden).toBe(false);
    expect(view.element.scrollTop, "a jump to the top is not shifted").toBe(0);
  });

  it("requests older history when an upward reading gesture follows a queued tail scroll", () => {
    const flush = frames();
    const history = new ConversationHistory();
    const loadEarlier = vi.fn();
    const view = new ConversationView(document, history, {
      supervisor: "sup", hasEarlier: () => true, loadEarlier,
    });
    onTestFinished(() => view.dispose());
    document.body.replaceChildren(view.element);
    layout(view, { height: 1400 });
    for (let turn = 1; turn <= 14; turn++) history.reply(reply(turn, "answer"), at(10, turn));
    view.update();
    flush(); flush();
    view.element.dispatchEvent(new Event("scroll"));
    view.element.dispatchEvent(new WheelEvent("wheel", { deltaY: -250 }));
    view.element.scrollTop = 50;
    view.element.dispatchEvent(new Event("scroll"));
    flush();
    expect(loadEarlier).toHaveBeenCalledExactlyOnceWith("scroll");
    expect(view.element.scrollTop).toBe(50);
  });

  it("keeps a revealed older-history failure in view across a queued activity pin", () => {
    const flush = frames();
    const history = new ConversationHistory();
    let error: { detail: string; before?: number } | undefined;
    const view = new ConversationView(document, history, {
      supervisor: "sup", working: () => true, phase: () => undefined,
      historyError: () => error, hasEarlier: () => true,
    });
    onTestFinished(() => view.dispose());
    document.body.replaceChildren(view.element);
    layout(view, { height: 1400 });
    for (let turn = 1; turn <= 14; turn++) history.reply(reply(turn, "answer"), at(10, turn));
    view.update();
    expect(view.element.scrollTop).toBe(1200);
    const failure = view.element.querySelector<HTMLElement>('[role="alert"]')!;
    // jsdom has no layout: model the browser revealing the error beside Load earlier.
    failure.scrollIntoView = () => { view.element.scrollTop = error?.before === undefined ? 1200 : 0; };
    error = { detail: "fixture:newest-timeout" };
    view.update();
    expect(failure.hidden).toBe(false);
    expect(view.element.scrollTop).toBe(1200);
    error = { detail: "fixture:history-timeout", before: 42 };
    view.update();
    expect(failure.hidden).toBe(false);
    expect(view.element.scrollTop).toBe(0);
    flush(); flush();
    expect(view.element.scrollTop).toBe(0);
    view.update();
    flush(); flush();
    expect(view.element.scrollTop).toBe(0);
    expect(view.element.querySelectorAll(".working")).toHaveLength(1);
  });

  it("while the pin of the newest turn is still pending", () => {
    const flush = frames();
    const { history, view, jump } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    expect(view.element.scrollTop).toBe(1200);
    readTop(view);
    flush(); flush();
    expect(view.element.scrollTop).toBe(0);
    expect(jump.hidden).toBe(false);
    view.update();
    expect(view.element.scrollTop, "a later render keeps the reader's place").toBe(0);
  });

  it.each(["wheel", "keyboard", "touch"])("after the content grew without a scroll of its own (%s)", async (input) => {
    const flush = frames();
    const { history, view, jump } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    flush(); flush();
    content.height = 1460;
    if (input === "wheel") view.element.dispatchEvent(new WheelEvent("wheel", { deltaY: -100 }));
    if (input === "keyboard") view.element.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp" }));
    if (input === "touch") {
      view.element.dispatchEvent(new TouchEvent("touchstart", { touches: [{ clientY: 100 } as Touch] }));
      view.element.dispatchEvent(new TouchEvent("touchmove", { touches: [{ clientY: 200 } as Touch] }));
    }
    view.element.scrollTop = 0;
    view.element.querySelector('[role="log"]')!.setAttribute("data-layout", "late");
    await Promise.resolve();
    view.element.dispatchEvent(new Event("scroll"));
    flush(); flush();
    expect(view.element.scrollTop).toBe(0);
    expect(jump.hidden).toBe(false);
  });

  it.each([false, true])("when a render precedes the reader's scroll event (pin pending: %s)", (pending) => {
    const flush = frames();
    const { history, view, jump } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    if (!pending) { flush(); flush(); }
    expect(view.element.scrollTop).toBe(1200);
    view.element.scrollTop = 0;
    view.update();
    expect(view.element.scrollTop, "the render leaves the reader where they scrolled").toBe(0);
    view.element.dispatchEvent(new Event("scroll"));
    flush(); flush();
    expect(view.element.scrollTop).toBe(0);
    expect(jump.hidden).toBe(false);
  });

  it("but a following thread put back at its top with no scroll event goes back to its tail", () => {
    const flush = frames();
    const { history, view, jump } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    flush(); flush();
    view.element.scrollTop = 0;
    view.update();
    flush();
    expect(view.element.scrollTop).toBe(1200);
    expect(jump.hidden).toBe(true);
  });

  it.each([["scrolled into view", 1300, 1300], ["re-mount reset", 0, 500]])("a reader who is not following: render before the event of a %s", (_, to, kept) => {
    const flush = frames();
    const { history, view } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    const rect = (top: number, height: number) => ({ top, bottom: top + height, height, left: 0, right: 100, width: 100, x: 0, y: top, toJSON: () => ({}) }) as DOMRect;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
      if (this === view.element) return rect(0, 200);
      const index = [...view.element.querySelectorAll("[data-key]")].indexOf(this);
      return index < 0 ? rect(0, 0) : rect(index * 100 - view.element.scrollTop, 100);
    });
    onTestFinished(() => { vi.restoreAllMocks(); });
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    flush(); flush();
    view.element.scrollTop = 500;
    view.element.dispatchEvent(new Event("scroll"));
    content.height = 1500;
    history.reply(reply(15, "answer", "The screenshot is attached."), at(10, 15));
    view.update();
    expect(view.element.scrollTop).toBe(500);
    view.element.scrollTop = to;
    view.update();
    expect(view.element.scrollTop).toBe(kept);
  });

  it("but layout that keeps the reader at the tail keeps following", () => {
    const flush = frames();
    const { history, view, jump } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    flush(); flush();
    content.height = 1360;
    view.element.scrollTop = view.element.scrollTop;
    view.element.dispatchEvent(new Event("scroll"));
    expect(jump.hidden).toBe(true);
    content.height = 1500;
    history.reply(reply(15, "answer", "Build finished"), at(10, 15));
    view.update();
    expect(view.element.scrollTop).toBe(1300);
  });

  it.each(["deferred pin", "browser clamp"] as const)("keeps following when content shrinks in a %s and grows before its scroll event", (shrink) => {
    const flush = frames();
    const { history, view, jump } = longThread();
    const content = { height: 1400 };
    layout(view, content);
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    // An attachment preview shrinks before the frame-late pin. The browser
    // queues that layout scroll, then more content grows before delivery.
    content.height = 1000;
    if (shrink === "deferred pin") flush();
    else view.element.scrollTop = view.element.scrollTop;
    expect(view.element.scrollTop).toBe(800);
    content.height = 1500;
    view.element.dispatchEvent(new Event("scroll"));
    flush();
    view.update();
    expect(view.element.scrollTop).toBe(1300);
    expect(jump.hidden).toBe(true);
  });

  it("follows a command card that lands under the tail like a new message (cas-9ad9)", () => {
    frames();
    const receipts: CommandReceipt[] = [];
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "sup", commandReceipts: () => receipts });
    onTestFinished(() => view.dispose());
    document.body.replaceChildren(view.element);
    layout(view, { get height() { return 1400 + (view.element.querySelector(".supervisor-command-receipts article") ? 90 : 0); } });
    for (let turn = 1; turn <= 14; turn += 1) history.reply(reply(turn, "answer", `Build step ${turn} of 14`), at(10, turn));
    view.update();
    expect(view.element.scrollTop).toBe(1200);
    receipts.push({ client_ref: "r1", command: "shell", phase: "observed", detail: "The harness ran the shell command.", output: "hi\n", interactive: false });
    view.update();
    expect(view.element.scrollTop).toBe(1290);
    expect(view.element.querySelector<HTMLElement>(".conversation-jump")!.hidden).toBe(true);
  });
});
