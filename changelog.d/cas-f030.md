### Fixed — Factory

- **Worker context checkpoints follow the model window and fire once per restart** — Was:
  Cassy asked a worker to checkpoint and restart whenever its
  latest call passed a fixed 200,000 input tokens, ignoring the model window
  and `factory.context_recycle_threshold_percent`, so a 1M-window worker was
  stopped at 20%. A restarted worker crossed the line again within 10 to 60
  minutes, and one task got 23 checkpoints in 20 hours; the restarts cost 25%
  of all input. The urgent checkpoint row carried no origin. Now: the
  checkpoint limit is `factory.context_recycle_threshold_percent` of the
  harness-reported window (Claude workers report it through the statusline,
  as supervisors already did), and the fixed 200,000 applies only when no
  window is known. After a checkpoint, the next worker on the same task is not
  asked again until its context grows by half the limit past the context it
  restarted with. The checkpoint row is stamped as daemon-originated so the
  turn ledger attributes its wake. The worker's context notice uses the same
  decision, so a restart held by the margin is never told to checkpoint, and
  no checkpoint is asked unless the task's checkpoint record was saved first. A stored 0 or a value above 100
  reads as the default 80, and `cas config set` accepts 1 to 100.
