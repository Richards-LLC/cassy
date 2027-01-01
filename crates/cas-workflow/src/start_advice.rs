//! cas-244b8b12: which open tasks can start now beside the running ones.
//!
//! On 2026-12-22 seven deliveries stood in a row behind "one moving delivery
//! at a time". Three of them listed no file in common with the running one or
//! with each other, and nobody compared the lists. This compares them, for
//! the turn state, the idle wake and the answer to a new start link.
//!
//! Explicit start gates and holds delay starts. Ordinary blocks links
//! constrain completion only. Shared files inform landing order and never
//! prevent a start. Only a staffing plan selects approved work.
//!
//! What is compared is the task text: the files a title, description, design
//! and proof targets name. A name is the tracked file it is the only ending
//! of, so `cas-store/src/lib.rs` is `crates/cas-store/src/lib.rs`. A name
//! that fits no file or several (a file not made yet, `mod.rs`) is compared
//! as written and counted beside the task as not placed. A directory is not
//! a file: `cas-cli` in a sentence names nothing. Nor is a document compared:
//! every child of an epic cites its plan. A task that names no code file is
//! "files unknown". The lists are not the real overlap: that day the three
//! branches went on to change 17 or 18 files in common per pair. So where
//! running or parked work has commits, the files its branch changed are
//! compared too, and an overlap found there is named beside the task.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::types::{Dependency, DependencyType, Task, TaskStatus, TaskType};

/// Limit names and waits in a wake, never the staffing plan.
pub const NAMED: usize = 3;

/// Said only of a task that names code files and shares none.
const NO_COMMON: &str = "no common code file";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Advice {
    /// Tasks that can start now, best first, each with what is known of its
    /// files: none in common, "files unknown", or the file it shares.
    pub start: Vec<(String, String)>,
    /// `(task, prerequisite ID or resource, why)`.
    pub waits: Vec<(String, String, String)>,
}

impl Advice {
    /// `cas-a (no common code file), cas-b (files unknown)`.
    pub fn names(&self) -> String {
        let mut names = self.start.iter().take(NAMED)
            .map(|(id, note)| format!("{id} ({note})")).collect::<Vec<_>>().join(", ");
        if self.start.len() > NAMED {
            names.push_str(&format!(" (+{} more)", self.start.len() - NAMED));
        }
        names
    }

    /// The offer and up to [`NAMED`] waits, those behind an offered task first.
    pub fn sentence(&self) -> String {
        let offered = |on: &String| self.start.iter().take(NAMED).any(|(id, _)| id == on);
        let (behind_offer, behind_other): (Vec<_>, Vec<_>) =
            self.waits.iter().partition(|(_, on, _)| offered(on));
        let waits: String = behind_offer
            .into_iter()
            .chain(behind_other)
            .take(NAMED)
            .map(|(task, on, why)| format!(" {task} waits for {on}: {}.", why.chars().take(120).collect::<String>()))
            .collect();
        format!("Can start now, side by side: {}.{waits}", self.names())
    }
}

/// cas-979c: a ready task that waits on a decision, not on a worker: its notes
/// leave a blocker or a hold unresolved, or its epic is parked (blocked or
/// labelled backlog). Structured fields only: a title never decides.
pub fn awaits_decision(task: &Task, container: Option<&Task>) -> bool {
    crate::decision_notes::notes_await_decision(&task.notes)
        || container.is_some_and(|epic| {
            epic.status == TaskStatus::Blocked || epic.labels.iter().any(|label| label == "backlog")
        })
}

fn link_marker(link: &Dependency) -> String {
    format!("[{}] 🔗 START AFTER {} [{}]:", link.created_at.format("%Y-%m-%d %H:%M"),
        link.to_id, link.created_at.to_rfc3339())
}

/// Bind a reason to this dependency, even if the same pair is later linked again.
pub fn link_reason_note(link: &Dependency, reason: &str) -> String {
    format!("{} {}", link_marker(link), reason.trim())
}

