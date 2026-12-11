# Ben's Cassy runbook (for Ben's Claude Code agent)

Reader: the Claude Code agent on Ben's machine (Benjamin Richards IV, Petra
Stella). Ben is the human at the keyboard. Daniel is the Cassy operator who
supplies keys and team access. Checked against Cassy 4.92.0.

Goal: a fresh Apple Silicon MacBook reaches a clean `cas doctor` with Cassy
Cloud, Violet, indexes and Commander working; then any further Mac or Linux
machine joins the same setup.

## How to run this runbook

- Work phase by phase, step by step. A step is done when its **Verify** command
  prints what **Expect** says. Do not start the next step before that.
- **Ben** marks a step only Ben can do (sudo password, GUI dialog, browser
  approval, an interactive prompt). Print the exact command or click path for
  Ben, wait for him to say it is done, then run the verify yourself.
- **Stop** names the condition where you stop and ask Daniel through Ben. Quote
  the full error text. Do not improvise around a Stop: these steps touch shared
  team state (Cloud membership, Violet, the tailnet) that a guess can break for
  others.
- Your Bash tool has no terminal for prompts. Pass the non-interactive flags
  given here; when a command still waits for input, it belongs to Ben.
- Never print, echo, log or paste a key value. Refer to keys by slot name. Keys
  arrive from Daniel in `~/Desktop/ben-keys.txt` (phase 5).
- After a step edits a shell startup file, run later commands through
  `zsh -lc '<command>'` (or ask Ben to restart Claude Code) so they see the new
  environment.

## Phase 0 — Ben bootstraps the Mac by hand (before the agent exists)

Ben runs these in Terminal.app. The agent cannot run them: they need a sudo
password or create the agent itself.

1. Confirm Apple Silicon: `uname -m` prints `arm64`. If it prints `x86_64`,
   **Stop**: Cassy publishes no Intel macOS build.
2. Install Homebrew. It installs the Xcode Command Line Tools on the way and
   asks for Ben's password:
   `/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"`
   then add it to login shells:
   `echo 'eval "$(/opt/homebrew/bin/brew shellenv)"' >> ~/.zprofile && eval "$(/opt/homebrew/bin/brew shellenv)"`
3. Install Claude Code with Anthropic's native installer, then sign in with
   Ben's own Claude account (subscription login in the browser):
   `curl -fsSL https://claude.ai/install.sh | bash`, then `claude`.
4. Save Daniel's keys file as `~/Desktop/ben-keys.txt` (phase 5), start
   Claude Code in `~`, and give it this file.

## Phase 1 — Verify the base Mac

1. **Run:** `uname -m && sw_vers -productVersion`
   **Expect:** `arm64` and a version of 14 or later. **Stop** on `x86_64`.
2. **Run:** `xcode-select -p && git --version && brew --version | head -1`
   **Expect:** a path (`/Library/Developer/CommandLineTools` or an Xcode path),
   `git version …`, `Homebrew …`. If `xcode-select -p` fails: **Ben** runs
   `xcode-select --install` and clicks Install; verify again.
3. **Run:** `claude --version`
   **Expect:** a version string. Done.
4. **Run:** `brew install gh jq`
   **Verify:** `gh --version | head -1 && jq --version`
5. **Ben** runs `gh auth login` (GitHub.com, HTTPS, browser) with the GitHub
   account that has access to the Richards-LLC repositories.
   **Verify:** `gh auth status` **Expect:** `Logged in to github.com account <ben's login>`.

## Phase 2 — Install Cassy

1. **Run:** `curl -fsSL https://raw.githubusercontent.com/Richards-LLC/cassy/main/scripts/cas-install.sh | CAS_WIRE_PATH=1 bash`
   Pipe to `bash`, never `sh`. `CAS_WIRE_PATH=1` adds a guarded
   `~/.local/bin` PATH line to `~/.zshenv` without a prompt. `.zshenv` (not
   `.zshrc`) matters: Claude Code starts `cas serve` from a non-interactive
   shell that reads only `.zshenv`.
   **Expect:** `Cassy installed successfully!` with `Version:` and
   `Location: /Users/<ben>/.local/bin/cas`. If it prints
   `Cassy is installed, but a new terminal cannot run \`cas\` yet.`, add
   `export PATH="$HOME/.local/bin:$PATH"` to `~/.zshenv` and re-verify.
