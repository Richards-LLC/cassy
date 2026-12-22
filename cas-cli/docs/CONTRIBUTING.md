# Contributing to Cassy

## Managed Slack file replies

Never retry an uncertain reply with a new request ID.

## Approval registry stamps

Delivery-stage registry declarations use `gate[CODE stage integrity]: Title` or
`gate[CODE stage as-of]: Title`. The generator rejects an absent or unknown
classification at park, close-after-merge, epic-close, merge-admission and
train-merge stages. Integrity covers current identity, content, ancestry,
authority and concurrent publication; review, proof and quality requirements
use as-of policy. Other stages keep their existing declarations.

## Native Codex verifier identity

Use the daemon-owned verifier, which reviews close and candidate dispatches;
retrying the close or merge that opened a dispatch starts one replacement. A native child that observes its
parent's identity returns that evidence without recording a verdict, including
`status=error`. A registered supervisor may record a verdict directly, with
`supervisor_direct` provenance, only on mechanical evidence (counts, receipts,
logs, CI results).

## Selected-session stores and live phase freshness

Bridge and hub session routes resolve the selected session's `project_dir`
with `find_cas_root_ignoring_env`. A process-wide `CAS_ROOT` can belong to the
project that launched a multi-project hub, so it cannot select another session's
stores. This applies to inbox peek/poll/ack/count, ping, activity, messages,
status and SSE, and artifact URLs. The bridge's explicit `--cas-root` is a
fallback only when session metadata has no resolvable project; without either,
resolution fails. This is a shared session-store policy, not a phase-only override.

## Coordination messages and reminders

Lifecycle latency diagnosis must separate supervisor-bound quiet `lifecycle:` progress notices
from wake-eligible `lifecycle-wake:` action events. Quiet notices wait for the
recipient's next hook or inbox poll; that policy is not a directed-message
latency guarantee. For either class, measure enqueue-to-transport and
enqueue-to-recipient-surfacing separately. A `hook_surfaced` receipt proves
injection into recipient context, not that the model read or acted on the event.
Do not drain another recipient's queue to measure delivery.

## Factory cloud client (disabled by default)

The factory daemon ships with a live-stream WebSocket client
(`crates/cas-factory-runtime/src/factory/daemon/cloud_client.rs`) that pushes factory state,
events, and pane output to a Phoenix-framework endpoint
(`/socket/websocket`). That endpoint is **not** implemented on the current
cloud backend (petra-stella-cloud is Next.js on Vercel, which can't host
long-lived Phoenix channels) and the feature it fronts — the Hetzner Slack
bridge / web terminal — is paused (see `project_claude_code_account_banned`).

Re-enable only when a Phoenix-capable backend is reachable. The REST-based
cloud syncer (`crates/cas-cloud/src/syncer/`) is independent of this flag and
always runs when logged in.

### Retained dependency failures

Use `cas cloud queue --verbose` (or `--json --verbose`) to inspect the item ID,
team, route, endpoint payload and `last_reason`. A
`dependency_endpoint_foreign`, `dependency_endpoint_moved`,
`dependency_endpoint_deleted` or `dependency_endpoint_unavailable` park retains
the local dependency; a low pending count does not mean that graph was delivered.
Compare endpoint `origin_project` and scope with the project's canonical ID and
registered aliases. Never relabel a genuinely foreign task to make sync pass.
Repair provenance only when ownership is established; restore a missing endpoint
only when it is valid to do so. Scoped pulls revalidate these parks against a
complete task and dependency inventory on the normal reconciliation interval.
To request another inventory immediately after a repair, use
`cas cloud queue --retry --ids <item-id>`, then `cas cloud pull` and
`cas cloud push`.
`--retry-reason <code>` can additionally restrict those selected items. Retrying
preserves the payload and last diagnostic and does not reset neighboring items.
Pending local task edits, deletes, moves, quarantines and remote tombstones
continue to prevent unsafe repair.

