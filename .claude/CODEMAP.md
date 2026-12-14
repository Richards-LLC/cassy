# Cassy — Codemap

> Auto-generated structural map of the Rust workspace, Commander and the Slack bridge. Regenerate with `/codemap` after module moves.

## Top-level layout

- `cas-cli/`, `crates/` — application composition and shared Rust packages.
- `hub-web/`, `slack-bridge/` — Commander browser client and TypeScript Slack routing services.
- `contrib/`, `homebrew/` — shell integrations and package formulas.
- `docs/`, `site/` — architecture, design, QA and release documents; website and system PDF.
- `fixtures/`, `migration/` — retrieval fixtures and historical Cloud migration scripts.
- `ops/`, `scripts/` — service units, host installation, proof runners and release tooling; `scripts/worker-run.sh` holds a worker checkout for a proof run, `scripts/cleanup-merged-epics.sh` deletes only the released epic.
- `.cargo/`, `.config/` — Cargo settings and nextest profiles.
- `vendor/` — vendored sources: `blake3` and `crossterm` through `[patch.crates-io]` in `Cargo.toml`, `ghostty` for `crates/ghostty_vt_sys/`.
- `.claude/`, `.codex/` — harness instructions, projections and repository navigation.
- `.githooks/`, `.github/` — Git policy hooks, CI workflows and issue templates.
- `Cargo.toml`, `package.json`, `rust-toolchain.toml` — workspace, repository tooling and toolchain roots.
- `README.md`, `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md` — onboarding and contributor policies.
- `DESIGN.md`, `CODING_STANDARDS.md`, `CHANGELOG.md` — design, standards and change history.
- `changelog.d/` — delivery fragments compiled by `scripts/release_changelog.py`.

## Workspace / packages

- `cas-cli/` — executable `cas` and composed application library.
- `crates/cas-types/` — task, agent, delivery, event and wire types; `crates/cas-types/src/tool_contract.rs` holds the tool instructions every surface states alike.
- `crates/cas-store/` — SQLite task, agent, verification, prompt, QA and knowledge stores.
- `crates/cas-search/` — Tantivy indexes, LMDB vectors, scoring and retrieval primitives.
- `crates/cas-core/` — hooks, extraction, memory hygiene, temporal search and sync.
- `crates/cas-code/` — tree-sitter parsing, symbol extraction and code chunks.
- `crates/cas-mcp/`, `crates/cas-mcp-proxy/` — protocol registry and upstream MCP policy/connections.
- `crates/cas-claude/` — headless Claude CLI sessions and streaming event decoding.
- `crates/cas-factory/`, `crates/cas-factory-protocol/` — sessions, probes, routing, spec resolution and transport.
- `crates/cas-mux/`, `crates/cas-pty/` — panes, input routing, terminal rendering and harness isolation; `crates/cas-mux/src/port_slots.rs` leases each worker a `CAS_PORT_BASE` range.
- `crates/cas-recording/`, `crates/cas-diffs/` — recording exports and diff parsing/highlighting.
- `crates/cas-operator-crypto/` — HPKE/JWS envelopes shared with Cloud.
- `crates/cas-tui-test/` — PTY runners, screen assertions and test artifacts.
- `crates/ghostty_vt/`, `crates/ghostty_vt_sys/` — terminal parser and Ghostty FFI/build support.

## CLI, hooks and application services

