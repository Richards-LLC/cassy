//! Pull the Fixy items assigned to the key owner into Cassy tasks. A task's
//! `external_ref` (`fixy:<workspace>/<item>`) is the durable link, so a
//! repeat sync updates rather than duplicates. Items unassigned or deleted
//! in Fixy are reported; their tasks are never deleted.
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;

use base64::Engine;
use sha2::{Digest, Sha256};

use anyhow::Context;
use cas_store::TaskStore;
use cas_types::{Task, TaskStatus};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use super::writeback::{Role, status_id, status_is, written_done};
use super::{FixyClient, FixyError, Item};
use crate::config::Config;

/// Last successful sync, so the next one asks only for recent changes.
const STATE_FILE: &str = "fixy-sync.json";
/// Re-read this much before the last sync start: clocks drift and offset
/// pages are not a snapshot.
const OVERLAP: chrono::Duration = chrono::Duration::minutes(5);
/// Normalized IDs or names of Fixy's Draft status.
const DRAFT: &[&str] = &["draft"];
/// Marks a task sync blocked because its item is a Draft; sync lifts only
/// this hold, never a block someone else set.
const DRAFT_HOLD: &str = cas_store::FIXY_DRAFT_HOLD;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    pub workspace: String,
    pub project: String,
}

#[derive(Debug, Default)]
pub struct SyncReport {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: usize,
    /// Open tasks whose item is no longer assigned to the key owner or in this project.
    pub unassigned: Vec<String>,
    /// Open tasks whose item Fixy no longer has.
    pub deleted: Vec<String>,
    /// Closed tasks whose item was reopened in Fixy after Cassy wrote it
    /// done; each reopening is noted once on the task, which stays closed.
    pub reopened: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct State {
    workspace: String,
    project: String,
    cursor: DateTime<Utc>,
}

/// The configured workspace and project; whatever is unset comes from
/// `GET /workspaces`, matching the Fixy project's name or slug to this
/// project's folder, display name or repository name. Exactly one match
/// is used; none or several is an error. Nothing inferred is saved.
pub fn resolve_mapping(client: &FixyClient, config: &Config, project_dir: &Path) -> anyhow::Result<Mapping> {
    let fixy = config.fixy.clone().unwrap_or_default();
    if let (Some(workspace), Some(project)) = (fixy.workspace.clone(), fixy.project.clone()) {
        return Ok(Mapping { workspace, project });
    }
    let workspaces = client.workspaces()?;
    let candidates = workspaces
        .iter()
        .filter(|workspace| fixy.workspace.as_ref().is_none_or(|uid| *uid == workspace.uid))
        .flat_map(|workspace| workspace.projects.iter().map(move |project| (workspace, project)));
    let hint = "run `cas fixy workspaces`, then `cas config set fixy.project <uid>`";
    let matches: Vec<_> = if let Some(uid) = &fixy.project {
        candidates.filter(|(_, project)| project.uid == *uid).collect()
    } else {
        let project = config.project.clone().unwrap_or_default();
        let names: HashSet<String> = [
            project_dir.file_name().map(|name| name.to_string_lossy().into_owned()),
            project.display_name,
            project.canonical_id.and_then(|id| id.rsplit('/').next().map(str::to_owned)),
        ]
        .into_iter()
        .flatten()
        .map(|name| normalize(&name))
        .filter(|name| !name.is_empty())
        .collect();
        let matches: Vec<_> =
            candidates.filter(|(_, project)| names.contains(&normalize(&project.name)) || names.contains(&normalize(&project.slug))).collect();
        if matches.is_empty() {
            let mut names: Vec<_> = names.into_iter().collect();
            names.sort();
            anyhow::bail!("no Fixy project is named like this project ({}); {hint}", names.join(", "));
        }
        matches
    };
    match matches.as_slice() {
        [(workspace, project)] => Ok(Mapping { workspace: workspace.uid.clone(), project: project.uid.clone() }),
        [] => anyhow::bail!("Fixy project {} is not in an accessible workspace; {hint}", fixy.project.as_deref().unwrap_or_default()),
        several => anyhow::bail!(
            "several Fixy projects match ({}); {hint}",
            several
                .iter()
                .map(|(workspace, project)| format!("{} {} in {}", project.name, project.uid, workspace.name))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Lowercase letters and digits only: `pulse-card` matches `Pulsecard`.
pub(super) fn normalize(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

pub fn sync(client: &FixyClient, store: &dyn TaskStore, cas_dir: &Path, mapping: &Mapping) -> anyhow::Result<SyncReport> {
    let started = Utc::now();
    let me = client.me()?;
    let state_path = cas_dir.join(STATE_FILE);
    let cursor = std::fs::read(&state_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
        .filter(|state| state.workspace == mapping.workspace && state.project == mapping.project)
        .map(|state| state.cursor);
    let mut query = vec![("projectId", mapping.project.clone()), ("assignee", me.uid.clone())];
    if let Some(cursor) = cursor {
        query.push(("updatedAfter", (cursor - OVERLAP).to_rfc3339_opts(SecondsFormat::Millis, true)));
    }
    let items = client.items(&mapping.workspace, &query)?;

    let prefix = format!("fixy:{}/", mapping.workspace);
    let linked: Vec<(String, Task)> = store
        .list(None)?
        .into_iter()
        .filter_map(|task| Some((task.external_ref.as_deref()?.strip_prefix(&prefix)?.to_owned(), task)))
        .collect();
    let done = written_done(cas_dir);
    let mut statuses = BTreeMap::new();
    let mut report = SyncReport::default();
    let mut seen = HashSet::new();
    for item in &items {
        seen.insert(item.id.as_str());
        let draft = status_is(client, &mapping.workspace, &item.status, DRAFT, &mut statuses)?;
        match linked.iter().find(|(id, _)| *id == item.id) {
            Some((_, task)) if task.status == TaskStatus::Closed && done.contains(&task.id) => {
                if item.status != status_id(client, &mapping.workspace, Role::Done, &mut statuses)? && note_reopened(store, task, item)? {
                    report.reopened.push(task.id.clone());
                } else {
                    report.unchanged += 1;
                }
            }
            Some((_, task)) if matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled) => report.unchanged += 1,
            Some((_, task)) => {
                let mut task = store.get(&task.id)?;
                if apply(&mut task, item, draft, cas_dir)? {
                    store.update(&task)?;
                    report.updated.push(task.id);
                } else {
                    report.unchanged += 1;
                }
            }
            None if status_is(client, &mapping.workspace, &item.status, Role::Done.aliases(), &mut statuses)? => report.unchanged += 1,
            None => {
                let mut task = Task::new(store.generate_id()?, String::new());
                apply(&mut task, item, draft, cas_dir)?;
                task.external_ref = Some(format!("{prefix}{}", item.id));
                store.add(&task)?;
                report.created.push(task.id);
            }
        }
    }

    // No tombstones or unassign events: re-read each open linked task the
    // assigned list no longer returned.
    for (id, task) in &linked {
        if seen.contains(id.as_str()) || matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled) {
            continue;
        }
        match client.item(&mapping.workspace, id) {
            Err(FixyError::NotFound) => report.deleted.push(task.id.clone()),
            // not ownership: a Fixy item names a Fixy user
            Ok(item) if item.assignee.as_deref() != Some(me.uid.as_str()) || item.project_id != mapping.project => {
                report.unassigned.push(task.id.clone())
            }
            Ok(_) => {}
            Err(error) => return Err(error).with_context(|| format!("checking Fixy item {id} for {}", task.id)),
        }
    }

    let state = State { workspace: mapping.workspace.clone(), project: mapping.project.clone(), cursor: started };
    std::fs::write(&state_path, serde_json::to_vec(&state)?).with_context(|| format!("writing {}", state_path.display()))?;
    Ok(report)
}

fn note_reopened(store: &dyn TaskStore, task: &Task, item: &Item) -> anyhow::Result<bool> {
    let closed = task.closed_at.map_or_else(|| "closed".to_owned(), |at| at.to_rfc3339_opts(SecondsFormat::Secs, true));
    let marker = format!("(marker=fixy-reopened:{}@{closed})", item.id);
    if store.get(&task.id)?.notes.contains(&marker) {
        return Ok(false);
    }
    let note = format!(
        "[{}] The Fixy item was reopened (status {}) after this task closed. The task stays closed; reopen it to take the work back. {marker}",
        Utc::now().format("%Y-%m-%d %H:%M"),
        item.status
    );
    store.append_note(&task.id, &note)?;
    Ok(true)
}

/// Keep image references stable across repeated syncs and never overwrite a
/// different image when the order changes.
fn description(cas_dir: &Path, task_id: &str, source: &str) -> anyhow::Result<String> {
    static WEBP: LazyLock<regex::Regex> = LazyLock::new(||
        regex::Regex::new(r"(?i)data:image/webp;base64,([a-z0-9+/]+=*)").unwrap());
    if !WEBP.is_match(source) {
        return Ok(source.to_owned());
    }
    anyhow::ensure!(!task_id.is_empty() && task_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
        "invalid Fixy task id");
    let config = Config::load(cas_dir)?;
    let roots = crate::config::resolved_factory_artifact_paths(cas_dir, config.factory().artifacts_root.as_deref());
    let dir = roots.project_root.join(task_id);
    std::fs::create_dir_all(&dir)?;
    let dir = crate::config::canonical_factory_task_artifact_dir(&roots.base, &dir)
        .context("Fixy task artifact directory escapes its configured namespace")?;
    let mut result = String::new();
    let mut offset = 0;
    for image in WEBP.captures_iter(source) {
        let uri = image.get(0).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(image[1].trim_end_matches('='))
            .with_context(|| format!("invalid embedded WebP in {task_id}"))?;
        let file = dir.join(format!("fixy-{:x}.webp", Sha256::digest(&bytes)));
        let mut staging = tempfile::NamedTempFile::new_in(&dir)?;
        staging.write_all(&bytes)?;
        staging.persist(&file)?;
        result.push_str(&source[offset..uri.start()]);
        result.push_str(file.to_str().context("Fixy artifact path must be UTF-8")?);
        offset = uri.end();
    }
    result.push_str(&source[offset..]);
    Ok(result)
}

/// Copy the item's title, description, status and due date onto `task`;
/// whether anything changed. Labels other than Fixy's are kept. A `draft`
/// item blocks an open task under [`DRAFT_HOLD`]; once it is no longer a
/// draft, that hold is lifted.
fn apply(task: &mut Task, item: &Item, draft: bool, cas_dir: &Path) -> anyhow::Result<bool> {
    let description = description(cas_dir, &task.id, &item.description)?;
    let held = task.labels.iter().any(|label| label == DRAFT_HOLD);
    let hold = draft && (held || task.status == TaskStatus::Open);
    let status = match task.status {
        TaskStatus::Open if hold => TaskStatus::Blocked,
        TaskStatus::Blocked if held && !hold => TaskStatus::Open,
        status => status,
    };
    let mut labels: Vec<String> = task
        .labels
        .iter()
        .filter(|label| *label != "fixy" && *label != DRAFT_HOLD && !label.starts_with("fixy-status:") && !label.starts_with("fixy-due:"))
        .cloned()
        .collect();
    labels.push("fixy".to_owned());
    if hold {
        labels.push(DRAFT_HOLD.to_owned());
    }
    if !item.status.is_empty() {
        labels.push(format!("fixy-status:{}", item.status));
    }
    if let Some(due) = item.due_date.as_deref().filter(|due| !due.is_empty()) {
        labels.push(format!("fixy-due:{}", due.get(..10).unwrap_or(due)));
    }
    let changed = task.title != item.title || task.description != description || task.labels != labels || task.status != status;
    task.status = status;
    task.title.clone_from(&item.title);
    task.description = description;
    task.labels = labels;
    Ok(changed)
}
