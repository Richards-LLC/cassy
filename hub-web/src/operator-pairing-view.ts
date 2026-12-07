/**
 * The two surfaces of a Commander pairing link (cas-b5c8): the confirm dialog
 * that names where the link opens and exactly what it grants, and the card
 * that shows the link and its QR in the conversation. See operator-pairing.ts
 * for the request and operator-pairing.brief.md for the design.
 */

import { field } from "./field";
import { bindForm, fieldFeedback } from "./form-submit";
import { announceTo } from "./live-region";
import { bindModal, closeModal, dismissModal, openModal } from "./modal";
import { PAIRING_LINK_MINUTES, pairingOrigin, qrPath, type PairingCard } from "./operator-pairing";
import { READ_ONLY_PAIRING_SCOPES, scopeLabel, scopeSummary } from "./pairing-scopes";

const PAIRING_DIALOG_TITLE = "Create a pairing link";
const SVG = "http://www.w3.org/2000/svg";

/** An address the hub will accept: http or https, nothing after the host. */
function originIssue(value: string): string | undefined {
  try {
    const url = new URL(pairingOrigin(value));
    if ((url.protocol === "https:" || url.protocol === "http:") && url.pathname === "/" && !url.search && !url.hash) return undefined;
  } catch { /* said below */ }
  return "Enter the address the other device opens Commander at, such as https://machine.tailnet.ts.net";
}

export interface PairingDialogOptions {
  /** The machine the link pairs with. */
  readonly machine: string;
  /** Where the other device opens Commander; this page's own address by default. */
  readonly origin: string;
  /** Ask the hub for the link: undefined on success, else the refusal in words. */
  readonly create: (origin: string) => Promise<string | undefined>;
}

/**
 * The confirm step. Nothing is sent until "Create link"; Cancel and Escape
 * send nothing. The dialog closes when the hub has answered with a link.
 */
export function openPairingDialog(doc: Document, options: PairingDialogOptions): void {
  const dialog = doc.createElement("dialog");
  dialog.className = "pairing-dialog";
  dialog.dataset.testid = "pairing-dialog";
  dialog.setAttribute("aria-labelledby", "pairing-dialog-title");
  const form = doc.createElement("form");
  form.className = "pairing-dialog-body";
  const title = doc.createElement("h2"); title.id = "pairing-dialog-title"; title.textContent = PAIRING_DIALOG_TITLE;
  const lead = doc.createElement("p");
  lead.textContent = `Makes a one-time link that lets another device pair with ${options.machine} and read it. It cannot type or send anything.`;

  const origin = field(doc, {
    kind: "url", label: "Open the link on", name: "origin", enter: "go", required: true, value: options.origin,
    hint: "The address Commander opens at on that device.",
  });
  const grants = doc.createElement("dl"); grants.className = "pair-details pairing-grants";
  const row = (term: string, detail: string | Node, code = false): void => {
    const item = doc.createElement("div"), dt = doc.createElement("dt"), dd = doc.createElement("dd");
    dt.textContent = term;
    if (code) { const mono = doc.createElement("code"); mono.append(detail); dd.append(mono); } else dd.append(detail);
    item.append(dt, dd); grants.append(item);
  };
  row("Lets it", scopeSummary(READ_ONLY_PAIRING_SCOPES).join(", "));
  row("Exact scopes", READ_ONLY_PAIRING_SCOPES.map(scopeLabel).join(", "), true);
  row("Works for", `${PAIRING_LINK_MINUTES} minutes, once`);

  const status = doc.createElement("p"); status.className = "pairing-dialog-status"; status.setAttribute("role", "status");
  const actions = doc.createElement("div"); actions.className = "dialog-actions";
  const cancel = doc.createElement("button"); cancel.type = "button"; cancel.textContent = "Cancel";
  const confirm = doc.createElement("button"); confirm.type = "submit"; confirm.className = "primary"; confirm.textContent = "Create link";
  actions.append(cancel, confirm);
  form.append(title, lead, origin.root, grants, status, actions);
  dialog.append(form);

  let sending = false;
  const feedback = fieldFeedback(origin.control);
  cancel.onclick = () => dismissModal(dialog);
  bindModal(dialog, { beforeDismiss: () => !sending });
  bindForm(form, () => {
    const issue = originIssue(origin.control.value);
    if (issue) { feedback.show(issue); return; }
    sending = true; confirm.disabled = cancel.disabled = true; confirm.textContent = "Creating…";
    announceTo(status, "");
    void options.create(origin.control.value).then((refused) => {
      sending = false;
      if (!refused) { closeModal(dialog); return; }
      confirm.disabled = cancel.disabled = false; confirm.textContent = "Create link";
      announceTo(status, refused, { repeat: true });
    });
  });
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  doc.body.append(dialog);
  openModal(dialog, { focus: confirm });
}

