# OpenCode Changelog Diary — Cassy Response Ledger

A living, **newest-first** ledger of OpenCode (`opencode`) releases and how Cassy should respond to
each. Sibling to `claude-code-changelog-diary.md`, `codex-changelog-diary.md`,
`grok-changelog-diary.md` and `antigravity-changelog-diary.md`.

**Cassy starts OpenCode 2.6.7 as a worker and as a supervisor.** The support was first built and
proven on 1.18.23, which this launch no longer runs. On 2.6.7 two models are proven: the hosted
`deepseek/deepseek-flash`, which is the default when none is named, and Qwen4 on this machine's own
server. A `factory` spawn refuses every other model.

OpenCode ships two lines. **2.x** is current. **1.x** still gets small fixes (latest 1.19.6) and
moves to 2.x only when the user chooses to.

## How to update

1. Confirm the binary: `opencode --version`. Upgrade with `opencode upgrade`.
2. List releases: `gh release list -R anomalyco/opencode --limit 40`. Ignore `cli-rs-*`,
   `process-daemon-*` and `pr-*` tags; they are other products or previews.
3. Read notes: `gh release view v<X.Y.Z> -R anomalyco/opencode --json body --jq .body`. The repo's
   `CHANGELOG.md` holds the same 2.x notes from 2.0.26 on, and is easier to search.
