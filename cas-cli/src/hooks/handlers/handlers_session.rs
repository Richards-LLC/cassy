use crate::hooks::handlers::session_budget::{DegradationPriority, SessionContextAssembler};
use crate::hooks::handlers::*;

/// The banner is authored against the canonical `mcp__cas__` prefix and then
/// remapped to the reader's own harness prefix (cas-dc1b, M36). It is added
/// to the assembled context after the builder's end-of-function remap pass,
/// so it must do its own remap: a hardcoded Codex `mcp__cs__` sent Claude
/// supervisors to a tool they do not have.
fn registered_role_mismatch_banner(
    configured_role: Option<AgentRole>,
    registered_role: Option<AgentRole>,
    tool_prefix: &str,
) -> Option<String> {
    let (configured, registered) = configured_role.zip(registered_role)?;
    (configured != registered).then(|| {
        format!(
            "\u{26a0}\u{fe0f} Cassy AGENT ROLE MISMATCH: `CAS_AGENT_ROLE={configured}` but the durable agent row was registered as `{registered}` at session start. Cassy attempted to repair the row; run `mcp__cas__coordination action=whoami` and `cas doctor` before assigning or closing factory work."
        )
        .replace("mcp__cas__", tool_prefix)
    })
}

pub fn handle_session_start(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    let _hooks_done = crate::timings::SupervisorMarkOnDrop("session_hooks");
    let snapshot_reset_error = cas_root.and_then(|root| crate::state_snapshot::reset(root, input));
    let timer = TraceTimer::new();

    // Computed inside the inner `cas_root` block and applied to the output
    // after context building (cas-ae09). None for non-factory sessions.
    let mut factory_session_title: Option<String> = None;
    let mut registration_role_warning: Option<String> = None;
    let mut lane_handoff = String::new();

    // Record session start for analytics and register agent
    if let Some(cas_root) = cas_root {
        // cas-8563b (D4): prove per role and harness that SessionStart fired.
        // Claude workers on a custom config dir were measured not to receive
        // it (no `sessions` row after 2026-09-11 against 117 registrations),
        // so the launch brief is the canonical worker contract. This event is
        // the running check on that decision. No-op outside a factory session.
        let custom_config_dir = std::env::var("CLAUDE_CONFIG_DIR")
            .ok()
            .filter(|dir| !dir.trim().is_empty())
            .is_some();
        let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(
            cas_root,
            "session_start_fired",
            &[
                ("session_id", input.session_id.as_str()),
                ("transcript_path", input.transcript_path.as_deref().unwrap_or("")),
                ("harness", crate::harness_policy::own_harness_from_env().backend().name()),
                ("source", input.source.as_deref().unwrap_or("unknown")),
                ("tool_prefix", crate::harness_policy::own_tool_prefix()),
                (
                    "custom_config_dir",
                    if custom_config_dir { "true" } else { "false" },
                ),
            ],
        );
        // cas-0f5b: the launch canary. The factory refuses a Claude worker whose
        // marker does not appear, because a worker whose hooks never run has
        // no CAS guard at all.
        if std::env::var("CAS_FACTORY_MODE").is_ok_and(|value| !value.trim().is_empty())
            && let Ok(agent) = std::env::var("CAS_AGENT_NAME")
            && !agent.trim().is_empty()
            && let Err(error) = crate::factory_hook_canary::record_session_start(
                cas_root,
                &agent,
                &input.session_id,
            )
        {
            eprintln!("cas: could not record the SessionStart hook canary for {agent}: {error}");
        }
        let mut stores = HookStores::new(cas_root);

        if let Some(sqlite_store) = stores.sqlite() {
            let session = Session::new(
                input.session_id.clone(),
                input.cwd.clone(),
                input.permission_mode.clone(),
            );
            if sqlite_store.start_session(&session).is_ok() {
                eprintln!(
                    "cas: Session {} started",
                    &input.session_id[..8.min(input.session_id.len())]
                );
            }
        }

        // Notify daemon via socket for instant agent registration
        // Daemon tracks PID → session mapping in memory (no files needed)
        // Pass agent_name and agent_role from this process's env (set by factory mode)
        use crate::agent_id::get_cc_pid_for_hook;
        let cc_pid = get_cc_pid_for_hook();
        let agent_name = std::env::var("CAS_AGENT_NAME").ok();
        let agent_role = std::env::var("CAS_AGENT_ROLE").ok();
        let clone_path = std::env::var("CAS_CLONE_PATH").ok();

        // Capture disagreement before re-registration repairs it so a
        // supervisor does not begin factory work with a silently broken row.
        let configured_role = crate::mcp::daemon::parse_agent_role_hint(agent_role.as_deref());
        let registered_role = stores
            .agents()
            .and_then(|store| store.get(&input.session_id).ok())
            .map(|agent| agent.role);
        registration_role_warning = registered_role_mismatch_banner(
            configured_role,
            registered_role,
            crate::harness_policy::own_tool_prefix(),
        );

        // Helper to register agent directly in database
        let register_directly = |stores: &mut HookStores| {
            if let Some(agent_store) = stores.agents() {
                match crate::mcp::daemon::register_session_start_agent(
                    cas_root,
                    agent_store.as_ref(),
                    &input.session_id,
                    agent_name.as_deref(),
                    agent_role.as_deref(),
                    cc_pid,
                    clone_path.as_deref(),
                ) {
                    Ok((_agent, reused)) => {
                        let verb = if reused { "Refreshed" } else { "Registered" };
                        eprintln!(
                            "cas: {verb} agent directly (pid: {cc_pid}, role: {agent_role:?})"
                        );
                    }
                    Err(reg_err) => eprintln!("cas: Failed to register agent: {reg_err}"),
                }
            }
        };

        // Persist before notifying the daemon: native model fields belong to
        // this hook process, and the socket receiver cannot recover them from
        // its own environment. The daemon still owns its PID/session map.
        register_directly(&mut stores);
        crate::agent_model::record_hook(cas_root, "SessionStart", input);
        {
            use crate::mcp::socket::{DaemonEvent, send_event};
            let event = DaemonEvent::SessionStart {
                session_id: input.session_id.clone(),
                agent_name: agent_name.clone(),
                agent_role: agent_role.clone(),
                cc_pid,
                clone_path: clone_path.clone(),
            };
            match send_event(cas_root, &event) {
                Ok(_) => eprintln!(
                    "cas: Notified daemon of session start (pid: {}, role: {:?})",
                    cc_pid,
                    std::env::var("CAS_AGENT_ROLE").ok()
                ),
                Err(e) => {
                    eprintln!("cas: Daemon not available ({e}); agent registered directly");
                }
            }
        }

        // Write OTEL context for telemetry correlation
        let project_id = crate::cloud::resolve_canonical_id(cas_root);
        let project_path = cas_root.parent().map(|p| p.to_string_lossy().to_string());

        // Check for active task (reuses cached task store)
        // Fetch the full list so downstream consumers (OTEL, sessionTitle) share
        // the same query without redundant store access.
        let active_tasks: Vec<Task> = stores
            .tasks()
            .and_then(|ts| ts.list(Some(TaskStatus::InProgress)).ok())
            .unwrap_or_default();
        let active_task_id = active_tasks.first().map(|t| t.id.clone());

        // Compute factory session title now while active_tasks is in scope (cas-ae09).
        let role = std::env::var("CAS_AGENT_ROLE").unwrap_or_default();
        factory_session_title = compute_session_title(&role, &active_tasks);

        let otel_ctx = OtelContext::new(input.session_id.clone())
            .with_project_id(project_id)
            .with_project_path(project_path)
            .with_permission_mode(input.permission_mode.clone())
            .with_task_id(active_task_id);

        if let Err(e) = otel_ctx.write(cas_root) {
            eprintln!("cas: Warning: Failed to write OTEL context: {e}");
        }

        // Capture/surface succession before generic orphan cleanup changes task state.
        if agent_role.as_deref() == Some("supervisor") {
            register_directly(&mut stores);
            match crate::supervisor_continuity::startup_context(cas_root, &current_agent_id(input))
            {
                Ok(context) => lane_handoff = context,
                Err(error) => eprintln!("cas: Supervisor handoff unavailable: {error}"),
            }
        }

        // Cleanup orphaned tasks from crashed/interrupted previous sessions
        let reopened = cleanup_orphaned_tasks(cas_root);
        if reopened > 0 {
            eprintln!("cas: Reopened {reopened} orphaned task(s) from previous session");
        }
    }

    // Check if we're in plan mode
    let is_plan_mode = input.permission_mode.as_deref() == Some("plan");

    // Load config to check AI context setting
    let config = cas_root
        .map(|r| Config::load_with_host_staging_defaults(r).unwrap_or_default())
        .unwrap_or_default();

    // Need cas_root for context building
    let cas_root = match cas_root {
        Some(root) => root,
        None => return Ok(HookOutput::empty()),
    };
    // Claude custom profiles can deliver the same startup context through the
    // SessionStart hook and the queued supervisor intro. The first delivery
    // claims the session; a later seam keeps its own non-context metadata but
    // omits the duplicate bundle.
    let suppress_custom_profile_context =
        crate::hooks::session_start_fallback::is_custom_claude_supervisor()
            && matches!(input.source.as_deref(), None | Some("startup"))
            && !crate::hooks::session_start_fallback::claim(cas_root, &input.session_id);
    let context_limit = config.context_limit();

    // Build appropriate context based on mode
    let context = if suppress_custom_profile_context {
        String::new()
    } else if is_plan_mode {
        // gate[N-54 notice]: Plan-mode context
        eprintln!("cas: Plan mode detected, building planning context");
        build_plan_context(input, 10, cas_root)?
    } else if config.hooks.as_ref().map(|h| h.ai_context).unwrap_or(false) {
        // Try AI-powered context selection
        eprintln!("cas: Using AI-assisted context prioritization");
        match build_context_ai(input, context_limit, cas_root) {
            Ok(ctx) => ctx,
            Err(e) => {
                // Check if fallback is enabled
                let ai_fallback = config.hooks.as_ref().map(|h| h.ai_fallback).unwrap_or(true);
                if ai_fallback {
                    eprintln!("cas: AI context failed ({e}), falling back to standard");
                    build_context(input, context_limit, cas_root)?
                } else {
                    eprintln!("cas: AI context failed: {e}");
                    return Err(e);
                }
            }
        }
    } else {
        build_context(input, context_limit, cas_root)?
    };

    // Inject codemap + project-overview freshness warnings.
    //
    // High-severity warnings (missing / significantly stale / any staleness for
    // supervisors) are **prepended** so they land inside the truncated
    // SessionStart preview window the agent skims first. Info-level warnings
    // are appended.
    //
    // Codemap runs first and wins the top slot when both would prepend;
    // project-overview always appends to preserve codemap's ordering dominance
    // when both are high-severity.
    let agent_role = std::env::var("CAS_AGENT_ROLE").ok();
    let is_supervisor = agent_role.as_deref() == Some("supervisor");

    // cas-b114: everything from here on is assembled through the aggregate
    // size budget (see `session_budget`). Variable-length warning sections
    // register a compact summary alongside their full rendering so an
    // over-budget payload degrades to counts + remediation command instead of
    // being silently truncated by the harness at ~10KB. The base context
    // (role guidance + Cassy header + memories/tasks) is protected.
    // gate[N-56 notice]: Messages newer than this handoff
    let context = crate::hooks::handoff_updates::inject(context, cas_root);
    let mut assembler = SessionContextAssembler::new(context);
    // gate[N-55 notice]: Supervisor lane handoff
    // cas-516f: a large predecessor lane used to ride protected and push the
    // payload past the harness inline cap. Over budget it degrades to counts
    // plus the receipt paths that hold every row.
    if !lane_handoff.is_empty() {
        let compact = crate::supervisor_continuity::compact_startup(&lane_handoff);
        assembler.prepend_degradable_with_priority(
            "Supervisor handoff",
            lane_handoff,
            compact,
            DegradationPriority::FactoryInbox,
        );
    }

    // gate[N-57 notice]: Agent role mismatch
    if let Some(warning) = registration_role_warning {
        assembler.append_protected(warning);
    }

    // Planning is a shared write surface: two live supervisors can otherwise
    // decompose the same epic before either sees the other's task set. Put
    // this at the protected top of supervisor context so it survives the
    // SessionStart preview/budget compaction path.
    if is_supervisor {
        // gate[N-61 notice]: Factory MCP binary skew
        if let Some(banner) = crate::factory_binary_skew::supervisor_banner(
            cas_root,
            std::env::var("CAS_FACTORY_SESSION").ok().as_deref(),
        ) {
            assembler.prepend_degradable_with_priority(
                "Factory MCP binary skew",
                banner.clone(),
                banner,
                DegradationPriority::Context,
            );
        }
        // gate[N-62 notice]: Concurrent supervisors (local)
        if let Some(banner) =
            active_peer_supervisor_banner(cas_root, std::env::var("CAS_AGENT_NAME").ok().as_deref())
        {
            assembler.prepend_degradable_with_priority(
                "Concurrent supervisor warning",
                banner.clone(),
                banner,
                DegradationPriority::Context,
            );
        }
    }

    // gate[N-63 notice]: Configured Slack channels
    if let Some(channels) = crate::cli::session_start_channels(cas_root, chrono::Utc::now()) {
        assembler.append_degradable_with_priority(
            "Configured Slack channels",
            channels.clone(),
            channels,
            DegradationPriority::Context,
        );
    }

    // cas-97ff (GH #1215 §1): name the other live supervisors of this repo,
    // from the same Cassy Cloud snapshot `cas peers` renders, so a `/clear`
    // never hides a live peer. Supervisors only, bounded by its own deadline;
    // an unreachable cloud is one "unknown" line, never "no peers".
    // gate[N-64 notice]: Live peer supervisors from Cloud
    if !suppress_custom_profile_context
        && let Some(peers) = crate::cloud::peers_session_start::session_start_peers_for_role(
            agent_role.as_deref(),
            cas_root,
            Some(input.session_id.as_str()),
            crate::harness_policy::own_tool_prefix(),
        )
    {
        assembler.append_degradable_with_priority(
            "Live peer supervisors",
            peers.full,
            peers.compact,
            DegradationPriority::Context,
        );
    }

    // cas-e8d1 (GH #1233): a supervisor starts with the open work the record
    // says is done: tasks delivered on the default branch, epics whose
    // children all ended, tasks idle for two weeks. Report only; each close
    // goes through the ordinary gates.
    // gate[N-65 notice]: Backlog hygiene
    if !suppress_custom_profile_context
        && let Some((full, compact)) = crate::backlog_hygiene::session_start_block_for_role(
            agent_role.as_deref(),
            cas_root,
            chrono::Utc::now(),
        )
    {
        assembler.append_degradable_with_priority(
            "Backlog hygiene",
            full,
            compact,
            DegradationPriority::Context,
        );
    }

    let docs_measurement = crate::hooks::handlers::handlers_events::docs_freshness::Measurement::at(
        Path::new(&input.cwd),
        cas_root,
    );
    // gate[N-66 notice]: Codemap freshness
    if let Some(staleness) =
        crate::hooks::handlers::handlers_events::codemap::evaluate_codemap_at(&docs_measurement)
            .and_then(|evaluation| evaluation.staleness)
    {
        let full = docs_measurement.annotate(staleness.format_injection(is_supervisor));
        let compact = docs_measurement.annotate(staleness.format_injection_compact(is_supervisor));
        if staleness.is_high_severity(is_supervisor) {
            assembler.prepend_degradable_with_priority(
                "Codemap freshness",
                full,
                compact,
                DegradationPriority::Context,
            );
        } else {
            assembler.append_degradable_with_priority(
                "Codemap freshness",
                full,
                compact,
                DegradationPriority::Context,
            );
        }
    }

    // gate[N-67 notice]: Project-overview freshness
    {
        match crate::hooks::handlers::handlers_events::project_overview::check_freshness_at(
            &docs_measurement,
        ) {
            // Always append so codemap retains the preview top slot when both
            // modules report high severity.
            Ok(Some(staleness)) => assembler.append_protected(
                docs_measurement.annotate(staleness.format_injection(is_supervisor)),
            ),
            Ok(None) => {}
            Err(e) => eprintln!("cas: project-overview freshness check failed: {e}"),
        }
    }

    // Factory session-start hygiene triage (task cas-aeec): for supervisor
    // sessions, append a banner listing uncommitted files in the main
    // worktree with per-file last-touching-task-id attribution. Visibility
    // only — the supervisor decides salvage / commit / discard before
    // spawning workers. Best-effort: git failures, non-supervisor roles,
    // and clean trees all fall through silently.
    //
    // Appended (not prepended) so codemap and project-overview retain the
    // preview top slot they are explicitly engineered to land in (see
    // comments above). The banner is not severity-ranked against those
    // modules, so it sits below them in the supervisor's initial view.
    if is_supervisor {
        // gate[N-68 notice]: Prior-factory WIP
        if let Some(banner) =
            crate::hooks::handlers::session_hygiene::build_session_start_wip_banner_sized(cas_root)
        {
            assembler.append_degradable_with_priority(
                "Factory worktree changes",
                banner.full,
                banner.compact,
                DegradationPriority::Context,
            );
        }
    }

    // cas-0c0a: builtin skill references the last sync refused to update.
    // Surfaced to every role, not just supervisors — the stale files are the
    // worker's own operating guidance, and the `cas update --sync` warning that
    // reports the skip is invisible to unattended/scripted syncs.
    // gate[N-69 notice]: Stale builtin references
    if let Some(banner) =
        crate::hooks::handlers::session_hygiene::build_session_start_stale_reference_banner_sized(
            cas_root,
        )
    {
        assembler.append_degradable_with_priority(
            "Stale builtin references",
            banner.full,
            banner.compact,
            DegradationPriority::Context,
        );
    }

    // cas-3199: a managed-file conflict skips the project's whole skill sync.
    // gate[N-70 notice]: Skill sync blocked
    if let Some(banner) =
        crate::hooks::handlers::session_hygiene::build_session_start_managed_conflict_banner_sized(
            cas_root,
        )
    {
        assembler.append_degradable_with_priority(
            "Skill sync blocked",
            banner.full,
            banner.compact,
            DegradationPriority::Context,
        );
    }

    // cas-20f27: issue-filing detectors. Both are surfaced to every role — a
    // worker is as likely as a supervisor to be the one who staged the report,
    // and the filing directive is a standing one for both. Appended below
    // codemap/project-overview so those keep the preview top slot.
    //
    // (1) Staged BUG-*/FEATURE-* reports that were never pushed to GitHub.
    let artifacts_root = crate::config::project_factory_artifacts_root(
        cas_root,
        &crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref()),
    );
    // gate[N-71 notice]: Unfiled reports
    if let Some(banner) =
        crate::hooks::handlers::session_hygiene::build_session_start_unfiled_reports_banner_sized(
            cas_root,
            &artifacts_root,
        )
    {
        assembler.append_degradable_with_priority(
            "Unfiled reports",
            banner.full,
            banner.compact,
            DegradationPriority::Context,
        );
    }

    // (2) No issue target configured in a project that stages requests. Never
    // suggests a value — guessing from `origin` routes Cassy bugs into a
    // consumer's own tracker (filing-cas-bugs.md).
    // gate[N-72 notice]: Issue repository target unset
    if let Some(banner) =
        crate::hooks::handlers::session_hygiene::build_session_start_issues_target_banner_sized(
            cas_root, &config,
        )
    {
        assembler.append_degradable_with_priority(
            "Issue repository target",
            banner.full,
            banner.compact,
            DegradationPriority::Context,
        );
    }

    // cas-b7dd (GH #88): leftovers from dead sessions — orphan processes still
    // running in worktrees and stale server registrations. Surfaced here
    // because a new session otherwise inherits them invisibly and meets them
    // as an EADDRINUSE failure with no hint that the squatter is Cassy's own.
    // Visibility only: this banner never signals anything.
    if is_supervisor {
        // gate[N-73 notice]: Orphaned factory resources
        if let Some(banner) =
            crate::hooks::handlers::session_hygiene::build_session_start_orphan_banner_sized(
                cas_root,
            )
        {
            assembler.append_degradable_with_priority(
                "Orphaned factory resources",
                banner.full,
                banner.compact,
                DegradationPriority::Context,
            );
        }
    }

    // Read-only GitHub issue triage (cas-ce3d). Supervisors need the intake
    // signal before assigning work; workers do not, and should not pay its
    // latency or context cost. The helper is fully best-effort: unset config,
    // cache/query/parse failures, and a hard subprocess timeout all emit
    // nothing and cannot fail SessionStart.
    if is_supervisor {
        // gate[N-74 notice]: GitHub issue triage
        if let Some(banner) = crate::hooks::handlers::issue_triage::build_session_start_banner_sized(
            cas_root, &config,
        ) {
            assembler.append_degradable_with_priority(
                "GitHub issue triage",
                banner.full,
                banner.compact,
                DegradationPriority::Context,
            );
        }
    }

    // The role's tool card; it also carries the project's recorded Neon database.
    if !suppress_custom_profile_context
        && let Some(card) =
            crate::hooks::tool_card::session_start_card(agent_role.as_deref(), cas_root)
    {
        assembler.append_protected(card);
    }

    // Phase 3 / cas-3efe: opt-in integrations staleness banner. Default
    // off — only fires when `[integrations] session_start_warn = true` in
    // .cas/config.toml *and* at least one platform reports a `Stale` ID.
    // Appended last so it sits below codemap / project-overview / WIP.
    // Reuses the already-loaded `config` from earlier in this handler.
    // gate[N-75 notice]: Integrations freshness
    if let Some(banner) = build_integrations_session_start_banner(cas_root, &config) {
        assembler.append_protected(banner);
    }

    // Host-scoped staging convention for large generated artifacts. Appended
    // near the end with other runtime banners so immutable role guidance stays
    // budget-stable, while worker worktree assertions can still prepend above
    // it when they detect a more urgent safety issue.
    // gate[N-76 notice]: Large-artifact staging
    if let Some(banner) = build_large_artifact_staging_banner(&config) {
        assembler.append_protected(banner);
    }

    // Native hooks name their harness explicitly; MCP startup uses this
    // process's own role/harness. `input.source` describes the startup reason
    // and the MCP path sets it to "codex" even for other harnesses.
    let is_codex = cas_core::env_overlay::var("CAS_HOOK_HARNESS")
        .map(|harness| harness.eq_ignore_ascii_case("codex"))
        .unwrap_or_else(|_| {
            crate::harness_policy::own_harness_from_env() == cas_mux::SupervisorCli::Codex
        });
    // gate[N-77 notice]: Codex finish hint
    if is_codex {
        assembler.append_protected(
            "Codex skills: if the `finish` skill is installed, type `$finish` or say `finish` to wrap up the session.".to_string(),
        );
    }

    // Render under the aggregate budget before the worktree assertion, which
    // must stay verbatim at the very top of whatever survives.
    let context = if suppress_custom_profile_context {
        assembler.render()
    } else {
        resume_context_delta(cas_root, input, assembler.render_sections())
    };
    let context = snapshot_reset_error.map(|error| format!("{error}\n{context}")).unwrap_or(context);

    // ========================================================================
    // WORKER WORKTREE ASSERTION (cas-bea2 LAYER 3)
    //
    // For isolated factory workers: verify the session cwd matches the
    // assigned worktree (CAS_CLONE_PATH) and HEAD is on a factory/<name>
    // branch (allowlist — detached HEAD and non-factory branches all warn).
    // Mismatches are prepended as a loud warning so the worker sees them
    // before any other context. Non-isolated workers and non-factory sessions
    // fall through silently. Best-effort — git failures or absent env vars
    // are treated as "no mismatch".
    // ========================================================================
    // gate[N-78 notice]: Worker worktree alert
    let context = build_worker_worktree_assertion(&input.cwd, context);

    // Operator project holds lead every startup, including resume deltas.
    // gate[N-79 notice]: Project hold
    let context = cas_store::project_hold::notice(cas_root)
        .map(|hold| format!("## Project hold\n{hold}\n\n{context}"))
        .unwrap_or(context);

    let output = if context.is_empty() {
        HookOutput::empty()
    } else {
        HookOutput::with_session_start_context(context.clone())
    };

    // Codex's strict native SessionStart schema accepts neither reloadSkills
    // nor sessionTitle. Keep these Claude metadata fields off the Codex wire.
    // Emit reloadSkills when skill files have changed since this session last
    // loaded them (cas-f9ad). Best-effort: failure to read/write sentinel/marker
    // files is silently ignored so SessionStart never blocks on I/O errors.
    let output = if !is_codex && detect_and_mark_skill_drift(cas_root, &input.session_id) {
        output.with_reload_skills(true)
    } else {
        output
    };

    // Emit sessionTitle for factory sessions so agent dashboard / tmux panes
    // show which worker owns which task at a glance (cas-ae09).
    // Non-factory sessions produce None → field absent → unchanged wire shape.
    let output = match factory_session_title {
        Some(title) if !is_codex => output.with_session_title(title),
        _ => output,
    };

    // Record trace if dev mode is enabled
    if let Some(tracer) = DevTracer::get() {
        if tracer.should_trace_hooks() {
            let input_json = serde_json::json!({
                "session_id": input.session_id,
                "cwd": input.cwd,
                "permission_mode": input.permission_mode,
            });
            let output_json = serde_json::json!({
                "has_context": !context.is_empty(),
                "context_length": context.len(),
            });

            let _ = tracer.record_hook(
                "SessionStart",
                &input_json,
                &output_json,
                if context.is_empty() {
                    None
                } else {
                    Some(&context)
                },
                Some(estimate_tokens(&context)),
                timer.elapsed_ms(),
                true,
                None,
            );
        }
    }

    Ok(output)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SessionContextSnapshot {
    scope: String,
    sections: Vec<String>,
}

