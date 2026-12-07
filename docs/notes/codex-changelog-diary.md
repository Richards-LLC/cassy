# Codex CLI Changelog Diary — Cassy Response Ledger

A living, **newest-first** ledger of OpenAI Codex CLI releases and how Cassy responded to
each. Sibling to `claude-code-changelog-diary.md`, `grok-changelog-diary.md` and
`antigravity-changelog-diary.md` —
Cassy supports three harnesses (`cli=claude` / `cli=codex` / `cli=grok`), so we track Codex drift too.
(Antigravity is tracked ahead of support, not yet a harness.)

Codex has no `CHANGELOG.md`; release notes live on the GitHub **releases page**.

## How to update

When a new Codex stable ships:

1. Pull releases: `gh release list --repo openai/codex --limit 15` (stable tags look like
   `rust-v0.138.0`; `-alpha.N` tags are pre-releases — track stables, skim alphas).
2. Read notes: `gh release view rust-v<X.Y.Z> --repo openai/codex --json body --jq '.body'`
3. Verdict each item against Cassy, focusing on the **touchpoints** below — that's the whole
   surface a Codex change can break for us. Most items (TUI, plugins, ChatGPT auth, Python
   SDK, Bedrock) are orthogonal → `⏭ n/a`.
4. Add a newest-first entry + index row. File a Cassy task only when work is actually required.
5. **Version gap matters:** track the version Cassy is validated against vs latest (below).
6. After the diary update merges, publish the mandatory shared **#cas-internal**
   harness thread: one parent plus exactly three replies ordered **Grok, Claude,
   Codex**. Follow [the release Slack rubric](../RELEASE_SLACK_RUBRIC.md), including
   its version-range, verdict/action, source-gap, and no-internal-narration rules.

**Verdict legend:** ✅ no action · 🟢 already covered · 👀 watch (touches a Cassy dependency,
verify on upgrade) · 🔧 fix shipped · 🏗 EPIC · ⏭ n/a

## Version status

- **Cassy validated against:** Codex CLI **0.156.0**. The complete isolated interactive
  `PtyConfig::codex` matrix passed on 2026-09-23 with `--yolo`, `xhigh` effort, direct-only
  `mcp__cs` tools, initialized disposable `CAS_ROOT`, worktree discovery fixtures, and interrupt /
  resume recovery. The typed receipt is
  `crates/cas-pty/conformance/codex-cli-0.156.0-2026-09-23.json`.
- **Locally installed:** **0.163.0** (`codex-cli 0.163.0`, checked 2026-10-17).
- **Latest stable:** **0.163.0** (2026-10-15, GitHub "Latest"), confirmed through the official
  GitHub Releases API on 2026-10-17. The stables published after the last reviewed 0.159.2 are
  **0.159.3, 0.160.0, 0.160.1, 0.161.0, 0.162.0, 0.162.1 and 0.163.0**. Their per-release notes
  are **not yet triaged** in this diary (named source gap below); 0.164.0 alphas are untracked.
- **Gap:** the installed stable is fourteen releases beyond the validated **0.156.0** pin. The
  2026-10-17 parity audit below checks installed capability (`codex features list`, `--help`,
  official docs) against Cassy's wiring; it is not a live conformance receipt.
- **Historical proof:** the complete isolated 0.156.0 matrix passed with `--yolo`, `xhigh` effort, direct-only `mcp__cs` tools,
  initialized disposable `CAS_ROOT`, worktree discovery fixtures, code-mode coexistence, and
  interrupt/resume recovery. The typed receipt records the live run and the scoped factory parity
  gate. The non-gating 0.149.1 probe also found `-c model_reasoning_effort=max` accepted by Codex
  0.149.1; Cassy supports both `Effort::XHigh` → `xhigh` and `Effort::Max` → `max`
  (cas-556a); the probe did not change either mapping. The older entries below remain a
  *triage pass* against release-note items, while the current 0.156.0 receipt validates the
  load-bearing touchpoints. (Contrast the Claude Code diary's .166/.162 entries, which were
  deep-verified for specific user questions.) The
  **0.130–0.135 block is a backfill** (lighter fidelity, consolidated) added 2026-06-30 to extend
  coverage below the original 0.136 seed floor. The **0.143–0.144.4 block is a backfill**
  (2026-07-14) catching the diary up from the previous 0.142.5 ceiling; 0.145.0 is the first
  subsequent stable tracked at release time.

## Cassy ↔ Codex touchpoints (what a release can break)

The load-bearing surface, all in `crates/cas-pty/src/pty.rs::PtyConfig::codex` unless noted:

- **`--yolo`** — approval + sandbox bypass for factory workers (Codex's analogue of Claude's
  `--dangerously-skip-permissions`). If renamed/removed/semantically narrowed, workers can't act.
  Watch any "sandbox / approval / deny-rule enforcement" changelog line.
- **`-c model_reasoning_effort=<e>`** — effort is set via a **TOML `-c` override, not a flag**
  (vocabulary: none/minimal/low/medium/high/xhigh/max). Mapped from `Effort::as_codex_config()`
  (`crates/cas-mux/src/spec.rs:45`). Any "reasoning effort" changelog line is a 👀.
- **`--config developer_instructions="..."`** — supervisor/worker role instructions are injected
  via this config key. A rename breaks role priming.
- **`--no-alt-screen`** — required for the factory mux to render Codex panes.
- **`--model <m>`** — model selection passthrough.
- **MCP config (`-c mcp_servers.*`, plus `.codex/config.toml` integration)** — factory launches
  inject the CAS stdio server through `push_codex_mcp_server_args`, including identity env,
  even without a project config file. The server is exposed as **`cs`**, e.g.
  `mcp__cs__task`, `mcp__cs__coordination` — note: `cs`, not `cas`. MCP dep bumps (e.g. rmcp)
  are 👀.
- **`.codex/skills/` + `.codex/agents/`** — the Codex mirror synced from `.claude/` by
  `cas integrate` / `cas update`. Codex "skills plumbing / malformed skills field" changes are 👀.
- **`AGENTS.md`** — Codex's workspace-instruction file (its CLAUDE.md analogue). Workers run in
  worktrees, so "AGENTS.md loading / symlinked workspace" changes are 👀.
- **`CAS_AGENT_ROLE` / `CAS_FACTORY_MODE` env** — drive the same hook-local auto-approve + jail
  exemptions as Claude workers. Cassy provisions trusted Codex `hooks.json` with
  PreToolUse and PostToolUse hooks (cas-ba048, cas-5ae8), alongside `--yolo`.

## Index

