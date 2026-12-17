//! Durable agent registration, role reconciliation and factory process ownership.

use chrono::Utc;

use super::{
    LivenessOutcome, PPID_STARTTIME_KEY, evaluate_liveness, pid_alive, pid_matches_fingerprint,
    stamp_pid_fingerprint,
};
use crate::orchestration::names as friendly_names;
use crate::types::{Agent, AgentRole, AgentStatus, AgentType};

pub fn stamp_harness_parent_fingerprint(agent: &mut Agent, ppid: u32) {
    cas_runtime::process_liveness::stamp_harness_parent_fingerprint(
        agent,
        ppid,
        crate::agent_id::is_harness_process,
    );
}

pub(crate) const WORKER_LAUNCH_SPEC: &str = "worker_launch_spec";

pub fn apply_factory_worker_metadata(agent: &mut Agent, clone_path: Option<&str>) {
    if let Some(path) = clone_path {
        agent
            .metadata
            .insert("clone_path".to_string(), path.to_string());
    } else if let Ok(path) = std::env::var("CAS_CLONE_PATH") {
        agent.metadata.insert("clone_path".to_string(), path);
    }

    // Persist the supervisor's own CLI, never its default worker harness.
    // This is additive evidence for cross-process recipient rendering.
    if agent.role == AgentRole::Supervisor {
        if let Ok(cli) = std::env::var("CAS_FACTORY_SUPERVISOR_CLI") {
            agent
                .metadata
                .insert("supervisor_cli".to_string(), cli.clone());
            // Capture this process's selector while registering. A hub serves
            // several accounts and must never substitute its own environment.
            // Remove old provider evidence if a registered role changes CLI.
            agent.metadata.remove("supervisor_account_dir");
            agent.metadata.remove("supervisor_account_harness");
            let selector = match crate::harness_policy::parse_harness(&cli) {
                Some(cas_mux::SupervisorCli::Claude) => Some(("CLAUDE_CONFIG_DIR", ".claude")),
                Some(cas_mux::SupervisorCli::Codex) => Some(("CODEX_HOME", ".codex")),
                _ => None,
            };
            if let Some((variable, default)) = selector {
                let home = dirs::home_dir();
                let account_dir = std::env::var_os(variable)
                    .filter(|value| !value.is_empty())
                    .map(std::path::PathBuf::from)
                    .or_else(|| home.as_ref().map(|home| home.join(default)));
                let account_dir = account_dir.and_then(|path| {
                    if let Some(tail) = path.to_str().and_then(|path| path.strip_prefix("~/")) {
                        home.as_ref().map(|home| home.join(tail))
                    } else if path.is_absolute() {
                        Some(path)
                    } else {
                        std::env::current_dir().ok().map(|cwd| cwd.join(path))
                    }
                });
                if let Some(account_dir) = account_dir {
                    agent.metadata.insert(
                        "supervisor_account_dir".to_string(),
                        account_dir.to_string_lossy().into_owned(),
                    );
                    agent.metadata.insert("supervisor_account_harness".into(), cli);
                }
            }
        }
        // cas-8604: New session's home gateway carries this supervisor; the catalog shows it.
        if std::env::var(cas_mux::gateway::TRANSPORT_ENV).is_ok_and(|route| route == "gateway") {
            agent.metadata.insert("supervisor_transport".into(), "gateway".into());
        }
    }

    // Never reset a native /model observation to the original launch recipe
    // during repeated MCP registration, SessionStart or compaction.
    if let Some(prefix) = crate::agent_model::metadata_prefix(agent.role) {
        for suffix in ["model", "effort"] {
            if !agent.metadata.contains_key(&format!("{prefix}_{suffix}_observed"))
                && let Ok(value) = std::env::var(format!("CAS_FACTORY_{}_{}", prefix.to_uppercase(), suffix.to_uppercase()))
                && !value.trim().is_empty()
            {
                agent.metadata.insert(format!("{prefix}_{suffix}"), value);
            }
        }
    }

    let is_worker = agent.role == AgentRole::Worker
        || (agent.role == AgentRole::Standard
            && std::env::var("CAS_AGENT_ROLE").is_ok_and(|role| role.eq_ignore_ascii_case("worker")));
    if is_worker && agent.role == AgentRole::Standard {
        for suffix in ["MODEL", "EFFORT"] {
            if let Ok(value) = std::env::var(format!("CAS_FACTORY_WORKER_{suffix}"))
                && !value.trim().is_empty()
            {
                agent.metadata.insert(format!("worker_{}", suffix.to_lowercase()), value);
            }
        }
    }
    if !is_worker {
        return;
    }

    // cas-058f (EPIC cas-8888 Phase 4): persist which harness this worker
    // runs so a separate process (`cas factory is-wedged`/`kill`, which only
    // has the agent-store row to go on) can pick the right transcript
    // resolver. Same env var `worker_harness_from_env` (harness_policy.rs)
    // reads in-process for tool-prefix selection — this just also writes it
    // to the durable agent record, mirroring the worker_model/worker_effort
    // pattern above.
    if let Ok(cli) = std::env::var("CAS_FACTORY_WORKER_CLI") {
        agent.metadata.insert("worker_cli".to_string(), cli);
    }
    if let Ok(account_dir) = std::env::var("CAS_FACTORY_WORKER_ACCOUNT_DIR") {
        agent
            .metadata
            .insert("worker_account_dir".to_string(), account_dir);
    }
    let launch_value = |key| std::env::var(key).ok().filter(|value| !value.trim().is_empty());
    // cas-d3d9: the lane this spawn resolved from, for turn spend to carry.
    let lane = launch_value("CAS_FACTORY_WORKER_LANE");
    if let Some(lane) = &lane {
        agent.metadata.insert("worker_lane".to_string(), lane.clone());
    }
    let model = launch_value("CAS_FACTORY_WORKER_MODEL");
    let effort = launch_value("CAS_FACTORY_WORKER_EFFORT").and_then(|value| value.parse().ok());
    if let Some(cli) = launch_value("CAS_FACTORY_WORKER_CLI").and_then(|value| value.parse().ok())
        && (model.is_some() || effort.is_some())
        && let Ok(recipe) = serde_json::to_string(&cas_mux::WorkerSpec {
            name: Some(agent.name.clone()),
            cli,
            model,
            effort,
            config_dir: launch_value("CAS_FACTORY_WORKER_ACCOUNT_DIR"),
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            lane,
        })
    {
        agent.metadata.insert(WORKER_LAUNCH_SPEC.into(), recipe);
    }
    if let Ok(transport) = std::env::var(cas_mux::gateway::TRANSPORT_ENV) {
        agent.metadata.insert("worker_transport".to_string(), transport);
    }
    // cas-f157: which tasks this launch's sandbox profile grants.
    crate::worker_sandbox_profile::record_launched_tasks(agent);
}

