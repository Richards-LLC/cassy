//! cas-bebc (GH #1023 finding 9): fleet mutations stay inside the factory
//! session that owns the target.
//!
//! GH #699 made a second live supervisor on one clone visible, and cas-9771
//! (GH #734) routed messages and lifecycle relays to the owning session. The
//! mutating actions still resolved their targets against the whole clone:
//! a `task reset` could force-release another session's worker's task,
//! `worktree_merge` could integrate another session's branch, and
//! `spawn_workers worker_names=<name>` could register over another session's
//! live worker, which is how same-name supersession reaps it. Most other
//! factory actions already filter their roster with
//! [`Agent::visible_to_factory_session`]; this module is the shared ownership
//! check for the paths that name a target directly.
//!
//! A target is **foreign** only when all of these hold:
//! - the caller runs inside a factory session (`CAS_FACTORY_SESSION`);
//! - the target resolves to a live worker whose factory session differs, and
//!   no live worker of the caller's own session answers to the same name;
//! - that other session still has a live supervisor or a live native daemon.
//!
//! Reset and adopted-worker control require proof of the original daemon's death plus
//! the current registered epic owner; a missing supervisor alone is insufficient.
//!
//! Reads (`worker_status`, `epic_status`, `qa_status`) are never checked.

use std::path::Path;

use chrono::{DateTime, Utc};

use crate::factory_supervisor_overlap::live_supervisor_sessions;
use crate::types::{Agent, AgentRole, Task};

// gate[G-113 merge-admission integrity]: Registered delivery owner and host preconditions
pub fn train_owner_generation(epic: &Task) -> Result<String, String> {
    let owner = epic.epic_verification_owner.as_deref().filter(|id| !id.trim().is_empty())
        .ok_or_else(|| crate::gates::tag("G-113", format!("Train {} has no owner; assign epic_verification_owner before merging", epic.id)))?;
    Ok(owner_generation(&epic.id, owner))
}

/// The generation `owner` seals for `train`; any other owner has another.
pub fn owner_generation(train: &str, owner: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(serde_json::to_vec(&(train, owner)).unwrap()))
}

/// G-113: `successor` holds the Cloud factory slot `predecessor` registered.
/// Both are supervisor rows of one account, machine, repository, factory
/// session and name; the predecessor ended or went stale, and `successor` is
/// the only live holder. This is the supervisor-restart slot that mailbox
/// routing already continues. Adopting a train onto any other supervisor
/// keeps invalidating parks sealed for the previous owner.
pub fn continues_owner(agents: &[crate::cloud::AgentInfo], predecessor: &str, successor: &str, now: DateTime<Utc>) -> bool {
    use crate::cloud::AgentInfo;
    use crate::cloud::peers::{META_CANONICAL_ID, META_FACTORY_SESSION, META_HARNESS_AUTH_FAILED, META_ROLE, PEER_LIVE_SECS};
    let text = |value: Option<&str>| value.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string);
    let meta = |agent: &AgentInfo, key: &str| text(agent.metadata.get(key).map(String::as_str));
    let live = |agent: &AgentInfo| !matches!(agent.status.as_str(), "shutdown" | "stale")
        && meta(agent, META_HARNESS_AUTH_FAILED).is_none()
        && DateTime::parse_from_rfc3339(&agent.last_heartbeat)
            .is_ok_and(|seen| (now - seen.with_timezone(&Utc)).num_seconds() <= PEER_LIVE_SECS);
    let slot = |agent: &AgentInfo| -> Option<[String; 5]> {
        (meta(agent, META_ROLE)?.as_str() == "supervisor").then_some(())?;
        Some([text(agent.user_id.as_deref())?, text(agent.machine_id.as_deref())?, meta(agent, META_FACTORY_SESSION)?,
            crate::cloud::normalize_project_canonical_id(&meta(agent, META_CANONICAL_ID)?)?, agent.name.trim().to_ascii_lowercase()])
    };
    let Some(old) = agents.iter().find(|agent| agent.id == predecessor).filter(|&old| !live(old)) else { return false };
    let Some(held) = slot(old) else { return false };
    let holders = agents.iter().filter(|&agent| live(agent) && slot(agent).as_ref() == Some(&held)).collect::<Vec<_>>();
    matches!(holders.as_slice(), [holder] if holder.id == successor)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkerHost {
    pub train: String,
    pub owner: String,
    pub generation: String,
    pub name: String,
    pub session: String,
    pub machine: String,
    /// The recorded owner when [`WorkerHost::current`] verified that the
    /// train's owner continues its slot. Never persisted.
    #[serde(skip)]
    pub predecessor: Option<String>,
}

