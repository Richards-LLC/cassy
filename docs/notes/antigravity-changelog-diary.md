# Antigravity CLI Changelog Diary — Cassy Response Ledger

A living, **newest-first** ledger of Google Antigravity CLI (`agy`) releases and how Cassy
should respond to each. Sibling to `claude-code-changelog-diary.md`,
`codex-changelog-diary.md` and `grok-changelog-diary.md`.

**Antigravity is not a Cassy harness yet.** There is no `cli=` value, no `PtyConfig`, no
spawn args and no conformance receipt for it (a repo search on 2026-12-07 finds no Antigravity
code outside one ideation note). EPIC cas-df8e adds install, `update-ai` and subscription usage
(cas-14cc). So this diary differs from its siblings in one way: a verdict here is a **design
input** for that integration, not a response to a shipped Cassy change. 👀 means "the
integration must account for this", not "verify on upgrade".

The CLI (`agy`) is the only surface Cassy would drive. The Antigravity App (2.x), IDE
(standalone 2.x plus editor extensions) and Python SDK ship on their own versions, listed under
[Version status](#version-status) and not tracked per release.

CLI release notes live on the GitHub **releases page** of `google-antigravity/antigravity-cli`.
Every tag is a plain `X.Y.Z` stable; there are no pre-releases and no `CHANGELOG.md`.

## How to update

When a new `agy` ships (about one release every day or two):

1. Pull releases: `gh release list -R google-antigravity/antigravity-cli --limit 15`.
2. Read notes: `gh release view <X.Y.Z> -R google-antigravity/antigravity-cli --json body --jq .body`
3. Verdict only the items that touch the **touchpoints** below. Most items (Remote Control
   browser view, voice, themes, plugins marketplace, swarm UI, Windows, enterprise gateway) are
   orthogonal. Give an unremarkable release no entry; fold it into a range row.
4. Add a newest-first entry + index row. File a Cassy task only when work is actually required.
5. **Version gap matters:** keep **validated pin** vs **locally installed** vs **latest** honest.
   The pin is "none" until a typed conformance receipt exists.
6. After the diary update merges, the shared **#cas-internal** harness thread follows
   [the release Slack rubric](../RELEASE_SLACK_RUBRIC.md). That rubric names the Claude, Codex
   and Grok diaries only, so an Antigravity reply is a rubric change, not a diary edit.

**Verdict legend:** ✅ no action · 🟢 already covered · 👀 watch (design input for the
Antigravity integration) · 🔧 fix shipped · 🏗 EPIC · ⏭ n/a

## Version status

- **Cassy validated against:** **none.** No launch config, receipt or live run exists.
- **Locally installed:** **none.** `agy` is not on `PATH` and `~/.gemini/antigravity-cli` does
  not exist on this host (checked 2026-12-07). Every claim in this diary is therefore from
  release notes and official docs; nothing was run live.
- **Latest stable:** **1.5.25** (2026-12-05, GitHub "Latest"). The GitHub page lists **106**
  releases, **1.0.4** (2026-06-01) through 1.5.25; 1.0.4 is the oldest tag on it, so it is
  this diary's **seed floor**. The official
  [download page](https://antigravity.google/download/) still advertises CLI **1.5.16**, nine
  releases behind GitHub; trust GitHub.
- **Other surfaces (2026-12-07):** Antigravity App **2.38.0** (2026-12-03), Antigravity IDE
  **2.10.0**, Python SDK **0.1.24**, VS Code extension 1.14.0, JetBrains/Zed/Xcode 1.5.0.
- **Method and gaps:** every one of the 106 release bodies was fetched and swept by keyword
  (hooks, ACP, MCP, rules/AGENTS.md, update, usage/quota, headless/print mode, permissions,
  sessions/paths, env vars, TUI input); the matching lines were read, not every line of every
  note. The
  [docs changelog](https://antigravity.google/docs/changelog/) comes back from Exa capped at
  15 000 characters, so only App **2.36.0–2.38.0** were readable; its CLI, IDE and SDK sections
  were not read. Field names of `agy usage --json` are not documented on the pages read.

## Cassy ↔ Antigravity touchpoints (what a release can break)

Nothing below is wired yet; this is the surface an `agy` harness would have to hold. Items marked
*(docs)* come from official docs or the reference page, *(notes)* from release notes. Re-verify
on a live `agy` before any of it becomes code.

### Headless and structured drivers

- **`agy -p "<prompt>"`** (aliases `--print`, `--prompt`) with
  **`--output-format stream-json`** and **`--input-format stream-json`** *(docs; 1.1.8, 1.1.15)*.
  Stream = one `init` event (`cwd`, `tools`, `permission_mode`), `step_update` events
  (`step_type`: `user_input`, `agent_response`, `tool`, `checkpoint`; `tool_info`,
  `subagent_info`, per-step `usage`) and one `result` event per turn (`conversation_id`,
  `status`, `usage`, and since 1.4.11 `finished_reason`). Response on stdout, diagnostics on
  stderr. `--json-schema` constrains the `result`.
- **Exit codes and errors** *(notes)*: a failed request exits non-zero (1.1.1); partial response
  then model error, or `--print-timeout` expiry, exits **3** with an `AGY_ERROR: {...}` JSON
  line on stderr (1.2.6, 1.2.10, 1.5.0); a bad `--json-schema` (1.2.14), an unknown `--agent` (1.3.4)
  and, since 1.5.20, an unknown `--conversation` ID now fail instead of falling back to a
  default or a new conversation with exit 0; `/usage` and the remote flags under `GEMINI_API_KEY` exit **2** (1.5.11, 1.5.12). Default
  print timeout is unlimited since 1.2.6.
- **`agy acp`** (1.5.0): Agent Client Protocol server over stdio, an alternative to scraping the
  TUI. Modes `default`, `accept-edits`, `plan`, `auto` (1.5.4); `session/cancel`,
  `session/resume`, `session/fork` (1.5.23); `autoReview` metadata on permission requests
  (1.5.25); unknown sessions return `-32002`. Whether Cassy drives a PTY, `-p` or ACP is an
  open integration decision, not settled here.
- **Resume:** `--conversation <id>` / `-r` / `--resume <id>` (1.5.16), `-c` / `--continue`
  (falls back to the newest non-empty conversation in the workspace since 1.2.1). There is
  **no `--session-id`** in the flag table: `agy` mints the conversation UUID itself, so Cassy
  must read it back from `init`/`result`, hook input (`conversationId`) or MCP metadata
  (below) rather than inject it as it does for Claude and Grok.

### Permissions and launch flags

- **`--dangerously-skip-permissions`** *(docs)* is the bypass analogue (`permission_mode`
  `always-proceed`), and its meaning keeps narrowing: it stopped auto-approving `/plan` plans
  (1.3.2), blocks system-denylist commands, and in `-p` denies actions an enterprise admin
  requires reviewed (both 1.5.2). Treat any "permission" line as 👀.
- **`--mode default|accept-edits|plan|auto`**. `auto` needs the terminal sandbox and is not
  offered to business or enterprise accounts. Since **1.5.7 the default `Agent Mode` is Auto**,
  including headless `-p`, wherever Auto is available.
- Without a bypass flag, `-p` soft-denies tools needing approval and reports `denied_actions`
  (1.1.3, 1.1.27) instead of hanging.
- **`--model`**, **`--effort`** (`low` through `max`, per model), **`--agent`**, **`--add-dir`**,
  **`--sandbox`**, **`--settings`** *(notes only; absent from the flag table)*. `--model` and
  `--effort` were silently ignored until **1.1.10**.
- **Terminal sandbox:** on Linux it needs unprivileged user namespaces (an AppArmor restriction
  disables it, 1.5.19); it makes `.git` read-only (1.1.10) and blocks `~/.config` (1.5.10).
  Keep workers off `--sandbox` and `--mode auto` until a live run proves commits and Cassy config
  reads still work.

### Instructions, rules and skills

- **No per-launch system-prompt or rules flag** is in the flag table (the Codex
  `developer_instructions` and Grok `--rules` analogues). Role priming would ride one of:
  `AGENTS.md` / `GEMINI.md` in the worktree, rule files under `.agents/`, a markdown custom agent
  chosen with `--agent`, a `SessionStart` hook, or the `-p` prompt itself.
- **`AGENTS.md` and `GEMINI.md`** *(notes)*: workspace files and global
  `~/.gemini/{GEMINI,AGENTS}.md` (also under `~/.gemini/config/`); they explicitly override
  earlier built-in instructions since 1.4.4. Standalone files read optional YAML frontmatter
  `description`/`summary` (1.5.23) so large rule sets list as pointers.
- **Rule budget:** user and workspace rules get a dedicated 20 000-token budget; over-budget
  rules are cut or listed by path (1.2.7). Truncation evicts global `~/.gemini` entries before
  workspace ones (1.5.24), so a worktree `AGENTS.md` outranks global rules.
- **Manifests and skills:** `rules.json`, `skills.json`, `agents.json`, `plugins.json` in every
  `.agents/` directory between the working directory and the project root (1.2.16);
  `.agents/skills/`, `.agents/agents/`; user-global skills in `~/.agents/skills` (1.5.16).
  Directory entries load one level deep only (1.2.10). Cassy's `.claude/` skill mirror would
  need an `.agents/` equivalent.
- **Workspace trust:** `<workspace>/.agents/hooks.json` loads only after the folder is trusted
  (1.1.1), and `.agents/plugins.json` / `skills.json` may only load from inside the workspace
  (1.5.2). A fresh worktree is an untrusted folder; how an unattended worker pre-trusts it is
  **unverified**.

### MCP

- **Config:** global `~/.gemini/config/mcp_config.json`, workspace `<ws>/.agents/mcp_config.json`
  *(docs)*; on a name collision the already-running server keeps the name. `agy mcp add|remove|
  list|enable|disable` edits the global file (1.1.16). Comments and trailing commas parse
  (1.1.24); `serverUrl`/`url` for Streamable HTTP, legacy SSE is unsupported. **No per-launch
  override flag** (compare Codex `-c mcp_servers.*`); Cassy must write the config file or use
  `agy mcp add`.
- **Tool naming and loading:** MCP tools are lazy by default, reached through a
  `call_mcp_tool` meta-tool; eager tools (`"eager": true` in config, or a server marking a tool
  `_meta: {"antigravity/alwaysLoad": true}` since 1.3.3) appear directly as
  `mcp_<server>_<tool>` (the docs print the pattern with the placeholders stripped; confirm on a
  live `agy`). Worker prompts must keep that prefix honest, and `cas serve` can opt its own tools
  in with `alwaysLoad`. Plugin tool names, prefix included, are capped at 64 characters
  (1.5.25 validation).
- **Identity:** `tools/call` carries `_meta["antigravity.google/root_conversation_id"]` since
  1.4.4, even from nested subagents. That is a server-side channel for the agent's conversation
  ID; whether `agy` also passes the parent environment to stdio servers (the Claude/Grok
  pattern) is **unverified**.
- **Strict arguments:** calls with arguments the server's schema never declared are rejected
  (1.1.27), so every Cassy tool parameter must be declared. Permission rules use
  `mcp(server/tool)` and now apply to eager tools too (1.5.8). `always-proceed` auto-approves MCP
  calls (1.1.21).

### Hooks (`hooks.json`)

- **Locations** *(docs)*: `<ws>/.agents/hooks.json`, `~/.gemini/config/hooks.json`, and plugin
  hooks. Hooks written into `~/.gemini/antigravity-cli/settings.json` are never loaded.
- **Events:** `SessionStart`, `PreToolUse`, `PostToolUse`, `PreInvocation`, `PostInvocation`,
  `Stop`. Unlike Grok, a `SessionStart` hook can return `injectSteps` with a `systemMessage`,
  so it is a real context channel. `Stop` hooks can force continuation, capped at 10 in a row
  (1.1.9, 1.5.22); `PreInvocation` can return `terminationBehavior: "terminate"` (1.4.11).
- **Input** is camelCase JSON on stdin: `conversationId`, `workspacePaths`, `transcriptPath`,
  `lastUserInput` (1.4.7), `hookEventName`, `cwd`, `toolCall.id` (1.5.4), `rootConversationId`
  and `PostToolUse` result (1.5.22). Matchers are regexes on current tool names (`run_command`,
  `write_file`, `edit_file`, `read_file`, `call_mcp_tool|mcp_.*`); retired legacy names are not
  rewritten.
- **PreToolUse output:** `decision` is `allow`, `auto_approve`, `deny`, `ask`, `force_ask` or
  `deny_unless_prior_grant`, plus `reason`, `overwrite` (argument patch) and
  `permissionOverrides`. **Since 1.5.25 a user or workspace `PreToolUse` hook fails open**:
  a missing binary, timeout (default 30 s), invalid JSON or unknown decision allows the call.
  A Cassy gate must exit `0` and print `{"decision":"deny"}`; Claude's exit-2 convention does
  nothing here, and no gate may depend on its own process surviving. Only explicit policy
  decisions and org-required hooks stay fail-closed.
- **PostToolUse** can replace tool output with `overwriteResult` (1.5.21), and a failing
  PostToolUse hook no longer marks the tool call failed (1.4.3).

### Settings, sessions and transcripts

- **`~/.gemini/antigravity-cli/settings.json`** *(docs)*: sparse JSON (only non-default keys),
  normalised on start, tolerates a UTF-8 BOM since 1.5.8; `keybindings.json` beside it. Shared
  config (`hooks.json`, `mcp_config.json`, `config.json`, `plugins/`, `projects/`) sits in
  `~/.gemini/config/`. The workspace-to-project map is
  `~/.gemini/antigravity-cli/cache/projects.json` (1.0.4); project permission config in
  `~/.gemini/config/projects/` outranks global settings (1.0.12).
- **Conversations** are SQLite (`.db` plus `-wal`) under `~/.gemini/antigravity-cli/conversations`
  (1.0.4, 1.5.15). Since 1.5.15 they are **no longer pruned** at 500; `agy conversations
  list|clean|compact` (1.5.19, 1.5.20) manages disk, a natural `update-ai` housekeeping hook.
  Conversation logs are `transcript.jsonl` and `transcript_full.jsonl` under
  `<app_data_dir>/brain/<conversation-id>/.system_generated/logs/`, with `<app_data_dir>` being
  `~/.gemini/antigravity-cli` for the CLI *(docs; the docs' own example shows the App path)*.
  Harness-aware liveness and transcript resolution (the Grok `~/.grok/sessions` problem) need
  this path confirmed live.
- **Auth:** OAuth sign-in cached in the OS keyring, bypassed when no D-Bus session bus exists
  (1.1.3); a headless run that is not signed in exits with `authentication required` rather than
  hanging. `GEMINI_API_KEY` (with `modelProvider: "gemini"`) and Application Default
  Credentials (`AGY_ADC_AUTH`) are alternatives.

### Usage and quota

- **`agy usage [--json | --output-format text|json|stream-json]`** (1.5.22) prints one row per
  quota limit (model group, limit, remaining as percent or count, reset time) without starting
  a conversation; it equals `agy -p "/usage"` (1.1.11, which spends no quota). Groups share a
  weekly and a five-hour limit. Piped and `--json` output use UTC; a terminal shows local time
  (1.2.15). **It does not work with a `GEMINI_API_KEY`** (exit 2, 1.5.11), so subscription
  usage exists only for signed-in accounts. The JSON field names are a **source gap**; capture
  them from a live run before building cas-14cc.
- **Rate limits:** the CLI now waits out server retry-after delays up to 4 minutes (1.5.10), so
  a worker can sit silent without being wedged; spend-cap, prepaid-balance and weekly-quota
  errors stop the turn at once (1.2.12, 1.5.10).

### Install and update

- **Install:** `curl -fsSL https://antigravity.google/cli/install.sh | bash` puts `agy` in
  `~/.local/bin`; `agy install` configures PATH and shell settings *(docs)*.
- **`agy update`** updates in place (fixes in 1.5.13 and 1.5.17 only touch Termux and output
  formatting). A native **background auto-updater** also runs, debounced by a 15-minute marker
  (`last_check.timestamp`) and an advisory lock (`update.lock`) in
  `~/.gemini/antigravity-cli/updater/` *(docs)*; 1.1.6 fixed a double-spawn race. Opt out with
  `AGY_CLI_DISABLE_AUTO_UPDATE=true`: upstream issue #1046 reports that `=1` does **not**
  disable it, only the literal `true`. A factory should disable auto-update so workers do not
  swap the binary mid-run, and let `update-ai` own versions.

### Interactive PTY (only if Cassy drives the TUI)

- **Message delivery while busy:** the `Queued Messages` setting defaults to `Queue` (held until
  the turn ends); `"queuedMessages": "send-immediately"` interrupts the agent instead (1.2.14),
  and `alt+m` sends the opposite way (1.4.0). This decides what Cassy's PTY message and urgent
  interrupt paths mean for `agy`.
- **Input:** multi-line paste on a terminal without bracketed paste submits one prompt per line
  (1.1.14), and large pastes collapse to `[Pasted text #N]` placeholders (1.0.8). `Ctrl+C`
  interrupts and exits on a second press (1.0.11); `Esc` stops the stream (1.0.6, 1.2.10).
- **Rendering:** full-screen ("altscreen") versus inline mode, and `AGY_CLI_*` env knobs. The
  graphics variable was renamed `CLI_GRAPHICS` → `AGY_CLI_GRAPHICS` in 1.5.25 and the old name
  is no longer read; `AGY_CLI_OSC7501` (1.4.0) emits tab status escapes.

## Index

| Antigravity CLI version | Headline | Cassy verdict | Pointer |
| --- | --- | --- | --- |
| 1.5.25 | **PreToolUse hooks fail open** · ACP `autoReview` · `AGY_CLI_GRAPHICS` rename | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.25) |
| 1.5.24 | Sensitive-path, `Ask` and `force_ask` protections hold in `default`/`accept-edits`/`auto` | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.24) |
| 1.5.23 | ACP `session/fork` · AGENTS.md frontmatter summaries · single-use `Ask` approvals | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.23) |
| 1.5.22 | **`agy usage` subcommand** · hook input `rootConversationId` and tool result | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.22) |
| 1.5.21 | `PostToolUse` `overwriteResult` | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.21) |
| 1.5.17–1.5.20 | `agy conversations` list/clean/compact · unknown `--conversation` now errors · `file://` permission rules | 👀 / ⏭ | this doc |
| 1.5.16 | `-r`/`--resume` · `~/.agents/skills` · Auto mode writes in VCS repos · live quota refresh | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.16) |
| 1.5.15 | Conversations no longer pruned · auto-compaction override · ACP load/prompt fixes | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.15) |
| 1.5.14 | Hook timeout kills the process group · Auto mode reads outside workspace | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.14) |
| 1.5.11–1.5.13 | `/usage` and remote flags exit 2 under API key · `agy update` Termux fix · ACP cwd fix | 👀 / ⏭ | this doc |
| 1.5.8–1.5.10 | `mcp()` rules for eager tools · MCP header redirect leak · sandbox blocks `~/.config` · 4-minute rate-limit waits | 👀 | this doc |
| 1.5.7 | **Default Agent Mode becomes Auto, headless included** · hook `auto_approve` cannot bypass admin review | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.7) |
| 1.5.5–1.5.6 | Swarms preview · subagent worktrees keep uncommitted work · `continuation_active` | 👀 / ⏭ | this doc |
| 1.5.2–1.5.4 | `--dangerously-skip-permissions` denylist · untrusted-repo plugin limits · hook input fields | 👀 | this doc |
| 1.5.0–1.5.1 | **`agy acp` ships** · print timeout exits 3 · stdio-MCP missing-command error | 👀 | this doc |
| 1.4.8–1.4.12 | `finished_reason` · `PreInvocation` terminate · failed tool calls reported as errors | 👀 | this doc |
| 1.4.4–1.4.7 | **MCP `root_conversation_id`** · AGENTS.md/GEMINI.md precedence · `lastUserInput` · hooks under ADC | 👀 | this doc |
| 1.4.0–1.4.3 | OSC 7501 status · `alt+m` · PostToolUse failures isolated · plugin validation | ✅ / ⏭ | this doc |
| 1.3.0–1.3.6 | **Auto mode** · `alwaysLoad` MCP meta · skip-permissions stops approving plans · `--agent` miss exits 1 | 👀 | this doc |
| 1.2.10–1.2.17 | Exit code 3 · rule budget · `--json-schema` strictness · queued-message modes · manifest discovery | 👀 | this doc |
| 1.2.0–1.2.9 | Retry/backoff · `--continue` fix · `AGY_ERROR` · unlimited print timeout · MCP schema leniency | 👀 | this doc |
| 1.1.20–1.1.28 | `denied_actions` · print-mode exit codes and plan approval · MCP undeclared-argument rejection | 👀 | this doc |
| 1.1.13–1.1.19 | `GEMINI_API_KEY` · `--input-format stream-json` · `agy mcp` · agent `rules:` frontmatter | 👀 | this doc |
| 1.1.8–1.1.12 | **`stream-json` and `--json-schema`** · print-mode slash commands · `--model`/`--effort` honoured | 👀 | this doc |
| 1.1.0–1.1.7 | Request-review mode · print mode honours `settings.json` · hooks reload · auto-updater race | 👀 | this doc |
| 1.0.4–1.0.16 | **Seed floor:** SQLite conversations · `--model`/`models` · MCP `url` · hooks path · `/usage` panel | 👀 / ✅ | this doc |

