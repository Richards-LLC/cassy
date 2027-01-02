# Antigravity CLI Changelog Diary — Cassy Response Ledger

A living, **newest-first** ledger of Google Antigravity CLI (`agy`) releases and how Cassy
should respond to each. Sibling to `claude-code-changelog-diary.md`,
`codex-changelog-diary.md` and `grok-changelog-diary.md`.

**Antigravity is a Cassy harness.** `cli=agy` launches supervisors and workers in the `agy` TUI
(`crates/cas-mux/src/backend/agy.rs:17`), one-shot `agy -p` runs do pre-merge reviews
(`crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/automatic.rs:544`), and
`agy usage` feeds the account screens (`cas-cli/src/cli/limits/antigravity.rs:176`). A verdict
here is a response to that shipped code. Entries for 1.5.25 and older were written on
2026-12-07, before the integration; where it settled one of their open points, the entry says
**Settled**.

Cassy drives the TUI and `-p`. It does not use `agy acp`, `agy server`, `--hub` or Remote
Control. The Antigravity App (2.x), IDE and Python SDK ship on their own versions and are not
tracked here.

CLI release notes live on the GitHub **releases page** of `google-antigravity/antigravity-cli`;
`agy changelog` prints the same notes offline. Every tag is a plain `X.Y.Z` stable.

## How to update

When a new `agy` ships (about one release every day or two):

1. Pull releases: `gh release list -R google-antigravity/antigravity-cli --limit 15`.
2. Read notes: `gh release view <X.Y.Z> -R google-antigravity/antigravity-cli --json body --jq .body`
3. Check the installed binary: `agy --version`, `agy --help`, `agy help <subcommand>`.
4. Verdict only the items that touch the **touchpoints** below. Most items (ACP, Remote Control
   browser view, remote agents, voice, themes, plugin marketplace, swarm UI, Windows, enterprise
   sign-in) are orthogonal. Fold an unremarkable release into a range row.
5. Add a newest-first entry + index row. File a Cassy task only when work is actually required.
6. **Version gap matters:** keep **validated receipt** vs **locally installed** vs **latest**
   honest.
7. After the diary update merges, the shared **#cassy-internal** harness thread follows
   [the release Slack rubric](../RELEASE_SLACK_RUBRIC.md).

**Verdict legend:** ✅ no action · 🟢 already covered or settled by Cassy's code · 👀 watch
(touches a Cassy dependency) · 🔧 work needed or fix shipped · 🏗 EPIC · ⏭ n/a

## Version status

- **Cassy validated against:** **1.5.26**, typed receipt
  `crates/cas-pty/conformance/antigravity-cli-1.5.26-2026-12-08.json`
  (`crates/cas-pty/src/conformance.rs:171`). One line of it, the factory-daemon spawn, ran on
  1.5.28. The live contract test pins 1.5.26
  (`crates/cas-mux/tests/agy_factory_contract_runtime.rs:29`), so it needs a new pin before it
  can run on 1.6.2. The receipt's `liveness_from_agy_transcript` row still says
  "not covered"; that reader has shipped since (see Sessions below).
- **Locally installed (soundwave):** **1.6.2** (checked 2026-12-22).
- **Latest stable:** **1.6.2** (2026-12-22, GitHub "Latest"). The GitHub page lists **116**
  releases back to **1.0.4** (2026-06-01), this diary's **seed floor**.
- **Newer than the receipt:** preflight reports version drift and still allows the launch
  (`crates/cas-factory-ops/src/factory_preflight.rs:1420`).
- **Method for 1.5.26–1.6.2 (2026-12-22):** release bodies fetched and filtered for the
  touchpoints; claims checked against Cassy's code and `agy` 1.6.2 `--help`; one live
  `agy -p` run in an empty folder (the reviewer finding below). Anything else about runtime
  behavior is from the notes, not from a run.

## Cassy ↔ Antigravity touchpoints (what a release can break)

### Launch and permissions

- **Pane launch:** `PtyConfig::agy` (`crates/cas-pty/src/pty.rs:1983`) passes
  `--dangerously-skip-permissions` (line 2030), then `--model` and sometimes `--effort`. A model
  that names its tier (`gemini-4-neon-xhigh`) goes alone, and an effort is folded into the model
  name (`pty.rs:2052`). The default is `gemini-4-neon-xhigh`
  (`crates/cas-factory/policy/lane-registry.toml:292`).
