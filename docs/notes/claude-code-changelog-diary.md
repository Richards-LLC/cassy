# Claude Code Changelog Diary — Cassy Response Ledger

A living, **newest-first** ledger of Claude Code releases and how Cassy responded to
each. The question this doc answers in one place: *"Does this Claude Code change
require a Cassy change, and if so, where's the proof?"*

This is the index layer. Deep per-EPIC working notes live in their own dated files
(e.g. `2026-06-02-cc160-hook-surface.md`); this diary links out to them.

Sibling ledgers for the other supported harnesses: `codex-changelog-diary.md` and
`grok-changelog-diary.md`; `antigravity-changelog-diary.md` seeds a fourth, not yet a Cassy
harness.

## How to update

When a new Claude Code version ships:

1. Pull the changelog: `curl -s https://raw.githubusercontent.com/anthropics/claude-code/main/CHANGELOG.md`
2. For each user-facing item, decide a verdict against Cassy (table legend below).
   Most items are `✅ no action` — Cassy rides the harness, it doesn't fork it.
3. Add a new `## <version>` section at the TOP of the Entries list with the relevant
   items + verdict + reasoning. Only record items with a real Cassy angle; skip pure
   harness UI/perf fixes unless they touch a surface Cassy depends on.
4. Update the Index table.
5. If an item triggers actual work, file a Cassy task/EPIC and link it here. If it's a
   "reviewed, no change needed" conclusion worth not re-litigating, also drop a
   `reference`-type Cassy memory.
6. After the diary update merges, publish the mandatory shared **#cas-internal**
   harness thread: one parent plus exactly three replies ordered **Grok, Claude,
   Codex**. Follow [the release Slack rubric](../RELEASE_SLACK_RUBRIC.md), including
   its version-range, verdict/action, source-gap, and no-internal-narration rules.

### Verdict legend

| Verdict | Meaning |
| --------- | --------- |
| ✅ no action | Reviewed; Cassy unaffected or already insulated |
| 🟢 already covered | Cassy already does the equivalent on its own surface |
| 👀 opportunity | Not required, but a cleaner path Cassy could adopt — tracked, not urgent |
| 🔧 fix shipped | Required a Cassy change; landed (link commit/version) |
| 🏗 EPIC | Large enough to warrant a factory EPIC (link epic note) |
| ⏭ n/a | Internal / no user-facing surface |

## Version status

- **Cassy validated against:** Claude Code **2.1.280**, with the complete isolated
  factory matrix recorded in
  `crates/cas-pty/conformance/claude-code-2.1.280-2026-09-23.json`.
- **Locally installed:** **2.1.302** (`2.1.302 (Claude Code)`, checked 2026-10-17); npm
  `@anthropic-ai/claude-code` reports the same version as latest.
- **Latest reviewed:** **2.1.285**. The changelog sections for **2.1.286–2.1.302** are **not yet
  triaged** in this diary (named source gap below).
- **Gap:** the installed version is 22 patches beyond the validated **2.1.280** pin. The
  2026-10-17 parity audit below compares Claude and Codex wiring; it does not establish a new
  live conformance receipt.

## Index

| CC version | Headline | Cassy verdict | Pointer |
| ------------ | ---------- | ------------- | --------- |
| 2.1.302 (installed) | 2026-10-17 Claude↔Codex parity audit: Claude remains the fully wired reference | 🟢 / 👀 | this doc |
| 2.1.286–2.1.302 | Seventeen releases not yet triaged | ⏭ source gap | [changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md) |
| 2.1.285 | Hook completion/cancellation · deferred MCP · background command deadlines | 🟢 / ✅ / 👀 | this doc |
| 2.1.284 | MCP resume/startup waits · elicitation blocking · auto-mode default | 🟢 / ✅ | this doc |
| 2.1.283 | MCP progress/cleanup · config-write errors · prompt-file composition | 🟢 / ✅ | this doc |
| 2.1.282 | Resume history · managed policy parsing · reserved MCP skill names | 🟢 / ✅ | this doc |
| 2.1.281 | MCP-hook readiness · bypass-mode rm timeout · AGENTS.md/provider support | 🟢 / ✅ / 👀 | this doc |
| 2.1.280 | Opus 5.5 default · MCP description cap · hook telemetry · subagent/message reliability | 🟢 / ✅ | this doc |
| 2.1.279 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.278 | Server-side auto-mode classifier default | ✅ no action | this doc |
| 2.1.277 | AGENTS.md support · headless/MCP/plugin reliability | 🟢 / ✅ | this doc |
| 2.1.276 | Proxy/gateway advisor-tag regression fix | ✅ no action | this doc |
| 2.1.275 | Account gateway sign-in · send-now · account skill/plugin sync | ✅ no action | this doc |
| 2.1.274 | MCP startup/protocol negotiation · managed-settings telemetry | 🟢 / ✅ | this doc |
| 2.1.273 | MCP disconnect diagnostics · gateway hints · subagent delivery | 🟢 / ✅ | this doc |
| 2.1.272 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.271 | Remote fast mode · MCP progress · hook feedback | 🟢 / ✅ | this doc |
| 2.1.270 | Read-only Bash git permission regression fix | ✅ no action | this doc |
| 2.1.269 | Plugin eval · workflow concurrency · repository OTEL metrics | ✅ no action | this doc |
| 2.1.268 | Managed MCP · task-tool gating · MCP/path hardening | 🟢 / ✅ | this doc |
| 2.1.267 | MCP/tool-list prompt-cache stability · managed policy fixes | 🟢 / ✅ | this doc |
| 2.1.266 | Gateway environment-variable regression repair | ✅ no action | this doc |
| 2.1.265 | Plugin directories · MCP legacy SSE · subagent resume correctness | 🟢 / ✅ | this doc |
| 2.1.264 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.263 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.262 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.261 | SendMessage offline delivery · MCP/tool-output settings | 🟢 / ✅ | this doc |
| 2.1.260 | Permission/path safety · agent-team transcript/message fixes | 🟢 / ✅ | this doc |
| 2.1.259 | Managed MCP · cross-session messaging · worktree isolation | 🟢 / ✅ | this doc |
| 2.1.258 | macOS launch and remote-session message fixes | ✅ no action | this doc |
| 2.1.257 | Fable 5.1 default · subagent model controls · MCP policy | 🟢 / ✅ | this doc |
| 2.1.256 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.255 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.254 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.253 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.252 | Bash output, project permissions, Remote Control reliability | ✅ no action | this doc |
| 2.1.251 | Model-switch hooks · agent streaming · SendMessage/MCP fixes | 🟢 / ✅ | this doc |
| 2.1.250 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.249 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.248 | Restricted mode · cross-session messaging · MCP diagnostics | 🟢 / ✅ | this doc |
| 2.1.247 | Hook/background output limits · runner/message reliability | 🟢 / ✅ | this doc |
| 2.1.246 | MCP interruption/arguments · hook and runner hardening | 🟢 / ✅ | this doc |
| 2.1.245 | Linux glibc 2.44 startup crash | ✅ no action | this doc |
| 2.1.244 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.243 | MCP reconnect · hook matcher · background/session diagnostics | 🟢 / ✅ | this doc |
| 2.1.242 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.241 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.240 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.239 | MCP, worktree, hook, and session reliability | 🟢 / ✅ / 👀 | this doc |
| 2.1.238 | MCP initialization/trust · runner lifecycle · delivery correctness | 🟢 / ✅ | this doc |
| 2.1.237 | Deleted-cwd recovery · skill reload · auto-mode/delivery safety | 🟢 / ✅ / 👀 | this doc |
| 2.1.236 | Hook/auto-mode safety · deleted-cwd and runner lifecycle | 🟢 / ✅ | this doc |
| 2.1.235 | Agent availability · permission and message-delivery correctness | 🟢 / ✅ | this doc |
| 2.1.234 | NT-path/MCP redaction · permission and session correctness | 🟢 / ✅ | this doc |
| 2.1.233 | MCP v2/hooks/skills · native task-tool removal | 🟢 / ✅ / 👀 | this doc |
| 2.1.232 | Fork/background defaults · cross-session/MCP/path hardening | 🟢 / ✅ | this doc |
| 2.1.231 | MCP OAuth redirect-URI repair | ✅ no action | this doc |
| 2.1.230 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.229 | Self-hosted hook/MCP startup fixes · workflow fan-out · sandbox hardening | 👀 / 🟢 | this doc |
| 2.1.228 | Worktree/session cleanup · skill shadowing hardening · deferred-tool correctness | 🟢 direct wins | this doc |
| 2.1.227 | Generic reliability and UI rollup | ✅ no action | this doc |
| 2.1.226 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.225 | Headless message delivery · agent workspace trust · MCP OAuth recovery | 👀 / 🟢 | this doc |
| 2.1.224 | Cross-session message controls · worktree/session isolation · MCP discovery | 👀 / 🟢 | this doc |
| 2.1.223 | Permission/workflow sandbox hardening · bounded context and review behavior | 🟢 direct wins | this doc |
| 2.1.222 | Worktree and background-hook isolation · MCP error visibility | 🟢 direct wins | this doc |
| 2.1.221 | Print-mode MCP startup · background commits/worktrees · permission hardening | 👀 / 🟢 | this doc |
| 2.1.220 | Generic bug-fix and reliability rollup; no component detail in the official note | ⏭ source-limited | this doc |
| 2.1.219 | **Opus 5 default** · bounded dynamic/nested agent changes · MCP startup/connection diagnostics | 👀 config watch / 🟢 / ✅ | this doc |
| 2.1.218 | Built-in `/code-review` backgrounds · **tool/transcript evidence-loss fixes** | ✅ no action / 🟢 win | this doc |
| 2.1.217 | **subagent concurrency/depth caps** · transcript-loss warnings · MCP-output leak + symlink-isolation fixes | 🟢 wins / ✅ | this doc |
| 2.1.216 | **worktree escape routes closed** · resumed-agent restrictions restored · long-session stalls fixed | 🟢 direct wins | this doc |
| 2.1.215 | `/verify` and `/code-review` no longer auto-invoked | ✅ no action | this doc |
| 2.1.214 | **hook exit-2 blocking restored** · long-tool heartbeat · permission + SessionStart fork semantics | 🟢 wins / ✅ | this doc |
| 2.1.213 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.212 | **subagent/session caps** · long MCP calls auto-background · hook-halt + worktree-symlink fixes | 👀 watch / 🟢 wins | this doc |
| 2.1.211 | **subagent model override survives resume** · truthful background results · worktree-wide approvals | 🟢 wins / ✅ | this doc |
| 2.1.210 | **worktree-isolated git mutation fixed** · hook-timeout semantics · dead-worker lock cleanup | 🟢 direct wins | this doc |
| 2.1.209 | `/model` + dialogs unblocked in `claude agents` background sessions | ⏭ n/a | — |
| 2.1.208 | **catastrophic `rm` still prompts under `--dangerously-skip-permissions` when command has `$(…)`** · long-session hook/MCP memory leaks fixed · MCP tool-pool cache | 👀 watch / ✅ | this doc |
| 2.1.207 | **agent-teams mailbox crash-loop fixed** · skill/worktree bracket-glob parse fixes · plugin shell-form `${user_config.*}` rejected | 🟢 win / ✅ | this doc |
| 2.1.206 | **MCP per-server `request_timeout_ms` honored** · OAuth MCP refresh recovery · `EnterWorktree` confirm outside `.claude/worktrees/` | ✅ / 👀 | this doc |
| 2.1.205 | **background notifications deny fabricated human-approval** · `--json-schema` invalid-schema no longer silent · verify-skills rewrite thrash fixed | 🟢 / ✅ | this doc |
| 2.1.204 | **SessionStart hook streaming in headless — no more mid-hook idle-reap** | 🟢 direct win | this doc |
| 2.1.203 | **Bash "arg list too long" with many git worktrees fixed** · worktree-isolated subagent cwd fix · subagents less re-delegate | 🟢 wins | this doc |
| 2.1.202 | Workflow script parse fixes · **re-invoked skill no longer duplicates instructions** · resume-picker slow with many worktrees fixed · `/review` back to single-pass | ✅ no action (wins ride free) | this doc |
| 2.1.201 | Sonnet 5 sessions drop mid-conversation system role for harness reminders | ✅ no action | this doc |
| 2.1.200 | **`AskUserQuestion` no longer auto-continues by default** · "default" mode renamed "Manual" · tmux 3.4+ flicker fix | 👀 watch | this doc |
| 2.1.199 | **SessionStart/SubagentStart stderr no longer hidden on exit 2** · SendMessage respawn-name misroute fix · subagent API-error reporting | 🟢 already covered / ✅ | this doc |
| 2.1.198 | **Subagents background by default** · **agent-teams: dead teammate reports "failed" to lead** · launcher messages = task direction | 👀 watch / 🟢 win | this doc |
| 2.1.197 | **Claude Sonnet 5 GA — new CC default model, 1M context, $2/$10 promo to Aug 31** | 👀 opportunity | this doc |
| 2.1.196 | MCP self-approval tightening · streaming idle watchdog **default-on** · `/code-review` −25% tokens | ✅ no action / 👀 watch | this doc |
| 2.1.195 | **Hook matchers with hyphenated identifiers now exact-match** (Cassy uses `matcher:"task-verifier"`) | 🟢 already aligned | this doc |
| 2.1.193 | `autoMode.classifyAllShell` · OTEL `assistant_response` logging default | ✅ no action | — |
| 2.1.191 | **Comma-separated hook matchers silently never firing — fixed**; permanent stop-agent | ✅ no action | this doc |
| 2.1.187 | **Schema structured-output reliability** · subagent depth · agent-worktree leak cleanup | 👀 watch | this doc |
| 2.1.186 | **`Agent(type)`/`Agent(x,y)` enforced for named spawns** · `claude mcp login/logout` | ✅ no action | this doc |
| 2.1.183 | **tmux teammate pane launch + spawn keystroke-leak fix** · destructive-git auto-block | 👀 touchpoint | this doc |
| 2.1.181 | Bun 1.4 · foreground-subagent depth cap · `mcp get/list` tools-fetch status | ✅ no action | — |
| 2.1.178 | **Agent Teams: `TeamCreate`/`TeamDelete` removed → implicit team** · nested skills · `disallowedTools` MCP specs | 🟢 already covered | this doc |
| 2.1.176 | skill hot-reload · hook `if`-conditions for Read/Edit/Write paths · Fable 5 auto-mode fallback | ✅ no action | — |
| 2.1.174 | **skill hot-reload only re-announces changed skills** · Workflow `agent()` attribution | 🟢 already covered | this doc |
| 2.1.170 | **Claude Fable 5** (Mythos-class model) GA + VS Code / inherited-env transcript-save fix | 👀 evaluate | this doc |
| 2.1.169 | **`--safe-mode`**, `/cd`, **`disableBundledSkills`**, `agents --json` state/id, managed-MCP enforcement fixes | ✅ no action / 👀 noted | this doc |
| 2.1.168 | Bug-fix rollup | ⏭ n/a | — |
| 2.1.167 | Bug-fix rollup | ⏭ n/a | — |
| 2.1.166 | `fallbackModel`, deny-rule globs, **SendMessage authority hardening** | ✅ no action | this doc |
| 2.1.165 | Bug-fix rollup | ⏭ n/a | — |
| 2.1.163 | Managed version pinning, `/plugin list`, **Stop/SubagentStop `additionalContext`** | 👀 opportunity | this doc |
| 2.1.162 | `claude agents` polish, perm-rule correctness, **Ctrl+V image paste** | 🟢 already covered | this doc |
| 2.1.161 | Telemetry labels, MCP secret redaction, parallel-tool isolation | ✅ no action | this doc |
| 2.1.160 | Sensitive-file write prompts, **"workflow"→"ultracode" rename** | ✅ no action | this doc |
| 2.1.159 | Internal infra | ⏭ n/a | — |
| 2.1.152–160 | Hook surface (reloadSkills, sessionTitle, disallowed-tools, MessageDisplay) | 🏗 EPIC → shipped v2.18.0 | [cc160 note](2026-06-02-cc160-hook-surface.md) |

