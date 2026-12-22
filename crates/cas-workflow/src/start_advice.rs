//! cas-244b8b12: which open tasks can start now beside the running ones.
//!
//! On 2026-12-22 seven deliveries stood in a row behind "one moving delivery
//! at a time". Three of them listed no file in common with the running one or
//! with each other, and nobody compared the lists. This compares them, for
//! the turn state, the idle wake and the answer to a new start link.
//!
//! It only informs: it never spawns, refuses or removes a link.
//!
//! What is compared is the task text: the files a title, description, design
//! and proof targets name that exist in the repository. A directory is not a
//! file: `cas-cli` in a sentence names nothing. A task that names no file is
//! "files unknown", and its start links stand. The lists are not the
//! real overlap: that day the three branches went on to change 17 or 18 files
//! in common per pair. So where running or parked work has commits, the files
//! its branch changed are compared too. An overlap found there is named
//! beside the task and hides nothing.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::account_registry::RootAccountHost;
use crate::types::{DependencyType, Task, TaskStatus, TaskType};

/// The most tasks, and the most waits, one answer names.
pub const NAMED: usize = 3;

/// What was compared, said wherever two tasks are called startable together.
pub const COMPARED: &str = "no common file in their task text";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Advice {
    /// Tasks that can start now, best first, each with what qualifies it:
    /// "files unknown", or the overlap with a live branch.
    pub start: Vec<(String, Option<String>)>,
    /// `(task, the task it waits for, why)`.
    pub waits: Vec<(String, String, String)>,
}

impl Advice {
    /// `cas-a, cas-b (files unknown)`.
    pub fn names(&self) -> String {
        self.start
            .iter()
            .map(|(id, note)| match note {
                Some(note) => format!("{id} ({note})"),
                None => id.clone(),
            })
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
        format!("Can start now, side by side ({COMPARED}): {}.{waits}", self.names())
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
/// A start link with one is taken as given.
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

/// The repository files a task's text names.
pub fn named_files(repo: &Path, task: &Task) -> BTreeSet<String> {
    crate::qa_impact::named_paths(&crate::qa_impact::scope_text(task))
        .into_iter()
        .map(|word| word.trim_end_matches(['.', '/', ')', ',', ';', ':', '`', '\'', '"']))
        .filter(|word| {
            !word.is_empty()
                && !word.starts_with(['/', '~'])
                && !word.split('/').any(|part| part == "..")
                && repo.join(word).is_file()
        })
        .map(str::to_owned)
        .collect()
}

/// The files of `left` that `right` holds too.
fn shared<'a>(left: &'a BTreeSet<String>, right: &BTreeSet<String>) -> Vec<&'a str> {
    left.iter().filter(|path| right.contains(*path)).map(String::as_str).collect()
}

fn live(task: &Task) -> bool {
    task.assignee.is_some() || matches!(task.status, TaskStatus::InProgress | TaskStatus::AwaitingMerge)
}

/// What each live task's branch changed since it left its target, in one git
/// read, keyed by task id. A branch git cannot read contributes nothing.
fn branch_files<'a>(
    repo: &Path,
    tasks: impl Iterator<Item = &'a Task>,
) -> BTreeMap<&'a str, BTreeSet<String>> {
    let mut branches: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut bases = BTreeSet::new();
    for task in tasks.filter(|task| live(task)) {
        let Some(start) = task.deliverables.factory_branch_start.as_ref() else { continue };
        branches.entry(start.branch.as_str()).or_default().push(task.id.as_str());
        bases.insert(start.base_sha.clone());
        bases.insert(start.work_target.target_branch.clone());
        bases.insert(format!("origin/{}", start.work_target.target_branch));
    }
    let mut files: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    if branches.is_empty() {
        return files;
    }
    let mut args = vec!["log", "--ignore-missing", "--source", "--no-merges", "--name-only", "--format=%x01%S"];
    args.extend(branches.keys().copied());
    args.push("--not");
    args.extend(bases.iter().map(String::as_str));
    let Ok(log) = crate::qa_impact::io::git(repo, &args) else { return files };
    let mut owners: &[&str] = &[];
    for line in log.lines().filter(|line| !line.is_empty()) {
        match line.strip_prefix('\u{1}') {
            Some(branch) => owners = branches.get(branch).map(Vec::as_slice).unwrap_or_default(),
            None => {
                for owner in owners {
                    files.entry(*owner).or_default().insert(line.to_owned());
                }
            }
        }
    }
    files
}

