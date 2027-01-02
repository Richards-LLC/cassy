# Grok Build Changelog Diary — Cassy Response Ledger

A living, **newest-first** ledger of xAI Grok Build CLI releases and how Cassy
responded to each. Sibling to `claude-code-changelog-diary.md`,
`codex-changelog-diary.md` and `antigravity-changelog-diary.md` — Cassy supports three
harnesses (`cli=claude` / `cli=codex` / `cli=grok`, EPIC cas-8888), so we track Grok drift too.
(Antigravity is tracked ahead of support, not yet a harness.)

Older Grok builds shipped a local changelog at `~/.grok/CHANGELOG.md` (and a flat item
list at `~/.grok/CHANGELOG.json`); neither file exists on the 1.0.116 install. Unlike Claude Code (upstream
GitHub CHANGELOG) or Codex (GitHub releases), the installable history on a host
may only cover the versions present on that binary's changelog surface.

## How to update

When a new Grok Build version ships (or after `grok` upgrades on the host):

1. Confirm the binary: `grok --version` (example: `grok 0.2.101 (… ) [stable]`).
2. Pull xAI's first-party per-version notes, one file per release with its date (the
   local `~/.grok/CHANGELOG.md` is gone as of 1.0.116):
   `curl -sS https://x.ai/cli/changelogs/1.0.N.external.md` (each file also carries a few
   earlier releases; this covers every 1.0.x version, including ones the pages below
   leave out). Fallbacks: xAI's [official changelog](https://x.ai/build/changelog)
   (`exa-search --contents --text`, capped at 15k characters), Havoptic's per-version
   pages (`havoptic.com/r/grok-build-1.0.N`), and
   [xstack.grok.me/changelog](https://xstack.grok.me/changelog) for the stable, alpha
   and enterprise channel pointers. Then probe the install: `grok --help`,
   `grok inspect --json` (run with `GROK_FOLDER_TRUST=false` to see what a Cassy worker
   loads) and the bundled `~/.grok/docs/user-guide/*.md`. The retained previous binary
   in `~/.grok/downloads/` allows an A/B `--help` and `inspect` diff. Check a subcommand
   against `grok --help` before running it: Grok treats an unknown word (`grok whoami` on
   1.0.116) as a prompt and starts a model turn. In the TUI, `/mcps`, `/usage` and `/clear`
   make no model call.
3. Verdict each user-facing item against the **Cassy ↔ Grok touchpoints** below.
   Most TUI polish is `⏭ n/a`. Prefer items that touch permissions, session IDs,
   rules/system prompt, MCP discovery, env inheritance, transcripts, or hooks.
4. Add a newest-first entry + index row. File a Cassy task only when work is required.
5. **Version gap matters:** keep **validated pin** (pty.rs comment) vs **locally
   installed** vs **latest in changelog** honest. Do not invent older releases —
   if the local changelog only has N versions, seed those N and mark the **seed floor**.
6. After the diary update merges, publish the mandatory shared **#cassy-internal**
   harness thread: one parent plus exactly three replies ordered **Grok, Claude,
   Codex**. Follow [the release Slack rubric](../RELEASE_SLACK_RUBRIC.md), including
   its version-range, verdict/action, source-gap, and no-internal-narration rules.

**Verdict legend:** ✅ no action · 🟢 already covered · 👀 watch (touches a Cassy
dependency, verify on upgrade) · 🔧 fix shipped or follow-up task filed (id named) · 🏗 EPIC · ⏭ n/a

## Version status

Checked on soundwave, 2026-12-22.

| | Version | Evidence |
| --- | --- | --- |
| Floor Cassy enforces | **1.0.40** | The receipt in use sets it: `harness_conformance_receipts()` returns `grok-build-1.0.40-2026-09-23` (crates/cas-pty/src/conformance.rs:221) and `grok_pin_refusal` refuses only an older binary (crates/cas-delivery/src/capability.rs:608-645). |
| Newest receipt on file | **1.0.106**, result `fail` | `grok-build-1.0.106-2026-12-07.json` is embedded but not in that list, so it sets nothing. |
| Installed | **1.0.116** (`d45bc0d81417`, stable) | `grok --version`; installed Dec 21. 1.0.112 is retained in `~/.grok/downloads/`. |
| Latest stable | **1.0.116** (Dec 17) | `grok update --check` and the xstack stable pointer agree. |
| Newer, not installed | 1.0.117 (Dec 18), 1.0.118 (Dec 21), alpha only; 2.0.27 (Dec 21), unified channel | xAI per-version notes and the xstack alpha pointer. |

- **What that means:** Grok is usable at 1.0.40 or newer. Live `cas factory preflight`
  (cas 5.18.0) reports `grok: stale … capability=Available validated=1.0.40
  live_default=1.0.116`: drift, not a refusal. An older binary, a missing one or an auth
  failure is Unavailable. No complete worker matrix has passed on anything newer than
  1.0.40.
- **Does the receipt need renewing? Not to keep Grok working.** Nothing in
  1.0.107-1.0.116 changes the launch contract. Renewing would clear the `stale` label and
  restore proof 76 patches later, but the receipt version *is* the floor, so a passing
  1.0.116 receipt also makes every host below 1.0.116 Unavailable. The four required checks
  that failed at 1.0.106 (outside-worktree writes, guard failing open, usage reporting,
  peer transcripts) have since had fixes closed; no rerun has confirmed them together.
- **Grok Build 2.0 unified channel: out of scope.** Cassy neither moves hosts to 2.0.x nor
  validates it. Items below labelled "in Grok Build 2.0" do not apply to a 1.0.x host on
  the shell route, which is what Cassy launches.
- **2026-09-23 operator decision:** Defer the audit gaps for MCP discovery health, busy-worker message delivery, compaction survival, consent popups, background liveness, and memory; these are not tracked.
- **Sources:** xAI's per-version notes (`https://x.ai/cli/changelogs/1.0.N.external.md`)
  itemize every release 1.0.93-1.0.118. User-guide line numbers in the audit below are the
  1.0.116 text; those inside older entries are the text of their day.
- **Source gaps still open:** 1.0.14-1.0.16, 1.0.26-1.0.29, 0.2.102-0.2.103 and
  0.2.107-0.2.111.
- **What this sweep ran:** `--help` and `inspect --json` on 1.0.112 and 1.0.116, and
  scratch-folder TUI sessions (startup and `!` typing on both, `/mcps`, `/usage` and
  `/clear` on 1.0.116). Two short model turns ran by accident (`grok whoami`, and the long
  `!` line that exposed action 1). No interrupt was sent and no conformance matrix was
  run.

## Cassy ↔ Grok touchpoints (what a release can break)

The load-bearing surface is `crates/cas-pty/src/pty.rs::PtyConfig::grok` (instructions
constants near the top of the file). Ground truth is that code + its
"Verified against … 1.0.40" block — re-read it on upgrade rather than
trusting this diary alone.

### CLI flags (spawn args)

- **`--permission-mode bypassPermissions`** — factory workers skip interactive
  approval (Grok's analogue of Claude's bypass / Codex's `--yolo`). Any rename,
  removal, or semantic narrowing of `bypassPermissions` breaks unattended workers.
- **`--session-id <uuid>`** — fresh UUID per *new* conversation (anti-overwrite
  model, same family as Claude; not Codex's `codex-<name>-<uuid>` prefix). Phase 4
  transcript resolution keys on this exact value. Doc comment also notes short form
  `-s/--session-id` on the validated 0.2.114 binary.
- **`-m` / `--model <MODEL>`** — optional model pin when the factory requests one.
- **`--reasoning-effort <EFFORT>`** (alias `--effort` on the verified binary) —
  vocabulary minimal/low/medium/high/xhigh via `Effort::as_claude_arg()` (no
  separate `as_grok_arg`). Any "reasoning effort" changelog line is a 👀.
- **`--cwd <path>`** — worktree/working directory for the worker process.
- **`--rules <text>`** — **"Extra rules to append to the system prompt."** This is
  the load-bearing context path for factory role priming. Cassy injects
  `GROK_WORKER_INSTRUCTIONS` or `GROK_SUPERVISOR_INSTRUCTIONS` (same file). Grok's
  **SessionStart hook fires but its stdout is ignored** (delta #2) — do not assume
  Claude-style SessionStart `additionalContext` delivery on Grok.

### MCP discovery (no per-spawn `-c` override)

- Grok has **no** ephemeral per-launch MCP config flag analogous to Codex
  `-c mcp_servers.*`. Servers come from persistent discovery:
  project `.mcp.json`, `~/.claude.json`, and/or `~/.grok/config.toml`
  (`grok mcp add` writes the latter).
- Tools are namespaced **`cas__*`** on Grok (e.g. `cas__task`, `cas__coordination`)
  — **not** `mcp__cas__*` and **not** Codex's `mcp__cs__*` / `cs` prefix. Worker and
  supervisor `--rules` text must keep that prefix honest.
- Identity for `cas serve` rides ordinary **child-process env inheritance** from the
  grok process (same pattern as Claude; no `mcp_servers.*.env` TOML block).

### Process env (set on the grok child)

At minimum, `PtyConfig::grok` sets:

- `CAS_AGENT_NAME`, `CAS_AGENT_ROLE`
- `CAS_FACTORY_MODE=1` (verification-jail / factory exemptions)
- `CAS_SESSION_ID` — same UUID as `--session-id`; load-bearing identity when hooks
  cannot deliver SessionStart context
- `CAS_CLONE_PATH`, optional `CAS_ROOT`, optional `CAS_SUPERVISOR_NAME`
- `CAS_FACTORY_WORKER_CLI=grok` — **unconditional** on a grok process (cas-921f);
  required so harness-aware liveness looks under Grok paths, not Claude's
- Plus shared factory metadata / cargo / zig env helpers used by other CLIs

### Transcripts / liveness

- Grok session transcripts live under **`~/.grok/sessions/*`**, not
  `~/.claude/projects/*`. If `CAS_FACTORY_WORKER_CLI` is wrong, is-wedged/liveness
  globs the Claude tree and always resolves `None` for a real grok worker.

### Hooks posture (contrast Claude)

- Claude path: SessionStart / PreToolUse are load-bearing.
- Grok path: SessionStart stdout ignored → **`--rules` + env** carry factory
  identity and role text. Changelog lines about "hooks disabled at session start"
  or hook config are still 👀 (config surface), but do not restore Claude-style
  stdout injection unless Grok documents a behavior change.

### Touchpoint audit at 1.0.116 (2026-12-22)

Read against the installed binary, its user guide and Cassy at `9687350c08`. `inspect
--json` in a Cassy worktree is identical on 1.0.112 and 1.0.116 apart from the version;
the 1.0.106 binary is no longer on disk, so 1.0.107-1.0.112 rests on the notes.

| Touchpoint | State at 1.0.116 | Verdict |
| --- | --- | --- |
| MCP tool prefix (`cas__*`) | Still `server__tool` (07-mcp-servers.md:194; crates/cas-mux/src/backend/grok.rs `tool_prefix`). `cas` still loads from `~/.claude.json`, 9 servers in all. | ✅ no action |
| Reload Cassy (`/mcps`) | The panel still shows "MCP Servers" and "r refresh", the two strings `panel_visible` needs (supervisor_commands/reload_menu.rs), and Esc still closes it. | ✅ no action |
| AGENTS.md, CLAUDE.md, skills | With `GROK_FOLDER_TRUST=false` (backend/grok.rs:58) a worktree loads its CLAUDE.md and AGENTS.md, the global files and 115 skills. | ✅ no action |
| Hooks | SessionStart still injects nothing (10-hooks.md:98), so `--rules` stays load-bearing. Grok reads the guard's `onFailure: "block"` (10-hooks.md:286; config_gen.rs:371-388), so it now fails closed. Every session opens with "Hooks loaded with 5 errors" because Cassy writes `async: true` on five hooks (config_gen.rs:305, 342, 442, 458, 513). | 🔧 **action 3** |
| Headless | Cassy spawns only `grok --version` (cas-cli/src/cli/factory/mod.rs:1645) and `grok models` (capability.rs:659-663). | ⏭ no Cassy path |
| Interrupt | No note changes a mid-turn Ctrl+C, and the running-turn footer on 1.0.116 reads "Ctrl+c:cancel". Cassy sends one `0x03` (backend/grok.rs `turn_cancel_bytes`). Not exercised live. | ✅ no action |
| Session files | A 1.0.116 session wrote the same layout: `updates.jsonl`, `signals.json`, `events.jsonl`, `chat_history.jsonl`, `summary.json` and others. `/clear` still prints the "use /dashboard to switch between sessions" line Cassy waits for (supervisor_commands.rs:594). | ✅ no action |
| Auth | `grok models` still prints "You are logged in with grok.com". `grok whoami` and `grok team` are not commands on this build and `grok about` prints only version and channel. | ⏭ nothing to read yet |
| Plan usage | `grok usage` without a session id still exits with "can't show your plan's usage here yet", so the `/usage` panel is the only source. Cassy's reader fails once transcript text sits beside the panel (cas-cli/src/cli/limits/grok.rs:37-43). | 🔧 **action 2** |
| Plan limit reached | Cassy does not look for it on Grok: `codex_rollout_usage_limit_evidence` returns `Recovered` for any harness but Claude, Codex and agy (factory_ops/transcripts.rs:703-713). | 🔧 **action 5** |
| Commander shell line (`!`) | A burst of 64 or more characters lands as prompt text, not a shell command, on 1.0.116; 1.0.112 does the same. | 🔧 **action 1** |
| Launch flags | `--permission-mode bypassPermissions`, `--session-id`, `--cwd`, `-m`, `--reasoning-effort` and `--rules` are unchanged; the only `--help` difference from 1.0.112 is the new `--fork`. | ✅ no action |

### Recommended actions (2026-12-22)

Ranked by what a user would notice. All five are Cassy's to change. Numbers 1 and 2
behave the same on 1.0.112 or predate it, so they are not 1.0.116 regressions.

1. **A `!` command of 64 characters or more goes to the model instead of the shell. Broken
   today.** Commander's Shell writes `!<command>` to the pane in one unframed burst
   (supervisor_commands.rs, `format!("!{}", …)`, then `inject_prompt_tracked`). Grok
   1.0.116 took a 62-character burst as a shell line and a 64-character one as pasted
   prompt text; 1.0.112 also flips between 60 and 80. The supervisor then answers the
   command as a request, with permissions bypassed. Reproduced with the same bytes in a
   terminal, not through Commander. Sending `!` first and the rest after a pause kept a
   short line in shell mode; a long line sent that way is untested.
2. **The Grok usage reading fails in a normal session. Broken today.** `read_panel` wants a
   line that *starts* with "Weekly limit", but Grok draws the panel over the transcript, so
   the line reads `line 37 of ordin│  Weekly limit (X Premium+)`. A port of the parser found
   nothing at 100, 120, 160 and 200 columns with a full transcript. The test fixture has
   blank space beside those rows (cas-cli/src/cli/limits/grok.rs:37-43).
3. **Every Grok session opens with "Hooks loaded with 5 errors". Broken today, cosmetic.**
   The hooks still run, without `async`. Cassy accepted this as noise when it was a line in
   `inspect` (config_gen.rs:252-254); users now see it at every start.
4. **Preflight lists Grok gaps that are fixed. Broken today.** It still names
   `guard_tool_names`, `guard_fails_closed` and `usage`, so it tells the operator the
   worktree guard does not hold on Grok (hard-coded at crates/cas-pty/src/parity.rs:217,
   234 and 287; the work behind each is closed). The `usage` row should wait for action 2.
5. **Cassy does not notice a Grok worker that hits its plan limit. Missing.** It looks like
   any other stopped worker (factory_ops/transcripts.rs:703-713). The binary still carries
   the text "usage limit for now"; how a session file records it has not been observed.

## Index

| Grok version | Headline | Cassy verdict | Pointer |
| --- | --- | --- | --- |
| 2027-01-01 check | Messages to a busy supervisor on 1.0.122, partial (not a release) | 👀 not planned | this doc |
| 1.0.117–1.0.118 (alpha, not installed) | Dock fix · `/sessions` picker · `/side` alias · Ctrl+B background fix | ⏭ | this doc |
| 1.0.116 (installed) | "Open sidebar by default" setting · terminal and theme fixes | ✅ / ⏭ | this doc |
| 1.0.115 | Windows updater and launcher fixes · sidebar rows | ⏭ | this doc |
| 1.0.114 | `grok login` on headless Linux · terminal fixes | ✅ / ⏭ | this doc |
| 1.0.113 | `--fork` · SubagentStart context · subagents wait out rate limits · login method in `/session-info` | ✅ / 🟢 / 👀 / ⏭ | this doc |
| 1.0.112 | Hook load errors shown at start · team and sandbox fixes | 🔧 action 3 / ⏭ | this doc |
| 1.0.111 | Unreadable Claude settings warn · unresponsive service fails fast · `grok whoami` in the notes only | ✅ / 👀 / ⏭ | this doc |
| 1.0.110 | Unmatched Read/Edit/Grep rules warn · plugins from project config · sandbox fixes | ✅ / ⏭ | this doc |
| 1.0.109 | Commands survive an in-place upgrade · broken config warns · team switching | 🟢 / ✅ / ⏭ | this doc |
| 1.0.108 | Remote Control narrowed · MCP doctor names sign-in · headless exit code | ✅ / ⏭ | this doc |
| 1.0.107 | Sign-out ends the server session · paste fixes | ✅ / ⏭ | this doc |
| 2.0.5–2.0.13 (not installed) | Unified Cursor-harness CLI (`grok update --channel unified`) · `grok whoami`/`about` · stream-json headless | 👀 watch | this doc |
| 1.0.106 | `gork` alias · Shift+Tab out of Plan restores the permission mode · mostly Grok Build 2.0 fixes | ✅ / ⏭ | this doc |
| 1.0.105 | Click-copy and long-session-load fixes | ⏭ | this doc |
| 1.0.104 | `grok inspect`/`mcp doctor` name Cursor MCP servers · `/model` refresh · HTML table paste | ✅ / ⏭ | this doc |
| 1.0.103 | `/btw`, shell-link and 2.0 session-reload fixes | ⏭ | this doc |
| 1.0.102 | Plugin-install git hint · MCP startup chip removed · 2.0 fixes | ⏭ | this doc |
| 1.0.101 | `.cursor/rules/*.mdc` loading · `/context` lists loaded rules (2.0) | ✅ / ⏭ | this doc |
| 1.0.100 | Submit-hook block no longer re-sent · stream-json tool-call fields · MCP sign-in fallback | ✅ / ⏭ | this doc |
| 1.0.99 | `grok about` · `generate-rule` · `--api-key`/`--auth-token` · `--resume=-N` · MCP sign-in via client metadata | 👀 / ⏭ | this doc |
| 1.0.98 | Repeated flags accepted · MCP-sign-in URL copy · faster headless start | ✅ / ⏭ | this doc |
| 1.0.97 | `--system-prompt` path · stream-json · `--sandbox enabled` · `grok install <v>` · update safety | 🔧 **cas-150e** / ⏭ | this doc |
| 1.0.93–1.0.96 | `grok mcp list-tools/login` · `--image` · permission-prompt polish | 👀 / ⏭ | this doc |
| 1.0.92 | Headless-without-TTY prompts · `grok inspect` headless hooks · pin 52 patches stale at the time | 🔧 **cas-150e** / ✅ / 🟢 | this doc |
| 1.0.91 | `--system-prompt-file` · MCP oversized-result spill (20 KB) · headless `-p` parsing | ✅ / 👀 / ⏭ | this doc |
| 1.0.90 | Model-removed fallback · sandbox profile errors · settings saves | 🟢 / ⏭ | this doc |
| 1.0.89 | Live `grok mcp disable` · inspect MCP sources · provider-hang fix | 🟢 | this doc |
| 1.0.88 | `headers_helper` · saved model/effort on resume · UI polish | 🟢 / ⏭ | this doc |
| 1.0.86–1.0.87 | UI wording/layout polish | ⏭ | this doc |
| 1.0.85 | Ctrl+C arming · subagent turn limit · untrusted inspect | ✅ / 🟢 | this doc |
| 1.0.84 | Queued follow-ups kept · Send-now fixes | 🟢 / ⏭ | this doc |
| 1.0.83 | Welcome-screen and trust-click fixes | ⏭ | this doc |
| 1.0.82 | Trust-prompt keystroke guard · hooks identity · `grok update` delegation | ✅ / ⏭ | this doc |
| 1.0.78–1.0.81 | Update-channel messages · UI and wording polish | ⏭ / 🟢 | this doc |
| 1.0.77 | No needless MCP reconnects | 🟢 | this doc |
| 1.0.76 | Shell startup functions | 🟢 / ⏭ | this doc |
| 1.0.75 | Unloadable permission rules warn | 🟢 / ⏭ | this doc |
| 1.0.74 | Update-download safety · UTF-8 argv/env · headless Ctrl-C record | 🟢 / ⏭ | this doc |
| 1.0.73 | Failing auto-updates stop retrying | 🟢 / ⏭ | this doc |
| 1.0.72 | MCP result sent once · stdio long-line fix | 🟢 direct win | this doc |
| 1.0.71 | Hook `failClosed` · single-Ctrl+C quit option | 🔧 **cas-9c16** / 👀 | this doc |
| 1.0.70 | Duplicate camel/snake hook payload fields (observed live) | 🟢 | this doc |
| 1.0.69 | Dashboard and config-key polish | ⏭ | this doc |
| 1.0.68 | Updates no longer break running sessions | 🟢 / ⏭ | this doc |
| 1.0.67 | Shared worktree approvals · quicker quit | ⏭ | this doc |
| 1.0.65–1.0.66 | `--permission-mode plan` fix · telemetry env · theme polish | ✅ / ⏭ | this doc |
| 1.0.64 | Folder trust gates project hooks, MCP, rules and skills | 🟢 already covered | this doc |
| 1.0.63 | Hook `args` · memory index · `/fork` keeps model | ⏭ / 👀 | this doc |
| 1.0.62 | Closed-pipe CLI fixes · headless follow-up wait · 2026-10-17 parity snapshot | 🟢 / ⏭ | this doc |
| 1.0.60–1.0.61 | Resume-picker polish | ⏭ | this doc |
| 1.0.59 | Hooks honor `continue: false` | ✅ | this doc |
| 1.0.55–1.0.58 | "Minor bug fixes" only | ⏭ source-limited | this doc |
| 1.0.54 | Session-registry salvage · worktree-fork paths | 🟢 / ⏭ | this doc |
| 1.0.53 | `grok --version` creates no `.grok` · hook load errors listed | 🟢 / ⏭ | this doc |
| 1.0.52 | Shell cleanup on quit · auto-compaction · hook-output compaction | 🟢 / ⏭ | this doc |
| 1.0.51 | Bare hook commands from PATH · long-paste read · Ctrl+C with a modal | 🟢 / 👀 / ⏭ | this doc |
| 1.0.50 | Atomic writes · concurrent config saves · `--cwd` fix | 🟢 / ✅ / ⏭ | this doc |
| 1.0.49 | Hook permission prompts in every mode | ✅ | this doc |
| 1.0.48 | Tool-handling robustness | 🟢 / ⏭ | this doc |
| 1.0.47 | Faster startup with `.envrc` | ⏭ | this doc |
| 1.0.46 | Client rules preserved on rebuild · MCP source reporting | 🟢 | this doc |
| 1.0.45 | Custom agents · token-file MCP auth | ⏭ | this doc |
| 1.0.44 | Seatbelt sandbox · `/context-window` · same-file edit ordering | 🟢 / ⏭ | this doc |
| 1.0.43 | MCP prompts in minimal mode | ⏭ | this doc |
| 1.0.42 | `grok worktree create` · plugin hooks on fresh session | ⏭ | this doc |
| 1.0.41 | Crash-interrupt marker · subagent config fix | 🟢 / ⏭ | this doc |
| 1.0.40 | Generic fixes/updates; separately validated pin | ⏭ source-limited | local changelog + receipt |
| 1.0.39 | API-sourced effort · MCP argument repair · compaction/profile retention | 👀 / 🟢 | local changelog |
| 1.0.38 | Instruction-file reads · inline tool schema · subagent cancellation | 👀 / 🟢 | local changelog |
| 1.0.37 | Shell permission parsing · recommended effort default | ✅ / 👀 | local changelog |
| 1.0.36 | Managed-only hooks · background command tasks · effort/MCP auth fixes | 👀 / 🟢 / ✅ | local changelog |
| 1.0.35 | Headless MCP handshake status · daemon tool visibility · memory wiring | 🟢 / 👀 | local changelog |
| 1.0.14–1.0.16, 1.0.26–1.0.29 | No per-version notes in checked feeds | — (source gap) | this doc |
| 1.0.34 | Memory generally available · Markdown heading colors | 👀 / ⏭ | this doc |
| 1.0.33 | Structured MCP results · cancellation/session/subagent recovery · clone/skill fixes | 👀 / 🟢 | this doc |
| 1.0.32 | Pre-session config listing · first-session crash/TLS fixes | 👀 / ⏭ | this doc |
| 1.0.31 | MCP prefix retention · worktree path/scrollback/dashboard fixes | 👀 / 🟢 | this doc |
| 1.0.30 | Session timing · workflow status · tmux lag | 👀 / ⏭ | this doc |
| 1.0.25 | Hook silence · headless timeout · MCP/session/workflow fixes | 👀 / 🟢 | this doc |
| 1.0.24 | Esc no longer cancels a running turn | 🟢 already covered | this doc |
| 1.0.23 | Wrapped URL/email links | ⏭ | this doc |
| 1.0.22 | MCP precedence · permission diffs · session/subagent/workflow reliability | 👀 / 🟢 | this doc |
| 1.0.21 | Permission mode/session welcome-screen fixes | 👀 / ⏭ | this doc |
| 1.0.20 | Scroll-history viewport fix | ⏭ | this doc |
| 1.0.19 | MCP policy/session resume · headless worktree · background lifecycle | 👀 / 🟢 | this doc |
| 1.0.18 | Background hooks/startup · auth/retry · subagent/session reliability | 👀 / 🟢 | this doc |
| 1.0.17 | Mid-call MCP input and resume | 👀 | this doc |
| 1.0.13 | Response continuation · hook decisions/context · retry and MCP startup reliability | 👀 / 🟢 | this doc |
| 1.0.12 | MCP retries · interjection/subagent waits · context and recap correctness | 👀 / ✅ | this doc |
| 1.0.11 | Headless resume/permissions · session history · background wait correctness | 👀 / 🟢 | this doc |
| 1.0.10 | Linked-worktree reuse for `grok clone` | 👀 | this doc |
| 1.0.9 | MCP identity · linked worktrees · rules/workflow/subagent reliability | 👀 / 🟢 | this doc |
| 1.0.8 | MCP consent forms · workflow/subagent follow-up correctness | 👀 / ✅ | this doc |
| 1.0.7 | Startup timeout · MCP auth · permission persistence · workflow catalog | 👀 / 🟢 | this doc |
| 1.0.6 | Capability-mode removal · session startup · projected clone trees | 👀 | this doc |
| 1.0.5 | Config overrides · safe worktree reclaim · hook/session/tool robustness | ✅ | this doc |
| 1.0.4 | `GROK_SESSION_ID` · permission grants · hook/subagent/worktree/session recovery | 👀 / 🟢 | this doc |
| 1.0.3 | Faster subagent spawning · session-info and high-refresh TUI polish | 🟢 / ⏭ | this doc |
| 1.0.2 | Startup diagnostics · worktree fetch safety · hook/tool presentation | 🟢 / 👀 | this doc |
| 1.0.1 | Bounded subagents · read-only tool metadata · MCP/headless lifecycle | 👀 / 🟢 | this doc |
| 1.0.0 | MCP image reliability · permission visibility · session/task lifecycle | 👀 / 🟢 | this doc |
| 0.2.119 | Bash allow-list, plan/task, auth, and startup reliability | 👀 / ✅ | this doc |
| 0.2.118 | Session controls · doctor/compact · background-task correctness | ✅ / ⏭ | this doc |
| 0.2.117 | TLS roots · background-subagent stop · ACP task reliability | 👀 / 🟢 | this doc |
| 0.2.116 | Headless streaming JSON · undo · token-refresh reliability | 👀 / ✅ | this doc |
| 0.2.115 | Tool-result history correctness · prompt-cache reliability | 🟢 direct win | this doc |
| 0.2.114 | Session deletion · no-free-thread startup crash fix · full Cassy factory matrix | ✅ | this doc |
| 0.2.113 | MCP enable/disable · SessionEnd · auth/process/session reliability · instant cold start | 👀 / ✅ / ⏭ | this doc |
| 0.2.112 | Version policy · env/provider config · session/resume/transcripts · MCP/subagents · hooks/workflows/background lifecycle | 👀 / ✅ / ⏭ | this doc |
| 0.2.111 | Missing from available versioned local changelog evidence | — (no attributable evidence) | this doc |
| 0.2.110 | Missing from available versioned local changelog evidence | — (no attributable evidence) | this doc |
| 0.2.109 | Missing from available versioned local changelog evidence | — (no attributable evidence) | this doc |
| 0.2.108 | Missing from available versioned local changelog evidence | — (no attributable evidence) | this doc |
| 0.2.107 | Missing from available versioned local changelog evidence | — (no attributable evidence) | this doc |
| 0.2.106 | Clipboard fallback/env opt-out · scheduled tasks become background commands · minimal-mode highlighting | ✅ / ⏭ | this doc |
| 0.2.105 | Grok 4.5 defaults/effort + compaction · login-shell env · global rules discovery · MCP OAuth · background lifecycle/fleet roster | 👀 / ✅ / ⏭ | this doc |
| 0.2.104 | Persistent background-work status · idle auth recovery · error/rate-limit copy · prompt editing | 👀 / ⏭ | this doc |
| 0.2.103 | Missing from installed local changelog | — (no evidence) | this doc |
| 0.2.102 | Missing from installed local changelog | — (no evidence) | this doc |
| 0.2.101 | **grok inspect** multi-harness compatibility settings · TUI refresh cadence · queue/status/subagent polish · rate-limit copy | 👀 / ✅ / ⏭ | this doc |
| 0.2.100 | **Session picker + welcome resume** across Claude/Codex/Cursor · web-fetch artifacts · queue/multiline Enter · pane-closed resume crash · hooks honor disabled-at-start · long-turn status markers | 👀 / ✅ / ⏭ | this doc |
| *(seed floor)* | No evidence-backed versions before 0.2.100 in retained host snapshots | — | — |

---

## Entries

### 2027-01-01 — messages to a busy supervisor, checked on installed 1.0.122 (not a release entry)

Full results, limits and sources: [the harness communication spike](../spikes/2027-01-01-harness-communication.md). Labels: **[M]** measured, **[D]** documented or read in source, **[I]** inferred. Releases after 1.0.118 are not
triaged here.

Stopped early. The saved login returned 401, so every **[M]** below used a scripted stand-in for the model, one run per case.

- **A message waits for the end of the turn by default.** `GROK_FOLLOW_UP_BEHAVIOR=steer` delivers it after the current
  tool call. **[M]** → 👀 Cassy does not set it **[D]**.
- **Ctrl+B after a steered message frees a foreground command:** handed over in 1.2 s, same turn. **[M]** → 👀
- **Grok moves a foreground command to the background after 30 s;** `block_until_ms: 0` starts it there. **[M]** → 👀
  Cassy's foreground guard skips Grok **[D]**.
- **`grok agent stdio` speaks ACP v1.** A second prompt is queued; `_x.ai/interject` joins the running turn. **[M]** → 👀
  Cassy has no Grok adapter **[D]**. The call was found in the binary, not in the docs read.

### 1.0.117–1.0.118 (alpha, not installed) — dock fix · `/sessions` picker

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.117 — 2026-12-18**, **1.0.118 — 2026-12-21**). Not run.

- **`/sessions` opens the session picker, `/side` is an alias for `/btw`, Ctrl+B no longer
  loses a backgrounded command's output, dock and sidebar polish.** → ⏭ **n/a:** Cassy
  sends none of these commands or keys.

### 1.0.116 — "Open sidebar by default" · terminal and theme fixes (installed)

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.116 — 2026-12-17**) and live probes.

- **A setting controls whether the sidebar opens on wide terminals (default on, 140
  columns or wider).** → ✅ **no action.** It applies only where the sidebar feature is
  enabled; a 200-column session here opened without one, so Cassy's screen reads are
  unaffected.
- **Theme detection, text cursor, math rendering, project dock, Windows keyboard input.**
  → ⏭ **n/a.**

### 1.0.115 — Windows updater and launcher fixes

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.115 — 2026-12-16**).

- **Config rules pasted with backticks are detected as holding keys; typed `/compact`
  shows in paginated history; more sidebar rows; two Windows fixes.** → ⏭ **n/a:** no
  Cassy path reads any of these.

### 1.0.114 — `grok login` on headless Linux

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.114 — 2026-12-15**).

