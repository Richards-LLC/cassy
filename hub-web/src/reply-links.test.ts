// @vitest-environment jsdom
import { describe, expect, it, onTestFinished, vi } from "vitest";
import { ConversationHistory, RECEIPT_TIMEOUT_MS } from "./conversation-history";
import { ConversationView } from "./conversation-view";
import { renderMarkdown } from "./markdown-renderer";
import type { ProgressTask } from "./progress-model";
import { parseReplyLink, replyLinksAnswer } from "./reply-links";
import type { OperatorReply } from "./types";

const question: OperatorReply = {
  notification_id: 10, reply_to: null, device_id: "device", summary: "", kind: "answer",
  message: "[Ship](reply:Ship%20it%20%26%20watch) [Hold](reply:Hold) [Review](reply:Review)\n\n[Docs](task:cas-1234) [Cut](time:2026-12-10T15:30:00Z)",
};

function mount(history: ConversationHistory, options: ConstructorParameters<typeof ConversationView>[2] = { supervisor: "sup" }) {
  const view = new ConversationView(document, history, options);
  onTestFinished(() => view.dispose());
  document.body.replaceChildren(view.element);
  view.update();
  return view;
}

describe("Cassy links in supervisor replies", () => {
  it("decodes targets and renders malformed or unavailable links as safe labels", () => {
    expect(parseReplyLink("reply:Ship%20it%20%26%20watch")).toEqual({ kind: "reply", text: "Ship it & watch" });
    expect(parseReplyLink("task:cas-1234")).toEqual({ kind: "task", id: "cas-1234" });
    expect(parseReplyLink("time:2026-12-10T10:30:00-05:00")).toEqual({ kind: "time", instant: "2026-12-10T10:30:00-05:00" });
    expect(parseReplyLink("time:2026-12-10T21:00:00+05:30")).toEqual({ kind: "time", instant: "2026-12-10T21:00:00+05:30" });
    const invalid = ["reply:", "reply:%20", "reply:%ZZ", "reply:%00bad", "task:../private", "time:tomorrow", "time:2026-12-10T15:30:00", "time:2026-02-30T15:30:00Z", "time:2026-12-10T24:00:00Z"];
    const root = document.createElement("div");
    root.append(...renderMarkdown(document, invalid.map((url, index) => `[fallback${index}](${url})`).join(" ") + " [Unknown](task:cas-dead)"));
    for (const [index, url] of invalid.entries()) {
      expect(parseReplyLink(url)).toBeUndefined();
      expect(root.textContent).toContain(`fallback${index}`);
    }
    expect(root.querySelector("a, button, time")).toBeNull();
    expect(root.textContent).toContain("Unknown");
  });

  it("sends one exact answer, retires every option, restores that state and refreshes live tasks", async () => {
    const history = new ConversationHistory();
    history.currentSession = "sup";
    history.reply(question, 100, "sup");
    let tasks: ProgressTask[] = [{ id: "cas-1234", title: "Docs", status: "in_progress" }];
    const openTask = vi.fn();
    let finish!: () => void;
    const submitting = new Promise<void>(resolve => { finish = resolve; });
    const respond = vi.fn(async (reply: OperatorReply, text: string) => {
      await submitting;
      history.submit("answer", "sup", text, 200, reply.notification_id, "sup");
    });
    const options = { supervisor: "sup", respond, tasks: () => tasks, openTask };
    const view = mount(history, options);
    const buttons = () => [...view.element.querySelectorAll<HTMLButtonElement>(".reply-option")];
    expect(buttons()).toHaveLength(3);
    expect(buttons().map(button => button.textContent)).toEqual(["Ship it & watch", "Hold", "Review"]);
    expect(respond).not.toHaveBeenCalled();
    expect(view.element.querySelector(".reply-task")?.textContent).toBe("Docs · In progress");
    buttons()[0]!.click(); buttons()[1]!.click(); buttons()[0]!.click();
    view.update();
    expect(buttons().every(button => button.disabled)).toBe(true);
    buttons()[1]!.click();
    finish();
    await vi.waitFor(() => expect(respond).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ notification_id: 10 }), "Ship it & watch"));
    await vi.waitFor(() => expect(history.events.filter(event => event.kind === "send")).toHaveLength(1));
    view.update();
    expect(buttons().every(button => button.disabled && button.dataset.answered === "false" && button.dataset.chosen === undefined)).toBe(true);
    buttons()[1]!.click();
    expect(respond).toHaveBeenCalledTimes(1);
    expect(history.unconfirmSilent(200 + RECEIPT_TIMEOUT_MS)).toEqual(["answer"]);
    view.update();
    expect(buttons().every(button => button.disabled && button.dataset.answered === "false" && button.dataset.chosen === undefined)).toBe(true);
    buttons()[1]!.click();
    expect(respond).toHaveBeenCalledTimes(1);
    history.reject("answer", "Not sent");
    view.update();
    expect(buttons().every(button => !button.disabled && button.dataset.answered === "false" && button.dataset.chosen === undefined)).toBe(true);
    history.acknowledge({ client_ref: "answer", notification_id: 11, target: "sup", stamped: true });
    view.update();
    expect(buttons().map(button => ({ disabled: button.disabled, answered: button.dataset.answered, chosen: button.dataset.chosen, title: button.title }))).toEqual([
      { disabled: true, answered: "true", chosen: "true", title: "Chosen answer" },
      { disabled: true, answered: "true", chosen: undefined, title: "Answered" },
      { disabled: true, answered: "true", chosen: undefined, title: "Answered" },
    ]);
    const originalBubble = view.element.querySelector('.conversation-turn[data-key="reply:10"]');
    tasks = [{ ...tasks[0]!, title: "New title", updated_at: "later" }, { id: "cas-9999", title: "Unrelated", status: "blocked" }];
    view.update();
    expect(view.element.querySelector('.conversation-turn[data-key="reply:10"]')).toBe(originalBubble);
    tasks = [{ ...tasks[0]!, status: "awaiting_merge" }];
    view.update();
    const task = view.element.querySelector<HTMLButtonElement>(".reply-task")!;
    expect(task.textContent).toBe("Docs · Awaiting merge");
    task.click(); expect(openTask).toHaveBeenCalledExactlyOnceWith("cas-1234");
    for (const [status, delivery_state, label] of [
      ["blocked", undefined, "Blocked"], ["closed", undefined, "Closed"], ["closed", "merged", "Merged"],
    ] as const) {
      tasks = [{ ...tasks[0]!, status, delivery_state }];
      view.update();
      expect(view.element.querySelector(".reply-task")?.textContent).toBe(`Docs · ${label}`);
    }
    tasks = [];
    view.update();
    expect(view.element.querySelector("[data-reply-task]")?.textContent).toBe("Docs");
    expect(view.element.querySelector(".reply-task")).toBeNull();
    const restored = new ConversationHistory();
    restored.currentSession = "sup";
    restored.hydrateReply({ ...question, session: "sup", at: "2026-12-10T15:00:00Z" });
    restored.hydrateSend({ notification_id: 11, target: "sup", text: "Ship it & watch", reply_to: 10, session: "sup", at: "2026-12-10T15:01:00Z", state: "acknowledged", stamped: true, device_id: "device" });
    const reloaded = mount(restored, options);
    expect([...reloaded.element.querySelectorAll<HTMLButtonElement>(".reply-option")].map(button => ({ disabled: button.disabled, answered: button.dataset.answered, chosen: button.dataset.chosen }))).toEqual([
      { disabled: true, answered: "true", chosen: "true" },
      { disabled: true, answered: "true", chosen: undefined },
      { disabled: true, answered: "true", chosen: undefined },
    ]);
  });

  it.each([
    ["acknowledged", "sup", "sup", undefined, "Hold", true, 1],
    ["acknowledged", "sup", "sup", undefined, "Ship", true, undefined],
    ["sending", "sup", "sup", undefined, "Hold", false, undefined],
    ["error", "sup", "sup", undefined, "Hold", false, undefined],
    ["unconfirmed", "sup", "sup", undefined, "Hold", false, undefined],
    ["acknowledged", "other", "sup", undefined, "Hold", false, undefined],
    ["sending", "sup", undefined, 10, "Ship it & watch", false, undefined],
    ["acknowledged", "other", "sup", 10, "Ship it & watch", true, 0],
    ["delivered", "sup", "sup", 10, "Review", true, 2],
    ["replied", "sup", "sup", 10, "Ship it & watch", true, 0],
    ["acknowledged", "sup", undefined, undefined, "Hold", true, 1],
    ["acknowledged", "sup", "sup", 99, "Hold", true, undefined],
    ["error", "sup", undefined, 10, "Ship it & watch", false, undefined],
    ["unconfirmed", "sup", undefined, 10, "Ship it & watch", false, undefined],
  ] as const)("%s send in %s for reply session %s, replyTo=%s (%s) leaves answered=%s chosen=%s", (state, session, replySession, replyTo, text, answered, chosenIndex) => {
    const history = new ConversationHistory();
    history.currentSession = "sup";
    history.hydrateReply({ ...question, at: "2026-12-10T15:00:00Z", ...(replySession === undefined ? {} : { session: replySession }) }, 100);
    history.submit("answer", "sup", text, 200, replyTo, session);
    for (const event of history.events) if (event.kind === "send") event.value.state = state;
    const view = mount(history, { supervisor: "sup", respond: vi.fn() });
    const chips = [...view.element.querySelectorAll<HTMLButtonElement>(".reply-option")];
    expect(chips).toHaveLength(3);
    const pending = (state === "sending" || state === "unconfirmed") && replyTo === question.notification_id;
    expect(chips.map(button => ({
      disabled: button.disabled,
      answered: button.dataset.answered,
      chosen: button.dataset.chosen,
    }))).toEqual(chips.map((_, index) => ({
      disabled: answered || pending,
      answered: String(answered),
      chosen: index === chosenIndex ? "true" : undefined,
    })));
  });

  it("prefers direct replyTo over an earlier settled send after the reply", () => {
    const history = new ConversationHistory();
    history.currentSession = "sup";
    history.hydrateReply({ ...question, session: "sup", at: "2026-12-10T15:00:00Z" });
    history.hydrateSend({ notification_id: 11, target: "sup", text: "Hold", session: "sup", at: "2026-12-10T15:01:00Z", state: "acknowledged", stamped: true, device_id: "device" });
    history.hydrateSend({ notification_id: 12, target: "sup", text: "Review", reply_to: 10, session: "sup", at: "2026-12-10T15:02:00Z", state: "acknowledged", stamped: true, device_id: "device" });
    expect(replyLinksAnswer(history.events, 10)).toBe("Review");
    const view = mount(history, { supervisor: "sup", respond: vi.fn() });
    expect([...view.element.querySelectorAll<HTMLButtonElement>(".reply-option")].map(button => button.dataset.chosen)).toEqual([undefined, undefined, "true"]);
  });
});
