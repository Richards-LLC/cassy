### Fixed — Verification

- **A whole-delivery finding no longer loses the verdict** — Was: a verifier issue with no `file` was refused with -32602, the dispatch was lost and the merge stalled until a supervisor retried. Now: `file` is optional, the verdict is recorded, and the finding shows as `(delivery-level)`.
- **Malformed issues from the automatic verifier get one correction round** — Was: any refused issue shape ended the review and released the dispatch. Now: the verifier is re-run on the same dispatch with the refusal reason and its own output, and its corrected verdict is recorded.
