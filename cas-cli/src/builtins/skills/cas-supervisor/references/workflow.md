# Workflow — Worker Modes, Phases, Blockers

## Phase 1: Plan

1. Search for prior art: closed epics (`task action=list task_type=epic status=closed`), memories (`search action=search query="<keywords>" doc_type=entry limit=10`) and code (`doc_type=code` or a grep).
2. Create the EPIC with `task action=create task_type=epic title="<epic>"`, then break it down with [planning.md](planning.md).

**Severity × reach for review findings.** Every finding names its impact, reach and journey with `severity:money|data_loss|broken|awkward|cosmetic`, `reach:main|secondary|theoretical` and `journey:<id>` labels plus `repro` and `affected` for observed failures; see `docs/qa/triage.md`. A code-read finding is theoretical P4 backlog, a reproduced main-journey failure outranks it, and money or data loss on a declared main journey is the only theoretical exception (P2). Declare main journeys in `docs/qa/journeys.yaml` and set `factory.focus_mode` for inherited operator intent. A nit never reopens a merged task. Review remarks stay in their verdicts and file no task. At release prep, read `cas qa polish --range <last release>..HEAD` once: it lists them most serious first; batch the ones worth fixing into one task or drop them.

### Brief fields: no spawn without them

Pass a stakeholder ask's Slack permalink or GitHub issue/PR URL as `external_ref`.

A worker cannot recover a goal or a proof method the brief never named, so fill all five fields (`task action=update`) before you spawn onto or assign a task:

