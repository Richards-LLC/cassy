use super::spawn_base::{
    EpicBasePublication, checkout_ref_for_spawn_base_observed, ensure_local_spawn_parent,
    epic_base_refresh_refusal, epic_has_no_task_deliveries, full_sha, lane_behind_trunk_notice,
    merge_parent_into_spawn_base, ref_exists, refuse_conflicting_divergence,
    refresh_epic_base_from_parent, short_sha, stale_legacy_slug_notice, stale_spawn_base_notice,
    worker_base_for_spawn, worker_base_mismatch_notice,
};
use super::*;

pub(super) fn validate_live_spawn_repo_root(
    repo_root: &std::path::Path,
    project_path: &std::path::Path,
) -> anyhow::Result<()> {
    use crate::worktree::GitOperations;

    let live_root = GitOperations::detect_repo_root(project_path).map_err(|error| {
        anyhow::anyhow!(
            "Repository is not available at spawn time: {error}. If git was initialized after \
             the factory started, restart the factory daemon before spawning isolated workers."
        )
    })?;
    if live_root != repo_root {
        anyhow::bail!(
            "Repository context changed after the factory daemon started (cached root: {}, \
             live root: {}). Restart the factory daemon so worker isolation uses the new repository.",
            repo_root.display(),
            live_root.display(),
        );
    }
    Ok(())
}

/// Resolve the current worker harness from the live on-disk `LlmConfig`.
///
/// Exists as a standalone function so unit tests can verify the on-disk
/// config-read path directly, without needing a full `FactoryApp`.
///
/// Falls back to `SupervisorCli::Claude` only when the config file is
/// *unparseable* (`Config::load` returns `Err`) or the persisted harness
/// string doesn't parse as a known `SupervisorCli` — degraded but not
/// broken. An *absent* config file is NOT degraded: `Config::load` returns
/// `Ok(Config::default())` for a missing file, so it flows through
/// `harness_for_role("worker")` like any other empty config and resolves to
/// the worker-only stock floor, `STOCK_WORKER_HARNESS` = `"codex"` (cas-fbac).
///
/// In production code the equivalent logic lives inside
/// `FactoryApp::sync_worker_config_from_live_settings`, which also
/// re-reads model and effort in the same config load.
#[cfg(test)]
pub(in crate::ui::factory::app::render_and_ops) fn resolve_live_worker_harness(cas_dir: &std::path::Path) -> cas_mux::SupervisorCli {
    use std::str::FromStr;
    Config::load(cas_dir)
        .ok()
        .map(|c| c.llm())
        .as_ref()
        .and_then(|llm| cas_mux::SupervisorCli::from_str(llm.harness_for_role("worker")).ok())
        .unwrap_or(cas_mux::SupervisorCli::Claude)
}

/// Human-readable provision receipt. Keep the session store implicit in this
/// line: `Worktree repository` is the Git venue, while the worker's `CAS_ROOT`
/// continues to be the spawning session's store.
pub(crate) fn spawn_provision_receipt(prep: &crate::ui::factory::app::WorkerSpawnPrep) -> String {
    match prep.worktree_info.as_ref() {
        Some(worktree) => {
            let checkout_base = worktree
                .base_ref
                .as_deref()
                .unwrap_or(&worktree.parent_branch);
            let checkout_sha = short_sha(&worktree.repo_root, checkout_base);
            format!(
                "Preparing worker filesystem and worktree. Worktree repository: {} (CAS_ROOT remains the factory session store). Spawn base: '{}' @ {} (merge-back parent '{}').",
                worktree.repo_root.display(),
                checkout_base,
                checkout_sha,
                worktree.parent_branch,
            )
        }
        None => "Preparing worker filesystem (no isolated worktree).".to_string(),
    }
}

/// Receipt emitted after slow provisioning has completed. Unlike the initial
/// provision receipt this can truthfully name the immutable snapshot and the
/// hardlink counts observed in the new worker target.
pub(crate) fn target_seed_receipt(
    result: &crate::ui::factory::app::WorkerSpawnResult,
) -> Option<String> {
    result.target_seed.as_ref().map(|stats| {
        format!(
            "Cargo target seed: snapshot='{}'; source_commit='{}'; age_secs={}; skipped_crates='{}'; hardlinked_files={}; hardlinked_bytes={}",
            stats.snapshot,
            stats.source_commit,
            stats.age_secs,
            if stats.skipped_crates.is_empty() {
                "none".to_string()
            } else {
                stats.skipped_crates.join(",")
            },
            stats.files,
            stats.bytes
        )
    })
}

/// cas-dc08 (N1): the registry a spawn's names are checked against, read from
/// the repository the provisioner will use. It reads Git and the stores, so
/// the daemon runs it on a blocking thread, never on its loop.
pub(crate) fn load_spawn_name_registry(
    cas_dir: &std::path::Path,
    project_path: &std::path::Path,
    task_id: Option<&str>,
) -> Result<crate::factory_isolation::WorkerNameRegistry, String> {
    // Not a repository (a `--no-worktrees` fleet): no branches to read.
    let session_repo = crate::worktree::GitOperations::detect_repo_root(project_path)
        .unwrap_or_else(|_| project_path.to_path_buf());
    let repo = spawn_worktree_repo_root(cas_dir, &session_repo, task_id)?;
    crate::factory_isolation::WorkerNameRegistry::load(cas_dir, &repo)
        .map_err(|error| format!("spawn refused: {error}. No worker was started."))
}

#[cfg(test)]
pub(super) fn cleanup_cancelled_spawn_worktree_with_manager(
    manager: Option<&mut WorktreeManager>,
    result: &mut WorkerSpawnResult,
) -> anyhow::Result<bool> {
    if !result.worktree_created {
        return Ok(false);
    }
    let Some(worktree) = result.worktree.take() else {
        return Ok(false);
    };
    let Some(manager) = manager else {
        anyhow::bail!(
            "spawn created worktree '{}' but no worktree manager is available for cleanup",
            worktree.path.display()
        );
    };

    manager.register_worktree(&result.worker_name, worktree);
    manager.remove_worker(&result.worker_name, false)?;
    Ok(true)
}

