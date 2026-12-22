### Fixed — Developer checks

- **Limits and guards meant for tests work again in every crate's unit tests** — Was: code that moved out of cas-cli asked `cfg!(test)`, which is false while another crate's tests run it. cas-cli's tests read the project registry with the shipped limit of 100 ms per row and failed on a busy machine, and the daemon lane guard and the Codex config guard were off there. Now: every library crate asks one helper, `cas_types::in_unit_test_process()`, and the crate architecture check rejects a new `cfg!(test)` in a library crate. A built `cas` keeps the shipped limits.
