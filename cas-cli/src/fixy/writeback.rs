//! Cassy to Fixy write-back for linked tasks (`external_ref` is
//! `fixy:<workspace>/<item>`): the task's status, one note when it closes,
//! SOW report attachments and the time it spent in_progress, added to the
//! item's Compute Hours. `push` reconciles rather than reacts: it compares
//! each linked task with what it last wrote, so a missed trigger or a failed
//! write is retried by the next push (every `cas fixy sync`). Failures are
//! left as one note on the task and never reach the Cassy close. A workspace
//! with custom statuses but none for a task's role is no failure: that write
//! is skipped and warned about once (`fixy-unmapped.json`), and tried again
//! every push until the workspace has a status for the role.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::Context;
use cas_store::TaskStore;
use cas_types::{Task, TaskStatus};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::resource::{self, Child, ItemRef};
use super::sync::normalize;
use super::{FixyClient, FixyError, WorkspaceStatus};
use crate::config::Config;

const STATE_FILE: &str = "fixy-writeback.json";
/// The workspaces and roles already warned about as having no status.
const UNMAPPED_FILE: &str = "fixy-unmapped.json";
const MAX_NOTE: usize = 1500;
/// Marks each failure note left on a task.
pub(super) const FAILED_MARKER: &str = "marker=fixy-writeback-failed";
const REPORT_MIME: &str = "application/pdf";

/// One push at a time per process; across processes a rare duplicate status
/// write is harmless and the note and attachment are reconciled on Fixy.
static PUSHING: Mutex<()> = Mutex::new(());

/// What Fixy's status means for a Cassy status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Todo,
    InProgress,
    Done,
}

impl Role {
    /// Blocked and cancelled have no Fixy equivalent; Fixy keeps its status.
    fn of(status: TaskStatus) -> Option<Self> {
        match status {
            TaskStatus::Open => Some(Self::Todo),
            TaskStatus::InProgress | TaskStatus::AwaitingMerge => Some(Self::InProgress),
            TaskStatus::Closed => Some(Self::Done),
            TaskStatus::Blocked | TaskStatus::Cancelled => None,
        }
    }

    /// The status ID Fixy accepts when a workspace has no active custom statuses.
    fn fallback(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }

    /// Normalized IDs or names of a custom status that plays this role.
    pub(super) fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Todo => &["todo", "open", "backlog"],
            Self::InProgress => &["inprogress", "doing", "started"],
            Self::Done => &["done", "complete", "completed", "closed", "finished"],
        }
    }
}

/// What was last written for one linked task. A task never written for is
/// as created from its Fixy item: open, so `Todo`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Linked {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<Role>,
    /// The close note is on Fixy.
    #[serde(default)]
    noted: bool,
    /// The failure last left as a task note, so a repeat is not noted again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// Reports waiting to be attached.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reports: Vec<PathBuf>,
    /// When a push saw the task enter in_progress. A task that leaves
    /// in_progress with no start recorded (it entered before this was
    /// written, or elsewhere) adds no time rather than a guess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started: Option<DateTime<Utc>>,
    /// Work intervals waiting to be added to Compute Hours.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    compute: Vec<Work>,
}

/// One in_progress interval. Its key is fixed when it is queued, so every
/// retry sends the same one and Fixy counts the interval once.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Work {
    key: String,
    seconds: u64,
}

#[derive(Debug, Default)]
pub struct PushReport {
    /// `<task>: what was written`
    pub done: Vec<String>,
    /// `<task>: why a write failed`; each retries on the next push.
    pub failed: Vec<String>,
    /// `<task>: a write skipped` because the workspace has no status for the
    /// task's role. Reported once per workspace and role, and not a failure.
    pub skipped: Vec<String>,
}

#[derive(Default)]
struct Outcome {
    done: Vec<String>,
    failed: Vec<String>,
    skipped: Vec<String>,
}

/// Workspace and role pairs the workspace has no status for.
type Unmapped = BTreeSet<(String, Role)>;

