export class PairingExchangeError extends Error {
  /** The caller keeps the invitation for a safe retry; this does not imply the hub left it unused. */
  readonly recoverable: boolean;

  constructor(message = "This pairing invitation has expired or was already used.", options: { recoverable?: boolean } = {}) {
    super(message);
    this.name = "PairingExchangeError";
    this.recoverable = options.recoverable ?? false;
  }
}

/**
 * The hub accepted the exchange — the one-time invitation is consumed and the
 * device is recorded there — but this browser could not persist the credential.
 * Restoring storage does not un-consume the invitation, so this is its own
 * outcome: not "expired or already used", not a raw storage exception (F3).
 */
export class PairingStorageError extends PairingExchangeError {
  constructor(readonly cause: unknown) {
    super("The machine approved this browser, but this browser could not save access. Restore browser storage, then get a fresh invitation.");
    this.name = "PairingStorageError";
  }
}

export class PairingCleanupError extends PairingExchangeError {
  constructor(readonly cause: unknown) {
    super("Pairing cancellation is incomplete: the canceled credential is blocked, but durable cleanup is still pending.");
    this.name = "PairingCleanupError";
  }
}
