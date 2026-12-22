### Fixed — CI and release tooling

- **Tests before hand-in cover code in another crate** — Was: a change to
  `cas-cloud`, `cas-mcp-server`, `cas-workflow` or the cloud part of
  `cas-project` first met the `cas` integration tests for that code in its
  landing run. Now: the printed set includes the whole `integration_cloud` or
  `integration_factory` suite, and both pass inside a factory worker.