2. **Verify:** `zsh -lc 'command -v cas && cas --version'`
   **Expect:** `/Users/<ben>/.local/bin/cas` and `cas 4.92.0 (…)` or newer.
3. **Verify the signature** (keeps macOS permissions across updates):
   `codesign -d -r- ~/.local/bin/cas 2>&1 | grep -o 'identifier "dev.cassy.cas"'`
   **Expect:** `identifier "dev.cassy.cas"`. If empty, the install continues
   to work; note it for Daniel. If running `cas` prints `Killed: 9`, rerun the
   installer once, then **Stop**.
4. **Run:** `cas update --user`
   Installs Cassy's built-in skills and agents into `~/.claude` (Claude Code
   created it in phase 0). **Expect:** exit 0.

## Phase 3 — Cassy Cloud sign-in and the Petra Stella team

Precondition: Daniel has added Ben's Cloud account (`BEN_CLOUD_EMAIL`) to the
`petra-stella` team. No command grants membership; only a team admin can.

1. **Run** (Bash timeout 600000 ms): `cas login`
   It prints a one-time code and opens the browser. Tell **Ben** to approve
   the code in the browser, signed in as `BEN_CLOUD_EMAIL`.
   On a machine without a browser use `cas login --no-browser` and give Ben
   the printed URL. Fallback only when Daniel supplied `CAS_CLOUD_TOKEN`; this
   keeps the value out of the command text (`cas login` reads
   `CAS_CLOUD_TOKEN` as its `--token`):
   `CAS_CLOUD_TOKEN="$(sed -n 's/^CAS_CLOUD_TOKEN=//p' ~/Desktop/ben-keys.txt)" cas login`
   **Verify:** `cas whoami` **Expect:** `Logged in as: <BEN_CLOUD_EMAIL>`.
   The login is machine-wide in `~/.cas/cloud.json`; every project inherits it.
2. **Run:** `cas cloud team default petra-stella`
   **Expect:** success naming the team. **Stop** if it says the team is not
   among cached memberships: Daniel has not added the account yet. After he
   does, rerun `cas login` to refresh memberships, then this step.
3. **Run:** `cas device register`
   Registers this machine with Cloud (the second machine is found this way).
   **Verify:** `cas device info` **Expect:** `Hostname:` this Mac, `OS: macos`,
   `Arch: aarch64`.

## Phase 4 — Violet (Slack through the hosted hub)

1. **Run:** `cas integrate violet`
   Uses the Cloud login; no admin token. Label defaults to the uppercased
   hostname (`BENS_MACBOOK_PRO` style); override with `--label BEN_MACBOOK`
   if the hostname is generic. Mints `VIOLET_SLACK_TOKEN_<LABEL>`, writes
   `~/.config/cas/credentials.env` (0600), adds the `~/.zprofile` source line,
   writes `~/.config/code-mode-mcp/config.toml`, registers the Violet MCP
   entries for Claude Code and Codex.
   **Expect** a final line `authenticated tools/list: N tool(s): …` that
   includes `violet_read` and `violet_post`.
   If it asks (hidden prompt) for the bypass: **Ben** pastes
   `VIOLET_VERCEL_BYPASS` from the keys file. If the slot is empty, **Stop**.
   **Stop** on HTTP `401`/`403` (Cloud account not authorized for the hub),
   `503 cloud_unavailable`, or `ambiguous_violet_credential`.
2. **Verify** the authenticated read in a fresh login shell:
   `zsh -lc 'cas violet read --channel cas-scratch --since "$(date -u -v-1d +%Y-%m-%dT%H:%M:%SZ)" --max-messages 1'`
   **Expect:** exit 0 with zero or one message. **Stop** on `not_in_channel`
   or a membership error: Daniel adds Ben's workspace access or the channel.
