use std::path::{Path, PathBuf};
use crate::bounded_process::Command;

use cas_store::{KnownRepoBinding, KnownRepoStore};
use cas_types::WorkTarget;

pub use cas_repo_facts::repo_context::{
    BoundedRepoError, BoundedRepoProbe, RepoContext, canonical_selector,
    default_child_work_target_from_epic, effective_epic_branch, git_layout,
    inherited_work_target_from_epic, repo_answers_to, resolve_path_context_bounded, resolve_repo_context,
    resolve_repo_context_bounded, validate_target_branch,
};
use cas_repo_facts::repo_context::{
    canonical, current_epic_work_target, git_output, removed_epic_worktree_target,
    repo_identities, selector_for_repo, validate_binding,
};

pub(crate) fn landed_task_warning(context: &RepoContext, task_id: &str) -> Option<String> {
    let branch = cas_runtime::git_evidence::normalize_external_target_branch(&context.target_branch);
    let output = Command::new("git")
        .arg("-C")
        .arg(&context.repo_root)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "log",
            "-1",
            "--format=%h %s",
            "--fixed-strings",
            &format!("--grep={task_id}"),
            &format!("refs/remotes/origin/{branch}"),
            "--",
        ])
        .output()
        .ok()?;
    let matched = String::from_utf8_lossy(&output.stdout);
    let matched = matched.trim();
    (output.status.success() && !matched.is_empty()).then(|| {
        format!("Warning: {task_id}: {matched} — this task may already be fixed on {branch}; check before staffing")
    })
}

/// Resolve the actual checkout root and shared Git common directory for a
/// caller that supplied a local project root.
///
/// [`git_layout`] deliberately collapses linked worktrees to the primary
/// checkout so host-repository discovery and binding identity remain stable.
/// That is wrong for local config lookup: an ignored `.cas/` directory may
/// exist only in the linked checkout. Keep the checkout root here so its
/// project selector is checked before falling back to the host registry.
fn git_checkout_layout(path: &Path) -> Result<(PathBuf, PathBuf), String> {
    let checkout_root = canonical(PathBuf::from(git_output(
        path,
        &["rev-parse", "--show-toplevel"],
    )?));
    let common_raw = PathBuf::from(git_output(path, &["rev-parse", "--git-common-dir"])?);
    let common_dir = canonical(if common_raw.is_absolute() {
        common_raw
    } else {
        path.join(common_raw)
    });
    Ok((checkout_root, common_dir))
}

/// Resolve a path supplied to the host-local binding CLI. Bindings require a
/// real canonical repository root, not a symlink, nested path, or linked
/// worktree checkout.
pub fn binding_identity_for_path(path: &Path) -> Result<(String, PathBuf, PathBuf), String> {
    let absolute_input = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("cannot resolve current directory: {error}"))?
            .join(path)
    };
    let mut prefix = PathBuf::new();
    for component in absolute_input.components() {
        prefix.push(component.as_os_str());
        if matches!(component, std::path::Component::Normal(_))
            && std::fs::symlink_metadata(&prefix)
                .map(|metadata| metadata.file_type().is_symlink())
                .unwrap_or(false)
        {
            return Err("repository path and its parents must not be symlinks".to_string());
        }
    }
    let metadata = std::fs::symlink_metadata(&absolute_input)
        .map_err(|error| format!("cannot inspect repository path: {error}"))?;
    if !metadata.is_dir() {
        return Err("repository path must be a directory".to_string());
    }
    let canonical_input = absolute_input
        .canonicalize()
        .map_err(|error| format!("cannot canonicalize repository path: {error}"))?;
    let (repo_root, git_common_dir) = git_layout(&canonical_input)?;
    if repo_root != canonical_input {
        return Err(
            "repository path must be the canonical root whose Git common directory is being bound"
                .to_string(),
        );
    }
    if !git_common_dir.is_dir() {
        return Err("resolved Git common directory is unavailable".to_string());
    }
    let selector = selector_for_repo(&repo_root)?;
    Ok((selector, repo_root, git_common_dir))
}

pub fn binding_is_live(binding: &KnownRepoBinding) -> bool {
    validate_binding(binding, &binding.selector).is_ok()
}

pub fn resolve_default_branch(repo_root: &Path) -> Result<String, String> {
    crate::worktree::GitOperations::new(repo_root.to_path_buf()).default_branch().map_err(|error| error.to_string())
}

/// Create the portable durable target. An omitted target remains `None` for
/// legacy/non-git task stores; an explicitly supplied path always fails closed.
// gate-audit[input]: Validates repository selector and target syntax before policy admission.
pub fn declare_work_target(
    cas_root: &Path,
    target_repo: Option<&str>,
    target_branch: Option<&str>,
) -> Result<Option<WorkTarget>, String> {
    if target_repo.is_none() && target_branch.is_none() {
        return Ok(None);
    }
    let input = target_repo
        .map(PathBuf::from)
        .unwrap_or_else(|| cas_root.to_path_buf());
    let (repo_root, _) = git_layout(&input).map_err(|reason| {
        format!(
            "WORK TARGET REJECTED: cannot resolve target repository {}: {reason}",
            input.display()
        )
    })?;
    let repo_selector = selector_for_repo(&repo_root)
        .map_err(|reason| format!("WORK TARGET REJECTED: {reason}"))?;
    let target_branch = match target_branch {
        Some(branch) => validate_target_branch(&repo_root, branch)?,
        None => resolve_default_branch(&repo_root)
            .map_err(|reason| format!("WORK TARGET REJECTED: {reason}"))?,
    };
    crate::store::known_repos::register_repo_strict(&repo_root).map_err(|error| {
        crate::store::known_repos::host_registry_write_error(&repo_root, &error)
    })?;
    Ok(Some(WorkTarget {
        repo_selector,
        target_branch,
    }))
}

/// The checkout and integration branch a targetless task would default to:
/// `[factory] epic_base_branch`, else the detected default branch.
pub fn integration_branch(cas_root: &Path) -> Option<(PathBuf, String)> {
    let (checkout_root, _) = git_checkout_layout(cas_root).ok()?;
    let branch = crate::config::Config::configured_epic_base_branch(&checkout_root)
        .or_else(|| resolve_default_branch(&checkout_root).ok())?;
    let branch = validate_target_branch(&checkout_root, &branch).ok()?;
    Some((checkout_root, branch))
}

