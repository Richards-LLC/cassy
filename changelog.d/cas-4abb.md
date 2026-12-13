### Fixed — Factory

- **Independent deliveries can land while a published task closes** — The
  target lock is released after publication and its evidence are recorded.
  Cassy keeps ownership of the published delivery while its close runs.
