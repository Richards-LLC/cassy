### Fixed — Worker status

- **A recoverable Codex error no longer ends the turn** — Was: any Codex `error` record counted as the turn's end, so later output from the same turn was ignored and the worker showed as stalled. Now: only a budget or fatal-refusal error ends the turn; `task_complete` and `turn_aborted` still do.
- **Another turn's late records no longer count for the latest turn** — Was: a reaction or completion with a different turn id, appended after the latest start, was shown as that turn's. Now: records naming another turn are skipped; records without a turn id keep the positional rule.
- **Liveness keeps the first record of an aligned tail** — Was: a 256 KiB tail that began exactly on a line boundary lost its first record. Now: that record is kept; only a line the window actually cut is dropped.