- **`grok login` no longer starts an invisible browser on a headless Linux machine.** → ✅
  **no action.** Cassy never runs `grok login`; it tells the user to sign in
  (capability.rs:684).
- **GNU screen, Ghostty over SSH, changes-panel and math-rendering fixes.** → ⏭ **n/a.**

### 1.0.113 — `--fork` · SubagentStart context · rate-limit waits

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.113 — 2026-12-14**) and the `--help` diff.

- **SubagentStart hooks can add context to a subagent, and a non-zero exit never blocks
  it.** → 🟢 **covered.** Cassy's SubagentStart hook already returns context in this form;
  it matches only `task-verifier` (config_gen.rs:421-425).
- **Subagents wait through rate limits and retry.** → ✅ **no action:** inside Grok's own
  turn. A worker that reaches its plan limit is a separate gap (action 5).
- **`grok --fork` starts a new session from an existing one.** → ⏭ **n/a:** Cassy starts
  every Grok session fresh with its own `--session-id`.
- **`/session-info` shows the login method (OAuth, API key or none).** → ⏭ **n/a:** panel
  only, no machine-readable form.
- **Tools from SSE MCP servers finish loading.** → ✅ **no action:** `cas` is a stdio
  server.
- **Pasted text no longer shows its first characters as typed input.** → 👀 **watch — same
  input path.** Cassy types into Grok unframed (backend/grok.rs
  `requires_bracketed_paste_injection: false`) and Grok guesses which bursts are pastes.
  The guess that misroutes long `!` lines (action 1) is the same on 1.0.112 and 1.0.116.
