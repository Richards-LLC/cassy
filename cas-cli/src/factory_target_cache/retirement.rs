//! Retired workers keep their checkout, but not regenerable target output.
//! Evidence is copied durably before quarantine and deletion; any doubt retains
//! the complete target. Parking a task is not worker retirement.
use super::*;

pub(crate) fn retire_worker(cas_root: &Path, agent: &cas_types::Agent) -> io::Result<bool> {
    if !agent.metadata.contains_key("clone_path") { return Ok(false); }
    let tasks = snapshot_worker_tasks(cas_root, agent)?;
    retire_worker_with_snapshot(cas_root, agent, &tasks)
}

/// Capture ownership before shutdown releases task bindings. No Git or target I/O.
pub(crate) fn snapshot_worker_tasks(cas_root: &Path, agent: &cas_types::Agent) -> io::Result<Vec<cas_types::Task>> {
    snapshot_workers_tasks(cas_root, std::slice::from_ref(agent))
}

/// All registrations share the name's retirement safety, even when tasks use IDs.
pub(crate) fn snapshot_workers_tasks(cas_root: &Path, agents: &[cas_types::Agent]) -> io::Result<Vec<cas_types::Task>> {
    let tasks = crate::store::open_task_store(cas_root).map_err(io::Error::other)?
        .list(None).map_err(io::Error::other)?;
    Ok(tasks.into_iter().filter(|task| task_owned_by(task, agents)).collect())
}

/// The frozen task facts retain safety and evidence ownership even after release.
/// The existing live registry/task recheck still fences changes during cleanup.
pub(crate) fn retire_worker_with_snapshot(
    cas_root: &Path,
    agent: &cas_types::Agent,
    tasks: &[cas_types::Task],
) -> io::Result<bool> {
    retire_workers_with_snapshot(cas_root, std::slice::from_ref(agent), tasks)
}

pub(crate) fn retire_workers_with_snapshot(
    cas_root: &Path,
    agents: &[cas_types::Agent],
    tasks: &[cas_types::Task],
) -> io::Result<bool> {
    let Some(agent) = agents.first() else { return Ok(false); };
    let Some(worktree) = agent.metadata.get("clone_path") else {
        return Ok(false);
    };
    // A worker's latest task is the receipt owner. Unassociated retired workers
    // have a separate inventory-only namespace, never closed-task artifact GC.
    if !delivery_safe(agents, tasks) {
        tracing::warn!(worker = %agent.name, "retired target deferred: nonterminal or unpushed work");
        return Ok(false);
    }
    let label = tasks
        .iter()
        .filter(|task| task_owned_by(task, agents))
        .max_by_key(|task| task.updated_at)
        .map(|task| task.id.as_str())
        .unwrap_or("_retired-workers");
    if Path::new(label).components().count() != 1 || label == "." || label == ".." {
        return Err(io::Error::other("invalid retirement artifact owner"));
    }
    retire(
        cas_root,
        Path::new(worktree),
        &retirement_artifacts(cas_root)?.join(label),
        None,
        (label != "_retired-workers").then_some(label),
        retirement_process_uses,
        |root, worktree| {
            let tasks = crate::store::open_task_store(root)
                .map_err(io::Error::other)?
                .list(None)
                .map_err(io::Error::other)?;
            Ok(registered_live_owner(root, worktree)? || !delivery_safe(agents, &tasks))
        },
    )
}

#[cfg(unix)]
pub(crate) fn prepare_recycled_worker_slot(
    cas_root: &Path,
    worktree: &Path,
    session: &str,
    worker: &str,
) -> anyhow::Result<()> {
    let Some(owner_root) = cas_types::factory_scratch::managed_worktree_store(worktree) else {
        return Ok(());
    };
    if owner_root.canonicalize()? != cas_root.canonicalize()?
        || super::owner::slot_key(&crate::factory_scratch::worker_target_dir(worktree)).is_none()
    {
        return Ok(());
    }
    let tasks = crate::worker_sandbox_profile::worker_tasks(cas_root, Some(session), worker)?;
    if let [task_id] = tasks.as_slice()
        && super::owner::displaced_slot_artifact_owner(cas_root, worktree, task_id)?.is_some()
    {
        if let Err(error) = prepare_task_slot_for_launch(cas_root, worktree, task_id) {
            let Some(predecessor) = super::owner::assigned_predecessor(cas_root, worktree, task_id)
                .filter(|_| error.kind() == io::ErrorKind::WouldBlock)
            else {
                return Err(error.into());
            };
            super::owner::keep_own_slot_after_failed_handoff(cas_root, worktree, task_id)?;
            let target = crate::factory_scratch::worker_target_dir(&predecessor);
            let body = crate::prompt_revalidation::attach_worker_action_envelope(&format!(
                "Cargo target handoff blocked for {worker} on {task_id}: {error}. \
                 Retained predecessor slot {}. The worker continues on its own slot; \
                 task start will not retry this handoff.",
                target.display(),
            ), crate::prompt_revalidation::WorkerActionKind::Status, worker, Some(task_id));
            let key = format!("cargo-target-handoff:{session}:{worker}:{task_id}");
            crate::store::open_prompt_queue_store(cas_root)?.enqueue_idempotent(
                &format!("lifecycle-wake:{key}"), "supervisor", &body, Some(session),
                Some("Cargo target handoff blocked; worker continuing"),
                Some(cas_store::NotificationPriority::Normal),
                &key,
                Some(&cas_store::QueueOrigin::Daemon),
            )?;
            tracing::warn!(worker, task_id, target = %target.display(), %error,
                "Cargo target handoff blocked; successor keeps its own slot");
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn prepare_task_slot_for_launch(
    cas_root: &Path,
    worktree: &Path,
    task_id: &str,
) -> io::Result<()> {
    use super::owner;
    let cas_root = cas_root.canonicalize()?;
    let worktree = worktree.canonicalize()?;
    let valid_owner = |label: &str| {
        let mut components = Path::new(label).components();
        matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none()
    };
    if !valid_owner(task_id) {
        return Err(io::Error::other("invalid retirement artifact owner"));
    }
    let displaced_owner = owner::displaced_slot_artifact_owner(&cas_root, &worktree, task_id)?;
    if displaced_owner.is_none() && owner::slot_key(&crate::factory_scratch::worker_target_dir(&worktree)).is_some() {
        return owner::assign_slot(&cas_root, &worktree, Some(task_id));
    }
    let previous = owner::assigned_predecessor(&cas_root, &worktree, task_id);
    if displaced_owner.is_none() && previous.is_none() {
        return owner::assign_slot(&cas_root, &worktree, Some(task_id));
    }
    let artifacts = retirement_artifacts(&cas_root)?;
    if let Some(previous) = previous
        && let Err(kept) = retire_with_reason(&cas_root, &previous, &artifacts.join(task_id), None, Some(task_id), retirement_process_uses, registered_live_owner)?
        && owner::assigned_predecessor(&cas_root, &worktree, task_id).is_some()
    {
        // The successor continues the same task, so it can take the slot as-is
        // when nothing holds the target itself.
        let refused = match displaced_owner {
            Some(_) => "successor already has a build slot".to_owned(),
            None => match owner::adopt_predecessor_slot(&cas_root, &previous, &worktree, task_id, |target, fds| {
                retirement_process_uses(target, target, fds)
            })? {
                Ok(()) => return Ok(()),
                Err(refused) => refused,
            },
        };
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("predecessor build slot is still in use: retirement kept it ({kept}); adoption refused ({refused})"),
        ));
    }
    if let Some(displaced_owner) = displaced_owner {
        if !valid_owner(&displaced_owner) {
            return Err(io::Error::other("invalid retirement artifact owner"));
        }
        if !retire(&cas_root, &worktree, &artifacts.join(displaced_owner), None, None, retirement_process_uses, registered_live_owner)? {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "adopter build slot is still in use"));
        }
    }
    owner::assign_slot(&cas_root, &worktree, Some(task_id))
}