---

## Entries

### 2026-10-17 — installed 2.1.302 parity audit (not a release entry)

Audited 2026-10-17 against installed `2.1.302 (Claude Code)`, `claude --help` and Cassy's wiring,
as the reference side of a Claude↔Codex parity check. Nothing here was run live.

- **Lifecycle hooks:** Cassy wires `SessionStart`, `Stop`, `UserPromptSubmit`, `PreCompact`,
  `PreToolUse` and `PostToolUse` for Claude. Claude remains the reference for startup context,
  stop handling and compaction. → 🟢.
- **MCP tool guard:** Claude `PreToolUse` hooks match MCP tools, so Cassy's MCP write guards
  (for example the Violet-only Slack write rule) are enforced by hook. On Codex, an isolated
  canary on 2026-10-17 21:13Z proved a `PreToolUse` matcher can fire for MCP calls, but Cassy's
  default Codex hooks match only shell tools, and MCP execution after the hook was not exercised.
  → 🟢 for Claude.
- **Agents:** Cassy ships `.md` agents (task verifier and others), and the CLI also accepts
  `--agents`; `claude agents` lists background sessions. → 🟢.
- **Background sessions:** `--bg/--background` starts or continues a session in the background.
  Cassy does not use it; workers run in factory panes. → ✅ no action.
- **User finish command:** `~/.claude/commands/finish.md`. Codex runs the same wrap-up as the
  `$finish` skill, and Grok as a skill. → ✅.

Source gap: changelog sections for 2.1.286–2.1.302 are not yet reviewed here; the official
changelog research (cas-f1ca) feeds a follow-up diary entry. None of this is a 3.63 dependency.

### 2.1.285 — hook completion/cancellation · deferred MCP · background command deadlines

Reviewed 2026-09-30. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21285).

- **Synchronous hooks finish when their own process exits even if a detached child retains
  output handles; cancellation during setup prevents a shell command or hook from starting.**
  → 🟢 **host lifecycle win.** Cassy's SessionStart/PreToolUse hooks benefit without changing
  their event payloads or config (`cas-cli/src/cli/hook/config_gen.rs`). This is source review;
  the 2.1.280 receipt does not validate these new timing paths.
- **Tool-level `anthropic/alwaysLoad=false` takes precedence over a server's eager-loading
  setting; disabled mid-session MCP tools disappear in SDK/headless sessions, and stdio
  diagnostics handle omitted `type` and redact plugin connection details.** → ✅ **no action.**
  Cassy uses its configured `cas` stdio server and does not depend on plugin diagnostics,
  the reserved `widgets` server name, or forced eager loading. Normal deferred discovery
  remains the client contract.
- **Background Bash/PowerShell commands gain enforced deadlines (30-minute default, two-hour
  maximum), and resumed background sessions accept follow-up prompts.** → 👀 **watch — long
  command liveness.** Cassy's worker guidance already requires background logs for long work;
  a log alone does not prevent the host deadline. No Cassy code change follows from the notes;
  future live validation should check command completion and notification timing.
- **Forked/headless subagent permission and result delivery, pending-plan hook inputs, and
  malformed compacted transcripts are repaired.** → 🟢 **host reliability win.** Explicit
  `bypassPermissions`, inherited `CAS_*` identity, and Cassy's durable coordination remain
  the launch contract (`crates/cas-pty/src/pty.rs::PtyConfig::claude`). New WebFetch/retry env
  switches and Windows system-env restrictions do not rename Cassy's identity variables.

### 2.1.284 — MCP resume/startup waits · elicitation blocking · auto-mode default

Reviewed 2026-09-30. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21284).

- **Resumed MCP calls wait up to ten seconds for a connecting server; the non-interactive
  first turn still waits up to two seconds for servers named by allowed tools or MCP hooks
  even with startup wait set to zero.** → 🟢 **MCP readiness win.** Cassy's stdio tools and
  hook dispatch retain their names and payloads; these are host readiness bounds, not Cassy
  task timeouts. Interactive reconnect-all and policy-aware `mcp add` errors improve recovery.
- **Failed hooks log stderr and status more reliably; Elicitation/ElicitationResult JSON
  blocking decisions now decline requests.** → ✅ **no action.** Cassy's generated hooks use
  their existing events; they do not register these two elicitation events. No new hook
  registration is required (`cas-cli/src/cli/hook/config_gen.rs`).
- **Interactive terminal/VS Code sessions default to auto mode when permission mode is
  unspecified; Explore inherits an unrecognized custom model instead of switching tiers.**
  → ✅ **no action.** Cassy's Claude worker explicitly passes
  `--permission-mode bypassPermissions` alongside `--dangerously-skip-permissions`;
  model pins remain explicit.

### 2.1.283 — MCP progress/cleanup · config-write errors · prompt-file composition

Reviewed 2026-09-30. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21283).

- **Background MCP progress survives handoff, starting stdio servers are cleaned up at exit,
  and transient remote 404s no longer poison the connection.** → 🟢 **MCP lifecycle win.**
  Cassy's `cas serve` stdio lifecycle benefits; remote authentication and progress UI require
  no change to Cassy's tool dispatch or inherited env.
- **MCP config writes report failure, server instructions count toward context, and MCP image
  results are also written to files.** → ✅ **no action.** Cassy's integration owns its config
  writes and textual task receipts; these changes improve client observability. Opt-in
  `OTEL_LOG_TOOL_CONTENT` logging remains a host setting, not a Cassy logging requirement.
- **Text and file system-prompt flags compose, and the 2.1.282 `claude-ai` name restriction is
  reverted.** → ✅ **no action.** Cassy's Claude role priming uses hooks and a queued launch
  contract, not self-hosted runner prompt wrappers or a server named `claude-ai`.

### 2.1.282 — resume history · managed policy parsing · reserved MCP skill names

Reviewed 2026-09-30. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21282).

- **Continue/resume retains prior reasoning and tool history more faithfully; one invalid
  managed setting no longer drops an entire permissions/worktree block.** → 🟢 **host
  reliability win.** Cassy's transcript evidence and worktree isolation remain authoritative;
  the host repair does not require a new Cassy state transition.
- **Servers named `anthropic-skills` or `claude-ai` stop listing skills/prompts, while tools
  remain available.** → ✅ **no action.** Cassy's server is `cas`; neither reserved name is
  used. The `claude-ai` portion is reverted in 2.1.283. SessionStart prompt-display and editor
  UI fixes introduce no hook payload or env change.

### 2.1.281 — MCP-hook readiness · bypass-mode rm timeout · AGENTS.md/provider support

Reviewed 2026-09-30. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21281).

- **Blocking `mcp_tool` hooks wait for their connecting server; resumed MCP/tool-search history
  and interrupted tool outcomes are retained more accurately.** → 🟢 **host reliability win.**
  Cassy's hooks remain command hooks invoking `cas hook`, while its MCP names and durable
  coordination records stay independent. URL-mode elicitation adds no requirement to the
  local stdio server.
- **Dangerous recursive removals involving command substitution prompt even in bypass mode;
  dangerous-rm prompts deny after two minutes unless the timeout is explicitly disabled.**
  → 👀 **watch — unattended commands.** Cassy's launch still selects bypass mode, but that
  flag does not promise every destructive shell command runs unprompted. Cassy does not set
  the new rm opt-out variables; these are host policy bounds, not a demonstrated Cassy bug.
- **AGENTS.md works across third-party providers and telemetry-disabled sessions; launch env
  takes precedence over settings env, with diagnostics for ignored variables.** → ✅ **no
  action.** Cassy already supplies the canonical AGENTS.md and process-level `CAS_*` identity.
  Self-hosted runner migration to prompt files does not affect `PtyConfig::claude`.
- **Send-now backgrounds running tools rather than cancelling; child sessions inherit
  `--setting-sources` restrictions.** → ✅ **no action.** Cassy's urgent Claude redirect uses
  Esc in the validated 2.1.280 matrix, not send-now. The installed 2.1.285 redirect remains
  unvalidated; no source-note evidence warrants changing the injection contract here.

### 2.1.280 — Opus 5.5 default · MCP description cap · hook telemetry · subagent/message reliability

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21280).

**Validated factory pin: Claude Code 2.1.280 (2026-09-23).** The live `PtyConfig::claude` matrix passed permission bypass, Opus 5.5/high, worker startup, root and follow-up `mcp__cas` calls, SessionStart/PreToolUse hooks, CAS identity, worktree cwd, a rules-only canary, and urgent Esc redirect. Typed receipt: `crates/cas-pty/conformance/claude-code-2.1.280-2026-09-23.json`; proof: `/home/pippenz/.cas/artifacts/cas-ef93e/live-proof.txt`. Skill precedence against cloud-synced user skills and `CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS` behavior for calls over two minutes are `not_covered` with reasons in the receipt.

- **Claude Opus 5.5 (`claude-opus-5-5`) became the default Opus model, with a 1M context window and new pricing.** → 🟢 **already covered.** Model availability and lane-placement drift are recorded for the active Cassy task `cas-8505` (model-lane refresh); that task owns the evidence brief, while this diary does not change the registry.
- **MCP descriptions can use a configurable length cap, hook completion telemetry includes output sizes, and symlinked writes are checked by their landing path.** → 🟢 / ✅ **already covered / no action.** Cassy's MCP server, hook routing, and factory path guard remain Cassy-owned (`cas-cli/src/mcp/`, `.claude/settings.json`, and `cas-cli/src/factory_isolation.rs`); these host-side controls add no new Cassy contract.
- **Background subagent messages/reports, resumed transcripts, MCP reconnects, and malformed settings/transcripts are handled more reliably.** → 🟢 **lifecycle win.** Cassy's durable coordination queues, task leases, transcript records, and PTY/worktree ownership remain authoritative; no Cassy change follows.
- **Fullscreen controls, dialogs, plugins, artifacts, cloud sessions, VS Code, Claude Tag, and Code Review receive UI/reliability fixes.** → ⏭ **n/a.** These are outside Cassy surfaces.

### 2.1.279 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.279** section between 2.1.280 and 2.1.278. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.278 — server-side auto-mode classifier default

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21278).

- **Auto mode defaults to the server-side classifier for Claude API/Enterprise and Bedrock, Vertex, Foundry, and gateway users; `/status` reports the classifier location.** → ✅ **no action.** Cassy's hook and factory policy gates remain independent of Claude Code's classifier and do not infer approval from this status row.

### 2.1.277 — AGENTS.md support · headless/MCP/plugin reliability

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21277).

- **Projects without `CLAUDE.md` now read `AGENTS.md`; gateway proxy headers/egress controls and background-task notices were added.** → 🟢 / ✅ **already covered / no action.** This repository already carries the generated `AGENTS.md` surface, and Cassy's own agent mirrors and coordination messages remain separate from host instruction discovery.
- **Headless/SDK hangs, malformed transcripts/settings, MCP/plugin installs, Grep/Glob errors, and background-session crashes are repaired.** → 🟢 **host reliability win.** Cassy consumes the host through its PTY and MCP boundary, so no runtime or task-contract change is indicated.
- **VS Code, web, Claude Tag, and UI rendering fixes are outside Cassy.** → ⏭ **n/a.**

### 2.1.276 — proxy/gateway advisor-tag regression repair

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21276).

- **Requests through `ANTHROPIC_BASE_URL` proxies no longer fail because of the unsupported `advisor_20260301` input tag introduced in 2.1.275.** → ✅ **no action.** Cassy's gateway and MCP dispatch do not construct Claude advisor request tags.

### 2.1.275 — account gateway sign-in · send-now · account skill/plugin sync

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21275).