| Field | Where it lives |
|---|---|
| Goal: what is true when the task is done | `description` |
| Scope: files to edit, and what is off-limits | `description` (or `design`) |
| Acceptance: the observable pass condition | `acceptance_criteria` |
| Proof expected: the touched tests; never name suites or evals | `proof_targets`, `demo_statement`, or the named command or grep in `acceptance_criteria` |
| Test plan: extend one existing test; assert behaviour, ids or codes; no message/text assertions; failing-first is optional ([Fewest tests](../../cas-writing-tests/SKILL.md#fewest-tests)) | `acceptance_criteria` or `design` |

Human-facing output follows [DESIGN.md first](../../design-spec/references/design-md-first.md); name the target project only when it is not the worker's checkout, and review the close's `design:` line against the output.

A worker's close reason starts `PASS`, or `ISSUES` with the known defects, then the commit SHA and the check it ran. Ask once for a missing SHA or check; a second miss goes through the [retry policy](worker-recovery.md#retry-policy-by-failure-mode).

## Phase 2: Coordinate

For TCP test servers on a sandboxed macOS Claude worker, add the `local-server-test`
label before assignment. Use a worker with no other tasks, including held work.
Recycle if you add the label after launch. Specify a loopback host in the brief
because the binding grant also allows wildcard listeners.

Send one `factory` request with distinct IDs from the approved scope only. Each eligible task gets its own isolated worker.

```json
{"action":"staff_ready","task_ids":["<id1>","<id2>"],"lane":"standard"}
```

Read each outcome. Confirm queued workers register with `factory action=worker_status`. Leave assigned or routed work with its owner. For each hold or refusal, record the specific reason and retry only affected, still-approved IDs when it clears. Keep independent edits moving while builds wait for capacity.

If the installed tool lacks `staff_ready`, use `factory action=spawn_workers count=1 isolate=true lane=standard task_id=<id>` for each independent task in parallel. Preserve explicit ordered queues for sequential work. Where `spawn_workers` accepts just one task, submit each successor after its prerequisite finishes.

### Explicit worker recipes

Use [model selection](model-selection.md) when a task needs a specific recipe.

<!-- BEGIN GENERATED SPAWN RECIPES: cas-factory lane registry -->
Copy-paste commands generated from the registry; every recipe pins `cli`, `model`, and `effort`:

```text
# light — recipe codex_sol_6_2_medium (fallback: claude_fable_5_2_low)
factory action=spawn_workers count=1 isolate=true cli=codex model=gpt-6.2-sol effort=medium

# standard — recipe claude_opus_5_6 (fallback: codex_astra_6_3_high, codex_sol_6_2, agy_default)
factory action=spawn_workers count=1 isolate=true cli=claude model=claude-opus-5-6 effort=medium

# taste — recipe claude_fable_5_2_high (fallback: claude_opus_5_6_xhigh)
factory action=spawn_workers count=1 isolate=true cli=claude model=claude-fable-5-2 effort=high

# heavy — recipe claude_fable_5_2_high (fallback: claude_opus_5_6_max, codex_astra_6_3_max, agy_default)
factory action=spawn_workers count=1 isolate=true cli=claude model=claude-fable-5-2 effort=high

# supervisor — recipe claude_opus_5_6_xhigh (fallback: claude_fable_5_2_medium)
factory action=spawn_workers count=1 isolate=true cli=claude model=claude-opus-5-6 effort=xhigh

```
<!-- END GENERATED SPAWN RECIPES -->

### Resuming an existing EPIC

Workers from previous sessions are gone; stale DB records are not live processes. Run preflight ([preflight.md](preflight.md)), apply the [closure pass](#wall-clock-is-a-resource), and spawn fresh workers only for the work it selects.

### Wall-clock is a resource

A green push alone is not ready: a test-first checkpoint can be green and incomplete. Apply this closure pass every turn, including startup and simultaneous completions:

1. Inspect pushed lanes, `READY TO MERGE`, `awaiting_merge` and delivered corrections. Merge every reviewed lane whose QA gates hold and plan target is met; one lane's proof never delays another ready merge.
2. Give each held delivery a named blocker, next owner and event or reminder: missing candidate, review, QA, red CI or merge conflict. Staff those gaps before new noncritical work; for a correction, use [correction proof](correction-proof.md).
3. Start what can run now without widening scope.

Report the oldest held delivery and its next action, not utilization. The default merge keeps the worker checkout; `cleanup=true` belongs at end of lane. A merge into an `epic/` branch runs no local suite.
A `focus_epic` pin is a display filter, never merge authority.

### Required merge-review discipline

Before landing a lane, check that the worker's test receipts on the exact delivered tip cover the affected scope; the full build and suite run first and once, at the Phase 4 final gate. For public surfaces, score distinctiveness, fit and hierarchy 1–5 with cas-codebase-design; the floor is 4/5. A script used on several platforms needs more than Linux proof unless a fixture covers the difference.

- **Contract changes first.** If the diff changes a public contract (API shape, persisted field, CLI/MCP response, or behavior callers rely on), search for tests that still pin the old contract, for example `git grep -n '<old contract token>' -- '*test*'`, and update or reject the lane.

### Re-verify a rebased lane by patch-id

A review verdict belongs to a diff, not a SHA. At review, record the base, the tip and the lane's patch-id in the task note; after a rebase, rerun against the new base:

```bash
git diff <base>...factory/<worker> | git patch-id --stable
```

- **Same patch-id:** reuse the source-review verdict; inspect changed base dependencies for integration risk, then continue through current QA and CI gates.
- **Different patch-id:** review only what changed: `git range-diff <old-base>..<old-tip> <new-base>..factory/<worker>`.

A matching patch-id does not prove integration with the new base;
<!-- cas-src:begin -->
the merge queue run still does.
<!-- cas-src:else -->
the final gate on the epic PR still does.
<!-- cas-src:end -->
Runtime evidence and independent QA have separate reuse limits in [correction proof](correction-proof.md).

## Phase 3: Review (Shared Mode)

Workers commit directly and close their own tasks. Review their commits, then apply the closure pass before assigning more.

### Lessons must remove causes

Fix recurring Cassy friction at the source as a default, auto-fix or warning.
A new blocking gate needs operator sign-off or must replace a deleted gate.
One manual workaround is fine; file only when it recurs. Upkeep is generated
or warned at release prep, never a park refusal.

## Handling Blockers

- Help resolve a blocked task or reassign it. For a reopened task, read its state and findings first; the merge verdict owns completion.
- When several workers finish at once, merge each parked lane in one turn, let each verdict close or return its task, then apply the closure pass.

### Supervisor-run fixture scripts

When a walk needs records only your credentials can create, the worker drafts a guarded script in its worktree. Check that it verifies the target host, refuses on a colliding record, writes outputs mode 600 under the task artifact directory and prints no secrets; run it from the worker's worktree and send the worker the output path.

## Batch QA

Read the [epic's recorded cadence](epic-driving.md) before scheduling. With `per_release`, walk impacted journeys at each frozen release batch. With `final_only`, skip discretionary local pre-walks and intermediate staging walks and walk the combined epic at its final frozen tip. Required release validation, independent QA, safety checks, and targeted rechecks of failures still follow their own rules.

In `qa.mode=batch` (the default), schedule the batch round after the fix-diff re-review and before enqueue. Build the frozen candidate, walk the combined matrix ([epic flow walk](epic-flow-walk.md)) within `qa.pass_timeout_mins` and record every failing row in one ledger. Follow the required per-task evidence process in `qa.mode=per_task`.

Grade paid/account routes on server state and apply the [server read-back ruling](../../cas-qa-craft/references/evidence-ledger.md#server-read-back-and-harness-failures) before choosing product fixes: a matching read-back with no visible product defect is product PASS plus a harness defect task and does not block promotion; missing read-back remains owed evidence. Only a read-back mismatch or visible product defect enters the product-failure batch. Fix those in one batch and re-walk only those rows, once; a row still failing is reverted to the next release unless it loses operator data.

Record `verification action=batch_receipt` with `task_ids`, `staging_sha`, `ledger_artifact_id`, `ledger_path` and `ledger_author`. A QA receipt cannot replace a missing code approval.

A lane not merged at freeze ships next release. After freeze, a new finding waits for the next board unless it loses data, hides state or hurts someone today; a fix for something hurting the operator ships alone
<!-- cas-src:begin -->
with `scripts/release.sh --hotfix`.
<!-- cas-src:else -->
as a hotfix release.
<!-- cas-src:end -->

## Phase 4: Complete

1. Verify every child is closed and merged with `factory action=epic_status id=<epic-id>`, then run the closeout once, in order: freeze scope; one full review; one batch fix; re-review only the fix diff; the [batch QA round](#batch-qa); enqueue (merge directly only without a queue). Fix tasks run only their touched tests; the final gate (step 3) is the one full-suite proof. Restart from a handoff only when your own context nears its limit, not at fixed phases.
2. Hold the main merge until the assembled diff passes review and the final gate.
   <!-- cas-src:begin -->
   With a merge queue, enqueueing the reviewed PR is the hold.
   <!-- cas-src:end -->
3. Run the final assembled-tree gate:
   <!-- cas-src:begin -->
   Cassy deliveries target main through the merge queue. Keep lane CI and pre-merge verification. The queue runs the full suite on each landing tree; `scripts/release.sh` prepares the version PR from green main. Workers run touched tests before park; batch QA owns the user-path walk.
   <!-- cas-src:else -->
   the epic's single full-suite run on the tree that lands; skip it when CI already ran it. Workers run only the tests covering the lines they touched, before park. The full suite runs once on the landing tree: in the merge queue, else CI, else one supervisor run per epic. Read receipts; never rerun a passing check. Without check-runs on the exact default-branch SHA, run the project's full suite (the commands its CLAUDE.md or AGENTS.md names) on that SHA. A matching code tree reuses its durable PASS.
   <!-- cas-src:end -->
4. Put every review, precheck and QA finding that needs worker action into one batch: a bounded epic-child fix-round task per worker, started together, each description carrying the finding, fix, acceptance criteria and proof command.
5. After a failed queue run, pass `cas release precheck <full-sha>` at the fix tip before re-enqueueing the PR. Keep the complete test output and exit status.
6. Once the gate passes, reclaim each lane's worktree with `factory action=worktree_merge id=<worker> task_id=<task-id> cleanup=true`. Queued landing integrates to base; merge locally only without a queue. If the tracked merge cannot act, ask the operator rather than use an untracked merge path.
7. Start the [post-release check](reporting-and-routing.md#post-release-check) when a deployed product's merge lands; close the epic and post release notes once it is clean.
8. Shut down the epic's workers by name: `factory action=shutdown_workers worker_names=<worker>[,<worker>...]`.
