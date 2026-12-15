use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use cas_runtime::git_evidence::normalize_external_target_branch;
use cas_store::TaskStore;
use cas_types::{Task, TaskType};

use crate::factory_build_routing::Application;

pub(crate) trait LaneRepository {
    fn repo_answers_to(&self, repo: &Path, selector: &str) -> bool;
    fn default_branch(&self, repo: &Path) -> Option<String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PinnedTarget {
    Live,
    Retarget { lane: String, reason: String },
    Refuse { lane: String, reason: String },
}

fn pinned_lane(
    store: &dyn TaskStore,
    task: &Task,
    owners: &mut HashMap<String, Option<bool>>,
) -> Option<(String, bool)> {
    let declared = task.deliverables.work_target.as_ref()?;
    let lane = normalize_external_target_branch(&declared.target_branch).to_string();
    let retired = *owners.entry(lane.clone()).or_insert_with(|| {
        store.epic_for_branch(&lane).ok()?.map(|epic| epic.is_terminal())
    });
    (lane.starts_with("epic/") || retired.is_some()).then_some((lane, retired == Some(true)))
}

fn tips(repo: &Path, branches: &[&str]) -> HashMap<String, Vec<String>> {
    let refs = |branch: &str| [format!("refs/remotes/origin/{branch}"), format!("refs/heads/{branch}")];
    let Ok(output) = crate::bounded_process::Command::new("git")
        .args(["for-each-ref", "--format=%(refname) %(objectname)"])
        .args(branches.iter().flat_map(|branch| refs(*branch)))
        .current_dir(repo)
        .output()
    else {
        return HashMap::new();
    };
    let listed: HashMap<String, String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(reference, sha)| (reference.to_string(), sha.to_string()))
        .collect();
    branches
        .iter()
        .map(|branch| {
            let shas: Vec<String> = refs(*branch).iter().filter_map(|reference| listed.get(reference).cloned()).collect();
            (branch.to_string(), shas)
        })
        .filter(|(_, shas)| !shas.is_empty())
        .collect()
}

fn divergence(repo: &Path, tip: &str, trunk_tip: &str) -> Option<(usize, usize)> {
    type Answers = HashMap<(PathBuf, String, String), (usize, usize)>;
    static ANSWERS: OnceLock<Mutex<Answers>> = OnceLock::new();
    let answers = ANSWERS.get_or_init(Default::default);
    let key = (repo.to_path_buf(), tip.to_string(), trunk_tip.to_string());
    if let Some(answer) = answers.lock().unwrap_or_else(|poison| poison.into_inner()).get(&key) {
        return Some(*answer);
    }
    let output = crate::bounded_process::Command::new("git")
        .args(["rev-list", "--left-right", "--count", &format!("{tip}...{trunk_tip}")])
        .current_dir(repo)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut counts = text.split_whitespace().map(str::parse::<usize>);
    let answer = (counts.next()?.ok()?, counts.next()?.ok()?);
    let mut answers = answers.lock().unwrap_or_else(|poison| poison.into_inner());
    if answers.len() >= 4096 {
        answers.clear();
    }
    answers.insert(key, answer);
    Some(answer)
}

fn verdict(
    repo: &Path,
    lane: String,
    retired: bool,
    tips: &HashMap<String, Vec<String>>,
    trunk: &str,
) -> PinnedTarget {
    let Some(lane_tips) = tips.get(&lane) else {
        return PinnedTarget::Retarget { lane, reason: "no longer exists".into() };
    };
    if !retired {
        return PinnedTarget::Live;
    }
    let merged = tips.get(trunk).and_then(|trunk_tips| trunk_tips.first()).is_some_and(|trunk_tip| {
        let counts: Vec<_> = lane_tips.iter().filter_map(|tip| divergence(repo, tip, trunk_tip)).collect();
        counts.len() == lane_tips.len() && counts.iter().all(|(ahead, _)| *ahead == 0)
    });
    if merged {
        PinnedTarget::Retarget { lane, reason: format!("is retired and {trunk} holds all of its work") }
    } else {
        PinnedTarget::Refuse { lane, reason: "is retired".into() }
    }
}

pub(crate) fn classify(
    store: &dyn TaskStore,
    repo: &Path,
    task: &Task,
    trunk: &str,
) -> PinnedTarget {
    match pinned_lane(store, task, &mut HashMap::new()) {
        Some((lane, retired)) if lane != trunk => {
            let refs = tips(repo, &[lane.as_str(), trunk]);
            verdict(repo, lane, retired, &refs, trunk)
        }
        _ => PinnedTarget::Live,
    }
}

