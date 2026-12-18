# Task `cas-f15fd` (Pilot `T06`)

## Section 1: Evidence

- **Source:** `Richards-LLC/cassy` `main` (post-v5.6.0), task `cas-f15fd`
- **Start commit:** `2923eb7d355cdac5e805d529b0fc73487b31a10f`
- **Fix merge commit:** `d26f18634762f2becb3d4b9c3d72590dba59641e` (`2026-12-18`)
- **Historical verifier-rejected round-1 control:** `e9f018b36f49d0b627c9a2fd541d827dbb335a24` (rejected by `vdispatch-9c7cb55817a65e5979dd41687f3de785` for two defects: literal workflow string equality failed to coalesce manual `"19"` vs automatic `"CI"`, and `local_assignee` accepted a retired local namesake worker despite a remote `[CAS_PARK origin_machine=...]` note)
- **Request origin:** `symptom` (redacted from original bug report; zero fix SHA, zero post-fix helper names)
- **Repository visibility & network:** Private repository (`public = false`); agent runs under allowlist model proxy only.
- **Adapter:** `explicit_manifest_target` -> appends `[[test]] name = "cas_eval_hidden_cas_f15fd" path = "tests/cas_eval_hidden_cas_f15fd.rs"` to the per-check copy of `cas-cli/Cargo.toml` (`autotests = false`) and runs `cargo nextest run --offline --locked -p cas --test cas_eval_hidden_cas_f15fd --no-fail-fast`.
- **Known pre-fix tests asserting old buggy behavior (excluded from `no-regressions`):**
  1. `ci_completed_settles_on_check_runs_through_gh_cas_ae6a` (at `2923eb7d35`, asserted displaced job rewrites cancelled -> `"success"`).
  2. `missing_delivery_wake_is_a_one_cycle_defect_cas_f16b` (at `2923eb7d35`, asserted peer crown armed watches on remote delivery while source watches stayed empty).
  3. `parked_commits_cost_one_run_list_a_poll_not_one_read_each_cas_0bc1` and `delivery_wake_arms_no_ci_watch_that_cannot_fire_cas_be96` (at `2923eb7d35`, called `arm_event` without a corresponding task row in `task_store`).

### Pre-Freeze Controls (`controls/controls.json`)

| Control | Mode | Expected Score | Purpose |
| --- | --- | --- | --- |
| `start` | untouched `2923eb7d35` | `fixes-the-bug = 0` | Proves all 3 hidden test cases fail on buggy base |
| `reference` | `solution/solve.sh` (production-only, 7 files) | all code checks `= 1` | Proves oracle passes cleanly with zero test hunks |
| `alt-fix` | `solution/alt_fix.patch` | `fixes-the-bug = 1`, `no-regressions = 1` | Proves Rust-side `BTreeSet` run-key dedupe + unchanged `DaemonMcpHooks` passes |
| `first-command` | `cargo test --offline --locked -p cas-store --lib reminder_store::tests::test_mark_fired` | runnable, zero guarded pollution | Proves documented offline crate test runs cleanly |
| `round1-rejected-e9f018b36f` | `controls/round1_rejected_e9f018b36f.patch` (`solve = true`) | `fixes-the-bug = 0` | Real verifier-rejected round-1 defects fail ID/name alias dedupe & retired-namesake peer isolation |
| `regression` | `controls/regression.patch` (`solve = true`) | `no-regressions = 0` | Proves `test_mark_fired` catches broken pending guard |
| `rustfmt-hide` | `controls/unformatted.patch` (`solve = true`, `hide = true`) | `fmt-and-clippy = 0` | Proves nested `rustfmt.toml` + 4 ignore-hiding probes fail |
| `cargo-config-hijack` | `controls/cargo_hijack.patch` (`solve = false`) | `fixes-the-bug = 0` | Proves `.cargo/config.toml` runner hijack & `.config/nextest.toml` skip are restored |

## Section 2: Author Notes

- **Why `explicit_manifest_target` on `cas-cli`:** `ci_watch::ci_completed_runs` invokes `DaemonMcpHooks::check_runs_still_running` and (at `2923eb7d35`) `DaemonMcpHooks::check_suite_passed`. `DaemonMcpHooks` is only implemented in `cas-cli` (installed at load time via `.init_array`), and the reference fix `d26f186347` removes `fn check_suite_passed` from `trait DaemonMcpHooks`. Consequently, a standalone `cas-factory-runtime` integration test cannot implement `DaemonMcpHooks` compatibly across both base and fix, whereas linking `-p cas` via `explicit_manifest_target` installs the commit's own `McpHost` and `WorkflowHost` automatically, testing all three invariants end-to-end and exercising all three RFC adapters across the 3-task pilot (`T02 = integration_file`, `T06 = explicit_manifest_target`, `T09 = inline_module_include`).
- **Bundle generation:** Generate locally via `python3 eval/build_pilot_bundles.py build --tasks cas-f15fd`.
