### Fixed — Factory

- **Message status tells a wake from a later look** — Was: when a worker's
  message to the supervisor was only shown by a later turn, status read as if
  that message had woken the supervisor, and it never said what wake the sender
  asked for. Now: status names the requested wake (quiet, immediate or
  debounced), keeps Cassy's own wake attempt separate, and labels a message that
  reached nothing before a later turn showed it as passive, with the last
  recorded hold.
