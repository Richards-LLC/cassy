use crate::qa_batch::ReleaseScope;
use std::collections::BTreeMap;
use crate::store::open_task_store;
#[cfg(test)]
use crate::store::open_agent_store;
use anyhow::{Context, Result, ensure};
use clap::Args;
use cas_types::{TaskStatus, TaskType};
use serde::{Deserialize, Serialize};
use crate::bounded_process::Command;
use std::{
    fs,
    path::{Path, PathBuf}};

#[derive(Debug, Args)]
pub struct InventoryArgs {
    /// Portable ReleaseScope JSON identifying an exact released commit
    #[arg(long)]
    scope: PathBuf,
}

#[derive(Debug, Args)]
pub struct PreviewArgs {
    /// Replay an exact portable scope, including a historical published release
    #[arg(long, conflicts_with_all = ["commit", "version", "inputs", "train"])]
    scope: Option<PathBuf>,
    #[arg(long, required_unless_present = "scope")]
    commit: Option<String>,
    #[arg(long, required_unless_present = "scope")]
    version: Option<String>,
    #[arg(long)]
    inputs: Option<PathBuf>,
    #[arg(long)]
    train: Option<String>,
}

/// Writes no task, receipt, operation, sync-queue, ledger-cache or notification
/// row and leaves every existing store file byte-identical. The store is read
/// through ordinary SQLite read-only connections with normal locking (never
/// `immutable`, which is unsafe on a changing live database), so SQLite may
/// create its `cas.db-shm`/`cas.db-wal` coordination sidecars when they are
/// absent and the directory is writable (sqlite.org/wal.html#read_only_databases;
/// GH #1859, cas-632d evidence: only a new 32 KiB SHM and an empty WAL).
pub fn preview(args: &PreviewArgs, root: &Path) -> Result<()> {
    println!("{}", serde_json::to_string(&preview_release_close(args, root)?)?);
    Ok(())
}

fn preview_release_close(args: &PreviewArgs, root: &Path) -> Result<ReleasePreview> {
    let store = PreviewStore::open(root)?;
    let root = store.root.as_path();
    let repo = PathBuf::from(git(&std::env::current_dir()?, &["rev-parse", "--show-toplevel"])?);
    let mut scope = if let Some(path) = &args.scope {
        serde_json::from_slice(&fs::read(path)?)?
    } else {
        cut_scope(root, &repo, args.commit.as_deref().context("commit required")?,
            args.version.as_deref().context("version required")?, args.train.as_deref(), args.inputs.as_deref())?
    };
    if args.scope.is_some() { scope.bind_reports(root).map_err(anyhow::Error::msg)?; }
    preview_scope(root, &repo, scope)
}

/// cas-8e1b: a candidate reads with its own schema. When the live store's
/// applied migrations lag the candidate's, preview reads a private SQLite
/// backup migrated to that schema; the live store is only read.
struct PreviewStore {
    root: PathBuf,
    _snapshot: Option<tempfile::TempDir>,
}

impl PreviewStore {
    fn open(live: &Path) -> Result<Self> {
        if !crate::migration::check_migrations_read_only(live)?.has_pending() {
            return Ok(Self { root: live.to_path_buf(), _snapshot: None });
        }
        let config = crate::config::Config::load(live)?;
        let parent = crate::config::resolved_factory_artifact_paths(
            live, config.factory().artifacts_root.as_deref()).project_root;
        fs::create_dir_all(&parent)?;
        let snapshot = tempfile::Builder::new().prefix("release-preview-").tempdir_in(&parent)?;
        // A relocated store belongs to no repository; its repository is the
        // caller's (cas-afdf). Stop Git discovery from adopting an enclosing one.
        fs::write(snapshot.path().join(".git"), "release preview snapshot: not a repository\n")?;
        let root = snapshot.path().join(".cas");
        fs::create_dir(&root)?;
        // Relocation loses unpinned Git/folder identity. Keep the live settings
        // verbatim and pin only this private document, before migrations run.
        let mut snapshot_config = match fs::read_to_string(live.join("config.toml")) {
            Ok(contents) => contents.parse::<toml_edit::DocumentMut>()?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml_edit::DocumentMut::new(),
            Err(error) => return Err(error.into()),
        };
        if let Some(identity) = crate::cloud::resolve_canonical_id(live) {
            snapshot_config["project"]["canonical_id"] = toml_edit::value(identity);
        }
        fs::write(root.join("config.toml"), snapshot_config.to_string())?;
        // Other store files stay the live ones; database and config are private.
        for entry in fs::read_dir(live)? {
            let name = entry?.file_name();
            if ["config.toml", "cas.db", "cas.db-wal", "cas.db-shm", "cas.db-journal"].iter().any(|private| name == *private) { continue; }
            if name == "verification-candidates" {
                relocate_candidates(&live.join(&name), &root.join(&name), live, &root)?;
            } else {
                crate::accounts::symlink(&live.join(&name), &root.join(&name))?;
            }
        }
        // One consistent read; a paged backup restarts on every live write.
        rusqlite::Connection::open_with_flags(live.join("cas.db"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
            .execute("VACUUM INTO ?1", [root.join("cas.db").to_string_lossy().as_ref()])?;
        crate::migration::run_migrations(&root, false)?;
        ensure!(crate::cloud::resolve_canonical_id(&root) == crate::cloud::resolve_canonical_id(live),
            "release preview snapshot does not resolve the live project identity; pin [project] canonical_id");
        Ok(Self { root, _snapshot: Some(snapshot) })
    }
}

/// A candidate manifest binds the store it was prepared in (cas-afdf replay
/// contract); rebind only that path so the snapshot validates it unchanged.
fn relocate_candidates(from: &Path, to: &Path, live: &Path, snapshot: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        let (source, target) = (from.join(&name), to.join(&name));
        if source.is_dir() {
            relocate_candidates(&source, &target, live, snapshot)?;
            continue;
        }
        let mut manifest = fs::read(&source)?;
        if name == "candidate.json"
            && let Ok(mut value) = serde_json::from_slice::<serde_json::Value>(&manifest)
            && value["cas_root"] == serde_json::json!(live)
        {
            value["cas_root"] = serde_json::json!(snapshot);
            manifest = serde_json::to_vec(&value)?;
        }
        fs::write(target, manifest)?;
    }
    Ok(())
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReleasePreview {
    scope: ReleaseScope,
    members: usize,
    would_close: usize,
    would_hold: usize,
    already_closed: usize,
    not_eligible: usize,
    by_reason: BTreeMap<String, usize>,
    review_missing: Vec<String>,
    #[serde(default)]
    lane_ci_missing: Vec<String>,
    members_by_id: BTreeMap<String, crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose>,
    #[serde(default)]
    candidate_build_seconds: u64,
}

impl ReleasePreview {
    pub(crate) fn from_members(scope: ReleaseScope, members_by_id: BTreeMap<String,
        crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose>) -> Self {
        use crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose;
        let mut value = Self { scope, members: members_by_id.len(), would_close: 0,
            would_hold: 0, already_closed: 0, not_eligible: 0, by_reason: BTreeMap::new(),
            review_missing: vec![], lane_ci_missing: vec![], members_by_id, candidate_build_seconds: 0 };
        for (id, outcome) in &value.members_by_id {
            let reason = match outcome {
                CassyMergeClose::Closed { .. } => { value.would_close += 1; "WOULD_CLOSE" }
                CassyMergeClose::AlreadyClosed => { value.already_closed += 1; "ALREADY_CLOSED" }
                CassyMergeClose::NotEligible => { value.not_eligible += 1; "NOT_ELIGIBLE" }
                CassyMergeClose::Held(reason) => {
                    value.would_hold += 1;
                    let code = reason.split(':').next().unwrap_or(reason).trim();
                    if code == "REVIEW_MISSING" { value.review_missing.push(id.clone()); }
                    if code == "LANE_CI_MISSING" { value.lane_ci_missing.push(id.clone()); }
                    if code == "RELEASE_MEMBER_HELD" { reason.as_str() } else { code }
                }
            };
            *value.by_reason.entry(reason.to_string()).or_default() += 1;
        }
        value
    }


}

fn preview_scope(root: &Path, repo: &Path, scope: ReleaseScope) -> Result<ReleasePreview> {
    let inventory = crate::qa_batch::resolve_release_inventory(root, repo, &scope).map_err(anyhow::Error::msg)?;
    let members = crate::cli::root_workflow_hooks::preview_release(root, repo, &inventory).map_err(anyhow::Error::msg)?;
    Ok(ReleasePreview::from_members(scope, members))
}

fn cut_scope(root: &Path, repo: &Path, commit: &str, version: &str, train: Option<&str>, inputs: Option<&Path>) -> Result<ReleaseScope> {
    ensure!(version_ok(version), "expected version x.y.z");
    ensure!(commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()), "release commit must be a full SHA");
    let audit = inputs.map(|path| read_cut_inputs(path, repo, commit)).transpose()?;
    let mut scope = super::release_adapters::tag_scope(root, repo, None, train.unwrap_or(""), &format!("v{version}"), commit, audit.as_ref())?;
    scope.release_tag = None;
    scope.constituent_epic_ids = train.map(|id| vec![id.to_string()]).unwrap_or_default();
    Ok(scope)
}

// gate[G-121 release-verdict]: Exact-commit release input audit
fn read_cut_inputs(path: &Path, repo: &Path, commit: &str) -> Result<ReleaseInputs> {
    let audit: ReleaseInputs = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(!audit.checked_sha.is_empty(), crate::gates::tag("G-121", "release input audit has no checked_sha"));
    ensure!(audit.checked_sha == commit || git(repo, &["rev-parse", &format!("{commit}^1")]).ok().as_deref() == Some(audit.checked_sha.as_str()),
        crate::gates::tag("G-121", "release input audit is stale; rerun release.sh"));
    Ok(audit)
}

/// The CLI and trusted release adapters share the same read-only resolver.
pub fn inventory(args: &InventoryArgs, root: &Path) -> Result<()> {
    let scope: ReleaseScope = serde_json::from_slice(&fs::read(&args.scope)?)?;
    let repo = root.parent().context("project checkout unavailable")?;
    let inventory = crate::qa_batch::resolve_release_inventory(root, repo, &scope)
        .map_err(anyhow::Error::msg)?;
    println!("{}", serde_json::to_string(&inventory)?);
    Ok(())
}

#[cfg(test)]
pub(in crate::cli) struct FixtureRelease {
    commit: String,
    version: String,
}
#[derive(Debug, Args)]
pub struct InstalledArgs {
    #[arg(long)]
    receipt: PathBuf,
    #[arg(long)]
    repo: String,
    /// Report exhausted installer attempts once, without retrying reconciliation
    #[arg(long)]
    failed_attempts: Option<std::num::NonZeroU32>,
}
#[derive(Debug, Args)]
pub struct BackfillArgs {
    /// Show the reconciliation and release-tag close verdicts without writing.
    #[arg(long)]
    dry_run: bool,
}
/// Audited declaration carried unchanged from cut inputs into publication.
/// Unknown audit metadata is retained for older receipts and producer extensions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct ReleaseInputs {
    #[serde(default)]
    pub(super) checked_sha: String,
    #[serde(default)]
    pub(super) included_task_ids: Vec<String>,
    #[serde(flatten)]
    metadata: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ReleaseContext {
    pub(super) train_id: String,
    pub(super) owner: String,
    pub(super) repository: String,
    branch: String,
    integration: String,
    release_commit: Option<String>,
    first_child_commit: Option<String>,
    first_child_epoch: Option<i64>,
    landing_reminder: Option<i64>,
    publish_reminder: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) release_inputs: Option<ReleaseInputs>,
}