impl WorkerSpawnContext {
    pub(crate) fn resolve(mut self) -> anyhow::Result<WorkerSpawnPrep> {
        if let Some(id) = self.task_id.as_deref() {
            let task = open_task_store_cached(&self.cas_dir)?.get(id)?;
            crate::task_assignment::ensure_worker_staffing(&task).map_err(anyhow::Error::msg)?;
            crate::task_assignment::ensure_review_assignment(task.review_dispatch_id.as_deref(), None)
                .map_err(anyhow::Error::msg)?;
        }
        if self.isolate {
            if self.worktree_repo_root.is_none() {
                let config = Config::load(&self.cas_dir)?.worktrees();
                let manager = WorktreeManager::new(&self.project_path, WorktreeConfig {
                    enabled: true,
                    base_path: config.resolve_base_path(&self.project_path).to_string_lossy().into_owned(),
                    branch_prefix: "factory/".into(), auto_merge: false,
                    cleanup_on_close: false, promote_entries_on_merge: false,
                })?;
                self.worktree_repo_root = Some(manager.repo_root().to_path_buf());
                self.worktree_root = Some(manager.worktree_root());
            }

            match DirectorData::load_fast(&self.cas_dir) {
                Ok(data) => {
                    let focus = self.factory_session.as_deref()
                        .map(crate::ui::factory::app::preferred_epic_focus_from_session_metadata_named)
                        .unwrap_or_default();
                    if self.task_id.is_none() && let Some(id) = focus.epic_id.as_deref() {
                        let store = open_task_store_cached(&self.cas_dir)?;
                        match store.get(id) {
                            Ok(epic) if epic.is_terminal() => anyhow::bail!("spawn refused: pinned epic {id} is {}; no lane was republished", epic.status),
                            Err(_) => anyhow::bail!("spawn refused: pinned epic {id} no longer exists; no lane was republished"),
                            _ => {},
                        }
                    }
                    let state =
                        crate::ui::factory::app::resolve_epic_state_for_focus(&data, &focus);
                    self.current_epic_id = state.epic_id().map(str::to_string);
                    self.epic_branch =
                        crate::ui::factory::app::epic_branch_for_state(&data, &state);
                }
                Err(error) => {
                    tracing::warn!(%error, "failed to refresh spawn focus; using captured focus")
                }
            }
        }
        // Recheck off the UI loop: reports may arrive after a request was queued.
        if let Some(task) = self.task_id.as_deref().or(self.current_epic_id.as_deref()) {
            crate::epic_design_review::ensure_staffing_allowed(&self.cas_dir, task)?;
        }
        let worker_name = self.worker_name.clone();
        let task_id = self.task_id.as_deref();
        let isolate = self.isolate;
        let (worktree_info, base_warnings, base_provenance) = if isolate {
            if let Some(session_repo_root) = &self.worktree_repo_root {
                // Re-resolve the repository on every request. A daemon started
                // before `git init` may have latched an ancestor repository;
                // continuing with that stale root would create worker branches
                // in the wrong project. The verified-spawn lifecycle surfaces
                // this per-request failure to the supervisor.
                validate_live_spawn_repo_root(session_repo_root, &self.project_path)?;
                // Verify repo has commits before trying to create worktrees
                if !crate::worktree::GitOperations::new(session_repo_root.clone())
                    .has_commits()
                    .unwrap_or(false)
                {
                    crate::telemetry::track(
                        "factory_worker_spawn_result",
                        vec![("success", "false"), ("reason", "repo_has_no_commits")],
                    );
                    anyhow::bail!(
                        "Repository has no commits. Please make an initial commit before spawning workers."
                    );
                }

                let session_repo_root = session_repo_root.clone();
                let retargeted = settle_pinned_target(&self.cas_dir, &session_repo_root, task_id)
                    .map_err(anyhow::Error::msg)?;
                let task_base = task_id
                    .map(|tid| task_epic_base(&self.cas_dir, &session_repo_root, tid))
                    .unwrap_or(TaskBase::Unresolved);
                if let Some(epic) = task_base.epic()
                    && epic.work_target.is_none()
                    && (epic.branch.is_empty() || !epic.branch_exists)
                {
                    anyhow::bail!(
                        "spawn refused: task {} belongs to epic {} but the epic has no recorded WorkTarget or resolvable branch; refusing to recompute a title-derived base",
                        epic.task_id,
                        epic.epic_id,
                    );
                }
                let repo_root = resolve_spawn_worktree_repo(
                    &self.cas_dir,
                    &session_repo_root,
                    task_base.work_target(),
                )?;
                let cross_repo = repo_root != session_repo_root;
                let spawn_git = crate::worktree::GitOperations::new(repo_root.clone());
                let worktree_path = if cross_repo {
                    repo_root.join(".cas/worktrees").join(&worker_name)
                } else {
                    self.worktree_root
                        .as_ref()
                        .expect("worktree root snapshot")
                        .join(&worker_name)
                };
                let branch_name = format!("factory/{worker_name}");
                // Dynamic spawns must match startup spawns: never the
                // supervisor's incidental HEAD. cas-7587 (GH #122): precedence
                // is the pre-assigned task's epic branch first, pinned epic
                // focus second, trunk last.
                let configured_trunk = Config::configured_epic_base_branch(&repo_root)
                    .unwrap_or_else(|| spawn_git.detect_default_branch());
                // An epic's declared delivery target is authoritative for both
                // a no-epic child fallback and stale-base comparison. Falling
                // back to factory configuration keeps legacy/taskless spawns.
                let trunk = task_base
                    .target_branch()
                    .unwrap_or(&configured_trunk)
                    .to_string();
                let task_epic = task_base.epic().cloned();
                let (parent_branch, base_source) =
                    resolve_spawn_base(&task_base, self.epic_branch.as_deref(), &trunk);
                let mut notices: Vec<String> = retargeted.into_iter().collect();
                let mut merge_parent_ref: Option<String> = None;
                let recorded_epic = open_task_store_cached(&self.cas_dir)?.epic_for_branch(&parent_branch)?;
                let managed_epic = parent_branch.starts_with("epic/") && recorded_epic.is_some();
                if let Some(epic) = &recorded_epic
                    && epic.is_terminal()
                {
                    anyhow::bail!(
                        "spawn refused: epic {} is {}; no lane was republished",
                        epic.id,
                        epic.status
                    );
                }
                // Count the gap before a refresh below moves the lane.
                notices.extend(lane_behind_trunk_notice(
                    &repo_root,
                    &parent_branch,
                    &configured_trunk,
                    recorded_epic.is_some(),
                ));
                if managed_epic {
                    // Adopted self-target lanes and legacy target-less epics have
                    // no recorded parent to refresh. Publish their local tip as
                    // it is, even if it is an ancestor of the configured trunk.
                    let refresh_parent = recorded_epic
                        .as_ref()
                        .and_then(|epic| epic.deliverables.work_target.as_ref())
                        .map(|target| target.target_branch.trim())
                        .filter(|parent| !parent.is_empty() && *parent != parent_branch);
                    let observation = spawn_git.observe_epic_publication(&parent_branch, refresh_parent);
                    let existing_remote = matches!(observation.remote, Ok(Some(true)));
                    let lane_origin = recorded_epic.as_ref()
                        .and_then(|epic| epic.deliverables.epic_branch_origin.as_ref());
                    if !ref_exists(&repo_root, &parent_branch) && !existing_remote {
                        if let Err(error) = &observation.remote {
                            anyhow::bail!(
                                "EPIC BRANCH UNVERIFIED: '{parent_branch}' cannot be prepared because origin could not be verified: {error}; no lane was recreated"
                            );
                        }
                        anyhow::bail!(
                            "{}", crate::worktree::GitOperations::missing_epic_branch_message(
                                &parent_branch, lane_origin, observation.previous_remote,
                            )
                        );
                    }
                    // Reconcile a verified existing epic once before preparing from
                    // its parent, so a stale local copy cannot omit origin's work.
                    let preserve = if existing_remote {
                        let readiness = spawn_git
                            .ensure_epic_published_observed(&parent_branch, refresh_parent, &observation, lane_origin)
                            .map_err(|error| anyhow::anyhow!("{}", epic_base_refresh_refusal(&error)))?;
                        if let Some(notice) = readiness.notice {
                            notices.push(notice);
                        }
                        !readiness.can_refresh_parent
                    } else {
                        false
                    };
                    if let Some(parent) = refresh_parent {
                        if let Some(parent_ref) = spawn_git
                            .shared_parent_ref(parent)
                            .map_err(|error| anyhow::anyhow!("{}", epic_base_refresh_refusal(&error)))?
                        {
                            merge_parent_ref = Some(parent_ref.clone());
                            if preserve {
                                // Remote divergence forbids moving either side, but local
                                // ancestry validation still uses the fetched/cached parent.
                                let ahead = spawn_git.commits_behind(&parent_ref, &parent_branch)?;
                                let behind = spawn_git.commits_behind(&parent_branch, &parent_ref)?;
                                if ahead > 0 && behind > 0 {
                                    refuse_conflicting_divergence(&repo_root, &parent_branch, &parent_ref)
                                        .map_err(|error| anyhow::anyhow!("{}", epic_base_refresh_refusal(&error)))?;
                                }
                            } else {
                                let publication = if existing_remote {
                                    EpicBasePublication::Published
                                } else if matches!(observation.remote, Ok(None) | Ok(Some(false))) && !observation.previous_remote {
                                    EpicBasePublication::Unpublished
                                } else {
                                    EpicBasePublication::Unverified
                                };
                                if let Some(notice) = refresh_epic_base_from_parent(
                                    &repo_root,
                                    &parent_branch,
                                    &parent,
                                    &parent_ref,
                                    publication,
                                    || epic_has_no_task_deliveries(&self.cas_dir, recorded_epic.as_ref().expect("managed epic"))
                                        .map_err(|error| error.to_string()),
                                )
                                .map_err(|error| anyhow::anyhow!("{}", epic_base_refresh_refusal(&error)))?
                                {
                                    notices.push(notice);
                                }
                            }
                        } else {
                            notices.push(format!("EPIC BASE REFRESH SKIPPED: '{parent_branch}' recorded parent '{parent}' has no resolvable local or cached origin ref; using the existing epic tip unchanged."));
                        }
                    }
                    if !existing_remote {
                        match spawn_git.ensure_epic_published_observed(
                            &parent_branch,
                            refresh_parent,
                            &observation,
                            lane_origin,
                        ) {
                            Ok(readiness) => {
                                if let Some(notice) = readiness.notice {
                                    notices.push(notice);
                                }
                            }
                            Err(error) => notices.push(format!(
                                "EPIC BRANCH UNVERIFIED: '{parent_branch}' ({}); {error}",
                                full_sha(&repo_root, &parent_branch).unwrap_or_else(|| "missing".into())
                            )),
                        }
                    }
                } else if let Some(notice) = ensure_local_spawn_parent(&repo_root, &parent_branch)
                    .map_err(|error| anyhow::anyhow!("{error}"))?
                {
                    notices.push(notice);
                }
                let (mut base_ref, freshness_notice, mut checkout_ref) =
                    checkout_ref_for_spawn_base_observed(&repo_root, &parent_branch, &base_source, !managed_epic)
                        .map_err(anyhow::Error::msg)?;
                if let Some(notice) = freshness_notice {
                    notices.push(notice);
                }
                // A base behind its recorded parent that merges cleanly is cut
                // from the merge, so the worker starts current.
                if let Some(parent_ref) = &merge_parent_ref
                    && let Some((notice, merged)) = merge_parent_into_spawn_base(
                        &repo_root,
                        base_ref.as_deref().unwrap_or(&parent_branch),
                        parent_ref,
                    )
                {
                    notices.push(notice);
                    if let Some(commit) = merged {
                        base_ref = Some(commit);
                        checkout_ref = format!("{checkout_ref} + {parent_ref}");
                    }
                }
                // `parent_branch` remains the local merge-back target, but a
                // refreshed spawn is actually cut from `base_ref`. Warnings
                // must assess that effective checkout ref or they contradict
                // the successful origin-based refresh they just announced.
                let effective_base = base_ref.as_deref().unwrap_or(&parent_branch);
                let mut provenance = spawn_base_provenance_notice(
                    &parent_branch,
                    &base_source,
                    self.epic_branch.as_deref(),
                );
                let checkout_sha = short_sha(&repo_root, effective_base);
                provenance.push_str(&format!(
                    " CHECKOUT BASE: '{checkout_ref}' @ {checkout_sha}."
                ));
                if base_diverges_from_focus(
                    &parent_branch,
                    &base_source,
                    self.epic_branch.as_deref(),
                ) {
                    notices.push(provenance.clone());
                }
                // The base must contain the epic it is meant to serve — the
                // task's epic when that decided the base, otherwise the focus.
                let epic_to_contain = match &base_source {
                    SpawnBaseSource::TaskEpic { .. } => {
                        task_epic.as_ref().map(|t| t.branch.clone())
                    }
                    SpawnBaseSource::WorkTarget { .. } => None,
                    _ => self.epic_branch.clone(),
                };
                if let Some(notice) = epic_to_contain.as_deref().and_then(|epic_branch| {
                    worker_base_mismatch_notice(&repo_root, effective_base, epic_branch)
                }) {
                    notices.push(notice);
                }
                // cas-7587: a task whose epic branch does not exist locally
                // still lands on the focus base — say so instead of letting it
                // look like the task's epic was honoured.
                if !matches!(base_source, SpawnBaseSource::WorkTarget { .. })
                    && let Some(unresolved) = task_epic.as_ref().filter(|t| !t.branch_exists)
                {
                    notices.push(format!(
                        "SPAWN BASE FALLBACK: task {} belongs to epic {} whose branch '{}' does \
                         not exist in this repository; the worker was cut from '{parent_branch}' \
                         instead. Create the epic branch (or fix the epic's branch field) before \
                         relying on this worker's base.",
                        unresolved.task_id, unresolved.epic_id, unresolved.branch
                    ));
                }
                if let Some(notice) =
                    stale_legacy_slug_notice(task_epic.as_ref(), &parent_branch, &base_source)
                {
                    notices.push(notice);
                }
                // cas-ecf7 (GH #118): the base ref is resolved live, but the
                // branch it names can be far behind trunk. Surface that at
                // spawn time instead of leaving it to whoever happens to read
                // `behind:` in worker_status.
                if let Some(notice) =
                    stale_spawn_base_notice(&repo_root, effective_base, &trunk)
                {
                    notices.push(notice);
                }
                (
                    Some(WorktreePrep {
                        worktree_path,
                        branch_name,
                        parent_branch,
                        base_ref,
                        repo_root,
                        cas_dir: self.cas_dir.clone(),
                    }),
                    notices,
                    Some(provenance),
                )
            } else {
                anyhow::bail!(
                    "Worker isolation requested but worktrees are not enabled. \
                     Start the factory with --worktrees to enable isolation."
                );
            }
        } else {
            (None, Vec::new(), None)
        };

        Ok(WorkerSpawnPrep {
            worker_name,
            worktree_info,
            warnings: base_warnings,
            base_provenance,
        })
    }
}