/// The Fixy workspace and item a task is linked to.
fn link(task: &Task) -> Option<(&str, &str)> {
    task.external_ref.as_deref()?.strip_prefix("fixy:")?.split_once('/')
}

fn due(task: &Task, entry: &Linked) -> bool {
    Role::of(task.status).is_some_and(|role| role != entry.status.unwrap_or(Role::Todo))
        || (task.status == TaskStatus::Closed && !entry.noted)
        || !entry.reports.is_empty()
        || !entry.compute.is_empty()
        || tracking(task, entry.started)
}

/// The task's in_progress time is not followed yet: it is working with no
/// start recorded, or not working with one still open.
fn tracking(task: &Task, started: Option<DateTime<Utc>>) -> bool {
    (task.status == TaskStatus::InProgress) != started.is_some()
}

/// Follow `task`'s time in_progress: note when it enters and queue the
/// interval's seconds when it leaves, ending at the task's last change (or
/// `now`) so a late push does not count time after it left. Whether `state`
/// changed.
fn track_work(task: &Task, state: &mut BTreeMap<String, Linked>, now: DateTime<Utc>) -> bool {
    let started = state.get(&task.id).and_then(|entry| entry.started);
    if !tracking(task, started) {
        return false;
    }
    let entry = state.entry(task.id.clone()).or_default();
    entry.started = (task.status == TaskStatus::InProgress).then_some(now);
    if let Some(start) = started {
        let seconds = (task.updated_at.min(now) - start).num_seconds();
        if seconds >= 1 {
            let key = format!("cassy:{}:{}", task.id, start.to_rfc3339_opts(SecondsFormat::Secs, true));
            entry.compute.push(Work { key, seconds: seconds.unsigned_abs() });
        }
    }
    true
}

fn load(cas_dir: &Path) -> BTreeMap<String, Linked> {
    resource::load(cas_dir, STATE_FILE)
}

pub(super) fn written_done(cas_dir: &Path) -> HashSet<String> {
    load(cas_dir).into_iter().filter(|(_, entry)| entry.status == Some(Role::Done)).map(|(id, _)| id).collect()
}

fn save(cas_dir: &Path, state: &BTreeMap<String, Linked>) -> anyhow::Result<()> {
    resource::save(cas_dir, STATE_FILE, state)
}

/// Write every linked task's pending changes to Fixy: all tasks, or only
/// `only`. A task with nothing pending costs no request. `make_client` runs
/// once, when the first task needs Fixy; if it fails, that is each such
/// task's failure.
pub fn push(
    make_client: &dyn Fn() -> anyhow::Result<FixyClient>,
    store: &dyn TaskStore,
    cas_dir: &Path,
    only: Option<&str>,
) -> anyhow::Result<PushReport> {
    push_at(make_client, store, cas_dir, only, Utc::now())
}

