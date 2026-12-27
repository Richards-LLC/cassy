import { attentionControlKey } from "./attention-view";

export type SheetSection = "attention" | "progress";

const HOST_ID = "context-sheet";
const SEATED = ":scope > .conversation-context";
const NAME: Record<SheetSection, string> = { attention: "Attention for this session", progress: "Tasks & progress" };
const LABEL_RAIL = "Conversation context";
const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), summary, [tabindex]:not([tabindex="-1"])';

export function sheetHost(doc: Document): HTMLDialogElement | null {
  return doc.getElementById(HOST_ID) as HTMLDialogElement | null;
}

export function createSheetHost(before: Element): HTMLDialogElement {
  const host = before.ownerDocument.createElement("dialog");
  host.id = HOST_ID; host.className = "context-sheet";
  before.before(host);
  return host;
}

export function seatedRail(host: HTMLElement): HTMLElement | null {
  return host.querySelector<HTMLElement>(SEATED);
}

export function seatRail(host: HTMLElement, rail: HTMLElement, section: SheetSection): void {
  host.dataset.section = section;
  host.setAttribute("aria-label", NAME[section]);
  const where = rail.querySelector<HTMLElement>(".context-sheet-where");
  if (section === "progress" && where?.id) host.setAttribute("aria-describedby", where.id); else host.removeAttribute("aria-describedby");
  rail.setAttribute("role", "none");
  rail.removeAttribute("aria-label");
  const prior = seatedRail(host);
  if (prior && prior !== rail) prior.replaceWith(rail);
  else if (!prior) host.prepend(rail);
}

export function returnRail(host: HTMLElement, shell: Element | null): void {
  const rail = seatedRail(host);
  if (!rail) return;
  rail.removeAttribute("role");
  rail.setAttribute("aria-label", LABEL_RAIL);
  if (shell) shell.insertBefore(rail, shell.querySelector(":scope > .context-resize"));
  else rail.remove();
}

export function modalAbove(host: HTMLElement): boolean {
  return [...host.ownerDocument.querySelectorAll("dialog[open]")].some((dialog) => dialog !== host && !host.contains(dialog));
}

const rendered = (node: HTMLElement): boolean => node.getClientRects().length > 0;

export function focusKey(node: HTMLElement): string {
  return attentionControlKey(node) ?? (node.dataset.fleetFocus === undefined ? `sheet|${node.tagName}.${node.classList[0] ?? ""}` : `fleet|${node.dataset.fleetFocus}`);
}

export function findByFocusKey(sheet: HTMLElement, key: string, visible: (node: HTMLElement) => boolean = rendered): HTMLElement | undefined {
  const same = [...sheet.querySelectorAll<HTMLElement>(FOCUSABLE)].filter((node) => focusKey(node) === key && visible(node));
  return same.length === 1 ? same[0] : undefined;
}
