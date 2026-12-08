### Fixed — Coordination

- **A worker can read its own supervisor's transcript with `peer_transcript`** — Was: every worker call failed with "registered supervisor required", even for the supervisor that spawned it. Now: a worker names its supervisor (or `supervisor`) and gets the same redacted, 8 KB-capped excerpt back at once, for that supervisor's current session only. Any other supervisor, another session, or a caller that is neither worker nor supervisor is refused with `INVALID_REQUEST` (was `INVALID_PARAMS`).
