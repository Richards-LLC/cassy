### Fixed — Verification

- **A whole-delivery finding no longer loses the verdict** — Was: a verifier issue with no `file` was refused with -32602, the dispatch was lost and the merge stalled until a supervisor retried. Now: `file` is optional, the verdict is recorded, and the finding shows as `(delivery-level)`.
