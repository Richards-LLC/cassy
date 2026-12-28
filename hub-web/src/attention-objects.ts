import { sentMessageLabel } from "./sent-attachments";
import { field } from "./field";
import { fieldFeedback, isComposingKey } from "./form-submit";
import { BLOCKER_HINT } from "./context-rail";
import { registerTurnRenderer, renderBody, type SecretAutoDelete, type TurnRenderContext } from "./conversation-view";
import { blockerEvidence } from "./thread-model";
import type { AskRetirement } from "./conversation-history";
import type { OperatorReply } from "./types";


const TICK = '<svg class="tick" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.6 8.6l3.3 3.3L13.4 4.4"/></svg>';

export function askOptions(reply: OperatorReply): string[] {
  const options = (reply.options ?? []).map((option) => option.trim()).filter(Boolean);
  return options;
}

export const RETIRED_LINES: Readonly<Record<AskRetirement, string>> = {
  dismissed: "Dismissed. You can still answer here.",
  "session-ended": "No longer waiting: the session that asked has ended.",
  handled: "No longer waiting: handled in earlier history.",
};

export function isWaiting(reply: OperatorReply, context: Pick<TurnRenderContext, "history">): boolean {
  return context.history?.waiting().some((item) => item.notification_id === reply.notification_id) === true;
}

function tick(document: Document): Element {
  const template = document.createElement("template"); template.innerHTML = TICK;
  return template.content.firstElementChild!;
}

export function renderAskObject(reply: OperatorReply, context: TurnRenderContext): HTMLElement {
  const { document } = context;
  const object = document.createElement("div");
  object.className = "obj t-a";
  object.setAttribute("role", "group");
  object.setAttribute("aria-label", `Question from ${context.supervisor}`);
  object.dataset.notificationId = String(reply.notification_id);
  const body = document.createElement("div"); body.className = "obj-body"; body.append(...context.body());
  const foot = document.createElement("div"); foot.className = "obj-foot";
  const answer = context.history?.answered(reply.notification_id);
  const retired = answer || context.pinned ? undefined : context.history?.retirement(reply.notification_id);
  if (retired) {
    object.dataset.answered = "false";
    object.dataset.retired = retired;
    const note = document.createElement("p"); note.className = "ask-retired"; note.dataset.testid = "ask-retired"; note.textContent = RETIRED_LINES[retired];
    foot.append(note);
  }
  if (answer) {
    object.dataset.answered = "true";
    const sent = document.createElement("span"); sent.className = "chip sent"; sent.dataset.testid = "sent"; sent.dataset.state = answer.state;
    sent.append(tick(document), document.createTextNode(sentMessageLabel(answer.text)));
    sent.setAttribute("role", "group");
    sent.setAttribute("aria-label", `You replied: ${sentMessageLabel(answer.text)}`);
    foot.append(sent);
  } else if (!retired || retired === "dismissed") {
    object.dataset.answered = "false";
    for (const option of askOptions(reply)) {
      const chip = document.createElement("button"); chip.type = "button"; chip.className = "chip"; chip.textContent = option;
      chip.disabled = !context.respond;
      chip.onclick = () => context.respond?.(reply, option);
      foot.append(chip);
    }
  }
  object.append(body);
  if (foot.childNodes.length > 0) object.append(foot);
  return object;
}

export function renderBlockerObject(reply: OperatorReply, context: TurnRenderContext): HTMLElement {
  const { document } = context;
  const object = document.createElement("div");
  object.className = "obj t-a blk";
  object.setAttribute("role", "group");
  object.setAttribute("aria-label", `Blocker from ${context.supervisor}`);
  object.dataset.notificationId = String(reply.notification_id);
  const { text, evidence } = blockerEvidence(reply.message);
  const body = document.createElement("div"); body.className = "obj-body";
  body.append(...renderBody(document, { ...reply, message: text }, context));
  const waiting = isWaiting(reply, context);
  object.dataset.waiting = String(waiting);
  if (waiting) {
    const hint = document.createElement("p"); hint.className = "blk-hint"; hint.dataset.testid = "blk-hint"; hint.textContent = BLOCKER_HINT;
    body.append(hint);
  } else if (context.history?.answered(reply.notification_id)) {
    object.dataset.acknowledged = "true";
    object.setAttribute("aria-label", `Blocker from ${context.supervisor}, acknowledged`);
    const handled = document.createElement("p"); handled.className = "blk-handled";
    handled.append(tick(document), document.createTextNode("Acknowledged — you replied"));
    body.append(handled);
  } else if (!context.history?.retirement(reply.notification_id) && context.history?.writtenSince(reply.notification_id)) {
    object.dataset.acknowledged = "true";
    object.setAttribute("aria-label", `Blocker from ${context.supervisor}, you've written since`);
    const later = document.createElement("p"); later.className = "blk-handled blk-later"; later.dataset.testid = "blk-later";
    later.textContent = "You've written since this";
    body.append(later);
  }
  const retired = waiting ? undefined : context.history?.retirement(reply.notification_id);
  if (retired) {
    object.dataset.retired = retired;
    const note = document.createElement("p"); note.className = "blk-retired"; note.textContent = RETIRED_LINES[retired];
    body.append(note);
  }
  object.append(body);
  if (evidence) {
    const foot = document.createElement("div"); foot.className = "obj-foot";
    const window = document.createElement("code"); window.className = "window"; window.textContent = evidence;
    foot.append(window);
    object.append(foot);
  }
  return object;
}

const SECRET_AUTO_DELETE_CHOICES: readonly (readonly [SecretAutoDelete | "", string])[] = [
  ["", "Project setting (keep unless set)"],
  ["keep", "Keep the file"],
  ["after_use", "Delete once the agent has used it"],
  ["1h", "Delete after 1 hour"],
  ["24h", "Delete after 24 hours"],
];

