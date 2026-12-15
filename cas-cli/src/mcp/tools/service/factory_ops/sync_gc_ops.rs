//! Worker sync and GC report/cleanup MCP operations.

use super::*;

impl CasService {
    /// Push a sync incident to the worker whose directory it is AND to the
    /// supervisor (cas-0a6f / GH #103).
    ///
    /// A stranded stash or an unfinished rebase is invisible from inside the
    /// worker's next turn — it just sees a working tree that lost its changes.
    /// Best-effort by design: a queue failure must not mask the sync report,
    /// so it is reported back as a line instead of an error. Returns the
    /// delivery outcomes for the report.
    pub(super) fn notify_sync_incident(
        &self,
        worker_name: &str,
        path: &std::path::Path,
        sync_ref: &str,
        failure: &SyncFailure,
    ) -> Vec<String> {
        use crate::store::{NotificationPriority, open_prompt_queue_store};

        let mut body = format!(
            "SYNC INCIDENT in your worktree ({}) while syncing to '{sync_ref}': {}",
            path.display(),
            failure.message
        );
        if let Some(stash) = failure.stranded_stash.as_deref() {
            body.push_str(&format!(
                "\n\nYour uncommitted work was stashed and could NOT be restored automatically. \
                 It is not lost. In that worktree run:\n\n    {}\n\nDo this before making \
                 further edits, or the apply will conflict. Once it is applied cleanly, find the \
                 entry in `git stash list` and drop it by its stash@{{N}} index (`drop` and `pop` \
                 do not accept the SHA above).",
                stash_recovery_command(stash)
            ));
        }
        if failure.mid_rebase {
            body.push_str(
                "\n\nThe worktree was left MID-REBASE. Resolve the conflict and \
                 `git rebase --continue`, or `git rebase --abort` to return to the prior state, \
                 before doing anything else in it.",
            );
        }

        let summary = if failure.stranded_stash.is_some() {
            format!("sync stranded {worker_name} WIP in a stash")
        } else {
            format!("sync left {worker_name} mid-rebase")
        };

        let queue = match open_prompt_queue_store(&self.inner.cas_root) {
            Ok(queue) => queue,
            Err(error) => {
                tracing::error!(
                    target: "cas::coordination",
                    stage = "sync_incident_queue_open_failed",
                    worker = %worker_name,
                    "{error}"
                );
                return vec![format!(
                    "{worker_name}: COULD NOT NOTIFY (queue unavailable: {error}) — relay the \
                     recovery instruction above by hand"
                )];
            }
        };

        use cas_types::{AgentRole, AgentStatus};
        let agent_store = crate::store::open_agent_store(&self.inner.cas_root).ok();
        let agents = agent_store
            .as_ref()
            .and_then(|store| store.list(None).ok())
            .unwrap_or_default();
        // Sync incidents are emitted on behalf of the worker whose worktree
        // was stranded. Resolve that worker's persisted factory session first;
        // a shared clone may have another live supervisor whose environment is
        // newer but does not own this worker.
        let worker_factory_session = agents
            .iter()
            .find(|agent| {
                agent.role == AgentRole::Worker
                    && (agent.name.eq_ignore_ascii_case(worker_name)
                        || agent.id.eq_ignore_ascii_case(worker_name))
            })
            .and_then(|agent| agent.factory_session.clone())
            .filter(|session| !session.trim().is_empty());
        let factory_session = worker_factory_session
            .clone()
            .or_else(current_factory_session);
        let supervisor = if let Some(session) = factory_session.as_deref() {
            agent_store
                .as_ref()
                .and_then(|store| {
                    crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_owning_supervisor(
                        store.as_ref(),
                        Some(session),
                    )
                })
                .map(|supervisor| supervisor.name)
        } else {
            std::env::var("CAS_SUPERVISOR_NAME")
                .ok()
                .filter(|name| !name.trim().is_empty())
                .or_else(|| {
                    agents
                        .iter()
                        .find(|agent| {
                            agent.role == AgentRole::Supervisor
                                && matches!(agent.status, AgentStatus::Active | AgentStatus::Idle)
                        })
                        .map(|agent| agent.name.clone())
                })
        };

        let mut outcomes = Vec::new();
        let mut targets = vec![worker_name.to_string()];
        match supervisor {
            Some(name) if name != worker_name => targets.push(name),
            Some(_) => {}
            None => outcomes.push(format!(
                "{worker_name}: supervisor identity unresolved — incident delivered to the worker \
                 only"
            )),
        }

        for target in targets {
            match queue.enqueue_full(
                "cas-sync",
                &target,
                &body,
                factory_session.as_deref(),
                Some(summary.as_str()),
                Some(NotificationPriority::High),
            ) {
                Ok(id) => outcomes.push(format!("{target}: notified (message {id})")),
                Err(error) => {
                    tracing::error!(
                        target: "cas::coordination",
                        stage = "sync_incident_enqueue_failed",
                        worker = %worker_name,
                        notify_target = %target,
                        "{error}"
                    );
                    outcomes.push(format!(
                        "{target}: COULD NOT NOTIFY ({error}) — relay the recovery instruction by \
                         hand"
                    ));
                }
            }
        }
        outcomes
    }

