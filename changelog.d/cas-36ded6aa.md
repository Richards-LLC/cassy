### Fixed — Factory

- **Claude workers save their work before Claude compacts** — Was: Claude compacts a 1M model at about 367,000 tokens, but Cassy asked for a checkpoint at 600,000 or 800,000, so it never came first. Now: Cassy pins Claude's compaction window at 400,000 when it launches a session and asks a worker to checkpoint by 320,000 at the latest. Smaller models and other harnesses keep their numbers.
- **A worker's context size is found after a large tool result** — Was: Cassy read only the last 8 KB of the transcript, and a long result hid the size. Now: it reads the last 256 KB, like the other transcript readers.

### Changed — Factory

- **Claude supervisors keep their session when context fills** — Was: Cassy was set to restart a Claude supervisor by size, which dropped its conversation. Now: Claude compacts as usual, and Cassy first saves the supervisor's handoff: open asks, approvals, tasks and workers. A hard context-limit error still restarts it. A failed or slow save is logged and never holds up compaction.
