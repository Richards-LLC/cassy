### Added — CLI

- **`cas timings` shows where launch, update and reload time goes** — Was: only a session's launch time and an update's first-launch time were kept, nothing covered the whole path, and no view compared machines. Now: every Commander launch, update and daemon reload leaves per-phase marks in `~/.cas/timings.jsonl` (no prompt text, bounded to the newest 600 marks), and `cas timings` prints median seconds per phase, the slowest phase and any latest run over twice its median. `cas timings --from <ssh-host>` adds another machine's column beside this one.
