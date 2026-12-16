### Fixed — Factory

- **A reused worker name no longer retires the new worker** — Was: a fresh worker that drew the display name of an earlier worker was shut down seconds after spawn, because that earlier worker's closed task still named it. Its new task went back to unassigned before it could start. Now: a started worker is judged only by the task it started, and a task that closed before the worker registered belongs to the earlier worker. The new worker can start and keep its task. A worker that finishes its own task still retires once.
