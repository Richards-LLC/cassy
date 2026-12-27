# Fallow gotchas

## JSON and status

Fallow 4.1 dead-code reports use a unified `findings` array and
`summary.by_rule`. Each row has a singular kebab-case `rule`, source
`location`, rule-specific `details` and, where supported, `actions`.
Check the report `kind` before choosing fields. Combined and audit reports
can have separate analysis sections.

Fallow 2.57 dead-code uses category arrays such as `unused_files` and
`unused_exports`, with `total_issues`. Use the matching schema if the host
still runs v2. A rejected flag, empty stdout or a JSON error should trigger
a version or execution check before reporting results.

## Evidence gaps

- Framework plugins and package manifests supply entry points. Declare
  missing file or glob roots in `entry` when loaded by an external runner,
  HTML, a deployment tool or a dynamic import that Fallow cannot resolve.
- Verify public exports against published consumers. For dependency findings
  with a nonempty `details.used_in_workspaces`, check placement in the
  consuming workspace before removing a declaration.
- Scope ignore rules narrowly. `ignoreDependencies` suppresses unused and
  unlisted dependency findings for the named package.
- `--type-aware` is opt-in. Use `--type-aware-project <path>` when the run
  needs an explicit tsconfig. Partial semantic evidence still requires
  checking dynamic loads and external consumers.
- `low-signal-test` defaults to off and production mode skips test files.
  Check what the test actually protects before changing it.
