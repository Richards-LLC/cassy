// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ConversationHistory } from "./conversation-history";
import { conversationShellMarkup } from "./conversation-shell";
import { ConversationView } from "./conversation-view";
import { CONTEXT_ENTRY_LIMIT, contextSections, entryText, syncContextRail, threadAttachments, BLOCKER_HINT, PINNED_MARK } from "./context-rail";
import type { ArtifactRef, OperatorReply, OperatorTurnKind } from "./types";

const at = (hh: number, mm: number) => new Date(2026, 8, 22, hh, mm).getTime();
const PDF: ArtifactRef = { artifact_id: "art-1", name: "3.26.0 release brief.pdf", mime: "application/pdf", size_bytes: 1_468_006, sha256: "a".repeat(64) };
const HTML: ArtifactRef = { artifact_id: "art-2", name: "Release report card.html", mime: "text/html", size_bytes: 88_064, sha256: "b".repeat(64) };
function reply(id: number, kind: OperatorTurnKind, message: string, attachments?: ArtifactRef[]): OperatorReply {
  return { notification_id: id, reply_to: null, message, summary: "", device_id: "d", kind, ...(attachments ? { attachments } : {}) };
}

function mountShell(): HTMLElement {
  document.body.innerHTML = conversationShellMarkup({ selected: true, supervisor: "patient-pelican-9", projectDir: "/projects/cas-src", host: "Atlas · Linux", loaded: true, paired: true });
  return document.querySelector<HTMLElement>(".conversation-context")!;
}
const section = (rail: HTMLElement, name: string) => rail.querySelector<HTMLElement>(`[data-section="${name}"]`)!;
const shell = () => document.querySelector<HTMLElement>(".conversation-shell")!;

