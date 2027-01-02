# Cassy — Codemap

> Auto-generated structural map of the 36-crate Rust workspace, Commander and the Slack bridge. Regenerate with `/codemap` after module moves.

## Top-level layout

- `cas-cli/`, `crates/` — `cas` executable composition root and 35 workspace library crates.
- `hub-web/`, `slack-bridge/` — Commander browser client and TypeScript Slack routing services.
- `contrib/`, `homebrew/` — shell integrations and package formulas.
- `docs/`, `site/` — architecture, design, QA, release documents, website and system PDF.
- `brand-guide/` — Cassy's own document guide: `DESIGN.md`, sources and build script in `src/`, and example PDFs.
- `fixtures/`, `migration/`, `eval/` — retrieval/verifier fixtures, historical Cloud migration scripts and offline PR-replay eval pilot pack (`scripts/cas_eval/`).
- `ops/`, `scripts/` — service units, host installation, proof runners and release tooling (`scripts/release.sh`, `scripts/worker-run.sh`, `scripts/cleanup-merged-epics.sh`).
- `.cargo/`, `.config/` — Cargo settings and nextest profiles.
- `vendor/` — vendored `blake3` and `crossterm` via `[patch.crates-io]` in `Cargo.toml`, plus `ghostty` for `crates/ghostty_vt_sys/`.
- `.claude/`, `.codex/`, `.githooks/`, `.github/` — harness projections, Git policy hooks and release workflows.
- `Cargo.toml`, `package.json`, `rust-toolchain.toml`, `changelog.d/` — workspace roots and delivery changelog fragments.

## Workspace / packages (36 crates)