- `cas-cli/src/main.rs`, `cas-cli/src/lib.rs`, `cas-cli/src/cli/mod.rs` — executable, library modules and command dispatch.
- `cas-cli/src/cli/init.rs`, `cas-cli/src/cli/setup.rs`, `cas-cli/src/cli/project_files/` — initialization, provisioning and managed-file sync.
- `cas-cli/src/cli/first_run.rs` — fresh-machine detection, signing-only macOS state and first-launch routing.
- `cas-cli/src/accounts.rs`, `cas-cli/src/account_registry/`, `cas-cli/src/account_selection.rs` — account inventory, discovery and recommendations; `account_registry/login.rs` coalesces and caches per-provider login probes.
- `cas-cli/src/account_lifecycle.rs`, `cas-cli/src/account_links.rs`, `cas-cli/src/cli/account_picker.rs` — account mutations, links and selection.
- `cas-cli/src/cli/claude.rs`, `cas-cli/src/cli/codex.rs`, `cas-cli/src/cli/hook/agy_adapter.rs` — harness launches and the Antigravity hook adapter.
- `cas-cli/src/worker_sandbox_profile.rs`, `crates/cas-mux/src/worker_sandbox.rs` — macOS Claude worker sandbox profile generation and launch; bypass corpus in `crates/cas-mux/src/worker_sandbox_corpus.json`.
- `cas-cli/src/cli/wait.rs`, `cas-cli/src/hooks/handlers/handlers_events/wait_loop.rs` — `cas wait` (block on a PID or log line) and the warning for `while pgrep -f` loops that match themselves.
- `cas-cli/src/cli/doctor/`, `cas-cli/src/cli/update.rs`, `cas-cli/src/ops/` — diagnostics (`doctor/worker_names.rs`: worker branch namespaces), upgrades and operational commands.
- `cas-cli/src/tools_manifest.rs`, `cas-cli/src/cli/tools_cmd.rs`, `cas-cli/src/cli/tools_cmd/provisioned.rs` — the `.cas/tools.toml` manifest, `cas tools init` and the MCP servers Cassy provisions per project.
- `cas-cli/src/cli/integrate/contradictions.rs`, `cas-cli/src/cli/integrate/removed_mcp.rs`, `cas-cli/src/cli/doctor/removed_mcp.rs`, `cas-cli/src/cli/doctor/provisioned_mcp.rs` — `cas integrate doctor` contradictions, the removed-server table behind `cas doctor --fix` and provisioned-server rows.
- `cas-cli/src/hooks/tool_card.rs`, `crates/cas-types/src/tool_contract.rs` — per-role session-start tool card built from the shared tool contract.
- `cas-cli/src/claude_lsp.rs`, `cas-cli/src/cli/doctor/language_servers.rs` — language-server plugins enabled in Claude worker settings; doctor row for a missing plugin or server binary.
- `cas-cli/src/cli/integrate/agent_browser.rs` — project browser setup and guarded commands. Workflow review lives in `cas-cli/src/builtins/skills/cas-browser-audit/`.
- `cas-cli/src/cli/ci_audit.rs`, `cas-cli/src/cli/ci_audit/collect.rs`, `cas-cli/src/cli/ci_audit/detect.rs` — `cas ci audit`: read-only GitHub Actions history collector and nine detectors; skill in `cas-cli/src/builtins/skills/cas-ci-audit/`.
- `cas-cli/src/cli/fixy_cmd.rs`, `cas-cli/src/fixy/` — `cas fixy`: `sync.rs` pulls assigned tickets as tasks, `writeback.rs` returns status, close note and report, `client.rs` is the API client; `resource.rs` reads and edits items and their child collections; the `fixy` MCP tool is `cas-cli/src/mcp/tools/service/fixy_ops.rs` with its request type in `cas-cli/src/mcp/tools/types/fixy.rs`; skill in `cas-cli/src/builtins/skills/cas-fixy/`.
- `cas-cli/src/theme/store/autosave.rs`, `cas-cli/src/theme/store/report.rs`, `cas-cli/src/theme/show/saved.rs` — team theme saves, Cloud palette updates and named shows.
- `cas-cli/src/theme/`, `cas-cli/src/cli/theme_cmd.rs`, `cas-cli/src/mcp/tools/service/theme_ops.rs`, `cas-cli/src/hub/theme_routes.rs` — agent-authored Commander themes (`solver.rs`, `surface.rs`, `skin.rs`, `show.rs`, `css.rs`, `render.rs`, `capture.rs`, `store.rs`) and sandboxed scene wrapper (`cas-cli/src/hub/scene_wrapper.html`, `scene_wrapper.js`); skill in `cas-cli/src/builtins/skills/cas-commander-themes/`.
- `cas-cli/src/footprint_watchdog.rs`, `cas-cli/src/footprint_budget.rs`, `cas-cli/src/fs_stamp.rs`, `cas-cli/src/git_memo.rs`, `cas-cli/src/timings.rs` — idle footprint watchdog, change-keyed file/Git memos and phase timings (`cas-cli/src/cli/timings_cmd.rs`).
- `cas-cli/src/memory_secrets.rs`, `cas-cli/src/cli/doctor/memory_secrets.rs`, `cas-cli/src/gh_shim.rs` — memory secret scanning and bounded GitHub CLI shims.
- `cas-cli/src/cli/violet_cmd/draft.rs` — `cas violet draft`: stages a client-channel message on the hub's Dispatch route.
- `cas-cli/src/cli/release_precheck.rs`, `scripts/release-precheck.py` — exact-SHA prechecks and dispatch recovery.
- `cas-cli/src/cli/release_automation.rs`, `cas-cli/src/cli/release_adapters.rs` — release inventory, promotion and reconciliation adapters.
- `cas-cli/src/cli/release_notice_failure.rs`, `cas-cli/src/issue_reconcile.rs` — exhausted release notices and issue reconciliation.
- `cas-cli/src/recovery_decision.rs`, `cas-cli/src/cli/task_cmd.rs` — operator recovery decisions for contained historical deliveries (`cas task recovery-decision`).
- `cas-cli/src/hooks/handlers/`, `crates/cas-core/src/hooks/` — hook dispatch and shared schemas; `handlers_tests/demoted_guards.rs` covers warning-only guard admission; `handlers_middle/session_stop/` owns stop handling without session synthesis; pre-tool admission in `cas-cli/src/hooks/handlers/handlers_events/pre_tool.rs`, whose role gates (supervisor file-extension limits, worker task checks) live in `pre_tool/role_tool_gates.rs`; long foreground supervisor Bash refusal in `handlers_events/supervisor_foreground.rs`; `cas-cli/src/hooks/handlers/handlers_middle/session_stop/reply_evidence.rs` checks supervisor timing claims against clock, ETA and CI receipts.
- `cas-cli/src/config/`, `cas-cli/src/harness_policy.rs` — runtime settings and harness policy projections.
- `cas-cli/src/hybrid_search/`, `cas-cli/src/knowledge/`, `cas-cli/src/extraction/` — composed retrieval, distillation and extraction.
- `cas-cli/src/retrieval_parity/`, `cas-cli/src/daemon/` — retrieval capture/replay and idle maintenance/indexing.
- `cas-cli/src/consolidation/`, `cas-cli/src/sync/`, `cas-cli/src/memory_migration/` — memory maintenance and harness synchronization; `cas-cli/src/sync/rule_projection.rs` detects tracked rule-file deletions and records keep decisions.
- `cas-cli/src/artifacts/`, `cas-cli/src/deliverable/` — artifact publication, proof capture and report finalization; `cas-cli/src/artifacts/proof.rs` restores a peer's committed evidence before review.
- `cas-cli/src/builtins/` — canonical skills, agents, harness catalogs and reference-history manifest.
- `cas-cli/src/builtins/skills/cas-writing-tests/`, `cas-cli/src/builtins/skills/cas-playwright-tests/` — general test quality and browser Faith contracts; brief-warning patterns in `cas-cli/src/builtins/skills/cas-writing-tests/references/brief-test-phrases.txt`; old names redirect.
- `cas-cli/src/builtins/skills/cas-test-audit/`, `cas-cli/src/builtins/skills/cas-playwright-debug/` — test-value audit and measured failure diagnosis; audit/history scripts live in `cas-cli/src/builtins/skills/cas-test-audit/scripts/`.
- `cas-cli/src/builtins/skills/cas-no-comments/`, `cas-cli/src/builtins/skills/cas-memory-audit/`, `cas-cli/src/builtins/skills/cas-text-audit/` — source comment review, memory audit and agent-doc ablation skills.
- `cas-cli/src/builtins/skills/cas-frontend-engineering/references/web-platform/` — local native-UI, forms, accessibility, theming, image-loading and safe-HTML guides adapted from Apache-2.0 Modern Web Guidance (`LICENSE`, `NOTICE.md`).
- `cas-cli/src/rule_refs.rs`, `cas-cli/src/cli/rules.rs`, `docs/RULE_REFERENCES.md` — rule-marker navigation.
- `cas-cli/src/model_eval.rs`, `cas-cli/src/phase_outcome.rs`, `fixtures/verification-plan-fit/` — dataset proofs and verifier replay fixtures.

