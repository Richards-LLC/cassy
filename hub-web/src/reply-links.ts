import type { ConversationEvent } from "./conversation-history";
import { statusLabel, type ProgressTask } from "./progress-model";

type ReplyLink = { kind: "reply"; text: string } | { kind: "task"; id: string } | { kind: "time"; instant: string };

/** Cassy links carry data, never a browser navigation destination. */
export function parseReplyLink(url: string): ReplyLink | undefined {
  const match = /^(reply|task|time):(.*)$/i.exec(url);
  if (!match) return undefined;
  let value: string;
  try { value = decodeURIComponent(match[2]!); } catch { return undefined; }
  if (!value.trim() || /[\u0000-\u001f\u007f]/.test(value)) return undefined;
  switch (match[1]!.toLowerCase()) {
    case "reply": return { kind: "reply", text: value };
    case "task": return /^cas-[a-z0-9]+$/.test(value) ? { kind: "task", id: value } : undefined;
    case "time": {
      // A zone is mandatory: a zone-less wall clock is not an instant.
      const parts = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2})(?:\.\d{1,3})?)?(Z|[+-](\d{2}):(\d{2}))$/.exec(value);
      if (!parts || !Number.isFinite(Date.parse(value))) return undefined;
      const [, year, month, day, hour, minute, second] = parts;
      const calendar = new Date(`${year}-${month}-${day}T00:00:00Z`);
      if (calendar.getUTCDate() !== Number(day) || Number(hour) > 23 || Number(minute) > 59 || Number(second ?? 0) > 59
        || Number(parts[8] ?? 0) > 23 || Number(parts[9] ?? 0) > 59) return undefined;
      return { kind: "time", instant: value };
    }
  }
  return undefined;
}

/** Undefined means a normal URL; malformed Cassy links still consume their label. */
export function replyLinkElement(document: Document, label: string, url: string): HTMLElement | undefined {
  if (!/^(reply|task|time):/i.test(url)) return undefined;
  const link = parseReplyLink(url);
  const node = document.createElement(link?.kind === "reply" ? "button" : link?.kind === "time" ? "time" : "span");
  node.textContent = label;
  if (!link) return node;
  if (link.kind === "reply") {
    const button = node as HTMLButtonElement;
    button.textContent = link.text;
    button.type = "button";
    button.className = "reply-option";
    button.dataset.replyText = link.text;
    button.disabled = true;
  } else if (link.kind === "task") {
    node.dataset.replyTask = link.id;
    node.dataset.label = label;
  } else {
    (node as HTMLTimeElement).dateTime = link.instant;
    node.textContent = new Date(link.instant).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit", hour12: true });
    node.title = new Date(link.instant).toLocaleString();
  }
  return node;
}

function settledSend(event: ConversationEvent): event is Extract<ConversationEvent, { kind: "send" }> {
  return event.kind === "send"
    && (event.value.state === "acknowledged" || event.value.state === "delivered" || event.value.state === "replied");
}

/** Reconstructed from durable thread events, so chosen options and free-form answers survive reload too. */
export function replyLinksAnswer(events: readonly ConversationEvent[], notificationId: number): string | undefined {
  const index = events.findIndex(event => event.kind === "reply" && event.value.notification_id === notificationId);
  if (index < 0) return undefined;
  const session = events[index]!.session;
  let after: Extract<ConversationEvent, { kind: "send" }> | undefined;
  for (let at = 0; at < events.length; at += 1) {
    const event = events[at]!;
    if (!settledSend(event)) continue;
    if (event.value.replyTo === notificationId) return event.value.text;
    if (!after && at > index && (session === undefined || event.session === session)) after = event;
  }
  if (!after) return undefined;
  // A later send aimed at a different prompt retires these chips without marking one chosen here.
  return after.value.replyTo == null ? after.value.text : "";
}

/** Runs again on a bubble already on screen: chips and task tags follow their state without a rebuild. */
export function hydrateReplyLinks(nodes: readonly HTMLElement[], options: {
  answer: () => string | undefined;
  pending?: () => boolean;
  respond?: (text: string) => void | Promise<void>;
  tasks?: readonly ProgressTask[];
  openTask?: (id: string) => void;
}): void {
  // A Markdown file shown in the reply keeps its own links inert: they are the file's words, not the supervisor's.
  const own = <T extends HTMLElement>(selector: string): T[] => nodes.flatMap(node => [...node.querySelectorAll<T>(selector)]).filter(node => !node.closest(".reply-markdown-document"));
  const buttons = own<HTMLButtonElement>("button[data-reply-text]");
  const update = () => {
    const answer = options.answer();
    const answered = answer !== undefined;
    for (const button of buttons) {
      const chosen = answered && button.dataset.replyText === answer;
      button.disabled = answered || options.pending?.() === true || !options.respond;
      button.dataset.answered = String(answered);
      if (chosen) button.dataset.chosen = "true";
      else delete button.dataset.chosen;
      button.title = chosen ? "Chosen answer" : answered ? "Answered" : "Send this answer";
    }
  };
  update();
  for (const button of buttons) button.onclick = async () => {
    if (button.disabled || options.answer() !== undefined || options.pending?.() || !options.respond) return;
    for (const option of buttons) option.disabled = true;
    try { await options.respond(button.dataset.replyText!); } finally { update(); }
  };
  for (const node of own("[data-reply-task]")) {
    const task = options.tasks?.find(task => task.id === node.dataset.replyTask);
    const drawn = node.querySelector<HTMLButtonElement>(":scope > .reply-task");
    if (!task) { drawn?.replaceWith(node.dataset.label!); continue; }
    const label = `· ${task.delivery_state === "merged" ? "Merged" : statusLabel(task.status)}`;
    if (drawn) { drawn.querySelector(".reply-task-status")!.textContent = label; continue; }
    const button = node.ownerDocument.createElement("button");
    button.type = "button";
    button.className = "reply-task";
    const status = node.ownerDocument.createElement("span");
    status.className = "reply-task-status";
    status.textContent = label;
    button.append(`${node.dataset.label} `, status);
    button.disabled = !options.openTask;
    button.onclick = () => options.openTask?.(task.id);
    // Only the label is swapped: a task that comes back finds its punctuation already inside.
    [...node.childNodes].find(child => child.textContent === node.dataset.label)?.replaceWith(button);
    // cas-239c: an opening bracket before the tag and closing punctuation after
    // it break with the tag, never onto a line of their own.
    node.classList.add("reply-task-ref");
    const before = node.previousSibling, after = node.nextSibling;
    const open = before instanceof Text ? /[([{]+$/.exec(before.data)?.[0] : undefined;
    if (open) { before!.textContent = before!.textContent!.slice(0, -open.length); node.prepend(open); }
    const close = after instanceof Text ? /^[)\]},;:.!?]+/.exec(after.data)?.[0] : undefined;
    if (close) { after!.textContent = after!.textContent!.slice(close.length); node.append(close); }
  }
}
