# Pipeline audit

Measure volume, queueing, capacity and waste before proposing any CI change, because hours of waiting usually come from volume and queueing, not slow tests. Every number below comes from a command; a number with no command stays out of the report. Run from the target repository's checkout root (`cas ci audit`, `git` and `rg` read it) and write outputs to the task's artifacts directory:

```bash
R=<owner>/<repo>; MAIN=<default branch>; CI=<main CI workflow file>
SINCE=<YYYY-MM-DD>           # one or two days: section 1 reads every job of every run
SUITE='<regex matching the full suite job names, for example shard>'
OUT=<task artifacts dir>; git fetch -q origin "$MAIN"
```

Contents: [1. Volume and queueing](#1-measure-volume-and-queueing) · [2. Self-hosted capacity](#2-self-hosted-capacity) · [3. Waste](#3-waste) · [4. Agent feedback loop](#4-agent-feedback-loop) · [5. Report](#5-report-and-follow-up)

## 1. Measure volume and queueing

```bash
cas ci audit --repo "$R" --days 7 --json > "$OUT/ci-audit.json"
jq '.findings.critical_path[] | {workflow, wall_job, wall_job_median_minutes, queue_median_minutes}' "$OUT/ci-audit.json"
gh run list -R "$R" --created ">=$SINCE" --limit 1000 \
  --json databaseId,workflowName,headBranch,event,headSha,conclusion,createdAt > "$OUT/runs.json"
jq length "$OUT/runs.json"
```

`--created` already drops older runs, so a count equal to `--limit` is the only sign of truncation: then query one day at a time (`--created "<YYYY-MM-DD>"`) until each day returns fewer runs than the limit. A count below the limit is the complete window, whatever time its first run started.

Read every job of every run (one paginated API call per run), then compute each number:

```bash
for id in $(jq -r '.[].databaseId' "$OUT/runs.json"); do
  gh api "repos/$R/actions/runs/$id/jobs" --paginate --jq '.jobs[] | select(.started_at and .completed_at)
    | {run: .run_id, sha: .head_sha, branch: .head_branch, name, conclusion, runner: .runner_name,
       hosted: (.labels | index("self-hosted") | not),
       step: ([.steps[]? | select(.conclusion=="failure")][0].name),
       s: (.started_at|fromdate), e: (.completed_at|fromdate),
       q: ((.started_at|fromdate) - (.created_at|fromdate)), r: ((.completed_at|fromdate) - (.started_at|fromdate))}'
done > "$OUT/jobs.jsonl"
J="$OUT/jobs.jsonl"; RUNS="$OUT/runs.json"

# queue vs run seconds per job
jq -s 'map(select(.conclusion != "skipped")) | group_by(.name) | map({name: .[0].name, n: length,
  queue_med_s: (map(.q)|sort|.[length/2|floor]), run_med_s: (map(.r)|sort|.[length/2|floor])})' "$J"
# peak concurrent hosted jobs; compare with the plan's concurrent-job limit
jq -s '[.[] | select(.hosted and .conclusion != "skipped") | {t: .s, d: 1}, {t: .e, d: -1}] | sort_by(.t, .d)
  | reduce .[] as $x ({c: 0, m: 0}; .c += $x.d | .m = ([.m, .c] | max)) | .m' "$J"
gh api orgs/<org> --jq .plan.name     # then GitHub's published concurrent-job limit for that plan
# pushes: distinct branch and SHA; and pushes in the busiest hour
jq '[.[] | select(.event=="push") | .headBranch + " " + .headSha] | unique | length' "$RUNS"
jq '[.[] | select(.event=="push")] | group_by(.headBranch + .headSha) | map(min_by(.createdAt).createdAt[:13])
  | group_by(.) | map(length) | max' "$RUNS"
# median jobs run per pushed SHA
jq -s 'map(select(.conclusion != "skipped")) | group_by(.sha) | map(length) | sort | .[length/2|floor]' "$J"
# full-suite runs: runs where a suite job actually ran
jq -s --arg s "$SUITE" '[.[] | select(.conclusion != "skipped" and (.name | test($s))) | .run] | unique | length' "$J"
# runner-minutes
jq -s 'map(select(.conclusion != "skipped") | .r) | add / 60 | floor' "$J"
# landed changes
git rev-list --first-parent --count --since="${SINCE}T00:00:00Z" "origin/$MAIN"
```

Divide full-suite runs and runner-minutes by landed changes. Done when every number is recorded and the report names `$OUT/runs.json` and `$OUT/jobs.jsonl`.

## 2. Self-hosted capacity

```bash
gh api "orgs/<org>/actions/runners" --paginate --jq '.runners[] | [.name, .status, .busy, ([.labels[].name] | join(","))] | @tsv'
gh api "repos/$R/actions/runners" --jq '.runners[] | [.name, .status, .busy] | @tsv'
rg -n 'runs-on' .github/workflows
jq -s 'map(select((.hosted | not) and .conclusion != "skipped")) | group_by(.runner) | map({runner: .[0].runner, jobs: length,
  pickup_med_s: (map(.q)|sort|.[length/2|floor]), pickup_max_s: (map(.q)|max)})' "$J"
```

- The org endpoint needs an `admin:org` or runner-read token; a 403 means unknown, not zero. Workflows that route on the online count need that read token as a secret.
- Each self-hosted job targets a label only its runners carry.
- Group the per-runner pickup rows by host (runner names from the runners API). A hosted fallback starts only after the self-hosted job fails or misses a pickup grace above that host's max (60–90 s), never in parallel, because a parallel fallback builds twice and a short grace hands the build to the slower hosted runner.
- Slot isolation, on each host: run `nproc`, then for each runner slot `grep -hE '^(CARGO_TARGET_DIR|SCCACHE_DIR|[A-Z_]*CACHE[A-Z_]*|[A-Z_]*PORT[A-Z_]*|[A-Z_]*BUILD_JOBS)=' <runner dir>/.env` (or `systemctl show <unit> -p Environment` for a service). Cache, build-output and port values differ per slot, and build jobs per slot are about `nproc` divided by the slots, so slots never share a cache, collide on a port or oversubscribe the cores.
- Runner units and install scripts are tracked (`git ls-files | grep -iE 'runner.*\.(service|sh|plist)'`) and runners register to an org group (`gh api orgs/<org>/actions/runner-groups`), so a rebuilt host is one script away.

Done when online slots, per-host pickup median and max, and each slot's cache, port and build-job values are recorded.

## 3. Waste

```bash
jq '[.[] | select(.conclusion=="cancelled")] | length' "$RUNS"                     # superseded runs
jq 'group_by(.workflowName + .headSha) | map(select(length > 1)) | length' "$RUNS"   # same SHA run twice
jq -s --arg s "$SUITE" 'map(select(.conclusion != "skipped" and (.name | test($s))))
  | group_by(.branch) | map({branch: .[0].branch, suite_shas: (map(.sha) | unique | length)})
  | sort_by(-.suite_shas) | .[:10]' "$J"                                             # full suites per branch
jq '[.[] | select(.event=="schedule")] | group_by(.workflowName) | map({workflow: .[0].workflowName, runs: length})' "$RUNS"
jq '.findings | {duplicate_builds, duplicate_tests, vacuous_gates, zero: .zero_catch.zero}' "$OUT/ci-audit.json"
```

- A branch whose full suite ran on more than two SHAs paid for checkpoint pushes or repeated review rounds; run the full suite on the candidate that will land, not on every push.
- A scheduled workflow, job or download that nothing consumes is a defect, even at zero critical-path cost.
- Test-budget bloat: compare `duplicate_tests.tests_selected` with `tests_known`. Then run the section 1 job loop and per-job query over the last ten green default-branch runs (`gh run list -R "$R" --workflow "$CI" --branch "$MAIN" --status success --limit 10 --json databaseId`) and over ten from thirty days earlier (add `--created "<=<date>"`), and compare the suite jobs' median run seconds.

Done when each waste class has a count, its minutes and one example run ID.

## 4. Agent feedback loop

```bash
jq -s --arg main "$MAIN" 'map(select(.conclusion=="failure" and .branch != $main
  and ((.step // "") | test("build|compil|check|typecheck"; "i"))))
  | {count: length, runs: (map(.run) | unique)}' "$J"
```

Each row is CI acting as an agent's first compiler. The fix is a bounded local step before the agent pushes for proof: one package's compile plus the tests it touched, under a CPU cap. Check that the agent instruction files and any hook enforcing them name the same step (`rg -n '<the local check command>' <instruction files> <hook sources>`), because an instruction a hook refuses gets skipped silently.

Done when the compile-red count and its run IDs are recorded.

## 5. Report and follow up

- Lead with the section 1 numbers, then reds by verdict from red triage.
- File one task per accepted fix, citing its number and one baseline run ID.
- After the fixes land, rerun sections 1 and 3 over a window of the same length and put old and new numbers side by side.
- Track weekly: full-suite runs and runner-minutes per landed change (section 1), red default-branch runs (`jq '.findings.default_branch_reds.total' "$OUT/ci-audit.json"`, target 0) and, where changes land through pull requests, p90 minutes from opening to merge:

```bash
gh pr list -R "$R" --state merged --search "merged:>=$SINCE" --limit 200 --json createdAt,mergedAt \
  | jq 'map((.mergedAt|fromdate) - (.createdAt|fromdate)) | sort | .[(length*0.9|floor)] / 60'
```

Without pull requests that latency is unmeasured by this procedure; report it as unmeasured rather than estimate it.

Done when every accepted fix is a task with a baseline and a date for the rerun.
