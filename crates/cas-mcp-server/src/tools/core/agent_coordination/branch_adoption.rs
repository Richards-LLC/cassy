//! Opt-in branch handoff preserving a receiving worker's existing delivery ancestry.

use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::process::Output;
use std::time::Duration;

use cas_types::{Agent, AgentRole, Task};

use crate::bounded_process::{Deadline, run_command};
use crate::factory_isolation::{
    WorkerBinding, classify_worker_binding, verify_worker_worktree_binding, worker_task_branch,
};
use crate::tools::core::task::lifecycle::close_ops;
use crate::store::{open_task_store, open_task_store_cached, open_worktree_store};

pub struct AdoptedBranch {
    pub source_branch: String,
    pub branch: String,
    pub tip: String,
    pub base: Option<String>,
    /// `tip` is a new commit carrying the delivery onto the target (a replay
    /// or a merge), so the delivery's own anchor moves to history.
    replayed: bool,
}

const REPLAY_REFUSAL: &str = "cannot replay delivery";

pub fn replay_conflict(reason: &str) -> bool {
    reason.starts_with(REPLAY_REFUSAL)
}

pub fn refusal_brief(reason: &str) -> String {
    let next = if replay_conflict(reason) {
        "The target moved and the delivery conflicts with it, so carry the delivery by hand: \
         `git fetch origin`, `git merge` the delivery sha above, then `git merge` the target sha above, \
         resolve the conflicts and commit, then `git push -u origin HEAD`. Never reset: your branch may hold \
         commits of its own. Message the supervisor to run \
         `task action=rebind_branch` for your branch, and `task action=start` once it confirms."
    } else {
        "Do not edit: block the task and send the supervisor this reason as a blocker so it can adopt the delivery."
    };
    format!("\n\nDelivery adoption REFUSED: {reason}. Your worktree does not hold this task's delivery. {next}")
}

/// What a takeover did with the task's delivery.
pub enum Adoption {
    Adopted(AdoptedBranch),
    /// cas-7cf0: the delivery is already in the integration target. Nothing
    /// is adopted and the receiver stays on its own branch.
    Landed { target: String, delivery: String },
}

struct Git<'a> {
    root: &'a Path,
    deadline: Deadline,
}