/// Compare the assembled, budgeted sections. Only explicit resume promises
/// retained history. Cache errors fall back to full context and only hashes
/// are persisted.
fn resume_context_delta(cas_root: &Path, input: &HookInput, sections: Vec<String>) -> String {
    use sha2::{Digest, Sha256};
    if input.session_id.trim().is_empty() {
        return sections.join("\n");
    }
    let role = std::env::var("CAS_AGENT_ROLE").unwrap_or_default();
    let prefix = crate::harness_policy::own_tool_prefix();
    let mut scope = Sha256::new();
    for part in [
        input.cwd.as_str(),
        prefix,
        &role,
        input.permission_mode.as_deref().unwrap_or_default(),
    ] {
        scope.update(part.len().to_le_bytes());
        scope.update(part.as_bytes());
    }
    for root in [Path::new(&input.cwd), cas_root.parent().unwrap_or(cas_root)] {
        for name in ["AGENTS.md", "CLAUDE.md"] {
            match std::fs::read(root.join(name)) {
                Ok(bytes) => {
                    scope.update(bytes.len().to_le_bytes());
                    scope.update(bytes);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => scope.update([0]),
                Err(_) => return sections.join("\n"),
            }
        }
    }
    let directory = cas_root.join("session-context-fingerprints");
    let path = directory.join(format!("{:x}.json", Sha256::digest(&input.session_id)));
    let current = SessionContextSnapshot {
        scope: format!("{:x}", scope.finalize()),
        sections: sections
            .iter()
            .map(|section| format!("{:x}", Sha256::digest(section.as_bytes())))
            .collect(),
    };
    let previous: Option<SessionContextSnapshot> = if input.source.as_deref() == Some("resume") {
        std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(|snapshot: &SessionContextSnapshot| {
                snapshot.scope == current.scope && !snapshot.sections.is_empty()
            })
    } else {
        None
    };
    let save = || -> std::io::Result<()> {
        std::fs::create_dir_all(&directory)?;
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        serde_json::to_writer(&mut file, &current)?;
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    };
    let saved = save().is_ok();
    let Some(previous) = previous.filter(|_| saved) else {
        return sections.join("\n");
    };

    // gate[N-80 notice]: Resume unchanged
    if previous.sections == current.sections {
        return "Cassy resume: context unchanged. Previously delivered guidance still applies."
            .into();
    }
    let mut changed = format!(
        "Cassy resume: startup context changed. Check current assignments with `{prefix}task action=mine`."
    );
    for (section, _) in sections
        .iter()
        .zip(&current.sections)
        .filter(|(_, fingerprint)| !previous.sections.contains(fingerprint))
    {
        changed.push('\n');
        changed.push_str(section);
    }
    changed
}

fn active_peer_supervisor_banner(cas_root: &Path, current_name: Option<&str>) -> Option<String> {
    let agents = crate::store::open_agent_store(cas_root)
        .ok()?
        .list(Some(cas_types::AgentStatus::Active))
        .ok()?;
    let peers: Vec<String> = agents
        .into_iter()
        .filter(|agent| agent.role == cas_types::AgentRole::Supervisor)
        .filter(|agent| current_name.is_none_or(|name| agent.name != name))
        .map(|agent| agent.name)
        .collect();
    (!peers.is_empty()).then(|| {
        format!(
            "⚠️ CONCURRENT SUPERVISORS ACTIVE: {}",
            peers.join(", ")
        )
    })
}

/// Estimate token count (rough approximation: ~4 chars per token)
pub(crate) fn estimate_tokens(s: &str) -> usize {
    s.len() / 4
}

pub(crate) fn build_large_artifact_staging_banner(config: &Config) -> Option<String> {
    let dir = config.staging.as_ref()?.staging_dir.as_deref()?.trim();

    if dir.is_empty() {
        return None;
    }

    Some(format!(
        "Stage large artifacts in {dir} — /tmp is tmpfs on this host."
    ))
}

#[cfg(test)]
mod large_artifact_staging_tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;
    use crate::types::{Agent, AgentRole};

    /// Role environment for a SessionStart test, rooted in a temporary HOME.
    ///
    /// `handle_session_start` builds the full session context, and the Host
    /// Constraints section resolves `~/.cas` from `HOME` rather than from the
    /// project root (`hooks::context::build_host_constraints_section`). Without
    /// a temp HOME these tests opened the developer's real global store — one
    /// of the paths behind the 994 leaked fixture rows in cas-78c8 / GH #156.
    fn staging_env(role: &str) -> TestEnvGuard {
        let mut guard = TestEnvGuard::temp_home();
        guard.set("CAS_AGENT_ROLE", role);
        guard.remove("CAS_CLONE_PATH");
        guard.remove("CAS_AGENT_NAME");
        guard
    }

    fn session_input(cwd: &str) -> HookInput {
        HookInput {
            session_id: "staging-session".to_string(),
            cwd: cwd.to_string(),
            hook_event_name: "SessionStart".to_string(),
            ..HookInput::default()
        }
    }

    fn additional_context(output: HookOutput) -> String {
        serde_json::to_value(output)
            .unwrap()
            .pointer("/hookSpecificOutput/additionalContext")
            .and_then(|value| value.as_str())
            .expect("SessionStart additionalContext")
            .to_string()
    }

    #[test]
    fn staging_banner_is_absent_when_unset() {
        let config = Config::default();
        assert!(build_large_artifact_staging_banner(&config).is_none());
    }

    #[test]
    fn staging_banner_trims_and_mentions_configured_dir() {
        let config = Config {
            staging: Some(crate::config::StagingConfig {
                staging_dir: Some(" /mnt/datacube/staging ".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let banner = build_large_artifact_staging_banner(&config).expect("banner");
        assert!(banner.contains(" /mnt/datacube/staging —"), "{banner}");
    }

    /// cas-0f5b: the launch canary the factory checks before confirming a
    /// Claude worker. A factory agent's SessionStart writes it; a plain
    /// session (no CAS_FACTORY_MODE) does not.
    #[test]
    fn cas_0f5b_factory_session_start_writes_the_hook_canary() {
        let tmp = tempfile::tempdir().unwrap();
        let mut env = staging_env("worker");
        env.set("CAS_AGENT_NAME", "canary-worker-1");
        env.set("CAS_FACTORY_MODE", "1");
        let launched = std::time::SystemTime::now();
        let input = session_input(tmp.path().to_str().unwrap());
        handle_session_start(&input, Some(tmp.path())).unwrap();
        assert!(crate::factory_hook_canary::fired_since(
            tmp.path(),
            "canary-worker-1",
            launched
        ));

        let plain = tempfile::tempdir().unwrap();
        env.remove("CAS_FACTORY_MODE");
        handle_session_start(&input, Some(plain.path())).unwrap();
        assert!(!crate::factory_hook_canary::marker_path(plain.path(), "canary-worker-1").exists());
    }

    #[test]
    fn session_start_includes_staging_banner_for_supervisor() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "[staging]\nlarge_artifact_dir = \"/mnt/datacube/staging\"\n",
        )
        .unwrap();
        let _env = staging_env("supervisor");

        let input = session_input(tmp.path().to_str().unwrap());
        let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

        assert!(context.contains("/mnt/datacube/staging"), "{context}");
    }

    #[test]
    fn session_start_reports_channel_evidence_without_network_cas_cf25() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = staging_env("worker");
        std::fs::write(tmp.path().join("config.toml"),
            "[project]\ncanonical_id = 'qa.invalid/channels'\n[slack]\nchannels = ['C03CONFIG', 'C04NEW']\n").unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        crate::cloud::CloudConfig {
            endpoint: format!("http://{}", server.server_addr()),
            // Cached diagnostics work while logged out. This also avoids the
            // handler's unrelated personal-pattern/suggestion GETs.
            token: None,
            team_id: Some("qa-team".into()),
            ..Default::default()
        }
        .save_to_cas_dir(tmp.path())
        .unwrap();
        let input = session_input(tmp.path().to_str().unwrap());
        let unchecked = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
        assert!(unchecked.contains("C03CONFIG: unchecked"), "{unchecked}");
        let now = chrono::Utc::now();
        let path = tmp.path().join("violet-channel-check.json");
        let mut snapshot = serde_json::json!({
            "schema": 1, "project_id": "qa.invalid/channels", "team_id": "qa-team",
            "checked_at": now, "channels": [{"channel_id":"C03CONFIG", "flags":["cloud_unverified"]}]
        });
        std::fs::write(&path, snapshot.to_string()).unwrap();
        let flagged = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
        assert!(flagged.contains("C03CONFIG: cloud_unverified"), "{flagged}");
        assert!(flagged.contains("C04NEW: unchecked"), "{flagged}");
        snapshot["checked_at"] = serde_json::json!(now - chrono::Duration::hours(25));
        std::fs::write(&path, snapshot.to_string()).unwrap();
        let stale = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
        assert!(stale.contains("C03CONFIG: stale"), "{stale}");
        assert!(stale.contains("cloud_unverified"), "{stale}");
        snapshot["team_id"] = serde_json::json!("different-team");
        std::fs::write(&path, snapshot.to_string()).unwrap();
        let foreign = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
        assert!(foreign.contains("C03CONFIG: unchecked"), "{foreign}");
        assert!(!foreign.contains("cloud_unverified"), "{foreign}");
        snapshot["team_id"] = serde_json::json!("qa-team");
        snapshot["checked_at"] = serde_json::json!(now);
        snapshot["channels"] = serde_json::json!([
            {"channel_id":"C03CONFIG", "flags":[]}, {"channel_id":"C04NEW", "flags":[]}
        ]);
        std::fs::write(&path, snapshot.to_string()).unwrap();
        let healthy = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
        assert!(!healthy.contains("Configured Slack channels"), "{healthy}");
        assert!(
            server.try_recv().unwrap().is_none(),
            "session-start channel diagnostics must stay offline"
        );
    }
    #[test]
    fn session_start_includes_staging_banner_for_worker() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "[staging]\nlarge_artifact_dir = \"/mnt/datacube/staging\"\n",
        )
        .unwrap();
        let _env = staging_env("worker");

        let input = session_input(tmp.path().to_str().unwrap());
        let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

        assert!(context.contains("/mnt/datacube/staging"), "{context}");
    }

    #[test]
    fn session_start_honors_configured_context_limit() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "[hooks]\ncontext_limit = 3\nsession_start_memories = true\n",
        )
        .unwrap();

        let store = crate::store::SqliteStore::open(tmp.path()).unwrap();
        store.init().unwrap();
        for index in 0..5 {
            store
                .add(&crate::types::Entry::new(
                    format!("context-limit-{index}"),
                    format!("context limit candidate {index}"),
                ))
                .unwrap();
        }

        let _env = staging_env("worker");
        let input = session_input(tmp.path().to_str().unwrap());
        let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

        assert!(
            context.contains("## Helpful Memories (3 memories"),
            "configured context_limit must cap Helpful Memories at three: {context}"
        );
        assert_eq!(
            context
                .lines()
                .filter(|line| line.contains("context limit candidate"))
                .count(),
            3,
            "configured context_limit must inject exactly three memories: {context}"
        );
    }

    /// cas-8563b (D4): every factory SessionStart leaves a
    /// `session_start_fired` record naming its role, so a role whose hook
    /// never fires shows up as missing rows.
    #[test]
    fn session_start_records_that_it_fired_for_its_role() {
        let tmp = tempfile::tempdir().unwrap();
        crate::store::open_agent_store(tmp.path())
            .unwrap()
            .init()
            .unwrap();
        let mut env = staging_env("worker");
        env.set("CAS_FACTORY_SESSION", "d4-session");
        env.set("CAS_AGENT_NAME", "d4-worker");
        let mut input = session_input(tmp.path().to_str().unwrap());
        input.source = Some("compact".into());
        input.transcript_path = Some("/private/native-session.jsonl".into());
        let _ = handle_session_start(&input, Some(tmp.path()));
        let logs: String = std::fs::read_dir(tmp.path().join("logs"))
            .expect("factory session log dir")
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
            .collect();
        let fired = logs
            .lines()
            .find(|line| line.contains("\"session_start_fired\""))
            .unwrap_or_else(|| panic!("no session_start_fired record: {logs}"));
        assert!(fired.contains("\"source\":\"compact\""), "{fired}");
        assert!(fired.contains("\"role\":\"worker\""), "{fired}");
        assert!(fired.contains("\"agent\":\"d4-worker\""), "{fired}");
        let record: serde_json::Value = serde_json::from_str(fired).unwrap();
        assert_eq!(record["transcript_path"], "/private/native-session.jsonl");
        assert_eq!(record["harness"], "claude");
        assert!(
            fired.contains("\"session_id\":\"staging-session\""),
            "{fired}"
        );
    }

    /// cas-dc1b (M36): the banner names the reader's own coordination tool.
    #[test]
    fn role_mismatch_banner_uses_the_readers_tool_prefix() {
        for (prefix, foreign) in [
            ("mcp__cas__", "mcp__cs__"),
            ("mcp__cs__", "mcp__cas__"),
            ("cas__", "mcp__"),
        ] {
            let banner = registered_role_mismatch_banner(
                Some(AgentRole::Supervisor),
                Some(AgentRole::Standard),
                prefix,
            )
            .expect("mismatched roles render a banner");
            assert!(
                banner.contains(&format!("`{prefix}coordination action=whoami`")),
                "{prefix}: {banner}"
            );
            assert!(!banner.contains(foreign), "{prefix}: {banner}");
        }
        assert!(
            registered_role_mismatch_banner(
                Some(AgentRole::Supervisor),
                Some(AgentRole::Supervisor),
                "mcp__cas__",
            )
            .is_none()
        );
    }

    #[test]
    fn supervisor_session_start_warns_and_repairs_registered_role_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let agent_store = crate::store::open_agent_store(tmp.path()).unwrap();
        agent_store.init().unwrap();
        let standard = Agent::new(
            "staging-session".to_string(),
            "supervisor-before-repair".to_string(),
        );
        agent_store.register(&standard).unwrap();

        let mut env = staging_env("supervisor");
        env.set("CAS_AGENT_NAME", "supervisor-after-repair");
        env.set("CAS_FACTORY_SESSION", "factory-role-warning");
        let input = session_input(tmp.path().to_str().unwrap());
        let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

        assert!(
            context.contains("Cassy AGENT ROLE MISMATCH"),
            "session start must expose the env/row disagreement: {context}"
        );
        assert!(context.contains("CAS_AGENT_ROLE=supervisor"));
        assert!(context.contains("registered as `standard`"));
        let repaired = agent_store.get("staging-session").unwrap();
        assert_eq!(repaired.role, AgentRole::Supervisor);
        assert_eq!(repaired.agent_type, crate::types::AgentType::Primary);
    }

    #[test]
    fn supervisor_session_start_warns_about_active_peer_but_not_itself() {
        let with_peer = tempfile::tempdir().unwrap();
        let peer_store = crate::store::open_agent_store(with_peer.path()).unwrap();
        peer_store.init().unwrap();
        let peer = Agent::new_with_role(
            "peer-supervisor-session".to_string(),
            "peer-supervisor".to_string(),
            AgentRole::Supervisor,
        );
        peer_store.register(&peer).unwrap();

        let mut env = staging_env("supervisor");
        env.set("CAS_AGENT_NAME", "current-supervisor");
        let input = session_input(with_peer.path().to_str().unwrap());
        let context =
            additional_context(handle_session_start(&input, Some(with_peer.path())).unwrap());
        assert!(context.contains("CONCURRENT SUPERVISORS ACTIVE: peer-supervisor"));

        let no_peer = tempfile::tempdir().unwrap();
        let input = session_input(no_peer.path().to_str().unwrap());
        let context =
            additional_context(handle_session_start(&input, Some(no_peer.path())).unwrap());
        assert!(
            !context.contains("CONCURRENT SUPERVISORS ACTIVE"),
            "a lone supervisor must not receive a false concurrent-supervisor warning: {context}"
        );
    }

    /// Production-shape regression for cas-066a: the real worker guidance,
    /// Cassy task/memory/search reminder, factory identity, and host/runtime
    /// banners must fit below the 12 KiB harness boundary with enough margin
    /// for representative identifier growth. Optional listings may degrade;
    /// these protected semantics may not.
    #[test]
    fn worker_session_start_protected_context_has_hard_limit_margin() {
        const HARD_LIMIT: usize = 12_288;
        const REQUIRED_MARGIN: usize = 800;

        let tmp = tempfile::tempdir().unwrap();
        let mut env = staging_env("worker");
        env.set(
            "CAS_AGENT_NAME",
            "worker-with-a-representative-long-factory-name",
        );
        env.set(
            "CAS_AGENT_ID",
            "codex-worker-with-a-representative-long-session-identity",
        );
        env.set("CAS_FACTORY_SESSION", "representative-factory-session");

        let input = HookInput {
            session_id: "7d3511aa-9cf5-44d8-921d-0289bd66fe0a".to_string(),
            cwd: tmp.path().to_string_lossy().into_owned(),
            hook_event_name: "SessionStart".to_string(),
            permission_mode: Some("default".to_string()),
            ..HookInput::default()
        };
        let context = additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());

        assert!(
            context.len() <= HARD_LIMIT - REQUIRED_MARGIN,
            "worker SessionStart protected context is {} bytes; require at least \
             {REQUIRED_MARGIN}B margin below the {HARD_LIMIT}B harness limit",
            context.len()
        );

        let prefix = crate::harness_policy::own_tool_prefix();
        for required in [
            "## 📋 CAS Context",
            &format!("`{prefix}task`"),
            &format!("`{prefix}memory`"),
            &format!("`{prefix}search`"),
            "**You**: worker-with-a-representative-long-factory-name (worker)",
            "# Factory Worker",
            "Never self-dispatch",
            "One task at a time",
            "Scope is frozen",
            "Honor non-goals and layer boundaries",
            "Never block the pane",
            "cas qa ledger init",
            "cas qa ledger check",
            "MERGE REQUIRED",
        ] {
            assert!(
                context.contains(required),
                "worker SessionStart lost mandatory protected guidance: {required:?}"
            );
        }
    }

    #[test]
    fn session_start_resume_replays_only_changed_context_cas_ea0c() {
        let tmp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(tmp.path()).unwrap();
        let mut env = staging_env("worker");
        env.set("CAS_AGENT_NAME", "resume-worker");
        env.set("CAS_FACTORY_WORKER_CLI", "codex");
        env.set("CAS_HOOK_HARNESS", "codex");
        env.set(
            "CAS_CLONE_PATH",
            tmp.path().join("assigned-worktree").to_str().unwrap(),
        );
        let hold_path = root.join(cas_store::project_hold::STATE_FILE);
        std::fs::create_dir_all(hold_path.parent().unwrap()).unwrap();
        std::fs::write(
            hold_path,
            r#"{"active":{"reason":"Review the plan","operator":"Fixture","set_at":"2026-11-03T14:00:00Z"},"history":[]}"#,
        )
        .unwrap();

        let tasks = crate::store::open_task_store(&root).unwrap();
        tasks.init().unwrap();
        let mut task = Task::new("cas-resume".into(), "Prepare the draft".into());
        task.status = TaskStatus::InProgress;
        tasks.add(&task).unwrap();
        let set_staging = |dir| {
            std::fs::write(
                root.join("config.toml"),
                format!("[staging]\nlarge_artifact_dir = '{dir}'\n"),
            )
            .unwrap();
        };
        set_staging("/mnt/original");

        let context = |input: &HookInput| {
            let output = handle_session_start(input, Some(&root)).unwrap();
            let wire = serde_json::to_value(output).unwrap();
            let details = &wire["hookSpecificOutput"];
            assert!(details.get("reloadSkills").is_none());
            assert!(details.get("sessionTitle").is_none());
            details["additionalContext"].as_str().unwrap().to_owned()
        };
        let assert_headers = |text: &str| {
            assert!(
                text.starts_with("## Project hold\nProject hold: Review the plan\n"),
                "{text}"
            );
            assert!(
                text.split_once("\n\n")
                    .unwrap()
                    .1
                    .starts_with("<worker-worktree-alert"),
                "{text}"
            );
        };
        let assert_full = |text: &str, active_task: &str| {
            assert_headers(text);
            for required in ["# Factory Worker", "Your tools (worker):", active_task] {
                assert!(text.contains(required), "{text}");
            }
        };

        let mut input = session_input(tmp.path().to_str().unwrap());
        input.source = Some("startup".into());
        let first = context(&input);
        assert_full(&first, "Prepare the draft");
        input.source = Some("resume".into());
        let resumed = context(&input);
        eprintln!(
            "SESSION_REPLAY first_chars={} resume_chars={}",
            first.chars().count(),
            resumed.chars().count()
        );
        assert_headers(&resumed);
        assert!(resumed.chars().count() <= 800, "{resumed}");
        assert!(resumed.contains("Cassy resume:"), "{resumed}");

        task.title = "Review the draft".into();
        tasks.update(&task).unwrap();
        set_staging("/mnt/updated");
        let changed = context(&input);
        assert_headers(&changed);
        for required in ["Cassy resume:", "Review the draft", "/mnt/updated"] {
            assert!(changed.contains(required), "{changed}");
        }
        for unchanged in ["# Factory Worker", "Your tools (worker):", "Codex skills:"] {
            assert!(!changed.contains(unchanged), "{changed}");
        }
        let repeated = context(&input);
        assert_eq!(repeated, resumed);

        // Changed instructions and history resets require a full reload.
        std::fs::write(tmp.path().join("AGENTS.md"), "New project guidance").unwrap();
        assert_full(&context(&input), "Review the draft");
        for source in ["compact", "clear", "startup"] {
            input.source = Some(source.into());
            assert_full(&context(&input), "Review the draft");
        }
        input.source = Some("resume".into());
        input.session_id = "new-session".into();
        assert_full(&context(&input), "Review the draft");
    }

    /// WP2 (audit cas-1660 M30): the assembled SessionStart payload must fit
    /// the 9,216 B budget — and so Claude Code's 10,000-character inline hook
    /// cap — for every role, on a store that carries the sections that used
    /// to overflow it: a near-maximum current handoff per role and a full
    /// knowledge index. Before WP2 the worker payload was 11,820 B and the
    /// supervisor 13,181 B, so the harness showed a ~2 KB preview instead.
    #[test]
    fn assembled_session_start_fits_the_budget_for_every_role() {
        use crate::hooks::handlers::session_budget::SESSION_START_BUDGET_BYTES;
        use cas_store::{
            IngestBatch, KnowledgePage, KnowledgeStore, PageWrite, SqliteKnowledgeStore,
        };

        let tmp = tempfile::tempdir().unwrap();
        let store = crate::store::SqliteStore::open(tmp.path()).unwrap();
        store.init().unwrap();
        for index in 0..5 {
            store
                .add(&crate::types::Entry::new(
                    format!("budget-memory-{index}"),
                    format!("a representative learning captured in session {index} about the parser cache"),
                ))
                .unwrap();
        }
        let handoff_body = "## STATE\n".to_string()
            + &"- epic cas-1660 lane merged; next step is assembly and the release train.\n"
                .repeat(70);
        for role in ["supervisor", "worker"] {
            let mut handoff =
                crate::types::Entry::new(format!("budget-handoff-{role}"), handoff_body.clone());
            handoff.title = Some(format!("{role} handoff: audit fixes in flight"));
            handoff.tags = vec!["handoff".to_string(), format!("role:{role}")];
            store.add(&handoff).unwrap();
        }
        let knowledge = SqliteKnowledgeStore::open(tmp.path()).unwrap();
        let pages: Vec<PageWrite> = (0..40)
            .map(|index| {
                let mut page = KnowledgePage::new(
                    knowledge.generate_id().unwrap(),
                    "architecture",
                    format!("Representative subsystem page {index:02}"),
                );
                page.snippet = "How one subsystem is wired, which seams it exposes, and the decisions that shaped it.".to_string();
                page.sources = vec!["docs/source.md".to_string()];
                PageWrite {
                    page,
                    body: "body".to_string(),
                }
            })
            .collect();
        knowledge
            .commit_ingest(&IngestBatch {
                pages,
                ..Default::default()
            })
            .unwrap();

        for (label, role, worker_cli, supervisor_cli, hook_harness, expects_hint) in [
            ("plain", None, None, None, None, false),
            ("worker", Some("worker"), Some("claude"), None, None, false),
            (
                "supervisor",
                Some("supervisor"),
                Some("claude"),
                Some("codex"),
                None,
                true,
            ),
            (
                "codex-worker",
                Some("worker"),
                Some("codex"),
                None,
                None,
                true,
            ),
            (
                "claude-supervisor",
                Some("supervisor"),
                Some("codex"),
                Some("claude"),
                None,
                false,
            ),
            (
                "claude-hook",
                Some("worker"),
                Some("codex"),
                None,
                Some("claude"),
                false,
            ),
        ] {
            let mut env = staging_env(role.unwrap_or("worker"));
            if role.is_none() {
                env.remove("CAS_AGENT_ROLE");
            } else {
                env.set("CAS_AGENT_NAME", "budget-agent-with-a-representative-name");
                env.set("CAS_FACTORY_SESSION", "budget-factory-session");
            }
            env.remove("CLAUDE_CONFIG_DIR");
            match worker_cli {
                Some(cli) => env.set("CAS_FACTORY_WORKER_CLI", cli),
                None => env.remove("CAS_FACTORY_WORKER_CLI"),
            }
            match supervisor_cli {
                Some(cli) => env.set("CAS_FACTORY_SUPERVISOR_CLI", cli),
                None => env.remove("CAS_FACTORY_SUPERVISOR_CLI"),
            }
            match hook_harness {
                Some(harness) => env.set("CAS_HOOK_HARNESS", harness),
                None => env.remove("CAS_HOOK_HARNESS"),
            }
            let input = HookInput {
                session_id: format!("budget-session-{label}"),
                cwd: tmp.path().to_string_lossy().into_owned(),
                hook_event_name: "SessionStart".to_string(),
                permission_mode: Some("default".to_string()),
                ..HookInput::default()
            };
            // The fixture represents this reader's saved handoff, rather than
            // an unowned role-wide memory from another session.
            let saved_role = role.unwrap_or("supervisor");
            let mut handoff = store.get(&format!("budget-handoff-{saved_role}")).unwrap();
            cas_core::memory::handoff::HandoffLineage::for_local_machine().stamp(&mut handoff);
            store.update(&handoff).unwrap();
            let context =
                additional_context(handle_session_start(&input, Some(tmp.path())).unwrap());
            // pin: supported invocation must survive the aggregate context budget,
            // and describe the reader's harness rather than its workers' harness.
            let hint = context
                .lines()
                .find(|line| line.starts_with("Codex skills:"));
            assert_eq!(
                hint.is_some(),
                expects_hint,
                "{label}: finish hint presence"
            );
            if let Some(hint) = hint {
                assert!(
                    hint.contains("`$finish`") && hint.contains("say `finish`"),
                    "{label}: {hint}"
                );
                assert!(!hint.contains("/finish"), "{label}: {hint}");
            }
            assert!(
                context.len() <= SESSION_START_BUDGET_BYTES,
                "{label} SessionStart payload is {} bytes, over the {SESSION_START_BUDGET_BYTES}B \
                 budget; Claude Code would file it to disk and show a ~2 KB preview",
                context.len()
            );
            let card = crate::hooks::tool_card::session_start_card(role, tmp.path());
            assert_eq!(card.is_some(), role.is_some(), "{label}: tool card presence");
            if let Some(card) = card {
                assert!(context.contains(&card), "{label} lost its tool card: {context}");
            }
            assert_eq!(
                context.contains("Current Handoff"), role != Some("worker"),
                "{label} lost the handoff pointer entirely: {context}"
            );
            assert_eq!(
                context.contains("### budget-handoff-"), role != Some("worker"),
                "{label} must retain the saved handoff id: {context}"
            );
            match role {
                Some("worker") => assert!(context.contains("# Factory Worker"), "{label}"),
                Some("supervisor") => assert!(context.contains("# Factory Supervisor"), "{label}"),
                _ => {}
            }
        }
    }
}