/// Anchor a targetless Git task to the integration branch at creation.
/// Non-Git task stores retain their legacy target-free behavior.
pub(crate) fn standalone_work_target(
    cas_root: &Path,
) -> Result<(Option<WorkTarget>, Option<String>), String> {
    let Ok((checkout_root, _)) = git_checkout_layout(cas_root) else {
        return Ok((None, None));
    };
    let unresolved_warning = |reason: &str| {
        format!(
            "\n\n⚠️ WORK TARGET UNRESOLVED: no target could be detected or persisted ({reason}). \
             This task has no work target. Run `cas config set factory.epic_base_branch <branch>` \
             or pass target_branch when creating the task."
        )
    };
    let configured = crate::config::Config::configured_epic_base_branch(&checkout_root);
    let branch = match configured.as_deref() {
        Some(branch) => branch.to_string(),
        None => match resolve_default_branch(&checkout_root) {
            Ok(branch) => branch,
            Err(error) => return Ok((None, Some(unresolved_warning(&error)))),
        },
    };
    let target = match declare_work_target(
        cas_root,
        Some(checkout_root.to_string_lossy().as_ref()),
        Some(&branch),
    ) {
        Ok(target) => target,
        Err(error) => return Ok((None, Some(unresolved_warning(&error)))),
    };
    let warning = configured.is_none().then(|| {
        format!(
            "\n\n⚠️ WORK TARGET DEFAULTED: no [factory] epic_base_branch is configured. \
             This task is explicitly targeted to detected trunk `{branch}`. \
             If your integration branch differs, run \
             `cas config set factory.epic_base_branch <branch>` or pass target_branch when \
             creating the task."
        )
    });
    Ok((target, warning))
}

/// `local_merge` when the repository a task targets is a Git checkout with no
/// `origin`, where the `push_branch` default can only fail at the worker's
/// push (GH #2507). `None` leaves the default alone, including whenever Git
/// cannot answer.
pub(crate) fn remote_less_delivery_default(
    cas_root: &Path,
    target_repo: Option<&str>,
) -> Option<cas_types::DeliveryMode> {
    let input = target_repo.map(PathBuf::from).unwrap_or_else(|| cas_root.to_path_buf());
    git_layout(&input).ok()?;
    git_output(&input, &["remote", "get-url", "origin"])
        .is_err()
        .then_some(cas_types::DeliveryMode::LocalMerge)
}

/// Resolve the lane when the caller already verified the epic's repository.
pub fn effective_epic_branch_in_repo<'a>(
    cas_root: &Path,
    repo: &Path,
    epic: &'a cas_types::Task,
) -> Option<&'a str> {
    removed_epic_worktree_target(cas_root, repo, epic, None)
        .or_else(|| effective_epic_branch(epic))
}

/// Status and close walk saved child targets directly. Repair their in-memory
/// view of legacy inherited targets without touching explicit pins or records.
pub(crate) fn resolve_removed_epic_worktree_targets(
    cas_root: &Path,
    repo: &Path,
    epic: &cas_types::Task,
    children: &mut [cas_types::Task],
) -> Option<cas_types::Task> {
    let durable = removed_epic_worktree_target(cas_root, repo, epic, None)?;
    let selector = canonical_selector(&epic.deliverables.work_target.as_ref()?.repo_selector);
    for child in children.iter_mut().filter(|child| !child.deliverables.work_target_pinned) {
        if let Some(target) = child.deliverables.work_target.as_mut()
            && epic.branch.as_ref() == Some(&target.target_branch)
            && selector == canonical_selector(&target.repo_selector)
        {
            target.target_branch = durable.into();
        }
    }
    let mut epic = epic.clone();
    epic.branch = Some(durable.into());
    Some(epic)
}

/// Resolve an explicit sync ref only within this repository's task scope.
pub(crate) fn effective_epic_ref(cas_root: &Path, branch: &str) -> String {
    let Ok((repo, _)) = git_checkout_layout(cas_root) else {
        return branch.into();
    };
    let Ok(repo_selector) = selector_for_repo(&repo) else {
        return branch.into();
    };
    current_epic_work_target(
        cas_root,
        &repo,
        &WorkTarget {
            repo_selector,
            target_branch: branch.into(),
        },
        None,
    )
}

/// Read project metadata from the task's assigned checkout, while repository
/// identity and target selection still come from the durable work target.
/// A worker from another repository must never supply this task's registry.
pub fn resolve_task_metadata_repo(
    cas_root: &Path,
    task: &cas_types::Task,
) -> Result<PathBuf, String> {
    let store = crate::store::open_task_store(cas_root).map_err(|error| error.to_string())?;
    let parent = store.get_parent_epic(&task.id).map_err(|error| error.to_string())?;
    let target = effective_task_work_target(task, parent.as_ref());
    let repo = if let Some(target) = target {
        resolve_repo_context(cas_root, &target)?.repo_root
    } else {
        super::lifecycle::close_ops::resolve_close_gate_repo_root(cas_root)
            .unwrap_or_else(|_| if cas_root.file_name().is_some_and(|name| name == ".cas") {
                cas_root.parent().unwrap_or(cas_root).to_path_buf()
            } else { cas_root.to_path_buf() })
    };
    let worker = crate::factory_worker_check::assigned_worker_checkout(cas_root, task).ok()
        .or_else(|| task.worktree_id.as_deref().and_then(|id| {
            crate::store::open_worktree_store(cas_root).ok()?.get(id).ok()
                .filter(|worktree| worktree.removed_at.is_none() && worktree.path.is_dir())
                .map(|worktree| worktree.path)
        }));
    let Some(worker) = worker else { return Ok(repo) };
    let (_, expected_common) = git_layout(&repo)?;
    let (checkout, actual_common) = git_checkout_layout(&worker)?;
    if actual_common != expected_common {
        return Err("task metadata checkout does not belong to its target repository".into());
    }
    Ok(checkout)
}

pub fn effective_task_work_target(
    task: &cas_types::Task,
    epic: Option<&cas_types::Task>,
) -> Option<WorkTarget> {
    epic.filter(|_| task.task_type != cas_types::TaskType::Epic)
        .and_then(|epic| default_child_work_target_from_epic(task, epic))
        .or_else(|| task.deliverables.work_target.clone())
}

