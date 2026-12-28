# Factory Worker — Discipline

## Scope and test design

Run the tests that cover the code you touched; name each file or filter you ran.
Compile and run your new tests before you park; CI is not the first compiler.

Workers compile and test Rust only through the capped runner, at a clean commit: `cas factory worker-check --cas-root "$CAS_ROOT" -- -p <crate> --lib` (`--tests` when tests changed) compiles one crate; `cas factory worker-check --cas-root "$CAS_ROOT" -- nextest run -p <crate> [--lib|--test <harness>] -E 'test(<module::name>)'` runs named tests. Each run waits for the builder cap and host-pressure admission, runs one at a time per checkout and records a receipt (commit, crate, filter, pass count). Raw cargo builds and tests are refused; the landing run is the first full suite.

<!-- cas-src:begin -->
`CONTRIBUTING` names the scoped commands.
For distinct test targets on one clean commit, join named runs with `--and` to share workspace guards and one build.
Each target keeps its own count, log and receipt. A failed or empty selection stops the group.

```bash
cas factory worker-check --cas-root "$CAS_ROOT" -- \
  nextest run -p cas-hub -E 'test(machine_protocol_tests)' --and \
  nextest run -p cas-project -E 'test(m316_commander_turn_receipts)'
```
<!-- cas-src:else -->
The project's CLAUDE.md or AGENTS.md names the scoped commands.
<!-- cas-src:end -->
Use [Fewest tests](../../cas-writing-tests/SKILL.md#fewest-tests) and
[Test hygiene](../../cas-writing-tests/SKILL.md#test-hygiene) for test design and failing-first cases; scope determines existing tests to run, not new
tests to add. Docs-only and no-code tasks prove their acceptance check instead
(e.g. markdownlint, `cas codemap status`, a published artifact); don't add code
tests to them. Record non-Rust exit status and actual test count; zero tests
are not a pass. Report a subset by what it ran (`412 tests, 38 files`), never as
"the full suite".

## macOS Claude test servers

For TCP `listen EPERM`, ask the supervisor for a dedicated launch with the
`local-server-test` task label. Bind to `127.0.0.1` or `::1` on port zero.
Omitting the host can expose the fixture on every interface.

Unix sockets remain restricted to the checkout's private `sc` directory. For
a `tsx` pipe error under `/tmp/claude-*`, use `node --import tsx --test <file.ts>`
for Node tests to avoid starting the CLI's IPC server.

## Run and wait

Background commands expected to take more than two minutes and keep their log.
Each has one completion owner; never poll its log.

- **The harness reports background completion:** put the whole sequence in one
  background command and chain plain checks. The first failure or admission
  refusal ends the chain and shows in its output.

  ```bash
  cas factory worker-check --cas-root "$CAS_ROOT" -- -p <crate-a> --lib &&
    cas factory worker-check --cas-root "$CAS_ROOT" -- -p <crate-b> --lib
  ```

- **It does not, or admission refused a check:** launch one check with
  `--detach` and its output redirected to a log, as a foreground call. It
  returns at once, queues for capacity and wakes you once with its exit status.
  A refusal prints this command; run it once, end the turn, then run the checks
  left in the chain after a passing wake.

For another command with no completion notice, set a single delayed reminder. A
capacity queue stays InProgress. Escalate only a capacity issue that needs
supervisor action.

When waiting on CI, register one cross-session `ci_completed` reminder for the
exact pushed SHA and end the turn. Use the
[reminder decision table](../../cas-supervisor/references/reminders.md#decision-table)
for other waits. Never use `gh run watch` or a CI polling loop.

## Browser checks

Use [cas-playwright-tests](../../cas-playwright-tests/SKILL.md) for named specs and
follow the project's instructions for touched files and journeys.

## Check the committed change before parking

Address fixture contract hints when running changed tests. Follow [the real
producer](../../cas-writing-tests/references/mocking.md#choose-the-boundary)
before fixing a cast or untyped mock. Add the fixture and producer source locations
to the existing proof when they matter to the result, using the same evidence as
[Fake seams](../../cas-qa-craft/references/release-quality-review.md#lenses).
A hint is not a verdict and does not request another review.

Before rewording user-facing text, grep the tests for the old wording. Measure
a size or count claim on a real tree as well as a fixture. List each module run
in the close reason.

Read the diff and trace callers, struct literals and match arms across
consumers. Before the push, cut the tests you added to the
[fewest that fail without the change](../../cas-writing-tests/SKILL.md#fewest-tests).
After a CI failure, rerun only the failing test or spec.

## Clean-CI environment

Factory shells export `CAS_*` identity variables. When a diff touches agent
resolution, coordination, messaging, cloud config or another environment-sensitive
path, name it in the close note so assembly uses the clean-environment wrapper.
`CAS_ROOT` and `CAS_CLONE_PATH` can redirect a test to the main checkout's `.cas`.
