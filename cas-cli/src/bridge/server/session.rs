use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use cas_factory::DirectorData;
use cas_project::store::{open_prompt_queue_store, project_cas_root};
use cas_store::{EventStore, SqliteEventStore};
use cas_types::{Agent, Event, Task, WorkTarget};

use super::{BridgeServerHooks, BridgeServerHost, SessionInfo};
use crate::ops::bridge::{build_status_json_within, effective_close_work_target};

use crate::bridge::server::types::{
    AgentLatestActivityJson, AgentSummaryJson, AgentTrailJson, EpicCountsJson, EpicProgressJson,
    StatusJson,
    TaskSummaryJson, session_json,
};

pub(crate) fn resolve_session_by_name(session_name: &str) -> Result<SessionInfo> {
    BridgeServerHost::find_session(session_name)?
        .ok_or_else(|| anyhow::anyhow!("Session '{session_name}' not found"))
}

/// Resolve every session-scoped store from the selected project's metadata.
/// Ambient CAS_ROOT belongs to the bridge/hub process and may name another
/// project. An explicit fallback applies only without a resolvable project.
/// This policy covers queue, activity, status, SSE and artifact consumers alike.
pub(crate) fn cas_root_for_session_with_fallback(
    session: &SessionInfo,
    fallback: Option<&std::path::Path>,
) -> Result<std::path::PathBuf> {
    if let Some(project_dir) = session.metadata.project_dir.as_ref() {
        let project = std::path::PathBuf::from(project_dir);
        // A hub serves several projects; its launch environment does not own
        // the selected session's agents, lifecycle or operator queue.
        match project_cas_root(&project) {
            Some(root) => return Ok(root),
            None if fallback.is_some() => {
                // Fall through to fallback root.
            }
            None => bail!("No Cassy project store found for {}", project.display()),
        }
    }

    let Some(fallback) = fallback else {
        bail!(
            "Session '{}' has no project_dir in metadata; and no --cas-root fallback was provided",
            session.name
        );
    };

    Ok(fallback.to_path_buf())
}

pub(crate) fn filter_events_for_session_agents(
    events: &mut Vec<Event>,
    allowed: &std::collections::HashSet<String>,
) {
    events.retain(|e| {
        e.session_id
            .as_ref()
            .map(|sid| allowed.iter().any(|n| sid.contains(n)))
            .unwrap_or(false)
            || allowed.iter().any(|n| e.entity_id.contains(n))
    });
}

pub(crate) fn allowed_agent_names(
    session: &SessionInfo,
) -> std::collections::HashSet<String> {
    let mut s = std::collections::HashSet::new();
    s.insert(session.metadata.supervisor.name.clone());
    for w in &session.metadata.workers {
        s.insert(w.name.clone());
    }
    s
}

/// One task of a session's status. An awaiting-merge task also carries its
/// delivery tip, read from the task store (cas-566b).
pub(crate) fn task_summary_json(
    t: cas_factory::TaskSummary,
    task_store: Option<&dyn cas_store::TaskStore>,
) -> TaskSummaryJson {
    let tip = (t.status == cas_types::TaskStatus::AwaitingMerge)
        .then(|| {
            task_store?
                .get(&t.id)
                .ok()?
                .deliverables
                .factory_branch_anchor
        })
        .flatten();
    TaskSummaryJson {
        id: t.id,
        title: t.title,
        status: format!("{:?}", t.status).to_lowercase(),
        priority: t.priority.0,
        assignee: t.assignee,
        epic_verification_owner: t.epic_verification_owner,
        task_type: format!("{:?}", t.task_type).to_lowercase(),
        epic_id: t.epic.clone(),
        epic: t.epic,
        delivery_state: None,
        merge_check_pending: t.status == cas_types::TaskStatus::AwaitingMerge,
        progress: None,
        counts: None,
        branch: t.branch,
        updated_at: t.updated_at.map(|at| at.to_rfc3339()),
        tip,
    }
}

/// The task store a status read uses: one per project for the process.
///
/// cas-cb94: `open_task_store` opens one or two raw sync-queue connections
/// (store/detect.rs, cloud/sync_queue/mod.rs `Connection::open`) on every
/// call. Commander reloads status on every machine event without dedup, so a
/// burst held one connection set per in-flight request, and SQLite can keep a
/// closed connection's fd parked while the hub's pinned connection holds its
/// lock: prowl's hub held 8 descriptors on the busiest project's cas.db. A
/// status read only reads, so it needs neither a fresh stack nor the per-open
/// reconcile.
fn status_task_store(
    cas_root: &std::path::Path,
) -> Option<std::sync::Arc<dyn cas_store::TaskStore>> {
    cas_project::store::open_task_store_cached(cas_root).ok()
}

pub(crate) fn build_status_json(
    session: &SessionInfo,
    cas_root: &std::path::Path,
    activity_limit: usize,
) -> Result<StatusJson> {
    build_status_json_within(session, cas_root, activity_limit, DeliveryBudget::LIVE)
}

/// Wall-clock allowances for the optional delivery read of one status refresh.
#[derive(Clone, Copy)]
pub(crate) struct DeliveryBudget {
    total: std::time::Duration,
    per_epic: std::time::Duration,
}

impl DeliveryBudget {
    const LIVE: Self = Self {
        total: std::time::Duration::from_secs(2),
        per_epic: std::time::Duration::from_millis(250),
    };
}

#[derive(Clone)]
pub(crate) struct RepoContext {
    pub repo_root: PathBuf,
    pub target_branch: String,
}

/// The caller supplies the authoritative worker and delivery readers. Branch
/// snapshots stay opaque to the bridge and cached across status refreshes.
pub(crate) struct StatusServices<T> {
    pub dedupe_agents: fn(Vec<Agent>) -> (Vec<Agent>, usize),
    pub worker_liveness: fn(&Path, &Agent, chrono::DateTime<chrono::Utc>, i64) -> &'static str,
    pub resolve_repo: fn(&Path, &WorkTarget) -> Result<RepoContext, String>,
    pub tip_cache: TimedAnswers<(PathBuf, u64), Option<T>>,
    pub read_tips: fn(&Path, Duration) -> Option<T>,
    pub fingerprint: fn(&T) -> u64,
    pub ancestry_merges:
        fn(&[Task], &str, &Path, &T, Duration) -> Option<std::collections::HashSet<String>>,
    pub commit_landed: fn(&Path, &T, &str, &str) -> bool,
    pub commit_time: fn(&Path, &str) -> Option<i64>,
    /// None leaves the task pending and retries on the next refresh.
    pub standalone_verdict: fn(&Task, &RepoContext, Duration) -> Option<(bool, bool)>,
}

pub(crate) fn read_status<T: Clone>(
    session: &SessionInfo,
    cas_root: &std::path::Path,
    activity_limit: usize,
    budget: DeliveryBudget,
    services: &StatusServices<T>,
) -> Result<StatusJson> {
    let allowed = allowed_agent_names(session);
    let data = DirectorData::load_for_project(
        cas_root,
        None,
        false,
        status_canonical_id(cas_root).as_deref(),
    )?;

    let counts = epic_counts(&data);
    let mut activity = data.activity;
    filter_events_for_session_agents(&mut activity, &allowed);
    let activity_limit = activity_limit.clamp(1, 200);
    if activity.len() > activity_limit {
        activity.truncate(activity_limit);
    }

    let task_store =
        status_task_store(cas_root).ok_or_else(|| anyhow::anyhow!("task store unavailable"))?;
    // Staffing and task rows must describe the same decoded snapshot. A
    // second status-filtered read can omit a supported legacy status spelling
    // or observe a reassignment after the rows above were loaded.
    let held: Vec<_> = data.in_progress_tasks.iter()
        .chain(&data.ready_tasks)
        .chain(&data.epic_tasks)
        .filter(|task| matches!(task.status,
            cas_types::TaskStatus::InProgress | cas_types::TaskStatus::Open
            | cas_types::TaskStatus::Blocked | cas_types::TaskStatus::AwaitingMerge))
        .collect();
    let agents = session_agents(session, cas_root, task_store.as_ref(), &held, services)?;

    let to_task = |t: cas_factory::TaskSummary| task_summary_json(t, Some(task_store.as_ref()));

    let queue = open_prompt_queue_store(cas_root)?;
    let pending = queue.pending_count()?;

    let mut status = StatusJson {
        schema_version: 1,
        release_scope: None,
        supervisor_phase: BridgeServerHost::supervisor_phase_for_session(
            cas_root,
            std::path::Path::new(session.metadata.project_dir.as_deref().unwrap_or(".")),
            &session.name,
            &session.metadata.supervisor.name,
        ),
        session: session_json(session),
        prompt_queue_pending: pending,
        activity,
        agents,
        tasks_ready: data.ready_tasks.into_iter().map(to_task).collect(),
        tasks_in_progress: data.in_progress_tasks.into_iter().map(to_task).collect(),
        epics: data
            .epic_tasks
            .into_iter()
            .map(|epic| {
                let split = counts.get(&epic.id).copied().unwrap_or_default();
                TaskSummaryJson { counts: Some(split), ..to_task(epic) }
            })
            .collect(),
        focused_epic: crate::ops::fleet::pinned_epic(&session.name),
    };
    project_deliveries(&mut status, cas_root, Some(task_store.as_ref()), budget, services);
    Ok(status)
}

