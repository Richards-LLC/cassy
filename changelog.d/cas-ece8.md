### Fixed — CI

- **Pull requests enforce crate boundaries and Rust file limits** — CI now checks the workspace on every pull request, including changes confined to integration tests. The 3,000-line limit applies to 22 more files, and 10 remaining exceptions have lower ceilings.
