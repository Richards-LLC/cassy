### Fixed — Verification

- **An approved merge survives a supervisor respawn** — Was: when a context
  respawn retired the supervisor that requested a pre-merge review, the
  approved automatic merge still ran as the retired supervisor, so a train
  merge was refused with "Train actions require a live registered supervisor
  [G-113]" while the respawned supervisor was live, and the operator merged
  by hand. Now: the merge runs as the live supervisor of the same factory
  session on the same machine. With no live supervisor in that session it is
  still refused with G-113. The approval receipt and the merge outcome name
  both the supervisor that requested the review and the one that ran the
  merge.