3. Restart Claude Code (**Ben**) so its `cas serve` and the Violet MCP entry
   inherit the new variables.

## Phase 5 — Keys

Daniel fills a keys template and sends it out of band. Ben saves it as
`~/Desktop/ben-keys.txt`. Format: `SLOT=value` per line; empty means skip.

1. **Verify:** `test -f ~/Desktop/ben-keys.txt && grep -c '=' ~/Desktop/ben-keys.txt`
   **Expect:** a count. If the file is missing, ask Ben whether Daniel sent
   one; without it, skip this phase (every slot here is optional).
2. Copy each non-empty optional provider slot (`GITHUB_TOKEN`,
   `GEMINI_API_KEY`, `OPENAI_API_KEY`, `EXA_API_KEY`, `NEON_API_KEY`,
   `VERCEL_TOKEN`) into `~/.config/cas/credentials.env` without printing it.
   Phase 4 created the file and its `~/.zprofile` source line. A value that
   contains a single quote breaks the quoting below: **Stop** and ask Daniel
   for a re-issued value.

   `mkdir -p ~/.config/cas && umask 077 && touch ~/.config/cas/credentials.env && chmod 600 ~/.config/cas/credentials.env`

   `grep -E '^(GITHUB_TOKEN|GEMINI_API_KEY|OPENAI_API_KEY|EXA_API_KEY|NEON_API_KEY|VERCEL_TOKEN)=.+' ~/Desktop/ben-keys.txt | while IFS='=' read -r k v; do grep -q "^export $k=" ~/.config/cas/credentials.env || printf "export %s='%s'\n" "$k" "$v" >> ~/.config/cas/credentials.env; done`

   **Verify:** `stat -f '%Lp %Su' ~/.config/cas/credentials.env && sed -E 's/=.*//' ~/.config/cas/credentials.env`
   **Expect:** `600 <ben>` and only `export NAME` lines (names, no values).
3. After phase 8 passes, delete the keys file: `rm -P ~/Desktop/ben-keys.txt`.

### Key locations

| Key | Purpose | Location | Mode | Supplied by | Verify |
| --- | --- | --- | --- | --- | --- |
| Claude login | Runs Claude Code and Cassy's Claude workers | Claude Code's own store (`~/.claude`; macOS Keychain) | managed by Claude | Ben's Claude account | `claude --version`; `cas claude --list-profiles` |
| Cassy Cloud session | Sync, team, devices, Violet minting, Commander pairing | `~/.cas/cloud.json`, written by `cas login` | 0600 | Ben's Cloud account; Daniel adds it to `petra-stella` | `cas whoami` |
| `CAS_CLOUD_TOKEN` | Non-browser login fallback only | Passed once to `cas login --token`; never stored in a shell file | n/a | Daniel | `cas whoami` |
| `VIOLET_SLACK_TOKEN_<LABEL>` | This machine's Violet bearer; one per machine | `~/.config/cas/credentials.env`, written by `cas integrate violet` | 0600 | Minted by Violet through Ben's Cloud login | `cas doctor` → `violet` row green |
| `VIOLET_VERCEL_BYPASS` | Shared edge secret in front of the Violet hub | same file | 0600 | Violet via Cloud; else Daniel | same |
| Credentials source line | Loads that file into login shells | `~/.zprofile`: `[ -f '…/credentials.env' ] && . '…/credentials.env'` | n/a | `cas integrate violet` | `grep credentials.env ~/.zprofile` |
| GitHub | Clone, PRs, `gh`; GitHub MCP in `.mcp.json` | `gh` keychain login; optional `GITHUB_TOKEN` in credentials.env | 0600 | Ben (login); Daniel (token) | `gh auth status` |
| `GEMINI_API_KEY` | Image generation (Nano Banana) | credentials.env | 0600 | Daniel | `zsh -lc 'test -n "$GEMINI_API_KEY" && echo set'` |
| `OPENAI_API_KEY` | Factory session summaries | credentials.env | 0600 | Daniel | same pattern |
| `EXA_API_KEY` | Exa web search | credentials.env | 0600 | Daniel | `cas limits` shows `exa` without `auth-needed` |
| `NEON_API_KEY`, `VERCEL_TOKEN` | `cas integrate neon` / `vercel` per project | credentials.env | 0600 | Daniel | same pattern |
| Tailscale | Commander reaches the hub over the tailnet | Tailscale app sign-in | managed | Ben's account on `BEN_TAILNET` | `tailscale status` |
| Device identity | This machine's Cloud device record | `~/.config/cas/device.json` | user | `cas device register` | `cas device info` |
| Hub identity | Commander pairing identity | `~/.cas/hub/` | user | `cas hub` | `cas hub status` |
| macOS signing | Stable code signature across updates | `~/.cas/macos-signing` (own keychain, generated password) | user | installer / `cas update` | phase 2 step 3 |

