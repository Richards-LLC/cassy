### Fixed — Factory

- **A fired reminder's text reaches an idle supervisor with its wake** — Was: a reminder that woke an idle supervisor arrived as a one-line wake with no reminder text, and `inbox_poll` then answered "No unread messages", so the supervisor never saw what the reminder said. Now: the turn the wake starts shows the reminder text, as it does for any untyped mail.
