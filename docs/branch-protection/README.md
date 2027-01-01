# `main` branch protection

[`main-ruleset.json`](main-ruleset.json) is the reviewed source for the repository
ruleset (id 20698019). Editing it changes nothing on GitHub: an operator applies it
and keeps the API response from before and after.

## What it protects

| Rule | Effect |
| --- | --- |
| `update` | Only the repository admin role (`RepositoryRole` 5, `bypass_mode: always`) can update `main`. |
| `deletion` | `main` cannot be deleted. |
| `non_fast_forward` | `main` cannot be force-pushed. |

It requires no status check and has no merge queue, because this repository has no CI.
**Never add a `required_status_checks` rule without a workflow that reports the check: a
required check that never reports blocks every merge.**

The admin operator is the actor that merges to `main`. The factory's `worktree_merge`
pushes as that role, and `scripts/release.sh` merges the release PR with
`gh pr merge --admin --merge --match-head-commit <head>`, so a moved head is refused.

Worker `factory/<name>` and `epic/<slug>` branches and release tags are unaffected: the
ruleset targets only the default branch. `~DEFAULT_BRANCH` follows that branch if it is
renamed.

## Apply, verify and roll back

Save the live ruleset first; it is the rollback input:

    gh api repos/Richards-LLC/cassy/rulesets/20698019 > <before-receipt.json>

Apply, then read it back:

    gh api --method PUT repos/Richards-LLC/cassy/rulesets/20698019 \
      --input docs/branch-protection/main-ruleset.json
    gh api repos/Richards-LLC/cassy/rulesets/20698019

Roll back:

    gh api --method PUT repos/Richards-LLC/cassy/rulesets/20698019 --input <before-receipt.json>

## Merge-queue diagnostics

`cas setup --project <dir>` and `cas doctor` read the default branch's active queue rules
and report drift for projects that use a merge queue. A project without a queue rule, like
this one, gets no drift warning. The diagnostics print a repair command and never write
the ruleset.