pub use crate::host::Application;

pub trait SessionScopeHooks {
    /// A factory session's recorded metadata, decoded by the application.
    fn decode_metadata(&self, bytes: &[u8]) -> serde_json::Result<Box<dyn SessionMetadata>>;
}

pub trait SessionMetadata {
    fn worker_host(&self) -> Option<&WorkerHost>;
    fn project_dir(&self) -> Option<&str>;
    fn name(&self) -> &str;
    fn daemon_pid(&self) -> u32;
    fn daemon_pid_starttime(&self) -> Option<u64>;
    fn daemon_identity_is_live(&self) -> bool;
    fn supervisor_name(&self) -> &str;
}

impl WorkerHost {
    pub fn resolve(root: &Path, train: &str) -> Result<Self, String> {
        use crate::cloud::peers::{PeerDiscovery, discover_peers};
        let epic = crate::store::open_task_store_local(root).map_err(|e| e.to_string())?
            .get(train).map_err(|e| e.to_string())?;
        if epic.task_type != crate::types::TaskType::Epic || epic.is_terminal() {
            return Err("Worker-host startup requires an open train".into());
        }
        let generation = train_owner_generation(&epic)?;
        let owner = epic.epic_verification_owner.as_deref().unwrap();
        let PeerDiscovery::Found { peers, ended, .. } = discover_peers(root, None).map_err(|e| e.to_string())?
            else { return Err("Train owner directory is unavailable".into()) };
        let peer = peers.iter().chain(&ended).find(|peer| peer.agent_id == owner && peer.own == Some(true))
            .ok_or("Train owner is not an authenticated supervisor of this account and repository")?;
        Ok(Self {
            train: train.into(), owner: owner.into(), generation, name: peer.name.clone(),
            session: peer.session.clone().ok_or("Train owner has no factory session")?,
            machine: peer.machine_id.clone().ok_or("Train owner has no machine identity")?,
            predecessor: None,
        })
    }

