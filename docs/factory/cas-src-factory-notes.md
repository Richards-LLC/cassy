# cas-src supervisor notes

Text removed from the shipped `cas-supervisor` skill, its references, and the
supervisor checklists because it is specific to the Cassy source repository or
its release train. Builtin skills ship to every project, so these notes live
here instead. Each section names the file it came from. The text is verbatim
except that headings are demoted, bare code fences carry a `text` language,
numbered steps keep their original number in bold text, and blank lines, list
markers and link brackets are normalized for Markdown lint.

## From `cas-supervisor-checklist.md` and `cas-codex-supervisor-checklist.md` — step 0 binary freshness

The shipped step 0 now runs `cas factory preflight`. The cas-src manual check was:

Step 0. **Binary freshness check.** Before anything else — confirm the running `cas serve` binary matches HEAD of this repo. A stale binary may impose legacy global verification blocks instead of the current exact-task close gate. See [preflight.md](../../cas-cli/src/builtins/skills/cas-supervisor/references/preflight.md) for the full command; the 10-second version:

   ```text
   # cas --version format: cas 2.27.0 (9b52e17-dirty 2026-07-16)
   # Fields after '(': short hash, optional -dirty (build tree had local mods), then build date.
   # Do NOT use awk '{print $NF}' — that grabs the date token, not the hash.
   cas --version | sed -E 's/.*\(([0-9a-f]+)(-dirty)? .*/\1/'   # → 9b52e17
   git rev-parse --short HEAD                                   # hash of the repo right now
   ```

   If they don't match AND `git log --oneline HEAD --not <running-hash> -- cas-cli/src/mcp crates/cas-hooks cas-cli/src/cli/factory` returns anything, the binary must be rebuilt — but **do not kill or restart `cas serve` from this active MCP session**. That stdio process is this session's Cassy-tool connection, so restarting it here disconnects the very tools needed to finish setup.

   Stop at step 0 and ask the operator to run `cargo build --release` and use the harness's MCP reconnect/restart control to launch the new `cas serve`; that keeps every worker running. `factory action=restart_supervisor` replaces only the supervisor. If the harness has already exited and the factory is still running, use `cas attach <session>` (see `cas-supervisor/references/worker-recovery.md`, Supervisor restart). Do not use `pkill` or any name-based process kill. Resume only after the Cassy tool list is restored, then rerun this checklist from step 0.

## From `cas-supervisor/references/workflow.md` — resuming an epic

Step 1. **Check for binary/source drift** — fixes merged to main since last session don't take effect until rebuild. Run `~/.cargo/bin/cargo build --release` if Cassy source changed, then ask the operator to reconnect `cas serve` through the harness's MCP control (never restart it from an active MCP session). If a "fixed" bug reappears, this is the first thing to check.

## From `cas-supervisor/references/workflow.md` — worker build cache

Refresh the quiescent baseline from the epic tip
with `scripts/refresh-worker-build-cache.sh` during a quiet window.

## From `cas-supervisor/references/workflow.md` — Phase 4 assembly gate

