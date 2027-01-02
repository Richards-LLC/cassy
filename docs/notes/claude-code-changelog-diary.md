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
6. After the diary update merges, publish the mandatory shared **#cassy-internal**
   harness thread: one parent plus exactly three replies ordered **Grok, Claude,
   Codex**. Follow [the release Slack rubric](../RELEASE_SLACK_RUBRIC.md), including
   its version-range, verdict/action, source-gap, and no-internal-narration rules.

### Verdict legend

| Verdict | Meaning |
| --------- | --------- |
| ✅ no action | Reviewed; Cassy unaffected or already insulated |
| 🟢 already covered | Cassy already does the equivalent on its own surface |
| 👀 opportunity | Not required, but a cleaner path Cassy could adopt — tracked, not urgent |
| 🔧 change needed | Cassy is wrong or will break; not fixed yet (the entry cites the code) |
| 🔧 fix shipped | Required a Cassy change; landed (link commit/version) |
| 🏗 EPIC | Large enough to warrant a factory EPIC (link epic note) |
| ⏭ n/a | Internal / no user-facing surface |

## Version status

- **Cassy validated against:** Claude Code **2.1.337**, receipt
  `crates/cas-pty/conformance/claude-code-2.1.337-2026-12-07.json`.
- **Locally installed (soundwave):** **2.1.355** (`2.1.355 (Claude Code)`, checked 2026-12-22); npm
  `@anthropic-ai/claude-code` also reports **2.1.355** as latest.
- **Latest reviewed:** **2.1.355**. Sections for **2.1.333–2.1.355** were triaged on 2026-12-22
  (task cas-4bc68db3). The official changelog has no section for **2.1.338, 2.1.342, 2.1.343 and
  2.1.344**, and npm published none of them; they are recorded as source gaps, not invented.
- **Receipt: renew it.** The installed version is 18 patches past the 2.1.337 receipt, and those releases
  changed the auto-compact window, folder trust under `IS_DEMO` and the hook payload. `cas factory doctor`
  accepts any version at or above the receipt (`cas-cli/src/cli/factory/doctor.rs:1097`), so nothing warns.
  The receipt has no row for when Claude compacts; add one. This sweep is source review plus the live
  checks named below, not a conformance run.

## Index

| CC version | Headline | Cassy verdict | Pointer |
| ------------ | ---------- | ------------- | --------- |
| 2027-01-01 check | Messages to a busy supervisor on 2.1.358 (not a release) | 🔧 [#3060](https://github.com/Richards-LLC/cassy/issues/3060) | this doc |
| 2.1.355 (installed) | Bug-fix rollup | ⏭ n/a | this doc |
| 2.1.354 | Opus 5.6 and Sonnet 5.6 defaults · effort starts at medium · `claude -p` exit fixes | 🟢 / ✅ | this doc |
| 2.1.353 | MCP skills GA · `x-api-key` change behind a proxy · HTTP MCP reconnect fixes | 🟢 / ✅ | this doc |
| 2.1.352 | Commands moved to the background look empty to `PostToolUse` · transcript growth fix | 🔧 needed / 🟢 | this doc |
| 2.1.351 | Bug-fix rollup | ⏭ n/a | this doc |
| 2.1.350 | Bug-fix rollup | ⏭ n/a | this doc |
| 2.1.349 | Long `sleep` runs, then moves to the background · 64 subagents at once · file-watch fix | 🔧 needed / 🟢 | this doc |
| 2.1.348 | `UserPromptSubmit` attachments · process-ID reuse fix · config restore switch | 🟢 / ✅ | this doc |
| 2.1.347 | `~/.claude` instructions stop loading under `CLAUDE_CONFIG_DIR` · `rm` guard on `PATH` | 👀 / 🟢 | this doc |
| 2.1.346 | Long timeouts honored in `claude -p` · `mcp get` hides secrets · "Prompt is too long" fix | 🟢 / ✅ | this doc |
| 2.1.345 | Hooks receive `model` and window size · failed background hooks are visible | 👀 / 🟢 | this doc |
| 2.1.344 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.343 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.342 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.341 | `IS_DEMO` asks for folder trust · `claude -p` stops on another account's session | 🟢 / ✅ | this doc |
| 2.1.340 | Resume and transcript-save fixes · 64 KB frontmatter limit | 🟢 / ✅ | this doc |
| 2.1.339 | Prompt before continuing on another account · Stop hook reply fix · precompiled binaries | 👀 / 🟢 | this doc |
| 2.1.338 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.337 | `built_in` MCP detail for hooks · unchecked auto-mode actions fail `claude -p` | ✅ / 🟢 | this doc |
| 2.1.336 | Status line percentage counts against the auto-compact window | 🔧 needed / ✅ | this doc |
| 2.1.335 | `Interrupt` hook event · transcript result kept on SIGTERM | ✅ / 🟢 | this doc |
| 2.1.334 | **Auto-compact near 400K on 1M models** | 🔧 needed / ✅ | this doc |
| 2.1.333 | Agent-team inbox fixes · `asyncRewake` loop cap · tool-list flag parsing | 🟢 / ✅ | this doc |
| 2.1.332 | MCP-served skills (beta) · `PreSkillShellCommand` hook · hook/MCP flood hardening · usage-limit text fixes | 🟢 / ✅ | this doc |
| 2.1.331 | `PermissionDenied` retry wording · Stop/SubagentStop transcript timing · MCP hang fixes | 🟢 / ✅ | this doc |
| 2.1.330 | Enterprise Admin Console sign-in · subagent MCP lifetime · `--continue` timestamp fix | 🟢 / ✅ | this doc |
| 2.1.329 | Hook-failure semantics (`onFailure`) · `--help` pipe truncation fix · Code Mode starts with flags off | 👀 cas-d506 / 🟢 / ✅ | this doc |
| 2.1.328 | `onFailure: "block"` for MCP-tool hooks · MCP schema fixes with flags off · credits-exhausted wording | 👀 cas-d506 / 🟢 / ✅ | this doc |
| 2.1.327 | Hook failures visible · resume integrity · permission-boundary tightening | 🟢 / ✅ | this doc |
| 2.1.326 | Code Mode starts with agent teams · wider bypass-mode asks · sandbox home-folder defaults | 🟢 / ✅ | this doc |
| 2.1.325 | Sandboxed-Bash default flip · linked-worktree git protection · teammate cwd · subagent model fixes | 🟢 / ✅ | this doc |
| 2.1.324 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.323 | Code Mode · teammate-lead check · Bash permission hardening · compaction hook agent ids · new env switches | 🟢 / ✅ | this doc |
| 2.1.322 | Fast mode on Vertex | ⏭ n/a | this doc |
| 2.1.321 | Fable 5.2 default · hook `ask`/`defer` fixes · project-skill reload | 🟢 / ✅ | this doc |
| 2.1.320 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.319 | `/clear` keeps background work · PostToolUse after interrupt · shared-login 401 fix · denyInsteadOfPrompting | 🟢 / ✅ | this doc |
| 2.1.318 | Login expiry in `auth status` · compaction/config-save safety · subagent model-switch stop | 🟢 / ✅ | this doc |
| 2.1.317 | Agent-team inbox correctness · teammate effort · `claude -p` session isolation | 🟢 / ✅ | this doc |
| 2.1.316 | `CLAUDE_CODE_SUBAGENT_EFFORT` · managed-settings trust | ✅ no action | this doc |
| 2.1.315 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.314 | Monitor under Bash hooks · PreCompact cap · shared-login renewals · capped-effort recovery | 🟢 / ✅ | this doc |
| 2.1.313 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.312 | Usage-limit wording ("5-hour limit") · prompt/agent hook cap · model-switch coverage | 👀 cas-7323 / ✅ | this doc |
| 2.1.311 | SubagentStop once · late MCP servers for subagents · fresh instruction files after compaction | 🟢 / ✅ | this doc |
| 2.1.310 | Monitor without telemetry · MCP elicitation timeout error | 🟢 / ✅ | this doc |
| 2.1.309 | Protected `--mcp-config` file · teammate deny-rule inheritance | 🟢 / ✅ | this doc |
| 2.1.308 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.307 | Safety-event OTEL · HTTP MCP retry rules · subagent transcript fields | ✅ no action | this doc |
| 2.1.306 | "Prompt is too long" false error with many MCP tools | 🟢 | this doc |
| 2.1.305 | Compaction notice for teammates · worktree cleanup · retry watchdog | 🟢 / ✅ | this doc |
| 2.1.304 | Resume usage warning · agent-teams shutdown · hook deny-reason fix | 🟢 / ✅ | this doc |
| 2.1.303 | Generic bug-fix and reliability rollup | ⏭ source-limited | this doc |
| 2.1.302 | `claude -p` defaults · fork subagents · MCP 2026-07-28 result fix | 🟢 / ✅ | this doc |
| 2.1.301 | Auth-refresh sign-out fix · unattended usage-limit wait cap | 🟢 / ✅ | this doc |
| 2.1.300 | **Transcripts now record API request system prompt/tools** · hook `updatedInput` validation · SessionEnd fix | 👀 cas-6582 / 🟢 / ✅ | this doc |
| 2.1.299 | Hooks before skill expansion · MCP rule scoping · idle compaction · 100 % usage clamp | 🟢 / ✅ | this doc |
| 2.1.298 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.297 | No section in Anthropic's official changelog | ⏭ source gap | this doc |
| 2.1.296 | Managed hook fixes · hook debug timing · MCP description cap · subagent frontmatter | 🟢 / ✅ | this doc |
| 2.1.295 | **Hook `onFailure: "block"`** · retry watchdog · MCP reconnect backoff | 👀 cas-d506 / 🟢 / ✅ | this doc |
| 2.1.294 | Instruction-style prompt/agent hooks | ✅ no action | this doc |
| 2.1.293 | SendMessage guidance with removed tools · `--chrome` · nested rule loading | 🟢 / ✅ | this doc |
| 2.1.292 | **Hook-output `<system-reminder>` escaping** · stdio MCP protocol negotiation · Agent `effort` | 🟢 / ✅ | this doc |
| 2.1.291 | Cloud permission-prompt regression fix | ⏭ n/a | this doc |
| 2.1.290 | Permission/hook hardening · background-session recovery · headless fixes | 🟢 / ✅ | this doc |
| 2.1.289 | Plugin/mod and managed-MCP policy fixes | ⏭ n/a | this doc |
| 2.1.288 | **Hook fail-closed on unmatched input** · idle-prompt notifications · path-scoped rules on write | 🟢 / ✅ | this doc |
| 2.1.287 | Hook rewake loop · **MCP `alwaysLoad` deferral semantics** · CLAUDE.md double-attach | 👀 cas-2c0f / 🟢 / ✅ | this doc |
| 2.1.286 | Resume integrity · `--bare` redefinition · subagent hand-back fixes | 🟢 / ✅ | this doc |
| 2026-10-17 | Claude↔Codex parity audit against installed 2.1.302 | 🟢 / 👀 | this doc |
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

### 2027-01-01 — messages to a busy supervisor, checked on installed 2.1.358 (not a release entry)

Full results, limits and sources: [the harness communication spike](../spikes/2027-01-01-harness-communication.md). Labels: **[M]** measured, **[D]** documented or read in source, **[I]** inferred. Releases after 2.1.355 are not
triaged here.

- **A message waits for the running tool, then joins the same turn.** 161.0 s behind a 3-minute foreground
  command, 1.4 s with the command in the background. **[M]** → 🔧 long questions should go to a background agent.
- **Send-now (Ctrl+X Ctrl+S) moves the running command to the background:** 2.9 s, and the job kept running. Sent
  while Claude is writing, it cuts the reply short. **[M]** → 🔧 send it only while a tool runs.
- **The transcript stamps a queued message with the time it was queued,** not when the model read it (0.4 s against
  159.5 s). **[M]** → 👀 "seen" times read from it are too early.
- **Finished background commands and subagents wake an idle agent.** **[M]** → ✅
- **`/btw` replies never reach the transcript.** **[M]** → 👀 Commander cannot mirror them **[I]**.
- **No ACP mode found in the program.** **[M]** The adapter delivers at the next tool boundary **[D]**. → ✅ stay on the terminal.

### 2026-12-22 — installed 2.1.355 live check (not a release entry)

Measured on soundwave while reviewing 2.1.333–2.1.355. Actions are ranked by what a user would notice.

1. **Broken today: Claude compacts before Cassy's checkpoint or clear can run.** All 60 automatic
   compactions found in Cassy project transcripts from 2.1.339 to 2.1.355 fired at 361K–377K input tokens; one on
   2.1.330 fired at 966K. Cassy records the raw window from the status line
   (`cas-cli/src/cli/statusline.rs:224-226`; all 201 stored windows say 1,000,000) and takes a percentage
   of it (`crates/cas-workflow/src/worker_lifecycle.rs:426`,
   `crates/cas-workflow/src/supervisor_auto_clear.rs:165`): 800K by default, 600K with this project's
   settings. Neither is reachable. Fix: launch with a known window (`--autocompact <tokens>` is in the
   installed `--help`; the launch args are built at `crates/cas-pty/src/pty.rs:1382-1475`) and measure
   against that number.
2. **Broken today: every successful Claude commit is read as a failed one.** The hook needs
   `tool_response.exitCode` and treats a missing one as 1
   (`crates/cas-hooks/src/handlers/handlers_events/attribution.rs:198-204`; same test at `codemap.rs:62` and
   `handlers_middle/post_tool.rs:1362`). A payload captured on 2.1.355 from a real `git commit` has no
   `exitCode`. So the task's commit anchor, file-to-commit links and stale-doc marks are never recorded from a
   Claude commit: this project's store has 14,767 file changes, none linked to a commit, and all 4,739
   commit links came from the history indexer. The gap predates this range (the captured fixture at
   `crates/cas-core/src/hooks/types.rs:1472` lacks it too). The same payload now carries
   `gitOperation.commit.sha`, a better source than parsing stdout.
3. **Broken today: a worker's context size often reads as unknown.** Cassy looks for the last usage record in
   the final 8 KB of the transcript
   (`crates/cas-mcp-server/src/tools/service/factory_ops/context_tracking.rs:290`). Claude now writes other
   large records after it (`call-started`, `api-request-blob`, hook attachments): in 13 of the 40 newest
   worker transcripts the last usage record sat further back. Those checks return nothing, so action 1
   needs this too. Fix: read a larger tail, as the neighbouring readers do (256 KB, `transcripts.rs:690`).
4. **Broken today, small: a command Claude moves to the background by itself is not counted as running.**
   Cassy only tracks calls launched with `run_in_background: true`, and matches "Command running in background
   with ID:" (`crates/cas-mcp-server/src/tools/service/worker_liveness.rs:104,119`). An automatic move says
   "was moved to the background (ID: …)". 9 of 227 background commands in those 40 transcripts were moves, so
   that worker can look idle while its command runs.
5. **Missing something useful: switching accounts adds a question.** See 2.1.339.

### 2.1.355 — bug-fix rollup

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21355).

