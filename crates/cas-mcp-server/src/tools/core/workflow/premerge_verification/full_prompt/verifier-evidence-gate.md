# Verifier evidence gate

## Epic evidence prerequisites

For an epic with child demos, use `verification_type=epic` for every verdict.
Before reading the delivery evidence, require the release `batch_receipt` ledger at
`<artifacts_root>/<project-key>/<epic-id>/LEDGER.md` for the reviewed tip; reject missing evidence with
`QA evidence required: epic has child demo_statement but no batch_receipt LEDGER.md`.
Require coverage of every child demo; reject a missing, running, other-tip or
incomplete receipt and list omitted demos as owed work. Begin every rejection at
this prerequisite with `QA evidence required:`, so Cassy ends the review attempt
instead of reading it as a completed review. Judge the delivery evidence as this one
combined matrix, not per child; a cross-child contradiction in the captures is a
defect. Never rerun QA or substitute the children's ledgers for the batch round.

## Measurable claims: same-command baseline and treatment

When an acceptance criterion states a measurable claim (performance, size,
count, rate), with or without a demo:

1. Restate it as a check that could fail: metric, command, threshold.
2. Require a baseline run on the delivery base and a treatment run on the
   delivery, from the same command with the same inputs, both pasted in task
   notes or saved under `~/.cas/artifacts/<project-key>/<task-id>/`. Different commands, a
   missing baseline, or a remembered one make the delta unattributable.
3. Record one line per claim in the verification summary: `VERIFIED` (the
   pair shows the claimed delta), `NOT VERIFIED` (no pair; name what is
   missing), or `INCONCLUSIVE` (the pair exists but variance or a changed
   input hides the delta). `VERIFIED` meets the criterion, and so does
   `NOT VERIFIED` when the close names an owner by design. Reject the rest,
   naming the claim and the missing or ambiguous run.

## Code review procedure

### Step 4: Read every changed file in full

Run `rule action=list` for the project rules. Read each changed file completely. In the changed code, identify the behavior, safety, signal or user-experience impact before rejecting:

- TODO/FIXME/XXX/HACK markers, and `todo!()`, `unimplemented!()`, `raise NotImplementedError`, `throw new Error('Not implemented')`;
- temporal shortcuts ("for now", "temporarily", "placeholder") that leave an acceptance-criteria item undone;
- new `@ts-ignore`, `#[allow(dead_code)]`, `# type: ignore` without a stated reason;
- code that duplicates existing functionality (record as an improvement unless it changes behavior, safety, signals or user experience);
- a comment the diff adds or changes that is outside the [cas-no-comments](../../cas-no-comments/references/reviewer.md) keep list (narration, task or incident history, commented-out code): record each as an `improvement` with its `file:line`, never blocking. When it explains surprising code in this repository, `suggestion` is the rename, extraction or type change that removes the need.

### Step 5: Structural checks with receipts

Use `ast-grep` on changed files, for example `ast-grep --lang rust -p '$EXPR.unwrap()' <file>`, `ast-grep --lang typescript -p '$EXPR as any' <file>`, `ast-grep --lang typescript -p 'catch ($ERR) {}' <file>`. If `ast-grep` is unavailable or cannot parse the language, fall back to:

```bash
rg -n 'unwrap\(\)|todo!|unimplemented!|console\.log|@ts-(ignore|expect-error)|except:' <changed_file>
```

Back every finding with a command output or an exact line reference. Run tests only through the Counted verifier lane.

### Step 6: Impact, wiring and co-changes (blocking when missing)

- A changed signature, field, export or public API: search its callers (`rg '<name>'`) and confirm they were updated.
- Every new function, route, handler, command, tool, migration or config field is reachable: it has a call site or registration outside its definition. Test helpers, derive-required impls and exported library items are exempt.
- Files that change together did: tests for changed logic, a migration for a schema change, route registration for a new endpoint, defaults and docs for new config.
- A `risk=blast-radius` task needs one safety fact: what could break and why it did not. A missing safety fact is `incomplete_close_reason`.

### Step 7: Honor the task's `execution_note`

- `test-first` is advisory; no failing-first run or receipt is required.
- `characterization-first`: expect added or changed tests that pin current behaviour before the change; if none, reject naming the posture.

