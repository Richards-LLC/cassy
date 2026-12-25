# Red triage

Give every red a verdict before anyone repairs, reruns or calls it flaky. Each rule below is a check you run, then the verdict it decides. Set these once:

```bash
R=<owner>/<repo>; MAIN=<default branch>; CI=<main CI workflow file>
```

## 1. Classify the red by its failing step

```bash
cas ci audit --repo "$R" --json > audit.json
jq '.findings.job_reds | {default_branch, other_branches, infra_clusters, other_branch_compile_reds}' audit.json
jq -c '.findings.job_reds.jobs[] | {run_id, job_id, branch, job, step, verdict, gate, compile}' audit.json
```

`.findings.job_reds.jobs` holds every failed, cancelled or timed-out job in the window, on every branch, judged by this table:

| Evidence | Verdict |
|---|---|
| Failing step is `Set up job`, `Initialize containers` (service-image pull), checkout, cache or toolchain setup | infra |
| No failing step and no runner, or an annotation says `lost communication`, `shutdown signal` or `awaiting a runner` | infra |
| Job `cancelled` by a newer push or by hand | cancelled, not a result |
| Failing step builds, lints or runs tests, or the job ran out of time in one | code |
| A gate job (`needs:` fan-in) fails only because a needed job failed | the needed job's verdict (`gate: true`) |

- Infra: rerun only that job, once (`gh run rerun --job <job-id>`, the `job_id` above), and send nobody into a repair round, because the code was never tested. Never use `--failed` on the whole run, and rerun nothing while the same run also holds a code red, because the rerun would retry that code red too. For each entry in `infra_clusters` (one cause across several runs within an hour), write one outage note naming its `cause` and `run_ids` instead of one per change.
- Code: never rerun to get green; the rerun hides a real defect or a flake that needs a baseline (section 3).
- `other_branch_compile_reds` counts jobs off the default branch that failed to compile or lint: agents using CI as their first compiler.
- The step match is by name, so open the job before acting on an unusual `step`. A run missing from the list finished after the audit's last read, which is reused for an hour; another `--days` value reads again.

Done when every red in the window has one verdict and a run ID.

## 2. Judge required checks, not the run label

A run's `cancelled` or `failure` conclusion also comes from an optional job, so the label alone decides nothing.

```bash
gh api "repos/$R/rules/branches/$MAIN" --jq '.[] | select(.type=="required_status_checks") | .parameters.required_status_checks[].context'
gh api "repos/$R/branches/$MAIN/protection/required_status_checks" --jq '.checks[].context'   # classic protection
gh api "repos/$R/commits/<sha>/check-runs" --paginate --jq '.check_runs[] | [.name, .status, .conclusion] | @tsv'
```

The required set is the union of both lists. The classic endpoint answers 404 when the branch has no classic protection and 403 without admin access; treat a 403 as unknown required checks, not none. Done when each required context has its own conclusion on the SHA, and the aggregate gate job ran (not `skipped`) and succeeded. A green gate over skipped needed jobs is a vacuous pass: compare with `.findings.vacuous_gates` from `cas ci audit --json`.

## 3. Call a test flaky only against a baseline

```bash
gh run list -R "$R" --commit <sha> --json databaseId,workflowName,conclusion   # same SHA both green and red?
gh run list -R "$R" --workflow "$CI" --branch "$MAIN" --status success --limit 10 --json databaseId
gh run view <run-id> -R "$R" --log | grep -F '<test name>'                    # the test's time or metric per run
```

- Flaky: the same test went both green and red on the same SHA or tree, or its failing value sits inside the spread of the last ten green default-branch runs.
- Regression: the failing value is outside that spread (a timing or memory budget test included). Find the first red default-branch commit and fix it as code.

Done when the verdict cites the same-SHA runs or the ten baseline run IDs. Measuring a flake rate in depth belongs to cas-test-audit.

## 4. Prove a landing at its exact SHA

A change has landed only when its exact commit's required checks are green and that commit is contained in the default branch.

```bash
git merge-base --is-ancestor <sha> "origin/$MAIN" && echo contained
jq '.findings.landings | {unreadable, green, unknown}' audit.json
jq -c '.findings.landings.flagged[] | {pr, commit, landed_at, checks}' audit.json
gh api "repos/$R/commits/<sha>/check-runs?filter=all" --paginate --jq '.check_runs[] | [.name, .conclusion, .started_at, .completed_at] | @tsv'
```

`landings` judges every change that reached the default branch in the window: a pull request by its head at its merge time, a direct push by the merge's second parent or the pushed commit itself, whichever was green, when the push's first run was created, a few seconds after the push. Each entry in `checks` names the `sha` it was judged on. `flagged` lists each required check that was not green at that moment:

- `pending`: no conclusion yet. `conclusion` is how that result ended, not what a later rerun said, so `success` here still means the change landed before its proof.
- `red`: it had finished without success.
- `missing`: it never reported on that commit.

`unknown` lists landings nobody could judge, each with its `reason`, and a non-null `unreadable` means none could be. Never count either as proven. The audit applies today's required checks to the whole window, so discount landings from before a check became required. Done when each landing in the window is proven, flagged with its PR or merge commit and check name, or reported unknown.

## 5. Hold on a deterministic red

A default-branch red is deterministic when the same test fails on two consecutive default-branch runs at different SHAs.

```bash
gh run list -R "$R" --workflow "$CI" --branch "$MAIN" --limit 5 --json databaseId,headSha,conclusion
gh run view <run-id> -R "$R" --log-failed | grep -E 'panicked at|FAIL|✕|Error:' | head
git diff --name-only "origin/$MAIN...<delivery-sha>"
```

- Hold merges while it is red, because every lane that merges the default branch inherits the red.
- Admit only deliveries whose diff touches the failing test's file or the source file it exercises (the panic or assertion location, not the first error line of the log).
- If your merge gate automates the hold, check that its message names the failing test and its file; a hold that names a workflow or shell line refuses the very fix it is waiting for.

Done when the hold names the failing test, and the admitted fix is the delivery that touches it.