The whole entry is "Bug fixes and reliability improvements". → ⏭ **n/a.** Nothing specific to check.

### 2.1.354 — Opus 5.6 and Sonnet 5.6 defaults · `claude -p` exit fixes

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21354).

- **Opus 5.6 and Sonnet 5.6 become the defaults, and saved 5.5 picks move to them.** → 🟢 **already covered.** Cassy's stock recipes already name `claude-opus-5-6` and `claude-sonnet-5-6` (`cas-cli/src/builtins/skills/cas-supervisor/references/model-selection.md:9,18`), and launches pass the full ID (`crates/cas-pty/src/pty.rs:1406-1409`).
- **Effort starts at medium on the 5.6 models; levels saved for 5.5 do not carry over.** → ✅ **no action.** Cassy passes `--effort` whenever its routing resolved one (`pty.rs:1416-1420`). A plain `cas claude` session does start at medium: this host's saved per-model levels cover only Fable 5.1 and Opus 5.5.
- **`mcp_tool` hooks retry and may run twice; `SubagentStop` can no longer block structured output.** → ✅ **no action.** Every Cassy hook is a `command` hook (`cas-cli/src/cli/hook/config_gen.rs`).
- **`claude -p` fixes: exit 1 after a late usage-limit update, no reply on SIGTERM, staying open after background work, `--json-schema` success on a filtered reply (2.1.353 regression).** → 🟢 **host reliability win** for the one-shot runs in `crates/cas-claude/src/lib.rs` and the automatic verifier.
- **Sign-in fixes: a leftover `.oauth_refresh.lock` no longer causes 401 on every prompt; idle sessions no longer log out on a brief laptop wake.** → 🟢 **host reliability win.** Cassy never touches that lock.
- **Worktree fixes: deleting one background session no longer removes another's uncommitted work; a resumed subagent no longer edits the main checkout.** → ✅ **no action.** Cassy creates and removes worker worktrees itself.
- **`/usage` Stats counted a response two to three times.** → 🟢 **already covered.** Cassy keys Claude usage by message ID (`crates/cas-workflow/src/supervisor_message_wakes.rs:694`).

### 2.1.353 — MCP skills GA · proxy key header · MCP reconnect fixes

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21353).

- **With `ANTHROPIC_AUTH_TOKEN` and a custom `ANTHROPIC_BASE_URL`, `x-api-key` is no longer sent unless an API key sets it.** → ✅ **no action.** Cassy's gateway launches set exactly that pair (`crates/cas-pty/src/pty.rs:2936`, `crates/cas-mux/src/gateway.rs:307`), and the gateway accepts the bearer token: this review ran on 2.1.355 through it.
- **HTTP MCP fixes: calls no longer fail when only the notification stream drops, servers that forget a session reconnect, a call no longer runs twice after another request's credentials are rejected.** → 🟢 **host reliability win** for proxied HTTP servers; the `cas` server itself is stdio.
- **Skills from MCP servers are generally available.** → ✅ **no action.** Cassy delivers skills as files and through its own `skill` tool.
- **`disableAllHooks` in user settings now beats a project's `.claude/settings.json`.** → ✅ **no action.** Cassy never writes that key; a user who sets it means it.
- **`find` with both `-prune` and `-delete` is refused.** → ✅ **no action.** Protective, and the refusal names the reason.
- **Idle compaction no longer repeats after every pause while freeing almost nothing.** → 🟢 **host reliability win** for idle supervisors with many tools.

### 2.1.352 — commands moved to the background · transcript growth

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21352).

- **With telemetry off, a command over a minute old moves to the background when a subagent has a message, and `PostToolUse` sees an empty success for it.** → 🔧 **change needed (actions 2 and 4).** Workers run with telemetry off (`crates/cas-pty/src/pty.rs:2525`), so they are in this group. A commit moved this way has no output to read; when fixing the commit hook, treat `backgroundTaskId` as unfinished, not as success.
- **Very long transcripts no longer grow by gigabytes from a tool-call list saved at every compaction.** → 🟢 **host reliability win.** Workers compact more often now (action 1), so this matters more.
- **Headless sessions no longer lose the earlier conversation on resume; a message sent after `/clear` while Claude works is no longer lost.** → 🟢 **host reliability win** for Cassy's supervisor auto-clear.
- **`claude -p` results no longer hold only the last part of the answer.** → 🟢 **host reliability win** for one-shot runs.
- **Subscription sessions will send some requests under `/v1/messages/`.** → ✅ **no action.** Cassy sets only the base URL and filters no paths.

### 2.1.351 — bug-fix rollup

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21351).

The whole entry is "Bug fixes and reliability improvements". → ⏭ **n/a.** Nothing specific to check.

### 2.1.350 — bug-fix rollup

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21350).

The whole entry is "Bug fixes and reliability improvements". → ⏭ **n/a.** Nothing specific to check.

### 2.1.349 — long sleeps run · more subagents at once

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21349).

- **A long `sleep` now runs instead of being blocked, moves to the background at its timeout, and gives `PostToolUse` little or no output.** → 🔧 **change needed (action 4).** More worker waits now end in an automatic move, which `worker_liveness.rs:104,119` does not recognize.
- **Up to 64 subagents can run at once, up from 20 (32 on hosts with 4 GB or less).** → ✅ **no action — watch.** Cassy sets no limit; `CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS` is the switch if one worker ever loads the host.
- **Linux: Claude no longer uses up the system's file watches ("No space left on device").** → 🟢 **host reliability win** on a host with many worktrees.
- **After a crash, a resumed session is told a command may already have run.** → 🟢 **host reliability win.**
- **`git status`, `diff` and `log` ask first where only an inner folder is trusted.** → ✅ **no action.** Workers bypass prompts (`pty.rs:1400-1403`) and Cassy trusts each worktree's own top folder.

### 2.1.348 — hook attachments · process safety

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21348).

- **`UserPromptSubmit` hooks receive `attachments` with a file path per image.** → ✅ **no action.** An extra field; Cassy's prompt hook uses the text.
- **Stopping a hook, status line or command could end an unrelated process that reused its ID; `pkill -f` no longer ends its own shell.** → 🟢 **host reliability win** on a busy factory host.
- **A slow commit or push is no longer moved to the background when a subagent reports back.** → 🟢 **host reliability win.** Narrowed again by 2.1.352 for sessions with telemetry off.
- **The usage-limit message no longer repeats each time a notice wakes Claude.** → ✅ **no action.** Cassy matches the record's `rate_limit` error as well as its wording (`crates/cas-mcp-server/src/tools/service/factory_ops/transcripts.rs:737-738`). No limit record on 2.1.354 or later was available to test.
- **`CLAUDE_CODE_RESTORE_CONFIG_FROM_BACKUP` lets `claude -p` restore a damaged `~/.claude.json`.** → ✅ **no action.** Cassy writes that file through a lock, a temp file and a rename (`crates/cas-pty/src/claude_trust.rs:12-22`).

### 2.1.347 — `CLAUDE_CONFIG_DIR` instructions · `rm` guard

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21347).

- **Breaking: with `CLAUDE_CONFIG_DIR` set, instructions in `~/.claude` stop loading.** → 👀 **opportunity.** Named accounts already get `CLAUDE.md`, but the shared list has no `rules` (`cas-cli/src/cli/claude.rs:367-376`), so someone who keeps `~/.claude/rules` loses them under a named account. This host has no such folder and every account here links `CLAUDE.md`.
- **A guard refuses `rm` on the home folder, the disk or a system folder, even inside a script.** → 🟢 **already covered, and compatible.** Claude puts a folder holding only an `rm` wrapper first on `PATH` (seen live, ahead of `~/.cas/bin`), so it hides no Cassy command. Cassy's own delete guard still runs first.
- **`SessionStart` hooks no longer re-add the same `CLAUDE_ENV_FILE` lines at each resume and compaction; after `/compact` Claude is no longer told to carry on with its last task and ask nothing.** → 🟢 **host reliability win.**
- **`$N` in skills is one digit, and prices such as `$20` survive.** → ✅ **no action.** No built-in Cassy skill uses positional arguments.

### 2.1.346 — timeouts · MCP output

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21346).

- **Commands with a `timeout` over 10 minutes are no longer stopped early in `claude -p`.** → 🟢 **host reliability win.**
- **`claude mcp get` hides secrets; background MCP results over 50,000 characters go to a file.** → ✅ **no action.** Cassy never reads `claude mcp get`, and its own replies are far smaller.
- **Conversations no longer fail with "Prompt is too long" after a large `CLAUDE.md` change; summaries are no longer cut off.** → 🟢 **host reliability win.**
- **Auto mode checks edits to scripts that hooks run; a failed skill prompt exits 1 in `claude -p`.** → ✅ **no action.** Cassy hooks call the `cas` binary, not a script, and its one-shot runs invoke no skill.

### 2.1.345 — window size in hooks · visible hook failures

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21345).

- **Tool, permission and Stop hooks receive `model` and `context_window.context_window_size`.** → 👀 **opportunity, with a limit.** It would replace the status line as Cassy's source of the window, but a live 2.1.355 payload says 1,000,000, the raw size, so it does not fix action 1.
- **Background hooks no longer fail silently.** → 🟢 **diagnostic win.** Cassy's `PostToolUse`, `SubagentStop` and `SessionEnd` hooks are asynchronous in user settings.
- **Claude no longer ends an unrelated program when it stops a local MCP server; long local MCP calls survive a sleep.** → 🟢 **host reliability win** for the stdio `cas` server.
- **Worktree sessions no longer refuse ordinary loops and `source`; parallel subagents no longer wait on a slow `git status`.** → 🟢 **host reliability win.**
- **Auto mode ignores approvals from skill hooks and no longer auto-approves sandboxed Bash.** → ✅ **no action.** Workers run in bypass mode.

### 2.1.344 — official changelog source gap

No section in the official changelog and no npm release under this number, checked 2026-12-22. ⏭ Nothing to review.

### 2.1.343 — official changelog source gap

No section in the official changelog and no npm release under this number, checked 2026-12-22. ⏭ Nothing to review.

### 2.1.342 — official changelog source gap

No section in the official changelog and no npm release under this number, checked 2026-12-22. ⏭ Nothing to review.

### 2.1.341 — folder trust in demo mode · account check in `claude -p`

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21341).

