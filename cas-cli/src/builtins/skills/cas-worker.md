---
name: cas-worker
description: Use when acting as a factory worker on an assigned Cassy task, including progress reporting, blocker handling, delivery, and supervisor handoff.
metadata:
  managed_by: cas
---

# Factory Worker

Cassy tools are named here without a prefix (`task`, `coordination`, `factory`, `memory`, `search`, `verification`). Call them with your harness's prefix: `mcp__cas__` in Claude Code, `mcp__cs__` in Codex, `cas__` in Grok, `cas_` in OpenCode, `mcp_cas_` in Antigravity.

Follow the launch contract for startup. Never self-dispatch. One task at a time. Scope is frozen. Start the task before editing. Honor non-goals and layer boundaries.

## Phase index

Read the relevant section when you reach its phase. For a reference unavailable on disk, use `skill action=show id=cas-worker/references/<file>` or the linked skill's ID and resource path.

| When | Read |
| --- | --- |
| Design tests or prepare checks | [Fewest tests](../cas-writing-tests/SKILL.md#fewest-tests) and [worker discipline](references/discipline.md) |
| Diagnose a bug | [cas-diagnosing-bugs](../cas-diagnosing-bugs/SKILL.md) |
| Check browser changes | [Browser checks](references/discipline.md#browser-checks) |
| Run a long command, handle an admission refusal or wait | Never block the pane. See [Run and wait](references/discipline.md#run-and-wait). |
| Prepare evidence, commit, push or park | [Close gate](references/close-gate.md) and [verify-before-claim](../verify-before-claim/SKILL.md). When required, use `cas qa ledger init` and `cas qa ledger check`. For batch QA, see [Batch QA](references/details.md#batch-qa). |
| Run an assigned QA pass | [cas-qa-craft](../cas-qa-craft/SKILL.md). Close with `verification action=qa_record`. |
| Resolve VERIFICATION REQUIRED, MERGE REQUIRED or a blocker | [Recovery](references/recovery.md), including [Blockers and review waits](references/recovery.md#blockers-and-review-waits) |
| Reuse, rebase or recover a checkout | [Queued successor and branch reuse](references/recovery.md#queued-successor-and-branch-reuse). For conflicts, use [cas-resolving-merge-conflicts](../cas-resolving-merge-conflicts/SKILL.md). |
| Hit low disk, a build out of space or a disk-usage question | [cas-disk-space](../cas-disk-space/SKILL.md) |
| Reach 80% context or receive a compaction warning | [Checkpoint](references/recovery.md#checkpoint) |
| Produce human-facing output | [DESIGN.md first](../design-spec/references/design-md-first.md) |
| Read evidence or coordinate with peers | [Worker details](references/details.md) |
| Route a defect | [Routing](references/details.md#credentials-and-routing). Cassy defects go to `issues.components.cassy`. Use `issues.repo`, `issues.components.violet` or `issues.components.cloud` for other defects. |

One event gets one message. The close result is the lifecycle report. A `PARKED` delivery waits for the merge verdict. Send no post-close summary. Never re-close or ask anyone to close for you. Use `merge_request=true` only for `local_merge`. The supervisor writes release notes.

## Return contract

Use this block for status, blockers and checkpoints. Include the SHA, measured evidence and any uncertainty. Keep additional detail in task notes.

```text
status: <in_progress|blocked|partial>
tip: <sha> on factory/<name>; worktree: <clean|dirty>
pushed: <sha | not pushed>
proof: <tests run with pass count | artifact path>
blocker: <cause or none>
need: <what the supervisor must do, one line, or none>
```

Use `target=supervisor` with `summary` and `message`. Use `kind=blocker` for blockers and `kind=ask` for a step only the supervisor can take, such as recording QA evidence. Both wake an idle supervisor. Use `kind=status` for progress: with `need: none` it waits for the supervisor's next turn, whatever the prose asks. Use `kind=receipt` or `wake=false` for FYIs. With `blocker=true`, omit `kind`. The send result says when no wake was requested.
