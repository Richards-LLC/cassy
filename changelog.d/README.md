# Changelog fragments

Each delivery adds its release entry here as its own file,
`changelog.d/<task-id>.md`, instead of editing `CHANGELOG.md`. Separate files
never share a hunk, so concurrent pull requests do not conflict in GitHub's
merge queue, which ignores the local `cas-changelog` merge driver.

A fragment is the body of an `## [Unreleased]` section: a category and area
heading, then one titled line per change.

```markdown
### Fixed — Commander

- **Status stays current** — Was: the status line lagged a reply. Now: it
  follows each live event.
```

The `changelog-and-versions` release-gate row checks its format.
`scripts/release.sh` folds every fragment except this README into the dated version section and
deletes the files in the release commit.

A delivery that removes a workflow job, or moves steps between jobs, in
`.github/workflows/*.yml` adds one of these lines to its fragment, or the
`workflow-job-graph` row fails it (the lines carry into `CHANGELOG.md` as
invisible comments):

```markdown
<!-- ci-jobs-removed: docs-lint -->
<!-- ci-steps-moved: docs-lint -->
```

Each names job ids, comma separated, bare or as `<workflow file>:<job id>`;
`ci-steps-moved` names the job the steps left.
