### Fixed — Factory

- **Queued check results stay with the work that earned them** — Was: a queued worker check that ended up
  building alone could still report a pass after its task was claimed again. Its output could also be recorded
  as a run of one commit when a shared build produced it. Now: every queued check must still hold its original
  claim and landing branch before it builds or reports, and output from a shared build is refused as proof for a single commit.
- **Shared builds follow each task's landing branch** — Was: tasks in different epics could share a build for
  the main branch. Now: only changes landing on the same branch are built together.
- **A failed shared build lists only what it ran** — Was: selections after the first failure were listed as
  run. Now: they are listed as not run.