/// cas-c85e (GH #997): the WorkTarget a task should carry after being moved
/// into `epic` (`task update epic=`), or `None` to keep its current target.
///
/// Extends [`default_child_work_target_from_epic`] to a move between epics: a
/// target that is still exactly a previous parent epic's base or lane was
/// inherited, not chosen, so it follows the task to the new epic. Any other
/// distinct target is an explicit pin and stays authoritative. A standalone
/// creation default also follows an epic whose own target is already its
/// lane, provided both bindings resolve to the same Git repository.
///
/// cas-6fb6: a target that is any other epic's lane also follows, even when
/// the old parent edge is already gone (dep_remove first) or that epic carries
/// only a `branch`. `known_epics` is called only when the cheaper checks fail.
pub(crate) fn work_target_for_task_moved_into_epic(
    cas_root: &Path,
    task: &cas_types::Task,
    epic: &cas_types::Task,
    previous_parents: &[cas_types::Task],
    known_epics: impl FnOnce() -> Vec<cas_types::Task>,
) -> Option<WorkTarget> {
    if let Some(target) = default_child_work_target_from_epic(task, epic) {
        return Some(target);
    }
    let task_target = task.deliverables.work_target.as_ref()?;
    let inherited = inherited_work_target_from_epic(epic)?;
    // An explicit epic move also carries a corrected target on the old
    // parent's lane. A pin to any other branch remains authoritative.
    let inherited_from_previous_parent = previous_parents.iter().any(|parent| {
        parent.id != epic.id
            && parent.task_type == cas_types::TaskType::Epic
            && (inherited_work_target_from_epic(parent).as_ref() == Some(task_target)
                || (parent.deliverables.work_target.is_none()
                    && parent.branch.as_deref() == Some(task_target.target_branch.as_str())
                    && task_target.repo_selector == inherited.repo_selector)
                || (!task.deliverables.work_target_pinned
                    && parent.deliverables.work_target.as_ref() == Some(task_target)))
    });
    if inherited_from_previous_parent {
        return Some(inherited);
    }
    if task.deliverables.work_target_pinned {
        return None;
    }
    // cas-e258: the epic may already target its own lane rather than trunk.
    // Compare against the repository's standalone creation policy as well,
    // otherwise a loose task on main never follows such an epic. Resolve both
    // bindings so equivalent project/remote selectors work without moving a
    // task across repositories. An unresolved or distinct explicit pin stays.
    if let Ok(task_repo) = resolve_repo_context(cas_root, task_target)
        && let Ok(epic_repo) = resolve_repo_context(cas_root, &inherited)
        && task_repo.git_common_dir == epic_repo.git_common_dir
    {
        let standalone_branch =
            crate::config::Config::configured_epic_base_branch(&task_repo.repo_root)
                .or_else(|| resolve_default_branch(&task_repo.repo_root).ok());
        if standalone_branch.as_deref() == Some(task_target.target_branch.as_str()) {
            return Some(inherited);
        }
    }
    let same_repository = task_target.repo_selector == inherited.repo_selector
        || matches!(
            (resolve_repo_context(cas_root, task_target), resolve_repo_context(cas_root, &inherited)),
            (Ok(task_repo), Ok(epic_repo)) if task_repo.git_common_dir == epic_repo.git_common_dir
        );
    (same_repository && is_other_epic_lane(task_target, epic, &known_epics()))
        .then_some(inherited)
}

/// cas-6fb6: whether `target` is the lane of an epic other than `epic`. An
/// epic's lane is its `branch` (or, without one, its own target branch); an
/// epic with a WorkTarget must also name the same repository. A lane is
/// inherited, never an operator pin: a release or hotfix branch that no epic
/// owns stays authoritative.
fn is_other_epic_lane(target: &WorkTarget, epic: &cas_types::Task, known_epics: &[cas_types::Task]) -> bool {
    known_epics
        .iter()
        .filter(|other| other.id != epic.id && other.task_type == cas_types::TaskType::Epic)
        .any(|other| match inherited_work_target_from_epic(other) {
            Some(lane) => lane == *target,
            None => other
                .branch
                .as_deref()
                .map(str::trim)
                .is_some_and(|branch| !branch.is_empty() && branch == target.target_branch),
        })
}

/// Local evidence about whether a task is anchored in the current project.
///
/// cas-156b (GH #135). `declare_work_target` returns `Ok(None)` whenever a task
/// carries neither `target_repo` nor `target_branch`, so `task start` had
/// nothing to check and silently leased tasks foreign to the current project.
/// One contaminated database ended up with live `task_lease_history` and
/// `verifications` rows for tasks belonging to two other repositories,
/// including a supervisor-bypass close recorded against a replica while the
/// authoritative row never moved.
///
/// The naive rule — "no `target_repo` means foreign" — is unusable: factory
/// tasks routinely carry no work target at all, so it would fire on nearly
/// every legitimate start and train people to ignore the warning. The usable
/// discriminator is structural rather than name-based, and it comes from the
/// sync surface itself: [`crate::cloud::syncer`]'s pull path upserts only
/// entries, tasks, rules, skills and specs — it never writes rows to
/// `dependencies`, and per-project pull never writes `agents`. A
/// cloud-replicated foreign task therefore arrives as a *dependency orphan*
/// whose assignee names nobody registered on this host, while a native factory
/// task is created through `create_atomic(&task, &blocked_by_ids, epic_id)`
/// and carries a `ParentChild` edge to its epic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TaskAnchorEvidence {
    /// The task declares an explicit work target. Those tasks are already
    /// resolved (and failed closed) by [`resolve_repo_context`].
    pub has_work_target: bool,
    /// Count of dependency edges of any type touching this task in the local
    /// database — epic parent, blockers, children, related.
    pub dependency_edge_count: usize,
    /// The task's assignee matches an agent registered on this host.
    pub assignee_is_local_agent: bool,
    /// Cloud sync is configured for this project. A database that never syncs
    /// cannot have received a replica, so it can never produce this warning.
    pub cloud_sync_configured: bool,
}

/// Whether a task about to be started has no anchor in the current project.
///
/// Fail-silent by design: each field is a *veto*, so the burden of proof is on
/// warning, not on staying quiet. Only a task that clears every veto at once is
/// reported. See [`TaskAnchorEvidence`] for why these four signals discriminate.
pub(crate) fn task_has_no_local_anchor(evidence: &TaskAnchorEvidence) -> bool {
    !evidence.has_work_target
        && evidence.dependency_edge_count == 0
        && !evidence.assignee_is_local_agent
        && evidence.cloud_sync_configured
}

/// Advisory text for a start whose task has no anchor in the current project.
///
/// Deliberately non-blocking: the lease still proceeds. A false positive must
/// cost a line of output, never a blocked start.
pub(crate) fn unanchored_task_start_warning(
    task_id: &str,
    repo_root: &Path,
    canonical_id: Option<&str>,
) -> String {
    let project = match canonical_id {
        Some(id) => format!("{} (cloud project `{id}`)", repo_root.display()),
        None => repo_root.display().to_string(),
    };
    format!(
        "\n\n⚠️  NO ANCHOR IN THIS PROJECT — task {task_id} has no evidence of belonging here.\n\
         It declares no target repository, has no dependency edge (no epic parent, no \
         blocker, no child) in this database, and its assignee is not an agent registered \
         on this host. Current project: {project}.\n\
         That is the fingerprint of a task replicated from another project: cloud pull \
         writes tasks but never dependency edges, so a foreign row arrives orphaned. The \
         lease was still taken — this is advisory, not a block — but if this task belongs \
         to a different repository, stop now: working it here records lease, verification \
         and close rows against a replica while the authoritative task never updates, \
         corrupting both projects' histories.\n\
         If it does belong here: `{tool_prefix}task action=update id={task_id} \
         target_repo=<path> target_branch=<branch>` to anchor it and silence this.\n\
         If it is contamination: `cas cloud purge-foreign` (preview first) to drop \
         foreign rows and re-pull.",
        tool_prefix = crate::tools::core::guidance::caller_prefix()
    )
}

