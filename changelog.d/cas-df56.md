### Fixed — Factory

- **Codex supervisors keep merge and coordination authority when a native child uses Cassy** — Was:
  a native child's first Cassy call started a second connection under the
  same Codex window, which took over the supervisor's registration. The
  supervisor's own calls, such as merges and `whoami`, were then refused
  with "Ended supervisor requires a new SessionStart" until it ran
  `session_start` by hand. Now: the supervisor keeps working while its
  child's connection is live. A supervisor whose session has ended, or
  whose identity another window or a later session has taken, is still
  refused.