## Canonical install path

Cassy must be installed to **one** location: `~/.local/bin/cas`. Any other
location (`/usr/local/bin`, `/usr/bin`, `~/.cargo/bin`) creates silent
duplicates: PATH-order changes (interactive zsh vs. a systemd service, or a
subagent invoking `cas` via absolute path) can promote a stale copy and
silently reintroduce fixed bugs.

- If you previously installed via `cargo install cas` or a distro package,
  remove those copies so only `~/.local/bin/cas` remains.

## Adding Features

**Friction ledger event**: Emit from the code path that observed the fact, through `crates/cas-workflow/src/quality_ledger.rs`, after that path has succeeded. Emission fails open and never changes the action it measures. The natural key names the fact, so a retry collapses to one row. Payload fields are metrics, enums and slugs (scope A); free text goes in `local_note`, which has no wire field. An escape is a bug labelled `found-in:vX.Y.Z`, optionally `missed-by:<stage>`.

**New CLI command**: Add variant to `Commands` enum in `cas-cli/src/cli/mod.rs`, create handler file in `cli/`. Prefer a dedicated integration test file at `tests/<feature>_test.rs` (e.g. `team_sync_test.rs`, `memory_share_test.rs`, `team_memories_e2e_test.rs`) over piling into `cli_test.rs` — isolated files surface regressions per-feature and keep compile times down. Shared fixtures (UUIDs, Cli/CloudConfig builders) go in `cas-cli/tests/common/mod.rs`; include via `mod common;` at the top of each test file.

**Factory operations code**: worktrees, artifacts, coordination, daemon, gates, QA evidence/passes/registry, preflight and prompt revalidation live in `crates/cas-factory-ops`; `cas` re-exports them at their old `crate::` paths. That crate must not depend on `cas`. When it needs an MCP handler, hook, UI, account or QA batch service, add a method to `host::FactoryOpsHost` (`crates/cas-factory-ops/src/host.rs`) and implement it in `cas-cli/src/ops/factory_ops_host.rs`. Its unit tests run against a neutral host that panics on application services; a test that needs the application goes in `cas-cli/src/factory_ops_app_tests/`. The gate registry is generated by `crates/cas-factory-ops/build.rs` from `src/gates/declarations.rs`. Its tests stay in `cas-cli/src/gates/registry_tests.rs` because the worker proof guards select them from package `cas`.

### cas-src close surfaces

Before claiming a change done, workers must add one pre-close task-note line for every applicable surface (and state `not applicable` for the rest): builtin skill/agent → Claude + Codex + Grok mirrors (`cas-8921`); MCP tool → CLI parity, docs, dispatch; hook/gate → `config_gen` + `.codex/hooks.json`; migration → bootstrap/reconciliation and typed doctor status checks (`cas-96f9`/m232); behavior contract → grep sibling old-contract tests (`cas-2327`/`cas-bc13`); state transition → reverse states; user-visible behavior → release-notes impact. This compact walk prevents a tested path from silently missing its sibling surfaces.

### Verification tiers and the spawn threshold

Verifier improvements stay in the verdict; verifiers never file or request tasks. A supervisor staffs a follow-up for a reproduced defect affecting someone today, carrying `repro` and `affected` plus severity, reach and journey. Code-read findings remain theoretical P4 backlog, except theoretical money/data loss on a declared main journey is P2. Visible main-journey failures rank ahead of those hypotheses. `cas qa polish --range <last release>..HEAD` lists a release's review remarks, most serious first, at release prep, for one polish task per release or none; `--epic <id>` lists one epic's. After a release's scope freeze, findings go to the next board unless they lose data, hide state or hurt someone today.

### Factory worker MCP and credential access

Cassy copies no credentials and fetches no connector metadata; Claude authenticates
using the selected account. Operator verification must confirm tool discovery
on the actual Claude version and absence of denied/other-account tools before
relying on this path. A visible connector does not enforce read-only use.

