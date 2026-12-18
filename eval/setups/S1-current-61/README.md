# Setup `S1-current-61` (Baseline)

Live HEAD baseline setup matching `crates/cas-runtime/src/builtins.rs` (`BUILTIN_SKILLS`):

- **61 builtin skills** (5 with `disable-model-invocation: true`).
- **Live `AGENTS.md` / `CLAUDE.md`** including `cas-diagnosing-bugs` and `[.claude/CODEMAP.md](.claude/CODEMAP.md)` references.
- **`.claude/CODEMAP.md` enabled** with current staleness-nag behavior.

Purpose: baseline comparison target against `S0-bare`, `S2-pruned-36`, and `S2-no-codemap`.