/// `their` branch's overlap with the files `own` names, as a note.
fn branch_overlap(own: &BTreeSet<String>, their: &str, changed: &BTreeSet<String>) -> Option<String> {
    let both = shared(own, changed);
    let more = match both.len() {
        0 => return None,
        1 => String::new(),
        count => format!(" and {} more", count - 1),
    };
    Some(format!("{their}'s branch also changed {}{more}", both[0]))
}

/// Decide which of `tasks` can start now. `tasks` holds every unfinished
/// task; `slots` is the free worker slots; `held` leaves out a task that waits
/// on a decision, given its epic.
///
/// A task is offered when it is open and unassigned, needs no open task's
/// result, and its text names no file that the text of running or parked
/// work, or of a task offered before it, names too. A start link with no
/// stated reason does not keep it back when both ends name files and none in
/// common. An overlap with what a live branch changed is noted, not hidden.
///
/// `whole` reads every waiting task, for the waits. Without it the read stops
/// at the last task it can offer, and a task's links, its files and the live
/// branches are read only when a comparison needs them: the turn state asks
/// on every turn and shows the offer alone.
pub fn advise(
    repo: &Path,
    store: &dyn cas_store::TaskStore,
    tasks: &[Task],
    focus: Option<&str>,
    slots: usize,
    held: &dyn Fn(&Task, Option<&Task>) -> bool,
    whole: bool,
) -> anyhow::Result<Advice> {
    if slots == 0 {
        return Ok(Advice::default());
    }
    let unfinished: BTreeMap<&str, &Task> =
        tasks.iter().filter(|task| !task.is_terminal()).map(|task| (task.id.as_str(), task)).collect();
    let work = |task: &&Task| !matches!(task.task_type, TaskType::Epic | TaskType::Gate);
    let mut waiting: Vec<&Task> = unfinished
        .values()
        .copied()
        .filter(work)
        .filter(|task| {
            task.status == TaskStatus::Open
                && !live(task)
                && !task.labels.iter().any(|label| label == cas_store::FIXY_DRAFT_HOLD)
        })
        .collect();
    if waiting.is_empty() {
        return Ok(Advice::default());
    }
    let focused: BTreeSet<String> = match focus.filter(|focus| unfinished.contains_key(focus)) {
        Some(focus) => store
            .get_dependents(focus)?
            .into_iter()
            .filter(|link| link.dep_type == DependencyType::ParentChild)
            .map(|link| link.from_id)
            .collect(),
        None => BTreeSet::new(),
    };
    waiting.sort_by(|a, b| {
        (!focused.contains(&a.id), a.priority.0, a.created_at, &a.id)
            .cmp(&(!focused.contains(&b.id), b.priority.0, b.created_at, &b.id))
    });
    // A `blocks` link or an unresolved cross-project dependency: the task
    // needs a result that does not exist yet.
    let needs: BTreeMap<String, Option<String>> = store
        .list_blocked()?
        .into_iter()
        .map(|(task, blockers)| (task.id, blockers.into_iter().next().map(|blocker| blocker.id)))
        .collect();

    let files: BTreeMap<&str, OnceCell<BTreeSet<String>>> =
        unfinished.keys().map(|id| (*id, OnceCell::new())).collect();
    let named = |id: &str| files[id].get_or_init(|| named_files(repo, unfinished[id]));
    let branches = OnceCell::new();
    let changed = || branches.get_or_init(|| branch_files(repo, unfinished.values().copied()));
    let running: Vec<&str> =
        unfinished.values().copied().filter(work).filter(|task| live(task)).map(|task| task.id.as_str()).collect();
    let stands = |on: &str, why: &str| Some((on.to_owned(), format!("{why}, so the start link stands")));

    let mut advice = Advice::default();
    let mut offered: Vec<&str> = Vec::new();
    let room = slots.min(NAMED);
    for task in waiting {
        if !whole && offered.len() >= room {
            break;
        }
        let links = store.get_dependencies(&task.id)?;
        let epic = links
            .iter()
            .find(|link| link.dep_type == DependencyType::ParentChild)
            .and_then(|link| unfinished.get(link.to_id.as_str()));
        if held(task, epic.copied()) {
            continue;
        }
        let after: Vec<&str> = links
            .iter()
            .filter(|link| link.dep_type == DependencyType::RequiresStart)
            .filter_map(|link| unfinished.get_key_value(link.to_id.as_str()).map(|(id, _)| *id))
            .collect();
        let own = named(task.id.as_str());
        let names_too = |other: &&str| {
            shared(own, named(*other)).first().map(|path| ((*other).to_owned(), format!("both name {path}")))
        };
        let wait = if let Some(need) = needs.get(&task.id) {
            need.clone().map(|on| (on, "needs its result".to_owned()))
        } else if let Some(on) = after.iter().find(|on| link_has_reason(task, on)) {
            Some(((*on).to_owned(), "the start link gives a reason".to_owned()))
        } else if own.is_empty() {
            after.first().and_then(|on| stands(on, "files unknown"))
        } else {
            after
                .iter()
                .find_map(|on| if named(*on).is_empty() { stands(on, "its files are unknown") } else { names_too(on) })
                .or_else(|| running.iter().find_map(names_too))
                .or_else(|| offered.iter().find_map(names_too))
                // Passing over a start link needs every running task's files.
                .or_else(|| {
                    running
                        .iter()
                        .find(|other| !after.is_empty() && named(**other).is_empty() && !changed().contains_key(**other))
                        .and_then(|other| stands(other, "it runs with files unknown"))
                })
        };
        match wait {
            Some((on, why)) => advice.waits.push((task.id.clone(), on, why)),
            None if needs.contains_key(&task.id) || offered.len() >= room => {}
            None => {
                let note = if own.is_empty() {
                    Some("files unknown".to_owned())
                } else {
                    changed().iter().find_map(|(other, changed)| branch_overlap(own, other, changed))
                };
                advice.start.push((task.id.clone(), note));
                offered.push(task.id.as_str());
            }
        }
    }
    Ok(advice)
}

