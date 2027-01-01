import type { ConversationHistory } from "./conversation-history";

export type GridPlaceholder = "connecting" | "no-panes" | "none";

export function threadBeforePanes(input: {
  placeholder: GridPlaceholder;
  history: ConversationHistory | undefined;
}): boolean {
  return input.placeholder === "connecting"
    && Boolean(input.history?.visibleEvents().length || input.history?.earlierSessions().length);
}

export function gridPlaceholder(grid: HTMLElement): GridPlaceholder {
  if (grid.querySelector(":scope > .conversation-thread-slot")) return "none";
  const empty = grid.querySelector<HTMLElement>(":scope > .empty");
  if (!empty) return "none";
  return empty.classList.contains("empty-pane-slot") ? "no-panes" : "connecting";
}
