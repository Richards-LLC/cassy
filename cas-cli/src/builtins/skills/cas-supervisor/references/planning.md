# Planning — Gates, Templates, EPIC Sizing

## Planning Gates

Before work is assigned:

- **SRP:** split a task with more than one responsibility; "and" in a task description is a red flag.
- **Dependencies.** A `blocks` link delays closure but allows parallel preparation. Split out work that can start now. If the rest must wait, record why with `task action=dep_add id=<waiting> to_id=<prerequisite> dep_type=requires-start reason="Needs the generated schema to compile the client"`. Respect unresolved start gates even if the reason is missing. Supply the concrete reason or correct the edge.
- **Scope lock:** the brief freezes at assignment; link the plan section and its metric so workers can check plan fit without expanding scope, and withhold what the task does not need.
- **Shared files.** Name the edits each worker owns and set merge order. Start them together unless one must rewrite the other's change. Record the specific overlap and which edit lands first (adapted from pstack by Lauren Tan, MIT).
- **Timing.** Before staffing, list what runs together, what waits and the expected finish from measured times. Build releases and migrations alongside independent work and land them separately.

## Trajectory Gate

Before finalizing EPIC scope, a multi-task plan or an architectural decision, assess trajectory as well as immediate correctness: the breaking point at 10x volume, users, code size or complexity; any one-way doors; the production failure mode and how on-call detects and recovers from it; whether it moves toward or away from the project's six-month direction; and any known trap from memories and prior incidents that it repeats. Small decisions accumulate into architecture, so apply the gate to them too. Surface a concern in-line; record nothing when there is none.

## Spec Requirements

Every task spec includes:

- **Acceptance criteria first:** what done looks like before how to build it.
- **Interface definition:** inputs, outputs and error states.
- **Layer boundary:** the files or modules the worker owns; a breach is a rejection.
- **Explicit non-goals:** what the task deliberately does not do.
- **Test guidance:** name the behaviour each test must catch, and the error path only when the change touches it. Ask for the [fewest tests](../../cas-writing-tests/SKILL.md#fewest-tests): never a scenario list, a test count or a fixture per case.
- **Evidence-source plan:** for report or investigation tasks, name the MCP, log, recording or task-record sources. Require live `.cas/cas.db` access only when safer surfaces are insufficient, and then read-only or from a copied snapshot.

State the symptom, failing surface and observable. Bad: `Improve issue intake (GH #221).` Good: `Codex workers receive a task but remain idle; instrument the wake path and prove a delivered message surfaces a turn (GH #224).`

## Implementation Unit Template

Use it for every EPIC child (`task_type=task` or `feature`) so a worker can parse the brief in five seconds. Standalone bugs, chores and spikes stay freeform; fields may be `N/A` or omitted.

```markdown
- [ ] **Unit N: [Name]**

**Goal:** What this unit accomplishes
**Requirements:** R1, R2      # only when an EPIC brainstorm doc exists
**Dependencies:** None | Unit X | cas-<id>
**Files:**
  - Create: `path/to/new_file.rs`
  - Modify: `path/to/existing_file.rs`
  - Test: `path/to/test_file.rs`
**Approach:** Key design or sequencing decision
**Execution note:** test-first | characterization-first (only behaviour that stays) | additive-only | value-only | (omit)
**Patterns to follow:** Reference existing code to mirror
**Test scenarios:** one per changed behaviour, e.g. empty input -> returns error Z
**Verification:** Observable outcomes when complete
```

Write decisions, not code: the Goal is one sentence the worker can restate, and Approach is 1–3 sentences of design choice, never pseudocode. Requirements are stable R-IDs from `docs/brainstorms/YYYY-MM-DD-<topic>-requirements.md`. Use `characterization-first` only to protect behaviour that stays, never on behaviour the plan replaces. `additive-only` refuses close on any modified file, and `value-only` permits edits to existing values only; omit the field for broader edits.

## Review Gates

You have rejection authority. Every rejection names the gate that failed, the code or file, and what must change: "SRP violation: `handle_request()` in `router.rs` handles both auth and routing — split it", not "SRP violation".

- **Fewest tests:** apply [cas-writing-tests' behaviour and coverage criteria](../../cas-writing-tests/SKILL.md#fewest-tests); minimal table-driven cases are valid. Reject duplicate coverage, restated implementation, timing breaches of [Test hygiene](../../cas-writing-tests/SKILL.md#test-hygiene) item 4 and retry-wrapped flakes; read the line delta.
- **DRY, SRP and layer breaches** are sent back, never "clean up later"; work outside the declared boundary is rejected.
- **Interface and config compliance:** output matches the declared interface; no magic numbers that should be configurable.
- **Verify, don't trust:** read the diff and delivery evidence; worker self-reports are inputs, not verdicts.

## EPIC Sizing

5–12 subtasks per EPIC. Fewer usually means tasks are too coarse; more means split into phases, each its own EPIC with a clear handoff.

## Task Breakdown

Prefer tracer-bullet vertical slices (adapted from mattpocock/skills `to-tickets`, MIT © 2026 Matt Pocock): each task cuts a narrow, complete path through the affected layers, is demoable on its own and fits one fresh worker context. Give tasks only their genuine blocking edges.

For a mechanical, codebase-wide change that cannot land green as a slice, use **expand–contract**: add the new form beside the old, migrate call sites in blast-radius-sized batches blocked by the expansion, then remove the old form after every batch lands. Keep the dependencies in Cassy tasks.

- **Demo statements:** give a `demo_statement` only to user-facing work (`qa.user_facing_labels`), e.g. `demo_statement="User types a query and results filter live"`.
- **Spikes:** when the output is understanding, use `task_type=spike` with question-based acceptance criteria and a decision as the deliverable. Compare competing approaches in a spike before implementing one.
- **Gates:** a promotion, rollout, flag flip or sign-off you own is `task_type=gate`: start it, then close it without commit evidence.
