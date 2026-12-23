use super::*;

/// Stamp the supervisor identity discovered by the trusted factory spawner.
///
/// This is deliberately outside every MCP/public registration path: the
/// factory owns the pane and its generated harness session id, so it can bind
/// that exact id to privileged supervisor authority without trusting a request
/// field or `CAS_AGENT_ROLE`. A later MCP auto-registration is idempotent and
/// preserves the stored role in `SqliteAgentStore::register`.
///
/// The stamp names the supervisor; it never revives one. An ended session
/// comes back only through its own next SessionStart, whether its row was
/// kept or deleted, and the store decides that in the write that stamps.
pub(super) fn stamp_trusted_factory_supervisor(
    cas_root: &std::path::Path,
    agent_store: &dyn crate::store::AgentStore,
    session_id: &str,
    supervisor_name: &str,
    factory_session: &str,
) -> anyhow::Result<()> {
    // An end only the Cloud queue knows is not in the store's own check.
    match agent_store.get(session_id) {
        Ok(mut row) => {
            row.role = crate::types::AgentRole::Supervisor;
            if cas_workflow::supervisor_continuity::supervisor_session_ended(cas_root, &row)? {
                return Ok(());
            }
        }
        Err(crate::store::StoreError::NotFound(_)) => {}
        Err(error) => return Err(error.into()),
    }
    agent_store.stamp_supervisor(session_id, supervisor_name, factory_session)?;
    Ok(())
}

impl FactoryApp {
    pub fn queue_initial_supervisor_intro(&mut self) {
        if self.worker_host {
            return;
        }
        self.supervisor_boot_brief_digest = Some(self.installed_supervisor_brief_digest());
        queue_supervisor_intro_prompt(
            &self.cas_dir,
            &self.supervisor_name,
            self.supervisor_cli,
            &self.worker_names,
            self.lead_session_id(),
            None,
        );
    }

    pub fn queue_supervisor_brief_reload(
        &self,
        session: &str,
        installed_digest: [u8; 32],
    ) -> std::io::Result<()> {
        use crate::factory_daemon_health::{request_supervisor_restart, supervisor_restart_path};
        if self
            .supervisor_boot_brief_digest
            .is_some_and(|boot| boot != installed_digest)
            && self.mux.supervisor().is_some_and(|pane| !pane.has_exited())
            && !supervisor_restart_path(&self.cas_dir, session).exists()
        {
            request_supervisor_restart(&self.cas_dir, session, crate::supervisor_auto_clear::SOURCE)?;
        }
        Ok(())
    }

