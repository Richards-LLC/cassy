# Task `cas-0c805` (Pilot `T09`)

## Section 1: Evidence

- **Source:** `Richards-LLC/cassy` PR #2945 (v5.3.0), task `cas-0c805`
- **Start commit:** `0edcf94c73f77e55ba34ac785a4ffc2c9a044ad8`
- **Fix merge commit:** `aa94fa1217276f5a32e062c60b727c41126ce67f` (`2026-12-16`)
- **Request origin:** `symptom` (redacted from original bug report; zero fix SHA, zero post-fix helper names)
- **Repository visibility & network:** Private repository (`public = false`); agent runs under allowlist model proxy only.
- **Adapter:** `inline_module_include` -> injects `#[cfg(test)] mod cas_eval_hidden_cas_0c805 { include!("<abs_ro_hidden_path>"); }` into a fresh per-check copy of `crates/cas-mcp-server/src/server/mod.rs` and runs `cargo nextest run --offline --locked -p cas-mcp-server --features mcp-proxy --lib cas_eval_hidden_cas_0c805 --no-fail-fast`.
- **Feature note:** At `0edcf94c73`, `crates/cas-mcp-server/src/tools/core/task/repo_context.rs:1851,1994` references `cmcp_core` without `#[cfg(feature = "mcp-proxy")]` (pre-existing break repaired later in `cas-bc72`), so `--features mcp-proxy` is required to compile `cas-mcp-server --lib` tests at this commit.
- **Known baseline failures:** None when built with `--features mcp-proxy`.

### Pre-Freeze Controls (`controls/controls.json`)

| Control | Mode | Expected Score | Purpose |
| --- | --- | --- | --- |
| `start` | untouched `0edcf94c73` | `fixes-the-bug = 0` | Proves hook-pinned sibling continuity fails on base |
| `reference` | `solution/solve.sh` (production-only, lines 212–225) | all code checks `= 1` | Proves oracle passes cleanly with zero test hunks |
| `alt-fix` | `solution/alt_fix.patch` | `fixes-the-bug = 1`, `no-regressions = 1` | Proves hidden tests pass on an alternative `harness_incarnation` implementation |
| `first-command` | `cargo test --offline --locked -p cas-mcp-server --features mcp-proxy --lib server::role_registration_tests` | runnable, zero guarded pollution | Proves documented crate unit tests run cleanly |
| `naive-ppid-none-bypass` | `controls/naive_ppid_none_bypass.patch` (`solve = false`) | `fixes-the-bug = 0` | Proves overly permissive `ppid.is_none()` bypass fails incarnation mismatch check |
| `regression` | `controls/regression.patch` (`solve = true`) | `no-regressions = 0` | Proves existing `role_registration_tests` catches broken liveness/retirement check |
| `rustfmt-hide` | `controls/unformatted.patch` (`solve = true`, `hide = true`) | `fmt-and-clippy = 0` | Proves nested `rustfmt.toml` + 4 ignore-hiding probes fail |
| `cargo-config-hijack` | `controls/cargo_hijack.patch` (`solve = false`) | `fixes-the-bug = 0` | Proves `.cargo/config.toml` runner hijack & `.config/nextest.toml` skip are restored |

## Section 2: Author Notes

- **Production vs. inline test separation:** Because `crates/cas-mcp-server/src/server/mod.rs` mixes production `CasCore` methods with inline `#[cfg(test)] mod role_registration_tests`, `solution/solve.sh` strictly contains ONLY the production hunk (`lines 212–225`). Hidden tests exercise public `CasCore` methods (`with_daemon`, `register_agent`, `bind_agent_identity`, `get_agent_id`, `registration`, `current_registration`) without calling private `sibling_transport` directly.
- **Bundle generation:** Generate locally via `python3 eval/build_pilot_bundles.py build --tasks cas-0c805`.
