# Ben's Cassy runbook (for Ben's Claude Code agent)

Reader: the Claude Code agent on Ben's machine (Benjamin Richards IV, Petra
Stella). Ben is the human at the keyboard. Daniel is the Cassy operator who
supplies keys and team access. Checked against Cassy 4.92.0.

Goal: a fresh Apple Silicon MacBook reaches a clean `cas doctor` with Cassy
Cloud, Violet, indexes and Commander working, and is ready for Gabber work;
then any further Mac or Linux machine joins the same setup.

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
  arrive from Daniel in `~/ben-keys.txt` (phase 5).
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
   then add it to login shells (safe to rerun):
   `grep -q 'brew shellenv' ~/.zprofile 2>/dev/null || echo 'eval "$(/opt/homebrew/bin/brew shellenv)"' >> ~/.zprofile; eval "$(/opt/homebrew/bin/brew shellenv)"`
3. Install Claude Code with Anthropic's native installer, then sign in with
   Ben's own Claude account (subscription login in the browser):
   `curl -fsSL https://claude.ai/install.sh | bash`, then
   `command -v claude || export PATH="$HOME/.local/bin:$PATH"`, then `claude`.
4. Save Daniel's keys file as `~/ben-keys.txt` (home folder, not Desktop:
   macOS asks a separate permission for Desktop files), start Claude Code in
   `~`, and give it this file.

## Phase 1 — Verify the base Mac

1. **Run:** `uname -m && sw_vers -productVersion`
   **Expect:** `arm64` and a version of 15 or later (Homebrew's supported
   floor). **Stop** on `x86_64`; below 15, Ben updates macOS first.
2. **Run:** `xcode-select -p && git --version && brew --version | head -1`
   **Expect:** a path (`/Library/Developer/CommandLineTools` or an Xcode path),
   `git version …`, `Homebrew …`. If `xcode-select -p` fails: **Ben** runs
   `xcode-select --install` and clicks Install; verify again.
3. **Run:** `claude --version`
   **Expect:** a version string. Done.
