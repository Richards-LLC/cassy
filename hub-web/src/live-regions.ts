import { fitComposerPlaceholder } from "./conversation-shell";


export interface LiveRegionView {
  readonly staleNotice?: string;
  readonly sendReason?: string;
  readonly readOnlyReason?: string;
  readonly messageStatus?: { readonly text: string; readonly error: boolean };
  readonly delivery?: string;
  readonly pairing?: {
    readonly status?: string;
    readonly exchangeInFlight: boolean;
    readonly createInFlight: boolean;
    readonly cleanupRetryInFlight?: boolean;
  };
}

export const READ_ONLY_PLACEHOLDER = "Read only on this browser";

function setDisabledReason(element: HTMLElement | null, reason: string | undefined): void {
  if (!element) return;
  if (reason === undefined) {
    element.removeAttribute("aria-disabled");
    element.removeAttribute("data-disabled-reason");
    return;
  }
  element.setAttribute("aria-disabled", "true");
  element.setAttribute("data-disabled-reason", reason);
}

function setNotice(element: HTMLElement | null, text: string | undefined): void {
  if (!element) return;
  element.textContent = text ?? "";
  element.hidden = text === undefined;
}

export function applyLiveRegions(root: ParentNode, view: LiveRegionView): void {
  setNotice(root.querySelector<HTMLElement>(".status-stale"), view.staleNotice);
  const send = root.querySelector<HTMLElement>("#message-send");
  setDisabledReason(send, view.sendReason);
  if (view.sendReason !== undefined) send?.setAttribute("aria-describedby", "message-status");
  else send?.removeAttribute("aria-describedby");

  const field = root.querySelector<HTMLTextAreaElement>("#message-text");
  if (field) {
    const readOnly = view.readOnlyReason !== undefined;
    const wasReadOnly = field.readOnly;
    field.readOnly = readOnly;
    if (readOnly && field.placeholder !== READ_ONLY_PLACEHOLDER) field.placeholder = READ_ONLY_PLACEHOLDER;
    if (!readOnly && wasReadOnly) fitComposerPlaceholder(field);
    const composer = field.closest<HTMLElement>(".message");
    if (composer) {
      if (view.readOnlyReason === undefined) delete composer.dataset.readOnly;
      else composer.dataset.readOnly = "true";
    }
  }

  const status = root.querySelector<HTMLElement>("#message-status");
  if (status) {
    const reason = view.sendReason ?? view.readOnlyReason;
    const shown = reason === undefined ? view.messageStatus : { text: reason, error: false };
    status.textContent = shown?.text ?? "";
    status.className = `message-status${shown?.error ? " error" : ""}`;
    status.hidden = shown === undefined;
  }

  setNotice(root.querySelector<HTMLElement>("#message-delivery"), view.delivery);

  const pairing = view.pairing;
  if (pairing) {
    const feedback = root.querySelector<HTMLElement>("#pair-dialog .pair-status");
    if (pairing.exchangeInFlight || pairing.createInFlight || pairing.cleanupRetryInFlight || pairing.status === undefined) {
      feedback?.setAttribute("role", "status");
    }
    setNotice(feedback, pairing.status);
    const form = root.querySelector<HTMLFormElement>("#pair-form");
    if (form) form.setAttribute("aria-busy", String(pairing.exchangeInFlight));
    const submit = root.querySelector<HTMLButtonElement>('#pair-form button[type="submit"]');
    if (submit) {
      submit.disabled = pairing.exchangeInFlight;
      submit.textContent = pairing.exchangeInFlight ? "Pairing…" : "Pair";
    }
    const create = root.querySelector<HTMLButtonElement>("#pair-create");
    if (create) {
      create.disabled = pairing.createInFlight;
      create.textContent = pairing.createInFlight ? "Creating…" : "Create pairing code";
    }
    const close = root.querySelector<HTMLButtonElement>("#pair-close");
    if (close && close.dataset.role !== "cleanup") close.textContent = pairing.createInFlight ? "Cancel" : "Close";
    const retry = root.querySelector<HTMLButtonElement>("#pair-cleanup-retry");
    if (retry) {
      retry.disabled = pairing.cleanupRetryInFlight === true;
      retry.textContent = pairing.cleanupRetryInFlight ? "Retrying…" : "Retry cleanup";
    }
  }
}