// ─── Session title computation (cas-ae09) ─────────────────────────────────

/// Compute the `sessionTitle` string for a factory session.
///
/// Returns `None` for non-factory sessions (empty or unknown role) so the
/// `sessionTitle` field is absent from the SessionStart JSON output, preserving
/// the unchanged wire shape for regular interactive sessions.
///
/// ## Title formats
///
/// | Role       | Condition              | Title                                  |
/// |------------|------------------------|----------------------------------------|
/// | worker     | active in-progress task | `[worker] <task-id> · <title ≤40ch>` |
/// | worker     | no active task          | `[worker] idle`                        |
/// | supervisor | in-progress epic exists | `[supervisor] <epic-id>`              |
/// | supervisor | no in-progress epic     | `[supervisor] factory`                 |
/// | other / "" | —                       | `None`                                 |
pub(crate) fn compute_session_title(agent_role: &str, active_tasks: &[Task]) -> Option<String> {
    match agent_role {
        "worker" => {
            let title = active_tasks.first().map(|t| {
                let preview = truncate_display(&t.title, 40);
                format!("[worker] {} · {}", t.id, preview)
            });
            Some(title.unwrap_or_else(|| "[worker] idle".to_string()))
        }
        "supervisor" => {
            let epic_context = active_tasks
                .iter()
                .find(|t| t.task_type == TaskType::Epic)
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "factory".to_string());
            Some(format!("[supervisor] {epic_context}"))
        }
        _ => None,
    }
}