/// Every epic's child split from the snapshot already loaded, in one pass:
/// the TUI's open (ready) and in-progress (in progress or parked) lists, and
/// its delivered-closure count as merged. No proof budget can starve it.
fn epic_counts(
    data: &DirectorData,
) -> std::collections::HashMap<String, EpicCountsJson> {
    let mut counts: std::collections::HashMap<String, EpicCountsJson> = data
        .epic_closed_counts
        .iter()
        .map(|(epic, &merged)| (epic.clone(), EpicCountsJson { merged, ..Default::default() }))
        .collect();
    for task in &data.ready_tasks {
        if let Some(epic) = &task.epic {
            counts.entry(epic.clone()).or_default().open += 1;
        }
    }
    for task in &data.in_progress_tasks {
        if let Some(epic) = &task.epic {
            counts.entry(epic.clone()).or_default().in_progress += 1;
        }
    }
    counts
}

/// Read the selected session directly, independent of the hub process's own
/// CAS_FACTORY_SESSION. Reuse worker_status's authoritative registrations,
/// task-store identity matching, and bounded harness liveness classifier.
fn session_agents<T>(
    session: &SessionInfo,
    root: &std::path::Path,
    tasks: &dyn cas_store::TaskStore,
    held: &[&cas_factory::TaskSummary],
    services: &StatusServices<T>,
) -> Result<Vec<AgentSummaryJson>> {
    use cas_types::{AgentRole, TaskStatus};
    let registrations: Vec<_> = cas_project::store::open_agent_store(root)?
        .list(None)?
        .into_iter()
        .filter(|agent| {
            matches!(
                agent.role,
                AgentRole::Worker | AgentRole::Supervisor | AgentRole::Director
            ) && agent.visible_to_factory_session(Some(&session.name))
        })
        .collect();
    let (agents, _) = (services.dedupe_agents)(registrations.clone());
    let events = SqliteEventStore::open(root)?;
    let stall_secs = cas_runtime::config::Config::load(root)
        .unwrap_or_default()
        .factory()
        .stall_threshold_secs as i64;
    let now = chrono::Utc::now();
    agents
        .into_iter()
        .map(|agent| {
            let latest = events.latest_worker_activity(&agent.id, &agent.name)?;
            // Task ownership survives a harness recycle. Keep retired IDs
            // only for this logical worker in the selected session; a same-
            // name registration in another session is not an alias.
            let aliases: std::collections::HashSet<_> = registrations
                .iter()
                .filter(|registration| {
                    registration.name == agent.name && registration.role == agent.role
                })
                .map(|registration| registration.id.as_str())
                .chain(std::iter::once(agent.name.as_str()))
                .collect();
            let task = held
                .iter()
                .filter(|task| {
                    task.assignee.as_deref().is_some_and(|owner| aliases.contains(owner))
                })
                .map(|task| {
                    // A batch note or merge receipt changes updated_at without
                    // assigning new work. Use the same start evidence as the
                    // visible trail; creation is a stable legacy fallback.
                    let work_at = task_start_event(&events, &task.id)?
                        .map(|event| event.created_at)
                        .or_else(|| tasks.get(&task.id).ok().map(|record| record.created_at));
                    Ok((*task, work_at))
                })
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .min_by_key(|(task, work_at)| {
                    (
                        match task.status {
                            TaskStatus::InProgress => 0,
                            TaskStatus::Open => 1,
                            TaskStatus::Blocked => 2,
                            _ => 3,
                        },
                        std::cmp::Reverse(*work_at),
                        task.id.clone(),
                    )
                })
                .map(|(task, _)| task);
            // Full records supply lifecycle receipts only. Missing details
            // cannot erase the assignment already present in this response.
            let full_task = task.and_then(|task| tasks.get(&task.id).ok());
            let (task_started_at, recent_trail) = worker_task_facts(root, &events, full_task.as_ref())?;
            let identity = crate::agent_model::AgentModel::from_agent(&agent);
            Ok(AgentSummaryJson {
                role: agent.role.to_string(),
                harness: identity.harness,
                model: identity.model,
                effort: identity.effort,
                task_started_at,
                recent_trail,
                route: (agent.role == AgentRole::Worker).then(|| {
                    super::types::WorkerRouteJson::from_transport(agent.metadata.get("worker_transport").map(String::as_str))
                }),
                generation: crate::ops::fleet::worker_generation(root, &session.name, &agent.name)
                    .ok()
                    .flatten(),
                liveness: (agent.role == AgentRole::Worker).then(|| {
                    (services.worker_liveness)(root, &agent, now, stall_secs).to_string()
                }),
                current_task: task.map(|task| task.id.clone()),
                latest_activity: latest.map(|event| AgentLatestActivityJson {
                    summary: event.summary,
                    created_at_rfc3339: event.created_at.to_rfc3339(),
                }),
                last_heartbeat_rfc3339: Some(agent.last_heartbeat.to_rfc3339()),
                id: agent.id,
                name: agent.name,
                status: agent.status.to_string(),
            })
        })
        .collect()
}

/// Shared, bounded task-start evidence for current-work ordering and its trail.
fn task_start_event(events: &dyn EventStore, id: &str) -> Result<Option<Event>> {
    Ok(events.list_for_entity(cas_types::EventEntityType::Task, id, 200)?
        .into_iter()
        .find(|event| event.event_type == cas_types::EventType::TaskStarted))
}

/// Only durable lifecycle records become Team marks. Bounded event history can
/// omit a start; registration/heartbeat and arbitrary notes never stand in for it.
fn worker_task_facts(
    root: &std::path::Path,
    events: &dyn EventStore,
    task: Option<&cas_types::Task>,
) -> Result<(Option<String>, Vec<AgentTrailJson>)> {
    use cas_types::VerificationStatus;
    let Some(task) = task else {
        return Ok((None, Vec::new()));
    };
    let started = task_start_event(events, &task.id)?;
    let start_at = started.as_ref().map(|event| event.created_at.to_rfc3339());
    let mut trail = Vec::new();
    if let Some(event) = started.as_ref() {
        trail.push(AgentTrailJson {
            step: "started",
            at: start_at.clone(),
            reference: format!("event:{}", event.id),
        });
    }
    let delivery = &task.deliverables;
    let publication_target = status_task_store(root)
        .and_then(|tasks| tasks.get_parent_epic(&task.id).ok())
        .map(|parent| effective_close_work_target(task, parent.as_ref()));
    let publication = delivery.published_delivery.as_ref().filter(|proof| {
        task.delivery_mode == cas_types::DeliveryMode::PushBranch
            && delivery.parked_branch.as_ref() == Some(&proof.branch)
            && delivery.factory_branch_anchor.as_ref() == Some(&proof.commit)
            && publication_target.as_ref() == Some(&proof.work_target)
            && delivery.delivery_cycle == proof.delivery_cycle
            && started.as_ref().is_some_and(|start| proof.observed_at >= start.created_at)
    });
    if let Some(proof) = publication {
        trail.push(AgentTrailJson {
            step: "pushed",
            at: Some(proof.observed_at.to_rfc3339()),
            reference: format!("origin/{}@{}", proof.branch, proof.commit),
        });
    }
    // The normal merge path records CI against the source SHA before a merge
    // exists. A later pending/red observation of that delivery revokes green.
    if let Some(proof) = publication
        && let Ok(rows) = cas_store::delivery_reasons_for_task(root, &task.id)
        && let Some(ci) = rows.into_iter().rev().find(|row| {
            matches!(row.reason.as_str(), "ci_green" | "ci_pending" | "ci_red")
                && row.detail.as_deref() == Some(proof.commit.as_str())
                && started.as_ref().is_some_and(|start| row.at >= start.created_at)
        })
        && ci.reason == "ci_green"
    {
        trail.push(AgentTrailJson {
            step: "ci_green",
            at: Some(ci.at.to_rfc3339()),
            reference: proof.commit.clone(),
        });
    }
    if let Some(sha) = delivery
        .merge_commit
        .as_ref()
        .or(delivery.delivery_pr_merge_commit.as_ref())
    {
        trail.push(AgentTrailJson {
            step: "merged",
            at: delivery.delivery_pr_merged_at.map(|at| at.to_rfc3339()),
            reference: sha.clone(),
        });
    }
    // A verdict from an earlier task cycle cannot verify the current work.
    if let Some(started) = started
        && let Ok(store) = cas_project::store::open_verification_store(root)
        && let Ok(Some(verdict)) = store.get_latest_for_task(&task.id)
        && verdict.status == VerificationStatus::Approved
        && verdict.created_at >= started.created_at
    {
        trail.push(AgentTrailJson {
            step: "verified",
            at: Some(verdict.created_at.to_rfc3339()),
            reference: verdict.id,
        });
    }
    Ok((start_at, trail))
}

