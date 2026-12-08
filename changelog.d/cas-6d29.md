### Fixed — Factory

- **Unreceived pane copies stop waking the supervisor** — Was: with no Commander device receiving, each supervisor reply left an unreceived Commander copy, and five minutes later (or fifteen after a forward) the delivery watchdog woke the supervisor into the next reply and the next copy. Now: a copy of a pane reply raises no notice when it expires, and the five-minute alert covers only copies a Commander connection selected, for asks, blockers and answers to a paired device's own message. Answers to questions typed in the pane stay quiet.
