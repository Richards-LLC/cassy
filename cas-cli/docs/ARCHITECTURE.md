# Cassy Architecture

## Workspace Layout

The root `Cargo.toml` defines a workspace. `cas-cli/` is the main binary crate; `crates/` contains library crates. Dependencies point one way, through five layers: foundation, services, workflow, transports (`cas-mcp-server`, `cas-factory-runtime`, `cas-hub`) and `cas` on top. `scripts/crate-architecture-policy.toml` lists every crate's layer, and `scripts/check-crate-architecture.py` enforces it in CI.

A lower crate that needs the application calls a host trait that `cas` fills in. `python3 scripts/check-crate-architecture.py --callbacks` lists those functions, and the policy file caps their number.

**Core data flow**: CLI commands and MCP tool calls both go through the store trait abstractions in `crates/cas-project/src/store/`, which wraps `cas-store` (SQLite) with sync layers.

On Unix, `cas serve` owns a stable, bounded JSON-line front in `crates/cas-mcp-server/src/server/front.rs` and a private backend child in `crates/cas-mcp-server/src/server/backend.rs`. Standby backends negotiate initialize and the complete paginated tool catalog without starting the active runtime. A private, parent-validated control socket authorizes activation, idle acknowledgements and retirement. Replacement waits for both request directions and partial frames, confirms the new backend before retiring the old child, and never replays client calls. The front owns real session shutdown and records separate front/serving versions under `.cas/mcp-fronts/`; `factory_binary_skew.rs` accepts only live fingerprinted serving receipts. The existing factory identity guard and daemon SessionStart/startup/heartbeat adoption validate the original harness rather than treating the front as the harness. Startup and compatibility deferrals wait for a later installed identity; a drain timeout retries the same image at a later idle boundary. Schema mismatch diagnostics name the changed tool.

Automatic project-store discovery requires `.cas/cas.db` or `.cas/config.toml`
as a file, or the legacy `.cas/entries/` directory. `~/.cas/` also holds factory
IPC sockets; a socket-only directory is skipped during ancestor and worktree
discovery. An explicit `CAS_ROOT` still selects any existing directory.

Embedded daemon sockets retain `.cas/daemon.sock` for short canonical store
paths. Longer roots use `/tmp/cas-mcp-<uid>/daemon-<canonical-store-hash>.sock`,
with an owner-validated 0700 directory and a 0600 socket. Hooks, caller discovery
and hub idle-sync resolve the same canonical identity; the election lock remains
in the project store and cleanup removes only the pathname held by its lease.
The runtime socket location does not change `serve --sandbox` store fencing.

### cas-cli (main crate) — `cas-cli/src/`

| Module | Purpose |
|--------|---------|
| `main.rs` / `lib.rs` | Entry point, module declarations |
| `cli/` | Clap command definitions and handlers. `mod.rs` has the `Commands` enum — add new subcommands here. |
| `mcp/` | Re-exports `cas-mcp-server` and binds it to the application: `host.rs` implements `McpAppHost`, `daemon_hooks.rs` the factory daemon's MCP callbacks. The server, its tools and its embedded daemon live in `crates/cas-mcp-server/` |
| `hooks` | Re-exports `cas-hooks` (`pub use cas_hooks::*`), so `crate::hooks` and `cas::hooks` paths resolve unchanged, except the `#[doc(hidden)]` host seam `integration`, which only `cas-cli/src/ops/hooks_adapter.rs` names as `cas_hooks::integration` |
| `store`, `migration`, `knowledge`, `sync`, `history`, `hybrid_search`, `memory_migration`, `memory_recall`, `memory_secrets`, `ai_enrichment`, `duplicate_check`, `temp_hygiene` | Re-exported from `cas-project` at their old paths |
| `ui/` | Adapters that bind the factory runtime, the hub and message delivery to the application (`factory/`, `message_delivery.rs`, `server_ops_adapter.rs`). The TUI, its `components`, `widgets`, `theme` and `markdown` live in `cas-factory-runtime` and are re-exported here |
| `hub/` | Re-exports `cas_hub::hub`; the tests here need the installed application |
| `*_app_tests/` | Unit tests of the lower crates that need the whole installed application, one directory per crate |
| `config`, `builtins`, `bounded_process`, `logging`, `tracing`, `telemetry` and 18 other foundation modules | Re-exported from `cas-runtime` at their old paths, so `crate::config` and friends resolve unchanged |
| `worktree`, `artifacts`, `daemon`, `gates`, `qa_evidence`, `qa_pass`, `qa_registry`, `factory_preflight`, `prompt_revalidation`, `orchestration`, `consolidation`, `extraction` and the other factory operations | Re-exported from `cas-factory-ops` at their old paths. `coordination` is a facade that adds the CLI-only pieces (binding runtime, source reactions) |
| `cas-cli/src/ops/factory_ops_host.rs` | The `cas-factory-ops` host: implements `FactoryOpsHost` with the MCP, hook, UI, account and QA batch services the factory operations call back into, and installs it at load time and first thing in `main` |
| `accounts`, `account_registry`, `agent_id`, `worker_lifecycle`, `worker_task_queue`, `task_assignment`, `supervisor_notices`, `supervisor_continuity`, `state_snapshot`, `factory_worker_check`, `factory_target_cache`, `factory_delivery_wake`, `qa_batch`, `qa_impact`, `qa_ledger`, `qa_post_release`, `quality_ledger`, `release_reconcile` and the other workflow modules | Re-exported from `cas-workflow` at their old paths |
| `cas-cli/src/ops/workflow_host.rs` | The `cas-workflow` host: `Host` implements `WorkflowHost`, and each workflow module's hooks are implemented for it beside the CLI, MCP, hook and UI services they call. It installs at load time and first thing in `main` |
| `deliverable`, `theme`, `fixy`, `fast_lane`, `peer_ask_gate`, `epic_design_review`, `pending_delivery`, `pinned_lane`, `factory_autostaff`, `factory_candidate_queue`, `factory_standby`, `qa_traffic`, `qa_upkeep`, `retrieval_eval`, `retrieval_parity`, `sentry`, `supervisor_branch_recovery` and the other delivery modules | Re-exported from `cas-delivery` at their old paths |
| `cas-cli/src/ops/delivery_host.rs` | The `cas-delivery` host: `Host` implements `DeliveryHost`, and each delivery module's hooks are implemented for it beside the CLI, MCP, hook and UI services they call. It installs at load time and first thing in `main` |
| `cas-cli/src/ops/hooks_adapter.rs` | The `cas-hooks` host: `Host` implements `HooksHost` with the CLI, MCP, daemon and factory services the hook handlers call. It installs at load time and first thing in `main`; `cas-hooks` refuses a second, different host, and `cas` is the only package allowed to depend on `cas-hooks` |
| `crates/cas-factory-runtime/src/factory/daemon/runtime/delivery/provenance.rs` | Writes the one-shot provenance envelope the factory's PTY delivery registers before it injects a machine prompt; `cas_hooks::delivery_provenance::consume` reads it. The writer is private to that module and only `cas` may depend on the crate, so no other package can mark an undelivered prompt as machine-sent |
| `bridge/` | Local helper server for external tool integration |
| `cloud` | Cassy Cloud (optional): re-exports `cas-cloud` and the `cas-workflow` peer coordination modules (claims, crown, presence, peers, peer mailbox, shutdown) at their old `crate::cloud` paths; `CloudSyncer` adds the CLI pull hooks |