Do not set `ANTHROPIC_API_KEY`. Cassy removes inherited provider keys when it
launches a chosen Claude profile, and an ambient key would bill the API instead
of Ben's subscription. Never copy `cloud.json`, `credentials.env`,
`device.json`, `~/.cas/hub/` or `~/.cas/macos-signing` to another machine; each
machine gets its own.

## Phase 6 — First project, MCP and indexes

1. **Run:**
   `mkdir -p ~/code && cd ~/code && git clone "$(sed -n 's/^BEN_FIRST_REPO_URL=//p' ~/Desktop/ben-keys.txt)"`,
   then `cd ~/code/<repo>`. If the slot is empty, ask Ben which repository.
   Never run project steps in `~`: `cas init` refuses the home directory.
2. **Run:** `cas setup --yes --project ~/code/<repo>`
   Idempotent; runs Environment, Cloud login + team, Machine pairing, Hub
   service, First project. **Expect** the `Setup status` table with step 6
   `Final status  ok  cas setup  All requested setup steps completed or were
   already configured.` Any `action-needed` row names its command: run it,
   then rerun `cas setup --yes --project ~/code/<repo>`.
3. **Verify** MCP wiring: `cat ~/code/<repo>/.mcp.json | jq '.mcpServers.cas'`
   **Expect:** `{"command": "cas", "args": ["serve"]}` (key order may differ).
   **Ben** restarts Claude Code in `~/code/<repo>` and runs `/mcp`: `cas`
   connected. If disconnected, the PATH line is missing from `~/.zshenv`
   (phase 2).
4. **Verify** team scope: `cas cloud team show`
   **Expect:** `Team slug:    petra-stella (…)` and a `Project slug:`. Then
   `cas cloud sync` exits 0.
5. **Build the code index:** `cas index code`
   **Expect:** `Indexed N file(s), M symbol(s) in …s` and
   `Index now holds N file(s) and M symbol(s).` with N > 0.
6. **Build the git-history index** (Bash timeout 600000 ms):
   `cas history backfill`, then **verify** `cas history status`
   **Expect:** `backfill        complete` and `lag             0 commit(s) behind HEAD`.
7. Optional, costs model calls: `cas knowledge build --dry-run` reports what
   would be distilled; run `cas knowledge build` only if Ben wants the
   knowledge wiki. **Verify:** `cas knowledge status`.
8. The memory/task search index needs no build: it updates on write.
   `cas doctor --fix` repairs it if doctor reports it stale.

## Phase 7 — Commander hub service (macOS launchd)

1. **Ben** installs the Tailscale standalone app from
   <https://tailscale.com/download/mac>, opens it, and signs in to
   `BEN_TAILNET`. **Verify:** `/Applications/Tailscale.app/Contents/MacOS/Tailscale status | head -3`
   **Expect:** this Mac listed with a `100.x` address. **Stop** if Ben does not
   know which tailnet: Daniel decides.
   Tailnet requirements (MagicDNS and HTTPS certificates on) are Daniel's; see
   [Commander fleet setup](../commander-fleet-runbook.md).
