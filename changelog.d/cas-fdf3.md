### Fixed — Test account isolation

- **Codex trust isolation** — Tests and release-gate suites now isolate `CODEX_HOME`, including integration subprocesses. A transaction tripwire rejects test writes outside temporary storage and follows config symlinks before checking the destination.
