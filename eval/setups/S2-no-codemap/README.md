# Setup `S2-no-codemap` (CODEMAP Ablation Arm)

Single-variable ablation of `S2-pruned-36` per Operator Decision `#4337452`:

- **Identical to `S2-pruned-36`** on all 35 non-codemap skills, deterministic gates, and `disable-model-invocation` flags.
- **`.claude/CODEMAP.md` removed** (`remove_paths: [".claude/CODEMAP.md"]`) before the trial starts.
- **`codemap` skill dropped** (35 skills vs. 36 in `S2-pruned-36`).
- **`AGENTS.md` omits** the `navigation: [.claude/CODEMAP.md]` pointer while keeping `[ARCHITECTURE](cas-cli/docs/ARCHITECTURE.md)`.
- **CODEMAP staleness nags disabled** (`codemap_staleness_nag: false`).

Purpose: directly measures whether `.claude/CODEMAP.md` improves `merge-ready`, `solved`, wall-clock latency, or token spend vs. `S2-pruned-36` to decide whether to keep or delete CODEMAP across Cassy repos.
