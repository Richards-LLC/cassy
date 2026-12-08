### Added — Factory

- **Harness parity is checked, not assumed** — Was: nothing recorded which Cassy features work on which worker harness, so a guard that knew only Claude's tool names or a hook Codex never fires shipped unnoticed. Now: one typed table in `crates/cas-pty/src/parity.rs` gives every feature a cell for Claude Code, Codex and Grok, naming the test or conformance check that proves it or the task that owns the gap; CI fails on a missing cell or on evidence that does not exist, and `cas factory preflight` prints each harness's gaps.
