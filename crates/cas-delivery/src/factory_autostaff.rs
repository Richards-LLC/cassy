//! Daemon autostaff (cas-0098b): the factory daemon keeps up to
//! `factory.autostaff.max_workers` fresh workers busy on an operator-approved
//! slice of the ready queue, without asking the supervisor.
//!
//! The policy is configuration the operator approved once; the daemon carries
//! it out. A pass runs when the daemon's director snapshot changes (a task
//! closes, is assigned or appears; a worker registers or dies), never on a
//! timer. Each spawn goes through `spawn_workers` with operator authority, so
//! every spawn guard still applies. The state file
//! (`.cas/factory-autostaff/<session>.json`) records the tasks this session
//! staffed, worker-count change points and the last morning report.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Local, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};

use crate::config::AutostaffConfig;
use crate::factory_wire::protocol::{OperatorReplyPayload, OperatorTurnKind};
use crate::host::Application;

pub trait AutostaffHooks {
    /// One pass's spawner for `session`: each call spawns a worker with
    /// operator authority. Only [`staff_pass`] holds a [`PolicyPass`], after
    /// the operator's policy chose the tasks and found free slots.
    fn spawner(&self, pass: &PolicyPass, root: &Path, session: &str) -> Box<dyn WorkerSpawner>;
}

/// Proof that [`staff_pass`] applied the autostaff policy and capacity
/// checks. Its field is private, so no other module or crate can make one.
pub struct PolicyPass(());

/// Spawns autostaffed workers; [`AutostaffHooks::spawner`] returns one per pass.
pub trait WorkerSpawner {
    /// Spawn one worker for a `spawn_workers` request; `Err` is the refusal.
    fn spawn_worker(
        &self, request: serde_json::Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + '_>>;
}

/// The brief every autostaffed worker reads before task start.
pub(crate) const SPAWN_BRIEF: &str = "Autostaffed by the factory daemon under the operator's standing policy. \
Reproduce on main first; if it is already fixed, block the task citing the fixing commit. \
Make the smallest fix at the source, add one test through the real path, \
add a changelog.d fragment, run the affected tests once on the final commit, then park.";

/// Spawns still booting count against the cap for this long.
const IN_FLIGHT_WINDOW_MINUTES: i64 = 30;
/// Refused spawns tried per pass before waiting for the next change.
const MAX_REFUSALS_PER_PASS: usize = 3;
const SAMPLE_RETENTION_HOURS: i64 = 48;
const MORNING_HOUR: u32 = 7;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct State {
    /// Task id -> when this session auto-staffed it. A task is staffed once.
    #[serde(default)]
    pub staffed: BTreeMap<String, DateTime<Utc>>,
    /// Live-worker count change points, oldest first.
    #[serde(default)]
    pub samples: Vec<(DateTime<Utc>, usize)>,
    #[serde(default)]
    pub last_report: Option<NaiveDate>,
}

fn state_path(cas_root: &Path, session: &str) -> PathBuf {
    let safe: String = session
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    cas_root.join("factory-autostaff").join(format!("{safe}.json"))
}

fn load_state(cas_root: &Path, session: &str) -> State {
    std::fs::read(state_path(cas_root, session))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_state(cas_root: &Path, session: &str, state: &State) {
    let path = state_path(cas_root, session);
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| serde_json::to_vec_pretty(state).map_err(std::io::Error::other))
        .and_then(|body| std::fs::write(&path, body));
    if let Err(error) = written {
        tracing::warn!(%error, path = %path.display(), "autostaff state not saved");
    }
}

impl State {
    pub fn sample(&mut self, now: DateTime<Utc>, live: usize) {
        if self.samples.last().map(|(_, count)| *count) != Some(live) {
            self.samples.push((now, live));
        }
        // Keep the last point before the cutoff: it is the count in force there.
        let cutoff = now - Duration::hours(SAMPLE_RETENTION_HOURS);
        let keep_from = self.samples.iter().rposition(|(at, _)| *at <= cutoff).unwrap_or(0);
        self.samples.drain(..keep_from);
    }

