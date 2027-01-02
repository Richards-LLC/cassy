### Fixed — Factory mux

- **Held input and urgent-steer delivery** — Was: `Mux::begin_inject_at` skipped input locking and urgent steers logged interrupt telemetry. Now: injection holds operator input with stale-lock cleanup on same-name respawn, and delivery receipts record `"urgent steer"`.