pub(super) fn push_at(
    make_client: &dyn Fn() -> anyhow::Result<FixyClient>,
    store: &dyn TaskStore,
    cas_dir: &Path,
    only: Option<&str>,
    now: DateTime<Utc>,
) -> anyhow::Result<PushReport> {
    let _serial = PUSHING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut state = load(cas_dir);
    let known: Unmapped = resource::load(cas_dir, UNMAPPED_FILE);
    let mut unmapped = known.clone();
    let tasks = match only {
        Some(id) => vec![store.get(id)?],
        None => store.list(None)?,
    };
    let (mut slot, mut statuses, mut report) = (None, BTreeMap::new(), PushReport::default());
    for task in tasks {
        let Some((workspace, item)) = link(&task) else { continue };
        // Saved before any request, so a queued interval outlives a crash mid-write.
        if track_work(&task, &mut state, now) {
            save(cas_dir, &state)?;
        }
        if !due(&task, state.get(&task.id).unwrap_or(&Linked::default())) {
            continue;
        }
        let entry = state.entry(task.id.clone()).or_default();
        let client: &mut anyhow::Result<FixyClient> = slot.get_or_insert_with(make_client);
        let outcome = match client {
            Ok(client) => push_task(client, &task, workspace, item, entry, &mut statuses, &mut unmapped),
            Err(error) => Outcome { failed: vec![format!("{error:#}")], ..Outcome::default() },
        };
        report.done.extend(outcome.done.into_iter().map(|line| format!("{}: {line}", task.id)));
        for line in outcome.skipped {
            let note = format!("[{}] Fixy write-back skipped: {line}", Utc::now().format("%Y-%m-%d %H:%M"));
            if let Err(error) = store.append_note(&task.id, &note) {
                tracing::warn!(task = %task.id, %error, "Fixy write-back skip not noted on the task");
            }
            report.skipped.push(format!("{}: {line}", task.id));
        }
        if outcome.failed.is_empty() {
            entry.error = None;
            continue;
        }
        let text = outcome.failed.join("; ");
        if entry.error.as_deref() != Some(text.as_str()) {
            let note = format!(
                "[{}] Fixy write-back failed: {text}. It retries on the next `cas fixy sync`. ({FAILED_MARKER})",
                Utc::now().format("%Y-%m-%d %H:%M")
            );
            match store.append_note(&task.id, &note) {
                Ok(_) => entry.error = Some(text.clone()),
                Err(error) => tracing::warn!(task = %task.id, %error, "Fixy write-back failure not noted on the task"),
            }
        }
        report.failed.push(format!("{}: {text}", task.id));
    }
    save(cas_dir, &state)?;
    if unmapped != known {
        resource::save(cas_dir, UNMAPPED_FILE, &unmapped)?;
    }
    Ok(report)
}

fn push_task(
    client: &FixyClient,
    task: &Task,
    workspace: &str,
    item: &str,
    entry: &mut Linked,
    statuses: &mut BTreeMap<String, Vec<WorkspaceStatus>>,
    unmapped: &mut Unmapped,
) -> Outcome {
    let mut outcome = Outcome::default();
    if let Some(role) = Role::of(task.status).filter(|role| *role != entry.status.unwrap_or(Role::Todo)) {
        let key = (workspace.to_owned(), role);
        match status_for(client, workspace, role, statuses) {
            Ok(None) => {
                if unmapped.insert(key) {
                    outcome.skipped.push(format!(
                        "Fixy workspace {workspace} has no active status for {}, so the task's status is not written there until it has one",
                        role.fallback()
                    ));
                }
            }
            Ok(Some(target)) => {
                unmapped.remove(&key);
                match push_status(client, workspace, item, &target) {
                    Ok(()) => {
                        entry.status = Some(role);
                        outcome.done.push(format!("Fixy status {}", role.fallback()));
                    }
                    Err(error) => outcome.failed.push(format!("status not updated: {error:#}")),
                }
            }
            Err(error) => outcome.failed.push(format!("status not updated: {error:#}")),
        }
    }
    if task.status != TaskStatus::Closed {
        entry.noted = false;
    } else if !entry.noted {
        match post_note(client, workspace, item, &close_message(task)) {
            Ok(()) => {
                entry.noted = true;
                outcome.done.push("close note".to_owned());
            }
            Err(error) => outcome.failed.push(format!("close note not posted: {error:#}")),
        }
    }
    for path in std::mem::take(&mut entry.reports) {
        match attach(client, workspace, item, &path) {
            Ok(name) => outcome.done.push(format!("attached {name}")),
            Err(error) => {
                outcome.failed.push(format!("{} not attached: {error:#}", path.display()));
                entry.reports.push(path);
            }
        }
    }
    // Dropped only once Fixy answers 200: applied or already counted. Anything
    // else, an unknown outcome included, resends the same key on the next push.
    for work in std::mem::take(&mut entry.compute) {
        let body = json!({"seconds": work.seconds, "key": work.key});
        match client.write("POST", &["workspaces", workspace, "items", item, "compute-time"], &body) {
            Ok(_) => outcome.done.push(format!("compute time {}s", work.seconds)),
            Err(error) => {
                outcome.failed.push(format!("compute time {}s not added: {error:#}", work.seconds));
                entry.compute.push(work);
            }
        }
    }
    outcome
}

