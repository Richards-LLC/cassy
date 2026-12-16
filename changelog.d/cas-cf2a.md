### Fixed — Commander

- **Codex subagent answers stay out of Commander** — Was: when a Codex
  supervisor started a native subagent, Commander could read the subagent's
  transcript as the supervisor's own and show the subagent's final answer as a
  supervisor reply, while the supervisor's real replies stopped arriving. Now:
  Cassy recognises Codex subagent transcripts and never reads them as a
  supervisor's or worker's own, so Commander shows only the supervisor's replies.