- `cas-cli/` — executable `cas`, CLI command dispatch, host adapters (`ops/*_host.rs`), builtin skills/agents, bridge and app-level tests.
- `crates/cas-types/` — shared task, agent, delivery, event and wire types (`tool_contract.rs`), and the rule for whether an assignee names an agent (`assignee.rs`).
- `crates/cas-store/` — SQLite task, agent, verification, prompt, QA, delivery-cycle and knowledge stores (`agent_store/`, `sqlite/`), agent lookup by name or id (`agent_identity.rs`), and the three-round repeat-review limit with the operator replies that lift it or merge a rejected delivery (`repair_limit.rs`).
- `crates/cas-search/` — Tantivy BM25 indexes and their writer (`index_writer.rs`), LMDB vector store and grep. Hybrid scoring lives in `crates/cas-project/src/hybrid_search/`.
- `crates/cas-core/` — core hooks framework, extraction, memory hygiene, temporal search and sync types.
- `crates/cas-runtime/` — runtime foundation: config (`.cas/config.toml`), bounded processes, Git/GitHub primitives, process liveness (`server_signals.rs`, `process_liveness.rs`), reviewer wording per harness (`builtins/codex_reviewer.rs`), project stack & Fallow detection (`builtins/project_stack.rs`), tool result previews (`tool_preview.rs`), logging and telemetry.
- `crates/cas-project/` — stores that queue Cloud sync (`store/syncing_*.rs`), revision reconciliation (`cloud/sync_queue/revisions.rs`), project discovery (`store/known_repos.rs`, `store/detect.rs`), saves committed with their queued push (`store/queued_save.rs`), hybrid search, knowledge distillation, migrations and rule/skill sync.
- `crates/cas-project/src/guide/` — Hitchhiker’s Guide registry, revision-checked saves and `.env.op` contract validation (`registry.rs`), project schema (`model.rs`), registered checkout lookup (`registered.rs`), private 1Password token files (`op_token.rs`), the `hitchhiker` runner (`hitchhiker.rs`), repository scans and drift checks (`scan.rs`), and authenticated project onboarding (`onboarding.rs`, `onboarding_cli.rs`).
- `crates/cas-hooks/src/personal_rules.rs` — which personal rules a session shows whole, at start or with a later prompt.
- `crates/cas-cloud/` — Cloud client, push/pull sync (`syncer/`, read-only pull preview in `syncer/pull/preview.rs`), auth, device identity, embeddings drain and project aliases.
- `crates/cas-factory-ops/` — worktrees, Git operations, artifacts/proofs, binding coordination, maintenance daemon, gates, QA evidence/registry, preflight, scratch locations (`factory_scratch.rs`) and the scan for fixed waits and long text pins in tests (`test_smells.rs`).
- `crates/cas-workflow/` — accounts, agent identity, peer coordination (`cloud/peers.rs`, `cloud/peer_mailbox/message_format.rs`, `cloud/presence.rs`, `cloud/peer_claims.rs`, `cloud/crown.rs`, `cloud/epic_split.rs`), worker lifecycle and build slot ownership (`factory_target_cache/`), test selection and receipts (`factory_worker_check/selection.rs`, `factory_worker_check/receipts.rs`), supervisor continuity/notices, build guard/routing, QA batch/impact/post-release and quality ledger.
- `crates/cas-delivery/` — deliverable reports, themes, Fixy sync, fast lane, peer-ask/design-review gates, autostaff, candidate queue, standby, permission relay, context reset, QA traffic/upkeep, retrieval parity, Sentry and the factory socket protocol (`factory_wire/protocol.rs`).
- `crates/cas-repo-facts/` — which repository, branch, project and evidence directory a task belongs to (`repo_context.rs`, `project_scope.rs`, `evidence_dir.rs`).
- `crates/cas-landing/` — what landing reads: branch CI (`branch_ci.rs`), merge and close targets, commit ownership, review tier (`review_tier.rs`).
- `crates/cas-review-facts/` — verdicts, repeated rejections and the size of each rejected version, failing tests and assembly proof (`verdict.rs`, `rejections.rs`).
- `crates/cas-notices/` — messages, wakes, holds and close recovery wording shared by the daemon, MCP server, hub, hooks and CLI.
- `crates/cas-observe/` — what each worker is doing: transcripts, turns, usage limits, liveness and orphan recovery.
- `crates/cas-recovery/` — dead and retired workers: close and shutdown locks, retirement, death notices.
- `crates/cas-sessions/` — factory session, server and process records (`session.rs`, `server_registry.rs`, `process_groups.rs`, `cgroup.rs`).
- `crates/cas-hooks/` — harness hook handlers (`handlers/`), tool guards (`pre_tool`, `worker_denied_tools`, workspace contract), session stop, prompt capture, context scorer and inbox surfacing (`integration.rs`).
- `crates/cas-factory-runtime/` — Ratatui factory TUI (`factory/app/`), director, factory daemon (`factory/daemon/runtime/`), delivery wakes, Violet intake and Commander mirroring.
- `crates/cas-mcp-server/` — MCP stdio front/backend (`server/front.rs`, `server/backend.rs`, `server/mod.rs`, `server/runtime.rs`), embedded daemon (`daemon.rs`, `daemon/registration.rs`), socket and all MCP tool handlers (`tools/core/`, `tools/service/`).
- `crates/cas-hub/` — Commander hub service (`hub.rs`, `server.rs`, `projects.rs`, `auth/`, `account_routes.rs`, `command_receipts.rs`, `composer_upload.rs`, `gateway_accounts.rs`).
- `crates/cas-mcp/`, `crates/cas-mcp-proxy/` — shared schemas and daemon types, and upstream tool dispatch (package `code-mode-mcp`), respectively.
- `crates/cas-factory/`, `crates/cas-factory-protocol/` — factory config, routing, spec resolution and director data, and the row, snapshot and style types for rendered panes, respectively.
- `crates/cas-mux/`, `crates/cas-pty/` — panes, input routing, terminal rendering, harness backends (`backend/agy.rs`, `backend/codex.rs`), worker sandbox and PTY adoption.
- `crates/cas-claude/`, `crates/cas-code/`, `crates/cas-diffs/`, `crates/cas-recording/`, `crates/cas-operator-crypto/`, `crates/cas-tui-test/`, `crates/ghostty_vt/`, `crates/ghostty_vt_sys/` — headless Claude streaming, tree-sitter analysis, diff rendering, recordings, HPKE envelopes, PTY test runner and Ghostty VT bindings.