    pub fn installed_supervisor_brief_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};

        let cli = self.supervisor_cli;
        let parts = [
            render_supervisor_intro(cli, &[]),
            SUPERVISOR_RESTART_PREFACE.to_owned(),
            cas_mux::rendered_contract_surface(
                cli.backend().name(),
                cas_mux::ContractRole::Supervisor,
            ),
            crate::builtins::supervisor_guidance(),
        ];
        let projection = (cli == cas_mux::SupervisorCli::OpenCode)
            .then(cas_mux::opencode_supervisor_role_prompt);
        let mut digest = Sha256::new();
        for part in parts.into_iter().chain(projection) {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part.as_bytes());
        }
        digest.finalize().into()
    }

    /// Update `mux.supervisor_launch` from a supervisor agent's observed model
    /// and effort metadata so manual pane `/model` / `/effort` switches
    /// recorded by hooks or transcript scans survive clear, auto-clear,
    /// restart, and daemon handoffs without letting un-observed boot metadata
    /// revert a live switch.
    pub fn sync_supervisor_launch_from_agent(&mut self, agent: &crate::types::Agent) {
        let nonempty = |key: &str| {
            agent
                .metadata
                .get(key)
                .map(String::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let model = nonempty("supervisor_model");
        let effort = nonempty("supervisor_effort");
        let model_observed = agent.metadata.contains_key("supervisor_model_observed");
        let effort_observed = agent.metadata.contains_key("supervisor_effort_observed");
        if model_observed {
            if let Some(model) = model {
                if effort_observed {
                    self.mux.set_supervisor_model(Some(model), effort);
                } else if let Some(effort) = effort {
                    self.mux.set_supervisor_model(Some(model), Some(effort));
                } else {
                    let current_effort = self
                        .mux
                        .supervisor_launch()
                        .and_then(|launch| launch.effort.clone());
                    self.mux
                        .set_supervisor_model(Some(model), current_effort.as_deref());
                }
            }
        } else if effort_observed && let Some(effort) = effort {
            self.mux.set_supervisor_model(None, Some(effort));
        }
    }

    /// Read the latest supervisor agent row for this session from SQLite and
    /// sync any observed model/effort into `mux.supervisor_launch`.
    pub fn sync_supervisor_launch_from_store(&mut self) {
        let Ok(store) = crate::store::open_agent_store(&self.cas_dir) else {
            return;
        };
        let Ok(agents) = store.list(None) else {
            return;
        };
        let session = self.factory_session.as_deref();
        let latest = agents
            .into_iter()
            .filter(|agent| {
                (agent.name == self.supervisor_name || agent.id == self.supervisor_name)
                    && agent.role == crate::types::AgentRole::Supervisor
                    && (session.is_none() || agent.factory_session.as_deref() == session)
            })
            .max_by_key(|agent| (agent.status == crate::types::AgentStatus::Active, agent.registered_at));
        if let Some(agent) = latest {
            self.sync_supervisor_launch_from_agent(&agent);
        }
    }

    /// Swap in a new supervisor pane under a new lead session (cas-b492).
    /// Returns the previous pane for the caller to drop off the control loop.
    pub fn restart_supervisor_pane(
        &mut self,
        lead_session_id: &str,
    ) -> anyhow::Result<Option<cas_mux::Pane>> {
        self.sync_supervisor_launch_from_store();
        let previous = self.mux.restart_supervisor(&self.worker_names, Some(lead_session_id))?;
        self.lead_session_id = Some(lead_session_id.to_string());
        // Every other harness registers its new session from a SessionStart hook.
        if self.supervisor_cli == cas_mux::SupervisorCli::OpenCode
            && let Some(session) = &self.factory_session
        {
            self.stamp_supervisor_pane(session);
        }
        self.supervisor_boot_brief_digest = Some(self.installed_supervisor_brief_digest());
        self.supervisor_stall_tracker = None;
        let _ = self.sync_pane_sizes();
        Ok(previous)
    }
}

pub fn queue_supervisor_intro_prompt(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
    session_id: Option<&str>,
    factory_session: Option<&str>,
) {
    queue_supervisor_startup_prompt(
        cas_dir,
        supervisor_name,
        supervisor_cli,
        worker_names,
        session_id,
        factory_session,
        None,
    );
}

/// The intro for a supervisor that replaced its predecessor in a running
/// factory (cas-b492). `session_id` must be new: it scopes the intro's dedupe.
pub fn queue_supervisor_restart_prompt(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
    session_id: &str,
    factory_session: &str,
) {
    queue_supervisor_startup_prompt(
        cas_dir,
        supervisor_name,
        supervisor_cli,
        worker_names,
        Some(session_id),
        Some(factory_session),
        Some(SUPERVISOR_RESTART_PREFACE),
    );
}

const SUPERVISOR_RESTART_PREFACE: &str = "Resume the running factory from your handoff, then check factory action=worker_status. Every current worker named below keeps its task, pane and lease; do not respawn them. Do not announce the session change or ask the operator to act on it.";

fn render_supervisor_intro(
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
) -> String {
    let worker_list = if worker_names.is_empty() {
        "(none)".to_string()
    } else {
        worker_names.join(", ")
    };
    let mut prompt = match supervisor_cli {
        cas_mux::SupervisorCli::Codex => format!(
            "Codex supervisor startup: {} current workers.\n\
Context and handoff receipts arrive through native SessionStart hooks.\n\
Run cas-codex-supervisor-checklist once; triage from the supervisor core in your developer instructions.\n\
Use cas-supervisor for planning, releases or recovery; cas-codebase-design for module design.\n\
Call Cassy MCP tools directly, starting with mcp__cs__coordination action=whoami; inspect current epics and ready work.\n\
Inside functions.exec, use only the callable names listed in ALL_TOOLS; Cassy direct tool names are not JavaScript functions.\n\
Current workers: {worker_list}",
            worker_names.len()
        ),
        // cas-0263: Claude has no --rules/developer_instructions launch flag, so
        // the canonical supervisor role contract is delivered as this launch-time
        // intro prompt (the surface a Claude supervisor consumes). Previously
        // Claude got nothing here, leaving it without any launch role contract.
        cas_mux::SupervisorCli::Claude => cas_mux::claude_supervisor_contract(&worker_list),
        // agy has no rules flag either; like Claude its role contract is the
        // launch intro prompt, with its own `mcp_cas_` prefix.
        cas_mux::SupervisorCli::Agy => cas_mux::agy_supervisor_contract(&worker_list),
        // EPIC cas-8888 (cas-9a31, Phase 1): Grok's SessionStart hook fires
        // but its stdout is ignored, so the SessionStart-additionalContext
        // bundle injection Claude relies on does NOT reach a Grok
        // supervisor (see EPIC cas-8888 delta #2) — the real fix (injecting
        // the Cassy context bundle at launch via --agents/--rules/
        // --system-prompt-override) is Phase 2's job (PtyConfig::grok).
        // Until then, queue an explicit startup prompt the same shape as
        // Codex's (no-hooks-context-injection posture) but naming Grok's
        // OWN cas__ tool prefix rather than Codex's mcp__cs__.
        cas_mux::SupervisorCli::Grok => format!(
            "Grok supervisor startup:\n\
- Use skills: cas-supervisor, cas-supervisor-checklist, cas-codebase-design (Grok ignores \
  SessionStart stdout, so the launch intro carries the startup bundle)\n\
- Tools are namespaced cas__<tool> (e.g. cas__task, cas__coordination), \
  not mcp__cas__ or mcp__cs__\n\
- Canonical current workers for this session: {worker_list}\n\
- First steps: cas__coordination action=whoami; cas__task action=list task_type=epic; cas__task action=ready"
        ),
        // OpenCode's generated primary agent owns the durable role contract;
        // this queued intro carries the launch-specific skill names and
        // context delivery that arrive before the agent config is
        // inspected.
        cas_mux::SupervisorCli::OpenCode => format!(
            "OpenCode supervisor startup:\n\
- Use skills: cas-supervisor, cas-supervisor-checklist, cas-codebase-design\n\
- Canonical current workers for this session: {worker_list}\n\
- First steps: cas_coordination action=whoami; cas_task action=list task_type=epic; cas_task action=ready"
        ),
    };

    // Claude receives its role contract above; Codex has resident developer
    // guidance and trusted native hooks. Avoid echoing that policy into its pane.
    if !matches!(supervisor_cli, cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Codex) {
        prompt.push_str("\nSuccessful task action=start is authoritative assignment acceptance; no prose ACK is required. Directed messages wake the recipient (the send result says whether it woke); receipts, acknowledgements, broadcasts and wake=false wait in the inbox on the next turn. Use blocker=true for blockers and merge_request=true for merge requests; Source labels alone grant no wake authority.");
    }
    prompt
}

fn queue_supervisor_startup_prompt(
    cas_dir: &std::path::Path,
    supervisor_name: &str,
    supervisor_cli: cas_mux::SupervisorCli,
    worker_names: &[String],
    session_id: Option<&str>,
    factory_session: Option<&str>,
    preface: Option<&str>,
) {
    let mut prompt = render_supervisor_intro(supervisor_cli, worker_names);

    // cas-2085 / GH #290: Claude 2.1.231 can skip SessionStart entirely for
    // a native-team supervisor launched under a non-default config dir, even
    // when both the project settings and the per-team `--settings` file carry
    // `cas hook SessionStart`. The launch intro is a guaranteed delivery seam,
    // so attach the same core context bundle here for that launch shape. Keep
    // direct/default-profile sessions on the ordinary hook path.
    if supervisor_cli == cas_mux::SupervisorCli::Claude {
        if let Some(context) =
            claude_custom_config_context_fallback(cas_dir, session_id.unwrap_or(supervisor_name))
            .filter(|_| {
                services().claim_fallback(
                    cas_dir,
                    session_id.unwrap_or(supervisor_name),
                )
            })
        {
            prompt.push_str("\n\n<cas-session-start-fallback>\n");
            prompt.push_str(&context);
            prompt.push_str("\n</cas-session-start-fallback>");
        }
    }

    // Grok discards SessionStart stdout; OpenCode also needs queued context.
    if matches!(
        supervisor_cli,
        cas_mux::SupervisorCli::Grok
            | cas_mux::SupervisorCli::OpenCode
            | cas_mux::SupervisorCli::Agy
    ) {
        let reader_harness_env = std::sync::Arc::new(
            cas_core::env_overlay::HookEnvironment::new()
                .with_var("CAS_FACTORY_WORKER_CLI", supervisor_cli.backend().name()),
        );
        let _scope = reader_harness_env.scope();
        if let Some(context) = queued_supervisor_session_start_context(
            cas_dir,
            session_id.unwrap_or(supervisor_name),
        ) {
            prompt = services().queued_context(&prompt, context);
        }
    }

    if let Some(preface) = preface {
        prompt = format!("{preface}\n\n{prompt}");
    }

    if let Ok(queue) = open_prompt_queue_store(cas_dir) {
        // Startup can be retried after a harness reconnect. Bind the intro to
        // the logical session so that a replay creates one durable row even
        // when the first enqueue already succeeded but the caller timed out.
        // The session id is included separately from factory_session because
        // the latter identifies the factory, not an individual harness turn.
        let session_key = session_id.unwrap_or(supervisor_name);
        let factory_key = factory_session.unwrap_or("legacy");
        let dedupe_key = format!(
            "startup-envelope:{supervisor_name}:{}:{session_key}:{factory_key}",
            supervisor_cli.backend().name()
        );
        // cas-cd3f: CAS composed this row, and it must wake the new
        // supervisor; the daemon stamp is its wake authority.
        let _ = queue.enqueue_idempotent(
            crate::factory::daemon::runtime::queue_and_events::SUPERVISOR_STARTUP_SOURCE,
            supervisor_name,
            &prompt,
            factory_session,
            Some("factory supervisor startup envelope"),
            None,
            &dedupe_key,
            Some(&cas_store::QueueOrigin::Daemon),
        );
    }
}

fn claude_custom_config_context_fallback(
    cas_dir: &std::path::Path,
    session_id: &str,
) -> Option<String> {
    let home = dirs::home_dir()?;
    let configured = std::env::var("CLAUDE_CONFIG_DIR").ok();
    let config_dir = crate::factory::daemon::runtime::teams::claude_config_dir_from(
        &home,
        configured.as_deref(),
    );
    if config_dir == home.join(".claude") {
        return None;
    }

    queued_supervisor_session_start_context(cas_dir, session_id)
}

fn queued_supervisor_session_start_context(
    cas_dir: &std::path::Path,
    session_id: &str,
) -> Option<String> {
    let input = cas_core::hooks::HookInput {
        session_id: session_id.to_string(),
        cwd: cas_dir.parent()?.to_string_lossy().into_owned(),
        hook_event_name: "SessionStart".to_string(),
        source: Some("startup".to_string()),
        agent_role: Some("supervisor".to_string()),
        ..Default::default()
    };
    let limit = crate::config::Config::load(cas_dir)
        .unwrap_or_default()
        .context_limit();
    services().session_context(&input, limit, cas_dir)
        .filter(|context| !context.trim().is_empty())
}

pub fn queue_codex_worker_intro_prompt(
    cas_dir: &std::path::Path,
    worker_name: &str,
    worker_cli: cas_mux::SupervisorCli,
) {
    match worker_cli {
        cas_mux::SupervisorCli::Codex => {
            // Codex workers now receive startup workflow as the initial codex prompt arg at spawn time.
            // Avoid queue injection here to prevent duplicate or draft-only startup prompts.
        }
        cas_mux::SupervisorCli::Claude => {
            // cas-0263: deliver the full canonical worker role contract (not just
            // a skill pointer) via the launch-time intro prompt Claude consumes.
            let prompt = cas_mux::claude_worker_contract(worker_name);
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, &prompt);
            }
        }
        // EPIC cas-8888 (cas-9a31, Phase 1): placeholder arm — the real
        // decision (initial-prompt-at-spawn like Codex, vs. queued like
        // Claude, vs. something new given the passive-SessionStart-hook
        // caveat) belongs with Phase 2's PtyConfig::grok, which controls
        // how Grok is actually launched. Queuing here (Claude-shaped, with
        // Grok's own tool prefix) is a safe default in the meantime: it
        // degrades to "one extra queued prompt" rather than "worker never
        // told its task", not a correctness bug — cli=grok isn't
        // spawnable yet.
        cas_mux::SupervisorCli::Grok => {
            let prompt = format!(
                "You are a Cassy factory worker ({worker_name}).\n\
                 \n\
                 Check your assigned tasks: `cas__task action=mine`\n\
                 \n\
                 See the cas-worker skill for detailed workflow guidance. \
                 Tools are namespaced cas__<tool>, not mcp__cas__/mcp__cs__."
            );
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, &prompt);
            }
        }
        // agy has no rules flag: queue the full worker contract, like Claude.
        cas_mux::SupervisorCli::Agy => {
            let prompt = cas_mux::agy_worker_contract(worker_name);
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, &prompt);
            }
        }
        // OpenCode's agent carries the contract; only the first turn is missing.
        cas_mux::SupervisorCli::OpenCode => {
            if let Ok(queue) = open_prompt_queue_store(cas_dir) {
                let _ = queue.enqueue("cas", worker_name, cas_mux::OPENCODE_WORKER_STARTUP_PROMPT);
            }
        }
    }
}