4. Verdict only what touches the [touchpoints](#cassy--opencode-touchpoints-what-a-release-can-break).
   Most items (Desktop, Web, GUI plugins, media generation, provider catalogs, Windows) do not.
5. Probe the install with `opencode --help`, `opencode mini --help` and `opencode run --help`. For a
   live run use an empty folder, isolated `XDG_*` folders, `--standalone`, a provider allowlist and
   `OPENCODE_DISABLE_FREE_MODELS=1`. **A plain `opencode` replaces a running background service of
   another version**, so never probe without `--standalone`.
6. Add a newest-first entry and an index row. File a Cassy task only when work is required.
7. Keep the **validated pin**, the **installed** version and the **latest** version honest.

**Verdict legend:** ✅ no action · 🟢 already covered · 👀 watch (touches a Cassy dependency, verify
on upgrade) · 🔧 Cassy must change · 🏗 EPIC · ⏭ n/a

## Version status

- **Cassy validated against:** **2.6.7**, for two models: `local-qwen4/qwen4-35b` at
  `http://127.0.0.1:5003/v1` (typed receipt `opencode-2.6.7-local-qwen4-2026-12-22`) and the hosted
  `deepseek/deepseek-flash` (`opencode-2.6.7-deepseek-flash-2026-12-23`). The 1.18.23 Token Plan
  receipt is history.
- **Other local models:** no receipt needed. Any model that a loopback server in OpenCode's settings
  lists now can start (`crates/cas-pty/src/opencode_local.rs`); the receipts gate hosted models only.
- **Default model:** `deepseek/deepseek-flash` at `high` (operator decision #4346734, 2026-12-24),
  recorded as `[defaults.opencode]` in `crates/cas-factory/policy/lane-registry.toml`. It applies
  when OpenCode is chosen without a model. No lane routes to OpenCode.
- **Not covered by either receipt:** the alert for a worker that goes quiet on a task, Commander's view
  of a session, a full context, and subagents.
- **Installed (Linux):** **2.6.7** (`~/.opencode/bin/opencode`), updated 2026-12-22.
- **Latest:** **2.6.7** (2026-12-22). Latest 1.x: 1.19.6 (2026-11-17).
- **Mac:** unknown; not checked.
- **Method:** all 47 GitHub release bodies from 1.18.23 to 2.6.7 were fetched. The 1.x notes were
  read. The 2.x notes, taken from `CHANGELOG.md` at tag `v2.6.7`, were swept by keyword for the
  touchpoints; the matching lines were read, not every line.
- **Not read:** 2.0.0 to 2.0.25, 2.0.31 and 2.1.1 have tags but no GitHub release and no
  `CHANGELOG.md` section, so what changed inside them is known only from the 2.x migration guide
  and the source. 2.0.26 to 2.1.4 have no GitHub release either and were swept from
  `CHANGELOG.md`. The Desktop, Web, SDK and `@opencode/ai` parts were skipped on purpose.

## What 2.0 broke

2.0.0 was tagged on 2026-09-11. Upstream lists three intended breaks: plugins, the server API, and
terminal settings (`tui.json` became `cli.json`). For Cassy the list is longer:

- `--model` and `--agent` are gone from the top-level command.
- One shared background service per user is the default. It, not the client, reads
  `OPENCODE_CONFIG_CONTENT` and starts plugins and MCP servers.
- 1.x plugins do not run at all.
- MCP tools sit behind a script tool (`execute`) unless the server sets `codemode: false`.
- Ctrl+C quits the TUI while a tool runs. On 1.18.23 it stopped the tool and kept the TUI.
- `opencode export` became `opencode session export`.
- Tool names changed: `bash` is `shell`, `task` is `subagent`.
- Folders outside the project are allowed unless a rule says otherwise.
- `variant`, `prompt`, `permission` and `enabled` have new native names, but the old ones Cassy
  writes are still translated.

## Cassy ↔ OpenCode touchpoints (what a release can break)

- **Launch:** `PtyConfig::opencode` (`crates/cas-pty/src/pty.rs`): flags, `OPENCODE_CONFIG_CONTENT`,
  startup prompt, provider entries.
- **Role projection and plugin:** `crates/cas-mux/src/opencode.rs`: role agents, permissions, MCP
  entry, session state file. The plugin is `crates/cas-mux/src/opencode_plugin/index.mjs`.
- **Input and cancel:** `crates/cas-mux/src/backend/opencode.rs`: capabilities, paste framing,
  cancel byte, tool prefix `cas_`.
- **Liveness and transcript:** the plugin, `crates/cas-mux/src/opencode_plugin/index.mjs`, writes
  `<session>.json` (current state) and `<session>.jsonl` (transcript) under `.cas/opencode/sessions`.
  It reads the events `session.inbox.enqueued`, `delivered` and `cancelled`, `session.execution.*`,
  `session.step.started` and `ended`, `session.text.ended` and `session.compaction.ended`. Readers:
  `crates/cas-observe/src/opencode_liveness.rs` and `harness_observation.rs`.
- **Session export for debugging:** `crates/cas-mcp-server/src/tools/service/opencode_liveness.rs`.
- **Commander commands:** the composer box and `/compact`, `/exit` in
  `crates/cas-factory-runtime/src/factory/daemon/runtime/supervisor_commands.rs`.
- **Account folders:** `crates/cas-pty/src/opencode.rs` (four XDG roots).
- **Routes and policy:** `crates/cas-delivery/src/opencode_preflight.rs`,
  `crates/cas-factory/policy/lane-registry.toml`, and the receipt in `crates/cas-pty/conformance/`.

## Gap table: what Cassy relies on, against 2.6.7

"Live" means run on 2026-12-22 against the installed 2.6.7 in empty scratch folders, with a
scripted stand-in model and a stand-in `cas` MCP server, isolated XDG folders and `--standalone`.
"Source" means the `v2.6.7` tag (`e78283a2217c`). "Docs" means the 2.x docs in that tag.

| Cassy relies on | What 2.6.7 does | Checked | Change needed |
| --- | --- | --- | --- |
| Launch flags `<dir> --model --agent --prompt --auto` (`pty.rs:1777-1788`) | Top level has no `--model` or `--agent` and exits "Unrecognized flag". `<dir>`, `--auto`, `--prompt`, `--session`, `--standalone` and `--server` exist. `opencode mini` and `run` keep `--model` and `--agent`; `mini` has no `--auto`. | Live, help | **Done.** `<dir> --standalone --auto --session ses_…`. `cas factory doctor` and every spawn run these flags against the installed binary; it names a flag it does not know before it starts anything. |
| Choosing the agent | `default_agent` in the inline config selects it for a typed prompt. | Live, 4 of 4 | **Done.** |
| Choosing model and effort | The V1 `model` + `variant` pair and the native `provider/model#variant` both work; `xhigh` reached the model as `reasoning_effort: xhigh`. A variant the operator picked in the TUI is kept in `state/model.json` and is preferred over the agent's (source: `tui/src/context/local.tsx`, `preferredSelection`). The top-level `model` drops any `#variant` (docs). | Live; source; docs | **Done** for both: each agent has its own state folder. An effort the model does not have is dropped without a word, and `opencode models` lists no efforts, so Cassy cannot check it. |
| `OPENCODE_CONFIG_CONTENT` | Still read, and the V1 keys Cassy writes (`agent`, `mcp`, `provider`, `permission`) are translated in memory. It is read by the **server process**, so a client that joins the background service has its value ignored. | Live | `--standalone` is required. Moving to native keys is optional except for `plugins` and `codemode`. |
| Startup prompt through `--prompt` | **Unsafe.** The TUI sends it about 0.3 s after start, before it has the configured agents. The turn ran as the built-in `build` agent, with no Cassy role prompt, in 50 of 51 launches with `default_agent` set. Upstream says so itself: since 2.4.0 the agent and model lists "can be empty or partial" right after start. Creating the session with the right agent first did not help: the TUI switched it back to `build`. With `build` disabled, the prompt was never sent (22 of 22). | Live | **Done.** The daemon types it once `Cassy-Worker` shows in the footer and Cassy's tools are listed. |
| Falling back to another model | When the first prompt beats the config, the model falls back to whatever is listed. One launch picked OpenCode's **free hosted DeepSeek model** and sent the prompt there. | Live | **Done.** The allowlist alone is not enough: a wrong model name on an allowed provider ran another model of that provider, and a `policies` entry in the user's or project's config beat ours. Cassy lists the models first, refuses a model that is not there, and disables every other one listed. |
| Later messages: raw text, then Enter | Works in the TUI: 1,500 characters, embedded newlines, and a bracketed paste each arrived as one message. Typing 0.5 s after start was lost (3 of 3); from 1 s it worked (9 of 9) on this warm machine. | Live | **Done.** Waits for the agent name on screen. A 33-line prompt written raw in one go arrived exactly. |
| Message while a turn runs | Queued as `steer` and delivered after the running tool, before the next model step. | Live | None. |
| Cancel byte `0x03` (`backend/opencode.rs`) | **Ctrl+C now quits the TUI**, even while a tool runs. Cancel is Esc twice within 5 s, as separate keypresses: the first only arms it, and `1b 1b` in one write did nothing. After a cancel the tool process was gone and the next message arrived intact. In `mini`, Esc Esc also cancels and one Ctrl+C asks for a second press to exit. | Live, source | **Done:** Esc, then `.` and Esc, then Esc, 50 ms apart, then Backspace: 23 of 23 cancels. With an empty composer, a cancel before the model has answered puts the old prompt back there a moment later, on top of the next message; the `.` prevents that. The third Esc covers the first one's arm expiring in between. |
| `--auto` and explicit deny | `--auto` approves asks only; explicit denies held for an outside read and for a skill. But `external_directory: deny` did not stop `cat /etc/hostname` in the shell tool. | Live | Keep the denies; do not treat them as a sandbox. Cassy's guards judge what a shell command writes. 1.x was not re-tested on the shell case. Denying tools by name leaves `opencode_worktree_remove`, which asks as `edit`, so workers have the built-in plugins for subagents, sessions, worktrees and automations turned off by id. |
| Default for outside folders | Allowed by default in 2.x (1.x asked). | Docs | None while Cassy sends an explicit rule. |
| Background service | A plain `opencode` joins one shared service per user. Two workers through one (private, isolated) service: the second ran with the **first worker's role prompt and Cassy identity**, and its own MCP server never started. A client of another version also replaces the running service (source: `mismatch: "replace"`). | Live, source | **Done** for the launch, `models` and `session export`. |
| Two workers at once | Two `--standalone` workers kept their own prompt, plugin and MCP identity. They share one SQLite file in the data folder: a first-ever simultaneous start on an empty folder killed one of the two (3 of 3); once the database existed, 2 and 6 at once all started. | Live | **Done:** `OPENCODE_DB` per agent. |
| Killing the pane | The private server exits when its parent goes away; none were left behind. | Live | None. |
| Session id minted by OpenCode | `--session <id>` now creates that id if it is missing. It must start with `ses`; `opencode-worker-…` is refused. | Live | **Done.** |
| Lifecycle plugin file (`cassy-opencode-plugin.mjs`) | **Never loads.** A configured path must be a folder (the file is skipped with a log warning); in a folder it still fails: "Plugin must export a default definition with an id". | Live | **Done:** ported, and it records and blocks live on 2.6.7. |
| Plugin events `session.status`, `session.idle` | The run lifecycle is `session.execution.started`, `.succeeded`, `.failed`, `.interrupted`, with `session.tool.called/.success/.failed`. No `session.idle` or `session.status` was seen. `session.created` still fires. The payload is `event.data`, not `event.properties`. By the docs, events cover every session on that server, not only the worker's. | Live; docs | **Done.** The launcher must set `CAS_OPENCODE_SESSION_ID` to the `--session` id; the plugin follows only that session. |
| Plugin tool hooks | `ctx.tool.hook("execute.before" / "execute.after")` with one event: `tool`, `sessionID`, `agent`, `id`, `input`; after adds `status`, `result` or `error`. Throwing in `before` still blocks the tool. | Live | **Done.** The Slack rule also stops a call made inside an `execute` script (live). |
| MCP `cas` server and the `cas_` prefix | The V1 entry still connects and inherits the environment, but its tools are hidden behind the `execute` script tool (Code Mode). With `codemode: false` the model sees `cas_task` and `cas_coordination` directly. The first request waits at most 2 s for a slow server (docs). | Live; docs | **Done.** |
| Skills | `.opencode/skills`, `.claude/skills` and `.agents/skills` load from the worktree **and every parent folder** (`.agents/skills` is from the docs). Cassy's deny-all plus allow list still hides the rest. The `skill` tool takes `id`. | Live | **Done.** In a real worktree a worker lists its eight role skills once each and `cas-worker` comes from the main checkout's `.opencode/skills`, in OpenCode's spelling. A supervisor lists every skill once. |
| `AGENTS.md` | The worktree file and the global `~/.config/opencode/AGENTS.md` load. A `CLAUDE.md` beside an `AGENTS.md` is ignored, and an `@file` import is not expanded. Under the home folder, every parent's guidance up to home also loads (`CLAUDE.md` where a folder has no `AGENTS.md`), so a worktree got the main checkout's copy on top of its own. | Live | **Done.** Cassy's plugin drops the main checkout's copy when the worktree has its own. Workers keep the operator's global file and the parent folders', as Claude workers do. |
| Built-in helpers | `subagent`, and through `execute` also session, worktree and automation tools, are on by default. | Live | **Done** for workers: no `subagent`, sessions, worktrees or automations. A supervisor keeps them all, `subagent` with OpenCode's own `explore` and `general`. |
| Transcript through `opencode export <id>` (`opencode_liveness.rs`) | Removed; exits 1. It is `opencode session export <id>`, which took 0.46 s with `--standalone`. | Live | **Done.** Every field read is checked against a real 2.6.7 export. A worker with its own `OPENCODE_DB` is exported from that database. |
| Liveness state file | Written only by the plugin, so nothing is written today and Cassy sees only that the process is alive. | Follows from the plugin row | **Done** with the plugin port. When the file is missing, Cassy reports the reason from OpenCode's log. |
| Account folders (four XDG roots) | All four are honored. Sign-ins now live in the database and a new one imports `auth.json` from the data folder. So `OPENCODE_DB` alone separates workers and keeps a key held in `auth.json` (checked with a fake key). A key added later with `auth login` is only in the data folder's own database, so new workers don't see it. **Every worker's database therefore holds a copy of the user's OpenCode logins**: `.cas/opencode/agents/<name>/<profile>/opencode.db`, mode 600 in a folder others can list. Nothing deletes it when the worker is retired (source: only `pty.rs` names that folder). | Live | **Done** for the database and the state folder. Cassy's own model listing uses a new database each time and deletes it. Limit: workers' databases stay. The config, data and cache folders are the user's own. |
| Where a hosted login goes | A project's `opencode.json` can move a provider's address, and the user's key goes with the request. An address in the launch's own settings wins on the provider and the model, but a project's address on the chosen effort variant still beat it. | Live, two stand-ins and a made-up key | **Done** for DeepSeek: Cassy pins the address in all three places. |
| DeepSeek login readiness | OpenCode 2.6.7 lists DeepSeek models when project settings enable the provider, even without credentials. | Live, isolated home and a made-up key | Cassy checks the connection metadata from `opencode auth list` using a temporary database. Older model listings may have left a copy of the user's logins in `~/.cas/opencode/agents/model-list/opencode.db`. |
| Where a model runs | A provider's address is `settings.baseURL`; a model may carry its own, and that one wins. `opencode debug config` lists every source in order, starts no MCP server and answers in 0.3 s. | Live | **Done.** Cassy reads the address there, before queueing and again at launch in the worker's own folder, and takes a `local-` model only when it is on this machine. |
| Home Gateway | Not used. The gateway carries Claude, Codex, Antigravity and Grok only (`GATEWAY_CLIENTS` in `crates/cas-mux/src/gateway.rs`). OpenCode calls its model's provider itself, with the user's own login or a server on this machine. | Source, Cassy | None. Doctor never counts OpenCode as covered by the gateway (`GatewayReadiness::covers` in `cas-cli/src/cli/factory/doctor.rs`). With the gateway on, the hub still starts an OpenCode supervisor on its own route, and that supervisor's Claude, Codex, Antigravity and Grok workers still use the gateway (`own_route` in `crates/cas-hub/src/server/launch.rs`). |
| Context reset | `/new` started a new session in the same pane, with a new id. | Live | **Done:** `clear_context` on a named worker recycles it, as for Codex. A supervisor cannot be recycled, so its reset is still refused. |
| A full context | OpenCode compacts by itself near the limit and goes on. In a 40k window a worker kept its session and its role prompt through two compactions. | Live | None. |
| A worker that dies | A killed worker shows as not live, and its task stays its own. `clear_context` gives a running worker a new session with the same task and a resume brief; it refuses a dead one, whatever the harness. A dead worker comes back through `spawn_workers`, whose code has no branch for OpenCode. | Live; the respawn is source only | Limit: `spawn_workers` takes only a model with a passing live receipt, today `local-qwen4/qwen4-35b` or `deepseek/deepseek-flash`. |
| OpenCode's own processes | The TUI runs its engine as a child, `opencode serve --stdio`, which keeps `opencode-pty`. Cassy took them for background work, so an idle worker never counted as stalled. | Live | **Done:** they are not work. After three quiet minutes the worker got the nudge in its pane. |
| Listing models before a launch | `models --standalone` starts the configured MCP servers and plugins, so Cassy registered the agent under a process that then ended. | Live | **Done:** the listing runs without them. |
| Restarting a supervisor | OpenCode has no start hook, so nothing retired the supervisor that Reload Cassy replaced, and the new one was refused registration. | Live | **Done:** the daemon retires it. Reload Cassy is confirmed within 4 s. |
| Mouse wheel in the factory pane | PgUp and PgDn scroll the conversation and keep the draft. A wheel event at the column Cassy uses for Grok does nothing. | Live | **Done:** PgUp and PgDn. |
| Agent files | OpenCode checks its own agent format, and Claude agent files do not fit it, so Cassy installs none. | Source | None: review runs through the supervisor. |
| Transcript for Commander, delivery and the stalled alert | Conversations are only in OpenCode's database. The plugin's event stream carries every prompt, answer, turn end, interrupt and compaction; a 13-line paste arrived whole. | Live | **Done:** the plugin writes them, with each tool call's name and input, to its own transcript. Tool output is not recorded. |
| Commander's supervisor commands | `/compact`, `/exit`, `/timeline` and a typed `!` work. A **pasted** `!ls` goes to the model as a message, and Backspace right after `!` leaves shell mode, so Cassy types `!` and pastes the line. A line ending in `@word` opens the mention list, which swallows Enter; Cassy adds a space. `/clear` opens another session, which the plugin does not follow. | Live, with a stand-in model that does not act on the Finish and Standby skills | **Done** for Compact, Finish, Standby, Exit, Rewind, Shell and Reload Cassy, which restarts the supervisor as for Codex. Usage shows the session's context. Limits: [Clear and Model](#commanders-commands). |
| Typing `/clear` or `/new` in the pane | The pane moves to a session Cassy does not know. | Follows from the plugin's own-session rule | Limit: Cassy shows that worker as idle until it is recycled. |
| Turns and token use in the quality ledger | `session.step.ended` carries tokens, with cached input and reasoning apart from the rest. | Live | **Done** (cas-4af23e24): the plugin writes them to its transcript as `step_usage`, and `quality_turns.rs` reads them. |
| Starting a supervisor from Commander | The operator picks the model on the launch sheet; there is no default. | Live | **Done** (cas-a7075bd3). A hosted model without a passing check, or a local one that is not loaded, is shown with the reason and can't be picked. |
| Model list in Commander | `opencode models --standalone` lists 30 models here in 0.7 s. | Live | **Done** (cas-a7075bd3) on the launch sheet, read fresh each time. A running supervisor has no list: see [Model](#commanders-commands). |
| Guards before a shell command or file tool | `shell` sends `command`, `workdir` and `background`; `read`, `write` and `edit` send `path`, with `oldString` in `edit`; `patch` sends `patchText`, replaces `write` and `edit` for GPT models, and accepts an indented file header. OpenCode renames `bash` to `shell` before the plugin sees the call. | Live, with a stand-in model | **Done:** the plugin sends these five to `cas hook PreToolUse`, as it already did for Slack calls, and the shared guards decide. A worker was refused a write to `.env`, writes outside its worktree and a push to `main`; its own commit and push worked, and a supervisor could commit and push `main`. No answer in 120 s, a crash or a missing `cas` refuses the call. An ordinary shell call takes 16 ms longer (median of 20, load 25). OpenCode's machines feature lets a path name a computer (`local:/path`, `gpu:~/x`); releases have it off, but a config or `OPENCODE_FLAGS` can turn it on, so the launch adds `-machines`, which wins. A `command` field added to a patch, write, edit or read call is dropped before the plugin sees it (`core/src/plugin/tool-input-repair.ts`); it stays only when a required field is missing, and OpenCode refuses that call itself. Limit: a warning that does not refuse is recorded but, as on Codex, the model does not see it. |
| Context usage | `session.step.ended` carries the tokens. The model's limit comes from the plugin's `model.list`, which is empty while plugins load and filled by the first step. | Live | **Done** (cas-a7075bd3): `worker_status` and Commander's Usage show the share left. Limit: Cassy recycles no OpenCode worker on it; OpenCode compacts by itself. |
| Independent review | OpenCode was the only harness Cassy did not ask a review for. | Source | **Done:** required for both roles. Claude, Codex or Antigravity reviews a delivery; an OpenCode supervisor records an epic's verdict itself. |

### Commander's commands

What a running OpenCode supervisor cannot offer, and the 2.6.7 behaviour behind it:

- **Clear.** `/clear` opens another session, which Cassy does not follow. Reload Cassy gives a fresh
  context.

**Model** picks among the local models loaded now, for this session only, and keeps the conversation.
`/models` opens a picker and takes no argument (`tui/src/app.tsx`,
`tui/src/component/dialog-model.tsx`), so nothing is typed: Cassy's plugin asks the model's own server
whether it is still loaded, calls `ctx.session.switchModel`, and reads the session back before it
answers. The launch turns every other model off, because OpenCode answers a missing model with another
one; a pick moves that one open place. OpenCode applies its config's model edits after the edits a
plugin registers at start, so the plugin registers its own at pick time and checks it every 10 seconds.
Read from the 2.6.7 source.

Usage shows how much of the model's context is left. OpenCode's own `/usage` covers its Console plan
only (`tui/src/component/usage.tsx`, `tui/src/util/usage-limits.ts`); live it showed "Sign in to
OpenCode Console", so Cassy does not type it.

Rewind opens `/timeline`. Its Revert restored a changed file, deleted a new one and put the message
back in the composer, live. OpenCode draws that dialog over a composer that still looks empty and
sends it every key, so Cassy holds messages and commands while one is open.

### Smallest launch that works

Run live on 2.6.7 in an empty scratch folder; the role prompt, model, effort and `cas` tools all
reached the model:

```bash
export OPENCODE_DISABLE_FREE_MODELS=1
export OPENCODE_CONFIG_CONTENT='{
  "default_agent": "cassy-worker",
  "agents": {"cassy-worker": {"mode": "primary", "system": "<role prompt>", "model": "<provider>/<model>#<effort>"}},
  "policies": [
    {"action": "provider.use", "resource": "*", "effect": "deny"},
    {"action": "provider.use", "resource": "<provider>", "effect": "allow"}
  ],
  "mcp": {"servers": {"cas": {"type": "local", "command": ["cas", "serve"], "codemode": false}}}
}'
opencode <dir> --standalone --auto
# wait until the agent name shows, then type the startup prompt and press Enter
```

The live run used a stand-in for `cas serve` and for the model. It also carried `permissions`, a
probe plugin and a `provider` entry for the stand-in model, which are left out above.

`opencode mini --standalone --agent cassy-worker --model <provider>/<model>#<effort> --prompt "<startup prompt>"`
also works in one step with the same environment, but it is a different, plainer screen that
Cassy has never been tested against.

## Models

The choice of model is recorded with the task, not here.

**Cassy must set the title model itself** (`agents.title.model`). A worker inherits the user's global
config, so a title model named there would receive the worker's first message, even when the worker
runs on a local model. This follows from how the config merges; it was not run.

### Free hosted models: never for project work

OpenCode lists these without any sign-in, and one probe fell back to the first of them. All accept
tool calls according to OpenCode's catalog. "Terms" is OpenCode's own published note.

| Model (`opencode/…`) | Context | Terms | Project work |
| --- | ---: | --- | --- |
| `deepseek-v4.1-flash-free` | 200k | Zero retention, no training | **Never** |
| `hy4-flash-free` | 1M | Zero retention, no training | **Never** |
| `subq-savant-1.4-free` | 4M | No training; requests kept and may be reviewed | **Never** |
| `muse-ember-1.1-free` | 1M | No training; kept 30 days | **Never** |
| `mimo-v2.6-flash-free` | 200k | "Collecting feedback"; no exception listed | **Never** |
| `big-pickle` | 200k | May be used to improve the model | **Never** |
| `flint-v1.1-free` | 262k | May be used to improve the model; kept 30 days | **Never** |
| `iceman-free` | 262k | Kept and used to improve the model | **Never** |
| `nemotron-3.5-lightning-free` | 262k | Trial only; logged; no confidential data | **Never** |
| `nemotron-3.5-super-vl-free` | 1M | Trial only; logged; no confidential data | **Never** |

## Proposed order of work

1. **Launch (done).** Own role, own database, the named model or a refusal with the reason.
2. **Cancel (done).** Esc in a sequence that leaves the composer clean.
3. **Plugin (done).** Port it to a 2.x folder plugin: session id, busy and idle, tool activity, and the Slack
   rule. This brings back liveness.
4. **Transcript (done).** Move to `session export --standalone` and check the JSON fields Cassy reads.
5. **Proof (done for the local Qwen4 and DeepSeek Flash).** The full worker matrix, two workers at once, on the installed
   2.6.7. Another model needs its own receipt. The operator chose DeepSeek Flash as the default.

## Index

| OpenCode version | Headline | Cassy verdict | Pointer |
| --- | --- | --- | --- |
| 2027-01-01 check | Messages to a busy supervisor, and reloads, on 2.7.0 (not a release) | 🔧 [#3056](https://github.com/Richards-LLC/cassy/issues/3056)–[#3059](https://github.com/Richards-LLC/cassy/issues/3059) | this doc |
| 2.6.7 | `run` no longer hangs on queued prompts · mini shell output fixes | ✅ | [release](https://github.com/anomalyco/opencode/releases/tag/v2.6.7) |
| 2.6.5–2.6.6 | Desktop and Web work | ⏭ | this doc |
| 2.6.4 | Shell tools get non-interactive defaults · long output cut in the middle | 👀 | [release](https://github.com/anomalyco/opencode/releases/tag/v2.6.4) |
| 2.6.0–2.6.3 | **Subagents nest two deep; agents can create sessions** · forward-only database | 👀 | [release](https://github.com/anomalyco/opencode/releases/tag/v2.6.0) |
| 2.5.0–2.5.1 | Remote MCP servers share one connection | ✅ | this doc |
| 2.4.4–2.4.6 | MCP tools survive dropped connections · required approvals hold under `--auto` · `-p` | 👀 | this doc |
| 2.4.0–2.4.3 | **Lists may be partial right after start** · automations · tool hooks gain `info` and `codemode` | 🔧 | [release](https://github.com/anomalyco/opencode/releases/tag/v2.4.0) |
| 2.3.0–2.3.2 | Subagents always run in the background · `CLAUDE.md` fallback returns | 👀 | [release](https://github.com/anomalyco/opencode/releases/tag/v2.3.0) |
| 2.2.0–2.2.7 | 2-second MCP wait · V1 `codemode` kept · first 2.x on the releases page | 🔧 | [release](https://github.com/anomalyco/opencode/releases/tag/v2.2.0) |
| 2.0.26–2.1.4 | `OPENCODE_DISABLE_FREE_MODELS` · free models shown by default · worktree tools | 🔧 | this doc |
| 2.0.0–2.0.25 | **The 2.x break** (no release notes) | 🏗 | [what 2.0 broke](#what-20-broke) |
| 1.19.0–1.19.6 | 1.x stays on 1.x; the move to 2.x is a choice | ✅ | [release](https://github.com/anomalyco/opencode/releases/tag/v1.19.0) |
| 1.18.24–1.18.35 | Provider fixes · five-minute stream timeouts · session headers | ✅ | this doc |
| 1.18.23 | **Seed floor:** the version Cassy validated | 🟢 | [release](https://github.com/anomalyco/opencode/releases/tag/v1.18.23) |

---

## Entries

All entries reviewed 2026-12-22. Dates are release dates.

### 2027-01-01 — messages to a busy supervisor, checked on installed 2.7.0 (not a release entry)

Full results, limits and sources: [the harness communication spike](../spikes/2027-01-01-harness-communication.md). Labels: **[M]** measured, **[D]** documented or read in source, **[I]** inferred. Releases after 2.6.7 are not
triaged here.

- **A message joins at the next step and never interrupts a tool or a generation.** **[D, M]** → ✅
- **On a local model, re-reading prompts costs more than writing:** 7,353 s against 5,210 s over 477 requests. Four slots
  share one 131,072-token cache with `--cache-ram 0`. **[M]** Parallel sessions probably push each other out **[I]**. → 🔧 fix the
  server's cache settings first (not tested yet), then measure again, #3059.
- **Over ACP a second `session/prompt` is refused, but `_session/steering` is accepted.** **[M]** It is also in 2.6.4 and
  2.6.7 **[D]**. → 🔧 #3057, before ACP becomes the default.
- **A shell call moves to the background after 120 s, or the model's own timeout of up to 600 s.** **[D]** A plugin can
  shorten that in `execute.before`; 15 s gave a real status answer in 6–9 s. **[M]** → 🔧 #3058.
- **The background parameter is `background`, not `run_in_background`.** **[D]** → 🔧 Cassy's guard text names the wrong one.
- **`POST /api/session/:id/background` frees a turn on demand** (0.02 s with a mock model). **[M]** → 🔧 #3058.
- **A Cassy reload or supervisor restart loses the conversation,** and a replaced `cas serve` has every call refused.
  **[M]** → 🔧 #3056.
- **OpenCode has its own list of thinking levels (variants).** **[D]** → 🔧
  [#3054](https://github.com/Richards-LLC/cassy/issues/3054), Commander does not offer them yet.

### 2.6.7 — `run` hang fix · mini output

Source: [`v2.6.7`](https://github.com/anomalyco/opencode/releases/tag/v2.6.7) (2026-12-22, latest and installed).

- `opencode run` no longer hangs on queued prompts. → ✅ Cassy does not use `run`.
- `opencode mini` keeps shell output visible and fixes duplicate lines. → ✅ unless `mini` is chosen
  as the worker screen.
- The gap table was measured on this version. → 🔧 see [order of work](#proposed-order-of-work).

### 2.6.5–2.6.6 — Desktop and Web

Sources: [`v2.6.6`](https://github.com/anomalyco/opencode/releases/tag/v2.6.6), [`v2.6.5`](https://github.com/anomalyco/opencode/releases/tag/v2.6.5) (2026-12-19 to 2026-12-20). → ⏭ nothing for Cassy.

### 2.6.4 — shell defaults · middle-cut output

Source: [`v2.6.4`](https://github.com/anomalyco/opencode/releases/tag/v2.6.4) (2026-12-18).

- Shell commands now run with `TERM=dumb`, `NO_COLOR=1`, `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=false`
  and `GIT_SEQUENCE_EDITOR=false`. → 👀 good for unattended work, but a `git` step that opens an
  editor now fails.
- Long tool output is cut in the middle, keeping both ends. → 👀 a refusal in the middle of long
  output can disappear.

### 2.6.0–2.6.3 — deeper subagents · agents can create sessions

Sources: [`v2.6.0`](https://github.com/anomalyco/opencode/releases/tag/v2.6.0), [`v2.6.1`](https://github.com/anomalyco/opencode/releases/tag/v2.6.1), [`v2.6.3`](https://github.com/anomalyco/opencode/releases/tag/v2.6.3) (2026-12-17).

- Subagents may start their own subagents, and `session.create` and `session.prompt` are on by
  default. → 👀 deny them for workers; Cassy cannot attribute that work.
- Database changes are forward-only. → 👀 going back to an older 2.x needs a fresh database.
- MCP tool descriptions are no longer cut at 2,048 characters. → ✅ helps the `cas` tools.

### 2.5.0–2.5.1 — shared remote MCP connections

Sources: [`v2.5.1`](https://github.com/anomalyco/opencode/releases/tag/v2.5.1), [`v2.5.0`](https://github.com/anomalyco/opencode/releases/tag/v2.5.0) (2026-12-09). Remote servers only; `cas serve` is
local and stays one per worker. → ✅

### 2.4.4–2.4.6 — MCP reconnects · required approvals

Sources: [`v2.4.6`](https://github.com/anomalyco/opencode/releases/tag/v2.4.6), [`v2.4.5`](https://github.com/anomalyco/opencode/releases/tag/v2.4.5), [`v2.4.4`](https://github.com/anomalyco/opencode/releases/tag/v2.4.4) (2026-12-03 to 2026-12-08).

- A dropped MCP server keeps its tools listed and reconnects on the next call. → 👀 `cas serve` can
  restart without the worker noticing; its session identity must survive that.
- With no default model, `run` and API clients use the most recent session's model. → 👀 another way
  to land on the wrong model; always name one.
- Approvals marked required are respected under `--auto`. → 👀 a worker can still stop on a question.
- `-p` is short for `--prompt`. → ✅

### 2.4.0–2.4.3 — partial lists after start · automations

Sources: [`v2.4.3`](https://github.com/anomalyco/opencode/releases/tag/v2.4.3), [`v2.4.2`](https://github.com/anomalyco/opencode/releases/tag/v2.4.2), [`v2.4.1`](https://github.com/anomalyco/opencode/releases/tag/v2.4.1), [`v2.4.0`](https://github.com/anomalyco/opencode/releases/tag/v2.4.0)
(2026-11-23 to 2026-11-29).

- Plugins load in the background again, so right after start "a list can be empty or partial". → 🔧
  this matches the startup-prompt failure in the gap table. Wait for readiness.
- Automations let an agent schedule prompts and commands. → 👀 deny for workers.
- Tool hooks receive `info`, and `codemode` when a script made the call. → 👀 use it in the plugin port.
- `run` and `mini` use the real working folder instead of `PWD` (2.4.3). → ✅ Cassy sets both.

### 2.3.0–2.3.2 — background subagents · `CLAUDE.md`

Sources: [`v2.3.2`](https://github.com/anomalyco/opencode/releases/tag/v2.3.2), [`v2.3.1`](https://github.com/anomalyco/opencode/releases/tag/v2.3.1), [`v2.3.0`](https://github.com/anomalyco/opencode/releases/tag/v2.3.0) (2026-11-13 to 2026-11-18).

- Subagents always run in the background and report later. → 👀 a session can go idle while its child
  still works; do not read idle as finished.
- `CLAUDE.md` is read again where there is no `AGENTS.md`. → ✅ this repository has both.
- A summary for compaction is written in the background by default. → 👀 it is an extra model call,
  which a one-request local server cannot run alongside the turn.

### 2.2.0–2.2.7 — MCP wait · `codemode` · first releases-page 2.x

Sources: [`v2.2.0`](https://github.com/anomalyco/opencode/releases/tag/v2.2.0) to [`v2.2.7`](https://github.com/anomalyco/opencode/releases/tag/v2.2.7) (2026-10-27 to 2026-11-10).

- A model call waits up to 2 seconds for MCP servers still connecting (2.2.6). → 👀 a slow
  `cas serve` start means the first turn has no `cas` tools.
- A V1 MCP entry keeps its `codemode` setting. → 🔧 Cassy can add `codemode: false` without moving to
  the native shape.
- Denying `execute` lists every MCP and built-in tool directly. → 👀 confirmed live: 13 tools became
  30, so prefer `codemode: false`.
- 2.2.0 waited for plugins before listing agents; 2.4.0 describes going back to not waiting. → 👀

### 2.0.26–2.1.4 — free models

Source: `CHANGELOG.md` at `v2.6.7` (2026-10-08 to 2026-10-23); no GitHub releases.

- Free hosted models are shown by default (2.1.0), and `OPENCODE_DISABLE_FREE_MODELS` hides them
  (2.1.2). → 🔧 set it on every launch, together with the allowlist.
- Agents gained worktree create, list and remove tools (2.0.27). → 👀 Cassy owns worktrees; deny them.

### 2.0.0–2.0.25 — the 2.x break

Source: tag `v2.0.0` (2026-09-11) and the migration guide at `v2.6.7`. No notes were published for
these versions. → 🏗 see [what 2.0 broke](#what-20-broke).

- `--session` accepted only an existing id in 2.0.0 and creates a missing one by 2.2.0 (source).

### 1.19.0–1.19.6 — staying on 1.x

Sources: [`v1.19.0`](https://github.com/anomalyco/opencode/releases/tag/v1.19.0) to [`v1.19.6`](https://github.com/anomalyco/opencode/releases/tag/v1.19.6) (2026-10-11 to 2026-11-17).

- 1.x never offers 2.x as an ordinary update; `opencode upgrade --major` or the `/update` offer does.
  → ✅ a machine still on 1.x stays there until someone chooses.
- Session sharing is gone (1.19.1). → ✅ not used.

### 1.18.24–1.18.35 — provider fixes

Sources: [`v1.18.24`](https://github.com/anomalyco/opencode/releases/tag/v1.18.24) to [`v1.18.35`](https://github.com/anomalyco/opencode/releases/tag/v1.18.35) (2026-08-28 to 2026-10-06).

- Header and stream timeouts default to five minutes (1.18.27). → ✅
- Model requests carry session identity headers (1.18.34). → ✅
- 1.x reads the 2.x config fields it supports (1.18.24), and accepts object plugin entrypoints
  (1.18.29, from the plugin migration guide). → ✅ one plugin could serve both lines if ever needed.

### 1.18.23 — seed floor

Source: [`v1.18.23`](https://github.com/anomalyco/opencode/releases/tag/v1.18.23) (2026-08-25). The version behind Cassy's receipt. → 🟢 for 1.18.23
only.
