### Fixed — Factory

- **Codex and Antigravity sessions get their own scratch directory** — Was:
  the workspace contract refused Codex and agy scratch writes and pointed them
  at Claude Code's `/tmp/claude-<uid>/<project-slug>/<session>/scratchpad`,
  which those harnesses never have. Now: a Codex session may write and create
  `/tmp/codex-<uid>/<session>/scratchpad`, an agy session may write its own
  conversation's `~/.gemini/antigravity-cli/brain/<conversation>/scratch`, and
  each refusal names that exact path. Other sessions' scratch stays refused.