2. **Run:** `cas hub service install`
   Installs a user LaunchAgent (`dev.cas.commander-hub`) that starts at login
   and requests Tailscale Serve. `cas setup` in phase 6 may have done this
   already; rerunning is safe.
3. **Verify:** `cas hub status`
   **Expect:** `Cassy hub: pid N is running and ready` and
   `Tailscale Serve: OK - …`. On `Tailscale Serve: WARN - unavailable; hub
   remains loopback-only`, check step 1, then `cas hub restart`.
   On `not answering`, run `cas hub restart --force`.
4. **Pair Commander.** **Ben** opens <https://hub.petrastella.io/commander/> in
   Chrome, allows **Local network access** in the site settings, clicks
   **Pair a machine**, and creates a code. The agent runs
   `cas hub authorize <CODE>` (Ben reads you the eight-character code;
   it expires in 10 minutes). Add `--yes` only after Ben confirms the origin
   shown is `https://hub.petrastella.io`.
   **Verify:** the Mac appears in Commander's machine list.

## Phase 8 — `cas doctor` to zero failures

`cas doctor` exits 0 even with errors, so read its result, not the exit code.
Plain `cas doctor` folds every host check into one `host` row; `--host` lists
them.

1. **Run** in `~/code/<repo>`:
   `cas doctor --json | jq -r '.[] | select(.status=="error" or .status=="warning") | "\(.status)\t\(.name)\t\(.remediation // .message)"'`
   and the same with `cas doctor --host --json`.
2. Fix each row with the table below, then rerun step 1. `cas doctor --fix`
   applies the safe repairs and previews the rest; add `--yes` only for a row
   the table says `--fix --yes` for.
3. **Expect:** zero `error` rows from both commands, and every remaining
   `warning` is one the table marks **Accept**. The human summary line then
   reads `N ok · W warnings · 0 errors · …`. **Stop** on any `error` row the
   table does not cover, quoting its name and message.

