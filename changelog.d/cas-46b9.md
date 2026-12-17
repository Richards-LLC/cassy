### Changed — Factory

- **Main lands only on a full CI receipt** — Was: a delivery could land on
  main on a lint-only green, a run with a cancelled shard, a CI reading that
  timed out (recorded as "advisory"), or a branch tested on an older main.
  Now: a repository that ships `.github/landing-receipt.json` lands on main
  only when one CI run at the delivery tip passed every required job, every
  suite shard included, and the merge publishes exactly that tested tree on
  the same main. Anything else is refused with the reason. A cancelled
  required job waits for its rerun or candidate CI, then lands automatically;
  a cancelled optional job no longer blocks. Main's own CI skips its suite only for a
  tree that a factory branch proved in full. `factory/candidate/**` refs now
  run their own full CI workflow.