export interface PairingCardHandlers {
  /** Copy the link; true when it reached the clipboard. */
  readonly copy: (url: string) => Promise<boolean>;
  /** Remove the card from the conversation. */
  readonly dismiss: () => void;
  /** Open the confirm dialog again for a fresh link. */
  readonly again: () => void;
}

function time(value: number): string {
  return new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit", hour12: true }).format(value);
}

function qrNode(doc: Document, card: PairingCard): SVGSVGElement {
  const quiet = 4;
  const svg = doc.createElementNS(SVG, "svg");
  svg.setAttribute("class", "pairing-qr");
  svg.setAttribute("viewBox", `${-quiet} ${-quiet} ${card.qr.size + 2 * quiet} ${card.qr.size + 2 * quiet}`);
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", "QR code for the pairing link");
  svg.setAttribute("shape-rendering", "crispEdges");
  const paper = doc.createElementNS(SVG, "rect");
  paper.setAttribute("class", "pairing-qr-paper");
  paper.setAttribute("x", String(-quiet)); paper.setAttribute("y", String(-quiet));
  paper.setAttribute("width", String(card.qr.size + 2 * quiet)); paper.setAttribute("height", String(card.qr.size + 2 * quiet));
  const dark = doc.createElementNS(SVG, "path");
  dark.setAttribute("class", "pairing-qr-dark");
  dark.setAttribute("d", qrPath(card.qr));
  svg.append(paper, dark);
  return svg;
}

/** The card in the thread: the link and QR while they work, a plain "expired" after. */
export function renderPairingCard(node: HTMLElement, card: PairingCard, on: PairingCardHandlers): void {
  const doc = node.ownerDocument;
  node.className = "turn pairing-turn";
  const section = doc.createElement("section");
  section.className = "pairing-card";
  section.dataset.testid = "pairing-card";
  const title = doc.createElement("h3"); title.textContent = "Read-only pairing link";
  const meta = doc.createElement("p"); meta.className = "pairing-card-meta";
  meta.textContent = card.expired
    ? `Expired at ${time(card.expiresAt)}. Nobody can use it now.`
    : `For a device opening ${card.origin}. Pairs with ${card.machine}, read-only. Expires at ${time(card.expiresAt)}, once.`;
  section.append(title, meta);
  const status = doc.createElement("p"); status.className = "pairing-card-status"; status.setAttribute("role", "status");
  const actions = doc.createElement("div"); actions.className = "pairing-card-actions";
  if (!card.expired) {
    const link = doc.createElement("code"); link.className = "pairing-link"; link.dataset.testid = "pairing-link"; link.textContent = card.url;
    const copy = doc.createElement("button"); copy.type = "button"; copy.className = "btn btn-primary"; copy.textContent = "Copy link";
    copy.onclick = () => { void on.copy(card.url).then((copied) => announceTo(status, copied ? "Link copied." : "Copy failed. Select the link and copy it.", { repeat: true })); };
    section.append(link, qrNode(doc, card));
    actions.append(copy);
  } else {
    const again = doc.createElement("button"); again.type = "button"; again.className = "primary btn btn-primary"; again.textContent = "Create a new link";
    again.onclick = () => on.again();
    actions.append(again);
  }
  const dismiss = doc.createElement("button"); dismiss.type = "button"; dismiss.className = "btn btn-secondary"; dismiss.textContent = "Dismiss";
  dismiss.onclick = () => on.dismiss();
  actions.append(dismiss);
  section.append(actions, status);
  node.replaceChildren(section);
}