/// Resolve a work target from the explicitly supplied project root only.
///
/// Informational paths such as merge-request revalidation may already hold the
/// authoritative project root, but the general resolver also consults the
/// host-wide known-repository registry so cross-repository lifecycle mutations
/// can resolve portable selectors. That registry is ambient state: a stale or
/// concurrently registered checkout can make an otherwise local selector look
/// ambiguous. Callers that have an explicit local root should use this helper
/// first and fall back to [`resolve_repo_context`] only for cross-repository
/// targets.
pub(crate) fn resolve_repo_context_from_local_root(
    cas_root: &Path,
    target: &WorkTarget,
) -> Result<RepoContext, String> {
    let (repo_root, git_common_dir) = match git_checkout_layout(cas_root) {
        Ok(layout) => layout,
        Err(error) => {
            tracing::debug!(
                resolution = "local_layout_error",
                cas_root = %cas_root.display(),
                target_selector = %target.repo_selector,
                error = %error,
                "merge revalidation local-root resolver could not inspect checkout"
            );
            return Err(error);
        }
    };
    if !repo_answers_to(&repo_root, &target.repo_selector) {
        tracing::debug!(
            resolution = "local_selector_mismatch",
            cas_root = %cas_root.display(),
            checkout_root = %repo_root.display(),
            git_common_dir = %git_common_dir.display(),
            target_selector = %target.repo_selector,
            identities = ?repo_identities(&repo_root),
            "merge revalidation local-root resolver rejected checkout identity"
        );
        return Err("explicit project root does not match work target selector".to_string());
    }
    let branch = current_epic_work_target(cas_root, &repo_root, target, None);
    let target_branch = validate_target_branch(&repo_root, &branch)?;
    tracing::debug!(
        resolution = "local_checkout",
        cas_root = %cas_root.display(),
        checkout_root = %repo_root.display(),
        git_common_dir = %git_common_dir.display(),
        target_selector = %target.repo_selector,
        target_branch = %target_branch,
        "merge revalidation resolved from explicit checkout root"
    );
    Ok(RepoContext {
        repo_selector: target.repo_selector.clone(),
        repo_root,
        git_common_dir,
        target_branch,
    })
}

pub(crate) fn resolve_path_context(
    path: &Path,
    target_branch: &str,
) -> Result<RepoContext, String> {
    let (repo_root, git_common_dir) = git_layout(path)?;
    Ok(RepoContext {
        repo_selector: selector_for_repo(&repo_root)?,
        repo_root,
        git_common_dir,
        target_branch: target_branch.to_string(),
    })
}

