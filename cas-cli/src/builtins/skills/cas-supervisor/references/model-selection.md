# Model Selection — Matching Workers to Tasks

Pay for reasoning only where reasoning is the bottleneck. You own each worker's `cli`, `model` and `effort`: tier each task at breakdown, spawn the mix the backlog needs, and escalate deliberately. This file is the one copy of the lane matrix.

<!-- BEGIN GENERATED ROUTE TABLE: cas-factory lane registry -->
| Lane | Recipe | Provider | CLI | Model | Effort | Status | Fallback | Notes |
|---|---|---|---|---|---|---|---|---|
| `light` | `codex_sol_6_2_medium` | `openai` | `codex` | `gpt-6.2-sol` | `medium` | `active` | `fallback: claude_fable_5_2_low` |  |
| `standard` | `claude_opus_5_6` | `anthropic` | `claude` | `claude-opus-5-6` | `medium` | `active` | `fallback: codex_astra_6_3_high, codex_sol_6_2, agy_default` |  |
| `taste` | `claude_fable_5_2_high` | `anthropic` | `claude` | `claude-fable-5-2` | `high` | `active` | `fallback: claude_opus_5_6_xhigh` |  |
| `heavy` | `claude_fable_5_2_high` | `anthropic` | `claude` | `claude-fable-5-2` | `high` | `active` | `fallback: claude_opus_5_6_max, codex_astra_6_3_max, agy_default` |  |
| `supervisor` | `claude_opus_5_6_xhigh` | `anthropic` | `claude` | `claude-opus-5-6` | `xhigh` | `active` | `fallback: claude_fable_5_2_medium` |  |
| `— (explicit only)` | `claude_fable` | `anthropic` | `claude` | `claude-fable-5-1` | `medium` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `claude_fable_high` | `anthropic` | `claude` | `claude-fable-5-1` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `claude_opus` | `anthropic` | `claude` | `claude-opus-5` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `claude_opus_5_5` | `anthropic` | `claude` | `claude-opus-5-5` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `claude_opus_5_5_low` | `anthropic` | `claude` | `claude-opus-5-5` | `low` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `claude_sonnet_5_6` | `anthropic` | `claude` | `claude-sonnet-5-6` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_astra` | `openai` | `codex` | `gpt-6-astra` | `medium` | `active` | `not lane-routed` | Heavy route; excluded from supervisor and taste after the observed 2026-09-05 stall holding finished workers and stopping epic drive. |
| `— (explicit only)` | `codex_astra_high` | `openai` | `codex` | `gpt-6-astra` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_luna` | `openai` | `codex` | `gpt-5.6-luna` | `xhigh` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_luna_6` | `openai` | `codex` | `gpt-6-luna` | `xhigh` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_sol` | `openai` | `codex` | `gpt-5.6-sol` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_sol_6` | `openai` | `codex` | `gpt-6-sol` | `medium` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_sol_6_1` | `openai` | `codex` | `gpt-6.1-sol` | `high` | `active` | `not lane-routed` | Deprecated upstream; no lane routes to it. Stays active for older account catalogue fallbacks and explicit gpt-6.1-sol spawns. |
| `— (explicit only)` | `codex_sol_6_2_high` | `openai` | `codex` | `gpt-6.2-sol` | `high` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_sol_6_2_low` | `openai` | `codex` | `gpt-6.2-sol` | `low` | `active` | `not lane-routed` |  |
| `— (explicit only)` | `codex_terra` | `openai` | `codex` | `gpt-5.6-terra` | `xhigh` | `suspended` | `not lane-routed` | Standing operator suspension (2026-08-27) |
| `— (explicit only)` | `deepseek_flash` | `deepseek` | `opencode` | `deepseek-flash` | `high` | `active` | `not lane-routed` | Hosted by DeepSeek in China: project code leaves the machine. Receipt: opencode-2.6.7-deepseek-flash-2026-12-23 |
| `— (explicit only)` | `qwencloud_qwen` | `qwencloud` | `opencode` | `qwen3.8-max` | `medium` | `active` | `not lane-routed` | Refused at spawn: its receipt, opencode-1.18.23-hosted-token-plan-2026-08-27, is history. OpenCode 2.6.7 is receipted for local-qwen4/qwen4-35b (opencode-2.6.7-local-qwen4-2026-12-22) and deepseek/deepseek-flash |

Lane request mode: call the `factory` tool's `spawn_workers` action with `lane=<lane>`. The registry resolves the ordered candidates; any fallback selection is reported loudly as `fallback: <recipe> (primary <recipe> unavailable: <reason>)` in the spawn receipt and launch summary. Lanes marked `disabled` fail closed when their primary is unavailable.
<!-- END GENERATED ROUTE TABLE -->

Token-heavy read-only investigation belongs in a `cas-codex-exec` shell-out, not a worker or your own context.

## Reading the task signals

Score each task while breaking down the EPIC:

- `task_type=chore`, bounded chores or mechanical, non-public docs → **light**
- **heavy** only when you mark the task heavy: priority 0–1 on the critical path, or work touching 3+ modules or shared traits (cross-cutting refactors, concurrency/lifecycle code, migrations)
- UI and visual judgment → **taste**, even when the diff is small
- Architecture, safety, rescue or independent challenge → **taste** for the decision, **heavy** for the implementation
- Everything else → **standard**, the floor for normal feature and bug work. QA passes, release mechanics (notes, Slack, changelog, release prep) and docs or skills are standard, never heavy or taste.

Why: Oct 24 to Nov 24, 183 of 563 spawns were Opus 5.5 high, and about 20% of those were QA passes, release mechanics or docs.

Under every supervisor, unpinned workers run the primary `standard` recipe above, at launch and on later spawns, unless `llm.worker.model` names another model. `lane=` spawns always run the registry recipe. Claude supervisors, the taste fallback and the Claude verifier use `xhigh`. Choose `claude-sonnet-5-6` only on explicit request. No lane routes to Sonnet.

Use at most `high` outside the registry’s `xhigh` recipes and heavy lane’s `max` fallbacks. An operator may explicitly request `max` on a recipe that lists it after a task has failed at `high` or `xhigh`. If a route is unavailable, report it and choose another active registry lane deliberately.

Unpinned workers and the `standard` lane prefer their healthy primary recipe even when another provider has more quota. Home Gateway quota ranks eligible fallbacks and the `heavy` lane. Exhausted providers and models in cooldown are skipped. Explicit worker choices still apply. The automatic pre-merge verifier likewise orders its Claude, Codex and Antigravity recipes by live quota headroom, after any harness `llm.reviewer` names, when gateway quota is available, falling back to the delivery's own provider first when gateway quota is off or unreachable.

## Workflow

1. **Tag at breakdown:** tasks default to standard; tag deviations with `labels="tier:light"`, `"tier:taste"` or `"tier:heavy"` and note non-obvious rationale in `design`.
2. **Staff approved tasks together.** Use the [batch request](workflow.md#phase-2-coordinate) by default. Use an explicit recipe only when the task requires it.
3. **Escalate on failure or judgment:** after repeated rejection, move deliberately to a lane with the needed capability. Judge the output, not the price: use cheap lanes for drafts and pay for what ships.
4. **De-escalate the tail:** shut down only workers on a heavier lane than the remaining work needs; let the light lane sweep the tail.

```text
# Default worker: omit cli, model and effort. Explicit worker: copy all three from one table row
factory action=spawn_workers count=1 isolate=true cli=<cli> model=<model> effort=<effort>
```

### OpenCode lane (route-specific conformance)

`cli=opencode` without a model runs `deepseek/deepseek-flash` at `high`, the operator's recorded default. No lane routes to OpenCode, so it runs only when named. It starts any model loaded on this machine, and one hosted model.

A local model is `<provider>/<model>`: a provider in OpenCode's own settings whose `baseURL` is this machine (`localhost`, `127.x` or `::1`), under any name, and a model its server lists at `<baseURL>/models` now. The model itself needs no entry in the settings, and its name may contain `/`. Cassy asks the server before it queues a worker and again at launch, and refuses a model that is not loaded or that any address, also a variant's, sends off this machine. It never runs another model instead.

Cassy does not start a model server; the operator does and keeps it open. For the local Qwen4 that is `oc-qwen4`, which stops the image services that need the same graphics memory and answers one request at a time, so a second worker waits for the first. Only Qwen4 has been through the full worker check (`opencode-2.6.7-local-qwen4-2026-12-22`); try another model on a small task first. Omit `effort`, which leaves the model at its own default; naming one first needs `[factory.opencode] accepted_efforts` in `.cas/config.toml` (`low` and `xhigh` are proven for Qwen4).

```text
factory action=spawn_workers count=1 isolate=true cli=opencode model=local-qwen4/qwen4-35b worker_names="oc-ada"
```

The hosted one is `deepseek/deepseek-flash` (`opencode-2.6.7-deepseek-flash-2026-12-23`). The project's code goes to DeepSeek in China, so use it only where the operator allows that. It needs a `deepseek` key in OpenCode's `~/.local/share/opencode/auth.json`; `opencode auth login` alone doesn't reach new workers.

```text
factory action=spawn_workers count=1 isolate=true cli=opencode model=deepseek/deepseek-flash effort=high worker_names="oc-bea"
```