    pub fn current(root: &Path, session: Option<&str>) -> Result<Option<Self>, String> {
        let Some(session) = session else { return Ok(None) };
        let path = cas_runtime::factory_session::metadata_path(session);
        if !path.exists() { return Ok(None); }
        let metadata = Application.decode_metadata(&std::fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        let Some(host) = metadata.worker_host() else { return Ok(None) };
        let project = metadata.project_dir().ok_or("Worker host has no project")?;
        // Both sides physical: metadata may record a logical path such as
        // macOS /var for /private/var (cas-fd37).
        if crate::store::find_cas_root_ignoring_env(Path::new(project)).map_err(|e| e.to_string())?
            .canonicalize().map_err(|e| e.to_string())?
            != root.canonicalize().map_err(|e| e.to_string())? {
            return Err("Worker host belongs to another project".into());
        }
        let epic = crate::store::open_task_store_local(root).map_err(|e| e.to_string())?
            .get(&host.train).map_err(|e| e.to_string())?;
        let generation = train_owner_generation(&epic)?;
        let owner = epic.epic_verification_owner.as_deref().unwrap();
        if host.session == session && owner == host.owner && generation == host.generation {
            return Ok(Some(host.clone()));
        }
        if host.session == session && host.generation == owner_generation(&host.train, &host.owner)
            && Self::slot_successor(root, host, owner)? {
            return Ok(Some(Self { owner: owner.into(), generation, predecessor: Some(host.owner.clone()), ..host.clone() }));
        }
        Err("Worker host owner generation changed; restart it for the current train owner".into())
    }

    /// The recorded owner's own restart, as Cassy Cloud registered it.
    fn slot_successor(root: &Path, host: &Self, owner: &str) -> Result<bool, String> {
        use crate::cloud::{CloudConfig, CloudCoordinator, peers};
        let repo = crate::cloud::resolve_canonical_id(root).ok_or("Project has no canonical identity")?;
        let agents = CloudCoordinator::new(CloudConfig::load_from_cas_dir(root).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?.with_timeout(peers::DISCOVERY_TIMEOUT)
            .with_canonical_id(Some(repo)).list_agent_infos().map_err(|e| e.to_string())?;
        Ok(continues_owner(&agents, &host.owner, owner, Utc::now()) && agents.iter().any(|agent| agent.id == owner
            && agent.name.eq_ignore_ascii_case(&host.name) && agent.machine_id.as_deref() == Some(host.machine.as_str())
            && agent.metadata.get(peers::META_FACTORY_SESSION) == Some(&host.session)))
    }
}

/// The session that owns a target the caller may not mutate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignOwner {
    /// The worker the target resolved to.
    pub worker: String,
    /// Its factory session.
    pub session: String,
    /// That session's supervisor pane name.
    pub supervisor: String,
}

impl ForeignOwner {
    /// The refusal every guarded action returns. It names both sessions so
    /// the operator knows which pane can act.
    pub fn refusal(&self, action: &str, caller_session: &str) -> String {
        format!(
            "{action} refused: worker {worker} belongs to factory session {session} \
             (supervisor {supervisor}), not to this session ({caller_session}). Two supervisors \
             share this clone, and one session must not mutate or reap the other's workers. \
             Act on it from {session}, or ask {supervisor} to. Nothing was changed.",
            worker = self.worker,
            session = self.session,
            supervisor = self.supervisor,
        )
    }
}

/// The caller's factory session, from its environment.
pub fn caller_factory_session() -> Option<String> {
    std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .map(|session| session.trim().to_string())
        .filter(|session| !session.is_empty())
}

fn session_of(agent: &Agent) -> Option<&str> {
    agent
        .factory_session
        .as_deref()
        .map(str::trim)
        .filter(|session| !session.is_empty())
}

fn answers_to(agent: &Agent, target: &str) -> bool {
    agent.name.eq_ignore_ascii_case(target) || agent.id == target
}

/// The foreign owner of the worker named (or identified) by `target`.
pub fn foreign_owner_of_worker(
    cas_root: Option<&Path>,
    agents: &[Agent],
    caller_session: Option<&str>,
    target: &str,
    now: DateTime<Utc>,
) -> Option<ForeignOwner> {
    let caller = caller_session?;
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let live_workers: Vec<&Agent> = agents
        .iter()
        .filter(|agent| agent.role == AgentRole::Worker && agent.is_alive())
        .filter(|agent| answers_to(agent, target))
        .collect();
    // The caller's own worker wins a name shared across sessions.
    if live_workers
        .iter()
        .any(|agent| session_of(agent) == Some(caller))
    {
        return None;
    }
    let supervisors = live_supervisor_sessions(agents, now);
    live_workers
        .iter()
        .filter_map(|agent| {
            let session = session_of(agent)?;
            if session == caller {
                return None;
            }
            let supervisor = supervisors
                .iter()
                .find(|live| live.session.as_deref() == Some(session))
                .map(|live| live.name.clone())
                .or_else(|| {
                    let metadata = project_session_metadata(cas_root?, session)?;
                    metadata.daemon_identity_is_live()
                        .then(|| metadata.supervisor_name().to_owned())
                })?;
            Some(ForeignOwner {
                worker: agent.name.clone(),
                session: session.to_string(),
                supervisor,
            })
        })
        .max_by(|a, b| a.worker.cmp(&b.worker))
}

fn project_session_metadata(cas_root: &Path, session: &str) -> Option<Box<dyn SessionMetadata>> {
    if !valid_session_name(session) {
        return None;
    }
    let metadata = Application.decode_metadata(
        &std::fs::read(cas_runtime::factory_session::metadata_path(session)).ok()?,
    ).ok()?;
    let project = Path::new(metadata.project_dir()?)
        .canonicalize()
        .ok()?;
    if metadata.name() != session
        || metadata.daemon_pid() <= 1
        || metadata.daemon_pid() > i32::MAX as u32
        || project != cas_root.parent()?.canonicalize().ok()?
    {
        return None;
    }
    Some(metadata)
}

/// Resolve the successor of a worker stranded by a dead native daemon (GH #1362).
/// Heartbeats and a transferred epic alone are insufficient: the original
/// daemon's local, project-scoped PID/start fingerprint must prove it is gone.
/// Keep the worker's original session intact for its surviving team inbox/hooks.
pub fn adopted_worker_supervisor(cas_root: &Path, worker: &Agent) -> Option<Agent> {
    if worker.role != AgentRole::Worker { return None; }
    let session = session_of(worker)?;
    let metadata = project_session_metadata(cas_root, session)?;
    if metadata.daemon_pid_starttime().is_none() || metadata.daemon_identity_is_live() {
        return None;
    }
    let agents = crate::store::open_agent_store(cas_root).ok()?;
    let tasks = crate::store::open_task_store_local(cas_root).ok()?;
    let ids = tasks
        .ids_by_assignees_and_statuses(
            &[&worker.name, &worker.id],
            &[
                crate::types::TaskStatus::Open,
                crate::types::TaskStatus::InProgress,
                crate::types::TaskStatus::Blocked,
                crate::types::TaskStatus::AwaitingMerge,
            ],
        )
        .ok()?;
    let mut epics = Vec::new();
    for id in ids {
        epics.push(tasks.get_parent_epic(&id).ok()??);
    }
    // start/claim records this durable association; reset clears the assignee
    // but must not make the surviving worker unreachable again.
    if epics.is_empty() {
        for id in agents.get_working_epics(&worker.id).ok()? {
            epics.push(tasks.get(&id).ok()?);
        }
    }
    let roster = agents.list(None).ok()?;
    let mut successor: Option<Agent> = None;
    for epic in epics {
        if epic.task_type != crate::types::TaskType::Epic {
            return None;
        }
        let owner = epic.epic_verification_owner.as_deref()?.trim();
        let candidate = roster.iter().find(|agent| {
            crate::supervisor_notices::is_live(agent)
                && (agent.id == owner || agent.name.eq_ignore_ascii_case(owner))
                && session_of(agent).is_some_and(|current| current != session)
                && agent.machine_id == worker.machine_id
        })?;
        if successor
            .as_ref()
            .is_some_and(|prior| prior.id != candidate.id)
        {
            return None; // Conflicting live assignments do not grant fleet authority.
        }
        successor = Some(candidate.clone());
    }
    successor
}

/// The registered agent a factory branch belongs to: `factory/<name>` or the
/// per-task form `factory/<name>-<task>`, described by the one ownership
/// resolver (cas-dc08). The longest matching name wins, so
/// `factory/ab-cd-cas-1` resolves to `ab-cd`, not `ab`.
pub fn worker_for_branch<'a>(agents: &'a [Agent], branch: &str) -> Option<&'a str> {
    let branch = branch
        .trim()
        .trim_start_matches("refs/heads/")
        .trim_start_matches("refs/remotes/")
        .trim_start_matches("origin/");
    let branch = format!("factory/{}", branch.strip_prefix("factory/").unwrap_or(branch));
    let factory = |agent: &&Agent| matches!(agent.role, AgentRole::Worker | AgentRole::Supervisor);
    let names: Vec<String> = agents.iter().filter(factory).map(|agent| agent.name.clone()).collect();
    match crate::factory_isolation::branch_ownership("", Some(&branch), &names) {
        crate::factory_isolation::BranchOwnership::Sibling { owner } => agents
            .iter()
            .filter(factory)
            .map(|agent| agent.name.as_str())
            .find(|name| name.trim() == owner),
        _ => None,
    }
}

