//! cas-244b8b12: which open tasks can start now beside the running ones.
//!
//! On 2026-12-22 seven deliveries stood in a row behind "one moving delivery
//! at a time". Three of them shared no file with the running one or with each
//! other, and nobody compared the lists. This compares them, for the turn
//! state, the idle wake and the answer to a new start link.
//!
//! It only advises: it never spawns, refuses or removes a link.
//!
//! A task's files are the paths its title, description, design and proof
//! targets name that exist in the repository; running and parked work adds
//! what its branch changed. A task with none is "files unknown": it is never
//! said to share no file with another, so its start links stand.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::account_registry::RootAccountHost;
use crate::backlog_hygiene::TaskWorkflowHooks;
use crate::types::{DependencyType, Task, TaskStatus, TaskType};

/// The most tasks, and the most waits, one answer names.
pub const NAMED: usize = 3;

/// What `dep_add` answers when the two tasks of a new start link name no
/// common file.
pub const NO_SHARED_FILES: &str = "these share no files and can run side by side";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Advice {
    /// Tasks that can start now, best first. `false`: files unknown.
    pub start: Vec<(String, bool)>,
    /// `(task, the task it waits for, why)`.
    pub waits: Vec<(String, String, String)>,
}

impl Advice {
    /// `cas-a, cas-b (files unknown)`.
    pub fn names(&self) -> String {
        self.start
            .iter()
            .map(|(id, known)| if *known { id.clone() } else { format!("{id} (files unknown)") })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The offer and up to [`NAMED`] waits, those behind an offered task first.
    pub fn sentence(&self) -> String {
        let offered = |on: &String| self.start.iter().any(|(id, _)| id == on);
        let (behind_offer, behind_other): (Vec<_>, Vec<_>) =
            self.waits.iter().partition(|(_, on, _)| offered(on));
        let waits: String = behind_offer
            .into_iter()
            .chain(behind_other)
            .take(NAMED)
            .map(|(task, on, why)| format!(" {task} waits for {on}: {why}."))
            .collect();
        format!("Can start now, side by side: {}.{waits}", self.names())
    }
}

/// cas-979c: a ready task that waits on a decision, not on a worker: its notes
/// leave a blocker or a hold unresolved, or its epic is parked (blocked or
/// labelled backlog). Structured fields only: a title never decides.
pub fn awaits_decision(task: &Task, container: Option<&Task>) -> bool {
    RootAccountHost.notes_await_decision(&task.notes)
        || container.is_some_and(|epic| {
            epic.status == TaskStatus::Blocked || epic.labels.iter().any(|label| label == "backlog")
        })
}

/// The note that records why `to` must finish before the noted task starts.
/// A start link with one is never questioned.
pub fn link_reason_note(to: &str, reason: &str) -> String {
    format!(
        "[{}] 🔗 START AFTER {to}: {}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        reason.trim()
    )
}

fn link_has_reason(from: &Task, to: &str) -> bool {
    from.notes.contains(&format!("🔗 START AFTER {to}:"))
}

/// The repository files and directories a task's text names.
pub fn named_files(repo: &Path, task: &Task) -> BTreeSet<String> {
    crate::qa_impact::named_paths(&crate::qa_impact::scope_text(task))
        .into_iter()
        .map(|word| word.trim_end_matches(['.', '/', ')', ',', ';', ':', '`', '\'', '"']))
        .filter(|word| {
            !word.is_empty()
                && !word.starts_with(['/', '~'])
                && !word.split('/').any(|part| part == "..")
                && repo.join(word).exists()
        })
        .map(str::to_owned)
        .collect()
}

/// A path both sets hold, or a directory in one that holds a path in the other.
fn shared<'a>(left: &'a BTreeSet<String>, right: &BTreeSet<String>) -> Option<&'a str> {
    let inside = |path: &str, directory: &str| {
        path.strip_prefix(directory).is_some_and(|rest| rest.starts_with('/'))
    };
    left.iter()
        .find(|a| right.iter().any(|b| a == &b || inside(a, b) || inside(b, a)))
        .map(String::as_str)
}