- **`IS_DEMO` sessions now ask for folder trust unless `hasTrustDialogAccepted` is set.** → 🟢 **already covered.** Factory launches set `IS_DEMO` (`crates/cas-pty/src/pty.rs:1321`), and Cassy records that exact field first or refuses to launch (`crates/cas-mux/src/backend/claude.rs:91-113`). This worker started on 2.1.355 with no dialog. The comments at `pty.rs:1313` and `claude_trust.rs:5` still say demo mode skips the dialog.
- **`claude -p` stops before continuing another account's session (`--allow-account-switch` opts out).** → ✅ **no action.** Cassy's one-shot runs never resume.
- **Key hints in dialogs are lower case.** → 🟢 **already covered.** Cassy lowercases a screen row before matching it (`crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/delivery_probes.rs:122-124`).
- **Compaction writes the summary directly and no longer fails with many large images.** → 🟢 **host reliability win.**
- **Claude no longer undoes another program's edit to `settings.json`.** → 🟢 **host reliability win.** Cassy writes that file too.

### 2.1.340 — resume and transcript fixes

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21340).

- **Messages are no longer missing after Claude is killed mid-reply; `claude -p` warns when it cannot save its transcript; Claude no longer hangs when git does not respond.** → 🟢 **host reliability win.** Cassy reads those transcripts and recycles workers by ending the process.
- **Project skills, commands and agents with over 64 KB of frontmatter no longer load.** → ✅ **no action.** Cassy's hold a short name and description.
- **Auto mode may block MCP browser actions; accept-edits mode asks before `mv`.** → ✅ **no action.** Workers use neither mode.

### 2.1.339 — account prompt · Stop hook fix · new binaries

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21339).

- **The terminal asks before a conversation continues on a different account; `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG=1` turns that off.** → 👀 **opportunity (action 5).** Cassy tells a user at a limit to run `cas claude --bare <profile> --continue` (`cas-cli/src/cli/claude.rs:192`), and accounts share one `projects` folder, so that path meets the question. The user already chose the account; Cassy could set the variable in `configure_profile_command` (`claude.rs:214`). Factory workers start new sessions and never see it. From the changelog; not run live.
- **Stop hooks no longer receive an earlier turn's reply in `last_assistant_message`.** → 🟢 **host reliability win** for Cassy's Stop hook.
- **Binaries are compiled ahead of time and need a stack limit of at least 540 KB; they may not start with `vm.overcommit_memory=2`.** → ✅ **no action.** This host has 8 MB and 0, and Cassy lowers only the process-count limit (`crates/cas-pty/src/pty.rs:2594`).
- **Numeric variables accept units (`64k`).** → ✅ **no action.** Cassy passes plain numbers.

### 2.1.338 — official changelog source gap

No section in the official changelog and no npm release under this number, checked 2026-12-22. ⏭ Nothing to review.

### 2.1.337 — auto-mode exit code · old tool names

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21337).

- **Launches no longer stop on an old tool name or bare `*` in `--allowedTools`/`--tools` (2.1.333 regression).** → ✅ **no action.** Cassy's factory launches pass `--disallowedTools` (`crates/cas-pty/src/pty.rs:1470`); this worker started on 2.1.355 with the full list.
- **Each terminal title costs a model request when nonessential traffic is off, unless `CLAUDE_CODE_DISABLE_TERMINAL_TITLE` is set.** → 🟢 **already covered** (`pty.rs:1310`).
- **`claude -p` exits 1 when auto mode could not check an action.** → ✅ **no action.** Cassy's one-shot runs do not use auto mode.
- **Most notices start with a ∷ mark.** → ✅ **no action.** Cassy finds the prompt by `❯` and its ruled lines (`crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events/delivery_wakes.rs:1724-1729`).

### 2.1.336 — status line percentage

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21336).

- **`used_percentage` now counts against the auto-compact window; `context_window_size` stays the full window.** → 🔧 **change needed (action 1).** Cassy reads only the full size (`cas-cli/src/cli/statusline.rs:295-296`). The percentage is the one status line field that reflects the smaller window.
- **A line now says when automatic compaction gives up; the usage-limit message no longer repeats per finished agent.** → ✅ **no action.** Display only.
- **Resumed conversations no longer miss their last messages after a kill with telemetry off.** → 🟢 **host reliability win.** Workers run that way.

### 2.1.335 — `Interrupt` hook event

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21335).

- **A new `Interrupt` hook event says whether a person, another session or the system stopped the turn.** → ✅ **no action.** Cassy registers no hook it would replace.
- **A running command's result is kept in the transcript when `claude -p` gets SIGTERM; `~/.claude.json` is no longer reset after a disk error.** → 🟢 **host reliability win.** The second file holds the trust Cassy records.
- **Starting several worktree agents at once no longer fails on `commondir`.** → ✅ **no action.** Cassy creates its own worktrees.

### 2.1.334 — auto-compact near 400K

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21334).

- **Auto-compact's automatic setting moves to about 400K on most 1M models. It was rolling out, and already on with telemetry off.** → 🔧 **change needed (action 1).** Workers run with telemetry off, so they got it at once; sessions in the main checkout show it too, from 2.1.339. Cassy's thresholds assume the full window (`crates/cas-workflow/src/worker_lifecycle.rs:426`, `supervisor_auto_clear.rs:165`).
- **`/config` gains an auto-compact window row.** → ✅ **no action.** Cassy can use the flag instead.
- **Settings replaced just as Claude starts watching them are noticed; false "Prompt is too long" errors after an output limit are fixed.** → 🟢 **host reliability win.**

### 2.1.333 — agent-team inboxes · hook wake cap

Reviewed 2026-12-22. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21333).

- **Agent-team inboxes no longer lose messages during a write, and a teammate no longer repeats turns over an unreadable inbox.** → 🟢 **host reliability win.** Cassy writes the same inbox files (`crates/cas-factory-runtime/src/factory/daemon/runtime/teams.rs:5`).
- **An `asyncRewake` hook that keeps exiting 2 stops after 8 wakes.** → ✅ **no action.** Cassy registers none.
- **`--allowedTools` and `--tools` reject some lists split over several values.** → ✅ **no action.** Cassy passes its one tool list as a single value (`crates/cas-pty/src/pty.rs:1470-1476`).
- **The first prompt continues after 30 seconds when `git status` stalls; a build creating many files no longer drives memory and CPU up on Linux.** → 🟢 **host reliability win** on a loaded build host.
- **Compaction no longer re-attaches uploaded files and saved tool results.** → ✅ **no action.** Claude reads them again when needed; Cassy's handoffs name paths.

### 2.1.332 — MCP-served skills (beta) · `PreSkillShellCommand` hook · hook/MCP flood hardening · usage-limit text fixes

Reviewed 2026-12-07 (installed version at the time). Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21332).

- **A hook that prints output without end no longer freezes or balloons memory; a blocked/failed hook's log over about 50,000 characters is shortened; a permission rule or hook condition with several wildcards no longer freezes on a long command; a local MCP server flooding stdout no longer freezes the terminal or ignores Ctrl+C; large-tool-list MCP servers use less startup memory.** → 🟢 **host reliability win.** Every Cassy hook is a `cas hook <Event>` command (`cas-cli/src/cli/hook/config_gen.rs`) and the `cas` MCP server is a local stdio server (`.mcp.json`, `config_gen.rs:675-714`), so both sit in the repaired paths. Source review; not run live.
- **A new `PreSkillShellCommand` hook event can refuse a skill's inline shell commands; on 2.1.331 and older a settings file naming it opens a dialog at start.** → ✅ **no action.** Cassy registers no such event (`config_gen.rs` lists the exact set it writes). Reason to remember: if Cassy ever registers it, gate the write on the installed version, because older Claude opens a dialog.
- **Skills from MCP servers (beta) appear as `server:skill` in the `/` menu.** → ✅ **no action.** Beta, and Cassy already delivers skills as synced files plus its own `skill` MCP tool (`cas-cli/src/sync/skills.rs:106`); revisit when it leaves beta.
- **Replies starting "You've used" / "You've hit your" no longer render as a red usage-limit error; a usage limit is no longer reported as reached after it has reset (Remote Control/IDE/SDK).** → 🟢 **already covered.** Cassy's Claude limit detector counts only assistant records with `isApiErrorMessage:true` (text match or `error:"rate_limit"`) and treats a limit line followed by a successful turn as historical (`cas-cli/src/mcp/tools/service/factory_ops.rs:12625-12650`), so a quoted phrase never trips it.
- **`claude auth login` now exits 1 when a claude.ai login could not be saved; `--model default` falls back to an older model when unavailable; CLAUDE.md/rules no longer re-sent after a move into a `.claude/worktrees` worktree.** → ✅ **no action.** Cassy only probes `claude auth status --json` (`cas-cli/src/capability.rs:405-410`), never drives `auth login`; it always passes an explicit `--model` (`crates/cas-pty/src/pty.rs:1430-1433`); factory worktrees live under `.cas/worktrees` and are the launch cwd, not `EnterWorktree` targets.

### 2.1.331 — `PermissionDenied` retry wording · Stop/SubagentStop transcript timing · MCP hang fixes

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21331).

- **A `PermissionDenied` hook's `retry: true` now tells Claude to repeat the refused call only if the user asked for that call.** → ✅ **no action.** Cassy's `PermissionDenied` handler is pure verifier-handoff cleanup and returns no retry hint (`cas-cli/src/hooks/mod.rs:186-188`, registration at `config_gen.rs:486-499`).
- **Stop hooks that read the transcript no longer miss the last reply in Claude Desktop, and SubagentStop hooks now wait for it too.** → 🟢 **already covered / Desktop-only.** Cassy's Stop path does read the transcript (`cas-cli/src/hooks/turn_context.rs:348,428`, `handlers/handlers_session.rs:2191`), but factory panes are terminal sessions, which the fix does not change.
- **MCP tool calls no longer hang up to 30 minutes on malformed replies from a local or WebSocket server; a permission rule on a subagent's model no longer blocks follow-up messages.** → 🟢 **host reliability win** for the stdio `cas serve` server; no Cassy change, no subagent model rules in Cassy's settings.
- **Windows registry managed settings, VS Code, plugin-marketplace auto-update default (dated on/after 2026-11-30), OTEL `gen_ai.*` span attributes.** → ✅ **no action.** Cassy writes no managed settings, marketplaces or OTEL config, and runs no IDE sessions.

### 2.1.330 — Enterprise Admin Console sign-in · subagent MCP lifetime · `--continue` timestamp fix

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21330).

- **`claude auth login` can sign in to an organization managed in Anthropic's Enterprise Admin Console and apply its settings, provider or gateway.** → ✅ **no action.** Cassy's account model is claude.ai subscription profiles selected by `CLAUDE_CONFIG_DIR` (`config_gen.rs:79-98`, `crates/cas-pty/src/pty.rs:2715-2731` strips API-key/OAuth overrides when a profile is selected); nothing in Cassy assumes the Console-org flow. Revisit only if one of Daniel's accounts becomes Console-managed.
- **`--continue`/`--resume` no longer open an empty session when the last saved message has a missing or invalid timestamp; environment variables written by a SessionStart hook survive `claude -p --continue`.** → 🟢 **direct win** for `cas claude`, which launches `claude --continue` (`cas-cli/src/cli/claude.rs:712,768,923`). The env-var fix is moot: Cassy's SessionStart hook writes no `CLAUDE_ENV_FILE` (no match in the Rust sources).
- **An MCP server a subagent declares is no longer shut down when one subagent finishes; a Workflow agent's shells and MCP servers are no longer left running; Edit no longer refuses some valid hook commands in settings files; link reference definitions survive in CLAUDE.md files that contain an HTML comment.** → ✅ **no action.** The task-verifier agent declares no MCP servers (no `mcpServers` in `cas-cli/src/builtins/agents/`), Cassy writes hooks itself rather than through Edit, and this repo's `AGENTS.md` (imported by `CLAUDE.md` with `@AGENTS.md`) uses inline links only.

### 2.1.329 — hook-failure semantics · `--help` pipe truncation fix · Code Mode now starts with telemetry flags off

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21329).

