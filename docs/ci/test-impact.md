# Change-scoped Rust CI

Factory pushes run formatting, policy and script checks only: lane CI runs no Rust
tests. A worker runs the set in "Before hand-in" below, and the landing run is the
first full suite. Epic-targeted PRs run import/dependency-selected nextest tests. Default-branch PRs run the required
Fast Validation admission lane and an advisory macOS notice. Release Prebuild
proves macOS before publication. The fast-admission gate decides
which factory lane executes; it does not change the test selector. Merge-queue
entries also select their suite tests (see "Main suite selection" below); a main
push archives and runs the whole suite (cas-4d76). Snapshot-input routing and
protected main-push receipt reuse retain their existing gates. The weekly schedule and manual dispatches
run the whole workspace suite.

`python3 scripts/ci-test-impact.py plan --base-sha <base> --out plan.json`
inspects the committed merge-base diff without invoking Cargo. It selects changed
crates and their reverse workspace dependencies, then follows coarse top-level
Rust module references/imports. Within cas, it selects unit-test module prefixes
and original integration suite stems. `scripts/cas-test-targets.py` supplies the
stem-to-harness map; `--check` rejects unregistered source suites before compilation.
Consolidated suites use `binary(integration_...) and test(original_stem::)`.
Opaque integration imports and subprocess entry points stay selected.

Both CI classifiers inspect the committed Rust sources before skipping a docs-only
diff. Literal `include_str!` and `include_bytes!` paths (including manifest-relative
`concat!` paths) and build-script inputs such as `cargo::rerun-if-changed` keep
Rust validation enabled. The test selector retains the consuming crates and
their reverse dependencies.

Any change under `cas-cli/src/` also retains the mechanically discovered
subprocess suites, regardless of their linked library imports. The source scan
follows literal `#[path]`, module and `include!` helpers and conservatively retains
`assert_cmd`, `Command`, binary-path helpers and `command()` callers. It can
include tests that spawn other tools; uncertainty must not omit a binary contract.
The sorted `subprocess_stems` list is printed by lane planning and stored in the
existing plan/run receipt, including when other changes widen to the workspace.
This adds no job or stage.

Ambiguous module roots retain all affected library tests. Crate consumers run
unfiltered. Missing/deleted roots, unsupported manifests, unknown changed paths,
build/test policy changes and malformed/unavailable history widen to crate or
workspace selection. A zero-matched run retries that package unfiltered; a second
zero-test result fails. Execution uses the existing zero-test receipt wrapper.
The selected invocation builds its tests directly; there is no separate duplicate
`cargo check` stage.

Before each scoped run, `history` downloads bounded recent `ci-test-impact-*`
artifacts through read-only GitHub APIs. Recorded failures only add suites or
widen scope. Artifact input never removes a test or runs a shell command. API or
schema uncertainty selects wider coverage. Downloads are size/time bounded and
cross-host redirects strip the API authorization header.

Every selected run uploads `target/ci-impact/receipt.json` and raw logs, even on
failure. Receipts name the committed head/base, changed paths, exact plan,
executed test count, wall time, failures and status. Each full-suite shard uploads
the same shape with `role=full`, comparing its observed failures against the
selection predicted for that queue diff. `post_merge_missed` lists failures outside
that prediction; recall is matched failures / observed failures. With no failures,
recall is null, not 100%. This is nextest selection recall, not a causal claim
about which earlier worker introduced a defect, and does not include doctests.

Download comparable receipts and run:

```bash
python3 scripts/ci-test-impact.py summarize --log before-or-after/receipt.json --out summary.json
```

Repeat `--log` for each receipt. The summary reports median test invocation time
and failure-weighted recall per role. Compare workflow/job wall times over equal
factory/PR sample windows to evaluate the CI-time acceptance criterion; fixture
runtime or fewer selected modules alone is not evidence of a faster CI median.
Run `python3 scripts/test-ci-test-impact.py` and `scripts/test-ci-test-tiers.sh`
for Git/transport/execution fixtures without compiling Rust.

## Before hand-in

`python3 scripts/ci-test-impact.py lane --base-sha origin/main` prints one command
a worker runs once, on the final commit, through the capped runner. Its selections
are joined with `--and`, so the guards run once and every selection shares one
Nextest build. Each selection runs against the saved binary list and keeps its
own count, log and receipt. The command covers

- each changed module’s own tests and the `cas` suites and tests named for it,
  falling back to its root module. A change no module bounds (`lib.rs`, a manifest,
  an exported macro, an embedded source) runs the crate whole, with the `cas` suite
  that tests it (`CRATE_SUITES` in the script);
- edited integration suites, tests that read a changed file, and the refusal audits;
- `cli::tests`; `builtin_archive_portability_test` when `cas-cli/tests` changed; it
  and `integration_contracts` whole when builtins or an unbounded `cas` change.

Suites that only use the changed code run first in the landing run.

The planner keeps both sides of feature gates. Cargo resolves features across
the batch, including the `cas` and `cas-runtime` guards. Nextest lists the tests
in those binaries before running them. A union can include a feature-gated
module absent from that list. If a selection consists only of disabled modules,
the runner runs the owning crate under the same batch features. Unknown terms
in a union still fail. The runner executes only the missing registry guards.

Review and export check the selected log against the runner's record of the
commit, build packages, binaries and complete list of runnable test names.
Keep the original selected logs available through review. Supervisor recording
also requires the original selected log from a capped standalone run.
If the runner cannot classify a changed input, run the indicated standalone
`nextest run -p <crate> --all-targets` through worker-check, then rerun the
printed batch to prove the named selections under the shared features.

For `cas` itself the app tests (`*_app_tests`) and `ui` run only when the delivery
changes them. They cost more than they save (cas-7834), so the landing run is the
first to run them for a change elsewhere.

## Main suite selection

On a merge-queue entry, the Fast Validation suite build runs
`python3 scripts/ci-test-impact.py lane --phase suite` against
`merge_group.base_sha`. A main push skips selection: its suite archive, built once
on the heavy slot or hosted (cas-4d76), holds every workspace test target. The job builds one archive of only the selected test targets. It runs those
tests in one shard per 500 tests, with at most six shards. The Test Compile Guard
job runs `cargo check --workspace --tests` on every non-docs queue entry, whatever
its diff class (a version bump included), and Fast Validation requires it there. When nothing is selected, no shard runs. The job summary and a notice
state the scope, the reason, the base, the test count and the nextest filter.

The plan ignores two kinds of change:

- A `Cargo.lock` or `Cargo.toml` change that only alters workspace package versions.
  So a release's version bump neither forces the workspace nor selects the bumped crates.
- Changes under `hub-web/dist/`, like other contract paths. A Rust test that names one
  is still selected.

A workspace plan keeps the full archive and six shards. So does a non-empty
selection that counts zero tests, or one that cannot be counted. It never becomes
an empty passing run. A selected run does not save a reusable full-gate receipt and
skips the MCP store-untouched guard. Its recall receipts record `role=selected`.

The per-push gate (workspace compile plus affected tests) satisfies the
`Fast Validation` check. The weekly
schedule and `workflow_dispatch` run the full workspace suite, and nothing requires
that run. When it fails, the fan-in opens one `ci-full-suite` issue, or comments on
the open one, instead of blocking. A manual `full-validation.yml` run reports as
`Manual full suite`; only a queue entry answers the required `Fast Validation` check.
