### Fixed — Factory workers

- **Handed-off tasks start while the previous worker is live** — Was: spawning an isolated worker with a task already assigned failed with "predecessor build slot is still in use" if the task's previous worker was still running. Now: the new worker starts on its own build slot, and the previous worker keeps its slot, checkout and unsaved files.
