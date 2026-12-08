### Fixed — Batch QA

- **A production walk's own receipt reaches the verifier** — Was: a walk's receipt names the deliveries it walked, so the verifier's list of receipts for the walk task came back empty and the walk was rejected for a receipt the supervisor had recorded. Now: the list also holds the receipts backed by the ledger the walk task published.