Deployment and production operations needing denied resources run through the
supervisor. Workers never source an interactive shell to obtain operator
credentials. Existing explicit project grants and the operator-provisioned
read-only GitHub token remain available unless denied here; this policy adds
no credentials to any harness.

### Factory tool output

`factory.tool_output_tokens` defaults to 4000. The daemon reads it at startup.
`CAS_FACTORY_TOOL_OUTPUT_TOKENS` takes precedence. Zero keeps harness defaults
and disables Cassy previews. This setting does not change model selection.

- Codex owns shell output and native image tools. Cassy passes
  `tool_output_token_limit` at launch and cannot recover output Codex omits.
- Claude's successful Bash hook splits four UTF-8 bytes per token across stdout
  and stderr. Claude keeps control of failures, image results and results it
  already saved (`persistedOutputPath`).
- Cassy's `mcp_execute` and `mcp_search` use the same text budget. A smaller
  `max_length` reduces it. When necessary the retrieval handle and error
  code take precedence over a tiny limit. Proxy images share 128 KiB of
  base64 per call. Large PNG and JPEG screenshots get JPEG previews when
  decoding and size limits permit. Use the originals for pixel checks.
  Failed batches keep their error status and identify the first failed
  call in the preview. JSON-RPC failures count both message and data.

For a full proxy response, pass the displayed `cas-output:…` handle as
`mcp_execute`'s `code` in the same registered session. This returns the
original result or error once per request without running the tool again.
The server checks the agent, role, factory session and current task leases.
It holds up to 64 recent responses in memory, dropping the oldest above
64 MiB of payload and always keeping the newest. Handles expire on eviction
or server restart. No proxy originals are written to temporary files.

Claude Bash paths point to local temporary files accessible to the same
Unix account. Read them before temporary storage is cleaned. If saving fails,
Cassy logs a warning and keeps the shell output inline. No automatic
publication occurs. Payload sizes cannot establish cache hits or quota savings.

### Factory worker account selection

`cas accounts rename` and `cas accounts remove` refuse accounts held by readable
process environments or registered agents. On macOS, idle Apple system shells
(`/bin/zsh`, `/bin/bash`, `/bin/sh`) can hide their exported `CLAUDE_CONFIG_DIR`,
`CLAUDE_SECURESTORAGE_CONFIG_DIR` or `CODEX_HOME` from process inspection. This is a
known macOS guard limitation; close shells that export the account's selector before
renaming or removing it.
A later launch from a stale shell can recreate the old profile folder. Readable
Claude/Codex descendants of these shells and registered agents remain checked;
an unrelated opaque shell does not block every account mutation.

## Testing

### Task start cancellation

Fence-file removal belongs only to offline GC after explicit quiescence.
Prevent every operation from holding or reopening these files throughout
collection. Verify that no live process uses an older fence protocol, or reload
every `cas serve`, hub and pinned session on the persistent-fence build before
collecting. Prevent older executables from starting again during collection.
Age, an idle agent row or a file version marker is not proof. There is no
automatic online fence-file GC; retained files are intentional compatibility
state.

Windows claim fencing has not been exercised and remains an implementation
limitation. The generation recheck in `lock_task_claim_release_with` reads the
path through a second handle after taking the exclusive whole-file lock.
Windows mandatory locking can reject that read even without an old process or
external cleanup. Persistent files and restarting sessions do not resolve this
second-handle problem. A Windows fix must preserve path-identity validation as
well as read through the locked handle; reading that handle alone would miss a
replaced path. No Windows asset is built by the release workflow today.

On a fence acquisition error, acquisition reports PEERS NOT CHECKED and continues
with the local lease, synchronous release preserves the Cloud claim, and a
pending release stays queued for retry. Windows cross-process claim exclusion
is therefore **not verified**; do not rely on this advisory fallback for it.

## Git hook authority and checkout moves

