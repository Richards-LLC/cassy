### Fixed — Cloud sync

- **Deleting a task or changing its links is saved together with its push** — Was:
  when the push could not be queued, the delete or link change still succeeded,
  and the next full pull could bring the task or link back, or drop a new link.
  Now: the task, its links and their pushes are saved together or not at all, and
  the error says nothing was saved and how to repair the queue. This also covers
  the links a new task is created with.
