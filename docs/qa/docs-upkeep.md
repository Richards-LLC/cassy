# Documentation upkeep

Each delivery writes its own fragment files, which never conflict with another
delivery's, and release prep consumes them once (cas-4b33).

| Shared document | A delivery adds | At release prep |
| --- | --- | --- |
| `docs/qa/journeys.yaml` bug families | `docs/qa/bug-families/<slug>.yaml` | `scripts/release.sh` compiles each file into the inline `bug_families` map and deletes it |
| `docs/PRODUCT_OVERVIEW.md` | `docs/product-overview.d/<task>.md` | `scripts/release.sh` deletes the fragment without appending it; the supervisor may refresh the overview with the project-overview skill |
| `.claude/CODEMAP.md` | nothing | the supervisor regenerates it with `/codemap` on the train before the cut |

The compile is `python3 scripts/doc-fragments.py compile`; it runs
`check` first and verifies that every other registry key is unchanged before
writing.

## Overview fragments

```markdown
## Core Concepts

- **Worker task queue** - one sentence on what changed for users.
```

## Lane lint

The `journey-catalog` fast row runs three checks:

- `python3 scripts/journeys-for-diff.py --check` when a lane changes
  `docs/qa/journeys.md`, `hub-web/e2e` or that script: the catalog steps match
  the spec step titles.
- `python3 scripts/doc-fragments.py check` when a lane changes the registry, a
  bug family, an overview fragment or the overview. It refuses a registry that
  does not parse, repeated journey IDs, duplicate or malformed bug families,
  family references that do not resolve, and overview fragments that name a
  missing section.
- Cassy's registry validator on every lane diff that touches the registry, a
  bug family or a registry `surfaces` path (any path when the registry
  declares no surfaces): `cas qa journeys --check` plus the former park gates
  G1 (registry problems the diff caused) and G2 (new surface files no journey
  owns; strict also checks modified files), through
  `cas qa journeys --check --base <lane base>` or, on a release before that
  flag, the new-file facts from `cas qa impact <lane base> --json` under
  non-strict policy. Strict policy fails closed when the validator lacks
  `--base`, since legacy impact omits modified-file ownership. The row uses
  `CAS_BIN`, else installs the latest release with `scripts/cas-install.sh`
  (SHA-256 checked) into a temporary directory, so lane CI needs no workflow
  step. With no validator available the row fails.
- `python3 scripts/doc-fragments.py lane-guard --base <lane base>` (C-42) when a
  lane changes the overview or the codemap. It refuses a `factory/` lane commit
  that edits `docs/PRODUCT_OVERVIEW.md` or `.claude/CODEMAP.md`; merge commits
  and the history they bring in do not count. A commit whose message asks for a
  refresh in either word order ("docs: refresh CODEMAP", "CODEMAP refresh") is a
  refresh task's own edit and passes; a negated clause ("do not regenerate
  CODEMAP") does not count. Task start applies the same rule to a task's title
  and description to drop its "never edit" line. The rule is
  `scripts/generated-docs-refresh.re`; its examples, which both readers' tests
  run, are in `scripts/generated-docs-refresh.examples.tsv`.

Each problem prints its code and a `FIX:` line. The bug-case gate (G-168)
needs the task type, which a lane does not have; park refuses a bug fix on a
live journey's owned files unless a bug family names it.

Task park no longer runs the registry upkeep gates (G1–G3) or the CODEMAP and
PRODUCT_OVERVIEW drift gates (G5/G6), and supervisors are not stopped from
creating tasks while CODEMAP is stale. `cas qa impact` still lists unowned
surface files and registry problems under "Required upkeep (registry)" before
the lane runs. The `upkeep.*` settings remain readable by
`cas qa journeys --status` but no longer gate anything; `qa.registry.enforce`
is the lane lint's fallback when the registry header sets no policy.
