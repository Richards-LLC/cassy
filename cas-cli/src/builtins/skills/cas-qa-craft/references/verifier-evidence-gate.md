# Verifier evidence gate

Each line below has one verdict class: it rejects, or it is advice.

## Epic evidence prerequisites

For an epic with child demos, use `verification_type=epic` for every verdict.
Before reading the delivery evidence, require the release `batch_receipt` ledger at
`<artifacts_root>/<project-key>/<epic-id>/LEDGER.md` for the reviewed tip; reject missing evidence with
`QA evidence required: epic has child demo_statement but no batch_receipt LEDGER.md`.
Require coverage of every child demo; reject a missing, running, other-tip or
incomplete receipt and list omitted demos as owed work. Begin every rejection at
this prerequisite with `QA evidence required:`, so Cassy ends the review attempt
instead of reading it as a completed review. Judge the delivery evidence as this one
combined matrix, not per child; reject a cross-child contradiction in the captures. Never rerun
QA or substitute the children's ledgers for the batch round.

## Measurable claims: same-command baseline and treatment

When an acceptance criterion states a measurable claim (performance, size,
count, rate), with or without a demo:

1. Restate it as a check that could fail: metric, command, threshold.
2. Look for a baseline run on the delivery base and a treatment run on the
   delivery, from the same command with the same inputs, in task notes or
   under `~/.cas/artifacts/<project-key>/<task-id>/`. Different commands, a
   missing baseline or a remembered one make the delta unattributable.
3. Record one line per claim in the verification summary:
   - `VERIFIED`: the pair shows the claimed delta.
   - `MISSED`: the pair shows the claim was not met. This rejects as a NOT VERIFIED criterion.
   - `NOT VERIFIED`: no usable pair; name what is missing. This is advice. When the task names
     the release owner of the measurement, record it as deferred to that owner; make no supervisor call.

## Wiring

- A new function, route, handler, command, tool, migration or config field that a
  criterion needs has a call site or registration outside its definition. An
  unwired one leaves that criterion NOT VERIFIED, which rejects.
- A changed signature, field, export or public API: search its callers
  (`rg '<name>'`). A caller left broken rejects as a correctness defect.
- A schema change without its migration rejects as a correctness defect.

## Execution note

`characterization-first` without added or changed tests that pin current
behavior is advice naming the posture. `test-first` needs no failing-first run.

## Epic verification

1. Every child from `task action=dep_list id=<epic-id>` is `closed`, with no open blockers. An open child or blocker rejects.
2. Check each of the epic's own acceptance criteria against the assembled epic. Follow-ups cannot defer them.

## Verdict recording

Categories describe the defect, not whether it blocks: a named failure class, or `correctness`, `stub`,
`placeholder`, `temporal_shortcut`, `incomplete_close_reason`, `missing_validation`,
`missing_edge_case`, `error_handling`, `security`, `resource_leak`. Every finding
that rejects carries `impact=correctness|safety`, a concrete `triage.repro`,
`triage.reach` `main` or `secondary` and `triage.likelihood` `common_path`; any
other finding never rejects.