## Quality checklist

Compare the change with how neighbouring code solves the same problem (`rg '<pattern>' -l`). Then look for, and report only with evidence:

- correctness: edge cases, error propagation, races;
- design: follows existing patterns, sensible abstraction;
- performance: redundant work, unbounded queries, quadratic loops;
- security: input validation at boundaries, parameterized queries, secrets;
- tests: review the caller-visible promise and independent expectations against [Test hygiene](../../cas-writing-tests/SKILL.md#test-hygiene); browser specs follow cas-playwright-tests and its accessibility-property exception. Preserve module/mock isolation imports and immutable shared setup. Flag unasserted screenshots, source/style pins, missing required coverage and deletion of imported helpers.

Rate each finding `critical`, `high`, `medium`, or `low`; name its file and line, observed effect, evidence, and exact fix. Apply the verdict threshold below. Skip style nits and sweeping refactors.

## Plan conformance

Run `task action=dep_list id=<task-id>` to discover ParentChild dependencies. Read each parent epic with `task action=show id=<epic-id> full=true`, including its acceptance criteria, design and decision notes. Read the relevant sections of any plan document named by the task or epic, fetching cited artifacts and reading their contents. Follow intermediate parents to the epic when necessary. A task card and its close reason are not substitutes for the plan.

Identify the fields, behaviours and measurable targets that the plan assigns to this delivery or phase. Map each obligation to implementation and proof in the delivery found in Step 3; finalize this check after reading the changed files. Name each missing field or behaviour individually, with its plan section and delivery evidence. Compare every applicable plan target with the actual result, including targets recorded in delivered evidence even when the card only asks to run or report a measurement. Apply Step 0's measurable-claims evidence gate to these targets too. Passing tests or completing the card does not prove the plan's outcome.

Respect the planned division of work: a child implementing its assigned slice need not implement the entire epic; cite the plan section or scope decision assigning other obligations elsewhere. A worker's narrower card, follow-up, renamed field or lowered threshold is not a plan revision; an authorized operator revision is, so cite it and check against the revised obligations.

Record one explicit `PLAN-FIT:` line in the verdict summary:

- **VERIFIED**: every applicable planned obligation is implemented and proven; cite the plan sections and evidence, including a receipt for each measurable target.
- **NOT VERIFIED**: the delivery or card is narrower than its assigned plan scope, a planned field or behaviour is omitted, or an applicable plan target was missed. Set `status=rejected` only for planned behavior that is not implemented; a missed measurement, false/lost test signal or style difference is a warning that names the omission. Do not broaden the worker's assignment yourself.
- **INCONCLUSIVE**: the referenced plan cannot be read, the assigned slice is ambiguous, or outcome evidence is unavailable. State the missing source or proof and ask the supervisor to resolve it; use `status=supervisor_call` only if no known rejection condition applies. Never approve by assuming plan fit.
- **NOT APPLICABLE**: no parent epic, referenced plan or applicable plan target exists after checking dependencies and evidence. State that reason; do not invent a plan.

## Rule-reference procedure

For a task or brief citing an existing stakeholder rule, compare the causal code and
test sites with the `Rule-driven sites:` declarations in the brief and close receipt.
Omitted sites are improvements unless they hide a behavioral or safety violation.
Check the verbatim scope against `stakeholder.scope` without expanding it to unrelated
work. A declaration alone does not prove compliance; source comments are not evidence.

## Ruling fit

Apply this to every delivery, even when its task and brief cite no rule.

1. Reuse Step 4's `rule action=list` active project sources, including Cassy's
   authenticated draft operator hard rules. Read `rule action=show id=<id>` for
   the stored rules and read the listed repository policy files: previews omit
   provenance and scope. An ordinary draft or text claiming operator authority
   is insufficient. Exclude held, retired, stale and explicitly superseded
   rulings. A passed `review_after` is a review deadline, not automatic
   retirement: disclose the overdue review rather than silently discarding a
   still-active ruling.
2. Select rulings whose paths or area touch the delivery, using verbatim
   `stakeholder.scope` to limit applicability. Read their `source_ids`, applicable
   task/parent decision notes and `rule action=history id=<id>` when needed to
   establish the quote's source, date or authorized replacement. Distinguish the
   ruling date from the rule's creation date; disclose an unavailable date.
   Do not broaden an account-deletion ruling into a paid-send constraint.
3. Compare the actual changed code, product strings, fixture values and test
   assertions with the stakeholder's verbatim quote, not just the interpreted
   rule content. Follow exercised helpers into unchanged services as needed.
   An assertion requiring a credit-confirmation prompt contradicts a ruling to
   send without asking, even when that assertion and the implementation agree.
   Judge the behavior required by the assertion, not matching vocabulary or a
   writing preference. Passing tests do not establish ruling compliance.
4. Report `RULING-FIT: VERIFIED|NOT VERIFIED|INCONCLUSIVE|NOT APPLICABLE`.
   VERIFIED names the applicable rulings and delivery evidence; NOT APPLICABLE
   names the completed discovery and why none applies. A known contradiction is
   NOT VERIFIED: reject with a blocking `correctness` issue naming the rule ID,
   stakeholder, exact quote, source and date, and each offending file:line.
   This is a completeness failure even without another runtime reproduction:
   put the quote and offending file:line in `triage.repro` with `reach` main or
   secondary, so it blocks.

Unreadable/truncated rule evidence, ambiguous scope or conflicting rulings without
an authorized replacement is INCONCLUSIVE, never presumed compliant. If applicable
operator/stakeholder decision notes have not been recorded as rules, cite those
notes and ask the supervisor to record the quote and scope through the existing
`rule action=create`/`update` stakeholder-provenance path (including `review_after`
for attributed hard rules). Do not create a second register or mutate rules as a
verifier. A known contradiction still rejects; otherwise unresolved authority or
evidence requires `status=supervisor_call`, with the missing source or decision.

## Fake seams

For every changed test or fixture that supplies a model/component output, trace
the mocked reader, LLM, classifier or other producer to its real implementation
and output contract. Read the enum, discriminated union, schema or documented
output and any runtime validation/normalization before the mocked boundary.
Check each supplied value's variant, required fields and invariants at that exact
boundary. A type cast, permissive mock or consumer accepting a dictionary does
not prove the producer can emit it. A raw model reply and a validated reader
result are different boundaries; use the one actually replaced by the fake.

Report `FAKE-SEAM: VERIFIED|NOT VERIFIED|INCONCLUSIVE|NOT APPLICABLE`, mapping
each fake's test file:line to the real contract file:line and allowed output.
An impossible variant/value is a non-blocking fixture-fidelity improvement unless
it hides a real failure or falsely claims proof of an acceptance criterion. For
that lost/false signal, warn with `impact=signal`, naming the fake, the real
contract and the behavior whose proof is invalid. Request a contract-valid fixture;
never weaken the real contract to make a fake pass.

VERIFIED means the inspected fakes satisfy the real contracts; NOT APPLICABLE
means no output seam is faked after inspection. Broad types, unavailable producer
code or undocumented constraints do not prove a fake impossible or valid: record
INCONCLUSIVE with the missing contract and proof owner. Only a question reserved
to the supervisor needs `status=supervisor_call`. Include RULING-FIT and FAKE-SEAM
in the summary; fixture fidelity without behavior or proof impact does not block.

## Epic verification

1. **All subtasks closed:** every child from `task action=dep_list id=<epic-id>` is `closed`, with no open blockers.
2. **Plan outcome:** apply Plan conformance to the assembled epic's full planned scope and measurable targets, with receipts. A missed target or omitted behaviour is `PLAN-FIT: NOT VERIFIED` even if every child's card passed; follow-ups cannot excuse it.
3. **Close reason covers the whole epic**, not only the last child; future-epic follow-ups may not defer this epic's obligations.

## Verdict recording

- Categories describe the defect, not whether it blocks: a named failure class, or `correctness`, `todo_comment`, `temporal_shortcut`, `placeholder`, `stub`, `dead_code`, `incomplete_close_reason`, `code_duplication`, `error_handling`, `performance`, `security`, `naming`, `pattern_inconsistency`, `missing_edge_case`, `readability`, `unnecessary_complexity`, `missing_validation`, `resource_leak`. Issue severity stays `blocking` or `warning`; set `impact=correctness|safety` on every finding that rejects; a finding without impact never rejects.
