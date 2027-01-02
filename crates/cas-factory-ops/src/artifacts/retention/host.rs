//! Bounded host retention. Unknown ownership, references or Git state retain bytes.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use super::super::{Application, ArtifactPolicy};
use crate::bounded_process::Command;
use crate::store::known_repos::privacy_protected;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, ensure};
use cas_store::{AgentStore, KnownRepoStore};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

const BUDGET: Duration = Duration::from_secs(20);
const ARTIFACT_DAYS: i64 = 14;
pub const PRESSURE_PERCENT: u8 = 80;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SweepReport {
    pub at: i64,
    pub applied: bool,
    pub used_percent: u8,
    pub incomplete: bool,
    pub rows: Vec<Row>,
    pub errors: Vec<String>,
    #[serde(default)]
    pub cursors: BTreeMap<PathBuf, PathBuf>,
    #[serde(default)]
    pub managed_review_reports: Vec<String>,
    /// Registered stores whose path no longer exists. They hold nothing to
    /// protect or reclaim, so they are skipped rather than failing the sweep.
    #[serde(default)]
    pub missing_stores: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub project: PathBuf,
    pub category: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub reclaimed_bytes: u64,
    pub disposition: String,
}

impl SweepReport {
    pub fn reclaimed_bytes(&self) -> u64 {
        self.rows.iter().map(|row| row.reclaimed_bytes).sum()
    }

    pub fn render(&self) -> String {
        let mut categories = BTreeMap::<(&Path, &str), (u64, u64)>::new();
        for row in &self.rows {
            let total = categories.entry((&row.project, &row.category)).or_default();
            total.0 += row.bytes;
            total.1 += row.reclaimed_bytes;
        }
        let mut out = format!("\nHost retention: reclaimed_bytes={} dry_run={} incomplete={}\n",
            self.reclaimed_bytes(), !self.applied, self.incomplete || !self.errors.is_empty());
        for ((project, category), (bytes, reclaimed)) in categories {
            out.push_str(&format!("  {} {category}: bytes={bytes} reclaimed_bytes={reclaimed}\n", project.display()));
        }
        for report in &self.managed_review_reports { out.push_str(report); }
        for error in &self.errors { out.push_str(&format!("  Preserved: {error}\n")); }
        for store in &self.missing_stores { out.push_str(&format!("  Skipped missing store: {}\n", store.display())); }
        out.push_str(&format!("HOST_RETENTION_STATUS_JSON={}\n", serde_json::to_string(self).unwrap()));
        out
    }
}

struct Project {
    root: PathBuf,
    worktree_root: PathBuf,
    worktrees: Vec<PathBuf>,
    tasks: Vec<cas_types::Task>,
    agents: Vec<cas_types::Agent>,
    artifacts: PathBuf,
}

#[derive(Default)]
struct References(String);
impl References {
    fn add(&mut self, value: impl Serialize) -> Result<()> {
        self.0.push_str(&serde_json::to_string(&value)?);
        self.0.push('\n');
        Ok(())
    }
    fn cites(&self, key: &str) -> bool { !key.is_empty() && self.0.contains(key) }
}

/// Matches many key sets against references in one pass. A key-by-key
/// `contains` rescans every byte per key, which pinned a core for minutes.
struct Citations { matcher: aho_corasick::AhoCorasick, owners: Vec<usize>, overlap: usize }
impl Citations {
    fn new<'a>(sets: impl IntoIterator<Item = &'a Vec<String>>) -> Result<Self> {
        let (owners, keys): (Vec<_>, Vec<_>) = sets.into_iter().enumerate()
            .flat_map(|(index, keys)| keys.iter().filter(|key| !key.is_empty()).map(move |key| (index, key.as_str())))
            .unzip();
        let overlap = keys.iter().map(|key| key.len()).max().unwrap_or(1) - 1;
        Ok(Self { matcher: aho_corasick::AhoCorasick::new(keys)?, owners, overlap })
    }

    /// Sets cited at or after byte `from`, including a key that straddles it.
    fn scan(&self, refs: &References, from: usize) -> BTreeSet<usize> {
        self.matcher.find_overlapping_iter(&refs.0.as_bytes()[from.saturating_sub(self.overlap)..])
            .map(|hit| self.owners[hit.pattern().as_usize()]).collect()
    }
}

/// Close citations transitively: each newly cited entry is added to `refs`,
/// and only the bytes it added are scanned again.
fn close_citations<T: Serialize>(refs: &mut References, evidence: &[(Vec<String>, T)], deadline: Instant) -> Result<BTreeSet<usize>> {
    let citations = Citations::new(evidence.iter().map(|(keys, _)| keys))?;
    let mut protected = BTreeSet::new();
    let mut scanned = 0;
    loop {
        ensure!(Instant::now() < deadline, "reference closure budget exhausted; nothing deleted");
        let fresh: Vec<_> = citations.scan(refs, scanned).into_iter().filter(|index| protected.insert(*index)).collect();
        scanned = refs.0.len();
        if fresh.is_empty() { return Ok(protected); }
        for index in fresh { refs.add(&evidence[index].1)?; }
    }
}