impl FactoryApp {
    /// Re-read the live `LlmConfig` from disk and update the mux's worker CLI,
    /// model, and effort before a dynamic spawn.
    ///
    /// This ensures that `cas config set llm.worker.harness codex` is picked up
    /// on the **next** `spawn_workers` call without restarting the daemon
    /// (cas-9bc6 fix: the harness was previously cached at daemon boot).
    ///
    /// Also updates `self.worker_cli` on `FactoryApp` so the per-worker intro
    /// prompt (`queue_codex_worker_intro_prompt`) uses the correct harness.
    ///
    /// On I/O or parse failure the existing cached values are retained —
    /// degraded but not broken.
    fn sync_worker_config_from_live_settings(&mut self) {
        use std::str::FromStr;

        let config = match Config::load(self.cas_dir()) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(
                    "failed to re-read live config before spawn; \
                     cached worker harness retained: {}",
                    e
                );
                return;
            }
        };
        let llm = config.llm();

        // Harness — the field that was previously cached and never refreshed.
        let live_cli = cas_mux::SupervisorCli::from_str(llm.harness_for_role("worker"))
            .unwrap_or(cas_mux::SupervisorCli::Claude);
        // Keep FactoryApp's own field in sync so queue_codex_worker_intro_prompt
        // and generate_prompt pick up the updated harness as well.
        self.worker_cli = live_cli;

        // Re-read model and effort for consistency; these were already correct
        // at startup but can drift if config changes mid-session.
        let worker_model = llm.model_for_role("worker").map(ToOwned::to_owned);
        let worker_effort = llm
            .reasoning_effort_for_role("worker")
            .and_then(|effort| effort.parse::<cas_mux::Effort>().ok());
        self.mux.set_default_worker_spec(cas_mux::WorkerSpec {
            name: None,
            cli: live_cli,
            model: worker_model,
            effort: worker_effort,
            config_dir: None,
            requester_config_dir: None,
            requester_secure_storage_dir: None,
            ..Default::default()
        });
    }

    /// Crash handling drops the live roster entry but retains the pane's last
    /// output. Once cleanup has released the name, discard only that exited
    /// worker pane before launching its replacement. Live/non-worker panes
    /// keep the mux's duplicate-name refusal.
    fn remove_exited_worker_pane(&mut self, name: &str) -> anyhow::Result<()> {
        if self.mux.get(name).is_some_and(|pane| {
            *pane.kind() == cas_mux::PaneKind::Worker && pane.has_exited()
        }) {
            self.mux.remove_worker(name)?;
        }
        Ok(())
    }

    /// Add a new worker at runtime (synchronous - blocks during worktree creation).
    ///
    /// Creates a worktree (if isolate is true and worktrees enabled) and spawns a Claude instance.
    /// For non-blocking spawning, use `prepare_worker_spawn` + `finish_worker_spawn`.
    pub fn spawn_worker(&mut self, name: Option<&str>, isolate: bool) -> anyhow::Result<String> {
        let prep = self.prepare_worker_spawn(name, isolate, None)?;
        let result = match prep.run() {
            Ok(result) => result,
            Err(e) => {
                crate::telemetry::track(
                    "factory_worker_spawn_result",
                    vec![("success", "false"), ("reason", "worktree_prepare_failed")],
                );
                return Err(e);
            }
        };
        self.finish_worker_spawn(result, None, None, None)
    }

    /// Phase 1: Prepare spawn data (fast, runs on main thread).
    ///
    /// Resolves the worker name, computes paths, and returns a `WorkerSpawnPrep`
    /// that can be sent to a background thread for the slow git operations.
    ///
    /// When `isolate` is true and worktrees are configured, each worker gets its
    /// own git worktree and branch. When false, workers share the main working directory.
    ///
    /// `task_id` is the task the spawn was requested for (`spawn_workers
    /// task_id=...`). cas-7587 (GH #122): when present, the worktree base is
    /// resolved from *that task's* epic branch, not from the session's pinned
    /// epic focus — the two can name different epics, and the task is right.
    /// Capture only in-memory spawn state. All store, config and Git work is
    /// resolved by the cancellable provisioner, never on the daemon loop.
    pub(crate) fn snapshot_worker_spawn(
        &self,
        name: Option<&str>,
        isolate: bool,
        task_id: Option<&str>,
        names: crate::factory_isolation::WorkerNameRegistry,
    ) -> anyhow::Result<WorkerSpawnContext> {
        self.snapshot_worker_spawn_with(name, isolate, task_id, names, &mut crate::orchestration::names::generate)
    }

    /// cas-dc08 (N1): `names` is the registry read off the loop; a supplied
    /// name that would share a registered worker's or a factory branch's
    /// namespace is refused, and a generated one is redrawn.
    pub(crate) fn snapshot_worker_spawn_with(
        &self,
        name: Option<&str>,
        isolate: bool,
        task_id: Option<&str>,
        mut names: crate::factory_isolation::WorkerNameRegistry,
        next_name: &mut dyn FnMut() -> String,
    ) -> anyhow::Result<WorkerSpawnContext> {
        let spawn_type = if name.is_some() { "named" } else { "anonymous" };
        crate::telemetry::track(
            "factory_worker_spawn_requested",
            vec![
                ("spawn_type", spawn_type),
                ("worktrees_enabled", bool_prop(self.worktrees_enabled())),
                ("isolate", bool_prop(isolate)),
            ],
        );
        names.workers.extend(self.worker_names.iter().chain(self.crash_cleanups_pending.keys()).cloned());
        let worker_name = match name {
            Some(name) => {
                if let Some(overlap) = names.overlap(name) {
                    crate::telemetry::track(
                        "factory_worker_spawn_result",
                        vec![("success", "false"), ("reason", "worker_name_overlaps")],
                    );
                    anyhow::bail!("spawn refused: {overlap} No worker was started.");
                }
                name.to_string()
            }
            None => {
                let existing: std::collections::HashSet<&str> = self
                    .worker_names
                    .iter()
                    .chain(self.crash_cleanups_pending.keys())
                    .map(String::as_str)
                    .collect();
                // A finite bound also handles a broken name source.
                (0..100)
                    .map(|_| next_name())
                    .find(|candidate| {
                        !existing.contains(candidate.as_str())
                            && !names.refs.contains_key(candidate)
                            && names.overlap(candidate).is_none()
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!("spawn refused: no fresh worker name after 100 attempts. No worker was started.")
                    })?
            }
        };
        if self.worker_names.contains(&worker_name) {
            crate::telemetry::track(
                "factory_worker_spawn_result",
                vec![("success", "false"), ("reason", "worker_exists")],
            );
            anyhow::bail!("Worker '{worker_name}' already exists");
        }
        if self.crash_cleanup_pending(&worker_name) {
            anyhow::bail!(
                "Worker '{worker_name}' is still being cleaned up after its exit; retry once its reap and worktree check finish"
            );
        }
        Ok(WorkerSpawnContext {
            worker_name,
            spawn_type: spawn_type.into(),
            isolate,
            task_id: task_id.map(str::to_string),
            project_path: self.project_path().to_path_buf(),
            cas_dir: self.cas_dir.clone(),
            worktree_repo_root: self
                .worktree_manager
                .as_ref()
                .map(|m| m.repo_root().to_path_buf()),
            worktree_root: self.worktree_manager.as_ref().map(|m| m.worktree_root()),
            epic_branch: self.epic_branch.clone(),
            current_epic_id: self.current_epic_id.clone(),
            factory_session: self
                .factory_session
                .clone()
                .or_else(|| std::env::var("CAS_FACTORY_SESSION").ok()),
        })
    }

    pub fn prepare_worker_spawn(
        &mut self,
        name: Option<&str>,
        isolate: bool,
        task_id: Option<&str>,
    ) -> anyhow::Result<WorkerSpawnPrep> {
        let names = load_spawn_name_registry(&self.cas_dir, self.project_path(), task_id)
            .map_err(anyhow::Error::msg)?;
        let prep = self
            .snapshot_worker_spawn(name, isolate, task_id, names)?
            .resolve()?;
        crate::telemetry::track(
            "factory_worker_spawn_prepared",
            vec![
                (
                    "spawn_type",
                    if name.is_some() { "named" } else { "anonymous" },
                ),
                ("worktrees_enabled", bool_prop(prep.worktree_info.is_some())),
            ],
        );
        for notice in &prep.warnings {
            self.set_error(notice.clone());
        }
        Ok(prep)
    }

    /// Phase 3: Finish spawn on main thread (fast - adds pane to mux, updates tracking).
    ///
    /// `teams` provides per-worker Agent Teams CLI flags. When `Some`, the spawned
    /// agent will bootstrap with native Teams inbox polling. The daemon builds this
    /// from `TeamsManager::spawn_config_for()` for each worker individually.
    pub fn finish_worker_spawn(
        &mut self,
        result: WorkerSpawnResult,
        teams: Option<cas_mux::TeamsSpawnConfig>,
        spec: Option<cas_mux::WorkerSpec>,
        task_id: Option<String>,
    ) -> anyhow::Result<String> {
        #[cfg(unix)]
        let slot = result
            .worktree
            .as_ref()
            .map(|worktree| (worktree.path.clone(), result.worker_name.clone()));
        let launch = self.launch_provisioned_worker(result, teams, spec, task_id);
        #[cfg(unix)]
        if launch.is_err()
            && let Some((path, name)) = slot
            && !self.mux.get(&name).is_some_and(|pane| !pane.has_exited())
            && let Err(error) = crate::factory_target_cache::owner::release_unlaunched_slot(&path)
        {
            tracing::warn!(path = %path.display(), %error, "could not release unlaunched build slot");
        }
        launch
    }

    fn launch_provisioned_worker(
        &mut self,
        result: WorkerSpawnResult,
        teams: Option<cas_mux::TeamsSpawnConfig>,
        spec: Option<cas_mux::WorkerSpec>,
        task_id: Option<String>,
    ) -> anyhow::Result<String> {
        // cas-9bc6: re-read live LlmConfig so harness/model/effort changes made
        // via `cas config set` after daemon boot are reflected in this spawn.
        self.sync_worker_config_from_live_settings();

        let worker_name = result.worker_name;
        let cwd = result.cwd;
        let cas_root = result.cas_root;

        // Validate the effective post-cascade spec immediately before the
        // PTY launch. Queue producers validate their resolved payloads, but a
        // dynamic config reload or a legacy queue row can still supply a
        // different default at this boundary. Borrowing the spec here keeps
        // explicit triples immutable while making this the final fail-closed
        // gate before `Mux::add_worker` starts a process.
        let effective_spec = self.mux.effective_worker_spec(&worker_name, spec.clone());
        cas_factory::validate_explicit(
            &effective_spec,
            &cas_factory::CapabilitySnapshot::default(),
        )
        .map_err(|error| anyhow::anyhow!("Failed to validate worker routing spec: {error}"))?;

        // STEP 3 (cas-5232): Capture expected branch before worktree is consumed.
        let mut expected_branch: Option<String> = result.worktree.as_ref().map(|wt| wt.branch.clone());

        // cas-30c6: PRE-harness binding gate — fail closed.
        //
        // The post-spawn assertion below used to be the only check, and it runs
        // after `mux.add_worker` has already started the PTY, so it can do
        // nothing but log: by then the harness is live on the wrong repository
        // and will accept a task there (spawn request 1031). Prove the binding
        // BEFORE the process exists so a misbound spawn simply fails; the
        // daemon's existing failure path releases the early task pre-assign and
        // reports the refusal to the supervisor.
        if let Some(ref expected) = expected_branch {
            if let Err(e) = crate::factory_isolation::verify_worker_worktree_binding(
                &worker_name,
                &cwd,
                Some(expected),
            ) {
                crate::telemetry::track(
                    "factory_worker_spawn_result",
                    vec![("success", "false"), ("reason", "worktree_binding_failed")],
                );
                tracing::error!(
                    worker = %worker_name,
                    cwd = %cwd.display(),
                    expected_branch = %expected,
                    error = %e,
                    "ISOLATION BUG pre-spawn: refusing to start a harness that is not bound \
                     to its own worktree"
                );
                return Err(e);
            }
        }

        // The first isolated spawn can follow git init in a session that
        // originally had no worktree manager. Retain it for recycle/cleanup.
        if self.worktree_manager.is_none() && let Some(wt) = result.worktree.as_ref() {
            self.worktree_manager = Some(WorktreeManager::new(self.project_path(), WorktreeConfig {
                enabled: true,
                base_path: wt.path.parent().unwrap().to_string_lossy().into_owned(),
                branch_prefix: "factory/".into(), auto_merge: false,
                cleanup_on_close: false, promote_entries_on_merge: false,
            })?);
        }
        // Register the worktree with the manager if applicable
        if let (Some(manager), Some(wt)) = (&mut self.worktree_manager, result.worktree) {
            manager.register_worktree(&worker_name, wt);
        }

        tracing::info!("Adding worker pane: {} in {:?}", worker_name, cwd);

        // Capture effective CLI before spec is moved into add_worker.
        // Explicit spec overrides session default so the intro prompt matches the actual harness.
        let effective_cli = effective_spec.cli;

        let queue_head = self.factory_session().and_then(|session| {
            cas_store::worker_task_queue_store::SqliteWorkerTaskQueueStore::open(self.cas_dir())
                .and_then(|queues| queues.get(session, &worker_name)).ok()
                .filter(|queue| queue.revision > 0)
                .map(|queue| queue.current_task)
        });
        let queued_spawn = queue_head.is_some();
        let task_id = queue_head.unwrap_or(task_id);
        // Bind before launch so the first turn can carry the actual assignment.
        // Store reads stay here; mux/pty only receive the composed text.
        let review = if let Some(id) = task_id.as_deref().filter(|_| !queued_spawn) {
            match assign_task_to_new_worker_with_review(self.cas_dir(), id, &worker_name) {
                Ok(review) => Ok(review),
                Err(error) if crate::gates::codes_in(&error).contains(&"G-172") => anyhow::bail!("{error}"),
                Err(error) => Err(error),
            }
        } else { Ok(None) };
        // cas-0299: an isolated worker spawned onto a task with a parked or
        // declined delivery starts on that delivery, as transfer adopt_branch
        // would. A refusal keeps the fresh branch, notes why on the task and has
        // the worker block with that reason.
        let adoption = match (&review, task_id.as_deref(), &expected_branch) {
            (Ok(_), Some(id), Some(_)) if !queued_spawn => adopt_delivery_at_spawn(
                self.cas_dir(), id, &worker_name, &cwd, &self.supervisor_name,
            ),
            _ => None,
        };
        let adoption_brief = adoption.as_ref().map(|adoption| match adoption {
            Ok(Adoption::Adopted(adopted)) => {
                expected_branch = Some(adopted.branch.clone());
                format!(
                    "\n\nDelivery adopted: your worktree is on {} at {}, this task's latest delivery. Build on it.",
                    adopted.branch, adopted.tip,
                )
            }
            Ok(Adoption::Landed { target, delivery }) => format!(
                "\n\nDelivery already landed: {delivery} is in {target}, so there is nothing to adopt. \
                 Check the task against {target} instead of redoing the delivery."
            ),
            Err(reason) => refusal_brief(reason),
        });
        // The spawn's outcome, as the supervisor sees it.
        if let (Some(adoption), Some(session)) = (&adoption, self.factory_session()) {
            let notice = match adoption {
                Ok(Adoption::Adopted(adopted)) => format!("DELIVERY ADOPTED: {} at {}", adopted.branch, adopted.tip),
                Ok(Adoption::Landed { target, delivery }) => format!("DELIVERY ALREADY LANDED on {target} at {delivery}: nothing adopted"),
                Err(reason) if replay_conflict(reason) => format!(
                    "DELIVERY ADOPTION REFUSED: {reason}; the worker was told to merge it by hand and ask you for rebind_branch"
                ),
                Err(reason) => format!("DELIVERY ADOPTION REFUSED: {reason}; the worker was told to block"),
            };
            if let Err(error) = crate::ui::factory::daemon::runtime::queue_and_events::enqueue_spawn_warning_notice(
                self.cas_dir(), &self.supervisor_name, session, None, &worker_name, &notice,
            ) {
                tracing::warn!(%error, %worker_name, "{notice}");
            }
        }
        let startup = task_id.as_deref().and_then(|id| {
            // Ordered spawns retain their queue selector's ownership. The
            // startup instruction authorizes a normal gated start of its head;
            // registration repair may already have started it by that turn.
            let review = review.as_ref().ok()?;
            let store = open_task_store_cached(self.cas_dir()).ok()?;
            let task = store.get(id).ok()?;
            if queued_spawn && (task.assignee.as_deref().is_some_and(|owner| owner != worker_name)
                || (task.status == cas_types::TaskStatus::Open
                    && !store.list_ready().ok()?.iter().any(|ready| ready.id == id))) {
                return None;
            }
            if !matches!(task.status, cas_types::TaskStatus::Open | cas_types::TaskStatus::InProgress) {
                return None;
            }
            let mut prompt = crate::ui::factory::daemon::runtime::queue_and_events::worker_spawn_prompt(
                self.cas_dir(), &worker_name, id, &task.title, effective_cli, review.as_deref(),
            );
            if let Some(brief) = &adoption_brief {
                prompt.push_str(brief);
            }
            if let Some(instruction) = crate::worktree::node_modules_setup_instruction(&cwd) {
                prompt.push_str(&format!("\n\n{instruction}"));
            }
            Some(prompt)
        });
        self.remove_exited_worker_pane(&worker_name)?;
        let reset_tools = self.worker_readiness_reset(&worker_name, effective_cli);
        let handoff = startup_handoff(effective_cli);
        // A Codex worker launches without the actionable prompt; its assignment is
        // enqueued below and the readiness-gated queue delivers it (GH #2128).
        self.mux.set_worker_startup_prompt(&worker_name, startup.clone().filter(|_| handoff == StartupHandoff::LaunchArgument));

        if let Err(e) = self.mux.add_worker_with_pre_spawn(
            &worker_name,
            cwd.clone(),
            cas_root.as_ref(),
            &self.supervisor_name,
            teams.as_ref(),
            spec, // cas-4cae: per-spawn spec override from SpawnWorkers protocol
            reset_tools,
        ) {
            crate::telemetry::track(
                "factory_worker_spawn_result",
                vec![("success", "false"), ("reason", "mux_add_worker_failed")],
            );
            // No process took this assignment: a later launch of this name
            // must not inherit the prompt, and the task must not stay held.
            self.mux.set_worker_startup_prompt(&worker_name, None);
            if let (false, Some(id)) = (queued_spawn, task_id.as_deref()) {
                release_preassign_if_bound(self.cas_dir(), id, &worker_name);
            }
            return Err(e.into());
        }
        self.track_worker_process_group(&worker_name);
        self.release_predecessor_assignment_keys(&worker_name);

        // STEP 3 (cas-5232): Post-spawn branch assertion — now the SECOND belt.
        // The cas-30c6 gate above already refused a misbound spawn before the
        // PTY existed; this remains to catch drift between that gate and the
        // running process (concurrent FS changes, git state drift). It still
        // only logs: the process is live by this point, and unwinding here
        // would orphan it.
        if let Some(ref expected) = expected_branch {
            if let Err(e) =
                crate::ui::factory::app::verify_isolated_worker_branch(&worker_name, &cwd, expected)
            {
                tracing::error!(
                    worker = %worker_name,
                    cwd = %cwd.display(),
                    expected_branch = %expected,
                    error = %e,
                    "ISOLATION BUG post-spawn: worker cwd not on expected branch — \
                     see EPIC cas-073f. Worker is running but may commit to wrong ref."
                );
                // Do NOT return Err here — the PTY process is already running and
                // returning would leave the worker pane without being tracked.
            }
        }

        // Track the worker name
        self.worker_names.push(worker_name.clone());

        if let (Some(prompt), Some(id), Some(session)) =
            (startup.as_deref(), task_id.as_deref(), self.factory_session())
        {
            // The PTY launch handed off this exact initial argument. This is
            // transport evidence only, never a claim that the model acted.
            let receipt = crate::task_assignment::enqueue_spawn_message(
                self.cas_dir(), session, &worker_name, id, prompt,
            ).and_then(|row| {
                if handoff == StartupHandoff::GatedQueue {
                    return Ok(());
                }
                let queue = crate::store::open_prompt_queue_store(self.cas_dir())?;
                queue.record_recipient_transport_delivered(row, &worker_name)?;
                queue.mark_transport_delivered(row)?;
                Ok(())
            });
            if let Err(error) = receipt {
                tracing::warn!(%error, %worker_name, "startup handoff receipt failed; registration will repair assignment");
            }
            self.note_assignment_briefed(id, &worker_name);
        } else {
            crate::ui::factory::app::queue_codex_worker_intro_prompt(
                self.cas_dir(), &worker_name, effective_cli,
            );
        }

        // Update event detector so it recognizes this worker's events
        self.event_detector.add_worker(worker_name.clone());

        // Update pane grid for navigation
        self.pane_grid = PaneGrid::new(&self.worker_names, &self.supervisor_name, self.is_tabbed);
        self.sync_worker_pane_branch_titles();

        // Sync pane sizes to accommodate new worker
        let _ = self.sync_pane_sizes();

        let workers_active = self.worker_names.len().to_string();
        crate::telemetry::track(
            "factory_worker_spawn_result",
            vec![("success", "true"), ("workers_active", &workers_active)],
        );

        tracing::info!("spawn_worker completed: {}", worker_name);
        Ok(worker_name)
    }

    fn release_predecessor_assignment_keys(&self, worker: &str) {
        let Some(session) = self.factory_session() else { return };
        if let Err(error) = crate::task_assignment::release_received_assignment_keys(self.cas_dir(), session, worker) {
            tracing::warn!(%error, worker, "a same-name predecessor's assignment row may swallow this worker's assignment");
        }
    }

    /// Resolve the same relaunch directory before recycle stops the old pane.
    fn worker_respawn_cwd(&mut self, name: &str) -> anyhow::Result<PathBuf> {
        // Check if worktree exists. If it has to be created, use the same base
        // selection as normal worker spawn.
        let cwd = if let Some(manager) = &mut self.worktree_manager {
            let worker_base = worker_base_for_spawn(self.epic_branch.as_deref(), manager);
            let worktree = match manager.ensure_worker_worktree_from(name, &worker_base) {
                Ok(worktree) => worktree,
                Err(e) => {
                    crate::telemetry::track(
                        "factory_worker_respawn_result",
                        vec![("success", "false"), ("reason", "ensure_worktree_failed")],
                    );
                    return Err(e.into());
                }
            };
            worktree.path.clone()
        } else {
            // Daemon cwd need not be the project root. Shared-directory
            // workers still require explicit Cassy MCP isolation.
            self.project_path().to_path_buf()
        };

        anyhow::ensure!(
            cwd.is_dir(),
            "Worker launch directory is unavailable: {}",
            cwd.display()
        );
        Ok(cwd)
    }

    /// Refuse known backend launch failures while the old worker still runs.
    /// OS/process failures can still race the later spawn; this checks the
    /// actual workspace trust and isolation configuration, not only routing.
    pub(crate) fn preflight_worker_recycle(
        &mut self,
        name: &str,
        teams: Option<&cas_mux::TeamsSpawnConfig>,
        spec: &cas_mux::WorkerSpec,
    ) -> anyhow::Result<PathBuf> {
        let cwd = self.worker_respawn_cwd(name)?;
        let config_dir = spec
            .config_dir
            .as_deref()
            .or(spec.requester_config_dir.as_deref());
        spec.cli.backend().prepare_workdir(&cwd, config_dir)?;
        let source = if spec.config_dir.is_some() {
            Some("explicit")
        } else if spec.requester_config_dir.is_some() || spec.requester_secure_storage_dir.is_some()
        {
            Some("supervisor")
        } else {
            None
        };
        let secure_storage = if spec.config_dir.is_some() {
            None
        } else if spec.requester_config_dir.is_some() || spec.requester_secure_storage_dir.is_some()
        {
            Some(spec.requester_secure_storage_dir.as_deref())
        } else {
            None
        };
        let effort = spec
            .effort
            .map(|effort| spec.cli.backend().effort_arg(effort).to_string());
        let config = cas_mux::Pane::build_worker_config(
            name,
            cwd.clone(),
            Some(&self.cas_dir),
            &self.supervisor_name,
            self.supervisor_cli,
            spec.cli,
            spec.model.as_deref(),
            effort.as_deref(),
            config_dir,
            source,
            secure_storage,
            teams,
            Some(self.mux.worker_count()),
        );
        if let Some((_, reason)) = config
            .env
            .iter()
            .find(|(key, _)| key == "CAS_FACTORY_WORKER_LAUNCH_ERROR")
        {
            anyhow::bail!("{reason}");
        }
        Ok(cwd)
    }

    /// Respawn a crashed worker
    ///
    /// Re-creates a worker with the same name, reusing its existing worktree if available.
    pub fn respawn_worker(
        &mut self,
        name: &str,
        teams: Option<cas_mux::TeamsSpawnConfig>,
    ) -> anyhow::Result<()> {
        self.respawn_worker_with_spec(name, teams, None)
    }

    /// A launching worker has listed no tools yet; its predecessor's record (a recycle's
    /// old server may still be alive) must not release its first wake (GH #2128).
    fn worker_readiness_reset<'worker>(&self, worker: &'worker str, cli: cas_mux::SupervisorCli)
        -> impl FnOnce(Option<&str>) -> std::io::Result<()> + use<'worker>
    {
        let root = self.cas_dir().to_path_buf();
        let factory_session = self.factory_session().map(str::to_owned);
        move |launch_id| {
            let Some(session) = factory_session.as_deref() else { return Ok(()) };
            if matches!(cli, cas_mux::SupervisorCli::Codex | cas_mux::SupervisorCli::Claude) {
                let launch_id = launch_id.ok_or_else(|| std::io::Error::other("worker has no launch session ID"))?;
                crate::factory_tools_ready::await_launch_listing(&root, session, worker, launch_id)
            } else {
                crate::factory_tools_ready::await_listing(&root, session, worker);
                Ok(())
            }
        }
    }

    /// Respawn a worker, optionally overriding the daemon's default recipe.
    /// The optional spec is used by in-place recycling to retain the worker's
    /// provider, model, effort, and account directory.
    pub fn respawn_worker_with_spec(
        &mut self,
        name: &str,
        teams: Option<cas_mux::TeamsSpawnConfig>,
        requested_spec: Option<cas_mux::WorkerSpec>,
    ) -> anyhow::Result<()> {
        // cas-9bc6: re-read live LlmConfig so harness/model/effort changes made
        // via `cas config set` after daemon boot are reflected in this respawn.
        self.sync_worker_config_from_live_settings();

        // Respawn has no resolver call of its own: it reuses the Mux's
        // effective per-worker/default spec after the live config sync. Keep
        // the same shared validator on this recovery path before any worktree
        // or PTY launch occurs.
        let effective_spec = requested_spec
            .clone()
            .unwrap_or_else(|| self.mux.effective_worker_spec(name, None));
        cas_factory::validate_explicit(
            &effective_spec,
            &cas_factory::CapabilitySnapshot::default(),
        )
        .map_err(|error| anyhow::anyhow!("Failed to validate worker routing spec: {error}"))?;

        crate::telemetry::track(
            "factory_worker_respawn_requested",
            vec![("worktrees_enabled", bool_prop(self.worktrees_enabled()))],
        );

        // cas-58a3 review H1: a crashed worker's late cleanup would act on the
        // respawn's scope and worktree.
        if self.crash_cleanup_pending(name) {
            anyhow::bail!(
                "Worker '{name}' is still being cleaned up after its exit; retry once its reap and worktree check finish"
            );
        }

        // Check if worker is already active
        if self.worker_names.contains(&name.to_string()) {
            crate::telemetry::track(
                "factory_worker_respawn_result",
                vec![("success", "false"), ("reason", "already_active")],
            );
            anyhow::bail!("Worker '{name}' is already active");
        }

        let cwd = self.worker_respawn_cwd(name)?;

        // Add pane to mux (spawns new Claude process)
        self.remove_exited_worker_pane(name)?;
        let reset_tools = self.worker_readiness_reset(name, effective_spec.cli);
        // cas-83b8: a recycle's replacement boots into the work it still
        // holds. Its first prompt is the resume brief, so it starts the bound
        // task and reads HANDOFF.md without a supervisor message instead of
        // idling at "ready for work". A Codex replacement has no Cassy tools
        // at launch (GH #2128); the daemon queues its brief behind readiness.
        let resume_brief = requested_spec
            .as_ref()
            .filter(|_| startup_handoff(effective_spec.cli) == StartupHandoff::LaunchArgument)
            .and_then(|_| {
                recycle_resume_brief(self.cas_dir(), name, self.factory_session().unwrap_or_default())
            });
        self.mux.set_worker_startup_prompt(name, resume_brief);
        if let Err(e) = self.mux.add_worker_with_pre_spawn(
            name,
            cwd,
            Some(&self.cas_dir),
            &self.supervisor_name,
            teams.as_ref(),
            requested_spec,
            reset_tools,
        ) {
            crate::telemetry::track(
                "factory_worker_respawn_result",
                vec![("success", "false"), ("reason", "mux_add_worker_failed")],
            );
            // No process took the brief: a later launch of this name must not inherit it.
            self.mux.set_worker_startup_prompt(name, None);
            return Err(e.into());
        }
        self.track_worker_process_group(name);
        self.release_predecessor_assignment_keys(name);

        // Track the worker name
        self.worker_names.push(name.to_string());
        crate::ui::factory::app::queue_codex_worker_intro_prompt(
            self.cas_dir(),
            name,
            effective_spec.cli,
        );

        // Update pane grid for navigation
        self.pane_grid = PaneGrid::new(&self.worker_names, &self.supervisor_name, self.is_tabbed);
        self.sync_worker_pane_branch_titles();

        // Sync pane sizes
        let _ = self.sync_pane_sizes();

        let workers_active = self.worker_names.len().to_string();
        crate::telemetry::track(
            "factory_worker_respawn_result",
            vec![("success", "true"), ("workers_active", &workers_active)],
        );

        Ok(())
    }
}
