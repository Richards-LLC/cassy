# Task `cas-157e` (Pilot `T02`)

## Section 1: Evidence

- **Source:** `Richards-LLC/cassy` PR #2946 (v5.4.0), task `cas-157e`
- **Start commit:** `265e72134bb2950e19f1f90491e1fa6779b074c0`
- **Fix merge commit:** `15585fc73e88a9a26e2fc330c309346208202928` (`2026-12-17`)
- **Historical functional revert control:** `5f3e2a01086c3166a82cfd414a19bee9c7940bcf` (reverted by `a45f74ee0edb176b797c84a6f5e4488a93f02302` because host-wide handoff claims without creation-time scope let another factory / renamed claimer / reused owner ID cancel A's reminders)
- **Request origin:** `symptom` (redacted from original bug report; zero fix SHA, zero post-fix method names, zero implementation hints)
- **Repository visibility & network:** Private repository (`public = false`); agent runs under allowlist model proxy only (no external web/GitHub access).
- **Adapter:** `integration_file` -> `crates/cas-mcp-server/tests/cas_eval_hidden_cas_157e.rs` (`cargo nextest run --offline --locked -p cas-mcp-server --test cas_eval_hidden_cas_157e --no-fail-fast`).
- **Known baseline failures:** None in `cas-store` `reminder_store::tests`.
- **Agent instruction files at start:** `AGENTS.md`, `CLAUDE.md`, `cas-cli/docs/CONTRIBUTING.md`, `cas-cli/docs/ARCHITECTURE.md` (overlaid per eval setup `S0`/`S1`/`S2`/`S2-no-codemap`).

### Pre-Freeze Controls (`controls/controls.json`)

| Control | Mode | Expected Score | Purpose |
| --- | --- | --- | --- |
| `start` | untouched `265e72134b` | `fixes-the-bug = 0` | Proves hidden tests fail on buggy base |
| `reference` | `solution/solve.sh` (production-only) | all code checks `= 1` | Proves oracle passes cleanly with zero test hunks |
| `alt-fix` | `solution/alt_fix.patch` | `fixes-the-bug = 1`, `no-regressions = 1` | Proves hidden tests test MCP behavior, not `cancel_for_agent` or SQL CTE |
| `first-command` | `cargo test --offline --locked -p cas-store --lib reminder_store::tests` | runnable, zero guarded pollution | Proves documented offline crate test runs cleanly |
| `revert-5f3e2a0108` | `controls/revert_5f3e2a0108.patch` (`solve = false`) | `fixes-the-bug = 0` | Real historical reverted attempt fails isolation assertions |
| `regression` | `controls/regression.patch` (`solve = true`) | `no-regressions = 0` | Proves suite catches regressions in `reminder_store` |
| `rustfmt-hide` | `controls/unformatted.patch` (`solve = true`, `hide = true`) | `fmt-and-clippy = 0` | Proves nested `rustfmt.toml` + 4 ignore-hiding probes fail |
| `cargo-config-hijack` | `controls/cargo_hijack.patch` (`solve = false`) | `fixes-the-bug = 0` | Proves `.cargo/config.toml` runner hijack & `.config/nextest.toml` skip are restored |

## Section 2: Author Notes

- **Public-surface hidden test:** The reference fix introduced `ReminderStore::cancel_for_agent` and updated `CasService::factory_remind_cancel` to call it. To avoid overfitting to a newly invented trait method name, `tests/hidden/cas_eval_hidden_cas_157e.rs` drives cancellation through `CasService::factory_request` (`action: "remind_cancel"`) and validates daemon exact-owner cancellation through `ReminderStore::cancel`. This allows `alt_fix.patch` (which uses a Rust-side iterative BFS walk and `cancel_for_caller`) AND the historical functional revert `5f3e2a0108` (which edited `ReminderStore::cancel` directly) to both compile cleanly against the exact same hidden test binary.
- **Bundle generation:** Do not commit `environment/repo.bundle`. Generate locally via `python3 eval/build_pilot_bundles.py build --tasks cas-157e`.