fn retirement_artifacts(cas_root: &Path) -> io::Result<PathBuf> {
    let config = crate::config::Config::load(cas_root).map_err(io::Error::other)?;
    Ok(crate::config::project_factory_artifacts_root(
        cas_root,
        &crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref()),
    ))
}

#[cfg(target_os = "macos")]
pub(crate) fn deep_reclaim(cas_root: &Path, worker: &str) -> io::Result<bool> {
    if !matches!((Path::new(worker).components().next(), Path::new(worker).file_name()),
        (Some(std::path::Component::Normal(_)), Some(name)) if name == std::ffi::OsStr::new(worker))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected one exact worker name"));
    }
    let worktree = cas_root.join("worktrees").join(worker);
    if !fs::symlink_metadata(&worktree)?.is_dir() {
        return Ok(false);
    }
    let mut agent = cas_types::Agent::new(worker.into(), worker.into());
    agent.metadata.insert("clone_path".into(), worktree.to_string_lossy().into_owned());
    retire(
        cas_root,
        &worktree,
        &retirement_artifacts(cas_root)?.join("_retired-workers"),
        None,
        None,
        macos_deep_process_uses,
        |root, worktree| {
            let tasks = snapshot_worker_tasks(root, &agent)?;
            Ok(registered_live_owner(root, worktree)? || !delivery_safe(std::slice::from_ref(&agent), &tasks))
        },
    )
}

fn task_owned_by(task: &cas_types::Task, agents: &[cas_types::Agent]) -> bool {
    task.assignee.as_deref().is_some_and(|owner| agents.iter().any(|agent| owner == agent.id || owner == agent.name))
}

fn delivery_safe(agents: &[cas_types::Agent], tasks: &[cas_types::Task]) -> bool {
    let Some(agent) = agents.first() else { return false; };
    let owned: Vec<_> = tasks
        .iter()
        .filter(|task| task_owned_by(task, agents))
        .collect();
    if owned
        .iter()
        .any(|task| !task.is_terminal() && task.status != cas_types::TaskStatus::AwaitingMerge)
    {
        return false;
    }
    let Some(worktree) = agent.metadata.get("clone_path") else {
        return false;
    };
    let targets = owned
        .iter()
        .filter_map(|task| task.deliverables.work_target.as_ref())
        .map(|target| target.target_branch.clone())
        .collect::<Vec<_>>();
    let local = owned
        .iter()
        .any(|task| task.delivery_mode == cas_types::DeliveryMode::LocalMerge);
    !crate::mcp::tools::service::factory_ops::shutdown_worktree_safety(
        Path::new(worktree),
        local,
        &targets,
    )
    .1
}

fn retirement_process_uses(worktree: &Path, cache: &Path, descriptors: &[i32]) -> bool {
    #[cfg(target_os = "linux")]
    {
        super::process_probe::linux_uses_many_owned(
            Path::new("/proc"),
            worktree,
            cache,
            descriptors,
            true,
        )
    }
    #[cfg(target_os = "macos")]
    {
        let _ = descriptors;
        macos_process_arguments_use(worktree, cache)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        process_uses_many(worktree, cache, descriptors)
    }
}

fn retained(target: &Path, reason: &str) -> io::Result<Result<(), String>> {
    tracing::warn!(target = %target.display(), reason, "retired output retained");
    Ok(Err(reason.to_owned()))
}

pub(super) fn registered_live_owner(cas_root: &Path, worktree: &Path) -> io::Result<bool> {
    let store = crate::store::open_agent_store(cas_root).map_err(io::Error::other)?;
    let agents = store.list(None).map_err(io::Error::other)?;
    if agents.iter().any(|agent| {
        agent
            .metadata
            .get("clone_path")
            .and_then(|path| Path::new(path).canonicalize().ok())
            .is_some_and(|path| path == worktree)
            && crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(agent)
                .is_live()
    }) {
        return Ok(true);
    }
    use crate::ui::factory::process_groups;
    Ok(process_groups::list(cas_root)?.iter().any(|record| {
        worktree.file_name().is_some_and(|name| name == record.worker_name.as_str())
            && process_groups::may_be_live(record)
    }))
}