---

## Entries

All entries reviewed 2026-12-07 against the GitHub release bodies (dates are UTC publication
dates). Nothing was run live.

### 1.5.25 — PreToolUse hooks fail open · ACP `autoReview` · graphics env rename

Source: [`1.5.25`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.25)
(2026-12-05, latest).

- **User and workspace `PreToolUse` hooks fail open** on execution errors (missing binary,
  timeout, invalid JSON, unrecognized decision) instead of blocking every matching call; safety
  gates must exit `0` with `{"decision": "deny"}`. Explicit policy decisions and
  organization-required hooks stay fail-closed. → 👀 **watch — hooks.** This is the one item that
  changes how Cassy would write a gate: exit-code blocking is gone, and a crashed `cas` hook now
  silently allows the call. Use `deny` JSON plus the permission `Deny` rules and sandbox as
  second layers.
- **`PreToolUse` hooks that overwrite arguments** no longer round integers above 2^53 or
  mishandle JSON `null`. → ✅ no action.
- **`agy acp` advertises `autoReview` metadata** and attaches it to permission requests in
  `auto` and `accept-edits` modes. → 👀 if ACP is chosen as the driver.
- **`CLI_GRAPHICS` is replaced by `AGY_CLI_GRAPHICS`** (`kitty`, `iterm2`, `off`); the old name
  is no longer read. → ✅ unless Cassy sets it for panes.
