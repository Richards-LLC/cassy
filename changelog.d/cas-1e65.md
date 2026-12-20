### Fixed — Commander

- **Supervisor recovery keeps unconfirmed requests visible** — A crash could hide
  a request sent to a busy pane and bring back acknowledged work. The next
  supervisor now sees which requests need confirmation before acting.
