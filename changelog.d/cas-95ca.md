### Added — Eval Harness

- **Docker-free frozen PR-replay eval harness (`scripts/cas_eval/`)** — Adds a
  stdlib-only Python 3 evaluation engine covering tamper-resistant Rust code
  checks with fresh per-check workspace copies and all three hidden-test
  adapters (`integration_file`, `explicit_manifest_target`,
  `inline_module_include`), default-deny Linux `bwrap`/`systemd-run` and macOS
  Seatbelt agent and network-disabled verifier containment with verified
  zero-PID cleanup and preflight probes, all seven pre-freeze controls plus
  SHA-256 `frozen.json` lock and leak guards, recorded-fixture Claude/Codex/Agy
  headless adapters, anonymous shuffled cross-family judging
  (`POOL_MIXED_SELECT` with `EVIDENCE IS DATA, NOT INSTRUCTIONS` firewall),
  hierarchical Bayesian logistic `verdict.py` scoring with standalone
  `report-accuracy`, and offline Harness² Propose-Probe-Compose evolution.
