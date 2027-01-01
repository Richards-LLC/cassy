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

## Checks to run by hand

Nothing runs these on a push or merge. Run the ones your change touches:

- `python3 scripts/journeys-for-diff.py --check` after changing
  `docs/qa/journeys.md`, `hub-web/e2e` or that script: the catalog steps match
  the spec step titles.
- `python3 scripts/doc-fragments.py check` after changing the registry, a bug
  family, an overview fragment or the overview. It refuses a registry that does
  not parse, repeated journey IDs, duplicate or malformed bug families, family
  references that do not resolve, and overview fragments that name a missing
  section.
- `cas qa journeys --check --base <base>` after changing the registry, a bug
  family or a registry `surfaces` path. It reports registry problems the diff
  caused (G1) and new surface files no journey owns (G2; strict policy also
  lists modified files).

Each problem prints its code and a `FIX:` line.

Task park no longer runs the registry upkeep gates (G1–G3) or the CODEMAP and
PRODUCT_OVERVIEW drift gates (G5/G6), and supervisors are not stopped from
creating tasks while CODEMAP is stale. `cas qa impact` still lists unowned
surface files and registry problems under "Required upkeep (registry)" before
the lane runs. The `upkeep.*` settings remain readable by
`cas qa journeys --status` but no longer gate anything; `qa.registry.enforce`
is the lane lint's fallback when the registry header sets no policy.