// ─── Skill drift detection (cas-f9ad) ─────────────────────────────────────

/// Check whether working-tree skill files have changed since *this* session
/// last loaded them. Each session marker stores a content fingerprint of the
/// actual `SKILL.md` paths and bytes under the project harness directories.
///
/// A missing marker is the initial load: record the fingerprint without
/// requesting another reload. A later mismatch means the files served from
/// disk moved mid-session, so update the marker and emit `reloadSkills`.
///
/// This deliberately does not compare HEAD with origin/staging. In a shared
/// checkout another worker can correct a safety-critical skill on disk while
/// the remote relationship stays unchanged; the disk file is authoritative.
/// Read/write failures remain best-effort and never block `SessionStart`.
pub(crate) fn detect_and_mark_skill_drift(cas_root: &Path, session_id: &str) -> bool {
    if session_id.trim().is_empty() {
        return false;
    }

    let marker_path = cas_root.join(format!("session_skills_seen_{session_id}"));
    let Some(fingerprint) = working_tree_skill_fingerprint(cas_root) else {
        return false;
    };
    let marker = std::fs::read_to_string(&marker_path).ok();

    if marker.as_deref() == Some(fingerprint.as_str()) {
        return false;
    }
    let first_load = marker.is_none();
    let _ = std::fs::write(&marker_path, fingerprint.as_bytes());
    !first_load
}

