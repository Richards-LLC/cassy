import { bindModal } from "./modal";

export interface PairingDialogState {
  createInFlight: boolean;
  exchangeInFlight: boolean;
  hasPendingPairing: boolean;
}

export function pairingDialogCancellationActive(state: PairingDialogState): boolean {
  return state.createInFlight || state.exchangeInFlight || state.hasPendingPairing;
}

export function bindPairingDialogCancel(
  dialog: HTMLDialogElement,
  state: () => PairingDialogState,
  cancel: () => void,
): void {
  bindModal(dialog, {
    beforeDismiss: () => {
      if (!pairingDialogCancellationActive(state())) return;
      cancel();
      return false;
    },
  });
}

export function focusPairingFeedback(dialog: HTMLDialogElement | null): void {
  const feedback = dialog?.querySelector<HTMLElement>(".pair-status");
  if (!dialog?.open || !feedback || feedback.hidden || !feedback.textContent?.trim()) return;
  feedback.setAttribute("role", "alert");
  feedback.focus({ preventScroll: true });
  feedback.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
}