## Factory runtime and terminals

- `cas-cli/src/ui/factory/app/`, `cas-cli/src/ui/factory/director/` — TUI state, dispatch, readiness and provisioning.
- `cas-cli/src/ui/factory/daemon/runtime/` — lifecycle jobs, worker events, polling and queues.
- `cas-cli/src/ui/factory/daemon/runtime/delivery.rs`, `cas-cli/src/ui/factory/daemon/runtime/prompt_queue_jobs.rs` — delivery envelopes and prompt receipts.
- `cas-cli/src/ui/factory/daemon/runtime/violet_intake.rs`, `cas-cli/src/ui/factory/daemon/runtime/violet_reader.rs` — Slack intake and managed claim reads.
- `cas-cli/src/ui/factory/daemon/runtime/progress_watchdog.rs`, `cas-cli/src/ui/factory/daemon/runtime/loop_watchdog.rs` — progress and stalled-loop detection.
- `cas-cli/src/ui/factory/daemon/runtime/queue_and_events.rs`, `cas-cli/src/ui/factory/daemon/runtime/delivery_probe_jobs.rs` — reminders and delivery/completion probes.
- `cas-cli/src/ui/factory/client.rs`, `cas-cli/src/ui/factory/session/`, `cas-cli/src/ui/factory/server_registry.rs` — attach and server ownership.
- `cas-cli/src/ui/factory/supervisor_commands.rs`, `cas-cli/src/ui/factory/daemon/runtime/supervisor_commands.rs` — command admission and execution evidence.
- `cas-cli/src/ui/factory/daemon/runtime/commander_mirror.rs`, `cas-cli/src/ui/factory/daemon/runtime/quality_turns.rs` — transcript mirrors, turn accounting and Codex applied model and effort observations from the thread rollout.
- `cas-cli/src/factory_standby.rs`, `cas-cli/src/builtins/skills/standby/` — standby markers, held-task resume and the operator-only supervisor workflow.
- `cas-cli/src/factory_tools_ready.rs` — live MCP tools-list readiness markers that release a worker’s assignment wake.
- `cas-cli/src/factory_autostaff.rs`, `cas-cli/src/factory_autostaff_tests.rs` — daemon autostaff: keeps up to `factory.autostaff.max_workers` workers busy on an operator-approved slice of the ready queue.
- `cas-cli/src/pending_delivery.rs` — pending delivery branch resolution from task anchors and the CI watcher's last PR poll.
- `cas-cli/src/task_assignment.rs`, `cas-cli/src/task_ownership.rs`, `cas-cli/src/worker_task_queue.rs` — task binding and ordered backlogs; `cas-cli/src/worker_lifecycle.rs` binds one task per worker and retires delivered sessions.
- `cas-cli/src/coordination.rs`, `cas-cli/src/coordination/`, `cas-cli/src/orchestration/` — external-thread authority, binding repair and agent names.
- `cas-cli/src/factory_auth_health.rs`, `cas-cli/src/factory_candidate_queue.rs`, `cas-cli/src/factory_review_scratch.rs` — authentication, candidate and review checkout ownership.
- `cas-cli/src/factory_worker_check.rs`, `cas-cli/src/factory_worker_runs.rs` — capped proof commands, selected-test captures, detached jobs and completion records.
- `cas-cli/src/factory_worker_check/` — JavaScript discovery, Rust/JavaScript stability identities and widened proof receipts; `javascript/importers.rs` maps helpers to their importing tests; `javascript/web_attribution.rs` replays widened Playwright failures at the merge base through lane CI's attribution engine.
- `cas-cli/src/factory_build_routing.rs` — machine-wide worker counts and build placement.
- `cas-cli/src/factory_build_guard.rs`, `cas-cli/src/factory_capacity_wait.rs`, `cas-cli/src/factory_target_cache/` — build admission, capacity and target ownership.
- `cas-cli/src/supervisor_auto_clear.rs`, `cas-cli/src/supervisor_continuity.rs`, `cas-cli/src/supervisor_message_wakes.rs` — continuity and typed wakes.
- `cas-cli/src/supervisor_notices.rs`, `cas-cli/src/peer_ask_gate.rs`, `cas-cli/src/cloud/peer_mailbox/` — durable notices and explicitly scoped peer merge holds.
- `cas-cli/src/hub/command_receipts.rs`, `cas-cli/src/store/supervisor_commands.rs`, `cas-cli/src/hub/server.rs` — durable Commander command receipts, queued commands and relay refusal auditing.
- `cas-cli/src/factory_ci_retry.rs`, `scripts/github_queue_health.py` — merge retry and GitHub queue health.
- `cas-cli/src/worktree/git/`, `cas-cli/src/worktree/retained.rs`, `scripts/cas-merge-drivers.py` — Git operations, rescue refs and shared merge drivers.
- `cas-cli/src/git_evidence/` — shared bounded ref, ancestry, tree and delivery measurement probes.
- `cas-cli/src/cli/factory/hold.rs`, `crates/cas-store/src/project_hold.rs` — operator project holds.
- `cas-cli/src/cloud/crown.rs`, `cas-cli/src/cli/factory/crown.rs`, `hub-web/src/project-crown.ts` — project crown: one leading supervisor per project, `cas factory crown require <action>` refusals (exit 75) and the Commander crown row.
- `cas-cli/src/deterministic_red.rs` — repeated same-signature gate failures: one supervisor wake, a diagnose task and a branch hold.
- `cas-cli/src/pinned_lane.rs` — classifies tasks pinned to a dead epic lane as trunk-retargetable or needing a target.
- `crates/cas-pty/src/adopt.rs`, `crates/cas-mux/src/pane/handoff.rs`, `cas-cli/src/ui/factory/daemon/reexec.rs` — daemon replacement and terminal adoption.
- `crates/cas-mux/src/backend/agy.rs`, `crates/cas-pty/src/agy_config.rs`, `crates/cas-pty/src/parity.rs` — Antigravity PTY backend, settings and harness parity probes.
- `cas-cli/src/decision_wait.rs`, `cas-cli/src/epic_eta.rs`, `cas-cli/src/ui/factory/model_catalog.rs` — operator decision waits, epic ETAs and model catalog projection.

