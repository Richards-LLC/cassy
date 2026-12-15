### Changed — Build

- **Project layer crate** — Was: stores, migrations, sync, cloud config and embeddings, hybrid search, history, knowledge and memory modules compiled inside the `cas` crate. Now: they compile as the separate `cas-project` workspace crate, which `cas` re-exports at the same paths. Migration files now live under `crates/cas-project/src/migration/migrations/`. Their log events that use the default module target now report `cas_project::` targets.
