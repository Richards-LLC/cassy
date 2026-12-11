### Fixed — Factory

- **Clearing an agy, Grok or Codex supervisor's context now uses its own harness** — Was: clear_context read the supervisor's harness from the worker record, so every supervisor counted as Claude and an agy supervisor was refused for lacking a Claude project folder (or waited for Claude reset evidence that never came). Now: it reads the supervisor's own harness, so an agy supervisor is reset and confirmed through agy's conversation record, and a Codex supervisor is refused plainly instead of being sent down the Claude path.