fn retire(
    cas_root: &Path,
    worktree: &Path,
    artifacts: &Path,
    expected_head: Option<&str>,
    task_id: Option<&str>,
    probe: impl Fn(&Path, &Path, &[i32]) -> bool,
    registry: impl Fn(&Path, &Path) -> io::Result<bool>,
) -> io::Result<bool> {
    retire_with_reason(cas_root, worktree, artifacts, expected_head, task_id, probe, registry).map(|kept| kept.is_ok())
}

/// `Err` names the condition that kept the target.
fn retire_with_reason(
    cas_root: &Path,
    worktree: &Path,
    artifacts: &Path,
    expected_head: Option<&str>,
    task_id: Option<&str>,
    probe: impl Fn(&Path, &Path, &[i32]) -> bool,
    registry: impl Fn(&Path, &Path) -> io::Result<bool>,
) -> io::Result<Result<(), String>> {
    let removed = crate::factory_scratch::removed_worker(cas_root, worktree);
    let worktree = if removed {
        worktree.to_path_buf()
    } else {
        worktree.canonicalize()?
    };
    let workers = cas_root.join("worktrees").canonicalize()?;
    if worktree.parent() != Some(workers.as_path()) {
        return Ok(Err("checkout is outside the worker directory".into()));
    }
    let target = crate::factory_scratch::worker_target_dir(&worktree);
    if registry(cas_root, &worktree)? {
        return retained(&target, "registered owner or nonterminal delivery");
    }
    let Some(repo) = cas_root.parent() else {
        return retained(&target, "worktree Git identity is unavailable");
    };
    let identity = if removed {
        None
    } else {
        list_validated_git_worktrees(repo)
            .into_iter()
            .find(|tree| tree.path.canonicalize().ok().as_ref() == Some(&worktree))
    };
    if !removed && identity.is_none() {
        return retained(&target, "worktree Git identity is unavailable");
    }
    let head = identity.as_ref().and_then(|tree| tree.commit.as_deref());
    if !removed && head.is_none() {
        return Ok(Err("worktree head is unavailable".into()));
    }
    if expected_head.is_some_and(|expected| Some(expected) != head) {
        return retained(&target, "worktree head changed");
    }
    let Some(_lane) = crate::factory_worker_check::try_lock_lane(cas_root, &worktree)? else {
        return retained(&target, "worker lane lock is held");
    };
    #[cfg(unix)]
    if removed && super::owner::slot_key(&target).is_none() {
        return Ok(Err("removed worktree has no build slot".into()));
    }
    let temporary = crate::factory_scratch::test_tmp_dir(cas_root, &worktree);
    let in_use = |old: &Path, new: &Path, descriptors: &[i32]| {
        probe(old, new, descriptors)
            || (temporary.exists() && probe(&temporary, &temporary, descriptors))
    };
    match fs::symlink_metadata(&target) {
        Err(error) if !removed && error.kind() == io::ErrorKind::NotFound => {
            if temporary.exists() && probe(&temporary, &temporary, &[]) {
                return retained(&temporary, "live temporary output or unavailable process evidence");
            }
            crate::factory_scratch::reclaim_test_tmp(cas_root, &worktree)?;
            return Ok(Ok(()));
        },
        Err(error) => return Err(error),
        Ok(metadata) if metadata.file_type().is_symlink() => return retained(&target, "target is a symlink"),
        Ok(_) => {}
    }
    #[cfg(unix)]
    let mut target_lease = match super::owner::open_target(cas_root, &worktree, &target, false) {
        Ok(Some(lease)) => lease,
        Ok(None) => return retained(&target, "unverified ownership"),
        Err(error) => return retained(&target, &format!("unavailable lifetime lock: {error}")),
    };
    #[cfg(not(unix))]
    return Ok(Err("no verified lifetime lease on this platform".into()));
    if list_validated_git_worktrees(repo)
        .iter()
        .any(|tree| tree.path.starts_with(&target))
    {
        return retained(&target, "target contains a registered Git worktree");
    }
    // Refused process evidence must not enumerate Cargo output on each retry.
    // Only the lifetime lease is open here; profile locks are acquired below.
    #[cfg(unix)]
    if in_use(&target, &target, &[target_lease.fd()]) {
        return retained(&target, "live output or unavailable process evidence");
    }
    // Acquire every Cargo profile/triple lock before moving any output. The
    // process probe excludes only these descriptors, never our entire PID.
    let mut locks = Vec::new();
    // Cargo locks are at the root, profile or triple/profile directory. Look
    // up their exact names without enumerating deps/build output at depth 3.
    for entry in WalkDir::new(&target).max_depth(2).follow_links(false)
        .into_iter().filter_entry(|entry| entry.file_type().is_dir())
    {
        let entry = entry.map_err(io::Error::other)?;
        let path = entry.path().join(".cargo-lock");
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !metadata.is_file() {
            return retained(&target, "Cargo lock is not a regular file");
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)?;
        if file.try_lock_exclusive().is_err() {
            return retained(&target, "Cargo lock is unavailable");
        }
        locks.push(file);
    }
    #[cfg(unix)]
    let descriptors: Vec<_> = {
        use std::os::fd::AsRawFd;
        locks
            .iter()
            .map(|file| file.as_raw_fd())
            .chain(std::iter::once(target_lease.fd()))
            .collect()
    };
    #[cfg(not(unix))]
    let descriptors: Vec<i32> = Vec::new();
    if in_use(&target, &target, &descriptors) {
        return retained(&target, "live output or unavailable process evidence");
    }
    let stamp = uuid::Uuid::new_v4().to_string();
    let worker = worktree
        .file_name()
        .ok_or_else(|| io::Error::other("missing worker name"))?;
    let destination = artifacts
        .join("retired-target")
        .join(worker)
        .join(format!("{}-{stamp}", head.unwrap_or("removed")));
    if destination.starts_with(&target) {
        return Err(io::Error::other("durable artifact root is inside target"));
    }
    fs::create_dir_all(&destination)?;
    if !destination
        .canonicalize()?
        .starts_with(artifacts.canonicalize()?)
    {
        return Err(io::Error::other(
            "retirement artifact path escapes durable root",
        ));
    }
    copy_evidence(&target, &destination)?;
    #[cfg(unix)]
    if !removed && super::owner::slot_key(&target).is_some()
        && let Ok(metadata) = fs::symlink_metadata(worktree.join("target"))
        && metadata.is_dir()
    {
        let local_evidence = destination.join("worktree-target");
        fs::create_dir(&local_evidence)?;
        copy_evidence(&worktree.join("target"), &local_evidence)?;
    }
    // Recheck identity/liveness after potentially large evidence copies.
    #[cfg(unix)]
    if !target_lease.revalidate(&target)? {
        return retained(&target, "target ownership changed before quarantine");
    }
    if registry(cas_root, &worktree)?
        || in_use(&target, &target, &descriptors)
        || match identity {
            Some(ref identity) => !list_validated_git_worktrees(repo).iter().any(|tree| {
                tree.path.canonicalize().ok().as_ref() == Some(&worktree)
                    && tree.commit.as_deref() == head
                    && tree.git_admin_dir == identity.git_admin_dir
            }),
            None => !crate::factory_scratch::removed_worker(cas_root, &worktree),
        }
    {
        return retained(&target, "delivery, process evidence or worktree identity changed");
    }
    crate::factory_scratch::reclaim_test_tmp(cas_root, &worktree)?;
    #[cfg(unix)]
    if super::owner::slot_key(&target).is_some() {
        let receipt = serde_json::json!({
            "worktree": worktree, "head": head, "target": target,
            "evidence": destination, "status": "evidence-durable-before-slot-release",
        });
        durable_write(&destination.join("RETIREMENT.json"), &serde_json::to_vec_pretty(&receipt).map_err(io::Error::other)?)?;
        for entry in fs::read_dir(&target)? {
            let entry = entry?;
            if entry.file_name() == super::owner::MARKER || is_build_output(&entry.path()) {
                continue;
            }
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        return target_lease.release_slot(task_id).map(Ok);
    }
    // A sibling keeps the rename on the target's filesystem; in-tree that
    // sibling is the checkout itself.
    let quarantine = target
        .parent()
        .unwrap_or(&worktree)
        .join(format!("{QUARANTINE_PREFIX}retired-{stamp}"));
    fs::rename(&target, &quarantine)?;
    #[cfg(unix)]
    if !target_lease.revalidate(&quarantine)? {
        fs::rename(&quarantine, &target)?;
        return retained(&target, "target ownership changed during quarantine");
    }
    if in_use(&target, &quarantine, &descriptors) {
        if !target.exists() {
            fs::rename(&quarantine, &target)?;
        }
        return retained(&target, "live output or unavailable process evidence after quarantine");
    }
    let receipt = serde_json::json!({
        "worktree": worktree, "head": head, "target": target,
        "evidence": destination, "status": "evidence-durable-before-reclamation",
    });
    let receipt_path = destination.join("RETIREMENT.json");
    if let Err(error) = durable_write(
        &receipt_path,
        &serde_json::to_vec_pretty(&receipt).map_err(io::Error::other)?,
    ) {
        if !target.exists() {
            fs::rename(&quarantine, &target)?;
        }
        return Err(error);
    }
    fs::remove_dir_all(&quarantine)?;
    tracing::info!(worktree = %worktree.display(), evidence = %destination.display(), "retired worker target reclaimed; checkout retained");
    Ok(Ok(()))
}

fn durable_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::File::open(
        path.parent()
            .ok_or_else(|| io::Error::other("missing artifact parent"))?,
    )?
    .sync_all()
}

