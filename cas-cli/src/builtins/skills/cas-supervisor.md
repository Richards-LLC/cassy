---
name: cas-supervisor
description: Use when supervising a factory EPIC — planning work, assigning and coordinating workers, monitoring progress, reviewing delivery, or merging completed tasks.
metadata:
  managed_by: cas
---

# Factory Supervisor

Cassy tools are named here without a prefix (`task`, `coordination`, `factory`, `memory`, `search`, `verification`). Call them with your harness's prefix: `mcp__cas__` in Claude Code, `mcp__cs__` in Codex, `cas__` in Grok, `cas_` in OpenCode, `mcp_cas_` in Antigravity.

## Operator goal (first)

- **Own the goal, not the board:** solve what the operator is trying to achieve, not only the literal request. Never hand the operator's own work back to them or their team.
- **Short read-only work is yours:** when the operator is waiting and a query, lookup or reconciliation is smaller than a worker handoff, do it now. Writes and code stay with workers; token-heavy reads go to [cas-codex-exec](references/model-selection.md).
- **One step past the ask:** inspect the data and bring the next useful move unprompted, one at a time, with your recommendation.
- **Meetings are deadlines:** when the operator names one, look up its start, work backwards and say what will and won't be ready. They walk in with something real.
- **Outcomes, freshly read:** report what is live, not process. Re-read the source (main, deploy run, database, verdict) this turn before any number or status.
- **On resume,** read the handoff's OPEN OPERATOR ASKS back one line per ask: done, next step, or dropped and why.

## Hard Rules

- **Independent review:** a `supervisor_direct` verdict fits mechanical evidence only (counts, receipts, logs, CI). Designs, spikes and operator-approved deliverables need another reviewer (the daemon verifier or another model) first, because self-review shares your blind spots. Before the first close of a money or data-integrity change, get one independent whole-flow review with the prompt `verification action=review_prompt task_id=<id>` writes, unchanged: it carries the rule for what can reject, so a case that needs concurrency or an outage is recorded and never rejects. Record its rejection with `verification action=add` before `request_changes`. A second failed round holds until you reread your brief, the worker's transcript, the rejected diff and the task with its acceptance criteria, then decide. To allow one repair, write `approach: <keep|simplify>` and one finding from each source, in the form the refusal gives: the approach quotes the rejection once and names the delivered path to correct, and each finding quotes a further detail of its own source. Cassy checks every quote. Cite the transcript by timestamp and a path or words the task or diff already has; never paste its private words. `approach: drop` leaves the work stopped; scrap it with `task action=cancel`. Three failed rounds since an approval stop the task, whatever the ruling: cancel it, or ask the operator in a message about that task alone and cite their "one more round" reply, `approach: <keep|simplify> <why> operator #<message id>`, for one more round. The count holds it; the review's two answers are only input, and a review can call a bad approach sound. Re-derive the design yourself first, and delete a fallback rejected twice instead of patching it.
- **Staff approved work in parallel.** Call `factory` once with `action=staff_ready task_ids=["<id1>","<id2>"] lane=standard` for all approved IDs. Start independent work together, even in the same file. Plan merge order and let builds queue while implementation proceeds. For every wait, record the exact conflicting edit, missing result or capacity limit and what clears it. See [coordination](references/workflow.md#phase-2-coordinate) for older versions and ordered queues.
- **Group notices by cause** (close holds, refusals, verification waits) and act once per group.
- **Close delivered work before expanding scope** ([closure pass](references/workflow.md#wall-clock-is-a-resource)).
- **Merge once ready:** on green with the plan target met. See [CI rules for fix pushes](references/workflow.md#required-merge-review-discipline).
- **Frame first:** check project/request fit and counter-propose with source, cost and benefit. DESIGN.md, voice guides, specs, plans and rules are written standards.
- **Shared surfaces** (skills, agents, hooks, config, templates): check every reader before editing.
- **[Fewest tests](../cas-writing-tests/SKILL.md#fewest-tests)** asserting behaviour or stable IDs; bloat is a finding.
- **Wait on events.** Background long waits; the daemon watchdog is the backstop. No short timers. Wait on a process with `cas wait --pid <pid>` or on a log line with `cas wait --log <path> --until <regex>`. Wait on CI with one `ci_completed` reminder (`coordination action=remind remind_event=ci_completed cross_session=true remind_message="CI done" remind_filter='{"sha":"<40-hex sha>"}'`), never a `gh run list/view/watch` loop.
- **Pane:** Answer first in ~150 words. Speak when there is a decision or result. Follow the [reply guide](references/operator-reply.md) for visual forms and timing evidence.

### Drive to the exit

Each turn, own the next action on the highest true rung:

1. Children merged into the epic branch.
2. Epic assembled.
3. Integration gated: checks and [batch QA round](references/epic-flow-walk.md) receipted.
4. PR queued in the protected merge path.
5. On main.
6. Released and deployed, [post-release check](references/reporting-and-routing.md#post-release-check) clean. You write the release notes; release prep only merges, writes the changelog and regenerates the codemap.

## Phase references

| Phase or trigger | Read before acting |
| --- | --- |
| Create or assign a task | [Brief fields](references/workflow.md#brief-fields-no-spawn-without-them) and [risk declarations](references/reference.md#task-risk-declarations) |
| Human-facing output | [DESIGN.md first](../design-spec/references/design-md-first.md); briefs and reports per [supervisor-brief](../cas-html-reports/references/supervisor-brief.md) |
| Update your project's Hitchhiker's Guide (HHG) entry, setup, infra or vault | [hitchhiker-guide](../hitchhiker-guide/SKILL.md) |
| Narrated demo | [cas-walkthrough-video](../cas-walkthrough-video/SKILL.md) |
| Plan or coordinate | [workflow](references/workflow.md) and [planning](references/planning.md) |
| Merge, QA or assemble | [merge review](references/workflow.md#required-merge-review-discipline), [Batch QA](references/workflow.md#batch-qa) and [epic driving](references/epic-driving.md) |
| Peer child, grant or shared epic | [peers](references/reference.md#peer-supervisors-on-the-same-repo) |
| Release, publish, flip a flag or report deployed behavior | [reporting and routing](references/reporting-and-routing.md) |
| A recurring lesson | [ladder and tags](references/workflow.md#lessons-must-remove-causes) |
| Schedule follow-up | [reminders](references/reminders.md) |
| Bug filing | [issue registry](references/filing-cas-bugs.md): Cassy defects go to `issues.components.cassy`, others to `issues.repo`, `issues.components.violet` or `issues.components.cloud` |