## CLI, host adapters and builtins (`cas-cli/`)

- `cas-cli/src/main.rs`, `cas-cli/src/lib.rs`, `cas-cli/src/cli/mod.rs` — executable entrypoint, crate re-exports and Clap command dispatch.
- `cas-cli/src/ops/` — host trait installations for extracted crates (`factory_ops_host.rs`, `workflow_host.rs`, `delivery_host.rs`, `hooks_adapter.rs`).
- `cas-cli/src/cli/` — subcommands: `init.rs`, `setup.rs`, `first_run.rs`, `doctor/`, `update.rs`, `factory/`, `hub.rs`, `task_cmd.rs`, `ledger.rs`, `ci_audit.rs` and `ci_audit/` (collection and job verdicts), `fixy_cmd.rs`, `theme_cmd.rs`, `tools_cmd.rs`, `integrate/`, `violet_cmd/`, `wait.rs`, `release_automation.rs`, `release_precheck.rs`.
- `cas-cli/src/cli/qa_android.rs`, `cas-cli/src/cli/qa_android/` — `cas qa android` dispatch, emulator leases, numbered UI actions, recipe walks and release checks.
- `cas-cli/src/cli/guide_cmd.rs` — `cas guide` setup, list, show, preview, save, token and exec commands.
- `cas-cli/src/builtins/skills/cas-brand-guide/SKILL.md` and `cas-cli/src/cli/init/docs_and_skill.rs` — repository-owned document guides and new-project setup.
- `cas-cli/src/cli/release_report.rs` and `cas-cli/src/cli/release_report/render.rs` — report output and source/PDF link resolution.
- `cas-cli/src/builtins/` — canonical builtin skills (`skills/cas-supervisor/`, `skills/cas-cut-release/`, `skills/violet/`, `skills/cas-writing-tests/`, `skills/cas-qa-craft/`), agents and reference-history manifest.
- `cas-cli/src/cli/ci_audit/queue.rs` and `cas-cli/src/cli/ci_audit/landings.rs` — queue time and required checks at landing.
- `cas-cli/src/bridge/server/`, `cas-cli/src/hub/`, `cas-cli/src/mcp/`, `cas-cli/src/ui/` — CLI-side bridge, hub/MCP/UI facades and host bindings.
- `cas-cli/src/*_app_tests/`, `cas-cli/tests/` — application-level integration tests (`hooks_app_tests/`, `mcp_app_tests/`, `workflow_app_tests/`, `factory_app_tests/`, `factory_ops_app_tests/`, `delivery_app_tests/`).

## MCP, continuity and delivery gates