## MCP, storage and delivery gates

- `cas-cli/src/gates/`, `cas-cli/build.rs` — generated stable gate codes, classifications and registry stamps; `gates/declarations.rs` is the registry validation shared by the build script and merge publication; `gates/claims.rs` reads `G-CODE-CLAIM:` reservations from task notes, checked at close by `close_ops/gate_allocations.rs`.
- `cas-cli/src/mcp/daemon.rs`, `cas-cli/src/mcp/server/` — stdio transport, independent sync scheduling, caller identity and backend replacement.
- `cas-cli/src/cloud/`, `cas-cli/src/cloud/sync_lease.rs` — Cloud clients, entity/knowledge/quality sync and cursor leases.
- `cas-cli/src/cloud/syncer/memory.rs`, `cas-cli/src/cloud/syncer/memory/` — protected memory sync, protocol fixture and replay tests.
- `cas-cli/src/mcp/tools/service/memory_versions.rs`, `cas-cli/src/memory_recall.rs` — conditional replacement, history and visibility in search and session context.
- `crates/cas-store/src/sqlite/memory_{revisions,sync,recall}.rs` — revision storage, offline drafts and historical reads. Migrations 311–313 live in `cas-cli/src/migration/migrations/`.
- `cas-cli/src/mcp/tools/core/`, `cas-cli/src/mcp/tools/service/` — operations, registrations and bounded tool futures.
- `cas-cli/src/mcp/tools/service/server_handler.rs`, `cas-cli/src/mcp/tools/service/mutation_receipt.rs`, `cas-cli/src/mcp/tools/service/merge_response.rs` — response budgets, mutation receipts and durable merge-state receipts returned before the response deadline (fixtures in `cas-cli/tests/fixtures/merge_outcome.rs`).
- `cas-cli/src/mcp/tools/service/close_continuation.rs` — late-close ownership journals, restart recovery and durable outcomes.
- `cas-cli/src/mcp/tools/core/task/lifecycle/close_ops.rs` — park/close orchestration, ownership and timeout recovery.
- `cas-cli/src/mcp/tools/core/task/lifecycle/close_ops/` — attribution, receipts and park checks; `dead_code.rs`, `doc_fragment_gate.rs`, `added_sleeps.rs`, `park_pr.rs` and `parked_push.rs` own focused checks; `added_comments.rs` lists added comments outside the keep list, `epic_selfclose.rs` closes an epic with its last child and `epic_spec_acceptance.rs` warns on unbound spec criteria.
- `cas-cli/src/mcp/tools/core/task/lifecycle/close_ops/task_attribution.rs` — supervisor-approved merge imports and linked-checkout WIP/checkpoint attribution.
- `cas-cli/src/mcp/tools/core/task/query.rs`, `cas-cli/src/mcp/tools/core/task/lifecycle/report_proof.rs`, `cas-cli/src/mcp/tools/core/task/repeat_review.rs` — structured task reads, verified report snapshots and repeated-rejection admission.
- `cas-cli/src/mcp/tools/core/task/lifecycle/close_ops/registry_upkeep.rs` — shared delivery snapshots and finding-bound decisions used by report quality; registry enforcement is lane lint.
- `cas-cli/src/mcp/tools/core/task/lifecycle/merge_close.rs`, `cas-cli/src/mcp/tools/core/task/lifecycle/supervisor_push.rs` — post-merge close and recovery-owner notices.
- `cas-cli/src/mcp/tools/core/task/close_refusal.rs`, `cas-cli/src/mcp/tools/core/task/notes.rs` — close refusal facts and trusted note markers.
- `cas-cli/src/mcp/tools/core/task/repair_class.rs` — recorded failing-test classes and matching repair-proof selectors.
- `cas-cli/src/mcp/tools/core/task/rebind.rs`, `cas-cli/src/mcp/tools/core/task/recover_delivery.rs` — branch and delivery recovery.
- `cas-cli/src/mcp/tools/core/task/lifecycle/qa_dispatch.rs`, `cas-cli/src/mcp/tools/core/workflow/premerge_verification.rs`, `cas-cli/src/mcp/tools/core/workflow/premerge_verification/` — review dispatch, background candidate preparation, verification and cycle-bound approval stamps (`cas-cli/src/mcp/tools/core/workflow/premerge_verification/cycle.rs`); immutable approval carry mappings in `cas-cli/src/mcp/tools/core/workflow/premerge_verification/carryover.rs`.
- `cas-cli/src/mcp/tools/core/workflow/worktree_ops.rs`, `cas-cli/src/mcp/tools/core/workflow/protected_pr.rs` — candidate merges and protected publication.
- `cas-cli/src/mcp/tools/core/workflow/gate_hold.rs` — queues merges into a branch while its PR gate run is in flight.
- `cas-cli/src/mcp/tools/core/task/lifecycle/close_ops/merge_queue_proof.rs` — exact-tree merge-group proof at task close.
- `cas-cli/src/mcp/tools/core/task/source_claim.rs`, `cas-cli/src/cloud/peer_claims.rs`, `cas-cli/src/cloud/epic_split.rs` — source claims and cross-machine work shares.
- `cas-cli/src/store/`, `cas-cli/src/migration/migrations/`, `cas-cli/src/worktree/` — store decorators, migrations and worktree lifecycle; `m303_entries_purge_session_noise.rs` removes generated session noise from entry and queue stores; `m306_prompt_queue_recipient_seen_wake_line_only.rs` marks rows whose recipient saw only the wake line; `m307_artifact_preview_sources.rs` keeps task-relative source paths for Commander image previews; `m309_prompt_queue_dedupe_digest.rs` and `m310_sync_conflicts_discarded_body_digest.rs` compact prompt dedupe and aged sync-conflict storage.
- `crates/cas-store/src/delivery_cycle.rs`, `crates/cas-types/src/delivery.rs` — delivery cycles, anchor lineage and typed delivery data.
- `cas-cli/src/delivery_identity.rs` — one delivery's effect and surface fingerprint against its current target, shared by the merge gates.
- `crates/cas-store/src/delivery_reasons.rs`, `cas-cli/src/cli/ledger_delivery_reasons.rs` — append-only record of what a delivery waits on, and the ledger report of minutes per reason.
- `crates/cas-store/src/prompt_queue_store.rs`, `crates/cas-store/src/prompt_queue_store/` — prompt forwarding, receipt retries and expiry.
- `crates/cas-store/src/task_store.rs`, `cas-cli/src/cloud/syncer/pull.rs` — conditional task storage and synced-cycle reconciliation.
- `crates/cas-core/src/memory/`, `crates/cas-core/src/search/temporal/` — memory and temporal search primitives.