/// Set the item's status to `target`, from the item's version just read. A
/// 409 re-reads the item and reports; the write is not repeated here, so a
/// change made in Fixy meanwhile is not overwritten.
fn push_status(client: &FixyClient, workspace: &str, item: &str, target: &str) -> anyhow::Result<()> {
    let current = client.item(workspace, item)?;
    if current.status == target {
        return Ok(());
    }
    let version = current.version.context("Fixy sent no item version, so nothing is written")?;
    match client.write("PATCH", &["workspaces", workspace, "items", item], &json!({"status": target, "expectedVersion": version})) {
        Ok(_) => Ok(()),
        Err(FixyError::Conflict) => {
            let now = client.item(workspace, item)?;
            if now.status == target {
                return Ok(());
            }
            anyhow::bail!(
                "the Fixy item changed (version {version} to {}, status {}) before the update; it was not overwritten",
                now.version.map_or_else(|| "unknown".to_owned(), |version| version.to_string()),
                now.status
            )
        }
        Err(error) => Err(error.into()),
    }
}

/// The workspace's active status that plays `role`; Fixy's built-in ID when
/// the workspace has no active custom statuses; `None` when it has some and
/// none plays `role`.
fn status_for(
    client: &FixyClient,
    workspace: &str,
    role: Role,
    cache: &mut BTreeMap<String, Vec<WorkspaceStatus>>,
) -> anyhow::Result<Option<String>> {
    let statuses = statuses(client, workspace, cache)?;
    if statuses.is_empty() {
        return Ok(Some(role.fallback().to_owned()));
    }
    Ok(statuses
        .iter()
        .find(|status| role.aliases().contains(&normalize(&status.id).as_str()) || role.aliases().contains(&normalize(&status.name).as_str()))
        .map(|status| status.id.clone()))
}

/// `status_for`, where having no status for `role` is an error.
pub(super) fn status_id(
    client: &FixyClient,
    workspace: &str,
    role: Role,
    cache: &mut BTreeMap<String, Vec<WorkspaceStatus>>,
) -> anyhow::Result<String> {
    status_for(client, workspace, role, cache)?
        .with_context(|| format!("no active status of Fixy workspace {workspace} means {}", role.fallback()))
}

/// Whether an item's `status` means one of `aliases` (normalized IDs or
/// names), by its built-in ID or the workspace status it names.
pub(super) fn status_is(
    client: &FixyClient,
    workspace: &str,
    status: &str,
    aliases: &[&str],
    cache: &mut BTreeMap<String, Vec<WorkspaceStatus>>,
) -> anyhow::Result<bool> {
    if aliases.contains(&normalize(status).as_str()) {
        return Ok(true);
    }
    Ok(statuses(client, workspace, cache)?.iter().any(|found| found.id.eq_ignore_ascii_case(status) && aliases.contains(&normalize(&found.name).as_str())))
}

/// The workspace's active custom statuses, read once per `cache`.
fn statuses<'a>(
    client: &FixyClient,
    workspace: &str,
    cache: &'a mut BTreeMap<String, Vec<WorkspaceStatus>>,
) -> anyhow::Result<&'a [WorkspaceStatus]> {
    if !cache.contains_key(workspace) {
        let found = client
            .workspaces()?
            .into_iter()
            .find(|found| found.uid == workspace)
            .with_context(|| format!("Fixy workspace {workspace} is not accessible"))?;
        cache.insert(workspace.to_owned(), found.workspace_statuses);
    }
    Ok(&cache[workspace])
}