- **Quit confirmations over viewers and modals, Windows login locks, voice, `/feedback`,
  Grok Build 2.0 history fixes.** → ⏭ **n/a.**

### 1.0.112 — hook load errors shown at start · team and sandbox fixes

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.112 — 2026-12-11**) and live startup on 1.0.112 and 1.0.116.

- **Hook load errors are shown when a session starts or hooks reload.** → 🔧 **action 3.**
  With Cassy's hook settings both binaries open with "Hooks loaded with 5 errors. See
  /hooks or grok inspect." The five are Cassy's own `async: true` fields
  (config_gen.rs:305, 342, 442, 458, 513).
- **`grok -p` waits briefly for the team's plugin setting.** → ⏭ **n/a:** Cassy never runs
  `grok -p`.
- **An API-key-only session uses that key's team.** → ✅ **no action:** Cassy passes Grok
  no team.
- **About twenty team-switch, logout, sandbox and Remote Control fixes; long commands no
  longer stall Grok while it judges them.** → ⏭ **n/a:** Cassy sets no Grok sandbox
  profile and switches no teams.

### 1.0.111 — Claude settings warnings · unresponsive service fails fast

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.111 — 2026-12-10**).

- **An unreadable Claude settings file now produces a warning.** → ✅ **no action.** Grok
  reads Cassy's `.claude/settings.json`; `inspect` loads its 17 permission rules and skips
  none.
- **Sessions fail promptly when the background service is unresponsive.** → ✅ **no
  action:** Cassy launches without `--leader`.
- **`grok whoami` and `grok team list` show the team in use.** → 👀 **watch — do not probe
  with it.** On this 1.0.116 install `whoami` is not a command: Grok takes it as a prompt
  and starts a model turn.
- **Logout clears SuperGrok state; hooks under network profiles use the sandbox proxy;
  dashboard, Remote Control and startup-error wording.** → ⏭ **n/a.**

### 1.0.110 — unmatched permission rules warn · plugins from project config

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.110 — 2026-12-10**).

- **A Read, Edit or Grep rule that matches no path warns at session start.** → ✅ **no
  action:** `inspect` reports no skipped rules for Cassy's settings. The scratch session,
  which used the same settings, showed no such warning.
- **A turn refused for a missing access scope opens the xAI sign-in page once.** → ✅ **no
  action:** it concerns the account's plan, and Cassy reads no such screen.
- **A trusted project can enable plugins from its own `.grok/config.toml`.** → ⏭ **n/a:**
  Cassy ships no Grok plugins.
- **Sandbox, submodule, signed-commit, Remote Control and 2.0 fixes.** → ⏭ **n/a.**

### 1.0.109 — commands survive an in-place upgrade · team switching

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.109 — 2026-12-09**).

- **Commands keep running after an upgrade replaces the Grok executable.** → 🟢 **direct
  win.** Grok updates itself and Cassy sets no Grok version bound, so a long-running worker
  can be upgraded underneath.
- **A broken `.grok/config.toml` and invalid `--allow`/`--deny` rules are reported in the
  session.** → ✅ **no action:** Cassy passes neither flag.
- **Folder-trust errors name the sandbox.** → ✅ **no action:** workers launch with folder
  trust off (backend/grok.rs:58).
- **`/team`, `grok team switch`, team lines in `whoami`/`about`, Remote Control and Windows
  fixes.** → ⏭ **n/a.**

### 1.0.108 — Remote Control narrowed · MCP doctor and headless fixes

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.108 — 2026-12-08**).

- **Breaking: Remote Control no longer lets this computer control others.** → ✅ **no
  action:** Cassy does not use Grok's Remote Control.
- **`grok mcp doctor` names servers that need sign-in; trust hints quote the right
  command.** → ✅ **no action:** Cassy does not run the doctor.
- **Headless runs take their exit code from the final turn.** → ⏭ **n/a:** no headless
  path.
- **Switching models no longer fails after protected reasoning.** → ✅ **no action:** a
  plain fix for a supervisor whose model is switched mid-session.
- **Hooks run from a subfolder of a trusted repository under strict or minimal profiles;
  git works in worktrees under the workspace profile.** → ⏭ **n/a:** Cassy sets no Grok
  sandbox profile.
- **Grok Build 2.0 history, fork and rewind fixes.** → ⏭ **n/a.**

### 1.0.107 — sign-out ends the server session · paste fixes

Reviewed 2026-12-22. Source: xAI per-version notes (**1.0.107 — 2026-12-07**).

- **`/logout` ends a browser sign-in on the server, not only on this computer.** → ✅ **no
  action:** Cassy never signs Grok out. A user who does signs that login out for running
  workers too, and preflight then reports the auth failure (capability.rs:677-685).
- **SuperGrok sign-in, @ picker and paste fixes, npm update hints, Grok Build 2.0 session
  fixes.** → ⏭ **n/a.**

### Grok Build 2.0.5–2.0.13 (not installed) — unified Cursor-harness CLI

Reviewed 2026-12-07. Source: [xAI's official changelog](https://x.ai/build/changelog)
via Exa, **2.0.5 — Nov 30** through **2.0.13 — Dec 5**. Nothing here was run; the
installed binary is 1.0.106 on the legacy channel.

- **2.0 merges Grok's TUI with Cursor's agent harness** (third-party models, JS
  workflows, agent messaging, Remote Control, cloud send) and is reached with
  `grok update --channel unified`, keeping settings, MCP servers, skills, hooks
  and sessions. → 👀 **watch — channel.** Cassy's launch contract (flags, `cas__*`
  MCP, `.claude/settings.json` hooks, `~/.grok/sessions/*`, `--rules`) is
  validated only on the 1.0.x harness; the in/out-of-scope decision rides the
  filed pin task **cas-150e**.
- **`grok whoami`, `grok about` (text/JSON), `--api-key`/`--auth-token`.** → 👀
  **watch — auth probe.** A real account probe could replace the `grok models`
  call (cas-cli/src/capability.rs:610) and the Unknown hub row
  (cas-cli/src/hub/accounts.rs:93-118); on 1.0.106 `grok about` is only an alias of
  `grok version` (version and channel, no account) and `grok whoami` is absent, so
  nothing to build yet and nothing filed.
- **Cursor rule/MCP discovery (`.cursor/rules/*.mdc`, `~/.cursor/mcp.json`),
  `/context` listing loaded AGENTS.md, headless `--output-format stream-json`,
  `--system-prompt` file path, `--resume=-N`, `--add-dir`, `grok acp`.** → ⏭
  **n/a** until the channel decision; Cassy launches an interactive PTY.

### 1.0.106 — `gork` alias · Plan-mode permission restore · Grok Build 2.0 fixes

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.106 — 2026-12-06**), plus
live `grok --version`, `--help`, `version --json` and `inspect --json` on 1.0.106 and
an A/B diff against the retained 1.0.92 binary (the audit above has since moved to 1.0.116).

- **`gork` is a command alias for the same CLI.** → ✅ **no action.** Cassy spawns
  `grok` by name.
- **Shift+Tab out of Plan restores the previous permission mode.** → ✅ **no
  action:** workers launch `--permission-mode bypassPermissions` and never enter Plan
  (pty.rs:1941-1942).
- **Terminal and selection polish (Ctrl+], VS Code/Cursor terminal reply, drag copy)
  and faster session-content search.** → ⏭ **n/a.**
- **Thirteen fixes labelled "in Grok Build 2.0"** (login refresh, `/loop`, HTTP/1.1
  fallback, third-party-model compaction, fork `/compact`). → ⏭ **n/a** until the
  2.0 channel decision in **cas-150e**.
- **Pin and docs.** The install is **66 patches past the pin**; **cas-150e** carries
  the receipt and policy work. The on-disk user guide now describes 1.0.106.

### 1.0.105 — click-copy and long-session-load fixes

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.105 — 2026-12-05**; alpha
pointer only on the xstack catalog).

- **Clicking beside text on the question card or dashboard peek no longer copies
  stray characters.** → ⏭ **n/a.**
- **Long session loads no longer drop earlier turns after 30 seconds.** → ⏭ **n/a:**
  a resume behavior; Cassy resumes no Grok sessions.

### 1.0.104 — Cursor MCP servers named in `inspect` · `/model` refresh · HTML table paste

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.104 — 2026-12-04**; the
xstack catalog lists it as the stable pointer on 2026-12-05).

- **`grok inspect` and `grok mcp doctor` name servers from `~/.cursor/mcp.json` or a
  project's `.cursor/mcp.json`, and doctor quotes a working `--trust` command.** → ✅
  **no action.** It only reports what Grok already loaded: `inspect` on both 1.0.92 and
  1.0.106 lists four servers from `~/.cursor/mcp.json` beside Cassy's `cas`.
- **`/model` shows newly added models when opened; tables paste as HTML.** → ⏭ **n/a.**
- **`grok usage` on a `/btw` session includes the source session's usage, and about
  ten other Grok Build 2.0 queue, rewind and `/compact` fixes.** → ⏭ **n/a.**

### 1.0.103 — `/btw` · shell-link and 2.0 session-reload fixes

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.103 — 2026-12-03**).

- **Collapsed shell commands drop the separate link row; folded `/btw` rows scroll
  into view; `/compact`, `/rewind` and `/context` fixes in Grok Build 2.0.** → ⏭
  **n/a:** TUI behavior Cassy does not read or drive.
- **Reading saved session details no longer stalls a 2.0 session when slow.** → ⏭
  **n/a.**

### 1.0.102 — plugin-install git hint · MCP startup chip removed · 2.0 fixes

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.102 — 2026-12-02**).

- **The MCP startup chip leaves the top row (`/mcps` still lists each server).** → ⏭
  **n/a.** No Cassy code matches Grok's startup chip, `Retrying` rows or other TUI
  text (searched cas-cli/src and crates).
- **Plugin install failures explain a missing git; failed plugin auto-updates are
  reported; the installer prints one line on success.** → ⏭ **n/a:** Cassy installs no
  Grok plugins.
- **Sign-in shows why an account was refused, `/context`, `/rewind` and Send Now
  fixes, and an Execute-script kill fix (all Grok Build 2.0).** → ⏭ **n/a.**

### 1.0.101 — `.cursor/rules/*.mdc` loading · 2.0 rewind, fork and `/compact` fixes

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.101 — 2026-12-02**).

- **`.cursor/rules/*.mdc` files load by their frontmatter (`alwaysApply`, `globs`,
  `description`).** → ✅ **no action.** Cassy generates no `.cursor/rules` file (no
  match in cas-cli/src or crates); Grok's Cursor-compat surfaces were already enabled
  by default on 1.0.92 (`externalCompat` in `inspect`).
- **A failed start with exit status 127 explains the shell could not find the
  command; `/context` lists loaded AGENTS.md and rules (2.0).** → ⏭ **n/a.**
- **Fork-into-worktree, rewind and `/compact` fixes, dashboard `+ N more`.** → ⏭
  **n/a.**

### 1.0.100 — submit-hook block no longer re-sent · stream-json tool-call fields

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.100 — 2026-12-02**; the
xstack catalog lists it as the enterprise pointer).

- **A prompt blocked by a submit hook is not sent to the model on the next turn.** →
  ✅ **no action.** Cassy's UserPromptSubmit handlers
  (cas-cli/src/hooks/handlers/handlers_middle/prompt_capture.rs, factory_inbox.rs)
  emit no block decision, so no Cassy turn is affected. The block mechanics are
  documented at 10-hooks.md:118.
- **Headless `--output-format stream-json` writes file reads as `readToolCall` and
  shell commands as `shellToolCall`.** → ⏭ **n/a:** Cassy has no headless path.
- **MCP sign-in continues when the saved credential store cannot be read; `--add-dir`
  works again in Grok Build 2.0; fork, rewind and Send Now fixes.** → ⏭ **n/a:** the
  `cas` MCP server is stdio with no OAuth.

### 1.0.99 — `grok about` · `generate-rule` · `--api-key`/`--auth-token` · `--resume=-N`

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.99 — 2026-12-01**).

- **`grok about` shows version, account and system details in text or JSON.** → 👀
  **watch — auth probe.** On the installed 1.0.106 `about` is an alias of `grok
  version` and prints only `{"currentVersion","channel"}`: no account detail reaches
  the 1.0.x harness, so there is nothing for the `grok models` probe
  (cas-cli/src/capability.rs:610) or the Unknown hub row
  (cas-cli/src/hub/accounts.rs:93-118) to read. Nothing filed.
- **`--api-key` and `--auth-token` flags match their environment variables;
  `[auth]` command changes take effect; MCP sign-in works with client-metadata-only
  servers.** → ⏭ **n/a:** neither flag appears in 1.0.106's `grok --help` (a 2.0
  surface) and Cassy uses neither.
- **`--resume=-N` resumes the Nth most recent session; `grok generate-rule` writes
  rule files interactively; tool lists from flags and headers combine the same with
  `-p`.** → ⏭ **n/a:** Cassy starts a fresh `--session-id` per conversation
  (pty.rs:1943-1944) and ships its own rules through `--rules`.
- **Cloud-send (`&`, `grok cloud send`), remote-control, attachment-order and
  reconnect fixes; faster image checks and cloud uploads.** → ⏭ **n/a.**

### 1.0.98 — repeated flags accepted · faster headless start

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.98 — 2026-12-01**). The
official changelog page and Havoptic list no items for it; the first-party file does.

- **Repeated flags are accepted: switches turn on, single-value flags keep the last
  value, tool lists join.** → ✅ **no action.** Cassy passes each Grok flag once
  (`--rules` at pty.rs:1965, `--permission-mode` at pty.rs:1942).
- **`--stream-partial-output` refuses early in text/json headless runs; faster headless
  start; clearer `grok update` write and network errors; marketplace `list --format
  json`; MCP sign-in URLs easier to copy over SSH or tmux.** → ⏭ **n/a.**

### 1.0.97 — `--system-prompt` path · stream-json · `--sandbox enabled` · `grok install <v>`

Reviewed 2026-12-07. Source: xAI per-version notes (**1.0.97 — 2026-11-30**). Also
without items on the official page and Havoptic.

- **`grok install <version>` is an alias for `grok update --version <version>`; `grok
  update` refuses a download that reports the wrong version, and automatic updates no
  longer get stuck after one.** → 🔧 **recorded on cas-150e** as pin-policy input.
  These and Grok's documented version bounds (`[cli] maximum_version`,
  `GROK_MAXIMUM_VERSION`, `auto_update`; 05-configuration.md:636-673) are the levers
  for holding a validated build; Cassy sets none of them (no match in cas-cli/src or
  crates).