- **No human at the pane:** onboarding flags and workspace trust are written before launch
  (`crates/cas-pty/src/agy_config.rs:259`). A failed write refuses the launch
  (`crates/cas-mux/src/backend/agy.rs:84`).
- **`--dangerously-skip-permissions` turns plan mode off.** Never pair it with `--mode plan` for
  a read-only run. Upstream narrows the flag over time: `/plan` plans are no longer
  auto-approved (1.3.2) and denylisted commands are blocked (1.5.2).
- **`--mode plan` also does nothing with `--disable-slash-commands`**, because it works by
  prefixing `/plan`; `agy` prints a warning (seen live 2026-12-22, cas-a6e3fbf9).
- **`--sandbox` is not read-only.** Google's
  [sandbox page](https://antigravity.google/docs/sandbox/) says workspace folders are mounted
  read-write and an allowed `command` may run outside the sandbox. `--add-dir` folders were
  writable too in the live run below.
- **Home Gateway:** routed launches get `AGY_LLM_GATEWAY_URL`, a key and a pinned model list
  (`crates/cas-mux/src/gateway.rs:282`, `:293`; key added at `crates/cas-pty/src/pty.rs:2924`).

### One-shot runs (`agy -p`)

- **A refused command can end the run with exit 0 and no answer.** Headless mode cannot ask for
  permission. Treat empty output or `jetski: no output produced` as a failure. The working
  read-only recipe (`--mode plan --sandbox` plus a short list of allowed commands) is in
  `cas-cli/src/builtins/skills/cli-routing/references/routing.md` under "Gemini Neon one-shot".
- **Pre-merge reviewer:** arguments at `automatic.rs:544`, settings at `:364`. It passes
  `--sandbox`, `--disable-slash-commands`, `--output-format stream-json` and allows every shell
  command. It reads the last `result` event (`:1905`) and treats a stream without one as no
  verdict (`:1787`).
- **The reviewer is not read-only (cas-5d7d39e6).** Live on 1.6.2, 2026-12-22, with the
  reviewer's `--sandbox`, `--disable-slash-commands` and `command(*)`, plus an added
  `"deny":["write_file(*)"]`: shell `echo > file` **succeeded** in the working folder and in an
  `--add-dir` folder; the file-writing tool was **refused** by the deny rule. So the deny rule is
  worth adding but does not cover the shell. Whether the file tool writes without that rule was
  not run; the docs say workspace writes are auto-allowed.
- **1.6.x offers no read-only switch.** Nothing in `--help`, the notes or the sandbox page mounts
  the workspace read-only. What is left: the short command list from the recipe (redirects into a
  file under those commands are untested), or giving the reviewer a throwaway copy and no
  writable `--add-dir` (`automatic.rs:417`).
- **Exit codes** *(notes)*: model error after partial output or a `--print-timeout` cut exits 3
  with `AGY_ERROR` on stderr (1.5.0); an unknown `--conversation` fails (1.5.20). Print mode has
  no time limit unless `--print-timeout` is passed (1.2.6).

### Instructions and skills

- **Role contract:** `agy` has no system-prompt flag, so the contract travels in the `-i` launch
  prompt (`crates/cas-pty/src/pty.rs:1194`). A new worker's assignment waits until its Cassy
  tools exist (`crates/cas-factory-runtime/src/factory/app/render_and_ops/epic_workers/task_assignments.rs:551`).
- **`AGENTS.md` / `GEMINI.md`** load from the workspace and from `~/.gemini`, in `-p` runs too,
  and override built-in instructions (1.4.4). Rules share a 20 000-token budget (1.2.7) and
  global ones are dropped first (1.5.24).
- **Skills:** project skills go to `.agents/skills` (`crates/cas-runtime/src/builtins.rs:4485`),
  global ones to `~/.gemini/config/skills` (`builtins.rs:4405`).

### MCP

- **Config:** Cassy writes one `cas` server into `~/.gemini/config/mcp_config.json`, marked
  `eager` so tools appear as `mcp_cas_<tool>` (`crates/cas-pty/src/agy_config.rs:144`, `:225`).
- **Comments break it.** `agy` accepts comments, trailing commas and a byte order mark in this
  file; Cassy reads it as strict JSON and refuses to launch (`agy_config.rs:148`).
- **Identity** travels in the pane's environment (`CAS_SESSION_ID`, `pty.rs:1983`), which `cas
  serve` and the hooks inherit from `agy`. Cassy does not read the `root_conversation_id` that
  `agy` attaches to tool calls (1.4.4).
- **Reload:** Cassy drives the `/mcp` panel by its on-screen text
  (`crates/cas-factory-runtime/src/factory/daemon/runtime/supervisor_commands/reload_menu.rs:118`),
  so a change to that panel can break it.

### Hooks (`~/.gemini/config/hooks.json`)

- **Installed group:** PreToolUse, PostToolUse, SessionStart, Stop and PreInvocation
  (`crates/cas-pty/src/agy_config.rs:132`). Payloads are translated in
  `cas-cli/src/cli/hook/agy_adapter.rs:92`, replies at `:163`.
- **PreToolUse fails closed.** `agy` runs the call when a hook crashes, times out or prints
  nonsense (1.5.25), so a shell wrapper prints the denial itself unless `cas` gives a whole
  answer within 90 seconds (`agy_config.rs:91`). It cannot help if `hooks.json` is not loaded.
- **Messages** are delivered at the first model call of a turn only (`agy_adapter.rs:78`);
  `agy` ignores text injected after a tool result.

### Sessions, transcripts and usage

- **`agy` mints its own conversation ID.** The hook records which one belongs to a Cassy session
  (`agy_adapter.rs:51`), and readers resolve
  `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`
  (`agy_config.rs:331`).
- **Turn state** comes from the step types `USER_INPUT`, `SYSTEM_MESSAGE`, `PLANNER_RESPONSE` and
  `GENERIC` (`crates/cas-mcp-server/src/tools/service/harness_observation.rs:559`). Usage-limit
  and sign-in errors are matched by wording
  (`crates/cas-mcp-server/src/tools/service/factory_ops/transcripts.rs:777`,
  `crates/cas-delivery/src/factory_auth_health.rs:851`).
- **Context window:** Gemini 4 models are taken as 512 000 tokens, the compaction ceiling
  (`crates/cas-mcp-server/src/tools/service/factory_ops/context_tracking.rs:315`).
- **Usage:** `agy usage --json`, cached five minutes (`cas-cli/src/cli/limits/antigravity.rs:176`).
  Fields read: `status`, `command.data.groups[].name`, `buckets[].window`,
  `remaining_fraction`, `reset_time`. API-key sign-ins have no subscription usage (1.5.11).
- **Sign-in check:** `agy usage --json` in a throwaway home
  (`crates/cas-delivery/src/capability.rs:711`).
- **Model list:** `agy models` (`crates/cas-factory-runtime/src/factory/model_catalog.rs:103`).
- **Disk:** nothing prunes conversations (1.5.15) and Cassy never runs `agy conversations clean`.
  soundwave holds 4.5 GB after 15 days: `brain` 2.4 GB, `conversations` 2.0 GB.

### TUI input and updates

- **Input:** bracketed paste plus Enter (`crates/cas-mux/src/backend/agy.rs:32`). `Esc` cancels a
  turn (`:100`); a second `Ctrl+C` exits `agy`.
- **Updates:** `agy` updates itself in the background. Panes and reviewers set
  `AGY_CLI_DISABLE_AUTO_UPDATE=true` (`pty.rs:2012`, `automatic.rs:525`).

## Index

| Antigravity CLI version | Headline | Cassy verdict | Pointer |
| --- | --- | --- | --- |
| 2027-01-01 check | Messages to a busy supervisor on 1.6.7 (not a release) | 🔧 [#3050](https://github.com/Richards-LLC/cassy/issues/3050) | this doc |
| 1.6.2 | **Global MCP tools vanished with many global skills: fixed** · `ask` beats `allow` · 16 tool calls at once · `-p` hang fixed | 🔧 / 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.6.2) |
| 1.6.1 | Quota menus in the TUI · `read_file` drops line numbers · `-p` stops holding pipes open | 👀 / ✅ | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.6.1) |
| 1.6.0 | **Shared local server (`agy server`, `--no-server`)** · Agent View · subagents non-interactive | 🔧 / ✅ | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.6.0) |
| 1.5.32 | `-i` prompt waits for trust and sign-in · `settings.json` kept as written · rule includes stay in the workspace | ✅ | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.32) |
| 1.5.31 | Default effort per model family · stricter saved wildcard rules | 🟢 / ✅ | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.31) |
| 1.5.30 | **PreToolUse without a `decision` now allows** · context percent follows the compaction ceiling | 🟢 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.30) |
| 1.5.29 | File deny rules hold through symlinks · `mcp_config.json` becomes owner-only | 👀 / 🟢 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.29) |
| 1.5.28 | **`agy login --status`** · missing quota no longer reads as 0 · CPU cap | 👀 / 🟢 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.28) |
| 1.5.27 | PreToolUse `deny`/`ask` now hold on every tool · conversations over 64 steps no longer stick | 🟢 / ✅ | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.27) |
| 1.5.26 | **Cassy's validated version** · transcript writes survive a full disk · ACP MCP loading | 🟢 / ✅ | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.26) |
| 1.5.25 | **PreToolUse hooks fail open** · ACP `autoReview` · `AGY_CLI_GRAPHICS` rename | 🟢 settled | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.25) |
| 1.5.24 | Sensitive-path, `Ask` and `force_ask` protections hold in `default`/`accept-edits`/`auto` | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.24) |
| 1.5.23 | ACP `session/fork` · AGENTS.md frontmatter summaries · single-use `Ask` approvals | 👀 | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.23) |
| 1.5.22 | **`agy usage` subcommand** · hook input `rootConversationId` and tool result | 🟢 settled | [release](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.22) |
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

Entries for 1.5.26–1.6.2 were reviewed 2026-12-22 against the release bodies and Cassy's code;
1.5.25 and older on 2026-12-07 from the release bodies alone. Dates are UTC publication dates.

### 2027-01-01 — messages to a busy supervisor, checked on installed 1.6.7 (not a release entry)

Full results, limits and sources: [the harness communication spike](../spikes/2027-01-01-harness-communication.md). Labels: **[M]** measured, **[D]** documented or read in source, **[I]** inferred. Releases after 1.6.2 are not
triaged here.

- **The terminal holds a message to the end of the turn by default.** `"queuedMessages": "send-immediately"`, Alt+M or
  ACP delivers it at the next model step: 8–10 s against about 172 s. **[M]** → 🟢 Cassy sets it by default on `main`
  after v5.48.2 and keeps an existing choice.
- **`agy acp` refuses a prompt with error -32603 while a permission request is open.** **[M]** → 🟢 Cassy retries it on
  `main` after v5.48.2; before that the message could be lost.
- **ACP cancel killed a background command that survived Esc on the terminal** (one run each). **[M]** → 🔧 do not cancel
  to deliver an urgent message.
- **Commands move to the background after 10 s at most, and finishing wakes an idle agent.** **[M]** → ✅
- **A steered message reaches the `PreInvocation` hook with an `invocationNum` above 0.** **[M]** → 🟢 marked as seen on
  `main` after v5.48.2. ACP itself sends no signal when a steered message is read **[D]**.

### 1.6.2 — MCP tools with many skills · `ask` beats `allow` · parallel tool calls

Source: [`1.6.2`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.6.2)
(2026-12-22, latest and installed).

- **Global MCP tools no longer disappear when many global skills are installed.** → 🔧 Cassy
  creates exactly that setup: a global `cas` server (`crates/cas-pty/src/agy_config.rs:144`) and
  its skill set in `~/.gemini/config/skills` (`crates/cas-runtime/src/builtins.rs:4405`; 58
  entries on soundwave). An older `agy` can lose the Cassy tools, and preflight
  calls 1.5.26 the validated version. The note gives no skill count and this was not reproduced.
  Renew the receipt on 1.6.2 and warn below it.
- **`agy mcp` accepts an `mcp_config.json` with comments, trailing commas or a byte order mark.**
  → 🔧 Cassy still refuses such a file and the launch with it (`agy_config.rs:148`).
- **Up to 16 parallel-safe tool calls run at once.** → 👀 each call starts Cassy's PreToolUse hook
  (`agy_config.rs:91`), so up to 16 `cas` processes may start together. A slow one is denied after
  90 seconds, not let through.
- **A saved `allow` rule no longer beats an `ask` rule.** → ✅ Cassy writes no `ask` rules; panes
  skip permissions and the reviewer passes only `allow` (`automatic.rs:364`). A user's own `ask`
  rule for a command could now stop a reviewer, which cannot answer.
- **`-p` no longer hangs when a run ends in an error with a tool still marked running.** → ✅
  helps the reviewer; no change needed.
- **An MCP call made while its server is loading no longer freezes the session.** → 🟢 Cassy
  already holds a worker's first assignment until its tools exist (`task_assignments.rs:551`).
- **Changing a setting no longer drops valid permission rules**, and auto-update no longer deletes
  a binary other sessions still run. → ✅ upstream fixes; Cassy turns auto-update off
  (`pty.rs:2012`).
- **`AGY_CLI_DISABLE_AUTO_UPDATE` accepts `1` and `on`.** → 🟢 Cassy sets `true`, which always worked.
- `transcript_path` fix is for status-line scripts, not hooks. → ✅ Cassy uses the hook payload.
- `/rewind` for remote agents, plugin review, Agent View, ACP and voice changes → ⏭ n/a.

### 1.6.1 — quota menus · `read_file` output · print-mode cleanup

Source: [`1.6.1`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.6.1)
(2026-12-18).

- **Consumer accounts get interactive menus at a limit** ("Quota limit reached", "Out of AI
  credits", "Upgrade to keep going"). → 👀 Cassy recognises a limit from transcript wording
  (`transcripts.rs:777`), not from the screen. Whether the menu swallows a delivered message, or
  the Enter that follows it opens an upgrade link, is **unverified**; check it when the receipt is
  renewed. Hidden for API-key and business accounts.
- **`read_file` omits line numbers by default.** → ✅ Cassy records the requested line range from
  the tool's input (`crates/cas-hooks/src/handlers/handlers_middle/post_tool.rs:382`).
- **Print mode no longer leaves background tasks holding the parent's pipes after a cancel or
  stream error.** → ✅ helps the reviewer.
- **`agy usage` and `agy models` stop opening `/dev/tty` and spawning `tmux`.** → ✅ Cassy polls
  both (`antigravity.rs:176`, `model_catalog.rs:103`); less work per poll.
- **`settings.json` is no longer replaced with defaults after a read error.** → ✅ protects the
  trust list Cassy writes (`agy_config.rs:259`).
- **`--add-dir` resolves relative paths and warns about missing folders.** → ✅ the reviewer
  passes full paths (`automatic.rs:417`).
- **Symlinked global skills and rules are no longer blocked.** → ✅ upstream fix, no Cassy change.
- Agent Plugins 1.1.0 hooks, progress-bar escapes, plan upgrades, ACP and voice → ⏭ n/a.

### 1.6.0 — shared local server · Agent View

Source: [`1.6.0`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.6.0)
(2026-12-17).

- **`agy server` lets terminals share one local server**, controlled by the `Shared Server`
  setting (`off` by default) or `--server` / `--no-server`. → 🔧 A Cassy pane carries its identity
  in its own environment (`pty.rs:1983`). If a user turns the setting on, hooks and `cas serve`
  would likely start from the shared server and carry the wrong identity or none. That is inferred
  from the design, not run. Panes and the reviewer do not pass `--no-server`, which would rule it
  out; older `agy` versions do not know the flag.
- **Auto mode approves MCP tools marked read-only.** → ✅ panes skip permissions, so Auto mode
  does not decide there.
- **Subagents no longer inherit tools that ask the user, and time out after 60 seconds on an
  unanswered permission prompt.** → ✅ fewer stuck panes; Cassy relies on neither.
- **`-p` runs are left out of conversation search but stay in Agent View.** → ✅ display only.
- **Agent file tools can never read Antigravity's own credential files.** → ✅ Cassy's sign-in
  check copies the token itself, outside `agy` (`capability.rs:767`).
- Agent View, URL-rule and Remote Control changes → ⏭ n/a.

### 1.5.32 — startup order · settings preserved

Source: [`1.5.32`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.32)
(2026-12-16).

- **`-i` waits for sign-in, onboarding and workspace trust before sending its prompt.** → ✅
  Cassy's contract rides on `-i` (`pty.rs:1194`) and both prompts are settled before launch
  (`agy_config.rs:259`).
- **Startup keeps `settings.json` as written, and saving follows symlinks.** → ✅ Cassy also writes
  through symlinks (`agy_config.rs:202`).
- **`--add-dir` can no longer displace the launch folder as the main workspace.** → ✅ helps the
  reviewer, which adds folders (`automatic.rs:417`).
- **Rule files can no longer include files from outside the workspace.** → ✅ Cassy's contract is
  in the launch prompt, not an include.
- **`Esc` leaves shell mode or a focused item before it cancels a turn.** → 👀 Cassy sends one
  `Esc` to interrupt (`crates/cas-mux/src/backend/agy.rs:100`); if a person left the pane in
  either state, that `Esc` would not stop the turn.
- Third-party quota errors count as exhausted, not as a brief limit. → ✅ fails faster.
- Admin controls, Remote Control and media handling → ⏭ n/a.

### 1.5.31 — default effort · saved rules

Source: [`1.5.31`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.31)
(2026-12-15).

- **`--model` without an effort uses the model family's own default, not `medium`.** → 🟢 Cassy
  names the tier in the model (`pty.rs:2052`).
- **Broad wildcard rules can no longer be saved from some approval prompts.** → ✅ the reviewer
  passes `command(*)` through `--settings` for one run; it still worked on 1.6.2.
- `/usage` in ACP, account-switch fixes and Remote Control → ⏭ n/a.

### 1.5.30 — hook default · context percentage

Source: [`1.5.30`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.30)
(2026-12-12).

- **A PreToolUse hook that exits 0 without a `decision` now allows the call; it used to deny.** →
  🟢 Cassy's wrapper turns any reply without a decision into a denial (`agy_config.rs:91`), and
  the adapter always sends one (`agy_adapter.rs:163`).
- **Context percentages follow the compaction ceiling, not raw capacity.** → 🟢 Cassy uses the
  same 512 000 ceiling for Gemini 4 (`context_tracking.rs:315`).
- **Built-in skills no longer use up the user's 20 000-token budget.** → ✅ more room for Cassy's.
- **Prefix rules stop matching commands that set variables such as `PATH` or `GIT_CONFIG*`.** →
  👀 a one-shot run with a short allow list must not prefix its commands with them; the
  recipe does not.
- ACP permission rules, browser policy and Jujutsu → ⏭ n/a.

### 1.5.29 — file rules through symlinks · config permissions

Source: [`1.5.29`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.29)
(2026-12-11).

- **File `deny` and `ask` rules can no longer be bypassed through symlinks.** → 👀 makes a
  `write_file(*)` deny rule worth adding to the reviewer (`automatic.rs:364`). It covers the
  file tools only, not the shell.
- **`mcp_config.json` is written owner-only.** → 🟢 Cassy's writer already produces an owner-only
  file (`agy_config.rs:202`).
- **`-p` streaming no longer drops text after a split `<thought>` tag.** → ✅ helps the reviewer.
- **`--json-schema` blocks external references.** → ✅ Cassy does not pass the flag.
- `/usage` panel wording, workflow and enterprise browser rules → ⏭ n/a.

### 1.5.28 — `agy login` · quota with missing data

Source: [`1.5.28`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.28)
(2026-12-10).

- **`agy login --status` exits 0 when signed in, 1 when not.** → 👀 Cassy's sign-in check says no
  such command exists and calls `agy usage --json` instead (`capability.rs:707`). It could be
  simpler; whether the new command also writes state into the home folder was not measured.
- **`agy usage` leaves out `remaining_fraction` when unknown, instead of reporting 0.** → 🟢 the
  field is optional in Cassy's reader and shows as unknown (`antigravity.rs:53`).
- **The CLI uses at most 4 CPU threads of its own**; commands it starts are unaffected. → ✅ good
  for a host with many panes.
- **Queued prompts no longer get stuck after a cancelled turn with background work.** → ✅ this is
  Cassy's interrupt-then-message path (`backend/agy.rs:100`).
- **Hard quota errors stop at once instead of retrying.** → ✅ Cassy sees the limit sooner.
- Usage indicators, ACP and swarm changes → ⏭ n/a.

### 1.5.27 — hook decisions hold · long conversations

Source: [`1.5.27`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.27)
(2026-12-09).

- **PreToolUse `deny` and `ask` were silently ignored on tools with no permission target; they now
  hold.** → 🟢 closes a gap below Cassy's guard, with no code change. On 1.5.26, the validated
  version, a Cassy denial of such a tool may not have held.
- **Conversations over 64 steps no longer stick on `tool call id ... not found`.** → ✅ long
  worker sessions benefit.
- **`agy usage` no longer crashes when a quota has no reset time.** → 🟢 `reset_time` is optional
  in Cassy's reader (`antigravity.rs:54`).
- ACP media, `/plugin`, `/resume` and enterprise fixes → ⏭ n/a.

### 1.5.26 — Cassy's validated version

Source: [`1.5.26`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.26)
(2026-12-08).

- **The typed receipt was recorded on this version** (`conformance.rs:171`). → 🟢
- **A full disk no longer leaves broken lines in `transcript.jsonl`.** → ✅ Cassy reads that file
  for turn state (`harness_observation.rs:559`).
- **MCP servers supplied by an ACP client load lazily.** → ✅ Cassy's server is in
  `mcp_config.json` and marked eager (`agy_config.rs:144`).
- Remote agents, plugins and rendering fixes → ⏭ n/a.

### 1.5.25 — PreToolUse hooks fail open · ACP `autoReview` · graphics env rename

Source: [`1.5.25`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.25)
(2026-12-05).

- **User and workspace `PreToolUse` hooks fail open** on execution errors (missing binary,
  timeout, invalid JSON, unrecognized decision) instead of blocking every matching call; safety
  gates must exit `0` with `{"decision": "deny"}`. Explicit policy decisions and
  organization-required hooks stay fail-closed. → 👀 **watch — hooks.** This is the one item that
  changes how Cassy would write a gate: exit-code blocking is gone, and a crashed `cas` hook now
  silently allows the call. Use `deny` JSON plus the permission `Deny` rules and sandbox as
  second layers.
  **Settled:** the hook runs in a wrapper that denies when `cas` cannot answer
  (`crates/cas-pty/src/agy_config.rs:91`).
- **`PreToolUse` hooks that overwrite arguments** no longer round integers above 2^53 or
  mishandle JSON `null`. → ✅ no action.
- **`agy acp` advertises `autoReview` metadata** and attaches it to permission requests in
  `auto` and `accept-edits` modes. → ⏭ **Settled:** Cassy does not use ACP.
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
  **Settled:** panes launch with `--dangerously-skip-permissions`
  (`crates/cas-pty/src/pty.rs:2030`), and a live worker committed and pushed.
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
- **ACP gains `session/fork`**, and unknown session IDs now return `-32002`. → ⏭ ACP, unused.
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
  **Settled:** Cassy reads `agy usage --json` (`cas-cli/src/cli/limits/antigravity.rs:176`).
- **Custom `hooks.json` command hooks now receive `rootConversationId` (also inside subagents)
  and the `PostToolUse` result.** → 👀 hooks: a hook can attribute work to the top-level
  conversation. Dynamically defined subagents now honour the stop-hook continuation limit.
  **Settled:** the hook records it for the session
  (`cas-cli/src/cli/hook/agy_adapter.rs:51`).
- **`transcript.jsonl` and `transcript_full.jsonl` now include canceled and interrupted
  steps.** → 👀 for any transcript-based liveness or recap.
  **Settled:** turn state is read from `transcript.jsonl`
  (`crates/cas-mcp-server/src/tools/service/harness_observation.rs:559`).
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
  **Still open:** Cassy has no cleanup step; see the backlog.
- **Headless runs (`-p`, `--input-format stream-json`) given an unknown `--conversation` ID now
  fail** instead of silently starting a new conversation with exit 0 (1.5.20). → 👀 positive:
  a resume that loses its session is now loud.
- **`agy acp` hides conversations saved by the Antigravity desktop app** from `session/list`
  and rejects them on load (1.5.20). → ⏭ ACP, unused.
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
  **Settled:** Cassy installs to `~/.gemini/config/skills` and the project's
  `.agents/skills` (`crates/cas-runtime/src/builtins.rs:4405`, `:4485`).
- **Auto mode may create or edit files outside the workspace inside a VCS repository, or add new
  content without replacing any.** → 👀 permissions; relevant only if workers ever use `auto`.
- **Quota is refreshed periodically while the agent streams**, keeping `/usage`, `/quota` and
  custom `statusLine` commands current within long turns. → 👀 usage freshness.
- ACP no longer stalls 60 seconds when a subagent asks for approval. → ⏭ ACP, unused.

### 1.5.15 — conversations kept · compaction override

Source: [`1.5.15`](https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.15)
(2026-11-23).

- **Local conversations are no longer pruned to the 500 most recent**; all stay in
  `~/.gemini/antigravity-cli/conversations`. → 👀 **watch — disk.** Heavy factory use grows this
  directory without bound until `agy conversations clean` runs.
- **`AGY_CLI_AUTO_COMPACT_OVERRIDE`** takes a token count, `K`/`M` shorthand or a percentage.
  → 👀 the one env knob for compaction timing, if workers need it.
- ACP fixes: `session/load` waits for replay, leading slash commands survive attachments, turns
  stay open across background wake-ups, in-progress tool calls close on cancel. → ⏭ ACP, unused.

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
  **Settled:** such an account shows "no subscription usage"
  (`cas-cli/src/cli/limits/antigravity.rs:62`).
- **`agy update` no longer fails on Android (Termux)** (1.5.13). → ✅ n/a to Linux/macOS.
- **`agy acp` runs shell commands in the session's project folder**, not the editor's launch
  directory, and uses the editor's unsaved file contents (1.5.13). → ⏭ ACP, unused.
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
  **Settled:** panes pass the bypass flag. The reviewer passes no mode; its runs report
  `permission_mode: request-review`.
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
  **Settled:** Cassy's own hook is the guard; it does not rely on this flag.
- **Plugins and skills named in a workspace's `.agents/plugins.json` / `skills.json` load only
  from inside the workspace or repository root** (1.5.2). → 👀 a worktree-relative skill mirror
  works; an absolute path to Cassy's shared tree does not.
- **Hook input gains `hookEventName`, `cwd` and `toolCall.id`** (1.5.4), plus plugin
  `PLUGIN_ROOT`/`PLUGIN_DATA` env and the real model name for custom models (1.5.3).
  → 👀 hooks: one script can serve every event and pair Pre/Post calls.
  **Settled:** the adapter reads all three
  (`cas-cli/src/cli/hook/agy_adapter.rs:92`).
- **ACP Auto mode** and session-mode persistence across reload (1.5.4). → ⏭ ACP, unused.
- Subagent file-permission stalls under skip-permissions fixed (1.5.2); `http2: timeout
  awaiting response headers` is now retried (1.5.3). → ✅.

### 1.5.0–1.5.1 — `agy acp` ships · headless background-task waits

Sources: GitHub releases 1.5.0 (2026-11-04), 1.5.1 (11-05).

- **`agy acp` appears in `--help`**: an ACP server over stdio with images and file context,
  prompt steering, `default`/`accept-edits`/`plan` modes and `session/resume` without replay.
  → 👀 **watch — driver choice.** The first release where a structured, non-TUI driver
  other than `-p` exists.
  **Settled:** Cassy drives the TUI and `-p`.
- **Headless `-p` without `--print-timeout` waits for background tasks** instead of stopping
  them after a hidden 30 minutes; a `--print-timeout` cut now exits **3** with an `AGY_ERROR`
  line naming terminated tasks. → 👀 exit-code handling.
- Missing stdio-MCP commands now say `"<cmd>" is not installed or not on PATH`. → ✅.
- `agy acp` offers every account model to every client (1.5.1). → ⏭ ACP, unused.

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
  **Settled:** Cassy identifies a pane by its environment instead
  (`crates/cas-pty/src/pty.rs:1983`).
- **`GEMINI.md` and `AGENTS.md` rules now explicitly override earlier built-in instructions**
  (1.4.4). → 👀 **rules:** the strength Cassy's role priming needs, in the worktree file.
  **Settled:** the role contract goes in the launch prompt
  (`crates/cas-pty/src/pty.rs:1194`).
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
  **Settled:** Cassy sets `eager` in the config instead (`crates/cas-pty/src/agy_config.rs:144`).
- **`--dangerously-skip-permissions` stops auto-approving `/plan` implementation plans**
  (1.3.2). → 👀 a worker in plan mode would wait for a human.
  **Settled:** panes are never launched in plan mode.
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
  **Settled:** the one-shot recipe treats an empty answer as a failure
  (`cli-routing/references/routing.md`).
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
  **Settled:** Cassy writes the file directly (`crates/cas-pty/src/agy_config.rs:225`).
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
  **Settled:** Cassy turns the updater off (`crates/cas-pty/src/pty.rs:2012`).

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

- **Reviewer:** make it unable to change the project checkout or artifacts folder (cas-5d7d39e6).
- **Disk:** prune old conversations. `agy conversations clean` exists (1.5.19), but
  `peer_transcript` reads the same history, so keep recent sessions.
- **Receipt:** renew it on 1.6.2, including a pane that reaches its quota (1.6.1 menus).
- **Config files:** accept comments and a byte order mark in `mcp_config.json`.
- **Shared server:** pass `--no-server` where the installed `agy` supports it (1.6.0).
- **Sign-in check:** try `agy login --status` (1.5.28).

The 2026-12-07 backlog is settled: usage reads `agy usage --json`, the PreToolUse gate was proven
with a live denial, Cassy drives the TUI and `-p` rather than ACP, and the receipt exists.
