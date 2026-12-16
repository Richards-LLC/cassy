### Fixed — Verification

- **An approved merge survives a supervisor respawn** — Was: when a context
  respawn retired the supervisor that requested a pre-merge review, the
  approved automatic merge still ran as the retired supervisor, so a train
  merge was refused with "Train actions require a live registered supervisor
  [G-113]" while the respawned supervisor was live, and the operator merged
  by hand. Now: the merge runs as the live supervisor of the same factory
  session on the same machine, whether the retired supervisor's registration
  was kept or deleted at shutdown. With no live supervisor in that session,
  including an owner that is still marked active but stopped heartbeating,
  it is refused with G-113, before any crown holder is asked. A supervisor of
  another factory session that reuses the owner's ID does not count as the
  owner. The crown holder is asked once per approval, even when a respawned
  supervisor replays it; an ask that was abandoned or outlived its retry
  lifetime undelivered is sent again. The
  approval receipts name the supervisor that requested the review, the one
  that handed it to the crown holder, and the one that ran the merge; a
  hand-off followed by a local merge keeps both.