fn is_build_output(path: &Path) -> bool {
    matches!(path.file_name().and_then(|name| name.to_str()),
        Some("debug" | "release" | "doc" | "package" | "tmp" | ".rustc_info.json" | "CACHEDIR.TAG"))
        || (fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
            && ["debug", "release"].iter().any(|name| {
                let profile = path.join(name);
                fs::symlink_metadata(&profile).is_ok_and(|metadata| metadata.is_dir())
                    && fs::symlink_metadata(profile.join(".cargo-lock")).is_ok_and(|metadata| metadata.is_file())
            }))
}

fn copy_evidence(target: &Path, destination: &Path) -> io::Result<()> {
    for entry in WalkDir::new(target)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            !(entry.depth() == 1 && is_build_output(entry.path()))
                && !matches!(entry.file_name().to_str(), Some("node_modules" | ".cache"))
        })
    {
        let entry = entry.map_err(io::Error::other)?;
        let relative = entry
            .path()
            .strip_prefix(target)
            .map_err(io::Error::other)?;
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_symlink() {
            return Err(io::Error::other(format!(
                "evidence symlink retained in target: {}",
                entry.path().display()
            )));
        }
        let output = destination.join(relative);
        if entry.file_type().is_dir() {
            fs::create_dir_all(output)?;
        } else if entry.file_type().is_file() {
            use std::io::Read;
            let mut source = fs::File::open(entry.path())?;
            let mut copied = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&output)?;
            std::io::copy(&mut source, &mut copied)?;
            copied.sync_all()?;
            fs::File::open(
                output
                    .parent()
                    .ok_or_else(|| io::Error::other("missing artifact parent"))?,
            )?
            .sync_all()?;
            let mut source = fs::File::open(entry.path())?;
            let mut copied = fs::File::open(&output)?;
            let (mut original, mut duplicate) = ([0u8; 65536], [0u8; 65536]);
            loop {
                let count = source.read(&mut original)?;
                if count == 0 {
                    if copied.read(&mut duplicate[..1])? != 0 {
                        return Err(io::Error::other("evidence length verification failed"));
                    }
                    break;
                }
                copied.read_exact(&mut duplicate[..count])?;
                if original[..count] != duplicate[..count] {
                    return Err(io::Error::other("evidence verification failed"));
                }
            }
        } else {
            return Err(io::Error::other("non-regular target evidence retained"));
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        super::super::tests::git(&repo, &["init", "-q"]);
        super::super::tests::git(&repo, &["config", "user.email", "fixture@example.invalid"]);
        super::super::tests::git(&repo, &["config", "user.name", "Fixture"]);
        fs::write(repo.join("source"), "keep").unwrap();
        fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
        super::super::tests::git(&repo, &["add", "."]);
        super::super::tests::git(&repo, &["commit", "-qm", "fixture"]);
        let root = repo.join(".cas");
        let worker = root.join("worktrees/retired");
        fs::create_dir_all(worker.parent().unwrap()).unwrap();
        super::super::tests::git(
            &repo,
            &[
                "worktree",
                "add",
                "-qb",
                "factory/retired",
                worker.to_str().unwrap(),
            ],
        );
        drop(
            super::super::owner::acquire(&root, &worker)
                .unwrap()
                .unwrap(),
        );
        fs::create_dir_all(worker.join("target/debug/deps")).unwrap();
        fs::write(worker.join("target/debug/.cargo-lock"), "").unwrap();
        fs::write(worker.join("target/debug/deps/output"), "regenerable").unwrap();
        fs::write(worker.join("target/worker-check.log"), "proof log").unwrap();
        fs::create_dir_all(worker.join("target/nextest")).unwrap();
        fs::write(worker.join("target/nextest/junit.xml"), "proof receipt").unwrap();
        let artifacts = temp.path().join("artifacts/cas-fixture");
        (temp, root, worker, artifacts)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn fresh_worker_reclaims_kept_predecessor_slot_cas_10cd() {
        use super::super::{owner, tests::git};
        use crate::ui::factory::process_groups;
        use cas_types::{Agent, AgentRole, AgentStatus, Task};
        use std::io::Read;
        use crate::bounded_process::Command;
        use std::process::Stdio;

        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, root, predecessor, _) = fixture();
        let root = root.canonicalize().unwrap();
        let predecessor = predecessor.canonicalize().unwrap();
        let successor = root.join("worktrees/successor");
        let origin = temp.path().join("origin.git");
        fs::create_dir(&origin).unwrap();
        git(&origin, &["init", "--bare", "-q"]);
        git(
            &predecessor,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&predecessor, &["push", "-qu", "origin", "HEAD"]);
        git(
            root.parent().unwrap(),
            &["worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap()],
        );
        let artifacts_base = temp.path().join("artifacts");
        fs::write(
            root.join("config.toml"),
            format!("[factory]\nartifacts_root = {artifacts_base:?}\n"),
        ).unwrap();
        let (_, unsafe_worktree) = crate::mcp::tools::service::factory_ops::shutdown_worktree_safety(
            &predecessor, false, &[],
        );
        assert!(!unsafe_worktree);

        let task_id = "cas-fixture";
        crate::store::open_task_store_local(&root).unwrap()
            .add(&Task::new(task_id.into(), "Repair task".into())).unwrap();
        let mut agent = Agent::new_with_role("retired-id".into(), "retired".into(), AgentRole::Worker);
        agent.status = AgentStatus::Shutdown;
        agent.metadata.insert("clone_path".into(), predecessor.to_str().unwrap().into());
        crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
        owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
        let target = crate::factory_scratch::worker_target_dir(&predecessor);
        let evidence = target.join("selected.log");
        fs::write(&evidence, b"worker evidence").unwrap();
        let prepare = || prepare_task_slot_for_launch(&root, &successor, task_id);

        let mut child = Command::new("sh")
            .args(["-c", "exec 3<\"$1\" || exit; printf ready; read -r ignored", "sh"])
            .arg(&evidence)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn().unwrap();
        let pgid = child.id();
        let mut ready = [0; 5];
        child.stdout.as_mut().unwrap().read_exact(&mut ready).unwrap();
        let while_live = prepare();
        let _ = child.wait().unwrap();
        assert_eq!(while_live.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(crate::factory_scratch::worker_target_dir(&predecessor), target);
        assert!(evidence.is_file());

        let record = process_groups::track(&root, &agent.name, "retired-session", pgid).unwrap();
        assert!(record.pid_starttime.is_none());
        prepare().unwrap();
        assert_eq!(crate::factory_scratch::worker_target_dir(&successor), target);
        assert_ne!(crate::factory_scratch::worker_target_dir(&predecessor), target);
        assert!(!evidence.exists());
        assert!(predecessor.join("source").is_file());
        let artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts_base).join(task_id);
        assert!(WalkDir::new(artifacts).into_iter().flatten().any(|entry|
            entry.file_name() == "selected.log" && fs::read(entry.path()).unwrap() == b"worker evidence"));
    }

    /// Park, shut the worker down, request changes, respawn: a leftover process
    /// naming the old checkout must not strand the task's slot.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn respawn_adopts_shut_down_predecessor_slot() {
        use super::super::owner;
        use cas_types::{Agent, AgentRole, AgentStatus};
        use std::io::Read;
        use crate::bounded_process::Command;
        use std::process::Stdio;

        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (_temp, root, predecessor, _) = fixture();
        let root = root.canonicalize().unwrap();
        let predecessor = predecessor.canonicalize().unwrap();
        let successor = root.join("worktrees/successor");
        super::super::tests::git(
            root.parent().unwrap(),
            &["worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap()],
        );
        let task_id = "cas-fixture";
        let mut agent = Agent::new_with_role("retired-id".into(), "retired".into(), AgentRole::Worker);
        agent.status = AgentStatus::Shutdown;
        agent.metadata.insert("clone_path".into(), predecessor.to_str().unwrap().into());
        crate::store::open_agent_store(&root).unwrap().register(&agent).unwrap();
        owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
        let target = crate::factory_scratch::worker_target_dir(&predecessor);
        let product = target.join("debug/warm");
        fs::create_dir_all(product.parent().unwrap()).unwrap();
        fs::write(&product, b"warm").unwrap();

        let mut leftover = Command::new("sh")
            .args(["-c", "printf ready; read -r ignored", "sh"])
            .arg(&predecessor)
            .current_dir(&predecessor)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn().unwrap();
        let mut ready = [0; 5];
        leftover.stdout.as_mut().unwrap().read_exact(&mut ready).unwrap();
        let respawn = prepare_task_slot_for_launch(&root, &successor, task_id);
        drop(leftover.stdin.take());
        leftover.wait().unwrap();

        respawn.unwrap();
        assert_eq!(crate::factory_scratch::worker_target_dir(&successor), target);
        assert_eq!(fs::read(product).unwrap(), b"warm");
    }

    #[test]
    fn repair_worker_inherits_released_build_slot_cas_7962() {
        use super::super::owner;
        use cas_types::{Agent, AgentRole, Task, TaskStatus};

        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, root, worker, _) = fixture();
        let root = root.canonicalize().unwrap();
        let worker = worker.canonicalize().unwrap();
        let repair = root.join("worktrees/repair");
        let unrelated = root.join("worktrees/unrelated");
        let artifacts_base = temp.path().join("artifacts");
        fs::write(root.join("config.toml"), format!("[factory]\nartifacts_root = {:?}\n", artifacts_base)).unwrap();
        let task_id = "cas-fixture";
        let artifacts = crate::config::project_factory_artifacts_root(&root, &artifacts_base).join(task_id);
        for (path, branch) in [(&repair, "factory/repair"), (&unrelated, "factory/unrelated")] {
            super::super::tests::git(root.parent().unwrap(), &[
                "worktree", "add", "-qb", branch, path.to_str().unwrap(),
            ]);
        }
        let task = Some(task_id);
        owner::assign_slot(&root, &worker, task).unwrap();
        let target = crate::factory_scratch::worker_target_dir(&worker);
        let product = target.join("debug/deps/libwarm.rmeta");
        fs::create_dir_all(product.parent().unwrap()).unwrap();
        fs::write(&product, b"warm").unwrap();
        fs::write(target.join("selected.log"), b"worker evidence").unwrap();
        let release = |worker: &Path| retire(&root, worker, &artifacts, None, task, |_, _, _| false, |_, _| Ok(false)).unwrap();

        let builder = owner::acquire(&root, &worker).unwrap().unwrap();
        assert!(!release(&worker));
        owner::assign_slot(&root, &unrelated, None).unwrap();
        assert_ne!(crate::factory_scratch::worker_target_dir(&unrelated), target);
        owner::assign_slot(&root, &repair, None).unwrap();
        let repair_target = crate::factory_scratch::worker_target_dir(&repair);
        assert_ne!(repair_target, target);
        drop(builder);
        assert!(release(&worker));

        let session = "repair-session";
        let mut repair_worker = Agent::new_with_role("repair-id".into(), "repair".into(), AgentRole::Worker);
        repair_worker.factory_session = Some(session.into());
        repair_worker.metadata.insert("clone_path".into(), repair.to_str().unwrap().into());
        let mut adopted = Task::new(task_id.into(), "Repair task".into());
        adopted.assignee = Some(repair_worker.name.clone());
        adopted.status = TaskStatus::InProgress;
        crate::store::open_task_store(&root).unwrap().add(&adopted).unwrap();

        let old_builder = owner::acquire(&root, &repair).unwrap().unwrap();
        assert!(crate::worker_sandbox_profile::relaunch_for_started_task(&root, &repair_worker, task_id).unwrap());
        let requests = crate::store::open_spawn_queue_store(&root).unwrap().peek(10).unwrap();
        assert!(requests.iter().any(|request| request.action == cas_store::SpawnAction::Recycle));
        let prepare = || prepare_recycled_worker_slot(&root, &repair, session, &repair_worker.name);
        assert_eq!(prepare().unwrap_err().downcast::<io::Error>().unwrap().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(crate::factory_scratch::worker_target_dir(&repair), repair_target);
        drop(old_builder);
        prepare().unwrap();
        assert_eq!(crate::factory_scratch::worker_target_dir(&repair), target);
        let launch = cas_mux::worker_sandbox::LaunchInputs::default();
        assert_eq!(launch.checkout_scratch(&repair), vec![target.clone()]);
        assert_eq!(fs::read(product).unwrap(), b"warm");
        assert_ne!(crate::factory_scratch::worker_target_dir(&worker), target);
        assert!(!target.join("selected.log").exists());
        assert!(WalkDir::new(&artifacts).into_iter().flatten().any(|entry|
            entry.file_name() == "selected.log" && fs::read(entry.path()).unwrap() == b"worker evidence"));
    }
    #[test]
    fn failed_predecessor_handoff_relaunches_once_then_keeps_successor_slot_cas_da95() {
        use super::super::owner;
        use cas_types::{Agent, AgentRole, AgentStatus, Task, TaskStatus};

        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let (temp, root, predecessor, _) = fixture();
        let root = root.canonicalize().unwrap();
        let predecessor = predecessor.canonicalize().unwrap();
        let successor = root.join("worktrees/successor");
        super::super::tests::git(root.parent().unwrap(), &[
            "worktree", "add", "-qb", "factory/successor", successor.to_str().unwrap(),
        ]);
        fs::write(root.join("config.toml"), format!(
            "[factory]\nartifacts_root = {:?}\n", temp.path().join("artifacts"),
        )).unwrap();
        let task_id = "cas-fixture";
        let agents = crate::store::open_agent_store(&root).unwrap();
        let mut old = Agent::new_with_role("old-id".into(), "retired".into(), AgentRole::Worker);
        old.status = AgentStatus::Shutdown;
        old.factory_session = Some("old-session".into());
        old.metadata.insert("clone_path".into(), predecessor.to_str().unwrap().into());
        agents.register(&old).unwrap();
        owner::assign_slot(&root, &predecessor, Some(task_id)).unwrap();
        let target = crate::factory_scratch::worker_target_dir(&predecessor);
        let record_path = root.join("worker-target-owners")
            .join(format!("{}.json", owner::slot_key(&target).unwrap()));
        let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        record["pid"] = u32::MAX.into();
        record["active"] = false.into();
        fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        let dead_record = fs::read(&record_path).unwrap();
        fs::create_dir_all(target.join("debug")).unwrap();
        let cargo_lock = fs::File::create(target.join("debug/.cargo-lock")).unwrap();
        cargo_lock.lock_exclusive().unwrap();

        let mut worker = Agent::new_with_role("new-id".into(), "successor".into(), AgentRole::Worker);
        worker.factory_session = Some("new-session".into());
        worker.metadata.insert("clone_path".into(), successor.to_str().unwrap().into());
        agents.register(&worker).unwrap();
        owner::assign_slot(&root, &successor, None).unwrap();
        let own_target = crate::factory_scratch::worker_target_dir(&successor);
        let tasks = crate::store::open_task_store(&root).unwrap();
        let mut task = Task::new(task_id.into(), "Transferred task".into());
        task.assignee = Some(old.name.clone());
        tasks.add(&task).unwrap();
        task.assignee = Some(worker.name.clone());
        task.status = TaskStatus::InProgress;
        tasks.update(&task).unwrap();

        assert!(crate::worker_sandbox_profile::refresh_worker_launch(&root, &worker, task_id).is_some());
        let queue = crate::store::open_spawn_queue_store(&root).unwrap();
        let requests = queue.poll("new-session", 10).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].action, cas_store::SpawnAction::Recycle);
        prepare_recycled_worker_slot(&root, &successor, "new-session", &worker.name).unwrap();
        queue.mark_processed(requests[0].id).unwrap();
        // A fresh harness registration must not forget the failed handoff.
        for attempt in 0..3 {
            worker.id = format!("relaunched-{attempt}");
            agents.register(&worker).unwrap();
            owner::assign_slot(&root, &successor, None).unwrap();
            assert!(crate::worker_sandbox_profile::refresh_worker_launch(&root, &worker, task_id).is_none());
            prepare_recycled_worker_slot(&root, &successor, "new-session", &worker.name).unwrap();
        }
        assert!(queue.peek(10).unwrap().is_empty(), "at most one relaunch");
        assert_eq!(crate::factory_scratch::worker_target_dir(&successor), own_target);
        assert_eq!(crate::factory_scratch::worker_target_dir(&predecessor), target);
        assert!(target.is_dir(), "refused predecessor remains intact");
        assert_eq!(fs::read(&record_path).unwrap(), dead_record, "predecessor provenance is unchanged");
        let notices = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap();
        let notices: Vec<_> = notices.iter()
            .filter(|notice| notice.source.starts_with("lifecycle-wake:cargo-target-handoff:"))
            .collect();
        assert_eq!(notices.len(), 1, "one supervisor alert across repeated starts");
        assert_eq!(notices[0].target, "supervisor");
    }

    /// cas-3f93: retirement follows a target relocated under
    /// `[factory] scratch_root`, keeps its evidence, removes the whole target
    /// and quarantines beside it on the scratch filesystem.
    #[test]
    fn scratch_root_retirement_reclaims_relocated_target() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        super::super::tests::git(&repo, &["init", "-q"]);
        super::super::tests::git(&repo, &["config", "user.email", "fixture@example.invalid"]);
        super::super::tests::git(&repo, &["config", "user.name", "Fixture"]);
        fs::write(repo.join("source"), "keep").unwrap();
        super::super::tests::git(&repo, &["add", "."]);
        super::super::tests::git(&repo, &["commit", "-qm", "fixture"]);
        let root = repo.join(".cas");
        let scratch = temp.path().join("rewind");
        fs::create_dir_all(root.join("worktrees")).unwrap();
        fs::write(
            root.join("config.toml"),
            format!("[factory]\nscratch_root = {:?}\n", scratch.display().to_string()),
        )
        .unwrap();
        let worker = root.join("worktrees/retired");
        super::super::tests::git(
            &repo,
            &["worktree", "add", "-qb", "factory/retired", worker.to_str().unwrap()],
        );
        drop(super::super::owner::acquire(&root, &worker).unwrap().unwrap());
        let target = crate::factory_scratch::worker_target_dir(&worker);
        assert!(target.starts_with(&scratch), "{}", target.display());
        assert!(!worker.join("target").exists(), "ownership creates no in-tree target");
        fs::create_dir_all(target.join("debug/deps")).unwrap();
        fs::write(target.join("debug/.cargo-lock"), "").unwrap();
        fs::write(target.join("debug/deps/output"), "regenerable").unwrap();
        fs::write(target.join("worker-check.log"), "proof log").unwrap();
        let artifacts = temp.path().join("artifacts/cas-fixture");
        assert!(
            retire(&root, &worker, &artifacts, None, None, |_, _, _| false, |_, _| Ok(false)).unwrap()
        );
        assert!(!target.exists());
        assert_eq!(fs::read_to_string(worker.join("source")).unwrap(), "keep");
        assert!(WalkDir::new(&artifacts).into_iter().flatten().any(|entry| {
            entry.file_name() == "worker-check.log"
                && fs::read_to_string(entry.path()).unwrap() == "proof log"
        }));
        let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(leftovers.is_empty(), "quarantine removed: {leftovers:?}");
    }

    #[test]
    fn retirement_relocates_evidence_and_removes_whole_target_keeps_checkout_cas_72f4() {
        let (_temp, root, worker, artifacts) = fixture();
        assert!(
            retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| false,
                |_, _| Ok(false)
            )
            .unwrap()
        );
        assert!(!worker.join("target").exists());
        assert_eq!(fs::read_to_string(worker.join("source")).unwrap(), "keep");
        let paths: Vec<_> = WalkDir::new(&artifacts).into_iter().flatten().collect();
        assert!(
            paths
                .iter()
                .any(|entry| entry.file_name() == "worker-check.log"
                    && fs::read_to_string(entry.path()).unwrap() == "proof log")
        );
        assert!(paths.iter().any(|entry| entry.file_name() == "junit.xml"
            && fs::read_to_string(entry.path()).unwrap() == "proof receipt"));
        assert!(
            paths
                .iter()
                .any(|entry| entry.file_name() == "RETIREMENT.json")
        );
        assert!(!paths.iter().any(|entry| entry.file_name() == "output"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_automatic_retirement_never_runs_global_inventory_cas_a46c() {
        if run_test_in_lsof_denied_child() {
            return;
        }

        let (temp, root, worker, artifacts) = fixture();
        let unrelated = temp.path().join("Desktop.txt");
        let unrelated_file = fs::File::create(&unrelated).unwrap();
        let target = worker.join("target");
        let cargo_lock = fs::File::open(target.join("debug/.cargo-lock")).unwrap();
        cargo_lock.lock_exclusive().unwrap();
        let subscriber = tracing_subscriber::fmt().with_writer(std::io::stderr).finish();
        let _trace = tracing::subscriber::set_default(subscriber);
        let retire_target = || retire(&root, &worker, &artifacts, None, None, retirement_process_uses, |_, _| Ok(false)).unwrap();
        assert!(!retire_target());
        assert!(target.is_dir());
        drop(cargo_lock);

        assert!(retire_target());
        assert!(!target.exists());
        assert!(unrelated_file.metadata().unwrap().is_file());
    }

    #[test]
    fn retirement_preserves_live_lane_output_and_failed_evidence_copy_cas_72f4() {
        let (_temp, root, worker, artifacts) = fixture();
        assert!(
            !retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| false,
                |_, _| Ok(true)
            )
            .unwrap()
        );
        assert!(worker.join("target/worker-check.log").exists());
        let lane = crate::factory_worker_check::try_lock_lane(&root, &worker)
            .unwrap()
            .unwrap();
        assert!(
            !retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| false,
                |_, _| Ok(false)
            )
            .unwrap()
        );
        drop(lane);
        let cargo_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(worker.join("target/debug/.cargo-lock"))
            .unwrap();
        cargo_lock.lock_exclusive().unwrap();
        assert!(
            !retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| false,
                |_, _| Ok(false)
            )
            .unwrap()
        );
        drop(cargo_lock);
        assert!(
            !retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| true,
                |_, _| Ok(false)
            )
            .unwrap()
        );
        fs::create_dir_all(&artifacts).unwrap();
        std::os::unix::fs::symlink(worker.join("source"), worker.join("target/unsafe-evidence"))
            .unwrap();
        assert!(
            retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| false,
                |_, _| Ok(false)
            )
            .is_err()
        );
        assert!(worker.join("target/worker-check.log").exists());
    }

    #[test]
    fn verified_target_retires_with_opaque_process_but_open_output_and_legacy_survive_cas_f96d() {
        use std::os::unix::fs::symlink;
        let (temp, root, worker, artifacts) = fixture();
        let proc_root = temp.path().join("proc");
        let process = proc_root.join("123");
        fs::create_dir_all(process.join("fd")).unwrap();
        fs::write(process.join("stat"), "123 (opaque process) S 0 0 0 0 0 0").unwrap();
        symlink("/unrelated", process.join("cwd")).unwrap();
        symlink("/usr/bin/program", process.join("exe")).unwrap();
        fs::write(process.join("cmdline"), b"program\0").unwrap();
        fs::create_dir(process.join("maps")).unwrap();
        let probe = |target: &Path, cache: &Path, fds: &[i32]| {
            super::super::process_probe::linux_uses_many_owned(&proc_root, target, cache, fds, true)
        };
        let lease = super::super::owner::acquire(&root, &worker)
            .unwrap()
            .unwrap();
        assert!(!retire(&root, &worker, &artifacts, None, None, probe, |_, _| Ok(false)).unwrap());
        drop(lease);
        // An abruptly dead/reused builder leaves an active record; start-time
        // mismatch must distinguish it from a currently live owner of that PID.
        let record_path = fs::read_dir(root.join("worker-target-owners"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json")
            })
            .unwrap();
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        record["active"] = true.into();
        record["start"] = (record["start"].as_u64().unwrap() + 1).into();
        fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        // Fake /proc links model kernel-resolved paths, not macOS's /var
        // alias: retirement canonicalizes the worktree before probing it.
        symlink(
            worker.join("target/debug/deps/output").canonicalize().unwrap(),
            process.join("fd/3"),
        )
        .unwrap();
        assert!(!retire(&root, &worker, &artifacts, None, None, probe, |_, _| Ok(false)).unwrap());
        assert!(worker.join("target/worker-check.log").exists());
        fs::remove_file(process.join("fd/3")).unwrap();
        assert!(retire(&root, &worker, &artifacts, None, None, probe, |_, _| Ok(false)).unwrap());
        assert!(worker.join("source").exists());
        assert!(WalkDir::new(&artifacts).into_iter().flatten().any(|entry| {
            entry.file_name() == "junit.xml"
                && fs::read_to_string(entry.path()).unwrap() == "proof receipt"
        }));
        // Unknown output at the old path cannot inherit the retired inode's provenance.
        fs::create_dir(worker.join("target")).unwrap();
        fs::write(worker.join("target/legacy"), b"retained bytes").unwrap();
        assert!(
            !retire(
                &root,
                &worker,
                &artifacts,
                None,
                None,
                |_, _, _| false,
                |_, _| Ok(false)
            )
            .unwrap()
        );
        assert_eq!(
            fs::read(worker.join("target/legacy")).unwrap(),
            b"retained bytes"
        );
    }
}