pub(crate) fn validate_worktree_binding(
    task_id: &str,
    expected: &RepoContext,
    actual: &RepoContext,
    actual_branch: &str,
    worktree_path: &Path,
) -> Result<(), String> {
    // cas-1a1c (GH #151). `expected.repo_selector` is copied verbatim from the
    // task by `resolve_repo_context`, while `actual.repo_selector` is computed
    // fresh by `selector_for_repo`, which returns only the highest-priority
    // identity. A pinned checkout therefore compared `project:<pin>` against a
    // task's `remote:<origin>` and failed on its own repository — the same
    // defect as the work-target matcher, one door further in. Compare against
    // the checkout's full identity set, canonicalized on both sides.
    let want = canonical_selector(&expected.repo_selector);
    let selector_matches = canonical_selector(&actual.repo_selector) == want
        || repo_identities(&actual.repo_root)
            .iter()
            .any(|identity| canonical_selector(identity) == want);
    if selector_matches
        && actual.repo_root == expected.repo_root
        && actual.git_common_dir == expected.git_common_dir
        && actual_branch == expected.target_branch
    {
        return Ok(());
    }
    Err(format!(
        "⚠️ WORKTREE REPOSITORY MISMATCH\n\n\
         Task {task_id} targets repository `{}` (normalized `{want}`) branch \
         `{}`, but worktree {} resolves to repository `{}` (normalized `{}`) \
         branch `{actual_branch}` with a different canonical host-local \
         root/common-dir identity. Refusing before merge/reachability checks.",
        expected.repo_selector,
        expected.target_branch,
        worktree_path.display(),
        actual.repo_selector,
        canonical_selector(&actual.repo_selector),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env_guard::TestEnvGuard;

    fn git(repo: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn linked_worktree_and_symlink_share_selector_and_common_dir() {
        let dir = tempfile::TempDir::new().unwrap();
        let main = dir.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q", "-b", "master"]);
        git(
            &main,
            &["remote", "add", "origin", "git@github.com:org/repo.git"],
        );
        std::fs::write(main.join("a"), "a").unwrap();
        git(&main, &["add", "a"]);
        git(
            &main,
            &[
                "-c",
                "user.name=Cassy",
                "-c",
                "user.email=cas@example.com",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        let linked = dir.path().join("linked");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "factory/w",
                linked.to_str().unwrap(),
            ],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(&linked, dir.path().join("alias")).unwrap();

        std::fs::create_dir(main.join(".cas")).unwrap();
        std::fs::write(main.join(".cas/config.toml"), "[project]\ncanonical_id = \"cas-src\"\n").unwrap();
        assert!(!linked.join(".cas").exists());
        assert!(repo_answers_to(&main, "project:cas-src"));
        assert!(repo_answers_to(&linked, "project:cas-src"));
        assert_eq!(selector_for_repo(&linked).unwrap(), "project:cas-src");

        let a = resolve_path_context(&main, "master").unwrap();
        let b = resolve_path_context(&linked, "master").unwrap();
        assert_eq!(a.repo_selector, b.repo_selector);
        assert_eq!(a.git_common_dir, b.git_common_dir);
        #[cfg(unix)]
        {
            let c = resolve_path_context(&dir.path().join("alias"), "master").unwrap();
            assert_eq!(a.git_common_dir, c.git_common_dir);
        }

        // A linked checkout's explicit identity keeps precedence over fallback.
        std::fs::create_dir(linked.join(".cas")).unwrap();
        std::fs::write(linked.join(".cas/config.toml"), "[project]\ncanonical_id = \"linked-project\"\n").unwrap();
        assert!(repo_answers_to(&linked, "project:linked-project"));
        assert!(!repo_answers_to(&linked, "project:cas-src"));
    }

    #[test]
    fn local_root_resolver_uses_linked_checkout_root_for_identity() {
        TestEnvGuard::run_with_temp_home(|_| {
            let dir = tempfile::TempDir::new().unwrap();
            let main = dir.path().join("main");
            std::fs::create_dir(&main).unwrap();
            git(&main, &["init", "-q", "-b", "main"]);
            std::fs::write(main.join("base.txt"), "base\n").unwrap();
            git(&main, &["add", "base.txt"]);
            git(
                &main,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "base",
                ],
            );

            let linked = dir.path().join("linked");
            git(
                &main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "factory/local",
                    linked.to_str().unwrap(),
                ],
            );
            std::fs::create_dir(linked.join(".cas")).unwrap();
            std::fs::write(
                linked.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"linked-project\"\n",
            )
            .unwrap();

            let target = WorkTarget {
                repo_selector: "project:linked-project".to_string(),
                target_branch: "main".to_string(),
            };
            let resolved = resolve_repo_context_from_local_root(&linked.join(".cas"), &target)
                .expect("linked checkout-local config must resolve before registry fallback");
            assert_eq!(resolved.repo_root, canonical(linked));
            assert_eq!(resolved.git_common_dir, canonical(main.join(".git")));
        });
    }

    #[test]
    fn explicit_target_is_normalized_registered_and_path_free_when_serialized() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let repo = fixtures.path().join("checkout");
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(
                &repo,
                &["remote", "add", "origin", "https://github.com/Org/Repo.git"],
            );
            std::fs::write(repo.join("base"), "base").unwrap();
            git(&repo, &["add", "base"]);
            git(
                &repo,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "base",
                ],
            );
            std::fs::create_dir(repo.join(".cas")).unwrap();

            let target =
                declare_work_target(&repo.join(".cas"), Some(repo.to_str().unwrap()), None)
                    .unwrap()
                    .unwrap();
            assert_eq!(target.repo_selector, "remote:github.com/Org/Repo");
            assert_eq!(target.target_branch, "main");

            let json = serde_json::to_string(&target).unwrap();
            assert!(!json.contains(home.to_string_lossy().as_ref()));
            assert!(!json.contains("repo_root"));
            assert!(!json.contains("git_common_dir"));

            let known = crate::store::known_repos::open_host_known_repo_store()
                .unwrap()
                .list()
                .unwrap();
            assert_eq!(known.len(), 1);
            assert_eq!(known[0].path, repo.canonicalize().unwrap());
        });
    }

    #[test]
    fn declared_repo_b_resolves_from_repo_a_spawn_context() {
        #[cfg(unix)]
        if let Some(fixtures) = std::env::var_os("CAS_TEST_CALLER_PROBE_FIXTURE") {
            let fixtures = PathBuf::from(fixtures);
            let target = WorkTarget {
                repo_selector: "remote:github.com/org/work-b".to_string(),
                target_branch: "main".to_string(),
            };
            let context = resolve_repo_context(&fixtures.join("spawn-a/.cas"), &target).unwrap();
            assert_eq!(context.repo_root, fixtures.join("work-b").canonicalize().unwrap());
            assert_eq!(context.repo_selector, target.repo_selector);
            return;
        }
        let _guard = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let fixtures =
            tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
        let repo_a = fixtures.path().join("spawn-a");
        let repo_b = fixtures.path().join("work-b");
        for (repo, remote) in [
            (&repo_a, "git@github.com:org/spawn-a.git"),
            (&repo_b, "git@github.com:org/work-b.git"),
        ] {
            std::fs::create_dir(repo).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
            git(repo, &["remote", "add", "origin", remote]);
            std::fs::create_dir(repo.join(".cas")).unwrap();
        }
        let target = declare_work_target(
            &repo_a.join(".cas"),
            Some(repo_b.to_str().unwrap()),
            Some("main"),
        )
        .unwrap()
        .unwrap();
        #[cfg(unix)]
        let calls = fixtures.path().join("caller-probes");
        #[cfg(unix)]
        {
            // Count actual Git layout reads through the resolver, retaining
            // real Git for the identity and target-branch checks.
            let actual_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join("git"))
                .find(|candidate| candidate.is_file())
                .unwrap();
            let bin = fixtures.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            crate::test_paths::warm_stub(
                &bin.join("git"),
                r#"#!/bin/sh
if [ "$4" = --show-toplevel ]; then
    printf '%s\n' "$2" >> "$CAS_TEST_CALLER_PROBES"
fi
exec "$CAS_TEST_REAL_GIT" "$@"
"#,
            );
            let mut paths = vec![bin];
            paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tools::core::task::repo_context::tests::declared_repo_b_resolves_from_repo_a_spawn_context",
                    "--nocapture",
                ])
                .env("CAS_TEST_CALLER_PROBE_FIXTURE", fixtures.path())
                .env("PATH", std::env::join_paths(paths).unwrap())
                .env("CAS_TEST_REAL_GIT", actual_git)
                .env("CAS_TEST_CALLER_PROBES", &calls)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        }
        #[cfg(not(unix))]
        {
            let context = resolve_repo_context(&repo_a.join(".cas"), &target).unwrap();
            assert_eq!(context.repo_root, repo_b.canonicalize().unwrap());
            assert_eq!(context.repo_selector, target.repo_selector);
        }
        #[cfg(unix)]
        let _ = target;
        #[cfg(unix)]
        {
            let caller = repo_a.canonicalize().unwrap();
            let probes = std::fs::read_to_string(calls).unwrap();
            let caller_probes = probes.lines().filter(|path| {
                let path = Path::new(path);
                path == caller.as_path() || path == caller.join(".cas")
            }).count();
            assert_eq!(caller_probes, 1, "caller layout read more than once: {probes}");
        }
    }

    #[test]
    fn duplicate_selector_binding_survives_restart_and_never_falls_back() {
        let mut guard = TestEnvGuard::temp_home();
        crate::store::known_repos::ensure_host_schema().unwrap();
        let fixtures = tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
        let repo_a = fixtures.path().join("clone-a");
        let repo_b = fixtures.path().join("clone-b");
        for repo in [&repo_a, &repo_b] {
            std::fs::create_dir(repo).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
            git(
                repo,
                &["remote", "add", "origin", "git@github.com:org/shared.git"],
            );
            std::fs::create_dir(repo.join(".cas")).unwrap();
            crate::store::known_repos::register_repo_strict(repo).unwrap();
        }
        let target = WorkTarget {
            repo_selector: "remote:github.com/org/shared".to_string(),
            target_branch: "main".to_string(),
        };
        let ambiguous = resolve_repo_context(fixtures.path(), &target).unwrap_err();
        assert!(ambiguous.contains("AMBIGUOUS WORK TARGET"));
        assert!(ambiguous.contains("known-repos bind --repo"));

        for caller in [&repo_a, &repo_b] {
            let local = resolve_repo_context(&caller.join(".cas"), &target).unwrap();
            assert_eq!(local.repo_root, caller.canonicalize().unwrap(),
                "an unbound caller inside a matching checkout uses its own checkout");
        }

        let (_, root_b, common_b) = binding_identity_for_path(&repo_b).unwrap();
        {
            let store = crate::store::known_repos::open_host_known_repo_store().unwrap();
            store
                .bind(&target.repo_selector, &root_b, &common_b)
                .unwrap();
        }

        // A fresh store open and a cwd in the newer/unrelated clone cannot
        // influence the explicit host-local choice.
        guard.set_current_dir(&repo_a);
        let resolved = resolve_repo_context(&repo_a.join(".cas"), &target).unwrap();
        assert_eq!(resolved.repo_root, repo_b.canonicalize().unwrap());
        assert_eq!(
            resolved.git_common_dir,
            repo_b.join(".git").canonicalize().unwrap()
        );

        // Live identity drift invalidates the binding. Clone A remains a
        // matching candidate, but stale bindings never fall back.
        git(
            &repo_b,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:org/changed.git",
            ],
        );
        let stale = resolve_repo_context(&repo_a.join(".cas"), &target).unwrap_err();
        assert!(stale.contains("STALE WORK TARGET BINDING"));
        assert!(!stale.contains(repo_a.to_string_lossy().as_ref()));
        assert!(!stale.contains(repo_b.to_string_lossy().as_ref()));

        let store = crate::store::known_repos::open_host_known_repo_store().unwrap();
        assert_eq!(store.unbind(&target.repo_selector).unwrap(), 1);
        let after_unbind = resolve_repo_context(&repo_a.join(".cas"), &target).unwrap();
        assert_eq!(
            after_unbind.repo_root,
            repo_a.canonicalize().unwrap(),
            "unbind removes only the binding and restores ordinary unique matching"
        );
        assert!(
            store
                .list()
                .unwrap()
                .iter()
                .any(|repo| repo.path == repo_b.canonicalize().unwrap()),
            "unbind must retain the known-repo registration"
        );
    }

    #[test]
    fn wrong_or_disappeared_binding_fails_closed_without_path_disclosure() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let intended = home.join("intended");
            let wrong = home.join("wrong");
            for (repo, remote) in [
                (&intended, "git@github.com:org/intended.git"),
                (&wrong, "git@github.com:org/wrong.git"),
            ] {
                std::fs::create_dir(repo).unwrap();
                git(repo, &["init", "-q", "-b", "main"]);
                git(repo, &["remote", "add", "origin", remote]);
                std::fs::create_dir(repo.join(".cas")).unwrap();
                crate::store::known_repos::register_repo_strict(repo).unwrap();
            }
            let (_, wrong_root, wrong_common) = binding_identity_for_path(&wrong).unwrap();
            let selector = "remote:github.com/org/intended";
            crate::store::known_repos::open_host_known_repo_store()
                .unwrap()
                .bind(selector, &wrong_root, &wrong_common)
                .unwrap();
            let target = WorkTarget {
                repo_selector: selector.to_string(),
                target_branch: "main".to_string(),
            };
            let wrong_error = resolve_repo_context(&intended.join(".cas"), &target).unwrap_err();

            assert!(!wrong_error.contains(home.to_string_lossy().as_ref()));

            std::fs::remove_dir_all(&wrong).unwrap();
            let missing_error = resolve_repo_context(&intended.join(".cas"), &target).unwrap_err();

            assert!(!missing_error.contains(home.to_string_lossy().as_ref()));
        });
    }

    #[cfg(unix)]
    #[test]
    fn binding_cli_identity_rejects_symlinks_nested_paths_and_linked_worktrees() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(
            &main,
            &["remote", "add", "origin", "git@github.com:org/shared.git"],
        );
        std::fs::create_dir(main.join("nested")).unwrap();
        std::os::unix::fs::symlink(&main, root.join("alias")).unwrap();
        let parent_alias = root.join("parent-alias");
        std::os::unix::fs::symlink(&root, &parent_alias).unwrap();
        assert!(binding_identity_for_path(&root.join("alias")).is_err());
        assert!(binding_identity_for_path(&parent_alias.join("main")).is_err());
        assert!(binding_identity_for_path(&main.join("nested")).is_err());

        std::fs::write(main.join("base"), "base").unwrap();
        git(&main, &["add", "base"]);
        git(
            &main,
            &[
                "-c",
                "user.name=Cassy",
                "-c",
                "user.email=cas@example.com",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        let linked = root.join("linked");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "factory/worker",
                linked.to_str().unwrap(),
            ],
        );
        assert!(binding_identity_for_path(&linked).is_err());
        assert!(binding_identity_for_path(&main).is_ok());
    }

    /// AC1: every URL shape a checkout's `origin` can take must match the same
    /// remote-form target, including from a linked worktree, and including the
    /// bare `host/owner/repo` form a persisted selector actually carries.
    #[test]
    fn remote_form_target_matches_every_origin_url_shape_and_linked_worktrees() {
        for origin in [
            "https://github.com/pippenz/cas.git",
            "https://github.com/pippenz/cas",
            "http://github.com/pippenz/cas.git",
            "git@github.com:pippenz/cas.git",
            "git@github.com:pippenz/cas",
            "ssh://git@github.com/pippenz/cas.git",
        ] {
            TestEnvGuard::run_with_temp_home(|home| {
                crate::store::known_repos::ensure_host_schema().unwrap();
                let repo = home.join("checkout");
                std::fs::create_dir_all(&repo).unwrap();
                git(&repo, &["init", "-q", "-b", "main"]);
                git(&repo, &["remote", "add", "origin", origin]);
                // `candidate_paths` drops non-existent hints, and this checkout
                // carries no pin — the origin is its only identity, which is
                // exactly the case under test.
                std::fs::create_dir(repo.join(".cas")).unwrap();
                std::fs::write(repo.join("a"), "a").unwrap();
                git(&repo, &["add", "a"]);
                git(
                    &repo,
                    &[
                        "-c",
                        "user.name=Cassy",
                        "-c",
                        "user.email=cas@example.com",
                        "commit",
                        "-q",
                        "-m",
                        "base",
                    ],
                );

                let target = WorkTarget {
                    repo_selector: "remote:github.com/pippenz/cas".to_string(),
                    target_branch: "main".to_string(),
                };
                resolve_repo_context(&repo.join(".cas"), &target)
                    .unwrap_or_else(|e| panic!("origin {origin} must match the target: {e}"));

                // Same repository, reached through a linked worktree: git_layout
                // resolves it to the primary checkout, so the identity holds.
                let linked = home.join("linked");
                git(
                    &repo,
                    &[
                        "worktree",
                        "add",
                        "-q",
                        "-b",
                        "factory/w",
                        linked.to_str().unwrap(),
                    ],
                );
                let from_linked = resolve_path_context(&linked, "main").unwrap();
                assert!(
                    repo_answers_to(&from_linked.repo_root, &target.repo_selector),
                    "linked worktree of origin {origin} must answer to the target"
                );
            });
        }
    }

    /// AC4: an absolute-path target still stamps exactly the selector it always
    /// did — `declare_work_target` is untouched by the matcher change.
    #[test]
    fn absolute_path_target_declaration_is_unchanged() {
        TestEnvGuard::run_with_temp_home(|home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let repo = home.join("abs-target");
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            git(
                &repo,
                &["remote", "add", "origin", "git@github.com:pippenz/cas.git"],
            );
            std::fs::create_dir(repo.join(".cas")).unwrap();
            std::fs::write(
                repo.join(".cas/config.toml"),
                "[project]\ncanonical_id = \"pinned-id\"\n",
            )
            .unwrap();

            let declared = declare_work_target(
                &repo.join(".cas"),
                Some(repo.to_str().unwrap()),
                Some("main"),
            )
            .unwrap()
            .expect("an explicit target must be declared");
            // The pin still wins when stamping: priority order is preserved.
            assert_eq!(declared.repo_selector, "project:pinned-id");
            assert_eq!(declared.target_branch, "main");
        });
    }

    #[test]
    fn default_branch_master_survives_detached_head() {
        let dir = tempfile::TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "master"]);
        std::fs::write(dir.path().join("a"), "a").unwrap();
        git(dir.path(), &["add", "a"]);
        git(
            dir.path(),
            &[
                "-c",
                "user.name=Cassy",
                "-c",
                "user.email=cas@example.com",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        git(dir.path(), &["checkout", "-q", "--detach"]);
        assert_eq!(resolve_default_branch(dir.path()).unwrap(), "master");
    }

    #[test]
    fn epic_branch_scan_uses_declared_repo_not_process_cwd() {
        let mut guard = TestEnvGuard::temp_home();
        let repo_a = guard.home().join("spawn-a");
        let repo_b = guard.home().join("work-b");
        for repo in [&repo_a, &repo_b] {
            std::fs::create_dir(repo).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("base"), "base").unwrap();
            git(repo, &["add", "base"]);
            git(
                repo,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "base",
                ],
            );
        }

        git(&repo_a, &["checkout", "-q", "-b", "cas-epic/noise"]);
        std::fs::write(repo_a.join("noise"), "repo a only").unwrap();
        git(&repo_a, &["add", "noise"]);
        git(
            &repo_a,
            &[
                "-c",
                "user.name=Cassy",
                "-c",
                "user.email=cas@example.com",
                "commit",
                "-q",
                "-m",
                "noise",
            ],
        );
        guard.set_current_dir(&repo_a);

        assert!(
            crate::tools::check_unmerged_epic_branches(&repo_b, "cas-epic", "main").is_empty(),
            "repo A epic branch noise must not contaminate repo B close"
        );

        git(&repo_b, &["checkout", "-q", "-b", "cas-epic/real"]);
        std::fs::write(repo_b.join("work"), "repo b").unwrap();
        git(&repo_b, &["add", "work"]);
        git(
            &repo_b,
            &[
                "-c",
                "user.name=Cassy",
                "-c",
                "user.email=cas@example.com",
                "commit",
                "-q",
                "-m",
                "work",
            ],
        );
        git(&repo_b, &["checkout", "-q", "main"]);
        assert_eq!(
            crate::tools::check_unmerged_epic_branches(&repo_b, "cas-epic", "main"),
            vec!["cas-epic/real"]
        );
    }

    #[test]
    fn wrong_spawn_repo_is_not_used_for_declared_repo_close_gate() {
        use crate::tools::TaskCloseRequest;
        use crate::tools::core::task::lifecycle::close_ops::{
            MergeStateGateOutcome, TaskCommitReceiptWindow, count_unmerged_factory_commits,
            run_factory_branch_merge_gate, validate_task_commit_receipt,
        };
        use crate::types::{Task, TaskStatus};

        TestEnvGuard::run_with_temp_home(|_home| {
            crate::store::known_repos::ensure_host_schema().unwrap();
            let fixtures =
                tempfile::tempdir_in(crate::test_paths::runtime_fixture_parent()).unwrap();
            let repo_a = fixtures.path().join("spawn-a");
            let repo_b = fixtures.path().join("work-b");
            for (repo, remote) in [
                (&repo_a, "git@github.com:org/spawn-a.git"),
                (&repo_b, "git@github.com:org/work-b.git"),
            ] {
                std::fs::create_dir(repo).unwrap();
                git(repo, &["init", "-q", "-b", "master"]);
                git(repo, &["remote", "add", "origin", remote]);
                std::fs::write(repo.join("base"), "base").unwrap();
                git(repo, &["add", "base"]);
                git(
                    repo,
                    &[
                        "-c",
                        "user.name=Cassy",
                        "-c",
                        "user.email=cas@example.com",
                        "commit",
                        "-q",
                        "-m",
                        "base",
                    ],
                );
                std::fs::create_dir(repo.join(".cas")).unwrap();
            }

            // Spawn repo A carries inherited epic history not on its trunk.
            git(&repo_a, &["checkout", "-q", "-b", "epic/x"]);
            std::fs::write(repo_a.join("epic"), "inherited").unwrap();
            git(&repo_a, &["add", "epic"]);
            git(
                &repo_a,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "epic",
                ],
            );
            git(&repo_a, &["checkout", "-q", "-b", "factory/worker"]);

            // Actual work is in B and has already landed on B/master.
            git(&repo_b, &["checkout", "-q", "-b", "factory/worker"]);
            std::fs::write(repo_b.join("feature"), "done").unwrap();
            git(&repo_b, &["add", "feature"]);
            git(
                &repo_b,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "commit",
                    "-q",
                    "-m",
                    "feature",
                ],
            );
            let receipt = git_output(&repo_b, &["rev-parse", "HEAD"]).unwrap();
            git(&repo_b, &["checkout", "-q", "master"]);
            git(
                &repo_b,
                &[
                    "-c",
                    "user.name=Cassy",
                    "-c",
                    "user.email=cas@example.com",
                    "merge",
                    "-q",
                    "--no-ff",
                    "factory/worker",
                ],
            );
            // The declared target repository has an origin remote, so its
            // already-landed target tip must be represented by origin/master
            // as well as the local master branch. Without this remote-tracking
            // ref, the close gate must (correctly) reject local-only evidence.
            git(
                &repo_b,
                &["update-ref", "refs/remotes/origin/master", "master"],
            );

            let target = declare_work_target(
                &repo_a.join(".cas"),
                Some(repo_b.to_str().unwrap()),
                Some("master"),
            )
            .unwrap()
            .unwrap();
            let context = resolve_repo_context(&repo_a.join(".cas"), &target).unwrap();
            let mut task = Task::new("cas-cross".to_string(), "cross repo".to_string());
            task.assignee = Some("worker".to_string());
            task.status = TaskStatus::InProgress;
            task.deliverables.work_target = Some(target);
            let request = TaskCloseRequest {
                no_delivery: None,
                stranded_branch_override: None,
                id: task.id.clone(),
                reason: None,
                supervisor_override: Some(true),
                search_manifest: None,
                commit_receipt: None,
            };

            assert_eq!(
                count_unmerged_factory_commits(&repo_a, "factory/worker", "master"),
                1,
                "precondition: spawn repo would falsely report inherited epic history"
            );
            assert!(matches!(
                run_factory_branch_merge_gate(
                    &task,
                    &request,
                    &context.target_branch,
                    &context.repo_root
                ),
                MergeStateGateOutcome::Proceed
            ));

            let window = TaskCommitReceiptWindow {
                supervisor_override_reason: None,
                not_before: chrono::DateTime::from_timestamp(0, 0).unwrap(),
                basis: "test task creation",
                task_floor: chrono::DateTime::from_timestamp(0, 0).unwrap(),
                identity: Default::default(),
            };
            assert!(
                validate_task_commit_receipt(&repo_a, &receipt, "master", &window).is_err(),
                "receipt absent from spawn repo must never validate"
            );
            assert!(
                validate_task_commit_receipt(
                    &context.repo_root,
                    &receipt,
                    &context.target_branch,
                    &window
                )
                .is_ok(),
                "receipt must validate in the declared work repository"
            );
        });
    }

    #[test]
    fn worktree_binding_rejects_repo_clone_or_branch_mismatch_before_merge() {
        let expected = RepoContext {
            repo_selector: "remote:github.com/org/work".to_string(),
            repo_root: PathBuf::from("/runtime/work"),
            git_common_dir: PathBuf::from("/runtime/work/.git"),
            target_branch: "master".to_string(),
        };
        let wrong_repo = RepoContext {
            repo_selector: "remote:github.com/org/spawn".to_string(),
            repo_root: PathBuf::from("/runtime/spawn"),
            git_common_dir: PathBuf::from("/runtime/spawn/.git"),
            target_branch: "master".to_string(),
        };
        let error = validate_worktree_binding(
            "cas-x",
            &expected,
            &wrong_repo,
            "master",
            Path::new("/runtime/spawn/wt"),
        )
        .unwrap_err();

        let wrong_clone = RepoContext {
            repo_selector: expected.repo_selector.clone(),
            repo_root: PathBuf::from("/runtime/work-clone"),
            git_common_dir: PathBuf::from("/runtime/work-clone/.git"),
            target_branch: expected.target_branch.clone(),
        };
        assert!(
            validate_worktree_binding(
                "cas-x",
                &expected,
                &wrong_clone,
                "master",
                Path::new("/runtime/work-clone/wt")
            )
            .is_err(),
            "a portable selector is not sufficient identity for one live clone"
        );

        let linked_worktree = RepoContext {
            repo_selector: expected.repo_selector.clone(),
            repo_root: expected.repo_root.clone(),
            git_common_dir: expected.git_common_dir.clone(),
            target_branch: expected.target_branch.clone(),
        };
        assert!(
            validate_worktree_binding(
                "cas-x",
                &expected,
                &linked_worktree,
                "master",
                Path::new("/runtime/linked-worktree")
            )
            .is_ok(),
            "git_layout canonicalizes linked worktrees to their main root/common-dir identity"
        );

        assert!(
            validate_worktree_binding(
                "cas-x",
                &expected,
                &expected,
                "main",
                Path::new("/runtime/work/wt")
            )
            .is_err()
        );
        assert!(
            validate_worktree_binding(
                "cas-x",
                &expected,
                &expected,
                "master",
                Path::new("/runtime/work/wt")
            )
            .is_ok()
        );
    }
}

