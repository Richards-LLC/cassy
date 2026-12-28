import type { PairingDraft } from "./pairing-draft";
import type { PairingOperation, PairingOperationCoordinator } from "./pairing-operation";
import type { PendingPairing, PendingPairingClearResult } from "./pending-pairing";

export interface PairingCleanupState {
  pendingPairing: PendingPairing | null;
  pairingDraft: PairingDraft;
  exchangeInFlight: boolean;
  status: string;
}

export function pairingCleanupFailureUpdate(options: {
  coordinator: PairingOperationCoordinator;
  operation: PairingOperation;
  expectedPending: PendingPairing;
  current: PairingCleanupState;
  cleanupMessage: string;
  resetDraft: () => PairingDraft;
}): PairingCleanupState | null {
  if (!options.coordinator.isCurrent(options.operation) || options.current.pendingPairing !== options.expectedPending) return null;
  return {
    pendingPairing: null,
    pairingDraft: options.resetDraft(),
    exchangeInFlight: false,
    status: options.cleanupMessage,
  };
}

export function pairingStorageClearFailureMessage(message: string, cleared: PendingPairingClearResult): string {
  return cleared.failClosed
    ? message
    : `${message} Browser storage could not durably block this pairing request; keep this page open and retry after storage access is restored.`;
}

export interface CancellationOutcome {
  readonly cleanupFailed: boolean;
  readonly verifying: boolean;
  readonly status: string;
}

export function cancellationOutcome(cleared: PendingPairingClearResult, exchangeInFlight: boolean): CancellationOutcome {
  if (!cleared.failClosed) {
    return {
      cleanupFailed: true,
      verifying: false,
      status: "Browser storage refused to record the cancellation, so a reload could still see the discarded invitation. Keep this page open and retry the cleanup once storage access is restored.",
    };
  }
  if (exchangeInFlight) {
    return { cleanupFailed: false, verifying: true, status: "Cancelling pairing and verifying local cleanup…" };
  }
  return {
    cleanupFailed: false,
    verifying: false,
    status: cleared.persistentRemovalFailed
      ? "Pairing cancelled. Browser storage removal was denied, so the request was durably blocked instead."
      : "Pairing cancelled.",
  };
}

export const INVALID_PAIRING_LINK_MESSAGE = "This pairing link is invalid or incomplete, so nothing was paired. Create a pairing code here, or open a fresh link printed by cas hub pair on the machine.";
export const EXPIRED_PAIRING_INVITATION_MESSAGE = "This pairing invitation expired before it was used. Create a pairing code here, or open a fresh link printed by cas hub pair on the machine.";

export interface CleanupStepContext {
  readonly cause: "cancel" | "failure";
  readonly storeOpen: boolean;
  readonly rollbackPending: boolean;
}

export interface CleanupStepCopy {
  readonly title: string;
  readonly discarded: string;
  readonly outstanding: string;
  readonly next: string;
}

export function cleanupStepCopy(context: CleanupStepContext): CleanupStepCopy {
  const outstanding = [
    ...(context.storeOpen ? ["Browser storage refused to record the cancellation, so a reload could still see the discarded invitation."] : []),
    ...(context.rollbackPending ? ["The credential this browser started saving is blocked and invisible, but removing it from browser storage has not completed."] : []),
  ];
  return {
    title: context.cause === "cancel" ? "Could not finish cancelling" : "Pairing failed and cleanup is incomplete",
    discarded: context.cause === "cancel"
      ? "Pairing was cancelled on this page and the discarded invitation cannot be resumed here."
      : "Pairing did not complete and its invitation was discarded; it cannot be resumed here.",
    outstanding: outstanding.length ? outstanding.join(" ") : "The cleanup this page owes has not completed.",
    next: "Keep this page open and retry once browser storage is available. This blocks this browser only; copies of the link elsewhere remain subject to the machine's own expiry.",
  };
}