| Doctor row | Typical fresh-machine cause | Fix |
| --- | --- | --- |
| `cas directory` (error) | Doctor run outside an initialized project | `cd ~/code/<repo>`; `cas setup --yes --project ~/code/<repo>` (or `cas doctor --fix`) |
| `host` (warning) | A host check has a finding | `cas doctor --host`, fix those rows below |
| `host proxy` / `violet` | Violet not registered, or registered but the credentials are not in this shell | Phase 4; then run doctor through `zsh -lc 'cas doctor'` so `~/.zprofile` loads `credentials.env` |
| `hub service` (error) | Service installed but inactive | `cas hub restart` |
| `hub transport` (error) | Hub wedged or Tailscale Serve unavailable | `cas hub restart --force`; then `cas hub restart --tailscale-serve` after Tailscale is signed in (phase 7) |
| `hub audit log` (error) | Audit file not writable | Make the named file a regular 0600 file Ben owns; **Stop** if it persists |
| `hub launch claude` | Claude Code installed but not signed in | **Ben** runs `claude` and signs in |
| `host install parity`, `host duplicate skills` | Built-ins in `~/.claude` differ from this release | `cas update --user` |
| `host user skills` | Retired Cassy-managed skills remain | `cas doctor --fix --yes` (removes only `managed_by: cas` copies) |
| `account links` | Account folders drifted from the shared base | `cas doctor --fix`, then `--fix --yes` |
| `known repos`, `registered project roots` | A registered project path moved or was deleted | `cas doctor --fix`, or `cas known-repos forget <path>` |
| `GitHub origin` | `gh` missing or not signed in | `brew install gh`; **Ben** runs `gh auth login` |
| `issue repositories` | `issues.repo` not set explicitly (always warns after init) | `cas config set issues.repo <owner/repo>` using the repo's GitHub origin |
| `search index` | No search has run yet | `cas doctor --fix` rebuilds it |
| `legacy search index`, `code index copies`, `tasks` | Old index roots or dangling task rows | `cas doctor --fix` |
| `symbol index` | Source not indexed, or `code.enabled` false | `cas index code`; if disabled, `cas config set code.enabled true` first |
| `code history index` | Never indexed | `cas history backfill` |
| `embedding drain` | Items queued while not signed in | Phase 3 login; then `cas history embed --retry-quarantined` if it names quarantined units |
| `schema` | Pending migrations | `cas update --schema-only` |
| `managed file drift` | Generated `.claude`/`.cas` files out of date | `cas update` |
| `mcp config` | `.mcp.json` missing the `cas serve` entry | `cas init --yes` in the project |
| `configuration` | `config.toml` does not load | `cas doctor --fix --yes` (keeps a backup) |
| `cloud pull freshness` | Signed in, never pulled | `cas cloud sync` |
| `cloud sync queue` | Pushes pending or rejected | `cas cloud queue --retry`, then `cas cloud push`; **Stop** on rejections |
| `language server typescript-language-server` / `pyright-langserver` | TS or Python repo without the server or Claude plugin | Run the `npm install -g …` and `claude plugin install …` commands doctor prints (needs `brew install node`) |
| `provisioned MCP chrome-devtools` | Registered, but Node or Chrome missing | `brew install node`; install Chrome stable |
| `journey registry` | Repo has no QA journey registry | **Accept**. `cas qa journeys --seed` writes files into Ben's repo; run it only when the repo owner wants a registry |
| `Git hooks path` | `core.hooksPath` points to a missing folder | Run the `git config` commands doctor prints |
| `GitHub API budget`, `Cassy footprint`, `delivery retries`, `backlog hygiene`, `rules` | Transient or workload findings | **Accept** on a fresh machine; recheck after an hour |
| Anything with `cross-project`, `foreign`, `canonical id collision` or `cloud identity` in the name | Shared Cloud data scope | **Stop**: these change team data |

## Phase 9 — Add another machine

Every machine gets its own install, Cloud login, device record, Violet bearer
and hub. Never copy credential files between machines.

### Another Mac

1. Run phases 0–2 on the new Mac.
2. Phase 3 with the same Cloud account: `cas login`, `cas cloud team default
   petra-stella`, `cas device register`.
3. Phase 4: `cas integrate violet --label <NEW_LABEL>` with a label distinct
   from the first Mac (for example `BEN_MINI`). Never reuse the first Mac's
   bearer.
4. Phase 5 step 2 if this Mac needs the optional provider keys (Daniel sends a
   fresh keys file; delete it afterwards).
5. Phases 6–8 for each project on this Mac.
6. **Verify on the first Mac:** `cas device list` **Expect:** both hostnames.
   Commander lists both machines after step 5's pairing. With a factory
   running on each, `cas peers --all` lists both supervisors.
7. **Verify on the new Mac:** `cas doctor` reaches zero failures.

### A Linux machine (x86_64 only)

1. **Ben** confirms `uname -m` prints `x86_64` (Cassy publishes no Linux arm64
   build; **Stop** otherwise) and installs Claude Code there
   (`curl -fsSL https://claude.ai/install.sh | bash`, then `claude` to sign in).
   Run the rest on that machine.
2. **Run:** `sudo apt-get install -y git curl jq` (or the distro's
   equivalent; **Ben** types the sudo password), then GitHub CLI per
   <https://github.com/cli/cli/blob/trunk/docs/install_linux.md> and **Ben**
   runs `gh auth login`.
3. **Run:** `curl -fsSL https://raw.githubusercontent.com/Richards-LLC/cassy/main/scripts/cas-install.sh | CAS_WIRE_PATH=1 bash`
   The PATH guard goes to `~/.bashrc` (or `~/.profile`; `~/.zshenv` under
   zsh). **Verify:** `bash -lc 'cas --version'`.
4. `cas update --user`, then `cas login --no-browser`: give Ben the printed URL
   and code to approve on his Mac. Then `cas cloud team default petra-stella`
   and `cas device register`.