/// What each live branch changed since it left its target, in one git read.
/// A branch git cannot read contributes nothing.
fn branch_files(repo: &Path, live: &[&Task]) -> BTreeMap<String, BTreeSet<String>> {
    let mut branches = BTreeSet::new();
    let mut bases = BTreeSet::new();
    for task in live {
        let Some(start) = task.deliverables.factory_branch_start.as_ref() else { continue };
        branches.insert(start.branch.clone());
        bases.insert(start.base_sha.clone());
        bases.insert(start.work_target.target_branch.clone());
        bases.insert(format!("origin/{}", start.work_target.target_branch));
    }
    let mut files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    if branches.is_empty() {
        return files;
    }
    let mut args = vec!["log", "--ignore-missing", "--source", "--no-merges", "--name-only", "--format=%x01%S"];
    args.extend(branches.iter().map(String::as_str));
    args.push("--not");
    args.extend(bases.iter().map(String::as_str));
    let Ok(log) = crate::qa_impact::io::git(repo, &args) else { return files };
    let mut branch = None;
    for line in log.lines().filter(|line| !line.is_empty()) {
        match line.strip_prefix('\u{1}') {
            Some(source) => branch = Some(source.to_owned()),
            None => {
                if let Some(branch) = &branch {
                    files.entry(branch.clone()).or_default().insert(line.to_owned());
                }
            }
        }
    }
    files
}

/// Decide which of `tasks` can start now. `tasks` holds every unfinished
/// task; `slots` is the free worker slots; `held` leaves out a task that waits
/// on a decision, given its epic.
///
/// A task is offered when it is open and unassigned, needs no open task's
/// result, and shares no file with running or parked work or with a task
/// offered before it. A start link with no stated reason does not keep it
/// back when both ends' files are known and none is shared.
pub fn advise(
    repo: &Path,
    store: &dyn cas_store::TaskStore,
    tasks: &[Task],
    focus: Option<&str>,
    slots: usize,
    held: &dyn Fn(&Task, Option<&Task>) -> bool,
) -> anyhow::Result<Advice> {
    if slots == 0 {
        return Ok(Advice::default());
    }
    let unfinished: BTreeMap<&str, &Task> =
        tasks.iter().filter(|task| !task.is_terminal()).map(|task| (task.id.as_str(), task)).collect();
    let work = |task: &&Task| !matches!(task.task_type, TaskType::Epic | TaskType::Gate);
    let is_live = |task: &Task| {
        task.assignee.is_some() || matches!(task.status, TaskStatus::InProgress | TaskStatus::AwaitingMerge)
    };
    let live: Vec<&Task> = unfinished.values().copied().filter(work).filter(|task| is_live(task)).collect();
    let mut waiting = Vec::new();
    for task in unfinished.values().copied().filter(work).filter(|task| {
        task.status == TaskStatus::Open
            && !is_live(task)
            && !task.labels.iter().any(|label| label == cas_store::FIXY_DRAFT_HOLD)
    }) {
        let links = store.get_dependencies(&task.id)?;
        let epic = links.iter().find(|link| link.dep_type == DependencyType::ParentChild).map(|link| link.to_id.as_str());
        if held(task, epic.and_then(|id| unfinished.get(id).copied())) {
            continue;
        }
        let after: Vec<&str> = links
            .iter()
            .filter(|link| link.dep_type == DependencyType::RequiresStart)
            .filter_map(|link| unfinished.get_key_value(link.to_id.as_str()).map(|(id, _)| *id))
            .collect();
        waiting.push((epic != focus || focus.is_none(), task, after));
    }
    if waiting.is_empty() {
        return Ok(Advice::default());
    }
    waiting.sort_by(|(a_other, a, _), (b_other, b, _)| {
        (a_other, a.priority.0, a.created_at, &a.id).cmp(&(b_other, b.priority.0, b.created_at, &b.id))
    });
    // A `blocks` link or an unresolved cross-project dependency: the task
    // needs a result that does not exist yet.
    let needs: BTreeMap<String, Option<String>> = store
        .list_blocked()?
        .into_iter()
        .map(|(task, blockers)| (task.id, blockers.into_iter().next().map(|blocker| blocker.id)))
        .collect();

    let changed = branch_files(repo, &live);
    let mut known: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut files = |task: &Task| -> BTreeSet<String> {
        known
            .entry(unfinished.get_key_value(task.id.as_str()).map_or("", |(id, _)| *id))
            .or_insert_with(|| {
                let mut files = named_files(repo, task);
                if let Some(start) = task.deliverables.factory_branch_start.as_ref().filter(|_| is_live(task)) {
                    files.extend(changed.get(&start.branch).into_iter().flatten().cloned());
                }
                files
            })
            .clone()
    };
    let live: Vec<(&str, BTreeSet<String>)> = live.iter().map(|task| (task.id.as_str(), files(task))).collect();

    let mut advice = Advice::default();
    let mut offered: Vec<(&str, BTreeSet<String>)> = Vec::new();
    let room = slots.min(NAMED);
    for (_, task, after) in &waiting {
        let own = files(task);
        let wait = if let Some(need) = needs.get(&task.id) {
            need.clone().map(|on| (on, "needs its result".to_owned()))
        } else if let Some(on) = after.iter().find(|on| link_has_reason(task, on)) {
            Some(((*on).to_owned(), "the start link gives a reason".to_owned()))
        } else if own.is_empty() {
            after.first().map(|on| ((*on).to_owned(), "files unknown, so the start link stands".to_owned()))
        } else {
            let touches = |(other, theirs): (&str, &BTreeSet<String>)| {
                shared(&own, theirs).map(|path| (other.to_owned(), format!("both touch {path}")))
            };
            after
                .iter()
                .find_map(|on| {
                    let theirs = files(unfinished[*on]);
                    if theirs.is_empty() {
                        return Some(((*on).to_owned(), "its files are unknown, so the start link stands".to_owned()));
                    }
                    touches((*on, &theirs))
                })
                .or_else(|| live.iter().find_map(|(other, theirs)| touches((*other, theirs))))
                .or_else(|| offered.iter().find_map(|(other, theirs)| touches((*other, theirs))))
                // Passing over a start link needs every running file known.
                .or_else(|| {
                    live.iter()
                        .find(|(_, theirs)| !after.is_empty() && theirs.is_empty())
                        .map(|(other, _)| ((*other).to_owned(), "it runs with files unknown, so the start link stands".to_owned()))
                })
        };
        match wait {
            Some((on, why)) => advice.waits.push((task.id.clone(), on, why)),
            None if needs.contains_key(&task.id) => {}
            None if offered.len() < room => {
                advice.start.push((task.id.clone(), !own.is_empty()));
                offered.push((task.id.as_str(), own));
            }
            None => {}
        }
    }
    Ok(advice)
}

