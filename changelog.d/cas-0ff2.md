### Fixed — Worker status

- **A recoverable Codex error no longer ends the turn** — Was: any Codex `error` record counted as the turn's end, so later output from the same turn was ignored and the worker showed as stalled. Now: only a budget or fatal-refusal error ends the turn, including an error record too long to hold in memory, which is classified by reading it in bounded blocks; `task_complete` and `turn_aborted` still end it.
