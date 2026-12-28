# Model settings

Which harness, model and effort an agent starts with. The order is the same for
workers started with the factory, workers added later, the supervisor and the
pre-merge reviewer. Each field comes from the first place that sets it:

1. **The request:** `--worker-spec` or `--supervisor-spec` JSON, then CLI flags
   or spawn parameters.
2. **The project file:** `.cas/config.toml`.
3. **Your user file:** `~/.cas/config.toml`.
4. **The stock model** for the harness, from the lane registry.

Inside one file, the more specific section wins:

| Order | Worker | Supervisor | Reviewer |
| --- | --- | --- | --- |
| 1 | `[[factory.workers]]`, project file only | `[factory.supervisor]` | `[llm.reviewer]` |
| 2 | `[factory.defaults]` | `[factory.defaults]` | |
| 3 | `[llm.worker]` | `[llm.supervisor]` | |
| 4 | `[llm]` | `[llm]` | |

`[factory.*]` sections call the fields `cli`, `model` and `effort`. `[llm.*]`
sections call them `harness`, `model` and `reasoning_effort`.

An `[llm.*]` effort goes with the model it was set for. When a `[factory.*]`
section or the request picks another one, the effort falls back to that model's
default.

A `lane=` spawn runs the lane's own recipe and ignores these settings.

## Restrict automatic review to Codex

Set both values in the project's `.cas/config.toml` for the next review.

```toml
[factory]
strict_cli = true

[llm.reviewer]
harness = "codex"
```

With `strict_cli` enabled, automatic review uses only the harness selected by
`llm.reviewer.harness` or its model. If no eligible account remains, Cassy
reports the reason and releases the dispatch for retry. This applies to the
Home Gateway and direct accounts. Without a reviewer selection, normal quota
routing continues. The factory startup flag alone does not change reviews.

## When the model and harness do not match

A model set without a harness picks its own harness. When both are set and the
harness cannot run the model, the launch is refused and names both settings:

```text
llm.worker.model in /repo/.cas/config.toml = "gpt-6.3-astra" cannot run on
llm.worker.harness in /repo/.cas/config.toml = "claude". Change one of these settings.
```

With `cas factory --new`, the running session stays up.

Two cases use the harness's stock model instead, because the harness was chosen
after the model:

- The project file sets a harness and no model, and the model in your user file
  is for another harness.
- The request asks for another harness, such as `cli=codex` over a Claude
  setting. The spawn receipt shows `model=registry`.

`cas default <harness>` changes only `llm.supervisor.harness`. If the saved
`llm.supervisor.model` cannot run on the new harness, it removes that key and
says so.
