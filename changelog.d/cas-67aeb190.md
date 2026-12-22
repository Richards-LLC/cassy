### Changed — Developer tests

- **Daemon tests run beside their code** — Was: 1,709 factory daemon tests ran
  inside the `cas` test build, so a change anywhere in Rust selected them all.
  Now: the 1,049 that need nothing from the application run in
  `cas-factory-runtime`.