describe("desktop context rail (P10)", () => {
  beforeEach(() => { document.body.replaceChildren(); });

  it("repeats nothing from the header: no lockup, badge, supervisor or host", () => {
    const rail = mountShell();
    expect(rail.querySelector(".cloud-brand")).toBeNull();
    expect(rail.querySelector(".project-badge")).toBeNull();
    expect(rail.textContent).not.toContain("patient-pelican-9");
    expect(rail.textContent).not.toContain("cas-src");
    expect(rail.textContent).not.toContain("Atlas");
  });

  it("folds to the 48px track when the thread has nothing unique", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    history.submit("a", "patient-pelican-9", "Merge the lanes.", at(9, 41));
    history.reply(reply(1, "answer", "On it."), at(9, 44));
    expect(syncContextRail(document, { history, progress: false, attention: 0 })).toBe(false);
    expect(shell().classList.contains("context-open")).toBe(false);
    expect(rail.dataset.open).toBe("false");
    expect(rail.getAttribute("aria-hidden")).toBe("true");
    for (const name of ["waiting", "progress", "attachments", "attention"]) expect(section(rail, name).hidden).toBe(true);
  });

  it("names waiting only while a real conversation turn still needs me (cas-b113)", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    // The static heading labels the section when shown, but an empty
    // section is hidden and contributes no actionable waiting entries.
    expect(section(rail, "waiting").hidden).toBe(true);
    syncContextRail(document, { history, progress: true, attention: 0 });
    expect(section(rail, "waiting").hidden).toBe(true);
    expect(section(rail, "waiting").querySelectorAll("li")).toHaveLength(0);
    history.reply({ ...reply(1, "blocker", "Please fix the ledger."), task_id: "cas-held" }, at(9, 30));
    syncContextRail(document, { history, progress: true, attention: 0 });
    expect(section(rail, "waiting").hidden).toBe(false);
    expect(rail.querySelector("#context-waiting-heading")?.textContent).toBeTruthy();
    expect(section(rail, "waiting").querySelectorAll("li")).toHaveLength(1);
    expect(section(rail, "progress").contains(section(rail, "waiting"))).toBe(true);
    expect(rail.querySelector('[data-request-id="1"]')?.getAttribute("data-task-id")).toBe("cas-held");
    history.submit("handled", "patient-pelican-9", "Fixed.", at(9, 31));
    syncContextRail(document, { history, progress: true, attention: 0 });
    expect(section(rail, "waiting").hidden).toBe(true);
    expect(section(rail, "waiting").querySelectorAll("li")).toHaveLength(0);
    // Settling one blocker must not suppress a later genuine blocker.
    history.reply(reply(2, "blocker", "Please check another row."), at(9, 32));
    syncContextRail(document, { history, progress: true, attention: 0 });
    expect(section(rail, "waiting").hidden).toBe(false);
  });

  it("folds with no conversation open: the welcome shell has no rail sections at all", () => {
    document.body.innerHTML = conversationShellMarkup({ selected: false, loaded: true, paired: true });
    const rail = document.querySelector<HTMLElement>(".conversation-context")!;
    expect(syncContextRail(document, { progress: false, attention: 0 })).toBe(false);
    expect(rail.children).toHaveLength(0);
    expect(rail.textContent).toBe("");
  });

  it("opens with the thread's attachments, newest first and once per artifact", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    history.reply(reply(1, "answer", "Brief attached.", [PDF]), at(9, 30));
    history.reply(reply(2, "answer", "And the card.", [HTML, PDF]), at(9, 32));
    expect(threadAttachments(history).map((item) => item.attachment.artifact_id)).toEqual(["art-2", "art-1"]);
    expect(syncContextRail(document, { history, progress: false, attention: 0 })).toBe(true);
    expect(shell().classList.contains("context-open")).toBe(true);
    expect(rail.hasAttribute("aria-hidden")).toBe(false);
    expect(section(rail, "attachments").hidden).toBe(false);
    expect(section(rail, "waiting").hidden).toBe(true);
    const links = [...rail.querySelectorAll<HTMLAnchorElement>(".context-attachment")];
    expect(links.map((link) => link.getAttribute("href"))).toEqual(["#artifact:art-2", "#artifact:art-1"]);
    expect(links[1]!.getAttribute("aria-label")).toBeTruthy();
    expect(links[0]!.querySelector(".context-meta")?.textContent).toBe("86 KB");
  });

  it("lists open asks and blockers newest first, leaving out the question pinned above the composer, and a click lands on the turn", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    const view = new ConversationView(document, history, { supervisor: "patient-pelican-9", header: false });
    document.querySelector("#conversation-pane-slot")!.append(view.element);
    history.reply(reply(9, "ask", "Keep the old runner pool for now?"), at(9, 56));
    history.reply(reply(10, "blocker", "The release gate went red.\nattention.rs:212 · needless_borrow"), at(9, 57));
    history.reply(reply(11, "ask", "Fix it in-train, or ship 3.26.0 with it allowlisted?"), at(9, 58));
    view.update();
    syncContextRail(document, { history, progress: false, attention: 0 });
    expect(section(rail, "waiting").hidden).toBe(false);
    expect(history.pinnedAsk()?.notification_id).toBe(11);
    const jumps = [...rail.querySelectorAll<HTMLButtonElement>(".context-jump")];
    expect(jumps.map((jump) => [jump.dataset.kind, jump.querySelector(".context-text")?.textContent])).toEqual([
      ["blocker", "The release gate went red."],
      ["ask", "Keep the old runner pool for now?"],
    ]);
    // A blocker's entry says how it clears (journey F12); the pinned question shows in its bubble and banner only.
    expect(jumps.map((jump) => jump.querySelector(".context-hint")?.textContent ?? null)).toEqual([BLOCKER_HINT, null]);
    // Separate machines can use the same queue ids. Only this history owns the rail jump.
    const otherHistory = new ConversationHistory();
    for (const event of history.events) if (event.kind === "reply") otherHistory.reply(event.value, event.at);
    const otherView = new ConversationView(document, otherHistory, "other");
    document.body.prepend(otherView.element); otherView.update();
    const otherUpdate = vi.spyOn(otherView, "update");
    jumps[0]!.click();
    expect(otherUpdate).not.toHaveBeenCalled();
    expect(otherView.jump.hidden).toBe(true);
    const turn = view.element.querySelector<HTMLElement>('[data-key="reply:10"]')!;
    expect(document.activeElement).toBe(turn);
    expect(turn.tabIndex).toBe(-1);
    // The same ids/text on another machine must rebind the cached rail's handlers.
    const targetUpdate = vi.spyOn(view, "update");
    syncContextRail(document, { history: otherHistory, progress: false, attention: 0 });
    rail.querySelector<HTMLButtonElement>('[data-reply-to="10"]')!.click();
    expect(targetUpdate).not.toHaveBeenCalled();
    expect(otherUpdate).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(otherView.element.querySelector('[data-key="reply:10"]'));
    view.dispose(); otherView.dispose();
  });

  it("cuts a long entry at a word with an ellipsis, never mid-word, and keeps short ones whole", () => {
    const ask = "Gate run 33512 failed on that one warning. Fix it in-train — one worker, about ten minutes — or ship 3.26.0 with it allowlisted?";
    const cut = entryText(ask);
    expect(cut).toBe("Gate run 33512 failed on that one warning. Fix it in-train — one worker, about ten…");
    expect(cut.length).toBeLessThanOrEqual(CONTEXT_ENTRY_LIMIT + 1);
    expect(entryText("Ship it?\nMore detail below.")).toBe("Ship it?");
  });
  it("closes an ask entry once answered, and folds when nothing else is left", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    history.reply(reply(10, "ask", "Ship it?"), at(9, 57));
    history.reply(reply(11, "ask", "And tag it?"), at(9, 58));
    // The older ask is listed; the newest is pinned above the composer, not repeated here.
    expect(syncContextRail(document, { history, progress: false, attention: 0 })).toBe(true);
    expect([...rail.querySelectorAll(".context-jump .context-text")].map((text) => text.textContent)).toEqual(["Ship it?"]);
    history.submit("r", "patient-pelican-9", "Ship it.", at(9, 59), 10);
    expect(syncContextRail(document, { history, progress: false, attention: 0 })).toBe(false);
    expect(rail.querySelectorAll(".context-jump")).toHaveLength(0);
    expect(shell().classList.contains("context-open")).toBe(false);
  });

  it("shows task progress and attention only when status and attention report something for this thread", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    expect(contextSections({ history, progress: true, attention: 0 })).toEqual(["progress"]);
    syncContextRail(document, { history, progress: true, attention: 0 });
    expect(section(rail, "progress").hidden).toBe(false);
    expect(section(rail, "progress").querySelector("#conversation-status-slot")).not.toBeNull();
    expect(section(rail, "attention").hidden).toBe(true);
    syncContextRail(document, { history, progress: false, attention: 2 });
    expect(section(rail, "progress").hidden).toBe(true);
    expect(section(rail, "attention").hidden).toBe(false);
    expect(section(rail, "attention").querySelector("#conversation-attention-slot")).not.toBeNull();
    expect(shell().classList.contains("context-open")).toBe(true);
  });

  it("does not rebuild an unchanged list, so focus inside the rail survives a region update", () => {
    const rail = mountShell();
    const history = new ConversationHistory();
    history.reply(reply(1, "answer", "Brief.", [PDF]), at(9, 30));
    syncContextRail(document, { history, progress: false, attention: 0 });
    const link = rail.querySelector<HTMLAnchorElement>(".context-attachment")!;
    link.focus();
    syncContextRail(document, { history, progress: true, attention: 0 });
    expect(rail.querySelector(".context-attachment")).toBe(link);
    expect(document.activeElement).toBe(link);
  });
});