Review the old configuration and any existing hook files, and save a backup
before changing authority. Never unset `core.hooksPath` to make a warning go
away, or point the main checkout at a worker's `hooks-cas-guard` directory.
Dependency-generated hooks such as `.husky/_` belong to that project's setup;
doctor does not install dependencies or disable them.

**Workers need their own private guards.** Factory spawn and reuse call
`TeamsManager::install_worker_pre_commit_hook`, which installs the commit guard
and refreshes an older push guard in `<worker-git-dir>/hooks-cas-guard`, retaining
its existing project-hook chain and `--worktree` scope. Installing a new Cassy
binary alone does not refresh already running workers. The supervisor must
coordinate a safe spawn/reuse after the new runtime is active, then inspect the
effective worker pre-push hook for delegation and prove a rejected push against
a disposable remote. Existing 3.62 private guards may still enforce ownership
while lacking the fast-row delegate; inspect them rather than assuming absence.
Do not copy those guards into the main checkout. A hook-install warning during
spawn/reuse means enforcement is not proven.

## Cloud request correlation

DNS/connect/TLS/TTFB boundaries remain unknown: ureq exposes no boundary to
this wrapper. Body reading and decoding share one measurement; elapsed to
headers also includes unobserved transport work. The unchanged ureq 2.12.1
synchronous resolver has no DNS deadline (`src/stream.rs:364–365`).

One ID means one **explicit application dispatch**, never one wire attempt.
Pinned ureq 2.12.1 (`src/unit.rs:264–274,300–305`) may retry a recycled
connection's failed prelude, or a closed recycled connection for an eligible
idempotent empty-body request, reusing its Unit and headers. Convenience
`ureq::get/post` constructs a fresh Agent (`src/lib.rs:513–540`), but redirects
and SDK behavior are still opaque here. No retry, timeout, redirect, auth,
status, body or ownership policy changes. No automatic claim replay: losing a
response does not establish rollback; mutation outcome remains unknown until
authoritative owner-scoped reconciliation. These receipts do not attribute
previous incidents or establish deployed Cloud instrumentation.

## Epic design-review staffing pause

A report counts when its task type is `bug`, priority is P0 or P1, and its
labels include exactly `stakeholder-reported`. Use that label only for a defect
reported by a customer, operator, or other stakeholder; internal review findings
do not count unless a stakeholder also reported the defect. Report time is the
task's `created_at`, so adding the label later does not reset its age. Closed
reports count too. Reports belong to each ancestor epic through parent-child
links; unrelated epics and non-epic tasks remain available.

## Advisory merge-queue health

