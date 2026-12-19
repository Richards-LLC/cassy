### Fixed — Factory

- **Derive automatic verifier `verification_type` from `TaskType` on epic dispatches** — Was:
  the automatic daemon verifier unconditionally overwrote `verification_type` with `"task"`
  before recording a verdict (`premerge_verification/automatic.rs`), causing approved epic
  verdicts to be rejected at epic close (`G-68`) and opening a duplicate verification dispatch.
  Now: `review` derives `verification_type` from `required_verification_type(task.task_type)`
  (`"epic"` for `TaskType::Epic`, `"task"` otherwise) so automatic epic verdicts satisfy epic
  close without a redundant dispatch.
