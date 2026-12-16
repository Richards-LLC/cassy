# Pipeline audit

Measure volume, queueing, capacity and waste before proposing any CI change, because hours of waiting usually come from volume and queueing, not slow tests. Every section ends in numbers with run IDs. Set these once and work in an empty scratch directory:

```bash
R=<owner>/<repo>; MAIN=<default branch>; CI=<main CI workflow file>; SINCE=<YYYY-MM-DD>
```

## 1. Measure volume and queueing

```bash
cas ci audit --days 7 --json > ci-audit.json
jq '.findings.critical_path[] | {workflow, wall_job, wall_job_median_minutes, queue_median_minutes}' ci-audit.json
gh run list -R "$R" --created ">=$SINCE" --limit 1000 \
  --json databaseId,workflowName,headBranch,event,headSha,conclusion,createdAt > runs.json
jq 'length, (min_by(.createdAt).createdAt)' runs.json
```

The oldest `createdAt` must be at or before `$SINCE`; otherwise `--limit` cut the window short, so raise it before counting anything.

Per-job queue and run seconds, sampled from 40 runs (use every run of the busiest hour for the peak):

```bash
for id in $(jq -r '.[:40][] | .databaseId' runs.json); do
  gh api "repos/$R/actions/runs/$id/jobs" --paginate --jq '.jobs[] | select(.started_at and .completed_at)
    | {run: .run_id, name, hosted: (.labels | index("self-hosted") | not),
       s: (.started_at|fromdate), e: (.completed_at|fromdate),
       q: ((.started_at|fromdate) - (.created_at|fromdate)), r: ((.completed_at|fromdate) - (.started_at|fromdate))}'
done > jobs.jsonl
jq -s 'group_by(.name) | map({name: .[0].name, n: length,
  queue_med_s: (map(.q)|sort|.[length/2|floor]), run_med_s: (map(.r)|sort|.[length/2|floor])})' jobs.jsonl
jq -s '[.[] | select(.hosted) | {t: .s, d: 1}, {t: .e, d: -1}] | sort_by(.t, .d)
  | reduce .[] as $x ({c: 0, m: 0}; .c += $x.d | .m = ([.m, .c] | max)) | .m' jobs.jsonl
jq 'group_by(.createdAt[:13]) | map(length) | max' runs.json          # pushes per busiest hour
git rev-list --first-parent --count --since="${SINCE}T00:00:00Z" "origin/$MAIN"   # landed changes
```

Record: queue vs run seconds per job; peak concurrent hosted jobs against the plan's concurrent-job limit (look it up for `gh api orgs/<org> --jq .plan.name`); jobs per run × runs per busiest hour; and CI runs of the branch workflow divided by landed changes. Done when all four numbers and the sampled run IDs are in the report.

## 2. Self-hosted capacity

```bash
gh api "orgs/<org>/actions/runners" --paginate --jq '.runners[] | [.name, .status, .busy, ([.labels[].name] | join(","))] | @tsv'
gh api "repos/$R/actions/runners" --jq '.runners[] | [.name, .status, .busy] | @tsv'
rg -n 'runs-on' .github/workflows
```

- The org endpoint needs an `admin:org` or runner-read token; a 403 means unknown, not zero. Workflows that route on the online count need that read token as a secret.
- Each self-hosted job targets a label only its runners carry.
- Hosted fallback must not race the self-hosted job: `jq -s '[.[] | select(.hosted | not) | .q] | sort | .[length/2|floor], .[-1]' jobs.jsonl` gives self-hosted pickup median and max; the fallback starts only after that job fails or misses a pickup grace above the max (60–90 s), never in parallel, because a parallel fallback builds twice and a short grace hands the build to the slower hosted runner.
- On each host, build parallelism per job equals `nproc` divided by the runner slots on that host (`CARGO_BUILD_JOBS`, `-j`, test threads), and every slot has its own cache directory and port range, so slots never thrash one cache or collide on a port.
- Runner service units and install scripts are tracked in the repository (`git ls-files | grep -iE 'runner.*\.(service|sh|plist)'`), and runners register to an org runner group (`gh api orgs/<org>/actions/runner-groups`), so a rebuilt host is one script away.

Done when online slots, pickup median and max, and per-slot parallelism are recorded per host.

## 3. Waste

```bash
jq '[.[] | select(.conclusion=="cancelled")] | length' runs.json                        # superseded runs
jq 'group_by(.workflowName + .headSha) | map(select(length > 1)) | length' runs.json      # same SHA run twice
jq 'group_by(.headBranch) | map({branch: .[0].headBranch, shas: (map(.headSha) | unique | length)})
  | sort_by(-.shas) | .[:10]' runs.json                                                   # pushes per branch
jq '[.[] | select(.event=="schedule")] | group_by(.workflowName) | map({workflow: .[0].workflowName, runs: length})' runs.json
jq '.findings | {duplicate_builds, duplicate_tests, vacuous_gates, zero: .zero_catch.zero}' ci-audit.json
```

- More than two SHAs per landed branch means checkpoint pushes or repeated review rounds each buy a full suite; run the full suite on the candidate that will land, not on every push.
- A scheduled workflow, job or download that nothing consumes is a defect, even at zero critical-path cost.
- Test-budget bloat: compare `duplicate_tests.tests_selected` with `tests_known`, and the median suite-job run time of the last ten green default-branch runs with ten from thirty days earlier (`--created "<=<date>"`).

Done when each waste class has a count, its minutes and one example run ID.

## 4. Agent feedback loop

Count branch reds whose failing step compiles or builds (the red-triage section 1 query over every failed branch run). Each one is CI acting as an agent's first compiler. The fix is a bounded local step before the agent pushes for proof: one package's compile plus the tests it touched, under a CPU cap. Check that the agent instruction files and any hook enforcing them name the same step, because an instruction a hook refuses gets skipped silently.

Done when the compile-red count and the run IDs are recorded.

## 5. Report and follow up

- Lead with numbers: runs, landed changes, runs per landed change, queue vs run minutes, peak jobs vs cap, reds by verdict.
- File one task per accepted fix, citing its number and one baseline run ID.
- After the fixes land, rerun `cas ci audit` with the same `--days` and the section 1 commands, and put old and new numbers side by side. Keep three weekly numbers: p90 minutes from push to landed, runner-minutes per landed change, and red default-branch runs (target 0).

Done when every accepted fix is a task with a baseline and a date for the rerun.
