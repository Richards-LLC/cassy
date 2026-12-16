//! Worker launch specs recovered from agent metadata, spawn flag parsing and OpenCode effort policy.

use super::*;

/// Heartbeat age at which a worker is escalated to **dead** in the
/// supervisor-facing render: hard `[DEAD]` label + transcript-path
/// surfacing so the supervisor can salvage the last in-flight tool call.
///
/// Two-band model (cas-8240): `WORKER_STALE_SECS` (30s) drives the
/// opportunistic prune and a lighter-weight `[stale]` indicator on any
/// worker that slipped past the prune (e.g. `mark_stale` hit a DB lock).
/// `WORKER_DEAD_SECS` (75s) gates the more expensive `[DEAD]` + transcript
/// emission so tokio scheduler jitter or a missed 30s daemon tick cannot
/// produce false-positive DEAD labels that train supervisors to distrust
/// the signal. Picked at 2.5× the stale threshold: gives the daemon one
/// full heartbeat interval of grace past the prune window before the
/// render escalates, which in practice means a worker has to have
/// missed at least two consecutive heartbeats before we surface it as
/// dead.
pub(crate) const WORKER_DEAD_SECS: i64 = 75;

/// Shared event-store freshness window for the supervisor's worker views.
///
/// `worker_status` and `worker_activity` both answer whether a worker has
/// done anything recently, so they must read the same bounded source rather
/// than diverging on an arbitrary event count or activity class.
pub(super) const WORKER_ACTIVITY_WINDOW_SECS: i64 = 600;
pub(super) const WORKER_FILE_WRITE_SCAN_LIMIT: usize = 2_000;
pub(crate) const SPAWN_BOOT_VERIFICATION_WINDOW_SECS: i64 = 60;
/// cas-ee68: a spawn brief is a short orientation, not a design document.
pub(crate) const SPAWN_BRIEF_MAX_CHARS: usize = 2_000;

/// Mark a just-registered spawn as failed when its harness PID has already
/// disappeared and the daemon missed the pane-exit event. The state-at age
/// keeps this scoped to the post-registration boot window; an old, unrelated
/// registered lifecycle row must not be rewritten because a later generation
/// of the same worker name died.
pub(super) fn mark_recent_registered_spawn_failed(
    cas_root: &std::path::Path,
    factory_session: &str,
    worker_name: &str,
    detail: &str,
) {
    use cas_store::SpawnLifecycleState;

    let Ok(queue) = crate::store::open_spawn_queue_store(cas_root) else {
        return;
    };
    let Ok(rows) = queue.recent_spawn_lifecycle(factory_session, 50) else {
        return;
    };
    let now = chrono::Utc::now();
    let boot_window_secs = SPAWN_BOOT_VERIFICATION_WINDOW_SECS;
    for row in rows {
        if row.worker_name.as_deref() != Some(worker_name)
            || row.state != SpawnLifecycleState::Registered
        {
            continue;
        }
        let Some(state_at) = row.state_at else {
            continue;
        };
        let age_secs = (now - state_at).num_seconds();
        if (0..=boot_window_secs).contains(&age_secs) {
            let _ = queue.record_spawn_state(
                row.id,
                SpawnLifecycleState::Failed,
                Some(worker_name),
                Some(detail),
            );
        }
    }
}

/// Whether an event is evidence of work a worker actually performed.
///
/// Registration and lifecycle bookkeeping share the event store but must not
/// mask a fresher transcript/tool signal. Keep this predicate shared by the
/// activity feed and `worker_status` so their freshness claims agree.
pub(super) fn is_worker_activity_event(event: &cas_types::Event) -> bool {
    use cas_types::EventType;

    matches!(
        event.event_type,
        EventType::WorkerSubagentSpawned
            | EventType::WorkerSubagentCompleted
            | EventType::WorkerFileEdited
            | EventType::WorkerGitCommit
            | EventType::WorkerVerificationBlocked
            | EventType::WorkerPushBlocked
            | EventType::WorkerActivity
            | EventType::VerificationStarted
            | EventType::VerificationAdded
            | EventType::TaskNoteAdded
    )
}