    /// Time-weighted average live workers over `[since, now]`.
    fn average_live(&self, since: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
        let span = (now - since).num_seconds();
        if span <= 0 {
            return self.samples.last().map_or(0.0, |(_, count)| *count as f64);
        }
        let mut weighted = 0i64;
        for (index, (at, count)) in self.samples.iter().enumerate() {
            let end = self.samples.get(index + 1).map_or(now, |(next, _)| *next).min(now);
            let start = (*at).max(since);
            if end > start {
                weighted += (end - start).num_seconds() * *count as i64;
            }
        }
        weighted as f64 / span as f64
    }
}

/// Why a ready task is not auto-staffed, or `None` when it is eligible.
pub fn ineligible(
    task: &cas_types::Task,
    policy: &AutostaffConfig,
    default_repo: Option<&str>,
) -> Option<&'static str> {
    use cas_types::{TaskStatus, TaskType};
    if task.status != TaskStatus::Open {
        return Some("not open");
    }
    if task.assignee.is_some() {
        return Some("assigned");
    }
    if task.priority.0 > i32::from(policy.max_priority) {
        return Some("priority below policy");
    }
    if matches!(task.task_type, TaskType::Epic | TaskType::Gate | TaskType::Spike)
        || (policy.bugs_only && task.task_type != TaskType::Bug)
    {
        return Some("task type not staffed");
    }
    if task.deliverables.work_target.as_ref().map(|target| target.target_branch.as_str())
        != Some(policy.target.as_str())
    {
        return Some("target branch outside policy");
    }
    if policy.require_github_issue
        && crate::github_issue_attach::parse_issue_refs(
            &crate::github_issue_attach::task_brief_text(task),
            default_repo,
        )
        .is_empty()
    {
        return Some("cites no GitHub issue");
    }
    None
}

/// One staffing decision, also traced with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Spawned { task_id: String },
    Refused { task_id: String, reason: String },
    Full { live: usize, booting: usize, cap: usize },
}