/// The foreign owner of a merge target: the worker or branch `id` names, or
/// the task's assignee or parked branch.
pub fn foreign_owner_of_merge(
    cas_root: Option<&Path>,
    agents: &[Agent],
    caller_session: Option<&str>,
    id: &str,
    task: Option<&Task>,
    now: DateTime<Utc>,
) -> Option<ForeignOwner> {
    caller_session?;
    let mut targets: Vec<String> = Vec::new();
    match worker_for_branch(agents, id) {
        Some(worker) => targets.push(worker.to_string()),
        None => targets.push(id.trim_start_matches("factory/").to_string()),
    }
    if let Some(task) = task {
        targets.extend(task.assignee.clone());
        if let Some(worker) = task
            .deliverables
            .parked_branch
            .as_deref()
            .and_then(|branch| worker_for_branch(agents, branch))
        {
            targets.push(worker.to_string());
        }
    }
    targets
        .iter()
        .find_map(|target| foreign_owner_of_worker(cas_root, agents, caller_session, target, now))
}

/// Store-reading form for the MCP handlers: the caller's session comes from
/// the environment and the roster from `cas_root`. Unreadable state yields
/// `None`: the existing guards on each path still apply.
pub fn foreign_owner_in_store(
    cas_root: &Path,
    resolve: impl FnOnce(&[Agent], Option<&str>, DateTime<Utc>) -> Option<ForeignOwner>,
) -> Option<(ForeignOwner, String)> {
    let caller = caller_factory_session()?;
    let agents = crate::store::open_agent_store(cas_root)
        .ok()?
        .list(None)
        .ok()?;
    resolve(&agents, Some(&caller), Utc::now()).map(|owner| (owner, caller))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::AgentStatus;

    const A: &str = "gabber-studio-lively-jaguar-83";
    const B: &str = "gabber-studio-loyal-koala-48";

    fn agent(name: &str, role: AgentRole, session: Option<&str>) -> Agent {
        let mut agent = Agent::new_with_role(format!("id-{name}"), name.to_string(), role);
        agent.factory_session = session.map(str::to_string);
        agent.status = AgentStatus::Active;
        agent
    }

    /// The GH #734 shape: two live sessions on one clone.
    fn clone_with_two_sessions() -> Vec<Agent> {
        vec![
            agent("clever-lion-53", AgentRole::Supervisor, Some(A)),
            agent("path-delivery", AgentRole::Worker, Some(A)),
            agent("sharp-koala-25", AgentRole::Supervisor, Some(B)),
            agent("mib-hotfix", AgentRole::Worker, Some(B)),
        ]
    }

    #[test]
    fn another_sessions_live_worker_is_foreign_and_named() {
        let agents = clone_with_two_sessions();
        let owner = foreign_owner_of_worker(None, &agents, Some(A), "mib-hotfix", Utc::now())
            .expect("session B's worker is foreign to session A");
        assert_eq!(
            owner,
            ForeignOwner {
                worker: "mib-hotfix".to_string(),
                session: B.to_string(),
                supervisor: "sharp-koala-25".to_string(),
            }
        );
        let refusal = owner.refusal("task reset of cas-7fc5", A);
        assert!(refusal.contains(B) && refusal.contains(A), "{refusal}");
        assert!(refusal.contains("sharp-koala-25"), "{refusal}");
        // By agent id too, and symmetric from session B.
        assert!(foreign_owner_of_worker(None, &agents, Some(A), "id-mib-hotfix", Utc::now()).is_some());
        let reverse =
            foreign_owner_of_worker(None, &agents, Some(B), "path-delivery", Utc::now()).unwrap();
        assert_eq!(reverse.session, A);
        assert_eq!(reverse.supervisor, "clever-lion-53");
    }

    #[test]
    fn own_unknown_orphaned_and_sessionless_targets_are_not_foreign() {
        let mut agents = clone_with_two_sessions();
        let now = Utc::now();
        assert_eq!(
            foreign_owner_of_worker(None, &agents, Some(A), "path-delivery", now),
            None
        );
        assert_eq!(
            foreign_owner_of_worker(None, &agents, Some(A), "nobody", now),
            None
        );
        // No caller session: operator CLI, not a factory supervisor.
        assert_eq!(
            foreign_owner_of_worker(None, &agents, None, "mib-hotfix", now),
            None
        );
        // A shut-down worker is no longer anyone's live worker.
        agents[3].status = AgentStatus::Shutdown;
        assert_eq!(
            foreign_owner_of_worker(None, &agents, Some(A), "mib-hotfix", now),
            None
        );
        agents[3].status = AgentStatus::Active;
        // Session B's supervisor is gone: its workers are orphans to recover.
        agents[2].last_heartbeat = now
            - chrono::Duration::seconds(
                crate::factory_supervisor_overlap::SUPERVISOR_LIVE_SECS + 60,
            );
        assert_eq!(
            foreign_owner_of_worker(None, &agents, Some(A), "mib-hotfix", now),
            None
        );
        // A legacy worker with no session is not claimed by anyone.
        let legacy = vec![
            agent("sharp-koala-25", AgentRole::Supervisor, Some(B)),
            agent("old-worker", AgentRole::Worker, None),
        ];
        assert_eq!(
            foreign_owner_of_worker(None, &legacy, Some(A), "old-worker", now),
            None
        );
    }

    #[test]
    fn a_name_shared_across_sessions_resolves_to_the_callers_own_worker() {
        let mut agents = clone_with_two_sessions();
        agents.push(agent("mib-hotfix", AgentRole::Worker, Some(A)));
        assert_eq!(
            foreign_owner_of_worker(None, &agents, Some(A), "mib-hotfix", Utc::now()),
            None
        );
    }

    #[test]
    fn branches_and_tasks_resolve_to_their_worker() {
        let mut agents = clone_with_two_sessions();
        agents.push(agent("mib", AgentRole::Worker, Some(A)));
        assert_eq!(
            worker_for_branch(&agents, "factory/mib-hotfix"),
            Some("mib-hotfix")
        );
        assert_eq!(
            worker_for_branch(&agents, "origin/factory/mib-hotfix-cas-7fc5"),
            Some("mib-hotfix")
        );
        assert_eq!(worker_for_branch(&agents, "factory/mib-cas-1"), Some("mib"));
        assert_eq!(worker_for_branch(&agents, "epic/x"), None);

        let now = Utc::now();
        let by_branch =
            foreign_owner_of_merge(None, &agents, Some(A), "factory/mib-hotfix-cas-7fc5", None, now)
                .expect("session B's per-task branch");
        assert_eq!(by_branch.worker, "mib-hotfix");
        assert_eq!(
            foreign_owner_of_merge(None, &agents, Some(A), "path-delivery", None, now),
            None
        );

        let mut task = Task::new("cas-7fc5".to_string(), "MIB hotfix".to_string());
        task.assignee = Some("mib-hotfix".to_string());
        let by_task = foreign_owner_of_merge(None, &agents, Some(A), "epic-lane", Some(&task), now)
            .expect("the task's assignee belongs to session B");
        assert_eq!(by_task.session, B);
    }
}

/// One filename component, shared by the CLI registry and the hub's session operations.
pub fn valid_session_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}