- **A `PreToolUse` hook that errors no longer refuses a Code Mode script's tool call, "as outside Code Mode"; set `"onFailure": "block"` on any command, HTTP or MCP-tool hook that must refuse. Code Mode (experimental opt-in since 2.1.323) now also starts when telemetry, nonessential traffic or feature flags are off.** → 👀 **opportunity — Cassy's Claude `PreToolUse` guard fails open; action filed: cas-d506.** The host default is: a hook that cannot start, prints invalid JSON or exits with anything but 0/2 lets the action proceed; only `onFailure:"block"` (added 2.1.295) closes that. Cassy sets it nowhere on Claude (`config_gen.rs:410-422`, `ui/factory/daemon/runtime/teams.rs:1060-1070`) while its Codex route is explicitly fail-closed (`cas-cli/src/cli/hook/native_pre_tool.rs:12`, `cas-cli/src/cli/hook.rs:338-343`). Worker panes also set `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (`crates/cas-pty/src/pty.rs:2368-2377`), so an operator who opts in to Code Mode now gets it in factory panes; Cassy has no Code Mode handling (no references in `cas-cli/src` or `crates`).
- **`claude --help` output is no longer cut short when piped.** → 🟢 **host reliability win.** Cassy's flag probe runs `claude --help` through a pipe and caches the parsed set (`crates/cas-pty/src/pty.rs:2162-2187`); on 2.1.328 or older a truncated-but-successful read would silently drop `--name`/`--chrome`/`--effort` from the spawn (unverified that truncation ever hit those flags). Fixed on the installed 2.1.332.
- **Trust dialog now says where a folder's hooks are declared; hook-load failures in managed settings are surfaced; teammate panes may start through `/bin/sh`; a status line script that prints forever no longer freezes the prompt.** → ✅ **no action.** Cassy records workspace trust before spawn and sets `IS_DEMO` (`pty.rs:1340-1348`), sets `PATH` and every identity variable directly in the child env (`pty.rs:1385`, `2249-2274`) rather than relying on shell start-up files, and `cas statusline` prints one line (`cas-cli/src/cli/statusline.rs:3`).
- **Stop/SubagentStop hooks list a Monitor's script as `monitor`, not `shell`, in `background_tasks`.** → ✅ **no action.** No production Cassy code reads `background_tasks`; only the fixtures do (`crates/cas-core/src/hooks/types.rs:1383`, `cas-cli/src/hooks/handlers/handlers_tests/stop_hook_active.rs:30`).

### 2.1.328 — `onFailure: "block"` for MCP-tool hooks · MCP schema fixes with flags off · credits-exhausted wording

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21328).

- **`"onFailure": "block"` now also works on `mcp_tool` hooks (as on command and HTTP hooks): a hook whose call fails blocks the action.** → 👀 **opportunity.** Same gap as 2.1.329: Cassy writes no `onFailure` anywhere. See cas-d506.
- **MCP tools whose input schema starts with `anyOf`/`oneOf`/`allOf` no longer go missing, and a tool with an invalid schema no longer fails requests, on third-party providers or with telemetry or feature flags off.** → 🟢 **already covered.** Factory workers run with `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (`pty.rs:2373`), which is the exposed class, but no `cas` tool schema begins with a combinator; they appear only on properties (`cas-cli/src/mcp/tools/service/tool_schema.rs:280,295`).
- **The error shown when usage credits run out mid-response no longer names a rate limit; `claude -p` text mode reports held/dropped cross-session messages on stderr; `CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME` lets a host refuse deferred-tool resume.** → ✅ **no action** (with one watch). Cassy's one-shot `claude --print` runs use a single turn (`cas-cli/src/extraction/mod.rs:54,101`) and defer nothing. The reworded credits-exhausted record may not match Cassy's Claude limit detector (`factory_ops.rs:12640-12642`, `premerge_verification/automatic.rs:842`); I did not capture a post-2.1.328 sample, so this is unverified and not filed.
- **Managed `PostToolUse` hooks no longer fire for calls refused before they ran; subagent progress summaries use far fewer tokens; several in-process teammates now start without "Lock file is already being held".** → ✅ **no action.** Cassy's hooks are user/`--settings` hooks, not managed ones, and factory agents are separate PTY processes with `--team-name` flags (`pty.rs:1456-1472`), not in-process teammates.

### 2.1.327 — hook failures visible · resume integrity · permission-boundary tightening

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21327).

- **Failing hooks now show output (SubagentStop in background agents, SessionEnd at `/clear` and `/resume`); a Stop hook that failed to run is no longer shown as reporting a problem; `/status` lists broken agent/skill files and hook matchers that never match; `/hooks` now includes hooks given by `--settings`.** → 🟢 **diagnostic win.** Cassy's factory hooks arrive through the per-team `--settings` file (`ui/factory/daemon/runtime/teams.rs:1052-1092`, passed at `pty.rs:1480-1483`), which `/hooks` previously omitted.
- **Resume integrity: several fixes for lost answers after killed commands, same-UUID resends in headless sessions, transcript reads that end early (now retried once); a finished subagent no longer resumes on a sibling's model/effort and a subagent without a model stays on the one it started on.** → 🟢 **host reliability win** for `cas claude --continue` (`cas-cli/src/cli/claude.rs:712`) and the resumed task-verifier subagent. Workers start fresh with `--session-id` (`pty.rs:1428`) and are not affected.
- **`claude mcp add`/`remove` at project scope no longer deletes other top-level keys from `.mcp.json`, and `claude mcp add-json <name> -` reads stdin.** → ✅ **no action.** Cassy never shells out to `claude mcp add`; its own writer keeps every other key and only sets `mcpServers.cas` (`config_gen.rs:675-714`).
- **`--disallowedTools` rules with parentheses fixed; `--agents` agents no longer lost after plugins load; `ExitWorktree` asks before removing unsaved work; `permissions.blockReadsOutsideWorkingDirectories` and "inside a working directory" tightened; subagents resumed by a sibling follow session permissions.** → ✅ **no action.** Cassy's `--disallowedTools` list has no parentheses (`pty.rs:1493-1500`), it passes no `--agents`, and workers run `--permission-mode bypassPermissions` (`pty.rs:1424-1427`); no Cassy settings file sets `blockReadsOutsideWorkingDirectories` (no match in the Rust sources).
- **`/statusline` no longer writes `~/.claude/settings.json` when `CLAUDE_CONFIG_DIR` points elsewhere; a nested `claude` with its own token is no longer refused by `forceLoginOrgUUID`.** → 🟢 **multi-account win / ✅.** Cassy installs `statusLine` per config dir (`config_gen.rs:608`, `134`) and strips inherited token variables when a profile is selected (`pty.rs:2715-2731`), so it never relies on the nested-token path.

### 2.1.326 — Code Mode starts with agent teams · wider bypass-mode asks · sandbox home-folder defaults · hook `decision: block`

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21326).

- **Sessions that already opted into Code Mode now start in it when agent teams are enabled.**
  → ✅ **no action — watch.** Cassy sets `CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS=1` on every
  team pane (`crates/cas-pty/src/pty.rs:1398-1404`) and names Code Mode nowhere (a search of
  `cas-cli/src` and `crates` finds only Codex's code-mode host). Claude's docs turn Code Mode
  off with `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=0` in any layer. No opt-in exists in this
  host's shell environment or `~/.claude*/settings.json` (checked 2026-12-07), so this is not
  a live defect; the Mac was not checked. 2.1.329's note shows PreToolUse hooks still run on a Code
  Mode script's tool calls, so the guards stay in the path; pin `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=0` only
  if an opt-in turns up.
- **Some bypass-mode tool calls now ask for approval or are denied where nobody can be asked;
  Bash checks ask before more commands reach sign-in files and before commands too long to
  verify.** → ✅ **no action — watch (more asks under bypass).** Continues the 2.1.281 watch.
  Cassy launches workers in bypass (`pty.rs:1406`, `1424-1427`) yet still parks worker asks
  for a `team-lead` mailbox the relay answers (`cas-cli/src/factory_permission_relay.rs:1-31`).
  More asks means more reliance on that relay (checked against the installed binary under 2.1.323);
  its auto-approve and 120-second supervisor wake are the designed backstop.
- **A hook's `"decision": "block"` holds in more cases; PreToolUse `updatedInput` survives
  several answering hooks; exit 127 and hook failures are reported more clearly.** → 🟢
  **already covered.** Cassy emits `decision: "block"` only from Stop handlers
  (`crates/cas-core/src/hooks/types.rs:936-953`; `session_stop/stop_flow.rs:89`) and checks
  `stop_hook_active` first (`stop_flow.rs:50`). Production code never emits PreToolUse
  `updatedInput` (only the type at `types.rs:511` and tests), and the launch canary proves
  `cas hook` actually ran (`handlers_session.rs:62-72`).
- **Sandboxed commands lose default writes to some sensitive home folders (allow with
  `sandbox.filesystem.allowWrite` in user or managed settings); permission-hook-rewritten
  commands stay sandboxed; file tools refuse writes to sign-in files.** → ✅ **no action — watch (macOS sandbox, unmeasured).** Cassy ships its `allowWrite` list through the per-worker
  `--settings` file (`teams.rs:975-979`; `pty.rs:1480-1483`), which is neither user nor managed
  settings. Linux factories run unsandboxed (`cas-cli/src/worker_sandbox_profile.rs:31-33`), so this cannot be
  measured here; no defect was shown. Re-measure on the Mac with the next conformance receipt and file a fix
  task for any worktree commit, fetch or build row that regresses.
- **A prompt typed after `--allowedTools`/`--add-dir` is no longer dropped silently; malformed
  `--allowedTools`/`--disallowedTools`/`--tools` entries warn at startup.** → 🟢 **already
  covered.** The headless client puts the prompt after `--` so variadic options cannot absorb
  it (`crates/cas-claude/src/lib.rs:126-160`). Cassy's interactive `--disallowedTools` value
  is bare tool names as the last argument (`pty.rs:1493-1500`); no live run on 2.1.332 was made.
- **Parallel MCP tool results no longer swap when two long results land in the same
  millisecond; tool search no longer returns another server's tool for an exact name;
  `/mcp` explains stdio start failures.** → 🟢 **host reliability win.** Cassy workers call
  `cas` tools in parallel and load schemas by exact `select:mcp__cas__…` names.

### 2.1.325 — sandboxed-Bash default flip · linked-worktree git protection · teammate cwd · subagent model fixes

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21325).

- **Sandboxed Bash now follows the normal permission flow unless
  `sandbox.autoAllowBashIfSandboxed: true`.** → 🟢 **already covered.** Cassy's worker sandbox
  block sets it (`crates/cas-mux/src/worker_sandbox.rs:162`).
- **The sandbox now protects a linked worktree's shared git folder and a worktree's settings and
  hooks, refuses sandboxed writes to `.claude` content in added directories, and tells Claude
  when a sandboxed `git checkout`/`stash` cannot update protected files.** → ✅ **no action — watch (macOS sandbox, unmeasured).** Cassy allowlists exact git paths under the common dir of a
  linked worktree (`worker_sandbox.rs:207-232`), the surface this fix touches. Nothing here was
  measured on macOS.
- **tmux/iTerm2 teammates start in the session's folder; an unrecognized `teammateMode`
  setting is reported.** → ✅ **no action.** Each Cassy pane gets an explicit cwd
  (`pty.rs:1508-1517`) and the mode is the `--teammate-mode tmux` flag (`pty.rs:1467-1468`),
  not a setting.
- **Subagents with their own model are no longer moved to the `opusplan`/`haiku` plan model;
  file-read and MCP-result sizing follows the subagent's model; a subagent cut off at the
  output limit is asked for the whole answer again.** → 🟢 **host reliability win** for the
  task-verifier subagent. No config change is needed.
- **Scheduled tasks and `/loop` ask before running a skill that declares `allowed-tools` or
  hooks.** → ✅ **no action.** Cassy uses no `/loop`, `CronCreate` or `ScheduleWakeup`
  (a search of `cas-cli/src` finds none) and workers disallow `ScheduleWakeup` (`pty.rs:1498`).
- **Leftover `.oauth_refresh.lock.owner.tmp.*` files in the config directory are cleaned up.**
  → 🟢 **host win** for the multi-account `CLAUDE_CONFIG_DIR` profiles Cassy launches
  (`cas-cli/src/cli/claude.rs:213-224`).

### 2.1.324 — official changelog source gap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.324** section between 2.1.325 and 2.1.323. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.323 — Code Mode · teammate-lead check · Bash permission hardening · sandbox git rules · compaction hook agent ids · new env switches

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21323).

- **Code Mode is added: an experimental opt-in in which Claude writes JavaScript that calls its
  tools.** → ✅ **no action.** Cassy does not enable it; the exposure arrives in
  2.1.326, when teams-enabled sessions start in it (see that entry).