/// A live lane can still be at its spawn base before any work is delivered.
/// Its zero-ahead count is not a merge receipt for the new assignment.
fn has_recorded_delivery(task: &cas_types::Task) -> bool {
    let delivery = &task.deliverables;
    delivery.factory_branch_anchor.is_some()
        || delivery.parked_branch.is_some()
        || delivery.merge_commit.is_some()
        || delivery.delivery_pr_merge_commit.is_some()
        || delivery.integration_batch.is_some()
}

/// How long a repository identity answer serves status refreshes.
const STATUS_IDENTITY_TTL: std::time::Duration = std::time::Duration::from_secs(600);

type TimedAnswers<K, V> = std::sync::Mutex<std::collections::HashMap<K, (std::time::Instant, V)>>;

/// A repository's location and identity take several git probes and change
/// rarely, while the hub refreshes status every few seconds. `fresh` decides,
/// from its age and value, whether an answer still serves.
fn remembered<K: Eq + std::hash::Hash, V: Clone>(
    answers: &TimedAnswers<K, V>,
    key: K,
    fresh: impl Fn(std::time::Duration, &V) -> bool,
    ask: impl FnOnce() -> V,
) -> V {
    let lock = || answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, answer)) = lock().get(&key)
        && fresh(at.elapsed(), answer)
    {
        return answer.clone();
    }
    let answer = ask();
    let mut answers = lock();
    answers.retain(|_, (at, answer)| fresh(at.elapsed(), answer));
    answers.insert(key, (std::time::Instant::now(), answer.clone()));
    answer
}

fn within_identity_ttl<V>(age: std::time::Duration, _: &V) -> bool {
    age < STATUS_IDENTITY_TTL
}

fn status_repo_context<T>(
    services: &StatusServices<T>,
    root: &std::path::Path,
    target: &cas_types::WorkTarget,
) -> Result<RepoContext, String> {
    type Contexts = TimedAnswers<(PathBuf, String, String), Result<RepoContext, String>>;
    static CONTEXTS: std::sync::LazyLock<Contexts> = std::sync::LazyLock::new(Default::default);
    remembered(
        &CONTEXTS,
        (root.to_path_buf(), target.repo_selector.clone(), target.target_branch.clone()),
        within_identity_ttl,
        || (services.resolve_repo)(root, target),
    )
}

fn status_canonical_id(cas_root: &std::path::Path) -> Option<String> {
    static IDS: std::sync::LazyLock<TimedAnswers<std::path::PathBuf, Option<String>>> =
        std::sync::LazyLock::new(Default::default);
    remembered(&IDS, cas_root.to_path_buf(), within_identity_ttl, || cas_cloud::resolve_canonical_id(cas_root))
}

/// How long branch tips serve refreshes while ref storage looks unchanged.
const REF_TIPS_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Branch tips read once per repository per refresh, and reused by later
/// refreshes while the repository's ref storage is unchanged.
fn refresh_tips<'a, T: Clone>(
    services: &StatusServices<T>,
    tips: &'a mut std::collections::HashMap<std::path::PathBuf, Option<T>>,
    repo: &std::path::Path,
    budget: std::time::Duration,
) -> Option<&'a T> {
    tips.entry(repo.to_path_buf())
        .or_insert_with(|| match ref_storage_stamp(repo) {
            Some(stamp) => remembered(
                &services.tip_cache,
                (repo.to_path_buf(), stamp),
                |age, tips| age < REF_TIPS_TTL && tips.is_some(),
                || (services.read_tips)(repo, budget),
            ),
            None => (services.read_tips)(repo, budget),
        })
        .as_ref()
}

/// A spawn-free fingerprint of a repository's branch refs: `packed-refs` and
/// every directory under `refs/heads` and `refs/remotes/origin`. Writing a
/// loose ref renames it into its directory, which moves that directory's
/// mtime. Taken before the read, so a ref that moves during it is read again.
/// `None` for a layout this cannot see into, such as reftable.
fn ref_storage_stamp(repo: &std::path::Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    let dot_git = repo.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = std::fs::read_to_string(&dot_git).ok()?;
        repo.join(pointer.strip_prefix("gitdir:")?.trim())
    };
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => git_dir.join(common.trim()),
        Err(_) => git_dir,
    };
    if common.join("reftable").exists() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut stamp = |path: &std::path::Path| {
        let meta = std::fs::metadata(path).ok();
        path.hash(&mut hasher);
        meta.map(|meta| (meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec())).hash(&mut hasher);
    };
    stamp(&common.join("packed-refs"));
    let mut dirs = vec![common.join("refs/heads"), common.join("refs/remotes/origin")];
    while let Some(dir) = dirs.pop() {
        stamp(&dir);
        let mut children: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect();
        children.sort();
        dirs.extend(children);
    }
    Some(hasher.finish())
}

/// A standalone delivery's verdict, kept while its task and its repository's
/// refs are unchanged: (merge check done, merged).
fn standalone_verdict_cache()
-> std::sync::MutexGuard<'static, std::collections::HashMap<(std::path::PathBuf, String, i64, u64), (bool, bool)>> {
    static VERDICTS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<(std::path::PathBuf, String, i64, u64), (bool, bool)>>,
    > = std::sync::LazyLock::new(Default::default);
    let mut verdicts = VERDICTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if verdicts.len() > 4096 {
        verdicts.clear();
    }
    verdicts
}