/// The harness (`SupervisorCli`) a worker registered under, read from
/// `Agent.metadata["worker_cli"]` (cas-058f: persisted at registration time
/// from `CAS_FACTORY_WORKER_CLI`, mirroring the existing `worker_effort`
/// pattern — see `apply_factory_worker_metadata` in `mcp/daemon.rs`).
/// Defaults to `Claude` for legacy agents registered before this metadata
/// key existed, or any unparseable value — the same "no signal ⇒ don't
/// guess exotic" default the rest of the harness-detection code already
/// uses (`worker_harness_from_env`).
pub(crate) fn worker_cli_from_agent(agent: &cas_types::Agent) -> cas_mux::SupervisorCli {
    agent
        .metadata
        .get("worker_cli")
        .and_then(|s| s.parse::<cas_mux::SupervisorCli>().ok())
        .unwrap_or(cas_mux::SupervisorCli::Claude)
}

/// The harness a supervisor registered under, read from
/// `Agent.metadata["supervisor_cli"]` (written by `apply_factory_worker_metadata`).
/// A supervisor never carries `worker_cli`, so [`worker_cli_from_agent`] would
/// name Claude for every Codex or Grok supervisor. Defaults to `Claude` when the
/// key is missing or unparseable.
pub(crate) fn supervisor_cli_from_agent(agent: &cas_types::Agent) -> cas_mux::SupervisorCli {
    agent
        .metadata
        .get("supervisor_cli")
        .and_then(|value| value.parse::<cas_mux::SupervisorCli>().ok())
        .unwrap_or(cas_mux::SupervisorCli::Claude)
}

/// How a confirmed context reset was recorded on the worker's row (cas-e9fc).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResetRegistration {
    /// The row names the new session (it may already have been rebound).
    Recorded,
    /// The row exists but the new session id could not be written.
    Unrecorded(String),
    /// The row was gone; Cassy re-registered the worker under its name.
    Restored,
    /// The row was gone and could not be re-registered.
    RestoreFailed(String),
}

/// Record a confirmed context reset on the row as it is now, never from the
/// pre-reset copy: the new conversation's SessionStart may have rebound the
/// row already. The write lands only on the incarnation the reset was
/// requested on, still alive. If the row is gone (the process kept running
/// but its registration did not survive), re-register the worker under the
/// same name so messages and shutdown_workers reach it again (cas-e9fc AC3),
/// unless a SessionStart registered it first or it is an ended supervisor.
pub(crate) fn record_reset_registration(
    store: &dyn crate::store::AgentStore,
    pre_reset: &cas_types::Agent,
    new_session: &str,
) -> ResetRegistration {
    let names_new_session =
        |row: &cas_types::Agent| row.cc_session_id.as_deref() == Some(new_session);
    let rebound = || store.get(&pre_reset.id).is_ok_and(|row| names_new_session(&row));
    match store.get(&pre_reset.id) {
        Ok(read) => {
            if names_new_session(&read) {
                return ResetRegistration::Recorded;
            }
            if !read.is_alive()
                || read.registered_at != pre_reset.registered_at
                || read.factory_session != pre_reset.factory_session
                || read.machine_id != pre_reset.machine_id
            {
                return ResetRegistration::Unrecorded(format!(
                    "Registration changed for {}",
                    read.id
                ));
            }
            let mut next = read.clone();
            next.cc_session_id = Some(new_session.to_string());
            match store.update_if_current(&read, &next) {
                Ok(()) => ResetRegistration::Recorded,
                // The new conversation's SessionStart won the row first.
                Err(_) if rebound() => ResetRegistration::Recorded,
                Err(error) => ResetRegistration::Unrecorded(error.to_string()),
            }
        }
        Err(cas_store::StoreError::NotFound(_)) => {
            let mut restored = pre_reset.clone();
            restored.cc_session_id = Some(new_session.to_string());
            restored.status = cas_types::AgentStatus::Active;
            restored.last_heartbeat = chrono::Utc::now();
            match store.register_absent(&restored) {
                Ok(true) => ResetRegistration::Restored,
                Ok(false) if rebound() => ResetRegistration::Recorded,
                Ok(false) => ResetRegistration::RestoreFailed(format!(
                    "Registration changed for {}",
                    restored.id
                )),
                Err(error) => ResetRegistration::RestoreFailed(error.to_string()),
            }
        }
        Err(error) => ResetRegistration::Unrecorded(error.to_string()),
    }
}

