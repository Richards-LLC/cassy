### Fixed — Factory

- **A finished review is recorded even if a command it started never quits** — Was: Cassy waited for the reviewer's process to exit, so one leftover background command held up a finished verdict, and at the deadline the verdict was thrown away. Now: once the reviewer has printed a complete verdict and written nothing for 30 seconds, or the deadline is close, Cassy records it and stops the reviewer with every command it left running.