    // gate-audit[force]: bypass G-137 Admits stale-worker dirty/mid-task synchronization; live workers and active rebases remain protected.
    // gate-audit[explicitly_targeted]: bypass G-149 Explicit worker selection can override measured branch affinity.
    // gate-audit[affinity_override]: selector Derived accepted branch-affinity exception from explicit force; final G-149 tag is authoritative.
    pub(in crate::mcp::tools::service) async fn factory_sync_all_workers(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::open_agent_store;
        use cas_types::{AgentRole, AgentStatus};

        // cas-bfa5: resolve and validate the complete target before inspecting
        // or mutating any worker clone. In particular, an invalid explicit id
        // must not fall through to a focused/ready epic and a stale session
        // focus must not select an epic from another project.
        let sync_ref = resolve_sync_all_workers_target(&self.inner.cas_root, &req)
            .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?;

        let store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;

        let owned = supervisor_owned_workers();
        let factory_session = current_factory_session();
        let mut workers: Vec<_> = store
            .list(Some(AgentStatus::Active))
            .map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to list agents: {e}"),
                )
            })?
            .into_iter()
            .filter(|a| {
                a.role == AgentRole::Worker
                    && a.visible_to_factory_session(factory_session.as_deref())
                    && owned.as_ref().is_none_or(|set| set.contains(&a.name))
            })
            .collect();

        if workers.is_empty() {
            return Ok(Self::success("No active workers found."));
        }

        if let Some(filter) = req.worker_names.as_ref() {
            let names: std::collections::HashSet<String> =
                parse_worker_name_list(filter).into_iter().collect();
            workers.retain(|w| names.contains(&w.name));
        }

        if workers.is_empty() {
            return Ok(Self::success(
                "No matching active workers found for requested worker_names filter.",
            ));
        }

        let mut synced = Vec::new();
        let mut skipped = Vec::new();
        let mut failed = Vec::new();
        let mut notified = Vec::new();

        // cas-0a6f (GH #103): sync is a bulk, supervisor-initiated rewrite of
        // other agents' working directories. Live WIP and in-flight tasks are
        // never collateral without explicit consent.
        let force = req.force.unwrap_or(false);
        let bindings = worker_task_bindings(&self.inner.cas_root);

        // cas-5884: a fleet sweep must not rebase a worker onto a branch its
        // task does not integrate into. `worker_names=` targeting is the
        // documented override; `force=` deliberately is not.
        let explicitly_targeted = req
            .worker_names
            .as_deref()
            .map(str::trim)
            .is_some_and(|names| !names.is_empty());
        let default_branch = crate::worktree::GitOperations::detect_repo_root(&self.inner.cas_root)
            .ok()
            .map(crate::worktree::GitOperations::new)
            .map(|git| git.detect_default_branch())
            .unwrap_or_else(|| "main".to_string());

        for worker in workers {
            let binding = bindings.get(&worker.name);

            // cas-6cdc (GH #884/#885): `sync_worker_clone` runs `git rebase`
            // in the registered worker path. Git temporarily detaches HEAD
            // while rebasing, so even a force sync that appears successful can
            // race the worker's commit/push and leave its worktree parked at a
            // merge-base. A live worker owns its checkout; Cassy must never
            // initiate a checkout/rebase there. Force only overrides the WIP
            // and in-progress-task gates for stale/offline worker records.
            if crate::mcp::tools::service::agent_liveness::is_live_factory_worker(&worker) {
                skipped.push(format!(
                    "{} (live worker owns this worktree — refusing Cassy-driven rebase/checkout, even with force=true)",
                    worker.name
                ));
                continue;
            }

            // cas-5884: branch affinity first — it is decided from task state
            // alone and is the most decisive reason not to touch a worktree.
            let affinity_override=explicitly_targeted && matches!(sync_affinity_gate(
                &worker.name, binding.map(|b|b.label.as_str()), binding.map_or(&BranchAffinity::Unknown,|b|&b.affinity),
                &sync_ref,&default_branch,false),SyncGate::Refuse(_));
            if let SyncGate::Refuse(reason) = sync_affinity_gate(
                &worker.name,
                binding.map(|b| b.label.as_str()),
                binding.map_or(&BranchAffinity::Unknown, |b| &b.affinity),
                &sync_ref,
                &default_branch,
                explicitly_targeted,
            ) {
                skipped.push(reason);
                continue;
            }

            // cas-f53c: same path resolution as worker_status — do not require
            // clone_path metadata when the convention worktree already exists
            // (common race right after isolate spawn).
            let resolve = resolve_worker_clone_path(&self.inner.cas_root, &worker);
            if let Some(reason) = sync_skip_reason_for_clone_resolve(&worker.name, &resolve) {
                skipped.push(reason);
                continue;
            }
            let WorkerClonePathResolve::Ready(path) = resolve else {
                // Exhaustive: skip helper already covered NotOnDisk.
                continue;
            };

            let dirty_files = match dirty_file_count(&path) {
                Ok(count) => count,
                Err(err) => {
                    // Cannot establish cleanliness ⇒ cannot claim consent.
                    skipped.push(format!(
                        "{} (refusing sync — could not read worktree status: {err})",
                        worker.name
                    ));
                    continue;
                }
            };
            let in_progress = binding
                .filter(|b| b.blocks_rebase)
                .map(|b| b.label.as_str());
            // gate[G-137 sync]: Stale-worker dirty or in-progress worktree sync guard
            if let SyncGate::Refuse(reason) = sync_gate_for_worker(
                &worker.name,
                dirty_files,
                rebase_in_progress(&path),
                in_progress,
                force,
            ) {
                skipped.push(crate::gates::refusal_tag("G-137",reason));
                continue;
            }

            match sync_worker_clone(&path, &sync_ref) {
                Ok(details) => {
                    let mut row=format!("{} ({})", worker.name, details);
                    if affinity_override{row=crate::gates::override_tag("G-149",row);}
                    synced.push(if force && (dirty_files > 0 || in_progress.is_some()) {
                        crate::gates::override_tag("G-137",row)
                    } else {row});
                },
                Err(failure) => {
                    // A stranded stash or an unfinished rebase is invisible to
                    // the worker whose directory it is — push it to them and to
                    // the supervisor rather than only into this report.
                    if failure.stranded_stash.is_some() || failure.mid_rebase {
                        notified.extend(self.notify_sync_incident(
                            &worker.name,
                            &path,
                            &sync_ref,
                            &failure,
                        ));
                    }
                    failed.push(format!("{} ({})", worker.name, failure.report_line()));
                }
            }
        }

        let mut out = format!(
            "Worker Sync Report\n==================\n\nSync target: {sync_ref}\nTrunk: \
             {default_branch}\nMode: {}\nBranch affinity: {}\n",
            if force {
                "force=true (stale-worker dirty worktrees stashed; live worker worktrees always skipped)"
            } else {
                "safe (dirty, mid-task, or live-worker worktrees are skipped — force=true never overrides live ownership)"
            },
            if explicitly_targeted {
                "bypassed (workers named explicitly in worker_names=)"
            } else {
                "enforced (workers whose task integrates into a different branch are skipped; \
                 name them in worker_names= to override — force= does not)"
            }
        );
        if !synced.is_empty() {
            out.push_str("\nSynced:\n");
            for item in synced {
                out.push_str(&format!("  - {item}\n"));
            }
        }
        if !skipped.is_empty() {
            out.push_str("\nSkipped:\n");
            for item in skipped {
                out.push_str(&format!("  - {item}\n"));
            }
        }
        if !failed.is_empty() {
            out.push_str("\nFailed:\n");
            for item in failed {
                out.push_str(&format!("  - {item}\n"));
            }
        }
        if !notified.is_empty() {
            out.push_str("\nIncident notifications:\n");
            for item in notified {
                out.push_str(&format!("  - {item}\n"));
            }
        }

        Ok(Self::success(out))
    }

    pub(in crate::mcp::tools::service) async fn factory_gc_report(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_prompt_queue_store, open_worktree_store};
        use cas_types::WorktreeStatus;
        use std::path::Path;

        let view = GcReportView::from_request(&req)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error))?;
        // Leave headroom for metadata/proc reads and response rendering within
        // the eight-second report target. All bulk inventories share this end.
        let report_deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);

        let stale_after = req.older_than_secs.unwrap_or(120);
        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;
        let stale_agents = agent_store.list_stale(stale_after).unwrap_or_default();
        let live_workers = live_factory_workers(agent_store.as_ref());
        let (
            orphan_process_groups,
            live_owned_process_groups,
            stale_process_group_records,
            unverifiable_process_groups,
        ) = orphan_process_groups(&self.inner.cas_root, stale_after, &live_workers);

        let prompt_queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open prompt queue: {e}"),
            )
        })?;
        let pending_prompts = prompt_queue.pending_count().unwrap_or(0);
        let worktree_store = open_worktree_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open worktree store: {e}"),
            )
        })?;
        let active_worktrees = worktree_store
            .list_by_status(WorktreeStatus::Active)
            .unwrap_or_default();
        let orphan_worktrees: Vec<_> = active_worktrees
            .iter()
            .filter(|wt| !Path::new(&wt.path).exists())
            .collect();
        let retained = crate::worktree::retained::scan_until(
            &self.inner.cas_root,
            report_deadline.min(std::time::Instant::now() + std::time::Duration::from_secs(2)),
        );

        let config = crate::config::Config::load(&self.inner.cas_root).unwrap_or_default();
        let trace_archive =
            cas_store::trace_archive_stats(&self.inner.cas_root).unwrap_or_default();
        let target_cache_report = {
            let policy = crate::factory_target_cache::TargetCachePolicy::from(config.factory());
            let live_roots = live_target_cache_worktrees(agent_store.as_ref(), &self.inner.cas_root);
            let known_roots = known_target_cache_worktrees(
                &self.inner.cas_root,
                &config,
                agent_store.as_ref(),
                worktree_store.as_ref(),
            );
            crate::factory_target_cache::inspect_until(
                &self.inner.cas_root,
                policy,
                &known_roots,
                &live_roots,
                report_deadline,
            )
        };
        let host_registry_pids = crate::store::known_repos::host_registry_open_pids();
        // cas-b7dd (GH #88): processes still alive inside a worktree with no
        // live owner, plus registered servers whose session is gone.
        let orphan_processes = scan_orphan_processes(&self.inner.cas_root, &live_workers);
        // GH #529: a pnpm virtual-store link can survive after its worktree
        // does not. Surface that false-green condition in the regular factory
        // report instead of relying on a later JS test runner to notice it.
        let primary_checkout = self.inner.cas_root.parent().unwrap_or(&self.inner.cas_root);
        let dangling_node_modules =
            crate::worktree::scan_dangling_node_modules_symlinks(primary_checkout);

        let mut out = String::from("Factory GC Report\n=================\n");
        out.push_str(&format!(
            "\nStale agent threshold: {}s\nStale agents: {}\nPending prompts: {}\nActive worktrees: {}\nOrphan worktrees: {}\nOrphan worker process groups: {}\nLive-owned process groups skipped: {}\nUnverifiable process-group records preserved: {}\nStale process-group records: {}\nHost-registry open processes: {}\nOrphan processes in worktrees: {}\nStale server registrations: {}\nReapable orphans: {}\n",
            stale_after,
            stale_agents.len(),
            pending_prompts,
            active_worktrees.len(),
            orphan_worktrees.len(),
            orphan_process_groups.len(),
            live_owned_process_groups.len(),
            unverifiable_process_groups.len(),
            stale_process_group_records,
            host_registry_pids.len(),
            orphan_processes.processes.len(),
            orphan_processes.servers.len(),
            orphan_processes.reapable_count(),
        ));
        // cas-c634: reminders whose issuer and recipient are both gone; no
        // live agent would otherwise see them held or expiring.
        out.push_str(&format!(
            "Orphaned reminders (issuer and recipient gone): {}\n",
            crate::ui::factory::daemon::runtime::external_wake::orphaned_reminder_count(
                &self.inner.cas_root,
                chrono::Utc::now(),
                &crate::mcp::tools::service::agent_liveness::agent_process_is_alive,
            )
        ));
        out.push_str(&retained.render());
        match agent_store.list(None) {
            Ok(agents) => out.push_str(&serve_memory_report(&agents)),
            Err(error) => out.push_str(&format!("\nServe memory: agent inventory unavailable: {error}\n")),
        }
        out.push_str(&format!(
            "\nTrace archive: {} files, {} bytes\n",
            trace_archive.files, trace_archive.bytes
        ));
        if !dangling_node_modules.is_empty() {
            out.push_str(
                "\nDangling primary-checkout node_modules symlinks (JS install is broken):\n",
            );
            for link in &dangling_node_modules {
                out.push_str(&format!(
                    "  - {} -> {}\n",
                    link.link.display(),
                    link.target.display(),
                ));
            }
            out.push_str(
                "  Remediation: run the repository's locked package-manager install from the primary checkout before relying on JS/TS tests.\n",
            );
        }
        // cas-fe7d: host-wide scans (processes, scratch, artifacts, temp roots,
        // simulators) can change between two detail-page requests. Rendered
        // after the store-backed inventories, they can no longer shift the
        // line offsets of those inventories' rows from one page to the next.
        let mut host = String::new();
        host.push_str(&orphan_processes.render());
        host.push_str(&crate::factory_target_cache::scratch::render_until(&self.inner.cas_root, false, Some(report_deadline)));
        // cas-baa8: caches factory.scratch_root moved off the checkout.
        host.push_str(&crate::factory_scratch::render_relocated_until(
            &self.inner.cas_root, target_cache_report.as_ref().ok(), Some(report_deadline)));
        host.push_str(&crate::factory_review_scratch::unmanaged_large_until(&self.inner.cas_root, Some(report_deadline)));
        match crate::artifacts::retention::host::preview(&self.inner.cas_root, report_deadline) {
            Ok(report) => host.push_str(&report.render()),
            Err(error) => host.push_str(&format!("Host retention inventory unavailable: {error}\n")),
        }
        let missing_gitdirs = missing_gitdir_checkouts(&self.inner.cas_root);
        if !missing_gitdirs.is_empty() {
            host.push_str("\nReclaimable checkouts with missing gitdir (review WIP before removal):\n");
            for (checkout, gitdir) in missing_gitdirs {
                host.push_str(&format!("  - {} -> {}\n", checkout.display(), gitdir.display()));
            }
        }

        // GH #704: leaked disposable roots under $TMPDIR filled a 32 GB tmpfs
        // and broke every live session's shell output. Name them here, with
        // age and size, before the filesystem fills. Read-only by contract.
        host.push_str(
            &crate::temp_hygiene::scan_stale_temp_roots(
                &std::env::temp_dir(),
                std::time::Duration::from_secs(
                    req.older_than_secs
                        .and_then(|secs| u64::try_from(secs).ok())
                        .unwrap_or(crate::temp_hygiene::DEFAULT_TEMP_ROOT_STALE_SECS),
                ),
                std::time::SystemTime::now(),
            )
            .render(),
        );
        // Same incident, other half: a Cassy root that itself sits on RAM.
        // Reported, never enforced here — gc_report is read-only.
        if let Some(message) = crate::temp_hygiene::inspect_isolated_root(
            &self.inner.cas_root,
            crate::temp_hygiene::root_holds_bulk_dirs(&self.inner.cas_root),
            &crate::temp_hygiene::HostMountProbe,
        )
        .message()
        {
            host.push_str(&format!("Active Cassy root placement: {message}\n"));
        }

        // cas-75a8 (GH #1296): task-named simulators, read-only here.
        if crate::task_simulators::supported() {
            let cas_root = self.inner.cas_root.clone();
            // simctl and isolated ownership children wait synchronously (up
            // to 10s per store); none of that work belongs on the async runtime.
            let text = tokio::task::spawn_blocking(move || {
                let tasks = crate::store::open_task_store(&cas_root)
                    .and_then(|store| store.list(None).map_err(Into::into))
                    .unwrap_or_default();
                crate::task_simulators::render(&crate::task_simulators::inventory(
                    &crate::task_simulators::Simctl::default(),
                    &tasks,
                    &crate::task_ownership::KnownProjects::load(&cas_root),
                    chrono::Utc::now(),
                ))
            }).await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Simulator inventory worker failed: {error}")))?;
            host.push_str(&text);
        }

        if !stale_agents.is_empty() {
            out.push_str("\nStale agents:\n");
            for a in &stale_agents {
                out.push_str(&format!("  - {} ({})\n", a.name, a.id));
            }
        }
        if !orphan_worktrees.is_empty() {
            out.push_str("\nOrphan worktrees:\n");
            for wt in orphan_worktrees {
                out.push_str(&format!("  - {} ({})\n", wt.id, wt.path.display()));
            }
        }
        if !orphan_process_groups.is_empty() {
            out.push_str("\nOrphan worker process groups:\n");
            for record in &orphan_process_groups {
                out.push_str(&format!(
                    "  - {} (session {}, PGID {}, age {}s)\n",
                    record.worker_name,
                    record.factory_session,
                    record.pgid,
                    crate::ui::factory::process_groups::age(record).as_secs(),
                ));
            }
            out.push_str(
                "\nReclaim with gc_cleanup force=true after reviewing these fingerprinted groups.\n",
            );
        }
        if !live_owned_process_groups.is_empty() {
            out.push_str("\nLive-owned process groups skipped:\n");
            for record in &live_owned_process_groups {
                out.push_str(&format!(
                    "  - {} (session {}, PGID {}; registered owner is supervision-live)\n",
                    record.worker_name, record.factory_session, record.pgid,
                ));
            }
        }
        if !unverifiable_process_groups.is_empty() {
            out.push_str("\nUnverifiable process-group records preserved:\n");
            for record in &unverifiable_process_groups {
                out.push_str(&format!(
                    "  - {} (session {}, PGID {}; cleanup refused without a validated start-time fingerprint)\n",
                    record.worker_name, record.factory_session, record.pgid,
                ));
            }
        }
        out.push_str(&host);
        if !host_registry_pids.is_empty() {
            let db = crate::store::known_repos::host_cas_dir().join("cas.db");
            out.push_str("\nProcesses with the host registry DB/WAL/SHM open (review for orphaned Cassy children):\n");
            for pid in &host_registry_pids {
                let command = process_command_line(*pid);
                out.push_str(&format!("  - PID {pid}: {command}\n"));
            }
            out.push_str(&format!(
                "Inspect exact ownership with `fuser -v {db}` and `ps -o pid,ppid,stat,etime,wchan:20,cmd -p <PID>` before terminating an orphan.\n",
                db = db.display()
            ));
        }

        match target_cache_report {
            Ok(report) => {
                out.push_str(&format!(
                    "\nCargo target cache pressure:\n  filesystem: {}\n  reserved builders: {}\n  filesystem used: {}% (high {}%, low {}%)\n  pressure: {}\n  measured cache bytes: {}\n  selected reclaimable bytes: {}\n  inventory complete: {}\n",
                    report.filesystem_path.display(),
                    report.reserved_builders,
                    report.filesystem.used_percent,
                    report.filesystem.high_watermark_percent,
                    report.filesystem.low_watermark_percent,
                    report.filesystem.pressure,
                    report.candidate_bytes,
                    report.selected_bytes,
                    report.inventory_complete,
                ));
                for cache in &report.caches {
                    out.push_str(&format!(
                        "  - {} bytes={} scan_ms={} owner={} state={:?} reason={}\n",
                        cache.path.display(),
                        cache.bytes,
                        cache.scan_elapsed_ms,
                        cache.worktree.display(),
                        cache.disposition,
                        cache.reason,
                    ));
                }
                out.push_str(&format!(
                    "TARGET_CACHE_STATUS_JSON={}\n",
                    report.machine_json()
                ));
            }
            Err(error) => out.push_str(&format!(
                "\nCargo target cache pressure: unavailable (fail-closed; no cache cleanup): {error}\n"
            )),
        }

        // Task cas-a9ab: surface uncommitted files in the main worktree as
        // "likely prior-factory WIP". Informational only — we never auto-delete.
        if let Some(summary) =
            crate::hooks::handlers::session_hygiene::wip_candidates(&self.inner.cas_root)
        {
            out.push_str(&format!(
                "\nMain worktree: {}\n",
                summary.worktree.display()
            ));
            if summary.is_clean() {
                out.push_str("Prior-factory WIP candidates: none (worktree clean)\n");
            } else {
                out.push_str(&format!(
                    "Prior-factory WIP candidates: {} ({} untracked, {} modified)\n",
                    summary.entries.len(),
                    summary.untracked_count(),
                    summary.modified_count(),
                ));
                for entry in &summary.entries {
                    out.push_str(&format!(
                        "  [{}] {} {}\n",
                        entry.label(),
                        entry.status,
                        entry.path,
                    ));
                }
                out.push_str(
                    "\nNote: these are not auto-deleted. Inspect, then commit/salvage/discard.\n",
                );
            }
        }

        // cas-0033: disposable database branches past their task, worktree or TTL.
        out.push_str(&self.db_branch_gc_section());

        Ok(Self::success(render_gc_report_response(
            &out, view,
        )))
    }

    // gate-audit[force]: selector With dry_run=false selects explicit garbage-collection execution; live-owner and retention checks remain enforced.
    pub(in crate::mcp::tools::service) async fn factory_gc_cleanup(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::store::{open_agent_store, open_prompt_queue_store, open_worktree_store};
        use cas_types::{AgentRole, AgentStatus, WorktreeStatus};
        use std::path::Path;

        let view = GcReportView::from_request(&req)
            .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, error.replace("gc_report", "gc_cleanup")))?;
        if let Some(path) = req.reclaim_unknown_target.as_deref() {
            // Exact cache consent never invokes process reaping, task/artifact
            // retention, journey cleanup or any other GC mutation.
            if req.artifacts == Some(true) || req.older_than_secs.is_some() {
                return Err(Self::error(ErrorCode::INVALID_PARAMS,
                    "Named cache reclaim cannot combine artifacts or prompt expiry; no cleanup performed"));
            }
            let config = crate::config::Config::load(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INVALID_PARAMS, format!("Cannot establish cache policy: {error}")))?;
            let agents = open_agent_store(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            let worktrees = open_worktree_store(&self.inner.cas_root)
                .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
            let live = live_target_cache_worktrees(agents.as_ref(), &self.inner.cas_root);
            let report = cleanup_target_cache_report(&self.inner.cas_root, &config, agents.as_ref(),
                worktrees.as_ref(), &live, req.force == Some(true) && req.dry_run == Some(false), Some(Path::new(path)));
            let output = match report {
                Ok(report) if report.dry_run => format!(
                    "Named target-cache preview; nothing reclaimed.\n{}{}{}",
                    report.remediation,
                    report.terminal_reclaim_command.as_deref().map(|command| format!("\nTerminal: {command}")).unwrap_or_default(),
                    render_target_cache_report(&report),
                ),
                Ok(report) => format!("Named target-cache reclaim.{}", render_target_cache_report(&report)),
                Err(error) => format!("Named cache reclaim refused (fail-closed): {error}"),
            };
            return Ok(Self::success(render_gc_report_response(&output, view)));
        }

        let host_retention = crate::artifacts::retention::host::sweep(
            &self.inner.cas_root, req.dry_run != Some(true));

        let prompt_expiry_age = req.older_than_secs;
        let stale_after = prompt_expiry_age.unwrap_or(120);
        let agent_store = open_agent_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open agent store: {e}"),
            )
        })?;
        let live_workers = live_factory_workers(agent_store.as_ref());
        let live_target_cache_roots = live_target_cache_worktrees(agent_store.as_ref(), &self.inner.cas_root);
        let (orphan_process_groups, live_owned_process_groups, _, unverifiable_process_groups) =
            orphan_process_groups(&self.inner.cas_root, stale_after, &live_workers);
        let mut orphan_process_groups_reaped = 0usize;
        let mut live_owned_process_groups_skipped = live_owned_process_groups.len();
        let mut stale_process_group_records_removed = 0usize;
        let mut process_group_errors = Vec::new();

        // Dead/recycled records are safe to discard. Live groups are reaped
        // only through gc_cleanup's existing explicit force gate.
        for record in
            crate::ui::factory::process_groups::list(&self.inner.cas_root).unwrap_or_default()
        {
            if matches!(
                crate::ui::factory::process_groups::status(&record),
                crate::ui::factory::process_groups::ProcessGroupStatus::Gone
                    | crate::ui::factory::process_groups::ProcessGroupStatus::FingerprintMismatch
            ) && crate::ui::factory::process_groups::untrack(&self.inner.cas_root, record.pgid)
                .is_ok()
            {
                stale_process_group_records_removed += 1;
            }
        }
        if req.force.unwrap_or(false) {
            for record in &orphan_process_groups {
                // Re-read canonical liveness immediately before the destructive
                // action. A worker may have registered or recovered after the
                // report/classification snapshot.
                if process_group_has_live_owner(record, &live_factory_workers(agent_store.as_ref()))
                {
                    live_owned_process_groups_skipped += 1;
                    continue;
                }
                match crate::ui::factory::process_groups::reap(&self.inner.cas_root, record).await {
                    Ok(crate::ui::factory::process_groups::ReapOutcome::Reaped) => {
                        orphan_process_groups_reaped += 1;
                    }
                    Ok(_) => stale_process_group_records_removed += 1,
                    Err(error) => process_group_errors.push(format!(
                        "{} (PGID {}): {error}",
                        record.worker_name, record.pgid
                    )),
                }
            }
        }
        let stale_agents = agent_store.list_stale(stale_after).unwrap_or_default();
        let mut stale_marked = 0usize;
        for agent in stale_agents {
            if crate::daemon::newest_agent_for_identity(agent_store.as_ref(), &agent)
                .is_some_and(|newest| newest.id != agent.id)
            {
                continue;
            }
            // Don't let workers prune supervisors/directors
            if agent.role == AgentRole::Supervisor || agent.role == AgentRole::Director {
                continue;
            }
            if crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(&agent)
                .is_live()
            {
                continue;
            }
            if agent_store.mark_stale(&agent.id).is_ok() {
                stale_marked += 1;
            }
        }

        let mut dead_agent_records_purged = 0usize;
        for status in [AgentStatus::Stale, AgentStatus::Shutdown] {
            for agent in agent_store.list(Some(status)).unwrap_or_default() {
                if crate::daemon::newest_agent_for_identity(agent_store.as_ref(), &agent)
                    .is_some_and(|newest| newest.id != agent.id)
                {
                    continue;
                }
                if agent.role == AgentRole::Supervisor || agent.role == AgentRole::Director {
                    continue;
                }
                if crate::mcp::tools::service::agent_liveness::evaluate_supervision_liveness(&agent)
                    .is_live()
                {
                    continue;
                }
                // Retention needs durable owner evidence on the next tick,
                // including after a preview or a refused unpushed checkout.
                // Discard the registry row only once its checkout is gone.
                if self.inner.cas_root.join("worktrees").join(&agent.name).exists()
                    || agent.metadata.get("clone_path").is_some_and(|path| Path::new(path).exists()) {
                    continue;
                }
                if agent_store.unregister(&agent.id).is_ok() {
                    dead_agent_records_purged += 1;
                }
            }
        }

        let worktree_store = open_worktree_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open worktree store: {e}"),
            )
        })?;
        let active_worktrees = worktree_store
            .list_by_status(WorktreeStatus::Active)
            .unwrap_or_default();
        let mut orphan_marked_removed = 0usize;
        for mut wt in active_worktrees {
            if !Path::new(&wt.path).exists() {
                wt.mark_removed();
                if worktree_store.update(&wt).is_ok() {
                    orphan_marked_removed += 1;
                }
            }
        }

        // Prompt-queue remediation only when explicitly forced.
        let mut cleared_prompts = 0usize;
        let mut expired_prompts = 0usize;
        let mut prompt_episode_rows_retained = 0usize;
        let mut prompt_retention_note = String::new();
        if req.force.unwrap_or(false) {
            let prompt_queue = open_prompt_queue_store(&self.inner.cas_root).map_err(|e| {
                Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    format!("Failed to open prompt queue: {e}"),
                )
            })?;
            if let Some(older_than_secs) = prompt_expiry_age {
                // Targeted poison-queue remediation: preserve forensic rows
                // and terminally abandon only pending entries older than the
                // explicit cutoff.
                expired_prompts = prompt_queue
                    .abandon_pending_older_than(older_than_secs)
                    .unwrap_or(0);
            } else {
                // cas-9d8a: retention, not an all-history clear. Recent
                // forensics, pending rows and relay episode keys survive.
                let retention_days = crate::config::Config::load(&self.inner.cas_root)
                    .map(|config| config.factory().prompt_retention_days)
                    .unwrap_or_else(|_| crate::config::default_prompt_retention_days());
                if retention_days == 0 {
                    prompt_retention_note =
                        " (factory.prompt_retention_days=0: retention disabled)".to_string();
                } else {
                    match prompt_queue
                        .prune_terminal_older_than(i64::from(retention_days) * 24 * 60 * 60)
                    {
                        Ok(sweep) => {
                            cleared_prompts = sweep.pruned;
                            prompt_episode_rows_retained = sweep.retained_episode_rows;
                            prompt_retention_note =
                                format!(" (terminal rows older than {retention_days} days)");
                        }
                        Err(error) => {
                            prompt_retention_note = format!(" (retention sweep failed: {error})");
                        }
                    }
                }
            }
        }

        const SKILL_MARKER_MAX_AGE: std::time::Duration =
            std::time::Duration::from_secs(30 * 24 * 60 * 60);
        let stale_skill_markers_removed =
            cleanup_stale_skill_markers(&self.inner.cas_root, SKILL_MARKER_MAX_AGE);

        // Target-cache reclamation has a stricter destructive gate than the
        // legacy GC actions: both force=true AND dry_run=false must be
        // explicit. Existing `gc_cleanup force=true` calls remain preview-only
        // for Cargo artifacts instead of unexpectedly deleting warm caches.
        let target_cache_mutation_authorized =
            req.force.unwrap_or(false) && req.dry_run == Some(false);

        // cas-b7dd (GH #88): orphan processes use that same double gate, and
        // for a stronger reason — this path sends SIGKILL to processes Cassy did
        // not start. A killed dev server cannot be un-killed, so `force=true`
        // alone stays a preview here exactly as it does for warm caches.
        // The scan is re-run now rather than reusing the report's snapshot, and
        // each kill revalidates its own fingerprint again immediately before
        // signalling (see `orphan_gc::cleanup`).
        let orphan_processes = scan_orphan_processes(&self.inner.cas_root, &live_workers);
        let orphan_process_summary = crate::ui::factory::orphan_gc::cleanup(
            &self.inner.cas_root,
            &orphan_processes,
            target_cache_mutation_authorized,
        );
        let config = crate::config::Config::load(&self.inner.cas_root).unwrap_or_default();
        let artifact_authorized = target_cache_mutation_authorized && req.artifacts.unwrap_or(false);
        // Regenerable recordings and recorded binaries retain their separate
        // explicit gates. They never authorize whole-directory evidence removal.
        let regeneration = (|| -> anyhow::Result<_> {
            let protected = crate::artifacts::retention::host::protected_tasks(&self.inner.cas_root)?;
            let tasks = crate::store::open_task_store_local(&self.inner.cas_root)?.list(None)?
                .into_iter().filter(|task| !protected.contains(&task.id)).collect::<Vec<_>>();
            let root = crate::config::project_factory_artifacts_root(&self.inner.cas_root,
                &crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref()));
            Ok((factory_trace_cleanup(&root, &tasks, target_cache_mutation_authorized, chrono::Utc::now())?,
                factory_candidate_binary_cleanup(&root, &tasks, artifact_authorized, chrono::Utc::now())?))
        });
        let regeneration = if target_cache_mutation_authorized { regeneration() } else { Ok(((0, 0), (0, 0))) };
        // Whole-directory retention is host-wide and reference-aware. Do not
        // inventory every artifact tree again through the legacy local sweep.
        let target_cache_result = cleanup_target_cache_report(
            &self.inner.cas_root, &config, agent_store.as_ref(), worktree_store.as_ref(),
            &live_target_cache_roots, target_cache_mutation_authorized, None,
        );

        let mut output = format!(
            "Factory GC cleanup complete.\n\nStale agents marked: {stale_marked}\nDead agent records purged: {dead_agent_records_purged}\nOrphan worktrees marked removed: {orphan_marked_removed}\nOrphan worker process groups reaped: {orphan_process_groups_reaped}\nLive-owned process groups skipped: {live_owned_process_groups_skipped}\nUnverifiable process-group records preserved: {}\nStale process-group records removed: {stale_process_group_records_removed}\nPrompt queue entries expired: {expired_prompts}\nPrompt queue entries pruned: {cleared_prompts}{prompt_retention_note}\nPrompt queue episode rows retained: {prompt_episode_rows_retained}\nStale skill markers removed: {stale_skill_markers_removed}\nOrphan processes killed: {}\nStale server registrations cleared: {}\nOrphan candidates spared or refused: {}",
            unverifiable_process_groups.len(),
            orphan_process_summary.killed.len(),
            orphan_process_summary.records_cleared.len(),
            orphan_process_summary.skipped,
        );
        output.push('\n');
        match host_retention {
            Ok(report) => output.push_str(&report.render()),
            Err(error) => output.push_str(&format!("Host retention refused: {error}\n")),
        }
        match regeneration {
            Ok(((traces, trace_bytes), (binaries, binary_bytes))) => output.push_str(&format!(
                "\nJourney recordings: removed_files={traces} reclaimed_bytes={trace_bytes}\nCandidate binaries: removed_files={binaries} reclaimed_bytes={binary_bytes}\n")),
            Err(error) => output.push_str(&format!("\nRegenerable artifacts preserved: {error}\n")),
        }
        // cas-75a8 (GH #1296): task-named simulators share the artifacts=true
        // opt-in; without it they are listed, never deleted.
        if crate::task_simulators::supported() {
            let cas_root = self.inner.cas_root.clone();
            // Keep inventory, ownership probes and any authorized simctl
            // deletes together on the blocking pool, with the same gates.
            let text = tokio::task::spawn_blocking(move || {
                let simctl = crate::task_simulators::Simctl::default();
                // Every task, not only closed ones, so an open task's device
                // is named as kept rather than as unknown.
                let simulators = crate::store::open_task_store(&cas_root)
                    .map_err(anyhow::Error::from)
                    .and_then(|store| store.list(None).map_err(anyhow::Error::from))
                    .and_then(|tasks| {
                        let others = crate::task_ownership::KnownProjects::load(&cas_root);
                        crate::task_simulators::inventory(&simctl, &tasks, &others, chrono::Utc::now())
                    });
                let mut text = crate::task_simulators::render(&simulators);
                if artifact_authorized && let Ok(simulators) = &simulators {
                    let (deleted, failed) = crate::task_simulators::reclaim(&simctl, simulators);
                    text.push_str(&format!("  Task simulators deleted: {}\n", deleted.len()));
                    for failure in failed {
                        text.push_str(&format!("  Task simulator delete failed: {failure}\n"));
                    }
                }
                text
            }).await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR,
                format!("Simulator cleanup worker failed: {error}")))?;
            output.push('\n');
            output.push_str(&text);
        }
        output.push('\n');
        output.push_str(&crate::factory_target_cache::scratch::render(&self.inner.cas_root, false));
        output.push('\n');
        // Managed review collection is included once in the host sweep report;
        // its lease/dispatch/head/dirty-source guards remain authoritative.
        if !orphan_process_summary.killed.is_empty() {
            output.push_str(&format!(
                "\nKilled pids: {}",
                orphan_process_summary
                    .killed
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for error in &orphan_process_summary.errors {
            output.push_str(&format!("\nOrphan cleanup error: {error}"));
        }
        if !target_cache_mutation_authorized && orphan_process_summary.would_kill > 0 {
            output.push_str(&format!(
                "\nOrphan processes previewed, not killed: {} (rerun with force=true dry_run=false)",
                orphan_process_summary.would_kill
            ));
        }
        // Always show WHY a candidate was left alone — a silently filtered
        // orphan is indistinguishable from one Cassy never saw, and that is the
        // difference between "the port is free" and a wasted morning.
        if !orphan_processes.is_empty() {
            output.push('\n');
            output.push_str(&orphan_processes.render());
        }
        if !req.force.unwrap_or(false) && !orphan_process_groups.is_empty() {
            output.push_str(&format!(
                "\nLive orphan process groups preserved: {} (rerun with force=true to reap)",
                orphan_process_groups.len()
            ));
        }
        if !process_group_errors.is_empty() {
            output.push_str("\n\nProcess-group cleanup errors:");
            for error in process_group_errors {
                output.push_str(&format!("\n  - {error}"));
            }
        }
        match target_cache_result {
            Ok(report) => output.push_str(&render_target_cache_report(&report)),
            Err(error) => output.push_str(&format!(
                "\n\nCargo target caches: unavailable (fail-closed; none deleted): {error}"
            )),
        }

        Ok(Self::success(render_gc_report_response(&output, view)))
    }
}