- Keyring refresh no longer deletes the fallback OAuth token file (fixes background
  `remote-control` daemons signing out when the keyring is locked) and `GEMINI_API_KEY` 403
  errors read cleanly. → ✅. SSH truecolor detection, `/theme` preview, `/swarm` mention
  validation and the Remote Control browser fixes are ⏭ **n/a**.

### 1.5.24 — protections hold in non-strict modes

Source: [`1.5.24`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.24)
(2026-12-04).

- **`default`, `accept-edits` and `auto` modes no longer bypass built-in protections on
  sensitive workspace paths** (`.env`, `.git`, `.vscode`, `~/.gemini`), explicit user `Ask` rules
  or `force_ask` hooks during file reads and writes. → 👀 **watch — permissions.** A worker
  that edits `.git` or `~/.gemini` will now be asked, which an unattended pane cannot answer;
  `--dangerously-skip-permissions` is the only mode this note does not describe.
- Customization-budget truncation evicts global `~/.gemini` entries before workspace ones.
  → 👀 positive for a worktree `AGENTS.md`. Concurrent permission-rule edits no longer drop
  changes across projects. Remote-agent slash routing, `/theme`, voice and Rex terminal
  graphics are ⏭ **n/a**.

### 1.5.23 — ACP `session/fork` · AGENTS.md frontmatter · single-use `Ask`

