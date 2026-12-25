# CI audit output

| Field | Contract |
| --- | --- |
| First two lines | The verdict line (fix count, job-minutes, repo and window), then fix 1: the costliest change, or the gate or green job that lets breaks in. |
| Scannable | Fixes 1-3, a blank line, then one line per detector keyed a-i, each leading with numbers; under c, red runs whose required checks all passed with the optional job that set the label, or that the required checks are unknown, green runs that skipped a required check, and changes that landed while a required check on their exact head commit was pending, red or never reported, with the pull request or merge commit and the check; under g, every red job on any branch by verdict, the largest infra outage with its run IDs, and compile reds off the default branch; under h, queue against run time, peak hosted jobs beside the plan limit, runs per landed change and a late or cut run list; long lines wrap at 80 columns with an indent, never truncated. |
| Readable | Plain words with job names as GitHub shows them; no language- or tool-specific jargon. |
| Machine output | Global `--json` emits one object: repo, window, run/job/API-call counts, top_fixes and every detector's findings with run IDs. |
| Omitted | Per-run detail, queue times past two jobs, every vacuous gate past the first, false greens, peaks and early landings past two; all are in `--json`. Nothing is ever written to GitHub. |

## Critique

Detectors are heuristics over history, not workflow files, except the critical path, which reads each run's `needs` (and stays empty of dependencies when the file cannot be read): the fan-in gate is the job that starts after all others finished, and a stale-test red is one whose fix commit touched only tests or assertions. A red job is infra, cancelled or code by its failing step name and annotations, without reading its log; a job whose failing step only judges other jobs takes the earlier red job's verdict. The skill tells the reader to confirm a finding on one named run before acting.
