### Fixed — Factory

- **An Antigravity (agy) supervisor pane resets and scrolls like the others** — Was: the daemon refused to type a context reset into an agy pane, and the mouse wheel sent nothing when agy ran full-screen (`altScreenMode: always`). Now: a reset types `/clear`, which starts a new conversation in the same agy process (measured on agy 1.5.28), and one wheel tick sends one SGR wheel event, which agy scrolls by three lines.
