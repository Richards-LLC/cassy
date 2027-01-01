### Fixed — OpenCode ACP

- **Messages sent during a turn** — OpenCode ACP panes now use `_session/steering` when the server advertises it, so the agent can read a new message at its next step. Refused messages stay queued in order for the next turn.
