---
name: cas-cut-release
description: Use when preparing a Cassy runtime release from green main.
metadata:
  managed_by: cas
---

# One-command release

Deliveries target `main` through the merge queue. Lane CI and pre-merge verification
prove each delivery; the queue runs the full suite on the landing tree. A release
is a version-bump PR from green `main`, through that same queue.

1. In a current-source checkout at remote `main`, run `scripts/release.sh --next-version`
   to read the version and draft path. The supervisor writes the draft per
   `docs/release-notes/RUBRIC.md` and `docs/RELEASE_SLACK_RUBRIC.md`; workers never
   draft release notes. The draft stays at that path in the private artifacts
   directory; never commit Slack copy. As soon as the draft is written, run
   `scripts/release.sh --check-notes <draft>` and fix any lint errors before continuing.
   Keep `changelog.d/` and product overview fragments on main.
   Refresh `.claude/CODEMAP.md` during release preparation.
   Read `cas qa polish --range v<last release>..HEAD` once: it lists every review
   remark in the release, most serious first. Staff what loses data, money or
   security, or breaks ordinary use; drop the rest.
2. Run `scripts/release.sh --notes <draft>` from `main` (`--hotfix` chooses the next
   patch). Without a merge queue it waits for Fast Validation on the PR head,
   then merges.
3. Fill draft checksums with `release-published-receipt.sh --write-draft`, post
   through the Violet hub using `cas-release-notes`, and publish `cas-release-report`.
   Report main landing from GitHub `mergedAt`, publication from `publishedAt` and
   installation from its matching receipt. Missing endpoints stay unavailable.