Source: [`1.5.23`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.23)
(2026-12-03).

- **Standalone `AGENTS.md` / `GEMINI.md` files read optional YAML frontmatter `description` or
  `summary`**, shown as pointers when rules overflow the budget. → 👀 **watch — rules.** A
  Cassy-generated `AGENTS.md` should carry a `description` so it is never reduced to a bare path.
- **ACP gains `session/fork`**, and unknown session IDs now return `-32002`. → 👀 ACP only.
- **Approvals raised by a user `Ask` rule or a `force_ask` hook apply to that single call**;
  compound commands enforce the `Ask` rule of any protected subcommand. → 👀 permissions.
- `agy plugin validate` supports Agent Plugins 1.1.0 manifests. → ⏭ n/a.

### 1.5.22 — `agy usage` subcommand · hook input fields

Source: [`1.5.22`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.22)
(2026-12-02).

- **`agy usage` checks account quota from the shell** without a conversation, matching
  `agy -p "/usage"` across `text`, `json` and `stream-json`. → 👀 **watch — usage.** This is
  the supported route for subscription usage in Cassy (cas-14cc). It needs a signed-in account,
  not an API key, and its JSON schema is not documented; capture a real run first.
- **Custom `hooks.json` command hooks now receive `rootConversationId` (also inside subagents)
  and the `PostToolUse` result.** → 👀 hooks: a hook can attribute work to the top-level
  conversation. Dynamically defined subagents now honour the stop-hook continuation limit.