| Codex version | Headline | Cassy verdict | Pointer |
| --- | --- | --- | --- |
| 0.163.0 (installed) | 2026-10-17 parity audit: lifecycle hooks, custom agents and `codex queue` exist; Cassy wires only shell hooks | 👀 / 🔧 3.64 | this doc |
| 0.159.3–0.163.0 | Seven stables not yet triaged | ⏭ source gap | [releases](https://github.com/openai/codex/releases) |
| 0.159.2 | Windows background-process console suppression | ⏭ n/a | [release](https://github.com/openai/codex/releases/tag/rust-v0.159.2) |
| 0.159.1 | GPT-6.1 Sol default in bundled/Bedrock catalogs | ✅ / 👀 | [release](https://github.com/openai/codex/releases/tag/rust-v0.159.1) |
| 0.159.0 | Opt-in instant interrupt · deny preservation · MCP/command process launches | 👀 / ✅ | [release](https://github.com/openai/codex/releases/tag/rust-v0.159.0) |
| 0.158.0 | MCP OAuth client secrets · elevated stdin approval · sandbox/command lifecycle | 👀 / ✅ | [release](https://github.com/openai/codex/releases/tag/rust-v0.158.0) |
| 0.157.1 | Upstream cannot determine release highlights | ⏭ source gap | [release](https://github.com/openai/codex/releases/tag/rust-v0.157.1) |
| 0.157.0 | GPT-6 Sol/Luna · automatic background server · tmux/network policy | 👀 / ✅ | [release](https://github.com/openai/codex/releases/tag/rust-v0.157.0) |
| 0.156.1 | GPT-6 Sol/Luna picker and rate-limit recommendation | ✅ no action | [release](https://github.com/openai/codex/releases/tag/rust-v0.156.1) |
| 0.156.0 | **Fullscreen TUI/voice/usage · worktrees default · MCP credential recovery · sandbox hardening** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.156.0) · receipt |
| 0.155.0 | **Voice · daemon recovery/update · MCP Touch ID/OAuth status · sandbox hardening** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.155.0) · receipt |
| 0.154.0 | **Worktrees · inline questions · plugin/skill refresh · MCP OAuth coordination · trust-gated startup** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.154.0) · receipt |
| 0.153.0 | **MCP approval scoping · app-server reconnect · full-access Guardian behavior · context-management config** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.153.0) · receipt |
| 0.152.0 | **MCP naming/output limits · cache refresh and resume · planning default** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.152.0) · receipt |
| 0.151.0 | **Optional MCP startup grace · MCP result extensions · model-aware effort fallback · sandbox paths** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.151.0) · receipt |
| 0.150.0 | **Task mentions · interrupt hooks · AGENTS trust · required/remote MCP · sandbox hardening** | 🟢 validated | [release](https://github.com/openai/codex/releases/tag/rust-v0.150.0) · receipt |
| 0.149.1 | Patch release with no release-note body · full factory matrix passed | 🟢 validated | receipt |
| 0.149.0 | **`codex agents` dashboard · SDK config/`max`+`ultra` effort · rmcp 3.1.2 · MCP hooks** | 🟢 validated | receipt |
| 0.148.0 | **Async/MCP hooks** · MCP recovery and handler reuse · skills-loader churn · fail-closed sandbox | 🟢 validated | receipt |
| 0.147.0 | MCP 2026-07-28 discovery/non-blocking startup · Agent Plugins · trust/approval hardening | 🟢 validated | receipt |
| 0.146.1 | Safer cyber-model auto-review defaults | ✅ no action | this doc |
| 0.146.0 | **Live MCP refresh/reconnect** · executor skills and Agent Plugins · approval-state preservation | 🔧 validated/fix shipped | receipt + cas-8c80 |
| 0.145.0 | **Multi-agent V2 stable** · broader `/import` · MCP startup hardening · concurrent skill discovery · approval tightening | 👀 watch | this doc |
| 0.144.1–.4 | Installer/code-mode reliability · Guardian auto-review prompt revert · two empty patch releases | ✅ no action | this doc |
| 0.144.0 | **`writes` app-approval mode** · MCP auth elicitation default · plugin skill-loading perf · Ultra+multi-agent usage warn | 👀 watch | this doc |
| 0.143.0 | **`max` first-class reasoning effort** · MCP tool search by default · rmcp 1.8.0 · AGENTS.md env-reactive + skills/delegation · sandbox profile flag rename | 👀 watch | this doc |
| 0.142.5 | Single backport: WebSocket request payloads no longer written to trace logs | ✅ no action | this doc |
| 0.142.0–.4 | **Rollout token budgets (turns abort when exhausted)** · env-scoped command/network approvals · AGENTS.md from foreign envs · `SkillsManager→SkillsService` + skill-frontmatter repair | 👀 watch | this doc |
| 0.141.0 | **Hook trust bypass persists through `codex exec`; blocking PostToolUse rejects code-mode** · per-thread plugin stdio MCP activation · MCP tool timeout→300s | 👀 watch | this doc |
| 0.140.0 | **`/import` Claude Code setup/config/chats** · corrupted-SQLite auto-recover · encrypted MCP-OAuth secret storage · hooks.json unsupported-field warnings | 👀 watch | this doc |
| 0.139.0 | Sandbox preserves approval/escalation + proxy-only net · `oneOf`/`allOf` in tool schemas · `-P` profile alias · multi-agent v2 `interrupt_agent` | 👀 watch | this doc |
| 0.138.0 | Effort-order-from-model, skills→extension bridge, AGENTS.md symlink fix, multi-agent v2 catalog | 👀 watch | this doc |
| 0.137.0 | Skills plumbing → dedicated crates, malformed-skills-as-warning, permission env identity, multi-agent v2 | 👀 watch | this doc |
| 0.136.0 | deny-read enforced in approval-bypass paths, rmcp 1.7.0, command-safety hardening | 👀 watch | this doc |
| 0.130.0–0.135.0 | **Backfill (consolidated):** `--profile` becomes primary + legacy profile configs rejected · subagent identity in hook inputs · AGENTS.md invalid-UTF-8 warns-not-drops · MCP `$ref`/`$defs` + readOnlyHint concurrency · memory→dedicated SQLite | 👀 / ✅ | this doc |

---

## Entries

### 2026-10-17 — installed 0.163.0 parity audit (not a release entry)

Audited 2026-10-17 against installed `codex-cli 0.163.0`, `codex features list`, `codex --help`
and the official docs [Hooks](https://learn.chatgpt.com/docs/hooks),
[Subagents / custom agents](https://learn.chatgpt.com/docs/agent-configuration/subagents) and
[Custom prompts](https://developers.openai.com/codex/custom-prompts). Nothing here was run live.

- **Lifecycle hooks are a stable Codex capability** (`hooks stable true`). The documented events
  include `SessionStart`, `Stop` (with a continuation decision), `UserPromptSubmit`,
  `Pre/PostCompact`, `SubagentStart/Stop`, `SessionEnd` and `Interrupt`, with `command` and
  `mcp_tool` handlers. Cassy wires only `PreToolUse` (Bash, apply_patch) and `PostToolUse` (Bash),
  and those do run: Codex rollouts record "Command blocked by PreToolUse hook". Cassy guidance that
  says Codex has no session hooks is stale. → 🔧 **fix in 3.64**: lifecycle wiring and hook trust (cas-d0fe, GH #1280).
- **Native canary, 2026-10-17 21:13Z (isolated, cas-d0fe):** on installed 0.163.0 a
  `SessionStart` hook's context was consumed by the model, and a `PreToolUse` matcher fired for an
  MCP tool call before approval. Not exercised: `Stop` re-entry and MCP tool execution after the
  hook; the untrusted-hook control was ambiguous.
- **MCP tool guard in Cassy's current default:** that canary proves Codex *can* hook MCP calls,
  but Cassy's generated Codex hooks match only shell tools (Bash, apply_patch), so today's default
  wiring does not cover MCP calls. → 🔧 **3.64** with the lifecycle wiring (cas-d0fe).
- **Custom agents exist:** TOML files under `~/.codex/agents/` or `.codex/agents/`
  (`name`, `description`, `developer_instructions`), `/subagents` in the CLI, and
  `multi_agent stable true`. Cassy ships no Codex agents and still declares
  `supports_subagents: false` (and `supports_hooks: false`) for Codex. That flag also decides
  whether task/epic verification is required, so changing it is a behaviour change, not a doc
  fix. Correction to the touchpoint above: Cassy does **not** mirror `.md` agents to
  `.codex/agents/`. → 🔧 **3.64**: backend capability flags and native Codex roles (cas-6c54); a
  Codex verifier agent is unexercised until then.
- **`codex queue --thread <id> --message <text>`** queues a message into an existing session via
  the app-server daemon. Cassy delivers to Codex panes by PTY bracketed paste instead. This is a
  candidate for reliable turn admission; it is **not** established as the cause of any missed
  wake. → 🔧 **3.64 investigation**: native queue delivery (cas-353b).
- **Finish command:** the wrap-up now runs on Codex as a supported skill, `$finish`, from
  `~/.agents/skills/finish`. The original custom prompt (`/prompts:finish`, deprecated by Codex in
  favour of skills) is kept in the current Codex homes on this host. → ✅.
- **Unchanged:** skills mirror, `cs` MCP key, effort mapping and `--yolo` launch. `memories` is
  stable but off by default, and Cassy does not use it. → ✅.

Source gap: release notes for 0.159.3, 0.160.0, 0.160.1, 0.161.0, 0.162.0, 0.162.1 and 0.163.0
are not yet reviewed here; the official-docs and release-window research (cas-9ca1) feeds a
follow-up diary entry. None of this is a 3.63 dependency.

### 0.159.2 — Windows background-process console suppression

Reviewed 2026-09-30. Source: official
[`rust-v0.159.2 release`](https://github.com/openai/codex/releases/tag/rust-v0.159.2)
(published 2026-09-29).

- **Windows background processes and sandbox commands no longer flash console windows.**
  → ⏭ **n/a** to Cassy's Unix PTY launch. The patch publishes no flag, hook, MCP-discovery,
  effort, or inherited-env change; it does not constitute a fresh Cassy validation receipt.

### 0.159.1 — GPT-6.1 Sol catalog default

Reviewed 2026-09-30. Source: official
[`rust-v0.159.1 release`](https://github.com/openai/codex/releases/tag/rust-v0.159.1)
(published 2026-09-29).

- **GPT-6.1 Sol becomes the bundled and Bedrock catalog default.** → ✅ **no launch change /
  👀 model-default watch.** `PtyConfig::codex` passes `--model` when a model is selected and
  otherwise inherits the host default. This sweep records that drift without changing Cassy's
  model registry or claiming the 0.156.0 receipt covers the new model.

### 0.159.0 — opt-in instant interrupt · deny preservation · process launches

Reviewed 2026-09-30. Source: official
[`rust-v0.159.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.159.0)
(published 2026-09-29).

- **Opt-in `instant_interrupt` steers model responses and long code-mode calls on new input.**
  → 👀 **watch — interrupt/resume.** Cassy does not set this feature in `PtyConfig::codex`;
  the new option does not establish compatibility for Cassy's PTY urgent-message path.
  Retain the 0.156.0 pin until a fresh installed-version redirect matrix passes.
- **Approved commands retain explicit filesystem denials, `.aws` gets default protection under
  writable roots, and macOS/remote proxy sandbox access is repaired.** → 👀 **watch —
  `--yolo`/sandbox policy.** Approval bypass is not proof that configured denies disappear;
  review the effective policy in the next live matrix. No Cassy breakage was reproduced here.
- **Windows MCP/code-mode/piped launches hide console windows and restrictive launchers gain
  embedded fallback.** → ✅ **no Unix launch change.** The notes do not rename the `cs`
  server, spawn-injected `mcp_servers.*.env`, `developer_instructions`, or reasoning-effort key.
  Welcome screens, Mermaid, draft/voice UI and app-server pagination are ⏭ **n/a**; removal
  of prompt suggestions and the bundled `plugin-creator` skill does not remove Cassy's mirrors.

### 0.158.0 — MCP OAuth client secrets · elevated stdin approval · sandbox lifecycle

Reviewed 2026-09-30. Source: official
[`rust-v0.158.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.158.0)
(published 2026-09-28).

- **MCP accepts pre-registered OAuth client secrets and exec-server WebSockets can require
  bearer auth.** → ✅ **no action.** Cassy's injected `cs` is local stdio; its identity uses
  `mcp_servers.*.env`, not remote OAuth or exec-server bearer credentials.
- **Elevated commands default to terminal-input approval; runtime-only grants avoid extra
  review. Approval reviews retry after new user input.** → 👀 **watch — unattended stdin /
  `--yolo`.** These notes do not prove whether every Cassy-launched command avoids a prompt.
  The new installed-version matrix must exercise command input and a busy-turn redirect;
  no approval setting or launch flag is changed in this docs-only sweep.
- **Linux nested writable roots and Git metadata isolation are repaired; macOS path aliases
  honor existing permissions, and command completion includes early output/launch failure.**
  → 👀 / 🟢 **sandbox watch / host lifecycle win.** Linked worktrees and command outcomes
  matter to Cassy's cwd/liveness evidence; keep their compatibility unvalidated beyond 0.156.0.
- **The detailed upstream changelog also changes command-hook spawning, shell environment
  snapshots, MCP handler reuse/tool identities, and configurable schema budgets.** → 👀
  **watch — hooks, env and discovery.** Cassy's trusted PreToolUse/PostToolUse hooks, inherited
  `CAS_*` identity, and direct `mcp__cs` tool discovery need the next real matrix. Clipboard,
  image-generation and Mermaid features are ⏭ **n/a** to that contract.

### 0.157.1 — official release-note source gap

Reviewed 2026-09-30. Source: official
[`rust-v0.157.1 release`](https://github.com/openai/codex/releases/tag/rust-v0.157.1)
(published 2026-09-26).

- **Upstream explicitly cannot determine release highlights: its PR index is empty and its
  tag comparison returned 404.** → ⏭ **source gap.** The published stable tag is evidence
  of a release, not of particular behavior. No Cassy verdict or compatibility is inferred.

### 0.157.0 — GPT-6 Sol/Luna · automatic background server · tmux/network policy

Reviewed 2026-09-30. Source: official
[`rust-v0.157.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.157.0)
(published 2026-09-25).

- **GPT-6 Sol/Luna and older-model migration prompts are added.** → ✅ **no launch change.**
  Cassy's explicit `--model` and TOML `model_reasoning_effort` overrides remain the integration
  seam; registry/lane decisions are separate from this diary.
- **Eligible interactive sessions automatically start a background server, with recovery for
  incompatible settings; fullscreen transcripts default on and tmux mouse behavior is fixed.**
  → 👀 **watch — PTY lifecycle.** Cassy still launches with `--no-alt-screen`; notes alone
  do not establish foreground ownership, rendering, or interrupt behavior on the new runtime.
- **Proxy routing and ongoing HTTP/WebSocket restrictions survive redirects and policy changes.**
  → ✅ **no direct MCP change.** Cassy's local stdio server does not use those transports.
  Network-policy enforcement remains a watch for commanded network work; import, voice,
  forking across apps and transcript rendering are otherwise ⏭ **n/a** to the launch contract.

### 0.156.1 — GPT-6 Sol/Luna picker and rate-limit recommendation

Reviewed 2026-09-30. Source: official
[`rust-v0.156.1 release`](https://github.com/openai/codex/releases/tag/rust-v0.156.1)
(published 2026-09-23; absent from the previous sweep).

- **The model picker offers GPT-6 Sol/Luna and recommends Luna on rate limits.** → ✅ **no
  action.** Cassy's model choice passes through `--model`, not the picker. No spawn-flag,
  MCP, hooks, effort-key, skills/AGENTS.md or env change is described by this patch's notes.

### 0.156.0 — fullscreen TUI, voice, usage analytics, and default worktrees

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.156.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.156.0)
(published 2026-09-22).

- **Fullscreen `/tui`, voice, usage analytics, themes, Mermaid/equation rendering, and daemon
  controls** are ⏭ **n/a** to the Cassy PTY launch contract. The new default worktree support is
  Codex-native session management, not Cassy's factory worktree lifecycle.
- **Streamed answers and plans survive failed or interrupted turns; MCP credentials recover through
  proxy/auth-discovery failures; and sandbox isolation gaps were closed.** → 🟢 **validated
  touchpoints: interrupt/resume, MCP (`cs`), and `--yolo`/sandbox behavior.** The fresh 0.156.0
  matrix passed these load-bearing paths; no code fix is required.

### 0.155.0 — voice, daemon recovery, MCP credential state, and sandbox hardening

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.155.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.155.0)
(published 2026-09-17).

- **Voice, live reasoning summaries, task hiding/archiving, daemon update schedules, and Bedrock
  credential sourcing** are ⏭ **n/a** to the documented Cassy PTY launch contract.
- **MCP Touch ID requests, expired-OAuth reporting/reconnect guidance, approval evidence continuity,
  and Windows/WSL sandbox escape fixes** → 🟢 **validated touchpoints: MCP (`cs`), `--yolo`, and
  interrupt/resume behavior.** Cassy's local stdio server does not use OAuth or Touch ID, but the
  current 0.156.0 matrix passed the shared client/runtime paths; no code fix is required.

### 0.154.0 — worktrees, inline questions, plugin refresh, and trust-gated startup

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.154.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.154.0)
(published 2026-09-09).

- **Codex-native `--worktree`/`/worktree`, inline questions, Windows daemon sharing, and TUI
  presentation changes** are ⏭ **n/a** to Cassy's `PtyConfig::codex` flags and factory-owned
  worktrees.
- **Existing sessions refresh plugin tools, skills, and hooks; MCP OAuth refresh is coordinated;
  workspace helpers wait for trust; and resumed/forked sessions preserve permissions.** → 🟢
  **validated touchpoints: `.codex/skills/` + `.codex/agents/`, MCP (`cs`), `AGENTS.md`, and
  `--yolo`.** The current 0.156.0 matrix passed these shared paths; no code fix is required.

### 0.153.0 — MCP approval scoping, app-server reconnect, and context configuration

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.153.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.153.0)
(published 2026-09-03).

- **Vim undo/redo, plugin marketplace commands, recap controls, TUI history, usage warnings, and
  context-management configuration** are ⏭ **n/a** to the Cassy PTY launch contract.
- **TUI/app-server reconnect, Full Access approval behavior, Guardian history continuity, and
  remembered MCP approval scoping/relative executable paths** → 🟢 **validated touchpoints:
  `--yolo`, MCP (`cs`), and interrupt/resume.** No documented Cassy flag or
  `developer_instructions` rename is present, and the current 0.156.0 matrix passed the launch
  contract.

### 0.152.0 — MCP naming and output limits, cache refresh, and resume fixes

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.152.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.152.0)
(published 2026-09-01).

- **Draft search, rate-limit actions, credential-refresh progress, shell-command timeout settings,
  Vim behavior, and planning's disabled-by-default configuration** are ⏭ **n/a** to Cassy's launch
  contract.
- **MCP server-name punctuation, per-tool output limits, cache-refresh availability, refreshed auth
  headers, and resumed working-directory restoration** → 🟢 **validated touchpoints: MCP (`cs`),
  `.codex/config.toml`, `AGENTS.md`, and interrupt/resume.** Existing `mcp__cs__*` names require no
  change; the current 0.156.0 matrix passed the client path.

### 0.151.0 — optional MCP startup grace, result extensions, and model-aware effort fallback

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.151.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.151.0)
(published 2026-08-29).

- **Optional-MCP discovery grace, extensions that inspect/replace tool results, and per-repository
  plugin catalogs** → 🟢 **validated touchpoints: MCP (`cs`) and `.codex/skills/` +
  `.codex/agents/`.** The local required stdio server and Cassy mirror are outside the new
  optional/plugin paths; the current 0.156.0 matrix passed their shared catalog path.
- **Restored permission profiles, model-aware tool/reasoning selection, executor-aware sandbox
  paths, and structured MCP errors** → 🟢 **validated touchpoints: `--yolo`, `-c
  model_reasoning_effort=<e>`, MCP (`cs`), and `AGENTS.md`.** No code change is required after the
  current 0.156.0 matrix passed.

### 0.150.0 — interrupt hooks, AGENTS trust, required MCP, and sandbox hardening

Reviewed 2026-09-23. Triage pass vs touchpoints. Source: official
[`rust-v0.150.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.150.0)
(published 2026-08-26).

- **Codex task mentions, `/copy`, generated TUI titles, clickable links, Vim shortcuts, and
  Bedrock compaction behavior** are ⏭ **n/a** to the Cassy PTY launch contract.
- **Interrupt hooks can invoke commands/MCP handlers; untrusted projects no longer supply project
  `AGENTS.md`; required/remote MCP startup and bearer-token lookup changed; and sandbox/permission
  enforcement was hardened.** → 🟢 **validated touchpoints: interrupt/resume, MCP (`cs`),
  `AGENTS.md`, `CAS_AGENT_ROLE`/`CAS_FACTORY_MODE`, and `--yolo`.** The current 0.156.0 matrix
  passed these shared paths; no standalone Cassy code fix is required.

### 0.149.1 — patch release with no release-note body

Reviewed 2026-08-25. The official release has no user-facing release-note body or changelog items:
[`rust-v0.149.1 release`](https://github.com/openai/codex/releases/tag/rust-v0.149.1)
(published 2026-08-24).

- **No release-note changes are documented.** → ✅ **no action** for the patch itself. The full
  0.149.1 factory matrix below passed, so this patch is now included in the validated 0.149.1 pin.
- **Factory contract validation:** 🟢 **passed**. The isolated production run recorded
  `--yolo` approval bypass, `xhigh` effort, `--config developer_instructions` delivery,
  `mcp__cs__task` / `mcp__cs__coordination` root and follow-up calls, code-mode coexistence,
  `AGENTS.md` + `.codex/skills` + `.codex/agents` discovery, inherited CAS identity/env, and
  interrupt/resume liveness. Receipt:
  `crates/cas-pty/conformance/codex-cli-0.149.1-2026-08-25.json`.
- **Non-gating effort probe:** `-c model_reasoning_effort=max` was accepted by 0.149.1
  (`codex -c model_reasoning_effort=max --version` exited 0). Cassy does not map `max` here; the
  existing `Effort::XHigh` → `xhigh` implementation remains unchanged.

### 0.149.0 — agents dashboard, MCP 3.1.2, and SDK effort/config expansion

Reviewed 2026-08-25. Triage pass vs touchpoints. Source: official
[`rust-v0.149.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.149.0)
(published 2026-08-20).

- **The interactive `codex agents` dashboard and tighter sub-agent routing/approval notifications**
  add a native agent-management surface. → 🟢 **validated touchpoints: `.codex/agents/`, `--model`,
  `model_reasoning_effort`, and factory role behavior.** Cassy factory orchestration does not rely on
  Codex-native sub-agents, so no integration change is required. The 0.149.1 matrix kept native
  delegation out of the contract and confirmed that the root worker receives Cassy's
  `developer_instructions` and configured model/effort overrides without a native agent default
  shadowing them.
- **SDKs now accept exact CLI config overrides and `max`/`ultra` reasoning effort; the release also
  restores permission profiles across resumed and forked threads.** → 🟢 **validated touchpoints: `-c
  model_reasoning_effort=<e>`, `--config developer_instructions="..."`, and `--yolo`.** Cassy
  mapped `Effort::XHigh` to `xhigh` at review time and launches workers with `--yolo`; these notes do not
  document a CLI rename or changed `developer_instructions` key. The 0.149.1 matrix confirmed
  `xhigh` remains accepted and the resumed factory session keeps non-interactive bypass rather than
  restoring an interactive profile.
- **Codex updates rmcp to 3.1.2, enables MCP tool hooks, routes hook MCP calls through current
  connections, scopes MCP resources, and raises the MCP tool-name limit.** → 🟢 **validated touchpoint: MCP
  (`cs`) and `.codex/config.toml`.** This is a substantial MCP client/protocol churn point. The
  0.149.1 matrix confirmed direct `mcp__cs__*` discovery, resource origin handling, and the no-OAuth
  local path remain intact. Codex's MCP hook support does not replace Cassy's task/coordination
  lifecycle.
- **Environment-specific command/MCP policy, AGENTS.md filesystem checks and collaboration refreshes,
  plugin and skill-selection changes, and sandbox hardening** are → 🟢 **validated touchpoints: `AGENTS.md`,
  `.codex/skills/`, `CAS_AGENT_ROLE`/`CAS_FACTORY_MODE`, and `--yolo`.** The 0.149.1 matrix loaded
  the Cassy instruction and skill mirrors from the isolated worktree, and the factory launch remained
  non-interactive. The TUI
  dashboard, working-directory commands, queue command, Vim editing, doctor diagnostics, realtime
  transport, and Windows scrollback are ⏭ **n/a** to the Cassy PTY launch contract. **Source gaps:**
  none for the stable release; the complete 0.149.1 matrix passed these touchpoints, so no new
  Cassy task is required until a future upgrade validation produces a concrete failure.

### 0.148.0 — async MCP hooks, recovery, skills-loader churn, and fail-closed sandboxing

Reviewed 2026-08-25. Triage pass vs touchpoints. Source: official
[`rust-v0.148.0 release`](https://github.com/openai/codex/releases/tag/rust-v0.148.0)
(published 2026-08-18).

- **Hooks can run commands asynchronously and invoke MCP tools; MCP handlers are reused across
  sampling steps, cached servers can start lazily, and MCP servers recover after OAuth
  reauthentication.** → 🟢 **validated touchpoint: MCP (`cs`) and `.codex/config.toml`.** Cassy does not use a
  Codex hook system for its worker contract, and its local stdio server needs no OAuth, but the
  client/runtime changes are load-bearing. The 0.149.1 matrix proved that `mcp__cs__task` and
  `mcp__cs__coordination` are discovered and callable before required lifecycle work, with no stale
  catalog, partial startup, or unintended hook-mediated call path.
- **Plugin roots, shared host skill loading, executor-local config layers, skill-resource aliases,
  skill budget/shadow-selection changes, and removal of the legacy skill loader** are → 🟢
  **validated touchpoints: `.codex/skills/` + `.codex/agents/` and `AGENTS.md`.** This is internal skills
  plumbing churn rather than a Cassy integration change. The 0.149.1 matrix confirmed the
  `cas integrate`/`cas update` mirror remains discoverable in a worktree, required worker guidance
  is not hidden by catalog pressure, and imported/plugin skills cannot shadow Cassy's authority path.
- **Resumed sessions restore persisted cwd and approval policy; sandbox restrictions fail closed for
  denied or unreadable paths on Linux and Windows.** → 🟢 **validated touchpoints: `--yolo`,
  `CAS_AGENT_ROLE`/`CAS_FACTORY_MODE`, and `AGENTS.md`.** The release notes do not rename `--yolo` or
  narrow its documented factory use, and the 0.149.1 fresh worker plus resume matrix confirmed the
  explicit bypass remains non-interactive and the worktree instruction file is still readable.
- **Temporary provider recovery, TUI startup/rendering, `/export`, `codex exec fork`, Bedrock,
  usage display, and skill-creator documentation** are ⏭ **n/a** to the Cassy PTY launch contract.
  The notes report no `--no-alt-screen`, `--model`, `model_reasoning_effort`, or
  `developer_instructions` contract change. **Source gaps:** none for the stable release; no new
  Cassy task is required until a future upgrade validation produces a concrete failure; the
  0.149.1 initialized-root, skill-discovery, and resume checks passed.

### 0.147.0 — MCP 2026-07-28, portable plugins, and approval/trust boundaries

Reviewed 2026-08-13. Triage pass vs touchpoints. Source: official
[`rust-v0.147.0` release](https://github.com/openai/codex/releases/tag/rust-v0.147.0)
(published 2026-08-07).

- **Codex supports the opt-in MCP 2026-07-28 protocol, paginated discovery, multi-round requests,
  cached tools before optional server startup, and non-blocking startup.** → 🟢 **validated touchpoint: MCP
  (`cs`).** These are direct client-runtime changes. The 0.149.1 matrix proved that the local stdio
  `cs` server is discovered under `mcp__cs__*`, is ready before required lifecycle calls, and never
  leaves a stale or partially paginated tool catalog.
- **Portable Agent Plugins and imported Cursor skills expand the plugin/skill sources, while host
  skill budgets and isolation were hardened.** → 🟢 **validated touchpoint: `.codex/skills/`,
  `.codex/agents/`, and `AGENTS.md`.** Cassy does not use plugins as its authority path; the 0.149.1
  matrix confirmed its synced mirror remains discoverable and cannot be shadowed by an imported or
  plugin-provided skill.
- **`--approve-for-me`, explicit trust for unfamiliar projects, managed-auth enforcement, and
  fail-closed network/plugin policy behavior change approval and sandbox boundaries.** → 🟢 **validated**
  **touchpoint: `--yolo`, `CAS_AGENT_ROLE`, and `CAS_FACTORY_MODE`.** No documented removal or
  rename affects Cassy; the 0.149.1 fresh and resumed factory matrix passed the non-interactive
  bypass and environment checks.
- **Thread organization, rendering, remote compaction, and installer/package changes** are
  ⏭ **n/a** to the Cassy PTY launch contract. **Source gaps:** none for the stable release.

### 0.146.1 — safer automatic-review defaults

Reviewed 2026-08-13. Source: official
[`rust-v0.146.1` release](https://github.com/openai/codex/releases/tag/rust-v0.146.1)
(published 2026-08-05).

- **Cyber-capable model automatic-review defaults and terminal permission explanation were made
  safer.** → ✅ **no action.** Cassy starts factory workers with the explicit `--yolo` contract;
  no CLI spelling or MCP/skill/instruction behavior changed. **Source gaps:** none.

### 0.146.0 — live MCP refresh/reconnect · executor skills and Agent Plugins · approval continuity

Reviewed 2026-07-30. Triage pass vs touchpoints. Source: official `rust-v0.146.0` release
(`gh release view rust-v0.146.0 --repo openai/codex`; published 2026-07-29).

- **Upgrade validation:** 🔧 **passed after `cas-8c80`.** Codex 0.146 code mode keeps the Cassy
  namespace top-level via
  `features.code_mode.direct_only_tool_namespaces=["mcp__cs"]`; the launch also passes `CAS_ROOT`
  explicitly to Codex's restricted MCP subprocess environment. The fresh real matrix proved root
  and follow-up `coordination`/`task` calls, code-mode `exec` coexistence, project discovery,
  model/effort/approval/cwd continuity, and interrupt/resume. The typed PASS receipt is
  `crates/cas-pty/conformance/codex-cli-0.146.0-2026-07-30.json`.

- **MCP connections and Apps tools now stay current after authentication or configuration changes,
  replace closed servers, and refresh without restarting healthy connections (#34952, #34957,
  #35028, #35144, #35146, #35151).** → 👀 **touchpoint: MCP (`cs`).** Live reconciliation should
  improve recovery for the local stdio server, but catalog/runtime refresh is load-bearing: on
  upgrade, change or explicitly refresh MCP configuration and verify `mcp__cs__task` and
  `mcp__cs__coordination` remain callable, with no stale catalog and no healthy `cs` connection
  needlessly restarted.
- **Codex can discover executor-provided skills and securely read their resources, including
  explicitly selected skills (#35184, #35198); tight context budgets retain more skills and warn
  before catalog truncation (#34732, #34738, #34997).** → 👀 **touchpoint: `.codex/skills/` +
  `.codex/agents/`.** This expands skill sources and changes budget-pressure behavior. Verify the
  Cassy-synced mirror remains discoverable in a worktree, explicit resource reads stay within the
  selected skill, and truncation warnings do not silently hide required worker guidance.
- **Agent Plugins manifests and workspace publishing are now supported, with additional marketplaces
  for Amazon Bedrock and Claude Code (#35105, #35254, #34931, #34979).** → 👀 **touchpoint:
  `.codex/skills/` + `.codex/agents/`; multi-agent behavior.** Cassy does not depend on Codex's plugin
  marketplace or native agent orchestration, so no integration change is required. On upgrade,
  confirm plugin-contributed agents/skills do not shadow the Cassy mirror or relax the Cassy
  supervisor/worker contract.
- **Approval settings and reviewer identity are preserved across interruptions, replay, imports, and
  forks (#34989, #34664, with related continuity fixes in #34839, #34777, #35524).** → 👀
  **touchpoint: `--yolo` + approval and multi-agent behavior.** Continuity is useful, but a resumed or
  forked factory session must retain the non-interactive bypass rather than restoring an unrelated
  interactive approval state; smoke interruption/resume once during upgrade validation.
- **Proxy routing now applies consistently across authentication, plugin downloads, MCP
  authorization, remote execution, WebSockets, redirects, and LM Studio (#34479, #34509, #34655,
  #34678, #35023, #35056, #35239).** → 👀 **touchpoints: MCP (`cs`) and sandbox/network behavior.**
  The local stdio `cs` server needs no proxy or OAuth, but host proxy policy must not prevent its
  startup or alter factory network access under `--yolo`.

- **2026-09-23 resolution:** Won't-do: local stdio cs needs no proxy, and the validated Linux host has no proxy policy.
- **Named/pinned/side-conversation sessions, paginated and ephemeral forks, remote Code Mode hosts,
  standalone web search for custom providers, terminal rendering, installers, macOS signing,
  enterprise update controls, and app-server performance work.** → ⏭ n/a to the documented Cassy PTY
  launch contract. The release notes report no `--yolo`, `--no-alt-screen`, `--model`,
  `model_reasoning_effort`, `developer_instructions`, or `AGENTS.md` contract change.

### 0.145.0 — multi-agent V2 stable · broader `/import` · MCP startup and skills hardening

Reviewed 2026-07-22 (diary-codex / cas-c7f9). Triage pass vs touchpoints. Source: official
`rust-v0.145.0` release (`gh release view rust-v0.145.0 --repo openai/codex`; published 2026-07-21).

- **"Stabilized the opt-in multi-agent V2 experience" with configurable sub-agent models,
  reasoning levels, concurrency, restored roles, and improved navigation (#33550, #33631, #33657,
  #33841, #34383).** → 👀 **touchpoints: `--model`, `model_reasoning_effort`, Cassy role/factory env,
  and multi-agent behavior.** Cassy factory orchestration does not rely on Codex-native sub-agents, so
  no launch change is required. On upgrade, keep native delegation opt-in and verify configured
  model/effort overrides plus `developer_instructions` still govern the root worker; otherwise a
  Codex-native role or spawn default could diverge from Cassy's supervisor/worker contract or rollout
  budget expectations.
- **`/import` now migrates Cursor and Claude Code settings, MCP servers, plugins, sessions, commands,
  and project-scoped memories (#31672, #33411, #33426, #33444).** → 👀 **touchpoints:
  `.codex/config.toml`, MCP (`cs`), `.codex/skills/`, and `AGENTS.md`.** This is an onboarding path,
  not a replacement for `cas integrate`: after any import, verify the local stdio `cs` registration,
  Cassy-synced skills/agents, and workspace instructions were preserved rather than shadowed by imported
  configuration.

- **2026-09-23 resolution:** Won't-do: import is optional; rerun cas integrate afterward to restore Cassy wiring.
- **MCP startup/auth fixes add startup timeouts, avoid blocking OAuth discovery, serialize credential
  refresh, and safely reuse tool catalogs (#32229, #32781, #32825, #33184, #33297).** → 👀
  **touchpoint: MCP (`cs`).** The local stdio server has no OAuth, and catalog reuse should improve
  startup, but a new startup timeout is directly load-bearing: smoke `mcp__cs__task` and
  `mcp__cs__coordination` on a fresh factory worker so a slow Cassy launch is not classified as failed
  and a cached catalog is not stale.
- **Skill/plugin discovery now scans concurrently and reuses inventory (#31566, #33369, #33423),
  while shared skill models moved into `codex-skills` (#34429).** → 👀 **touchpoint:
  `.codex/skills/` + `.codex/agents/`.** Internal plumbing changed again; verify the `cas integrate` /
  `cas update` mirror still enumerates both Cassy skills and agent definitions from a worktree.
- **Approval/sandbox handling tightened full-access confirmation, forced-`rm` detection, rejection
  propagation, and Windows network-proxy enforcement (#32989, #33464, #34400, #32857, #34423).** → 👀
  **touchpoint: `--yolo` + `CAS_AGENT_ROLE` / `CAS_FACTORY_MODE`.** Safety improvements are welcome,
  but confirm a factory launch still receives non-interactive full access and does not regain approval
  prompts; Windows workers should also verify proxy enforcement does not narrow expected network access.

- **2026-09-23 resolution:** Won't-do for Windows: current factory hosts and receipts are Linux, so a Windows matrix would not validate this deployment.
- **Bundled GPT-5.4 selections migrated to GPT-5.6 Terra/Luna variants (#33173), with GPT-5.6 Sol the
  Bedrock default (#32288).** → ✅ **touchpoint: `--model`.** Cassy passes the selected model through and
  does not pin these bundled defaults, so no mapping change follows from this release. The new Bedrock
  default and audio/realtime, paginated-history, visualization, TUI-rendering, installer, and packaged
  ripgrep changes are otherwise ⏭ n/a to the Cassy PTY launch contract (`--no-alt-screen` is unchanged).

### 0.144.1–.4 — installer/code-mode · Guardian review revert · empty patches

Reviewed 2026-07-14 (w-codex-diary / cas-64d6). Host is `codex-cli 0.144.4`. Consolidated: no Cassy-touchpoint
signal in the patch band after 0.144.0.

- **0.144.4 (2026-07-14):** "No user-facing changes in this patch release." → ✅ **no action.**
- **0.144.3 (2026-07-13):** Version-only release; no merged PR changes since 0.144.2. → ✅ **no action.**
- **0.144.2 (2026-07-13):** "Restored the previous Guardian auto-review policy, request format, and tool
  behavior after rolling back a prompting regression" (#32672). → ✅ **no action** for factory. Guardian
  auto-review is Codex's review product surface, not Cassy's `--yolo` worker launch path.
- **0.144.1 (2026-07-09):** Standalone-install GitHub metadata robustness + macOS code-mode host packaging
  and embedded runtime fallback when companion host binary missing (#31913). → ⏭ n/a (installer/code-mode
  packaging; Cassy factory launches `codex` via PTY, not the standalone installer path).

### 0.144.0 — `writes` app-approval · MCP auth elicitation default · skills plugin ns · Ultra concurrency warn

Reviewed 2026-07-14 (w-codex-diary / cas-64d6). Triage pass vs touchpoints. Sources: `gh release view
rust-v0.144.0 --repo openai/codex`.

- **"Added a `writes` app-approval mode that allows declared read-only actions while prompting for
  writes" (#30482).** → 👀 **touchpoint: `--yolo`/approval.** New approval-mode vocabulary on the
  app-approval axis. Cassy workers bypass via `--yolo` and do not set app-approval modes; still **verify
  on upgrade** that the new mode is not a default that reintroduces prompts under `--yolo`, and that
  any host-level defaults in `.codex/config.toml` don't pin `writes` for factory sessions.
- **"MCP tools can now request authentication interactively without an experimental opt-in"
  (#28772).** → 👀 **touchpoint: MCP (`cs`).** Auth elicitation is on by default for MCP tools that need
  it. Our `cs` server is local stdio with no OAuth, so expected impact is none — but **smoke
  `mcp__cs__*` load** after the bump in case the elicitation path changes MCP client startup ordering
  or hangs when a *second* MCP server in the same config needs auth.

- **2026-09-23 resolution:** Won't-do for a second server: cs has no OAuth; other servers' authentication is outside the Cassy launch contract.
- **"Reduced plugin skill-loading time on remote executors by resolving namespaces once per root"
  (#31348) + skill catalog/compaction parity tests.** → 👀 **touchpoint: `.codex/skills/`.** Perf/correctness
  on plugin skill discovery. Local `.codex/skills/` mirror (from `cas integrate`) should be unaffected;
  verify synced skills still list after upgrade.
- **"Selecting Ultra reasoning now warns when high multi-agent concurrency could increase usage
  quickly" (#31621).** → ✅ minor / TUI-adjacent. Cassy sets effort via `-c model_reasoning_effort=<e>`
  (vocabulary still `…|xhigh`, not "Ultra"); this is a TUI warning, not a config-key change. No Cassy
  action unless we start mapping a named "Ultra" product tier into the effort override.
- **"Windows sandbox sessions can delete files in writable roots and access the managed primary
  runtime" (#31138, #31574).** → 👀 minor **sandbox** (Windows host only). Factory `--yolo` path should
  still bypass; note for Windows workers if any.
- **2026-09-23 resolution:** Won't-do: current factory hosts and receipts are Linux, so a Windows
  matrix would not validate this deployment.
- **MCP tool snapshot reuse within a sampling request (#31292); increase tool schema compaction
  threshold (#31497); round MCP timeout durations in error messages (#31612).** → 👀 **MCP (`cs`)**
  fidelity/perf. Schema compaction threshold up is usually helpful for large `cs` tool surfaces;
  smoke a few multi-arg tools on upgrade.

- **2026-09-23 resolution:** Owned by cas-27e1: exercise complex multi-argument cs schemas.
- **Usage-limit reset-credit picker, app-server hosted auth redirects, global pnpm install detection,
  Bedrock display names, TUI paste sanitization, code-mode host defaults.** → ⏭ n/a (orthogonal to the
  Cassy launch surface).

### 0.143.0 — `max` reasoning effort · MCP tool search default · rmcp 1.8 · AGENTS.md / skills

Reviewed 2026-07-14 (w-codex-diary / cas-64d6). Triage pass vs touchpoints. Sources: `gh release view
rust-v0.143.0 --repo openai/codex`. This is the first stable after the diary's previous 0.142.5 ceiling.

- **"…first-class support for `max` reasoning effort" (#30467, #29899; Bedrock GPT-5.6 family
  #30285).** → 👀 **touchpoint: `-c model_reasoning_effort`.** Codex now treats `max` as a first-class
  effort level. At this review Cassy mapped `Effort::XHigh` → `xhigh`; cas-556a later added
  `Effort::Max` → `max`. **Verify
  on upgrade** that `xhigh` still accepts/works; if Codex deprecates `xhigh` in favor of `max` (or
  models only advertise `max`), Cassy needs a mapping update. No evidence of rename in this release —
  additive `max` support is the safer reading.
- **"MCP tools now use tool search by default" (#29486) + ChatGPT-hosted MCP session auth
  (#29733).** → 👀 **touchpoint: MCP (`cs`).** Tool *search* as the default presentation path can change
  how tools are discovered vs always-listed. **Highest-risk 0.143 item for Cassy:** confirm factory
  workers still see and invoke `mcp__cs__task` / `mcp__cs__coordination` (and the rest of the `cs`
  surface) without an extra search step that hides tools. Session-auth is for ChatGPT-hosted MCP, not
  local stdio `cs`.
- **"Update rmcp to 1.8.0" (#29634).** → 👀 **touchpoint: MCP (`cs`).** MCP client dep bump (diary
  already flags rmcp bumps). Smoke stdio MCP connect after upgrade; watch for protocol/schema
  regressions on large tool lists.
- **"core: make AGENTS.md react to environment changes" (#29810) + bounded AGENTS.md/Git root probes
  (#29870) + "allow AGENTS.md and skills to authorize delegation" (#30274).** → 👀 **touchpoint:
  AGENTS.md (+ skills).** Continuing AGENTS.md accuracy work (from 0.138/0.142). Env-reactive reload
  likely *helps* worktree workers; delegation-authorization via AGENTS.md/skills is informational for
  multi-agent v2 (Cassy doesn't drive Codex-native delegation for factory workers today). Verify worker
  role priming still lands from worktree `AGENTS.md`.
- **Skills plumbing churn:** parallelize environment skill loading (#29990), project executor skills
  through World State (#30088), load executor skills without host path conversion (#29626), user-level
  `code-review-*` skills (#30143), model-metadata skill usage instructions (#29740). → 👀 **touchpoint:
  `.codex/skills/`.** Same subsystem churn pattern as 0.137–0.142. **Verify the `cas integrate`
  mirror still loads** post-bump.
- **"cli: rename sandbox permission profile flag" (#30095) + expose permission profile to shell tools
  (#29941); rm `AskForApproval::OnFailure` (#28418).** → 👀 **touchpoint: `--yolo`/approval.** Profile
  flag rename is only a 👀 if anything in Cassy or host docs still references the old flag — workers use
  `--yolo`, not named profiles. Approval enum cleanup is internal; confirm `--yolo` still full-bypasses.
- **Rollout budget continuity:** surface budget exhaustion (#29715), rename to session budget error
  (#29744), raise token budget message limits (#29970). → 👀 carry-forward from **0.142 rollout token
  budgets** — still verify factory turns don't inherit a low default budget.
- **Remote plugins default-on, system proxy for auth/Responses, Bedrock models, `codex remote-control
  pair`, app-server env/thread APIs, Windows ConPTY.** → ⏭ n/a (plugins/proxy/Bedrock/remote; not on
  the Cassy PTY launch surface). Cancelled-review MCP-busy fix (#31189) is a minor reliability win if a
  human runs `/review` in a shared Codex, not a factory concern.

- **2026-09-23 resolution:** Won't-do: the validated Linux host has no proxy policy to exercise.

### 0.142.5 — trace-log payload redaction backport

Reviewed 2026-07-07 (patient-condor-18 / supervisor). Locally installed at review time.

- **"Prevented full Responses WebSocket request payloads from being written to trace logs"
  (#30771, sole change).** → ✅ **no action.** Privacy/hygiene backport on Codex's own trace
  logging; no Cassy touchpoint (not `--yolo`, effort, MCP, skills, or AGENTS.md). Recorded so the
  0.142.4 → 0.142.5 delta is known-empty for the pending 0.128 → 0.142 upgrade-validation
  checklist — nothing new to verify beyond the 0.142.0–.4 items.

### 0.142.0–.4 — rollout token budgets · env-scoped approvals · AGENTS.md from foreign envs · SkillsService

Reviewed 2026-06-30 (eager-leopard-33 / supervisor). Triage pass vs touchpoints. This is the version
band **currently installed locally** (`codex-cli 0.142.4`).

- **"Configurable rollout token budgets track usage across agent threads… and abort turns when
  exhausted" (#28746, #28494, #28707, #29423).** → 👀 **watch — most load-bearing item for the factory.**
  A Codex worker turn can now *abort* when a rollout token budget is exhausted. Cassy doesn't set a budget
  (so the default applies, which should be unbounded/off), but **verify on the 0.142 bump** that factory
  workers don't pick up a low default budget that kills long turns mid-task. If Codex ever defaults this
  on, Cassy needs to either raise it via `-c` or surface "turn aborted: budget" distinctly from a stall.

- **2026-09-23 resolution:** Owned by cas-2c2d: distinguish budget aborts from stalls.
- **"Command approvals scoped by execution environment" (#28738) + "network approvals scoped by
  environment" (#28899) + "Report remote sandbox denials semantically" (#29424).** → 👀 **touchpoint:
  `--yolo`/approval.** Approvals are now keyed to the exec environment. Cassy workers bypass via `--yolo`;
  confirm the env-scoping doesn't reintroduce a prompt on the bypass path for worktree/Cassy-root access.
- **"core: load AGENTS.md from foreign environments" (#28958) + remote envs preserve AGENTS.md discovery
  (#28983, #29099).** → 👀 **touchpoint: AGENTS.md.** Worker priming rides AGENTS.md in worktrees; this
  is the continuing accuracy work from 0.138. Likely *helps*; verify worker role priming still lands.
- **`SkillsManager` → `SkillsService` (#28705) + "Repair invalid skill frontmatter scalars" (#28628) +
  "Support plugin manifest path lists / multiple skill paths" (#28790).** → 👀 **touchpoint:
  `.codex/skills/`.** The skills subsystem keeps churning (started 0.137). The frontmatter-repair is
  safer for our generated `.codex/skills/*.md`, but **verify the synced mirror still loads** post-bump.
- **"App-server clients can configure multi-agent delegation as disabled / explicit-request-only /
  proactive" (#28685, #28792, #29324) + "Parent agents receive terminal subagent errors instead of
  empty success" (#28375).** → 👀 strategic (multi-agent v2; the Cassy stance remains an operator
  decision). The terminal-error propagation is a genuine reliability win if Cassy ever consumes
  Codex-native subagents.

- **2026-09-23: operator decision — ignore; Cassy keeps factory ownership and does not adopt or compete with Codex-native orchestration.**
- **Indexed web-search mode, scheduled UTC time reminders + current-time tool, `/usage` reset-credit
  redemption, plugin catalog sections.** → ⏭ n/a (orthogonal to the Cassy launch surface).

### 0.141.0 — hook trust bypass in `codex exec` · per-thread plugin stdio MCP · MCP timeout 300s

Reviewed 2026-06-30. Triage pass.

- **"Hook trust bypass now persists through `codex exec` thread start and resume, while blocking
  `PostToolUse` hooks correctly reject code-mode tool calls" (#26434, #28365).** → 👀 **note: Codex
  hooks.** Codex now has its own hooks.json + PostToolUse path. Cassy subsequently provisioned trusted Codex hooks (cas-ba048) and wired
  PostToolUse (cas-5ae8); trust-bypass and code-mode rejection now affect that path.
- **"Selected executor plugins can activate their stdio MCP servers per thread" (#27870, #27884,
  #27893…).** → 👀 **touchpoint: MCP (`cs`).** How stdio MCP servers (our `cs`) get activated is moving
  to per-thread/plugin-scoped activation. **Verify `mcp__cs__*` still loads** from `.codex/config.toml`
  on every worker thread after the bump — this is the highest-risk item in 0.141 for Cassy.
- **"`[mcp] Increase default tool timeout to 300 seconds" (#28234).** → ✅ helpful; longer ceiling for
  `cs` MCP calls (e.g. a slow `mcp__cs__search`), no downside.
- **"TUI input prompts can auto-resolve after inactivity" (#28235) + "let steer interrupt wait_agent"
  (#28341).** → 👀 minor: a `request_user_input` auto-resolution timer could auto-answer a worker's
  prompt — but `--yolo` workers shouldn't be prompting. Note in case a worker hangs on an input dialog.
- **2026-09-23 resolution:** Owned by cas-2c2d: prove idle prompts cannot auto-answer workers.
- Noise relay E2E remote transport, P-521 TLS, bounded image cache. → ⏭ n/a (remote-exec/TUI).

### 0.140.0 — `/import` from Claude Code · corrupted-SQLite auto-recover · encrypted MCP-OAuth secrets

Reviewed 2026-06-30. Triage pass.

- **"Added `/import` for selectively importing setup, project configuration, and recent chats from
  Claude Code" (#27070, #27071, #27703).** → 👀 **strategic / onboarding.** Codex can now pull a Claude
  Code setup. Interesting for the cross-harness story (Cassy supports both) and for onboarding a user who
  already has a CC config — but it imports *Codex-side* setup, not Cassy's MCP/skill wiring, so it's not a
  substitute for `cas integrate`. Flag for the onboarding-doc pass; no code action.

- **2026-09-23 resolution:** Won't-do: cross-harness import is optional onboarding, not a substitute for cas integrate.
- **"Corrupted SQLite state databases are now backed up and rebuilt automatically… including malformed
  database-directory cases" (#26859, #27719); 0.131 added fail-closed when state can't open.** → 👀
  minor. Codex's *own* state SQLite, separate from Cassy's project-local `cas.db`
  (memory `reference_cas_project_local_dbs`). Echoes the Cassy finding that a SQLite restore breaks a live
  MCP connection (memory `feedback_sqlite_restore_breaks_mcp_connection`) — different DB, same hazard
  class; no overlap expected.

- **2026-09-23 resolution:** Won't-do: Codex state is separate from Cassy's project database and has no shared restore path.
- **"Managed Amazon Bedrock API-key auth and encrypted local storage for CLI and MCP OAuth credentials"
  (#27443, #27689, #27504, #27535, #27539, #27541).** → 👀 **touchpoint: MCP (`cs`).** Encrypted secret
  namespaces for MCP OAuth. Our `cs` server is local stdio with no OAuth, so N/A in practice — but
  verify the new secret-storage path doesn't change how `.codex/config.toml` MCP entries are read.
- **"hooks.json warns on unsupported top-level fields" (#26426) + "avoid duplicate hooks.json discovery
  with profiles" (#26418).** → 👀 note (Codex hooks; see 0.141). **Typing `@` opens unified mentions for
  files/plugins/skills (#27499); removed experimental `/realtime` voice (#27801).** → ⏭ n/a.

### 0.139.0 — sandbox preserves approval/escalation · oneOf/allOf tool schemas · `-P` profile alias

Reviewed 2026-06-30. Triage pass.

- **"Sandbox execution now preserves approved escalation decisions and enforces configured proxy-only
  networking more consistently" (#24981, #27035).** → 👀 **touchpoint: `--yolo`/sandbox.** Directly on
  the bypass path — verify `--yolo` workers keep full read/exec on the worktree + Cassy root and that
  proxy-only networking (if a host sets it) doesn't block worker network access.

- **2026-09-23 resolution:** Won't-do for proxy-only hosts: no such policy exists on the validated host to test.
- **"Tool and connector input schemas now preserve `oneOf` and `allOf`, and large schemas keep more
  shallow structure when compacted" (#24118, #27084).** → 👀 **touchpoint: MCP (`cs`).** Our
  `mcp__cs__*` tool schemas pass through Codex's schema handling; richer `oneOf`/`allOf` preservation is
  a fidelity win for the Cassy tool surface. Smoke `cs` tool calls on upgrade.

- **2026-09-23 resolution:** Won't-do: the 15 current `cs` input schemas contain no `oneOf` or
  `allOf`; cas-27e1 covers multi-argument task create/show fidelity.
- **`cli: add -P sandbox permissions profile alias` (#27054); multi-agent v2 `close_agent`→
  `interrupt_agent` rename (#26994).** → ✅ no action (profile is an alias; Cassy uses `--yolo`, not
  profiles) / 👀 strategic (multi-agent v2 naming churn — informational).
- **2026-09-23: operator decision — ignore; Cassy keeps factory ownership and does not adopt or compete with Codex-native orchestration.**
- **"Exclude external tool output from memories" (#26821).** → ✅ no action; Codex's own "memories"
  concept, orthogonal to Cassy memory exposed via `cs`.

### 0.130.0–0.135.0 — backfill (consolidated, lighter fidelity)

Reviewed 2026-06-30. Added to extend coverage **below the original 0.136 seed floor** ("going back a
ways"). These versions are well behind both the 0.128 validated pin and the 0.142 install, so this is a
single consolidated triage rather than per-item entries — promote anything here to a real entry only if
an upgrade actually lands on one of these.

- **`--profile` made the primary profile selector across CLI/TUI/sandbox; legacy profile configs
  rejected through migration guidance (0.134, #23708…); managed `requirements.toml` permission profiles
  (0.133).** → 👀 **touchpoint: approval.** Cassy workers use `--yolo`, not named profiles — but if any
  Cassy-written or host `.codex` config still carries a *legacy* profile block, a 0.134+ Codex would
  reject it with a migration error. Verify no legacy profile config ships in the Cassy-managed `.codex`.
- **Subagent identity now included in hook inputs + richer extension/hook context (0.134, #23963,
  #22882); subagent start/stop lifecycle events for extensions (0.133, #22782…).** → 👀 note (Codex
  hooks/extensions); Cassy later adopted trusted Codex hooks (cas-ba048, cas-5ae8).
- **AGENTS instruction loading hardened: local global reads + warnings for invalid UTF-8 instead of
  silent drops (0.133, #23343, #23232).** → 👀 **touchpoint: AGENTS.md.** Strictly better — a malformed
  AGENTS.md now warns instead of silently dropping worker priming. The lineage of the 0.138 symlink fix
  and 0.142 foreign-env loading.
- **MCP: per-server env targeting + OAuth for streamable HTTP (0.134, #23583, #24120); `$ref`/`$defs`
  preserved + oversized schemas compacted (0.134, #23357); read-only MCP tools run concurrently with
  `readOnlyHint` (0.134, #23750); removed extra skills roots + string-keyed MCP tool maps (0.130).** →
  👀 **touchpoint: MCP (`cs`).** Schema-fidelity + concurrency improvements that the `oneOf`/`allOf`
  work (0.139) builds on; all strictly helpful to the Cassy tool surface. The "extra skills roots
  removed" (0.130) is the early signal of the skills-subsystem consolidation that runs through 0.142.

- **2026-09-23 resolution:** Won't-do: the 15 current `cs` input schemas contain no `$ref` or
  `$defs`; cas-27e1 covers multi-argument task create/show fidelity.
- **State/SQLite safety: fail-closed when local state can't open + preserve SQLite data (0.131,
  #21831…); memory runtime state moved to a dedicated SQLite DB (0.135, #24591); memory summaries
  versioned/rebuilt when stale (0.132, #23148).** → ✅ no action; Codex's own state/memory DBs, separate
  from Cassy `cas.db`. Same hazard class as the 0.140 auto-recover note, no overlap.
- **Git/worktree: "use root worktree hooks consistently, ignore repo hook/fsmonitor config in helper
  commands" (0.131, #21969, #22843).** → 👀 minor touchpoint: factory workers run in worktrees; this
  makes Codex's internal git helpers ignore repo-level hook/fsmonitor config, which is *safer* for the
  Cassy factory-commit guard (memory `factory_commit_guard_blocks_main`) — no conflict expected.

- **2026-09-23 resolution:** Won't-do: Codex git helpers do not own Cassy's commit guard, and no conflict is known.
- **`CODEX_NON_INTERACTIVE=1` install mode (0.135, #21567); bundled patched zsh helper (0.135).** → ✅
  no action; useful for scripted/CI Codex installs in an onboarding context. TUI/markdown/vim/Windows
  polish across all six → ⏭ n/a.

### 0.138.0 — reasoning-effort order · skills→extension bridge · AGENTS.md symlink fix

Reviewed 2026-06-09 (calm-crane-32 / supervisor). Triage pass vs touchpoints.

- **"Reasoning effort selection is more flexible… model-defined effort levels now flow through in
  the order advertised by the model" (#25623, #26444, #26446).** → 👀 **touchpoint: effort.** Cassy
  sets effort via `-c model_reasoning_effort=<e>` and the 0.128 comment notes Codex had no `--effort`
  flag. On the 0.128→0.138 upgrade, verify (a) the `model_reasoning_effort` TOML key still exists and
  (b) our fixed vocabulary (none…xhigh) still validates against model-advertised levels. If 0.138
  added a first-class `--effort` flag, consider switching to it.

- **2026-09-23 resolution:** Won't-do for flag migration: Codex 0.156.0 has no effort flag; the config key passed validation.
- **"Bridge host-loaded skills into the skills extension" (#26172).** → 👀 **touchpoint: `.codex/skills/`.**
  Codex is moving skills into an extension subsystem. Verify our synced `.codex/skills/*.md` still load
  on upgrade.
- **"Workspace instruction loading is more accurate for remote and symlinked workspaces, so the right
  `AGENTS.md` files are picked up" (#26205, #26465).** → 👀 **touchpoint: AGENTS.md.** Factory workers
  run in worktrees; this likely *helps* (more reliable pickup) but verify worker priming still lands.
- **"catalog multi-agent v2 config" (#26254) + multi-agent v2 work.** → 👀 **strategic.** Codex is
  building its own multi-agent orchestration, which overlaps Cassy's factory lifecycle. The operator
  has not decided Cassy's long-term stance; this remains flagged for a strategy pass.

- **2026-09-23: operator decision — ignore; Cassy keeps factory ownership and does not adopt or compete with Codex-native orchestration.**
- **Startup resilience: `/usr/bin/bash` support (#26538), OAuth-backed MCP pre-refresh (#26482).** →
  ✅ no action (strictly helpful; the bash one echoes our shell-form vs exec-form lineage).
- **`/app` desktop handoff, local-image paths to model, plugin `--json`, Bazel worktree settings,
  forked-thread titles, TUI streaming whitespace.** → ⏭ n/a (orthogonal to the Cassy surface).

### 0.137.0 — skills plumbing → dedicated crates · permission env identity · multi-agent v2

Reviewed 2026-06-09. Triage pass.

- **"Shared prompts, context fragments, and skills plumbing moved into dedicated crates/extension
  paths to reduce `codex-core` coupling" (#25151, #25953, #25959, #26106, #26122, #26167).** → 👀
  **touchpoint: `.codex/skills/`.** Internal refactor of how skills load; watch for format/location
  drift in our synced mirror across the upgrade.
- **"Plugin loading… treats malformed `skills` fields as warnings" (#25782).** → 👀 **touchpoint:
  skills.** If our generated `.codex/skills` frontmatter has a field Codex now scrutinizes, it
  degrades to a warning rather than hard-failing — safer, but verify nothing silently drops.
- **"Permission requests and approvals now carry environment identity" (#25850, #25858, #25862).** →
  👀 **touchpoint: `--yolo`/approval.** Cassy workers bypass approvals via `--yolo`; confirm the new
  env-identity carrying doesn't reintroduce a prompt on the bypass path.
- **"Multi-agent v2 keeps runtime choice with each thread… cleaner follow-up and metadata defaults
  for spawned agents" (#25266, #25636, …).** → 👀 strategic (see 0.138 note).
- **2026-09-23: operator decision — ignore; Cassy keeps factory ownership and does not adopt or compete with Codex-native orchestration.**
- **"Moved repo review rules and contributor conventions into `AGENTS.md`" (#25682).** → ✅ no action
  (Codex repo's own convention; informs that AGENTS.md is the live instruction surface).
- **F13–F24 keybindings, enterprise credit limits, remote-control pairing, ChatGPT-auth, SQLite
  startup, Python SDK.** → ⏭ n/a.

### 0.136.0 — deny-read enforced in approval-bypass paths · rmcp 1.7.0 · command-safety hardening

Reviewed 2026-06-09. Triage pass.

- **"`deny` read rules stay enforced for safe-command and approval-bypass paths" (#22729, #19880,
  #23943).** → 👀 **touchpoint: `--yolo`.** Most relevant item in the seed: deny-read rules now hold
  even on approval-bypass paths. Verify our `--yolo` workers can still read everything they need (no
  default deny-read that blocks worktree/Cassy-root access). Low risk but directly on the bypass path.
- **"Updated MCP dependencies to `rmcp` 1.7.0" (#24763).** → 👀 **touchpoint: MCP (`cs`).** Protocol
  is stable, but a Codex-side MCP client bump is worth a smoke test of `mcp__cs__*` tool calls on
  upgrade.
- **"Command-safety hardening: `/diff` won't run repo Git helpers/hooks; reject browser-origin
  exec-server websocket; no PowerShell parser exec on non-Windows" (#24954, #24946, #24947).** → ✅
  no action (security hardening; doesn't touch our launch surface).
- **"Move memories root setup out of core config" (#24758).** → 👀 minor — Codex has its own
  "memories" concept; confirm no collision with how Cassy presents memory via MCP. Likely orthogonal.
- **2026-09-23 resolution:** Won't-do: Codex memories and Cassy MCP memory have separate stores and tool names.
- **`/archive` + `codex archive`, OSC 8 TUI links, Windows sandbox elevated setup, Bedrock region
  fallback, image-gen extension.** → ⏭ n/a.

---

## Backlog of opportunities (not required, tracked)

- **Effort flag migration:** if a stable Codex ships a first-class `--effort`, replace the
  `-c model_reasoning_effort=` TOML override (cleaner, version-stable). See 0.138 entry.

- **2026-09-23 resolution:** Won't-do: Codex 0.156.0 has no effort flag; keep the validated TOML override.
- **Multi-agent v2 strategic posture:** decide Cassy's stance toward Codex's native multi-agent
  orchestration (mirror of the Claude Code Workflow/Agent-Teams fork). See 0.137/0.138 entries.

- **2026-09-23: operator decision — ignore; Cassy keeps factory ownership and does not adopt or compete with Codex-native orchestration.**
- **Future upgrade validation:** rerun the typed 0.146 matrix (effort key, skills/agents and
  AGENTS.md discovery, `--yolo`, direct `cs` MCP calls alongside code mode, interruption, and
  rollout-budget continuity) before advancing the validated pin.
- **Codex hooks adoption:** Codex has hooks.json + PostToolUse with trust-bypass
  semantics (0.140/0.141); Cassy adopted trusted PreToolUse and PostToolUse hooks
  in cas-ba048 and cas-5ae8.