function secretDeletionPhrase(label: string | null | undefined): string | undefined {
  if (!label) return undefined;
  if (label === "after_use") return "once used";
  const match = /^(\d+)([mhd])$/.exec(label);
  if (!match) return undefined;
  const count = Number(match[1]);
  const unit = { m: "minute", h: "hour", d: "day" }[match[2] as "m" | "h" | "d"];
  return `after ${count} ${unit}${count === 1 ? "" : "s"}`;
}

const secretOutcomes = new Map<number, string>();

export function renderSecretObject(reply: OperatorReply, context: TurnRenderContext): HTMLElement {
  const { document } = context;
  const name = reply.summary.trim();
  const object = document.createElement("div");
  object.className = "obj t-a secret";
  object.setAttribute("role", "group");
  object.setAttribute("aria-label", `Secret ${name} requested by ${context.supervisor}`);
  object.dataset.notificationId = String(reply.notification_id);
  const body = document.createElement("div"); body.className = "obj-body";
  const title = document.createElement("p"); title.className = "secret-title";
  const label = document.createElement("span"); label.textContent = "Asking for a secret: ";
  const code = document.createElement("code"); code.className = "secret-name"; code.textContent = name;
  title.append(label, code);
  const scope = document.createElement("p"); scope.className = "secret-scope"; scope.dataset.testid = "secret-scope";
  scope.textContent = `Saved only on ${context.machine ?? "the session's machine"}, as a private file (mode 600) that ${context.supervisor} can read. It never appears in chat or history.`;
  body.append(title, ...context.body(), scope);
  const foot = document.createElement("div"); foot.className = "obj-foot";
  const answer = context.history?.answered(reply.notification_id);
  const outcome = answer ? sentMessageLabel(answer.text) : secretOutcomes.get(reply.notification_id);
  const retired = outcome ? undefined : context.history?.retirement(reply.notification_id);
  if (outcome) {
    object.dataset.answered = "true";
    const sent = document.createElement("span"); sent.className = "chip sent"; sent.dataset.testid = "sent";
    if (answer) sent.dataset.state = answer.state;
    sent.append(tick(document), document.createTextNode(outcome));
    foot.append(sent);
  } else if (retired && retired !== "dismissed") {
    object.dataset.answered = "false";
    object.dataset.retired = retired;
    const note = document.createElement("p"); note.className = "ask-retired"; note.dataset.testid = "ask-retired"; note.textContent = RETIRED_LINES[retired];
    foot.append(note);
  } else {
    object.dataset.answered = "false";
    // No <form> and no submit: a password field submitted in a form is what
    // browsers offer to save.
    const form = document.createElement("div"); form.className = "secret-form";
    const value = field(document, { kind: "secret", label: `Value for ${name}`, name: "value", enter: "done", required: true, controlClass: "secret-value" });
    const input = value.control;
    const after = field(document, { kind: "select", label: `After saving ${name}`, name: "auto_delete", controlClass: "secret-auto-delete", options: SECRET_AUTO_DELETE_CHOICES });
    const expiry = after.control;
    const save = document.createElement("button"); save.type = "button"; save.className = "chip secret-save"; save.textContent = "Save securely";
    const decline = document.createElement("button"); decline.type = "button"; decline.className = "chip secret-decline"; decline.textContent = "Decline";
    const status = document.createElement("p"); status.className = "secret-status"; status.setAttribute("role", "status");
    const controls = [input, value.root.querySelector<HTMLButtonElement>(".field-reveal")!, expiry, save, decline];
    if (!context.answerSecret) for (const control of controls) control.disabled = true;
    const send = async (answerWith: Parameters<NonNullable<TurnRenderContext["answerSecret"]>>[1]): Promise<void> => {
      if (!context.answerSecret) return;
      for (const control of controls) control.disabled = true;
      status.textContent = "decline" in answerWith ? "Declining…" : "Saving on the machine…";
      try {
        const saved = await context.answerSecret(reply, answerWith);
        input.value = "";
        const deletes = "decline" in answerWith ? undefined : secretDeletionPhrase(saved.auto_delete);
        const text = "decline" in answerWith ? "Declined" : `Saved to ${saved.path ?? "the machine"}${deletes ? ` · deleted ${deletes}` : ""}`;
        secretOutcomes.set(reply.notification_id, text);
        object.dataset.answered = "true";
        const sent = document.createElement("span"); sent.className = "chip sent"; sent.dataset.testid = "sent";
        sent.append(tick(document), document.createTextNode(text));
        foot.replaceChildren(sent);
      } catch (error) {
        status.textContent = error instanceof Error && error.message ? error.message : "Could not save the secret. Try again.";
        for (const control of controls) control.disabled = false;
      }
    };
    const submit = (): void => {
      if (save.disabled) return;
      if (!input.value.trim()) { fieldFeedback(input).show("Paste the value first."); return; }
      const choice = expiry.value as SecretAutoDelete | "";
      void send(choice ? { value: input.value, auto_delete: choice } : { value: input.value });
    };
    save.onclick = submit;
    input.onkeydown = (event) => { if (event.key === "Enter" && !isComposingKey(event)) { event.preventDefault(); submit(); } };
    decline.onclick = () => { void send({ decline: true }); };
    form.append(value.root, after.root, save, decline);
    fieldFeedback(input);
    foot.append(form, status);
  }
  object.append(body, foot);
  return object;
}

export function installAttentionObjects(): () => void {
  const ask = registerTurnRenderer("ask", renderAskObject);
  const blocker = registerTurnRenderer("blocker", renderBlockerObject);
  const secret = registerTurnRenderer("secret", renderSecretObject);
  return () => { ask(); blocker(); secret(); };
}
