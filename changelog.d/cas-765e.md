### Fixed — Factory

- **An unchanged delivery-watchdog nudge no longer wakes the recipient** — Was: a recipient that took no turn after a delivery was typed the same "a message may be waiting" nudge up to five times, one a minute, and most of those turns did nothing. Now: the first check types one nudge; a repeat with nothing changed since the last nudge is an inbox-only state row (`inbox_poll`), and a nudge that never landed, or the final flag to the supervisor after five checks, still wakes.