Step 3. The final assembled-tree gate in cas-src is the merge queue (cas-2970):
   after lane CI and the lane compile, open the epic PR and let the queue run
   the full workspace suite, doctests and archive mode on the exact merged tree.
   `Fast Validation` is the sole required context; macOS Check is excluded from
   the queue, and Release Prebuild retains pre-publish macOS proof. The diagnostic before enqueue and after a failed queue run is
   the [queue precheck](../../cas-cli/src/builtins/skills/cas-supervisor/references/workflow.md#queue-precheck):
   `cas release precheck <full-sha>` dispatches the queue's required job set on
   hosted runners, and `--status` reads the result. The queue remains the final proof.

Step 5. After the fix lands, re-enqueue the PR. For a local diagnostic run,
   capture the real exit code and record a fresh `ASSEMBLY_PROOF` for it:

   ```bash
   cargo nextest run -p cas > <artifacts_root>/<epic-id>/assembly-nextest.log 2>&1; echo $?
   ```

   Never pipe the test run to `tail`; that captures the pipe status, not the
   nextest status.

## From `cas-supervisor/references/planning.md` — review cadence

Phase 4's full final-tree gate for cross-task integration is the merge queue run.

## From `cas-supervisor/references/worker-recovery.md` — legacy verification jail

**Recovery (binary is current — exemption should apply):**

1. Rebuild Cassy: `~/.cargo/bin/cargo build --release` and ask the operator to reconnect `cas serve` through the harness's MCP control (never restart it from an active MCP session)
2. Respawn workers — they will pick up the new binary

## From `cas-supervisor/references/epic-driving.md` — release train and authoring rules

- Reject any child whose `WorkTarget` resolves to trunk; repair its target before spawning (GH #625).
- At session start, process `awaiting_merge` before open work; re-evaluate externally parked merges and install a durable wake signal when no event can wake them (GH #624).
- Carry the version bump, CHANGELOG section, and release-notes draft as the epic branch’s final commit; land them through its single integration PR before tagging for one tree, one queue cycle; reserve `release/vX-prepare` for multi-PR batch releases (version lives in the tree; the merge queue revalidates every tree).
- Own the release cut; land it through the `release/v<version>` branch prepared by `scripts/release.sh`; Release Prebuild starts when that PR enters the merge queue (`merge_group`) and on push to `main`, not on a push to the release branch. Tag as soon as it lands, because the tag workflow waits for an in-flight prebuild of the same tree.
- Keep this reference under the 2 KB operator budget; split new guidance into a separate reference file and link it when this compact playbook would grow.
- Mirror this skill/reference change into Claude, Codex, and Grok builtin trees; run flavor-drift and sync tests.

## From `cas-supervisor/references/epic-flow-walk.md` — provenance

This combined-tip check addresses the regressions found in
<https://github.com/Richards-LLC/cassy/issues/759>.

## Landing candidates on receipt targets

Worker pushes keep their scoped checks. For a target listed in
`.github/landing-receipt.json`, Cassy prepares the review locally. When review
is required, both the daemon and `worktree_merge` wait for approval of that
delivery before publishing it to `factory/candidate/<worker>/<sha>`. A pending
or rejected peer stays out of the batch. A repair that changes the delivered
code needs fresh approval.

The full suite runs on the combined candidate. Approval resumes a queued
merge, and a pending suite holds it for automatic retry. Under the target
lock Cassy rechecks the approvals and requires the full receipt for the
exact landing tree. A moved base spends the receipt and requires a new
candidate. An unchanged delivery can keep its review across a disjoint move.

## Standalone factory candidate CI

The merge gate reuses covering worker CI when it can. When the supervisor's
queued merge needs to replace cancelled code CI, it publishes the commit under
`factory/candidate/<worker>/<sha>`. The separate ref runs the factory workflow
while newer worker pushes continue to supersede older tips on `factory/<worker>`.
The queued merge still reads the checks by commit and requires green CI.
Cassy removes the candidate ref after landing or replacement. Worker shutdown
sweeps the worker's remaining candidate refs.

## For `cas-supervisor/references/epic-flow-walk.md` and `cas-qa-craft` — exact-tip binaries

In cas-src, a `real-build` row that drives the binary cites one of these sources:

- **Supervisor candidate, before merge.** Build the exact SHA with `cargo build
  --profile release-fast` in a detached checkout under
  `.cas/merge-sweeps/<id>-candidate`. Copy the binary to
  `<artifacts_root>/<project-key>/<id>/candidate/cas`, with the build log
  beside it as `build-candidate.log`. Its `--version` must print the short
  SHA, for example `cas 3.62.0 (8a41668 2026-10-17)`. Record `sha256sum`. Run
  it from scratch projects and sessions only; never install it or restart
  production with it.
- **Release prebuild archive, release queue entries only.**
  `release-prebuild.yml` builds the Linux `release-fast` and macOS archives
  for a merge-queue entry that changes the release version, or when
  `release.yml` calls it; ordinary queue entries build nothing.
  `scripts/find-release-prebuild.sh <sha>` prints `found=` and `run-id=` for a
  successful run whose head commit or tree equals `<sha>`. Download it with
  `gh run download <run-id> -n cas-x86_64-unknown-linux-gnu`. The artifacts
  expire after 14 days.
- **Installed release, after publish.** Valid once the revision is published
  and `cas --version` names it; `scripts/release-published-receipt.sh vX.Y.Z`
  supplies the published digests. It never stands in for unmerged source.

## From `cas-supervisor/references/filing-cas-bugs.md` — cas-src routing and receipts

- **Project bug or feature:** `issues.repo` — the current project's own issue
  tracker. In cas-src, create the corresponding in-repo task.

If you hit a bug during operation, find or file it in the matching repo (+1 an open match) before moving on. Actionable requests for a Richards-LLC-controlled team belong on
that component's issue board; never write, commit, or push in that team's
checkout from this repository.

- **Receipt:** after every cross-team filing, save a Cassy memory with the issue
  URL, one-line ask, and date. Recent examples are cloud-to-Cassy GH #215 and
  Cassy-to-cloud `Richards-LLC/petra-stella-cloud#44`.

## For `cas-qa-craft` and `cas-supervisor/references/reporting-and-routing.md` — upkeep stages in cas-src

cas-src runs every upkeep gate at `enforce`. Its tracked `docs/qa/journeys.yaml`
declares `enforce: enforce`, authoritative over local `qa.registry.enforce`.
Each delivery uses the stricter policy at base and head, so it cannot relax its
own gate; a relaxed header takes effect for subsequent deliveries.
The local registry setting applies only when the header has no policy. The first
`cas update` that ships upkeep keys gives existing projects a one-release
`observe` window; the tracked registry policy takes precedence. Pin the remaining
local stages from the main checkout:

```bash
cas config set upkeep.codemap enforce
cas config set upkeep.product_overview enforce
cas qa journeys --check
```

Explicit values survive later updates and clear the adoption markers. Pin
only with a binary that knows these keys: an older `cas config set` rewrites
the config without them.

cas-src keeps its Markdown narrative (`docs/qa/journeys.md` plus
`scripts/journeys-for-diff.py`): its selector also matches static imports and
CSS selectors, which globs cannot. The paired YAML registry supplies curated
owners, goals, steps, specs and invariants for HUB-J1–HUB-J21. Its opt-in
`selection: legacy_catalog` preserves semantic selection while G1–G3 and G8
enforce using registry metadata. The unmeasured traffic shares remain explicit
debt. Keep both descriptions aligned when adding or changing a journey.
