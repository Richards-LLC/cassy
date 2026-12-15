### Fixed — Factory operations

- **Daemon tests** — CLI unit tests could trigger cleanup across registered projects after factory operations moved into a separate crate. Maintenance now skips automatic host cleanup in unit test processes.
- **Review coverage** — Changes to factory and hook adapters or the gate registry now trigger adversarial review and appear in the release ledger. Editing the gate generator also selects the release contract tests.
