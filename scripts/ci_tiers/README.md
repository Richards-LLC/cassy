# CI tier contracts

`../test-ci-test-tiers.sh` runs two behavioral suites:

1. `executable-contracts.sh` runs the real classifier, admission/receipt guards,
   queued-run watchdog, publication retry body, cache isolation and fallback scripts with
   isolated Git/HTTP-command/process fixtures.
2. `test-policy.py` executes real workflow step bodies (the required rollup,
   runner route, Markdown filter, parser provisioning) and the shared rustup
   helper.

`policy.py` supplies parsed YAML/JSON selectors to those fixtures. The policy
and prose pin registries are retired. GitHub's required-status ruleset enforces
queue admission; the suites exercise actual command behavior.

The existing `ci-script-tests-changed` fast row runs `test-policy.py` for changes
to workflows, actions, policy fixtures and their script inputs. Slim lane CI
and protected PR admission run that row through `release-gate.sh --fast-rows`;
a policy failure fails the row. Unrelated changes skip the policy suite.

The parser requires `pyyaml==6.0.3` from `requirements.txt`. Missing PyYAML is a
hard failure, with an installation message. The CI tiers job reuses importable
YAML; otherwise it creates a venv under `RUNNER_TEMP`, installs the pinned
dependency there and puts that venv first on `PATH` before
`ci-script-tests-for-diff.py --all --compare --scope-base <comparison-base>`. This runs
the Makefile's other commands and scopes visual-QA tool fixtures to their
registered tool, test, package and fixture inputs. Provisioning uses the same
selection. An unknown base keeps every fixture; plain `--all` and
`make -C cas-cli test-ci-tiers` remain exhaustive assembly paths.
It runs `npm ci` at the repository root for the
pinned markdownlint-cli2 that `scripts/markdownlint.py` resolves. System Python
packages are never modified.

A failed script test stops a landing only when the change caused it. `--compare`
checks out the comparison base separately and reruns the failed cases there, with
that commit's own scripts and tests. A case that fails there too is named in a
warning. A case that passes there or doesn't exist there fails the job, and so
does a comparison that can't run or takes over 50 seconds. Slim lanes pass
`--compare` in the `ci-script-tests-changed` fast row, and the shared
script-suite action always does, so lanes, candidates and main name a failure in
the same words. The lane row runs `test-policy.py` through the same comparison.
Suites that don't name their failed cases
are compared whole.

The shared `.github/actions/run-script-suite-tests` action also provisions the
16 registered script/visual QA suites. PRs and candidate pushes select each suite
from its own test and input paths in `ci-script-tests-for-diff.py`, inside the
existing scoped validation job. An unrelated diff installs nothing and runs no
suite. Assembly retains every row in `test-ci-tiers`. Browser suites use the
locked `hub-web` dependencies and Chromium; PDF checks use pinned PyMuPDF in a
venv. The native terminal suite runs against the CLI the full lane already
built. Binary absence is logged explicitly in script-only contexts; native
Codex cases report their missing installed client as explicit unittest skips.

## Platform behavior

The runner cache pruning, mount-guard and job-lifetime lock fixtures exercise
Linux cgroups, `/proc`, `flock` and `findmnt`/mountpoint semantics. On Darwin the
executable suite reports these three cases as explicit skips, separately from
passed cases; it still checks the scripts and fixtures are executable. Linux
runs all three unchanged. Parsed cache policy contracts run on both platforms.
The separate `test-self-hosted-rust-setup.sh` Make cohort fixture also reports
an explicit Darwin skip because its Linux shared-toolchain concurrency contract
requires `flock`. Python policy tests exercise the real setup helper on both
platforms using POSIX file locks with isolated rustup fixtures: two simultaneous
lanes perform one install; incomplete registries, missing standard-library files,
and broken cargo fail clearly without mutating a preprovisioned toolchain.

The queued-run watchdog fixtures run on macOS and Linux. They
retain GNU `date -u -d` parsing when it succeeds and fall back to Python 3's
UTC-aware ISO-8601 parser for GitHub timestamps when it fails. The fixtures also
force the fallback on Linux, cover UTC offsets/fractions and invalid timestamps,
and verify that successful GNU parsing retains its exact result.

Workflow-body subprocess fixtures retain the parent-selected Bash executable
when isolating fake-tool `PATH`, so Homebrew Bash on macOS is not silently
replaced by the system Bash 3.2. The actual Ubuntu run scalars stay unchanged.