- **Gateway sign-in now confirms the named account; queued prompts can be sent immediately; account skills/plugins can sync into terminal sessions.** → ✅ **no action.** Cassy uses its own authenticated coordination and checked-in skill-sync surfaces; host account sync does not alter Cassy's task, hook, or worker contracts.
- **Forked subagent text, background notices, resumed transcripts, MCP reconnects, hook matching, and sandboxed output handling are repaired.** → 🟢 **already covered.** Cassy's durable queue/lease evidence and path guards remain authoritative around the host's improved delivery and safety behavior.
- **Plugin marketplace, artifact, VS Code, web, and cloud UI changes are outside Cassy.** → ⏭ **n/a.**

### 2.1.274 — MCP startup/protocol negotiation · managed-settings telemetry

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21274).

- **Non-interactive MCP startup can be bounded; MCP reconnects, legacy HTTP+SSE, list-change notifications, OAuth scope errors, and tool-call timeouts are clearer or more reliable.** → 🟢 **already covered.** Cassy's local `cas serve` owns its stdio server lifecycle and uses its own dispatch/runtime health; the host's remote MCP behavior does not change `mcp__cs__*`.
- **Managed-settings and OpenTelemetry events gain diagnostics; Bedrock, Vertex, Foundry, runner, hook, and transcript handling improve.** → ✅ **no action.** These are host/provider observability and lifecycle changes, not Cassy's task or verification records.
- **VS Code, artifact, web, Slack, and Code Review changes are outside Cassy.** → ⏭ **n/a.**

### 2.1.273 — MCP disconnect diagnostics · gateway hints · subagent delivery

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21273).

- **Gateway hint headers and an MCP disconnect/reconnect notification were added; MCP sign-in errors and provider login guidance improved.** → 🟢 **already covered / ✅ no action.** Cassy's stdio MCP server and coordination health are independently tracked; no new protocol or config is required.
- **Subagent/background result delivery, hooks, memory isolation, worktree/path checks, and long-session responsiveness were hardened.** → 🟢 **lifecycle win.** Cassy's queues, transcript evidence, and factory isolation remain the source of truth.
- **Cloud, VS Code, Claude Tag, and Code Review items are outside Cassy.** → ⏭ **n/a.**

### 2.1.272 — generic bug-fix and reliability rollup

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21272).

- Anthropic publishes only **“Bug fixes and reliability improvements”**, with no affected component or behavior named. → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's hooks, MCP server, PTY, factory, or verifier surfaces.

### 2.1.271 — remote fast mode · MCP progress · hook feedback

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21271).

- **Remote sessions gain fast mode, Bash allowed domains, hook feedback, and bounded runner drain behavior; `claude mcp serve` sends progress while a tool call runs.** → 🟢 / ✅ **already covered / no action.** Cassy's PTY and MCP runtime retain their own timeouts, progress, and worker leases; host fast-mode policy is not Cassy's lane or verification policy.
- **MCP reconnect, cross-session delivery, worktree isolation, skill cleanup, and background-session fixes improve host reliability.** → 🟢 **lifecycle win.** No Cassy protocol or coordination change follows.
- **UI, artifact, web, Slack, and Code Review items are outside Cassy.** → ⏭ **n/a.**

### 2.1.270 — read-only Bash git permission regression repair

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21270).

- **Read-only git commands in Bash no longer unexpectedly prompt after a long session.** → ✅ **no action.** Cassy's factory path/command guards and task verification do not depend on this host permission-cache behavior.

### 2.1.269 — plugin eval · workflow concurrency · repository OTEL metrics

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21269).

- **Plugin evaluation, output styles, Bash edit diffs, repository-tagged OTEL metrics, gateway model-discovery timeout, and workflow concurrency controls were added.** → ✅ **no action.** Cassy has its own skill/plugin sync, factory concurrency, lane registry, and durable verification metrics; the host features do not replace them.
- **Prompt caching, MCP reconnects, sandbox/path checks, background-agent delivery, and headless/VS Code reliability were repaired.** → 🟢 **already covered / lifecycle win.** Cassy's queue, transcript, and worktree records remain authoritative.
- **Cloud, Slack, and Code Review changes are outside Cassy.** → ⏭ **n/a.**

### 2.1.268 — managed MCP · task-tool gating · MCP/path hardening

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21268).

- **Managed MCP servers, JSON plugin commands, MCP secret redaction, OAuth recovery, and server/tool diagnostics were added or repaired.** → 🟢 / ✅ **already covered / no action.** Cassy's `cas serve` and `mcp__cs__*` tools have their own registration, credentials, and dispatch contracts.
- **Native Task tools are limited to selected Claude models; symlinked permission checks, worktree safety, runner sessions, and plugin paths were hardened.** → 🟢 **already covered.** Cassy uses its own CAS task tool and factory isolation, so host-native task availability does not change worker lifecycle.
- **Provider, UI, artifact, web, Slack, and Code Review items are outside Cassy.** → ⏭ **n/a.**

### 2.1.267 — MCP/tool-list prompt-cache stability · managed policy fixes

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21267).

- **MCP/plugin tools, resumed sessions, subagents, and connector changes no longer rewrite tool lists or discard earlier reasoning; managed hook/MCP policy parsing is safer.** → 🟢 **already covered / no action.** Cassy's MCP dispatch and durable coordination state do not rely on Claude's prompt-cache representation.
- **`maxEffortLevel`, workflow schema checks, runner registration, and provider/session fixes were added.** → ✅ **no action.** Effort and lane placement remain Cassy registry concerns tracked by `cas-8505`; this release does not require a code change here.
- **UI, cloud, Slack, and Code Review items are outside Cassy.** → ⏭ **n/a.**

### 2.1.266 — gateway environment-variable regression repair

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21266).

- **`CLAUDE_CODE_USE_GATEWAY` no longer forces Cloud-gateway sign-in when used alone with custom API-key or gateway configuration.** → ✅ **no action.** Cassy's worker launch environment does not delegate authentication policy to this Claude variable.

### 2.1.265 — plugin directories · MCP legacy SSE · subagent resume correctness

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21265).

- **Plugin directories, MCP legacy HTTP+SSE fallback, tool-result limits, OAuth, and MCP/server diagnostics were added or repaired.** → 🟢 **already covered / ✅ no action.** Cassy's MCP runtime is local stdio and its tool results, credentials, and dispatch are independently bounded.
- **Subagent resume, `SubagentStart` hook context, worktree/path containment, settings reload, and Remote Control delivery were repaired.** → 🟢 **host lifecycle win.** Cassy's hook mirror and worker lease/queue records remain authoritative.
- **VS Code and artifact changes are outside Cassy.** → ⏭ **n/a.**

### 2.1.264 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.264** section between 2.1.265 and 2.1.263. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.263 — generic bug-fix and reliability rollup

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21263).

- Anthropic publishes only **“Bug fixes and reliability improvements”**, with no affected component or behavior named. → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's hooks, MCP server, PTY, factory, or verifier surfaces.

### 2.1.262 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.262** section between 2.1.263 and 2.1.261. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.261 — SendMessage offline delivery · MCP/tool-output settings

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21261).

- **Offline Remote Control `SendMessage` now reports queued delivery, while output caps, policy diagnostics, and MCP reconnect/tool-list behavior improve.** → 🟢 / ✅ **already covered / no action.** Cassy's coordination queue already distinguishes durable enqueue/acknowledgment from receipt, and `cas serve` owns its MCP lifecycle.
- **Hook output, agent-team messages, background workflows, worktree checks, and runner liveness were repaired.** → 🟢 **lifecycle win.** Cassy's worker leases, transcript evidence, and factory isolation remain independent.
- **VS Code, provider, cloud, and artifact changes are outside Cassy.** → ⏭ **n/a.**

### 2.1.260 — permission/path safety · agent-team transcript/message fixes

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21260).

- **Permission-rule path handling, worktree-isolated reads, and MCP/tool availability were hardened; agent-team transcripts and `SendMessage` wakeups were repaired.** → 🟢 **already covered.** Cassy independently checks factory paths and uses durable coordination queues; host fixes reduce adjacent false positives without changing Cassy's contract.
- **The fullscreen diff/cost UI, gateway settings, self-hosted runner, model picker, and Fable 5.1 handling are host/provider features.** → ✅ **no action.** Model availability remains recorded by the lane-rubric work (`cas-8505`).

### 2.1.259 — managed MCP · cross-session messaging · worktree isolation

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21259).

- **Managed HTTP/SSE MCP servers, cross-session policy, MCP disconnect diagnostics, and headless/subagent delivery were improved.** → 🟢 **already covered.** Cassy uses its own `mcp__cs__*` server and durable coordination queue; host cross-session messaging does not replace CAS task ownership.
- **Worktree isolation, managed-settings parsing, stop/restart behavior, and plugin containment were hardened.** → 🟢 **already covered.** Cassy's factory worktree and PreToolUse guards remain separate defense in depth.
- **VS Code and cloud UI items are outside Cassy.** → ⏭ **n/a.**

### 2.1.258 — macOS launch and remote-session message fixes

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21258).

- **A macOS 12 launch regression and empty-content errors after re-sent permission approvals were fixed.** → ✅ **no action.** Cassy’s PTY launch support and task/verification flow do not depend on this host-specific regression.

### 2.1.257 — Fable 5.1 default · subagent model controls · MCP policy

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21257).

- **Claude Fable 5.1 (`claude-fable-5-1`) became the default Fable model with a 1M context window; gateway model discovery and subagent model controls were added.** → 🟢 **already covered.** Fable 5.1 placement is already shipped in the lane registry (`cas-bddf`), and the current measurement/rubric refresh (`cas-8505`) records model availability and any drift; no duplicate task or diary-side registry edit is needed.
- **MCP allow/deny behavior, hook/permission checks, worktree isolation, agent-team messaging, and runner/session recovery were hardened.** → 🟢 **already covered / ✅ no action.** Cassy's own task queue, hook mirror, and factory guards remain authoritative.
- **UI, artifact, cloud, provider, Slack, and Code Review changes are outside Cassy.** → ⏭ **n/a.**

### 2.1.256 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.256** section between 2.1.257 and 2.1.255. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.255 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.255** section between 2.1.257 and 2.1.254. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.254 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.254** section between 2.1.255 and 2.1.253. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.253 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.253** section between 2.1.254 and 2.1.252. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.252 — Bash output, project permissions, Remote Control reliability

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21252).

- **Bash output swapping, project-level “always allow” persistence, Remote Control stalls, and oversized background-task notifications were fixed.** → ✅ **no action.** Cassy's task evidence and worker coordination do not use Claude's background output swap or Remote Control notification path.

### 2.1.251 — model-switch hooks · agent streaming · SendMessage/MCP fixes

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21251).

- **`PreModelSwitch`/`PostModelSwitch` hooks, Opus 5 as the seat-based Enterprise default, prompt-cache reporting, and foreground-agent streaming were added.** → 🟢 / ✅ **already covered / no action.** Model availability and placement are tracked by `cas-8505`; Cassy's hook/task contracts are independent of host model-switch events.
- **Symlink/path permissions, `SendMessage` delivery, agent-team final messages, MCP handshake timeouts, and runner cleanup were repaired.** → 🟢 **lifecycle win.** Cassy's queue, lease, and factory isolation records remain authoritative.
- **UI, provider, cloud, Slack, and Code Review items are outside Cassy.** → ⏭ **n/a.**

### 2.1.250 — generic bug-fix and reliability rollup

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21250).

- Anthropic publishes only **“Bug fixes and reliability improvements”**, with no affected component or behavior named. → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's hooks, MCP server, PTY, factory, or verifier surfaces.

### 2.1.249 — official changelog source gap

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.249** section between 2.1.250 and 2.1.248. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.248 — restricted mode · cross-session messaging · MCP diagnostics

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21248).

- **`--restricted`, managed-settings diagnostics, cross-session `SendMessage`/`ListAgents`, and MCP authentication/configuration diagnostics were added or improved.** → 🟢 **already covered.** Cassy has its own typed task/coordination permissions and queue, and its MCP server registration remains independent of host cross-session messaging.
- **Worktree locks, hook errors, session cleanup, provider auth, and cloud/UI features were repaired.** → 🟢 / ✅ **already covered / no action.** Cassy's factory isolation and worker leases provide separate safeguards; no code change follows.

### 2.1.247 — hook/background output limits · runner/message reliability

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21247).

- **Hook/background output can no longer wedge a session; subagent fallback and runner readiness/reporting are clearer; cross-session messages collapse safely.** → 🟢 **already covered / lifecycle win.** Cassy's verifier evidence, task notes, queue acknowledgments, and factory lifecycle are independently durable.
- **Provider auth, plugin marketplace, Remote Control, cloud, and terminal UI fixes are outside Cassy.** → ⏭ **n/a.**

### 2.1.246 — MCP interruption/arguments · hook and runner hardening

Reviewed 2026-09-23. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21246).

- **Headless/remote MCP interruptions now report an explicit error; empty-schema arguments retain their real type; `Notification` hooks and strict MCP startup behavior are repaired.** → 🟢 **already covered / ✅ no action.** Cassy's MCP dispatch, hook routing, and verification records are Cassy-owned and do not depend on Claude's host-side transcript wording.
- **Background/session startup, worktree retention, dynamic workflow, plugin, runner polling, and Remote Control reliability were improved.** → 🟢 **lifecycle win.** Cassy's PTY/worktree manager and coordination leases remain authoritative.
- **UI, cloud, provider, artifact, and Code Review items are outside Cassy.** → ⏭ **n/a.**

### 2.1.245 — Linux glibc 2.44 startup crash

Reviewed 2026-08-25. Host on **2.1.245** (installed `claude --version`: **2.1.245**). Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21245).

- **Startup no longer crashes on Linux distributions shipping glibc 2.44.** → ✅ **no action.**
  This is a Claude binary startup/packaging fix; Cassy's factory PTY still launches the host and
  passes the Cassy environment (`crates/cas-pty/src/pty.rs`) without depending on the affected libc
  behavior. No Cassy code or configuration change is indicated.

### 2.1.244 — official changelog source gap

Reviewed 2026-08-25. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official raw changelog has no **2.1.244** section between 2.1.245 and 2.1.243. → ⏭ **source
  gap.** No release item or Cassy verdict is invented.

