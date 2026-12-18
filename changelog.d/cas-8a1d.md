### Added — Harness Surface Validation

- **Harness² deterministic surface lints and experience validator** — Extended
  `scripts/check-builtin-skill-limits.py` (wired into the fast
  `builtin-skill-limits` CI gate) with a hard always-on byte cap
  (`always_on_max`, 16,384 B covering root `AGENTS.md`/`CLAUDE.md` plus
  always-loaded skill catalog descriptions), explicit trigger or opt-in
  classification checks across Claude/Codex/Grok catalogs, and helper-script /
  reference existence checks for shipped `SKILL.md` files; added stdlib-only
  `scripts/cas_eval/experience.py` for structured `cue / lesson / evidence` and
  `KEEP_BASE` validation plus `scripts/test-check-harness-surface.py` unit and
  negative-control tests.