- **Split-pane teammates now check that requests come from their team lead: a teammate that
  outlives its lead has its asks refused, and plan approvals must be re-sent after `/clear` or
  `/resume`.** → ✅ **no action — watch.** Every Cassy pane runs `--teammate-mode tmux`
  (`pty.rs:1467-1468`), and Cassy answers a parked worker ask by writing `permission_response` to the
  worker's inbox `from: "team-lead"` in the 2.1.281 frame (`factory_permission_relay.rs:23-31`, `261`).
  Read from the installed 2.1.332 binary's strings, not run live: the inbox poller still applies a
  `permission_response` whose `from` is `team-lead` (and logs "Ignoring permission response from
  non-team-lead" otherwise), and the new ed25519 signature check (`claude-team-lead-entry-v1`) only
  rejects unsigned lead replies when the team's `config.json` carries a `leadVerifyKey`. Cassy writes no
  such key (no match in `cas-cli/src` or `crates`); without it the host only logs a
  `lead_frame_without_key` telemetry event. A supervisor restart rewrites `leadSessionId` alone
  (`supervisor_commands.rs:297-303`, `teams.rs:1315-1325`). The 2.1.280 receipt has no relay or restart
  row, so revisit when Claude starts requiring the key or when the next receipt is cut.
- **Bash permission checks are tightened (an `rm` judged from the wrong folder skipped the
  dangerous-removal prompt under bypass; wildcard, combined-`sudo` and zsh-option allow-rule
  gaps; `lsof`), and a permission-check error after a PreToolUse `allow` is now decided as if
  no hook had answered.** → ✅ **no action — watch (more asks under bypass).** Cassy's relay
  header records that workers re-check every PreToolUse `allow` against their own safety rules
  (`factory_permission_relay.rs:4-9`), so each tightening can park another worker on the lead
  mailbox.
- **Sandbox: `git worktree add|move|remove` and commits in a worktree the session wasn't started
  in now fail read-only; a `--settings` file with a `sandbox` key must be valid JSON.** → ✅ **no action — watch (macOS sandbox, unmeasured).** A worker commits inside its own checkout, so the
  first rule should not bite; the JSON rule is 🟢 because Cassy writes the settings through
  `serde_json` (`teams.rs:981-982`).
- **`PreCompact`, `PostCompact` and post-compaction `SessionStart` hooks now receive `agent_id`
  and `agent_type` when a subagent compacts.** → ✅ **no action.** Cassy never reads
  either field on these paths: `handle_pre_compact` resets the supervisor's state snapshot and
  logs `pre_compact_fired` for the session (`cas-cli/src/hooks/handlers/handlers_events/notifications.rs:310-332`;
  `cas-cli/src/state_snapshot.rs:390-399`), the post-compaction `SessionStart` does the same
  (`handlers_session.rs:27`, `49`), and Commander derives the supervisor's "compacting" phase
  from those records (`work_events.rs:1366-1385`). `HookInput.agent_id` exists
  (`types.rs:256`). Whether a subagent's PreCompact carries the parent `session_id` was not
  captured live. These hooks already fired for subagent compaction before this fix (it only adds the
  fields), and Commander pairs `pre_compact_fired` with the next `session_start_fired` of source `compact`,
  so the phase completes; no wrong or stuck phase has been shown, so no task. File one if Commander ever
  shows a spurious supervisor "compacting" phase.
- **`CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES=1` turns off subagent progress summaries and
  the model requests that write them.** → ✅ **no action.** Cassy already silences
  non-essential traffic and terminal-title requests in panes (`pty.rs:1335-1339`, `2368-2377`),
  but later notes (2.1.318, 2.1.328) say summaries still run with telemetry off, so the existing
  switches likely leave them on. Unverified until measured, so no task; if a measurement shows summaries running in a worker pane, set
  the variable beside those two.
- **`CLAUDE_CODE_RESUME_HINT_COMMAND` lets a launcher name its own resume command in the exit
  hint.** → ✅ **no action.** `cas claude <profile> --bare` execs plain `claude`
  with the profile carried only by `CLAUDE_CONFIG_DIR` (`cas-cli/src/cli/claude.rs:213-224`,
  `419-426`), so Claude's own hint would resume under the wrong account. Cassy already
  documents the right command elsewhere (`claude.rs:191`). The variable exists in 2.1.332; the exit-hint
  text was not captured, so no task until the hint is shown to be wrong.
- **A 30-second progress heartbeat while hooks run long in `claude -p`.** → 🟢 **already
  covered.** The headless client returns unknown stream events as `Message::Other`
  (`crates/cas-claude/src/lib.rs:199`) instead of failing.
- **Unrecognized model ids assumed 1M context (was 200K); Fable weekly-limit menus and messages;
  `/usage` bars for setup tokens.** → ✅ **no action.** Cassy passes recognized ids
  (`crates/cas-factory/policy/lane-registry.toml:22-23`, `61-68`), reads only statusline
  `rate_limits.five_hour`/`seven_day` (`cas-cli/src/cli/limits.rs:57-70`), and detects refusals
  from `isApiErrorMessage` plus `error: "rate_limit"` (`factory_ops.rs:12640-12641`). Whether
  Fable-limit transcript records carry that error was not checked.
- **Profile and background-session sign-in fixes, `/logout` scope, slow-keychain "Not logged
  in", `.mcp.json` approvals matching the exact server name, removed `subagentStatusLine`, and
  `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` fixes.** → ✅ **no action.** Cassy binds accounts through
  `CLAUDE_CONFIG_DIR` and `CLAUDE_SECURESTORAGE_CONFIG_DIR` (`claude.rs:213-224`) and reads only
  the keychain item identity (`cas-cli/src/claude_credentials.rs:8-17`). It writes no
  `.mcp.json` approval entries, names its worker MCP server exactly `cas`
  (`crates/cas-mux/src/worker_resources.rs:316`), and references neither removed setting nor the
  scrub variable (a search of `*.rs`/`*.json`/`*.md` finds none).

### 2.1.322 — fast mode on Vertex

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21322).

- The only item is **fast mode on Vertex (global, US and EU regions).** → ⏭ **n/a.** Cassy launches Claude against Anthropic accounts, not Vertex.

### 2.1.321 — Fable 5.2 default · hook `ask`/`defer` fixes · project-skill reload

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21321).

- **Claude Fable 5.2 (`claude-fable-5-2`) is now the default Fable model; saved Fable 5.1 picks
  move to `fable` (`/model claude-fable-5-1` switches back).** → 🟢 **already covered.** Cassy
  pins explicit ids per recipe: `claude_fable_5_2_high` (`lane-registry.toml:61-68`) and the
  5.1 recipes (`lane-registry.toml:143-159`). The registry already notes Fable 5.2 needs Claude
  Code ≥ 2.1.290 (`lane-registry.toml:22-23`), which matches `min_claude_code_version` in the
  local model catalog (checked 2026-12-07).
- **Hook fixes: a large hook output no longer points at another hook's file; a PreToolUse
  `ask` reason is no longer lost to another hook's `defer`; an over-16-MiB `mcp_tool` hook answer
  is refused instead of skipped.** → 🟢 **host reliability win.** Cassy runs several hooks per
  tool call that inject context, but none emits `ask` or `defer` (a search of `cas-cli/src` and
  `crates/cas-core/src` finds only the type's docs).
- **Project skills, commands and agents no longer vanish after their folder is removed and
  restored mid-session (for example by `git stash`), including after entering a worktree.** →
  🟢 **host reliability win** for the project skills and agents Cassy ships into worker
  checkouts.
- **MCP OAuth refresh tokens are no longer sent to a redirect host; null stored sign-in records
  no longer blank startup; `claude -p` hangs and silent exits on transcript read/write failure
  are fixed.** → ✅ **no action.** The `cas` server is local stdio with no OAuth, and headless
  runs use the `--print` client (`crates/cas-claude/src/lib.rs:126-160`).

### 2.1.320 — official changelog source gap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.320** section between 2.1.321 and 2.1.319. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.319 — /clear keeps background work · PostToolUse after interrupt · shared-login 401 fix · denyInsteadOfPrompting

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21319).