/// First 8 characters of a session UUID — enough to compare two sessions at a
/// glance without wrapping the line (cas-dffe).
pub(super) fn short_session(session_id: &str) -> &str {
    &session_id[..8.min(session_id.len())]
}

pub(super) fn factory_rehome_label(agent: &cas_types::Agent) -> String {
    agent
        .metadata
        .get("factory_session_rehomed_from")
        .map(|prior| {
            format!(
                "\n    registry: re-homed from prior factory session {}",
                prior
            )
        })
        .unwrap_or_default()
}

/// Collapse accidental duplicate registrations for one logical factory
/// identity.
///
/// The registry can contain an old row and a fresh registration for the same
/// worker after a harness restart. `worker_status` is a roster, so its stable
/// identity is the visible role + worker name, not the registration's factory
/// session. Prefer the freshest heartbeat: it is the strongest evidence of
/// which same-name process is currently answering. This keeps a live respawn
/// from being hidden behind its older ghost row.
pub(crate) fn dedupe_authoritative_agents(agents: Vec<cas_types::Agent>) -> (Vec<cas_types::Agent>, usize) {
    let original_len = agents.len();
    let mut by_identity = std::collections::BTreeMap::<(String, String), cas_types::Agent>::new();

    for candidate in agents {
        let key = (candidate.role.to_string(), candidate.name.clone());
        match by_identity.get_mut(&key) {
            None => {
                by_identity.insert(key, candidate);
            }
            Some(current) => {
                let candidate_wins = candidate.last_heartbeat > current.last_heartbeat
                    || (candidate.last_heartbeat == current.last_heartbeat
                        && candidate.registered_at > current.registered_at);
                if candidate_wins {
                    *current = candidate;
                }
            }
        }
    }

    let mut deduped: Vec<_> = by_identity.into_values().collect();
    deduped.sort_by_key(|agent| agent.registered_at);
    let removed = original_len.saturating_sub(deduped.len());
    (deduped, removed)
}

pub(super) fn worker_effort_from_agent(agent: &cas_types::Agent) -> Option<cas_mux::Effort> {
    agent
        .metadata
        .get("worker_effort")
        .and_then(|effort| effort.parse::<cas_mux::Effort>().ok())
}

/// Reconstruct the launch recipe persisted on a registered factory worker.
/// Recycling must not silently switch a Codex worker to the supervisor's
/// default harness or account, so every provider selector is copied from the
/// agent row rather than re-resolved from current process environment.
/// cas-033a: the harness a recycle relaunches `agent` on. A Claude worker
/// spawned before it tagged its own harness recorded the supervisor's
/// inherited default worker CLI (codex in a mixed fleet) next to its Claude
/// model. A Claude model runs only on Claude, so that record cannot be right.
pub(super) fn recycle_worker_cli(agent: &cas_types::Agent) -> cas_mux::SupervisorCli {
    let recorded = worker_cli_from_agent(agent);
    let model_cli = agent
        .metadata
        .get("worker_model")
        .and_then(|model| cas_factory::model_harness(model));
    // cas-9153: and a row that lost `worker_cli` reads as Claude, the
    // fallback, so a model only another harness runs (a Codex worker's
    // gpt-6.1-sol) names the harness it was spawned on.
    match model_cli {
        Some(model_cli)
            if model_cli != recorded
                && (model_cli == cas_mux::SupervisorCli::Claude
                    || recorded == cas_mux::SupervisorCli::Claude) =>
        {
            model_cli
        }
        _ => recorded,
    }
}

pub(super) fn context_reset_cli(agent: &cas_types::Agent) -> cas_mux::SupervisorCli {
    if agent.role == cas_types::AgentRole::Supervisor {
        supervisor_cli_from_agent(agent)
    } else {
        recycle_worker_cli(agent)
    }
}

