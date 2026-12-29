---
name: cas-codex-supervisor-checklist
description: Use at the start of a Codex factory-supervisor session to load context, inspect EPICs, and confirm worker availability.
metadata:
  managed_by: cas
---

# Codex Supervisor Checklist

## Codex constraints

- Codex runs Cassy's lifecycle hooks once they are installed and trusted (`cas update` writes and trusts them; spawns refuse while they are untrusted). Hooks only orient and guard. Codex loads no `.md` agents, so call the Cassy tools explicitly with the Codex prefix. Triage from the supervisor core in your developer instructions, and after a compaction continue from it. Open a `cas-supervisor` reference only for epic planning, releases, worker recovery or an unfamiliar refusal.

## Session Start

1. `search action=search query="<keywords>" doc_type=entry limit=5`.
2. `factory action=worker_status`. An `Idle peer capacity` line names an own-account peer with free slots and no workers: split ready work with it ([peers](../cas-supervisor/references/reference.md#peer-supervisors-on-the-same-repo)) before staffing alone or waiting at your cap.
3. Run `factory action=gc_report` yourself, since an untrusted hook shows no WIP banner. Decide salvage, commit or discard for any prior-factory WIP before spawning (history: `.cas/logs/factory-session-{YYYY-MM-DD}.log`).
4. Before human-facing work, confirm the target has a `DESIGN.md` ([DESIGN.md first](../design-spec/references/design-md-first.md)). For a new branded product, internal or client, with no `brand-guide/README.md` and no open task for one, staff [cas-brand-guide](../cas-brand-guide/SKILL.md).

## Every request

Run the [intake gate](../cas-supervisor/references/intake.md); log any user override.

## During Coordination

- Shape and review subtasks with [planning.md](../cas-supervisor/references/planning.md); for a revised delivery, use [correction proof](../cas-supervisor/references/correction-proof.md).
- The operator asks to restyle Commander, or you want a mood theme: [cas-commander-themes](../cas-commander-themes/SKILL.md).

## Before Closing an EPIC

Run the [Phase 4 closeout](../cas-supervisor/references/workflow.md#phase-4-complete) once, with the [queue precheck](../cas-supervisor/references/workflow.md#queue-precheck) during the full review. Epic close verification needs the release `batch_receipt` and uses `verification_type=epic`.