### 2.1.243 — MCP reconnect · hook matcher · background/session diagnostics

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21243).

- **Remote MCP servers in print/SDK sessions reconnect after dropped connections, MCP sign-in
  handles client-ID metadata redirects, and `/status` reports invalid MCP settings more clearly.**
  → 🟢 **already covered / ✅ no action.** Cassy's local `cs` server is stdio-owned and has no OAuth
  redirect flow; its server/runtime health and factory registration remain Cassy-owned
  (`cas-cli/src/mcp/server/runtime.rs`, `cas-cli/src/mcp/daemon.rs`). These host diagnostics and
  reconnects improve adjacent remote-server behavior without changing Cassy's protocol.
- **Cross-session delivery survives user namespaces/rootless containers, background subagents wake
  after Bash completion, and the messaging socket closes incomplete-line clients after 30 seconds.**
  → 🟢 **lifecycle win.** Cassy's durable coordination queues, leases, and daemon heartbeats remain
  authoritative; the host fixes reduce false stalls and malformed delivery around Claude sessions.
  No Cassy change follows.
- **Hook `if` matching no longer fires on unrelated command substitutions; plugin reload removes
  stale LSP tools; invalid `--agents` definitions now fail clearly.** → 🟢 / ✅ **already covered / no
  action.** Cassy's checked-in hook routing (`.claude/settings.json`) and task-verifier dispatch
  (`cas-cli/src/code_review_dispatch.rs`) do not depend on the old matcher bug or silent native-agent
  parsing. The remaining UI, model-picker, and memory/startup improvements have no Cassy angle.

### 2.1.242 — official changelog source gap

Reviewed 2026-08-25. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official raw changelog has no **2.1.242** section between 2.1.243 and 2.1.241. → ⏭ **source
  gap.** No release item or Cassy verdict is invented.

### 2.1.241 — generic bug-fix and reliability rollup

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21241).

- Anthropic publishes only **“Bug fixes and reliability improvements”**, with no affected component
  or behavior named. → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's
  hooks, MCP server, factory, or verifier surfaces.

### 2.1.240 — generic bug-fix and reliability rollup

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21240).

- Anthropic publishes only **“Bug fixes and reliability improvements”**, with no affected component
  or behavior named. → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's
  hooks, MCP server, factory, or verifier surfaces.

### 2.1.239 — MCP, worktree, hook, and session reliability

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21239).

- **Remote MCP reconnects recover from transient failures; MCP elicitation fits small terminals; and
  deferred tool executions retain their original OpenTelemetry trace.** → 🟢 **already covered.**
  Cassy's local stdio MCP server and tracing/verification records remain on Cassy's side; host-side
  reconnect, rendering, and trace continuity improve evidence around them without changing the
  `mcp__cas__*` contract.
- **Deleted-worktree hooks fall back instead of failing with `posix_spawn ENOENT`; sandboxed git can
  read a missing `.git/config.worktree`; `.worktreeinclude` and symlinked rules are handled correctly;
  and long `SessionStart`/`Setup` hooks keep remote sessions alive.** → 🟢 **direct host isolation and
  liveness wins.** Cassy independently stamps factory workers with `CAS_CLONE_PATH` in
  `crates/cas-pty/src/pty.rs`, manages `.cas/worktrees`, and keeps its own PreToolUse path guard in
  `cas-cli/src/factory_isolation.rs`. No runtime change is required.
- **Skills/commands with a UTF-8 BOM are no longer ignored, and session/teammate delivery reports
  unreachable or oversized destinations instead of silently losing messages.** → 👀 / 🟢 **watch /
  already covered.** Cassy-generated skill and agent mirrors are plain tracked Markdown, while Cassy
  coordination has its own durable queue and acknowledgment semantics. Continue checking mirror
  generation on upgrades; no task is warranted from this release.

- **2026-09-23 resolution:** Won't-do: generated mirrors are UTF-8 Markdown without BOM; a separate BOM check is unnecessary.

### 2.1.238 — MCP initialization/trust · runner lifecycle · delivery correctness

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21238).

- **Stdio MCP servers no longer receive `server/discover` before `initialize`; project MCP helpers
  require trust and run without inherited credential variables; disabled servers are shown without a
  health-check connection.** → 🟢 **direct host/MCP win.** Cassy's `cas serve` follows the MCP
  initialization contract and uses committed project configuration; no OAuth/helper behavior is
  embedded in Cassy's server. Host ordering and trust checks remove startup ambiguity around the
  adjacent surface.
- **Self-hosted runners can defer shutdown and refresh proxy authorization, and healthy runners are
  less likely to be removed after a slow poll.** → ✅ **n/a / no action.** Cassy factory workers use
  its PTY/worktree manager rather than Claude's self-hosted-runner service; the lifecycle authority
  stays in Cassy's coordination and worktree records.
- **Cross-session messaging reports refused/full queues instead of silent success; worktree-isolation
  refusals and MCP elicitation diagnostics are clearer.** → 🟢 **delivery and isolation win.** These
  host-side signals complement Cassy's own queue acknowledgments and factory isolation guards; no
  Cassy protocol or policy change follows.

### 2.1.237 — deleted-cwd recovery · skill reload · auto-mode/delivery safety

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21237).

- **Sessions whose working directory is deleted no longer break local MCP logs, background
  housekeeping, or session work; skills hot-reload cleanly in SDK/VS Code sessions; and self-hosted
  runner hooks finish before a released session resumes elsewhere.** → 🟢 **lifecycle win / 👀 watch.**
  Cassy's daemon and PTY paths already record the worktree/session root and `CAS_CLONE_PATH`; its
  skill sync owns the generated mirror. The host fixes reduce stale-session and stale-skill symptoms,
  but do not change Cassy's persistence or sync contract.

- **2026-09-23 resolution:** Won't-do: deleted-directory recovery and skill reload are host fixes; Cassy records worktree roots and syncs mirrors.
- **Auto mode no longer treats `Monitor` rules as trusted, and git status is not fooled by
  `status.showUntrackedFiles=no`.** → 🟢 **already covered.** Cassy's PreToolUse policy and factory
  commit/path guards remain separate defense-in-depth checks; the host classifier does not replace
  them.
- **`SendMessage` refuses bursts that exceed the recipient inbox instead of claiming delivery.** → 🟢
  **evidence win.** Cassy coordination uses its own durable queue/ack path, so the host's truthful
  delivery result is useful but does not require a Cassy change.

### 2.1.236 — hook/auto-mode safety · deleted-cwd and runner lifecycle

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21236).

- **Deleted working directories no longer break background sessions or local MCP logs; skills
  hot-reload after the directory is removed; and self-hosted runner post-session hooks complete
  before reassignment.** → 🟢 **lifecycle win.** Cassy independently resolves its project root and
  stamps factory PTYs with `CAS_CLONE_PATH`; no host fallback is assumed by the daemon or task store.
- **Auto mode uses severity-scored classification consistently and does not trust `Monitor` rules;
  SIGTERM in print/SDK mode no longer records synthetic tool denials.** → 🟢 **safety/evidence win.**
  Cassy's `cas hook PreToolUse` policy and verifier evidence are independent of Claude's classifier;
  cleaner host transcripts reduce ambiguity without changing the Cassy hook schema.
- **`ANTHROPIC_DEFAULT_MODEL`, `notify_when_idle`, and other model/session UI additions** → ✅ **no
  action.** Cassy chooses worker model/effort at PTY launch and uses coordination reminders/queues
  for durable notification semantics rather than native cross-session options.

### 2.1.235 — Agent availability · permission and message-delivery correctness

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21235).

- **The Agent tool now errors clearly when an omitted `subagent_type` is unavailable; permission
  previews match the actual grant; and oversized `SendMessage` bodies are refused before delivery.**
  → 🟢 **already covered / ✅ no action.** Cassy's verifier dispatch names `task-verifier` explicitly
  and checks its distinct caller (`cas-cli/src/code_review_dispatch.rs`); factory hooks and worker
  close gates do not rely on native Agent fallback or message-size behavior.
- **Prompt-cache, renderer, cloud-session, and VS Code fixes have no Cassy-specific touchpoint.** → ✅
  **no action.** No Cassy task is filed.

### 2.1.234 — NT-path/MCP redaction · permission and session correctness

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21234).

- **Pre-approval file access rejects Windows NT namespace paths; MCP diagnostics stop printing
  resolved secrets; strict marketplace validation handles SCP-style hosts; and permission previews
  honor inbound trust/capability boundaries.** → 🟢 **direct host safety win.** Cassy's factory
  isolation and PreToolUse guards remain defense in depth, with worktree scope enforced by
  `cas-cli/src/factory_isolation.rs`; the host hardening does not require a Cassy change.
- **Background-subagent permission answers and cross-session messages no longer disappear or leave a
  sender waiting indefinitely; `SendMessage`/`ListAgents` report incomplete session lists.** → 🟢
  **already covered.** Cassy task ownership, coordination, and verification use Cassy's own durable
  state and acknowledgments rather than Claude's native message transport.
- **`CLAUDE_CODE_PROJECT_DIR_NAME`, automatic usage-limit continuation, and transcript/UI improvements**
  → ✅ **no action.** Cassy uses its own clone/worktree identity and does not infer task state from
  Claude's transcript-directory naming.

### 2.1.233 — MCP v2/hooks/skills · native task-tool removal

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21233).

- **MCP v2 subscriptions recover when servers close long-lived streams; notification hooks fire in
  Desktop/VS Code; deleted directories no longer strand self-hosted sessions; and runner startup
  avoids rewriting the working tree.** → 🟢 **host reliability and isolation wins.** Cassy's local MCP
  server, hook registration, and worktree manager remain the authority for Cassy state; no protocol
  or factory change is indicated.
- **Skill aliases survive user/project shadowing, argument substitution no longer re-expands markers,
  and `claude plugin validate` checks bare `.claude/skills`.** → 👀 / 🟢 **watch / already covered.**
  Cassy syncs built-in skill and agent mirrors and retains explicit worker guidance; verify mirror
  precedence on upgrades, but the release exposes no required Cassy edit.

- **2026-09-23 resolution:** Owned by cas-ef93e: the live matrix checks skill-mirror precedence in a worktree.
- **Todo/task-tracking tools are disabled on newer models unless explicitly re-enabled.** → ✅ **no
  action.** Cassy task state is durable through `mcp__cas__task`; its worker guidance already forbids
  ephemeral `TodoWrite`, so the host change does not remove a Cassy dependency.

### 2.1.232 — fork/background defaults · cross-session/MCP/path hardening

Reviewed 2026-08-25. Source:
[Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21232).

- **Forked subagents inherit conversation/prompt cache, non-teammate interactive agents run in the
  background by default, and `/code-review` backgrounds at high effort.** → 🟢 **already covered.**
  Cassy factory workers are launched with explicit roles, model/effort, PTY, and worktree settings
  (`crates/cas-pty/src/pty.rs`); verifier/review ownership is enforced by Cassy's own dispatch and
  close gates, not native background defaults.
- **Cross-session names, inbound controls, and the shared `/tmp` messaging socket are hardened; MCP
  connection failures now time out clearly; and input redirections/sandbox paths receive stricter
  permission checks.** → 🟢 **host safety/lifecycle win.** Cassy's daemon/coordination socket,
  acknowledgment path, and factory PreToolUse isolation remain separate authorities, so the host
  fixes reduce adjacent false success and escape risk without changing Cassy's API.
- **Marketplace policy aliases, managed gateway validation, Remote Control recovery, and UI/voice
  fixes** → ✅ **no action.** No Cassy task or configuration change is supported by the official
  evidence.

### 2.1.231–2.1.221 — MCP, worktree, hook, and lifecycle reliability sweep

Reviewed 2026-08-13. Host on **2.1.231**. Source: [Anthropic's official
changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md),
covering 2.1.221–2.1.229 and 2.1.231; the official changelog has no 2.1.230
section.

- **2.1.231 repairs an MCP OAuth redirect-URI mismatch; 2.1.229 fixes strict OAuth redirects,
  remote-session startup with managed MCP, and adds server-supplied hooks for self-hosted runners.**
  → ✅ / 👀 **no direct Cassy change; retain MCP startup watch.** Cassy's local `cs` stdio server has no
  OAuth, but the new behavior remains relevant when a workspace also configures remote MCP servers.
  Cassy's SessionStart/PreToolUse contracts remain configuration-owned; do not treat runner-provided
  hooks as a substitute for them.

- **2026-09-23 resolution:** Won't-do: Cassy MCP is local stdio without OAuth; remote authentication belongs to the host.
- **2.1.229 fixes CPU-limited dynamic-workflow fan-out; 2.1.225–2.1.224 improve headless and
  cross-session message delivery; 2.1.221 makes background sessions commit/push and gives forked
  sessions their own worktree.** → 🟢 **lifecycle and isolation wins.** Cassy keeps task ownership,
  its explicit factory concurrency limit, and worktree records as the authority. The host changes
  reduce stalled or misplaced work without changing that contract.
- **2.1.228 hardens cloud-synced skills against shadowing local commands/MCP prompts and fixes
  deferred-tool duplication; 2.1.229 refreshes command-source plugins per session.** → 👀 **watch
  skill precedence.** On a Claude upgrade, verify the Cassy-synced skill/agent mirror still wins
  predictably in a worktree and that required worker instructions are not silently displaced.

- **2026-09-23 resolution:** Owned by cas-ef93e: the live matrix checks skill precedence against user/cloud skills.
- **2.1.224–2.1.221 close destructive-git/worktree, permission-check, background-hook, print-mode
  MCP-startup, and MCP-error-visibility gaps.** → 🟢 **direct safety and evidence wins.** Cassy's
  own clone-path, hook, and verifier boundaries remain defense in depth; no runtime change follows.
- **2.1.227 is UI/reliability-only and 2.1.226 is a generic rollup.** → ✅ / ⏭ **no action.**
  **Source gap:** 2.1.230 has no official section, so no behavior or verdict is inferred for it.

