import { isComposingKey } from "./form-submit";

export const menuButtonAttributes = 'aria-haspopup="menu" aria-expanded="false"';

export function menuButton(trigger: HTMLElement, expanded: boolean, toggle: (enter?: "first" | "last", forceOpen?: boolean) => void, popup: "menu" | "dialog" = "menu"): void {
  trigger.setAttribute("aria-haspopup", popup);
  trigger.setAttribute("aria-expanded", String(expanded));
  trigger.onclick = (event) => {
    if (event.detail > 0) trigger.focus({ preventScroll: true });
    toggle(event.detail === 0 ? "first" : undefined);
  };
  trigger.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || isComposingKey(event) || trigger.getAttribute("role") === "menuitem" || trigger.getAttribute("aria-disabled") === "true" || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
    event.preventDefault();
    toggle(event.key === "ArrowDown" ? "first" : "last", true);
  });
}

interface MenuListOptions {
  selector?: string;
  semantic?: boolean;
  entry?: HTMLElement;
  preferred?: () => HTMLElement | undefined;
  enterAction?: "focus" | "run";
  afterCheckboxEnter?: () => void;
  signal?: AbortSignal;
}

function displayed(item: HTMLElement): boolean {
  if (!item.isConnected) return true;
  if (item.checkVisibility) return item.checkVisibility();
  for (let ancestor: HTMLElement | null = item; ancestor; ancestor = ancestor.parentElement) {
    if (item.ownerDocument.defaultView?.getComputedStyle(ancestor).display === "none") return false;
  }
  return true;
}

export function menuList(list: HTMLElement, options: MenuListOptions = {}) {
  const { selector = "button", semantic = true, entry, preferred, enterAction, afterCheckboxEnter, signal } = options;
  const all = () => [...list.querySelectorAll<HTMLElement>(selector)];
  const items = () => all().filter((item) => !item.matches(":disabled") && !item.closest("[hidden], details:not([open])") && displayed(item));
  if (semantic) list.setAttribute("role", "menu");
  const refresh = (active?: HTMLElement) => {
    const visible = items();
    const first = active && visible.includes(active) ? active : visible[0];
    for (const item of all()) {
      if (semantic && !item.getAttribute("role")?.startsWith("menuitem")) item.setAttribute("role", "menuitem");
      item.tabIndex = item === first ? 0 : -1;
    }
  };
  const focus = (edge: "first" | "last" = "first") => {
    const visible = items();
    (edge === "last" ? visible.at(-1) : visible[0])?.focus();
  };
  list.addEventListener("focusin", (event) => {
    if (event.target instanceof HTMLElement) refresh(event.target.closest<HTMLElement>(selector) ?? undefined);
  }, { signal });
  list.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || isComposingKey(event)) return;
    const visible = items();
    const index = visible.indexOf(list.ownerDocument.activeElement as HTMLElement);
    if (index < 0) return;
    if (event.key === "Enter" && afterCheckboxEnter && visible[index].getAttribute("role") === "menuitemcheckbox") {
      event.preventDefault(); visible[index].click(); afterCheckboxEnter(); return;
    }
    const target = event.key === "Home" ? visible[0] : event.key === "End" ? visible.at(-1)
      : event.key === "ArrowDown" ? visible[(index + 1) % visible.length]
      : event.key === "ArrowUp" ? (index === 0 && entry ? entry : visible[(index + visible.length - 1) % visible.length])
      : undefined;
    if (target) { event.preventDefault(); target.focus(); }
  }, { signal });
  entry?.addEventListener("keydown", (event) => {
    if (!list.isConnected || event.defaultPrevented || isComposingKey(event) || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey) return;
    const enter = event.key === "Enter" && enterAction;
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp" && !enter) return;
    const visible = items();
    const target = event.key === "ArrowUp" ? visible.at(-1) : preferred?.() ?? visible[0];
    if (!target) return;
    event.preventDefault();
    if (event.key === "Enter" && enterAction === "run") target.click(); else target.focus();
  }, { signal });
  refresh();
  return { focus, refresh };
}

type DismissMenu = (restore: boolean) => void;
const openMenus = new WeakMap<Document, DismissMenu>();

export function hasOpenMenu(document: Document): boolean {
  return openMenus.has(document);
}

export function watchMenu(surface: HTMLElement, trigger: HTMLElement, close: DismissMenu, focusOwner = trigger): () => void {
  const document = surface.ownerDocument;
  openMenus.get(document)?.(false);
  const events = new AbortController();
  const stop = () => {
    if (events.signal.aborted) return;
    events.abort();
    trigger.setAttribute("aria-expanded", "false");
    if (focusOwner !== trigger) focusOwner.setAttribute("aria-expanded", "false");
    if (openMenus.get(document) === dismiss) openMenus.delete(document);
  };
  const dismiss: DismissMenu = (restore) => {
    stop();
    close(restore);
  };
  openMenus.set(document, dismiss);
  trigger.setAttribute("aria-expanded", "true");
  if (focusOwner !== trigger) focusOwner.setAttribute("aria-expanded", "true");
  const onTrigger = (target: EventTarget | null) => target instanceof Node && (trigger.contains(target) || focusOwner.contains(target));
  const inside = (target: EventTarget | null) => onTrigger(target) || (target instanceof Node && surface.contains(target));
  let tabbing = false;
  document.addEventListener("focusin", (event) => {
    const returnedToTrigger = tabbing && onTrigger(event.target);
    tabbing = false;
    if (returnedToTrigger || !inside(event.target)) dismiss(false);
  }, { signal: events.signal });
  document.addEventListener("pointerdown", (event) => {
    tabbing = false;
    if (!inside(event.target)) dismiss(surface.contains(document.activeElement));
  }, { capture: true, signal: events.signal });
  document.addEventListener("focusout", (event) => {
    if (event.relatedTarget === null && inside(event.target)) queueMicrotask(() => {
      if (!events.signal.aborted && !inside(document.activeElement)) dismiss(false);
    });
  }, { signal: events.signal });
  const keydown = (event: KeyboardEvent) => {
    if (event.defaultPrevented || isComposingKey(event)) return;
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); dismiss(true); }
    if (event.key === "Tab") {
      if (onTrigger(event.currentTarget)) dismiss(false);
      else tabbing = true;
    }
  };
  trigger.addEventListener("keydown", keydown, { signal: events.signal });
  if (focusOwner !== trigger) focusOwner.addEventListener("keydown", keydown, { signal: events.signal });
  surface.addEventListener("keydown", keydown, { signal: events.signal });
  return stop;
}
