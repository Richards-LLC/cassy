# `main` branch protection — live required-set and merge-queue contract

**Status: the matching repository ruleset is live.** This file is the reviewed
configuration source for operator-visible changes. Capture a before/after API dump whenever
the live ruleset changes; do not treat editing this JSON as applying the change.

## 1. Required-set audit

The sole required context is `Fast Validation` (operator decision, November 4, 2026):

| Required context | Unique protection | Steady-state wall | Verdict |
| --- | --- | --- | --- |
| `Fast Validation` | On the canonical `merge_group` tree, the folded full-set gate rejects a failed archive build, any of six exhaustive nextest shards, repair publication and the queue check when selected. | Queue receipt 32367317728: 3m38 from merge-group start to the rollup. | Required; a release PR passes only when the main commit it was cut from has a green main-push run and the PR changes only release files (`scripts/check-release-pr-admission.sh`); any other main PR reports a cheap hosted admission context; main's own run then receives the exhaustive check. |

There is no `Fast Validation — doctests` job (cas-4d76): the release gate runs
`cargo test -p cas --doc` before every release.

## 2. Merge queue

[`main-ruleset.json`](main-ruleset.json) is the live ruleset (id 20698019): it requires
`Fast Validation`, restricts updates (`update`) and blocks branch deletion and force-pushes.
It has no merge-queue rule (cas-0433). Only the repository admin role bypasses it
(`RepositoryRole` 5, always), so **the admin operator is the actor that merges to main**:
the factory's `worktree_merge` pushes to main as that role, and `scripts/release.sh` merges
the release PR with `gh pr merge --admin --merge --match-head-commit <head>` (cas-6187). It
passes `--admin` only after it has read every required check green at that exact head, and
it never bypasses a missing, failing or other-head check; without a queue, a plain
`gh pr merge` or `--auto` is refused or never merges. A release PR's checks still have no
bypass: its `Fast Validation` finishes in about a minute because it never rebuilds the code a main push already
tested (cas-3169). It fails, naming the reason, when main's run for the commit the PR was
cut from is missing, red or cancelled, or when the PR changes anything but version
fields, `Cargo.lock`, the changelog and folded fragments, release notes and the generated
Commander assets. Re-run it once main's run is green.

A pull request from a fork gets no code lane and never a self-hosted runner, so its
`Fast Validation` fails with "fork PR: Fast Validation did not run; fork code is not run
on maintainer runners, so a maintainer reviews it" unless the diff is docs-only (cas-e63e9).

`cas setup --project <dir>` and `cas doctor` read the default branch's active queue
rules and report drift below five parallel builds, away from singleton landing,
or away from `ALLGREEN`. Origin identity and queue health share one GitHub request per invocation, bounded to five seconds.
Projects with no active merge-queue rule do not receive a drift warning. The release preflight uses
the same GraphQL document and prints one warning on drift or unavailable access
(including rate limits); it never fails a release for this advisory check.
Release admission waits for the base branch's required checks. It merges directly when
no queue rule applies and uses GitHub's queue otherwise.
Diagnostics only print a repair command. That command reads the full ruleset,
changes only the queue limits/grouping and preserves higher build limits and other rules.
Neither setup, doctor nor release preflight writes the ruleset automatically.
Repair commands cover repository rulesets; unsupported sources report unavailable.