- **`transcript.jsonl` and `transcript_full.jsonl` now include canceled and interrupted
  steps.** → 👀 for any transcript-based liveness or recap.
- `edit_file` applies several non-overlapping edits atomically, and ACP permission prompts show
  one diff per hunk. → ✅ no action.

### 1.5.21 — `PostToolUse` `overwriteResult`

Source: [`1.5.21`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.21)
(2026-12-01).

- **`PostToolUse` hooks can return `overwriteResult` to replace or redact tool output before the
  model sees it**; Agent Plugins hooks returning `additional_context` now take effect.
  → 👀 **watch — hooks.** A redaction or secret-scrubbing hook becomes possible; no Cassy path
  needs it today.
- `conversation://` links render as plain text with the 8-character short ID; direct
  `GEMINI_API_KEY` sessions stop inflating context counts. → ⏭ n/a.

### 1.5.17–1.5.20 — conversation housekeeping · resume strictness

Sources: GitHub releases 1.5.17 (2026-11-25), 1.5.18 (11-26), 1.5.19 (11-28), 1.5.20 (11-29).

- **`agy conversations list|clean` (1.5.19) and `compact` (1.5.20)** report disk use and prune or
  deduplicate saved conversations. → 👀 pairs with the 1.5.15 no-pruning change; an `update-ai`
  or maintenance step may want `clean --older-than`.
- **Headless runs (`-p`, `--input-format stream-json`) given an unknown `--conversation` ID now
  fail** instead of silently starting a new conversation with exit 0 (1.5.20). → 👀 positive:
  a resume that loses its session is now loud.
- **`agy acp` hides conversations saved by the Antigravity desktop app** from `session/list`
  and rejects them on load (1.5.20). → 👀 ACP only.
- **File permission rules now apply to `file:///` URIs** (1.5.18) and enterprise sessions no
  longer bypass protections on `.git`, `.env`, `hooks.json`, `mcp_config.json` (1.5.17).
  → ✅ no action.
- `/usage` formats long countdowns in days (1.5.17), `agy update` stops printing staircase
  output in raw mode (1.5.17), the sandbox-unavailable reason is shown for `-p --mode auto`
  (1.5.19), and MCP OAuth now requests `offline_access` (1.5.17). → ✅. Transcript mode,
  mouse selection, Orchestrator picker and Remote Control fixes are ⏭ n/a.

### 1.5.16 — resume alias · global skills · Auto mode writes · quota refresh

Source: [`1.5.16`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.16)
(2026-11-24).

- **`-r` / `--resume <id>` join `--conversation`.** → ✅ spawn args may use either spelling.
- **User-global skills in `~/.agents/skills` are discovered**, with `~/.gemini` winning name
  clashes. → 👀 **watch — skills.** Cassy already syncs skills for other harnesses; this is the
  cross-tool location an `agy` mirror could target.
- **Auto mode may create or edit files outside the workspace inside a VCS repository, or add new
  content without replacing any.** → 👀 permissions; relevant only if workers ever use `auto`.
- **Quota is refreshed periodically while the agent streams**, keeping `/usage`, `/quota` and
  custom `statusLine` commands current within long turns. → 👀 usage freshness.
- ACP no longer stalls 60 seconds when a subagent asks for approval. → 👀 ACP only.

### 1.5.15 — conversations kept · compaction override

Source: [`1.5.15`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.15)
(2026-11-23).

- **Local conversations are no longer pruned to the 500 most recent**; all stay in
  `~/.gemini/antigravity-cli/conversations`. → 👀 **watch — disk.** Heavy factory use grows this
  directory without bound until `agy conversations clean` runs.
- **`AGY_CLI_AUTO_COMPACT_OVERRIDE`** takes a token count, `K`/`M` shorthand or a percentage.
  → 👀 the one env knob for compaction timing, if workers need it.
- ACP fixes: `session/load` waits for replay, leading slash commands survive attachments, turns
  stay open across background wake-ups, in-progress tool calls close on cancel. → 👀 ACP only.

### 1.5.14 — hook process groups · Auto mode reads

Source: [`1.5.14`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.14)
(2026-11-21).

- **A timed-out or canceled command hook now terminates its whole process group** on Linux and
  macOS. → 👀 hooks: a Cassy hook that backgrounds work is killed with it.
- **Auto mode reads files outside the workspace without asking** (writes still ask).
  → 👀 permissions.
- Remote-agent `plan` mode, `/thinking`, plugin listing fixes and Remote Control browser fixes
  are ⏭ n/a.

### 1.5.11–1.5.13 — API-key limits · `agy update` · ACP working directory

Sources: GitHub releases 1.5.11 (2026-11-18), 1.5.12 (11-19), 1.5.13 (11-19).

- **`/usage`, `/quota`, `/credits` explain themselves under `GEMINI_API_KEY` and exit 2 in
  `-p`**; `--remote-control` and `--remote-agent` also exit 2 (1.5.11, 1.5.12). → 👀 **usage:**
  an API-key `agy` has no subscription quota to report, so Cassy usage must skip it cleanly.
- **`agy update` no longer fails on Android (Termux)** (1.5.13). → ✅ n/a to Linux/macOS.
- **`agy acp` runs shell commands in the session's project folder**, not the editor's launch
  directory, and uses the editor's unsaved file contents (1.5.13). → 👀 ACP only.
- Agents no longer start swarms on their own (1.5.13), which could burn quota. → ✅.

### 1.5.8–1.5.10 — MCP rules and headers · sandbox config block · rate-limit waits

Sources: GitHub releases 1.5.8 (2026-11-13), 1.5.9 (11-14), 1.5.10 (11-17).

- **`mcp(server/tool)` deny and ask rules now apply to eager MCP tools** (1.5.8). → 👀 **MCP:**
  before this a deny rule on an eager Cassy tool was ignored.
