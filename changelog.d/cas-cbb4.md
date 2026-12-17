### Fixed — Factory

- **Codex and Antigravity sessions get their own scratch directory** — Was:
  the workspace contract refused Codex and agy scratch writes and pointed them
  at Claude Code's `/tmp/claude-<uid>/<project-slug>/<session>/scratchpad`,
  which those harnesses never have. Now: a Codex session starts with its own
  private `~/.cas/codex-scratch/<session>`, created owner-only at SessionStart
  so its first write needs no `mkdir` (a linked, shared or non-directory
  component grants nothing); an agy session may write its own
  conversation's `~/.gemini/antigravity-cli/brain/<conversation>/scratch`, and
  each refusal names that exact path. Other sessions' scratch stays refused.