/// Parse the harness-provided durable role hint used by every registration
/// entrypoint. Verification authority is still bound independently to the
/// in-process [`AgentIdentitySource`](crate::server::AgentIdentitySource);
/// this helper only keeps the registered row aligned with the factory launch
/// contract so routing and session ownership can resolve it.
pub fn parse_agent_role_hint(role: Option<&str>) -> Option<AgentRole> {
    role.and_then(|value| value.trim().parse().ok())
}

fn apply_agent_role(agent: &mut Agent, role: AgentRole) {
    agent.role = role;
    match role {
        AgentRole::Worker => agent.agent_type = AgentType::Worker,
        AgentRole::Supervisor | AgentRole::Director => agent.agent_type = AgentType::Primary,
        AgentRole::Standard => {}
    }
}

pub use crate::supervisor_continuity::supervisor_session_ended;

pub(crate) fn same_factory_session(factory: Option<&str>) -> bool {
    factory == std::env::var("CAS_FACTORY_SESSION").ok().as_deref()
}

/// An eager MCP registration may name the front or backend before a
/// harness fingerprint exists. Trace the registered process *up* to agy,
/// never the incoming hook up to a potentially shared ancestor.
#[cfg(unix)]
fn agy_owns_mcp(registered: u32, recorded_parent: Option<u32>, harness: u32) -> bool {
    use crate::agent_id::{get_parent_of_pid, agy_harness_above_wrappers, is_cas_serve, process_commandline};
    let is_mcp = |pid| process_commandline(pid).is_some_and(|raw| is_cas_serve(&raw));
    let Some(parent) = get_parent_of_pid(registered) else { return false };
    if !is_mcp(registered) {
        return false;
    }
    let launcher = if is_mcp(parent) {
        let Some(launcher) = get_parent_of_pid(parent) else { return false };
        launcher
    } else {
        parent
    };
    // The backend's control socket records the front's launcher, which
    // may itself be a shell between agy and the front.
    recorded_parent.is_none_or(|pid| pid == harness || pid == parent || pid == launcher)
        && agy_harness_above_wrappers(launcher) == Some(harness)
}