### 2.1.220 — generic bug-fix and reliability rollup

Reviewed 2026-07-30. Host on **2.1.220**. Source: [Anthropic's official
changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21220).

- Anthropic publishes only **"Bug fixes and reliability improvements"** for this version, with no
  affected component, command, hook, agent, or MCP surface named. → ⏭ **source-limited.** There is
  not enough official evidence to attribute a specific fix or regression to Cassy. The installed-version
  status is current; the Cassy verdict remains deliberately non-specific.

### 2.1.219 — Opus 5 default · bounded workflow delegation · MCP diagnostics

Reviewed 2026-07-30. Source: [Anthropic's official
changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21219).

- **Claude Opus 5 (`claude-opus-5`) is the default Opus model.** → 👀 **configuration watch, no code
  change.** Cassy's Claude worker fallback deliberately resolves to the stable `opus` alias
  (`cas-cli/src/mcp/tools/service/factory_ops.rs`), and the PTY launcher passes that resolved value
  through `--model` (`crates/cas-pty/src/pty.rs`). The alias therefore follows Anthropic's new Opus
  default by design; deployments that require a fixed model can continue to set an explicit worker
  model.
- **Dynamic workflows now default to a medium size guideline (fewer than 15 agents), while nested
  subagents may spawn to depth 3 by default.** → 🟢 **Cassy remains explicitly bounded.** The
  former `cas-code-review` Workflow selected a finite persona set and enforced
  `CODEX_MAX_CONCURRENCY = 4`; cas-7216 later removed that Workflow. Its reviewer agents did not
  depend on recursive delegation, so the broader host default required no Cassy change.
- **Headless init can report invalid `--mcp-config` entries, and `claude mcp list`/`/mcp` now expose
  connection status and error text.** → ✅ **diagnostics win.** Cassy factory startup requires a
  committed `.mcp.json` so isolated sessions receive Cassy tools (`cas-cli/src/cli/factory/mod.rs`), and
  `cas doctor` already validates its `mcpServers.cas` entry. The new host diagnostics make a skipped or
  failed server easier to distinguish from a missing Cassy tool; the `mcp_server_errors` init field is
  additive and requires no Cassy protocol change.

### 2.1.218 — background built-in review · tool/transcript evidence correctness

Reviewed 2026-07-30. Source: [Anthropic's official
changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21218).

- **The built-in `/code-review` now runs as a background subagent.** → ✅ **no action — separate
  authority path.** Cassy formerly used its own `cas-code-review` Workflow (removed by cas-7216)
  and keeps review ownership with the supervisor. Backgrounding Claude's bundled
  command neither invokes nor bypasses Cassy's close and review gates.
- **Tool-executor errors are no longer silently dropped, aborted responses no longer leave an
  unpaired `tool_use` block, and headless/SDK forks retain lineage after compaction.** → 🟢 **evidence
  integrity win.** Cassy records successful tool activity in its PostToolUse attribution path
  (`cas-cli/src/hooks/handlers/handlers_events/attribution.rs`) and task verification relies on
  coherent tool/transcript evidence (`docs/verifier-dispatch-trace.md`). These host fixes reduce false
  evidence gaps without changing Cassy's hook schema or verifier contract.

### 2.1.217 — bounded subagent fan-out · transcript/MCP memory safety · background isolation

Reviewed 2026-07-22 (diary-claude / cas-9642). Host on **2.1.217**.

- **Concurrent subagents are capped at 20 by default, nested spawning is off by default, and
  `--max-budget-usd` now halts background subagents.** → 🟢 **direct safety win.** Cassy verification
  uses bounded subagent dispatch (`.claude/agents/task-verifier.md`); the former `cas-code-review`
  Workflow was removed by cas-7216. Ordinary fan-out remains well below 20. The host also bounds accidental
  recursive or runaway delegation. No Cassy change; `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS` and
  `CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH` are escape hatches if an intentional workflow grows.
- **Transcript-write failures and inherited session-saving disablement now warn instead of silently
  losing history.** → 🟢 **debuggability win.** Cassy incident work relies on session JSONL/transcripts as
  proof, so silent loss made hook and worker failures materially harder to diagnose. No Cassy change.
- **Truncated MCP outputs no longer retain the full result, and background-session isolation now
  canonicalizes symlinked working directories.** → ✅ / 🟢 **no action — direct wins.** Factory turns
  use a large MCP surface for long sessions, while Cassy separately stamps isolated worker paths with
  `CAS_CLONE_PATH` (`crates/cas-pty/src/pty.rs`). These fixes reduce memory growth and close a host-side
  workspace escape; Cassy's own path/branch guards remain defense in depth.
- **Auto-compact now works for Opus 4.8 on Bedrock and `/compact` recovers after the limit.** → ✅ no
  action; long-running supervisors benefit without changing Cassy compaction guidance.

### 2.1.216 — worktree escape closure · resumed-agent identity · long-session responsiveness

Reviewed 2026-07-22.

- **Worktree-isolated subagents can no longer redirect git into the shared checkout via `git -C`,
  `--git-dir`, or Git environment variables; sessions also stop landing in another project's stale
  worktree.** → 🟢 **direct isolation win.** Cassy already creates and records factory worktrees through
  its own worktree manager and enforces `CAS_CLONE_PATH` at SessionStart
  (`cas-cli/src/hooks/handlers/handlers_session.rs`). The host now closes bypasses beneath those
  guards. No Cassy change.
- **Resumed background agents now restore their agent prompt and tool restrictions, and a
  high-priority message no longer cancels a background subagent during startup.** → 🟢 **lifecycle
  win.** The task-verifier's restricted prompt/tool contract is load-bearing
  (`.claude/agents/task-verifier.md`); resume/wake behavior now preserves it instead of silently
  reverting to the default agent.
- **Long-session message normalization no longer grows quadratically with turn count.** → ✅ no
  action — factory supervisors and workers are deliberately long-lived, so the stall/resume fix rides
  free.
- **Skills changed during a session now appear without restart; plugin skill prefixes are preserved.**
  → ✅ no action; aligns with Cassy skill sync/hot-reload behavior and removes host-side stale discovery.

### 2.1.215 — no autonomous `/verify` or `/code-review`

Reviewed 2026-07-22. **Single-item release.**

- **Claude no longer invokes `/verify` or `/code-review` on its own.** → ✅ **no action — authority
  boundary clarified.** Cassy's close gate explicitly dispatches the `task-verifier` agent and the
  supervisor owns review and close. The former `cas-code-review` Workflow was removed by cas-7216;
  neither lifecycle path depends on Claude choosing a similarly named built-in skill.

### 2.1.214 — hook blocking restored · tool heartbeat · permission hardening

Reviewed 2026-07-22.

- **Hooks exiting 2 now block even when their stdout JSON fails schema validation.** → 🟢 **direct
  hook-safety win.** Cassy uses exit-2 semantics on load-bearing SessionStart/SubagentStart and tool
  hooks (`cas-cli/src/hooks`); malformed diagnostic JSON can no longer accidentally turn a deny into
  continued execution. No Cassy change.
- **Long-running tool calls now emit periodic progress heartbeats.** → 🟢 **unattended-worker win.**
  A factory pane now visibly distinguishes a legitimately long tool operation from an apparently
  wedged worker. This complements Cassy process/session heartbeats rather than replacing them.
- **Permission checks were hardened for path globs, Bash redirects/long commands, PowerShell, remote
  prompts, and Docker daemon redirects.** → ✅ no action; host-side defense in depth. Factory workers
  normally use bypass permissions, while Cassy retains its own branch/path commit guards.
- **SessionStart reports source `"fork"` for forked sessions instead of `"resume"`.** → ✅ **already
  compatible.** Cassy's SessionStart dispatcher handles the shared event and does not require the old
  mislabeled source (`cas-cli/src/hooks/mod.rs`, `handlers_session.rs`).
- **Slow stream-json consumers now drain complete output at exit, and OTel logs gained correlation and
  tool-provenance fields.** → ✅ no action; improves headless evidence and observability without a Cassy
  protocol change.

### 2.1.213 — official changelog section absent

Reviewed 2026-07-22.

- Anthropic's official raw `CHANGELOG.md` jumps from **2.1.214** to **2.1.212**; there is no 2.1.213
  section or item to evaluate. → ⏭ **source gap.** Recorded explicitly to keep version coverage
  complete without inventing a release note or Cassy verdict.

### 2.1.212 — delegation budgets · long MCP backgrounding · hook/worktree correctness

Reviewed 2026-07-22.

- **Sessions now cap subagent spawns at 200 (reset by `/clear`), and WebSearch calls at 200.** → 🟢
  **runaway-loop safety win.** Cassy review/verification dispatch is intentionally bounded; normal runs
  stay far below these ceilings. `CLAUDE_CODE_MAX_SUBAGENTS_PER_SESSION` is available if a future large
  review fan-out proves constrained.
- **MCP calls longer than two minutes automatically move to the background.** → 👀 **watch — Cassy tool
  semantics.** Search, coordination, and close calls can be long-running on large stores. The session
  staying usable is beneficial, but if a caller assumes a foreground result, first inspect
  `CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS` when diagnosing an apparently detached Cassy call. No concrete
  defect observed, so no task filed.

- **2026-09-23 resolution:** Owned by cas-ef93e: the live matrix tests auto-background behavior or records a coverage gap.
- **A `continue:false` hook halt is no longer lost when a tool fails/completes mid-stream, and hook
  infrastructure errors are no longer reported as user rejection.** → 🟢 **direct hook-authority
  win.** Cassy PreToolUse guards rely on harness halts being final; this removes a race and preserves the
  distinction between policy and human decisions.
- **Worktree creation no longer follows a committed `.claude/worktrees` symlink outside the repo.** →
  ✅ no action / host hardening. Cassy factory uses `.cas/worktrees` via its own manager, while raw
  `Agent(isolation: "worktree")` is separately denied for factory supervisors.
- **Inter-agent `SendMessage` bodies are no longer duplicated in replayed history, agent JSON exposes
  `Needs input`, and SIGTERM kills print/SDK Bash process trees.** → ✅ no action — smaller context,
  clearer stall state, and cleaner unattended shutdown all ride free.

### 2.1.211 — subagent identity/model continuity · truthful completion · shared approvals

Reviewed 2026-07-22.

- **Explicit subagent model overrides now survive resume and follow-up messages.** → 🟢 **direct
  orchestration win.** Cassy's factory-worker model/effort pinning happens separately at PTY launch
  (`crates/cas-pty/src/pty.rs`); for native verifier/review subagents that do receive an explicit
  override, resume or follow-up no longer silently falls back to the parent model.
- **Background-agent result reporting now waits for real completion instead of fabricating results,
  and user-killed agents no longer auto-respawn with stale prompts.** → 🟢 **authority/lifecycle win.**
  This matches Cassy's rule that completion must be proven and launcher messages are task direction,
  not human approval. Factory workers remain tmux-managed, but native subagent verification benefits.
- **"Always allow" rules now save at repository root so approvals persist across worktrees.** → ✅ no
  action. Cassy factory normally bypasses host permission prompts and independently protects worker
  branch/path scope; interactive non-DSP sessions get more consistent worktree behavior.
- **`--forward-subagent-text` can include subagent text/thinking in stream-json.** → 👀 opportunity,
  not required. It could improve headless verifier diagnostics, but Cassy does not need to expose hidden
  reasoning and no concrete evidence gap warrants changing spawn flags.

- **2026-09-23 resolution:** Won't-do: verifier results have durable receipts; forwarding hidden subagent text is unnecessary.

### 2.1.210 — isolated git mutation · hook-timeout semantics · dead-worker cleanup

Reviewed 2026-07-22.

- **`isolation: "worktree"` subagents can no longer run git-mutating commands against the main
  checkout.** → 🟢 **direct isolation win.** Cassy blocks factory supervisors from raw worktree-isolated
  Agent spawns and routes workers through its own manager; the host now also closes the residual raw
  native-subagent cross-checkout mutation path. No Cassy change.
- **Hook callback timeouts are no longer described to the model as user rejection.** → 🟢 **unattended
  worker win.** Cassy relies on hooks for SessionStart context and tool guards; a timeout is infrastructure
  failure, not human denial. Correct classification prevents a worker from stopping to await approval
  that never occurred.
- **Dead background sessions no longer leave permanent git worktree locks; the periodic sweep releases
  locks after the owner exits.** → 🟢 **cleanup win.** Cassy's worktree manager remains authoritative for
  factory trees, while host cleanup reduces stale-lock interference around native subagents.
- **Plugin MCP servers survive mid-session re-sync, SDK-initialized MCP servers connect in the same
  turn, and Agent received indirect-prompt-injection hardening.** → ✅ no action — reliability and
  security improvements on surfaces Cassy uses without requiring a protocol or prompt change.

### 2.1.209 — dialogs unblocked in `claude agents` background sessions

Reviewed 2026-07-14 (w-claude-diary / cas-aeec9). Host on **2.1.209**.

- **"Fixed /model and other dialogs being blocked in `claude agents` background sessions (reverts an
  overly broad guard)."** → ⏭ **n/a for Cassy factory.** Factory workers are CC instances in **tmux
  panes**, not the `claude agents` background-daemon surface. No Cassy change.

### 2.1.208 — DSP catastrophic-rm prompt · hook/MCP long-session leaks · MCP tool-pool cache

Reviewed 2026-07-14.

- **"Catastrophic removals (e.g. `rm -rf ~`) in commands containing `$(…)`/backticks/`<(…)` now prompt
  in `--dangerously-skip-permissions` and auto mode, matching the plain form."** → 👀 **watch —
  factory permission surface.** Factory workers spawn with `--permission-mode bypassPermissions` /
  `--dangerously-skip-permissions` (`cas-pty` worker args). Plain catastrophic `rm` already prompted;
  substitution-wrapped forms now do too. Expected effect: a worker that builds `rm -rf $(…)` toward a
  home-path-ish target can stall on a permission dialog even under DSP — stall detection is the
  backstop. Not a break of the DSP path for normal work; recorded as the failure shape if a pane
  freezes on shell cleanup.
