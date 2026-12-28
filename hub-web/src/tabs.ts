export type TabActivation = "automatic" | "manual";

const MOVES = new Set(["ArrowLeft", "ArrowRight", "Home", "End"]);

export function bindTablist(list: HTMLElement, activation: TabActivation, select: (tab: HTMLElement) => void): void {
  list.onclick = (event) => {
    const tab = (event.target as Element).closest<HTMLElement>('[role="tab"]');
    if (!tab || !list.contains(tab)) return;
    tab.focus();
    select(tab);
  };
  list.onkeydown = (event) => {
    if (event.altKey || event.ctrlKey || event.metaKey || !MOVES.has(event.key)) return;
    const current = (event.target as Element).closest<HTMLElement>('[role="tab"]');
    const tabs = [...list.querySelectorAll<HTMLElement>('[role="tab"]:not([hidden])')];
    const from = current ? tabs.indexOf(current) : -1;
    if (from < 0) return;
    const to = event.key === "Home" ? 0 : event.key === "End" ? tabs.length - 1 : (from + (event.key === "ArrowRight" ? 1 : tabs.length - 1)) % tabs.length;
    const next = tabs[to]!;
    event.preventDefault();
    next.focus();
    if (activation === "automatic" && next !== current) select(next);
  };
}

export function markSelectedTab(list: HTMLElement, selected: HTMLElement): void {
  for (const tab of list.querySelectorAll<HTMLElement>('[role="tab"]')) {
    const on = tab === selected;
    tab.setAttribute("aria-selected", String(on));
    tab.tabIndex = on ? 0 : -1;
  }
}
