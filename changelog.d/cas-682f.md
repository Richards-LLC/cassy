### Fixed — Commander

- **Bringing a reply into view keeps it there** — Was: in a conversation
  scrolled away from its newest message, scrolling a reply into view could be
  undone when the conversation redrew before the browser reported that scroll,
  so the reply and its image preview stayed out of sight. Now: Commander keeps
  the position you scrolled to, and still puts you back at your place when the
  conversation is rebuilt after a reconnect.