fn link_reason<'a>(from: &'a Task, link: &Dependency) -> &'a str {
    let marker = link_marker(link);
    from.notes.lines().rev().find_map(|line| line.strip_prefix(&marker).map(str::trim))
        .filter(|reason| !reason.is_empty())
        .unwrap_or("requires-start link still open")
}

/// The files a task's text names.
#[derive(Debug, Default)]
pub struct Named {
    /// Tracked files, by repository path.
    placed: BTreeSet<String>,
    /// Names that fit no tracked file or several, as the task writes them.
    unplaced: BTreeSet<String>,
}

/// Whether `path` is `name` or ends with it, component for component:
/// `ask.rs` is no ending of `task.rs`.
fn ends(path: &str, name: &str) -> bool {
    path.strip_suffix(name).is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
}

impl Named {
    fn is_empty(&self) -> bool {
        self.placed.is_empty() && self.unplaced.is_empty()
    }

    /// What an offer says of the names that were compared as written.
    fn unplaced_note(&self) -> Option<String> {
        match self.unplaced.len() {
            0 => None,
            1 => Some("1 file name not placed".to_owned()),
            count => Some(format!("{count} file names not placed")),
        }
    }

    /// The first file both name. A name not placed is the same file as a
    /// path it ends or that ends it: `new.rs` and `crates/x/src/new.rs`.
    fn shared<'a>(&'a self, other: &'a Named) -> Option<&'a str> {
        let same = |a: &str, b: &str| ends(a, b) || ends(b, a);
        let placed = self.placed.intersection(&other.placed).next();
        let own = || {
            self.unplaced
                .iter()
                .find(|name| other.placed.iter().chain(&other.unplaced).any(|path| same(path, name)))
        };
        let theirs = || other.unplaced.iter().find(|name| self.placed.iter().any(|path| ends(path, name)));
        placed.or_else(own).or_else(theirs).map(String::as_str)
    }

    /// The named files among `changed`, a branch's changed paths.
    fn among<'a>(&'a self, changed: &BTreeSet<String>) -> Vec<&'a str> {
        let placed = self.placed.iter().filter(|path| changed.contains(*path));
        let unplaced = self.unplaced.iter().filter(|name| changed.iter().any(|path| ends(path, name)));
        placed.chain(unplaced).map(String::as_str).collect()
    }
}

/// The repository's tracked files.
#[derive(Default)]
struct Tracked {
    by_name: BTreeMap<String, Vec<String>>,
    extensions: BTreeSet<String>,
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn extension(path: &str) -> Option<&str> {
    file_name(path).rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, extension)| extension)
}

impl Tracked {
    /// One git read. A repository git cannot list has no files, so every
    /// task there is "files unknown".
    fn read(repo: &Path) -> Self {
        let mut tracked = Self::default();
        let listed = crate::qa_impact::io::git(repo, &["ls-files", "-z", "--cached", "--full-name"]).unwrap_or_default();
        for path in listed.split('\0').filter(|path| !path.is_empty()) {
            tracked.by_name.entry(file_name(path).to_owned()).or_default().push(path.to_owned());
            tracked.extensions.extend(extension(path).map(str::to_owned));
        }
        tracked
    }

    fn named(&self, task: &Task) -> Named {
        let mut named = Named::default();
        let scope = crate::qa_impact::scope_text(task);
        for word in crate::qa_impact::named_paths(&scope) {
            let word = word.trim_end_matches(['.', '/', ')', ',', ';', ':', '`', '\'', '"']);
            if word.is_empty()
                || word.starts_with(['/', '~'])
                || word.contains("://")
                || word.split('/').any(|part| part == "..")
                // A document many tasks cite: a plan, DESIGN.md.
                || extension(word).is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                continue;
            }
            let fits: Vec<&String> =
                self.by_name.get(file_name(word)).into_iter().flatten().filter(|path| ends(path, word)).collect();
            let exact = fits.iter().find(|path| path.as_str() == word);
            if let Some(path) = exact.or(if fits.len() == 1 { fits.first() } else { None }) {
                named.placed.insert(path.to_string());
            } else if extension(word).is_some_and(|extension| self.extensions.contains(extension)) {
                // A file not made yet, or a name several files have.
                named.unplaced.insert(word.to_owned());
            }
        }
        named
    }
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