fn close_message(task: &Task) -> String {
    let reason = task.close_reason.as_deref().map(str::trim).filter(|reason| !reason.is_empty()).unwrap_or("Work complete.");
    let mut message = format!("Cassy update: task closed. {reason}");
    let cut = message.char_indices().nth(MAX_NOTE).map(|(end, _)| end);
    if let Some(end) = cut {
        message.truncate(end);
        message.push('…');
    }
    message
}

/// Post `message` unless the item already carries it: a retried close, or an
/// earlier post whose outcome was unknown, must not add a second note.
fn post_note(client: &FixyClient, workspace: &str, item: &str, message: &str) -> anyhow::Result<()> {
    let segments = ["workspaces", workspace, "items", item, "notes"];
    let posted = client.list(&segments, &[])?.iter().any(|note| {
        note.as_object().is_some_and(|fields| fields.values().any(|value| value.as_str().is_some_and(|text| text.trim() == message.trim())))
    });
    if !posted {
        client.write("POST", &segments, &json!({"message": message}))?;
    }
    Ok(())
}

/// Queue the PDF at `file` to be attached to the Fixy item `task_id` is
/// linked to, then push it. Attaching again under the same file name
/// replaces the earlier attachment.
pub fn queue_report(
    make_client: &dyn Fn() -> anyhow::Result<FixyClient>,
    store: &dyn TaskStore,
    cas_dir: &Path,
    task_id: &str,
    file: &Path,
) -> anyhow::Result<PushReport> {
    let task = store.get(task_id)?;
    anyhow::ensure!(link(&task).is_some(), "{task_id} is not linked to a Fixy item");
    let file = std::fs::canonicalize(file).with_context(|| format!("reading {}", file.display()))?;
    anyhow::ensure!(
        file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("pdf")),
        "{} is not a PDF",
        file.display()
    );
    {
        let _serial = PUSHING.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = load(cas_dir);
        let entry = state.entry(task_id.to_owned()).or_default();
        if !entry.reports.contains(&file) {
            entry.reports.push(file);
        }
        save(cas_dir, &state)?;
    }
    push(make_client, store, cas_dir, Some(task_id))
}

/// Upload `path` and attach it to the item, replacing the attachment of the
/// same name when there is one. Returns the attachment's name.
fn attach(client: &FixyClient, workspace: &str, item: &str, path: &Path) -> anyhow::Result<String> {
    let name = path.file_name().and_then(|name| name.to_str()).context("the report has no file name")?.to_owned();
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let item = ItemRef { workspace: workspace.to_owned(), item: item.to_owned() };
    let existing = client.list(&item.child(Child::Attachments, None), &[])?.into_iter().find(|attachment| attachment["fileName"].as_str() == Some(name.as_str()));
    match existing {
        Some(attachment) => resource::replace(client, &item, &resource::record_id(&attachment)?, &name, REPORT_MIME, &bytes)?,
        None => resource::upload(client, &item, &name, REPORT_MIME, &bytes)?,
    };
    Ok(name)
}

/// After a task tool call or a close changed `task_id`: if the task is linked to Fixy
/// and has something to write, write it in the background. Never blocks or
/// fails the caller; a failure is noted on the task and retried by the next
/// `cas fixy sync`.
pub fn after_task_change(cas_dir: &Path, task_id: &str) {
    let Ok(store) = crate::store::open_task_store(cas_dir) else { return };
    let Ok(task) = store.get(task_id) else { return };
    if link(&task).is_none() || !due(&task, load(cas_dir).get(task_id).unwrap_or(&Linked::default())) {
        return;
    }
    let (cas_dir, task_id) = (cas_dir.to_owned(), task_id.to_owned());
    std::thread::spawn(move || {
        let Ok(config) = Config::load(&cas_dir) else { return };
        let Ok(store) = crate::store::open_task_store(&cas_dir) else { return };
        if let Err(error) = push(&|| super::client(&cas_dir, &config), &*store, &cas_dir, Some(&task_id)) {
            tracing::warn!(task = %task_id, %error, "Fixy write-back failed");
        }
    });
}
