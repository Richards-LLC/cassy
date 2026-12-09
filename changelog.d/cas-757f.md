### Fixed — Factory

- **Quiet worker notes reach the supervisor** — Was: a worker's quiet or status note to the supervisor surfaced at no turn, aged 24 hours and was quarantined, and each quarantine retried a wake to `director` and then reported "worker wake failed" for the supervisor. Now: those notes appear once in the next turn's inbox digest line, expired Director state records settle with no notice, quarantine notices are inbox-only, and supervisor or Director targets never raise a worker-wake-failed notice.