fn version_ok(version: &str) -> bool {
    let fields: Vec<_> = version.split('.').collect();
    fields.len() == 3
        && fields
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
pub(super) fn receipt_path(root: &Path, version: &str) -> Result<PathBuf> {
    ensure!(version_ok(version), "expected version x.y.z");
    Ok(root.join("releases").join(format!("v{version}.json")))
}
pub(super) fn git(repo: &Path, args: &[&str]) -> Result<String> {
    git_with_timeout(repo, args, std::time::Duration::from_secs(30))
}

fn git_with_timeout(repo: &Path, args: &[&str], timeout: std::time::Duration) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo).args(args).env("GIT_TERMINAL_PROMPT", "0");
    // A credential helper or remote can hang while the parent polls its pipes.
    // Capture to files and kill the owned Git process group on the deadline.
    let out = crate::bounded_process::run_command(
        &mut command,
        crate::bounded_process::Deadline::after(timeout),
        timeout,
    ).map_err(|error| anyhow::anyhow!("git {}: {error:?}", args.join(" ")))?;
    ensure!(
        out.status.success(),
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}

/// Prefer the caller's explicit lane; otherwise use the shared default election.
fn installed_at_root(root: &Path, repo: &str, version: &str) -> Result<bool> {
    let Some(context) = tracked_context(root, repo, version)? else {
        return Ok(false);
    };
    // Load even a closed train: core may already have rolled to the next one.
    let mut train = open_task_store(root)?.get(&context.train_id)?;
    // The cut receipt retains its owner if core already rolled the train over.
    train.epic_verification_owner = Some(context.owner);
    crate::supervisor_notices::release_action(
        root,
        &train,
        crate::supervisor_notices::ReleaseNoticePhase::PostPublish,
        version,
        &format!(
            "v{version} published and installed: post-release steps due (notes checksums, Slack, factory restart, release receipt)"
        ),
    )?;
    let tag = format!("v{version}");
    let reconciled = super::release_adapters::recover(
        root,
        &context.train_id,
        &tag,
        crate::release_reconcile::ReconcileTrigger::Installed,
    )?;
    println!("{reconciled}");
    Ok(true)
}

fn unmerged_factory_commit_count(repo: &Path, child: &cas_types::Task, tag_sha: &str) -> usize {
    let Some(start) = child.deliverables.factory_branch_start.as_ref() else {
        return 0;
    };
    let branch = start.branch.trim_start_matches("refs/heads/");
    let refs = [format!("refs/heads/{branch}"), format!("refs/remotes/origin/{branch}")];
    let Some(branch_ref) = refs.into_iter().find(|reference| {
        git(repo, &["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{reference}^{{commit}}")]).is_ok()
    }) else {
        return 0;
    };
    git(repo, &["rev-list", "--count", &format!("{tag_sha}..{branch_ref}")])
        .ok()
        .and_then(|count| count.parse::<usize>().ok())
        .unwrap_or(0)
}

fn is_release_train_task(task: &cas_types::Task) -> bool {
    task.task_type == TaskType::Epic
        && (crate::mcp::tools::core::task::retired_trains::is_release_train(task)
            || task.effective_epic_branch().is_some_and(|lane| lane.starts_with("epic/release-train-")))
}

fn delivery_is_shipped(root: &Path, repo: &Path, child: &cas_types::Task, tag_sha: &str) -> bool {
    let Some(anchor) = crate::qa_batch::delivery_anchor(repo, child) else {
        return false;
    };
    crate::qa_batch::release_tag_ships_delivery(root, repo, child, &anchor, tag_sha)
}

fn published_later_tags(repo: &Path, tag: &str) -> Result<Vec<(String, String)>> {
    let version = semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag))?;
    let output = git(repo, &["ls-remote", "--tags", "origin"])?;
    let mut published = std::collections::BTreeMap::new();
    for line in output.lines() {
        let Some((sha, reference)) = line.split_once('\t') else { continue };
        let Some(name) = reference.strip_prefix("refs/tags/") else { continue };
        let name = name.strip_suffix("^{}").unwrap_or(name);
        // Git emits the peeled annotated tag after its tag object.
        published.insert(name.to_string(), sha.to_string());
    }
    let mut tags = Vec::new();
    for (name, remote_sha) in published {
        let Ok(candidate) = semver::Version::parse(name.strip_prefix('v').unwrap_or(&name)) else { continue };
        if candidate > version && git(repo, &["rev-parse", "--verify", "--end-of-options", &format!("refs/tags/{name}^{{commit}}")])
            .is_ok_and(|local| local == remote_sha)
        {
            tags.push((candidate, name, remote_sha));
        }
    }
    tags.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    Ok(tags.into_iter().map(|(_, name, sha)| (name, sha)).collect())
}

fn preview_release_close_hold(root: &Path, child: &cas_types::Task, repo: &Path) -> Option<String> {
    match crate::mcp::tools::core::task::lifecycle::merge_close::release_receipt_close_admission(root, child, repo) {
        Ok(own_review) => own_review,
        Err(reason) => Some(reason),
    }
}