- **`--system-prompt` accepts a file path; `--sandbox enabled` starts the workspace
  sandbox; headless `--output-format stream-json`; `NODE_EXTRA_CA_CERTS` trusted for
  HTTPS and MCP.** → ⏭ **n/a:** Cassy's role text rides `--rules` (pty.rs:1965) and
  passes neither flag; it has no headless path.
- **Session pickers show open sessions; `--resume=-1`; nested subagents indent in the
  Tasks pane; marketplace `--git-ref`; auto-theme detection; shell integration without
  the welcome card.** → ⏭ **n/a.**

### 1.0.93–1.0.96 — `--image` · `grok mcp list-tools` · permission-prompt polish

Reviewed 2026-12-07. Source: xAI per-version notes (1.0.93 — Nov 20, 1.0.94 — Nov 25,
1.0.95 and 1.0.96 — Nov 30).

- **`grok mcp list-tools <name>` / `grok mcp login <name>` (1.0.94).** → 👀
  **watch — MCP discovery health.** A CLI probe for the audit gap the operator
  deferred on 2026-09-23; the audit stays deferred, so nothing is filed.
- **`--image` for headless prompts, `grok wrap` paste, API-key retry, approval
  card/prompt fixes, subagent label wording.** → ⏭ **n/a:** Cassy has no headless
  path and launches `bypassPermissions`.
- **`--sandbox disabled` starts unconfined when no such profile exists.** → ⏭
  **n/a:** Cassy never passes `--sandbox`.
- **Queued follow-ups send after one second even when Enter repeats (1.0.93), then
  immediately again (1.0.94).** → ⏭ **n/a:** busy-worker message delivery is a
  deferred audit gap (2026-09-23).

### 1.0.92 — headless-without-TTY prompts · `grok inspect` headless hooks · MCP images

Backfilled 2026-12-07. Sources: local `~/.grok/CHANGELOG.md` (**1.0.92 — 2026-11-19**),
xAI changelog, and live `grok --version` / `grok inspect --json` / `grok --help`.

- **A positional prompt without `-p` now runs headless when the process has no
  terminal.** → ✅ **no action.** Cassy's PTY launch always has a TTY and appends
  `-- <prompt>` (crates/cas-pty/src/pty.rs:1222).
- **`grok inspect` shows the hooks a headless run would load, with folder-trust
  notes.** → 🟢 **diagnostic win.** Run in this Cassy worktree it reports Grok
  1.0.92 on `stable`, 13 hooks loaded from `.claude/settings.json` (incl.
  `cas hook PreToolUse`, vendor claude, enabled), the `cas` stdio MCP server from
  `~/.claude.json`, CLAUDE.md + AGENTS.md as project instructions, and five hook
  load errors (`async` unsupported). The fail-open hook behavior it exposes is
  filed as **cas-9c16** (cas-cli/src/cli/hook/config_gen.rs:410-425).
- **Headless streaming/JSON includes MCP image results; headless runs stop after
  5 minutes of no model output (local notes only); resume-error wording,
  `grok wrap` paste, `file://` links, minimal-mode question cards.** → ⏭ **n/a:**
  Cassy never spawns `grok -p`/`grok agent` — its only Grok subprocesses are
  `grok models` (cas-cli/src/capability.rs:610) and `grok --version`
  (cas-cli/src/cli/factory/mod.rs:2289).
- **Grok no longer watches every directory to track the git branch.** → 🟢 **host
  performance win** for large worktrees.
- **Version vs pin.** The install is 52 patches past the 1.0.40 pin and live
  `cas factory preflight` reports `grok: stale ... capability=Unavailable
  validated=1.0.40 live_default=1.0.92`. → 🔧 **filed cas-150e**
  (cas-cli/src/capability.rs:594-607, cas-cli/src/factory_preflight.rs:1110-1140).

### 1.0.91 — `--system-prompt-file` · MCP oversized-result spill · headless `-p` parsing

Backfilled 2026-12-07. Source: local `~/.grok/CHANGELOG.md`, **1.0.91 — 2026-11-19**.

- **`--system-prompt-file <path>` loads a system-prompt override from a file.** →
  ✅ **no action.** Cassy appends role text with `--rules` (an append, not a
  replacement) and keeps doing so.
- **Direct MCP tool calls truncate oversized results and spill them to files.**
  → 👀 **watch — large MCP replies.** The documented cap is 20,000 bytes
  (`GROK_MAX_MCP_OUTPUT_BYTES` overrides; ~/.grok/docs/user-guide/07-mcp-servers.md:45-47).
  Cassy pages its task/notes reads at ≤1,600 bytes by default, but no Cassy
  tool reply was measured against the cap in this sweep, so nothing is filed;
  recheck if a Grok worker reports a truncated Cassy reply.
- **`-p` accepts flags after it and reads bare `-p` from stdin; headless JSON
  errors keep earlier reply text; fork offers; hooks list shows timeouts; Konsole
  wheel.** → ⏭ **n/a** (no Cassy headless path, TUI polish).

### 1.0.90 — model-removed fallback · sandbox profile errors · settings saves

Backfilled 2026-12-07. Source: local `~/.grok/CHANGELOG.md`, **1.0.90 — 2026-11-18**.

- **Sessions switch models when their model leaves the available list; resumed
  long sessions show older history first; background tasks interrupted by quitting
  show as cancelled.** → 🟢 **host reliability win** for pinned `-m` workers and
  resume.
- **Settings saves write only changed keys.** → 🟢 **host win** (`grok mcp add`
  writes `~/.grok/config.toml`; fewer clobbered keys).
- **Sandbox profile failures are reported and `sandbox.toml` unknown keys error.**
  → ⏭ **n/a:** Cassy does not use Grok's sandbox.
- **Hosted-connector re-auth in `/mcps`, subagent card replies, `/compact` outcome
  ordering, goal-pause explanation, worktree fork titles, LaTeX/caret/tab-list
  fixes.** → ⏭ **n/a** (interactive UI).

### 1.0.89 — live `grok mcp disable` · inspect MCP sources · provider-hang fix

Backfilled 2026-12-07. Source: Havoptic, **1.0.89 — 2026-11-17**.

- **`grok mcp disable`/`enable` now stops or starts servers inside running TUI
  sessions; `grok inspect` names the project `.grok/config.toml` or `.mcp.json`
  that defines an MCP server.** → 🟢 **host MCP-lifecycle and diagnostic wins**
  for persistent `cas__*` discovery.
- **Turns and compaction no longer hang when a provider connects but never sends a
  response.** → 🟢 **host reliability win** (a silent provider no longer stalls
  the turn).
- **`/rename`, `/models`, `/hooks` file names, workflow viewer, answer shortcuts,
  Ctrl+W, hint tweaks.** → ⏭ **n/a** (interactive UI).

### 1.0.88 — `headers_helper` · saved model/effort on resume · UI polish

Backfilled 2026-12-07. Source: Havoptic, **1.0.88 — 2026-11-16** (list truncated by the mirror).

- **MCP servers can supply dynamic request headers with `headers_helper`.** → ⏭
  **n/a:** `cas serve` is a local stdio server with no remote auth headers.
- **Loaded sessions keep their saved model and effort even when the first model
  list fetch fails; an empty hook file loads without error.** → 🟢 **host
  reliability win.**
- **Dashboard, `/resume` minimal mode, tasks pane, sign-in and theme polish.** →
  ⏭ **n/a.**

### 1.0.86–1.0.87 — UI wording/layout polish

Backfilled 2026-12-07. Source: Havoptic, **1.0.86 — 2026-11-14**, **1.0.87 — 2026-11-14**.

- Consistent capitalization/ellipsis/punctuation, narrow-terminal and wide-glyph
  fixes, minimal-mode `/mcps`, link hover, permission-card typing as feedback,
  macOS microphone hint, clearer `grok -p --resume` errors. → ⏭ **n/a:** TUI-only;
  no launch flag, hook, MCP, env or transcript contract is named.

### 1.0.85 — Ctrl+C arming · subagent turn limit · untrusted inspect

Backfilled 2026-12-07. Source: Havoptic, **1.0.85 — 2026-11-13**.

- **A second Ctrl+C within one second arms quit instead of cancelling the next
  queued prompt.** → ✅ **no action.** Cassy's urgent interrupt sends exactly one
  Ctrl+C (`turn_cancel_bytes`, crates/cas-mux/src/pane/mod.rs:1838-1842) and the
  1.0.40 receipt exercised it; a lone press still cancels the turn.
- **Subagent hitting its turn limit returns its work and wakes the parent;
  follow-ups sent into a running turn are no longer dropped when it stops at its
  cap; Ctrl+C cancels a queued `/compact`.** → 🟢 **host reliability wins.** The
  operator-deferred busy-worker delivery audit (2026-09-23) is unchanged.
- **`grok inspect` hides plugin hooks and LSP servers in an untrusted folder,
  matching a session.** → 🟢 **diagnostic win**, consistent with the folder-trust
  verdict in 1.0.64.
- **Unknown/disabled slash commands now get a direct reply; skills expand
  `${ARGUMENTS}`; `--fork-session` alone starts a new session; headless output
  paragraphs; resume search.** → ⏭ **n/a:** Cassy messages are prose, not slash
  commands, and it uses none of these flags.

### 1.0.84 — queued follow-ups kept · Send-now fixes

Backfilled 2026-12-07. Source: Havoptic, **1.0.84 — 2026-11-12**.

- **Queued follow-ups are no longer lost when a permission prompt is rejected or
  cancelled; Send-now/double-Enter no longer cancel a turn the first press
  started.** → 🟢 **host input-reliability win** for busy-pane message delivery
  (the deferred audit stays deferred).
- **Model picker live updates, settings write ordering, `grok update` copy
  messages, short-terminal crashes.** → ⏭ **n/a.**

### 1.0.83 — welcome-screen and trust-click fixes

Backfilled 2026-12-07. Source: Havoptic, **1.0.83 — 2026-11-11**.

- **A click after accepting the consent notice or trusting a folder no longer acts
  on the next screen.** → ⏭ **n/a:** Cassy workers skip the trust prompt (see
  1.0.64). Tiny-terminal welcome layout and Windows MinGit TLS are ⏭ **n/a**.

### 1.0.82 — folder-trust keystroke guard · hooks identity · `grok update` delegation

Backfilled 2026-12-07. Source: Havoptic, **1.0.82 — 2026-11-11**.

- **The folder-trust prompt ignores keystrokes typed before it appears.** → ✅
  **no action.** Worker worktrees never see it (`GROK_FOLDER_TRUST=false`,
  crates/cas-mux/src/backend/grok.rs:52-58); only the operator's own checkout
  prompts, and the guard helps there.
- **Hooks no longer share an identity when Grok's own Node settings are present;
  `grok update` delegates to the self-updating build in `~/.grok/bin`.** → ⏭
  **n/a:** Cassy never runs `grok update`; its Grok install hint is the
  `install.sh` one-liner (cas-cli/src/cli/hub_service.rs:210), whose default
  channel is `stable` (not resolved to a build in this sweep).
- **New minimal sandbox profile, `grok -p --resume` validation, no needless
  headless turn-summary calls, Windows/IME/browser sign-in fixes.** → ⏭ **n/a.**

### 1.0.78–1.0.81 — update-channel messages · UI and wording polish

Backfilled 2026-12-07. Source: Havoptic, **1.0.78 — 2026-11-06**, **1.0.79 —
11-08**, **1.0.80 — 11-09**, **1.0.81 — 11-11**.

- `grok update --channel` errors for npm/Homebrew installs, faster `grok export`,
  `/rewind` paging, `/doctor` tmux-Esc warning, vim mode, link cards, narrow-
  terminal and legacy-Windows rendering, and the 1.0.81 wording-consistency sweep.
  → ⏭ **n/a:** none touches a Cassy flag, hook, MCP, env or transcript contract.
- **Faster Linux startup when the system bus is slow (1.0.80).** → 🟢 **host
  performance win.**

### 1.0.77 — no needless MCP reconnects

Backfilled 2026-12-07. Source: Havoptic, **1.0.77 — 2026-11-05**.

- **MCP server connections no longer restart unnecessarily on session reloads or
  updates.** → 🟢 **direct host win** for the long-lived stdio `cas serve` child
  (fewer restarts of the MCP server mid-session).
- **Kitty keyboard query, quote copy, footer context after rewind.** → ⏭ **n/a.**

### 1.0.76 — shell startup functions

Backfilled 2026-12-07. Source: Havoptic, **1.0.76 — 2026-11-04**.

- **Shell commands handle startup functions containing special characters; Ctrl+L
  redraw.** → 🟢 **host win** for worker shells; ⏭ **n/a** for the redraw.

### 1.0.75 — unloadable permission rules warn

Backfilled 2026-12-07. Source: Havoptic, **1.0.75 — 2026-11-04**.

- **Permission rules that fail to load, such as an invalid `.claude/settings.json`,
  warn when a session opens instead of being skipped silently.** → 🟢 **host
  diagnostic win.** Cassy generates that file (cas-cli/src/cli/hook/config_gen.rs);
  the live inspect shows 17 permissions loaded and 0 skipped.
- **Disabling a project's hook applies per repository; `grok --resume <id>` opens in
  the recorded folder; skill toggles save only `[skills].disabled`.** → ⏭ **n/a:**
  Cassy launches each new conversation with a fresh `--session-id`, not `--resume`.
- **Rendering, link-click, narrow-terminal and Windows-console fixes.** → ⏭ **n/a.**

### 1.0.74 — update-download safety · UTF-8 argv/env · headless Ctrl-C record

Backfilled 2026-12-07. Source: Havoptic, **1.0.74 — 2026-11-03** (list truncated by the mirror).

- **A failed-check `grok update --force-reinstall` keeps the working binary; empty
  installer downloads keep the install; non-UTF-8 argv/env no longer crash grok;
  `grok logout` stays signed out when another Grok refreshes.** → 🟢 **host
  reliability wins** for a CLI that auto-updates underneath running factories.
- **Headless runs stopped by Ctrl-C/SIGTERM close their JSON stream; confined
  sandboxes never self-update.** → ⏭ **n/a:** no Cassy headless or sandbox path.
- **`/mcps` sign-in URL panel, `@` paths outside the workspace, subagent message
  rows, Windows exits, macOS sandbox freeze.** → ⏭ **n/a.**

### 1.0.73 — failing auto-updates stop retrying

Backfilled 2026-12-07. Source: Havoptic, **1.0.73 — 2026-10-28**.

- **Automatic updates stop retrying a new version that fails to start on this
  machine until a newer version ships.** → 🟢 **host win** against a host silently
  swapping a broken build under the exact-version pin (see **cas-150e**).
- **`--restore-code` stash handling, multiline default, Gruvbox theme, Windows
  keys.** → ⏭ **n/a.**

### 1.0.72 — MCP result sent once · stdio long-line fix

Backfilled 2026-12-07. Source: Havoptic, **1.0.72 — 2026-10-27**.

- **MCP tools built with FastMCP or the official MCP SDK send their result to the
  model once instead of twice (about half the context per call).** → 🟢 **direct
  host win.** `cas serve` is built on `rmcp` (cas-cli/Cargo.toml:188) and some
  tools return `structured_content` beside text (cas-cli/src/mcp/tools/types/memory.rs:153),
  the duplicate-payload shape this fixes; the saving was not measured here.
- **Stdio MCP servers no longer lose part of a long reply line, such as a large
  tool list, when a read is interrupted.** → 🟢 **direct host win** for the stdio
  `cas serve` transport (a lost tail of the tool list would hide tools); not
  reproduced here.
- **Clickable paths/PR numbers/subagent ids, workflow detail view, `/delete`
  default, custom-model schema fix, plan-review keys.** → ⏭ **n/a.**

### 1.0.71 — hook `failClosed` · single-Ctrl+C quit option

Backfilled 2026-12-07. Source: Havoptic, **1.0.71 — 2026-10-26**.

- **Hooks accept `"failClosed": true`: a timed-out or crashed `PreToolUse` or
  `UserPromptSubmit` hook then denies the tool or blocks the prompt.** → 🔧
  **action — filed cas-9c16.** Hooks fail open by default
  (~/.grok/docs/user-guide/22-permissions-and-safety.md:459) and Cassy's
  PreToolUse guard is written without `onFailure`/`failClosed`
  (cas-cli/src/cli/hook/config_gen.rs:410-425) on workers launched with
  `bypassPermissions` (crates/cas-pty/src/pty.rs:1940-1943). The in-process H-01
  fail-closed deny exists only on the Codex native route
  (cas-cli/src/cli/hook/native_pre_tool.rs:5-9, cas-cli/src/cli/hook.rs:331-345);
  Grok runs the generic `execute_event` path (hook.rs:314-327), where a handler
  error exits non-zero and the call proceeds.