fn working_tree_skill_fingerprint(cas_root: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};

    fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
        if !dir.exists() {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                collect(&path, out)?;
            } else if path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md") {
                out.push(path);
            }
        }
        Ok(())
    }

    let project_root = cas_root.parent()?;
    let mut files = Vec::new();
    for relative in [".claude/skills", ".codex/skills", ".grok/skills"] {
        collect(&project_root.join(relative), &mut files).ok()?;
    }
    files.sort();

    let mut hasher = Sha256::new();
    hasher.update(b"cas-working-tree-skills-v1\0");
    for path in files {
        let relative = path.strip_prefix(project_root).ok()?;
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(std::fs::read(&path).ok()?);
        hasher.update(b"\0");
    }
    Some(format!("sha256:{:x}", hasher.finalize()))
}

/// Build the opt-in Phase 3 (cas-3efe) integrations banner.
///
/// Returns `None` unless **all three** conditions hold:
/// 1. `config.integrations.session_start_warn == true` (project-level
///    `.cas/config.toml`; the spec scopes the flag to project config).
/// 2. The repo root resolves (cas_root parent).
/// 3. At least one platform's [`crate::cli::integrate::types::VerifyReport`]
///    returns `has_stale() == true`.
///
/// `McpUnreachable` and `not_configured` are deliberately silent here: they
/// aren't actionable enough to displace the codemap freshness banner that
/// shares this slot. Failures during reading/verifying are swallowed —
/// SessionStart should never block on a misconfigured integration.
///
/// Takes the already-loaded [`Config`](crate::config::Config) by reference
/// rather than reloading from disk, so the SessionStart hook only parses
/// `config.toml` once per fire.
pub(crate) fn build_integrations_session_start_banner(
    cas_root: &Path,
    config: &crate::config::Config,
) -> Option<String> {
    let opt_in = config
        .integrations
        .as_ref()
        .map(|i| i.session_start_warn)
        .unwrap_or(false);
    if !opt_in {
        return None;
    }
    let repo_root = cas_root.parent()?;
    let reports = crate::cli::integrate::doctor::collect_reports(repo_root);
    let body = crate::cli::integrate::doctor::session_start_banner_text(&reports, true)?;
    let safe_body = escape_xml_text(&body);
    Some(format!(
        "<integrations-freshness severity=\"info\">\n{safe_body}\n</integrations-freshness>"
    ))
}

/// Minimal XML-text escape so a recorded platform ID containing `<`, `>`,
/// `&`, `"`, or `'` cannot mis-close the wrapper tag (or inject an
/// attribute into the opening tag). Used only for SessionStart banner
/// bodies whose content is platform-supplied via SKILL.md keep blocks.
fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

// ── Worker worktree assertion (cas-bea2, LAYER 3) ─────────────────────────

/// Prepend a critical warning to `context` if the session cwd of an isolated
/// factory worker is:
/// - outside the assigned worktree (`CAS_CLONE_PATH`), OR
/// - NOT on a `factory/<name>` branch (allowlist semantics: main, master,
///   staging, epic/*, arbitrary branches, and detached HEAD are all denied —
///   fail-closed).
///
/// Only fires when `CAS_AGENT_ROLE=worker` AND `CAS_CLONE_PATH` is set.
/// Non-factory sessions and non-isolated workers are silent pass-through.
/// Best-effort: git failures and absent env vars are treated as "no mismatch".
pub(crate) fn build_worker_worktree_assertion(cwd: &str, context: String) -> String {
    let role = std::env::var("CAS_AGENT_ROLE").unwrap_or_default();
    if !role.eq_ignore_ascii_case("worker") {
        return context;
    }
    let clone_path = match std::env::var("CAS_CLONE_PATH") {
        Ok(p) if !p.is_empty() => p,
        _ => return context,
    };

    let mut warnings: Vec<String> = Vec::new();

    // Check 1: session cwd is inside the assigned worktree
    let cwd_path = std::path::Path::new(cwd);
    let worktree_path = std::path::Path::new(&clone_path);
    if !cwd_path.starts_with(worktree_path) {
        let change_dir =
            crate::worktree::GitOperations::shell_remedies([("cd", &[clone_path.as_str()][..])])
                .map(|[command]| command)
                .unwrap_or_else(|refusal| refusal);
        let cwd = crate::worktree::GitOperations::visible_git_label(cwd);
        let clone_path = crate::worktree::GitOperations::visible_git_label(&clone_path);
        warnings.push(format!(
            "⚠️  CWD MISMATCH: Session cwd ({cwd}) is outside your assigned worktree \
            ({clone_path}).\n   Run: {change_dir}"
        ));
    }

    // Check 2: HEAD must be on a factory/<name> branch (allowlist).
    // Detached HEAD is also warned — fail-closed.
    let worker_name =
        std::env::var("CAS_AGENT_NAME").unwrap_or_else(|_| "<worker-name>".to_string());
    let branch_result = crate::bounded_process::Command::new("git")
        .args(["-C", cwd, "symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string());
    let lane = format!("factory/{worker_name}");
    let switch =
        crate::worktree::GitOperations::git_remedies([&["switch", &lane]]).map(|[switch]| switch);
    match branch_result {
        None => {
            let switch = switch.clone().unwrap_or_else(|refusal| refusal);
            warnings.push(format!(
                "⚠️  DETACHED HEAD: Cannot determine current branch.\n   \
                Switch first: {switch}"
            ));
        }
        Some(ref branch) if !branch.starts_with("factory/") => {
            let switch = switch.unwrap_or_else(|refusal| refusal);
            let branch = crate::worktree::GitOperations::visible_git_label(branch);
            warnings.push(format!(
                "⚠️  WRONG BRANCH: HEAD is on '{branch}', not your factory branch. \
                Switch first:\n   {switch}"
            ));
        }
        // cas-dc08: a factory branch is allowed only when the one ownership
        // resolver calls it this worker's own; a sibling's or an unrecognized
        // suffix warns like any other wrong branch.
        Some(ref branch) => {
            let registered = crate::store::find_cas_root_ignoring_env(cwd_path)
                .map(|root| crate::factory_isolation::registered_factory_names(&root))
                .unwrap_or_default();
            use crate::factory_isolation::BranchOwnership;
            let owner = match crate::factory_isolation::branch_ownership(&worker_name, Some(branch), &registered) {
                ownership if ownership.is_own() => None,
                BranchOwnership::Sibling { owner } => Some(format!("worker {owner}'s branch")),
                _ => Some("not one of your factory branches".to_string()),
            };
            if let Some(owner) = owner {
                let switch = switch.unwrap_or_else(|refusal| refusal);
                let branch = crate::worktree::GitOperations::visible_git_label(branch);
                warnings.push(format!(
                    "⚠️  WRONG BRANCH: HEAD is on '{branch}' ({owner}).\n   \
                    Workers may only commit on factory/{worker_name} or \
                    factory/{worker_name}-<task-id>. Switch first:\n   {switch}"
                ));
            }
        }
    }

    if warnings.is_empty() {
        return context;
    }

    let banner = format!(
        "<worker-worktree-alert severity=\"critical\">\n{}\n</worker-worktree-alert>",
        warnings.join("\n\n")
    );

    // Prepend: critical alerts must appear before other context
    if context.is_empty() {
        banner
    } else {
        format!("{banner}\n{context}")
    }
}

/// Compute session outcome based on metrics and friction events
///
/// Outcome determination priority:
/// Handle SessionEnd hook - generate session summary and mark for extraction
pub fn handle_session_end(
    input: &HookInput,
    cas_root: Option<&Path>,
) -> Result<HookOutput, MemError> {
    let cas_root = match cas_root {
        Some(root) => root,
        None => return Ok(HookOutput::empty()),
    };

    cleanup_agent_leases_for_end(cas_root, &input.session_id, input.reason.as_deref());

    let mut stores = HookStores::new(cas_root);

    // Get observations from this session
    let entry_store = stores.entries()?;
    let entries = entry_store.list()?;
    let session_observations: Vec<_> = entries
        .iter()
        .filter(|e| e.session_id.as_deref() == Some(&input.session_id))
        .collect();

    let session_count = session_observations.len();
    let supervisor_actionable_idle_minutes =
        if std::env::var("CAS_AGENT_ROLE").ok().as_deref() == Some("supervisor") {
            std::env::var("CAS_FACTORY_SESSION")
                .ok()
                .and_then(|session| {
                    crate::ui::factory::supervisor_progress_from_session_metadata_named(&session)
                })
                .map(|(_, tracker)| tracker.actionable_idle_minutes_at(chrono::Utc::now()))
        } else {
            None
        };
    if let Some(minutes) = supervisor_actionable_idle_minutes {
        eprintln!("cas: Supervisor actionable-idle minutes: {minutes}");
    }

    // A default reminder is a one-shot thought attached to this exact session.
    // Cancel it synchronously at SessionEnd so a later session never receives
    // stale monitoring instructions. Explicit cross-session reminders remain
    // pending and disclose their origin and creation time on delivery.
    if let Ok(reminders) = crate::store::open_reminder_store(cas_root) {
        match reminders.cancel_pending_for_origin_session(&input.session_id) {
            Ok(cancelled) if cancelled > 0 => {
                eprintln!("cas: Cancelled {cancelled} session-scoped reminder(s)");
            }
            Ok(_) => {}
            Err(error) => eprintln!("cas: Failed to cancel session reminders: {error}"),
        }
    }

    // Factory session hygiene (task cas-a9ab): append a durable manifest of
    // the uncommitted state (a worker's own worktree, else main) so the next supervisor can see
    // what was left behind if this session died mid-task. Best-effort —
    // never let hygiene logging break session-end.
    {
        let agent_name = std::env::var("CAS_AGENT_NAME").ok();
        let agent_role = std::env::var("CAS_AGENT_ROLE").ok();
        let worker_worktree = crate::hooks::handlers::session_hygiene::worker_worktree_from_env();
        if let Some(path) = crate::hooks::handlers::session_hygiene::write_session_end_manifest(
            cas_root,
            worker_worktree.as_deref(),
            &input.session_id,
            agent_name.as_deref(),
            agent_role.as_deref(),
        ) {
            eprintln!("cas: Wrote session-end manifest to {}", path.display());
        }
        if let Err(error) =
            crate::hooks::handlers::session_hygiene::write_current_state_snapshot(cas_root)
        {
            eprintln!("cas: Failed to write current-state snapshot: {error}");
        }
    }

    // Notify daemon via socket that session ended
    {
        use crate::agent_id::get_cc_pid_for_hook;
        use crate::mcp::socket::{DaemonEvent, send_event};
        let cc_pid = get_cc_pid_for_hook();
        let event = DaemonEvent::SessionEnd {
            session_id: input.session_id.clone(),
            cc_pid: Some(cc_pid),
        };
        if send_event(cas_root, &event).is_ok() {
            eprintln!("cas: Notified daemon of session end");
        }
    }

    // Clean up current_session file
    let _ = std::fs::remove_file(cas_root.join("current_session"));

    // Clean up session files used for context boosting
    clear_session_files(cas_root);

    // Clean up OTEL context file
    let _ = OtelContext::remove(cas_root);

    // Clean up verifier marker file (safety cleanup in case subagent didn't clean up)
    let _ = std::fs::remove_file(cas_root.join(".verifier_unjail_marker"));

    if session_count == 0 {
        eprintln!(
            "cas: Session {} ended (no observations)",
            &input.session_id[..8.min(input.session_id.len())]
        );
        return Ok(HookOutput::empty());
    }

    // Log session end
    eprintln!(
        "cas: Session {} ended with {} observations",
        &input.session_id[..8.min(input.session_id.len())],
        session_count
    );

    // Check if AI features are enabled
    let config = Config::load(cas_root).unwrap_or_default();
    let should_summarize = config
        .hooks
        .as_ref()
        .map(|h| h.generate_summaries)
        .unwrap_or(false);

    // Generate session title and compute outcome (reuses single SqliteStore)
    if let Some(sqlite_store) = stores.sqlite() {
        match generate_session_title_sync(&session_observations) {
            Ok(title) => {
                if sqlite_store
                    .update_session_title(&input.session_id, &title)
                    .is_ok()
                {
                    eprintln!("cas: Session title: {title}");
                }
            }
            Err(e) => {
                eprintln!("cas: Title generation failed: {e}");
            }
        }

        // Compute session outcome
        let session_opt = sqlite_store.get_session(&input.session_id).ok().flatten();

        let outcome = if let Some(session) = session_opt {
            if session.tasks_closed > 0 {
                cas_types::SessionOutcome::TasksCompleted
            } else if session.entries_created > 0 {
                cas_types::SessionOutcome::LearningsCreated
            } else if session.tool_uses > 0 {
                cas_types::SessionOutcome::Exploration
            } else {
                cas_types::SessionOutcome::Abandoned
            }
        } else if session_count > 0 {
            cas_types::SessionOutcome::Exploration
        } else {
            cas_types::SessionOutcome::Abandoned
        };

        if sqlite_store
            .update_session_signals(&input.session_id, Some(outcome), None, None)
            .is_ok()
        {
            eprintln!("cas: Session outcome: {outcome}");
        }
    }

    if should_summarize {
        // Generate summary
        let entry_store = stores.entries()?;
        {
            if let Ok(summary) = generate_session_summary_sync(&session_observations) {
                // Store the summary as a context entry
                if !summary.summary.is_empty() {
                    let id = entry_store.generate_id()?;
                    let mut content = format!("## Session Summary\n\n{}\n", summary.summary);

                    if let Some(minutes) = supervisor_actionable_idle_minutes {
                        content.push_str(&format!(
                            "\n### Factory Forward Motion\n- Actionable-idle minutes: {minutes}\n"
                        ));
                    }

                    if !summary.decisions.is_empty() {
                        content.push_str("\n### Decisions\n");
                        for decision in &summary.decisions {
                            content.push_str(&format!("- {decision}\n"));
                        }
                    }

                    if !summary.key_learnings.is_empty() {
                        content.push_str("\n### Learnings\n");
                        for learning in &summary.key_learnings {
                            content.push_str(&format!("- {learning}\n"));
                        }
                    }

                    if !summary.follow_up_tasks.is_empty() {
                        content.push_str("\n### Follow-up Tasks\n");
                        for task in &summary.follow_up_tasks {
                            content.push_str(&format!("- {task}\n"));
                        }
                    }

                    let entry = Entry {
                        id: id.clone(),
                        entry_type: EntryType::Context,
                        content,
                        tags: vec!["session-summary".to_string()],
                        session_id: Some(input.session_id.clone()),
                        ..Default::default()
                    };

                    if entry_store.add(&entry).is_ok() {
                        eprintln!("cas: Generated session summary: {id}");
                    }
                }
            }
        }
    }

    Ok(HookOutput::empty())
}

#[cfg(test)]
mod session_end_reminder_tests {
    use super::*;
    use crate::store::{init_cas_dir, open_reminder_store};
    use cas_store::{KnowledgeStore, SqliteKnowledgeStore};

    #[test]
    fn session_end_cancels_default_reminders_but_not_cross_session_opt_in() {
        let project = tempfile::tempdir().unwrap();
        let cas_root = init_cas_dir(project.path()).unwrap();
        let reminders = open_reminder_store(&cas_root).unwrap();
        for cross_session in [false, true] {
            reminders
                .create_with_scope(
                    "session-end-owner",
                    None,
                    "must not become stale",
                    cas_store::ReminderTriggerType::Time,
                    Some(chrono::Utc::now() + chrono::Duration::minutes(5)),
                    None,
                    None,
                    3600,
                    Some("factory-a"),
                    Some("session-ending"),
                    cross_session,
                    None,
                )
                .unwrap();
        }

        handle_session_end(
            &HookInput {
                session_id: "session-ending".to_string(),
                cwd: project.path().to_string_lossy().into_owned(),
                hook_event_name: "SessionEnd".to_string(),
                ..HookInput::default()
            },
            Some(&cas_root),
        )
        .unwrap();

        let pending = reminders.list_pending("session-end-owner").unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].cross_session);
        assert!(
            SqliteKnowledgeStore::open(&cas_root)
                .unwrap()
                .get_page_by_rel_path("current-state.md")
                .unwrap()
                .is_some(),
            "SessionEnd must write the deterministic current-state snapshot"
        );
    }
}