/// Optional evidence never turns a timed-out/unreadable proof into zero work.
/// Prioritize the focused/session-active epic and bound the overall read.
/// Team's ancestry-based display does not run or cache mutation-gate proofs.
fn project_deliveries<T: Clone>(
    status: &mut StatusJson,
    root: &std::path::Path,
    store: Option<&dyn cas_store::TaskStore>,
    budget: DeliveryBudget,
    services: &StatusServices<T>,
) {
    let Some(store) = store else { return };
    let started = std::time::Instant::now();
    let now = chrono::Utc::now();
    let mut merged_ids = std::collections::HashSet::new();
    let mut checked_ids = std::collections::HashSet::new();
    let mut tips_by_repo = std::collections::HashMap::new();
    // Team selects among the selected supervisor's live epics. Prefer the one
    // staffed in this conversation before spending the bounded read on the
    // project-wide historical catalog. Registrations and tasks may use either
    // the supervisor's friendly name or its session ID.
    let supervisors: std::collections::HashSet<_> =
        std::iter::once(status.session.supervisor.as_str())
            .chain(
                status
                    .agents
                    .iter()
                    .filter(|agent| agent.name == status.session.supervisor)
                    .map(|agent| agent.id.as_str()),
            )
            .collect();
    let staffed_tasks: std::collections::HashSet<_> = status
        .agents
        .iter()
        .filter_map(|agent| agent.current_task.as_deref())
        .collect();
    let active_epic = status
        .epics
        .iter()
        .filter(|epic| {
            matches!(
                epic.status.as_str(),
                "open" | "inprogress" | "blocked" | "awaitingmerge"
            )
        })
        .filter(|epic| {
            [
                epic.assignee.as_deref(),
                epic.epic_verification_owner.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|owner| supervisors.contains(owner))
        })
        .min_by_key(|epic| {
            let staffed: Vec<_> = status.tasks_in_progress.iter()
                .filter(|task| task.epic_id.as_deref() == Some(epic.id.as_str())
                    && staffed_tasks.contains(task.id.as_str()))
                .collect();
            // Keep ongoing work first, then parked staffing. The
            // last worker parking cannot demote its release behind idle
            // history and starve the bounded delivery evidence read.
            std::cmp::Reverse((
                staffed.iter().filter(|task| task.status == "inprogress").count(),
                staffed.len(),
            ))
        })
        .map(|epic| epic.id.as_str());
    let mut order: Vec<_> = (0..status.epics.len()).collect();
    order.sort_by_key(|&index| {
        let epic = Some(status.epics[index].id.as_str());
        // Every epic with work in progress precedes idle history, so a
        // live epic's merge timing is never starved by old catalog rows.
        let live = status.epics[index]
            .counts
            .is_some_and(|counts| counts.in_progress > 0);
        (status.focused_epic.as_deref() != epic, active_epic != epic, !live)
    });
    for index in order {
        if started.elapsed() >= budget.total {
            break;
        }
        let epic = &mut status.epics[index];
        let Ok(record) = store.get(&epic.id) else {
            continue;
        };
        let context = match record
            .deliverables
            .work_target
            .as_ref()
            .map(|target| status_repo_context(services, root, target))
            .transpose()
        {
            Ok(context) => context,
            Err(_) => continue,
        };
        let repo = context
            .as_ref()
            .map(|context| context.repo_root.as_path())
            .unwrap_or_else(|| root.parent().unwrap_or(root));
        let target = context
            .as_ref()
            .map(|context| context.target_branch.as_str())
            .or(record.branch.as_deref())
            .unwrap_or("master");
        let Ok(children) = store.get_subtasks(&epic.id) else {
            continue;
        };
        let children: Vec<_> = children
            .into_iter()
            .filter(|task| task.status != cas_types::TaskStatus::Cancelled)
            .collect();
        // Undelivered assignments contribute to total, but their worker's
        // reused lane cannot establish a merge for this task. Do not spend
        // the bounded proof budget measuring unrelated work on that lane.
        let deliveries: Vec<_> = children
            .iter()
            .filter(|task| task.has_delivery_to_integrate() && has_recorded_delivery(task))
            .cloned()
            .collect();
        // An epic with no anchored delivery needs no repository read at all.
        let anchored = deliveries.iter().any(|task| task.deliverables.factory_branch_anchor.is_some());
        let tips = if anchored {
            refresh_tips(services, &mut tips_by_repo, repo, budget.per_epic)
        } else {
            None
        };
        let merged_children = match tips {
            Some(tips) => (services.ancestry_merges)(&deliveries, target, repo, tips, budget.per_epic),
            None => (!anchored).then(Default::default),
        };
        let Some(merged_children) = merged_children else {
            continue;
        };
        let mut progress = EpicProgressJson {
            total: children.len(),
            merged: 0,
            last_merged_at: None,
            merges_per_hour: 0,
        };
        let mut last = None;
        for child in &deliveries {
            if !merged_children.contains(&child.id) {
                continue;
            }
            checked_ids.insert(child.id.clone());
            merged_ids.insert(child.id.clone());
            progress.merged += 1;
            let at = child.deliverables.delivery_pr_merged_at.or_else(|| {
                child
                    .deliverables
                    .merge_commit
                    .as_deref()
                    .or(child.deliverables.delivery_pr_merge_commit.as_deref())
                    .or_else(|| {
                        // Factory integration records the actual merge in its
                        // green admission receipt rather than merge_commit.
                        let delivery = &child.deliverables;
                        let commit = delivery.green_merge_commit.as_deref()?;
                        let child_target = delivery.work_target.as_ref()
                            .map(|target| target.target_branch.as_str())
                            .unwrap_or(target);
                        (delivery.merge_ci_admission == Some(cas_types::MergeCiAdmission::Green)
                            && tips.is_some_and(|tips| (services.commit_landed)(repo, tips, commit, child_target)))
                            .then_some(commit)
                    })
                    .and_then(|commit| (services.commit_time)(repo, commit))
                    .and_then(|unix| chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0))
            });
            if let Some(at) = at {
                last = Some(last.map_or(at, |previous: chrono::DateTime<chrono::Utc>| {
                    previous.max(at)
                }));
                if at <= now && at > now - chrono::Duration::hours(1) {
                    progress.merges_per_hour += 1;
                }
            }
        }
        progress.last_merged_at = last.map(|at| at.to_rfc3339());
        epic.progress = Some(progress);
    }
    // A task without an epic still has an explicit delivery target. Reuse the
    // very same collector, rather than trusting its parked lifecycle status.
    for task in status
        .tasks_in_progress
        .iter_mut()
        .chain(status.tasks_ready.iter_mut())
    {
        if checked_ids.contains(&task.id) {
            task.merge_check_pending = false;
        }
        if merged_ids.contains(&task.id) {
            task.delivery_state = Some("merged");
            continue;
        }
        if task.epic.is_some() || started.elapsed() >= budget.total {
            continue;
        }
        let Ok(record) = store.get(&task.id) else {
            continue;
        };
        if !record.has_delivery_to_integrate() || !has_recorded_delivery(&record) {
            continue;
        }
        let Some(context) = record.deliverables.work_target.as_ref().and_then(|target| {
            status_repo_context(services, root, target).ok()
        }) else {
            continue;
        };
        let Some(fingerprint) =
            refresh_tips(services, &mut tips_by_repo, &context.repo_root, budget.per_epic)
                .map(services.fingerprint)
        else {
            continue;
        };
        let key = (context.repo_root.clone(), record.id.clone(), record.updated_at.timestamp_micros(), fingerprint);
        let cached = standalone_verdict_cache().get(&key).copied();
        let Some((checked, merged)) = cached.or_else(|| {
            let verdict = (services.standalone_verdict)(&record, &context, budget.per_epic)?;
            standalone_verdict_cache().insert(key, verdict);
            Some(verdict)
        }) else {
            continue;
        };
        if checked {
            task.merge_check_pending = false;
        }
        if merged {
            task.delivery_state = Some("merged");
        }
    }
}

