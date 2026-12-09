### Fixed — Factory

- **Park starts CI in repositories that only run it on pull requests** — Was: a parked factory branch got no checks when the repository's workflows trigger on `pull_request` alone, so `worktree_merge` refused with "no test check-runs" until someone opened the PR by hand. Now: park opens a draft PR from the branch into the task's target when no workflow runs on a push to that branch, and merge admission readies it for the merge queue. Repositories whose CI runs on a factory push, Cassy's own included, get no PR.