/// What a new start link from `from` to `to` is told beside "added". Nothing
/// when their text names a common file; what was compared when it names
/// none; and what `to`'s branch changed among `from`'s files, when it has
/// commits.
pub fn link_answer(cas_root: &Path, from: &Task, to: &Task) -> String {
    let repo = cas_root.parent().unwrap_or(cas_root);
    let (own, theirs) = (named_files(repo, from), named_files(repo, to));
    if own.is_empty() || theirs.is_empty() {
        return "Files unknown for one or both tasks, so they were not compared.".to_owned();
    }
    if !shared(&own, &theirs).is_empty() {
        return String::new();
    }
    let branch = branch_files(repo, std::iter::once(to))
        .get(to.id.as_str())
        .and_then(|changed| branch_overlap(&own, &to.id, changed))
        .map(|overlap| format!(" {overlap}."))
        .unwrap_or_default();
    format!("{} and {}: {COMPARED}; they can run side by side.{branch}", from.id, to.id)
}

/// The advice for this project now, as the supervisor of `session` would act
/// on it; the idle wake's read, with the waits. Nothing is offered when the
/// stores or the worker census cannot be read.
pub fn current(cas_root: &Path, session: Option<&str>) -> Advice {
    let focus = session.and_then(|session| crate::cloud::Application.preferred_epic_id(session));
    read(cas_root, focus.as_deref(), None).unwrap_or_else(|error| {
        tracing::debug!(%error, "start advice unavailable");
        Advice::default()
    })
}

