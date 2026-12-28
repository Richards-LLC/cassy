import { bindModal, dismissModal, openModal } from "./modal";

export interface FleetSheetOptions {
  readonly leave: () => void;
  readonly returnTo?: string;
  readonly replaces?: HTMLDialogElement | null;
}

export function presentFleetSheet(container: HTMLElement, options: FleetSheetOptions): void {
  const content = container.querySelector<HTMLElement>(".fleet-ops-confirm, .fleet-ops-preview, .fleet-ops-picker, .fleet-ops-panel, .fleet-ops-menu");
  if (!content) return;
  const document = container.ownerDocument;
  const sheet = document.createElement("dialog");
  sheet.className = "fleet-action-sheet";
  sheet.dataset.testid = "fleet-action-sheet";
  sheet.classList.toggle("fleet-action-sheet--picker", content.classList.contains("fleet-ops-picker"));
  const labelledBy = content.getAttribute("aria-labelledby");
  const title = content.matches(".fleet-ops-menu, .fleet-ops-task-action") ? document.createElement("h2") : undefined;
  const lead = content.matches(".fleet-ops-confirm, .fleet-ops-preview") ? content.querySelector<HTMLElement>(".fleet-ops-question, .fleet-ops-preview-lead") : null;
  if (labelledBy) { sheet.setAttribute("aria-labelledby", labelledBy); content.removeAttribute("aria-labelledby"); }
  else if (lead) {
    const heading = document.createElement("h2");
    heading.id = "fleet-sheet-title"; heading.className = lead.className; heading.textContent = lead.textContent;
    lead.replaceWith(heading);
    sheet.setAttribute("aria-labelledby", heading.id);
  } else if (title) {
    title.id = "fleet-sheet-title"; title.className = "fleet-sheet-title"; title.textContent = content.getAttribute("aria-label") ?? "Fleet actions";
    sheet.setAttribute("aria-labelledby", title.id);
  } else sheet.setAttribute("aria-label", content.getAttribute("aria-label") ?? "Fleet actions");
  const close = document.createElement("button");
  close.type = "button"; close.className = "fleet-sheet-close btn btn-quiet btn-icon btn-lg";
  close.setAttribute("aria-label", content.dataset.closeLabel ?? "Close actions"); close.textContent = "×";
  close.onclick = () => dismissModal(sheet);
  bindModal(sheet, { afterDismiss: options.leave, escapeFromSearch: true });
  content.before(sheet);
  sheet.append(close, ...(title ? [title] : []), content);
  openModal(sheet, { replaces: options.replaces, fallbackOpener: options.returnTo && `[data-fleet-focus="${options.returnTo.replace(/["\\]/g, "\\$&")}"]` });
}
