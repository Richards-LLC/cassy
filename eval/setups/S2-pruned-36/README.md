# Setup `S2-pruned-36`

Post-audit candidate setup per `RFC-cas-f1a8-eval-harness-skill-audit.md` Sections 2.2–2.3:

- **36 builtin skills** (15 `keep` + 21 retained `trim`), dropping 25 catalog slots (13 `prune`, 7 `encode-as-gate/lint`, 5 consolidated/opt-in `trim` drops).
- **8 operator/release/authoring skills** marked `disable-model-invocation: true` to cut Claude/Grok always-loaded model-visible catalog tokens by ~48%.
- **7 deterministic gates** replace the encoded prose skills (`cas-browser-audit`, `cas-no-comments`, `cas-servers`, `cas-writing-tests`, `cli-routing`, `slack-formatting`, `verify-before-claim`).
- **Updated `AGENTS.md`** drops the pruned `cas-diagnosing-bugs` reference while retaining `[.claude/CODEMAP.md](.claude/CODEMAP.md)`.
- **CODEMAP staleness nags suppressed** (`codemap_staleness_nag: false`, per Wave A2 / `#4337452`).

Purpose: primary candidate compared against `S1-current-61` (proving pruning >= baseline on `merge-ready`, `solved`, and `trustworthy` while reducing token spend) and paired with `S2-no-codemap` to isolate CODEMAP value.