5. `cas integrate violet --label <LINUX_LABEL>`; the source line goes to
   `~/.bash_profile` when it exists, else `~/.profile`. Verify as phase 4,
   with GNU date: `bash -lc 'cas violet read --channel cas-scratch --since "$(date -u -d "1 day ago" +%Y-%m-%dT%H:%M:%SZ)" --max-messages 1'`.
6. Tailscale: **Ben** runs `curl -fsSL https://tailscale.com/install.sh | sh`,
   `sudo tailscale up`, and once `sudo tailscale set --operator="$USER"` so the
   hub can publish without sudo. **Verify:** `tailscale status`.
7. Hub as a systemd user service: `cas hub service install`. **Ben** runs
   `sudo loginctl enable-linger "$USER"` once so it survives logout and reboot.
   **Verify:** `cas hub service status` does not say `Enable user linger` and
   `cas hub status` as phase 7. Pair it in Commander with
   `cas hub authorize <CODE>`.
8. Phase 6 for each project, then phase 8 until `cas doctor` has zero failures.
9. **Verify on the first Mac:** `cas device list` shows the Linux hostname, and
   Commander lists the machine.

## Feature guide

Ben asks in plain words inside Claude Code or a Cassy factory session; the
agent maps the words to the tool or skill.

| Feature | What Ben says | What happens |
| --- | --- | --- |
| Tasks | "Make a task to …", "what's ready?", "start X" | `task` tool: create, list ready, start, close; tasks survive sessions and sync to the team |
| Memory | "Remember that …", "what do we know about …?" | `memory action=remember` stores it; `search` recalls it in later sessions |
| Session learnings | "Save what we learned this session" | `session-learn` skill drafts learnings, shows them, stores the accepted ones |
| Search | "Where is …?", "find the code that …" | `search` over memories, tasks, code index and git history |
| Factory | `cas` or `cas claude` in a project; `cas -w 3` for 3 workers | Supervisor pane plans and dispatches; workers each take one task in their own worktree |
| Workers in Commander | "Spawn two workers for this" | Supervisor runs the factory; workers appear in Commander |
| Commander | Open <https://hub.petrastella.io/commander/> | Browser and phone view of every paired machine's sessions, tasks and replies |
| Reply chips | The supervisor offers a short choice | Tappable answers in Commander; a tap sends that exact reply |
| Task chips | The supervisor names a live task | Chip shows the task's state; a tap opens Tasks & progress |
| Commander themes | "Make Commander dark green with rounder corners", "fireworks" | `cas-commander-themes` skill drives the `theme` tool: preview captures, then set; `cas theme` reads or reverts. Workers cannot set themes; the supervisor does |
| Standby / resume | "Put the supervisor on standby", "resume" | `standby` skill: runs `finish`, then parks the session; resume brings it back |
| Finish | "Wrap up", "finish the session" | `finish` skill: stops background work, cleans scratch, saves a handoff memory and learnings, records open threads as tasks |
| Release notes | "Write release notes for this merge" | `cas-release-notes` skill drafts team notes per the project's rubric; `violet` skill posts them to Slack |
| Release report | "Make the release report for vX.Y" | `cas-release-report` skill: branded HTML and PDF via `cas release report` |
| Feature / client reports | "Feature report for X", "client report on …" | `cas-feature-report` / `cas-client-report` skills: HTML/PDF in the project's brand |
| Image generation | "Make a hero image / logo / OG card" | `cas-image-generate` skill: SVG for flat art, Nano Banana for photographic (needs `GEMINI_API_KEY`) |
| Slack | "Post this to #channel", "read #channel since Monday" | `violet` skill or `cas violet post` / `cas violet read` |
| Diagnostics | "Is Cassy healthy?" | `cas doctor` |
| Update Cassy | "Update Cassy" | `cas update` downloads the new release and refreshes every local project; `cas update --check` only checks. Restart Claude Code and `cas hub restart` afterwards |
