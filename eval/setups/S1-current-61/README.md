# Setup `S1-current-61` (Baseline)

Frozen pre-Wave-C1 baseline setup matching `crates/cas-runtime/src/builtins.rs` (`BUILTIN_SKILLS`) at the pilot tasks' `start_commit`s:

- **61 builtin skills** (5 with `disable-model-invocation: true`; 59 remain live in HEAD after Wave C1 retired `cas-nuxt-playwright` and `cas-tdd`, recorded under `retired_in_head`).
- **Baseline `AGENTS.md` / `CLAUDE.md`** including `cas-diagnosing-bugs` and `[.claude/CODEMAP.md](.claude/CODEMAP.md)` references.
- **`.claude/CODEMAP.md` enabled** with current staleness-nag behavior.

Purpose: baseline comparison target against `S0-bare`, `S2-pruned-36`, and `S2-no-codemap`.