/// `their` branch's overlap with the files `own` names, as a note: the first
/// file by its name, since three offers share one line.
fn branch_overlap(own: &Named, their: &str, changed: &BTreeSet<String>) -> Option<String> {
    let both = own.among(changed);
    let more = match both.len() {
        0 => return None,
        1 => String::new(),
        count => format!(" and {} more", count - 1),
    };
    Some(format!("{their}'s branch also changed {}{more}", file_name(both[0])))
}

/// Plan only the supplied work, without reserving or starting a worker.
/// Every distinct known ID gets one offer or one wait, even at zero capacity.
/// The caller still uses normal spawn admission against current state.
pub fn staffing_plan(cas_root: &Path, task_ids: &[String]) -> anyhow::Result<Advice> {
    fresh(cas_root, None, Some(task_ids), Admission::Dispatch)
}

#[derive(Clone, Copy)]
enum Admission<'a> {
    // The spawn handler can try a peer even when this host cannot run the task.
    Dispatch,
    Local,
    Ordered(&'a str, &'a str),
}

/// A completion edge projects Blocked, but only an explicit hold or a start
/// gate prevents parallel preparation. Recheck the store at each ownership change.
pub fn ready_for_preparation(store: &dyn cas_store::TaskStore, task: &Task) -> bool {
    task.status == TaskStatus::Blocked
        && !awaits_decision(task, None)
        && matches!(cas_factory_ops::answered_blocker::read(store, &task.id), Ok(None))
        && store.list_ready().is_ok_and(|ready| ready.iter().any(|t| t.id == task.id))
}

pub(crate) fn local_plan(root: &Path, ids: &[String]) -> anyhow::Result<Advice> {
    fresh(root, None, Some(ids), Admission::Local)
}

/// Only the owner of the locked ordered queue may offer its first pending task.
pub(crate) fn ordered_head(root: &Path, session: &str, worker: &str, id: &String) -> anyhow::Result<bool> {
    let plan = fresh(root, None, Some(std::slice::from_ref(id)), Admission::Ordered(session, worker))?;
    Ok(!plan.start.is_empty())
}

fn fresh(root: &Path, focus: Option<&str>, approved: Option<&[String]>, admission: Admission<'_>) -> anyhow::Result<Advice> {
    let store = crate::store::open_task_store_local(root)?;
    let mut tasks = Vec::new();
    for status in [TaskStatus::Open, TaskStatus::InProgress, TaskStatus::Blocked, TaskStatus::AwaitingMerge] {
        tasks.extend(store.list(Some(status))?);
    }
    read(root, store.as_ref(), &tasks, focus, approved, admission, staffing_resources)
}

/// Reuse the turn's freshly loaded task board without caching eligibility.
pub(crate) fn staffing_plan_for_turn(
    root: &Path,
    store: &dyn cas_store::TaskStore,
    tasks: &[Task],
    task_ids: &[String],
) -> anyhow::Result<Advice> {
    read(root, store, tasks, None, Some(task_ids), Admission::Local, staffing_resources)
}

/// Delivery-owned admission checks installed alongside the workflow host.
pub struct StaffingGates {
    pub list_ready_tasks: fn(&Path, &dyn cas_store::TaskStore) -> cas_store::Result<(Vec<Task>, Vec<(Task, String)>)>,
    pub delivery_wait: fn(&Path, &dyn cas_store::TaskStore, &Task) -> Option<String>,
    pub repair_refusal: fn(&dyn cas_store::TaskStore, &str) -> Option<String>,
    pub ensure_staffing_allowed: fn(&Path, &str) -> anyhow::Result<()>,
}