- **"Fixed several memory leaks in long sessions: MCP stdio server stderr accumulating up to 64 MB per
  server, … async hook output retained after backgrounding, …"** → ✅ **no action — direct win.** Cassy
  rides SessionStart/SubagentStart/Stop hooks + multi-server MCP for the whole factory lifetime;
  unbounded hook-output + MCP-stderr retention was exactly the long-session memory shape. Rides free.
- **"Reduced per-tool-call CPU overhead in print/SDK sessions with many MCP tools by caching tool-pool
  assembly (up to 7x faster tool rounds at high tool counts)."** → ✅ no action; Cassy sessions expose a
  large MCP tool surface (`cas__*`, plus host MCPs). Pure perf.
- **"Fixed the Agent tool launching with no tools when a subagent's `tools` list resolves to nothing —
  it now returns a clear error naming the unrecognized entries."** → ✅ no action; clearer failure for
  former `cas-code-review` Workflow's persona dispatch (removed by cas-7216) / named Agent spawns with bad tool allowlists.
- **"Fixed multi-second per-turn slowdowns in sessions with many permission deny/ask rules — rule
  matchers are now compiled once and cached."** → ✅ no action; host-side if anyone runs dense deny
  rules outside DSP.
- Screen reader / vim remaps / mouse / Remote Control / Bedrock SSO / large-table render → ⏭ n/a.

### 2.1.207 — agent-teams mailbox crash-loop · skill/worktree glob parse · plugin hook shell form

Reviewed 2026-07-14.

- **"Fixed a crash loop in agent teams where a malformed teammate mailbox message caused repeated
  errors every second until the mailbox file was manually deleted."** → 🟢 **direct factory win.** Cassy
  factory rides CC agent teams (memory `reference_cas_factory_uses_cc_agent_teams_cli_flags`); a
  corrupted mailbox previously required manual file surgery to unstick a pane. No Cassy change;
  shrinks a known zombie-team failure class (pairs with 2.1.198 teammate-"failed" reporting).
- **"Fixed malformed bracket patterns in rules globs, skill paths, `.ignore`, and `.worktreeinclude`
  breaking file reads, file suggestions, and worktree creation."** → ✅ **no action — de-flake.** Cassy
  ships skill paths and worktree isolation; bad bracket globs previously could break reads / worktree
  create rather than failing clearly. Rides free.
- **Plugin hooks/monitors/MCP headersHelper: `${user_config.*}` in shell-form commands is now rejected
  (shell-injection fix).** → ✅ **no action.** Cassy hooks are installed as shell-form `cas hook
  <Event>` without `${user_config.*}` interpolation (`cas init` SessionStart path). Plugin-authored
  hooks that did use that expansion must migrate to exec form / `$CLAUDE_PLUGIN_OPTION_*` — not a Cassy
  surface.
- Auto-mode default-on for Bedrock/Vertex/Foundry; `autoMode` no longer read from
  `.claude/settings.local.json` → ⏭ for factory (workers are DSP/bypassPermissions, not auto mode).
- Terminal freezes on long lists/tables, Remote Control, Bedrock SSO, Opus 4.8 cloud defaults → ⏭ /
  ✅ host-only.

### 2.1.206 — MCP request_timeout_ms · OAuth MCP refresh · EnterWorktree outside `.claude/worktrees/`

Reviewed 2026-07-14.

- **"Fixed MCP servers configured via `--mcp-config` or `.mcp.json` ignoring a per-server
  `request_timeout_ms`, which caused long-running MCP tool calls to time out at the 60s default in
  fresh sessions."** → ✅ **no action — reliability win.** CAS MCP tools (search, task list, heavy
  coordination) can exceed 60s on large stores; hosts that set a higher per-server timeout now get
  the configured value instead of a silent 60s clip. No Cassy code change.
- **"Fixed OAuth MCP servers requiring manual re-authentication after a single failed token refresh."**
  → ✅ no action; de-flakes host MCP OAuth (GitHub, etc.) mid-factory.
- **"`EnterWorktree` now asks for confirmation before entering a git worktree outside the project's
  `.claude/worktrees/` directory."** → 👀 **watch — path-shape note.** Cassy factory worktrees live under
  `.cas/worktrees/…`, not `.claude/worktrees/`. Cassy creates/isolates via its own worktree coordination
  path, not CC's `EnterWorktree` tool, so the confirm should not gate normal factory spawn. Residual
  risk: an agent that *calls* `EnterWorktree` into a Cassy worktree path may now get a human confirm
  prompt — same unattended-pane hang class as the 2.1.200 `AskUserQuestion` note. No Cassy change unless
  that shape shows up in the wild.

- **2026-09-23 resolution:** Won't-do: factory workers enter Cassy worktrees through coordination, not the host EnterWorktree tool.
- Background-agent auto-upgrade after CC update, `/code-review` opus quality, agents-view Ctrl+X →
  ⏭ / adjacent (built-in `/code-review`, not `cas-code-review`).

### 2.1.205 — fabricated-approval denial · json-schema validity · verify-skills rewrite thrash

Reviewed 2026-07-14.

- **"Background task notifications now explicitly state that no human input has occurred, preventing
  fabricated in-transcript approvals from being acted on."** → 🟢 **authority-model win.** Same family
  as 2.1.166 SendMessage hardening and 2.1.198 "launcher messages ≠ user approval." Cassy factory already
  treats agent-to-agent direction as non-approval; this closes a background-notification path that could
  look like a human yes. No Cassy change.
- **"Fixed `--json-schema` silently producing unstructured output when the schema was invalid, and
  schemas using the `format` keyword being rejected."** → ✅ no action / residual of 2.1.187
  structured-output hardening. This helped the former `cas-code-review` Workflow's
  `agent({schema})` path fail loudly; cas-7216 later removed that Workflow.
- **"Fixed project verify skills being rewritten on every session instead of only when a documented
  command changed."** → ✅ no action; skill hot-reload thrash reduction (pairs with 2.1.174
  re-announce-only-changed). Cassy skill sync already prefers stable skill bodies.
- **"Fixed background agents staying shown as 'failed' or 'completed' in the agent list after being
  resumed with `SendMessage`."** → ✅ no action for tmux factory; residual native agent-list correctness
  when anyone uses CC background agents + SendMessage.
- Auto-mode transcript-tamper block / `rm -rf` on unresolved vars → ⏭ (auto mode, not DSP factory).
- Reserved "Claude Browser" MCP name → ⏭ unless a host MCP collides on that exact name.

### 2.1.204 — SessionStart hook streaming in headless (idle-reap mid-hook)

Reviewed 2026-07-14. **Small release, high Cassy signal.**

- **"Fixed hook events not streaming during SessionStart hooks in headless sessions, which could cause
  remote workers to be idle-reaped mid-hook."** → 🟢 **direct win on the load-bearing Cassy surface.**
  SessionStart is how Cassy injects factory supervisor/worker guidance, task context, and session
  mapping (`cas hook SessionStart`). A headless/remote worker that looked idle while SessionStart was
  still running could be reaped before the hook finished — exactly the "worker died before it ever
  talked" shape. Interactive tmux factory panes were less exposed, but any headless/`claude -p`/remote
  Cassy path was. No Cassy change; rides free on the host bump. Pairs with 2.1.199 SessionStart stderr-on-
  exit-2 visibility for hook debuggability.

### 2.1.203 — many-worktree Bash · subagent worktree cwd · re-delegation reduction

Reviewed 2026-07-14.

- **"Fixed Bash failing with 'argument list too long' in repos with many git worktrees."** → 🟢
  **direct factory win.** Factory hosts accumulate `.cas/worktrees/*` (and related) by design; the
  same class of "many worktrees" pain as the 2.1.202 resume-picker fix. Shell ops that expanded
  worktree lists no longer blow `ARG_MAX`. No Cassy change.
- **"Fixed worktree-isolated subagents sometimes running shell commands in the parent checkout instead
  of their own worktree."** → 🟢 **isolation correctness win.** Cassy worktree-isolated workers and
  subagents depend on cwd staying inside the assigned tree; parent-checkout leakage is a silent
  cross-worker corruption risk. Rides free.
- **"Improved subagent behavior: agents are now less likely to re-delegate their entire task to another
  subagent."** → ✅ no action; quality win for task-verifier and the former `cas-code-review` persona
  dispatch (removed by cas-7216), reducing nested Agent thrash.
- **"Fixed `TaskStop` and `TaskOutput` failing to find background agents spawned by another agent —
  errors now list running agents by id and description."** → ✅ no action; clearer nested-agent
  control surface.
- **"Added the session's additional working directories to MCP `roots/list`, with
  `notifications/roots/list_changed` when the set changes."** → ✅ no action / minor MCP correctness
  for multi-root sessions; CAS MCP servers that honor roots see the fuller set.
- Manual-mode footer ⏸ badge, background-session daemon recovery, `claude agents` UI polish → ✅ /
  ⏭ (badge is cosmetic for Manual mode; factory is DSP).
- Login-expiry warning before background sessions drop → ✅ host hygiene, not Cassy-owned.

### 2.1.202 — Workflow parse fixes · re-invoked skill dedup · worktree-heavy resume perf

Reviewed 2026-07-07 (patient-condor-18 / supervisor). Sweep of 2.1.197–2.1.202. Local host is on
**2.1.201** at review time, so everything through .201 is already live behavior here, not hypothetical.

- **"Fixed re-invoking an already-loaded skill appending a duplicate copy of its instructions to
  context."** → ✅ **no action — direct win.** Long supervisor sessions re-invoke Cassy skills
  (`cas-supervisor`, `verify-before-claim`) repeatedly; each re-invoke was silently
  duplicating the skill body in context. This fix is pure context-bloat relief for exactly our usage
  pattern. Rides free on the bump.
- **"Fixed resuming a session by name, or opening the resume picker, taking minutes and using a large
  amount of memory in repositories with many git worktrees."** → ✅ **no action — direct win.** Factory
  hosts accumulate `cas-worktrees-*` dirs by design; this was our exact slow-resume shape. Nothing to
  change in Cassy.
- **"Fixed workflow scripts with unicode quote escapes in strings being corrupted before parsing;
  workflow parse errors now show the offending line."** + `workflow.run_id`/`workflow.name` OTel
  attributes. → ✅ no action; this improved the former `cas-code-review` Workflow's debuggability
  before cas-7216 removed it.
- **"Changed `/review <pr>` back to a fast single-pass review; use `/code-review <level> <pr#>` for
  multi-agent."** → ✅ no action — CC's *built-in* review surfaces, distinct from `cas-code-review`
  (same disambiguation as the 2.1.196 token-cut note). Logged so nobody mistakes it for a Cassy change.
- "Dynamic workflow size" `/config` setting (advisory agent-count guideline) → ✅ no action; the
  former `cas-code-review` Workflow was removed by cas-7216.

### 2.1.201 — Sonnet 5 drops mid-conversation system role for harness reminders

Reviewed 2026-07-07.

- **"Claude Sonnet 5 sessions no longer use the mid-conversation system role for harness reminders."**
  → ✅ **no action, precision note.** Cassy hooks inject guidance via `additionalContext` /
  system-reminder-shaped payloads; this changes what *role* the harness wraps them in on Sonnet 5
  sessions, not whether they're delivered. Local host has run .201 with Cassy hooks active and
  SessionStart context + supervisor reminders demonstrably still land (this very session). Nothing to
  verify further.

### 2.1.200 — AskUserQuestion no auto-continue · "default" → "Manual" · tmux 3.4+ flicker fix

Reviewed 2026-07-07.

- **"Changed `AskUserQuestion` dialogs to no longer auto-continue by default; opt into an idle timeout
  via `/config`."** → 👀 **watch — unattended-pane hang class.** Previously an unanswered
  `AskUserQuestion` eventually auto-continued; now it blocks until answered. Cassy already steers this
  surface: the cas-e603 PreToolUse reminder (`pre_tool.rs:197-210`) tells factory *supervisors*
  AskUserQuestion routes to the human only, and `--yolo`-equivalent workers shouldn't be prompting at
  all. But if a factory agent does call it in an unattended pane, the pane now hangs indefinitely
  where it previously self-resolved — stall detection is the backstop, and the `/config` idle-timeout
  opt-in is the lever if this ever bites. No code change; recorded as the failure shape to recognize.
- **"default" permission mode renamed "Manual" (`--permission-mode manual` accepted alongside
  `default`).** → ✅ no action. Factory workers spawn with `--dangerously-skip-permissions`
  (bypassPermissions); Cassy never passes `--permission-mode default`, and the old spelling stays
  accepted anyway.
- **"Fixed rendering flicker under tmux 3.4+ by enabling synchronized terminal output."** → ✅ no
  action — direct win. Factory workers are CC instances inside tmux panes; less flicker in exactly our
  render path. (Adjacent to, not overlapping, the Konsole AlternateScrolling scrollback issue —
  that one is terminal config, memory `project_konsole_alternate_scrolling_breaks_factory`.)
- Startup crash on non-array `disabledMcpServers`; background-session stall/daemon-lock/roster fixes
  → ✅ no action / ⏭ n/a (Cassy factory uses tmux workers, not CC background agents).

### 2.1.199 — hook stderr visibility · SendMessage respawn-name misroute · subagent error reporting

Reviewed 2026-07-07.

- **"Fixed `SessionStart`, `Setup`, and `SubagentStart` hooks silently hiding stderr when exiting with
  code 2 — the error is now shown in the transcript."** → 🟢 **already aligned — debuggability win.**
  SessionStart (context injection) and SubagentStart (`matcher: "task-verifier"` unjail) are both
  load-bearing Cassy hook surfaces. A Cassy hook bug that exits 2 was previously invisible; now the stderr
  lands in the transcript. Pairs with the standing memory `feedback_verify_hook_runtime_via_jsonl` —
  the JSONL grep is still the ground truth, but first-line triage just got easier.
