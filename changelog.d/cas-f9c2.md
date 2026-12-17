### Changed — Factory

- **Supervisors own a release they were asked to ship** — Was: the merge-first
  rule and "ship independent work" let a supervisor cut a release without the
  fixes the operator asked for, spend 7 CI runs on intermediate commits and
  leave the operator to merge by hand. Now: every harness's supervisor
  contract says to ship the requested scope whole, hold unrelated landings,
  name the first hard gate, take the shortest authorized fallback when it
  stalls, and never duplicate work or ask the operator to repeat an
  authorization.
