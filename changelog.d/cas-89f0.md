### Fixed — Verification

- **An approved merge survives a supervisor respawn** — Was: when a context
  respawn retired the supervisor that requested a pre-merge review, the
  approved automatic merge still ran as the retired supervisor, so a train
  merge was refused with "Train actions require a live registered supervisor
  [G-113]" while the respawned supervisor was live, and the operator merged
  by hand. Now: each review records its supervisor's factory session and
  machine when it is dispatched (or when a successor adopts it). The approved
  merge runs as that supervisor while it is live there, else as the newest
  live supervisor of exactly that session on that machine, whether the
  retired supervisor's registration was kept, deleted, gone stale or reused
  by another factory session. With none live, it is refused with G-113 before
  any crown holder is asked. The crown holder is asked once per approval,
  even when a respawned supervisor replays it; only an abandoned ask is sent
  again, never one still being sent. The approval receipts name the
  supervisor that requested the review, the one that handed it to the crown
  holder, and the one that ran the merge; a hand-off followed by a local
  merge keeps both.