- `crates/cas-mcp-server/src/server/` — `front.rs` (stable Unix JSON-line front), `backend.rs` (standby/replacement child), `mod.rs` (`CasCore` registration/rebind), `runtime.rs` (boot/eager init), `parent_watchdog.rs`.
- `crates/cas-mcp-server/src/daemon.rs`, `crates/cas-mcp-server/src/daemon/registration.rs` — embedded heartbeat/maintenance daemon and factory process ownership checks.
- `crates/cas-mcp-server/src/tools/core/task/lifecycle/` — park/close orchestration (`close_ops.rs`, `close_ops/`), merge close, QA dispatch and source claims.
- `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/epic_selfclose.rs` — automatic epic close and the reason written to the task.
- `crates/cas-mcp-server/src/tools/core/task/repeat_review.rs` — repeated rejection checks, `FLOW.md` validation and review evidence.
- `crates/cas-mcp-server/src/tools/core/workflow/` — `premerge_verification.rs`, `worktree_ops.rs`, `protected_pr.rs`, `gate_hold.rs`.
- `crates/cas-mcp-server/src/tools/core/workflow/worktree_ops/` — `branch_ci.rs` classifies preview and test checks. `landing_receipt.rs` verifies required landing jobs and repeats a check-runs read that timed out.
- `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/` — `automatic.rs` handles review notices, `automatic/prompt.rs` builds the review request, `automatic/reviewer.rs` picks the model that does it, and `automatic/rejection.rs` selects the outcome for a rejected delivery.
- `crates/cas-factory/src/director.rs` tracks merge activity. `crates/cas-workflow/src/factory_delivery_wake.rs` selects the live supervisor and reports stalled merges.
- `crates/cas-mcp-server/src/tools/service/` — bounded tool dispatch (`server_handler.rs`, `mutation_receipt.rs`, `merge_response.rs`, `close_continuation.rs`, `factory_ops/`, `agent_search_system/`).
- `crates/cas-store/src/agent_store/` — `ops_agent.rs` (transactional registration, claim-metadata preservation, `patch_metadata`), `continuity.rs` (`SessionEnd` snapshots, Commander handoff receipts, inherited request resolution, claims and lineage checks).
- `crates/cas-mcp-server/src/tools/service/guide_ops.rs` — `guide` MCP handlers and JSON operations shared with the CLI.
- `crates/cas-store/src/prompt_queue_store/recipient_delivery.rs` — automatic inbox delivery and reference-only reads of commands reserved during handoff.
- `crates/cas-store/src/prompt_queue_store/delivery_classification.rs` classifies actionable status updates. `crates/cas-workflow/src/supervisor_message_wakes.rs` applies wake limits and reports the requested wake.
- `crates/cas-store/src/verification_store/current.rs` — current dispatch and verdict selection for close and recovery.
- `crates/cas-store/src/wait_budget.rs` and `crates/cas-store/src/shared_db.rs` — deadlines for SQLite, mutex and file-lock waits.
- `crates/cas-workflow/src/finding_triage.rs` — staffing admission and the open-findings advisory.
- `crates/cas-workflow/src/start_advice.rs`, `crates/cas-workflow/src/worker_task_queue.rs` and `crates/cas-mcp-server/src/tools/service/factory_ops/lifecycle_ops.rs` — reasons a ready task waits, ordered worker queues and the `staff_ready` action.
- `crates/cas-workflow/src/agent_id.rs` — harness process ownership for hooks and MCP, including Antigravity's executable names.
- `crates/cas-workflow/src/factory_worker_check.rs` and `crates/cas-workflow/src/factory_build_guard.rs` — capped worker checks, cross-repository checkout binding and disk admission. Under `crates/cas-workflow/src/factory_worker_check/`, `batch.rs` groups compatible checks and splits failures, and `launch.rs` runs isolated Cargo commands and batch candidates.
- `crates/cas-pty/src/opencode.rs` and `crates/cas-factory-ops/src/artifacts/retention/host.rs` — OpenCode launch checks, each worker's own database, and removal of its login copies at shutdown or during host cleanup.
- `crates/cas-pty/src/opencode_local.rs` and `crates/cas-mux/src/opencode_plugin/index.mjs` — loaded local OpenCode models and in-session model switches.
- `crates/cas-workflow/src/cloud/` — `presence.rs` (Cloud supervisor presence), `peer_claims.rs` (focus/source claim renewal), `crown.rs` (project crown), `epic_split.rs`, `shutdown.rs`, `peer_mailbox/`.
- `crates/cas-factory-ops/build.rs` — generates the gate registry using `crates/cas-factory-ops/src/gates/declarations.rs`.
- `crates/cas-factory-ops/src/gates/mod.rs` — exposes the registry and `cas-cli/gate_audit.rs` for `cas gates audit` and `cas-cli/src/gates/registry_tests.rs`.
- `cas-cli/build.rs` — embeds Git revision and build timestamp.

