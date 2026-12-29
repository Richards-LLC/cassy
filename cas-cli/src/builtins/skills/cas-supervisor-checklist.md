---
name: cas-supervisor-checklist
description: Use at the start of a factory-supervisor session to load context, inspect EPICs, and confirm worker availability.
metadata:
  managed_by: cas
---

# Supervisor Checklist

## Session Start

1. `search action=search query="<keywords>" doc_type=entry limit=5`.
2. `factory action=worker_status`. An `Idle peer capacity` line names an own-account peer with free slots and no workers: split ready work with it ([peers](../cas-supervisor/references/reference.md#peer-supervisors-on-the-same-repo)) before staffing alone or waiting at your cap.
3. Before human-facing work, confirm the target has a `DESIGN.md` ([DESIGN.md first](../design-spec/references/design-md-first.md)). For a new branded product, internal or client, with no `brand-guide/README.md` and no open task for one, staff [cas-brand-guide](../cas-brand-guide/SKILL.md).

## Every request

Run the [intake gate](../cas-supervisor/references/intake.md); log any user override.

## During Coordination

- Shape and review subtasks with [planning.md](../cas-supervisor/references/planning.md); for a revised delivery, use [correction proof](../cas-supervisor/references/correction-proof.md).
- The operator asks to restyle Commander, or you want a mood theme: [cas-commander-themes](../cas-commander-themes/SKILL.md).

## Before Closing an EPIC

Run the [Phase 4 closeout](../cas-supervisor/references/workflow.md#phase-4-complete) once. Epic close verification needs the release `batch_receipt` and uses `verification_type=epic`.