- **"Fixed `SendMessage` silently misrouting when a re-spawned agent reuses a previous agent's name —
  the tool now detects the mismatch and asks the caller to retarget."** → 🟢 **mostly covered, residual
  path helped.** In factory mode Cassy *intercepts* native SendMessage in PreToolUse and reroutes onto
  the Cassy prompt queue (`auto_route_send_message`, returns deny), so worker-to-worker traffic never
  rode the broken native path. The residual native surface (supervisor ↔ team-lead, non-factory
  teams) does respawn agents under reused display names (memory
  `feedback_reassign_collision_near_limit_worker`), so the mismatch detection is a genuine safety net
  there. No Cassy change.
- **"Subagents cut off by a rate limit or server error now return partial work / report the error to
  the parent instead of claiming success."** → ✅ no action — this helped the former
  `cas-code-review` Workflow's persona dispatch before cas-7216 removed it (an API-errored persona
  previously looked like an empty-but-successful review).
  Same family as the 2.1.187 structured-output hardening.
- **Retry hardening: transient 429s auto-retry with backoff for subscribers;
  `CLAUDE_CODE_RETRY_WATCHDOG` raises retry ceilings.** → ✅ no action; strictly helpful for long
  factory runs. The env var is a lever if a factory host sits on a flaky network.

### 2.1.198 — subagents background by default · agent-teams failure reporting · launcher messages as direction

Reviewed 2026-07-07. **Most factory-relevant release in this sweep.**

- **"Subagents now run in the background by default, so Claude keeps working while they run" (was a
  gradual rollout).** → 👀 **watch — verify the close-time verification flow.** The task-verifier agent
  is spawned at task close; if that spawn is now backgrounded, a close flow could theoretically proceed
  while verification is still running. Mitigating evidence: local host has been on ≥2.1.198 through
  multiple shipped EPICs (2026-07-07 releases) with the verification jail + SubagentStart unjail
  visibly working, so no categorical breakage exists. The hook surface (SubagentStart firing) is
  unchanged by backgrounding. Recorded as the first thing to check if a task ever closes with a
  verification verdict that arrives "late".
- **"Agent teams: a teammate that dies on an API error now reports 'failed' to the lead, and messaging
  a stuck teammate wakes it to retry immediately."** → 🟢 **direct factory win.** Cassy factory rides CC
  agent teams (memory `reference_cas_factory_uses_cc_agent_teams_cli_flags`), and silent worker death
  is a documented pain class (memories `feedback_phantom_assignee_recovery`,
  `feedback_reassign_collision_near_limit_worker`). "Failed" now propagating to the lead + message-to-
  wake shrinks the zombie-worker window. No Cassy change; supervisor playbooks (check activity/task/git
  before respawning) still apply as defense in depth.
- **"Subagents now treat messages from the agent that launched them as normal task direction; an
  agent's message is still never treated as the user's approval."** → ✅ no action; matches how the Cassy
  supervisor already directs workers, and the approval carve-out is the same authority model as the
  2.1.166 SendMessage hardening.
- **Explore agent now inherits the main session's model (capped at opus) instead of haiku.** → ✅ no
  action; quality win for any supervisor using Explore for repo sweeps.
- Claude in Chrome GA, `/dataviz` skill, removed `/agents` wizard, background-agent draft-PR flow →
  ⏭ n/a (host surfaces Cassy doesn't ride).

### 2.1.197 — Claude Sonnet 5 GA: new CC default model, 1M context, promo pricing

Reviewed 2026-07-07.

- **Claude Sonnet 5 ships as the new Claude Code default model, with a native 1M-token context window
  and promotional pricing of $2/$10 per Mtok through 2026-08-31.** → 👀 **opportunity — model-selection
  calculus changed, no forced action.** Current Cassy posture: `STOCK_WORKER_MODEL = "gpt-5.5"`
  (`cas-cli/src/config/settings.rs:557`, the v2.27.0 Codex-default decision), and standing guidance
  "prefer high-effort Sonnet for long factory runs" (memory
  `feedback_codex_budget_prefer_sonnet_long_runs`) — written against the previous Sonnet. What
  changes:
  1. **Claude-path workers that don't pin a model already inherit Sonnet 5** — CC's default moved
     under us. That's a silent quality/context upgrade, not a break.
  2. **1M native context** materially reduces compaction pressure on long worker turns — relevant to
     the supervisor model-tier rubric (memory `project_supervisor_model_tier_rubric`), which should be
     re-scored with Sonnet 5 in the "standard/heavy" tiers.
  3. **Promo pricing ends 2026-08-31** — any cost comparison vs the gpt-5.5 default done before then
     bakes in a 5× discount that expires. Don't re-litigate `STOCK_WORKER_MODEL` on promo numbers
     alone.
  No task filed; the tier-rubric refresh is the natural vehicle when it next gets touched. Backlogged
  below.

Reviewed 2026-06-30 (eager-leopard-33 / supervisor). Sweep of 2.1.171–2.1.196.

- **Security: `claude mcp list`/`get` no longer spawn `.mcp.json` servers that a repo self-approved
  via a committed `.claude/settings.json`; untrusted workspaces show `⏸ Pending approval`.** → ✅ no
  action; strictly safer for anyone inspecting the CAS MCP registration. Cassy registers `mcp__cas__*`
  through user/project config on the *trusted* factory root, not via a committed self-approval, so the
  tightening doesn't touch worker startup. **Smoke on upgrade:** confirm workers in worktrees off the
  trusted root still get `mcp__cas__*` (worktrees inherit parent-repo trust → expected fine).
- **Streaming idle watchdog now ON by default for all providers — aborts + retries when a response
  stream produces no events for 5 min (`CLAUDE_ENABLE_STREAM_WATCHDOG=0` to disable).** → 👀 **watch.**
  A factory-worker turn that legitimately stalls >5 min inside a single long tool with no streamed
  output would now abort + retry. Low risk (Cassy turns stream tool calls regularly), but if a worker
  starts thrashing on a long build/test step, the disable env is the lever.

- **2026-09-23 resolution:** Won't-do: this is a host retry setting, and no Cassy-specific failure has been observed.
- **`/code-review` merged five cleanup finders into one (~−25% tokens).** → ✅ no action. That's CC's
  *built-in* `/code-review`; Cassy formerly shipped the `cas-code-review` Workflow
  (removed by cas-7216) —
  a separate surface, no shared code. Logged so the token-cut isn't mistaken for a Cassy change.

### 2.1.195 — hook matchers: hyphenated identifiers now exact-match

Reviewed 2026-06-30. **Highest-relevance item in this sweep for Cassy.**

- **"Fixed hook matchers with hyphenated identifiers (e.g. `code-reviewer`, `mcp__brave-search`)
  accidentally substring-matching — they now exact-match."** → 🟢 **already aligned — verify on
  upgrade.** Cassy registers a `SubagentStart` hook with **`matcher: "task-verifier"`**
  (`cas-cli/src/cli/hook/config_gen.rs:262`) to unjail the verification jail when the `task-verifier`
  agent spawns — a hyphenated identifier, exactly the affected class. Cassy's *intent* has always been
  exact-match (fire only for the `task-verifier` agent), so 2.1.195 makes the matcher behave as
  designed and removes any spurious substring hits. **No Cassy change needed**; on the bump, smoke-test
  that `cas hook SubagentStart` still fires when a task-verifier agent spawns (the close-time
  verification path depends on it).
- `CLAUDE_CODE_DISABLE_MOUSE_CLICKS` and the voice/plugin fixes are host-side → ⏭ n/a.

### 2.1.191 — comma-separated hook matchers never firing (fixed) · permanent stop-agent

Reviewed 2026-06-30.

- **"Fixed hooks with comma-separated matchers (e.g. `"Bash,PowerShell"`) silently never firing."** →
  ✅ **no action — Cassy was never on the broken path.** Cassy's broad tool hook uses a **regex
  alternation** (`matcher: "Read|Write|Edit|Glob|Grep|Bash|NotebookEdit"`, config_gen.rs), not a
  comma list, and its only other matcher is the single-token `task-verifier`. Grepped the generated
  config: no Cassy matcher uses commas, so none were silently dead. Recorded so the next person doesn't
  re-audit it.
- Permanent stop-agent + `/rewind`-before-`/clear` are host UX → ⏭ n/a.

### 2.1.187 / 2.1.186 — Agent(type) enforcement · schema structured-output reliability · subagent depth

Reviewed 2026-06-30. Two adjacent releases with the same Cassy angle.

- **`Agent(type)` deny rules and `Agent(x,y)` allowed-types restrictions are now enforced for named
  subagent spawns (2.1.186).** → ✅ no action. Cassy gates tools through its own PreToolUse hook + skill
  `disallowed-tools` frontmatter (cas-5be8), **not** host `Agent()` permission rules. Stricter host
  enforcement is orthogonal and strictly safer.
- **`--json-schema` / Workflow `agent({schema})` structured output hardened: the model can no longer
  re-call `StructuredOutput` indefinitely after a success, follow-up turns reliably return structured
  output (2.1.187), and schema-validation-failure loops now abort after 5 attempts (2.1.186).** → 👀
  **historical watch.** The former `cas-code-review` Workflow used schema-validated
  `agent({schema})`; cas-7216 later removed that dispatch path.

- **2026-09-23 resolution:** Won't-do: cas-7216 removed the cas-code-review Workflow and its schema dispatch.
- **`claude mcp login <name>` / `logout <name>` CLI (2.1.186).** → ✅ no action; convenience for
  authenticating an MCP server from the CLI (Cassy's `mcp__cas__*` is local stdio, no OAuth, so N/A in
  practice but harmless).
- Subagent depth-tracking fixes + automatic cleanup of leaked agent-worktree registrations (2.1.187).
  → ✅ no action; Cassy factory uses its own tmux workers + worktrees, not CC background-agent worktrees.

### 2.1.183 — tmux teammate pane launch + spawn keystroke-leak fix · destructive-git auto-block

Reviewed 2026-06-30. **Touches the factory spawn path.**

- **"Fixed tmux teammate panes failing to launch when the shell has slow rc-file initialization, and
  keystrokes typed during agent spawn leaking into the new tmux pane instead of the leader prompt."** →
  👀 **touchpoint: factory tmux workers.** Cassy factory spawns workers in tmux panes (cas-pty PTY +
  agent-teams CLI flags; memory `reference_cas_factory_uses_cc_agent_teams_cli_flags`). Slow rc-file
  init + spawn-time keystroke leak is precisely the flake class we've hit. This host fix should *help*
  Cassy spawn reliability; **verify on upgrade** that worker panes come up clean and supervisor
  keystrokes typed during a spawn don't leak into the new worker pane.

- **2026-09-23 resolution:** Won't-do: the keystroke leak is fixed in the host; Cassy has no host-pane behavior to patch.
- **Auto mode now blocks destructive git (`reset --hard`, `checkout -- .`, `clean -fd`, `stash drop`),
  amend of non-agent commits, and `terraform/pulumi/cdk destroy`.** → ✅ no action — same shape as the
  .160 sensitive-file note: factory workers run `--dangerously-skip-permissions` (bypassPermissions),
  which short-circuits auto-mode classification. Non-factory users get the safety net.
- **"Fixed background tasks started by a teammate being killed when the teammate finishes a turn."** →
  ✅ no action / 👀 noted. Relevant only if Cassy leaned on CC-native turn-scoped teammate background
  tasks — it doesn't; factory workers are long-lived tmux sessions.
- WebSearch-in-subagents fix; MCP auth-stub tools no longer exposed in headless/SDK → ✅ no action.

### 2.1.178 — Agent Teams: TeamCreate/TeamDelete removed → implicit team · nested skills · disallowedTools MCP specs

Reviewed 2026-06-30. **Strategically the most important entry in this sweep.**

- **"Agent teams: removed the `TeamCreate` and `TeamDelete` tools. With
  `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1`, every session now has one implicit team — spawn teammates
  directly with the Agent tool's `name` parameter. The `team_name` parameter is still accepted but
  ignored."** → 🟢 **already covered — confirms Cassy's posture.** Cassy factory already rides CC agent
  teams through **CLI flags + PTY env** (`--team-name` / `--agent-id` at spawn; memory
  `reference_cas_factory_uses_cc_agent_teams_cli_flags`), **never** via the `TeamCreate`/`TeamDelete`
  tools. Their removal is a no-op for Cassy. Caveat to watch: the now-ignored *`team_name` tool
  parameter* is a different surface from the Cassy CLI `--team-name` *flag* — the flag is unaffected, but
  if any Cassy worker prompt still instructs a model to call `TeamCreate`, that's now dead. (We use the
  implicit-team model already; no such instruction found at review time — `teams.rs` is the only
  matcher hit and it's the factory daemon's own team wiring, not a `TeamCreate` call.)
- **Nested `.claude/skills` now load with `<dir>:<name>` on name clash; closest-dir
  agent/workflow/output-style wins.** → ✅ no action, 👀 namespace note. Cassy syncs builtin skills into
  `.claude/skills` (+ `.codex/skills`); nested-load + clash-qualification is host behavior Cassy rides.
  No collision expected (Cassy skills live at the project `.claude/skills` root).
- **MCP server-level specs (`mcp__server`, `mcp__server__*`, `mcp__*`) in subagent `disallowedTools`
  no longer silently ignored.** → 🟢 already covered; Cassy's disallowed-tools gating (cas-5be8) relies
  on these specs being honored, so the fix makes host enforcement match Cassy's intent.
- **Compaction now honors `--fallback-model`; Linux sandbox no longer fails when `.claude/skills` or
  `.claude/hooks` is a symlink.** → ✅ no action; the symlink fix is mildly relevant — Cassy's user-level
  skill fallback can symlink `.claude/skills` (memory `project_user_level_skill_fallback`).

### 2.1.174 — skill hot-reload only re-announces changed skills · Workflow agent() attribution

Reviewed 2026-06-30.