/// The harness an account folder belongs to, by its `~/.claude[-*]` or
/// `~/.codex[-*]` name; `None` for any other folder.
pub(super) fn account_dir_harness(dir: &str) -> Option<cas_mux::SupervisorCli> {
    let name = std::path::Path::new(dir.trim().trim_end_matches('/')).file_name()?.to_str()?;
    [
        (crate::accounts::Provider::Claude, cas_mux::SupervisorCli::Claude),
        (crate::accounts::Provider::Codex, cas_mux::SupervisorCli::Codex),
    ]
    .into_iter()
    .find(|(provider, _)| name == format!(".{}", provider.name()) || name.starts_with(provider.prefix()))
    .map(|(_, cli)| cli)
}

pub(super) fn worker_spec_from_agent(agent: &cas_types::Agent) -> cas_mux::WorkerSpec {
    if let Some(mut spec) = agent
        .metadata
        .get(crate::mcp::daemon::WORKER_LAUNCH_SPEC)
        .and_then(|recipe| serde_json::from_str::<cas_mux::WorkerSpec>(recipe).ok())
    {
        spec.name = Some(agent.name.clone());
        return spec;
    }
    let cli = recycle_worker_cli(agent);
    cas_mux::WorkerSpec {
        name: Some(agent.name.clone()),
        cli,
        model: agent.metadata.get("worker_model").cloned(),
        effort: worker_effort_from_agent(agent),
        // cas-24f3: a row that recorded another harness's account (written by
        // the same foreign registration that misrecorded its cli) cannot
        // launch this harness; inherit the default account instead.
        config_dir: agent
            .metadata
            .get("worker_account_dir")
            .filter(|dir| account_dir_harness(dir).is_none_or(|owner| owner == cli))
            .cloned(),
        requester_config_dir: None,
        requester_secure_storage_dir: None,
        lane: agent.metadata.get("worker_lane").cloned(),
    }
}

pub(crate) fn resolve_worker_relaunch_spec(
    agent: &cas_types::Agent,
) -> Result<cas_mux::WorkerSpec, cas_factory::RoutingError> {
    let mut spec = worker_spec_from_agent(agent);
    resolve_worker_recipe(&mut spec, false)?;
    Ok(spec)
}

pub(super) fn resolve_worker_recipe(
    spec: &mut cas_mux::WorkerSpec,
    effort_omitted: bool,
) -> Result<(), cas_factory::RoutingError> {
    if effort_omitted {
        spec.effort = (spec.cli != cas_mux::SupervisorCli::OpenCode).then(|| {
            spec.model
                .as_deref()
                .and_then(|model| cas_factory::default_effort_for_model(spec.cli, model))
                .unwrap_or_else(|| default_worker_effort_for_cli(spec.cli))
        });
    }
    cas_factory::validate_explicit(spec, &cas_factory::CapabilitySnapshot::default())
}

pub(super) fn parse_spawn_cli(cli: Option<&str>) -> Result<Option<cas_mux::SupervisorCli>, String> {
    cli.map(|s| {
        s.parse::<cas_mux::SupervisorCli>().map_err(|_| {
            format!("invalid cli value {s:?}: expected 'claude', 'codex', 'grok', or 'opencode'")
        })
    })
    .transpose()
}

pub(super) fn parse_spawn_effort(effort: Option<&str>) -> Result<Option<cas_mux::Effort>, String> {
    match effort {
        Some(s) => Ok(Some(
            s.parse::<cas_mux::Effort>()
                .map_err(|e| format!("invalid effort value {s:?}: {e}"))?,
        )),
        None => Ok(None),
    }
}

pub(super) const OPENCODE_ACCEPTED_EFFORTS_ENV: &str = "CAS_OPENCODE_ACCEPTED_EFFORTS";

