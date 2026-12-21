### Fixed — Factory

- **A worker status that asks for action wakes the supervisor** — Was: a
  worker's `kind=status` reached an idle supervisor only when a later turn
  happened to show it, so a finished review could wait half an hour with no
  wake attempt. Now: a status whose `need:` line asks the supervisor to act
  wakes it once after the usual short debounce. Routine progress (`need: none`),
  receipts and `wake=false` stay quiet, and an earlier quiet need folded into a
  later status does not wake.
- **Message status tells a wake from a later look** — Was: when a worker's
  message to the supervisor was only shown by a later turn, status read as if
  that message had woken the supervisor, and it never said what wake the sender
  asked for. Now: status names the requested wake (quiet, state, immediate or
  debounced), keeps Cassy's own wake attempt separate, and labels a message that
  reached nothing before a later turn showed it as passive, with the last
  recorded hold.
