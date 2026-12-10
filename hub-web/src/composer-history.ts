import type { ConversationHistory } from "./conversation-history";
import { isComposingKey } from "./form-submit";
import { hasOpenMenu } from "./menu";

const bound = new WeakSet<HTMLTextAreaElement>();

/** Recall the open thread's operator turns through the ordinary draft input path. */
export function bindComposerHistory(field: HTMLTextAreaElement, history: (thread: string) => ConversationHistory | undefined): void {
  if (bound.has(field)) return;
  bound.add(field);
  let recall: { thread: string; draft: string; entries: string[]; index: number } | undefined;
  let writing = false;
  let shown = field.value;
  field.addEventListener("input", () => { if (!writing) recall = undefined; });
  field.addEventListener("keydown", event => {
    const thread = field.dataset.threadKey;
    if (recall && (recall.thread !== thread || field.value !== shown)) recall = undefined;
    if (!thread || event.defaultPrevented || isComposingKey(event) || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey
      || (event.key !== "ArrowUp" && event.key !== "ArrowDown") || field.selectionStart !== field.selectionEnd) return;
    const emoji = field.ownerDocument.getElementById("message-emoji");
    if (hasOpenMenu(field.ownerDocument) || emoji?.getAttribute("aria-expanded") === "true" || emoji?.getAttribute("aria-busy") === "true") return;
    const up = event.key === "ArrowUp";
    const caret = field.selectionStart;
    if (up ? field.value.slice(0, caret).includes("\n") : field.value.slice(caret).includes("\n")) return;
    if (!recall) {
      if (!up) return;
      const entries = history(thread)?.visibleEvents().flatMap(event =>
        event.kind === "send" && !event.value.held && event.value.text.trim() ? [event.value.text] : []) ?? [];
      if (!entries.length) return;
      // Freeze this walk so incoming messages do not move its cursor.
      recall = { thread, draft: field.value, entries, index: entries.length };
    }
    event.preventDefault();
    recall.index = Math.max(0, Math.min(recall.entries.length, recall.index + (up ? -1 : 1)));
    shown = recall.entries[recall.index] ?? recall.draft;
    if (recall.index === recall.entries.length) recall = undefined;
    field.value = shown;
    field.setSelectionRange(shown.length, shown.length);
    writing = true;
    try { field.dispatchEvent(new Event("input", { bubbles: true })); }
    finally { writing = false; }
  });
}