/// Read-only backfill preview. Applying a release is the shared release
/// operation's job (`cas release backfill` without `--dry-run`); this never writes.
fn preview_shipped_train(root: &Path, train_id: &str, tag: &str) -> Result<String> {
    let (repo, _) = crate::mcp::tools::core::task::repo_context::integration_branch(root)
        .context("release train has no integration branch")?;
    let tag_sha = published_tag_sha(&repo, tag)?;
    let store = open_task_store(root)?;
    let train = store.get(train_id)?;
    ensure!(is_release_train_task(&train), "{train_id} is not a release train");
    let lane = train.effective_epic_branch().context("release train has no lane")?;
    let lane_ref = if git(&repo, &["rev-parse", "--verify", &format!("origin/{lane}^{{commit}}")]).is_ok() {
        format!("origin/{lane}")
    } else {
        lane.to_string()
    };
    ensure!(
        git(&repo, &["merge-base", "--is-ancestor", &lane_ref, &tag_sha]).is_ok(),
        "release tag {tag} does not contain train lane {lane}"
    );

    let children = store.get_subtasks(train_id)?;
    let needs_later_tags = children.iter().any(|child| !child.is_terminal()
        && crate::qa_batch::delivery_anchor(&repo, child).is_some()
        && !delivery_is_shipped(root, &repo, child, &tag_sha));
    let later_tags = if needs_later_tags { published_later_tags(&repo, tag)? } else { Vec::new() };
    let shipped_tags: std::collections::BTreeMap<_, _> = children.iter().filter_map(|child| {
        if delivery_is_shipped(root, &repo, child, &tag_sha) {
            Some((child.id.clone(), tag.to_string()))
        } else {
            later_tags.iter().find(|(_, sha)| delivery_is_shipped(root, &repo, child, sha))
                .map(|(later_tag, _)| (child.id.clone(), later_tag.clone()))
        }
    }).collect();
    let mut report = Vec::new();
    let mut held = false;
    for child in &children {
        if child.status == TaskStatus::Cancelled {
            report.push(format!("{}: SKIP (cancelled); gate verdict N/A", child.id));
            continue;
        }
        if let Some(shipped_tag) = shipped_tags.get(&child.id) {
            if child.status == TaskStatus::Closed {
                report.push(format!("{}: SKIP (already closed); gate verdict PASS (tag contains delivery)", child.id));
                continue;
            }
            let receipt = crate::qa_batch::prepare_release_tag_receipt(root, std::slice::from_ref(&child.id), shipped_tag);
            if let Err(error) = receipt {
                held = true;
                report.push(format!("{}: ERROR (release receipt prep: {error}); gate verdict N/A", child.id));
            } else if let Some(reason) = preview_release_close_hold(root, child, &repo) {
                held = true;
                report.push(format!("{}: HOLD ({reason}); ordinary close required", child.id));
            } else {
                report.push(format!("{}: CLOSE pending ordinary close gates; release receipt admission PASS (tag contains delivery)", child.id));
            }
            if child.status != TaskStatus::AwaitingMerge {
                report.push(format!("{}: shipped tree is present; status {} needs its ordinary close", child.id, child.status));
            }
            continue;
        }
        if child.is_terminal() {
            report.push(format!("{}: SKIP (already {}); gate verdict N/A", child.id, child.status));
            continue;
        }
        held = true;
        let unmerged = unmerged_factory_commit_count(&repo, child, &tag_sha);
        report.push(format!(
            "{}: HOLD (not in tag; {unmerged} unmerged commits); named residual of the release operation",
            child.id
        ));
    }
    let mut preview = format!("{train_id} ({tag}) dry-run: no writes");
    for line in &report {
        preview.push_str("\n  ");
        preview.push_str(line);
    }
    let verdict = if held {
        "STAY OPEN (unshipped or held children remain named residuals)"
    } else {
        "CLOSE through the release operation's parent gates"
    };
    preview.push_str(&format!("\n  Train verdict: {verdict}"));
    Ok(preview)
}

pub(super) fn published_tag_sha(repo: &Path, tag: &str) -> Result<String> {
    ensure!(semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).is_ok(), "invalid release tag {tag}");
    let local = git(repo, &["rev-parse", "--verify", "--end-of-options", &format!("refs/tags/{tag}^{{commit}}")])?;
    let remote = git(repo, &["ls-remote", "origin", &format!("refs/tags/{tag}"), &format!("refs/tags/{tag}^{{}}")])?;
    let found = remote.lines().any(|line| {
        line.split_whitespace().next() == Some(local.as_str())
    });
    ensure!(found, "tag {tag} is not published on origin at {local}");
    Ok(local)
}

pub fn backfill(args: &BackfillArgs, root: &Path) -> Result<()> {
    let mut failures = Vec::new();
    for (train, tag) in [
        ("cas-c4a0", "v4.3.0"),
        ("cas-baf5", "v4.4.0"),
        ("cas-dcb3", "v4.5.0"),
        ("cas-d7c7", "v4.6.0"),
    ] {
        let result = if args.dry_run {
            preview_shipped_train(root, train, tag)
        } else {
            super::release_adapters::recover(
                root,
                train,
                tag,
                crate::release_reconcile::ReconcileTrigger::Backfill,
            )
        };
        match result {
            Ok(report) => println!("{report}"),
            Err(error) => {
                eprintln!("[ERROR] {train} ({tag}): {error:#}");
                failures.push(train);
            }
        }
    }
    ensure!(failures.is_empty(), "release backfill failed for {}", failures.join(", "));
    Ok(())
}

/// The version of a non-draft GitHub release publication read from `path`.
pub(super) fn published_version(path: &Path) -> Result<String> {
    let publication: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let version = publication["tag_name"]
        .as_str()
        .and_then(|s| s.strip_prefix('v'))
        .context("publication has no version tag")?;
    ensure!(version_ok(version), "expected version x.y.z");
    ensure!(
        publication["draft"].as_bool() == Some(false),
        "release is still a draft"
    );
    let published = publication["published_at"]
        .as_str()
        .context("release is not published")?;
    chrono::DateTime::parse_from_rfc3339(published).context("invalid published_at")?;
    Ok(version.to_string())
}

/// This project plus every healthy tracked project on this host.
pub(super) fn release_roots(current_root: Option<&Path>) -> Result<std::collections::BTreeSet<PathBuf>> {
    let mut roots = std::collections::BTreeSet::new();
    if let Some(root) = current_root {
        roots.insert(root.to_path_buf());
    }
    // cas-6b73: a fresh host or isolated HOME has no host registry yet, and
    // the registry store opens without DDL. Create the empty registry so the
    // listing below finds no tracked projects instead of failing the release.
    crate::store::known_repos::ensure_host_schema()?;
    for repo in crate::worktree::discovery::list_tracked_repos()? {
        if repo.healthy {
            roots.insert(crate::store::CasContext::from_path(&repo.path)?.cas_root);
        }
    }
    Ok(roots)
}

/// The tracked cut receipt of `version` for `repo`, if this project cut it.
pub(super) fn tracked_context(root: &Path, repo: &str, version: &str) -> Result<Option<ReleaseContext>> {
    let path = receipt_path(root, version)?;
    if !path.exists() {
        return Ok(None);
    }
    let context: ReleaseContext = serde_json::from_slice(&fs::read(path)?)?;
    Ok(context.repository.eq_ignore_ascii_case(repo).then_some(context))
}