/// Inherited factory environment identifies a pane, not a nested harness.
/// Only that pane's registered process or its MCP child may refresh a live
/// identity. A replacement MCP under the same fingerprinted harness is valid;
/// a disposable `codex exec` review under a different parent is not.
pub fn ensure_factory_process_owner(
    store: &dyn crate::store::AgentStore,
    id: &str,
    incoming_pid: Option<u32>,
    incoming_ppid: Option<u32>,
) -> crate::store::Result<()> {
    let prior = match store.get(id) {
        Ok(prior) => prior,
        Err(crate::store::StoreError::NotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    // SessionStart supplies the harness itself and no incoming parent.
    let reconnect = prior.role == AgentRole::Supervisor && incoming_ppid.is_some();
    if reconnect && (!prior.is_alive() || !same_factory_session(prior.factory_session.as_deref()))
    {
        return Err(crate::store::StoreError::Other(format!(
            "Factory identity {id} requires a live supervisor in this factory session"
        )));
    }
    if prior.role == AgentRole::Standard || prior.status == AgentStatus::Shutdown {
        return Ok(());
    }
    let liveness = evaluate_liveness(&prior, pid_alive, pid_matches_fingerprint);
    let verified = matches!(&liveness, LivenessOutcome::Alive { fingerprint_checked: true, .. });
    let process_alive = verified || (!reconnect && matches!(&liveness, LivenessOutcome::Alive { .. }));
    let parent = prior.ppid.filter(|&pid| pid > 1).filter(|&pid| {
        prior
            .metadata
            .get(PPID_STARTTIME_KEY)
            .and_then(|value| value.parse().ok())
            .is_some_and(|starttime| pid_matches_fingerprint(pid, starttime))
            // Legacy/unknown harness names (including OpenCode) may have no
            // parent stamp. The live fingerprinted MCP child can still prove
            // its exact current parent, without trusting a bare/recycled PPID.
            || (!prior.metadata.contains_key(PPID_STARTTIME_KEY)
                && verified
                && prior.pid.and_then(crate::agent_id::get_parent_of_pid) == Some(pid))
    });
    let owner_pid = prior.pid.filter(|_| process_alive);
    if !reconnect && owner_pid.is_none() && parent.is_none() {
        return Ok(());
    }
    if owner_pid.is_some_and(|pid| incoming_pid == Some(pid) || incoming_ppid == Some(pid))
        || parent.is_some_and(|pid| incoming_ppid == Some(pid) || (!reconnect && incoming_pid == Some(pid)))
    {
        return Ok(());
    }
    // A matching process above owns this identity even after a hostname
    // change. Only a non-matching caller can be refused as another machine.
    if prior
        .machine_id
        .as_deref()
        .is_some_and(|machine| machine != Agent::get_or_generate_machine_id())
    {
        return Err(crate::store::StoreError::Other(format!(
            "Factory identity {id} belongs to another machine"
        )));
    }
    #[cfg(unix)]
    if prior.role == AgentRole::Supervisor
        && prior.is_alive()
        && verified
        && !prior.metadata.contains_key(PPID_STARTTIME_KEY)
        && prior.factory_session.as_deref().is_some_and(|s| !s.is_empty())
        && same_factory_session(prior.factory_session.as_deref())
        && (!reconnect || (prior.machine_id.is_some()
            && incoming_pid == Some(std::process::id())
            && std::env::var("CAS_SESSION_ID").is_ok_and(|session| session == id)
            && incoming_ppid == Some(crate::agent_id::get_cc_pid_for_mcp())))
        && let (Some(registered), Some(harness)) = (owner_pid, incoming_ppid.or(incoming_pid))
        && agy_owns_mcp(registered, prior.ppid, harness)
    {
        return Ok(());
    }
    // A provisioned row with no process yet can bind its first MCP. Once it
    // had an owner, losing the backend never establishes a new owner's rights.
    if reconnect && prior.pid.is_none() && prior.ppid.is_none() && prior.machine_id.is_none() {
        return Ok(());
    }
    #[cfg(unix)]
    if reconnect
        && prior.machine_id.is_some()
        && !prior.metadata.contains_key(PPID_STARTTIME_KEY)
        && let LivenessOutcome::Alive {
            cc_pid,
            fingerprint_checked: true,
        } = liveness
        && incoming_pid == Some(std::process::id())
        && std::env::var("CAS_SESSION_ID").is_ok_and(|session| session == id)
        && prior.factory_session.as_deref().is_some_and(|s| !s.is_empty())
        && let Some(harness) = prior.ppid.filter(|&pid| pid > 1)
        && incoming_ppid == Some(harness)
        && crate::agent_id::get_cc_pid_for_mcp() == harness
    {
        let front = std::os::unix::process::parent_id();
        if front > 1
            && crate::agent_id::get_parent_of_pid(cc_pid) == Some(front)
            && crate::agent_id::get_parent_of_pid(front).map(crate::agent_id::mcp_front_harness) == Some(harness)
        {
            return Ok(());
        }
    }
    Err(crate::store::StoreError::Other(format!(
        "Factory identity {id} belongs to another live harness; nested harnesses must use their own session identity"
    )))
}

pub(crate) fn prepare_registration(
    store: &dyn crate::store::AgentStore,
    agent: &Agent,
) -> crate::store::Result<Agent> {
    ensure_factory_process_owner(store, &agent.id, agent.pid, agent.ppid)?;
    let mut agent = agent.clone();
    if let Ok(prior) = store.get(&agent.id)
        && prior.role == agent.role
        && let Some(prefix) = crate::agent_model::metadata_prefix(agent.role)
    {
        // cas-9153: a re-registration from a process that lacks the launch
        // recipe (a hook or `cas` command in the pane) keeps the original
        // spawn's harness, model, effort and account instead of erasing them.
        if agent.role == AgentRole::Worker {
            for key in [
                "worker_cli",
                "worker_model",
                "worker_effort",
                "worker_account_dir",
                "worker_lane",
                "worker_transport",
                WORKER_LAUNCH_SPEC,
            ] {
                if !agent.metadata.contains_key(key)
                    && let Some(value) = prior.metadata.get(key)
                {
                    agent.metadata.insert(key.to_string(), value.clone());
                }
            }
        }
        for suffix in ["model", "effort"] {
            let observed = format!("{prefix}_{suffix}_observed");
            if prior.metadata.contains_key(&observed) {
                agent.metadata.insert(observed, "true".into());
                let key = format!("{prefix}_{suffix}");
                agent.metadata.remove(&key);
                if let Some(value) = prior.metadata.get(&key) {
                    agent.metadata.insert(key, value.clone());
                }
            }
        }
    }
    Ok(agent)
}

/// Register while preserving the store's general anti-forgery contract, then
/// explicitly reconcile a role that came from the harness environment or a
/// typed server-internal caller. `AgentStore::register` deliberately preserves
/// role on conflict, so this narrow second step is required to repair rows
/// created as `standard` by an earlier registration path.
pub fn register_with_role_reconciliation(
    store: &dyn crate::store::AgentStore,
    agent: &Agent,
    configured_role: Option<AgentRole>,
) -> crate::store::Result<Agent> {
    let agent = prepare_registration(store, agent)?;
    store.register(&agent)?;
    let mut persisted = store.get(&agent.id)?;
    if let Some(role) = configured_role
        && (persisted.role != role
            || (role == AgentRole::Worker && persisted.agent_type != AgentType::Worker)
            || (matches!(role, AgentRole::Supervisor | AgentRole::Director)
                && persisted.agent_type != AgentType::Primary))
    {
        let read = persisted.clone();
        apply_agent_role(&mut persisted, role);
        store.update_if_current(&read, &persisted)?;
    }
    Ok(persisted)
}

/// Queue the factory daemon's proven teardown for a worker maintenance just declared dead.
pub(crate) fn queue_stale_factory_worker_shutdown(
    cas_root: &std::path::Path,
    agent: &Agent,
) -> Result<Option<i64>, String> {
    if agent.role != AgentRole::Worker {
        return Ok(None);
    }
    let Some(factory_session) = agent.factory_session.as_deref() else {
        return Ok(None);
    };
    let queue = crate::store::open_spawn_queue_store(cas_root)
        .map_err(|error| format!("open shutdown queue: {error}"))?;
    let already_queued = queue
        .peek(512)
        .map_err(|error| format!("inspect shutdown queue: {error}"))?
        .iter()
        .any(|request| {
            request.action == cas_store::SpawnAction::Shutdown
                && request.factory_session.as_deref() == Some(factory_session)
                && request.worker_names.iter().any(|name| name == &agent.name)
        });
    if already_queued {
        return Ok(None);
    }
    queue
        .enqueue_shutdown(
            None,
            std::slice::from_ref(&agent.name),
            true,
            Some(factory_session),
        )
        .map(Some)
        .map_err(|error| format!("queue factory shutdown: {error}"))
}

/// Register the durable identity announced by a SessionStart hook.
///
/// Factory workers can receive a second SessionStart while the Claude Code
/// process itself is still running (notably around an urgent interrupt). The
/// eager MCP bootstrap may already have registered that same process under
/// `ppid`, while an earlier socket registration records it under `pid`.
/// Treating the newly supplied session id as authoritative in either case
/// mints a ghost agent row. Reuse only a same-name Worker attached to the
/// same live Claude Code PID; ordinary sessions and a genuinely new process
/// retain their supplied session id.
///
/// The returned boolean is true when an existing durable worker identity was
/// refreshed instead of creating a row for the incoming session id.
pub fn register_session_start_agent(
    cas_root: &std::path::Path,
    store: &dyn crate::store::AgentStore,
    session_id: &str,
    agent_name: Option<&str>,
    agent_role: Option<&str>,
    cc_pid: u32,
    clone_path: Option<&str>,
) -> crate::store::Result<(Agent, bool)> {
    register_session_start_identity(
        cas_root, store, session_id, agent_name, agent_role, cc_pid, clone_path, true, false,
    )
}

/// `caller_env` is false when this process is not the registering harness:
/// the daemon that owns `.cas/daemon.sock` receives every agent's SessionStart,
/// and its environment is its own pane's launch recipe. Stamping that recipe on
/// another agent's row turned a Codex worker into `cli=claude` on a Claude
/// account (cas-24f3). The hook already registered with its own environment.
///
/// `notified` is true for that socket message. The hook commits the start
/// before it sends one, so the message can be handled after the session it
/// announced has ended: it is never a second start of a supervisor.
#[allow(clippy::too_many_arguments)]
pub(super) fn register_session_start_identity(
    cas_root: &std::path::Path,
    store: &dyn crate::store::AgentStore,
    session_id: &str,
    agent_name: Option<&str>,
    agent_role: Option<&str>,
    cc_pid: u32,
    clone_path: Option<&str>,
    caller_env: bool,
    notified: bool,
) -> crate::store::Result<(Agent, bool)> {
    let configured_role = parse_agent_role_hint(agent_role);
    let requested_worker = configured_role == Some(AgentRole::Worker);
    // cas-ec5f (GH #1215): a supervisor's `/clear` keeps its row (see
    // `cleanup_agent_leases_for_end`), so its post-clear SessionStart must
    // rebind that row by live PID and name rather than mint a second identity.
    let rebind_role = match configured_role {
        Some(role @ (AgentRole::Worker | AgentRole::Supervisor)) => Some(role),
        _ => None,
    };
    let reusable = if let Some(rebind_role) = rebind_role {
        // clear_context records the post-reset transcript id on the existing
        // worker row before Claude emits SessionEnd for the old session.  This
        // exact correlation is stronger than a name/PID hint and also works
        // when the new hook does not provide a name.
        store
            .get_by_cc_session_id(session_id)
            .ok()
            .flatten()
            .filter(|existing| requested_worker && existing.role == AgentRole::Worker)
            .or_else(|| {
                agent_name.and_then(|name| {
                    [
                        store.get_by_pid(cc_pid).ok().flatten(),
                        store.get_by_cc_pid(cc_pid).ok().flatten(),
                    ]
                    .into_iter()
                    .flatten()
                    .find(|existing| {
                        if existing.id == session_id
                            || existing.name != name
                            || existing.role != rebind_role
                        {
                            return false;
                        }
                        // A supervisor row whose session end was recorded is a
                        // retired predecessor awaiting cleanup: its successor
                        // takes a new identity and the handoff (cas-9735).
                        if supervisor_session_ended(cas_root, existing).unwrap_or(true) {
                            return false;
                        }

                        // Socket registration records the Claude Code PID directly.
                        // Eager MCP registration records the MCP process and the
                        // Claude Code PID as its parent. Both describe the same
                        // durable worker identity, but the direct form can use its
                        // stronger start-time fingerprint check.
                        existing.pid == Some(cc_pid)
                            && matches!(
                                evaluate_liveness(existing, pid_alive, pid_matches_fingerprint),
                                LivenessOutcome::Alive { .. }
                            )
                            || existing.ppid == Some(cc_pid) && pid_alive(cc_pid)
                    })
                })
            })
    } else {
        None
    };

    let reused = reusable.is_some();
    // The hook commits its own registration before it notifies the socket.
    // The daemon reads a supervisor's committed row and never writes it: a
    // write after that session's terminal end would begin an epoch no harness
    // started. It also reads another harness's row of any role, because its
    // environment would replace the factory and launch metadata.
    if notified {
        let id = reusable.as_ref().map_or(session_id, |existing| existing.id.as_str());
        let committed = match store.get(id) {
            Ok(row) => Some(row),
            Err(crate::store::StoreError::NotFound(_)) => None,
            Err(error) => return Err(error),
        };
        // A stamped supervisor's start carries no role, and its end deletes
        // the row: the end receipt is then the only record of what it was.
        let supervisor = configured_role == Some(AgentRole::Supervisor)
            || match &committed {
                Some(row) => row.role == AgentRole::Supervisor,
                None => cas_store::SqliteAgentStore::open(cas_root)?
                    .last_supervisor_end(id)?
                    .is_some(),
            };
        if supervisor || !caller_env {
            if let Some(row) = committed
                && row.is_alive()
                && row.pid == Some(cc_pid)
                && row.cc_session_id.as_deref() == Some(session_id)
                // The recorded PID may have exited or been recycled, and a
                // failed cleanup can leave an ended row active.
                && (!supervisor
                    || (matches!(
                        evaluate_liveness(&row, pid_alive, pid_matches_fingerprint),
                        LivenessOutcome::Alive { fingerprint_checked: true, .. }
                    ) && !supervisor_session_ended(cas_root, &row)?))
            {
                return Ok((row, reused));
            }
            if supervisor {
                return Err(crate::store::StoreError::Other(format!(
                    "Supervisor {id} has no live registration committed by its own harness"
                )));
            }
        }
    }
    let name = reusable
        .as_ref()
        .map(|existing| existing.name.clone())
        .or_else(|| agent_name.map(str::to_owned))
        .unwrap_or_else(friendly_names::generate);
    let mut agent = reusable.unwrap_or_else(|| Agent::new(session_id.to_string(), name.clone()));
    // A matched row owns the durable worker name.  In particular, do not let
    // a missing/generic post-reset hook hint rename the row that still owns
    // the worker's task leases.
    if !reused {
        agent.name = name;
    }
    // An explicit start ends the epoch a transport recovery carried over,
    // so a SessionEnd still in flight for that epoch cannot retire this one.
    let recovered = agent.metadata.remove("recovered_session_end").is_some();
    if agent.status == AgentStatus::Shutdown || recovered {
        agent.registered_at = Utc::now();
    }
    agent.status = AgentStatus::Active;
    agent.pid = Some(cc_pid);
    agent.ppid = None;
    agent.metadata.remove(PPID_STARTTIME_KEY);
    agent.cc_session_id = Some(session_id.to_string());
    stamp_pid_fingerprint(&mut agent, cc_pid);
    agent.machine_id = Some(Agent::get_or_generate_machine_id());

    if let Some(role) = configured_role {
        apply_agent_role(&mut agent, role);
    }
    if caller_env {
        apply_factory_worker_metadata(&mut agent, clone_path);
    } else if let Some(path) = clone_path {
        agent.metadata.insert("clone_path".to_string(), path.to_string());
    }

    if agent.role == AgentRole::Worker {
        let session = agent.factory_session.clone().or_else(|| caller_env.then(|| std::env::var("CAS_FACTORY_SESSION").ok()).flatten());
        if let Some(host) = crate::factory_session_scope::WorkerHost::current(cas_root, session.as_deref())
            .map_err(cas_store::StoreError::Other)? {
            agent.factory_session = Some(host.session);
            agent.parent_id = Some(host.owner.clone());
            agent.metadata.insert("train_owner".into(), host.owner);
            agent.metadata.insert("train_owner_generation".into(), host.generation);
            agent.metadata.insert("train".into(), host.train);
        }
    }

    // A failed delete/shutdown, revive, or automatic upsert can leave an
    // active row for an ended incarnation. Its status is not a resume receipt.
    let ended = match store.get(&agent.id) {
        Ok(prior) => (recovered || prior.metadata.contains_key("recovered_session_end")
            || supervisor_session_ended(cas_root, &prior)?
            || (prior.role != AgentRole::Supervisor
                && prior.cc_session_id.as_deref().is_none_or(|id| id == session_id)
                && crate::cloud::shutdown::is_ended(cas_root, &prior).unwrap_or(false)))
            .then_some(prior.registered_at),
        Err(_) => None,
    };
    let mut persisted = register_with_role_reconciliation(store, &agent, configured_role)?;
    // The registering write already took a new epoch where it dropped a
    // recovery marker or replaced a recorded end. This covers an end only the
    // Cloud queue knows: the epoch must move even when the clock did not.
    if let Some(epoch) = ended.filter(|epoch| persisted.registered_at <= *epoch) {
        let read = persisted.clone();
        persisted.registered_at = Utc::now().max(epoch + chrono::Duration::milliseconds(1));
        store.update_if_current(&read, &persisted)?;
    }
    recover_supervisor_verification_dispatches(cas_root, store, &persisted);
    Ok((persisted, reused))
}

/// Both trusted hook registration and native MCP bootstrap use this path.
/// Public registration never grants dispatch recovery authority.
pub fn recover_supervisor_verification_dispatches(
    cas_root: &std::path::Path,
    store: &dyn crate::store::AgentStore,
    supervisor: &Agent,
) {
    if supervisor.role != AgentRole::Supervisor {
        return;
    }
    let local_machine = Agent::get_or_generate_machine_id();
    if supervisor.machine_id.as_deref() != Some(local_machine.as_str())
        || supervisor
            .factory_session
            .as_deref()
            .is_none_or(|session| session.trim().is_empty())
    {
        return;
    }
    let recover = || -> crate::store::Result<()> {
        let dead_owners: Vec<_> = store
            .list(None)?
            .into_iter()
            .filter(|prior| {
                prior.id != supervisor.id
                    && prior.role == AgentRole::Supervisor
                    // A remote PID has no meaning in this host's process table.
                    // Scope must be established before any liveness probe.
                    && prior.machine_id.as_deref() == Some(local_machine.as_str())
                    && prior.factory_session == supervisor.factory_session
                    && (prior.status == AgentStatus::Shutdown
                        || matches!(
                            evaluate_liveness(prior, pid_alive, pid_matches_fingerprint),
                            LivenessOutcome::Dead { .. }
                        ))
            })
            .collect();
        cas_store::adopt_orphaned_verification_dispatches(
            cas_root,
            &supervisor.id,
            &dead_owners,
            Utc::now() + chrono::Duration::minutes(10),
        )?;
        Ok(())
    };
    if let Err(error) = recover() {
        tracing::warn!(supervisor_id = %supervisor.id, %error, "orphaned verification recovery failed; registration continues");
    }
}