4. **Run:** `brew install gh jq && brew install --cask google-chrome`
   (Chrome is for Commander pairing and Cassy's browser tools.)
   **Verify:** `gh --version | head -1 && jq --version && test -d "/Applications/Google Chrome.app" && echo chrome ok`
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
2. **Verify:** `zsh -c 'command -v cas' && zsh -lc 'cas --version'`
   **Expect:** `/Users/<ben>/.local/bin/cas` and `cas 4.92.0 (…)` or newer.
   The first command reads only `~/.zshenv`, like Claude Code's MCP launch;
   if it prints nothing, the PATH line is missing from `~/.zshenv`.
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
   `CAS_CLOUD_TOKEN="$(sed -n 's/^CAS_CLOUD_TOKEN=//p' ~/ben-keys.txt)" cas login`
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
`~/ben-keys.txt`. Format: `SLOT=value` per line; empty means skip.

1. **Verify:** `test -f ~/ben-keys.txt && grep -c '=' ~/ben-keys.txt`
   **Expect:** a count. If the file is missing, ask Ben whether Daniel sent
   one; without it, skip this phase (every slot here is optional).
2. Copy each non-empty optional provider slot (`GITHUB_TOKEN`,
   `GEMINI_API_KEY`, `OPENAI_API_KEY`, `EXA_API_KEY`, `NEON_API_KEY`,
   `VERCEL_TOKEN`, `POSTHOG_PERSONAL_API_KEY`) into
   `~/.config/cas/credentials.env` without printing it.
   Phase 4 created the file and its `~/.zprofile` source line. A value that
   contains a single quote breaks the quoting below: **Stop** and ask Daniel
   for a re-issued value.

   `mkdir -p ~/.config/cas && umask 077 && touch ~/.config/cas/credentials.env && chmod 600 ~/.config/cas/credentials.env`

   `grep -E '^(GITHUB_TOKEN|GEMINI_API_KEY|OPENAI_API_KEY|EXA_API_KEY|NEON_API_KEY|VERCEL_TOKEN|POSTHOG_PERSONAL_API_KEY)=.+' ~/ben-keys.txt | while IFS='=' read -r k v; do v="${v#\"}"; v="${v%\"}"; grep -q "^export $k=" ~/.config/cas/credentials.env || printf "export %s='%s'\n" "$k" "$v" >> ~/.config/cas/credentials.env; done`

   **Verify:** `stat -f '%Lp %Su' ~/.config/cas/credentials.env && sed -E 's/=.*//' ~/.config/cas/credentials.env`
   **Expect:** `600 <ben>` and only `export NAME` lines (names, no values).
3. After phase 8 passes, delete the keys file: `rm ~/ben-keys.txt`.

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
| Tailscale | Commander reaches the hub over the tailnet | Tailscale app sign-in | managed | Ben's account on `BEN_TAILNET` | `/Applications/Tailscale.app/Contents/MacOS/Tailscale status` |
| Device identity | This machine's Cloud device record | `~/.config/cas/device.json` | user | `cas device register` | `cas device info` |
| Hub identity | Commander pairing identity | `~/.cas/hub/` | user | `cas hub` | `cas hub status` |
| macOS signing | Stable code signature across updates | `~/.cas/macos-signing` (own keychain, generated password) | user | installer / `cas update` | phase 2 step 3 |
| `POSTHOG_PERSONAL_API_KEY` | `posthog` skill REST calls (Gabber analytics) | credentials.env | 0600 | Daniel | same pattern |

Gabber keys (phase 10). Paths are relative to `~/Petrastella/gabber-studio`.
Ben already holds the env files; the agent copies them, compares key names,
and never writes values. The verify commands only read.

| Store | Keys and who reads them | Location | Mode | Read-only verify |
| --- | --- | --- | --- | --- |
| Backend env | `DATABASE_URL`; `STRIPE_SECRET_KEY`; `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` (SES, `us-east-1`; `gabber-support`); Firebase admin values; the rest of the template | `apps/backend/.env`; template `env-examples/backend.env.example` | 0600 | `aws sts get-caller-identity`, `aws ses get-send-quota`, `stripe balance retrieve` (phase 10 step 6) |
| Frontend env | `NUXT_PUBLIC_*`, publishable Stripe key | `apps/frontend/.env`; template `env-examples/frontend.env.example` | 0600 | name diff only |
| Graphiti env | `NEO4J_URI`, `NEO4J_USERNAME`, `NEO4J_PASSWORD` | `.env.graphiti`; template `.env.graphiti.example` | 0600 | name diff only |
| Worktree template | `SLOT` only; committed, no secret | `.env.worktree.template` | as cloned | none |
| QA secrets | QA Firebase service account; staging ops values (`staging-verify`, `gabber-qa`) | `.cas/secrets/qa-firebase.env`, `.cas/secrets/staging-ops.env` | 0600 | file exists |
| Vercel CLI | Deploy reads; `stripe-disputes` pulls the live Stripe key and prod `DATABASE_URL` with `vercel env pull` | `~/Library/Application Support/com.vercel.cli/auth.json` (Linux `~/.local/share/com.vercel.cli/auth.json`) or `VERCEL_TOKEN` | user | `vercel whoami` |
| Neon CLI | Database branches; no Neon or Vercel MCP | `neonctl auth` login, or `NEON_API_KEY` | user | `neonctl projects list` |
| Stripe CLI | Read-only Stripe checks | key passed per command from the backend env | n/a | `stripe balance retrieve` |
| Support Claude profile | Gmail connector for `gabber-support` | `~/.claude-support@gabber.studio` | managed by Claude | `cas claude --list-profiles` |
| GitHub | `staging-verify`, PRs on `staging` | `gh` login (phase 1) | managed | `gh repo view Richards-LLC/gabber-studio` |

Do not set `ANTHROPIC_API_KEY`. Cassy removes inherited provider keys when it
launches a chosen Claude profile, and an ambient key would bill the API instead
of Ben's subscription. Never copy `cloud.json`, `credentials.env`,
`device.json`, `~/.cas/hub/` or `~/.cas/macos-signing` to another machine; each
machine gets its own.

## Phase 6 — First project (gabber-studio), MCP and indexes

Ben works mostly in gabber-studio, so it is the first project. Repos live in
`~/Petrastella/`: the Gabber skills hard-code that path. For any other
project, repeat phases 6 and 8 with its path.

1. **Run:**
   `mkdir -p ~/Petrastella && gh repo clone Richards-LLC/gabber-studio ~/Petrastella/gabber-studio -- -b staging`
   **Verify:** `git -C ~/Petrastella/gabber-studio branch --show-current`
   **Expect:** `staging`. **Stop** on `Could not resolve to a Repository`:
   Ben's GitHub account lacks access to Richards-LLC.
   Never run project steps in `~`: `cas init` refuses the home directory.
2. **Run:** `cas setup --yes --project ~/Petrastella/gabber-studio`
   Idempotent; runs Environment, Cloud login + team, Machine pairing, Hub
   service, First project. **Expect** the `Setup status` table with step 6
   `Final status  ok  cas setup  All requested setup steps completed or were
   already configured.` Any `action-needed` row names its command: run it,
   then rerun `cas setup --yes --project ~/Petrastella/gabber-studio`.
3. **Verify** MCP wiring: `cat ~/Petrastella/gabber-studio/.mcp.json | jq '.mcpServers.cas'`
   **Expect:** `{"command": "cas", "args": ["serve"]}` (key order may differ).
   **Ben** restarts Claude Code in `~/Petrastella/gabber-studio` and runs `/mcp`: `cas`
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
   **Ben** approves the VPN configuration and system extension prompts
   (System Settings if asked). Do not also install the Homebrew `tailscale`
   formula; one Tailscale per Mac.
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

1. **Run** in `~/Petrastella/gabber-studio`:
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
| `cas directory` (error) | Doctor run outside an initialized project | `cd ~/Petrastella/gabber-studio`; `cas setup --yes --project ~/Petrastella/gabber-studio` (or `cas doctor --fix`) |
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
5. Phases 6–8 for each project on this Mac, then phase 10.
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
8. Phase 6 for each project, then phase 8 until `cas doctor` has zero failures,
   then phase 10 (Linux paths are noted there).
9. **Verify on the first Mac:** `cas device list` shows the Linux hostname, and
   Commander lists the machine.

## Phase 10 — Gabber (gabber-studio, gabber-docs, keys, CLIs)

Run on every machine Ben uses for Gabber, after phase 8. gabber-studio is
already cloned and Cassy-initialized (phase 6). Ben already has the Gabber env
files; this phase copies them in, checks names, and verifies access. Never
print, edit or invent an env value.

1. **Run:** `gh repo clone Richards-LLC/gabber-docs ~/Petrastella/gabber-docs`
   **Verify:** `git -C ~/Petrastella/gabber-docs log -1 --oneline`
   **Expect:** one commit line. `gabber-support` writes
   `reports/dispute-tracker.md` and `gabber-qa` writes reports here; it needs
   no `cas init`.
2. **Ben** puts his existing env files on this machine (AirDrop, or copied
   from his other machine; never through chat, a task or Git). Then:

   `cd ~/Petrastella/gabber-studio && for f in apps/backend/.env apps/frontend/.env .env.graphiti; do test -f "$f" && chmod 600 "$f" && echo "ok $f" || echo "MISSING $f"; done`

   **Expect:** three `ok` lines. On `MISSING`, ask Ben where his copy is; if
   he has none, **Stop** and ask Daniel. If Ben also has
   `.cas/secrets/qa-firebase.env` and `.cas/secrets/staging-ops.env`, put
   them in place with mode 600 too (`staging-verify` and `gabber-qa` read
   them); if not, note it for Daniel and continue.
3. **Compare key names with the committed templates** (prints names only):

   `cd ~/Petrastella/gabber-studio && names() { sed -nE 's/^(export )?([A-Za-z_][A-Za-z0-9_]*)=.*/\2/p' "$1" | sort -u; }; envdiff() { echo "== $1 lacks:"; comm -23 <(names "$2") <(names "$1"); }; envdiff apps/backend/.env env-examples/backend.env.example; envdiff apps/frontend/.env env-examples/frontend.env.example; envdiff .env.graphiti .env.graphiti.example`

   **Expect:** three headers. Names under a header are in the template but not
   in Ben's file. Send Daniel the list (names only) and continue; many are
   optional feature flags. Do not add the names or guess values.
4. **Install the CLIs:** `brew install node pnpm awscli neonctl stripe/stripe-cli/stripe && npm install -g vercel`
   **Verify:** `node --version && pnpm --version && aws --version && neonctl --version && stripe --version && vercel --version`
   **Expect:** Node 22 or newer (`.nvmrc` says 22); a version from each.
   Linux: Node 22 and pnpm per their install docs, `awscli` v2, `npm i -g
   neonctl vercel`, Stripe CLI from its apt repository.
5. **Ben** signs in to the two CLIs that hold their own login: `vercel login`
   and `neonctl auth` (browser). Use Neon through `neonctl`; do not add a Neon
   or Vercel MCP server (Daniel's rule).
6. **Verify, read-only.** These read keys from `apps/backend/.env` into the
   command's environment without printing them. Shell state does not carry
   between Bash calls, so run each check as one call that starts with:

   `cd ~/Petrastella/gabber-studio && envget() { sed -nE "s/^(export )?$1=//p" apps/backend/.env | head -1 | sed -E "s/^[\"']//; s/[\"']$//"; };`

   | Check | Command | Expect |
   | --- | --- | --- |
   | GitHub | `gh repo view Richards-LLC/gabber-studio --json defaultBranchRef -q .defaultBranchRef.name` | `staging` |
   | AWS identity | `env -u AWS_PROFILE -u AWS_SESSION_TOKEN AWS_ACCESS_KEY_ID="$(envget AWS_ACCESS_KEY_ID)" AWS_SECRET_ACCESS_KEY="$(envget AWS_SECRET_ACCESS_KEY)" aws sts get-caller-identity --region us-east-1 --query Arn --output text` | an `arn:aws:iam::…` line |
   | SES | same prefix, `aws ses get-send-quota --region us-east-1` | JSON with `Max24HourSend` |
   | Stripe | `STRIPE_API_KEY="$(envget STRIPE_SECRET_KEY)" stripe balance retrieve \| jq .livemode` | `true` or `false`; tell Daniel which |
   | Vercel | `vercel whoami && vercel project ls --scope richards-llc` | Ben's username; `gabber-studio-backend` and `gabber-studio-frontend` listed |
   | Neon | `neonctl projects list` | a table that includes the Gabber production project |

   Do not use the machine's default AWS profile for SES: it lacks
   `ses:SendEmail`. The Stripe key in Ben's backend env may be live: run only
   read commands with it (`stripe-disputes` pulls its own key from Vercel).
   **Stop** on `AccessDenied`, `InvalidClientTokenId`, a Stripe
   authentication error, or a Vercel scope error: the key or team access
   belongs to Daniel.
7. **Support inbox profile** (`gabber-support` uses Gmail through a dedicated
   Claude account). **Stop** first: Ben asks Daniel for the
   `support@gabber.studio` Claude sign-in. Then **Ben** runs
   `cas claude login support@gabber.studio` (browser sign-in), and the agent runs
   `cas accounts link` so the new profile shares skills and settings.
   **Verify:** `cas claude --list-profiles` lists `support@gabber.studio` as
   logged in. **Ben** opens `cas claude support@gabber.studio --bare`, runs
   `/mcp`, and confirms the Gmail connector is connected; if it is not,
   **Stop**: Daniel enables Gmail on that account at claude.ai.
   The skill names the Linux path `/home/pippenz/.claude-support@gabber.studio`
   when it spawns its worker; on Ben's Mac pass
   `config_dir=/Users/<ben>/.claude-support@gabber.studio` instead.
8. **Run:** `cd ~/Petrastella/gabber-studio && pnpm install`
   **Expect:** exit 0. Then `cas doctor` (phase 8) still has zero failures.

## Feature guide

Ben asks in plain words inside Claude Code or a Cassy factory session; the
agent maps the words to the tool or skill.

| Feature | What Ben says | What happens |
| --- | --- | --- |
| Tasks | "Make a task to …", "what's ready?", "start X" | `task` tool: create, list ready, start, close; tasks survive sessions and sync to the team |
| Memory | "Remember that …", "what do we know about …?" | `memory action=remember` stores it; `search` recalls it in later sessions |
| Session learnings | "Save what we learned this session" | `session-learn` skill drafts learnings, shows them, stores the accepted ones |
| Search | "Where is …?", "find the code that …" | `search` over memories, tasks, code index and git history |
| Factory | `cas claude` in a project; `cas claude --workers 3` starts 3 workers | Supervisor pane plans and dispatches; workers each take one task in their own worktree |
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
| Image generation | "Make a hero image / logo / OG card" | `cas-image-generate` skill: SVG for flat art, Nano Banana for photographic (needs `GEMINI_API_KEY`), or GPT Image 2 through the Home Gateway |
| Slack | "Post this to #channel", "read #channel since Monday" | `violet` skill or `cas violet post` / `cas violet read` |
| Diagnostics | "Is Cassy healthy?" | `cas doctor` |
| Update Cassy | "Update Cassy" | `cas update` downloads the new release and refreshes every local project; `cas update --check` only checks. Restart Claude Code and `cas hub restart` afterwards |
