### Fixed — Factory

- **Shutdown releases every task the worker holds** — Was: an open or blocked
  task assigned by the worker's id, not its name, stayed assigned after the
  worker stopped, while `worker_status` still showed it as held. Now: shutdown
  releases both forms and leaves a same-name worker in another session alone.
- **One rule decides whose task it is** — Was: about 100 places compared a
  task's assignee with an agent, and many knew only the name or only the id.
  Now: all of them use one function, and the release gate refuses a new direct
  comparison.