## Factory runtime, Commander and Slack

- `crates/cas-types/src/harness_transport.rs` defines transport selection. `crates/cas-mux/src/transport/` holds the terminal and ACP adapters for OpenCode and Antigravity.
- `crates/cas-runtime/src/acp/` contains the stdio client, session state, input composer and screen. `crates/cas-pty/src/opencode_profile.rs` resolves OpenCode profiles.
- `crates/cas-notices/src/refusal_streak.rs` tracks repeated workspace refusals for worker status and supervisor alerts.

- `crates/cas-factory-runtime/src/factory/app/` — TUI state, worker provisioning, task assignment and session metadata.
- `crates/cas-factory-runtime/src/factory/director/events/reminders.rs` — matches pending reminders to deliveries and epic releases.
- `crates/cas-factory-runtime/src/factory/daemon/runtime/commander_mirror.rs` — transcript reads and changed-reply writes.
- `crates/cas-factory-runtime/src/factory/daemon/runtime/message_attention.rs` and `crates/cas-observe/src/harness_observation.rs` — message attention and Antigravity delivery stamps.
- `crates/cas-factory-runtime/src/factory/daemon/runtime/` — daemon entrypoint (`mod.rs`), the merge line's staging and closeout passes (`merge_line.rs`, sharing state through `crates/cas-workflow/src/landing_line.rs`), `delivery/`, `queue_and_events/` (`delivery_wakes.rs`), `commander_mirror/`, `violet_intake.rs`, `progress_watchdog.rs`, `supervisor_commands/`.
- `crates/cas-hub/src/` — `hub.rs`, `server.rs` (router), `server/`, `projects.rs` (bounded discovery), `command_receipts.rs`, `composer_upload.rs`, `gateway_accounts.rs`, `auth/`.
- `hub-web/src/` — Commander UI (`main.ts`, `connection.ts`, `conversation-store.ts`, `project-navigation.ts`, `project-crown.ts`, `project-lanes.ts`, `markdown-renderer.ts`, `appearance-panel.ts`, `theme.ts`, `launch-session.ts`).
- `crates/cas-hub/src/guide_routes.rs` — Commander Guide directory, preview and save routes.
- `hub-web/src/guide-panel.ts`, `hub-web/src/guide-model.ts` — Commander Guide sheet, draft editing and request types.
- `crates/cas-delivery/src/theme/` — scene files and assets in `assets.rs`, browser previews & gallery thumbnails in `capture.rs` and `ops.rs`, contrast probes in `render.rs` and team transfers in `library/manifest.rs` and `library/transfer.rs`.
- `crates/cas-hub/src/theme_routes.rs`, `hub-web/src/scene-layer.ts`, `hub-web/src/tank-mode.ts` — scene tickets, frame loading and heartbeat checks, idle entry and wake controls.
- `hub-web/fixtures/theme-specimen.ts` — preview page for desktop and phone theme captures.
- `hub-web/src/stage.ts`, `hub-web/src/stage-image.ts`, `hub-web/src/stage-video.ts`, `hub-web/src/stage-audio.ts` — unified Stage, image comparisons and the Video and Audio Studio players.
- `hub-web/src/rich-deck.ts`, `hub-web/src/reply-images.ts`, `hub-web/src/reply-documents.ts` — deck playback, contact sheets and reply document cards.
- `hub-web/src/thread-model.ts` — which status replies fold into one line; replies with images or files stay full turns.
- `crates/cas-hub/src/local_image.rs` — checks local reply media paths and file types on the machine that owns the session.
- `crates/cas-hub/src/server/artifact_views.rs`, `crates/cas-hub/src/visual_pages.rs` — hub page tickets, sandbox policy and sibling assets for published pages, local pages and live HTML.
- `hub-web/src/broadcast-panel.ts`, `crates/cas-hub/src/server/broadcast.rs` — preview and delivery of one message to multiple supervisor sessions.
- `hub-web/e2e/journeys/`, `hub-web/preview/` — Playwright journeys, protocol doubles and real-hub fixtures.
- `slack-bridge/src/router-main.ts`, `slack-bridge/src/daemon-main.ts` — Slack router and user-daemon entrypoints.
- `crates/cas-delivery/src/deliverable/finalize.rs` and `crates/cas-delivery/src/deliverable/assets/print.cjs` — page finalization and Chromium PDF printing.
- `crates/cas-delivery/src/deliverable/brand.rs` and `crates/cas-delivery/src/deliverable/assets/brand.py` — brand resolution for reports, `brand-guide/` first, and the source revisions in the receipt.