## QA, Commander and services

- `cas-cli/src/qa_registry.rs`, `cas-cli/src/qa_impact.rs`, `cas-cli/src/qa_impact_io.rs`, `cas-cli/src/qa_upkeep.rs` — journey validation, cached diff impact and lane upkeep.
- `cas-cli/src/qa_ledger.rs`, `cas-cli/src/qa_evidence.rs`, `cas-cli/src/qa_pass/` — ledger parsing, proof manifests and independent QA dispatch.
- `cas-cli/src/qa_batch/`, `cas-cli/src/qa_post_release.rs`, `cas-cli/src/release_reconcile.rs`, `cas-cli/src/mcp/tools/core/task/lifecycle/close_ops/release_parent.rs` — release membership, batch verdicts, parent acceptance and durable reconciliation.
- `cas-cli/src/qa_batch/release_close.rs` — release-bound ledger reviews and per-member close/tag evidence.
- `cas-cli/src/qa_batch/production.rs`, `cas-cli/src/qa_batch/frame_review.rs`, `cas-cli/src/qa_batch/templates.rs` — production candidate admission, scoped waivers, frame review and browser-run receipts.
- `cas-cli/src/fast_lane.rs`, `cas-cli/src/fast_lane_walk.rs` — fast-lane eligibility and post-merge proof.
- `cas-cli/src/quality_ledger/`, `crates/cas-store/src/quality_event_store.rs`, `docs/ESTIMATES.md` — quality events, delivery metrics and measured estimates.
- `cas-cli/src/cli/ledger.rs`, `cas-cli/src/cli/ledger_time_sinks.rs`, `cas-cli/src/cli/ledger_window.rs` — quality ledger reports, elapsed-time attribution and dated efficiency windows.
- `cas-cli/src/cli/ledger_slips.rs`, `cas-cli/src/cli/ledger_delivery_waterfall.rs`, `cas-cli/src/cli/ledger_time_sinks_detail.rs` — weekly supervisor-slip tally, per-delivery time waterfall and the detailed time-sink scorecard rows.
- `cas-cli/src/hub/`, `cas-cli/src/bridge/server/`, `cas-cli/src/cli/hub.rs` — Commander service, bridge, pairing and durable input.
- `cas-cli/src/agent_model.rs`, `cas-cli/src/hub/mod.rs`, `hub-web/src/provider-mark.ts` — model and effort metadata, hub session catalog projection and Commander header label formatting.
- `hub-web/src/main.ts`, `hub-web/src/styles.css` — browser bootstrap, worker cards and desktop/phone presentation.
- `hub-web/src/connection.ts`, `hub-web/src/status-refresh.ts`, `hub-web/src/conversation-store.ts` — authenticated connections and conversation state.
- `hub-web/src/conversation-history.ts`, `hub-web/src/thread-window.ts`, `hub-web/src/early-thread.ts` — transcript paging and bounded windows.
- `hub-web/src/project-navigation.ts`, `hub-web/src/epic-progress.ts`, `hub-web/src/team-view.ts` — project, train and team views.
- `hub-web/src/work-events.ts`, `hub-web/src/work-picture.ts`, `hub-web/src/worker-timeline.ts` — activity and operation disclosures.
- `hub-web/src/markdown-renderer.ts`, `hub-web/src/reply-images.ts`, `hub-web/src/reply-documents.ts`, `hub-web/src/reply-file-viewer.ts`, `hub-web/src/reply-links.ts`, `hub-web/src/rich-diagram.ts`, `hub-web/src/rich-chart.ts` — Markdown, local file links, cards, charts and diagrams.
- `hub-web/src/composer-uploads.ts`, `cas-cli/src/hub/composer_upload.rs` — upload identity and progress.
- `hub-web/src/pairing-dialog.ts`, `hub-web/src/pairing-scopes.ts`, `hub-web/src/write-grant.ts` — pairing, invitation scopes and control grants.
- `hub-web/src/launch-session.ts`, `hub-web/src/session-launch-access.ts`, `hub-web/src/accounts-panel.ts`, `hub-web/src/supervisor-controls.ts` — New session, launch access, account inventory and supervisor controls.
- `hub-web/src/account-meters.ts`, `cas-cli/src/hub/gateway_accounts.rs` — account capacity readings and the read-only gateway account inventory.
- `hub-web/src/appearance-panel.ts`, `hub-web/src/firework-picker.ts`, `hub-web/src/firework-picker.css` — team theme controls and firework show picker.
- `hub-web/src/theme.ts`, `hub-web/src/theme-paint.ts`, `hub-web/src/theme-surface.ts`, `hub-web/src/theme-skin.ts`, `hub-web/src/theme-css.ts`, `hub-web/src/scene-layer.ts`, `hub-web/src/firework-show.ts` — Commander theme reader, surface/skin/CSS/scene layers and firework shows.
- `hub-web/src/appearance-panel.ts`, `hub-web/design-tokens.json`, `hub-web/theme-specimen.html` — Appearance sheet, colour and surface tokens and the specimen page built beside the app by `hub-web/scripts/build.mjs`.
- `hub-web/src/modal.ts`, `hub-web/src/menu.ts`, `hub-web/src/tabs.ts`, `hub-web/src/field.ts`, `hub-web/src/form-submit.ts`, `hub-web/src/scroll-region.ts` — the one dialog, menu, tablist, labelled-control, form-submit and scroll-region behaviours; `hub-web/src/html.ts` escapes interpolations by default and `hub-web/scripts/lint-markup.mjs` lints markup.
- `hub-web/src/project-lanes.ts`, `hub-web/src/release-firework.ts`, `hub-web/src/button-system.brief.md` — machine lanes with installed-build and update state, the once-per-release celebration and the button-rank brief.
- `hub-web/e2e/journeys/`, `hub-web/preview/` — browser journeys, protocol doubles and real-hub fixtures.
- `slack-bridge/src/router-main.ts`, `slack-bridge/src/daemon-main.ts` — Slack router and user-daemon entrypoints.