- **`ui.single_ctrl_c_quit = true` lets one Ctrl+C quit when nothing would be
  lost.** → 👀 **watch — interrupt.** Default is unchanged and the operator's
  `~/.grok/config.toml` does not set it; if it is ever enabled, Cassy's single
  Ctrl+C interrupt (pane/mod.rs:1838-1842) could quit an idle worker.
- **Vim editing, image chips, feedback draft rows, slash-menu reopen fix.** → ⏭
  **n/a.**

### 1.0.70 — hook payload fields (observed live)

Backfilled 2026-12-07. Source: Havoptic, **1.0.70 — 2026-10-23**, plus Cassy's own
captured payload.

- **The published notes are UI-only (answered-question spacing, `/plugins`
  counts), but the official 1.0.70 binary's native SessionStart payload carries
  duplicate camelCase and snake_case fields.** → 🟢 **already covered.** Cassy
  accepts both (commit d40f15d6fa; fixture `grok-1.0.70-session-start.json`
  parsed at crates/cas-core/src/hooks/types.rs:1081-1091).

### 1.0.69 — dashboard and config-key polish

Backfilled 2026-12-07. Source: Havoptic, **1.0.69 — 2026-10-23**.

- **Dashboard grouping and `/resume` across folders, retired `[ui] simple_mode`,
  `grok doctor` flags leftover `vim_mode`, quicker quit.** → ⏭ **n/a:** TUI and
  config-key housekeeping.

### 1.0.68 — updates no longer break running sessions

Backfilled 2026-12-07. Source: Havoptic, **1.0.68 — 2026-10-22**.

- **Running Grok sessions survive an update deleting their binary.** → 🟢 **host
  reliability win** for factories running while the host auto-updates.
- **Worktree create/fork copy diagnostics, vim setting, image placeholders, theme
  band.** → ⏭ **n/a:** Cassy creates worktrees with git itself and never uses
  `grok worktree`.

### 1.0.67 — shared worktree approvals · quicker quit

Backfilled 2026-12-07. Source: Havoptic, **1.0.67 — 2026-10-21**.

- **Worktrees reuse saved "always allow" answers from the main checkout; quitting a
  session with hooks is faster; headless `-p` exits when work is done.** → ⏭
  **n/a:** workers run `bypassPermissions` and Cassy has no headless path.

### 1.0.65–1.0.66 — plan mode flag · telemetry env · theme polish

Backfilled 2026-12-07. Source: Havoptic, **1.0.65 — 2026-10-20**, **1.0.66 — 2026-10-20**.

- **`--permission-mode plan` now starts in plan mode as documented.** → ✅ **no
  action.** Cassy only passes `bypassPermissions`.
- **Any value of `DISABLE_TELEMETRY`/`DISABLE_ERROR_REPORTING`, even `0`/`false`,
  turns telemetry off.** → ✅ **no action.** No Cassy code sets either variable
  (`rg` over the Rust sources, 2026-12-07).
- **`/resume` search, `grok --help` summaries, theme restore, `@` completion.** →
  ⏭ **n/a.**

### 1.0.64 — folder trust gates project hooks, MCP, rules and skills

Backfilled 2026-12-07. Source: Havoptic, **1.0.64 — 2026-10-19**; behavior confirmed
in the installed docs (10-hooks.md:86-88, 12-project-rules.md:3).

- **Untrusted folders run only managed hooks; user, project, plugin and agent
  hooks, project AGENTS.md/CLAUDE.md, `.mcp.json` servers and skills wait until
  the folder is trusted. Headless sessions treat user hooks as trusted.** → 🟢
  **already covered.** Cassy sets `GROK_FOLDER_TRUST=false` per launch, only in
  Cassy-created worker worktrees (crates/cas-mux/src/backend/grok.rs:52-58,
  commit 4b5c67c170; test crates/cas-mux/src/backend/skill_catalog.rs:327).
  Verified live 2026-12-07: in an untrusted temp repo `grok inspect` reports
  `Project trusted: no`; with `GROK_FOLDER_TRUST=false` (also `0`/`off`) it flips
  to yes and loads project AGENTS.md, the `.mcp.json` server and
  `.claude/settings.json` hooks. A supervisor in the main checkout keeps the normal
  operator trust prompt.
- **Auto mode shell allowlist, `make --version` allowlist, worktree name/sandbox
  rules, gzip/brotli HTTP, plugin suggestions, zsh alias fix, dictation preview.**
  → ⏭ **n/a:** Cassy bypasses permissions and does not use Grok worktrees.

### 1.0.63 — hook `args` · memory index · `/fork` keeps model

Backfilled 2026-12-07. Source: Havoptic, **1.0.63 — 2026-10-17**.

- **Command hooks accept an `args` list (no shell, hook variables expanded).** →
  ⏭ **n/a:** Cassy writes Claude-format `command` strings
  (cas-cli/src/cli/hook/config_gen.rs:419), not Grok-native hook files.
- **Memory always uses the concise `MEMORY.md` index (`compact_index_enabled` has
  no effect).** → 👀 **watch — memory.** The 2026-09-23 memory-audit deferral
  stands.
- **`/fork` keeps `-m`/`--effort`, custom-model schema fix with MCP servers
  connected, plan-review typing, Rex terminal status, worktree list hints.** → ⏭
  **n/a.**

### 1.0.62 — closed-pipe CLI fixes · headless follow-up wait

Backfilled 2026-12-07. Source: Havoptic, **1.0.62 — 2026-10-16**.

- **`grok models`/`sessions`/`export`/`update`/`login` no longer crash when their
  output pipe closes or is unwritable.** → 🟢 **host win** for Cassy's captured
  `grok models` probe (cas-cli/src/capability.rs:610).
- **Headless `grok -p` waits for the follow-up turn a finished background task
  starts and exits non-zero when `--background-wait-timeout` stops pending work;
  dashboard resume overlay; slash-command Enter.** → ⏭ **n/a:** no Cassy
  headless path.

### 2026-10-17 — installed 1.0.62 snapshot (not a release entry)

Recorded 2026-10-17 for the shared three-harness parity snapshot; nothing was run live.

- **Installed:** `grok 1.0.62 (1474f9cbdd91) [stable]`. Cassy still declares Grok
  `supports_hooks: true` and `supports_subagents: true`; its MCP prefix is `cas__`. No Cassy launch
  or wiring change is required by this snapshot. → ✅.
- **User finish command:** `~/.grok/skills/finish` provides the same wrap-up as the Claude command
  and the Codex prompt. → ✅.
- **Validation:** the **1.0.40** pin stands; 1.0.41–1.0.62 are unvalidated. The 2026-09-23
  deferral of the MCP discovery, busy-delivery, compaction, consent, background and memory audit
  gaps remains in force. → 👀.

Source gap closed 2026-12-07: 1.0.41–1.0.62 now have attributed entries above and below.

### 1.0.60–1.0.61 — resume-picker polish

Backfilled 2026-12-07. Source: Havoptic, **1.0.60 — 2026-10-15**, **1.0.61 — 2026-10-16**.

- `grok --resume <title>` listing and misses, picker word search, `/resume <id>`
  direct open, dashboard peek selection, Windows hook-spawn naming. → ⏭ **n/a:**
  Cassy starts each new conversation with `--session-id`, not a title resume.

### 1.0.59 — hooks honoring `continue: false`

Backfilled 2026-12-07. Source: Havoptic, **1.0.59 — 2026-10-14**.

- **Hooks that return `continue: false` now stop the turn instead of being
  ignored.** → ✅ **no action.** `HookOutput.continue_session`
  (crates/cas-core/src/hooks/types.rs:436) is set to `false` only in a unit test;
  no production Cassy hook emits it.
- **PowerShell `$input` hooks, `[Copy]` buttons, dashboard `/loop` usage, title
  matching.** → ⏭ **n/a.**

### 1.0.55–1.0.58 — minor bug fixes

Backfilled 2026-12-07. Source: Havoptic, **1.0.55 — 2026-10-13**, **1.0.56 —
10-13**, **1.0.57 — 10-14**, **1.0.58 — 10-14**. The notes say only "Minor bug
fixes". → ⏭ **source-limited.** No specific effect on Cassy can be attributed.

### 1.0.54 — session-registry salvage · worktree-fork paths

Backfilled 2026-12-07. Source: Havoptic, **1.0.54 — 2026-10-12**.

- **A corrupt session list no longer stops new sessions from registering (grok
  keeps a backup and salvages readable rows); long sessions use less memory.** →
  🟢 **host reliability wins** under the `~/.grok/sessions/*` layout Cassy reads.
- **`/resume <id>`, worktree forks run in the worktree path, tmux/herdr/Windows
  paste handling, memory/skill listing fixes, idle CPU.** → ⏭ **n/a.**

### 1.0.53 — `grok --version` no longer creates `.grok` · hook load errors listed

Backfilled 2026-12-07. Source: Havoptic, **1.0.53 — 2026-10-12**.

- **`grok --help` and `grok --version` no longer create a `.grok` folder.** → 🟢
  **host win** for Cassy's `grok --version` probe (cas-cli/src/cli/factory/mod.rs:2289).
- **`/hooks` lists load errors from inline hooks and plugins; `grok inspect` warns on
  non-boolean `[features]` keys; session usage keeps every turn when two windows
  write the same session; stdio MCP commands expand a leading `~`.** → 🟢 **host
  diagnostic/integrity wins** (the same hook load-error surface exposes the
  unsupported `async` field in the **cas-9c16** evidence).
- **`--tools`/`--disallowed-tools` also apply in the interactive TUI.** → ⏭ **n/a:**
  the Grok launch passes neither (crates/cas-pty/src/pty.rs:1940-1960).
- **Workflow, `/goal`, `/feedback`, plugin-install, `/docs`, wrapped-URL fixes.** →
  ⏭ **n/a.**

### 1.0.52 — shell cleanup on quit · auto-compaction · hook-output compaction

Backfilled 2026-12-07. Source: Havoptic, **1.0.52 — 2026-10-11**.

- **Shell commands no longer keep running after you quit grok or it receives a
  signal.** → 🟢 **host win** for worker teardown (no orphaned shells after Cassy
  kills a pane).
- **Context-overflow errors trigger automatic compaction instead of failing the
  turn; auto-compaction stops after three refills in a row; long tool turns with
  PostToolUse hook output compact instead of hitting the prompt limit.** → 🟢
  **host reliability wins** for long worker sessions with Cassy's PostToolUse hook
  output. Compaction survival of `--rules` stays on the deferred list (see 1.0.46).
- **MCP replies with invalid characters no longer time out the call.** → 🟢 **host
  win** for persistent `cas__*` discovery.
- **Project hooks in a repository subfolder load when launched there; HTTP hooks to
  localhost; `grok -p --effort` checks; worktree rm/gc guards; Rex terminal.** →
  ⏭ **n/a:** Cassy launches at the worktree root with `--cwd` and no headless
  mode.

### 1.0.51 — bare hook commands from PATH · long-paste read · Ctrl+C with a modal

Backfilled 2026-12-07. Source: Havoptic, **1.0.51 — 2026-10-09** (list truncated by the mirror).

- **Bare hook commands such as `my-guard` run from `PATH` when they are not next to
  the hook file.** → 🟢 **direct host win:** Cassy's hooks are bare commands
  (`cas hook PreToolUse`, cas-cli/src/cli/hook/config_gen.rs:419), which this
  resolution contract covers.
- **Ctrl+C during a turn cancels it even when a modal is open; long pastes without
  bracketed-paste markers are read in full instead of stalling after ~1 KB.** →
  🟢 **host wins** for Cassy's urgent interrupt and PTY-injected messages.
- **Memory becomes an on/off `[memory] enabled` switch.** → 👀 **watch — memory.**
  The 2026-09-23 deferral stands.
- **`/share` removed; headless `-p` waits for background goals; `-p` runs
  `auth_provider_command`; `--allowed-tools` alias; `grok worktree` hardening;
  workflow/goal/dashboard/paste/tmux key fixes.** → ⏭ **n/a:** no Cassy headless,
  worktree or sharing path.

### 1.0.50 — parallel-call cancel · atomic writes · concurrent config saves

Backfilled 2026-12-07. Source: Havoptic, **1.0.50 — 2026-10-06** (list truncated by the mirror).

- **A failed file write leaves the previous contents; cancelled turns mark
  unanswered tool calls cancelled; a stalled model call retries before failing;
  sessions over 4 MiB stay connected; concurrent Grok windows no longer corrupt
  `config.toml` entries such as MCP servers.** → 🟢 **host reliability wins** for
  multi-worker factories that share `~/.grok`.
- **`grok --cwd a` stays in `a`.** → ✅ **no action.** Cassy passes its worktree
  path through `--cwd` (crates/cas-pty/src/pty.rs:1946).
- **Permission rules accept native tool names (`run_terminal_command`, `Shell`).**
  → ⏭ **n/a:** Cassy bypasses permissions; its hook matcher already lists the
  normalized Grok names (cas-cli/src/config/hooks.rs, `default_pre_tool_use_matcher`).
- **Headless piped stdin, `title_refresh`, scheduler, dashboard worktree column,
  copy buttons, memory/CJK search, image/EXIF fixes, `max_request_bytes`.** → ⏭
  **n/a.**

### 1.0.49 — hook permission prompts in every mode

Backfilled 2026-12-07. Source: Havoptic, **1.0.49 — 2026-10-02**.

- **Hook permission prompts appear in every approval mode.** → ✅ **no action.**
  Cassy builds PreToolUse decisions with `with_pre_tool_permission`
  (crates/cas-core/src/hooks/types.rs:715) and no production caller passes `"ask"`
  (only `"allow"`/`"deny"` literals in pre_tool.rs), so no `ask` prompt can
  surface in an unattended `bypassPermissions` worker.
- **Web/image prompts follow `prompt_policy`, "Allow once" scope, `pkill -f` guard.**
  → ⏭ **n/a:** workers bypass permissions.

### 1.0.48 — tool-handling robustness

Backfilled 2026-12-07. Source: Havoptic, **1.0.48 — 2026-10-02**.

- **Cancelling one tool call no longer kills commands started by other parallel
  calls; `read_file`/`search_replace`/`grep` handle large and binary files.** → 🟢
  **host reliability wins.**
- **`/rewind` listing, custom-model banner, WebSearch/WebFetch ask rules, refused
  prompt after login.** → ⏭ **n/a.**

### 1.0.47 — faster startup with `.envrc`

Backfilled 2026-12-07. Source: Havoptic, **1.0.47 — 2026-10-01**.

- Sessions in a repository with an `.envrc` start faster; model-switch display,
  goal chip, login-screen wrapping. → ⏭ **n/a** (performance/UI only).

### 1.0.46 — client rules preserved on rebuild · MCP source reporting

Backfilled 2026-12-07. Source: Havoptic, **1.0.46 — 2026-09-30**.

- **Client rules supplied at session start are preserved when the system prompt is
  rebuilt later.** → 🟢 **direct host win** for the load-bearing `--rules` role
  text (the note does not name the flag; "client rules at session start" is the
  closest match). It narrows the compaction-survival gap, which stays on the
  operator-deferred list until a live matrix proves it.
- **`grok inspect` and the MCP doctor report MCP server sources correctly; faster
  skill loading from large directories.** → 🟢 **host diagnostic wins**
  (live inspect now lists 117 skills and the `cas` server source).
- **Tool-search folding, symlinked-cwd permission paths, compaction token line,
  video cards, `list_dir` on network filesystems.** → ⏭ **n/a.**

### 1.0.45 — custom agents · token-file MCP auth

Backfilled 2026-12-07. Source: Havoptic, **1.0.45 — 2026-09-29**.

- **MCP servers can read a rotating token file on every request.** → ⏭ **n/a:**
  `cas serve` is local stdio with no bearer token.
- **Custom agents from plugins or config are selectable via `spawn_subagent`;
  model banner; subagent wait status.** → ⏭ **n/a.**

### 1.0.44 — Seatbelt sandbox · `/context-window` · same-file edit ordering

Backfilled 2026-12-07 (replaces the 2026-09-30 source-gap entry). Source:
Havoptic, **1.0.44 — 2026-09-28**; binary id `5b807183dd79` from the earlier install check.

- **Parallel tool calls that edit the same file run in sequence; unrelated tools stay
  concurrent.** → 🟢 **host reliability win** for worker edits.