/// `turn` is the turn state's open task store and every task it has read; it
/// gets the offer alone. Without it the waits are read too. Nothing is
/// offered on a held project or with no free worker slot.
fn read(
    cas_root: &Path,
    focus: Option<&str>,
    turn: Option<(&dyn cas_store::TaskStore, &[Task])>,
) -> anyhow::Result<Advice> {
    if cas_store::project_hold::is_held(cas_root) {
        return Ok(Advice::default());
    }
    let (opened, loaded);
    let (store, tasks) = match turn {
        Some(turn) => turn,
        None => {
            opened = crate::store::open_task_store_local(cas_root)?;
            let mut all = Vec::new();
            for status in [TaskStatus::Open, TaskStatus::InProgress, TaskStatus::Blocked, TaskStatus::AwaitingMerge] {
                all.extend(opened.list(Some(status))?);
            }
            loaded = all;
            (opened.as_ref(), loaded.as_slice())
        }
    };
    if !tasks.iter().any(|task| task.status == TaskStatus::Open && task.assignee.is_none()) {
        return Ok(Advice::default());
    }
    let config = crate::config::Config::load(cas_root).unwrap_or_default();
    let slots =
        crate::factory_build_routing::live_workers(cas_root).map_err(anyhow::Error::msg)?.remaining(&config);
    let repo = cas_root.parent().unwrap_or(cas_root);
    advise(repo, store, tasks, focus, slots, &awaits_decision, turn.is_none())
}

/// How long the turn state reuses its answer while no task starts or ends.
const REUSE_SECS: i64 = 60;

/// The offer the turn state shows, as [`Advice::names`]; empty for none.
///
/// The read costs as much as the rest of the turn state together (the worker
/// census most of it), so the answer is kept in one file per session and
/// reused until the focus or an unfinished task's id, status or assignee
/// changes, or [`REUSE_SECS`] pass. An edited task text or a worker that
/// starts or stops without a task shows up within that time. A file that is
/// missing, unreadable or unwritable means a fresh read.
pub fn for_turn(cas_root: &Path, session: &str, store: &dyn cas_store::TaskStore, tasks: &[Task]) -> String {
    use sha2::{Digest, Sha256};
    let focus = crate::cloud::Application.preferred_epic_id(session);
    let mut unfinished: Vec<_> = tasks
        .iter()
        .filter(|task| !task.is_terminal())
        .map(|task| (task.id.as_str(), task.status.to_string(), task.assignee.as_deref()))
        .collect();
    unfinished.sort();
    let state = format!("{:x}", Sha256::digest(format!("{focus:?}{unfinished:?}").as_bytes()));
    let file = cas_root.join("state-snapshot").join(format!("start-advice-{:x}", Sha256::digest(session.as_bytes())));
    let now = chrono::Utc::now().timestamp();
    // `<read at> <state>\n<names>\n`; the last newline shows a whole write.
    let reused = std::fs::read_to_string(&file).ok().and_then(|saved| {
        let (head, names) = saved.strip_suffix('\n')?.split_once('\n')?;
        let (at, saved_state) = head.split_once(' ')?;
        (saved_state == state && (0..REUSE_SECS).contains(&(now - at.parse::<i64>().ok()?))).then(|| names.to_owned())
    });
    if let Some(names) = reused {
        return names;
    }
    match read(cas_root, focus.as_deref(), Some((store, tasks))) {
        Ok(advice) => {
            let names = advice.names();
            let _ = std::fs::create_dir_all(cas_root.join("state-snapshot"));
            let _ = std::fs::write(&file, format!("{now} {state}\n{names}\n"));
            names
        }
        Err(error) => {
            tracing::debug!(%error, "start advice unavailable");
            String::new()
        }
    }
}

#[cfg(test)]
#[path = "start_advice_tests.rs"]
mod tests;