/// Generate session summary using AI (synchronous wrapper with timeout)
pub(crate) fn generate_session_summary_sync(
    observations: &[&Entry],
) -> Result<SessionSummary, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    // 5 second timeout to prevent blocking the hook for too long
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            generate_session_summary_async(observations),
        )
        .await
        .map_err(|_| MemError::Other("AI summary generation timed out after 5s".to_string()))?
    })
}

/// Generate session summary using AI
async fn generate_session_summary_async(
    observations: &[&Entry],
) -> Result<SessionSummary, MemError> {
    use crate::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    // Build prompt from observations
    let obs_text: String = observations
        .iter()
        .take(50) // Limit to prevent token overflow
        .map(|e| {
            format!(
                "- [{}] {}",
                e.source_tool.as_deref().unwrap_or("?"),
                e.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let prompt_text = format!(
        r#"Analyze these observations from a coding session and generate a structured summary.

## Observations
{obs_text}

## Task
Generate a JSON summary with:
- summary: 1-2 sentence overview of what was accomplished
- decisions: Array of key decisions made (architectural, design, etc.)
- tasks_completed: Array of tasks that were finished
- key_learnings: Array of important discoveries or patterns learned
- follow_up_tasks: Array of suggested next tasks

Respond with JSON only, no markdown:
{{"summary": "...", "decisions": [...], "tasks_completed": [...], "key_learnings": [...], "follow_up_tasks": [...]}}"#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "session_summary",
    )
    .await
    .map_err(|e| MemError::Other(format!("AI summary failed: {e}")))?;

    let response_text = result.text();

    // Parse JSON response
    let json_str = response_text
        .find('{')
        .and_then(|start| {
            response_text
                .rfind('}')
                .map(|end| &response_text[start..=end])
        })
        .unwrap_or(response_text);

    serde_json::from_str(json_str)
        .map_err(|e| MemError::Parse(format!("Failed to parse summary: {e}")))
}

/// Generate session title (synchronous wrapper with timeout)
pub fn generate_session_title_sync(observations: &[&Entry]) -> Result<String, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    // 15 second timeout - claude CLI spawn can take a few seconds
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(15),
            generate_session_title_async(observations),
        )
        .await
        .map_err(|_| MemError::Other("Title generation timed out after 15s".to_string()))?
    })
}

/// Generate a concise session title using AI
async fn generate_session_title_async(observations: &[&Entry]) -> Result<String, MemError> {
    use crate::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    if observations.is_empty() {
        return Ok("Empty session".to_string());
    }

    // Build a brief summary of what happened
    let obs_text: String = observations
        .iter()
        .take(20) // Limit to key observations
        .map(|e| {
            let tool = e.source_tool.as_deref().unwrap_or("?");
            let content = truncate_display(&e.content, 100);
            format!("- [{tool}] {content}")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let prompt_text = format!(
        r#"Generate a 5-8 word title summarizing this coding session.

## Session Activity
{obs_text}

## Examples of good titles:
- "Implemented user authentication flow"
- "Fixed payment processing bug"
- "Refactored database queries for performance"
- "Added dark mode support"
- "Set up CI/CD pipeline"

Respond with ONLY the title, no quotes or punctuation at the end."#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "session_title",
    )
    .await
    .map_err(|e| MemError::Other(format!("Title generation failed: {e}")))?;

    let title = result.text().trim().to_string();

    // Clean up the title - remove quotes if present
    let title = title.trim_matches('"').trim_matches('\'').to_string();

    // Ensure reasonable length
    if title.chars().count() > 100 {
        Ok(title.chars().take(100).collect())
    } else if title.is_empty() {
        Ok("Coding session".to_string())
    } else {
        Ok(title)
    }
}

/// Extract learnings from transcript (synchronous wrapper with timeout)
pub(crate) fn extract_learnings_sync(
    transcript_path: &str,
    file_paths: &[String],
) -> Result<Vec<ExtractedLearning>, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    // 5 second timeout to prevent blocking the hook for too long
    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            extract_learnings_async(transcript_path, file_paths),
        )
        .await
        .map_err(|_| MemError::Other("Learning extraction timed out after 5s".to_string()))?
    })
}

/// Extract learnings from transcript using AI
///
/// Reads the transcript, sends it to the model to identify project conventions
/// that the user taught Claude during the session.
async fn extract_learnings_async(
    transcript_path: &str,
    file_paths: &[String],
) -> Result<Vec<ExtractedLearning>, MemError> {
    use crate::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    // Read the transcript file
    let transcript = std::fs::read_to_string(transcript_path)
        .map_err(|e| MemError::Other(format!("Failed to read transcript: {e}")))?;

    // Skip if transcript is too short (likely no meaningful interaction)
    if transcript.len() < 500 {
        return Ok(vec![]);
    }

    // Truncate transcript if too long (keep last 50k chars - most recent context)
    // Find a valid char boundary to avoid slicing in the middle of multi-byte UTF-8 chars
    let transcript_excerpt = if transcript.len() > 50000 {
        let mut start = transcript.len() - 50000;
        // Walk forward to find a valid UTF-8 char boundary
        while start < transcript.len() && !transcript.is_char_boundary(start) {
            start += 1;
        }
        &transcript[start..]
    } else {
        &transcript
    };

    // Build file context from observed paths
    let file_context = if file_paths.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Files Modified This Session\n{}",
            file_paths
                .iter()
                .take(20)
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };

    let prompt_text = format!(
        r#"Analyze this Claude Code session transcript and extract project-specific rules or conventions that the USER TAUGHT Claude.

## What to Look For
- User corrections: "No, don't do X, instead do Y"
- User preferences: "Always use X pattern", "Never import from Y"
- API corrections: "That function doesn't exist, use Z instead"
- Framework conventions: "In this project we use X for Y"
- Style rules: "We don't use useEffect here", "Always use generated types"

## What to IGNORE
- General programming knowledge (not project-specific)
- Claude's own discoveries without user confirmation
- One-off fixes that aren't conventions
- Debugging steps

## Transcript
{transcript_excerpt}
{file_context}

## Task
Extract 0-5 project-specific rules the user taught. For each, include:
- content: The rule in imperative form ("Use X", "Never Y", "Always Z")
- path_pattern: Glob pattern for files this applies to (e.g., "**/*.tsx", "lib/**/*.ex") or null if global
- confidence: 0.7-1.0 based on how explicit the user was
- tags: Relevant tags like ["react", "elixir", "testing"]

Respond with JSON array only, no markdown:
[{{"content": "...", "path_pattern": "...", "confidence": 0.9, "tags": ["..."]}}]

If no clear learnings found, respond with: []"#
    );

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "learning_extraction",
    )
    .await
    .map_err(|e| MemError::Other(format!("Learning extraction failed: {e}")))?;

    let response_text = result.text();

    // Parse JSON response
    let json_str = response_text
        .find('[')
        .and_then(|start| {
            response_text
                .rfind(']')
                .map(|end| &response_text[start..=end])
        })
        .unwrap_or("[]");

    let learnings: Vec<ExtractedLearning> = serde_json::from_str(json_str)
        .map_err(|e| MemError::Parse(format!("Failed to parse learnings: {e}")))?;

    // Filter out low-confidence learnings
    Ok(learnings
        .into_iter()
        .filter(|l| l.confidence >= 0.7)
        .collect())
}

// ─── session-learn: 7-signal memory classifier (cas-6156 / EPIC cas-ebea) ─────

/// The Stop-hook classifier prompt (skills audit M09, cas-228e).
///
/// This is a single-turn, tool-less model call, so it gets its own prompt:
/// the signals, the output contract and one example. The `session-learn`
/// skill is the human-facing procedure and is not sent here — it used to be
/// (`include_str!`), which shipped maintainer sections and a "scan the store
/// with `search`" step the call cannot run, and its "omit the rest of the
/// body" advice produced drafts the parser rejected. Duplicate candidates are
/// passed in instead (see `build_session_learn_prompt`). The prompt lives in
/// `session_learn_classifier_prompt.txt` beside this file; the skill file is
/// the human procedure and is owned separately.
const SESSION_LEARN_CLASSIFIER_PROMPT: &str = include_str!("session_learn_classifier_prompt.txt");

/// Existing memories offered to the classifier as duplicate candidates.
const SESSION_LEARN_DEDUP_CANDIDATES: usize = 40;

/// The offset is advanced only after a successful classifier call. A skipped
/// Stop therefore keeps every unmined turn available for the next Stop.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SessionLearnIndex {
    #[serde(default)]
    last_run_unix_secs: Option<i64>,
    #[serde(default)]
    transcripts: std::collections::BTreeMap<String, SessionLearnCursor>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SessionLearnCursor {
    mtime_millis: u64,
    offset: u64,
}