- **macOS sandbox uses system Seatbelt; `/context-window` and model-picker window
  choices; plan comments; Windows paste crash.** → ⏭ **n/a:** Linux launch,
  no Cassy window-size flag.

### 1.0.43 — MCP prompts in minimal mode

Backfilled 2026-12-07 (replaces the 2026-09-30 source-gap entry). Source:
Havoptic, **1.0.43 — 2026-09-27**.

- **MCP tool prompts show correctly in minimal mode and unanswered ones notify.** →
  ⏭ **n/a:** the 1.0.8 MCP consent-popup audit gap stays operator-deferred
  (2026-09-23); this note does not close it.

### 1.0.42 — `grok worktree create` · plugin hooks on fresh session

Backfilled 2026-12-07 (replaces the 2026-09-30 source-gap entry). Source:
Havoptic, **1.0.42 — 2026-09-26**.

- **New `grok worktree create`; `grok -p` cleans up when interrupted; plugin hooks
  run on a fresh session; model shown on smart-auto turns; inline-image
  repaint; WinGet update text.** → ⏭ **n/a:** Cassy creates worktrees with git, has
  no headless or plugin-hook path, and pins the model itself.

### 1.0.41 — crash-interrupt marker · subagent config fix

Backfilled 2026-12-07 (replaces the 2026-09-30 source-gap entry). Source:
Havoptic, **1.0.41 — 2026-09-22**.

- **Sessions interrupted by a crash show a clear marker instead of silently dropping
  the turn; partial subagent config tables no longer disable subagents.** → 🟢
  **host reliability wins** (Cassy declares `supports_subagents: true`).
- **Subagent model-inheritance setting, agent-frontmatter MCP headers, command
  palette, stash undo, queued-prompt focus, effort labels.** → ⏭ **n/a.**

### 1.0.40 — generic fixes and updates

Backfilled 2026-09-30. Source: local `~/.grok/CHANGELOG.md`, **1.0.40 — 2026-09-20**.

- **The note describes miscellaneous fixes/updates without naming a component.**
  → ⏭ **source-limited.** No specific effect on Cassy's flags, hooks, env or
  MCP server can be attributed. The separate 2026-09-23 live matrix remains
  the evidence validating the exact 1.0.40 binary; the generic note adds no proof.

### 1.0.39 — API-sourced effort · MCP argument repair · compaction/profile retention

Backfilled 2026-09-30. Source: local `~/.grok/CHANGELOG.md`, **1.0.39 — 2026-09-20**.

- **Effort menus use the model API; children can lock in their parent's model.**
  → 👀 **watch — model/effort.** Cassy supplies `--model` and `--reasoning-effort`
  when configured. API menu changes do not prove new CLI effort vocabulary;
  keep the known mapping and check selected models on the next installed-version matrix.
- **Unambiguous malformed MCP argument shapes are repaired automatically.**
  → ✅ **no server change.** Cassy's tool schemas remain authoritative; client
  repair is not a substitute for task receipts or permission checks.
- **Attachments survive compaction, agent profiles survive resume, and worktree
  capture accepts uninitialized submodules.** → 🟢 **host reliability win.**
  Cassy's injected UUID, `--rules`, inherited `CAS_*` env and transcript path
  remain the integration seam. Default subagent type, temporary helper placement
  and memory reasoning filtering introduce no required Cassy change. Long-session
  compaction remains outside the bounded 1.0.40 matrix.

### 1.0.38 — instruction-file reads · inline tool schema · subagent cancellation

Backfilled 2026-09-30. Source: local `~/.grok/CHANGELOG.md`, **1.0.38 — 2026-09-19**.

- **Deployments can configure reading behavior for skill/instruction files.**
  → 👀 **watch — role/skill discovery.** Cassy's launch-time `--rules` and env
  remain the role/identity channel; do not assume host read settings replace them.
- **Inline-only tool schemas avoid tool-call errors, and cancelled subagents
  stop showing a pending-cancellation state.** → 🟢 **host reliability win.**
  No rename to persistent `cas__*` MCP discovery or the session UUID is documented.
  Image paste and permission-prompt wrapping are otherwise ⏭ **n/a**.

### 1.0.37 — shell permission parsing · recommended effort default

Backfilled 2026-09-30. Source: local `~/.grok/CHANGELOG.md`, **1.0.37 — 2026-09-18**.

- **Quoted filename variables obey configured shell permission rules.** → ✅
  **no action.** Cassy's explicit `bypassPermissions` launch and its independent
  worktree guard remain the contract; the fix does not promise configured denies disappear.
- **The model effort picker starts at the model recommendation.** → 👀 **watch
  — default effort.** Cassy's supplied `--reasoning-effort` remains explicit;
  omitted effort inherits the host default. Mermaid/context/clipboard UI is ⏭ **n/a**.

### 1.0.36 — managed-only hooks · background tasks · effort/MCP auth fixes

Backfilled 2026-09-30. Source: local `~/.grok/CHANGELOG.md`, **1.0.36 — 2026-09-17**.

- **An organization can suppress hooks outside managed policy.** → 👀 **watch
  — hook deployment.** Grok's ignored SessionStart stdout still makes Cassy's
  `--rules` plus env load-bearing, but managed-only policy can also suppress
  local hooks. No enabled policy or Cassy breakage was demonstrated in this sweep.
- **Background shell commands get live streaming task rows and child shell
  approvals become visible.** → 🟢 **host observability win.** Cassy's task
  leases and liveness remain separate; the validated bypass launch is unchanged.
- **Mixed-case configured effort values work, sandbox folder-trust startup is
  repaired, and plugin MCP auth accepts a manifest client ID.** → ✅ **no action.**
  Cassy emits canonical effort values and uses persistent local stdio discovery,
  not plugin OAuth. Dashboard, syntax and configured-agent UI fixes are ⏭ **n/a**.

### 1.0.35 — MCP handshake status · daemon tool visibility · memory wiring

Backfilled 2026-09-30. Source: local `~/.grok/CHANGELOG.md`, **1.0.35 — 2026-09-16**.

- **Headless MCP status follows the real handshake; daemon tool search/calls
  show arguments and outputs.** → 🟢 **host observability win.** Cassy's persistent
  `cas__*` discovery still needs real handshake/tool-call evidence; status UI
  alone does not establish the uncovered MCP-discovery audit checks.
- **Enabling memory from a config-disabled session now attaches it correctly.**
  → 👀 **watch — context.** Grok memory remains separate from Cassy memory and
  inherited identity; the existing operator-deferred memory audit is unchanged.
  Memory UI, minimal-mode paste and syntax highlighting are otherwise ⏭ **n/a**.

### 1.0.14–1.0.16, 1.0.26–1.0.29 — consolidated historical release-note source gap