/// One autostaff pass: fill free slots with the highest-priority eligible
/// tasks. Returns the decisions taken; empty when disabled or held. Capacity
/// is counted at the real clock, so no caller can age booting spawns out of
/// the cap.
pub async fn staff_pass(cas_root: &Path, session: &str) -> Vec<Decision> {
    let now = Utc::now();
    let config = crate::config::Config::load(cas_root).unwrap_or_default();
    let policy = config.factory().autostaff;
    if !policy.enabled || cas_store::project_hold::is_held(cas_root) {
        return Vec::new();
    }
    let (Ok(agents), Ok(tasks), Ok(queue)) = (
        crate::store::open_agent_store(cas_root),
        crate::store::open_task_store(cas_root),
        crate::store::open_spawn_queue_store(cas_root),
    ) else {
        tracing::warn!(session, "autostaff: stores unavailable; pass skipped");
        return Vec::new();
    };
    let live = agents
        .list(None)
        .unwrap_or_default()
        .iter()
        .filter(|agent| {
            agent.factory_session.as_deref() == Some(session)
                && cas_runtime::agent_liveness::is_live_factory_worker(agent)
        })
        .count();
    let booting: Vec<_> = queue
        .recent_spawn_lifecycle(session, 100)
        .unwrap_or_default()
        .into_iter()
        .filter(|row| {
            !row.state.is_terminal()
                && now - row.created_at < Duration::minutes(IN_FLIGHT_WINDOW_MINUTES)
        })
        .collect();
    let mut state = load_state(cas_root, session);
    state.sample(now, live);
    let free = policy.max_workers.saturating_sub(live + booting.len());
    let mut decisions = Vec::new();
    if free == 0 {
        tracing::info!(session, live, booting = booting.len(), cap = policy.max_workers,
            "autostaff: no free slot");
        decisions.push(Decision::Full { live, booting: booting.len(), cap: policy.max_workers });
        save_state(cas_root, session, &state);
        return decisions;
    }
    let default_repo = crate::github_issue_attach::default_repo_for(cas_root);
    let project_scope = cas_repo_facts::project_scope::ProjectScope::current(cas_root);
    let active_leases = agents.list_active_leases().unwrap_or_default();
    let leases_by_task: std::collections::HashMap<&str, &cas_types::TaskLease> = active_leases
        .iter()
        .map(|lease| (lease.task_id.as_str(), lease))
        .collect();
    let mut candidates: Vec<_> = crate::ready_tasks::list_ready_tasks(cas_root, tasks.as_ref())
        .map(|(staffable, _)| staffable)
        .unwrap_or_default()
        .into_iter()
        .filter(|task| {
            let reason = if !project_scope.shows(task) {
                Some("foreign project")
            } else if !cas_types::task_is_claimable_by(
                task,
                leases_by_task.get(task.id.as_str()).copied(),
                None,
                None,
                now,
            ) {
                Some("assigned or leased")
            } else if crate::decision_wait::awaits_decision(
                task,
                tasks.get_parent_epic(&task.id).ok().flatten().as_ref(),
            ) {
                Some("awaiting decision")
            } else if state.staffed.contains_key(&task.id) {
                Some("already auto-staffed this session")
            } else if booting.iter().any(|row| row.task_id.as_deref() == Some(task.id.as_str())) {
                Some("spawn already booting")
            } else {
                ineligible(task, &policy, default_repo.as_deref())
            };
            if let Some(reason) = reason {
                tracing::debug!(session, task_id = %task.id, reason, "autostaff: skipped");
            }
            reason.is_none()
        })
        .collect();
    candidates.sort_by(|left, right| {
        left.priority
            .cmp(&right.priority)
            .then_with(|| left.created_at.cmp(&right.created_at))
            .then_with(|| left.id.cmp(&right.id))
    });

    let spawn = Application.spawner(&PolicyPass(()), cas_root, session);
    let mut spawned = 0;
    let mut refused = 0;
    for task in candidates {
        if spawned == free || refused == MAX_REFUSALS_PER_PASS {
            break;
        }
        let mut request = serde_json::json!({
            "action": "spawn_workers", "task_id": task.id, "isolate": true,
            "spawn_brief": SPAWN_BRIEF,
        });
        for (key, value) in [("cli", &policy.cli), ("model", &policy.model), ("effort", &policy.effort)] {
            if !value.is_empty() {
                request[key] = serde_json::json!(value);
            }
        }
        match spawn.spawn_worker(request).await {
            Ok(()) => {
                spawned += 1;
                state.staffed.insert(task.id.clone(), now);
                tracing::info!(session, task_id = %task.id, priority = task.priority.0,
                    "autostaff: spawned a worker under the operator policy");
                notify_supervisor(cas_root, session, &task, live + booting.len() + spawned, policy.max_workers);
                decisions.push(Decision::Spawned { task_id: task.id.clone() });
            }
            Err(reason) => {
                refused += 1;
                tracing::warn!(session, task_id = %task.id, %reason, "autostaff: spawn refused");
                decisions.push(Decision::Refused { task_id: task.id.clone(), reason });
            }
        }
    }
    save_state(cas_root, session, &state);
    decisions
}

