# Independent QA and polish pass

## Batch default

The supervisor walks one combined matrix per release; an explicit
review task the supervisor assigns follows the procedure below.

## 1. Build the exact tip

For a correction or rebase, first use the supervisor's
[correction proof](../../cas-supervisor/references/correction-proof.md) to
identify affected checks and any supported verdict carry. Preserve original
execution identities; a carried verdict must be recorded for this tip.

Check out the reviewed tip in your own worktree with
`git switch --detach <bound_head>`. Use an existing build with verified identity
or build once with the project's real build, then serve it through `cas-servers`.
<!-- cas-src:begin -->
For hub-web without a matching build, run `npm run build`, then serve
`hub-web/dist`. A build or serve failure is a **Blocking** finding. Record the
<!-- cas-src:else -->
A build or serve failure is a **Blocking** finding. Record the
<!-- cas-src:end -->
command, the URL, and `npx playwright --version` in the ledger header. Where
the build guard refuses you a compile, run the immutable candidate for
`<bound_head>` named as [evidence-ledger](evidence-ledger.md#binary-sources)
requires. A missing binary is not the delivery's defect: ask the supervisor for
one and mark its cells `NOT EXERCISED: <reason>`.

## 2. Review the worker's affected-journey evidence

Derive the selection at the exact reviewed tip:

```bash
scripts/journeys-for-diff.py <base> <bound_head>   # JSON: id, title, suite, reason
```

Consume the implementer's passing receipt when its full base/head SHAs match
this selection, every selected ID has a positive pass count and no failures or
skips, and the native suite exit and runner errors are zero/empty. Check the
native report and recorded Playwright version against the reviewed build's
lockfile and execution environment. Cite the original receipt/log paths in the
round bundle and ledger; preserve their producer and timestamps. Reuse matching
unit/typecheck receipts as well. Read the tests the delivery adds against
[Fewest tests](../../cas-writing-tests/SKILL.md#fewest-tests): bloat, restated
implementation, breaches of [Test hygiene](../../cas-writing-tests/SKILL.md#test-hygiene)
(timing guesses included) and retry-wrapped flakes are Normal findings, and a test
that steps around its asserted invariant is at least Normal.

Where the project has a journey registry, the QA task's journey table is the
park-time impact for the reviewed head: every live journey in it needs its own
ledger row ([journey rows](journeys.md#journey-rows)), and each escape the task
lists is a claim to check against the diff. A reason that does not hold is a
Normal finding.

Add any journey whose Goal the demo statement names, walk each from its real
entry point to the user's goal, and score it per
[journeys.md](journeys.md#score-the-experience). When a journey has no suite,
drive it by hand with `npx playwright cli` and keep a trace.

## 3. Polish

This captures desktop 1280 and phone 390, each in light and dark. Score the
`cas-ui-craft` critique rubric for what the delivery changed, not the whole
page, with one evidence sentence per score, and mark each item pass or fail over
the changed parts: token consistency with the DESIGN.md the close's `design:`
line names, spacing and alignment, typography, copy and microcopy, empty/
loading/error/disabled states, focus rings, contrast, truncation and overflow,
motion.

## 4. Ledger and evidence bundle

Write `<ledger-dir>/LEDGER.md` beside `bundle.json` with these sections:

- **Header:** pass id, reviewer, implementer, branch, tip, build command,
  URL, and Playwright version.
- **Journeys:**
  `| ID | Run | Dead end | Copy | Steps | Context | Waits | Severity | Findings / tasks |`
- **Correctness:**
  `| # | Path | Viewport · scheme | Expected | Actual | Severity | Evidence |`
- **Polish:** the rubric table, the checklist, and the
  `visual-qa.mjs --strict` verdict line (plus the base run's, when scoped).