it("resizes the desktop panel with keyboard and pointer bounds, restores device width, and ignores phone input", async () => {
  const { syncContextResize } = await import("./context-resize");
  mountShell();
  const host = shell();
  const environment = { width: 1280, phone: false, saved: "320" };
  const storage = { getItem: () => environment.saved, setItem: (_key: string, value: string) => { environment.saved = value; } };
  const options = { width: () => environment.width, phone: () => environment.phone, storage };
  syncContextResize(host, options);
  const grip = host.querySelector<HTMLElement>('[role="separator"]')!;
  expect(grip.getAttribute("aria-valuenow")).toBe("320");
  grip.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
  expect(environment.saved).toBe("336");
  grip.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
  expect(Number(grip.getAttribute("aria-valuenow"))).toBeLessThanOrEqual(480);
  grip.dispatchEvent(new MouseEvent("pointerdown", { clientX: 900, button: 0 }));
  grip.dispatchEvent(new MouseEvent("pointermove", { clientX: 2000 }));
  grip.dispatchEvent(new MouseEvent("pointerup"));
  expect(environment.saved).toBe("240");
  environment.width = 390; environment.phone = true;
  syncContextResize(host, options);
  const saved = environment.saved;
  grip.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft" }));
  expect(environment.saved).toBe(saved);
  expect(grip.hidden).toBe(true);
  environment.width = 1600; environment.phone = false;
  mountShell(); syncContextResize(shell(), options);
  expect(shell().querySelector('[role="separator"]')?.getAttribute("aria-valuenow")).toBe("240");
});

it("opens the folded rail from its track button, keeps the choice through a shell redraw, and folds on Escape (cas-4f27a099)", () => {
  const button = () => shell().querySelector<HTMLButtonElement>(":scope > .context-fold")!;
  mountShell(); syncContextRail(document, { progress: true, attention: 0 });
  expect(button().nextElementSibling).toBe(shell().querySelector(".conversation-context"));
  expect(button().getAttribute("aria-expanded")).toBe("false");
  button().click();
  expect(shell().classList.contains("context-unfolded")).toBe(true);
  mountShell(); syncContextRail(document, { progress: true, attention: 0 }); syncContextRail(document, { progress: true, attention: 0 });
  // A redraw around the open thread keeps the shell itself and drops what was added to it.
  button().remove(); shell().querySelector(".context-resize")!.remove();
  syncContextRail(document, { progress: true, attention: 0 });
  expect(shell().querySelectorAll(".context-fold")).toHaveLength(1);
  expect(shell().querySelectorAll(".context-resize")).toHaveLength(1);
  expect(button().getAttribute("aria-expanded")).toBe("true");
  expect(shell().classList.contains("context-unfolded")).toBe(true);
  shell().querySelector(".conversation-context h2")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  expect(shell().classList.contains("context-unfolded")).toBe(false);
  expect(document.activeElement).toBe(button());
});