/// One non-waking receipt per auto-spawn, so the supervisor sees it on its
/// next turn without being woken.
fn notify_supervisor(cas_root: &Path, session: &str, task: &cas_types::Task, used: usize, cap: usize) {
    let body = format!(
        "{}\nAutostaff spawned a fresh worker on {} (P{}): {}. Slots {used}/{cap}. No action needed.",
        crate::supervisor_message_wakes::QUIET,
        task.id,
        task.priority.0,
        task.title
    );
    let summary = format!("Autostaff: worker spawned on {}", task.id);
    let queued = crate::store::open_prompt_queue_store(cas_root).and_then(|queue| {
        queue
            .enqueue_idempotent(
                "autostaff",
                "supervisor",
                &body,
                Some(session),
                Some(&summary),
                Some(cas_store::NotificationPriority::Normal),
                &format!("autostaff:{session}:{}", task.id),
                Some(&cas_store::QueueOrigin::Daemon),
            )
            .map_err(Into::into)
    });
    if let Err(error) = queued {
        tracing::warn!(%error, task_id = %task.id, "autostaff: supervisor receipt not queued");
    }
}

/// Counts the morning line needs from GitHub since a moment; `None` = unknown.
pub trait GithubCounts {
    fn merged_prs(&self, since: DateTime<Utc>) -> Option<u64>;
    fn closed_issues(&self, since: DateTime<Utc>) -> Option<u64>;
}

/// `gh` search with the daemon's credentials against the project repo.
pub(crate) struct GhCounts(pub Option<String>);

impl GhCounts {
    fn count(&self, filter: &str, since: DateTime<Utc>) -> Option<u64> {
        let repo = self.0.as_deref()?;
        let query = format!("repo:{repo} {filter}:>={}", since.format("%Y-%m-%dT%H:%M:%SZ"));
        crate::github_issue_attach::GhIssueSource::default()
            .search_count(&query)
            .map_err(|error| tracing::warn!(%error, "autostaff: morning count unavailable"))
            .ok()
    }
}

impl GithubCounts for GhCounts {
    fn merged_prs(&self, since: DateTime<Utc>) -> Option<u64> {
        self.count("is:pr is:merged merged", since)
    }
    fn closed_issues(&self, since: DateTime<Utc>) -> Option<u64> {
        self.count("is:issue is:closed closed", since)
    }
}

/// The four numbers of the morning line.
#[derive(Debug, Clone, PartialEq)]
pub struct MorningReport {
    pub since: DateTime<Utc>,
    pub average_live: f64,
    pub cap: usize,
    pub merged_prs: Option<u64>,
    pub closed_issues: Option<u64>,
    pub auto_spawns: usize,
}

impl std::fmt::Display for MorningReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let unknown = |count: Option<u64>| count.map_or_else(|| "?".to_string(), |count| count.to_string());
        write!(
            f,
            "Since {}: {:.1}/{} workers busy on average, {} PRs merged, {} GitHub issues closed, {} auto-spawns.",
            self.since.with_timezone(&Local).format("%-I:%M %p"),
            self.average_live,
            self.cap,
            unknown(self.merged_prs),
            unknown(self.closed_issues),
            self.auto_spawns,
        )
    }
}