### Workspace Crates — `crates/`

| Crate | Purpose |
|-------|---------|
| `cas-types` | Shared data types (Entry, Task, Rule, Skill, Agent, etc.) |
| `cas-store` | SQLite storage layer — trait definitions (`Store`, `TaskStore`, `RuleStore`, `KnowledgeStore`, etc.) and their SQLite implementations. `knowledge_store.rs` is the odd one out: it keeps page *index rows* in SQLite and page *bodies* as markdown on disk. |
| `cas-search` | Search infrastructure: `Bm25Index` (Tantivy), `LmdbVectorStore` (heed) and score-combination helpers. Local search is **BM25-only** — the vector store and `HybridSearch` are wired but have no local embedder, so semantic ranking is cloud-gated. |
| `cas-core` | Core business logic, hooks framework, temporal/artifact search types, skill/rule syncing |
| `cas-cloud` | Cassy Cloud client below the composition root: push/pull sync (`syncer/`), agent coordination, auth, device identity, embeddings drains, project aliases, team registration and task proposals. CLI-only pull work (proof notes, QA receipts) plugs in through `syncer::pull::PullHooks`. |
| `cas-repo-facts` | Which repository and branch a task belongs to: the bounded repository probe, work-target resolution, epic lanes, the project scope, a task's evidence directory and cited bundle, release and review-finding labels. `cas-factory-ops` and the crates above it read them directly, with no host. |
| `cas-project` | The project layer: `store/` (finding the `.cas/` root in `detect.rs`, `syncing_*.rs` wrappers that queue entry, skill and task changes for Cloud sync, `syncing.rs` that also writes rules to `.claude/`, saves committed with their queued push), `migration/` (forward-only schema migrations, `migrations/m001` to `m317`; `detector.rs` introspects the existing schema), `knowledge/` (the project wiki's distillation: `sources.rs`, `chunk.rs`, `prompt.rs`, `llm.rs` with the `ScriptedLlm` mock, `merge.rs`, and `run_distillation` in `pipeline.rs`), `sync/` (rules and skills to `.claude/`), `hybrid_search/`, `history/`, memory recall and secrets, and the Cloud configuration, embeddings and sync queue in `cloud/`. |
| `cas-factory-ops` | Factory operations below the composition root: worker worktrees and git, artifacts and proof publication, binding coordination, the background daemon, approval gates, QA evidence, passes and registry, factory preflight, prompt revalidation, scratch and orchestration names. Calls into the application (MCP handlers, hooks, UI, accounts) go through `host::FactoryOpsHost`, which `cas` installs; its own unit tests get a neutral host, and tests that need the application live in `cas-cli/src/factory_ops_app_tests/`. |
| `cas-landing` | What landing a delivery reads: a tip's CI from GitHub check runs, the declared merge target and close target, which commits are a task's own or another task's, the delivery branch and published tip, the verification cycle, the recorded close refusal and the review tier of a set of paths. `cas-workflow`, `cas-delivery`, the MCP server and the daemon call these directly, with no host; the merge, close and worktree handlers stay in `cas-mcp-server`. |
| `cas-review-facts` | What reviewing a delivery reads: its verdicts and the verifier dispatch text, the ruling repeated rejections owe and the notice that holds the task, the failing tests CI named, an epic's assembly proof, whether a tip is the worker's own pushed delivery, tips a task returned, check-runs still holding a wake, the operator's own Commander message and an epic's branch name. The MCP server, the daemon and the CLI call these directly, with no host; the review engine that runs the verifier and records its verdict stays in `cas-mcp-server`. |
| `cas-workflow` | Workflow above the factory operations: accounts and account selection, agent identity, peer coordination (`cloud`), worker lifecycle and task queue, task assignment and ownership, supervisor notices, continuity, auto-clear and message wakes, state snapshots, factory worker checks, capacity, isolation, build guard and routing, target cache, delivery wake, binary skew, CI retry, deterministic red, backlog hygiene, issue reconcile, finding triage, and the QA batch, impact, ledger, walk progress and post-release work. Calls into the application go through `host::WorkflowHost`, which `cas` installs; each module's `Application` dereferences to it. Unit tests that need the application live in `cas-cli/src/workflow_app_tests/`. |
| `cas-delivery` | Delivery above the workflow: deliverable reports and captures, themes, Fixy sync, the fast lane, peer-ask and design-review gates, pending delivery, pinned lanes, factory autostaff, candidate queue, standby, permission relay, context reset and tool readiness, QA seed, traffic and upkeep, retrieval evaluation and parity, Sentry, supervisor branch recovery, account links, DB branches, model evaluation and the other delivery modules. Calls into the application go through `host::DeliveryHost`, which `cas` installs; each module's `Application` dereferences to it. Unit tests that need the application live in `cas-cli/src/delivery_app_tests/`. |
| `cas-notices` | Messages, wakes and holds: which supervisor hears about a task, why a task is held, close recovery wording, message provenance, and the teams inbox, reminder, CI run and director prompt forms their writers and readers share, with the delivery deadlines. The daemon, MCP server, hub, hooks and CLI call it directly, with no host. Sending a message, waking a pane and closing a task stay above it. |
| `cas-observe` | What each worker is doing: its registry row and transcript by name or account, the Codex, Claude, Grok, agy and OpenCode turn records, context use, usage-limit evidence, child-process progress, and parking a dead worker's tasks with the notice to its supervisor. The daemon, MCP server, hooks and CLI call it directly, with no host. Starting, stopping and registering workers stays above it. |
| `cas-recovery` | Records about dead and retired workers: the lock a worker's close shares and its shutdown holds alone, retiring a dead worker's registration, leases and mail, parking the tasks of a worker stopped on request, and relaying or folding its death notices. The daemon, MCP server and CLI call it directly, with no host. Stopping a process stays above it. |
| `cas-sessions` | Session, server and process records: factory session files and names, session metadata, registered servers, worker process groups, cgroups, the orphan scan, relay tokens, the provisioner build and queued Commander messages. The daemon, MCP server, hub, hooks and CLI read them directly, with no host. Records and reads only: starting, stopping or killing a process stays in `cas-factory-runtime`. |
| `cas-hooks` | Harness hook handling above the workflow and delivery crates: hook event dispatch (SessionStart, Stop, PreToolUse, PostToolUse, UserPromptSubmit and the rest), the tool guards in `handlers/handlers_events/` (`pre_tool`, `publication_gate`, `worker_denied_tools`, the workspace contract), the Stop flow, prompt capture, session context and its `scorer.rs` ranking, turn context and factory inbox surfacing. Calls into the application go through `integration::HooksHost`, which `cas` installs. Unit tests that need the application live in `cas-cli/src/hooks_app_tests/`. |
| `cas-mcp-server` | The MCP server behind `cas serve`: `server/` (`CasCore` with cached `OnceLock` stores, the front and backend), `tools/` (17 action-dispatched tools: `memory`, `task`, `rule`, `skill`, `coordination`, `factory`, `search`, `system`, `verification`, `knowledge`, `team`, `pattern`, `spec`, `artifact`, `theme`, `guide`, `fixy`; plus `mcp_search` and `mcp_execute` when a proxy is configured) with handlers in `core/` and `service/`, `daemon.rs` (embedded maintenance) and `socket.rs` (the socket hooks use to reach the daemon). The merge, close, review and worktree handlers are here. Calls into the application go through `host::McpAppHost`. Only `cas` may depend on it. Unit tests that need the application live in `cas-cli/src/mcp_app_tests/`. |
| `cas-factory-runtime` | The factory daemon and its client, the director, supervisor commands and the factory TUI. Only `cas` may depend on it. Its tests run in this crate; a test that needs the whole installed program is written in `cas-cli/src/factory_app_tests/` and borrows this crate's fixtures through the `test-support` feature. |
| `cas-hub` | Commander's machine hub: the local HTTP and WebSocket routes, pairing and device auth (`auth/`), project discovery, launches, conversations and usage. `cas` installs its service hosts. |
| `cas-runtime` | Runtime foundation below the composition root: configuration (`.cas/config.toml` is the only format written; a legacy `.cas/config.yaml` is migrated once and renamed to `config.yaml.bak`), the builtin catalogs (assets stay in `cas-cli/src/builtins/`), bounded processes, git and GitHub primitives, logging, tracing and telemetry |
| `cas-mcp` | MCP protocol types and request/response models |
| `cas-mcp-proxy` (package `code-mode-mcp`) | Connects to upstream MCP servers, catalogs their tools and dispatches calls |
| `cas-claude` | Headless Claude Code client: runs `claude --print` and reads its JSON stream |
| `cas-operator-crypto` | HPKE envelopes for the Commander operator inbox |
| `cas-factory` | Factory config, director, routing, notifications |
| `cas-factory-protocol` | Row, snapshot and style types for rendered panes |
| `cas-mux` | Terminal multiplexer layout and rendering (side-by-side/tabbed agent views) |
| `cas-pty` | PTY management for agent terminal sessions |
| `cas-recording` | Terminal session recording and playback |
| `cas-code` | Code analysis via tree-sitter |
| `cas-diffs` | Diff rendering, syntax highlighting |
| `cas-tui-test` | TUI testing framework |
| `ghostty_vt` / `ghostty_vt_sys` | Virtual terminal parser (based on Ghostty) |

### The memory surfaces — one map

Cassy stores agent-facing knowledge in seven distinct surfaces. They are not tiers of one thing; each has its own store, its own write path, and its own retrieval channel. The recurring confusion this table exists to end is "which one do I write to, and who will ever read it back?"

| Surface | What it holds | Stored where | Written by | Read back by |
|---------|---------------|--------------|------------|--------------|
| **Entries** (memories) | Free-form learnings, preferences, observations, opinions. Belief-typed (`Fact` / `Opinion` / `Hypothesis`) with a confidence score. | `entries` table in `.cas/cas.db` | `memory` MCP tool, extraction from sessions | `search` MCP tool, SessionStart injection via `crates/cas-hooks/src/scorer.rs` |
| **Rules** | Normative constraints ("always…", "never…") with optional path globs and auto-approve grants. | `rules` table; proven rules also synced to `.claude/rules/cas/` | `rule` MCP tool | Claude Code reads the synced markdown directly; also BM25-searchable |
| **Skills** | Procedural playbooks — a `SKILL.md` body plus references. | `skills` table; synced to `.claude/skills/`. Builtins ship from `cas-cli/src/builtins/skills/` in three harness flavors (claude / codex / grok). | `skill` MCP tool, builtin sync on `cas init` | The harness loads them as Agent Skills; also BM25-searchable |
| **Entities** | Extracted proper nouns (person, project, technology, file, concept, …) and their mentions — the join layer between prose and code. | `entities`, `entity_mentions`, `relationships` | `search action=entity_extract`, background extraction | `search action=entity_list` / `entity_show` |
| **Code index** | Symbols and files parsed by tree-sitter, plus code↔memory links. | `code_symbols`, `code_files`, `code_relationships`, `code_memory_links` | Daemon code-index cycle (60s), `cas index` | `search action=code_search` / `code_show` / `grep` |
| **Knowledge pages** | The distilled project wiki: LLM-written prose about *this repo*, with source provenance and a user-sovereignty lock. | Index rows in `knowledge_pages` + `knowledge_sources`; **bodies are markdown files on disk** under `.cas/knowledge/<type>/<title>.md` | `cas knowledge build` (distillation), `knowledge action=write` (hand-authored, always `locked=1`) | `knowledge` MCP tool (`search`/`read`/`list`), `cas knowledge search\|read` |
| **Artifacts** | Files a task published — a PDF report, a capture, a log bundle — with the digest and size measured locally before upload. The pre-signed upload URL is never stored; `cloud_url` is the durable location the server returns at complete. | `artifacts` table; bytes live at their original path and, once uploaded, in Cloud storage | `artifact` MCP tool, `cas artifact publish` | `artifact action=show`/`list`, `cas artifact show\|list` |
| **Patterns** | Cross-project personal/team conventions. | **Not local** — Cassy Cloud, reached over the `/api/patterns` HTTP surface | `pattern` MCP tool | `pattern` MCP tool (requires login) |

Memory entries use opaque `mem-` IDs containing 128 random bits, generated at
the shared `Entry::generate_id` seam by SQLite, Markdown and mock stores. Legacy
`YYYY-MM-DD-N` IDs remain readable and syncable. Both personal and team pulls
preserve independent legacy memories when a counter ID collides: different
immutable creation timestamps plus different titles or bodies cause the incoming
memory to receive a deterministic recovery ID, derived from the old ID and its
creation instant. The incumbent stays intact, and an attributable recovered row
is queued in the pull's own scope. An unchanged replay does not enqueue it again.
Matching creation timestamps retain ordinary last-write-wins editing; independent
historical births at exactly the same timestamp cannot be distinguished from
edits with the legacy fields. Identical title/body duplicates still dedupe.
Alias folding itself belongs to Cloud (tracked in petra-stella-cloud#163), which
must preserve distinct rows before they reach the client.

**`locked` is a one-way promise to the user.** `set_locked` is the only way the bit moves; the `knowledge action=write` MCP handler goes unlock → write → lock.

`.claude/CODEMAP.md` and `docs/PRODUCT_OVERVIEW.md` are **views over this surface, not a parallel one**: both are ordinary distillable sources, so the `codemap` and `project-overview` skills query `cas knowledge search` before regenerating and run `cas knowledge build` after writing, which turns each doc into a page plus a source-ledger entry.

`cas knowledge build --dry-run --json` returns report counts and `pending_sources`, the complete ordered list of paths that need distillation before the `--max-sources` cap. `sources_deferred` counts paths beyond that cap. Plain dry-run output lists the same plan. Previews make no model calls and do not change knowledge pages or source ledger rows, so a caller can check whether CODEMAP is among the first five sources before running a bounded build.

**Search reality check:** every "search" above except the knowledge surface goes through the live Tantivy BM25/hybrid implementation in `crates/cas-project/src/hybrid_search/` (doc types `entry`/`task`/`rule`/`skill`/`spec`/`code_symbol`/`code_file`). `cas-core/src/search/` supplies only shared temporal/artifact types. The knowledge surface has its own SQLite FTS5 index instead. **Neither is semantic on its own.** There is no local embedder; the semantic channel exists only when the cloud does — see below.

### The local/cloud boundary for project knowledge

**Local is the source of truth. The cloud is an optional enhancement, never a dependency.** Concretely:

| Concern | Owner |
|---|---|
| Pages, bodies, provenance, the `locked` bit | **Local** — SQLite + markdown on disk. Fully functional with no account, no network, no cloud build. |
| Embedding vectors | **Cloud computes, local caches.** `crates/cas-project/src/cloud/embeddings.rs` posts page text to `/api/embeddings` and stores the vectors in an LMDB cache under `.cas/index/knowledge-vectors/`. |
| Team distribution of pages | **Cloud transports.** `crates/cas-cloud/src/syncer/knowledge.rs` pushes/pulls pages over the existing `/api/sync` endpoints. |

Rules that keep that boundary honest:

- **Personal push is incremental and root-bound.** `cas cloud push` and the push leg of `cas cloud sync` read only the personal `sync_queue` in the supplied Cassy root; they do not rescan or re-send the local corpus. The same root supplies `cloud.json`, `config.toml` canonical-id resolution, and `cas.db`, so a push planned for project A cannot consume project B's rows or label them with project B's id. Successful rows are deleted from the queue; failed or server-skipped rows remain retryable. `--entries-only` and `--tasks-only` filter the queue before its batch limit and send no sibling entity kinds.
- **Dry-run describes the next queue batch, not an invented snapshot.** Its JSON includes `source = "sync_queue"`, the root, canonical project id, scope, per-kind counts, batch limit, and `batch_limit_reached`. A count exactly equal to the limit is explicitly saturated: it is the number in the next attempt, not a claim about the full backlog. The old newest-10,000 snapshot windows (and their inaccurate “last 90 days” labels) are not part of push planning.
- **Personal request limits are measured in bytes.** Queued upserts are split using the fully serialized envelope, then checked again after gzip. The default pre-gzip budget is 4 MiB and the hard cloud gzip ceiling is 4 MiB; fixed item-count chunking is not used for personal push.
- **Foreign-row cleanup preserves unrelated queued work.** `cas cloud purge-foreign` exempts queued rows in its classified delete set: deleting an attributed foreign replica is deliberate cleanup, even when an older client enqueued it. The exemption matches entity kind and ID, plus dependency edges touching deleted tasks. Every other queued row survives and is reported as information, including entry metadata and non-content kinds; it never causes an `unpushed_rows` refusal. Dry-run and successful apply JSON expose the numeric `non_overlapping_queued_changes` count. Queue read, schema and row-decode failures still abort inspection; an absent queue table means zero rows. Pull freshness, majority-foreign and proven-rule guards retain their existing `--force` rules, and purge preserves the queue itself.

- **No auth ⇒ no calls, no files, no channel.** `KnowledgeEmbedder::from_config` returns `None` when logged out, and every caller treats `None` as "this installation has no semantic channel" rather than a degraded mode. No LMDB environment is created. This is the same shape as the `dims = 0` provider-absent pattern: unconfigured storage is never materialised.
- **`has_semantic()` tells the truth.** `HybridSearch::has_semantic` is true only when a channel is attached *and* vectors are actually cached. A configured-but-empty channel still reports false, so `SearchWeights::for_capabilities` keeps redistributing that weight to the live channels instead of allocating mass to a channel that can only return nothing.
- **Never cache a zero vector.** A provider that fails soft would otherwise poison the cache with a vector equidistant from every query. Zero vectors are rejected and the page keeps `pending_embedding = 1`, so the next run retries it.
- **A model change forces a reindex.** The cache is tagged with `{provider, model, dims}`; on mismatch it is wiped and `mark_all_pending_embedding` re-arms every page. Vectors from two models are not comparable, and mixing them corrupts ranking silently.
- **The `locked` bit rides the wire and is honoured on arrival.** Incoming pages are applied through `commit_ingest`, whose `WHERE knowledge_pages.locked = 0` guard means a teammate's copy can no more overwrite a page you locked than distillation can. A page locked upstream arrives locked.
- **Pulled pages always arrive `pending_embedding = 1`.** A teammate's vector lives in a teammate's cache; this machine embeds the page itself or it is semantically invisible here.
- **Embedding requests chunk at 32 inputs, and that cap is a constant, not a literal.** `MAX_EMBED_INPUTS_PER_REQUEST` is the endpoint's hard cap; `embed_pending_pages` splits its page budget into chunks of it and `embed_batch` refuses a longer input list outright. `DEFAULT_EMBED_BATCH` is a *page* budget per invocation, a different number with a different job. They were once both `32` at two call sites, which is exactly how "one request with every page in it" survived: the cap looked enforced and wasn't.
- **An embedding run that did not do its job says so.** A request failure is reported through `EmbedReport::request_errors` with the unattempted pages counted as `deferred`, never downgraded to a `tracing::warn!`. `cas cloud sync` prints the problem and the store-wide `pending_after` count, so "0 embedded" can never read as "nothing to do". A `404`/`501` is classified as `capability_absent` — a boundary of the installation to state plainly, not an error to alarm about.
- **One response shape.** `/api/embeddings` returns flat `{"embeddings": [[..]]}`. The client accepts that and nothing else: an OpenAI-style `data[].embedding` fallback used to make an unrelated `data` array parse as a list of empty vectors rather than fail.
- **The knowledge pull carries `team_id` when there is one.** Project scope alone does not partition teams: a user in two teams that share one `project_canonical_id` would otherwise pull the union of both teams' pages. A teamless install sends no `team_id` and is unaffected.

- **Every pulled row is re-checked against the local project before it is written.** The knowledge pull runs the same `entity_matches_project` guard as every other entity type — one shared definition of "is this row mine", not a second implementation that can drift. Foreign and unscoped rows are refused *at ingest* and counted in `KnowledgePullReport::refused_foreign` with their ids; they are never written and never silently dropped. This matters more for pages than for anything else: pages merge on `rel_path` into both `cas.db` and disk, so a foreign page with a colliding path would overwrite the local body. Migration m226 records accepted cloud provenance in `knowledge_pages.origin_project_id` so doctor can audit it afterwards, but detection after the fact cannot undo that write.
- **A push the server refused does not advance the watermark.** The knowledge push has no per-row queue to leave un-marked, so the watermark is its only retry lever: advancing it past a page the server rejected under the locked guard would mean that page is never offered again until a human happens to edit it.
- **The pull watermark is the server's `pulled_at`, never the local clock.** Client wall-clock skew would silently widen or narrow the next `since` window, and rows created in the gap would never be pulled again. When the server sends no `pulled_at` the mark is left alone, so the next pull re-requests the same window rather than skipping it.

**Canonical-id equality is byte-exact, on both sides of the wire.** This is a protocol invariant, not an implementation detail, and it is pinned by `canonical_id_equality_is_byte_exact_by_protocol` in `pull.rs`. Two things follow:

- Normalizing (lowercasing, trimming, stripping a trailing `/`) would not be a convenience — it would **merge two distinct projects** permanently and unattributably. The server deliberately refused to normalize for the same reason.
- The client-side check is the **second** line of defence. The server filters on the id the client *sends* and echoes the stored column, so an id divergence never presents as a rejected row: the client gets an **empty envelope, indefinitely, with no warning on either side**. Silent starvation, not contamination. When sync "returns nothing", suspect an id mismatch upstream rather than assuming the row filter is eating data.

Personal and team pulls repeat a skipped remote-close warning while the local
task remains awaiting merge under the same recorded lifecycle guard. Three
policy skips are excluded on both first and later pulls: configured `LocalWins`
honors the operator's choice; a remote row that does not supersede the local
revision has no newer authority; owner-wins rejects a non-owner replica. They
remain ordinary conflict counts and journal evidence where recorded, without
the repeated lifecycle-guard warning. Reading those advisory warnings happens
after data and cursor application; a read failure is listed in the pull's
errors and leaves the pull successful (cas-963f).

**What page sync does NOT cover** (boundaries by construction, not gaps to paper over):

- **Knowledge-page delete uses tombstones, never the generic DELETE route.** A local or provenance-cascade delete writes a durable ledger row and emits `{ id, deleted_at }` under `knowledge_tombstones` in the normal push envelope. Pull applies tombstones before page records, retains the guard after delivery, and therefore refuses any stale page record with the same id rather than resurrecting it. Every pulled tombstone is project-scoped before it can touch disk. A locally locked page is preserved with its body; only explicit local operator action may delete it. The generic `DELETE /api/sync/{type}/{id}` path remains unsuitable for `knowledge_page` because it cannot provide those retention, scope, lock, or no-resurrection guarantees.
- **Account- and global-scope pages have no wire identity.** `project_id` is `NOT NULL` server-side and the client fails closed without a canonical id, so a page outside a project simply does not sync.

### Key Patterns

**Store trait hierarchy**: `cas-store` defines traits (`Store`, `TaskStore`, `RuleStore`, `SkillStore`, `EntityStore`, `AgentStore`, `VerificationStore`, `WorktreeStore`). Each has its own SQLite type: `SqliteStore` implements `Store`, `SqliteTaskStore` implements `TaskStore`, and so on. `crates/cas-project/src/store/` wraps these with sync decorators.

**CasCore (MCP server)**: Lives in `crates/cas-mcp-server/src/server/mod.rs`. Caches all store instances in `OnceLock` fields — each store type opened exactly once per server lifetime. Has an embedded daemon for background maintenance: code re-index every 60s, agent heartbeat every 30s, full maintenance every 30min, cloud sync on its own interval. It does **not** generate embeddings — `daemon::indexing::run_embedding_cycle` is a no-op stub kept for signature compatibility.

**`cas serve` project-root resolution** (`crates/cas-mcp-server/src/server/runtime.rs::resolve_mcp_serve_root`): Priority order: (1) `CLAUDE_PROJECT_DIR` env var — Claude Code 2.1.139+ sets this when spawning a stdio MCP server, eliminating cwd-mismatch failures; (2) `CAS_ROOT` env var (explicit override); (3) git-worktree detection; (4) directory walk from cwd. Falls back silently to (2)–(4) when `CLAUDE_PROJECT_DIR` is unset or points at a non-existent path.

**Mutation responses**: Request-scoped receipts carry the actual merge SHA and
publication or task disposition. Synchronous merge and close handlers execute on
the blocking pool so their commit watcher remains runnable. Published merges and
checked parks/closes can answer immediately while the same handler completes
follow-up; its result is retained as a task note. Intermediate audit writes never
authorize a completed close. Inclusive phase timings distinguish gate work from
post-commit continuation without adding a gate.

**CasContext**: In `crates/cas-project/src/store/mod.rs`. Resolves the `.cas/` directory once at CLI entry points and passes it through — enables deterministic test behavior.

**Hook scoring**: `crates/cas-hooks/src/scorer.rs` ranks context items (memories, tasks, rules, skills) by relevance for injection into SessionStart context, staying within a token budget.

**Factory worker commit guard** (`crates/cas-hooks/src/handlers/handlers_events/pre_tool.rs`, `check_worker_git_commit_scope`): Fires for ALL factory workers (`CAS_AGENT_ROLE=worker` + `CAS_FACTORY_MODE`) on every `git commit` / `git merge` Bash command. Denies commits to protected branches (`main`, `master`, `staging`, detached HEAD) regardless of whether the worker has an isolated worktree (`CAS_CLONE_PATH`). Isolated workers also get a cwd-outside-worktree guard. Non-isolated (standalone-task) workers that run in the shared primary checkout are therefore prevented from committing to `main` (cas-ba04 fix). The only bypass is switching to a non-protected branch — `--no-verify` does NOT bypass this guard (it only skips git hooks, not the Claude Code PreToolUse harness).

**Team scope resolution chain** (`crates/cas-project/src/cloud/config.rs::active_team_id`, cas-ea2f5): When a write is dual-enqueued to the team push queue, the team UUID is resolved at `open_store` time via a four-step chain. (0) Kill-switch: if `team_auto_promote = Some(false)` in the project `.cas/cloud.json`, the result is always `None` — no team dual-enqueue regardless of other config. (1) Project-level explicit override: `team_id` in the project `.cas/cloud.json` wins unconditionally; set via `cas cloud team set <uuid>`. (2) User default: `default_team_id` in `~/.cas/cloud.json`, populated by `cas cloud team default <slug>` or automatically by `fetch_and_cache_teams` (`crates/cas-cloud/src/me.rs`) on `cas login`. (3) Implicit single-team auto-pick: if `teams[]` has exactly one entry and no `default_team_id` is set, that team is used automatically — no configuration needed. (4) `None` — ambiguous (0 or ≥2 teams without a nominated default) or not logged in. The testable inner `active_team_id_with_user_config(user_cfg: Option<&CloudConfig>)` accepts an injected user config for unit tests without disk I/O; the production `active_team_id()` reads from `user_level_cloud_json_path()` (honours the `CAS_USER_CLOUD_JSON` test-seam env var).

### Shutdown ownership and dead registrations

`factory action=shutdown_workers` uses each worker registration's factory
session as the shutdown boundary. A dead or already-shutdown worker remains
addressable even after its pane disappears or the launch-time
`CAS_FACTORY_WORKER_NAMES` roster stops naming it. Other sessions and non-worker
roles stay outside that boundary; non-factory callers retain legacy roster
filtering. Task/worktree safety and `force` validation run before cleanup.

Accepted shutdown requests re-read all same-name registrations and retire them
only if none is supervision-live (fresh Active/Idle heartbeat or live process).
Dead registrations need no pane. Outstanding direct notifications to their name,
agent IDs and harness session IDs are cancelled with a shutdown reason; shared
broadcasts, other sessions and recipient-read/acknowledged messages remain intact.
Cancellation stamps the typed `shutdown_cancelled` reason, preserves prior
transport evidence and never fabricates an ack.
This explicit withdrawal can move a transported-but-unread row to `suppressed`;
the generic monotonic delivery-stage API keeps its existing transition rules
and late callbacks cannot revive cancelled mail. Positive stop-N requests skip
already-shutdown registrations; explicit and all-worker requests can clean them.
The daemon uses the same retirement path if a pane disappeared before consuming
the queued request. This path preserves worktrees and uses existing orphan
recovery for any held tasks; live worker termination stays with the daemon.

### Factory context when a prompt hook is silent

Claude's `UserPromptSubmit` remains the primary context channel. If it does
not run, the first synchronous `PostToolUse` hook or successful CAS MCP tool
response recovers inbox messages. Both channels use
`crates/cas-hooks/src/turn_context.rs`: the latest external prompt in a bounded Claude
transcript tail supplies `promptId`, and a locked per-session receipt prevents
repeated tools from reopening the inbox. Normal prompt hooks
record the same identifier. Recovery performs no embedding-provider requests
and never captures transcript text into attribution or memory stores.

`cas doctor` reports recent observed prompt-hook misses from these receipts;
missing attribution rows alone are not evidence because supervisors omit them
intentionally. Recovery needs a readable Claude transcript; missing or foreign
transcripts do not authorize context delivery. Custom PostToolUse matcher
filters still apply, while the generated default covers all tools.

Project matcher defaults and their compatibility projection live in
`crates/cas-runtime/src/config/hooks.rs`. The hook writer used by `cas init`, `cas hook configure`
and `cas update --sync` recognizes saved legacy default sets and emits the
current defaults in canonical order, without rewriting `.cas/config.toml`.
The old PostToolUse set (`Write`, `Edit`, `Bash`) becomes `*` so the first
Read or MCP result can recover context (cas-b8f6). The old PreToolUse defaults
gain Slack policy, `AskUserQuestion` and `Agent`: their factory guards in
`handlers_events/pre_tool.rs` must still receive calls (cas-afe9 and the
supervisor worktree-spawn guard). Sets that differ from those historical
defaults retain their custom filters. Disabled hooks retain their behavior;
Slack policy remains independent of ordinary PreToolUse enablement. Factory
role settings and Codex's Bash-only tool-hook projection keep their own
harness-specific coverage.

### Cloud alias-fold memory IDs (rule v1)

Cloud owns alias-family folding and computes `<old-id>-fold<12 lowercase hex>`
from its scoped family and memory identity (petra-stella-cloud#163, PR #169).
Cassy accepts the rewritten `data.id` as an opaque identity; it does not compute
Cloud destinations. `cli/cloud.rs::execute_project_adopt_aliases` only adopts
**task** origins. `crates/cas-cloud/src/project_aliases.rs` caches project registry aliases;
neither path folds or renames memories.

The memory identity paths are:

- `cas-types::Entry::generate_id` creates random `mem-` IDs; SQLite, Markdown,
  mocks and the CLI/MCP callers delegate to it. Existing IDs stay unchanged.
- `crates/cas-cloud/src/syncer/entry_identity.rs::legacy_counter_id`, `recovery_id`,
  `prepare_pulled_entry` and `verify_recovery_birth` implement the independent
  local `-recovered-` namespace for colliding legacy counters. Known-birth hashes
  remain unchanged. Unknown births use title/body instead of a synthetic date.
- Both HTTP pull loops in `crates/cas-cloud/src/syncer/pull.rs` deserialize the rewritten ID,
  then `upsert_entry_lww`/`merge_entry_lww` preserve it. The occupied-fold guard
  recognizes only the final `-fold` plus 12 lowercase hex characters, without
  stripping or reconstructing the ID. Sharing a known birth or identical
  title/body remains ordinary last-write-wins.
- If a fold destination holds a distinct memory, the incumbent remains intact
  and `preserve_fold_conflict` journals both copies as `fold_conflict`. It is a
  consumed local conflict: the watermark advances and later rows still sync.
  Sync/status and doctor warn; `cas cloud conflicts --json` exposes both copies.
- Missing/null `created` deserializes to a reserved year-1 UTC sentinel in typed
  Entry/SQLite storage. It never proves a shared birth and is omitted on JSON
  serialization, so an edit/push does not invent an immutable identity. Human
  memory date text labels it `unknown`; search provenance uses a null creation
  date, and chronological lists keep undated rows last in either direction.
  Date-based retrieval/decay ignores the placeholder as creation evidence.
- SQLite stores IDs verbatim, `SearchIndex::index_entry` indexes them verbatim,
  memory MCP resolution uses the full store key, and `SyncingEntryStore` queues
  edits under that same key. Personal/team push transports those queued IDs.
  The search ID extractor recognizes task/rule/skill shortcuts only; it never
  strips a memory's fold suffix. Legacy `p-`/`g-` context display prefixes are
  presentation only.

`crates/cas-cloud/src/syncer/cloud_rekey_vectors.json` contains actual Cloud 193102b function
outputs, including its Alpha/Beta test vectors. Named `cas_e29c_` tests consume
those rows through personal and team HTTP pulls, SQLite, Tantivy, editing,
compressed HTTP pushes and replay. No client alias-fold calculator is added.

## Managed project files

`project_files::ignored_paths` is the ownership inventory shared by init/update,
Git reconciliation and doctor. Consumer repositories use the following policy;
the Cassy authoring checkout retains its tracked rendered fixtures.

| Classification | Files | Ownership boundary |
| --- | --- | --- |
| Managed and ignored | Exact installed builtin catalog paths for each enabled harness; `.claude/skills/cas/SKILL.md`; generated store rules in `.claude/rules/cas/`; database skill SKILL.md projections; `.cas/` runtime state and Codex `hooks.toml.cas-lock` / `config.toml.cas-lock`; `.env.worktree`; `.fallow/` | Source catalog/store owns the generated file. Untracking keeps its working copy. Retired managed files already pruned from disk are removed from the index. |
| Managed and ignored when purely derived | Root `AGENTS.md` containing only the CAS block, or explicitly generated from CLAUDE.md | An AGENTS.md with project-authored text stays tracked; only its CAS block is owned. |
| Project tracked | `.gitignore`, `CLAUDE.md`, mixed `AGENTS.md` | Only the delimited Cassy block; surrounding project bytes remain unchanged and unstaged. |
| Project tracked | `.claude/settings.json`, `.mcp.json`, `.codex/config.toml`, `.codex/hooks.json` | Cassy hook commands, permissions, statusline and MCP entries; project hooks and configuration keys are preserved. |
| Project tracked, project customizable | `.env.worktree.template`, `scripts/worktree-boot.sh` | Only exact generated templates are eligible for the initial automatic commit. Subsequent customization belongs to the project. |

Before any managed-file writer runs in a consumer checkout, update defers on
trunk, the detected default, the configured epic base, and `epic/*`. An
unreadable branch policy also defers. This leaves tracked and ignored
projections, the index, and Git refs untouched. The receipt reports
`managed_files.outcome: "deferred"`, zero staged/untracked counts, a null
commit, and a warning. The multi-project sweep reports a partial refresh, not
an install failure; other phases, including store maintenance, can still run.

To apply the pending projection, create a repair branch from the reviewed
published base in an isolated linked checkout, run `cas update --sync` there,
review the result, and submit a normal PR. Explicit sync in a linked checkout
of the same repository uses that checkout with the authoritative shared Cassy
store. It never creates a branch, switches checkouts, or pushes.

Before writing on a repair branch, update checks for unmerged paths, symlinks, malformed documents,
namespace conflicts and local edits to managed content. Each conflicting path
is reported and preserved in both the worktree and index while unrelated files
continue to sync. The same exclusion reaches configuration writers, store
projections, builtin installation/pruning and index reconciliation. Symlink
ancestors exclude their entire subtree; an ignore-policy conflict also defers
untracking rather than overriding the project's exception.

Successful writes record hashes of Cassy's owned fragments under
`.cas/cache/managed-project-writes.json`, so a later renderer change recognizes
its own prior output even when that output was only staged. Pre-receipt Claude
settings can combine committed owned fields with the current generated fields,
including the known statusline migration, without inventing a user conflict. Ordinary project edits
outside the owned portions remain in the worktree; selective index blobs are
rendered from index-side project content so those edits never enter Cassy's
commit. Existing staged project work is preserved: update stages the repair and reports
that a commit is pending. A previous sync’s staged changes are eligible for commit
only when their content and modes contain exclusively managed changes relative to HEAD. Partial-sync conflicts and pending commits remain explicit warnings in the
compact multi-project summary. SessionStart lists the preserved paths without
claiming that all skills stopped syncing.
Git index lock failures name the resolved lock path (relative to the project
when possible), its age and a busy, stale or unknown ownership finding. Only a
lock at least one hour old, with no Git process or open holder observed by
successful bounded `ps`/`lsof` probes, is called stale. Unavailable or uncertain
probes remain unknown; unrelated Git processes conservatively count as busy.
Update never removes a lock. Recheck writers before manually removing the exact
stale lock and retrying; recent/live locks require waiting, unknown ownership
requires inspection.
With only managed changes staged on an eligible topic branch, sync owns one
`chore(cas): sync managed files to vX.Y.Z`
commit with a command-scoped Cassy author identity. The same check compares
project content inside mixed instruction/configuration files, not just their
paths, so staged project edits are never included. A rerun commits pure managed
staging left by an earlier sync even when no renderer changes remain.
Detached HEAD and existing merge/rebase state leave the repair staged rather
than creating a commit. When legacy managed staging blocks `worktree_merge`,
preserve and review the residue outside the shared target, apply any needed
repair through the topic branch and PR, then clear the reviewed residue from the
shared checkout before retrying. Mixed project staging retains the ordinary
residue refusal. A committed repair prints a local-only next step: push it to origin and
open a normal PR. Doctor checks the default branch against its configured
upstream and warns about unpublished Cassy-authored reconcile commits, including
when invoked from a worker branch. Spawn/lane divergence refusals name these
commits only when every local-only commit on the implicated side is a Cassy
repair; their existing ancestry and preservation rules remain unchanged.
A second update does not create another commit.

### Recovering an already-diverged trunk

The operator owns recovery; update never resets, rewrites or fast-forwards a
diverged trunk. Stop older Cassy update processes first, inspect
`git status --short`, and preserve any staged or unstaged project work before
switching branches. Do not assume that every local-only commit is generated:
fetch the intended remote, inspect `git rev-list --left-right --count
staging...origin/staging` and `git log --oneline origin/staging..staging`, and
review the local-only diffs.

After confirming a clean worktree and deciding that local `staging` should
follow the fetched `origin/staging`, preserve its existing history by renaming
it to a unique recovery branch, then recreate the tracking branch. For example,
with a recovery name that does not already exist:

```sh
git branch -m staging recovery/cassy-managed-files-2026-10-21
git switch -c staging --track origin/staging
```

This retains every old local commit on the recovery ref and uses no force or
hard reset. Substitute the actual trunk, remote and a unique recovery name.
Review any useful managed-file changes on a fresh work branch based on current
trunk and submit them normally; do not merge the stale recovery branch merely
to clear the divergence. Run the patched update only after the operator's
branch recovery decision; it leaves trunk untouched and reports the repair deferred.

Normal Git hooks remain authoritative. An attempted managed commit that fails
returns `outcome: "commit_failed"` and an additive `commit_error` containing Git's
reason, the active pre-commit hook path when present, and an inspection step.
It is separate from file-body `conflicts`; successful receipts retain their
existing shape. The repair remains staged for review. Both supervisor and worker
`--sync` return an error, and the project sweep reports a failed phase,
`refresh_status: "refresh_failed"` and a nonzero exit. A supervisor encountering
a legacy worker guard on the main checkout must review and restore its intended
hook scope before committing the staged repair; update never bypasses or rewrites
the guard. Pre-existing user staging still prevents any automatic commit and
remains a distinct pending-commit warning.

The default update and `--all-projects` share the project refresh loop; `--sync`
uses the same file repair. The sweep excludes non-Git roots as well as the
existing temporary/worktree discovery exclusions. Doctor reports one
**managed file drift** finding pointing to `cas update`; outside project edits
are not managed drift. Full host convergence is verified after installing the
release, not by modifying real repositories during worker development.

### Hub auth state and audit durability

`crates/cas-hub/src/auth/cache.rs` holds durable pairing/device snapshots behind an `RwLock`.
Each read checks mtime, size and inode; only a changed file is parsed. Durable
mutations still take `auth.lock` before reading and atomically replace
`auth.json`, so independent CLI revocations and pairing writes serialize.
Readers enforce revocation on their next check (streams check every 250 ms).
Tickets and DPoP replay IDs stay in memory; startup removes legacy records,
and pre-existing credentials cannot use proofs from the boot second or earlier.
Device activity is checkpointed at most once per five minutes; a crash may
lose that much `last_used_at` activity. Socket lease refreshes stay in memory.

`crates/cas-hub/src/auth/audit.rs` owns one bounded writer thread per store, independent of the
auth lock and usable without a Tokio runtime. A request waits for its append
result; fsync runs once per batch of 64 rows or 250 ms. An abrupt process exit
can lose the current batch. Append and background-sync failures retain the
private audit-health report; a failed sync must succeed before another append
is accepted. Rotation uses its own cross-process lock and retains three
backups of an 8 MiB active log (a larger legacy log becomes the first backup).
