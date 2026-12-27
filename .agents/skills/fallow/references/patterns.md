# Fallow workflow patterns

## Review a change

Run `fallow audit --base <ref> --format json --quiet` against the intended
Git base. Use `--gate new-only` to focus the verdict on findings introduced
by the change. Use `--report-only` for advisory review and inspect
`gate_outcomes` for the verdicts that would have been enforced.

`--changed-since <ref>` on a standalone analysis scopes the report to
changed files. That can still include existing findings in those files.

## Investigate and apply fixes

Trace a suspicious result before editing. For example, use
`fallow dead-code --type-aware --symbol-impact <file>:<export> --format json --quiet`
to identify TypeScript consumers. Save a preview with
`fallow fix --dry-run --format json --quiet > plan.json` and review each
proposed edit. Apply the reviewed plan with
`fallow fix --plan plan.json --format json --quiet`, then rerun the affected
analysis and relevant project checks.

## Scope a monorepo

Use `--workspace <glob>` or `--changed-workspaces <ref>` for a subset of
packages. Check cross-workspace consumers before changing shared exports.
Use `fallow project info --entry-points --plugins --format json --quiet`
to see which roots and plugins were discovered before adding manual entries.