- **Custom headers on an HTTP MCP server are no longer forwarded to another host on redirect**
  (1.5.9, a security fix); duplicate MCP processes on reload are fixed. → ✅ no action.
- **UTF-8 BOM files** no longer break `settings.json`, `--settings` files or `hooks.json`
  (1.5.8, 1.5.9); `agy acp` now loads settings and falls back to the saved login (1.5.9).
  → 👀 only if Cassy writes these files from a Windows-originated source.
- **The terminal sandbox blocks reads of `~/.config` (or `XDG_CONFIG_HOME`) by default**
  (1.5.10). → 👀 **sandbox:** a Cassy config under `~/.config` is unreadable from a sandboxed
  worker.
- **Rate limits:** the CLI waits and retries retry-after delays up to 4 minutes; spend-cap,
  prepaid and weekly-quota errors end the turn immediately (1.5.10). → 👀 wedge detection must
  tolerate minutes of silence.
- `/learn` stops growing `GEMINI.md`/`AGENTS.md` past the size limit (1.5.8). → 👀 if a worker
  runs `/learn` against a Cassy-managed rules file.

### 1.5.7 — default Agent Mode becomes Auto

Source: [`1.5.7`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.7)
(2026-11-12).

- **Sessions with no saved mode, including headless `-p`, now start in Auto** wherever Auto is
  available, and in Default elsewhere; `"agentMode": ""` in `settings.json` restores the old
  behavior. A `Tool Permission` of `strict` now outranks Auto and accept-edits. → 👀 **watch —
  launch.** A worker launched without an explicit mode flag now depends on whether the sandbox
  is available on the host, so the spawn args must pin the mode.
- **A `PreToolUse` hook returning `auto_approve`, or a wildcard `command(*)` allow rule, can no
  longer bypass an organization's admin-enforced review.** → 👀 hooks: a Cassy auto-approve hook
  is subordinate to admin policy.

### 1.5.5–1.5.6 — swarms preview · worktree contents · Stop-hook input

Sources: GitHub releases 1.5.5 (2026-11-10), 1.5.6 (11-11).

- **`/swarm <task>` preview:** a coordinator adds worker agents, each in its own conversation,
  talking over a shared board. → ⏭ **n/a / strategic.** Same posture question as Codex
  multi-agent and Claude Agent Teams; Cassy keeps factory ownership unless the operator decides
  otherwise.
- **Subagent and swarm worktrees now include staged, unstaged and untracked changes** (1.5.5).
  → 👀 worktree semantics, relevant to factory worktrees under a worker.
- **Stop-hook input gains `continuation_active`** (1.5.6). → 👀 hooks: a Cassy `Stop` hook can
  avoid re-asking.
- `agy plugin import` now converts a plugin's `hooks/hooks.json` (`PreToolUse`, `PostToolUse`,
  `Stop`, `SessionStart`; matcher names like `Bash` map to `run_command`, 60 s default
  timeout) (1.5.5). → 👀 evidence that Claude-shaped hook files need a tool-name mapping.

### 1.5.2–1.5.4 — skip-permissions denylist · untrusted-repo limits · hook input

Sources: GitHub releases 1.5.2 (2026-11-06), 1.5.3 (11-07), 1.5.4 (11-10).

- **`--dangerously-skip-permissions` now blocks commands on the system command denylist**, and
  `-p --dangerously-skip-permissions` denies actions an enterprise admin requires reviewed
  (1.5.2). → 👀 **watch — bypass flag.** The flag is no longer a total bypass; do not assume
  `--yolo` semantics.
- **Plugins and skills named in a workspace's `.agents/plugins.json` / `skills.json` load only
  from inside the workspace or repository root** (1.5.2). → 👀 a worktree-relative skill mirror
  works; an absolute path to Cassy's shared tree does not.
- **Hook input gains `hookEventName`, `cwd` and `toolCall.id`** (1.5.4), plus plugin
  `PLUGIN_ROOT`/`PLUGIN_DATA` env and the real model name for custom models (1.5.3).
  → 👀 hooks: one script can serve every event and pair Pre/Post calls.
- **ACP Auto mode** and session-mode persistence across reload (1.5.4). → 👀 ACP only.
- Subagent file-permission stalls under skip-permissions fixed (1.5.2); `http2: timeout
  awaiting response headers` is now retried (1.5.3). → ✅.

### 1.5.0–1.5.1 — `agy acp` ships · headless background-task waits

Sources: GitHub releases 1.5.0 (2026-11-04), 1.5.1 (11-05).

- **`agy acp` appears in `--help`**: an ACP server over stdio with images and file context,
  prompt steering, `default`/`accept-edits`/`plan` modes and `session/resume` without replay.
  → 👀 **watch — driver choice.** The first release where a structured, non-TUI driver
  other than `-p` exists.
- **Headless `-p` without `--print-timeout` waits for background tasks** instead of stopping
  them after a hidden 30 minutes; a `--print-timeout` cut now exits **3** with an `AGY_ERROR`
  line naming terminated tasks. → 👀 exit-code handling.
- Missing stdio-MCP commands now say `"<cmd>" is not installed or not on PATH`. → ✅.
- `agy acp` offers every account model to every client (1.5.1). → 👀 ACP only.

### 1.4.8–1.4.12 — `finished_reason` · PreInvocation terminate

Sources: GitHub releases 1.4.8 (2026-10-27) through 1.4.12 (10-30).

- **`finished_reason` on the `result` of `json` and `stream-json` runs**: `print_timeout`,
  `interrupted` or `error` (1.4.11). → 👀 **headless:** lets a driver tell a cut-off answer from
  a complete one.
- **`PreInvocation` hooks can return `terminationBehavior: "terminate"` and an
  `errorMessage.userMessage`, which also makes `-p` exit non-zero** (1.4.11). → 👀 hooks: a
  Cassy prompt screen could stop a turn before the model is called.
- **Failed tool calls, including calls to a nonexistent tool, now reach the agent as errors**
  (1.4.8). → ✅ positive.
- `agy plugin import claude` reads Claude Code's installed-plugin list (1.4.11). → ⏭ n/a.

### 1.4.4–1.4.7 — MCP conversation ID · rules precedence · `lastUserInput`

Sources: GitHub releases 1.4.4 (2026-10-21) through 1.4.7 (10-24).

- **MCP `tools/call` requests carry `_meta["antigravity.google/root_conversation_id"]`**
  (1.4.4). → 👀 **watch — identity.** The cleanest `agy` channel for a Cassy MCP server to learn
  which conversation is calling, including from a nested subagent.
