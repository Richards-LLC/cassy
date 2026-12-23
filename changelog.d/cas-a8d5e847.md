### Fixed — Factory

- **Worker tests use CI's caller environment** — `worker-check` strips inherited Cassy identity from Rust test children so worker sessions can no longer mask failures that surface in CI.