/// At or after 7 AM local, once per local day: one line to the operator with
/// average live workers vs cap since the operator was last active, PRs merged,
/// GitHub issues closed and auto-spawns. Returns the report when written.
pub(crate) fn morning_report(
    cas_root: &Path,
    session: &str,
    now: DateTime<Utc>,
    github: &dyn GithubCounts,
) -> Option<MorningReport> {
    let policy = crate::config::Config::load(cas_root).unwrap_or_default().factory().autostaff;
    let local = now.with_timezone(&Local);
    if !policy.enabled || local.hour() < MORNING_HOUR {
        return None;
    }
    let mut state = load_state(cas_root, session);
    if state.last_report == Some(local.date_naive()) {
        return None;
    }
    let queue = crate::store::open_prompt_queue_store(cas_root).ok()?;
    let since = queue
        .last_operator_activity_at(session)
        .ok()
        .flatten()
        .filter(|at| *at < now)
        .or_else(|| state.samples.first().map(|(at, _)| *at))
        .unwrap_or(now - Duration::hours(12));
    let report = MorningReport {
        since,
        average_live: state.average_live(since, now),
        cap: policy.max_workers,
        merged_prs: github.merged_prs(since),
        closed_issues: github.closed_issues(since),
        auto_spawns: state.staffed.values().filter(|at| **at >= since).count(),
    };
    let payload = serde_json::to_string(&OperatorReplyPayload {
        answered_ids: Vec::new(),
        schema_version: 2,
        reply_to: None,
        message: report.to_string(),
        summary: "Autostaff morning report".to_string(),
        device_id: "*".to_string(),
        operator_label: None,
        kind: OperatorTurnKind::Status,
        options: Vec::new(),
        attachments: Vec::new(),
        reply_to_session: None,
        task_id: None,
    })
    .ok()?;
    let dedupe = format!("autostaff-morning:{session}:{}", local.date_naive());
    if let Err(error) = queue.record_operator_turn(&cas_store::OperatorTurn {
        source: "autostaff",
        target: "operator",
        prompt: &payload,
        factory_session: Some(session),
        metadata: cas_store::OperatorTurnMetadata {
            summary: Some("Autostaff morning report"),
            priority: Some(cas_store::NotificationPriority::Normal),
            origin: Some(&cas_store::QueueOrigin::Daemon),
            kind: Some("status"),
            dedupe_key: Some(&dedupe),
            ..Default::default()
        },
    }) {
        tracing::warn!(%error, "autostaff: morning report not recorded");
        return None;
    }
    state.last_report = Some(local.date_naive());
    save_state(cas_root, session, &state);
    Some(report)
}

/// `save_state` for the `cas` application's tests, which seed a session's
/// autostaff state before a pass.
#[cfg(any(test, feature = "test-support"))]
pub fn save_state_for_test(cas_root: &Path, session: &str, state: &State) {
    save_state(cas_root, session, state);
}

/// `morning_report` with stand-in GitHub counts, for the `cas`
/// application's tests.
#[cfg(any(test, feature = "test-support"))]
pub fn morning_report_with(
    cas_root: &Path,
    session: &str,
    now: DateTime<Utc>,
    github: &dyn GithubCounts,
) -> Option<MorningReport> {
    morning_report(cas_root, session, now, github)
}

/// The daemon's change detector: a pass runs only when the director snapshot
/// that decides staffing changed since the last pass.
#[derive(Debug, Default)]
pub struct Trigger {
    fingerprint: Option<u64>,
    report_checked: Option<NaiveDate>,
}

impl Trigger {
    /// Whether this snapshot differs from the last one seen.
    pub fn changed(&mut self, data: &cas_factory::DirectorData) -> bool {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for task in data.ready_tasks.iter().chain(&data.in_progress_tasks) {
            (&task.id, task.status.to_string(), &task.assignee).hash(&mut hasher);
        }
        for agent in &data.agents {
            (&agent.id, format!("{:?}", agent.status)).hash(&mut hasher);
        }
        let fingerprint = Some(hasher.finish());
        let changed = self.fingerprint != fingerprint;
        self.fingerprint = fingerprint;
        changed
    }

    /// Whether the morning report is due for a check today (local time).
    pub fn report_due(&mut self, now: DateTime<Utc>) -> bool {
        let local = now.with_timezone(&Local);
        if local.hour() < MORNING_HOUR || self.report_checked == Some(local.date_naive()) {
            return false;
        }
        self.report_checked = Some(local.date_naive());
        true
    }
}

/// The daemon job: an autostaff pass and/or the morning report, off the loop.
pub fn run_job(cas_root: &Path, session: &str, staff: bool, report: bool) {
    let now = Utc::now();
    if staff {
        match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => {
                runtime.block_on(staff_pass(cas_root, session));
            }
            Err(error) => tracing::warn!(%error, "autostaff: runtime unavailable; pass skipped"),
        }
    }
    if report {
        let repo = crate::github_issue_attach::default_repo_for(cas_root);
        morning_report(cas_root, session, now, &GhCounts(repo));
    }
}