fn staffing_resources(root: &Path) -> anyhow::Result<(usize, &'static StaffingGates)> {
    let config = crate::config::Config::load(root)?;
    let workers = crate::factory_build_routing::live_workers(root).map_err(anyhow::Error::msg)?;
    Ok((workers.remaining(&config), crate::host::staffing_gates()))
}

/// Wake and turn reads have no approved list. They may suggest work, never
/// authorize it. Only the turn read reuses its caller's task snapshot.
fn read(
    cas_root: &Path,
    store: &dyn cas_store::TaskStore,
    tasks: &[Task],
    focus: Option<&str>,
    approved: Option<&[String]>,
    admission: Admission<'_>,
    resources: impl FnOnce(&Path) -> anyhow::Result<(usize, &'static StaffingGates)>,
) -> anyhow::Result<Advice> {
    let mut requested = BTreeSet::new();
    if let Some(ids) = approved {
        anyhow::ensure!(!ids.is_empty(), "task_ids must not be empty");
        for id in ids {
            anyhow::ensure!(!id.is_empty() && id.trim() == id, "invalid task ID {id:?}");
            anyhow::ensure!(requested.insert(id.as_str()), "duplicate task ID {id}");
        }
    }
    let unfinished: BTreeMap<&str, &Task> =
        tasks.iter().filter(|task| !task.is_terminal()).map(|task| (task.id.as_str(), task)).collect();
    let work = |task: &&Task| !matches!(task.task_type, TaskType::Epic | TaskType::Gate);
    let mut advice = Advice::default();
    for &id in &requested {
        if !unfinished.contains_key(id) {
            let task = store.get(id)?;
            // One row the board hides must not cost the others their start.
            let why = if task.is_terminal() {
                format!("already {}", task.status)
            } else {
                format!("task is {} but hidden from the task board; see `cas doctor`", task.status)
            };
            advice.waits.push((id.to_owned(), "status".into(), why));
        }
    }
    let mut waiting: Vec<&Task> = unfinished.values().copied().filter(|task| match approved {
        Some(_) => requested.contains(task.id.as_str()),
        None => work(task) && !live(task),
    }).collect();
    if waiting.is_empty() {
        return Ok(advice);
    }
    if let Some(hold) = cas_store::project_hold::notice(cas_root) {
        if approved.is_some() {
            let why = hold.lines().next().unwrap_or("project held");
            advice.waits.extend(waiting.iter().map(|task| (task.id.clone(), "project".into(), why.to_owned())));
        }
        return Ok(advice);
    }
    let (slots, gates) = resources(cas_root)?;
    if slots == 0 && approved.is_none() {
        return Ok(advice);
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
    let scope = cas_repo_facts::project_scope::ProjectScope::current(cas_root);
    let queue = match admission {
        Admission::Ordered(session, worker) => Some((session, worker)),
        _ => None,
    };
    let mut pressure = BTreeMap::new();
    let queued = crate::factory_build_routing::queued_tasks(cas_root, queue)?;
    let leases = crate::store::open_agent_store(cas_root)?.list_active_leases()?;
    let now = chrono::Utc::now();
    let external = cas_store::ExternalTaskDependencyStore::open(cas_root)?;
    let (ready, pinned) = (gates.list_ready_tasks)(cas_root, store)?;
    let ready: BTreeSet<_> = ready.into_iter().map(|task| task.id).collect();
    let pinned: BTreeMap<_, _> = pinned.into_iter().map(|(task, why)| (task.id, why)).collect();
    let repo = cas_root.parent().unwrap_or(cas_root);
    let tracked = OnceCell::new();
    let files: BTreeMap<&str, OnceCell<Named>> = unfinished.keys().map(|id| (*id, OnceCell::new())).collect();
    let named = |id: &str| {
        files[id].get_or_init(|| tracked.get_or_init(|| Tracked::read(repo)).named(unfinished[id]))
    };
    let branches = OnceCell::new();
    let changed = || branches.get_or_init(|| branch_files(repo, unfinished.values().copied()));
    let running: Vec<&str> =
        unfinished.values().copied().filter(work).filter(|task| live(task)).map(|task| task.id.as_str()).collect();
    let mut offered: Vec<&str> = Vec::new();
    let mut sharing = Vec::new();
    for task in waiting {
        let id = task.id.as_str();
        let mut wait = |on: &str, why: &str| advice.waits.push((id.to_owned(), on.to_owned(), why.to_owned()));
        if !scope.shows(task) {
            wait("project", "belongs to another project");
        } else if !work(&task) {
            wait("supervisor", &format!("{} is supervisor-owned", task.task_type));
        } else if let Some(owner) = &task.assignee {
            wait("assignment", &format!("already assigned to {owner}"));
        } else if live(task) {
            wait("assignment", &format!("already {}", task.status));
        } else if queued.contains(id) {
            wait("assignment", "already queued");
        } else if let Some(lease) = leases.iter().find(|lease| lease.task_id == id && lease.is_valid_at(now)) {
            wait("assignment", &format!("leased by {}", lease.agent_id));
        } else if task.labels.iter().any(|label| label == cas_store::FIXY_DRAFT_HOLD) {
            wait("Fixy", "draft hold");
        } else if let Err(why) = crate::task_assignment::ensure_worker_staffing(task) {
            wait("operator", &why);
        } else if task.review_dispatch_id.is_some() {
            wait("review", "requires a registered verifier");
        } else if task.status == TaskStatus::Blocked
            && let Some(hold) = cas_factory_ops::answered_blocker::read(store, id).map_err(anyhow::Error::msg)?
        {
            wait("hold", &hold.reason);
        } else if awaits_decision(task, None) {
            wait("decision", "unresolved blocker or hold");
        } else {
            let links = store.get_dependencies(id)?;
            let linked = |kind| links.iter().filter(move |link| link.dep_type == kind)
                .filter_map(|link| unfinished.get(link.to_id.as_str()).copied());
            let completion = linked(DependencyType::Blocks).next();
            if let Some(parent) = linked(DependencyType::ParentChild).find(|parent| {
                awaits_decision(task, Some(parent)) || awaits_decision(parent, None)
                    || parent.labels.iter().any(|label| label == cas_store::FIXY_DRAFT_HOLD)
            }) {
                wait(&parent.id, "parent is blocked or held");
                continue;
            }
            if let Some(link) = links.iter().find(|link| {
                link.dep_type == DependencyType::RequiresStart && unfinished.contains_key(link.to_id.as_str())
            }) {
                wait(&link.to_id, link_reason(task, link));
                continue;
            }
            if let Some(hold) = crate::cloud::epic_split::split_hold_for(cas_root, id) {
                wait(&hold.epic_id, &format!("reserved for {}@{} by {} split {}",
                    hold.peer_name, hold.peer_machine, hold.state, hold.split_id));
                continue;
            }
            if !ready.contains(id) {
                if let Some(dep) = external.list_blocking_for_task(id)?.first() {
                    wait(&dep.target_task_id, "unresolved external dependency");
                } else if let Some(why) = pinned.get(id) {
                    wait("target", why);
                } else if let Some(why) = (gates.delivery_wait)(cas_root, store, task) {
                    wait("delivery", &why);
                } else {
                    wait("status", &format!("task is {} and not ready", task.status));
                }
                continue;
            }
            if let Err(error) = (gates.ensure_staffing_allowed)(cas_root, id) {
                wait("design review", &error.to_string());
                continue;
            }
            if let Some(why) = (gates.repair_refusal)(store, id) {
                wait("refused", &why);
                continue;
            }
            if offered.len() >= slots {
                wait("capacity", "no free worker slot");
                continue;
            }
            if !matches!(admission, Admission::Dispatch) {
                if crate::factory_build_routing::routed_from(task).is_some() {
                    wait("assignment", "already routed");
                    continue;
                }
                if let Err(why) = crate::factory_build_routing::ensure_local_platform(task) {
                    wait("platform", &why);
                    continue;
                }
                let expectation = crate::factory_build_guard::task_build_expectation(Some(task));
                if let Some(why) = pressure.entry(expectation).or_insert_with(|| {
                    let config = crate::config::Config::load(cas_root).unwrap_or_default();
                    crate::factory_build_guard::observe_spawn(cas_root, &config.factory(), task)
                        .violations().into_iter().next()
                }) {
                    wait("host", why);
                    continue;
                }
            }
            let own = named(id);
            let shared = running.iter().chain(&offered).find_map(|other| own.shared(named(other)));
            let mut notes = vec![match shared {
                Some(file) => format!("both name {}; second to land merges", file_name(file)),
                None if own.is_empty() => "files unknown".into(),
                None => NO_COMMON.into(),
            }];
            if !own.is_empty() {
                notes.extend(own.unplaced_note());
                notes.extend(changed().iter().find_map(|(other, changed)| branch_overlap(own, other, changed)));
            }
            if let Some(on) = completion {
                notes.push(format!("completion needs {}", on.id));
            }
            let offer = (id.to_owned(), notes.join("; "));
            if shared.is_some() {
                sharing.push(offer);
            } else {
                offered.push(id);
                advice.start.push(offer);
            }
        }
    }
    // Shared files affect landing order alone. Fill every remaining slot.
    for (id, note) in sharing {
        if advice.start.len() < slots {
            advice.start.push((id, note));
        } else {
            advice.waits.push((id, "capacity".into(), "no free worker slot".into()));
        }
    }
    Ok(advice)
}

/// What a new start link from `from` to `to` is told beside "added": what
/// comparing their text shows, and what `to`'s branch changed among `from`'s
/// files when it has commits. None of it keeps the two apart.
pub fn link_answer(cas_root: &Path, from: &Task, to: &Task) -> String {
    let repo = cas_root.parent().unwrap_or(cas_root);
    let tracked = Tracked::read(repo);
    let (own, theirs) = (tracked.named(from), tracked.named(to));
    let mut answer = format!("{} and {}: ", from.id, to.id);
    if own.is_empty() || theirs.is_empty() {
        return answer + "files unknown, nothing found that keeps them apart.";
    }
    answer.push_str(&match own.shared(&theirs) {
        Some(file) => format!("both name {file}; they can still run side by side, and the second to land merges."),
        None => format!("{NO_COMMON} in their task text; they can run side by side."),
    });
    for (task, named) in [(from, &own), (to, &theirs)] {
        if let Some(note) = named.unplaced_note() {
            answer.push_str(&format!(" {}: {note}.", task.id));
        }
    }
    if let Some(overlap) = branch_files(repo, std::iter::once(to))
        .get(to.id.as_str())
        .and_then(|changed| branch_overlap(&own, &to.id, changed))
    {
        answer.push_str(&format!(" {overlap}."));
    }
    answer
}

/// The advice for this project now, as the supervisor of `session` would act
/// on it; the idle wake's read, with the waits. Nothing is offered when the
/// stores or the worker census cannot be read.
pub fn current(cas_root: &Path, session: Option<&str>) -> Advice {
    let focus = session.and_then(|session| cas_runtime::factory_session::preferred_epic_id(session));
    fresh(cas_root, focus.as_deref(), None, Admission::Local).unwrap_or_else(|error| {
        tracing::debug!(%error, "start advice unavailable");
        Advice::default()
    })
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
    let focus = cas_runtime::factory_session::preferred_epic_id(session);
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
    match read(cas_root, store, tasks, focus.as_deref(), None, Admission::Local, staffing_resources) {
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
