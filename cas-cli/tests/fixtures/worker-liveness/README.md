# Worker liveness fixtures

Codex completion records were extracted from a real 2026-09-10 factory rollout that was incorrectly reported as having no observed completion. Only timestamps, event types and a redacted turn ID remain.

Claude tool-use and terminal turn_duration records were extracted from a real transcript. Only timestamps, record type, role, stop reason and content block type remain. Tests replay those shapes with controlled time and process samples, including a terminal stop-reason variant. No prompt, command, path, credential or tool output is retained.

agy records (`agy-*.jsonl`) were extracted from two real headless agy 1.5.26 runs on 2026-12-08: `agy-parallel-calls` (two parallel shell calls, one exiting non-zero, then the final reply) and `agy-background-task` (a shell call that outlived its synchronous wait and finished through a `SYSTEM_MESSAGE`). Only step index, source, type, status, `created_at` and tool-call names remain; no prompt, command, path or tool output is retained.