## Cross-cutting

- **Tests:** inline Rust modules and `cas-cli/tests/`; process isolation uses `cas-cli/src/test_env_guard.rs`. Workers run capped named nextest filters; the merge queue runs the Rust suite.
- **Browser proof:** Vitest under `hub-web/src/`, Playwright under `hub-web/e2e/`; affected selection in `scripts/journeys-for-diff.py`.
- **Docs:** `cas-cli/docs/ARCHITECTURE.md`, `cas-cli/docs/CONTRIBUTING.md`, `docs/design/`, `docs/qa/`; `docs/audits/` holds dated audits; `docs/analysis/` holds dated analyses (`2026-11-27-factory-efficiency-audit.md` is the factory efficiency baseline) and `docs/spikes/` dated spikes.
- **Release docs:** `docs/release-notes/`, `docs/release-reports/` — per-version Slack drafts (`<date>-vX.Y.Z-slack.md`, `RUBRIC.md`) and release reports (`vX.Y.Z.{md,html,pdf}`, brief, visual QA).
- **Generated docs:** `docs/product-overview.d/`, `scripts/doc-fragments.py` — overview and bug-family (`docs/qa/bug-families/<slug>.yaml`) fragments, lane lint and release compilation.
- **Doc lints:** `scripts/check-doc-identifiers.py` with `scripts/doc-identifiers.json` and `scripts/cli-command-surface.json` checks that paths, commands, tool actions, config keys and gate codes in agent-facing docs exist; `scripts/check-removed-terms.py` bans retired feature names; `scripts/text-ablation.py` with `scripts/text_ablation/` runs blinded prose-ablation trials.
- **Close timing:** `docs/qa/close-gate-timing.md` — bounded park and close checks and timing evidence.
- **Release/CI:** `scripts/release.sh` prepares from main using push CI or merge-queue proof for the tip; `.github/workflows/ci.yml` checks the lane, `.github/workflows/full-validation.yml` proves the queue tree, and `.github/workflows/release-prebuild.yml` plus `.github/workflows/release.yml` build and publish that tree.
- **Suite archives:** `scripts/heavy-suite-archive.sh` and `scripts/test-heavy-suite-archive.sh` hold the heavy-runner archive build and its fixture checks.
- **CI runners:** `.github/workflows/mac-ci-runner-probe.yml`, `scripts/install-mac-ci-runners.sh`, `scripts/cassy-actions-job-completed.sh` route and maintain self-hosted CI runners; `scripts/ci-retry.sh`, `scripts/ci_download.py` retry transient git/gh steps; `scripts/ci-archive-measure.py` times suite archive builds.
- **CI receipts:** `scripts/full-gate-receipts.py`, `scripts/check-workflow-job-graph.py` — exact-tree proof reuse and workflow job removal checks; `scripts/check-release-pr-admission.sh` admits a release PR to `Fast Validation` without rebuilding its tree.
- **CI selection:** `scripts/ci-test-impact.py`, `scripts/classify-ci-diff.sh` — conservative test selection and diff classes; `scripts/ci_rust_inputs.py` finds Rust sources that consume otherwise documentation-only paths.
- **Proof/scripts:** `scripts/run-verified-tests.sh`, `scripts/fast-rows-pre-push.sh`, `scripts/check-test-shape.py`, `scripts/check-changed-markdown.py`; `scripts/test-test-audit.py` with `scripts/fixtures/test-audit/` covers the audit detectors; `scripts/test-script-mktemp.py` lints portable `mktemp` templates.
- **Config:** `.mcp.json`, `.claude/settings.json`, `.codex/hooks.json`, `cas-cli/src/config/`, `hub-web/DESIGN.md`.

## Entrypoints

- **CLI/library:** `cas-cli/src/main.rs` (`cas`), `cas-cli/src/lib.rs`; MCP daemon `cas-cli/src/mcp/daemon.rs` (`cas serve`).
- **Factory:** `cas-cli/src/ui/factory/app/mod.rs`, `cas-cli/src/ui/factory/daemon/mod.rs`; Commander `hub-web/src/main.ts`.