pub(crate) fn wait_for_supervisor_ack(
    cas_root: &std::path::Path,
    message_id: i64,
    timeout_ms: u64,
) -> Result<Option<i64>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let store = SqliteEventStore::open(cas_root)?;
    while std::time::Instant::now() < deadline {
        let recent = store.list_by_type(cas_types::EventType::SupervisorInjected, 25)?;
        let found = recent.into_iter().find(|e| {
            e.metadata
                .as_ref()
                .and_then(|m| m.get("prompt_id"))
                .and_then(|v| v.as_i64())
                == Some(message_id)
                && e.metadata
                    .as_ref()
                    .and_then(|m| m.get("status"))
                    .and_then(|v| v.as_str())
                    .is_some_and(BridgeServerHost::injection_status_reached_transport)
                && e.entity_type == cas_types::EventEntityType::Agent
        });
        if let Some(ev) = found {
            return Ok(Some(ev.id));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    Ok(None)
}

#[cfg(test)]
mod focused_epic_tests {
    use super::*;
    use super::super::BridgeServerTestHooks;

    fn fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        SessionInfo,
    ) {
        let project = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(project.path()).unwrap();
        let metadata = BridgeServerHost::create_metadata(
            "selected-session",
            std::process::id(),
            "supervisor",
            &["worker-a".into()],
            None,
            Some(project.path().to_str().unwrap()),
            None,
        );
        let session = SessionInfo {
            name: "selected-session".into(),
            metadata,
            is_running: true,
            socket_exists: false,
        };
        (project, root, session)
    }

    #[test]
    fn selected_session_phase_ignores_another_projects_ambient_root() {
        use cas_store::AgentStore;
        use cas_types::{Agent, AgentRole};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_project, root, session) = fixture();
        let other = tempfile::tempdir().unwrap();
        let other_root = crate::store::init_cas_dir(other.path()).unwrap();
        let account = tempfile::tempdir().unwrap();
        let rollouts = account.path().join("sessions/2026/10/29");
        std::fs::create_dir_all(&rollouts).unwrap();
        let started = "2026-10-29T06:04:27Z";
        std::fs::write(rollouts.join("rollout-phase.jsonl"), format!("{}\n{}\n",
            serde_json::json!({"type":"session_meta","payload":{"cwd":session.metadata.project_dir,"originator":"codex_cli_rs","source":"cli"}}),
            serde_json::json!({"timestamp":started,"type":"response_item","payload":{"type":"function_call","call_id":"native-call","name":"exec_command","arguments":"{\"cmd\":\"private command\"}"}}),
        )).unwrap();
        let mut supervisor = Agent::new_with_role("codex-supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
        supervisor.factory_session = Some(session.name.clone());
        supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
        supervisor.metadata.insert("supervisor_account_dir".into(), account.path().to_string_lossy().into_owned());
        crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
        env.set("CAS_ROOT", other_root.to_str().unwrap());
        let selected = cas_root_for_session_with_fallback(&session, None).unwrap();
        let status = serde_json::to_value(build_status_json(&session, &selected, 20).unwrap()).unwrap();
        assert_eq!(status["supervisor_phase"]["kind"], "tool", "selected session must read its own registered native source: {status}");
        assert_eq!(status["supervisor_phase"]["lifecycle"]["started_at"], "2026-10-29T06:04:27+00:00");
        assert!(!status["supervisor_phase"].to_string().contains("private command"));
    }

    #[test]
    fn non_phase_session_routes_ignore_ambient_root_and_explicit_fallback() {
        use cas_store::NotificationPriority;
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_project, root, session) = fixture();
        BridgeServerHost::save_metadata(&session.metadata).unwrap();
        let other = tempfile::tempdir().unwrap();
        let other_root = crate::store::init_cas_dir(other.path()).unwrap();
        env.set("CAS_ROOT", other_root.to_str().unwrap());
        let queue = crate::store::open_supervisor_queue_store(&root).unwrap();
        let id = queue.notify("supervisor", "selected-only", "{}", NotificationPriority::Normal).unwrap();
        let cache = std::sync::Mutex::new(std::collections::HashMap::new());
        let request = |action: &str| {
            let path = format!("/v1/sessions/{}/{action}", session.name);
            let mut req = tiny_http::TestRequest::new().with_path(&path).into();
            let response = super::super::routes::handle_session_routes(
                &mut req, &path, "", None, Some(&other_root), &cache, 0,
            ).unwrap();
            assert_eq!(response.status_code().0, 200);
            serde_json::from_reader::<_, serde_json::Value>(response.into_reader()).unwrap()
        };
        assert_eq!(request("ping")["cas_root"], root.to_string_lossy().as_ref());
        assert_eq!(request("inbox/supervisor/pending_count")["pending_count"], 1);
        assert_eq!(request("inbox/supervisor/peek")["notifications"][0]["id"], id);
        assert_eq!(crate::store::open_supervisor_queue_store(&other_root).unwrap().pending_count("supervisor").unwrap(), 0);
        let mut missing = session.clone();
        missing.metadata.project_dir = None;
        assert_eq!(cas_root_for_session_with_fallback(&missing, Some(&other_root)).unwrap(), other_root);
        assert!(cas_root_for_session_with_fallback(&missing, None).is_err());
    }

    #[test]
    fn status_projects_selected_session_worker_from_worker_status_evidence() {
        use cas_store::AgentStore;
        use cas_types::{Agent, AgentRole, Task, TaskStatus};
        let mut home = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_project, root, mut session) = fixture();
        session.metadata.workers.clear();
        home.set("CAS_FACTORY_SESSION", "other-hub-session");
        let mut worker =
            Agent::new_with_role("worker-id".into(), "worker-a".into(), AgentRole::Worker);
        worker.factory_session = Some(session.name.clone());
        // A real exited PID yields the same deterministic verdict in the hub
        // and worker_status. A fresh registry heartbeat cannot hide death.
        worker.pid = Some(i32::MAX as u32);
        // Exercise the same registration consumer as the restricted Codex MCP
        // subprocess, then read the durable row through the status producer.
        home.set("CAS_FACTORY_WORKER_CLI", "codex");
        home.set("CAS_FACTORY_WORKER_MODEL", "gpt-6.1");
        home.set(cas_mux::gateway::TRANSPORT_ENV, "direct (gateway fallback: hub unreachable (ConnectionFailed))");
        BridgeServerHost::apply_factory_worker_metadata(&mut worker, None);
        crate::store::open_agent_store(&root)
            .unwrap()
            .register(&worker)
            .unwrap();
        let store = crate::store::open_task_store(&root).unwrap();
        let mut task = Task::new("cas-current".into(), "Current worker task".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.id.clone());
        store.add(&task).unwrap();
        let started = chrono::Utc::now() - chrono::Duration::minutes(42);
        let mut event = Event::new(
            cas_types::EventType::TaskStarted,
            cas_types::EventEntityType::Task,
            &task.id,
            "Raw details must not leak",
        );
        event.created_at = started;
        event.id = SqliteEventStore::open(&root)
            .unwrap()
            .record(&event)
            .unwrap();
        let status = serde_json::to_value(build_status_json(&session, &root, 20).unwrap()).unwrap();
        let projected = status["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|agent| agent["name"] == "worker-a")
            .expect("selected worker must be reported");
        assert_eq!(projected["current_task"], task.id);
        assert_eq!(projected["harness"], "codex");
        assert_eq!(projected["model"], "gpt-6.1");
        assert_eq!(projected["route"], serde_json::json!({"kind": "fallback", "reason": "hub unreachable (ConnectionFailed)"}));
        // A routed worker reports the route, never the hub address.
        assert_eq!(
            serde_json::to_value(super::super::types::WorkerRouteJson::from_transport(Some("gateway http://100.64.0.7:8317"))).unwrap(),
            serde_json::json!({"kind": "gateway"})
        );
        assert_eq!(projected["task_started_at"], started.to_rfc3339());
        assert_eq!(
            projected["recent_trail"],
            serde_json::json!([{"step":"started", "at": started.to_rfc3339(), "reference": format!("event:{}", event.id)}])
        );
        let expected = BridgeServerHost::worker_liveness_for_agent(
            &root,
            &worker,
            chrono::Utc::now(),
            300,
        );
        assert_eq!(projected["liveness"], expected.state.as_str());
        assert_eq!(projected["liveness"], "dead");
        home.remove("CAS_FACTORY_WORKER_MODEL");
        worker.metadata.remove("worker_model");
        BridgeServerHost::apply_factory_worker_metadata(&mut worker, None);
        crate::store::open_agent_store(&root).unwrap().update(&worker).unwrap();
        let status = build_status_json(&session, &root, 20).unwrap();
        let projected = status.agents.iter().find(|agent| agent.id == worker.id).unwrap();
        assert!(projected.model.is_none(), "an absent recipe must remain unreported");
    }

    #[test]
    fn executing_workers_current_task_agrees_with_the_same_status_payload() {
        use cas_types::{Agent, AgentRole, Task, TaskStatus};
        let _home = crate::test_env_guard::TestEnvGuard::temp_home();
        let (project, root, session) = fixture();
        let account = tempfile::tempdir().unwrap();
        let rollouts = account.path().join("sessions/2026/10/29");
        std::fs::create_dir_all(&rollouts).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        let native = [
            serde_json::json!({"type":"session_meta", "payload":{"id":"worker-native-session", "cwd":project.path(), "source":"cli", "originator":"codex_cli_rs"}}),
            serde_json::json!({"timestamp":now, "type":"event_msg", "payload":{"type":"task_started"}}),
        ];
        std::fs::write(rollouts.join("rollout-worker-native-session.jsonl"),
            native.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n") + "\n").unwrap();
        let mut worker = Agent::new_with_role("worker-native-session".into(), "worker-a".into(), AgentRole::Worker);
        worker.metadata.insert("worker_cli".into(), "codex".into());
        worker.metadata.insert("clone_path".into(), project.path().to_string_lossy().into_owned());
        worker.metadata.insert("worker_account_dir".into(), account.path().to_string_lossy().into_owned());
        worker.factory_session = Some(session.name.clone());
        crate::store::open_agent_store(&root).unwrap().register(&worker).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = Task::new("cas-current-executing".into(), "Current executing task".into());
        task.status = TaskStatus::InProgress;
        task.assignee = Some(worker.name.clone());
        tasks.add(&task).unwrap();
        // Both spellings decode to the supported domain status. The legacy
        // spelling exposes separate filtered/unfiltered read disagreement.
        let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        for stored_status in ["in_progress", "inprogress"] {
            db.execute("UPDATE tasks SET status = ?1 WHERE id = ?2", rusqlite::params![stored_status, task.id]).unwrap();
            let status = build_status_json(&session, &root, 20).unwrap();
            let reported = status.tasks_in_progress.iter().find(|row| row.id == task.id).unwrap();
            assert_eq!(reported.assignee.as_deref(), Some(worker.name.as_str()));
            let agent = status.agents.iter().find(|agent| agent.name == worker.name).unwrap();
            assert_eq!(agent.liveness.as_deref(), Some("executing"), "native turn evidence: {stored_status}");
            assert_eq!(agent.current_task.as_deref(), Some(task.id.as_str()), "same response: {stored_status}");
        }
    }

    #[test]
    fn staffing_reassignment_replaces_parked_work_after_registration_recycle() {
        use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};
        let _home = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_project, root, session) = fixture();
        let agents = crate::store::open_agent_store(&root).unwrap();
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut previous = Agent::new_with_role("old-worker".into(), "worker-a".into(), AgentRole::Worker);
        previous.factory_session = Some(session.name.clone());
        previous.status = AgentStatus::Shutdown;
        previous.last_heartbeat = chrono::Utc::now() - chrono::Duration::minutes(2);
        agents.register(&previous).unwrap();
        let mut current = previous.clone();
        current.id = "new-worker".into();
        current.status = AgentStatus::Active;
        current.last_heartbeat = chrono::Utc::now();
        agents.register(&current).unwrap();
        let mut parked = Task::new("cas-old-delivery".into(), "Previous delivery".into());
        parked.assignee = Some(current.name.clone());
        parked.status = TaskStatus::AwaitingMerge;
        tasks.add(&parked).unwrap();
        let mut next = Task::new("cas-next-assignment".into(), "New assignment".into());
        next.assignee = Some(current.name.clone());
        tasks.add(&next).unwrap();
        for owner in [&current.name, &current.id, &previous.id] {
            next.assignee = Some(owner.clone());
            for state in [TaskStatus::Open, TaskStatus::InProgress] {
                next.status = state;
                tasks.update(&next).unwrap();
                let status = build_status_json(&session, &root, 20).unwrap();
                let worker = status.agents.iter().find(|agent| agent.name == current.name).unwrap();
                assert_eq!(worker.current_task.as_deref(), Some(next.id.as_str()), "{owner} / {state}");
            }
        }
        // A fresher same-name registration in another factory is neither
        // this session's authoritative worker nor an ownership alias.
        let mut foreign = current.clone();
        foreign.id = "foreign-worker".into();
        foreign.factory_session = Some("other-session".into());
        foreign.last_heartbeat += chrono::Duration::seconds(1);
        agents.register(&foreign).unwrap();
        next.assignee = Some(foreign.id);
        tasks.update(&next).unwrap();
        let status = build_status_json(&session, &root, 20).unwrap();
        let worker = status.agents.iter().find(|agent| agent.name == current.name).unwrap();
        assert_eq!(worker.id, current.id);
        assert_eq!(worker.current_task.as_deref(), Some(parked.id.as_str()));
    }

    #[tokio::test]
    async fn team_trail_requires_recorded_delivery_and_current_approved_verdict() {
        use cas_store::DeliveryReason;
        let mut home = crate::test_env_guard::TestEnvGuard::temp_home();
        let (project, root, session) = fixture();
        let events = SqliteEventStore::open(&root).unwrap();
        let mut task = cas_types::Task::new("cas-trail".into(), "Trail".into());
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some("source-sha".into());
        assert!(worker_task_facts(&root, &events, Some(&task)).unwrap().1.is_empty());
        let mut start = Event::new(
            cas_types::EventType::TaskStarted, cas_types::EventEntityType::Task,
            &task.id, "Started",
        );
        start.created_at = chrono::Utc::now() - chrono::Duration::minutes(10);
        events.record(&start).unwrap();
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:trail".into(), target_branch: "main".into(),
        });
        let store = crate::store::open_verification_store(&root).unwrap();
        let mut verdict = cas_types::Verification::new("ver-old".into(), task.id.clone());
        verdict.created_at = start.created_at - chrono::Duration::minutes(1);
        store.add(&verdict).unwrap();
        let steps = |task: &cas_types::Task| {
            worker_task_facts(&root, &events, Some(task)).unwrap().1
                .into_iter().map(|mark| mark.step).collect::<Vec<_>>()
        };
        // Commit-time branch identity and merge-admission fields prove no push or CI.
        task.deliverables.green_merge_commit = Some("unrelated-merge".into());
        task.deliverables.merge_ci_admission = Some(cas_types::MergeCiAdmission::Green);
        assert_eq!(steps(&task), ["started"]);
        task.deliverables.published_delivery = Some(cas_types::PublishedDelivery {
            branch: "factory/worker".into(), commit: "source-sha".into(),
            work_target: task.deliverables.work_target.clone(),
            delivery_cycle: task.deliverables.delivery_cycle,
            observed_at: chrono::Utc::now(),
        });
        let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        let ci = |reason: DeliveryReason, sha: &str, at| {
            cas_store::record_delivery_reason_with_conn(&conn, &task.id, &reason,
                Some(sha), "supervisor", at).unwrap();
        };
        ci(DeliveryReason::CiGreen, "source-sha", start.created_at - chrono::Duration::seconds(1));
        ci(DeliveryReason::CiGreen, "previous-source", chrono::Utc::now());
        assert_eq!(steps(&task), ["started", "pushed"]);
        // Real production CiGreen names the source SHA and needs no synthetic merge_commit.
        ci(DeliveryReason::CiGreen, "source-sha", chrono::Utc::now());
        assert_eq!(steps(&task), ["started", "pushed", "ci_green"]);
        let marks = worker_task_facts(&root, &events, Some(&task)).unwrap().1;
        assert_eq!(marks.iter().find(|mark| mark.step == "ci_green").unwrap().reference, "source-sha");
        verdict.id = "ver-current".into();
        verdict.created_at = chrono::Utc::now();
        store.add(&verdict).unwrap();
        assert_eq!(steps(&task), ["started", "pushed", "ci_green", "verified"]);
        for change in ["branch", "sha", "cycle", "target", "time", "local_merge"] {
            let mut changed = task.clone();
            let proof = changed.deliverables.published_delivery.as_mut().unwrap();
            match change {
                "branch" => proof.branch = "factory/other".into(),
                "sha" => proof.commit = "older-sha".into(),
                "cycle" => proof.delivery_cycle += 1,
                "target" => proof.work_target.as_mut().unwrap().target_branch = "staging".into(),
                "time" => proof.observed_at = start.created_at - chrono::Duration::seconds(1),
                "local_merge" => changed.delivery_mode = cas_types::DeliveryMode::LocalMerge,
                _ => unreachable!(),
            }
            let actual = steps(&changed);
            assert!(!actual.contains(&"ci_green") && !actual.contains(&"pushed"), "{change}: {actual:?}");
        }
        for reason in [DeliveryReason::CiRed, DeliveryReason::CiPending] {
            ci(reason, "source-sha", chrono::Utc::now());
            assert_eq!(steps(&task), ["started", "pushed", "verified"]);
            ci(DeliveryReason::CiGreen, "source-sha", chrono::Utc::now());
            assert_eq!(steps(&task), ["started", "pushed", "ci_green", "verified"]);
        }
        // The same authoritative target policy serves park and Commander.
        let tasks = crate::store::open_task_store(&root).unwrap();
        tasks.add(&task).unwrap();
        let mut epic = cas_types::Task::new("cas-trail-epic".into(), "Train".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some("epic/live".into());
        epic.deliverables.work_target = task.deliverables.work_target.clone();
        tasks.add(&epic).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), epic.id,
            cas_types::DependencyType::ParentChild)).unwrap();
        let mut inherited = task.clone();
        inherited.deliverables.work_target = None;
        inherited.deliverables.published_delivery.as_mut().unwrap().work_target.as_mut()
            .unwrap().target_branch = "epic/live".into();
        assert!(steps(&inherited).contains(&"pushed"), "inherit the live epic lane, not its raw main target");
        let mut pinned = inherited.clone();
        pinned.deliverables.work_target_pinned = true;
        pinned.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:trail".into(), target_branch: "release/pinned".into(),
        });
        assert!(!steps(&pinned).contains(&"pushed"), "the epic receipt cannot attest an explicit pin");
        pinned.deliverables.published_delivery.as_mut().unwrap().work_target = pinned.deliverables.work_target.clone();
        assert!(steps(&pinned).contains(&"pushed"));
        task.deliverables.merge_commit = Some("merge-sha".into());
        verdict.status = cas_types::VerificationStatus::Rejected;
        store.update(&verdict).unwrap();
        assert_eq!(steps(&task), ["started", "pushed", "ci_green", "merged"]);

        // G-178 records green before holding the merge. Its automatic retry can
        // later see red with no intervening pending row: exercise the producer.
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git").current_dir(project.path())
                .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
                .args(args).output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["commit", "--allow-empty", "-qm", "base"]);
        git(&["checkout", "-qb", "factory/worker"]);
        std::fs::write(project.path().join("delivery.rs"), "fn delivery() {}\n").unwrap();
        git(&["add", "delivery.rs"]);
        git(&["commit", "-qm", "delivery"]);
        let sha = git(&["rev-parse", "HEAD"]);
        let origin = tempfile::tempdir().unwrap();
        git(&["init", "--bare", "-q", origin.path().to_str().unwrap()]);
        git(&["remote", "add", "origin", "https://github.com/acme/cas.git"]);
        git(&["config", &format!("url.{}.insteadOf", origin.path().display()), "https://github.com/acme/cas.git"]);
        git(&["push", "-q", "origin", "main", "factory/worker"]);
        let gh = project.path().join("gh-fixture");
        crate::test_paths::warm_stub(&gh, "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then echo '{\"nameWithOwner\":\"acme/cas\"}'; exit 0; fi\ncase \"$4\" in\n*/check-runs) echo '{\"check_runs\":[{\"name\":\"Fast Validation\",\"status\":\"completed\",\"conclusion\":\"failure\"}]}' ;;\n*) exit 97 ;;\nesac\n");
        home.set(crate::github_repo::GH_BIN_ENV, &gh);
        let mut supervisor = cas_types::Agent::new_with_role("trail-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
        supervisor.factory_session = Some(session.name.clone());
        crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
        task.deliverables.merge_commit = None;
        task.deliverables.factory_branch_anchor = Some(sha.clone());
        task.deliverables.published_delivery.as_mut().unwrap().commit = sha.clone();
        tasks.update(&task).unwrap();
        // A terminal reopen clears its anchor at the store boundary. This
        // fixture stays parked, and the retry must read the same delivery.
        task = tasks.get(&task.id).unwrap();
        assert_eq!(task.status, cas_types::TaskStatus::AwaitingMerge);
        assert_eq!(task.deliverables.factory_branch_anchor.as_deref(), Some(sha.as_str()));
        cas_store::note_delivery_reason(&root, &task.id, &DeliveryReason::CiGreen, Some(&sha), &supervisor.id);
        let request = crate::factory_ci_retry::Retry {
            task: task.id.clone(), worktree: "worker".into(), branch: "factory/worker".into(),
            sha: sha.clone(), ci_sha: sha.clone(), target: "main".into(), repo: project.path().into(),
            supervisor: supervisor.id, session: session.name.clone(), force: false, allow_trunk: false,
            cleanup: None, armed_at: Some(chrono::Utc::now()), ci_rerun: Vec::new(), fast_lane: false,
            gate_hold: Some("gate-head".into()), unparked: None, target_queue: None,
        };
        crate::factory_ci_retry::arm(&root, &request).unwrap();
        let armed = cas_store::delivery_reasons_for_task(&root, &task.id).unwrap();
        assert_eq!(armed.last().map(|row| (row.reason.as_str(), row.detail.as_deref())),
            Some(("held:G-178", Some("gate-head"))));
        assert_eq!(steps(&task), ["started", "pushed", "ci_green"]);
        crate::factory_ci_retry::retry_pending(&root, &session.name).await.unwrap();
        let reasons = cas_store::delivery_reasons_for_task(&root, &task.id).unwrap();
        assert_eq!(reasons.last().map(|row| (row.reason.as_str(), row.detail.as_deref())),
            Some(("ci_red", Some(sha.as_str()))), "persisted retry outcomes: {reasons:?}");
        assert_eq!(steps(&tasks.get(&task.id).unwrap()), ["started", "pushed"],
            "automatic red must revoke held green; persisted retry outcomes: {reasons:?}");
        assert!(!reasons.iter().any(|row| row.reason == "ci_pending" && row.detail.as_deref() == Some(sha.as_str())));
        assert!(crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap()
            .iter().any(|row| row.prompt.contains("CI completed red")));
        assert!(!crate::factory_ci_retry::is_armed(&root, &task.id));
    }

    /// cas-9d2a: with no focus, the selected supervisor's staffed epic is
    /// measured before idle history, and delivery verdicts come from Git
    /// ancestry. The delivery allowance is injected, so no assertion depends
    /// on the host's speed.
    #[test]
    fn status_measures_the_staffed_epic_before_history_and_projects_merges_cas_9d2a() {
        use cas_store::AgentStore;
        use cas_types::{Dependency, DependencyType, Task, TaskStatus, TaskType};
        type EpicStatusOptions = <BridgeServerHost as BridgeServerTestHooks>::EpicStatusOptions;
        let mut home = crate::test_env_guard::TestEnvGuard::temp_home();
        let (project, root, session) = fixture();
        let git = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .args(args)
                .current_dir(project.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["commit", "--allow-empty", "-m", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        // The closed release's local branch was deleted after merge; only
        // origin/historical remains, as on prowl.
        git(&["update-ref", "refs/remotes/origin/historical", &base]);
        git(&["commit", "--allow-empty", "-m", "landed"]);
        let landed = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-b", "factory/pending"]);
        git(&["commit", "--allow-empty", "-m", "pending"]);
        let pending = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "main"]);
        let agents = crate::store::open_agent_store(&root).unwrap();
        for (id, name, role) in [
            ("supervisor-id", "supervisor", cas_types::AgentRole::Supervisor),
            ("worker-id", "worker-a", cas_types::AgentRole::Worker),
        ] {
            let mut agent = cas_types::Agent::new_with_role(id.into(), name.into(), role);
            agent.factory_session = Some(session.name.clone());
            agents.register(&agent).unwrap();
        }
        let store = crate::store::open_task_store(&root).unwrap();
        let add = |task: Task, epic: &str| {
            store.add(&task).unwrap();
            store.add_dependency(&Dependency {
                from_id: task.id.clone(), to_id: epic.into(),
                dep_type: DependencyType::ParentChild, created_at: chrono::Utc::now(), created_by: None,
            }).unwrap();
        };
        // An idle epic of the same supervisor outranks the release in the
        // project catalog (priority 0 against the default), yet only the
        // release has staffed work.
        let mut history = Task::new("cas-history".into(), "Old release".into());
        history.task_type = TaskType::Epic;
        history.priority = cas_types::Priority(0);
        history.branch = Some("historical".into());
        history.epic_verification_owner = Some("supervisor-id".into());
        store.add(&history).unwrap();
        let mut old_delivery = Task::new("cas-history-delivery".into(), "Old delivery".into());
        old_delivery.status = TaskStatus::AwaitingMerge;
        old_delivery.deliverables.factory_branch_anchor = Some(base.clone());
        add(old_delivery, &history.id);
        let mut epic = Task::new("cas-epic".into(), "Epic".into());
        epic.task_type = TaskType::Epic;
        epic.branch = Some("main".into());
        epic.epic_verification_owner = Some("supervisor-id".into());
        store.add(&epic).unwrap();
        for (id, status, assignee, anchor, merge_commit) in [
            ("cas-landed", TaskStatus::AwaitingMerge, None, Some(&landed), Some(&landed)),
            ("cas-pending", TaskStatus::AwaitingMerge, None, Some(&pending), None),
            ("cas-active", TaskStatus::InProgress, Some("worker-id"), None, None),
            ("cas-open", TaskStatus::Open, Some("fresh-worker"), None, None),
            ("cas-cancel", TaskStatus::Cancelled, None, None, None),
        ] {
            let mut child = Task::new(id.into(), id.into());
            child.status = status;
            child.assignee = assignee.map(str::to_string);
            child.deliverables.factory_branch_anchor = anchor.cloned();
            child.deliverables.merge_commit = merge_commit.cloned();
            add(child, &epic.id);
        }
        let trace = project.path().join("status-git.trace");
        home.set("GIT_TRACE", &trace);
        let allowance = DeliveryBudget {
            total: std::time::Duration::from_secs(3600),
            per_epic: std::time::Duration::from_secs(3600),
        };
        // Each refresh returns its status, the first delivery proof it ran
        // and every git command it started.
        let refresh = || {
            std::fs::write(&trace, "").unwrap();
            let status = serde_json::to_value(
                build_status_json_within(&session, &root, 20, allowance).unwrap(),
            ).unwrap();
            let gits: Vec<String> = std::fs::read_to_string(&trace).unwrap().lines()
                .filter(|line| line.contains("built-in: git "))
                .map(str::to_string)
                .collect();
            let first_read = gits.iter().find(|line| line.contains("rev-list")).cloned();
            (status, first_read, gits)
        };
        let measure = || {
            BridgeServerHost::forget_commit_facts();
            let (status, first_read, _) = refresh();
            (status, first_read.expect("status must collect real Git delivery evidence"))
        };
        let (status, first_read) = measure();
        assert!(status["focused_epic"].is_null());
        assert!(first_read.contains(&pending), "the staffed epic precedes history: {first_read}");
        let task = |status: &serde_json::Value, id: &str| status["tasks_in_progress"].as_array().unwrap()
            .iter().find(|task| task["id"] == id).unwrap().clone();
        assert_eq!(task(&status, "cas-landed")["delivery_state"], "merged", "{status:#}");
        assert!(task(&status, "cas-pending").get("delivery_state").is_none());
        assert!(status["tasks_ready"].as_array().unwrap().iter().all(|task| task.get("delivery_state").is_none()));
        let epic_row = |status: &serde_json::Value| status["epics"].as_array().unwrap()
            .iter().find(|item| item["id"] == epic.id).unwrap().clone();
        let row = epic_row(&status);
        assert_eq!(row["progress"]["total"], 4);
        assert_eq!(row["progress"]["merged"], 1);
        assert_eq!(row["progress"]["merges_per_hour"], 1);
        assert!(chrono::DateTime::parse_from_rfc3339(row["progress"]["last_merged_at"].as_str().unwrap()).is_ok());
        // cas-9b99: every epic carries the TUI's open / in-progress / merged split.
        assert_eq!(row["counts"], serde_json::json!({"open": 1, "in_progress": 3, "merged": 0}));
        // The hub refreshes status every few seconds. Over unchanged refs a
        // minute of refreshes asks git nothing.
        for _ in 0..12 {
            let (steady, _, gits) = refresh();
            assert_eq!(epic_row(&steady)["progress"], row["progress"]);
            assert_eq!(task(&steady, "cas-landed")["delivery_state"], "merged");
            assert!(gits.is_empty(), "{gits:#?}");
        }
        // cas-c5fa: the release keeps priority after its last active worker parks.
        let mut active = store.get("cas-active").unwrap();
        active.status = TaskStatus::AwaitingMerge;
        store.update(&active).unwrap();
        let (parked, first_read) = measure();
        assert!(first_read.contains(&pending), "parked staffing keeps its place ahead of history: {first_read}");
        assert_eq!(task(&parked, "cas-landed")["delivery_state"], "merged", "{parked:#}");
        // Read-only live verdicts cannot authorize a close-gate decision.
        let gate = BridgeServerHost::collect_epic_branch_statuses_with_options(
            &store.get_subtasks(&epic.id).unwrap(),
            "main",
            project.path(),
            EpicStatusOptions { offset: 0, limit: None, summary: false, budget: std::time::Duration::ZERO },
        );
        assert!(gate.statuses.is_empty(), "projection proofs must stay out of the close cache");
        // A moved delivery target must invalidate completed live proofs.
        git(&["update-ref", "refs/heads/main", &base]);
        let (moved, _) = measure();
        let moved_row = epic_row(&moved);
        let progress = &moved_row["progress"];
        assert_eq!(progress["total"], 4);
        assert_eq!(progress["merged"], 0, "moved refs must not reuse a live merge verdict");
        assert!(progress["last_merged_at"].is_null());
    }

    /// cas-9b08: status names the session's pinned epic (null when
    /// unpinned), so Commander can state it as focus_epic's precondition.
    #[test]
    fn status_reports_the_pinned_epic_or_null_cas_9b08() {
        let _home = crate::test_env_guard::TestEnvGuard::temp_home();
        let parent = std::env::temp_dir().canonicalize().unwrap();
        let project = tempfile::tempdir_in(parent).unwrap();
        let cas_root = crate::store::init_cas_dir(project.path()).unwrap();
        let name = "factory-focus-9b08";
        let metadata = BridgeServerHost::create_metadata(
            name,
            std::process::id(),
            "supervisor",
            &[],
            None,
            Some(project.path().to_str().unwrap()),
            None,
        );
        let path = BridgeServerHost::metadata_path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(&metadata).unwrap()).unwrap();
        let session = SessionInfo {
            name: name.to_string(),
            metadata,
            is_running: true,
            socket_exists: false,
        };

        // The status catalog contains all project epics, including foreign and
        // terminal ones. Preserve ownership so Commander can scope honestly.
        let mut supervisor = cas_types::Agent::new_with_role(
            "supervisor-registration".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some(name.into());
        crate::store::open_agent_store(&cas_root).unwrap().register(&supervisor).unwrap();
        let store = crate::store::open_task_store(&cas_root).unwrap();
        for (id, state, owner, verifier) in [
            (
                "cas-owned",
                cas_types::TaskStatus::InProgress,
                Some("supervisor"),
                None,
            ),
            (
                "cas-foreign",
                cas_types::TaskStatus::Open,
                Some("other"),
                None,
            ),
            (
                "cas-closed",
                cas_types::TaskStatus::Closed,
                None,
                Some("supervisor"),
            ),
        ] {
            let mut epic = cas_types::Task::new(id.into(), id.into());
            epic.task_type = cas_types::TaskType::Epic;
            epic.status = state;
            epic.assignee = owner.map(str::to_string);
            epic.epic_verification_owner = verifier.map(str::to_string);
            store.add(&epic).unwrap();
        }
        let status_json =
            || serde_json::to_value(build_status_json(&session, &cas_root, 20).unwrap()).unwrap();
        let status = status_json();
        assert!(status.get("release_scope").is_none());
        assert_eq!(status["agents"].as_array().unwrap().iter()
            .find(|agent| agent["name"] == "supervisor").unwrap()["current_task"], "cas-owned");
        let epics = status["epics"].as_array().unwrap();
        assert_eq!(epics.len(), 3);
        for (id, state, owner, verifier) in [
            ("cas-owned", "inprogress", Some("supervisor"), None),
            ("cas-foreign", "open", Some("other"), None),
            ("cas-closed", "closed", None, Some("supervisor")),
        ] {
            let epic = epics.iter().find(|epic| epic["id"] == id).unwrap();
            assert_eq!(epic["status"], state);
            assert_eq!(epic["assignee"].as_str(), owner);
            assert_eq!(epic["epic_verification_owner"].as_str(), verifier);
        }
        assert!(
            status
                .get("focused_epic")
                .is_some_and(serde_json::Value::is_null),
            "{status}"
        );

        BridgeServerHost::persist_session_metadata_pinned_epic_id_at(
            &path,
            Some("cas-epic-9b08"),
        )
        .unwrap();
        assert_eq!(status_json()["focused_epic"], "cas-epic-9b08");

        // cas-cb94: every status read shares the project's one task store.
        let first = status_task_store(&cas_root).unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &first,
            &status_task_store(&cas_root).unwrap()
        ));
        let mut finished = store.get("cas-owned").unwrap();
        finished.status = cas_types::TaskStatus::Closed;
        store.update(&finished).unwrap();
        assert!(status_json()["agents"].as_array().unwrap().iter()
            .find(|agent| agent["name"] == "supervisor").unwrap()["current_task"].is_null());
    }
}
