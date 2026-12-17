---
name: cas-ci-audit
description: Use when CI is slow, flaky, red for the wrong reasons or green when it should not be, or before redesigning a GitHub Actions pipeline; runs the read-only `cas ci audit` plus gh checks, triages reds and turns accepted fixes into tasks.
metadata:
  managed_by: cas
---

# Audit a project's CI

## When to run it

- CI feels slow, a red main push turned out to be a stale test, or a job
  passed while doing nothing.
- Before you add, split or remove a CI job, a runner or a merge path.
- A red needs a verdict before anyone repairs it, reruns it or calls it
  flaky: go straight to [red triage](references/red-triage.md).
- After a CI change has run for a few days, to confirm the number moved.

## Procedure

Every check is read-only. Change nothing until step 1's numbers are recorded,
because a fix chosen without a baseline cannot show it worked.

1. **Measure volume and queueing**
   ([pipeline audit §1](references/pipeline-audit.md#1-measure-volume-and-queueing)):
   queue vs run time per job, peak jobs vs the plan's concurrency limit, runs
   per landed change.
2. **Triage every red** ([red triage](references/red-triage.md)): infra or
   code by failing step, required checks judged one by one, flaky only against
   a baseline.
3. **Check landings**: exact-SHA proof and deterministic-red holds
   ([red triage §4–5](references/red-triage.md#4-prove-a-landing-at-its-exact-sha)).
4. **Check capacity, waste and the agent feedback loop**
   ([pipeline audit §2–4](references/pipeline-audit.md#2-self-hosted-capacity)).
5. **Confirm each finding before acting.** Open one named run or job from
   `--json` and check the log. The detectors are heuristics: a fan-in job is
   the job that starts after every other job finished; a "stale test" red is
   one whose fix commit touched only test files or assertions.
6. **Report and file**
   ([pipeline audit §5](references/pipeline-audit.md#5-report-and-follow-up)):
   numbers first, one task per fix you accept, citing the audit numbers and
   one run ID as the baseline, and rerun the audit after the change lands.

Done when each accepted fix is a task with a measured baseline.