pub(crate) struct SessionLearnPending {
    index: SessionLearnIndex,
    path: std::path::PathBuf,
    key: String,
    cursor: SessionLearnCursor,
    pub(crate) delta: String,
}

fn session_learn_index_path(cas_root: &std::path::Path) -> std::path::PathBuf {
    cas_root.join("session-learn-index.json")
}

fn write_session_learn_index(
    path: &std::path::Path,
    index: &SessionLearnIndex,
) -> Result<(), MemError> {
    let bytes = serde_json::to_vec(index)
        .map_err(|e| MemError::Other(format!("session-learn index serialization failed: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| MemError::Other(format!("session-learn index write failed: {e}")))
}

/// Return only content added since the last successful classifier run. The
/// cadence is project-wide for time, and per transcript for completed turns.
pub(crate) fn session_learn_prepare(
    cas_root: &std::path::Path,
    transcript_path: &str,
    enabled: bool,
    min_turns: usize,
    min_minutes: u64,
    now_unix_secs: i64,
) -> Result<Option<SessionLearnPending>, MemError> {
    use std::io::{Read, Seek};
    if !enabled {
        return Ok(None);
    }
    let path = session_learn_index_path(cas_root);
    let mut index = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<SessionLearnIndex>(&bytes)
            .map_err(|e| MemError::Other(format!("session-learn index parse failed: {e}")))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SessionLearnIndex::default(),
        Err(e) => {
            return Err(MemError::Other(format!(
                "session-learn index read failed: {e}"
            )));
        }
    };
    let before = index.transcripts.len();
    index
        .transcripts
        .retain(|name, _| std::path::Path::new(name).exists());
    if index.transcripts.len() != before {
        write_session_learn_index(&path, &index)?;
    }

    let transcript = std::path::Path::new(transcript_path);
    let mut file = std::fs::File::open(transcript)
        .map_err(|e| MemError::Other(format!("session-learn: cannot open transcript: {e}")))?;
    let metadata = file
        .metadata()
        .map_err(|e| MemError::Other(format!("session-learn: cannot stat transcript: {e}")))?;
    let mtime_millis = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    let key = transcript.to_string_lossy().into_owned();
    let old_offset = index
        .transcripts
        .get(&key)
        .filter(|old| old.offset <= metadata.len() && old.mtime_millis <= mtime_millis)
        .map_or(0, |old| old.offset);
    file.seek(std::io::SeekFrom::Start(old_offset))
        .map_err(|e| MemError::Other(format!("session-learn: cannot seek transcript: {e}")))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| {
        MemError::Other(format!("session-learn: cannot read transcript delta: {e}"))
    })?;
    // Only index complete JSONL records. A concurrent append can leave a
    // partial final record that must remain in the next delta.
    let complete_len = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    bytes.truncate(complete_len);
    let delta = String::from_utf8(bytes)
        .map_err(|e| MemError::Other(format!("session-learn: transcript is not UTF-8: {e}")))?;
    let turn_count = session_learn_completed_turns(&delta);
    let time_ready = index.last_run_unix_secs.is_none_or(|last| {
        now_unix_secs.saturating_sub(last)
            >= min_minutes.saturating_mul(60).min(i64::MAX as u64) as i64
    });
    if turn_count < min_turns || !time_ready || delta.is_empty() {
        return Ok(None);
    }
    Ok(Some(SessionLearnPending {
        index,
        path,
        key,
        cursor: SessionLearnCursor {
            mtime_millis,
            offset: old_offset + delta.len() as u64,
        },
        delta,
    }))
}

fn session_learn_completed_turns(delta: &str) -> usize {
    let mut count = 0;
    let mut pending_user = false;
    for line in delta.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value["isSidechain"] == true || value["isMeta"] == true {
            continue;
        }
        match value["type"].as_str() {
            Some("user") => {
                // Claude tool results also use type=user; only text prompts
                // represent a new turn. Loop continuations do not count.
                if let Some(content) = value["message"]["content"].as_str() {
                    pending_user = !content.contains("🔄 Loop iteration");
                }
            }
            Some("assistant") if value["message"]["stop_reason"] == "end_turn" => {
                if pending_user {
                    count += 1;
                }
                pending_user = false;
            }
            Some("event_msg") if value["payload"]["type"] == "user_message" => {
                pending_user = value["payload"]["message"]
                    .as_str()
                    .is_some_and(|text| !text.contains("🔄 Loop iteration"));
            }
            Some("event_msg") if value["payload"]["type"] == "task_complete" => {
                if pending_user && value["payload"]["error"].is_null() {
                    count += 1;
                }
                pending_user = false;
            }
            Some("response_item")
                if value["payload"]["type"] == "message" && value["payload"]["role"] == "user" =>
            {
                pending_user = true;
            }
            _ => {}
        }
    }
    count
}

pub(crate) fn session_learn_commit(
    mut pending: SessionLearnPending,
    now_unix_secs: i64,
) -> Result<(), MemError> {
    pending
        .index
        .transcripts
        .insert(pending.key, pending.cursor);
    pending.index.last_run_unix_secs = Some(now_unix_secs);
    write_session_learn_index(&pending.path, &pending.index)
}

fn build_session_learn_prompt(
    transcript_excerpt: &str,
    file_context: &str,
    existing: &[(String, String)],
) -> String {
    let existing = if existing.is_empty() {
        "(none)".to_string()
    } else {
        existing
            .iter()
            .map(|(id, content)| {
                let one_line = content.split_whitespace().collect::<Vec<_>>().join(" ");
                format!(
                    "- {id}: {}",
                    crate::hooks::handlers::handlers_middle::utils::truncate_str(&one_line, 160)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "{SESSION_LEARN_CLASSIFIER_PROMPT}\n\n## Existing memories (duplicate candidates)\n{existing}\n\n## Transcript\n{transcript_excerpt}{file_context}\n\nReturn only the JSON array."
    )
}

/// Parse the classifier's reply one element at a time, so a single malformed
/// or partial draft is dropped on its own instead of failing the whole batch
/// (audit M09: one `dedup_hits`-only draft used to lose every draft).
fn parse_session_learn_drafts(response_text: &str) -> Result<Vec<SessionLearnDraft>, MemError> {
    let json_str = response_text
        .find('[')
        .and_then(|start| {
            response_text
                .rfind(']')
                .map(|end| &response_text[start..=end])
        })
        .unwrap_or("[]");
    let items: Vec<serde_json::Value> = serde_json::from_str(json_str)
        .map_err(|e| MemError::Parse(format!("session-learn: reply is not a JSON array: {e}")))?;
    let total = items.len();
    let drafts: Vec<SessionLearnDraft> = items
        .into_iter()
        .filter_map(|item| serde_json::from_value::<SessionLearnDraft>(item).ok())
        .filter(|draft| !draft.content.trim().is_empty() || !draft.dedup_hits.is_empty())
        .collect();
    if drafts.len() < total {
        eprintln!(
            "cas: session-learn: dropped {} unusable draft(s) of {total}",
            total - drafts.len()
        );
    }
    Ok(drafts)
}

/// Run the session-learn 7-signal classifier against the transcript.
///
/// Synchronous wrapper — creates a `tokio::Runtime`, calls `session_learn_async`
/// with a 30-second timeout, and returns the draft list. `existing` is the
/// `(id, content)` list of memories offered as duplicate candidates.
///
/// Callers in `stop_flow.rs` apply the confidence gate and overlap-detection
/// (`find_similar_entry`) before writing survivors to the store.
pub(crate) fn session_learn_sync(
    transcript_path: &str,
    file_paths: &[String],
    existing: &[(String, String)],
) -> Result<Vec<SessionLearnDraft>, MemError> {
    let transcript = std::fs::read_to_string(transcript_path)
        .map_err(|e| MemError::Other(format!("session-learn: cannot read transcript: {e}")))?;
    session_learn_text_sync(&transcript, file_paths, existing)
}

/// Classify a prepared transcript slice without reopening the entire file.
pub(crate) fn session_learn_text_sync(
    transcript: &str,
    file_paths: &[String],
    existing: &[(String, String)],
) -> Result<Vec<SessionLearnDraft>, MemError> {
    use std::time::Duration;
    use tokio::runtime::Runtime;

    let rt =
        Runtime::new().map_err(|e| MemError::Other(format!("Failed to create runtime: {e}")))?;

    rt.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(30),
            session_learn_async(transcript, file_paths, existing),
        )
        .await
        .map_err(|_| MemError::Other("session-learn timed out after 30s".to_string()))?
    })
}

/// Pick the duplicate candidates offered to the classifier: the most recent
/// project memories, capped at [`SESSION_LEARN_DEDUP_CANDIDATES`].
pub(crate) fn session_learn_dedup_candidates(
    store: &dyn crate::store::Store,
) -> Vec<(String, String)> {
    store
        .recent(SESSION_LEARN_DEDUP_CANDIDATES)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| (entry.id, entry.content))
        .collect()
}

