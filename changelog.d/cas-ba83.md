### Fixed — Factory

- **An unread message's unchanged watchdog repeat shows in the supervisor's state** — Was: when the delivery watchdog found nothing changed since its last nudge, it stored the repeat as an inbox-only state row that no hook, digest or state line surfaced, so the repeat was invisible unless the recipient polled. Now: the supervisor's next state block carries one line, `watchdog: N unread, unchanged · oldest msg <id>`, scoped to that recipient and session, and it disappears once the original message is read or answered. It still never wakes the recipient.
