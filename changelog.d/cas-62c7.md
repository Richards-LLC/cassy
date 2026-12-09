### Fixed — Fixy

- **A workspace with no status for a task's state is warned about once** — Was: when a Fixy workspace had custom statuses but none for in progress, every write-back push failed on the status write and listed it under `failed`, burying real failures. Now: the first push skips that write and warns once, naming the workspace and the missing status; later pushes stay quiet and are not counted as failed, and the next push after the workspace gains the status writes it. Close notes, reports and Compute Hours are unaffected.