pub fn installed(args: &InstalledArgs, current_root: Option<&Path>) -> Result<()> {
    let version = published_version(&args.receipt)?;
    ensure!(
        semver::Version::parse(&version)? <= semver::Version::parse(env!("CARGO_PKG_VERSION"))?,
        "publication must not be newer than the installed binary"
    );
    let mut delivered = 0;
    for root in release_roots(current_root)? {
        delivered += usize::from(if let Some(attempts) = args.failed_attempts {
            super::release_notice_failure::record(&root, &args.repo, &version, attempts, &args.receipt)?
        } else {
            installed_at_root(&root, &args.repo, &version)?
        });
    }
    if args.failed_attempts.is_some() {
        ensure!(delivered > 0, "no tracked release owner found for {version}; keep the failed receipt for reporting");
        println!("Post-release failure recorded for v{version} ({delivered} project(s))");
    } else {
        println!("Post-release notice recorded for v{version} ({delivered} project(s))");
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use cas_types::{Agent, AgentRole, Dependency, DependencyType, Task, TaskType, WorkTarget};

    /// cas-6b73: on a fresh host (empty HOME, no known_repos table) the
    /// supplied project root is still the release root, not a database error.
    #[test]
    fn release_roots_on_a_fresh_host_keep_the_current_root_cas_6b73() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = tempfile::TempDir::new().unwrap();
        let roots = release_roots(Some(project.path())).unwrap();
        assert_eq!(roots.into_iter().collect::<Vec<_>>(), vec![project.path().to_path_buf()]);
    }

    /// Shared with the release adapters' tests under a crate-unique name.
    pub(in crate::cli) fn release_fixture() -> (tempfile::TempDir, PathBuf, Task, Agent, FixtureRelease) {
        fixture()
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, Task, Agent, FixtureRelease) {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path();
        git(repo, &["init", "-b", "main"]).unwrap();
        // Keep real Git publication local. Per-case rewrites of a complete
        // URL have a longer prefix and retain their own disposable origin.
        let origin = repo.join(".git/fixture-origin");
        let bare = origin.join("Example/Repo.git");
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(repo, &["init", "--bare", bare.to_str().unwrap()]).unwrap();
        git(repo, &["config", &format!("url.{}/.insteadOf", origin.display()), "https://github.com/"]).unwrap();
        // CI runners have no global identity; annotated tags and merges need one.
        git(repo, &["config", "user.name", "Fixture"]).unwrap();
        git(repo, &["config", "user.email", "fixture@example.invalid"]).unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )
        .unwrap();
        let base = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["update-ref", "refs/remotes/origin/main", &base]).unwrap();
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/Example/Repo.git",
            ],
        )
        .unwrap();
        let root = crate::store::init_cas_dir(repo).unwrap();
        fs::write(
            root.join("config.toml"),
            "[project]\ncanonical_id = \"release-fixture\"\n",
        )
        .unwrap();
        let mut train = Task::new("cas-a001".into(), "Train".into());
        train.task_type = TaskType::Epic;
        train.labels.push("release-train".into());
        train.branch = Some("epic/train-cas-a001".into());
        train.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "main".into(),
        });
        let mut owner = Agent::new_with_role(
            "release-owner".into(),
            "owner".into(),
            AgentRole::Supervisor,
        );
        owner.factory_session = Some("original-session".into());
        train.epic_verification_owner = Some(owner.id.clone());
        open_agent_store(&root).unwrap().register(&owner).unwrap();
        open_task_store(&root).unwrap().add(&train).unwrap();
        git(repo, &["checkout", "-b", train.branch.as_deref().unwrap()]).unwrap();
        git(
            repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-m",
                "child work",
            ],
        )
        .unwrap();
        let sha = git(repo, &["rev-parse", "HEAD"]).unwrap();
        let args = FixtureRelease {
            commit: sha.clone(),
            version: "9.99.2".into(),
        };
        (temp, root, train, owner, args)
    }






    #[test]
    fn release_inventory_resolves_nested_and_unclosed_structured_deliveries() {
        use crate::qa_batch::{
            ReleaseInventoryCode as Code, ReleaseMembership as Membership, ReleaseProofKind,
        };
        let (temp, root, train, _, _) = fixture();
        let repo = temp.path();
        let base = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["checkout", "-b", "factory/inventory"]).unwrap();
        fs::write(repo.join("delivered.txt"), "delivered\n").unwrap();
        git(repo, &["add", "delivered.txt"]).unwrap();
        git(repo, &["commit", "-m", "delivery without a task ID"]).unwrap();
        let anchor = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["checkout", "main"]).unwrap();
        git(repo, &["merge", "--squash", "factory/inventory"]).unwrap();
        git(repo, &["commit", "-m", "promotion"]).unwrap();
        let mapped = git(repo, &["rev-parse", "HEAD"]).unwrap();
        fs::write(repo.join("release.txt"), "release\n").unwrap();
        git(repo, &["add", "release.txt"]).unwrap();
        git(repo, &["commit", "-m", "release"]).unwrap();
        let final_sha = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["tag", "v9.99.2"]).unwrap();
        let store = open_task_store(&root).unwrap();
        let mut nested = Task::new("cas-a002".into(), "Nested epic".into());
        nested.task_type = TaskType::Epic;
        nested.origin_project = Some("release-fixture".into());
        store.add(&nested).unwrap();
        let mut successor = Task::new("cas-a003".into(), "Successor train".into());
        successor.task_type = TaskType::Epic;
        successor.origin_project = Some("release-fixture".into());
        store.add(&successor).unwrap();
        // Fixture train predates project attribution; bind it explicitly.
        let mut train = train;
        train.origin_project = Some("release-fixture".into());
        store.update(&train).unwrap();
        store
            .add_dependency(&Dependency::new(
                nested.id.clone(),
                train.id.clone(),
                DependencyType::ParentChild,
            ))
            .unwrap();
        let mut code = Task::new("cas-b001".into(), "Delivery".into());
        code.origin_project = Some("release-fixture".into());
        code.status = TaskStatus::AwaitingMerge;
        code.branch = None; // real gabber incident: SQL branch is empty
        code.deliverables.factory_branch_anchor = Some(anchor.clone());
        code.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: WorkTarget {
                repo_selector: "project:release-fixture".into(),
                target_branch: "main".into(),
            },
            branch: "factory/inventory".into(),
            assignee: "worker".into(),
            base_sha: base.clone(),
        });
        for (id, scenario) in [
            ("cas-b001", "nested"),
            ("cas-b002", "backlog"),
            ("cas-b003", "missing_base"),
            ("cas-b004", "retired"),
            ("cas-b005", "missing_anchor"),
            ("cas-b006", "foreign"),
            ("cas-b007", "no_code"),
            ("cas-b008", "no_code_missing"),
            ("cas-b009", "cancelled"),
            ("cas-b00a", "missing_mapping"),
            ("cas-b00b", "symbolic_anchor"),
            ("cas-b00c", "quarantined"),
            ("cas-b00d", "successor"),
            ("cas-b00e", "unstarted"),
            ("cas-b00f", "new_cycle"),
            ("cas-b010", "no_code_undeclared"),
        ] {
            let mut t = code.clone();
            t.id = id.into();
            match scenario {
                "nested" => {
                    t.status = TaskStatus::Closed;
                }
                "missing_base" => {
                    t.deliverables.factory_branch_start = None;
                    t.deliverables.factory_branch_anchor = Some(final_sha.clone());
                }
                "retired" => {
                    t.deliverables.historical_factory_branch_anchors = t
                        .deliverables
                        .factory_branch_anchor
                        .take()
                        .into_iter()
                        .collect();
                }
                "missing_anchor" => {
                    t.deliverables.factory_branch_anchor = Some("f".repeat(40));
                }
                "symbolic_anchor" => {
                    t.deliverables.factory_branch_anchor = Some("main".into());
                }
                "foreign" => {
                    t.origin_project = Some("other-project".into());
                }
                "no_code" | "no_code_missing" => {
                    t.execution_note = Some("no-code".into());
                    t.deliverables = Default::default();
                }
                "cancelled" => {
                    t.status = TaskStatus::Cancelled;
                }
                "no_code_undeclared" => {
                    // cas-d175: unstarted no-code task whose anchor is its start base.
                    t.status = TaskStatus::Open;
                    t.execution_note = Some("no-code".into());
                    t.deliverables.factory_branch_anchor = Some(base.clone());
                }
                "missing_mapping" => {
                    git(repo, &["checkout", "-b", "unshipped", &base]).unwrap();
                    fs::write(repo.join("absent.txt"), "absent\n").unwrap();
                    git(repo, &["add", "absent.txt"]).unwrap();
                    git(repo, &["commit", "-m", "unshipped"]).unwrap();
                    t.deliverables.factory_branch_anchor =
                        Some(git(repo, &["rev-parse", "HEAD"]).unwrap());
                }
                "successor" | "new_cycle" => {
                    t.deliverables.factory_branch_anchor = store.get("cas-b00a").unwrap()
                        .deliverables.factory_branch_anchor;
                    t.deliverables.factory_branch_start.as_mut().unwrap()
                        .work_target.target_branch = "epic/successor".into();
                    if scenario == "new_cycle" {
                        t.deliverables.historical_factory_branch_anchors.push(anchor.clone());
                    }
                }
                "unstarted" => {
                    t.status = TaskStatus::Open;
                    t.deliverables = Default::default();
                }
                _ => {}
            }
            store.add(&t).unwrap();
            if scenario == "quarantined" {
                let queue = crate::cloud::SyncQueue::open(&root).unwrap();
                queue.init().unwrap();
                queue
                    .quarantine_row(crate::cloud::QUARANTINE_TASK, id, "legacy marker")
                    .unwrap();
            }
            if scenario != "backlog" {
                store
                    .add_dependency(&Dependency::new(
                        id.into(),
                        if scenario == "successor" { successor.id.clone() } else { nested.id.clone() },
                        DependencyType::ParentChild,
                    ))
                    .unwrap();
            }
        }
        for (schema, id) in [
            (cas_store::QA_BATCH_RECEIPT_SCHEMA, "qa"),
            (cas_store::RELEASE_VERDICT_SCHEMA, "review"),
            (cas_store::RELEASE_TAG_VERDICT_SCHEMA, "tag"),
        ] {
            let is_tag = schema == cas_store::RELEASE_TAG_VERDICT_SCHEMA;
            cas_store::record_qa_batch_receipt(
                &root,
                &cas_store::QaBatchReceipt {
                    schema_version: schema,
                    id: id.into(),
                    project_id: "release-fixture".into(),
                    ledger_artifact_id: if is_tag {
                        String::new()
                    } else {
                        format!("art-{id}")
                    },
                    ledger_path: String::new(),
                    ledger_sha256: if is_tag {
                        String::new()
                    } else {
                        "a".repeat(64)
                    },
                    ledger_size_bytes: if is_tag { 0 } else { 10 },
                    staging_sha: anchor.clone(),
                    task_heads: [(code.id.clone(), anchor.clone())].into(),
                    recorder_agent_id: "reviewer".into(),
                    recorded_at: chrono::Utc::now().to_rfc3339(),
                    release_tag: is_tag.then(|| "v9.99.2".into()),
                    ledger_author_id: None,
                    ledger_author_role: None,
                    production_candidate: None,
                    production_asset_hash: None,
                    production_carry: None,
                    author_overrides: Default::default(),
                    imported: false,
                },
            )
            .unwrap();
        }
        let scope = crate::qa_batch::ReleaseScope {
            project_id: "release-fixture".into(),
            repository: "Example/Repo".into(),
            release_id: "v9.99.2".into(),
            reviewed_sha: anchor.clone(),
            final_release_sha: final_sha.clone(),
            promotion_pr: Some(4396),
            release_tag: Some("v9.99.2".into()),
            constituent_epic_ids: vec![train.id],
            // These deliberately broken members are explicit obligations.
            // Descendant discovery alone must not declare missing work shipped.
            included_task_ids: ["cas-b004", "cas-b005", "cas-b006", "cas-b008",
                "cas-b009", "cas-b00a", "cas-b00b", "cas-missing"]
                .into_iter().map(str::to_string).collect(),
            proof_refs: Vec::new(),
            no_code_members: [(
                "cas-b007".into(),
                vec![crate::qa_batch::ReleaseProofRef {
                    kind: ReleaseProofKind::Report,
                    artifact_id: "art-report".into(),
                    sha256: "a".repeat(64),
                    size_bytes: 10,
                    reviewed_sha: anchor.clone(),
                    receipt_id: None,
                }],
            )]
            .into(),
        };
        let inventory = crate::qa_batch::resolve_release_inventory(&root, repo, &scope).unwrap();
        let ids: Vec<_> = inventory
            .deliveries
            .iter()
            .map(|d| d.task_id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["cas-b001", "cas-b002", "cas-b003", "cas-b007", "cas-b00c"]
        );
        let shipped = &inventory.deliveries[0];
        assert_eq!(shipped.anchor.as_deref(), Some(anchor.as_str()));
        assert_eq!(shipped.base_sha.as_deref(), Some(base.as_str()));
        assert_eq!(shipped.shipped_commit.as_deref(), Some(mapped.as_str()));
        assert_eq!(shipped.membership, Membership::SquashTree);
        let mut current = store.get(&code.id).unwrap();
        assert_eq!(shipped.generation, format!("cycle:{}", current.deliverables.delivery_cycle));
        current.notes.push_str("Administrative note after inventory");
        current.updated_at += chrono::Duration::seconds(1);
        store.update(&current).unwrap();
        let after_note = crate::qa_batch::resolve_release_inventory(&root, repo, &scope).unwrap();
        assert_eq!(after_note.deliveries[0].generation, shipped.generation);
        current.deliverables.delivery_cycle += 1;
        store.update(&current).unwrap();
        let after_cycle = crate::qa_batch::resolve_release_inventory(&root, repo, &scope).unwrap();
        assert_ne!(after_cycle.deliveries[0].generation, shipped.generation);
        assert_eq!(shipped.proof_refs.len(), 2);
        assert!(
            shipped
                .proof_refs
                .iter()
                .any(|p| p.kind == ReleaseProofKind::Qa && p.artifact_id == "art-qa")
        );
        assert!(
            shipped
                .proof_refs
                .iter()
                .any(|p| p.kind == ReleaseProofKind::Review && p.artifact_id == "art-review")
        );
        assert_eq!(inventory.deliveries[2].membership, Membership::Ancestry);
        assert_eq!(
            inventory.deliveries[3].membership,
            Membership::ExplicitNoCode
        );
        let errors: Vec<_> = inventory
            .exceptions
            .iter()
            .map(|e| (e.task_id.as_str(), e.code.clone()))
            .collect();
        assert_eq!(
            errors,
            [
                ("cas-b003", Code::MissingBase),
                ("cas-b004", Code::RetiredAnchor),
                ("cas-b005", Code::MissingAnchor),
                ("cas-b006", Code::ForeignScope),
                ("cas-b008", Code::MissingNoCodeProof),
                ("cas-b009", Code::Cancelled),
                ("cas-b00a", Code::MissingMapping),
                ("cas-b00b", Code::MissingAnchor),
                ("cas-b00c", Code::Quarantined),
                ("cas-b00f", Code::MissingMapping),
                ("cas-missing", Code::MissingTask)
            ]
        );
        let future = store.get("cas-b00d").unwrap();
        assert_eq!(future.status, TaskStatus::AwaitingMerge);
        assert_eq!(future.deliverables.factory_branch_start.unwrap().work_target.target_branch,
            "epic/successor");
        let unstarted = store.get("cas-b00e").unwrap();
        assert_eq!(unstarted.status, TaskStatus::Open);
        assert!(unstarted.deliverables.factory_branch_start.is_none());
        let new_cycle = store.get("cas-b00f").unwrap();
        assert_eq!(new_cycle.deliverables.factory_branch_anchor,
            store.get("cas-b00a").unwrap().deliverables.factory_branch_anchor);
        assert_eq!(new_cycle.deliverables.historical_factory_branch_anchors, [anchor.clone()]);
        assert_eq!(
            git(repo, &["rev-parse", "HEAD"]).unwrap(),
            store
                .get("cas-b00a")
                .unwrap()
                .deliverables
                .factory_branch_anchor
                .unwrap()
        );
        assert!(
            !open_task_store(&root)
                .unwrap()
                .list(None)
                .unwrap()
                .iter()
                .any(|t| t.id == "cas-b00c")
        );
        let mut wrong = scope.clone();
        wrong.project_id = "other".into();
        assert!(crate::qa_batch::resolve_release_inventory(&root, repo, &wrong).is_err());
        wrong = scope;
        wrong.final_release_sha = mapped;
        assert!(crate::qa_batch::resolve_release_inventory(&root, repo, &wrong).is_err());
    }


    #[test]
    fn audited_preview_proves_authorized_assembly_after_fragment_folding_cas_ae1f() {
        use crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose;
        use crate::qa_batch::ReleaseInventoryCode;
        use cas_types::{AuthorizedMergeSource, FactoryBranchStart, PortablePremergeApproval};

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, root, train, owner, track) = fixture();
        let repo = temp.path();
        let git = |args: &[&str]| super::git(repo, args).unwrap();
        let write = |path: &str, contents: &str| {
            let path = repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        };
        let product = "first_run.rs";
        write(product, "fn first_run() { baseline(); }\n");
        write("docs/PRODUCT_OVERVIEW.md", "# Product\n\n## Primary Journeys\n\nBaseline.\n");
        write("docs/qa/journeys.yaml", "version: 1\nbug_families: {}\njourneys: []\ninvariants: {}\n");
        git(&["add", product, "docs"]);
        git(&["commit", "-qm", "baseline"]);
        let source_base = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-qb", "source"]);
        write(product, "fn first_run() { delivered(); }\n");
        git(&["commit", "-qam", "source delivery"]);
        write("docs/product-overview.d/cas-source.md", "## Primary Journeys\n\nNew first-run behavior.\n");
        write("docs/qa/bug-families/first-run.yaml", "title: First run\ntasks: [cas-source]\n");
        git(&["add", "docs"]);
        git(&["commit", "-qm", "source fragments"]);
        let source_head = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", train.branch.as_deref().unwrap()]);
        git(&["commit", "-qm", "assembly baseline", "--allow-empty"]);
        let assembly_base = git(&["rev-parse", "HEAD"]);
        git(&["merge", "--no-ff", "-qm", "authorized source import", "source"]);
        let assembly_head = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-qm", "freeze train", "--allow-empty"]);
        let audited = git(&["rev-parse", "HEAD"]);
        let fold = Command::new("python3")
            .args(["-c", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/doc-fragments.py")), "compile", "--root"])
            .arg(repo).output().unwrap();
        assert!(fold.status.success(), "{fold:?}");
        assert!(!repo.join("docs/product-overview.d/cas-source.md").exists());
        assert!(!repo.join("docs/qa/bug-families/first-run.yaml").exists());
        git(&["add", "docs"]);
        git(&["commit", "-qm", &format!("release: v{}", track.version)]);
        let prepared = git(&["rev-parse", "HEAD"]);

        let tasks = open_task_store(&root).unwrap();
        let project = crate::cloud::resolve_canonical_id(&root).unwrap();
        let target = WorkTarget { repo_selector: format!("project:{project}"), target_branch: "main".into() };
        let delivery = |id: &str, base, head: &str, status| {
            let mut task = Task::new(id.into(), id.into());
            task.origin_project = Some(project.clone());
            task.status = status;
            task.labels.push("force-verifier".into());
            task.deliverables.work_target = Some(target.clone());
            task.deliverables.factory_branch_start = Some(FactoryBranchStart {
                work_target: target.clone(), base_sha: base, branch: id.into(), assignee: "worker".into(),
            });
            task.deliverables.factory_branch_anchor = Some(head.into());
            task.deliverables.premerge_approval = Some(PortablePremergeApproval {
                verdict_id: format!("verdict-{id}"), dispatch_id: format!("dispatch-{id}"),
                approved_anchor: head.into(), delivery_cycle: task.deliverables.delivery_cycle,
            });
            task
        };
        let source = delivery("cas-source", source_base.clone(), &source_head, TaskStatus::Closed);
        let mut assembly = delivery("cas-assembly", assembly_base, &assembly_head, TaskStatus::AwaitingMerge);
        assembly.deliverables.authorized_merge_sources.push(AuthorizedMergeSource {
            commit: source_head, supervisor_id: owner.id, work_target: target,
        });
        tasks.add(&source).unwrap();
        tasks.add(&assembly).unwrap();
        let inputs = root.join("release-inputs.json");
        fs::write(&inputs, serde_json::to_vec(&serde_json::json!({
            "checked_sha": audited, "included_task_ids": [source.id, assembly.id],
        })).unwrap()).unwrap();
        let record_proof = |id: &str, staging_sha, schema_version| {
            cas_store::import_qa_batch_receipt(&root, &cas_store::QaBatchReceipt {
                id: id.into(), staging_sha, schema_version, project_id: project.clone(),
                ledger_artifact_id: format!("art-{id}"), ledger_path: "/peer/qa.md".into(),
                ledger_sha256: "a".repeat(64), ledger_size_bytes: 10,
                task_heads: BTreeMap::from([(assembly.id.clone(), assembly_head.clone())]),
                recorder_agent_id: "supervisor".into(), recorded_at: "2026-11-11T00:00:00Z".into(),
                release_tag: None, ledger_author_id: Some("reviewer".into()), ledger_author_role: Some("sub_agent".into()),
                author_overrides: BTreeMap::new(), imported: true,
                production_candidate: None, production_asset_hash: None, production_carry: None,
            }).unwrap();
        };
        record_proof("qrel-stale", source_base.clone(), cas_store::RELEASE_VERDICT_SCHEMA);
        let mut args = PreviewArgs { scope: None, commit: Some(prepared), version: Some(track.version),
            inputs: Some(inputs), train: Some(train.id) };
        let _cwd = env.enter_dir(repo);
        let missing = preview_release_close(&args, &root).unwrap();
        assert_eq!(missing.scope.reviewed_sha, audited);
        assert!(missing.scope.proof_refs.is_empty());
        record_proof("qab-current", audited.clone(), cas_store::QA_BATCH_RECEIPT_SCHEMA);
        let preview = preview_release_close(&args, &root).unwrap();
        assert_eq!(preview.scope.reviewed_sha, audited);
        assert_eq!(preview.scope.proof_refs.iter().map(|proof| proof.receipt_id.as_deref()).collect::<Vec<_>>(), [Some("qab-current")]);
        assert!(matches!(preview.members_by_id.get(&source.id), Some(CassyMergeClose::AlreadyClosed)));
        assert!(matches!(preview.members_by_id.get(&assembly.id), Some(CassyMergeClose::Closed { .. })), "{:?}", preview.members_by_id);
        args.inputs = None;
        assert_eq!(preview_release_close(&args, &root).unwrap().scope.reviewed_sha, source_base);

        let expect_hold = |scope, code: ReleaseInventoryCode| {
            let preview = preview_scope(&root, repo, scope).unwrap();
            assert!(matches!(preview.members_by_id.get(&assembly.id), Some(CassyMergeClose::Held(gate))
                if *gate == code.close_gate()), "{:?}", preview.members_by_id);
        };
        let restore = |row: &Task| {
            let mut now = tasks.get(&row.id).unwrap();
            now.deliverables = row.deliverables.clone();
            tasks.update(&now).unwrap();
        };
        let mut no_grant = assembly.clone();
        no_grant.deliverables.authorized_merge_sources.clear();
        tasks.update(&no_grant).unwrap();
        expect_hold(preview.scope.clone(), ReleaseInventoryCode::UnprovenContent);
        restore(&assembly);
        let mut stale_review = source.clone();
        stale_review.deliverables.premerge_approval.as_mut().unwrap().delivery_cycle += 1;
        tasks.update(&stale_review).unwrap();
        expect_hold(preview.scope.clone(), ReleaseInventoryCode::UnprovenContent);
        restore(&source);
        git(&["restore", "--source", &source_base, "--", product]);
        git(&["commit", "-qam", "restore pre-delivery source"]);
        let mut dropped = preview.scope;
        dropped.final_release_sha = git(&["rev-parse", "HEAD"]);
        expect_hold(dropped, ReleaseInventoryCode::Reverted);
    }

    /// cas-8e1b: a candidate one additive column ahead of the live store, as in
    /// the 4.28 cut, previews exactly what it previews on a current store and
    /// leaves the live store byte-identical, with pinned or derived identity.
    #[test]
    fn candidate_preview_of_a_lagging_store_leaves_it_unchanged_cas_8e1b() {
        use sha2::{Digest, Sha256};
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        for config in [
            Some("[project]\ncanonical_id='release-fixture'\n"),
            None,
            Some("[factory]\nrelease_train=true\nmax_concurrent_builders=2\n"),
        ] {
            let (temp, root, train, _owner, track) = fixture();
            match config {
                Some(contents) => fs::write(root.join("config.toml"), contents).unwrap(),
                None => fs::remove_file(root.join("config.toml")).unwrap(),
            }
            let identity = crate::cloud::resolve_canonical_id(&root).unwrap();
            let policy = crate::config::Config::load(&root).unwrap().factory();
            let config_before = fs::read(root.join("config.toml")).ok();
            let mut child = Task::new("cas-a002".into(), "Child".into());
            child.status = TaskStatus::AwaitingMerge;
            child.deliverables.factory_branch_anchor = Some(track.commit.clone());
            let tasks = open_task_store(&root).unwrap();
            tasks.add(&child).unwrap();
            tasks.add_dependency(&Dependency::new(child.id.clone(), train.id.clone(), DependencyType::ParentChild)).unwrap();
            let args = PreviewArgs { scope: None, commit: Some(track.commit.clone()),
                version: Some(track.version.clone()), inputs: None, train: Some(train.id.clone()) };
            let _cwd = env.enter_dir(temp.path());
            let current = preview_release_close(&args, &root).unwrap();
            assert_eq!(current.scope.project_id, identity);
            let current = serde_json::to_value(current).unwrap();
            lag_one_column(&root);
            let live = || {
                let conn = rusqlite::Connection::open_with_flags(root.join("cas.db"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
                let schema: Vec<String> = conn.prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
                    .unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
                (schema, format!("{:x}", Sha256::digest(fs::read(root.join("cas.db")).unwrap())))
            };
            let before = live();
            assert!(!before.0.iter().any(|sql| sql.contains("review_dispatch_id")));
            let lagging = serde_json::to_value(preview_release_close(&args, &root).unwrap()).unwrap();
            assert_eq!(lagging, current);
            let snapshot = PreviewStore::open(&root).unwrap();
            assert_eq!(crate::cloud::resolve_canonical_id(&snapshot.root).as_deref(), Some(identity.as_str()));
            let snapshot_policy = crate::config::Config::load(&snapshot.root).unwrap().factory();
            assert_eq!(snapshot_policy.release_train, policy.release_train);
            assert_eq!(snapshot_policy.max_concurrent_builders, policy.max_concurrent_builders);
            assert_eq!(fs::read(root.join("config.toml")).ok(), config_before);
            assert_eq!(live(), before);
        }
    }

    /// The store as the installed 4.27 CLI left it: m299's column not yet added.
    fn lag_one_column(root: &Path) {
        rusqlite::Connection::open(root.join("cas.db")).unwrap().execute_batch(
            "ALTER TABLE tasks DROP COLUMN review_dispatch_id; DELETE FROM cas_migrations WHERE id = 299;
             PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
    }



    #[test]
    fn release_git_child_has_a_deadline() {
        let temp = tempfile::tempdir().unwrap();
        git(temp.path(), &["init"]).unwrap();
        assert!(git_with_timeout(
            temp.path(), &["-c", "alias.hang=!exec /bin/sleep 1", "hang"],
            std::time::Duration::from_millis(20),
        ).is_err());
    }



    #[test]
    fn published_train_backfill_preview_names_every_child_without_writes() {
        let (temp, root, mut shipped, owner, _) = fixture();
        let repo = temp.path();
        let old_lane = shipped.branch.clone().unwrap();
        let next_lane = "epic/release-train-next001";
        fs::write(root.join("config.toml"),
            "[project]\ncanonical_id = \"release-fixture\"\n\n[factory]\nepic_base_branch = \"main\"\nrelease_train = true\n\n[qa]\nmode = \"batch\"\n").unwrap();
        let bare = temp.path().join("origin.git");
        git(repo, &["init", "--bare", bare.to_str().unwrap()]).unwrap();
        git(repo, &["config", &format!("url.{}.insteadOf", bare.display()), "https://github.com/Example/Repo.git"]).unwrap();
        git(repo, &["remote", "set-url", "origin", "https://github.com/Example/Repo.git"]).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/released.rs"), "pub fn released() {}\n").unwrap();
        git(repo, &["add", "src/released.rs"]).unwrap();
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "delivery"])
            .unwrap();
        let anchor = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["checkout", "main"]).unwrap();
        git(repo, &["merge", "--no-ff", &old_lane, "-m", "merge release train"]).unwrap();
        fs::write(repo.join("src/released.rs"), "pub fn released() { /* shipped edit */ }\n").unwrap();
        git(repo, &["add", "src/released.rs"]).unwrap();
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "edit shipped file after merge"])
            .unwrap();
        fs::write(repo.join("CHANGELOG.md"), "# Changelog\n\n## [Unreleased]\n\n## [4.3.0] - 2026-11-08\n\n- Shipped.\n").unwrap();
        git(repo, &["add", "CHANGELOG.md"]).unwrap();
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "release: v4.3.0"])
            .unwrap();
        git(repo, &["tag", "-a", "v4.3.0", "-m", "release v4.3.0"]).unwrap();
        git(repo, &["branch", next_lane, "main"]).unwrap();
        git(repo, &["push", "origin", "main", &old_lane, next_lane, "--tags"]).unwrap();
        // This tag exists only locally. Publication checks must reject it.
        git(repo, &["tag", "-a", "v4.3.1", "-m", "local-only release"]).unwrap();
        let release_sha = git(repo, &["rev-parse", "v4.3.0^{commit}"]).unwrap();
        let reused_branch = "factory/reused-shipped-lane";
        git(repo, &["checkout", "-b", reused_branch, "v4.3.0"]).unwrap();
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "post-tag next-train work"])
            .unwrap();
        git(repo, &["checkout", "main"]).unwrap();
        let unmerged_branch = "factory/unmerged-delivery";
        git(repo, &["checkout", "-b", unmerged_branch, "v4.3.0"]).unwrap();
        for message in ["unmerged one", "unmerged two"] {
            git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", message]).unwrap();
        }
        git(repo, &["push", "origin", unmerged_branch]).unwrap();
        git(repo, &["checkout", "main"]).unwrap();

        let store = open_task_store(&root).unwrap();
        shipped.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:release-fixture".into(),
            target_branch: "main".into(),
        });
        store.update(&shipped).unwrap();
        let mut current = Task::new("cas-next001".into(), "Current train".into());
        current.task_type = TaskType::Epic;
        current.labels.push("release-train".into());
        current.branch = Some(next_lane.into());
        current.deliverables.work_target = shipped.deliverables.work_target.clone();
        store.add(&current).unwrap();

        let mut shipped_child = Task::new("cas-a100".into(), "GH #101 GH #102 GH #103 GH #104 GH #105: shipped fix".into());
        shipped_child.origin_project = Some("release-fixture".into());
        shipped_child.assignee = Some(owner.id.clone());
        shipped_child.status = TaskStatus::AwaitingMerge;
        shipped_child.deliverables.factory_branch_anchor = Some(anchor);
        let shipped_target = WorkTarget {
            repo_selector: "project:release-fixture".into(),
            target_branch: old_lane.clone(),
        };
        shipped_child.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: shipped_target.clone(),
            assignee: owner.id.clone(),
            branch: reused_branch.into(),
            base_sha: release_sha.clone(),
        });
        shipped_child.deliverables.work_target = Some(shipped_target);
        assert_eq!(unmerged_factory_commit_count(repo, &shipped_child, &release_sha), 1);
        store.create_atomic(&shipped_child, &[], Some(&shipped.id), None).unwrap();
        let mut unmerged_child = Task::new("cas-a102".into(), "GH #102: remaining part".into());
        unmerged_child.origin_project = Some("release-fixture".into());
        let unmerged_target = WorkTarget {
            repo_selector: "project:release-fixture".into(),
            target_branch: old_lane.clone(),
        };
        unmerged_child.deliverables.work_target = Some(unmerged_target.clone());
        unmerged_child.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: unmerged_target,
            assignee: owner.id.clone(),
            branch: unmerged_branch.into(),
            base_sha: release_sha,
        });
        store.create_atomic(&unmerged_child, &[], Some(&shipped.id), None).unwrap();
        let mut another_open_child = Task::new("cas-a101".into(), "Move to successor".into());
        another_open_child.origin_project = Some("release-fixture".into());
        another_open_child.deliverables.work_target = Some(WorkTarget {
            repo_selector: "project:release-fixture".into(),
            target_branch: old_lane.clone(),
        });
        store.create_atomic(&another_open_child, &[], Some(&shipped.id), None).unwrap();

        let mut prior = Task::new("cas-prior".into(), "GH #104: older released part".into());
        prior.origin_project = Some("release-fixture".into());
        prior.status = TaskStatus::Closed;
        prior.deliverables.factory_branch_anchor = shipped_child.deliverables.factory_branch_anchor.clone();
        store.add(&prior).unwrap();
        let hidden = Task::new("cas-hidden".into(), "GH #105: unfinished hidden part".into());
        store.add(&hidden).unwrap();
        let queue = crate::cloud::SyncQueue::open(&root).unwrap();
        queue.init().unwrap();
        queue.quarantine_row(crate::cloud::QUARANTINE_TASK, &hidden.id, "fixture hidden reference").unwrap();
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        env.set("CAS_SESSION_ID", &owner.id);
        env.set("CAS_AGENT_NAME", &owner.name);
        env.set("CAS_AGENT_ROLE", "supervisor");
        let gh = repo.join("fixture-gh.py");
        fs::write(&gh, r#"#!/usr/bin/env python3
import json, pathlib, sys
root = pathlib.Path(__file__).parent
args = sys.argv[1:]
with (root / 'gh-calls.jsonl').open('a') as log:
    log.write(json.dumps(args) + '\n')
if (root / 'gh-offline').exists():
    print('fixture offline', file=sys.stderr)
    sys.exit(1)
if args[:2] == ['issue', 'list']:
    print(json.dumps([{'number': n} for n in [101, 102, 103, 104, 105] if not (root / f'closed-{n}').exists()]))
elif args[:2] == ['issue', 'close']:
    if args[2] == '103':
        print('fixture transport failure', file=sys.stderr)
        sys.exit(1)
    (root / f'closed-{args[2]}').touch()
else:
    sys.exit(2)
"#).unwrap();
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        }
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        let _cwd = env.enter_dir(repo);
        assert!(preview_shipped_train(&root, &shipped.id, "v4.3.1").is_err());
        assert_eq!(store.get(&shipped.id).unwrap().status, TaskStatus::Open);
        assert_eq!(store.get_parent_epic(&unmerged_child.id).unwrap().unwrap().id, shipped.id);
        assert_eq!(store.get(&unmerged_child.id).unwrap().deliverables.work_target.unwrap().target_branch, old_lane);
        let preview = preview_shipped_train(&root, &shipped.id, "v4.3.0").unwrap();
        assert!(preview.contains("cas-a102: HOLD (not in tag; 2 unmerged commits)"), "{preview}");
        assert!(preview.contains("cas-a101: HOLD (not in tag; 0 unmerged commits)"), "{preview}");
        assert!(preview.contains("no writes"), "{preview}");
        let tag_receipt = crate::qa_batch::prepare_release_tag_receipt(
            &root,
            std::slice::from_ref(&shipped_child.id),
            "v4.3.0",
        ).unwrap();
        assert_eq!(tag_receipt.task_heads.get(&shipped_child.id), shipped_child.deliverables.factory_branch_anchor.as_ref());
        assert_eq!(store.get(&shipped.id).unwrap().status, TaskStatus::Open);
        assert_eq!(store.get_parent_epic(&unmerged_child.id).unwrap().unwrap().id, shipped.id);
        assert_eq!(store.get(&unmerged_child.id).unwrap().deliverables.work_target.unwrap().target_branch, old_lane);
        assert_eq!(store.get_parent_epic(&another_open_child.id).unwrap().unwrap().id, shipped.id);
        assert_eq!(store.get(&another_open_child.id).unwrap().deliverables.work_target.unwrap().target_branch, old_lane);
        assert!(cas_store::release_verdicts_for_task(&root, "release-fixture", &shipped_child.id).unwrap().is_empty());
    }

    fn published_backfill_fixture() -> (tempfile::TempDir, PathBuf, Task, Task) {
        let (temp, root, mut train, _, _) = fixture();
        let repo = temp.path();
        fs::write(root.join("config.toml"),
            "[project]\ncanonical_id = 'release-fixture'\n[factory]\nepic_base_branch = 'main'\nrelease_train = true\n[qa]\nmode = 'batch'\n").unwrap();
        let bare = repo.join("origin.git");
        git(repo, &["init", "--bare", bare.to_str().unwrap()]).unwrap();
        git(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]).unwrap();
        git(repo, &["tag", "v4.3.0"]).unwrap();
        git(repo, &["push", "origin", "main", train.branch.as_deref().unwrap(), "--tags"]).unwrap();
        train.labels.push("release-train-cut".into());
        train.deliverables.work_target.as_mut().unwrap().repo_selector = "project:release-fixture".into();
        let store = open_task_store(&root).unwrap();
        store.update(&train).unwrap();
        let mut successor = Task::new("cas-next001".into(), "Next train".into());
        successor.task_type = TaskType::Epic;
        successor.labels.push("release-train".into());
        successor.branch = Some("epic/release-train-next001".into());
        successor.deliverables.work_target = train.deliverables.work_target.clone();
        store.add(&successor).unwrap();
        (temp, root, train, successor)
    }

    #[test]
    fn backfill_preview_checks_release_close_admission_cas_e8cc() {
        let (temp, root, train, _) = published_backfill_fixture();
        let repo = temp.path();
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let _cwd = env.enter_dir(repo);
        let store = open_task_store(&root).unwrap();
        let mut child = Task::new("cas-a100".into(), "Shipped dedicated review".into());
        child.origin_project = Some("release-fixture".into());
        child.status = TaskStatus::AwaitingMerge;
        child.deliverables.factory_branch_anchor = Some(git(repo, &["rev-parse", "HEAD"]).unwrap());
        child.deliverables.work_target = train.deliverables.work_target.clone();
        store.create_atomic(&child, &[], Some(&train.id), None).unwrap();
        for gate in ["own-review", "ci-override", "request-changes"] {
            let mut held = store.get(&child.id).unwrap();
            held.deliverables.merge_ci_admission = None;
            if gate == "ci-override" {
                held.deliverables.merge_ci_admission = Some(cas_types::MergeCiAdmission::Override);
            } else if gate == "request-changes" {
                held.status = TaskStatus::Open;
                held.deliverables.historical_factory_branch_anchors = held.deliverables.factory_branch_anchor.take().into_iter().collect();
            }
            store.update(&held).unwrap();
            preview_shipped_train(&root, &train.id, "v4.3.0").unwrap();
            assert!(preview_release_close_hold(&root, &held, repo).is_some(), "{gate}");
            let after = store.get(&held.id).unwrap();
            assert_eq!(after.status, held.status);
            assert_eq!(after.deliverables.factory_branch_anchor, held.deliverables.factory_branch_anchor);
            assert_eq!(store.get_parent_epic(&held.id).unwrap().unwrap().id, train.id);
            assert_eq!(store.get(&train.id).unwrap().status, TaskStatus::Open);
            assert!(cas_store::release_verdicts_for_task(&root, "release-fixture", &held.id).unwrap().is_empty());
        }
    }

    #[test]
    fn backfill_uses_later_published_tag_for_shipped_child_cas_e8cc() {
        let (temp, root, train, _) = published_backfill_fixture();
        let repo = temp.path();
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let _cwd = env.enter_dir(repo);
        let base = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["checkout", "-b", "factory/later-shipped"]).unwrap();
        fs::write(repo.join("later.txt"), "later release delivery\n").unwrap();
        git(repo, &["add", "later.txt"]).unwrap();
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-m", "fix(cas-later001): later release delivery"]).unwrap();
        let anchor = git(repo, &["rev-parse", "HEAD"]).unwrap();
        git(repo, &["tag", "v4.4.0"]).unwrap();
        git(repo, &["push", "origin", "refs/tags/v4.4.0"]).unwrap();
        git(repo, &["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "--allow-empty", "-m", "another task reuses this branch"]).unwrap();
        let mut child = Task::new("cas-later001".into(), "Shipped by later release".into());
        child.origin_project = Some("release-fixture".into());
        child.status = TaskStatus::AwaitingMerge;
        child.assignee = Some("release-owner".into());
        child.deliverables.factory_branch_anchor = Some(anchor.clone());
        child.deliverables.work_target = train.deliverables.work_target.clone();
        child.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: child.deliverables.work_target.clone().unwrap(),
            assignee: "release-owner".into(), branch: "factory/later-shipped".into(), base_sha: base,
        });
        child.deliverables.merge_ci_admission = Some(cas_types::MergeCiAdmission::Override);
        let store = open_task_store(&root).unwrap();
        store.create_atomic(&child, &[], Some(&train.id), None).unwrap();
        let preview = preview_shipped_train(&root, &train.id, "v4.3.0").unwrap();
        let line = preview.lines().find(|line| line.contains("cas-later001: ")).unwrap();
        assert!(!line.contains("not in tag"), "{preview}");
        let receipt = crate::qa_batch::prepare_release_tag_receipt(&root, std::slice::from_ref(&child.id), "v4.4.0").unwrap();
        assert_eq!(receipt.task_heads.get(&child.id), Some(&anchor));
        assert_eq!(store.get_parent_epic(&child.id).unwrap().unwrap().id, train.id);
        assert_eq!(store.get(&child.id).unwrap().status, TaskStatus::AwaitingMerge);
    }

    #[test]
    fn backfill_continues_after_bad_train_and_accepts_legacy_train_lane() {
        let (temp, root, _, _, _) = fixture();
        let repo = temp.path();
        let bare = temp.path().join("origin.git");
        fs::write(
            root.join("config.toml"),
            "[project]\ncanonical_id = \"release-fixture\"\n\n[factory]\nepic_base_branch = \"main\"\nrelease_train = true\n",
        ).unwrap();
        git(repo, &["init", "--bare", bare.to_str().unwrap()]).unwrap();
        git(repo, &["remote", "set-url", "origin", bare.to_str().unwrap()]).unwrap();
        let store = open_task_store(&root).unwrap();
        let target = WorkTarget {
            repo_selector: "project:release-fixture".into(),
            target_branch: "main".into(),
        };
        let mut current = Task::new("cas-51aa9".into(), "Current train".into());
        current.task_type = TaskType::Epic;
        current.labels.push("release-train".into());
        current.branch = Some("epic/release-train-vnext-cas-51aa9".into());
        current.deliverables.work_target = Some(target.clone());
        store.add(&current).unwrap();

        let trains = [
            ("cas-c4a0", "v4.3.0"),
            ("cas-baf5", "v4.4.0"),
            ("cas-dcb3", "v4.5.0"),
            ("cas-d7c7", "v4.6.0"),
        ];
        let main = git(repo, &["rev-parse", "main"]).unwrap();
        for (id, tag) in trains {
            let lane = if id == "cas-d7c7" {
                "epic/release-train-v4-5-1-cas-d7c7".to_string()
            } else {
                format!("epic/release-train-{id}")
            };
            git(repo, &["branch", &lane, &main]).unwrap();
            let mut train = Task::new(id.into(), format!("Release train {id}").into());
            train.task_type = if id == "cas-c4a0" { TaskType::Task } else { TaskType::Epic };
            if id != "cas-d7c7" {
                train.labels.push("release-train".into());
            }
            train.branch = Some(lane);
            train.deliverables.work_target = Some(target.clone());
            store.add(&train).unwrap();
            git(repo, &["tag", "-a", tag, "-m", tag]).unwrap();
        }
        let mut push = vec!["push", "origin", "main"];
        let lanes = trains.iter().map(|(id, _)| {
            if *id == "cas-d7c7" {
                "epic/release-train-v4-5-1-cas-d7c7".to_string()
            } else {
                format!("epic/release-train-{id}")
            }
        }).collect::<Vec<_>>();
        push.extend(lanes.iter().map(String::as_str));
        push.push("--tags");
        git(repo, &push).unwrap();

        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let _cwd = env.enter_dir(repo);
        assert!(backfill(&BackfillArgs { dry_run: true }, &root).is_err());
        for (id, _) in trains {
            assert_eq!(store.get(id).unwrap().status, TaskStatus::Open, "dry-run mutated {id}");
        }
        // Backfill never writes a train's status: each finished train is held
        // for the shared release reconciliation (cas-c1db), which this
        // non-GitHub fixture cannot resolve, so every train stays open.
        for _ in 0..2 {
            assert!(backfill(&BackfillArgs { dry_run: false }, &root).is_err());
            for (id, _) in trains {
                assert_eq!(store.get(id).unwrap().status, TaskStatus::Open, "{id}");
            }
        }
    }
}
