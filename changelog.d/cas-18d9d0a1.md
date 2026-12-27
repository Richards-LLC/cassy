### Changed — Fallow project support

- **Fallow support for Rust projects** — `cas init` and `cas update` now install the Fallow 4.1 skill in Rust projects. `cas doctor` reports missing or outdated Fallow tools in JavaScript and TypeScript projects and missing `cargo-fallow` or `cargo-shear` in Rust projects. These advisories leave the exit status unchanged.
