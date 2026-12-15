//! Epic-scoped staffing pauses for repeated stakeholder defect reports.
//!
//! Reports are Bug tasks labelled `stakeholder-reported`, priority P0/P1.
//! Their creation time is the report time, including subsequently closed bugs.
//! A pause latches until an operator records a reasoned lift; existing reports
//! are acknowledged by that lift and only newer reports can trigger again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use cas_types::{DependencyType, Task, TaskType};
use chrono::{DateTime, Duration, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

const STATE_FILE: &str = "epic-design-reviews.json";
const LIFTS_FILE: &str = "operator/epic-design-review-lifts.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pause {
    triggered_at: DateTime<Utc>,
    reports: Vec<String>,
    count: usize,
    window_hours: u32,
}

impl Pause {
    fn message(&self, epic: &str) -> String {
        format!(
            "Epic {epic}: staffing paused for a design review against the plan.\nTrigger: {} stakeholder-reported P0/P1 bugs within {} hours: {}.\nOperator: cas factory design-review-lift {epic} --reason '<review outcome>'",
            self.count,
            self.window_hours,
            self.reports.join(", "),
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Lift {
    at: DateTime<Utc>,
    reason: String,
}

fn read_map<T: serde::de::DeserializeOwned>(path: &Path) -> Result<BTreeMap<String, T>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("Invalid {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_map<T: Serialize>(path: &Path, state: &BTreeMap<String, T>) -> Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .context("Design review state needs a parent")?;
    std::fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(&serde_json::to_vec_pretty(state)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn lock(root: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("epic-design-reviews.lock"))?;
    file.lock_exclusive()?;
    Ok(file)
}

struct Graph {
    tasks: HashMap<String, Task>,
    parents: HashMap<String, Vec<String>>,
}

impl Graph {
    fn load(store: &dyn cas_store::TaskStore, task_id: &str) -> Result<Self> {
        // Read only this task's ancestors and their subtrees. An unrelated
        // malformed backlog row must not stop another epic's staffing.
        let mut graph = Self {
            tasks: HashMap::new(),
            parents: HashMap::new(),
        };
        let mut pending = vec![task_id.to_string()];
        while let Some(id) = pending.pop() {
            if graph.tasks.contains_key(&id) {
                continue;
            }
            let task = store.get(&id).map_err(|error| anyhow::anyhow!(
                "task_id {id} could not be read (no such task, or task store unavailable): {error}"))?;
            let parents: Vec<_> = store
                .get_dependencies(&id)?
                .into_iter()
                .filter(|edge| edge.dep_type == DependencyType::ParentChild)
                .map(|edge| edge.to_id)
                .collect();
            pending.extend(parents.iter().cloned());
            graph.parents.insert(id.clone(), parents);
            graph.tasks.insert(id, task);
        }
        pending = graph
            .tasks
            .values()
            .filter(|task| task.task_type == TaskType::Epic)
            .map(|task| task.id.clone())
            .collect();
        let mut expanded = HashSet::new();
        while let Some(parent) = pending.pop() {
            if !expanded.insert(parent.clone()) {
                continue;
            }
            for child in store.get_subtasks(&parent)? {
                let parents = graph.parents.entry(child.id.clone()).or_default();
                if !parents.contains(&parent) {
                    parents.push(parent.clone());
                }
                pending.push(child.id.clone());
                graph.tasks.insert(child.id.clone(), child);
            }
        }
        Ok(graph)
    }

    fn epics(&self, id: &str) -> HashSet<String> {
        let mut pending = vec![id.to_string()];
        let mut seen = HashSet::new();
        let mut epics = HashSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if self
                .tasks
                .get(&id)
                .is_some_and(|task| task.task_type == TaskType::Epic)
            {
                epics.insert(id.clone());
            }
            pending.extend(self.parents.get(&id).into_iter().flatten().cloned());
        }
        epics
    }
}

/// Persist triggers on the mutation that supplies the Nth report. Admission
/// repeats this evaluation to cover sync/imports and already-queued spawns.
/// Returning a pause is not a failed report creation: the report must survive.
fn refresh_at(root: &Path, task_id: &str, now: DateTime<Utc>) -> Result<Option<(String, Pause)>> {
    let _lock = lock(root)?;
    let config = crate::config::Config::load(root)?.factory();
    ensure!(
        (1..=1000).contains(&config.design_review_bug_threshold),
        "factory.design_review_bug_threshold must be between 1 and 1000"
    );
    ensure!(
        (1..=8760).contains(&config.design_review_window_hours),
        "factory.design_review_window_hours must be between 1 and 8760"
    );
    let store = crate::store::open_task_store(root)?;
    let graph = Graph::load(store.as_ref(), task_id)?;
    ensure!(
        graph.tasks.contains_key(task_id),
        "Task {task_id} not found while checking epic design review"
    );
    let mut epics: Vec<_> = graph.epics(task_id).into_iter().collect();
    epics.sort();
    if epics.is_empty() {
        return Ok(None);
    }
    let mut state: BTreeMap<String, Pause> = read_map(&root.join(STATE_FILE))?;
    let lifts: BTreeMap<String, Lift> = read_map(&root.join(LIFTS_FILE))?;
    let mut first = None;
    for epic in epics {
        let lifted_at = lifts.get(&epic).map(|lift| lift.at);
        let active = state
            .get(&epic)
            .filter(|pause| lifted_at.is_none_or(|at| pause.triggered_at > at))
            .cloned();
        let pause = match active {
            Some(pause) => Some(pause),
            None => {
                let cutoff = now - Duration::hours(i64::from(config.design_review_window_hours));
                let mut reports: Vec<_> = graph
                    .tasks
                    .values()
                    .filter(|task| {
                        task.task_type == TaskType::Bug
                            && (0..=1).contains(&task.priority.0)
                            && task
                                .labels
                                .iter()
                                .any(|label| label == "stakeholder-reported")
                            && task.created_at >= cutoff
                            && task.created_at <= now
                            && lifted_at.is_none_or(|at| task.created_at > at)
                            && graph.epics(&task.id).contains(&epic)
                    })
                    .map(|task| task.id.clone())
                    .collect();
                reports.sort();
                if reports.len() >= config.design_review_bug_threshold as usize {
                    let pause = Pause {
                        triggered_at: now,
                        count: reports.len(),
                        reports,
                        window_hours: config.design_review_window_hours,
                    };
                    state.insert(epic.clone(), pause.clone());
                    write_map(&root.join(STATE_FILE), &state)?;
                    store.append_note(
                        &epic,
                        &format!(
                            "[{}] DESIGN REVIEW: {}",
                            now.format("%Y-%m-%d %H:%M"),
                            pause.message(&epic)
                        ),
                    )?;
                    Some(pause)
                } else {
                    None
                }
            }
        };
        if let Some(pause) = pause {
            notify_supervisor(
                root,
                graph.tasks.get(&epic).context("Missing epic")?,
                &pause,
            )?;
            if first.is_none() {
                first = Some((epic, pause));
            }
        }
    }
    Ok(first)
}

fn notify_supervisor(root: &Path, epic: &Task, pause: &Pause) -> Result<()> {
    let agents = crate::store::open_agent_store(root)?.list(None)?;
    let owner = epic.epic_verification_owner.as_deref();
    let owner_resolved = agents.iter().any(|agent| {
        owner.is_some_and(|owner| {
            owner == agent.id
                || owner == agent.name
                || Some(owner) == agent.cc_session_id.as_deref()
        })
    });
    let queue = crate::store::open_prompt_queue_store(root)?;
    for supervisor in agents.iter().filter(|agent| {
        agent.role == cas_types::AgentRole::Supervisor
            && agent.is_alive()
            && (!owner_resolved
                || owner.is_some_and(|owner| {
                    owner == agent.id
                        || owner == agent.name
                        || Some(owner) == agent.cc_session_id.as_deref()
                }))
    }) {
        queue.enqueue_idempotent(
            "epic-design-review",
            &supervisor.name,
            &pause.message(&epic.id),
            supervisor.factory_session.as_deref(),
            Some("Epic staffing paused: design review required"),
            Some(cas_store::NotificationPriority::High),
            &format!(
                "epic-design-review:{}:{}:{}",
                epic.id,
                pause.triggered_at.to_rfc3339(),
                supervisor.id
            ),
            Some(&cas_store::QueueOrigin::Daemon),
        )?;
    }
    let _ = cas_factory::notify_daemon(root);
    Ok(())
}

pub fn observe(root: &Path, task_id: &str) -> Result<()> {
    refresh_at(root, task_id, Utc::now()).map(|_| ())
}

// gate[G-06 start]: Epic design-review staffing pause
pub fn ensure_staffing_allowed(root: &Path, task_id: &str) -> Result<()> {
    if let Some((epic, pause)) = refresh_at(root, task_id, Utc::now())? {
        anyhow::bail!(crate::gates::tag("G-06", pause.message(&epic)));
    }
    Ok(())
}

/// Lift `epic_id`'s pause as the operator at their own terminal. The lift
/// lives under operator/ so neither generic task patches nor agent shell
/// writes can clear a pause, and this check keeps any other caller from
/// writing one.
pub fn lift(root: &Path, epic_id: &str, reason: &str) -> Result<()> {
    use crate::config::operator_policy::{InvocationContext, operator_action_refusal};
    if let Some(refusal) = operator_action_refusal(
        "Lifting an epic design review pause",
        "run `cas factory design-review-lift` yourself from your own terminal",
        &InvocationContext::from_process(),
    ) {
        anyhow::bail!(crate::gates::tag("H-41", refusal));
    }
    record_lift(root, epic_id, reason, Utc::now())
}

/// Write a lift without the operator check; [`lift`] is the only production
/// caller.
fn record_lift(root: &Path, epic_id: &str, reason: &str, now: DateTime<Utc>) -> Result<()> {
    ensure!(
        !reason.trim().is_empty(),
        "--reason must explain the design review outcome and why staffing can resume"
    );
    let _lock = lock(root)?;
    let store = crate::store::open_task_store(root)?;
    ensure!(
        store.get(epic_id)?.task_type == TaskType::Epic,
        "{epic_id} is not an epic"
    );
    let state: BTreeMap<String, Pause> = read_map(&root.join(STATE_FILE))?;
    let mut lifts: BTreeMap<String, Lift> = read_map(&root.join(LIFTS_FILE))?;
    let pause = state
        .get(epic_id)
        .context("Epic has no design review pause to lift")?;
    ensure!(
        lifts
            .get(epic_id)
            .is_none_or(|lift| pause.triggered_at > lift.at),
        "Epic design review pause is already lifted"
    );
    store.append_note(
        epic_id,
        &format!(
            "[{}] DECISION operator lifted epic design review pause: {}",
            now.format("%Y-%m-%d %H:%M"),
            reason.trim()
        ),
    )?;
    lifts.insert(
        epic_id.to_string(),
        Lift {
            at: now,
            reason: reason.trim().to_string(),
        },
    );
    write_map(&root.join(LIFTS_FILE), &lifts)
}

/// Seams for the `cas` application's tests (`cas-cli/src/delivery_app_tests`):
/// the stored pause state and the clock-injected evaluation and lift. Never
/// built into a release.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::collections::BTreeMap;
    use std::path::Path;

    use anyhow::Result;
    use chrono::{DateTime, Utc};

    /// The pause state file under the `.cas` directory.
    pub const STATE_FILE: &str = super::STATE_FILE;

    /// A latched pause as [`STATE_FILE`] stores it.
    #[derive(Clone, Debug, serde::Deserialize)]
    pub struct Pause {
        pub reports: Vec<String>,
    }

    /// One state map; a missing file is empty.
    pub fn read_map<T: serde::de::DeserializeOwned>(path: &Path) -> Result<BTreeMap<String, T>> {
        super::read_map(path)
    }

    /// Evaluate `task_id`'s epic at `now`: the epic and its latched pause.
    pub fn refresh_at(root: &Path, task_id: &str, now: DateTime<Utc>) -> Result<Option<(String, Pause)>> {
        Ok(super::refresh_at(root, task_id, now)?
            .map(|(epic, pause)| (epic, Pause { reports: pause.reports })))
    }

    /// Record a lift at `now` without the operator check.
    pub fn record_lift(root: &Path, epic_id: &str, reason: &str, now: DateTime<Utc>) -> Result<()> {
        super::record_lift(root, epic_id, reason, now)
    }
}