/// cas-156b (GH #135): the nativity predicate guarding `task start`.
///
/// AC2 is proven by ABSENCE — the normal case must stay silent — so each
/// zero-friction shape gets its own no-warn test rather than one combined
/// case. A refactor that silently breaks a single veto then fails a named
/// test instead of quietly making every start noisy.
#[cfg(test)]
mod task_anchor_tests {
    use super::*;

    /// The shape observed in GH #135: a task replicated from another project.
    /// Cloud pull writes the task row but never dependency edges and never
    /// per-project agents, so the replica lands orphaned with an assignee that
    /// means nothing on this host.
    fn foreign_replica() -> TaskAnchorEvidence {
        TaskAnchorEvidence {
            has_work_target: false,
            dependency_edge_count: 0,
            assignee_is_local_agent: false,
            cloud_sync_configured: true,
        }
    }

    #[test]
    fn foreign_replica_start_is_reported_cas_156b() {
        assert!(
            task_has_no_local_anchor(&foreign_replica()),
            "the #135 incident shape must be reported"
        );
    }

    // ── AC2: each zero-friction shape stays silent, pinned individually ──

    #[test]
    fn epic_child_task_never_warns_cas_156b() {
        // The overwhelmingly common factory shape. `create_atomic` writes a
        // ParentChild edge for the epic, which cloud pull can never produce.
        assert!(!task_has_no_local_anchor(&TaskAnchorEvidence {
            dependency_edge_count: 1,
            ..foreign_replica()
        }));
    }