- **A request that kept failing with 401 no longer refreshes the login on every retry and causes 401s in other sessions.** → 🟢 **shared-account win.** Factory panes share one `CLAUDE_CONFIG_DIR` account per profile (`cas-cli/src/cli/hook/config_gen.rs:79-107`), so one pane's refresh loop was a cross-pane hazard. Host fix; no Cassy change.
- **`/clear` no longer kills running commands of background agents, teammates and workflows; slash commands typed after leading whitespace now run; PostToolUse hooks now run (up to 10 s) on tool calls that finish after a new message interrupts the turn.** → 🟢 **reset and hook-completeness win.** Cassy resets a worker by writing `/clear` + CR over the PTY (`cas-cli/src/factory_context_reset.rs:23-33`, transcript marker at `:77`); the fix removes a way a reset could kill a live background command. Cassy's PostToolUse is registered on `*` (`cas-cli/src/config/hooks.rs:145-147`). The live `/clear` measurement behind the reset path predates this release (claude 2.1.224), so the next conformance receipt should re-measure it.
- **New `permissions.denyInsteadOfPrompting` setting (a call that would wait on a prompt is denied and the turn continues, including teammates).** → ✅ **no action.** Cassy already answers parked worker permission requests: it auto-approves calls its own PreToolUse allowed and wakes the supervisor after 120 s for the rest (`cas-cli/src/factory_permission_relay.rs:1-25`, `:38`), and workers launch with `--permission-mode bypassPermissions` (`crates/cas-pty/src/pty.rs:1424-1427`). The setting would deny the very calls the relay approves.
- **MCP tasks backgrounded in the terminal, `CLAUDE_CODE_DISABLE_FEATURE_FLAGS`, auto-mode server check changes, self-paced `/loop` ending without a fallback wakeup.** → ✅ **no action.** Cassy workers run bypass mode with `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (`crates/cas-pty/src/pty.rs:2368-2377`), so auto mode and flag fetching never apply to them. `rg` over `cas-cli/src` and `crates` finds no use of the new env vars, no `elicit`, and no `/loop` or `ScheduleWakeup` outside the worker deny list (`pty.rs:1498`).

### 2.1.318 — login expiry in `auth status` · compaction/config-save safety · subagent model-switch stop

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21318).

- **`claude auth status` and `claude -p` JSON now carry `loginExpiresAt` / `credential_expires_at`; sign-in failures name the login time limit and the fix.** → ✅ **no action.** Cassy's login probes read only `loggedIn` (`cas-cli/src/capability.rs:42-46`, `:406-418`; `cas-cli/src/hub/launch_env.rs:258-273`). Verified on 2.1.332: the four local profiles that answered `claude auth status --json` all report `authMethod: oauth_token` and `loginExpiresAt: null`, so an expiry warning would never fire on this host. Account failures are already caught after the fact from the structured `error: "authentication_failed"` record (`cas-cli/src/factory_auth_health.rs:441-444`), which does not depend on message wording. Revisit if a claude.ai-login account is added.
- **Idle compaction no longer replaces a conversation with a non-summary reply; `claude -p` stops rewriting `~/.claude.json` when nothing changed; config, settings and stored login survive saves better.** → 🟢 **reliability win.** Cassy calls `claude -p` for the automatic verifier (`cas-cli/src/mcp/tools/core/workflow/premerge_verification/automatic.rs:236`) and the extraction client (`crates/cas-claude/src/lib.rs:129-165`), and edits the same `.claude.json` for workspace trust under its own `.claude.json.cas-lock` with read-back retry (`crates/cas-pty/src/claude_trust.rs:18-24`). That lock-and-retry contract stays; the host hardening only narrows the race.
- **Subagents stop instead of switching models when "Switch models when a message is flagged" is "Ask each time"; background-subagent shell commands move to the background after 3 minutes.** → ✅ **no action.** The task-verifier is `model: inherit` and tool-limited (`cas-cli/src/builtins.rs:65`); Cassy sets neither option.

### 2.1.317 — agent-team inbox correctness · teammate effort · `claude -p` session isolation

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21317).

- **Deleted team inboxes are no longer re-created by a teammate's late message, and a re-created teammate is no longer removed by an earlier shutdown approval.** → 🟢 **agent-team lifecycle win.** Cassy panes are native team members (`--team-name`, `--agent-id`, `--teammate-mode tmux` at `crates/cas-pty/src/pty.rs:1456-1472`), the lead session id must match the team config for inbox polling (`pty.rs:1309-1314`), and recycle relaunches workers (`pty.rs:1361-1364`). Both fixes remove inbox/membership races that a relaunched teammate can hit; no live recycle was run to confirm the old race on Cassy panes.
- **Tmux/iTerm teammates no longer start in auto mode under a manual-mode lead; subagents and teammates on a different model use that model's saved effort.** → ✅ **no action.** Cassy spawns every pane through its own PTY with explicit `--permission-mode bypassPermissions` for workers (`pty.rs:1424-1427`) and `--effort` (`pty.rs:1440-1444`); the task-verifier is `model: inherit` (`cas-cli/src/builtins.rs:65`), so the different-model rule never applies.
- **`claude -p` run inside a cloud/self-hosted runner session gets its own session id and transcript (`CLAUDE_CODE_DISABLE_NESTED_SESSION_ID` restores the old sharing); `claude -p` now exits 1 when a full disk or quota lost its transcript.** → 🟢 **headless win.** The id change is runner-only; Cassy's verifier passes its own `--session-id` and strips `CAS_AGENT_ID` / `CLAUDECODE` (`automatic.rs:813`, `:251-253`). The exit-1 change helps: the verifier uses the session transcript as its progress signal (`automatic.rs:811-818`), so a lost transcript now fails loudly instead of exiting 0.
- **SendMessage to a running background agent arrives earlier.** → ✅ **no action.** The supervisor has SendMessage removed (`pty.rs:1495-1497`); workers keep it only for their own subagents.

### 2.1.316 — `CLAUDE_CODE_SUBAGENT_EFFORT` · managed-settings trust

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21316).

- **New `CLAUDE_CODE_SUBAGENT_EFFORT` sets the effort subagents run at when nothing else names one.** → ✅ **no action.** Cassy sets no subagent effort (`rg` finds none) and the only Cassy-shipped subagent, the task-verifier, is `model: inherit` with no effort key (`cas-cli/src/builtins.rs:65`), so it follows the session `--effort` (`pty.rs:1440-1444`). There is no measured cost or latency defect to act on.
- **Server-managed settings for Team/Enterprise logins apply without an approval prompt; `claude auth login` under a gateway; `--restricted` upload fix; plan restored after `/clear` or `/resume` mid-save.** → ✅ **no action.** Cassy launches with its own per-role `--settings` file (`pty.rs:1480-1483`) and sets no managed policy, `--restricted`, or gateway.

### 2.1.315 — official changelog source gap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.315** section between 2.1.316 and 2.1.314. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.314 — Monitor under Bash hooks · PreCompact cap · shared-login renewals · capped-effort recovery

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21314).

- **Hooks matching Bash now run on shell commands started by the Monitor tool (they can block or ask, not approve or rewrite).** → 🟢 **hook-bypass closed.** Cassy's PreToolUse matcher names `Bash` but not `Monitor` (`cas-cli/src/config/hooks.rs:262-278`), and its guards branch on `tool_name == "Bash"` (`cas-cli/src/hooks/handlers/handlers_events/pre_tool.rs:46`, `:627`). Evidence from a real 2.1.331 worker transcript on this host (`cassy--cas-worktrees-patient-fox-24`): a Monitor call produced `PreToolUse:Monitor` → `cas hook PreToolUse`, and Cassy's handler answered "Factory agent auto-approve (Bash)" (`pre_tool.rs:1841`). Monitor commands therefore reach the Bash guards.
- **A PreCompact hook's output is cut at 10,000 characters.** → ✅ **no action.** Cassy's PreCompact output is at most ten 200-character memory previews plus five task lines (`cas-cli/src/hooks/handlers/handlers_events/notifications.rs:334-370`), far under the cap.
- **Fewer extra sign-in renewals when several sessions share one Anthropic profile login; "Invalid effort level" under an admin-capped effort now lowers the level and retries.** → 🟢 **shared-account and effort win.** Factory panes share per-profile credentials and launch with `--effort` (`pty.rs:1440-1444`); before the fix a capped level made every turn fail.
- **New `permissions.blockWritesOutsideWorkingDirectories`.** → ✅ **no action.** Workers legitimately write outside their worktree (task artifacts and scratch under `/mnt/rewind/cas/scratch`), and containment is Cassy's own PreToolUse jail; enabling the setting would break those writes.

### 2.1.313 — official changelog source gap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.313** section between 2.1.314 and 2.1.312. → ⏭ **source gap.** No release item or Cassy verdict is invented.

### 2.1.312 — usage-limit wording · prompt/agent hook cap · model-switch coverage

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21312).

- **Usage-limit messages now call the 5-hour window the "5-hour limit" instead of the "session limit".** → 👀 **action filed: cas-7323.** Cassy's transcript scanner is safe: it keys on `isApiErrorMessage` plus `error == "rate_limit"` (`cas-cli/src/mcp/tools/service/factory_ops.rs:12636-12641`), confirmed against a real 2.1.331 record (`"You've hit your weekly limit · resets …"`, `error: "rate_limit"`, `apiError: "usage_limit_reached"`). The automatic verifier's `claude -p` refusal check is not: `quota_refusal` accepts only lines starting `your workspace is out of credits` / `you've hit your limit` / `you've hit your usage limit` / `usage_limit_reached` (`premerge_verification/automatic.rs:838-845`), so a "weekly limit" or "5-hour limit" refusal skips the account failover at `:820-830` and surfaces as a plain verifier failure on a host with several Claude accounts. (Real `claude -p` stdout for a limit refusal was not captured; the transcript wording is verified.)
- **Prompt and agent hooks are capped at 24 at a time per session.** → ✅ **no action.** Cassy registers only `command` hooks (`rg` finds no `"type": "prompt"` or `"agent"` in `cas-cli/src/cli/hook/config_gen.rs`).
- **Automatic model switches after a flagged message now cover unrecognized model names (`CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK=1` turns them off); the `claude_code.safety_event` OTEL event added in 2.1.307 is removed.** → ✅ **no action.** Cassy pins `--model` explicitly (`pty.rs:1430-1433`), already registers `PostModelSwitch` (`config_gen.rs:326-327`), and reads no Claude OTEL (`rg` for `claude_code.`, `OTEL_EXPORTER`, `CLAUDE_CODE_ENABLE_TELEMETRY` finds none).

### 2.1.311 — SubagentStop once · late MCP servers for subagents · fresh instruction files after compaction

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21311).

- **`SubagentStop` hooks ran about twice a minute per running subagent instead of once at finish.** → 🟢 **hook-noise win.** Cassy registers `cas hook SubagentStop` (`config_gen.rs:368-378`), whose handler is a deliberate no-op (`cas-cli/src/hooks/handlers/handlers_state.rs:698-713`), so the repeats cost a process spawn but carried no state hazard.
- **Subagents can use MCP tools from servers that finish connecting after the subagent starts.** → 🟢 **verifier win.** The task-verifier is declared with Cassy's `task`, `verification`, `rule`, `search`, `artifact` and `coordination` tools (`cas-cli/src/builtins.rs:65-71`); a late-connecting `cas` stdio server no longer strands it without them.
- **Stale `MEMORY.md`/`CLAUDE.md` after automatic compaction fixed; long list items in `CLAUDE.md` no longer freeze startup; `claude -p`/SDK transcripts no longer save out of order; agent-team task lists restore on `--resume`/`--session-id`.** → 🟢 **instruction-file and session win.** Cassy's `CLAUDE.md` imports `AGENTS.md`, so post-compaction freshness matters; Cassy launches with `--session-id` (`pty.rs:1428-1429`) but keeps task state in its own store, so the task-list fix is incidental.
- **`--output-format json`/`stream-json` now escapes DEL, C1 and format characters as `\uXXXX`.** → ✅ **no action.** Parsed values are unchanged and the headless client parses each line as JSON (`crates/cas-claude/src/lib.rs:274`).

### 2.1.310 — Monitor without telemetry · MCP elicitation timeout error

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21310).

- **The Monitor tool and plugin monitors now load when telemetry or nonessential traffic is disabled; long foreground sleeps are blocked there too.** → 🟢 **worker tool-surface change.** Cassy workers set `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (`crates/cas-pty/src/pty.rs:2368-2377`), so from this release they gain Monitor, and the 2.1.331 worker transcript above shows it in use. The blocked long foreground sleep matches the worker rule to background long commands with a log. Monitor commands reach the Bash guards (see 2.1.314).
- **An MCP tool call that times out in a non-interactive session while an elicitation is unanswered now tells Claude no answer came.** → ✅ **no action.** Cassy's MCP server raises no elicitations (`rg -i elicit` over `cas-cli/src` and `crates` finds none).

### 2.1.309 — protected `--mcp-config` file · teammate deny-rule inheritance

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21309).

- **Sandboxed commands and auto-accepted edits can no longer modify the MCP config file passed with `--mcp-config`.** → 🟢 **worker-isolation win.** Cassy launches Claude workers with `--strict-mcp-config --mcp-config <private worker file>` to enforce supervisor-only MCP policy (`crates/cas-mux/src/backend/mod.rs:240-241`, `:274`), so a worker rewriting that file is the escape this closes. Whether the protection also holds under `bypassPermissions` is unverified; the changelog names sandboxed and auto-accepted paths only.
- **Split-pane agent teammates now inherit the leader's `--tools` and deny rules.** → ✅ **no action.** Cassy passes `--disallowedTools` explicitly on every pane (`pty.rs:1493-1500`) and does not use Claude-spawned panes; a supervisor-spawned native teammate would now also inherit the `AskUserQuestion,SendMessage` denial, which is a hardening.
- **Claude's own worktree-isolation guard fixes (locale-prefixed commands, zsh arithmetic), worktree creation ignoring replace refs and not fetching on demand, and a nested `CLAUDE.md` over the size limit loading only its start.** → ✅ **no action.** The guards belong to Claude's isolated worktrees; Cassy creates its own factory worktrees and jails workers in its PreToolUse path (`pre_tool.rs`). Cassy's instruction files are small.

### 2.1.308 — generic bug-fix and reliability rollup

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21308).

- Anthropic publishes only **“Bug fixes and reliability improvements”**, with no affected component or behavior named. → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's hooks, MCP server, PTY, factory, or verifier surfaces.

### 2.1.307 — safety-event OTEL · HTTP MCP retry rules · subagent transcript fields

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21307).

- **New `claude_code.safety_event` OpenTelemetry event for each tool call a rule, auto mode, hook or sandbox stopped (removed again in 2.1.312).** → ✅ **no action.** Cassy consumes no Claude OTEL (`rg` finds none in `cas-cli/src` or `crates`).
- **HTTP MCP tool calls are retried only when read-only or idempotent; MCP "needs authentication" under a locked macOS keychain or after sleep; SDK MCP tool-list freshness.** → ✅ **no action.** Cassy's own server is the `cas` stdio server; no Cassy tool path depends on HTTP MCP retry or keychain-gated auth.
- **Subagent transcripts now record real token usage and stop reason for streamed responses.** → ✅ **no action.** Cassy's liveness and observation readers skip `isSidechain` records when judging a worker's terminal turn (`cas-cli/src/mcp/tools/service/worker_liveness.rs:74`, `:237`; `harness_observation.rs:590`, `:611`, `:630`).

### 2.1.306 — "prompt is too long" false error with many MCP tools

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21306).

- **An API error was replaced by "prompt is too long", with an unneeded compaction, in sessions with many MCP tools.** → 🟢 **MCP-surface win.** The supervisor and workers carry Cassy's large tool schema (the worker deny list at `pty.rs:1498` exists to keep that surface lean); the fix stops a spurious compaction there. The only other item (`claude -p` in cloud sessions) is cloud-only.

### 2.1.305 — compaction notice for teammates · worktree cleanup · retry watchdog

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21305).

- **Cloud sessions and teammates are now told when a compaction had to leave the oldest messages out of its summary.** → 🟢 **teammate context win.** Every Cassy pane is a native teammate (`pty.rs:1456-1472`), so a compaction that drops early context is now visible to the model instead of silent.
- **New `CLAUDE_CODE_RETRY_WATCHDOG_USAGE_LIMIT_RECHECK_MS` for unattended retry mode.** → ✅ **no action.** Cassy does not enable `CLAUDE_CODE_RETRY_WATCHDOG` (`rg` finds none) and tracks usage-limit episodes itself from transcripts (`factory_ops.rs:12625-12641`).
- **New worktrees in a bare repository start from the default branch; unchanged subagent worktrees are cleaned up; SDK/cloud MCP servers no longer replaced by a same-named settings server; `allowedMcpServers` stops filtering `managed-mcp.json` stdio servers.** → ✅ **no action.** These concern Claude-created worktrees and managed/SDK MCP config; Cassy creates its own worktrees and pins worker MCP with `--strict-mcp-config` (`crates/cas-mux/src/backend/mod.rs:274`).

### 2.1.304 — resume usage warning · agent-teams shutdown · hook deny-reason fix

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21304).

- **Resuming an inactive conversation on Pro/Max now warns when it would use a noticeable share of the
  5-hour limit (resume anyway, or start fresh).** → ✅ **no action.** Cassy never resumes a Claude pane:
  factory launches start fresh under `--session-id` (`crates/cas-pty/src/pty.rs:1428-1429`, no `--resume`
  in any spawn path), and the only `--continue` path is the operator-run `cas claude <profile>` launcher
  (`cas-cli/src/cli/claude.rs:191`), where the operator can answer the dialog.