#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct OpenCodeFactoryDefaultsToml {
    /// Preferred spelling for the endpoint's accepted shared effort values.
    pub(super) opencode_accepted_efforts: Option<Vec<String>>,
    /// Short alias retained for ergonomic project-local configuration.
    pub(super) opencode_efforts: Option<Vec<String>>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct OpenCodeFactoryToml {
    pub(super) defaults: Option<OpenCodeFactoryDefaultsToml>,
    pub(super) opencode: Option<OpenCodeEndpointToml>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct OpenCodeEndpointToml {
    pub(super) accepted_efforts: Option<Vec<String>>,
}

#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct OpenCodeConfigToml {
    pub(super) factory: Option<OpenCodeFactoryToml>,
}

pub(super) fn parse_opencode_effort_set(raw: &str, source: &str) -> Result<Vec<cas_mux::Effort>, String> {
    let mut efforts = Vec::new();
    for value in raw
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let effort = value.parse::<cas_mux::Effort>().map_err(|error| {
            format!(
                "invalid OpenCode accepted effort {value:?} from {source}: {error}; use Cassy's effort values"
            )
        })?;
        if !efforts.contains(&effort) {
            efforts.push(effort);
        }
    }
    if efforts.is_empty() {
        return Err(format!(
            "OpenCode accepted effort set from {source} is empty; configure/probe at least one endpoint value"
        ));
    }
    Ok(efforts)
}

/// Read the endpoint's model-aware effort contract without inventing a
/// DashScope/Qwen default. A local serving stack may support any subset of
/// Cassy's shared effort vocabulary; preflight or operator configuration
/// supplies the exact set. The environment override is useful for a live
/// probe, while project/user TOML keeps the result durable for later spawns.
pub(super) fn configured_opencode_efforts(
    project_config: Option<&std::path::Path>,
) -> Result<Option<Vec<cas_mux::Effort>>, String> {
    if let Ok(raw) = std::env::var(OPENCODE_ACCEPTED_EFFORTS_ENV) {
        return parse_opencode_effort_set(&raw, OPENCODE_ACCEPTED_EFFORTS_ENV).map(Some);
    }

    let user_config = dirs::home_dir().map(|home| home.join(".cas").join("config.toml"));
    let mut configured = None;
    for (source, path) in [
        ("user OpenCode config", user_config.as_deref()),
        ("project OpenCode config", project_config),
    ] {
        let Some(path) = path else {
            continue;
        };
        if !path.exists() {
            continue;
        }
        let raw = std::fs::read_to_string(path)
            .map_err(|error| format!("could not read {source} {}: {error}", path.display()))?;
        let config = toml::from_str::<OpenCodeConfigToml>(&raw)
            .map_err(|error| format!("could not parse {source} {}: {error}", path.display()))?;
        let values = config.factory.and_then(|factory| {
            factory
                .opencode
                .and_then(|endpoint| endpoint.accepted_efforts)
                .or_else(|| {
                    factory.defaults.and_then(|defaults| {
                        defaults
                            .opencode_accepted_efforts
                            .or(defaults.opencode_efforts)
                    })
                })
        });
        if let Some(values) = values {
            let raw_values = values.join(",");
            configured = Some(parse_opencode_effort_set(
                &raw_values,
                &format!("{source} {}", path.display()),
            )?);
        }
    }
    Ok(configured)
}

pub(super) fn format_opencode_efforts(efforts: &[cas_mux::Effort]) -> String {
    efforts
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn validate_opencode_effort(
    model: &str,
    effort: Option<cas_mux::Effort>,
    accepted_efforts: Option<&[cas_mux::Effort]>,
) -> Result<(), String> {
    let Some(effort) = effort else {
        return Ok(());
    };
    let Some(accepted_efforts) = accepted_efforts else {
        return Err(format!(
            "OpenCode model {model:?} requested effort {effort}, but the endpoint accepted-effort set is unavailable; configure/probe {OPENCODE_ACCEPTED_EFFORTS_ENV}=<comma-separated values> or [factory.defaults].opencode_accepted_efforts. No effort remapping is performed."
        ));
    };
    if accepted_efforts.contains(&effort) {
        return Ok(());
    }
    Err(format!(
        "OpenCode model {model:?} rejects effort {effort}; endpoint accepted efforts: [{}]. No effort remapping is performed.",
        format_opencode_efforts(accepted_efforts)
    ))
}
