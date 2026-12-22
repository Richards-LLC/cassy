//! cas-244b8b12: which open tasks can start now beside the running ones.
//!
//! On 2026-12-22 seven deliveries stood in a row behind "one moving delivery
//! at a time". Three of them listed no file in common with the running one or
//! with each other, and nobody compared the lists. This compares them, for
//! the turn state, the idle wake and the answer to a new start link.
//!
//! It only informs: it never spawns, refuses or removes a link. And it never
//! holds a task back for what it does not know. A task waits only for a
//! result it needs (a `blocks` link) or behind a start link that states a
//! reason. Everything else is offered: tasks with no code file in common with
//! running or parked work first, then those that share one, the file named
//! beside them. A start link with no reason is named and holds nothing back.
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

use crate::account_registry::RootAccountHost;
use crate::types::{DependencyType, Task, TaskStatus, TaskType};

/// The most tasks, and the most waits, one answer names.
pub const NAMED: usize = 3;

/// Said only of a task that names code files and shares none.
const NO_COMMON: &str = "no common code file";

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Advice {
    /// Tasks that can start now, best first, each with what is known of its
    /// files: none in common, "files unknown", or the file it shares.
    pub start: Vec<(String, String)>,
    /// `(task, the task it waits for, why)`.
    pub waits: Vec<(String, String, String)>,
}

impl Advice {
    /// `cas-a (no common code file), cas-b (files unknown)`.
    pub fn names(&self) -> String {
        self.start.iter().map(|(id, note)| format!("{id} ({note})")).collect::<Vec<_>>().join(", ")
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
    crate::decision_notes::notes_await_decision(&task.notes)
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

/// Decide which of `tasks` can start now. `tasks` holds every unfinished
/// task; `slots` is the free worker slots; `held` leaves out a task that waits
/// on a decision, given its epic.
///
/// A task waits when it needs an open task's result or its start link states
/// a reason. Every other open, unassigned task can be offered: first those
/// whose text names no code file that running or parked work, or a task
/// offered before them, names too; then, while places remain, those that
/// share one. What is known of its files stands beside each.
///
/// `whole` reads every waiting task, for the waits. Without it the read stops
/// once every place is taken, and a task's links, its files and the live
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

    let tracked = OnceCell::new();
    let files: BTreeMap<&str, OnceCell<Named>> = unfinished.keys().map(|id| (*id, OnceCell::new())).collect();
    let named = |id: &str| {
        files[id].get_or_init(|| tracked.get_or_init(|| Tracked::read(repo)).named(unfinished[id]))
    };
    let branches = OnceCell::new();
    let changed = || branches.get_or_init(|| branch_files(repo, unfinished.values().copied()));
    let running: Vec<&str> =
        unfinished.values().copied().filter(work).filter(|task| live(task)).map(|task| task.id.as_str()).collect();
    // What stands beside an offered id: its files first, then its link.
    let beside = |task: &Task, files: String, after: &[&str]| {
        let own = named(task.id.as_str());
        let mut notes = vec![files];
        if !own.is_empty() {
            notes.extend(own.unplaced_note());
            notes.extend(changed().iter().find_map(|(other, changed)| branch_overlap(own, other, changed)));
        }
        // `task start` refuses it until the link is removed.
        notes.extend(after.first().map(|on| format!("start link to {on} still set")));
        (task.id.clone(), notes.join("; "))
    };

    let mut advice = Advice::default();
    let mut offered: Vec<&str> = Vec::new();
    let mut sharing = Vec::new();
    let room = slots.min(NAMED);
    for task in waiting {
        let full = offered.len() >= room;
        if full && !whole {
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
        if let Some(need) = needs.get(&task.id) {
            advice.waits.extend(need.clone().map(|on| (task.id.clone(), on, "needs its result".to_owned())));
        } else if let Some(on) = after.iter().find(|on| link_has_reason(task, on)) {
            advice.waits.push((task.id.clone(), (*on).to_owned(), "the start link gives a reason".to_owned()));
        } else if !full {
            let own = named(task.id.as_str());
            match running.iter().chain(&offered).find_map(|other| own.shared(named(*other))) {
                // Offered after every task that shares no file.
                Some(file) => {
                    let files = format!("both name {}; second to land merges", file_name(file));
                    sharing.push((task, files, after));
                }
                None => {
                    let files = if own.is_empty() { "files unknown" } else { NO_COMMON };
                    advice.start.push(beside(task, files.to_owned(), &after));
                    offered.push(task.id.as_str());
                }
            }
        }
    }
    // A free place is not left empty for a shared file.
    for (task, files, after) in sharing.into_iter().take(room.saturating_sub(offered.len())) {
        advice.start.push(beside(task, files, &after));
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
