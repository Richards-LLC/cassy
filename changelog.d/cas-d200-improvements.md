### Fixed — Factory

- **`worker_status` shows STALLED for an agy worker stuck in an old turn** — Was: an agy worker with a long-open turn, no progress and a live heartbeat read "between turns", hiding the stall. Now: agy counts as a turn-observable harness, so the same worker reads STALLED like Claude, Codex and Grok workers.
