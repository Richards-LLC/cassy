### Fixed — Hooks

- **The PreToolUse guard answers its own failures with a deny on Claude Code and Grok** — Was: when `cas hook PreToolUse` could not read its input (empty or garbled stdin), it exited non-zero with no reply, so the tool ran on any Claude Code or Grok that did not honor `onFailure: block`; `onFailure` never covers an exit-0 reply the harness cannot parse, which both read as allow. Now: any failure inside the guard returns a well-formed deny reply (H-01) on every harness, the same as the Codex route already did, so denial no longer depends on the harness version.
