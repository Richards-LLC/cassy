### Changed — Factory

- **Supervisors own a release they were asked to ship** — Was: the merge-first
  rule and "ship independent work" let a supervisor cut a release without the
  fixes the operator asked for, spend 7 CI runs on intermediate commits and
  leave the operator to merge by hand. Now: every harness's supervisor
  contract drops "ship independent work" and says a release keeps its
  requested scope whole, holds unrelated landings, names its first hard gate,
  takes the shortest authorized fallback when it stalls, and never redoes work
  or asks the operator to repeat an authorization. Claude's restart row still
  fits the hook surface: three clauses another surface already carries were cut.
