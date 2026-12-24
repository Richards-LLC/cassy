## Core Concepts

- **Epic parent links, tracking-only epics, and clean-origin publication** -
  linking an in-progress branched task to a parent epic with `dep_add`
  preserves and pins its existing delivery target unless `target_branch` is
  passed explicitly. Epics created with the `tracking-only` label create no
  epic branch so children deliver directly to trunk (`main`), and publishing a
  brand-new `epic/*` branch at verified `origin/main` succeeds even from a
  dirty or unrelated checkout while unproven commits remain blocked.
