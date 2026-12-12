### Changed — Factory

- **New supervisors start on Codex GPT-6.3 Astra at high effort** — Was: a
  bare `cas factory` launched a Claude Opus 5.5 supervisor, Commander offered
  Claude first, and a Codex supervisor with no model of its own launched on the
  worker model, `gpt-6.1-sol`. Now: `cas factory`, `cas codex` and Commander's
  default all launch Codex `gpt-6.3-astra` at high effort, in a new project as
  well as an existing one. A harness, model or effort you choose still wins: a
  flag, `cas claude`, the Commander picker, or `[llm.supervisor]` in the
  project or in `~/.cas/config.toml`, which now also applies to projects that
  set none. A Claude supervisor still starts on Opus 5.5 at high effort, a host
  without Codex still falls back to it, and workers and reviewers are
  unchanged.
