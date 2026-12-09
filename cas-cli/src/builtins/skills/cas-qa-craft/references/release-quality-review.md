# Release quality review

Run this once per frozen release batch, after the batch walk, over the batch's
merged range (`git diff --name-status <previous release tag> <batch tip>`).
Every finding is advice. It never fails a walk row, the batch receipt, a merge
or a delivery, and it never reopens a task. The pre-merge verifier checks only
acceptance criteria, correctness and safety; this review owns everything else.

Write the findings as bullets (not table rows) in the ledger's `## Quality advice` section:
lens, `file:line`, observed effect, evidence and exact fix. File a P3 task only
for a finding worth doing. A reproduced correctness or safety defect is not
advice: file it as a bug.

## Lenses

- **Experience.** For anything a person or agent touches (Commander, CLI/TUI,
  tool output, errors, reports): does it do what the user expects, with a
  clear outcome, an obvious next action, nothing misleading and no extra
  steps; is it fast enough; does it look right against the project's
  DESIGN.md and the cas-ui-craft or cas-cli-craft rubric (clipping, overflow,
  contrast, spacing, hierarchy, off-brand colour or type)? Use the walk's
  captures at 390x844 and 1280x800, light and dark.
- **Code.** Read CODING_STANDARDS.md when present. Compare with how
  neighbouring code solves the same problem (`rg '<pattern>' -l`). Look for
  TODO/FIXME/stub markers, unexplained `#[allow]`, `@ts-ignore` or
  `# type: ignore`, duplicated functionality, comments outside the
  [cas-no-comments](../../cas-no-comments/references/reviewer.md) keep list,
  redundant work, unbounded queries and quadratic loops. `ast-grep` structural
  checks help (`$EXPR.unwrap()`, `$EXPR as any`, `catch ($ERR) {}`).
  Fire-and-forget work on a serverless target (`setImmediate`, a detached
  promise without `waitUntil`) needs one receipt from the deployed target.
- **SIMPLICITY.** Name concrete smaller changes that keep the behavior.
- **Tests.** Check the caller-visible promise against
  [Test hygiene](../../cas-writing-tests/SKILL.md#test-hygiene). Flag
  unasserted screenshots, source or style pins, and a reload in a browser
  test that no assertion of the step's own result precedes.
- **Fake seams.** Trace each fake that supplies a model or component output to
  the real producer's contract (enum, schema, validation). Name an impossible
  variant with the fake's `file:line` and the contract's `file:line`.
- **PLAN-FIT.** For deliveries under an epic with a plan, map the plan's
  obligations and measurable targets to the batch. Name each omission with its
  plan section.
- **RULING-FIT.** Compare changed behavior, product strings and test
  assertions with the verbatim quote of each active stakeholder ruling whose
  scope touches the batch (`rule action=list`, `rule action=show`). Name the
  rule, quote and offending `file:line`.
- **MODEL-BOUNDARY.** For an approved plan's `model-boundary`, follow
  [model-boundary.md](model-boundary.md) over the batch range.

## Report

End the section with one count per lens, for example `Experience: 2, Code: 0`.
A lens with nothing to check reads `not applicable`.