- **`GEMINI.md` and `AGENTS.md` rules now explicitly override earlier built-in instructions**
  (1.4.4). → 👀 **rules:** the strength Cassy's role priming needs, in the worktree file.
- **Hook input gains `lastUserInput`** (1.4.7); skills, rules, agents, plugin MCP servers and
  hooks load again under Application Default Credentials (1.4.7). → 👀 hooks.
- Headless `-p` uses much less CPU and skips the conversation search index and status-line
  commands (1.4.7); on-demand MCP results up to 10 KB return inline instead of via a file
  (1.4.7). → ✅ positive.
- Auto mode on Windows 11 24H2 (1.4.4) and MCP client leak fixes (1.4.4) → ⏭ n/a / ✅.

### 1.4.0–1.4.3 — terminal status · queue shortcut

Sources: GitHub releases 1.4.0 (2026-10-16) through 1.4.3 (10-20).

- **`AGY_CLI_OSC7501` status escapes (1.4.0), `alt+m` opposite-queue send (1.4.0), and a
  `PostToolUse` hook failure no longer marks the tool call failed (1.4.3).** → ✅ no action,
  with the queue shortcut noted under the PTY touchpoint. Plugin-validation, MCP-status and
  header-variable fixes (1.4.0, 1.4.1, 1.4.3) are ⏭ n/a.

### 1.3.0–1.3.6 — Auto mode · `alwaysLoad` · skip-permissions and plans

Sources: GitHub releases 1.3.0 (2026-10-06) through 1.3.6 (10-15).

- **Auto mode arrives (1.3.5)**: approves edits and safe commands, reviews sandbox-escaping
  commands with a separate agent; `--mode auto`, `Shift+Tab`. → 👀 **permissions:** requires the
  terminal sandbox; see the 1.5.7 default change.
- **MCP servers may mark a tool always loaded via `_meta: {"antigravity/alwaysLoad": true}`**
  (1.3.3). → 👀 **MCP:** lets `cas serve` surface `task`/`memory`/`coordination` without
  `call_mcp_tool` discovery.
- **`--dangerously-skip-permissions` stops auto-approving `/plan` implementation plans**
  (1.3.2). → 👀 a worker in plan mode would wait for a human.
- **`--agent <unknown>` exits 1 in `-p` and lists agents** (1.3.4); `--model` without `--effort`
  picks the model's default thinking level (1.3.4). → 👀 launch args.
- `/btw` no longer runs user hooks (1.3.3); markdown custom agents resolve relative `skills:`,
  `rules:`, `hooks:` entries against their own directory (1.3.1); `/plugin` marketplace (1.3.2).
  → ✅ / ⏭ n/a.

### 1.2.10–1.2.17 — exit code 3 · rule budget · schema strictness

Sources: GitHub releases 1.2.10 (2026-09-24) through 1.2.17 (10-05).

- **Headless runs that stream part of a response and then fail exit `3`, not 0** (1.2.10), and
  `--json-schema` now rejects plain text, bare type names and non-object roots at startup with
  exit 1 (1.2.14). → 👀 **headless:** a driver must read exit codes, not just stdout.
- **`Queued Messages` becomes configurable (`Queue` or `Send Immediately`)** (1.2.14), with
  ordering fixes (1.2.16). → 👀 PTY message delivery.
- **Directory entries in `skills.json`/`rules.json`/`agents.json`/`plugins.json` load one level
  deep only** (1.2.10); manifests in parent `.agents/` directories load from a subdirectory
  start (1.2.16); the agent can read, and must ask to edit, `~/.gemini/config` rule files
  (1.2.15). → 👀 rules discovery.
- **`-p "/usage"` shows local reset times on a terminal, UTC when piped or `--json`** (1.2.15);
  an empty AI-credits balance now says so at once (1.2.15). → 👀 usage parsing.
- Project custom agents in `.agents/agents/` are found in headless runs and trusted workspaces
  (1.2.11). → 👀 relevant to `--agent`. Subagent git worktrees now live under the app data
  directory, not the workspace (1.2.10), and plugins needing variables start disabled
  (1.2.11). → ✅ / ⏭ n/a.

### 1.2.0–1.2.9 — retry · `--continue` · `AGY_ERROR` · unlimited print timeout

Sources: GitHub releases 1.2.0 (2026-09-10) through 1.2.9 (09-23).

- **Transient API errors (502/503/504, per-minute 429, mid-stream drops) retry in-process with
  backoff and keep finished tool outputs** (1.2.1); the CLI honours a server retry-after
  (1.2.13). → 👀 silent retry periods.
- **`--continue` falls back to the newest non-empty conversation in the workspace or its
  parent/child directories** (1.2.1). → 👀 resume semantics; prefer an explicit ID.
- **Default headless timeout changes from 5 minutes to unlimited**, a structured
  `AGY_ERROR: {...}` line appears on stderr (1.2.6), and headless runs no longer leave daemon
  processes behind (1.2.9). → 👀 **headless:** nothing bounds a `-p` run unless
  `--print-timeout` is passed.
- **User and workspace rules get their own 20 000-token budget** (1.2.7). → 👀 rules size.
- **MCP schemas lacking `additionalProperties` validate (1.2.0), open object schemas are
  preserved (1.2.1), plugin MCP servers are namespaced `<plugin>_<server>` (1.2.2) and
  `hooks.json` is no longer dropped under token-budget truncation (1.2.4).** → ✅ / 👀 hooks.
- `transcript.jsonl` now records terminal `ERROR` steps (1.2.4). → 👀 transcript.

### 1.1.20–1.1.28 — `denied_actions` · print-mode exit codes · `agy mcp`

Sources: GitHub releases 1.1.20 (2026-08-25) through 1.1.28 (09-09).

- **Benign tool errors and permission denials no longer make `-p` exit non-zero** (1.1.20);
  actions a headless run was not permitted to take are reported as `denied_actions` in JSON
  output (1.1.27). → 👀 **headless:** exit 0 does not mean every action ran.
- **`-p` runs wait for background tasks and timers bounded by `--print-timeout`, and proceed
  through implementation-plan approval automatically** (1.1.28). A timeout then returned partial
  output with exit 0 (1.1.28), reversed to exit 3 in 1.5.0. → 👀 headless; note the reversal.