impl Git<'_> {
    fn output(&self, args: &[&str]) -> Result<Output, String> {
        run_command(
            // A killed Git status can strand index.lock unless optional locks are disabled.
            Command::new("git")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .arg("-C")
                .arg(self.root)
                .args(args),
            self.deadline,
            Duration::from_secs(5),
        )
        .map_err(|error| format!("git {args:?} failed: {error:?}"))
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        let output = self.output(args)?;
        if !output.status.success() {
            return Err(format!(
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    fn ancestor(&self, before: &str, after: &str) -> Result<bool, String> {
        let output = self.output(&["merge-base", "--is-ancestor", before, after])?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err("cannot prove fast-forward ancestry".into()),
        }
    }

    fn common_dir(&self) -> Result<PathBuf, String> {
        let path = self.run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        PathBuf::from(path)
            .canonicalize()
            .map_err(|e| e.to_string())
    }

    fn require_integrated(
        &self,
        cas_root: &Path,
        repo_root: &Path,
        task: &Task,
        head: &str,
        label: &str,
    ) -> Result<(), String> {
        let parent = open_task_store(cas_root)
            .and_then(|store| Ok(store.get_parent_epic(&task.id)?))
            .map_err(|error| format!("cannot resolve task integration target: {error}"))?;
        let target = match close_ops::effective_close_work_target(task, parent.as_ref()) {
            Some(target) => target.target_branch,
            None => {
                let worktree_parent = task.worktree_id.as_deref().map(|id| {
                    open_worktree_store(cas_root)
                        .and_then(|store| Ok(store.get(id)?))
                        .map(|worktree| worktree.parent_branch)
                        .map_err(|error| format!("cannot resolve task worktree target: {error}"))
                }).transpose()?;
                close_ops::resolve_close_parent_branch(
                    worktree_parent,
                    parent.as_ref().and_then(|epic| epic.branch.clone()),
                    None,
                    repo_root,
                )?
            }
        };
        let target_ref = close_ops::preferred_diff_target_ref_for_delivery(
            self.root, &target, task.delivery_mode,
        );
        if !self.ancestor(head, &target_ref)? {
            return Err(format!("{label} contains commits outside the integration target {target_ref}; preserve or integrate that work before adopting this delivery"));
        }
        Ok(())
    }
}

/// The newest first-parent commit after `anchor` on `head` such that every
/// commit up to it names `task_id` in its subject (`fix(<task-id>): ...`).
fn task_rework_tip(git: &Git<'_>, anchor: &str, head: &str, task_id: &str) -> Result<String, String> {
    let names_task = |subject: &str| subject.match_indices(task_id).any(|(at, _)| {
        let before = subject[..at].chars().next_back();
        let after = subject[at + task_id.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
            && !after.is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
    });
    let mut tip = anchor.to_string();
    let range = format!("{anchor}..{head}");
    for line in git.run(&["log", "--reverse", "--first-parent", "--format=%H %s", "--end-of-options", &range])?.lines() {
        let Some((commit, subject)) = line.split_once(' ') else { break };
        if !names_task(subject) {
            break;
        }
        tip = commit.to_string();
    }
    Ok(tip)
}

pub(super) fn adopt_task_branch(
    cas_root: &Path,
    task: &Task,
    receiver: &Agent,
) -> Result<Adoption, String> {
    if task.is_terminal() || receiver.role != AgentRole::Worker {
        return Err("only a nonterminal task can adopt a registered worker's branch".into());
    }
    let destination: PathBuf = receiver
        .metadata
        .get("clone_path")
        .map(|path| path.trim())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            crate::tools::core::task::lifecycle::close_ops::resolve_system_b_worktree_path(
                cas_root,
                &receiver.name,
            )
        })
        .ok_or(
            "receiver has no registered clone_path and no managed worktree; spawn an isolated \
             worker first",
        )?;
    adopt_into(cas_root, task, &receiver.name, &destination)
}

fn task_repo_root(cas_root: &Path, task: &Task) -> Result<PathBuf, String> {
    Ok(if let Some(target) = &task.deliverables.work_target {
        super::super::task::repo_context::resolve_repo_context(cas_root, target)?.repo_root
    } else {
        cas_root
            .parent()
            .ok_or("missing project repository")?
            .to_path_buf()
    })
}

fn adopt_into(
    cas_root: &Path,
    task: &Task,
    receiver: &str,
    destination: &Path,
) -> Result<Adoption, String> {
    let deadline = Deadline::after(Duration::from_secs(20));
    let git = Git {
        root: destination,
        deadline,
    };
    let repo_root = task_repo_root(cas_root, task)?;
    if git.common_dir()?
        != (Git {
            root: &repo_root,
            deadline,
        })
        .common_dir()?
    {
        return Err("receiver worktree belongs to a different repository than the task".into());
    }
    if !git.run(&["status", "--porcelain"])?.is_empty() {
        return Err("receiver worktree has uncommitted work; the receiver saves it with `git stash push -u` (or commits it on its own branch) before adopting, then applies it on the adopted branch".into());
    }
    let mut candidates: Vec<String> = task
        .assignee
        .as_deref()
        .map(|prior| worker_task_branch(prior, &task.id))
        .into_iter()
        .collect();
    // Reboot cleanup can clear the assignee while retaining the source
    // recorded at start. Adopt that exact branch without reviving its owner.
    if task.assignee.is_none() {
        candidates.extend(
            task.deliverables
                .factory_branch_start
                .as_ref()
                .map(|start| start.branch.clone()),
        );
    }
    candidates.extend(task.deliverables.parked_branch.iter().cloned());
    candidates.extend(task.deliverables.handoff_branches.iter().rev().cloned());
    candidates.extend(
        task.deliverables
            .factory_branch_start
            .as_ref()
            .filter(|start| task.assignee.is_some() && !cas_types::task_assignee_matches(Some(&start.assignee), "", receiver))
            .map(|start| start.branch.clone()),
    );
    if let Some(prior) = task.assignee.as_deref() {
        candidates.push(crate::factory_isolation::expected_worker_branch(prior));
    }
    let mut resolved = Vec::new();
    for branch in candidates.iter().filter(|branch| branch.starts_with("factory/")
        && classify_worker_binding(receiver, Some(branch)) != WorkerBinding::Own)
    {
        for prefix in ["refs/heads", "refs/remotes/origin"] {
            let reference = format!("{prefix}/{branch}^{{commit}}");
            let output = git.output(&["rev-parse", "--verify", "--end-of-options", &reference])?;
            let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if output.status.success() && !resolved.contains(&(branch.clone(), head.clone())) {
                resolved.push((branch.clone(), head));
            }
        }
    }
    let delivery = match task.deliverables.factory_branch_anchor.as_ref()
        .or(task.deliverables.historical_factory_branch_anchors.last())
    {
        Some(anchor) => Some(git.run(&[
            "rev-parse", "--verify", "--end-of-options", &format!("{anchor}^{{commit}}"),
        ])?),
        None => None,
    };
    let target_ref = task.deliverables.work_target.as_ref().map(|target| {
        close_ops::preferred_diff_target_ref_for_delivery(
            &repo_root, &target.target_branch, task.delivery_mode,
        )
    });
    let landed = |commit: &str| {
        let target = target_ref.as_deref()?;
        git.ancestor(commit, target).unwrap_or(false).then(|| Adoption::Landed {
            target: target.to_string(),
            delivery: commit.to_string(),
        })
    };
    let mut holding = None;
    if let Some(delivery) = &delivery {
        for (branch, head) in &resolved {
            if git.ancestor(delivery, head)? {
                holding = Some((branch.clone(), head.clone()));
                break;
            }
        }
        if holding.is_none() && let Some(landed) = landed(delivery) {
            return Ok(landed);
        }
    }
    let (source_branch, source_head) = holding
        .or_else(|| resolved.first().cloned())
        .ok_or("no factory delivery branch found for this task")?;
    let tip = match delivery {
        Some(delivery) => {
            if !git.ancestor(&delivery, &source_head)? {
                return Err("task delivery anchor is not on the source branch".into());
            }
            let tip = if task.deliverables.factory_branch_anchor.is_some() {
                delivery
            } else {
                // A retired anchor (review return, conflict rework) can be
                // followed by this task's own rework. Adopt that rework, and
                // stop at the first commit that does not name this task.
                task_rework_tip(&git, &delivery, &source_head, &task.id)?
            };
            if let Some(landed) = landed(&tip) {
                return Ok(landed);
            }
            tip
        }
        None => source_head,
    };
    let current_branch = git.run(&["symbolic-ref", "--short", "HEAD"])?;
    let foreign_source = candidates.contains(&current_branch)
        && classify_worker_binding(receiver, Some(&current_branch)) != WorkerBinding::Own;
    verify_worker_worktree_binding(
        receiver,
        destination,
        foreign_source.then_some(current_branch.as_str()),
    )
    .map_err(|e| e.to_string())?;
    let start = task.deliverables.factory_branch_start.as_ref();
    let target = task.deliverables.work_target.as_ref();
    let mut replay = None;
    if let (Some(start), Some(target)) = (start, target)
        && (start.work_target != *target || task.deliverables.work_target_pinned)
    {
        let reference = close_ops::preferred_diff_target_ref_for_delivery(
            &repo_root, &target.target_branch, task.delivery_mode,
        );
        let target_tip = git.run(&[
            "rev-parse", "--verify", "--end-of-options", &format!("{reference}^{{commit}}"),
        ])?;
        let target_contains_start = git.ancestor(&start.base_sha, &target_tip)?;
        if !target_contains_start
            || (start.work_target != *target && !git.ancestor(&target_tip, &tip)?)
        {
            if !git.ancestor(&start.base_sha, &tip)? {
                return Err("cannot replay the retargeted delivery: its recorded start is outside its history".into());
            }
            replay = Some((&start.base_sha, target_tip));
        }
    }
    let source_tip = tip;
    let tip = if let Some((old_base, target_tip)) = &replay {
        let tree = git
            .run(&[
                "merge-tree", "--write-tree", &format!("--merge-base={old_base}"),
                target_tip, &source_tip,
            ])
            .map_err(|error| format!("{REPLAY_REFUSAL} {source_tip} onto {target_tip}: {error}"))?;
        git.run(&[
            "commit-tree", &tree, "-p", target_tip, "-m",
            &format!("fix({}): replay delivery onto its new target\n\nOriginal delivery: {source_tip}", task.id),
        ])?
    } else {
        source_tip.clone()
    };
    let on_source = foreign_source || (replay.is_some()
        && candidates.contains(&current_branch)
        && git.run(&["rev-parse", "HEAD"])? == source_tip);
    let receiver_tip = if !on_source && git.ancestor(&tip, "HEAD")? {
        let head = git.run(&["rev-parse", "HEAD"])?;
        if head != tip {
            git.require_integrated(cas_root, &repo_root, task, &head, "receiver HEAD")?;
        }
        head
    } else {
        tip.clone()
    };
    if !on_source && !git.ancestor("HEAD", &receiver_tip)? && !git.ancestor("HEAD", &source_tip)? {
        let head = git.run(&["rev-parse", "HEAD"])?;
        if git.require_integrated(cas_root, &repo_root, task, &head, "receiver HEAD").is_err() {
            return Err(format!("receiver HEAD {head} diverges from the task delivery {source_tip}; reconcile the branches first"));
        }
    }
    let mut branch = worker_task_branch(receiver, &task.id);
    let mut reference = format!("refs/heads/{branch}");
    if replay.is_some()
        && git.run(&["rev-parse", "--verify", &reference]).ok().as_deref() == Some(source_tip.as_str())
    {
        branch.push_str("-retarget");
        reference = format!("refs/heads/{branch}");
    }
    let exists = git
        .output(&["show-ref", "--verify", "--quiet", &reference])?
        .status
        .success();
    if exists {
        if !git.ancestor(&reference, &receiver_tip)? {
            if !git.ancestor(&receiver_tip, &reference)? {
                return Err("receiver task branch diverges from the delivery ancestry; reconcile the branches first".into());
            }
            git.require_integrated(cas_root, &repo_root, task, &reference, "receiver task branch")?;
        }
        git.run(&["switch", &branch])?;
        git.run(&["merge", "--ff-only", &receiver_tip])?;
    } else {
        git.run(&["switch", "-c", &branch, &receiver_tip])?;
    }
    verify_worker_worktree_binding(receiver, destination, Some(&branch))
        .map_err(|e| e.to_string())?;
    let replayed = replay.is_some();
    let recorded_base = start
        .map(|start| start.base_sha.clone())
        .filter(|base| git.ancestor(base, &tip).unwrap_or(false));
    let base = match (replay.map(|(_, target_tip)| target_tip).or(recorded_base), target) {
        (Some(base), _) => Some(base),
        (None, Some(target)) => {
            let reference = close_ops::preferred_diff_target_ref_for_delivery(
                &repo_root, &target.target_branch, task.delivery_mode,
            );
            git.run(&["merge-base", &tip, &reference]).ok()
        }
        (None, None) => None,
    };
    Ok(Adoption::Adopted(AdoptedBranch {
        source_branch,
        branch,
        tip,
        base,
        replayed,
    }))
}

/// Record an adopted branch as the task's delivery lane and its receiver's
/// start, so start, rebind and close measure that lane (cas-faa9).
pub(super) fn record_adoption(
    task: &mut Task,
    adoption: &Adoption,
    receiver: &str,
    actor: &str,
    reason: &str,
) {
    let adoption = match adoption {
        Adoption::Adopted(adoption) => adoption,
        Adoption::Landed { target, delivery } => {
            task.notes.push_str(&format!(
                "\n[{}] DELIVERY ALREADY LANDED on {target} at {delivery}: nothing adopted for {receiver} by {actor}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
            ));
            return;
        }
    };
    task.deliverables.record_handoff_branch(&adoption.source_branch);
    task.deliverables.parked_branch = Some(adoption.branch.clone());
    if adoption.replayed {
        task.deliverables.retain_factory_branch_anchor_as_history();
    }
    task.deliverables.mint_or_append(&adoption.tip);
    task.notes.push_str(&format!(
        "\n[{}] BRANCH ADOPTED: {} -> {} at {} by {actor}",
        chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        adoption.source_branch, adoption.branch, adoption.tip,
    ));
    if let (Some(work_target), Some(base_sha)) = (
        task.deliverables.work_target.clone().or_else(|| {
            task.deliverables.factory_branch_start.as_ref().map(|start| start.work_target.clone())
        }),
        adoption.base.clone(),
    ) {
        crate::tools::core::task::rebind::rebind_start(
            task,
            cas_types::FactoryBranchStart {
                work_target,
                assignee: receiver.to_string(),
                branch: adoption.branch.clone(),
                base_sha,
            },
            actor,
            reason,
            crate::tools::core::task::rebind::StartAudit::Note,
        );
    }
}

/// cas-7cf0: a delivery cut before its target moved takes the target in, so
/// the fresh worker needs no hand merge and no rebind. The delivery stays
/// reachable as the merge's first parent and the new tip replaces its anchor.
/// A merge that cannot complete is abandoned and leaves the plain delivery.
fn merge_target_into_adoption(
    cas_root: &Path,
    task: &Task,
    worktree: &Path,
    adoption: &mut AdoptedBranch,
) {
    let (Some(target), Ok(repo_root)) = (
        task.deliverables.work_target.as_ref(),
        task_repo_root(cas_root, task),
    ) else {
        return;
    };
    let git = Git { root: worktree, deadline: Deadline::after(Duration::from_secs(20)) };
    let reference = close_ops::preferred_diff_target_ref_for_delivery(
        &repo_root, &target.target_branch, task.delivery_mode,
    );
    let Ok(target_tip) = git.run(&[
        "rev-parse", "--verify", "--end-of-options", &format!("{reference}^{{commit}}"),
    ]) else {
        return;
    };
    if git.ancestor(&target_tip, "HEAD").unwrap_or(true) {
        return;
    }
    let message = format!("fix({}): merge {reference} into the adopted delivery", task.id);
    if git.run(&["merge", "--no-verify", "-m", &message, &target_tip]).is_err() {
        let _ = git.run(&["merge", "--abort"]);
        return;
    }
    if let Ok(tip) = git.run(&["rev-parse", "HEAD"]) {
        adoption.tip = tip;
        adoption.base = Some(target_tip);
        adoption.replayed = true;
    }
}

pub enum SpawnAdoptionError {
    /// The task is still unread. Do not launch a worker on an unknown delivery.
    Deferred(String),
    Refused(String),
}

/// cas-0299: a worker spawned onto a task whose latest delivery is parked or
/// declined starts on that delivery, as `transfer adopt_branch` would put it
/// there, with the target merged in when it moved on (cas-7cf0). `None` when
/// the task has no delivery.
pub fn adopt_delivery_at_spawn(
    cas_root: &Path,
    task_id: &str,
    worker: &str,
    worktree: &Path,
    actor: &str,
) -> Result<Option<Adoption>, SpawnAdoptionError> {
    use SpawnAdoptionError::{Deferred, Refused};

    let read = |store: std::sync::Arc<dyn cas_store::TaskStore>| {
        let task = store.get(task_id)?;
        Ok((store, task))
    };
    // A spent daemon pass may have no time to wait for the shared connection.
    // Retry only the read on a private connection, before any Git or task mutation.
    let (store, mut task) = match open_task_store_cached(cas_root).and_then(read) {
        Err(error) if error.is_busy() => cas_store::shared_db::with_private_connections(|| {
            open_task_store(cas_root).and_then(read)
        }),
        result => result,
    }
    .map_err(|error| {
        let reason = format!("cannot read task {task_id}: {error}");
        if error.is_busy() { Deferred(reason) } else { Refused(reason) }
    })?;
    if task.deliverables.factory_branch_anchor.is_none()
        && task.deliverables.historical_factory_branch_anchors.is_empty()
    {
        return Ok(None);
    }
    let mut adopted = adopt_into(cas_root, &task, worker, worktree);
    if let Ok(Adoption::Adopted(adoption)) = &mut adopted {
        merge_target_into_adoption(cas_root, &task, worktree, adoption);
    }
    match &adopted {
        Ok(adoption) => record_adoption(&mut task, adoption, worker, actor, "spawn adopt_branch"),
        Err(reason) => task.notes.push_str(&format!(
            "\n[{}] BRANCH ADOPTION REFUSED at spawn of {worker}: {reason}",
            chrono::Utc::now().format("%Y-%m-%d %H:%M"),
        )),
    }
    task.updated_at = chrono::Utc::now();
    if let Err(error) = store.update(&task) {
        return Err(Refused(format!("could not record the adoption on {task_id}: {error}")));
    }
    adopted.map(Some).map_err(Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contended_spawn_reads_the_delivery_before_launch() {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let temp = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(temp.path()).unwrap();
        let store = open_task_store_cached(&root).unwrap();
        let task = Task::new("cas-fresh".into(), "fresh assignment".into());
        store.add(&task).unwrap();
        let conn = cas_store::shared_db::shared_connection(&root.join("cas.db")).unwrap();
        let _held = conn.lock().unwrap();
        let _spent = cas_store::wait_budget::bound_waits_for(Duration::ZERO);
        assert!(matches!(store.get(&task.id), Err(cas_store::StoreError::Database(e))
            if cas_store::shared_db::is_busy_error(&e)));
        let adopt = |root, id| adopt_delivery_at_spawn(root, id, "worker", temp.path(), "supervisor");
        assert!(matches!(adopt(&root, &task.id), Ok(None)));
        assert!(matches!(adopt(&root, "cas-missing"), Err(SpawnAdoptionError::Refused(_))));

        // Take the exclusive lock before any pooled connection opens this database.
        let locked = tempfile::tempdir().unwrap();
        let writer = cas_store::shared_db::open_writable(&locked.path().join("cas.db")).unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(matches!(adopt(locked.path(), &task.id), Err(SpawnAdoptionError::Deferred(_))));
    }

    #[test]
    fn replay_conflict_routes_the_worker_to_rebind_branch_cas_d185() {
        let conflict = format!(
            "{REPLAY_REFUSAL} {} onto {}: git [\"merge-tree\"]: CONFLICT", "a".repeat(40), "b".repeat(40),
        );
        assert!(replay_conflict(&conflict));
        assert!(refusal_brief(&conflict).contains("rebind_branch"));
        for reason in [
            "cannot replay the retargeted delivery: its recorded start is outside its history",
            "no factory delivery branch found for this task",
            "receiver worktree has uncommitted work; stash it first",
        ] {
            assert!(!replay_conflict(reason), "{reason}");
            assert!(!refusal_brief(reason).contains("rebind_branch"), "{reason}");
        }
    }
}
