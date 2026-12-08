### Fixed — Factory

- **A context checkpoint no longer parks partial work** — Was: when Cassy asked a worker to checkpoint at the context limit and the worker then closed its task, the task went to awaiting_merge with partial work and the supervisor had to catch it and request changes. Now: while that checkpoint is outstanding (up to 30 minutes), the assignee's close is refused with a pointer to the handoff steps, the task stays in_progress, and the replacement worker continues and closes it when done.