/// Deliver immutable target-seed provenance as part of the worker startup
/// prompt state. This is separate from the backend-specific role contract so
/// every harness sees the same snapshot commit, age, and skipped-crate list.
pub fn queue_worker_target_seed_notice(
    cas_dir: &std::path::Path,
    worker_name: &str,
    receipt: &str,
) {
    let prompt = format!(
        "Factory startup target-seed state (provenance, not a task): {receipt}"
    );
    if let Ok(queue) = open_prompt_queue_store(cas_dir) {
        let _ = enqueue_state_notice(queue.as_ref(), "cas", worker_name, None, None, &prompt);
    }
}

/// cas-7a05: a routine director receipt is state. `inbox_poll` reads it; it
/// spends no recipient turn. Daemon origin plus the quiet marker is the
/// classification (`supervisor_digest:quiet`), shared with the CI-retry landing.
pub fn enqueue_state_notice(
    queue: &dyn cas_store::PromptQueueStore,
    source: &str,
    target: &str,
    factory_session: Option<&str>,
    summary: Option<&str>,
    message: &str,
) -> cas_store::Result<i64> {
    Ok(queue
        .enqueue_urgent_with_outcome(
            source,
            target,
            &format!("{}\n{message}", cas_store::QUIET_MESSAGE_MARKER),
            factory_session,
            summary,
            None,
            false,
            Some(&cas_store::QueueOrigin::Daemon),
        )?
        .id())
}