## Cross-cutting

- **Package checks:** each member’s `src/lib.rs` documents dependency rules and a scoped `cas factory worker-check` command. `cas-operator-crypto` uses `--test interop`.
- **Extracted tests:** `cas-cli/src/cli/factory/tests/worker_names.rs`, `cas-cli/src/mcp_app_tests/premerge_verification/candidate_reuse.rs`, `crates/cas-mux/src/mux_tests/launch_options.rs`.
- `scripts/release_changelog.py` promotes unreleased changes and `changelog.d/` fragments into the dated release section.
- **QA ownership:** `docs/qa/journeys.yaml` maps paths to journeys. `scripts/journeys-for-diff.py` selects them and `scripts/test-journey-selection.py` checks routing.
- **Android QA:** `cas-cli/src/builtins/skills/cas-android-qa/SKILL.md` walks through emulator leases, evidence capture and release checks.
- **Hitchhiker’s Guide entries:** `cas-cli/src/builtins/skills/hitchhiker-guide/SKILL.md` has the update steps, with one page per Guide tab in `references/`.
- **Journey paths:** HUB-J26 covers `crates/cas-pty/src/pty/` (including `cpr_tests.rs`), HUB-J27 covers `crates/cas-factory-runtime/src/factory/daemon/runtime/supervisor_commands/` (including `tests.rs`).
- **Tests:** crate unit tests, `cas-cli/src/*_app_tests/`, and `cas-cli/tests/`; process env isolation uses `TestEnvGuard`. Browser tests use Vitest (`hub-web/src/`) and Playwright (`hub-web/e2e/`).
- **Docs:** `cas-cli/docs/ARCHITECTURE.md`, `cas-cli/docs/CONTRIBUTING.md`, `docs/RELEASE_SLACK_RUBRIC.md`, `docs/release-notes/`, `docs/release-reports/`, `docs/qa/`, `docs/PRODUCT_OVERVIEW.md`.
- **Generated docs:** `docs/product-overview.d/`, `docs/qa/bug-families/` (transient), `scripts/doc-fragments.py` — fragment lint and release-time compilation.
- **Local checks:** `scripts/check-doc-identifiers.py`, `scripts/check-crate-architecture.py`, `scripts/check-test-shape.py`, `scripts/check-assignee-matching.py`, `scripts/playwright-attribution.py` (browser failure attribution).
- **Release:** `scripts/find-release-prebuild.sh`, `.github/workflows/{release-prebuild,release,install-path-proof}.yml`.
- **Config:** `.mcp.json`, `.claude/settings.json`, `.codex/hooks.json`, `crates/cas-runtime/src/config/`, `hub-web/DESIGN.md`.

## Entrypoints

- **CLI / library:** `cas-cli/src/main.rs` (`cas`), `cas-cli/src/lib.rs`
- **MCP server:** `cas serve` routes through `cas-cli/src/cli/mod.rs` and `cas-cli/src/mcp/mod.rs` to `crates/cas-mcp-server/src/server/` (`front.rs`, `backend.rs`).
- **Factory / Commander:** `crates/cas-factory-runtime/src/factory/app/mod.rs`, `crates/cas-hub/src/hub.rs`, `hub-web/src/main.ts`
