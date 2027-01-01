//! QA output is independent of native process/turn liveness. Read only on a
//! worker-status request or the existing director snapshot/delivery jobs.
use crate::qa_ledger::Application;
use cas_types::{TaskStatus, TaskType};
use chrono::{DateTime, Utc};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

/// What `worker_status` observes of a worker.
pub enum WorkerActivity {
    AwaitingFirstPrompt,
    Executing,
    WaitingForInput,
    Stalled,
    /// It looks stalled, but this process has no earlier CPU sample to tell a
    /// long silent command from a stall.
    Unconfirmed,
}

pub trait WalkHooks {
    fn session_scope(&self, session: &str) -> (Option<String>, Option<HashSet<String>>);
    fn worker_activity(
        &self,
        root: &Path,
        agent: &cas_types::Agent,
        now: DateTime<Utc>,
        stall_secs: i64,
    ) -> WorkerActivity;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Advisory {
    pub key: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub lines: Vec<String>,
    pub advisories: Vec<Advisory>,
}
impl Report {
    pub fn render(&self) -> String {
        self.lines
            .iter()
            .cloned()
            .chain(self.advisories.iter().map(|a| a.text.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A task whose worker walks a live build: the `qa`, `qa-pass` or `qa-walk` label.
pub fn is_qa_walk_task(task: &cas_types::Task) -> bool {
    task.labels.iter().any(|label| matches!(label.as_str(), "qa" | "qa-pass" | "qa-walk"))
}

/// Failure is uncertainty, never an empty/healthy roster. Callers surface it.
pub fn read(
    cas_dir: &Path,
    session: Option<&str>,
    now: DateTime<Utc>,
) -> anyhow::Result<Report> {
    let Some(session) = session else {
        return Ok(Report::default());
    };
    let tasks = crate::store::open_task_store_cached(cas_dir)?;
    if !tasks
        .list(Some(TaskStatus::InProgress))?
        .iter()
        .any(is_qa_walk_task)
    {
        return Ok(Report::default());
    }
    let config = crate::config::Config::load(cas_dir)?;
    let project = crate::cloud::resolve_canonical_id(cas_dir);
    let data = cas_factory::DirectorData::load_with_stores_for_project(
        cas_dir,
        None,
        false,
        None,
        project.as_deref(),
    )?;
    let agents = crate::store::open_agent_store(cas_dir)?.list(None)?;
    let (focus, held) = Application.session_scope(session);
    let candidates: Vec<_> = data
        .ready_tasks
        .iter()
        .chain(&data.in_progress_tasks)
        .filter(|task| task.task_type != TaskType::Epic)
        .map(|task| tasks.get(&task.id))
        .collect::<Result<_, _>>()?;
    let qa_ids: HashSet<_> = candidates
        .iter()
        .filter(|task| is_qa_walk_task(task))
        .map(|task| task.id.clone())
        .collect();
    let workers: Vec<_> = data
        .agents
        .iter()
        .filter(|summary| {
            agents.iter().any(|agent| {
                agent.id == summary.id
                    && agent.is_alive()
                    && agent.role == cas_types::AgentRole::Worker
                    && agent.visible_to_factory_session(Some(session))
            })
        })
        .collect();
    let mut report = Report::default();
    let base =
        crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let root = crate::config::project_factory_artifacts_root(cas_dir, &base);
    for task in data
        .in_progress_tasks
        .iter()
        .filter(|task| task.status == TaskStatus::InProgress && qa_ids.contains(&task.id))
    {
        let Some(worker) = workers.iter().find(|agent| {
            cas_types::task_assignee_matches(task.assignee.as_deref(), &agent.id, &agent.name)
        }) else {
            continue;
        };
        let dir = root.join(&task.id);
        let Some(dir) = crate::config::canonical_factory_task_artifact_dir(&base, &dir) else {
            report.lines.push(format!(
                "QA output: {} / {}: ledger unavailable",
                worker.name, task.id
            ));
            continue;
        };
        let files = ledgers(&dir);
        if files.is_empty() {
            report.lines.push(format!(
                "QA output: {} / {}: ledger unavailable",
                worker.name, task.id
            ));
        }
        for file in files {
            let name = file
                .strip_prefix(&dir)
                .unwrap_or(&file)
                .display()
                .to_string();
            match progress(&file, now) {
                // gate[W-10 watchdog]: QA walk output flat (qa-flat)
                Some((stamp, age)) if age >= config.factory().stall_threshold_secs as i64 => {
                    let advisory = Advisory {
                        key: format!("qa-flat:{}:{name}:{stamp}", task.id),
                        text: format!("QA output flat: {} / {} / {name}: no recorded result for {age}s (threshold {}s). Native execution liveness is separate; inspect the walk or split independent surfaces.", worker.name, task.id, config.factory().stall_threshold_secs),
                    };
                    if held.as_ref().is_none_or(|held| held.contains(&worker.name) || held.contains(&worker.id)) {
                        report.lines.push(advisory.text);
                    } else { report.advisories.push(advisory); }
                }
                Some((_, age)) => report.lines.push(format!("QA output: {} / {} / {name}: last recorded result {age}s ago", worker.name, task.id)),
                None => report.lines.push(format!("QA output: {} / {} / {name}: progress unknown (missing, legacy or invalid progress_at)", worker.name, task.id)),
            }
        }
    }
    let unfinished: Vec<_> = data
        .ready_tasks
        .iter()
        .chain(&data.in_progress_tasks)
        .filter(|task| qa_ids.contains(&task.id) && task.status != TaskStatus::AwaitingMerge)
        .collect();
    let scoped: Vec<_> = unfinished
        .iter()
        .copied()
        .filter(|task| {
            focus
                .as_deref()
                .is_some_and(|id| task.epic.as_deref() == Some(id))
        })
        .collect();
    let active_worker = match scoped.as_slice() {
        [task] if task.status == TaskStatus::InProgress => workers.iter().find(|worker| {
            cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name)
        }),
        _ => None,
    };
    let idle = held.as_ref().filter(|held| active_worker.is_some_and(|worker|
        !held.contains(&worker.name) && !held.contains(&worker.id)))
        .and_then(|held| workers.iter().find(|worker| {
        !held.contains(&worker.name) && !held.contains(&worker.id)
            && worker.pending_messages == 0 && !worker.qa_reviewer_between_rounds
            && crate::store::open_prompt_queue_store(cas_dir).ok().is_some_and(|queue|
                queue.peek_for_targets(&[&worker.name, &worker.id], Some(session), 1).is_ok_and(|rows| rows.is_empty()))
            && worker.current_task.is_none() && worker.active_lease.is_none()
            && !data.ready_tasks.iter().chain(&data.in_progress_tasks).any(|task|
                cas_types::task_assignee_matches(task.assignee.as_deref(), &worker.id, &worker.name))
            && agents.iter().find(|agent| agent.id == worker.id).is_some_and(|agent| {
                matches!(Application.worker_activity(cas_dir, agent, now,
                    cas_factory::agent_stall_threshold_secs(agent, config.factory().stall_threshold_secs as i64)),
                    WorkerActivity::WaitingForInput | WorkerActivity::AwaitingFirstPrompt)
            })
    }));
    // gate[W-11 watchdog]: QA walk critical-path split hint (qa-split)
    if let ([task], Some(idle)) = (scoped.as_slice(), idle) {
        report.advisories.push(Advisory {
            key: format!("qa-split:{}:{}", task.id, idle.name),
            text: format!("QA critical path: only {} remains; {} is idle. Consider splitting independent surfaces or cases onto that worker with separate personas, profiles and ledgers; keep dependent steps together.", task.id, idle.name),
        });
    }
    Ok(report)
}

// Bounded, task-owned discovery only. Do not follow symlinks or external_ref.
pub fn ledgers(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0)];
    let mut budget = 256;
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 || found.len() == 32 {
                return found;
            }
            budget -= 1;
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if path
                .canonicalize()
                .ok()
                .is_none_or(|path| !path.starts_with(root))
            {
                continue;
            }
            if kind.is_dir() && depth < 3 {
                pending.push((path, depth + 1));
            } else if kind.is_file()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("LEDGER.md")
            {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

pub fn progress(file: &Path, now: DateTime<Utc>) -> Option<(String, i64)> {
    let metadata = std::fs::symlink_metadata(file).ok()?;
    if !metadata.is_file() || metadata.len() > 128 * 1024 {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(file)
        .ok()?
        .take(128 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > 128 * 1024 {
        return None;
    }
    let mut stamps = text
        .lines()
        .filter_map(|line| line.strip_prefix("progress_at: "));
    let stamp = stamps.next()?;
    if stamps.next().is_some() {
        return None;
    }
    let at = DateTime::parse_from_rfc3339(stamp)
        .ok()?
        .with_timezone(&Utc);
    let age = (now - at).num_seconds();
    (at <= now).then(|| (stamp.to_string(), age))
}
