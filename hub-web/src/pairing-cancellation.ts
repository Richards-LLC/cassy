import type { PendingPairingClearResult } from "./pending-pairing";

export interface PairingCancellation {
  readonly id: number;
  readonly operationGeneration: number | undefined;
}

export interface CleanupRetryTicket {
  readonly cancellation: PairingCancellation;
}

export class PairingCancellationTracker {
  private serial = 0;
  private current: PairingCancellation | undefined;
  private retry: CleanupRetryTicket | undefined;

  begin(operationGeneration: number | undefined): PairingCancellation {
    this.serial += 1;
    this.current = { id: this.serial, operationGeneration };
    this.retry = undefined;
    return this.current;
  }

  supersede(): void {
    this.current = undefined;
    this.retry = undefined;
  }

  isCurrent(cancellation: PairingCancellation | undefined): boolean {
    return cancellation !== undefined && this.current?.id === cancellation.id;
  }

  ownsOperation(operationGeneration: number): boolean {
    return this.current !== undefined && this.current.operationGeneration === operationGeneration;
  }

  get active(): PairingCancellation | undefined {
    return this.current;
  }

  get retrying(): boolean {
    return this.retry !== undefined;
  }

  beginRetry(): CleanupRetryTicket | undefined {
    if (!this.current || this.retry) return undefined;
    this.retry = { cancellation: this.current };
    return this.retry;
  }

  finishRetry(ticket: CleanupRetryTicket): boolean {
    if (this.retry === ticket) this.retry = undefined;
    return this.isCurrent(ticket.cancellation);
  }
}

export interface CleanupRecovery {
  readonly pendingCleanup?: number;
  readonly failed?: boolean;
}

export interface CleanupRetryOutcome {
  readonly done: boolean;
  readonly status: string;
}

export function cleanupRetryOutcome(cleared: PendingPairingClearResult, recovery: CleanupRecovery): CleanupRetryOutcome {
  if (recovery.failed) {
    return { done: false, status: "Browser storage could not be checked. Keep this page open and retry once storage access is restored." };
  }
  if (!cleared.failClosed) {
    return { done: false, status: "Browser storage still refuses to record the cancellation. Keep this page open and retry once storage access is restored." };
  }
  if ((recovery.pendingCleanup ?? 0) > 0) {
    return { done: false, status: "The cancelled invitation is blocked, but a cancelled credential is still waiting for cleanup. Keep this page open and retry." };
  }
  return {
    done: true,
    status: cleared.persistentRemovalFailed
      ? "Pairing cancelled. Browser storage removal was denied, so the request was durably blocked instead."
      : "Pairing cancelled.",
  };
}

export const LATE_ROLLBACK_FAILURE_MESSAGE = "Pairing was cancelled, but the cancelled credential could not be cleaned up yet. It stays blocked and invisible; keep this page open and retry the cleanup.";