    #[test]
    fn director_assigned_task_never_warns_cas_156b() {
        // Assignee resolves to an agent registered on this host.
        assert!(!task_has_no_local_anchor(&TaskAnchorEvidence {
            assignee_is_local_agent: true,
            ..foreign_replica()
        }));
    }

    #[test]
    fn explicitly_targeted_task_never_warns_cas_156b() {
        // Work-target tasks are resolved (and failed closed) by
        // `resolve_repo_context`; this predicate must not double-report them.
        assert!(!task_has_no_local_anchor(&TaskAnchorEvidence {
            has_work_target: true,
            ..foreign_replica()
        }));
    }

    #[test]
    fn cloud_unconfigured_project_never_warns_cas_156b() {
        // A database that never syncs cannot have received a replica.
        assert!(!task_has_no_local_anchor(&TaskAnchorEvidence {
            cloud_sync_configured: false,
            ..foreign_replica()
        }));
    }

    /// ACCEPTED BY DESIGN — do not "fix" this into a fifth veto.
    ///
    /// A standalone task in a cloud-synced project with no epic, no
    /// dependency edge, no assignee and no work target is indistinguishable
    /// from a replica using local evidence alone, so it warns. This residual
    /// was raised and explicitly accepted when the heuristic was reviewed:
    /// the output is advisory, never blocks the lease, and names the one-line
    /// remedy that silences it (`task action=update ... target_repo=`).
    ///
    /// The quieter alternative — warn only when the database already shows a
    /// task anchored to a DIFFERENT repository — was DECLINED because it
    /// couples this guard to the foreign-row detector in cas-fc6fa (GH #133),
    /// which has not landed. If that detector ships and this residual annoys
    /// a real user, tighten it there; do not add a veto here without
    /// revisiting that decision.
    #[test]
    fn unassigned_standalone_task_warns_and_that_is_accepted_cas_156b() {
        assert!(
            task_has_no_local_anchor(&TaskAnchorEvidence {
                assignee_is_local_agent: false,
                ..foreign_replica()
            }),
            "documented false positive: see this test's doc comment before changing"
        );
    }

    // ── The warning text itself ──

    #[test]
    fn warning_names_task_project_and_both_remedies_cas_156b() {
        let warning = unanchored_task_start_warning(
            "cas-9999",
            Path::new("/home/dev/gabber-studio"),
            Some("gabber-studio"),
        );
        assert!(
            warning.contains("cas-9999"),
            "must name the task: {warning}"
        );
        assert!(
            warning.contains("/home/dev/gabber-studio"),
            "must name the current project root: {warning}"
        );
        assert!(
            warning.contains("gabber-studio"),
            "must name the cloud project: {warning}"
        );
    }

    #[test]
    fn warning_without_canonical_id_still_names_the_root_cas_156b() {
        let warning = unanchored_task_start_warning("cas-9999", Path::new("/tmp/proj"), None);
        assert!(warning.contains("/tmp/proj"), "{warning}");
    }
}