- **"Fixed skill hot-reload re-sending the entire skill listing when a single skill changed; only
  changed skills are now re-announced."** → 🟢 **already covered / direct win.** Cassy hot-syncs builtin
  `SKILL.md` into worker worktrees without a daemon restart (memory
  `project_skill_hot_sync_no_daemon_restart`); with this fix, editing one Cassy skill no longer re-floods
  the model with the full listing. Strictly better for that workflow.
- Workflow `agent()` subagents now carry per-agent attribution headers. → ✅ no action; improves
  the former `cas-code-review` Workflow's dispatch readability before cas-7216 removed it.
  (2.1.175's `enforceAvailableModels` and 2.1.176's
  hook `if`-condition path matching are host-config niceties → ✅ no action.)

### 2.1.170 — Claude Fable 5 (Mythos-class model) GA · VS Code transcript-save fix

Reviewed 2026-06-10 (calm-crane-32 / supervisor).

**Verification note:** the "Claude Fable 5 / Mythos-class" headline tripped every skepticism wire
(naming doesn't match Opus/Sonnet/Haiku; hype phrasing; post-dates the Jan-2026 assistant cutoff),
so it was verified before recording. Multiple independent reputable sources — Anthropic news, CNBC,
NBC, TechCrunch, MacRumors, AWS/Amazon — corroborate a real launch on **2026-06-09**. (A WebFetch
summary labeled the page "fictional," but that is an April-2024-cutoff artifact of the summarizer
model, not a refutation — discounted.) **Conclusion: real model, genuinely launched.**

- **Claude Fable 5 — new top-tier model, GA 2026-06-09.** Public, safety-gated member of the
  "Mythos" class; positioned ABOVE Opus 4.8 (its safeguards fall back to Opus 4.8 on ~5% of sessions
  and block cyber/bio/chem topics). Pricing ~$10/Mtok in, ~$50/Mtok out. Heavy SWE claims
  (codebase-wide migrations in a day). → 👀 **opportunity, not yet actionable.** Relevant to Cassy
  worker/supervisor model selection (`STOCK_WORKER_MODEL` in `cas-cli/src/config/settings.rs`;
  `--model` passthrough for both claude + codex paths). Blockers before wiring anything:
  1. **Need the exact API model ID** — the announcement doesn't publish it; can't set a config
     default without the literal id string.
  2. **Cost** — ~5–10× current default; at most a supervisor / hard-task option, never a stock
     worker default.
  3. **Safeguard fallback** — Cassy is sometimes used for *authorized* security testing; Fable 5
     silently downgrades cyber/bio/chem prompts to Opus 4.8, so a security-focused worker may not
     actually run on Fable 5. Must be called out in any model-selection guidance.
  4. **Subscription window** — included in Pro/Max/Team/Enterprise only until **2026-06-22**, then
     usage-credits. Affects cost planning if adopted.
- **"Fixed sessions not saving transcripts (and not appearing in `--resume`) when launched from the
  VS Code integrated terminal or any shell that inherited Claude Code environment variables."** →
  👀 **watch — potential factory impact, highest-priority item in this release for us.** Cassy spawns
  workers via PTY with INHERITED + augmented Claude Code env (`CAS_*`,
  `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, etc. — `crates/cas-pty/src/pty.rs::PtyConfig::claude`).
  If "inherited Claude Code env vars" was the trigger, factory worker sessions on ≤2.1.169 may have
  silently failed to save transcripts — which would undercut session-log mining + blame attribution
  (the per-session JSONL we rely on; see `reference_claude_session_log_paths`,
  `feedback_cross_project_log_mining`). **Checked 2026-06-10:** local CC is **2.1.168** (pre-fix),
  yet **161 worker session JSONLs exist** across `*cas-worktrees-*` dirs incl. recent runs — so
  factory workers ARE saving transcripts. The trigger is therefore narrower than generic CC-env
  inheritance (likely VS Code-terminal-specific, or a path var Cassy doesn't set). **Downgraded to low
  risk** — no evidence of categorical transcript loss; just pick up the fix on the normal 2.1.170
  bump. No standalone verify task needed.

### 2.1.169 — `--safe-mode` · `disableBundledSkills` · `/cd` · `agents --json` state/id

Reviewed 2026-06-09 (calm-crane-32 / supervisor). No item requires a Cassy change; three are
worth knowing about.

- **`--safe-mode` flag + `CLAUDE_CODE_SAFE_MODE`** — boots Claude Code with ALL customizations
  disabled (CLAUDE.md, plugins, skills, hooks, MCP servers) for troubleshooting. → ✅ no action,
  **👀 useful Cassy debugging lever.** When a Cassy hook/skill/MCP misbehaves, `--safe-mode`
  cleanly isolates "is it Cassy or the harness" in one flag — no manual settings surgery. Worth
  folding into a Cassy troubleshooting/onboarding doc as the first triage step. Note: it disables
  the whole Cassy surface, so factory mode won't run under it — it's a diagnosis tool, not a run mode.

- **2026-09-23 resolution:** Won't-do: safe mode disables the MCP, hooks, and skills required by factory workers; use it only for ad hoc diagnosis.
- **`disableBundledSkills` setting + `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS`** — hides Claude Code's
  *bundled* skills/workflows/built-in slash commands from the model. → ✅ no action, **👀 namespace
  hygiene option.** Cassy ships its own skill set; a user drowning in bundled + Cassy skills could set
  this to reduce menu clutter and slash-command collisions. Does NOT affect Cassy skills (those are
  project/user skills, not bundled). Optional ops choice, not a code change.

- **2026-09-23 resolution:** Won't-do: disabling bundled skills is an optional user preference, not a Cassy requirement.
- **`claude agents --json` gains `--all`, `id`, `state`; now includes blocked + just-dispatched
  sessions.** → ✅ no action. Re-confirms the standing finding (memory `project_claude_agents_json_session_scoped`,
  `project_cc_2_1_145_150_compat_results`): `agents --json` tracks *background sessions*, not the
  factory's tmux workers, so the new `state`/`id` fields still don't give Cassy factory monitoring
  anything. Logged here so the next person doesn't re-test it expecting tmux visibility.
- **`/cd` (move cwd without breaking prompt cache); managed-MCP policy enforcement fixes (reconnect,
  IDE configs, `--mcp-config`, cold start); background agents now honor project `env` (e.g.
  `ANTHROPIC_MODEL`); untrusted-settings OTEL client-cert path now needs trust; `/workflows` opens
  mid-turn; native `TaskCreate` auto-repairs malformed input.** → ✅ no action. All host-side; Cassy
  factory uses tmux workers (not background agents) and its own `mcp__cas__task`, so the
  background-agent + native-TaskCreate items don't touch Cassy. Stricter MCP enforcement is strictly
  safer for the CAS MCP server registration.

### 2.1.166 — SendMessage authority hardening · `fallbackModel` · deny-rule globs

Reviewed 2026-06-08 (calm-crane-32 / supervisor).

- **Cross-session `SendMessage` no longer carries user authority** — receivers refuse
  relayed permission requests; auto mode blocks them. → **✅ no action.** Two
  independent reasons Cassy is off this vector:
  1. In factory mode Cassy *intercepts* native `SendMessage` in PreToolUse and reroutes
     it onto the Cassy prompt queue, returning `deny` so the native relay never executes
     (`auto_route_send_message`, `cas-cli/src/hooks/handlers/handlers_events/pre_tool.rs:169`,
     impl `:1044`). The native relay subsystem is effectively dead code in factory mode.
  2. Cassy grants worker permissions **hook-locally** via its own PreToolUse handler keyed
     on `CAS_AGENT_ROLE` (`FACTORY_AUTO_APPROVE_TOOLS` → `"allow"`, pre_tool.rs:113-119,
     :874, :1027) — never via a relayed cross-session message. That hook-local model is
     exactly what the hardening leaves intact. Informational coordination messages are
     unaffected (the change only restricts permission-request relays).
- **`fallbackModel` setting (up to 3 fallbacks); `--fallback-model` now interactive too.**
  → ✅ no action. Cassy doesn't pin the harness model selection; workers inherit it. Could
  *optionally* document a recommended fallback chain for factory hosts, but not required.
- **Deny rules support glob in tool-name position (`"*"` denies all).** → ✅ no action.
  Cassy enforces tool gating through its own PreToolUse hook + `disallowed-tools` skill
  frontmatter (cas-5be8), not through user deny rules. Glob deny rules are a host-config
  nicety orthogonal to Cassy's enforcement.

### 2.1.163 — Stop/SubagentStop `additionalContext` · managed version pinning · `/plugin list`

Reviewed 2026-06-08.

- **Stop and SubagentStop hooks can return `hookSpecificOutput.additionalContext`** to
  feed Claude and keep the turn going without being flagged a hook error. → **👀
  opportunity.** This is a cleaner channel than what `session-learn`'s Stop-hook auto-trigger
  uses today. Worth a spike: route session-learn / supervisor guidance through
  `additionalContext` instead of the current Stop-hook output path. Not urgent — current
  path works — but flagged so we evaluate before the next hook-surface EPIC. No task filed
  yet.

- **2026-09-23 resolution:** Won't-do: the existing Stop-hook guidance path works; no failure justifies a new output contract.
- **`requiredMinimumVersion` / `requiredMaximumVersion` managed settings.** → ✅ no action.
  Could be useful to pin factory hosts to a known-good CC range, but that's an ops choice,
  not a code change. Note for onboarding docs if we ever standardize a CC floor.

- **2026-09-23 resolution:** Owned by cas-25eb: set the Claude factory version floor from the validated receipt.
- **`/plugin list`, skill `\$` escape, `CLAUDE_CODE_SESSION_ID` to stdio MCP on resume.**
  → ✅ no action.

### 2.1.162 — Ctrl+V image paste fix · permission-rule correctness · MCP timeout fix

Reviewed 2026-06-08.

- **Fixed `claude agents` Ctrl+V image paste doing nothing in the dispatch/reply boxes.**
  → **🟢 already covered (different surface).** That fix is in Claude Code's *own* `claude
  agents` UI, which Cassy does not use — Cassy has its own factory TUI
  (`cas-cli/src/ui/factory/client.rs`). Cassy already handles image input there via bracketed
  paste: `Event::Paste(text)` → `contains_dropped_image_path()` → emits a `drop_image;…`
  control command (client.rs:202-214), with `file://` URI decode + tests (:464-472).
  **Precision:** Cassy handles dropped image *file paths* (drag-drop / pasted path text,
  incl. `file://`), NOT binary-clipboard Ctrl+V of an actual image with no path — which is
  what 2.1.162 specifically addressed. In practice terminals deliver drag-dropped images as
  paths through bracketed paste, so Cassy covers the realistic case. True binary-clipboard
  paste in the factory TUI would be net-new and is not currently justified.
- **WebFetch rules now apply to preapproved domains; Windows backslash/case path matching;
  Read deny rules hide files from Glob/Grep; sub-1000ms MCP `timeout` no longer floored to a
  1s watchdog; LSP `workspaceSymbol` returns results.** → ✅ no action (host-side correctness;
  Cassy unaffected).

### 2.1.161 — MCP secret redaction · parallel-tool isolation · telemetry labels

Reviewed 2026-06-08.

- **`claude mcp` list/get/add no longer print secrets** (`${VAR}` not expanded; credential
  headers + URL secrets redacted). → ✅ no action; strictly safer for anyone inspecting the
  CAS MCP server registration.
- **A failed Bash in a parallel batch no longer cancels siblings** — each tool returns its
  own result. → ✅ no action; mildly beneficial for factory workers issuing parallel calls.
- **`isolation:"worktree"` Workflow agents in background sessions can now edit their own
  worktree.** → ✅ no action, but relevant to the #6 Workflow-migration direction (see cc160
  note) — removes a friction point if Cassy skills author worktree-isolated Workflow agents.

### 2.1.160 — sensitive-file write prompts · "workflow" → "ultracode" rename

Reviewed 2026-06-08. (Note: the deep 2.1.152–160 hook-surface work is its own EPIC — see
[cc160 note](2026-06-02-cc160-hook-surface.md), shipped v2.18.0. Items below are the
remaining .160 changelog lines with a Cassy angle.)

- **`acceptEdits` now prompts before writing exec-granting config; shell-startup-file write
  prompts.** → ✅ no action — already characterized in EPIC cas-2f29 task **cas-f97d**:
  factory workers spawn with `--dangerously-skip-permissions` (`bypassPermissions`), which
  short-circuits the .160 sensitive-file check. Non-factory acceptEdits users will see the
  intended Claude Code prompt; that's harness hardening, not a Cassy bug.
- **Dynamic-workflow trigger keyword renamed `workflow` → `ultracode`.** → ✅ no action, but
  **terminology watch:** this renames the *trigger keyword* that fires a dynamic workflow,
  NOT the `Workflow` tool itself (still `Workflow`). Cassy skill/docs references to the
  `Workflow` tool are unaffected. If any Cassy prose tells users to "say workflow to trigger…",
  that guidance is now stale — none found at review time.
- **Removed `CLAUDE_CODE_OPUS_4_6_FAST_MODE_OVERRIDE` (now a no-op).** → ✅ no action; Cassy
  doesn't set it.

---

## Backlog of opportunities (not required, tracked)

- **Model-tier rubric refresh for Sonnet 5** (from 2.1.197) — re-score standard/heavy tiers
  against Sonnet 5's 1M context; ignore promo pricing (ends 2026-08-31) in any
  `STOCK_WORKER_MODEL` comparison. See 2.1.197 entry.
- **session-learn / guidance via Stop-hook `additionalContext`** (from 2.1.163) — evaluate
  before next hook-surface EPIC. See 2.1.163 entry.

- **2026-09-23 resolution:** Won't-do: the existing Stop-hook guidance path works.
- **Factory CC version floor** via `requiredMinimumVersion` (from 2.1.163) — ops/onboarding
  decision, not code.

- **2026-09-23 resolution:** Owned by cas-25eb: set the minimum version from the validated receipt.