Schema: [active rules on a ref](https://docs.github.com/en/graphql/reference/git#ref),
[queue rule parameters](https://docs.github.com/en/graphql/reference/pulls#mergequeueparameters).

Apply or update command (capture the response as the after receipt):

    gh api --method PUT repos/Richards-LLC/cassy/rulesets/<id> \
      --input docs/branch-protection/main-ruleset.json

Verify afterwards, and roll back if needed:

    gh api repos/Richards-LLC/cassy/rulesets/<id>
    gh api --method PUT repos/Richards-LLC/cassy/rulesets/<id> --input <before-receipt.json>

`~DEFAULT_BRANCH` is used instead of a literal `refs/heads/main` so the rule follows the
default branch if it is ever renamed. Substitute `"refs/heads/main"` if you prefer it pinned.

Main PR contexts are deliberately cheap hosted admissions:
they let auto-merge enter the queue without compiling the PR head and the eventual merged tree
back-to-back. The full Fast Validation checks run on the canonical merged tree
before it lands. Darwin release compilation is proven separately before publication.

### Validation performed

Dry validation only, as required:

- The document parses as JSON (`jq empty`).
- Field names, nesting and the `rules[].type` values follow the repository-rulesets schema:
  `target: "branch"`, `conditions.ref_name.include/exclude`, and a `required_status_checks`
  rule whose `parameters.required_status_checks[]` entries are `{ "context": ... }` objects.
- The required context is matched **programmatically** against job names, and the tier
  contract pins the `merge_group` trigger plus every required fan-in dependency.

Live API application remains operator-visible and must be receipted.

## 3. Which checks belong in the list — and which deliberately do not

These CI jobs illustrate the required-set boundary. Their triggers decide eligibility, because
**a required check that never reports on a given ref blocks that ref forever.**

| Job (`name:`) | Triggers | Required? |
| --- | --- | --- |
| `Fast Validation` | Main-base admission on a release PR (`release/v*` from this repo) and a cheap hosted admission on any other same-repository `pull_request` (a fork `pull_request` that changes more than docs fails: fork code is not run on maintainer runners, so a maintainer reviews it); exhaustive rollup on `merge_group`, push to `main`, schedule, dispatch | **Yes — the full-set wrapper reports the folded gate's result** |
| `Test Compile Guard (compile-only, executes nothing)` | Push to `staging`, schedule, dispatch; never `pull_request`, push to `main` or the full set | **No — must not be required** |
| `Panic Isolation — …` and `Build Benchmark & Timings …` | Schedule and dispatch only | **No — must not be required** |

**macOS Check is excluded** (cas-04c3; cas-4d76 later deleted the job). PR #1475's queue runs
41851954166, 41855101135 and 41860322468 never acquired their macos-26 runner:
empty runner name, zero steps, and GitHub's annotation
"The job was not acquired by Runner of type hosted even after multiple attempts".
That is hosted-runner non-acquisition, not a compile failure or our stale-archive
watchdog. The operator chose to remove the queue stage, rather than add retries.
The live ruleset already requires only `Fast Validation`; the checked-in template
also reflects the live 30-minute response timeout. No live ruleset write is part
of this code/docs change.

`Release Prebuild` no longer runs on `merge_group` entries: `scripts/release.sh`
dispatches its Linux build on the release branch tip, and the release workflow
calls it for `build-macos`. Its jobs are neither required contexts nor
dependencies of `Fast Validation`, so its macOS non-acquisition (also observed
in runs 41855101589 and 41860322470) cannot eject a green queue entry. GitHub
removes entries for [failed required checks](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue#failing-ci);
Prebuild is outside that required dependency graph.
The release workflow adopts successful artifacts or calls the same prebuild
as a fallback, then requires both packaged-asset audits before publication.
See the [release-flow map](../ci/release-fast-publication.md).

## 4. Factory flow

Factory branches continue to push normally. Integration to `main` is a pull request, and its
queue entry replaces supervisor polling: after review, enable auto-merge with the queue's
configured `MERGE` method. GitHub validates the synthetic merged tree, then lands it or reports
the failing required context. Record the PR URL and queue entry; do not retry manual merging.

| Operation | Effect |
| --- | --- |
| Worker pushes `factory/<name>` | Unaffected — the ruleset targets only the default branch. |
| Supervisor pushes/merges an `epic/<slug>` branch | Unaffected — same reason. |
| `main` PR after review | Enable auto-merge; GitHub queues and validates the merged tree before landing. |
| Release tag push (`v*`, `refs/tags/…`) | Unaffected — this is a **branch** ruleset; tags are a separate target. `release.yml` triggers on tag push and keeps working. |
| Force-push / branch deletion on `main` | Blocked by the `non_fast_forward` and `deletion` rules. Intended. |

**Repository admins do not bypass rulesets automatically.** Bypass requires an explicit
`bypass_actors` entry: the admin role (`RepositoryRole` 5, `bypass_mode: always`), so the
factory's direct pushes land without a PR. Release PRs still need a passing `Fast Validation`.