fn evidence_keys(store: &cas_store::SqliteArtifactStore, task: &cas_types::Task) -> Result<Vec<String>> {
    let mut keys = vec![task.id.clone()];
    for artifact in store.list_for_task(&task.id)? {
        keys.push(artifact.id);
        keys.extend([artifact.cloud_artifact_id, artifact.cloud_url, artifact.slack_permalink].into_iter().flatten());
    }
    Ok(keys)
}

fn state_dir() -> PathBuf { crate::store::known_repos::host_cas_dir().join("retention") }

pub fn last_report() -> Option<SweepReport> {
    let path = state_dir().join("last-sweep.json");
    (fs::metadata(&path).ok()?.len() <= 2 * 1024 * 1024)
        .then(|| fs::read(path).ok()).flatten()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub fn disk_percent(path: &Path) -> Option<u8> {
    let space = crate::fs_space::fs_space(path).ok()?;
    (space.total_bytes > 0).then(|| ((u128::from(space.used_bytes()) * 100) / u128::from(space.total_bytes)).min(100) as u8)
}

pub fn automatic_due(last: Option<&SweepReport>, percent: u8, idle: bool, now: i64) -> bool {
    if percent <= PRESSURE_PERCENT && !idle { return false; }
    last.is_none_or(|last| !last.applied
        || (percent > PRESSURE_PERCENT && last.used_percent <= PRESSURE_PERCENT)
        || now.saturating_sub(last.at) >= if percent > PRESSURE_PERCENT { 60 } else { 300 })
}

/// Called on the daemon's heartbeat as well as idle maintenance. The host lock
/// serializes different projects; the persisted timestamp prevents scan storms.
pub fn automatic(cas: &Path, idle: bool) {
    automatic_with_policy(&Application, cas, idle);
}

pub fn automatic_with_policy(policy: &impl ArtifactPolicy, cas: &Path, idle: bool) {
    if !policy.automatic_retention_allowed(cas) {
        return;
    }
    let percent = disk_percent(cas).unwrap_or(0).max(disk_percent(&crate::store::known_repos::host_cas_dir()).unwrap_or(0));
    if automatic_due(last_report().as_ref(), percent, idle, Utc::now().timestamp()) {
        let _ = sweep_until(policy, cas, true, Instant::now() + BUDGET);
    }
}

fn load_projects(cas: &Path, deadline: Instant, include_recent: bool) -> Result<(Vec<Project>, References, Vec<PathBuf>)> {
    let registry = crate::store::known_repos::open_host_known_repo_store()?;
    let registered = {
        let db = cas_store::shared_db::shared_connection(&crate::store::known_repos::host_cas_dir().join("cas.db"))?;
        let conn = db.try_lock().map_err(|_| anyhow::anyhow!("host registry busy"))?;
        let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='known_repos')", [], |row| row.get(0))?;
        drop(conn);
        if exists { registry.list()? } else { Vec::new() }
    };
    let mut roots: BTreeSet<_> = registered.into_iter().map(|repo| repo.path.join(".cas")).collect();
    roots.insert(cas.to_path_buf());
    ensure!(roots.len() <= 256, "registered-project inventory exceeds 256 stores");
    let mut projects = Vec::new();
    let mut refs = References::default();
    // The host registry DB usually has no project task/agent schema. Read its
    // task citations when present, without treating it as a registered project.
    let global = crate::store::known_repos::host_cas_dir();
    let global_tasks = {
        let db = cas_store::shared_db::shared_connection(&global.join("cas.db"))?;
        let conn = db.try_lock().map_err(|_| anyhow::anyhow!("host reference inventory busy"))?;
        let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='tasks')", [], |row| row.get(0))?;
        drop(conn);
        if exists { cas_store::SqliteTaskStore::open(&global)?.list_for_retention()? } else { Vec::new() }
    };
    for task in global_tasks.iter().filter(|task| !task.is_terminal() || (include_recent && task.updated_at >= Utc::now() - chrono::Duration::days(14))) { refs.add(task)?; }
    let mut seen = BTreeSet::new();
    let mut missing = Vec::new();
    for root in roots {
        ensure!(Instant::now() < deadline, "reference inventory budget exhausted; nothing deleted");
        // A registered store whose path is gone (a closed task's scratch repo)
        // has no tasks or citations to read; one such row must not stall
        // retention for every other store. Present but unreadable stores still
        // fail the inventory, because their citations could protect evidence.
        if root != cas {
            for file in ["cas.db", "config.toml", "config.yaml"] {
                ensure!(!privacy_protected(&root.join(file)),
                    "privacy-protected registered store {} was not scanned", root.display());
            }
        }
        let root = match root.canonicalize() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && root != cas => { missing.push(root); continue; }
            canonical => canonical.with_context(|| format!("unreadable registered store {}", root.display()))?,
        };
        checked_exists(&root)?;
        if !seen.insert(root.clone()) { continue; }
        let worktree_root = crate::config::worktree_root_for_cas_root(&root);
        let worktrees = children(&worktree_root)?;
        let worktree_root = worktree_root.canonicalize().unwrap_or(worktree_root);
        for category in ["scratch", "review-scratch"] {
            checked_exists(&root.join(category))?;
        }
        ensure!(root.join("cas.db").is_file(), "registered store has no database: {}", root.display());
        let tasks = cas_store::SqliteTaskStore::open(&root)?.list_for_retention()?;
        for task in tasks.iter().filter(|task| !task.is_terminal() || (include_recent && task.updated_at >= Utc::now() - chrono::Duration::days(14))) { refs.add(task)?; }
        // Publication events and their task records carry portable references.
        let mut releases = BTreeSet::new();
        for release in cas_store::quality_release_events(&root)? {
            if !releases.insert(release.release_version.clone().unwrap_or_else(|| release.id.clone())) { continue; }
            if releases.len() > 3 { break; }
            refs.add((&release.task_id, &release.release_version, &release.local_note, &release.title, &release.link))?;
            if let Some(id) = &release.task_id
                && let Some(task) = tasks.iter().find(|task| &task.id == id) { refs.add(task)?; }
        }
        // Immutable release closeouts include no-code proofs and reviewed ledgers.
        let db = cas_store::shared_db::shared_connection(&root.join("cas.db"))?;
        let conn = db.try_lock().map_err(|_| anyhow::anyhow!("release evidence busy at {}", root.display()))?;
        for (table, order) in [("release_reconcile_operations", "rowid"), ("qa_batch_receipts", "recorded_at")] {
            let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [table], |row| row.get(0))?;
            if exists {
                let mut statement = conn.prepare(&format!("SELECT receipt_json FROM {table} ORDER BY {order} DESC LIMIT 3"))?;
                for value in statement.query_map([], |row| row.get::<_, String>(0))? {
                    let value = value?;
                    let _: serde_json::Value = serde_json::from_str(&value)?;
                    refs.0.push_str(&value);
                }
            }
        }
        drop(conn);
        let config = crate::config::Config::load(&root)?;
        let base = crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
        let artifacts = crate::config::project_factory_artifacts_root(&root, &base);
        // Validate the unresolved namespace: canonicalizing first hides links
        // into another project's evidence (including links in its ancestors).
        checked_exists(&artifacts)?;
        let artifacts = artifacts.canonicalize().unwrap_or(artifacts);
        let agents = cas_store::SqliteAgentStore::open(&root)?.list(None)?;
        projects.push(Project { root, worktree_root, worktrees, tasks, agents, artifacts });
    }
    // Close citations transitively: live task -> old task -> published alias ->
    // another task. A terminal intermediary must not sever evidence protection.
    let mut evidence: Vec<_> = global_tasks.iter().map(|task| (vec![task.id.clone()], task)).collect();
    for project in &projects {
        let store = cas_store::SqliteArtifactStore::open(&project.root)?;
        for task in &project.tasks { evidence.push((evidence_keys(&store, task)?, task)); }
    }
    close_citations(&mut refs, &evidence, deadline)?;
    Ok((projects, refs, missing))
}