Rechecked 2026-09-30. Historical local notes cover 1.0.6–1.0.13; today's local
`~/.grok/CHANGELOG.md` covers 1.0.35–1.0.40. The
[Releasebot feed](https://releasebot.io/updates/xai/grok-build) supplies 1.0.17–1.0.25
and 1.0.30–1.0.40, while the [official xAI page](https://x.ai/build/changelog)
remains at 0.2.117. No checked source supplies per-version notes for
**1.0.14–1.0.16 or 1.0.26–1.0.29**. → — **source gap; no release behavior or
Cassy verdict is inferred.** The prior 1.0.35–1.0.40 gaps are now backfilled;
1.0.41–1.0.62 were backfilled on 2026-12-07 (entries above); these two ranges were not
rechecked in that sweep.

### 1.0.34 — memory generally available · Markdown heading colors

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.34 — 2026-09-16** notes to xAI.

- **Memory is generally available.** → 👀 **watch — process/session context.**
  Cassy memory and Grok's model-context memory are separate authorities; verify
  that `--rules`, inherited `CAS_*` identity, and the `cas__*` MCP discovery
  contract remain present when memory is enabled.
- **Markdown headings receive theme colors correctly.** → ⏭ **n/a** (display
  only; no Cassy launch or transcript contract change).

### 1.0.33 — structured MCP results · cancellation/session/subagent recovery

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.33 — 2026-09-15** notes to xAI.

- **MCP results can include structured JSON; direct MCP rows show names,
  arguments, and errors; cancelled or timed-out MCP calls stop.** → 👀 / 🟢
  **MCP observability and lifecycle wins.** Cassy still requires persistent
  `cas__*` discovery and remains authoritative for tool/task state; the next
  matrix should verify that structured results do not alter receipt parsing.
- **Background subagents report cancellation correctly; old compacted history is
  retained; rewind/session recovery and scheduled-task recap behavior improve.**
  → 🟢 / 👀 **lifecycle and transcript wins; retain session-path watch.** Grok
  transcripts remain under `~/.grok/sessions/*` keyed by Cassy's injected UUID.
- **Skill-size truncation notes and Windows clone fixes** → ⏭ **n/a** for this
  Linux launch contract, apart from the favorable diagnostic behavior.

### 1.0.32 — pre-session config listing · first-session crash/TLS fixes

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.32 — 2026-09-14** notes to xAI.

- **Plugin and skill listings reflect current `config.toml` before the first
  session.** → 👀 **watch — prompt/config layering.** Cassy's explicit
  `--rules`, inherited env, and persistent `cas__*` discovery must not be
  displaced by the earlier config read.
- **Windows ARM64 TLS first-handshake crashes and `/feedback` during plan
  approval are fixed.** → ⏭ **n/a** for this Linux factory path and Cassy
  unattended launch.

### 1.0.31 — MCP prefix retention · worktree path/scrollback/dashboard fixes

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.31 — 2026-09-13** notes to xAI.

- **MCP tools with long server prefixes are no longer silently dropped.** → 🟢
  **discovery reliability win.** This supports Cassy's persistent `cas__*`
  namespace; still verify the complete tool set in the 1.0.40 matrix.
- **Worktree headers no longer add a suffix; folded subagent scrollback labels
  running/completed counts correctly.** → 👀 / 🟢 **worktree/lifecycle watch and
  observability win.** UI labels do not replace Cassy's branch, lease, or
  `CAS_CLONE_PATH` authority.
- Dashboard search, cancellation copy, and long-path shortening → ⏭ **n/a** for
  the unattended launch contract.

### 1.0.30 — session timing · workflow status · tmux lag

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.30 — 2026-09-11** notes to xAI.

- **Session headers/timing, watcher/loop due times, workflow status, and tmux
  pane lag improve.** → 👀 / ⏭ **diagnostic watch; otherwise n/a.** Cassy
  liveness uses Grok transcript files and `CAS_FACTORY_WORKER_CLI=grok`, not
  TUI timing or workflow rows; no launch flag change is documented.

### 1.0.25 — hook silence · headless timeout · MCP/session/workflow fixes

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.25 — 2026-09-09** notes to xAI.

- **Successful hook runs are silent; only blocking/failing hooks show status.**
  → 👀 **watch — hook posture.** Cassy does not depend on Grok SessionStart
  stdout; `--rules` plus inherited env remain the role/identity path. Verify
  that silent output does not suppress a blocking hook signal needed for cleanup.
- **Headless prompts time out cleanly, `grok -c` avoids attaching the wrong
  empty session, and startup settings no longer clobber across concurrent boots.**
  → 👀 / 🟢 **session/config wins with launch watch.** Cassy has no ephemeral
  `-c` MCP override, so persistent `cas__*` discovery and injected
  `--session-id` remain the contract to recheck.
- Workflow stop/pause, scheduled-task reminders, complete shell output, upload,
  feedback, and dashboard fixes → 🟢 / ⏭ **operational wins or interactive UX;
  no Cassy code action indicated.**

### 1.0.24 — Esc no longer cancels a running turn

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.24 — 2026-09-07** note to xAI.

- **Esc no longer cancels a running turn and instead reminds users to use
  Ctrl+C.** → 🟢 **already covered.** Cassy's urgent interrupt-and-redirect
  calls `Pane::break_turn` (`crates/cas-mux/src/pane/mod.rs:1462`), which
  writes the harness's own cancel bytes; the Grok backend returns Ctrl+C
  (`0x03`), not Esc (`crates/cas-mux/src/backend/grok.rs:70-72`, pinned by
  `crates/cas-mux/src/harness.rs:293-296`, since cas-7f6f). Live confirmation
  against 1.0.40 passed in **cas-ef93** and is recorded in the typed
  `grok-build-1.0.40-2026-09-23` receipt.

### 1.0.23 — wrapped URL/email links

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.23 — 2026-09-07** note to xAI. → ⏭ **n/a**
(pager rendering only; no launch, MCP, env, hook, or transcript change).

### 1.0.22 — MCP precedence · permission diffs · session/subagent/workflow reliability

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.22 — 2026-09-07** notes to xAI.

- **Built-in agent tools take precedence over user MCP servers when names
  collide; MCP connectors show re-authentication state; opening/resuming sessions
  no longer pauses while reading config.** → 👀 **watch — MCP discovery/config
  layering.** Cassy's persistent server must remain discoverable as `cas__*`, and
  its names must not be shadowed by a Grok built-in.
- **Subagent continuation, background completion output, resumed mid-turn text,
  and monitor wakeups are more reliable.** → 🟢 / 👀 **lifecycle wins; retain
  transcript and subagent watch.** Grok-owned subagents do not replace Cassy
  workers or leases.
- **Permission diffs expand automatically, auto mode refuses destructive
  checkout commands, parent bash/background settings propagate, and foreground
  commands report backgrounding.** → 👀 / 🟢 **permission and process wins.**
  Cassy's explicit `bypassPermissions` and factory scope remain authoritative.
- Skills refresh, workflow/queue/session UI, rewind recovery, and copy changes →
  ⏭ / 🟢 **interactive or operational improvements; no code action indicated.**

### 1.0.21 — permission mode/session welcome-screen fixes

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.21 — 2026-09-04** notes to xAI.

- **Permission mode stays visible in plan mode and is restored on exit.** → 👀
  **watch — permission semantics.** Cassy still passes
  `--permission-mode bypassPermissions`; the 1.0.40 matrix must confirm mode
  persistence does not reintroduce an interactive gate.
- Welcome-screen and crowded-terminal layout fixes → ⏭ **n/a** for unattended
  worker launch.

### 1.0.20 — scroll-history viewport fix

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.20 — 2026-09-04** note to xAI. → ⏭ **n/a**
(interactive scrollback only).

### 1.0.19 — MCP policy/session resume · headless worktree · background lifecycle

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.19 — 2026-09-04** notes to xAI.

- **`/loop` always runs in the background; organization-blocked MCP servers are
  refused before config changes; MCP connects in the background after login.**
  → 👀 / 🟢 **MCP/policy and startup wins.** Cassy still needs persistent
  `cas__*` discovery, and a policy-blocked server must surface as a real
  preflight failure rather than look like a missing tool.
- **Session resume reports active loops/subagents/workflows; headless sessions
  support `--worktree`; dashboard dispatch and terminal-close behavior improve.**
  → 👀 **session/worktree watch.** Factory worktrees remain Cassy-managed, and
  liveness remains keyed to the injected UUID under `~/.grok/sessions/*`.
- Transparent themes, feedback, URL wrapping, and dashboard copy → ⏭ **n/a**
  outside the launch contract.

### 1.0.18 — background hooks/startup · auth/retry · subagent/session reliability

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.18 — 2026-09-02** notes to xAI.

- **New sessions prepare in the background; start hooks run in the background;
  startup no longer hangs on slow networks; responses/session bookkeeping run
  asynchronously.** → 👀 **watch — hooks/startup/transcript timing.** Grok's
  SessionStart stdout remains non-authoritative for Cassy; `--rules`, env, and
  transcript registration must still complete before a worker is considered
  live.
- **Authentication recovery and configurable rate-limit retries improve;
  subagent sessions inherit selected-model retry settings.** → 🟢 / 👀
  **reliability win; retain subagent/process watch.** Cassy leases and model
  selection remain separate from Grok-native subagent behavior.
- Feedback, chart/image, composer, picker, and shortcut fixes → ⏭ **n/a** for
  Cassy's unattended launch contract.

### 1.0.17 — mid-call MCP input and resume

Reviewed 2026-09-23. Source: [Releasebot's per-version Grok Build feed](https://releasebot.io/updates/xai/grok-build),
which attributes the **1.0.17 — 2026-09-01** notes to xAI.

- **MCP tools can request additional input mid-call and resume when answered.**
  → 👀 **watch — non-interactive MCP behavior.** Cassy's factory server and
  worker rules must not require an unanswered interactive prompt; verify the
  headless path in the separate **cas-ef93** matrix.
- Ghost-suggestion and `/btw` presentation fixes → ⏭ **n/a** (interactive UI).

### 1.0.13 — response continuation · hook decisions/context · retry and MCP startup reliability

Reviewed 2026-09-23. Source: the versioned **1.0.13 — 2026-08-28** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **Length-truncated responses and complete truncated tool calls continue or
  execute; transient inference failures retry; session data saves more reliably.**
  → 🟢 / 👀 **reliability wins; retain transcript/liveness watch.** These are
  favorable for unattended workers, but do not change Cassy's fresh session UUID,
  Grok transcript path, or coordination authority.
- **Hooks can request confirmation, deferral, or post-tool model context; session
  close records timing data.** → 👀 **hook and transcript watch.** This expands
  Grok's hook result surface, while Cassy still carries worker identity and role
  through `--rules` plus inherited env; SessionStart stdout remains ignored.
- **MCP startup is faster with configured auth and no longer stalls behind a
  fixed batch size; subagent spawning recovers faster after connection drops.**
  → 🟢 **operational wins** for persistent `cas__*` discovery and Grok-owned
  subagents; Cassy's own leases and concurrency remain authoritative.
- Scheduled-task reminders/UUIDs, image previews, Windows behavior, and pager
  links → ⏭ **n/a** for the Cassy launch contract.

### 1.0.12 — MCP retries · interjection/subagent waits · context and recap correctness

Reviewed 2026-09-23. Source: the versioned **1.0.12 — 2026-08-27** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **Transient MCP connection failures retry; waiting on subagents after an
  interjection no longer blocks on unrelated background work.** → 👀 / 🟢
  **discovery and lifecycle watch/win.** This should make unattended turns more
  reliable, but the next matrix must still confirm persistent `cas__*` discovery
  and that Cassy remains the source of worker state.
- **Hook descriptions are friendlier; context/token estimates, compaction
  progress, and auto-recap timing are corrected.** → ✅ / 👀 **diagnostic wins;
  retain transcript watch.** No `PtyConfig::grok` flag or env contract changes
  are attributed.
- Wrapped table copying, filesystem watcher load, and faster worktree creation
  → ⏭ **n/a** (interactive or performance-only behavior; no new worktree
  authority is documented).

### 1.0.11 — headless resume/permissions · session history · background wait correctness

Reviewed 2026-09-23. Source: the versioned **1.0.11 — 2026-08-26** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **Headless sessions appear in the resume picker, can auto-allow permission
  prompts with a startup hint, and new-session default permission mode is
  configurable.** → 👀 **permission/session watch.** Cassy explicitly passes
  `--permission-mode bypassPermissions`; the 1.0.40 matrix must confirm this
  still bypasses prompts and does not alter `CAS_SESSION_ID` transcript lookup.
- Session history footers, resume duration, blocked-prompt scrollback, image
  previews, and terminal input fixes → ⏭ **n/a** for the launch contract.
- **Background command waits finish when the process exits; common command-chain
  permission prompts are more reliable.** → 🟢 / 👀 **operational win; retain
  approval watch.** Cassy task leases and tool scope remain independent.

### 1.0.10 — linked-worktree reuse for `grok clone`

Reviewed 2026-09-23. Source: the versioned **1.0.10 — 2026-08-24** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **`grok clone` reuses matching local checkouts as linked worktrees.** → 👀
  **watch — worktree containment.** This is a Grok-owned optimization and does
  not authorize reclaiming Cassy-managed checkouts, branches, or active factory
  leases; validate path and branch isolation in the separate **cas-ef93** matrix.

### 1.0.9 — MCP identity · linked worktrees · rules/workflow/subagent reliability

Reviewed 2026-09-23. Source: the versioned **1.0.9 — 2026-08-24** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **MCP servers receive a Grok CLI User-Agent; MCP startup and concurrent
  subagent bursts are more reliable.** → 🟢 / 👀 **operational win; discovery
  watch.** The User-Agent does not replace the persistent `cas__*` namespace or
  Cassy's inherited identity; verify both on upgrade.
- **`grok clone` can fetch a branch tip and reuse a matching checkout as a
  linked worktree.** → 👀 **watch — worktree containment.** Cassy still owns its
  factory branch and worktree lifecycle.
- Markdown headings in rules render correctly; workflow prompts, plugin agents,
  and subagent tool visibility are corrected. → 👀 / ✅ **prompt-layer watch;
  lifecycle win.** Explicit `--rules` remains the load-bearing factory context
  path, and Grok-owned workflow agents are not Cassy workers.
- Interactive mode, slash menus, editor behavior, and display changes → ⏭
  **n/a** for the unattended Cassy launch path.

### 1.0.8 — MCP consent forms · workflow/subagent follow-up correctness

Reviewed 2026-09-23. Source: the versioned **1.0.8 — 2026-08-20** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **MCP servers can request form input or URL consent through the question
  popup.** → 👀 **watch — MCP/permission surface.** Cassy's factory server is
  discovered persistently as `cas__*` and runs non-interactively; the matrix
  must ensure this new interactive consent path cannot block a worker.
- **Follow-up messages send immediately while waiting; subagents and workflow
  agents no longer see the top-level workflow tool.** → 🟢 / ✅ **lifecycle and
  isolation wins.** Cassy coordination remains the authority for worker messages
  and leases.
- Prompt draft stashing, archive/download behavior, and status-line rendering
  → ⏭ **n/a** for the launch contract.

### 1.0.7 — startup timeout · MCP auth · permission persistence · workflow catalog

Reviewed 2026-09-23. Source: the versioned **1.0.7 — 2026-08-19** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **`GROK_CONNECT_UI_TIMEOUT_SECS` can raise the startup connect budget; tokenless
  MCP servers no longer require authentication in non-interactive sessions.**
  → 👀 / 🟢 **launch/discovery watch and direct reliability win.** Cassy does
  not currently set the timeout variable; confirm headless startup and
  persistent `cas__*` discovery in the 1.0.40 matrix.
- **Permission prompts add persistent Always/Never choices for MCP tools and
  web-fetch domains.** → 👀 **permission watch.** Cassy's explicit
  `bypassPermissions` mode must remain authoritative for unattended workers.
- Auth-refresh startup races, repeated tool-call loops, subagent access to the
  question tool, workflow catalog, and mail links → 🟢 / ⏭ **reliability wins or
  interactive UX outside Cassy's launch contract.**

### 1.0.6 — capability-mode removal · session startup · projected clone trees

Reviewed 2026-09-23. Source: the versioned **1.0.6 — 2026-08-18** section in
`~/.grok/CHANGELOG.md`; the flat `~/.grok/CHANGELOG.json` supplies no
independent version attribution.

- **Subagent spawning no longer accepts `capability_mode`; tool access is
  controlled by agent type.** → 👀 **watch — subagent launch semantics.** The
  current diary and `PtyConfig::grok` contract do not document a
  `capability_mode` argument, but the separate 1.0.40 matrix must confirm that
  Grok worker launch and any Grok-owned subagents still receive only intended
  tools.
- **`grok clone` can mount a projected working tree from a content store, and
  large/unhealthy repositories no longer hang session startup.** → 👀 / 🟢
  **worktree watch and startup win.** Cassy-managed factory paths and branches
  remain outside Grok's cleanup authority.
- Queued messages during goals, prompt editing, consent links, and command
  result presentation → 👀 / ⏭ **queue watch or interactive UX; no Cassy code
  action indicated.** Windows project-hook expansion and video-storage errors
  → ⏭ **n/a** for this Linux factory path.

### 1.0.5 — config overrides · safe worktree reclaim · hook/session/tool robustness

Reviewed 2026-08-25. Host on **1.0.5**. Source: xAI's official [Grok Build
changelog](https://x.ai/build/changelog) (2026-08-15). The local
`~/.grok/CHANGELOG.md` snapshot has later 1.0.6–1.0.13 sections but no 1.0.5
section, and the flat `~/.grok/CHANGELOG.json` supplies no release attribution
for this entry.

- **`GROK_CONFIG` and `GROK_CONFIG_PATH` can override selected config settings.**
  → 👀 **watch — process configuration boundary.** Cassy still depends on
  persistent `cas__*` discovery plus explicit `--rules` and inherited identity;
  a launcher override must not suppress the configured server, replace the
  worker rules, or hide `CAS_SESSION_ID` / `CAS_FACTORY_WORKER_CLI=grok`. The
  complete production matrix passed and is recorded in
  `grok-build-1.0.5-2026-08-25`.
- **Worktrees under `~/.grok/worktrees` are reclaimed automatically when safe,
  with protection for the last remaining copy.** → 👀 **watch — worktree
  containment.** This is a Grok-owned cleanup surface and does not authorize
  deleting a Cassy-managed checkout or branch; verify active factory worktrees
  remain outside Grok's reclaim set.
- **Hook policy blocks now identify a hook block instead of a user cancellation.**
  → 👀 **watch — hook posture.** Grok's SessionStart stdout remains ignored by
  Cassy; `--rules` plus inherited env remain the load-bearing role and identity
  path. Better diagnostics do not change that contract.
- **Session titles refresh earlier and `/resume` shows a recap/last-turn summary.**
  → 👀 **watch — session/transcript evidence.** Factory workers still use a
  fresh injected `--session-id`, and Cassy resolves liveness under
  `~/.grok/sessions/*` rather than by title or recap text.
- **Tool calls recover after `/dev/null` removal; MCP calls show clearer spinner
  text; Windows skill-home resolution and minimal-mode streaming improve.** →
  ✅ / ⏭ **operational win / n/a.** These do not change Cassy's MCP namespace,
  launch flags, or transcript contract.
- **Source gap:** 1.0.5 is absent from the retained local changelog and the
  companion JSON is unversioned; the official page is the attributable source.
  No release-attribution gap remains for this version.

### 1.0.4 — session env · permission grants · hook/subagent/worktree recovery

Reviewed 2026-08-25. Host on **1.0.5**. Source: xAI's official [Grok Build
changelog](https://x.ai/build/changelog) (2026-08-13). The local
`~/.grok/CHANGELOG.md` snapshot has later 1.0.6–1.0.13 sections but no 1.0.4
section, and the flat `~/.grok/CHANGELOG.json` supplies no release attribution
for this entry.

- **Tool commands and MCP servers now receive `GROK_SESSION_ID`.** → 👀 **watch
  — session identity and env inheritance.** Cassy's load-bearing identity is
  still `CAS_SESSION_ID` matching the fresh `--session-id`; the new Grok-owned
  variable must not replace or diverge from that value when resolving
  `~/.grok/sessions/*` or child-process identity.
- **Auto permission mode honors explicit always-allow grants and narrow allow
  rules.** → 👀 **watch — permission semantics.** Cassy explicitly passes
  `--permission-mode bypassPermissions`; verify that mode still bypasses the
  interactive gate and that Grok's narrower grants do not weaken Cassy's task,
  edit, or tool scope.
- **Headless sessions wait for MCP, non-interactive sessions handle prompts,
  mid-turn steering is reported correctly, and subagent lifecycle events remain
  correct out of order.** → 🟢 / 👀 **lifecycle wins / watch.** These improve
  unattended operation, but Cassy remains authoritative for `cas__*` discovery,
  worker leases, and coordination state; Grok-owned subagents are not Cassy
  workers.
- **Session search can be disabled, finished subagent transcripts are rebuilt
  from disk, session/image recovery improves, and queued prompts no longer
  auto-submit while being edited.** → 👀 **watch — transcript and delivery
  surfaces.** Cassy uses the Grok session tree plus its injected UUID and
  supervisor coordination truth; verify those remain available with the
  default search/config posture.
- **Hook failures show their first stderr line; permission-mode changes on the
  welcome screen apply to the newly created session; worktree commands work on
  Windows when only `USERPROFILE` is set.** → 👀 / ⏭ **watch hook/permission
  posture; Windows-only worktree support is n/a here.** Re-check hook-disabled
  posture, bypass semantics, and child-process cleanup during the next full
  matrix; no Cassy code change is indicated by the notes alone.
- **The remaining `/loop`, web-search domain, UI, keyboard, and media changes**
  → ⏭ **n/a** (Grok-owned UX or tools outside Cassy's launch contract).
- **Source gap:** 1.0.4 is absent from the retained local changelog and the
  companion JSON is unversioned; the official page is the attributable source.
  No release-attribution gap remains for this version.

### 1.0.3–0.2.115 — current release sweep: factory lifecycle and integration boundaries

Reviewed 2026-08-13. Host on **1.0.3**. Sources: the local versioned
`~/.grok/CHANGELOG.md` for 0.2.115–0.2.117 and xAI's official [Grok Build
changelog](https://x.ai/build/changelog) for 0.2.118–1.0.3.

- **0.2.115 fixes duplicate/corrupt tool results; 0.2.116 adds headless streaming JSON; 0.2.117
  stops all prior-turn background subagents and adds a custom TLS-root variable.** → 🟢 / 👀
  **evidence and lifecycle wins; retain launch-environment watch.** More truthful tool history and
  stopped background work improve Cassy proof and cleanup, while `GROK_EXTRA_CA_BUNDLE` is a separate
  transport input that must not hide the inherited Cassy identity or persistent MCP configuration.
- **0.2.118–0.2.119 fix background-task completion state, compaction cancellation, startup/doctor
  behavior, auth recovery, and broad bash allow-list editing.** → ✅ / 👀 **operational wins; watch
  approval semantics.** Cassy continues to set explicit bypass mode and remains the authority for task
  lifecycle; permissive allow-list changes do not replace the factory’s scope and tool guards.
- **1.0.0 improves MCP image results and permission-prompt visibility; 1.0.1 bounds wide subagent
  fan-out, exposes read-only tool metadata, waits for MCP in headless sessions, and stops subagents
  before deleting sessions.** → 👀 / 🟢 **high-value compatibility gains.** Verify `cas__*`
  discovery and `--rules`/environment priming on a fresh headless worker, and keep Cassy’s own
  concurrency and state authority; the host bounds are complementary.
- **1.0.2 makes startup delays diagnosable, preserves worktree fetch safety, and presents hook
  results with grouped tool calls; 1.0.3 speeds subagent spawning.** → 🟢 / 👀 **isolation and
  observability wins.** Re-run the full PTY matrix before advancing the validated pin, particularly
  for fresh session UUIDs, inherited identity, persistent MCP discovery, rules precedence,
  transcript/liveness, and worktree containment.
- **Source gaps:** none for 0.2.115–1.0.3; the official page and retained local changelog provide
  attributable notes for every release in this reviewed range.

### 0.2.114 — session deletion and startup thread-exhaustion fix

Reviewed and validated 2026-07-30. Source: the versioned
**0.2.114 — 2026-07-29** section in `~/.grok/CHANGELOG.md`, plus the complete
live Cassy factory matrix against the retained authenticated 0.2.114 executable.

- **`/delete` removes the current session after confirmation.** → ⏭ **n/a.**
  Cassy launches fresh UUID sessions and does not invoke Grok's destructive
  session command.
- **Startup no longer crashes when the host has no free threads.** → ✅
  **operational reliability win.** The real isolated worker launched and
  completed its Cassy lifecycle under the production PTY configuration.
- **Cassy factory contract:** → ✅ permission bypass, session UUID, model/effort,
  cwd, `--rules`, persistent `cas__*` MCP discovery, inherited identity, Grok
  transcript/liveness, task/edit/commit lifecycle, and hooks-disabled posture
  all passed. Typed evidence:
  `crates/cas-pty/conformance/grok-build-0.2.114-2026-07-30.json`.

### 0.2.113 — MCP controls and lifecycle reliability

Reviewed 2026-07-30. Source: the versioned **0.2.113 — 2026-07-28** section in
`~/.grok/CHANGELOG.md`.

- **MCP servers can be enabled/disabled from the CLI; invalid entries no longer
  block startup.** → 👀 / ✅. Persistent Cassy discovery remains load-bearing and
  passed with 11 tools; operators can still disable `cas`, so preflight must
  report discovery health rather than assume configuration presence.
- **SessionEnd runs in TUI/headless sessions; session registry, auth sharing,
  subprocess cleanup, shell output, and cold-start behavior were hardened.**
  → ✅ operational wins. Cassy continues to use `--rules` plus inherited env, not
  SessionStart stdout, for worker identity and role context.
- Remaining plan/clipboard/background-task/TUI changes are ⏭ Grok-owned UX and
  do not alter the Cassy launch contract.

### 0.2.112 — version policy · env/MCP/hooks · session and workflow lifecycle

Reviewed 2026-07-30. Source: the versioned **0.2.112 — 2026-07-24** section in
`~/.grok/CHANGELOG.md`. The current `~/.grok/CHANGELOG.json` contains the same
items as a flat list but supplies no independent version attribution.

- **CLI version policy now separates soft update floors/ceilings from hard startup
  requirements.** → 👀 **watch — unattended launch availability.** Cassy launches
  Grok workers directly; a hard startup requirement could prevent a factory pane
  from reaching its injected `--rules`, env, or MCP contract. No flag change is
  documented here, but upgrade/startup failures should distinguish Grok's version
  gate from Cassy worker lifecycle state.
- **Custom model providers can take query parameters, environment-backed headers,
  and an allowlist controlling which variables reach shell tools.** → 👀 **watch —
  process env boundary.** Cassy sets identity and factory variables on the Grok child.
  Provider-header lookup and shell-variable filtering are separate config surfaces;
  smoke that `CAS_AGENT_NAME`, `CAS_SESSION_ID`, and
  `CAS_FACTORY_WORKER_CLI=grok` still reach the required child/tool paths when
  operators enable these options.
- **`tool_overrides` / `toolOverrides` adds date cutoffs and domain allowlists for
  built-in search.** → ✅ no Cassy launch change. These settings affect Grok-owned
  search tools, not persistent CAS MCP discovery or the `cas__*` namespace.
- **`/resume` defaults to native Grok sessions, `grok --resume` accepts a title,
  resumed/replayed conversations restore file attachments, and rewound-session
  forks copy live-branch history correctly.** → 👀 **watch — session/transcript
  behavior.** Factory workers still launch with a fresh `--session-id` and Cassy
  resolves liveness under `~/.grok/sessions/*`; these resume/fork changes do not
  authorize title-based lookup or foreign-session fallback in Cassy. Confirm that
  native transcript resolution remains keyed by the injected UUID.
- **Remote-client terminal output is recorded so read-file hints and monitors work.**
  → 👀 **watch — transcript/liveness evidence.** More complete recording is
  favorable, but Cassy still depends on the Grok session tree and correct
  `CAS_FACTORY_WORKER_CLI=grok`, not on the interactive monitor alone.
- **MCP tools appear without restart after managed-service enrollment/update, and
  plugin subagents inherit the parent's MCP tools.** → 👀 **watch — MCP discovery
  and subagents.** This should improve tool availability, but Cassy still supplies no
  per-spawn MCP override: discovery must expose the persistent server with Grok's
  `cas__*` tool names to both the parent and any Grok-owned subagent.
- **Hooks can now be defined in `config.toml` as well as JSON.** → 👀 **watch —
  hook/config layering.** This expands Grok's hook configuration surface but does
  not change Cassy's posture: SessionStart stdout is not the role-context path;
  explicit `--rules` plus inherited env remain load-bearing.
- **Workflow overlays show live per-agent progress, failed workflow runs can resume,
  and clicking “still running” opens the tasks pane.** → 👀 **watch — factory
  messaging and lifecycle diagnosis.** These are Grok-owned workflow/task views,
  not Cassy coordination messages, leases, or factory membership. Do not treat their
  roster or resumed-run state as Cassy authority.
- **Background shell commands now report real exit codes; the task tray clears
  killed work and preserves descriptions after reconnect; startup hangs after
  concurrent launches were fixed.** → ✅ **no Cassy code action; operational
  reliability win.** These fixes make shell proof and worker diagnosis less
  misleading, while Cassy remains responsible for process launch and task state.
- **Queued prompts add an edit action, repeated identical tool calls stop silently,
  and parked turns no longer duplicate transcript timing markers.** → 👀 **watch —
  queued factory-message visibility and transcript evidence.** These are harness
  behavior changes around the same surfaces operators inspect during injected
  turns; Cassy delivery truth remains its coordination state, not TUI copy alone.
- **`/doctor`, tmux clipboard repair, auth/account, voice, image-edit, marketplace,
  slash-command labels, colors, and other TUI fixes.** → ⏭ n/a unless a concrete
  launch or tool-discovery regression is reproduced.

### 0.2.111 — missing from the available versioned local changelog

Reviewed 2026-07-30. `~/.grok/CHANGELOG.md` contains no 0.2.111 section, and
the flat `~/.grok/CHANGELOG.json` does not attribute items to it. No release
history or Cassy verdict is inferred.

### 0.2.110 — missing from the available versioned local changelog

Reviewed 2026-07-30. `~/.grok/CHANGELOG.md` contains no 0.2.110 section, and
the flat `~/.grok/CHANGELOG.json` does not attribute items to it. No release
history or Cassy verdict is inferred.

### 0.2.109 — missing from the available versioned local changelog

Reviewed 2026-07-30. `~/.grok/CHANGELOG.md` contains no 0.2.109 section, and
the flat `~/.grok/CHANGELOG.json` does not attribute items to it. No release
history or Cassy verdict is inferred.

### 0.2.108 — missing from the available versioned local changelog

Reviewed 2026-07-30. `~/.grok/CHANGELOG.md` contains no 0.2.108 section, and
the flat `~/.grok/CHANGELOG.json` does not attribute items to it. No release
history or Cassy verdict is inferred.

### 0.2.107 — missing from the available versioned local changelog

Reviewed 2026-07-30. `~/.grok/CHANGELOG.md` contains no 0.2.107 section, and
the flat `~/.grok/CHANGELOG.json` does not attribute items to it. No release
history or Cassy verdict is inferred.

### 0.2.106 — scheduled-task lifecycle · clipboard fallback

Reviewed 2026-07-22 (diary-grok / cas-4aef). Host install is **0.2.106**.
Source: `~/.grok/CHANGELOG.md` (2026-07-18).

- **“Added `GROK_CLIPBOARD_NO_OSC52` env var”** and **copies always write a backup
  file when the terminal clipboard fails.** → ⏭ n/a. These improve interactive
  clipboard recovery and terminal compatibility; Cassy does not configure Grok's
  clipboard transport in `PtyConfig::grok`.
- **“Scheduled tasks can now be updated in place; one-time tasks are retired in
  favor of background commands.”** → ✅ no action. This changes Grok-native task
  scheduling/background commands, not Cassy task leases or the Cassy-managed factory
  worker process lifecycle. Keep the distinction explicit when diagnosing a Grok
  “background task”: it is not necessarily a Cassy task or worker.
- **Minimal-mode syntax highlighting is visible on light terminals.** → ⏭ n/a
  (rendering only; factory workers are not launched through minimal-mode UI flows).

### 0.2.105 — model defaults · login-shell env · rules/MCP · compaction · fleet UX

Reviewed 2026-07-22 (diary-grok / cas-4aef). Source:
`~/.grok/CHANGELOG.md` (2026-07-18).

- **“Default model is now Grok 4.5 with high/medium/low reasoning effort and
  improved compaction settings.”** → 👀 **watch — model/effort defaults.** Cassy only
  passes `--model` and `--reasoning-effort` when the factory requests them, so an
  unpinned worker now inherits Grok 4.5 and its new defaults. The listed effort
  levels remain within Cassy's verified vocabulary, but this changelog review does
  not replace a live flag/behavior smoke.
- **“Local shell tools now see the same environment variables, aliases, and
  functions as your login shell.”** → 👀 **watch — environment boundary.** Cassy
  supplies identity and factory metadata on the top-level Grok child. This fix is
  favorable for commands Grok launches, but login-shell initialization can also
  add or override environment state; smoke that `CAS_AGENT_NAME`, `CAS_SESSION_ID`,
  and `CAS_FACTORY_WORKER_CLI=grok` remain visible after the upgrade.
- **“Global rules from `~/.grok/rules` and compatible vendor homes are now
  discovered correctly.”** → 👀 **watch — system-prompt layering.** Cassy's
  load-bearing role contract is appended explicitly with `--rules`; newly restored
  global/vendor rules are another prompt source and must not displace or contradict
  that injected contract. No spawn change is indicated.
- **MCP OAuth logins now accept RFC 9207 issuer callbacks.** → ✅ no action for the
  current Cassy stdio server. It improves discovery/login compatibility for remote
  OAuth MCP servers but does not alter Cassy's persistent project/user MCP discovery
  or Grok's `cas__*` tool namespace.
- **Background tasks finishing after Ctrl+C no longer resume the model; Ctrl+\\ from
  the dashboard returns to the originating agent; fleet roster entries render even
  with an empty local agent list.** → 👀 **watch — lifecycle/roster UX.** These are
  Grok-owned background-agent and dashboard behaviors, not Cassy lease/roster state.
  The fixes reduce confusing post-cancel resumes and missing rows, but Cassy remains
  authoritative for factory membership and worker lifecycle.
- **Long-session compaction no longer fails when servers reject `tool_choice: none`
  with tools attached.** → 👀 **watch — long factory sessions.** This is a direct
  reliability improvement for tool-using workers; verify that Cassy rules and identity
  survive a real compaction before treating the 0.2.106 install as validated.
- **`/btw` in minimal mode, snap-prompt appearance, `/summarize`, syntax colors, and
  scrolling smoothness.** → ⏭ n/a (interactive commands/rendering; no Cassy launch,
  MCP, rules, transcript, or process contract change).

### 0.2.104 — background status · idle authentication recovery

Reviewed 2026-07-22 (diary-grok / cas-4aef). Source:
`~/.grok/CHANGELOG.md` (2026-07-17).

- **“Background work counts now appear in a persistent status line instead of
  repeated transcript messages.”** → 👀 **watch — transcript/liveness evidence.** A
  presentation change should not alter session transcript activity, but Cassy liveness
  resolves Grok sessions under `~/.grok/sessions/*`. Confirm long background work
  still produces enough transcript/file activity for diagnostics rather than
  assuming status-line updates are persisted messages.
- **Authentication recovery for idle sessions after token timeouts.** → 👀 **watch —
  worker longevity.** This should reduce dead idle workers after auth expiry; it does
  not change Cassy leases, restarts, or its source of worker truth.
- **Retry errors hide raw HTML, rate-limit messages show server detail, and in-place
  prompt editing is temporarily disabled.** → ⏭ n/a (error copy and interactive
  editor behavior only).

### 0.2.103 — missing from the installed local changelog

Reviewed 2026-07-22 (diary-grok / cas-4aef). The installed
`~/.grok/CHANGELOG.md` jumps from **0.2.104** to the end of the file; neither it nor
the current flat `~/.grok/CHANGELOG.json` provides a 0.2.103 section. No release
items, date, or Cassy verdict are fabricated from the version number alone.

### 0.2.102 — missing from the installed local changelog

Reviewed 2026-07-22 (diary-grok / cas-4aef). The installed
`~/.grok/CHANGELOG.md` has no 0.2.102 section, and the current flat
`~/.grok/CHANGELOG.json` does not attribute any item to it. No release items, date,
or Cassy verdict are fabricated. The already-recorded 0.2.101 entry below comes from
the earlier 2026-07-14 host snapshot; it does not fill this evidence gap.

### 0.2.101 — inspect multi-harness settings · queue/status polish · refresh rate

Reviewed 2026-07-14 (w-grok-diary / cas-5828). Host install is **0.2.101**.
Source: `~/.grok/CHANGELOG.md` (2026-07-13).

- **"grok inspect now shows effective compatibility settings for Cursor, Claude, and
  Codex sessions."** → 👀 **opportunity / ops win, no Cassy code required.** Multi-harness
  inspect is exactly the debugging surface factory hosts need when mixing CLIs. Does not
  change spawn flags; useful when validating MCP discovery and compat layers after
  upgrades. No task.
- **"New setting: Match display refresh rate" (native high-refresh TUI cadence).** →
  ⏭ n/a (host TUI preference; orthogonal to `PtyConfig::grok`).
- **"Parked subagent status no longer duplicates or interleaves incorrectly in
  scrollback."** → ✅ no action — render fix. Factory may spawn Grok-side subagents;
  cleaner scrollback only. Not a spawn/MCP/rules break.
- **"Status line during waits shows elapsed time before the queued-message hint."** →
  ⏭ n/a (TUI chrome).
- **"Queued messages sent with Enter now appear immediately instead of vanishing
  briefly."** + related queue reliability in 0.2.100 → 👀 **watch (factory messaging
  UX).** Supervisor→worker delivery often lands as injected/queued turns. Appearance
  glitches can look like "message lost" during ops; this is a harness fix, not a Cassy
  change. Verify subjectively on upgrade if operators still report vanished queue items.
- **"Resume hint after quitting minimal mode prints the correct `grok --minimal
  --resume` command."** → ⏭ n/a (minimal-mode UX; factory workers are not launched in
  that interactive path).
- **"Rate-limit messages correctly direct API-key users to team plans."** → ⏭ n/a
  (billing/copy).

### 0.2.100 — cross-harness session picker · queue Enter · hooks disabled-at-start · pane-closed crash

Reviewed 2026-07-14 (w-grok-diary / cas-5828). Source: `~/.grok/CHANGELOG.md`
(2026-07-13). **Seed-floor version** — oldest section currently present in the local
changelog; no pre-0.2.100 entries inventable from this host.

- **"Session picker discovers and resumes recent Claude Code, Codex, and Cursor
  sessions"** + **"Welcome screen one-click resume nudge for recent Claude, Codex, or
  Cursor sessions."** → 👀 **strategic / host UX, not factory spawn.** Interesting for
  multi-harness hosts running Cassy, but factory panes use fresh `--session-id` UUIDs and
  do not resume foreign harness sessions via this picker. No code action; note for
  onboarding docs only.
- **"Web fetch tool preserves full truncated page content as readable artifacts."** →
  ✅ no action (agent tool quality; not a launch touchpoint).
- **"Multiline mode correctly sends the top queued message on empty Enter when a turn
  is running"** + **"Queued commands no longer disappear or delay when pressing Enter
  twice quickly during a running turn."** → 👀 **watch — input/queue path.** Same class
  as 0.2.101 queue-visibility fixes: factory coordination depends on messages actually
  enqueueing during long turns. Harness-side reliability win; smoke "message during
  running turn" after big Grok bumps.
- **"Minimal mode text readable on dark terminals."** → ⏭ n/a.
- **"Grok no longer crashes when printing resume hints after the terminal pane has
  closed."** → 👀 **watch — factory mux / pane lifecycle.** Factory workers run inside
  Cassy-managed panes; a crash on post-close resume-hint printing could have looked like
  a worker death. Fix is pure harness; confirm no residual panic on worker shutdown
  after upgrade. No Cassy change expected.
- **"Long-running turns with multiple waits show updated status markers instead of
  appearing stuck."** → ✅ no action — direct win for long factory tasks (stall
  false-positives from "stuck" UI). Complements Cassy is-wedged logic; does not replace
  transcript-path correctness (`~/.grok/sessions/*` + `CAS_FACTORY_WORKER_CLI=grok`).
- **"Claude and Cursor hooks are now correctly disabled at session start when disabled
  in config."** → 👀 **touchpoint: hooks/config posture.** Grok already ignores
  SessionStart *stdout* for Cassy context injection (we use `--rules` + env). This line is
  about honoring "disabled in config" for Claude/Cursor-compat hooks — verify that
  disabling hooks in config does not also strip something Cassy still relies on (unlikely
  for factory spawn, since we do not depend on SessionStart stdout). On upgrade, re-check
  that `CAS_SESSION_ID` registration and `--rules` role text still land with hooks
  disabled.

---

## Backlog of opportunities (not required, tracked)

- **1.0.5 validation:** ✅ complete. The installed/latest release is validated
  through the complete live checklist and typed
  `grok-build-1.0.5-2026-08-25` receipt; the prior 0.2.114 receipt remains the
  historical baseline.
- **Changelog history depth:** find an authoritative release surface for the missing
  0.2.102–0.2.103 and 0.2.107–0.2.111 notes, plus any pre-0.2.100 history,
  before backfilling them. The companion JSON remains unversioned; keep every gap
  and the 0.2.100 evidence-backed seed floor explicit until attributable sources
  exist.
- **SessionStart stdout:** if a future Grok release starts delivering SessionStart
  stdout like Claude, re-evaluate whether `--rules` remains the sole context path or
  becomes defense-in-depth (would be a deliberate EPIC, not a silent drop of `--rules`).
- **Queue/input reliability:** 0.2.100–0.2.101 cluster of queue/Enter fixes — if factory
  operators still report lost mid-turn messages on Grok workers, capture repro before
  assuming Cassy delivery is at fault.
