### Fixed — Factory

- **Recovering a branch is not writing it** — Was: a supervisor who moved a
  finished branch after its worker's session ended counted as its author, so
  nobody in the session could record the batch QA receipt. Now: that supervisor
  can record it while the delivery holds nothing beyond the recovered commit
  except clean merges of the target branch. An added commit, a resolved
  conflict, an edited merge or a missing recovery record still refuses, and the
  worker who wrote the commits still cannot author the QA ledger.