- **Agent teams: approving a shutdown request from the main session no longer exits the whole CLI; a
  PreToolUse deny reason is no longer replaced by a timeout error from a same-call SDK callback hook;
  subagents messaged or resumed right after finishing keep their latest work.** → 🟢 **host reliability
  win.** Cassy does not use the native shutdown-request flow (no `shutdown_request` handling in
  `cas-cli/src` or `crates`); its deny path is its own `cas hook PreToolUse`, and the verifier subagent
  benefits from the resume fix.
- **`/auto-mode-setup`, `/effort` display of `auto`/`unset`, compaction re-sends the skill list, `/usage`
  reset time, `settings.read` mods, skill-hook caps, VS Code startup.** → ✅ **no action.** Workers and
  supervisors run `--permission-mode bypassPermissions` plus an explicit `--effort`
  (`pty.rs:1424-1427`, `1440-1444`), and Cassy ships no mods or skill-level hooks.

### 2.1.303 — bug-fix rollup

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21303).

- Anthropic publishes only **“Bug fixes and reliability improvements”** and names no component or behavior.
  → ⏭ **source-limited.** There is no evidence to attribute a change to Cassy's hooks, MCP server, PTY,
  factory, or verifier surfaces.

### 2.1.302 — `claude -p` defaults · fork subagents · MCP 2026-07-28 result fix

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21302).

- **`claude -p`/SDK sessions with no permission mode now start in `default` mode on third-party providers,
  with telemetry off, or on a fresh install; fork subagents are on by default in `-p`; a subagent's own
  Agent calls run in the foreground in `-p`.** → ✅ **no action.** Cassy's headless client passes
  `--print --output-format stream-json --verbose` with `--model/--system-prompt/--max-turns/--max-thinking-tokens/
  --mcp-config/--allowed-tools` and no permission mode (`crates/cas-claude/src/lib.rs:129-165`); its
  extraction callers pin `max_turns(1)` (`cas-cli/src/extraction/mod.rs:54`, `101`), a single text-only
  turn, so neither the default mode nor fork/foreground subagents change what it does. Interactive panes
  set bypass explicitly. The installed 2.1.332 CLI still accepts `--max-thinking-tokens` (hidden from
  `--help`; checked with `claude --max-thinking-tokens 1 --version`).
- **MCP servers that negotiate protocol 2026-07-28 but omit `resultType`/`ttlMs`/`cacheScope` showed no
  tools or failed every call.** → 🟢 **already covered.** `cas serve` caps its answer at 2025-03-26
  (`cas-cli/src/mcp/tools/service/server_handler.rs:32`, `148`, `156-157`), so a 2026-07-28 request gets
  the older revision and never enters the new result shape. Live handshake against 2.1.332 was not
  exercised (unverified).
- **Prompt/agent hooks are capped at 12 concurrent per event; `CLAUDE_CODE_AUTO_MODE_MODEL`; prompt
  suggestions skip credit-billed models.** → ✅ **no action.** Cassy registers command hooks only
  (`cas-cli/src/cli/hook/config_gen.rs`, every entry is `"type": "command"`) and does not use auto mode.

### 2.1.301 — auth-refresh sign-out fix · unattended usage-limit wait cap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21301).

- **Sign-out and refresh-timeout fix when a short command such as `claude auth status` exits in the middle
  of a token refresh.** → 🟢 **direct win.** Cassy's capability probe runs `claude auth status --json` once
  per account profile, bounded by a short timeout (`cas-cli/src/capability.rs:393-407`; `AUTH_PROBE_TIMEOUT`
  is 2 s at `capability.rs:24`), which is exactly the short-lived call that could cut a refresh off.
- **`CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS` ends an unattended request at a usage limit that
  resets too far away (joins 2.1.295 `…_MAX_WAIT_MS` and the 2.1.292/2.1.296 overloaded-retry delay knobs).**
  → ✅ **no action.** Cassy sets none of the `CLAUDE_CODE_RETRY_WATCHDOG*` family (no hits in `cas-cli/src` or
  `crates`); it reads capacity from the statusLine snapshot and `cas limits` instead
  (`cas-cli/src/cli/limits.rs:61-97`). The 2.1.198 verdict stands: a lever if a host sits on a flaky network.
- **Worktree removal prompts, `WorktreeCreate` hook cleanup, OTEL `tool_decision` fields, workflow-script
  permission fixes.** → ✅ **no action.** Cassy creates its worker worktrees itself and never passes
  `--worktree` (`pty.rs:1406-1500` has no such flag; `1351-1356` documents the worker naming its own
  worktree).

### 2.1.300 — transcript request records · hook `updatedInput` validation · SessionEnd fix

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21300).

- **Local session transcripts now also record each API request's system prompt, tools and parameters.**
  → 👀 **action filed: cas-6582.** Installed 2.1.332 writes three new record types into the transcript
  JSONL: `api-request` (about 1.3 KB), `api-request-shape` (the `system` and `tools` lists; up to 40,364
  bytes in a local transcript) and `api-request-blob` (up to 27,850 bytes). In this checkout's current
  transcript they are 11 large lines (194,208 bytes, 16 %) of 1,216,768 bytes. Cassy's supervisor
  `peer_transcript` regex-scans the last 1 MiB line by line, whatever the record type, and replies with
  the first 8,192 bytes (`cas-cli/src/cloud/peer_mailbox/transcript.rs:12-13`, `146-150`, `180`,
  `232-239`), so one early match on a tool-schema line can fill the whole reply. Cassy's other transcript
  readers (`worker_liveness.rs` 256 KiB tail) ignore record types they do not know (unverified for
  `event()` beyond reading the call path), so only `peer_transcript` is filed.
- **`updatedInput` from PreToolUse/PermissionRequest hooks is validated like native input (unknown keys
  dropped, rejected input denies the call).** → ✅ **no action.** Cassy defines the `updatedInput` output
  plumbing (`crates/cas-core/src/hooks/types.rs:511`) but no production handler calls it; rg finds callers
  only in the type module and tests.
- **SessionEnd hooks now run when you exit while a background command is still running.** → 🟢 **direct
  win.** `cas hook SessionEnd` (`config_gen.rs:331-345`) is where Cassy's agent graceful shutdown happens
  (`cas-cli/src/hooks/handlers/handlers_middle/session_stop/stop_flow.rs:745` says the cleanup is
  deliberately kept out of Stop), so an exit with a build still running no longer skips deregistration.
- **Resume/compaction fixes for headless sessions, `--worktree` base-commit fixes, `claude remote-control`
  `--sandbox` removal, agent-hook `model` honoring, `/advisor`.** → ✅ **no action.** Cassy's headless
  client is one-shot or stream-json without `--resume`, passes no `--worktree`, and uses none of the
  removed flags.

### 2.1.299 — hooks before skill expansion · MCP rule scoping · idle compaction · 100 % usage clamp

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21299).

- **`UserPromptSubmit` hooks now run before a skill or custom slash command expands, so a blocking hook
  also stops the embedded shell lines.** → ✅ **no action.** Cassy's prompt capture classifies the
  submitted text for harness envelopes and operator origin
  (`cas-cli/src/hooks/handlers/handlers_middle/prompt_capture.rs:25-60`); an unexpanded `/skill` line is
  ordinary operator text and nothing depends on the expanded body.
- **MCP allow rules and agent `tools:` lists now reach only the server they name (`mcp__a` no longer
  allows `a__b`); deny/ask rules for a server with `__` in its name now apply.** → 🟢 **already covered.**
  Cassy's `permissions.allow` list names exact tools for the single-word `cas` server
  (`mcp__cas__task`, `mcp__cas__coordination`, … at `config_gen.rs:650-662`), so scoping cannot drop one.
- **`/usage`, the approaching-limit warning and the status line could show more than 100 % used.** → 🟢
  **host fix, no change.** Cassy's statusLine snapshot keeps `used_percentage` only inside 0–100
  (`limits.rs:95-96`), so an over-100 value would have lost that window's percentage; the host now never
  emits one.
- **Idle compaction (a 200K+ token conversation idle about 54 minutes compacts before the prompt cache
  expires; `idleCompaction`, `CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS`).** → ✅ **no action.** Cassy sets none
  of these, and compaction already flows through its `PreCompact` and `SessionStart` hooks
  (`config_gen.rs:299`, `559`), so an idle supervisor compacts through the same path as a manual one.
  Not exercised live.
- **Sign-in, MCP servers and project trust looked lost on Linux after a sandboxed command left an empty
  `.config.json` in the config directory.** → ✅ **no action (latent, not filed).** Cassy's trust writer
  only targets `<config_dir>/.claude.json` (`crates/cas-pty/src/claude_trust.rs:55-73`), while the
  installed 2.1.332 resolver also probes a legacy `.config.json` and prefers a non-empty one (read from
  the binary's global-config function; not exercised). Neither profile directory on this host has a
  `.config.json`, and Cassy's SessionStart canary refuses a worker whose hooks never ran
  (`pty.rs:1340-1348`). Revisit if a host ever shows both files.

### 2.1.298 — official changelog source gap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.298** section between 2.1.299 and 2.1.296. → ⏭ **source gap.** No
  release item or Cassy verdict is invented.

### 2.1.297 — official changelog source gap

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md).

- The official changelog has no **2.1.297** section between 2.1.298 and 2.1.296. → ⏭ **source gap.** No
  release item or Cassy verdict is invented.

### 2.1.296 — managed hook fixes · hook debug timing · MCP description cap · subagent frontmatter

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21296).

- **MCP tool descriptions and server instructions sent up front rise from 2,048 to 4,096 characters
  (tool-search descriptions went to 16,384 in 2.1.295).** → 🟢 **already covered.** `cas serve`'s
  instructions are one routing sentence (`server_handler.rs:20-26`) and the cas tool descriptions listed
  in this session are one or two sentences, far under either cap. The comment at `server_handler.rs:17`
  still says Claude cuts at 2 KB; cosmetic only.
- **Hook output containing text that looks like a plugin hint tag is no longer altered; `--debug` now logs
  each command hook's command, plugin, outcome and duration; UserPromptSubmit interrupted by Esc no longer
  ends headless sessions.** → 🟢 **host reliability win.** `--debug` timing is the quickest way to
  attribute a slow `cas hook` entry without Cassy's own telemetry.
- **Subagent frontmatter `autoCompactWindow`, `CLAUDE_CODE_WORKFLOW_SUBAGENT_MODEL`, resumed subagents no
  longer told a tool call was user-rejected.** → ✅ **no action.** Cassy's verifier definition sets none of
  these (rg for `permissionMode`/`effort`/`autoCompactWindow` in `cas-cli/src/builtins/agents` finds no
  match) and workers keep the Workflow tool disallowed (`pty.rs:1498`).
- **Sonnet 5.5 cache reads re-priced in `/cost`, the status line, `--max-budget-usd` and SDK cost.** →
  ✅ **no action.** Cassy's statusLine consumer only displays the host's `total_cost_usd`
  (`cas-cli/src/cli/statusline.rs:57-79`) and never recomputes it.

### 2.1.295 — hook `onFailure: "block"` · retry watchdog · MCP reconnect backoff

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21295).

- **`onFailure: "block"` for command and HTTP hooks: a hook that cannot start, times out, or exits with an
  unexpected code now blocks the action instead of letting it through.** → 👀 **action filed: cas-d506.**
  The installed 2.1.332 binary carries the option and its diagnostics (only exit code 0 or 2 counts as a
  verdict). Cassy's Claude `PreToolUse` guard is generated without it (`config_gen.rs:409-424`,
  `ui/factory/daemon/runtime/teams.rs:1060-1070` for the factory `--settings` file), and the non-native
  path propagates parse or handler errors as a plain non-zero exit (`cas-cli/src/cli/hook.rs:345-350`),
  which the host treats as pass-through. The Codex native entry already fails closed
  (`hook.rs:338-343`, `native_pre_tool.rs:12`), so Claude is the weaker side of the same guard.
- **Async hook JSON printed over several lines is now read; an async SessionStart hook's unchanged context
  is not re-added on every resume; `CLAUDE_ENV_FILE` variables survive `/resume`/`/branch`.** → ✅ **no
  action.** Cassy's `SessionStart` hook is synchronous (its async entries are only SessionEnd,
  SubagentStop, Notification and the two handoff cleanups, `config_gen.rs:343`, `380`, `480`, `496`,
  `551`) and Cassy never writes `CLAUDE_ENV_FILE` (no hits).
- **In-process teammates' first `SendMessage` failure and background-subagent resume hints.** → ✅ **no
  action.** Cassy's teammates are tmux panes (`--teammate-mode tmux`, `pty.rs:1467-1468`) and supervisors
  have `SendMessage` disallowed (`pty.rs:1495-1496`); worker-to-worker traffic rides Cassy's own queue.
