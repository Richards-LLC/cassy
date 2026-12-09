### Fixed — Commander

- **The automatic Reload Cassy never types into a turn that reopened or a busy screen** — Was: a "supervisor is idle" reading taken before an operator command or restart took the prompt stayed in memory, so when that block lifted after the turn had reopened, the reconnect was typed into the busy pane; the screen's busy markers were not checked. Now: the reading is dropped when an operator command or restart takes the prompt, and a spinner or "esc to interrupt" on the screen refuses the reconnect until the turn really ends.
