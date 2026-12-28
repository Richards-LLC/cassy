---
metadata:
  managed_by: cas
---

# Close Gate — Delivery

## Commit and push

Commit scoped work. Push at park, at checkpoint or stand-down, and once per
review round; never otherwise (`delivery_mode=local_merge` never pushes).

## Pre-park pass

Run these on your delivery diff only, never the whole repository. The principles are paraphrased from pstack (Lauren Tan, MIT).

- **Subtract before you add:** remove any branch no caller reaches and any struct that duplicates an existing one; a smaller diff that fully works wins.
- **Same-surface proof:** a bug fix exercises the incident's real entry point; a failing-first run is optional.

## Clean-tree receipt

A rejected write may still have changed disk; escalate unexplained writes
instead of closing over them.

For `depth=light`, deliver the minimal working outcome with honest evidence.
Otherwise map every criterion to executed proof or a named proof owner using
`verify-before-claim`, and trace affected consumers and registrations. A named
proof owner cannot name CI for a criterion you never compiled or tested; mark
any criterion you did not compile or test `UNPROVEN` in the park note.

## Report deliverables

A report under `docs/` parks through the G-51 report-quality gate, which lists each
gap; see [cas-html-reports](../../cas-html-reports/SKILL.md).

## Shared docs

Add a bug case as its own `docs/qa/bug-families/<slug>.yaml`.

## Conditional evidence

- Human-facing output: put the `design:` line from
  [DESIGN.md first](../../design-spec/references/design-md-first.md#5-record-it)
  in the close reason.
- Spike: record the decision and evidence.

## cas-src surface checklist

Record evidence for each changed surface:

| Changed surface | Delivery evidence |
| --- | --- |
| MCP/CLI | Dispatch registration, CLI parity and docs. |
| Hook/gate | `config_gen` and `.codex/hooks.json` projection. |
| Migration | Bootstrap/reconciliation and `doctor_snapshot`. |
| Behavior/state | Affected consumers, including reverse transitions. |
| User-visible change | Release-note impact. |

## Close

When start lists a Ledger or `Adversarial probe` close check, scaffold with
`cas qa ledger init --task <id>` and validate with `cas qa ledger check <path> --task <id>`.
Named tests run once on the final commit, before hand-in, are the proof. Park
runs nothing; missing local receipts and upkeep warn. The landing run is the
first full suite.

<!-- cas-src:begin -->
On the final commit, `python3 scripts/ci-test-impact.py lane --base-sha origin/main`
prints one command for the set: the tests of the modules you changed, the suites
you edited or that are named for them, and the audits. Run it once; it shares one
build. Lane CI runs no Rust tests, so nobody else runs them before the landing run.
<!-- cas-src:end -->

Use `task action=close` with `reason="PASS <sha>: <proof>"` or `ISSUES <sha>`.
Name criterion evidence, known non-blocking defects and safety facts; mark any
criterion you never compiled or tested `UNPROVEN` in the park note instead of
naming CI as its proof owner. Cite the plan section and metric receipt when the
brief links one. A missed plan metric blocks delivery.
