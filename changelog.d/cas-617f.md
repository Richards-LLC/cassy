### Fixed — Eval Harness

- **Materialize per-harness skill catalogs and wire Antigravity telemetry in pilot trials** — Was:
  `apply_setup_to_workspace()` only wrote `agent/setup-projection.json` without
  installing declared skills or `disable-model-invocation` policies into isolated
  Claude, Codex, or Antigravity homes; `AgyAdapter` and `run_adapter_command()`
  ignored `agy --output-format stream-json` envelopes and never discovered
  `<HOME>/.gemini/antigravity-cli/brain/<conv_id>/.system_generated/logs/transcript.jsonl`;
  `isolated_agent_env()` leaked `ANTIGRAVITY_*` env vars; `cli.py` and `runner.py`
  hardcoded `claude-sonnet-4` for all harnesses; and `eval/test_pilot_tasks.py`
  leaked a `coding_checks.Task` temp directory. Now: `apply_setup_to_workspace()`
  materializes all 3 builtin layouts (`<name>/SKILL.md`, flat `<name>.md`, hybrid
  `<name>.md` + `<name>/references/`) into `agent_dir` (`claude/skills`,
  `codex/skills` with `.agents/skills` cleared and `agents/openai.yaml` policies,
  `.gemini/config/skills`) with committed `265e72134b` retired stubs as last-resort
  fallback; `AgyAdapter` + `run_adapter_command()` parse `stream-json` and
  auto-discovered `transcript.jsonl` without double-counting usage or dropping
  `status=ERROR`; isolated `agy` trials strip `ANTIGRAVITY_*`, disable auto-update,
  pre-seed `settings.json` + `cache/onboarding.json`, and default to per-harness
  models (`claude-sonnet-4`, `gpt-5`, `gemini-4-neon-xhigh`).
