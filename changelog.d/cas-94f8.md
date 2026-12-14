### Changed — Build

- **Runtime foundation crate** — Was: configuration, built-in catalogs, bounded processes, git and GitHub primitives, logging, tracing and telemetry compiled inside the `cas` crate. Now: they compile as the separate `cas-runtime` workspace crate, which `cas` re-exports at the same paths. Built-in skill files stay under `cas-cli/src/builtins/`. Log targets for these modules now start with `cas_runtime::`.
