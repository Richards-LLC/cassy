### Fixed — Factory

- **Linking an in-flight task to an epic preserves its delivery target** — Was:
  `task action=dep_add dep_type=parent` silently retargeted an active branched
  task onto the parent epic's unpublished branch, while worker sync ignored
  pinned targets and epic branch publication failed from dirty or unrelated
  checkouts. Now: `dep_add parent` preserves and pins an in-flight task's
  declared target and reports how to retarget explicitly (via `target_branch`
  on `dep_add` or `task action=update`), epics labeled `tracking-only` stay
  branchless so children deliver directly to `main`, worker sync uses the
  shared effective-target resolution, and pushing a brand-new `epic/*` branch
  at verified `origin/main` succeeds from a dirty or unrelated checkout while
  still refusing unproven commits.
