export class PairingExchangeError extends Error {
  readonly recoverable: boolean;

  constructor(message = "This pairing invitation has expired or was already used.", options: { recoverable?: boolean } = {}) {
    super(message);
    this.name = "PairingExchangeError";
    this.recoverable = options.recoverable ?? false;
  }
}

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