fn retarget_blocker(task: &Task) -> Option<&'static str> {
    let delivery = &task.deliverables;
    if task.task_type == TaskType::Epic {
        Some("Epics require a manual target change")
    } else if delivery.factory_branch_start.is_some()
        || delivery.parked_branch.is_some()
        || delivery.factory_branch_anchor.is_some()
    {
        Some("Tasks with a recorded delivery require a manual target change")
    } else {
        None
    }
}

pub(crate) fn retarget(
    store: &dyn TaskStore,
    current: &Task,
    lane: &str,
    reason: &str,
    trunk: &str,
) -> Result<Option<String>, String> {
    if retarget_blocker(current).is_some() {
        return Ok(None);
    }
    let mut task = current.clone();
    let previous = task.deliverables.work_target.clone();
    let Some(target) = task.deliverables.work_target.as_mut() else { return Ok(None) };
    target.target_branch = trunk.to_string();
    task.deliverables.record_prior_work_target(previous.as_ref());
    task.deliverables.work_target_pinned = true;
    let now = chrono::Utc::now();
    let note = format!(
        "[{}] DECISION: staffing retargeted {} from {lane} to {trunk}: {lane} {reason} (cas-3798).",
        now.format("%Y-%m-%d %H:%M"),
        task.id,
    );
    if !task.notes.is_empty() {
        task.notes.push_str("\n\n");
    }
    task.notes.push_str(&note);
    task.updated_at = now;
    store
        .update_if_current(&task, current)
        .map_err(|error| format!("SPAWN_TARGET_STALE: task {} could not be retargeted to {trunk}: {error}", task.id))?;
    Ok(Some(note))
}

pub(crate) fn unstaffable<'a>(
    cas_root: &Path,
    store: &dyn TaskStore,
    tasks: impl IntoIterator<Item = &'a Task>,
) -> BTreeMap<String, String> {
    let repo = cas_root.parent().unwrap_or(cas_root);
    let mut owners = HashMap::new();
    let mut local: HashMap<String, bool> = HashMap::new();
    let candidates: Vec<(&Task, String, bool)> = tasks
        .into_iter()
        .filter_map(|task| {
            let (lane, retired) = pinned_lane(store, task, &mut owners)?;
            let selector = &task.deliverables.work_target.as_ref()?.repo_selector;
            let in_repo = *local
                .entry(selector.clone())
                .or_insert_with(|| Application.repo_answers_to(repo, selector));
            in_repo.then_some((task, lane, retired))
        })
        .collect();
    if candidates.is_empty() {
        return BTreeMap::new();
    }
    let Some(trunk) = crate::config::Config::configured_epic_base_branch(repo)
        .or_else(|| Application.default_branch(repo))
    else {
        return BTreeMap::new();
    };
    let mut branches: Vec<&str> = candidates.iter().map(|(_, lane, _)| lane.as_str()).collect();
    branches.push(trunk.as_str());
    branches.sort_unstable();
    branches.dedup();
    let refs = tips(repo, &branches);
    candidates
        .into_iter()
        .filter(|(_, lane, _)| *lane != trunk)
        .filter_map(|(task, lane, retired)| {
            let why = match verdict(repo, lane, retired, &refs, &trunk) {
                PinnedTarget::Refuse { lane, reason } => format!("{lane} {reason}"),
                PinnedTarget::Retarget { lane, reason } => {
                    let blocker = retarget_blocker(task)?;
                    format!("{lane} {reason}. {blocker}")
                }
                PinnedTarget::Live => return None,
            };
            Some((task.id.clone(), why))
        })
        .collect()
}

pub(crate) fn gate_unstaffable(cas_root: &Path, data: &mut cas_factory::DirectorData) {
    let Ok(store) = crate::store::open_task_store_cached(cas_root) else { return };
    let mut lanes: HashMap<String, bool> = HashMap::new();
    let tasks: Vec<Task> = data
        .ready_tasks
        .iter()
        .filter(|task| {
            let Some(lane) = task.branch.as_deref().map(normalize_external_target_branch) else { return false };
            *lanes.entry(lane.to_string()).or_insert_with(|| {
                lane.starts_with("epic/") || store.epic_for_branch(lane).ok().flatten().is_some()
            })
        })
        .filter_map(|task| store.get(&task.id).ok())
        .collect();
    data.start_gated_task_ids
        .extend(unstaffable(cas_root, store.as_ref(), &tasks).into_keys());
}
