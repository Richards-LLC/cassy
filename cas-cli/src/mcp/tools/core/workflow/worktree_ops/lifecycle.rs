//! Worktree create, list, show, cleanup and status tools.

use super::*;

/// A worker-lane worktree must not disappear while a tracked descendant still
/// has it as its cwd. Reap only the record bound to the worktree owner's
/// factory session; when legacy worktree metadata has no owner, restrict the
/// fallback to sessions whose daemon is already dead.
async fn reap_worker_group_before_worktree_cleanup(
    cas_root: &Path,
    worktree: &crate::types::Worktree,
    agent_store: &dyn cas_store::AgentStore,
) -> Result<(), String> {
    let owner = worktree
        .created_by_agent
        .as_deref()
        .and_then(|agent_id| agent_store.get(agent_id).ok());
    let worker_name = owner
        .as_ref()
        .map(|agent| agent.name.as_str())
        .or_else(|| worktree.branch.strip_prefix("factory/"));
    let Some(worker_name) = worker_name else {
        return Ok(());
    };
    let owner_session = owner
        .as_ref()
        .and_then(|agent| agent.factory_session.as_deref());
    let running_sessions: HashSet<String> = crate::ui::factory::SessionManager::new()
        .list_sessions()
        .unwrap_or_default()
        .into_iter()
        .filter(|session| session.is_running)
        .map(|session| session.name)
        .collect();

    for record in crate::ui::factory::process_groups::list(cas_root).unwrap_or_default() {
        if record.worker_name != worker_name {
            continue;
        }
        let belongs_to_lane = owner_session
            .is_some_and(|session| record.factory_session == session)
            || (owner_session.is_none() && !running_sessions.contains(&record.factory_session));
        if !belongs_to_lane {
            continue;
        }
        crate::ui::factory::process_groups::reap(cas_root, &record)
            .await
            .map_err(|error| {
                format!(
                    "worker process group {} could not be reaped before worktree removal: {error}",
                    record.pgid
                )
            })?;
    }
    Ok(())
}

impl CasCore {
    pub async fn worktree_create(&self, epic_id: &str) -> Result<CallToolResult, McpError> {
        use crate::config::Config;
        use crate::store::{open_task_store, open_worktree_store};
        use crate::worktree::{WorktreeConfig, WorktreeManager};

        let cas_root = self.cas_root.clone();
        let config = Config::load(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to load config: {e}")),
            data: None,
        })?;
        let wt_config = config.worktrees();

        if !wt_config.enabled {
            return Ok(Self::success(super::super::SYSTEM_A_WORKTREES_DISABLED_MESSAGE));
        }