See the [branch-protection health policy](../../docs/branch-protection/README.md#2-merge-queue)
for setup, doctor and release-preflight diagnostics and manual repair.

## Build, assembly and CI policy

Tool and CLI status text follows [Status words and their evidence](../../docs/status-words.md).
Name cached or recorded state as such; a successful mutation does not establish
that its follow-up, release publication, or installation on another host completed.

### Measure delivery time with `cas ledger ci`

Run in the publishing clone with an up-to-date `origin/main`. For the original
seven days after CI v2 rolled out, use the following window once it ends.

```sh
cas ledger ci --since 2026-12-17T21:19:06-05:00 --until 2026-12-24T21:19:06-05:00 --json
```

Repeat with the next seven days for comparison. Start is inclusive and end
exclusive. Without dates the command covers the trailing seven days.

- `publication.all` and `publication.rust` report the share of timed deliveries
  strictly under 20 minutes (goal 90%) and nearest-rank p90. Check unknowns
  before drawing conclusions. Each identified task counts once. Each member
  keeps its own Rust classification and shares its batch's push time.
- The clock starts at the first precise park. A relay can supply missing
  precision when it records entry into `awaiting_merge`. Advancing an already
  parked branch never starts the clock. The end is the first successful push
  containing the member, recorded to the second in the local `origin/main`
  reflog. The ledger uses the old and new tips in each file-backed reflog
  entry to identify the batch, even when a member has no database observation.
  If the previous tip is unavailable, only the pushed tip has direct evidence.
  A later proof correction cannot move a member to another batch. A fetch,
  missing or expired push record, missing precise park or reversed clock leaves
  the duration unknown. Without a push, the main observation time or, failing
  that, commit time places the unknown in a window. `publication.deliveries`
  shows the evidence. Unidentified first-parent merges such as release PRs
  appear in `publication.merges_without_task`. Direct commits are outside scope.
- For the original CI v2 comparison keep using top-level `deliveries`, Rust
  p50/p90, hosted minutes per landed delivery and red main runs. The legacy
  estimate uses merge commit time and historical park refinement. Prebuilt
  merges can understate waits and put a batch in a different window.

### Worker checks, targeted tests and merge-queue integration

Receipts retain the tested commit, runner and identities. Park reads those
receipts as advice; missing coverage never refuses. Fix or delete flaky tests
instead of retrying them. No failing-first receipt or test-first execution note
is required; never stage a red baseline for proof.

On receipt targets, keep running scoped checks before park. Cassy prepares a
local review candidate and waits for any required approval before starting
[full integration CI](../../docs/factory/cas-src-factory-notes.md#landing-candidates-on-receipt-targets).
The merge still requires the complete suite on the exact landing tree.

### macOS worker sandbox

If the macOS worker sandbox refuses a required fixture, the registered supervisor proves it at the
clean delivery tip. If pre-push fast rows hit the sandbox, resolve the push base from the
authoritative task-bound branch and live remote ref. The supervisor runs
`bash scripts/release-gate.sh --fast-rows --base <base>` at that exact clean tip in the same Git
common directory. Confirm the real receipt matches the tip and base and any required web proof
exists. The worker then pushes its own ref explicitly with `git push origin <owned-branch>` (no
`-u`). Do not copy receipts, bypass checks or weaken the sandbox.

If the owner cannot authenticate Git inside its harness sandbox, fast-row proof does
not solve that authentication failure. Use a normally registered, assigned worker
whose existing Git authentication works (the macOS Codex owner route has been
exercised), with a separate task-bound branch and the original commits' authorship
preserved. Keep the original branch intact. The new owner starts the task and
publishes its own branch through normal checks; supervisors never impersonate a
worker or copy credentials. A dry-run proves authentication and hooks only, not
publication. Commander reports push evidence only after park observes the exact
branch and delivery SHA on live origin at park or anchor advance; missing or stale
observations stay unreported. CI green uses confirmed source-SHA evidence for that
current delivery, independently of its later merge commit.

### Build guard thresholds

| Config key | Default | Meaning |
| --- | --- | --- |
| `factory.build_guard.max_load_ratio` | `1.0` | Positive finite load/CPU ceiling if both CPU PSI and native CPU sampling are unavailable |
| `factory.build_guard.max_cpu_pressure_percent` | `90.0` | Maximum Linux CPU PSI `some avg10` or macOS measured CPU utilisation, 0–100% |
| `factory.build_guard.max_memory_pressure_percent` | `10.0` | Maximum memory `some avg60` with an `avg10` fallback, 0–100% |
| `factory.build_guard.min_available_memory_gib` | `2` | Minimum available GiB; 0 disables this floor |

### Worker build caches

On soundwave, opaque `systemd --user` evidence makes adoption refuse. The
supervisor must remove the reported legacy cache by hand in a quiet window,
after confirming no Cargo process is running and no cache lease is held. It was
29 GB at discovery; use the inventory receipt for its current byte count.
Never silently adopt or delete an unknown cache to bypass the liveness check.

#### Scratch root for worker build output

Local sccache 0.10.0 does not produce cross-worktree Rust hits because absolute
checkout paths remain in its cache keys (measured 0/45 hits even with
`--remap-path-prefix`). Supervisor and CI builds keep sccache enabled for when
[upstream path normalization](https://github.com/mozilla/sccache/pull/2678)
lands; hardlink seeding is the current cross-worktree mechanism. Capped worker
builds reuse their private Cargo target without a compiler-cache daemon.

## Skill & Rule Sync

Built-in skills ship to every project, so they carry no cas-src-only procedure. This repository's own factory guidance (release prebuild, worker build-cache refresh, the assembly gate command, cargo triage) lives in [docs/factory/cas-src-factory-notes.md](../../docs/factory/cas-src-factory-notes.md) and [docs/factory/cas-src-worker-notes.md](../../docs/factory/cas-src-worker-notes.md).

### Editing supervisor or worker guidance: the SessionStart budget is a hard constraint

The body is for rules that apply every session; everything else is one named
command away.

## Releasing

### Version policy

- **Patch** (x.y.Z): Bug fixes, doc updates, performance improvements.
- **Minor** (x.Y.0): New features, new CLI commands, new MCP tools.
- **Major** (X.0.0): Breaking changes — cloud protocol changes, CLI flag removals, MCP tool schema changes.

### Breaking changes

These require a major version bump:

- Cloud sync protocol changes (push/pull shape, endpoint paths)
- CLI flag or subcommand removals/renames
- MCP tool parameter schema changes (field renames, type changes)
- Migration format changes that break older DBs without a migration path

## Operator write roots (GH #1169, GH #1182)

For one existing env template or fixture granted to the task, H-33 permits the
assigned worker's file reads and edits while its task is
in progress and its lease is valid. Directory grants and project write roots
do not exempt these files. Grant only a sanitized template or a fixture holding
dummy values (a loopback database URL, no real password): `.env`, `.env.local`,
`.env.production`, every other env name, credential-pattern matches and symlink
operands remain protected even with a grant. Without readable task, lease and grant state,
the hook keeps refusing the template. Revoke the grant to end access early.

## Durable task artifacts

`factory.artifacts_root` is the shared parent (default `~/.cas/artifacts`).
New task evidence lives in `<base>/<project-key>/<task-id>/`; assignment briefs
print the exact path. The key combines the project folder label with a SHA256
of the canonical shared Cassy store path, so equal folder names and task IDs
in different stores stay separate, while symlink aliases and factory workers
using that shared store agree. Keep evidence paths in task notes or published
artifact records when a project moves.

## Behaviour owners

A section removed from this file is owned by the code and tests below.

| Topic | Owner |
| --- | --- |
| Source status reactions | `cas-cli/src/coordination/source_reactions.rs`; `cas-cli/src/cli/violet_cmd/mod.rs` |
| Memory update receipts | `crates/cas-mcp-server/src/tools/core/memory.rs` |
| Commander message and terminal permissions | `crates/cas-hub/src/auth.rs`; `crates/cas-store/src/prompt_queue_store/operator_delivery.rs` |
| First child assignment publishes its epic lane | `cas-cli/src/ops/fleet.rs`; `crates/cas-factory-ops/src/worktree/git/epic_branch.rs` |
| Staffing behind a published release | `crates/cas-mcp-server/src/tools/core/task/lifecycle/epic_lane.rs`; `cas-cli/tests/factory_mcp_ops_test.rs` |
| Hand off host operations before staffing | `crates/cas-workflow/src/task_assignment.rs`; `crates/cas-mcp-server/src/tools/service/factory_ops.rs` |
| Explicit peer merge holds | `crates/cas-delivery/src/peer_ask_gate.rs`; `crates/cas-mcp-server/src/tools/core/workflow/worktree_ops.rs` |
| Worker contracts across machines | `crates/cas-workflow/src/cloud/peer_mailbox/workers.rs`; `crates/cas-workflow/src/cloud/peer_mailbox.rs` |
| Repaired peer approvals | `crates/cas-store/src/verification_store.rs` |
| Automatic supervisor replies | `crates/cas-factory-runtime/src/factory/daemon/runtime/commander_mirror.rs`; `crates/cas-factory-runtime/src/factory/daemon/runtime/queue_and_events.rs` |
| Commander questions with quick replies | `crates/cas-mcp-server/src/tools/service/agent_search_system/message.rs`; `cas-cli/src/cli/factory/mod.rs` |
| Supervisor succession and committed-work recovery | `crates/cas-delivery/src/supervisor_branch_recovery.rs`; `crates/cas-workflow/src/agent_id.rs` |
| Peer transcript queries | `crates/cas-workflow/src/cloud/peer_mailbox/transcript.rs`; `crates/cas-mcp-server/src/tools/service/factory_ops.rs` |
| Claude factory launch options | `crates/cas-types/src/factory_claude.rs`; `crates/cas-workflow/src/worker_sandbox_profile.rs` |
| Factory launch diagnostics | `cas-cli/src/cli/factory/mod.rs` |
| Epic lanes shared across hosts | `crates/cas-mcp-server/src/tools/core/task/lifecycle.rs`; `crates/cas-factory-ops/src/worktree/git/epic_branch.rs` |
| Cloud cleanup and rate limits | `crates/cas-workflow/src/cloud/shutdown.rs`; `crates/cas-cloud/src/rate_limit.rs` |
| Project issue repository reads | `crates/cas-runtime/src/config/mod.rs`; `crates/cas-runtime/src/config/mod_tests.rs` |
| Peer work awareness | `crates/cas-workflow/src/cloud/epic_split.rs`; `crates/cas-workflow/src/cloud/peers_detail.rs` |
| Project capture configuration | `crates/cas-runtime/src/config/qa_capture.rs`; `cas-cli/src/cli/deliverable.rs` |
| QA ledger preflight | `cas-cli/src/cli/release_precheck.rs`; `crates/cas-workflow/src/factory_ci_retry.rs` |
| Measured phase outcomes | `crates/cas-delivery/src/phase_outcome.rs`; `crates/cas-types/src/task.rs` |
| Model evaluation close proof | `crates/cas-delivery/src/model_eval.rs` |
| Verification timing | `crates/cas-mcp-server/src/tools/core/workflow/verification_tools.rs`; `crates/cas-types/src/verification.rs` |
| Attach socket input diagnostics | `crates/cas-factory-protocol/src/messages/model.rs` |
| Explicit hub stops during updates | `cas-cli/src/cli/hub.rs` |
| Bounded MCP status reads | `crates/cas-mcp-server/src/tools/service/factory_ops.rs`; `crates/cas-mcp-server/src/tools/core/task/query.rs` |
| Default Codex worker account | `crates/cas-runtime/src/config/meta/seed/coordination.rs`; `crates/cas-mcp-server/src/tools/service/factory_ops.rs` |
| Cloud reader slots | `crates/cas-cloud/src/coordinator.rs`; `crates/cas-runtime/src/config/meta/seed/coordination.rs` |
| Divergent unparked task migrations | `crates/cas-mcp-server/src/tools/core/task/update.rs` |
| Bounded MCP task reads | `crates/cas-mcp-server/src/tools/core/task/lifecycle.rs`; `crates/cas-mcp-server/src/tools/core/task/query.rs` |
| Policy hygiene and stakeholder evidence | `crates/cas-mcp-server/src/tools/core/rule_drift.rs`; `crates/cas-mcp-server/src/tools/core/rules.rs` |
| Release preparation from main | `scripts/release.sh`; `cas-cli/src/cli/mod.rs` |
| Operator project holds | `cas-cli/src/cli/ledger.rs`; `cas-cli/src/cli/ledger_time_sinks_detail.rs` |
| Compacting oversized task notes | `crates/cas-mcp-server/src/tools/core/task/notes.rs`; `crates/cas-store/src/task_note_markers.rs` |