/// Explicit regenerable-file cleanup shares live/release reference protection,
/// independently of the longer whole-directory and recent-note windows.
pub fn protected_tasks(cas: &Path) -> Result<BTreeSet<String>> {
    let (projects, refs, _) = load_projects(cas, Instant::now() + BUDGET, false)?;
    let mut protected = BTreeSet::new();
    for project in projects {
        let store = cas_store::SqliteArtifactStore::open(&project.root)?;
        let keys = project.tasks.iter().map(|task| evidence_keys(&store, task)).collect::<Result<Vec<_>>>()?;
        protected.extend(Citations::new(&keys)?.scan(&refs, 0).into_iter().map(|index| project.tasks[index].id.clone()));
    }
    Ok(protected)
}

#[derive(Clone, Serialize, Deserialize)]
struct Candidate {
    project: PathBuf,
    category: String,
    path: PathBuf,
    keys: Vec<String>,
    #[serde(default)]
    preserve: Option<String>,
}

fn cited(candidate: &Candidate, refs: &References) -> bool {
    // Build outputs are regenerable even when a task cites their paths.
    candidate.category != "targets"
        && (refs.cites(&candidate.path.to_string_lossy()) || candidate.keys.iter().any(|key| refs.cites(key)))
}

/// Validate a retention path before traversal. Missing prefixes are safe to
/// skip. Links, protected paths and inaccessible prefixes invalidate the scan.
pub fn checked_exists(path: &Path) -> Result<bool> {
    ensure!(path.is_absolute() && !path.components().any(|part| matches!(part, std::path::Component::ParentDir)), "non-canonical retention path");
    ensure!(!privacy_protected(path), "privacy-protected retention path: {}", path.display());
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        match fs::symlink_metadata(&prefix) {
            Ok(metadata) => ensure!(!metadata.is_symlink(), "symlinked retention path: {}", prefix.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

fn children(path: &Path) -> Result<Vec<PathBuf>> {
    if !checked_exists(path)? { return Ok(Vec::new()); }
    fs::read_dir(path)?.map(|entry| {
        let path = entry?.path();
        ensure!(!privacy_protected(&path), "privacy-protected retention path: {}", path.display());
        Ok(path)
    }).collect()
}

fn git(path: &Path, args: &[&str], deadline: Instant) -> Result<String> {
    let remaining = deadline.saturating_duration_since(Instant::now()).min(Duration::from_secs(1));
    ensure!(!remaining.is_zero(), "Git probe budget exhausted");
    let output = crate::bounded_process::run_command(
        Command::new("git").arg("-C").arg(path).args(args).env("GIT_OPTIONAL_LOCKS", "0")
            .env_remove("GIT_DIR").env_remove("GIT_WORK_TREE").env_remove("GIT_INDEX_FILE").env_remove("GIT_COMMON_DIR"),
        crate::bounded_process::Deadline::after(remaining), remaining,
    ).map_err(|error| anyhow::anyhow!("Git state unavailable: {error:?}"))?;
    ensure!(output.status.success(), "Git state unavailable: {}", String::from_utf8_lossy(&output.stderr));
    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

struct Tree { bytes: u64, newest: SystemTime, repositories: Vec<PathBuf> }

fn check_repository(repo: &Path, deadline: Instant) -> Result<()> {
    ensure!(git(repo, &["rev-list", "--count", "HEAD", "--not", "--remotes"], deadline)? == "0", "unpushed commits");
    ensure!(git(repo, &["status", "--porcelain=v1", "--untracked-files=all"], deadline)?.is_empty(), "dirty source");
    Ok(())
}

fn inspect_tree(path: &Path, deadline: Instant, exclude: Option<&Path>) -> Result<Tree> {
    checked_exists(path)?;
    let mut tree = Tree { bytes: 0, newest: SystemTime::UNIX_EPOCH, repositories: Vec::new() };
    let mut entries = walkdir::WalkDir::new(path).follow_links(false).into_iter();
    while let Some(entry) = entries.next() {
        ensure!(Instant::now() < deadline, "tree inventory budget exhausted");
        let entry = entry?;
        if exclude == Some(entry.path()) { entries.skip_current_dir(); continue; }
        // Nested links are retained rather than trusting an age from a target.
        ensure!(!entry.file_type().is_symlink(), "symlink inside retention tree");
        let metadata = entry.metadata()?;
        tree.newest = tree.newest.max(metadata.modified()?);
        if entry.file_name() == ".git" {
            let repo = entry.path().parent().context("Git parent missing")?;
            check_repository(repo, deadline)?;
            tree.repositories.push(repo.to_path_buf());
            if entry.file_type().is_dir() { entries.skip_current_dir(); }
        } else if metadata.is_file() { tree.bytes = tree.bytes.saturating_add(metadata.len()); }
    }
    Ok(tree)
}

fn candidates(
    policy: &impl ArtifactPolicy,
    project: &Project,
    now: DateTime<Utc>,
    deadline: Instant,
) -> Result<Vec<(Candidate, Duration)>> {
    let mut found = Vec::new();
    let artifacts = cas_store::SqliteArtifactStore::open(&project.root)?;
    for task in &project.tasks {
        ensure!(Path::new(&task.id).components().count() == 1 && !task.id.starts_with('.'), "invalid task directory");
        let mut keys = vec![task.id.clone()];
        for artifact in artifacts.list_for_task(&task.id)? {
            keys.push(artifact.id);
            keys.extend([artifact.cloud_artifact_id, artifact.cloud_url, artifact.slack_permalink].into_iter().flatten());
        }
        found.push((Candidate { project: project.root.clone(), category: "artifacts".into(), path: project.artifacts.join(&task.id), keys,
            preserve: (!(task.is_terminal() && task.closed_at.is_some_and(|closed| now.signed_duration_since(closed).num_days() >= ARTIFACT_DAYS)))
                .then(|| "task is live, recently closed or has unknown close date".into()) }, Duration::from_secs(14 * 86400)));
    }
    for path in children(&project.artifacts)? {
        if !project.tasks.iter().any(|task| path.file_name().and_then(|name| name.to_str()) == Some(task.id.as_str())) {
            found.push((Candidate { project: project.root.clone(), category: "artifacts".into(),
                keys: vec![path.file_name().unwrap_or_default().to_string_lossy().into_owned()], path,
                preserve: Some("unknown task owner".into()) }, Duration::ZERO));
        }
    }
    for category in ["scratch", "review-scratch"] {
        'scratch: for path in children(&project.root.join(category))? {
            // Managed proof trees require their own dispatch, lease and source
            // checks; generic age-based deletion must never bypass them.
            if category == "review-scratch" && fs::symlink_metadata(&path)?.is_dir() {
                if checked_exists(&path.join("owner.json"))? { continue; }
                for child in children(&path)? {
                    if fs::symlink_metadata(&child)?.is_dir() && checked_exists(&child.join("owner.json"))? {
                        continue 'scratch;
                    }
                }
            }
            let mut keys = Vec::new();
            if let Some(id) = path.file_name().and_then(|name| name.to_str()) {
                keys.extend(project.tasks.iter().filter(|task| id.contains(&task.id)).map(|task| task.id.clone()));
            }
            found.push((Candidate { project: project.root.clone(), category: category.into(), path, keys, preserve: None }, Duration::from_secs(86400)));
        }
    }
    for path in &project.worktrees {
        if Instant::now() >= deadline { break; }
        let md = fs::symlink_metadata(path)?;
        if md.is_symlink() {
            found.push((Candidate { project: project.root.clone(), category: "worktrees".into(),
                path: path.clone(), keys: Vec::new(), preserve: Some("symlinked worktree".into()) }, Duration::ZERO));
            continue;
        }
        if !md.is_dir() || !checked_exists(&path.join(".git"))? { continue; }
        let worker = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
        let branch = git(path, &["branch", "--show-current"], deadline)?;
        let owners: Vec<_> = project.agents.iter().filter(|agent| agent.name == worker
            || agent.metadata.get("clone_path").is_some_and(|value| Path::new(value) == path)).collect();
        // Missing registry evidence is unknown ownership, even on a factory
        // branch; an unregistered harness may be about to open its target.
        let preserve = (owners.is_empty() || owners.into_iter().any(|agent| policy.supervision_is_live(agent)))
            .then(|| "owner is live or cannot be established as retired".to_string());
        let keys = vec![worker.to_string(), branch];
        let source = Candidate { project: project.root.clone(), category: "worktrees".into(), path: path.clone(), keys: keys.clone(), preserve: preserve.clone() };
        // Build output is regenerable even when an unpushed source branch is kept.
        found.push((Candidate { project: project.root.clone(), category: "targets".into(), path: crate::factory_scratch::worker_target_dir(path), keys, preserve }, Duration::ZERO));
        found.push((source, Duration::ZERO));
    }
    Ok(found)
}

fn drain(directory: &Path, candidate: &Candidate, refs: &References, lock: &File, deadline: Instant, row: &mut Row) -> Result<()> {
    checked_exists(directory)?;
    let data = directory.join("data");
    ensure!(!fs::symlink_metadata(&data)?.file_type().is_symlink(), "symlinked trash data");
    ensure!(!cited(candidate, refs), "cited by live work or retained releases");
    ensure!(!crate::host::host().review_output_in_use_until(directory, lock, deadline), "live or unverifiable native process");
    // This boundary also handles trash left by an interrupted sweep. Do not
    // reuse a pre-rename cleanliness snapshot when deleting its source bytes.
    inspect_tree(&data, deadline, None)?;
    // Each successful unlink is accounted even if a later unlink fails.
    row.disposition = "reclaimed".into();
    for entry in walkdir::WalkDir::new(&data).follow_links(false).contents_first(true) {
        if Instant::now() >= deadline { row.disposition = "pending (budget exhausted)".into(); break; }
        let entry = entry?;
        let bytes = if entry.file_type().is_file() { entry.metadata()?.len() } else { 0 };
        if entry.file_type().is_dir() { fs::remove_dir(entry.path())?; }
        else { fs::remove_file(entry.path())?; }
        row.reclaimed_bytes = row.reclaimed_bytes.saturating_add(bytes);
    }
    if !data.exists() {
        fs::remove_file(directory.join("owner.json"))?;
        fs::remove_dir(directory)?;
    }
    Ok(())
}

fn validate_candidate(candidate: &Candidate, projects: &[Project]) -> Result<bool> {
    let project = projects.iter().find(|project| project.root == candidate.project).context("unregistered trash owner")?;
    let valid = match candidate.category.as_str() {
        "artifacts" => candidate.path.parent() == Some(project.artifacts.as_path()),
        "scratch" | "review-scratch" => candidate.path.parent() == Some(project.root.join(&candidate.category).as_path()),
        "worktrees" => candidate.path.parent() == Some(project.worktree_root.as_path()),
        "targets" => candidate.keys.first().is_some_and(|worker| {
            Path::new(worker).components().count() == 1
                && !worker.starts_with('.')
                && crate::factory_scratch::worker_target_dir(&project.worktree_root.join(worker)) == candidate.path
        }),
        _ => false,
    };
    ensure!(valid, "trash candidate escapes its category");
    checked_exists(&candidate.path)
}

/// Folders OpenCode checks kept in the host's own `.cas` before they used
/// temporary ones. The host may also run a factory, whose names stay.
const OPENCODE_CHECKS: [&str; 4] = ["flag-check", "login-check", "model-list", "settings"];
/// An unregistered worker may still run, and macOS cannot find it by name.
const OPENCODE_QUIET: Duration = Duration::from_secs(86400);

/// Each OpenCode agent's database holds a copy of the user's logins, and agy over
/// ACP keeps a private settings folder. Shutdown deletes both; this deletes those of agents that ended any other way.
fn remove_opencode_databases(policy: &impl ArtifactPolicy, root: &Path, agents: Option<&[cas_types::Agent]>, apply: bool, report: &mut SweepReport) -> Result<()> {
    for agents_folder in cas_pty::opencode::AGENT_FOLDERS {
    let folder = root.join(agents_folder);
    let found = children(&folder)?;
    if apply && !found.is_empty() { cas_pty::opencode::close_agent_folders(&folder)?; }
    for path in found {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { continue };
        let kept = match agents {
            Some(agents) => agents.iter().any(|agent| agent.name == name && policy.supervision_is_live(agent)),
            None => !OPENCODE_CHECKS.contains(&name),
        };
        if kept || !fs::symlink_metadata(&path)?.is_dir()
            || cas_runtime::agent_liveness::find_worker_pid(&cas_runtime::agent_liveness::RealProcessTable, name).is_some()
        { continue; }
        let (mut bytes, mut newest) = (0, SystemTime::UNIX_EPOCH);
        for entry in walkdir::WalkDir::new(&path) {
            let metadata = entry?.metadata()?;
            newest = newest.max(metadata.modified()?);
            if metadata.is_file() { bytes += metadata.len(); }
        }
        if SystemTime::now().duration_since(newest).unwrap_or_default() < OPENCODE_QUIET { continue; }
        if apply { fs::remove_dir_all(&path)?; }
        report.rows.push(Row { project: root.to_path_buf(), category: agents_folder.split('/').next().unwrap_or_default().into(), bytes,
            reclaimed_bytes: if apply { bytes } else { 0 },
            disposition: if apply { "reclaimed" } else { "reclaimable" }.into(), path });
    }
    }
    Ok(())
}

pub fn sweep(cas: &Path, apply: bool) -> Result<SweepReport> {
    sweep_until(&Application, cas, apply, Instant::now() + BUDGET)
}

pub fn preview(cas: &Path, deadline: Instant) -> Result<SweepReport> {
    crate::store::known_repos::bounded_registry_read(cas, deadline, move |cas| {
        sweep_until(&Application, cas, false, deadline)
    }).context("host retention preview unavailable within the report budget")?
}

/// Directories a sweep would reclaim now, largest first, from a scan bounded
/// by `budget`. Empty when the scan finds nothing or cannot run.
pub fn reclaimable_by_size(cas: &Path, budget: Duration) -> Vec<(PathBuf, u64)> {
    let Ok(report) = preview(cas, Instant::now() + budget) else { return Vec::new() };
    let mut found: Vec<_> = report.rows.into_iter()
        .filter(|row| row.disposition == "reclaimable" && row.bytes > 0)
        .map(|row| (row.path, row.bytes)).collect();
    found.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
    found
}

pub fn sweep_until(
    policy: &impl ArtifactPolicy,
    cas: &Path,
    apply: bool,
    deadline: Instant,
) -> Result<SweepReport> {
    let state = state_dir();
    checked_exists(&state)?;
    // Preview uses a temporary lease descriptor and never creates host state.
    if apply { fs::create_dir_all(&state)?; }
    checked_exists(&state.join("sweep.lock"))?;
    let lock = if apply {
        let lock = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(state.join("sweep.lock"))?;
        lock.try_lock_exclusive().context("host retention already running")?;
        lock
    } else { tempfile::tempfile()? };
    let previous = last_report();
    let mut report = SweepReport { cursors: previous.as_ref().map(|report| report.cursors.clone()).unwrap_or_default(), at: Utc::now().timestamp(), applied: apply, used_percent: disk_percent(cas).unwrap_or(0).max(disk_percent(&crate::store::known_repos::host_cas_dir()).unwrap_or(0)), ..Default::default() };
    let (mut projects, refs) = match load_projects(cas, deadline, true) {
        Ok((projects, refs, missing)) => { report.missing_stores = missing; (projects, refs) }
        Err(error) => { report.errors.push(error.to_string()); report.incomplete = true; if apply { persist(&report)?; } return Ok(report); }
    };
    // Resume after the previous project's final candidate, so a large or
    // unreadable first project cannot starve every other registered root.
    if let Some(index) = previous.as_ref().and_then(|report| report.rows.last())
        .and_then(|row| projects.iter().position(|project| project.root == row.project)) {
        let count = projects.len();
        projects.rotate_left((index + 1) % count);
    }
    let host = crate::store::known_repos::host_cas_dir();
    let host = host.canonicalize().unwrap_or(host);
    let mut stores: Vec<_> = projects.iter().map(|project| (project.root.as_path(), Some(project.agents.as_slice()))).collect();
    if !stores.iter().any(|(root, _)| *root == host) { stores.push((&host, None)); }
    for (root, agents) in stores {
        if let Err(error) = remove_opencode_databases(policy, root, agents, apply, &mut report) {
            report.errors.push(format!("{}: {error}", root.display()));
        }
    }
    let trash = state.join("trash");
    if apply {
        for directory in children(&trash)? {
            if Instant::now() >= deadline { report.incomplete = true; break; }
            let attempt = (|| -> Result<()> {
                checked_exists(&directory)?;
                let marker = directory.join("owner.json");
                checked_exists(&marker)?;
                ensure!(fs::metadata(&marker)?.len() <= 64 * 1024, "oversized trash marker");
                let candidate: Candidate = serde_json::from_slice(&fs::read(marker)?)?;
                validate_candidate(&candidate, &projects)?;
                let mut row = Row { project: candidate.project.clone(), category: candidate.category.clone(), path: candidate.path.clone(), bytes: 0, reclaimed_bytes: 0, disposition: String::new() };
                if let Err(error) = drain(&directory, &candidate, &refs, &lock, deadline, &mut row) { row.disposition = format!("retained: {error}"); }
                row.bytes = row.reclaimed_bytes;
                report.rows.push(row);
                Ok(())
            })();
            if let Err(error) = attempt { report.errors.push(format!("{}: {error}", directory.display())); }
        }
    }
    for project in &projects {
        if Instant::now() >= deadline { report.incomplete = true; break; }
        let reviews = crate::host::host().collect_review_scratch(
            &project.root, apply, Some(deadline));
        report.incomplete |= reviews.incomplete;
        report.rows.extend(reviews.rows.iter().map(|row| Row {
            project: project.root.clone(), category: "review-scratch".into(),
            path: row.path.clone(), bytes: row.bytes, reclaimed_bytes: row.reclaimed_bytes,
            disposition: row.disposition.clone(),
        }));
        report.managed_review_reports.push(reviews.rendered);
        let mut found = match candidates(policy, project, Utc::now(), deadline) {
            Ok(found) => found,
            Err(error) => {
                report.incomplete = true;
                report.errors.push(format!("{}: {error}", project.root.display()));
                continue;
            }
        };
        found.sort_by(|a, b| (a.0.category == "worktrees", &a.0.path).cmp(&(b.0.category == "worktrees", &b.0.path)));
        if let Some(start) = report.cursors.get(&project.root)
            .and_then(|cursor| found.iter().position(|(candidate, _)| candidate.path == *cursor)) {
            let count = found.len();
            found.rotate_left((start + 1) % count);
        }
        for (candidate, age) in found {
            if report.rows.len() >= 256 || Instant::now() >= deadline { report.incomplete = true; break; }
            report.cursors.insert(project.root.clone(), candidate.path.clone());
            let exists = validate_candidate(&candidate, &projects);
            if matches!(exists, Ok(false)) { continue; }
            let mut row = Row { project: candidate.project.clone(), category: candidate.category.clone(), path: candidate.path.clone(), bytes: 0, reclaimed_bytes: 0, disposition: String::new() };
            let attempt = (|| -> Result<()> {
                exists?;
                let excluded = (candidate.category == "worktrees").then(|| crate::factory_scratch::worker_target_dir(&candidate.path));
                let tree = inspect_tree(&candidate.path, deadline.min(Instant::now() + Duration::from_secs(2)), excluded.as_deref())?;
                row.bytes = tree.bytes;
                ensure!(!cited(&candidate, &refs), "cited by live work or retained releases");
                ensure!(candidate.preserve.is_none(), "{}", candidate.preserve.as_deref().unwrap_or_default());
                ensure!(SystemTime::now().duration_since(tree.newest).unwrap_or_default() >= age, "inside retention window");
                ensure!(!crate::host::host().review_output_in_use_until(&candidate.path, &lock, deadline), "live or unverifiable native process");
                if apply {
                    if candidate.category == "worktrees" {
                        ensure!(!checked_exists(&crate::factory_scratch::worker_target_dir(&candidate.path))?, "worker output pending reclamation");
                    }
                    // Inventory and native process probes may take time. Check
                    // source again at mutation, including untracked files hidden
                    // by local Git configuration. Existing worktrees are removed
                    // by Git without force so it also rechecks their source.
                    let mut repositories = tree.repositories;
                    repositories.sort_by_key(|repo| std::cmp::Reverse(repo.components().count()));
                    for repo in repositories {
                        check_repository(&repo, deadline)?;
                        if fs::symlink_metadata(repo.join(".git"))?.is_file() {
                            git(project.root.parent().context("project parent")?,
                                &["worktree", "remove", repo.to_str().context("non-UTF-8 checkout")?], deadline)?;
                        }
                    }
                    if !checked_exists(&candidate.path)? {
                        row.reclaimed_bytes = tree.bytes;
                        row.disposition = "reclaimed".into();
                        return Ok(());
                    }
                    let directory = trash.join(uuid::Uuid::new_v4().to_string());
                    checked_exists(&directory)?;
                    fs::create_dir_all(&directory)?;
                    let mut marker = File::create(directory.join("owner.json"))?;
                    serde_json::to_writer(&mut marker, &candidate)?;
                    marker.sync_all()?;
                    drop(marker);
                    fs::rename(&candidate.path, directory.join("data"))?;
                    drain(&directory, &candidate, &refs, &lock, deadline, &mut row)?;
                } else { row.disposition = "reclaimable".into(); }
                Ok(())
            })();
            if let Err(error) = attempt {
                report.incomplete |= error.to_string().contains("budget exhausted");
                row.disposition = format!("retained: {error}");
            }
            report.rows.push(row);
        }
    }
    report.incomplete |= Instant::now() >= deadline;
    if apply { persist(&report)?; }
    Ok(report)
}

fn persist(report: &SweepReport) -> Result<()> {
    let state = state_dir();
    let bytes = serde_json::to_vec(report)?;
    checked_exists(&state.join("sweeps.jsonl"))?;
    checked_exists(&state.join("last-sweep.json"))?;
    let mut log = fs::OpenOptions::new().create(true).append(true).open(state.join("sweeps.jsonl"))?;
    log.write_all(&bytes)?;
    log.write_all(b"\n")?;
    log.sync_data()?;
    if report.applied {
        let mut file = tempfile::NamedTempFile::new_in(&state)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(state.join("last-sweep.json"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn gc_preview_preserves_evidence_when_a_sibling_is_protected() {
        use crate::store::known_repos::{
            ensure_host_schema, forget_known_repo_row_exact, open_host_known_repo_store,
        };

        crate::test_env_guard::TestEnvGuard::run_with_temp_home(|home| {
            ensure_host_schema().unwrap();
            let store = open_host_known_repo_store().unwrap();
            let current = home.join("work/current/.cas");
            fs::create_dir_all(&current).unwrap();
            for sibling in [home.join("Documents/old"), home.join("alias")] {
                store.upsert(&sibling).unwrap();
                if sibling.ends_with("alias") {
                    std::os::unix::fs::symlink(home.join("Documents/old"), &sibling).unwrap();
                }
                let report = preview(&current, Instant::now() + BUDGET).unwrap();
                assert!(report.incomplete && report.rows.is_empty());
                assert!(report.missing_stores.is_empty());
                assert!(report.errors.iter().any(|error| error.contains("privacy-protected")));
                forget_known_repo_row_exact(&sibling).unwrap();
            }
            let sibling = home.join("sibling");
            let worktrees = sibling.join(".cas/worktrees");
            store.upsert(&sibling).unwrap();
            for link in [worktrees.clone(), worktrees.join("worker")] {
                fs::create_dir_all(link.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(home.join("Documents/old"), &link).unwrap();
                let report = preview(&current, Instant::now() + BUDGET).unwrap();
                assert!(report.incomplete && report.rows.is_empty(), "{report:?}");
                assert!(report.errors.iter().any(|error| error.contains("privacy-protected")
                    && error.contains(link.to_str().unwrap())), "{report:?}");
                fs::remove_file(link).unwrap();
            }
        });
    }

    /// An idle backend's sweep once matched ~40k keys one `contains` at a time
    /// over ~100 MB of references and held a core for minutes past its budget.
    #[test]
    fn citation_closure_scans_references_once_not_once_per_key() {
        let mut refs = References("x".repeat(32 << 20) + "ev00000");
        let evidence: Vec<_> = (0..20_000)
            .map(|i| (vec![format!("ev{i:05}")], if i < 10 { format!("ev{:05}", i + 1) } else { String::new() }))
            .collect();
        let protected = close_citations(&mut refs, &evidence, Instant::now() + BUDGET).unwrap();
        assert_eq!(protected, (0..=10).collect::<BTreeSet<usize>>());
    }
}
