### Fixed — Factory

- **Antigravity supervisors and workers own their own hooks and tools** — Was:
  every Antigravity turn-start, tool and stop hook was refused as a nested
  harness, so mail waited for a later turn and delivery was never confirmed.
  After a restart, the supervisor's own tools such as merge were refused for
  the rest of the session. Now: Cassy recognises Antigravity as the harness
  behind its hooks and tools, while another harness that inherits the identity
  is still refused.
- **Wakes to Antigravity and Grok supervisors read their transcripts** — Was:
  Cassy looked for a Claude transcript, found none and held reminders and
  messages until the pane had been quiet long enough. Now: it reads the
  supervisor's own transcript, waking at the end of a turn and holding during
  a tool call. Only the supervisor's own Antigravity can point Cassy at that
  transcript. A nested Antigravity that inherited the identity cannot, and
  neither can a hook that runs while Cassy cannot read its agent records.
