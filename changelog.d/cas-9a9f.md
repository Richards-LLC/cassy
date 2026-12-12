### Changed — Factory

- **New supervisors start on Codex GPT-6.3 Astra at high effort** — Was: a
  bare `cas factory` launched a Claude Opus 5.5 supervisor, Commander offered
  Claude first, and a Codex supervisor with no model of its own launched on the
  worker model, `gpt-6.1-sol`. Now: `cas factory`, `cas codex` and Commander's
  default all launch Codex `gpt-6.3-astra` at high effort, in a new project as
  well as an existing one. A harness, model or effort you choose still wins: a
  flag, `cas claude`, the Commander picker, or `[llm.supervisor]` in the
  project or in `~/.cas/config.toml`, which now also applies to projects that
  set none. A Claude supervisor still starts on Opus 5.5 at high effort, `cas factory`
  on a host without Codex still falls back to it, and workers and reviewers
  are unchanged.
- **Commander starts the chosen project's own supervisor until you pick one** —
  Was: New session always named a supervisor, so a project that set its own in
  `[factory.supervisor]` was overridden by the machine's default. Now: the
  picker shows the supervisor the chosen project starts, and Start leaves it to
  the project unless you pick another, which always wins. Initial workers keep
  the routing they had. `cas factory daemon --supervisor-cli` is optional, and
  an effort set in `[llm.supervisor]` without a model is kept when the model is
  replaced to fit the harness.