        // Verify epic exists
        let task_store = open_task_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open task store: {e}")),
            data: None,
        })?;
        let epic = task_store.get(epic_id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Epic/task not found: {e}")),
            data: None,
        })?;

        let cwd = std::env::current_dir().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to get cwd: {e}")),
            data: None,
        })?;

        let manager_config = WorktreeConfig {
            enabled: wt_config.enabled,
            base_path: wt_config.base_path.clone(),
            branch_prefix: wt_config.branch_prefix.clone(),
            auto_merge: wt_config.auto_merge,
            cleanup_on_close: wt_config.cleanup_on_close,
            promote_entries_on_merge: wt_config.promote_entries_on_merge,
        };

        let manager = WorktreeManager::new(&cwd, manager_config).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to create worktree manager: {e}")),
            data: None,
        })?;

        // Get agent ID from registered agent (flatten Option<&Option<String>>)
        let agent_id = self.agent_id.get().and_then(|o| o.as_ref());

        let worktree = manager
            .create_for_epic(epic_id, agent_id.map(|s| s.as_str()))
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to create worktree: {e}")),
                data: None,
            })?;

        // Store the worktree record
        let worktree_store = open_worktree_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open worktree store: {e}")),
            data: None,
        })?;
        worktree_store.add(&worktree).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to store worktree: {e}")),
            data: None,
        })?;

        Ok(Self::success(format!(
            "Created worktree for epic {}:\n  ID: {}\n  Branch: {}\n  Path: {}\n\ncd {} to work in the isolated worktree",
            epic.title,
            worktree.id,
            worktree.branch,
            worktree.path.display(),
            worktree.path.display()
        )))
    }

    /// List worktrees
    ///
    /// Combines the project-scoped WorktreeStore (System A) with a live
    /// `git worktree list` reconcile for Cassy-pattern paths/branches that were
    /// never registered (System B factory workers, sibling-session epic
    /// worktrees). Registry rows live in `.cas/cas.db` — shared by every
    /// session in the project; git is the second source of truth when a
    /// session never wrote a row (cas-d1a0).
    pub async fn worktree_list(
        &self,
        all: bool,
        status_filter: Option<&str>,
        orphans_only: bool,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_task_store, open_worktree_store};
        use crate::types::{AgentStatus, TaskStatus, WorktreeStatus};

        let cas_root = self.cas_root.clone();
        let worktree_store = open_worktree_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open worktree store: {e}")),
            data: None,
        })?;
        let task_store = open_task_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open task store: {e}")),
            data: None,
        })?;
        let agent_store = open_agent_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open agent store: {e}")),
            data: None,
        })?;

        let parsed_status: Option<WorktreeStatus> = if let Some(status_str) = status_filter {
            Some(status_str.parse().map_err(|_| McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(format!("Invalid status: {status_str}")),
                data: None,
            })?)
        } else {
            None
        };

        let mut worktrees = if let Some(status) = parsed_status {
            worktree_store
                .list_by_status(status)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to list worktrees: {e}")),
                    data: None,
                })?
        } else if all {
            worktree_store.list().map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to list worktrees: {e}")),
                data: None,
            })?
        } else {
            worktree_store.list_active().map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to list worktrees: {e}")),
                data: None,
            })?
        };

        // Live git reconcile only for views that include active worktrees.
        // Non-active status filters (merged/abandoned/…) must not gain
        // transient Active git rows.
        let should_reconcile_git = match parsed_status {
            None => true,
            Some(WorktreeStatus::Active) => true,
            Some(_) => false,
        };

        let factory_base = resolve_factory_worktree_base(&cas_root);
        if should_reconcile_git {
            let tracked_branches: HashSet<String> =
                worktrees.iter().map(|wt| wt.branch.clone()).collect();
            let tracked_paths: HashSet<PathBuf> =
                worktrees.iter().map(|wt| wt.path.clone()).collect();
            worktrees.extend(collect_untracked_git_worktrees(
                &cas_root,
                &factory_base,
                &tracked_branches,
                &tracked_paths,
            ));
        }

        // Filter orphans if requested
        let worktrees: Vec<_> = if orphans_only {
            worktrees
                .into_iter()
                .filter(|wt| {
                    if wt.status != WorktreeStatus::Active {
                        return false;
                    }
                    if !wt.path.exists() {
                        return true;
                    }
                    if let Some(ref epic_id) = wt.epic_id {
                        if let Ok(epic) = task_store.get(epic_id) {
                            if matches!(epic.status, TaskStatus::Closed) {
                                return true;
                            }
                        }
                    }
                    if let Some(ref agent_id) = wt.created_by_agent {
                        if let Ok(agent) = agent_store.get(agent_id) {
                            if matches!(agent.status, AgentStatus::Stale | AgentStatus::Shutdown) {
                                return true;
                            }
                        }
                    }
                    false
                })
                .collect()
        } else {
            worktrees
        };

        if worktrees.is_empty() {
            return Ok(Self::success("No worktrees found."));
        }

        let mut output = format!("WORKTREES ({})\n\n", worktrees.len());
        for wt in &worktrees {
            let status_icon = match wt.status {
                WorktreeStatus::Active => "🟢",
                WorktreeStatus::Merged => "✅",
                WorktreeStatus::Abandoned => "⚠️",
                WorktreeStatus::Conflict => "❌",
                WorktreeStatus::Removed => "🗑️",
            };
            let path_status = if wt.path.exists() { "" } else { " (missing)" };
            // git: prefix = reconciled from live git (not in WorktreeStore).
            // Factory-style vs other Cassy patterns get distinct labels so
            // supervisors can tell spawn workers from untracked epic trees.
            let type_indicator = if wt.id.starts_with("git:") {
                if is_factory_style_worktree(&wt.path, &wt.branch, &cas_root, &factory_base) {
                    " [factory]"
                } else {
                    " [untracked]"
                }
            } else {
                ""
            };
            output.push_str(&format!(
                "{} {} - {} ({}: {}){}{}\n   Epic: {}\n   Path: {}\n\n",
                status_icon,
                wt.id,
                wt.branch,
                if wt.id.starts_with("git:") { "git-derived status" } else { "recorded status" },
                wt.status,
                path_status,
                type_indicator,
                wt.epic_id.as_deref().unwrap_or("-"),
                wt.path.display()
            ));
        }

        Ok(Self::success(output))
    }

    /// Show worktree details
    pub async fn worktree_show(&self, id: &str) -> Result<CallToolResult, McpError> {
        use crate::store::open_worktree_store;

        let cas_root = self.cas_root.clone();
        let worktree_store = open_worktree_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open worktree store: {e}")),
            data: None,
        })?;

        let worktree = match worktree_store.get(id) {
            Ok(wt) => wt,
            Err(_) => worktree_store
                .get_by_branch(id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to get worktree: {e}")),
                    data: None,
                })?
                .ok_or_else(|| McpError {
                    code: ErrorCode::INVALID_PARAMS,
                    message: Cow::from(format!("Worktree not found: {id}")),
                    data: None,
                })?,
        };

        let path_exists = worktree.path.exists();
        Ok(Self::success(format!(
            "Worktree: {}\n\nBranch: {}\nParent: {}\nrecorded status: {}\nPath: {} {}\nEpic: {}\nCreated by: {}\nCreated: {}",
            worktree.id,
            worktree.branch,
            worktree.parent_branch,
            worktree.status,
            worktree.path.display(),
            if path_exists { "" } else { "(missing)" },
            worktree.epic_id.as_deref().unwrap_or("-"),
            worktree.created_by_agent.as_deref().unwrap_or("-"),
            worktree.created_at.format("%Y-%m-%d %H:%M UTC")
        )))
    }

    /// Cleanup orphaned worktrees
    /// Remove worktrees.
    ///
    /// `id = None` is the historical System-A orphan sweep: every
    /// `WorktreeStore` row whose path is gone, whose epic closed, or whose
    /// creating agent went Stale/Shutdown.
    ///
    /// `id = Some(..)` (cas-f102, GH #140) targets ONE worktree and resolves it
    /// the way [`Self::worktree_merge`] does — System A (`WorktreeStore` by id,
    /// then by branch) first, then the System-B `spawn_workers isolate=true`
    /// convention at `worktree_path_for_worker(assignee)`. cas-1d11 exempted
    /// merge/list/status from the `worktrees.enabled` gate but left cleanup
    /// behind on the premise that it had "no System-B analogue"; a retired
    /// worker's worktree outlives its worker unless `cleanup=true` was passed at
    /// merge time, which is precisely that analogue, and without this path the
    /// only remaining option was a manual `git worktree remove` that bypasses
    /// factory tracking.
    ///
    /// Refusals, in the order they are checked and always before anything is
    /// destroyed:
    /// - the assignee is a live agent (Active/Idle) — `force` does NOT override
    ///   this, exactly as `force` does not stand in for `allow_trunk` in merge;
    /// - the branch's commits exist on no other local branch — removal would
    ///   delete them, since `abandon` deletes the branch with `-D`;
    /// - the worktree is dirty (`abandon`'s own gate).
    ///
    /// Only the dirty and unmerged refusals are bypassable with `force`.
    // gate-audit[force]: bypass G-138 Only an actual successful dirty-worktree removal receives the tag.
    // gate-audit[dirty_override]: selector Measured G-138 acceptance from force, tagged only after successful cleanup.
    // gate-audit[dry_run]: selector Chooses preview without cleanup; never permits deletion.
    pub async fn worktree_cleanup(
        &self,
        id: Option<&str>,
        dry_run: bool,
        force: bool,
    ) -> Result<CallToolResult, McpError> {
        if let Some(id) = id {
            return self.worktree_cleanup_target(id, dry_run, force).await;
        }
        use crate::config::Config;
        use crate::store::{open_agent_store, open_task_store, open_worktree_store};
        use crate::types::{AgentStatus, TaskStatus};
        use crate::worktree::{WorktreeConfig, WorktreeManager};

        let cas_root = self.cas_root.clone();
        let config = Config::load(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to load config: {e}")),
            data: None,
        })?;
        let wt_config = config.worktrees();

        let worktree_store = open_worktree_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open worktree store: {e}")),
            data: None,
        })?;
        let task_store = open_task_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open task store: {e}")),
            data: None,
        })?;
        let agent_store = open_agent_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open agent store: {e}")),
            data: None,
        })?;

        let active_worktrees = worktree_store.list_active().map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to list worktrees: {e}")),
            data: None,
        })?;

        // Find orphans
        let orphans: Vec<_> = active_worktrees
            .into_iter()
            .filter(|wt| {
                if !wt.path.exists() {
                    return true;
                }
                if let Some(ref epic_id) = wt.epic_id {
                    if let Ok(epic) = task_store.get(epic_id) {
                        if matches!(epic.status, TaskStatus::Closed) {
                            return true;
                        }
                    }
                }
                if let Some(ref agent_id) = wt.created_by_agent {
                    if let Ok(agent) = agent_store.get(agent_id) {
                        if matches!(agent.status, AgentStatus::Stale | AgentStatus::Shutdown) {
                            return true;
                        }
                    }
                }
                false
            })
            .collect();

        if orphans.is_empty() {
            return Ok(Self::success("No orphaned worktrees to clean up."));
        }

        if dry_run {
            let mut output = format!("Would clean up {} worktree(s):\n\n", orphans.len());
            for wt in &orphans {
                output.push_str(&format!("  {} - {}\n", wt.id, wt.branch));
            }
            output.push_str("\nRun with dry_run=false to actually clean up.");
            return Ok(Self::success(output));
        }

        let cwd = std::env::current_dir().unwrap_or_default();
        let manager_config = WorktreeConfig {
            enabled: wt_config.enabled,
            base_path: wt_config.base_path.clone(),
            branch_prefix: wt_config.branch_prefix.clone(),
            auto_merge: wt_config.auto_merge,
            cleanup_on_close: wt_config.cleanup_on_close,
            promote_entries_on_merge: wt_config.promote_entries_on_merge,
        };

        let mut cleaned = 0;
        let mut dirty_override = false;
        let mut errors = Vec::new();

        for mut wt in orphans {
            if let Err(error) =
                reap_worker_group_before_worktree_cleanup(&cas_root, &wt, agent_store.as_ref())
                    .await
            {
                errors.push(format!("{} ({error})", wt.id));
                continue;
            }
            if wt.path.exists() {
                if let Ok(manager) = WorktreeManager::new(&cwd, manager_config.clone()) {
                    let bypassed = force && manager.git().classify_dirty_status(&wt.path)
                        .is_ok_and(|dirty| dirty.is_blocked() || !dirty.warnings.is_empty());
                    if manager.abandon(&mut wt, force).is_ok() {
                        dirty_override |= bypassed;
                        wt.mark_abandoned();
                        wt.mark_removed();
                        let _ = worktree_store.update(&wt);
                        cleaned += 1;
                        continue;
                    }
                }
            }
            // Just mark in store if physical cleanup failed
            wt.mark_abandoned();
            wt.mark_removed();
            if worktree_store.update(&wt).is_ok() {
                cleaned += 1;
            } else {
                errors.push(wt.id.clone());
            }
        }

        let response=if errors.is_empty() { format!("Cleaned up {cleaned} worktree(s).") }
        else {format!("Cleaned up {} worktree(s), {} error(s): {}",cleaned,errors.len(),errors.join(", "))};
        Ok(Self::success(if dirty_override{crate::gates::override_tag("G-138",response)}else{response}))
    }

    /// cas-f102 (GH #140): remove ONE worktree, resolved System A then System B.
    // gate-audit[force]: bypass G-138,G-139 Dirty and unmerged worktree preservation guards; live-owner guard remains enforced.
    // gate-audit[dirty_override]: selector Measured G-138 acceptance from force, tagged only after successful cleanup.
    // gate-audit[dry_run]: selector Chooses preview without cleanup; never permits deletion.
    async fn worktree_cleanup_target(
        &self,
        id: &str,
        dry_run: bool,
        force: bool,
    ) -> Result<CallToolResult, McpError> {
        use crate::config::Config;
        use crate::store::{open_agent_store, open_worktree_store};
        use crate::worktree::{WorktreeConfig, WorktreeManager};

        let cas_root = self.cas_root.clone();
        let config = Config::load(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to load config: {e}")),
            data: None,
        })?;
        let wt_config = config.worktrees();

        let worktree_store = open_worktree_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open worktree store: {e}")),
            data: None,
        })?;
        let agent_store = open_agent_store(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to open agent store: {e}")),
            data: None,
        })?;

        let cwd = cas_root.parent().unwrap_or(&cas_root).to_path_buf();
        let manager_config = WorktreeConfig {
            enabled: wt_config.enabled,
            base_path: wt_config.base_path.clone(),
            branch_prefix: wt_config.branch_prefix.clone(),
            auto_merge: wt_config.auto_merge,
            cleanup_on_close: wt_config.cleanup_on_close,
            promote_entries_on_merge: wt_config.promote_entries_on_merge,
        };
        let manager = WorktreeManager::new(&cwd, manager_config).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to create worktree manager: {e}")),
            data: None,
        })?;

        // Same resolution order as worktree_merge: System A by id, then by
        // branch, then the System-B convention.
        let system_a = match worktree_store.get(id) {
            Ok(wt) => Some(wt),
            Err(_) => worktree_store.get_by_branch(id).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to get worktree: {e}")),
                data: None,
            })?,
        };

        let (mut worktree, is_system_b) = match system_a {
            Some(wt) => (wt, false),
            None => {
                let assignee = id.strip_prefix("factory/").unwrap_or(id);
                let path = manager.worktree_path_for_worker(assignee);
                if !is_git_worktree(&path) {
                    // Accurate not-found, never the "disabled" text (AC2).
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(format!(
                            "Worktree not found: {id} (checked System A worktree store and \
                             the System B path {})",
                            path.display()
                        )),
                        data: None,
                    });
                }
                (
                    crate::types::Worktree::new(
                        format!("system-b-{assignee}"),
                        format!("factory/{assignee}"),
                        String::new(),
                        path,
                    ),
                    true,
                )
            }
        };

        let worker_name = worktree
            .created_by_agent
            .as_deref()
            .and_then(|agent_id| agent_store.get(agent_id).ok())
            .map(|agent| agent.name)
            .or_else(|| worktree.branch.strip_prefix("factory/").map(str::to_string));

        // Refusal 1: the assignee is still alive. `force` deliberately does not
        // override this — it would yank the working directory out from under a
        // running worker mid-turn. force stays a dirty-tree bypass only.
        if let Some(name) = worker_name.as_deref()
            && let Ok(agents) = agent_store.list(None)
            && let Some(agent) = agents.iter().find(|a| a.name == name)
            && matches!(
                agent.status,
                cas_types::AgentStatus::Active | cas_types::AgentStatus::Idle
            )
        {
            return Ok(Self::success(format!(
                "Refused: {name} is still a live agent (status {:?}), and {} is its working \
                 directory.\n\nShut the worker down first (`factory action=shutdown_workers \
                 worker_names={name}`), then retry. `force=true` does NOT override this — it only \
                 bypasses the dirty-worktree check.",
                agent.status,
                worktree.path.display()
            )));
        }

        // Refusal 2: the branch's commits live nowhere else. `abandon` deletes
        // the branch with `-D`, so removing this worktree would destroy them.
        let containers = manager.git().branches_containing(&worktree.branch);
        let branch_is_reachable = !containers.is_empty();
        // gate[G-139 worktree]: Unmerged worktree branch preservation
        if !branch_is_reachable && !force {
            return Ok(Self::success(crate::gates::refusal_tag("G-139",format!(
                "Refused: {} has commits that exist on no other branch, and cleanup deletes the \
                 branch.\n\nMerge it first (`factory action=worktree_merge id={id}`), or pass \
                 force=true to discard the commits.\n\nWorktree: {}",
                worktree.branch,
                worktree.path.display()
            ))));
        }

        let system = if is_system_b { "System B" } else { "System A" };
        let reachable_via = if branch_is_reachable {
            format!("tip reachable from local refs: {}", containers.join(", "))
        } else {
            "UNMERGED (force=true supplied)".to_string()
        };

        if dry_run {
            return Ok(Self::success(format!(
                "Would remove {system} worktree:\n\n  path:   {}\n  branch: {} ({reachable_via})\n\
                 \nRun with dry_run=false to actually remove it.",
                worktree.path.display(),
                worktree.branch
            )));
        }

        // Reap any surviving process group before pulling the directory out
        // from under it — same guard the sweep uses.
        if let Err(error) =
            reap_worker_group_before_worktree_cleanup(&cas_root, &worktree, agent_store.as_ref())
                .await
        {
            return Ok(Self::success(format!(
                "Refused: {error}\n\nWorktree {} was left in place.",
                worktree.path.display()
            )));
        }

        let dirty_override = force && manager.git().classify_dirty_status(&worktree.path)
            .is_ok_and(|dirty| dirty.is_blocked() || !dirty.warnings.is_empty());
        // Refusal 3 (dirty without force) is `abandon`'s own gate.
        if let Err(error) = manager.abandon(&mut worktree, force) {
            return Ok(Self::success(format!(
                "Could not remove {system} worktree {}: {error}\n\nNothing was changed. Pass \
                 force=true to remove a dirty worktree.",
                worktree.path.display()
            )));
        }

        if !is_system_b {
            let _ = worktree_store.update(&worktree);
        }

        let mut response = format!(
            "Removed {system} worktree.\n\n  path:   {}\n  branch: {} (deleted; was {reachable_via})\n\
             {}",
            worktree.path.display(),
            worktree.branch,
            if is_system_b {
                "\nSystem-B worktrees carry no store row, so nothing further was updated."
            } else {
                "\nStore row marked abandoned + removed."
            }
        );
        if dirty_override {response=crate::gates::override_tag("G-138",response);}
        if force && !branch_is_reachable {response=crate::gates::override_tag("G-139",response);}
        Ok(Self::success(response))
    }

    /// Get current worktree status
    pub async fn worktree_status(&self) -> Result<CallToolResult, McpError> {
        use crate::config::Config;
        use crate::store::open_worktree_store;
        use crate::worktree::GitOperations;

        let cas_root = self.cas_root.clone();
        let config = Config::load(&cas_root).map_err(|e| McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to load config: {e}")),
            data: None,
        })?;
        let wt_config = config.worktrees();

        let cwd = std::env::current_dir().unwrap_or_default();
        let git_context = GitOperations::get_context(&cwd).ok();

        let mut output = String::from("WORKTREE STATUS\n\n");

        // Current git context (caller's working directory)
        if let Some(ctx) = git_context {
            output.push_str(&format!("In worktree: {}\n", ctx.is_worktree));
            if let Some(branch) = ctx.branch {
                output.push_str(&format!("Current branch: {branch}\n"));
            }
            output.push('\n');
        }

        // System A — Cassy experimental worktrees (config-gated).
        // Explicitly labeled to avoid confusion with System B (factory isolation).
        output.push_str("System A (Cassy experimental worktrees):\n");
        output.push_str(&format!("  Enabled:        {}\n", wt_config.enabled));
        output.push_str(&format!("  Base path:      {}\n", wt_config.base_path));
        output.push_str(&format!("  Branch prefix:  {}\n", wt_config.branch_prefix));
        output.push_str(&format!("  Auto-merge:     {}\n", wt_config.auto_merge));
        output.push_str(&format!(
            "  Cleanup:        {}\n",
            wt_config.cleanup_on_close
        ));

        // Query worktree store for active worktrees
        let mut stored_branches: HashSet<String> = HashSet::new();
        let mut stored_paths: HashSet<PathBuf> = HashSet::new();
        let mut active_count = 0usize;
        let mut branch_names: Vec<String> = Vec::new();

        if let Ok(worktree_store) = open_worktree_store(&cas_root) {
            if let Ok(active_worktrees) = worktree_store.list_active() {
                active_count = active_worktrees.len();
                for wt in &active_worktrees {
                    stored_branches.insert(wt.branch.clone());
                    stored_paths.insert(wt.path.clone());
                    branch_names.push(wt.branch.clone());
                }
            }
        }

        // Live git reconcile — same Cassy-pattern rules as worktree_list (cas-d1a0).
        let factory_base = resolve_factory_worktree_base(&cas_root);
        let untracked = collect_untracked_git_worktrees(
            &cas_root,
            &factory_base,
            &stored_branches,
            &stored_paths,
        );
        let mut factory_entries: Vec<(String, PathBuf)> = Vec::new();
        let mut other_untracked: Vec<(String, PathBuf)> = Vec::new();
        for wt in untracked {
            if is_factory_style_worktree(&wt.path, &wt.branch, &cas_root, &factory_base) {
                factory_entries.push((wt.branch, wt.path));
            } else {
                other_untracked.push((wt.branch, wt.path));
            }
        }

        // System B summary — always shown so callers can see isolation state
        // regardless of the System A flag.
        output.push_str("\nSystem B (factory isolation worktrees):\n");
        let b_active = factory_entries.len();
        if b_active == 0 {
            output.push_str("  Active: none\n");
        } else {
            output.push_str(&format!("  Active: {b_active}\n"));
            for (branch, path) in &factory_entries {
                output.push_str(&format!("    {} ({})\n", branch, path.display()));
            }
        }

        // Untracked Cassy-pattern worktrees (e.g. epic/* outside factory base)
        // from sibling sessions — visible for management without a store row.
        if !other_untracked.is_empty() {
            output.push_str("\nUntracked Cassy-pattern worktrees:\n");
            for (branch, path) in &other_untracked {
                output.push_str(&format!("    {} ({})\n", branch, path.display()));
            }
        }

        // System A active worktrees (if any)
        if active_count > 0 {
            output.push_str(&format!(
                "\nSystem A tracked worktrees: {} ({})\n",
                active_count,
                branch_names.join(", ")
            ));
        }

        Ok(Self::success(output))
    }
}
