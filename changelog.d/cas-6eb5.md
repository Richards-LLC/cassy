### Fixed — Factory

- **Retire superseded pre-merge approvals when a delivery advances** — Previously,
  an approved verification dispatch or armed CI merge retry for an older tip
  could still attempt a merge after `factory_branch_anchor` moved to a new tip
  and report "The approval stands" if refused. Cassy now retires the stale
  approval and armed retry without attempting a merge and emits one notice
  naming the superseded tip.