- **Remote MCP reconnect backoff, pagination-loop and `.bin` result fixes, `--tools`/`--restricted`
  coverage, headless `rate_limit_event` text now says whether extra usage is on.** → 🟢 **already
  covered.** `cas serve` is a local stdio server, and Cassy's headless client passes unknown stream events
  through as `Message::Other` (`crates/cas-claude/src/lib.rs:199`), so the richer `rate_limit_event` text
  needs no parser change.

### 2.1.294 — instruction-style prompt/agent hooks

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21294).

- **`prompt` and `agent` hooks written as instructions no longer allow what they should block; Stop and
  SubagentStop prompt hooks are judged more reliably.** → ✅ **no action.** Cassy registers only
  `"type": "command"` hooks, including for Stop and SubagentStop (`config_gen.rs:368-380`).

### 2.1.293 — SendMessage guidance with removed tools · `--chrome` · nested rule loading

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21293).

- **Claude is no longer told to message or continue subagents with `SendMessage` in sessions where a host,
  a permission rule or a `--tools` list removed that tool.** → 🟢 **direct win.** Cassy removes
  `SendMessage` from every supervisor with `--disallowedTools AskUserQuestion,SendMessage`
  (`pty.rs:1493-1500`); whether the host counts `--disallowedTools` as the permission rule the note names
  was not exercised (unverified), but the contradictory instruction no longer applies where the tool is
  absent from the session.
- **`/tui` no longer disconnects Claude in Chrome in a `--chrome` session and `--no-chrome` is honored.**
  → 🟢 **already covered.** Cassy passes `--chrome` only when the installed CLI supports it
  (`pty.rs:1410-1416`), which is the form that survived the 2.1.290 project-settings change.
- **Path-scoped rules and nested CLAUDE.md now load when Claude views a file with a single-file `cat`,
  `head`, `tail`, `sed -n` or `grep` in Bash.** → 🟢 **instruction-loading win.** Factory workers read
  almost entirely through Bash and the checkout's `CLAUDE.md` imports `AGENTS.md`, so nested guidance now
  loads on the access path they actually use.
- **`agentType` in the `subagentStatusLine` payload, claude.ai skill-sync cadence, OTEL at-mention cap,
  `claude logs/stop/kill` sign-out fix.** → ✅ **no action.** Cassy configures only a `statusLine` command
  (`config_gen.rs:608-611`) and none of those subcommands.

### 2.1.292 — hook-output escaping · stdio MCP protocol negotiation · Agent `effort`

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21292).

- **`<system-reminder>` tags written in a hook's output are now escaped before they reach Claude.** → ✅
  **no action (cosmetic).** Cassy hand-wraps its own hook context in those tags at three sites:
  the PostToolUse ripple check (`cas-cli/src/hooks/handlers/handlers_middle/post_tool.rs:820-821`), the
  UserPromptSubmit auto-detected preference notice (`prompt_capture.rs:250`) and the Stop notices
  (`session_stop/stop_flow.rs:761`). The host already frames hook context itself, so the wrapper is
  redundant and now arrives as literal escaped text. Low severity, and the exact escape form was not exercised live (unverified), so no task is filed.
- **Local (stdio) MCP servers negotiate protocol 2026-07-28 by default (`MCP_PROTOCOL_NEGOTIATION=legacy`
  opts out); servers that ignore the newer check are remembered for 7 days after one slow connect; the
  first `-p`/SDK turn no longer waits for HTTP/SSE `resources/list`; an MCP tool name over 128 characters
  now drops only that tool.** → 🟢 **already covered.** `cas serve` pins its negotiated revision at
  2025-03-26 (`server_handler.rs:32`, `156-157`) so the host takes the standard downgrade, and the longest
  cas tool name is `mcp__cas__verification` (`config_gen.rs:662`). A slow first connect was not measured
  (unverified).
- **The Agent tool gains an `effort` parameter; subagent definitions with `permissionMode: auto` no longer
  enter auto mode when it is unavailable; "instruction file not loaded" lines stay current after `/cd`.**
  → ✅ **no action.** Cassy's verifier dispatch and agent definitions set neither effort nor
  `permissionMode`, and no measured quality or cost gap argues for tuning the verifier's effort.

### 2.1.291 — cloud permission-prompt regression fix

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21291).

- **Repairs a 2.1.290 regression where cloud sessions could drop answers to permission prompts.**
  → ⏭ **n/a.** Cloud-session only; Cassy launches local panes (`crates/cas-pty/src/pty.rs::PtyConfig::claude`).

### 2.1.290 — permission/hook hardening · background-session recovery · headless fixes

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21290).

- **Permission rules and safety checks now apply to a tool call after a PreToolUse hook rewrote its
  input; plugin hooks gain `agentId`; `TeammateIdle` no longer fires from an in-process teammate's
  subagents.** → ✅ **no action.** Cassy's PreToolUse hook only allows or denies: nothing outside the
  hook-output type definition (`crates/cas-core/src/hooks/types.rs:818`) builds an `updatedInput`
  reply, and `config_gen.rs` registers no `TeammateIdle` or plugin-mod hook.
- **`CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC` now also skips the startup connection warm-up;
  background commands and daemon workers stop sending telemetry behind a gateway.** → 🟢 **direct
  win.** Cassy sets that variable for every worker pane (`crates/cas-pty/src/pty.rs:2368-2377`), so
  worker start-up makes one fewer outbound call.
- **Read-only Bash checks tighten (`rg`/`git grep` wildcards, zsh variable names, more `ps` forms,
  `pyright`), sandboxed Monitor commands follow permission rules, background workers no longer
  honor `--allow-dangerously-skip-permissions` without consent.** → ✅ **no action.** These change
  only commands that would otherwise be auto-approved or asked about; factory panes already run with
  `--permission-mode bypassPermissions` (`pty.rs:1424-1427`) behind Cassy's PreToolUse jail.
- **Claude in Chrome can no longer be enabled from a project's settings files; use `--chrome`,
  `/chrome` or user settings.** → ✅ **no action.** Cassy enables it on the command line
  (`pty.rs:1410-1412`, `cas-cli/src/cli/claude.rs:429-440`), not through project settings.
- **`claude -p`/SDK fixes (`--json-schema` exit code, `--include-partial-messages` streams, MCP startup
  behind a proxy), plan mode restored on `--continue`, a subdirectory `AGENTS.md` attached when
  @-mentioned, symlinked CLAUDE.md/AGENTS.md under the outside-directory read block.** → ✅ **no
  action.** `cas-claude` never passes `--json-schema` or `--include-partial-messages`
  (`crates/cas-claude/src/lib.rs:129-165`); `cas claude` relaunch via `--continue`
  (`cas-cli/src/cli/claude.rs:712`) rides the resume fix; Cassy's CLAUDE.md→`@AGENTS.md` import
  (`cas-cli/src/cli/init/docs_and_skill.rs:36`) is unchanged.

### 2.1.289 — plugin/mod and managed-MCP policy fixes

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21289).

- **Plugin hook/mod runtime additions (`agent.spawn`, one agent id across plugin hook events),
  managed MCP sign-in-tool description protection, `plugin list/eval/update` freshness.** → ⏭ **n/a.**
  Cassy ships no Claude plugin or mod; its hooks are `cas hook <Event>` command hooks
  (`cas-cli/src/cli/hook/config_gen.rs:298-585`).

### 2.1.288 — hook fail-closed · idle-prompt notifications · path-scoped rules on write

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21288).

- **PreToolUse and PermissionRequest hooks that fail to match, or whose tool input cannot be
  serialized, now block the call instead of being skipped.** → 🟢 **fail-closed win.** Cassy's
  worker jail and factory auto-approve rest on exactly these two hooks
  (`config_gen.rs:411-424`, `config_gen.rs:522-534`); a silently skipped hook was the unsafe shape.
- **`idle_prompt` notification hooks no longer fire while background agents are still running.**
  → 🟢 **direct win.** Cassy registers Notification with `permission_prompt|idle_prompt|auth_success`
  (`cas-cli/src/config/hooks.rs:529-535`) and turns `idle_prompt` into a "waiting for your input"
  webhook (`cas-cli/src/hooks/handlers/handlers_events/notifications.rs:165,180`); a supervisor
  with background subagents no longer pages as idle.
- **Path-scoped `.claude/rules` and nested CLAUDE.md files now load when Write or Edit creates or
  changes a file in their scope, not only on Read; `InstructionsLoaded` gains `agent_id`.** →
  🟢 **direct win.** Cassy projects proven rules into `.claude/rules/cas/` with a `paths:` filter
  (`cas-cli/src/sync/mod.rs:102,210-216`), so a path-scoped rule now reaches the model when it
  writes in scope. No `InstructionsLoaded` hook is registered.
- **A dangerous `rm` inside `bash -c`/`sh -c` now prompts under `bypassPermissions` or a shell allow
  rule.** → ✅ **no action.** Same watched shape as 2.1.208 and 2.1.281 (rm prompts deny after two
  minutes); no Cassy stall has been shown, and Cassy's `PermissionRequest` belt
  (`notifications.rs:4`) is the existing backstop.
- **Mid-response API timeouts continue from the partial response in non-interactive sessions and
  subagents; `--resume` stops dropping compaction-restored files and unsaved last responses.** →
  🟢 **host reliability win.** Covers the `cas claude --continue` relaunch (`cli/claude.rs:712`) and
  long factory turns.

### 2.1.287 — hook rewake loop · MCP deferral semantics · CLAUDE.md double-attach

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21287).

- **MCP server `alwaysLoad: false` now defers all of that server's tools behind tool search (a tool's
  own `_meta['anthropic/alwaysLoad']=false` already won, 2.1.285); `alwaysLoad: true` is the opt-out
  that skips deferral.** → 👀 **opportunity.** Cassy writes its Claude MCP entry as
  `{"command":"cas","args":["serve"]}` with no `alwaysLoad` (`config_gen.rs:707-713`), so the four
  core tools (`task`, `memory`, `search`, `coordination`) start deferred. The CLAUDE.md bootstrap
  line (`cas-cli/src/cli/init/docs_and_skill.rs:36`) exists to paper over that, and cas-e7c8
  (`docs_and_skill.rs:419-425`) recorded a worker that never got past the ToolSearch step.
  Action filed: cas-2c0f (measure first; always-loading costs context on every turn).
- **`asyncRewake` hooks stop re-waking Claude when their script is missing; "N hooks ran" no longer
  counts internal callbacks.** → ✅ **no action.** Cassy uses `async: true` only on SessionEnd,
  SubagentStop, PostToolUseFailure, PermissionDenied and Notification (`config_gen.rs:343,380,480,496,551`),
  never `asyncRewake`.
- **A folder's CLAUDE.md is no longer attached a second time after resume or compaction; large MCP
  results use less memory and smaller session files.** → 🟢 **host win.** Cassy instruction
  files (CLAUDE.md importing AGENTS.md) and `cas serve` tool results ride both fixes with no change.
- **Whole-tool Bash allow rules and allowing hooks now prompt for, not run, shell writes to the
  Anthropic profile store and host credentials file.** → ✅ **no action.** Cassy's profile
  launch and login run in the `cas` process (`cas-cli/src/cli/claude.rs:399-440`), not through a
  worker's Bash tool, so no factory command is expected to write those files.

### 2.1.286 — resume integrity · `--bare` redefinition · subagent hand-back fixes

Reviewed 2026-12-07. Source: [Anthropic's official changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21286).

- **`claude --resume`/`--continue` no longer lose every turn after a batch of parallel tool calls
  when the earlier session crashed; an object/number/boolean returned by a tool or hook no longer
  causes API 400s, including on resume.** → 🟢 **host reliability win.** `cas claude` relaunch uses
  `--continue` (`cas-cli/src/cli/claude.rs:712,768,923`) and Cassy hooks emit JSON objects.
- **`--bare` now connects only the MCP servers named on the command line, sends no system
  reminders and starts no background tasks.** → ✅ **no action.** `cas claude --bare` is Cassy's own
  launcher flag, consumed by clap (`cli/claude.rs:63-64`) and not forwarded; neither the factory
  spawn (`pty.rs:1406-1500`) nor `cas-claude` (`lib.rs:129-165`) passes Claude's `--bare`.
- **Foreground subagents regain the task-tracking tools, subagent hand-backs show the agent name,
  messages typed into a running subagent no longer appear twice, worktree-isolated subagents no
  longer load the project CLAUDE.md twice.** → 🟢 **host reliability win.** Cassy's `task-verifier`
  and worker-spawned subagents (`config_gen.rs:455-467`) benefit; no contract change.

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

Source gap closed 2026-12-07: changelog sections for 2.1.286–2.1.332 are triaged in the entries above
(task cas-2aec). None of this is a 3.63 dependency.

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