/// Async implementation — builds the classifier prompt from the supplied slice,
/// makes one single-turn call (`claude-opus-5-5` at low effort), and parses
/// the returned JSON array into `Vec<SessionLearnDraft>`.
async fn session_learn_async(
    transcript: &str,
    file_paths: &[String],
    existing: &[(String, String)],
) -> Result<Vec<SessionLearnDraft>, MemError> {
    use crate::tracing::claude_wrapper::traced_prompt;
    use cas_claude::QueryOptions;

    // Skip trivial transcripts.
    if transcript.len() < 500 {
        return Ok(vec![]);
    }

    // Keep the most-recent 50 k chars (valid UTF-8 boundary)
    let transcript_excerpt = if transcript.len() > 50_000 {
        let mut start = transcript.len() - 50_000;
        while start < transcript.len() && !transcript.is_char_boundary(start) {
            start += 1;
        }
        &transcript[start..]
    } else {
        &transcript
    };

    let file_context = if file_paths.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Files Modified This Session\n{}",
            file_paths
                .iter()
                .take(20)
                .map(|p| format!("- {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };

    let prompt_text = build_session_learn_prompt(transcript_excerpt, &file_context, existing);

    let result = traced_prompt(
        &prompt_text,
        QueryOptions::new()
            .model("claude-opus-5-5")
            .max_turns(1)
            .extra_arg("--effort")
            .extra_arg("low"),
        "session_learn",
    )
    .await
    .map_err(|e| MemError::Other(format!("session-learn LLM call failed: {e}")))?;

    parse_session_learn_drafts(&result.text())
}

#[cfg(test)]
mod session_learn_tests {
    use super::*;
    use std::io::Write;

    fn completed_turn(label: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"message\":{{\"content\":\"{label}\"}}}}\n\
             {{\"type\":\"assistant\",\"message\":{{\"stop_reason\":\"end_turn\"}}}}\n"
        )
    }

    #[test]
    fn cadence_requires_both_completed_turns_and_elapsed_minutes() {
        let root = tempfile::tempdir().unwrap();
        let transcript = root.path().join("session.jsonl");
        let path = transcript.to_str().unwrap();
        std::fs::write(&transcript, completed_turn("one")).unwrap();
        assert!(
            session_learn_prepare(root.path(), path, true, 2, 120, 1_000)
                .unwrap()
                .is_none()
        );
        assert!(!session_learn_index_path(root.path()).exists());
        std::fs::write(
            &transcript,
            format!("{}{}", completed_turn("one"), completed_turn("two")),
        )
        .unwrap();
        let first = session_learn_prepare(root.path(), path, true, 2, 120, 1_000)
            .unwrap()
            .expect("two completed turns run initially");
        session_learn_commit(first, 1_000).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap()
            .write_all(format!("{}{}", completed_turn("three"), completed_turn("four")).as_bytes())
            .unwrap();
        assert!(
            session_learn_prepare(root.path(), path, true, 2, 120, 1_001)
                .unwrap()
                .is_none()
        );
        let second = session_learn_prepare(root.path(), path, true, 2, 120, 8_200)
            .unwrap()
            .expect("elapsed minutes and two new turns run");
        assert!(second.delta.contains("three") && second.delta.contains("four"));
    }

    #[test]
    fn second_run_receives_only_unmined_delta_and_skips_loop_turns() {
        let root = tempfile::tempdir().unwrap();
        let transcript = root.path().join("session.jsonl");
        let path = transcript.to_str().unwrap();
        std::fs::write(&transcript, completed_turn("first")).unwrap();
        let first = session_learn_prepare(root.path(), path, true, 1, 0, 1_000)
            .unwrap()
            .unwrap();
        assert!(first.delta.contains("first"));
        session_learn_commit(first, 1_000).unwrap();
        let added = format!(
            "{}{}",
            completed_turn("🔄 Loop iteration 2"),
            completed_turn("second")
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap()
            .write_all(added.as_bytes())
            .unwrap();
        let second = session_learn_prepare(root.path(), path, true, 1, 0, 1_001)
            .unwrap()
            .unwrap();
        assert_eq!(second.delta, added);
        assert!(!second.delta.contains("first"));
        assert_eq!(session_learn_completed_turns(&second.delta), 1);
    }

    #[test]
    fn codex_counts_only_successful_completed_user_turns() {
        let delta = concat!(
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"work\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"error\":\"failed\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"work again\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        );
        assert_eq!(session_learn_completed_turns(delta), 1);
    }

    #[test]
    fn incomplete_jsonl_tail_is_retained_for_the_next_run() {
        let root = tempfile::tempdir().unwrap();
        let transcript = root.path().join("session.jsonl");
        let path = transcript.to_str().unwrap();
        std::fs::write(
            &transcript,
            format!("{}{{\"type\":\"user\"", completed_turn("ready")),
        )
        .unwrap();
        let pending = session_learn_prepare(root.path(), path, true, 1, 0, 1_000)
            .unwrap()
            .unwrap();
        assert_eq!(pending.delta, completed_turn("ready"));
        session_learn_commit(pending, 1_000).unwrap();
        std::fs::OpenOptions::new().append(true).open(&transcript).unwrap()
            .write_all(b",\"message\":{\"content\":\"next\"}}\n{\"type\":\"assistant\",\"message\":{\"stop_reason\":\"end_turn\"}}\n")
            .unwrap();
        let next = session_learn_prepare(root.path(), path, true, 1, 0, 1_001)
            .unwrap()
            .unwrap();
        assert!(next.delta.contains("next"));
        assert!(!next.delta.contains("ready"));
    }

    #[test]
    fn disabled_does_not_write_index_and_deleted_transcripts_are_pruned() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("old.jsonl");
        let live = root.path().join("live.jsonl");
        std::fs::write(&old, completed_turn("old")).unwrap();
        std::fs::write(&live, completed_turn("live")).unwrap();
        let old_path = old.to_str().unwrap();
        let live_path = live.to_str().unwrap();
        assert!(
            session_learn_prepare(root.path(), old_path, false, 1, 0, 1_000)
                .unwrap()
                .is_none()
        );
        assert!(!session_learn_index_path(root.path()).exists());
        let first = session_learn_prepare(root.path(), old_path, true, 1, 0, 1_000)
            .unwrap()
            .unwrap();
        session_learn_commit(first, 1_000).unwrap();
        std::fs::remove_file(&old).unwrap();
        assert!(
            session_learn_prepare(root.path(), live_path, true, 2, 0, 1_001)
                .unwrap()
                .is_none()
        );
        let index: SessionLearnIndex =
            serde_json::from_slice(&std::fs::read(session_learn_index_path(root.path())).unwrap())
                .unwrap();
        assert!(!index.transcripts.contains_key(old_path));
    }

    #[test]
    fn session_learn_prompt_is_the_dedicated_classifier_prompt() {
        let existing = vec![(
            "cas-e0a1".to_string(),
            "Epics branch\nfrom main.".to_string(),
        )];
        let prompt = build_session_learn_prompt("transcript excerpt", "", &existing);
        assert!(prompt.starts_with(SESSION_LEARN_CLASSIFIER_PROMPT));
        assert!(
            prompt.contains("## Transcript\ntranscript excerpt"),
            "{prompt}"
        );
        // Duplicate candidates are passed in: the call cannot search.
        assert!(
            prompt.contains("- cas-e0a1: Epics branch from main."),
            "{prompt}"
        );
        // The human skill (frontmatter, tool steps, maintainer notes) is not sent.
        for absent in ["managed_by:", "mcp__cas__", "Kill switch", "omit the rest"] {
            assert!(!prompt.contains(absent), "prompt must not carry {absent:?}");
        }
        let none = build_session_learn_prompt("t", "", &[]);
        assert!(none.contains("## Existing memories (duplicate candidates)\n(none)"));
    }

    /// Audit M09: one partial draft (a `dedup_hits`-only object, as the old
    /// prompt asked for) used to fail the whole `Vec` parse and drop every
    /// draft. Now it parses with defaults, and a malformed element is dropped
    /// on its own.
    #[test]
    fn a_partial_or_malformed_draft_does_not_drop_the_batch() {
        let reply = r#"Here you go:
        [
          {"signal":"pattern","entry_type":"learning","scope":"project","tags":["git"],
           "content":"Rebase worker branches onto the epic tip before a merge request.","confidence":0.8,"dedup_hits":[]},
          {"dedup_hits":["cas-1234"]},
          {"signal":"idea","confidence":"high"},
          "not an object"
        ]"#;
        let drafts = parse_session_learn_drafts(reply).expect("array parses");
        assert_eq!(drafts.len(), 2, "{drafts:?}");
        assert_eq!(drafts[0].signal, "pattern");
        assert_eq!(drafts[1].dedup_hits, ["cas-1234"]);
        assert!(drafts[1].content.is_empty());
        assert_eq!(drafts[1].confidence, 0.0);

        assert!(
            parse_session_learn_drafts("no array at all")
                .unwrap()
                .is_empty()
        );
    }

    /// Confirm `SessionLearnDraft` round-trips through JSON correctly.
    /// This exercises the serde mapping without a live LLM.
    #[test]
    fn session_learn_draft_deserializes_from_json() {
        let json = r#"[
          {
            "signal": "correction",
            "entry_type": "preference",
            "scope": "global",
            "tags": ["correction", "scope-discipline"],
            "content": "When a worker flags a real gap, amend the AC rather than working around it.",
            "confidence": 0.9,
            "dedup_hits": []
          },
          {
            "signal": "pattern",
            "entry_type": "learning",
            "scope": "project",
            "tags": ["pattern", "git"],
            "content": "Single-commit branches self-cert through the verification gate; multi-commit stacks hit jail.",
            "confidence": 0.85,
            "dedup_hits": [],
            "notes": "Confirmed by cas-8edb"
          }
        ]"#;

        let drafts: Vec<SessionLearnDraft> =
            serde_json::from_str(json).expect("draft JSON must parse");
        assert_eq!(drafts.len(), 2);

        let correction = &drafts[0];
        assert_eq!(correction.signal, "correction");
        assert_eq!(correction.entry_type, "preference");
        assert_eq!(correction.scope, "global");
        assert!((correction.confidence - 0.9).abs() < f32::EPSILON);
        assert!(correction.dedup_hits.is_empty());
        assert!(correction.notes.is_none());

        let pattern = &drafts[1];
        assert_eq!(pattern.signal, "pattern");
        assert_eq!(pattern.notes.as_deref(), Some("Confirmed by cas-8edb"));
    }

    /// Empty-array response is valid and must not error.
    #[test]
    fn session_learn_draft_accepts_empty_array() {
        let drafts: Vec<SessionLearnDraft> =
            serde_json::from_str("[]").expect("empty array must parse");
        assert!(drafts.is_empty());
    }

    /// `session_learn_sync` on a too-short transcript must return Ok([]) without
    /// attempting an LLM call (the < 500 byte guard in session_learn_async).
    /// We verify this by pointing at a real temp file with tiny content.
    #[test]
    fn session_learn_sync_skips_trivial_transcript() {
        use std::io::Write;
        let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
        writeln!(tmp, "short").expect("write");
        let path = tmp.path().to_str().unwrap().to_string();

        let result = session_learn_sync(&path, &[], &[]);
        assert!(
            result.is_ok(),
            "trivial transcript must return Ok, not Err: {result:?}"
        );
        assert!(
            result.unwrap().is_empty(),
            "trivial transcript must return empty draft list"
        );
    }
}

// ── Worker worktree assertion tests (cas-bea2, LAYER 3) ───────────────────
#[cfg(test)]
mod worker_worktree_assertion_tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    fn make_git_repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().expect("tempdir");
        let p = tmp.path();
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "t@t.com"],
            vec!["config", "user.name", "T"],
        ] {
            crate::bounded_process::Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }
        std::fs::write(p.join("r.txt"), "r").unwrap();
        for args in [vec!["add", "."], vec!["commit", "-m", "init"]] {
            crate::bounded_process::Command::new("git")
                .args(&args)
                .current_dir(p)
                .output()
                .unwrap();
        }
        tmp
    }

    /// Non-worker role → pass-through (no banner)
    #[test]
    fn non_worker_passes_through() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("supervisor")),
            ("CAS_CLONE_PATH", Some("/tmp/some-worktree")),
        ]);
        let ctx = "some context".to_string();
        let result = build_worker_worktree_assertion("/tmp/other", ctx.clone());
        assert_eq!(result, ctx, "supervisor must not be warned");
    }

    /// Worker with no CAS_CLONE_PATH → pass-through (not isolated)
    #[test]
    fn no_clone_path_passes_through() {
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", None),
        ]);
        let ctx = "some context".to_string();
        let result = build_worker_worktree_assertion("/tmp/foo", ctx.clone());
        assert_eq!(result, ctx);
    }

    /// CWD outside worktree → warning prepended
    #[test]
    fn cwd_outside_worktree_prepends_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let worktree = tmp.path().join("wt").to_string_lossy().to_string();
        let other = tmp.path().join("other").to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", Some(&worktree)),
        ]);

        let result = build_worker_worktree_assertion(&other, String::new());
        assert!(
            result.contains("CWD MISMATCH"),
            "expected CWD MISMATCH warning: {result}"
        );
        assert!(
            result.contains("worker-worktree-alert"),
            "expected XML wrapper: {result}"
        );
    }

    /// CWD inside worktree on a non-factory branch (e.g. main) → branch warning prepended
    #[test]
    fn non_factory_branch_prepends_warning() {
        let tmp = make_git_repo(); // on main
        let p = tmp.path().to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", Some(&p)),
            ("CAS_AGENT_NAME", Some("worker{a,b}!e")),
        ]);

        let result = build_worker_worktree_assertion(&p, String::new());
        // pin: session-start switch advice preserves the worker branch as one argument.
        assert!(
            result.contains("git switch 'factory/worker{a,b}!e'"),
            "{result}"
        );
        assert!(
            result.contains("WRONG BRANCH"),
            "expected WRONG BRANCH warning for 'main': {result}"
        );
        assert!(
            result.contains("main"),
            "expected branch name 'main' in warning: {result}"
        );
    }

    /// CWD inside worktree on an epic branch → branch warning prepended
    /// (Regression guard: epic/* used to bypass the denylist.)
    #[test]
    fn epic_branch_prepends_warning() {
        let tmp = make_git_repo();
        let p = tmp.path();

        crate::bounded_process::Command::new("git")
            .args(["checkout", "-b", "epic/cas-073f"])
            .current_dir(p)
            .output()
            .unwrap();

        let ps = p.to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", Some(&ps)),
        ]);

        let result = build_worker_worktree_assertion(&ps, String::new());
        assert!(
            result.contains("WRONG BRANCH"),
            "expected WRONG BRANCH warning for epic branch: {result}"
        );
        assert!(
            result.contains("epic/cas-073f"),
            "expected branch name in warning: {result}"
        );
    }

    /// CWD inside worktree on detached HEAD → branch warning prepended (fail-closed)
    #[test]
    fn detached_head_prepends_warning() {
        let tmp = make_git_repo();
        let p = tmp.path();

        // Detach HEAD by checking out the commit SHA directly
        let head_out = crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap();
        let sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
        crate::bounded_process::Command::new("git")
            .args(["checkout", "--detach", &sha])
            .current_dir(p)
            .output()
            .unwrap();

        let ps = p.to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", Some(&ps)),
        ]);

        let result = build_worker_worktree_assertion(&ps, String::new());
        assert!(
            result.contains("DETACHED HEAD"),
            "expected DETACHED HEAD warning: {result}"
        );
    }

    /// CWD inside worktree on the worker's own factory branch → no warning;
    /// a factory branch the worker does not own warns (cas-dc08).
    #[test]
    fn factory_branch_is_clean() {
        let tmp = make_git_repo();
        let p = tmp.path();
        let checkout = |branch: &str| {
            crate::bounded_process::Command::new("git")
                .args(["checkout", "-b", branch])
                .current_dir(p)
                .output()
                .unwrap();
        };
        checkout("factory/test-w");

        let ps = p.to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_AGENT_NAME", Some("test-w")),
            ("CAS_CLONE_PATH", Some(&ps)),
        ]);

        let original_ctx = "existing context".to_string();
        let result = build_worker_worktree_assertion(&ps, original_ctx.clone());
        assert_eq!(
            result, original_ctx,
            "no warning on factory branch, got: {result}"
        );

        for foreign in ["factory/test-w-scratch", "factory/other-worker"] {
            checkout(foreign);
            let result = build_worker_worktree_assertion(&ps, original_ctx.clone());
            assert!(result.starts_with("<worker-worktree-alert"), "{foreign}: {result}");
        }
    }

    /// Existing context is preserved (warning is prepended, not replacing)
    #[test]
    fn warning_prepends_not_replaces_context() {
        let tmp = make_git_repo(); // on main
        let p = tmp.path().to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", Some(&p)),
        ]);

        let original = "## Important context\nDo this first.".to_string();
        let result = build_worker_worktree_assertion(&p, original.clone());
        assert!(
            result.contains("## Important context"),
            "original context must be preserved"
        );
        assert!(
            result.starts_with("<worker-worktree-alert"),
            "alert must be prepended"
        );
    }

    /// SessionStart bundle size must stay under 12KB after adding the assertion
    #[test]
    fn worker_session_start_with_assertion_stays_under_12kb() {
        // Simulate the largest plausible warning: both cwd mismatch + wrong branch (non-factory)
        let tmp = make_git_repo();
        let p = tmp.path();
        let wt = "/some/very/long/absolute/path/to/worktrees/worker-name";
        let ps = p.to_string_lossy().to_string();
        let _env = TestEnvGuard::with_optional_vars(&[
            ("CAS_AGENT_ROLE", Some("worker")),
            ("CAS_CLONE_PATH", Some(wt)),
            ("CAS_AGENT_NAME", Some("some-worker")),
        ]);

        // Simulate a near-12KB context (just below 12KB)
        let large_ctx = "x".repeat(11_000);
        let result = build_worker_worktree_assertion(&ps, large_ctx);
        assert!(
            result.len() < 12_288,
            "bundle with assertion must stay under 12KB, got {} bytes",
            result.len()
        );
    }
}