- **MCP fixes:** comment and trailing-comma configs parse (1.1.24), undeclared tool arguments
  are rejected (1.1.27), and MCP servers still initializing no longer break subagents
  (1.1.28). → 👀 **MCP.**
- Tool approval prompts say exactly what is approved, with a `Reason:` line (1.1.28). → ⏭ n/a.

### 1.1.13–1.1.19 — `GEMINI_API_KEY` · stdin streaming · agent rules

Sources: GitHub releases 1.1.13 (2026-08-14) through 1.1.19 (08-22).

- **`GEMINI_API_KEY` mode** (`modelProvider: "gemini"` in `settings.json`, optional
  `GOOGLE_GEMINI_BASE_URL`) runs without sign-in (1.1.13). → 👀 **auth:** cheapest unattended
  credential, but `agy usage` does not work with it.
- **`--input-format stream-json` reads NDJSON prompts from stdin, one turn per message in a
  single conversation** (1.1.15). → 👀 **headless:** the persistent-driver mode.
- **`agy mcp add|remove|list|enable|disable`** edits the global `mcp_config.json` (1.1.16).
  → 👀 **MCP:** the supported way to register `cas serve`, since no launch flag exists.
- **Markdown agents accept a `rules:` key** and plugins a top-level `rules.json` (1.1.15);
  `inheritCustomizations` unifies what an agent inherits (1.1.14). → 👀 role-priming route.
- `AGY_CLI_HIDE_LOGO` and `AGY_CLI_DISABLE_ESCAPE_SEQUENCE_OPTIMIZATIONS` (1.1.19) → ⏭ n/a.

### 1.1.8–1.1.12 — `stream-json` · print-mode slash commands · model flags

Sources: GitHub releases 1.1.8 (2026-07-28) through 1.1.12 (08-11).

- **`--output-format text|json|stream-json` and `--json-schema` arrive (1.1.8)** with typed
  `init`/`step_update`/`result` events and token usage including `cache_read_tokens`. → 👀
  **watch — headless.** The seed of every structured driver; the event vocabulary has stayed
  stable since.
- **Slash commands and skills expand in print mode (1.1.9); `-p "/usage"`, `/quota`, `/model`,
  `/skills` (1.1.11) and `/permissions`, `/hooks`, `/config` (1.1.12) answer without starting a
  turn or spending quota.** → 👀 usage and introspection without a conversation.
- **`--model` and `--effort` were ignored in interactive and `-p` runs until 1.1.10; `--mode`
  was ignored in `-p` until 1.1.12.** → 👀 the practical floor for spawn flags is **1.1.12**.
- **Stop hooks that always block no longer hang the agent, `PostToolUse` matchers are honoured
  (1.1.9), and hooks run before the built-in termination checks (1.1.10).** → 👀 hooks.
- **Headless runs and MCP:** one-shot runs block on MCP startup so the scripted turn sees every
  tool, interactive sessions load them in the background (1.1.9). → 👀.
- **A banner warns when the same conversation is open in another CLI instance** (1.1.10). → 👀
  two panes must never share a conversation.

### 1.1.0–1.1.7 — request-review mode · print mode and settings · updater race

Sources: GitHub releases 1.1.0 (2026-07-08) through 1.1.7 (07-26).

- **`request-review` becomes the default execution mode** and mode cycling
  (`default`/`accept-edits`/`plan`) goes public (1.1.0). → 👀 permissions history.
- **Print mode honours persisted `settings.json` policies (1.1.4); soft-denies unapproved tools
  instead of hanging (1.1.3); fails non-zero instead of silent success on server errors
  (1.1.1); hard-fails on an unresolved `--model` (1.1.2).** → 👀 **headless:** floor for
  trustworthy `-p` behavior.
- **Workspace hooks in `<ws>/.agents/hooks.json` load after a folder is trusted (1.1.1);
  MCP servers are bounded by connection and per-call timeouts (1.1.3); disabled plugins stop
  running hooks (1.1.7).** → 👀 hooks, MCP.
- **Linux keyring is bypassed when no D-Bus session bus exists (1.1.3).** → 👀 auth on
  headless hosts.
- **A background auto-updater double-spawn race is fixed (1.1.6).** → 👀 **update.**

### 1.0.4–1.0.16 — seed floor

Sources: GitHub releases 1.0.4 (2026-06-01) through 1.0.16 (07-02), thirteen releases.

- **SQLite becomes the conversation format and the workspace-to-project map moves to
  `~/.gemini/antigravity-cli/cache/projects.json`** (1.0.4), `-p` metadata goes to the cache
  directory, not the working directory (1.0.5), and `-p --conversation` prints only the new
  response (1.0.9). → 👀 storage layout.
- **`--model` and `agy models` (1.0.5); `--sandbox` in print mode (1.0.6); MCP `url` servers
  (1.0.5), a launch timeout (1.0.7), a 60-second connect timeout (1.0.15) and a config-path
  fix (1.0.14).** → 👀 launch and MCP.
- **`/hooks` writes to the shared `~/.gemini/config/hooks.json` (1.0.8); empty pre-tool-hook
  decisions no longer error (1.0.16); permission config merges project over global (1.0.12).**
  → 👀 hooks and settings.
- **`Models & Quota` page replaces the legacy usage page, and the status line shows quota
  (1.0.8).** → 👀 the first quota surface.
- `Ctrl+C` interrupt/exit semantics (1.0.11). → 👀 PTY.
- LaTeX rendering and `AGY_CLI_DISABLE_LATEX` (1.0.4), `AGY_CLI_CMD_OUTPUT_PERCENTAGE` (1.0.11),
  Wayland clipboard (1.0.7), Windows print-mode output fix (1.0.15). → ⏭ n/a.

---

## Backlog of opportunities (not required, tracked)

- **Subscription usage:** build on `agy usage --json`, and run it once on a signed-in host first
  to record the real field names (cas-14cc).
- **Gate shape:** if Cassy adds an `agy` PreToolUse gate, write it to the 1.5.25 contract
  (exit 0, `deny` JSON) and prove it with a live deny, not only a unit test.
- **Driver choice:** decide between PTY, `-p --input-format stream-json` and `agy acp` after a
  live run; the 1.5.0 ACP release is the first structured alternative.
- **Version pin:** none exists. The first live matrix should record the exact `agy --version`,
  spawn flags, MCP prefix, identity channel, transcript path and a live hook deny as a typed
  receipt.
