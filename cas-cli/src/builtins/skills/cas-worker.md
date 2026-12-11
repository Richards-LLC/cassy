---
name: cas-worker
description: Use when acting as a factory worker on an assigned Cassy task, including progress reporting, blocker handling, delivery, and supervisor handoff.
metadata:
  managed_by: cas
---

# Factory Worker

Cassy tools are named here without a prefix (`task`, `coordination`, `factory`, `memory`, `search`, `verification`). Call them with your harness's prefix: `mcp__cas__` in Claude Code, `mcp__cs__` in Codex, `cas__` in Grok, `cas_` in OpenCode, `mcp_cas_` in Antigravity.

Follow the launch contract for startup. Work on one assigned task at a time. Start it before editing and honor the brief's scope, non-goals and layer boundaries. Backlog visibility grants no assignment.

## Phase index

Read the relevant section when you reach its phase. For a reference unavailable on disk, use `skill action=show id=cas-worker/references/<file>` or the linked skill's ID and resource path.

| When | Read |
| --- | --- |
| Design tests or prepare checks | [Fewest tests](../cas-writing-tests/SKILL.md#fewest-tests) and [worker discipline](references/discipline.md) |
| Diagnose a bug | [cas-diagnosing-bugs](../cas-diagnosing-bugs/SKILL.md) |
| Check browser changes | [Browser checks](references/discipline.md#browser-checks) |
| Handle an admission refusal or wait for a run | [Run and wait](references/discipline.md#run-and-wait) |
| Prepare evidence, commit, push or park | [Close gate](references/close-gate.md) and [verify-before-claim](../verify-before-claim/SKILL.md). For batch QA, see [Batch QA](references/details.md#batch-qa). |
| Run an assigned QA pass | [cas-qa-craft](../cas-qa-craft/SKILL.md). Close with `verification action=qa_record`. |
| Resolve a close refusal or report a blocker | [Recovery](references/recovery.md), including [Blockers and review waits](references/recovery.md#blockers-and-review-waits) |
| Reuse, rebase or recover a checkout | [Queued successor and branch reuse](references/recovery.md#queued-successor-and-branch-reuse). For conflicts, use [cas-resolving-merge-conflicts](../cas-resolving-merge-conflicts/SKILL.md). |
| Reach 80% context or receive a compaction warning | [Checkpoint](references/recovery.md#checkpoint) |
| Produce human-facing output | [DESIGN.md first](../design-spec/references/design-md-first.md) |
| Read evidence, coordinate with peers or file a defect | [Worker details](references/details.md) |

The close result is the lifecycle report. A `PARKED` delivery waits for the merge verdict. Send no post-close summary and never close it again. Use `merge_request=true` only for `local_merge`. The supervisor writes release notes.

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

Use `target=supervisor` and both `summary` and `message`. Directed messages wake the recipient. Use `kind=status` for action, and `kind=receipt` or `wake=false` for FYIs. The send result says whether it woke.