/// The two ends of a new start link: `Some(true)` when both name files and
/// share none, `Some(false)` when they share one, `None` when either end's
/// files are unknown.
pub fn share_no_files(cas_root: &Path, from: &Task, to: &Task) -> Option<bool> {
    let repo = cas_root.parent().unwrap_or(cas_root);
    let (from, to) = (named_files(repo, from), named_files(repo, to));
    (!from.is_empty() && !to.is_empty()).then(|| shared(&from, &to).is_none())
}

/// The advice for this project now, as the supervisor of `session` would act
/// on it. `tasks` saves the read when the caller already holds every
/// unfinished task. Nothing is offered on a held project, with no free worker
/// slot, or when the stores or the worker census cannot be read.
pub fn current(cas_root: &Path, session: Option<&str>, tasks: Option<&[Task]>) -> Advice {
    let read = || -> anyhow::Result<Advice> {
        if cas_store::project_hold::is_held(cas_root) {
            return Ok(Advice::default());
        }
        let store = crate::store::open_task_store_local(cas_root)?;
        let loaded;
        let tasks = match tasks {
            Some(tasks) => tasks,
            None => {
                let mut all = Vec::new();
                for status in [TaskStatus::Open, TaskStatus::InProgress, TaskStatus::Blocked, TaskStatus::AwaitingMerge] {
                    all.extend(store.list(Some(status))?);
                }
                loaded = all;
                &loaded
            }
        };
        if !tasks.iter().any(|task| task.status == TaskStatus::Open && task.assignee.is_none()) {
            return Ok(Advice::default());
        }
        let config = crate::config::Config::load(cas_root).unwrap_or_default();
        let slots = crate::factory_build_routing::live_workers(cas_root)
            .map_err(anyhow::Error::msg)?
            .remaining(&config);
        let focus = session.and_then(|session| crate::cloud::Application.preferred_epic_id(session));
        advise(
            cas_root.parent().unwrap_or(cas_root),
            store.as_ref(),
            tasks,
            focus.as_deref(),
            slots,
            &awaits_decision,
        )
    };
    read().unwrap_or_else(|error| {
        tracing::debug!(%error, "start advice unavailable");
        Advice::default()
    })
}

#[cfg(test)]
#[path = "start_advice_tests.rs"]
mod tests;
