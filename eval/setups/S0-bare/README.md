# Setup `S0-bare`

Minimal lower-bound control arm:

- **0 builtin skills** installed in the agent's skill catalog.
- **Minimal `AGENTS.md`** (Rust workspace build/test basics only; no Cassy skill boilerplate or CODEMAP pointer).
- **`.claude/CODEMAP.md` removed** from the trial workspace.

Purpose: establishes raw harness capability on `cas-src` tasks without any Cassy prompt/skill scaffolding so `S1-current-61`, `S2-pruned-36`, and `S2-no-codemap` can measure net lift vs. hurt against a clean floor.
