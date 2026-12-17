### Fixed — Factory

- **A Codex worker refused on its very first turn now reaches the supervisor** — Was:
  a freshly launched Codex worker whose startup turn the model provider
  refused left no turn record and no supervisor alert, because Cassy could
  only match a Codex worker's transcript once a queued message had reached it.
  Now: the Codex worker startup turn ends with a line naming the launch's
  Cassy session, so the transcript is matched from its first turn. That
  refusal is recorded as a failed turn and wakes the supervisor with a
  blocker, as later refusals did.
