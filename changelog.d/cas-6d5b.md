### Fixed — Factory

- **An idle factory daemon stops rereading its history every tick** — Was: every 2 s refresh reloaded the whole task list for worker lifecycle checks, rebuilt the full director snapshot for QA walk progress even with no QA walk running, and scanned the whole prompt queue, reminders and lifecycle outbox, tens of thousands of database pages a tick on a busy project. Now: the lifecycle check reads only the live workers' own tasks, QA walk progress is skipped unless a QA task is in progress, and new indexes make the remaining tick reads touch only live rows.
