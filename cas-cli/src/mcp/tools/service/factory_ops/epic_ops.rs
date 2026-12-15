//! Epic status and focus MCP operations.

use super::*;

impl CasService {
    /// cas-8f8f: read-only diagnostic that walks an epic's children
    /// and reports per-worker `factory/<assignee>` merge state vs.
    /// the epic's parent branch. Mirrors the `factory_gc_report`
    /// pattern: pure read, returns markdown via `Self::success`.
    ///
    /// Uses the same `count_unmerged_factory_commits` /
    /// `last_commit_unix` helpers that back the close-time gates in
    /// `close_ops.rs`, so the report can never disagree with what
    /// the gate actually enforces.
    pub(in crate::mcp::tools::service) async fn factory_epic_status(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::mcp::tools::core::task::lifecycle::close_ops::{
            EPIC_STATUS_BUDGET, EpicStatusOptions, collect_epic_branch_statuses_with_options,
            render_epic_status_collection,
        };
        use crate::store::open_task_store;
        use cas_types::TaskType;

        let epic_id = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("epic_status requires `id`: {tool_prefix}factory action=epic_status id=<epic-id>", tool_prefix = self.inner.guidance_prefix()),
            )
        })?;

        let task_store = open_task_store(&self.inner.cas_root).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to open task store: {e}"),
            )
        })?;

        let epic = task_store.get(epic_id).map_err(|e| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("Task not found: {epic_id}: {e}"),
            )
        })?;

        if epic.task_type != TaskType::Epic {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "epic_status: task {epic_id} is not an Epic (task_type={:?}). \
                     This action only operates on Epic-type tasks.",
                    epic.task_type
                ),
            ));
        }

        // Use the exact explicit repository/branch authority the epic close
        // path uses. An epic branch can be a useful coordination branch while
        // the project intentionally lands every child directly on the task's
        // declared target (typically `main`). Reporting against the former
        // while close evaluates the latter creates a false hard-block and
        // trains operators to fast-forward cosmetic epic branches merely to
        // silence this diagnostic (cas-50fe).
        let declared_repo_context = epic
            .deliverables
            .work_target
            .as_ref()
            .map(|target| {
                crate::mcp::tools::core::task::repo_context::resolve_repo_context(
                    &self.inner.cas_root,
                    target,
                )
            })
            .transpose()
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let close_project_root = declared_repo_context
            .as_ref()
            .map(|context| context.repo_root.clone())
            .unwrap_or_else(|| {
                self.inner
                    .cas_root
                    .parent()
                    .unwrap_or(&self.inner.cas_root)
                    .to_path_buf()
            });
        let mut subtasks = task_store.get_subtasks(epic_id).map_err(|e| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to walk subtasks of {epic_id}: {e}"),
            )
        })?;
        let recovered_epic = declared_repo_context.as_ref().and_then(|_| {
            crate::mcp::tools::core::task::repo_context::resolve_removed_epic_worktree_targets(
                &self.inner.cas_root, &close_project_root, &epic, &mut subtasks,
            )
        });
        let epic = recovered_epic.unwrap_or(epic);
        let parent_branch = declared_repo_context
            .as_ref()
            .map(|context| context.target_branch.as_str())
            .or(epic.branch.as_deref())
            .unwrap_or("master");

        let status_options = EpicStatusOptions {
            offset: req.offset.unwrap_or(0),
            limit: req.limit,
            summary: req.summary.unwrap_or(false),
            budget: EPIC_STATUS_BUDGET,
        };
        let mut collection = collect_epic_branch_statuses_with_options(
            &subtasks,
            parent_branch,
            &close_project_root,
            status_options,
        );
        // Retained local work is a separate read-only concern from the
        // immutable delivery content proof used by close.
        let mut retained = crate::worktree::retained::scan(&self.inner.cas_root);
        retained.entries.retain(|entry| subtasks.iter().any(|task| entry.matches_task(task)));
        let retained_tasks: Vec<String> = subtasks.iter()
            .filter(|task| retained.entries.iter().any(|entry| entry.matches_task(task)))
            .map(|task| task.id.clone()).collect();
        // cas-aae6 (GH #110): an epic stacked on other unlanded epic branches
        // cannot land alone. Show that here, where the supervisor decides
        // merge order, rather than only in the creation message that scrolled
        // away hours ago.
        let stacked_on = {
            use crate::worktree::GitOperations;
            // "Landed" is only meaningful against the trunk this epic is
            // actually destined for. Prefer the target branch the epic itself
            // declared (which is what epic creation branched from and what the
            // close gate merges into); only fall back to config/repo defaults
            // when the epic declared nothing. Re-deriving trunk from current
            // config would misclassify an ancestor as landed on a repo
            // configured with a different base (e.g. staging vs main).
            let trunk = epic
                .deliverables
                .work_target
                .as_ref()
                .and_then(|target| {
                    crate::mcp::tools::core::task::repo_context::resolve_repo_context(
                        &self.inner.cas_root,
                        target,
                    )
                    .ok()
                })
                .map(|context| context.target_branch)
                .or_else(|| crate::config::Config::configured_epic_base_branch(&close_project_root))
                .unwrap_or_else(|| {
                    GitOperations::new(close_project_root.to_path_buf()).detect_default_branch()
                });
            GitOperations::new(close_project_root.clone())
                .unlanded_epic_ancestry(parent_branch, &trunk)
        };
        if let Ok(agent_store) = crate::store::open_agent_store(&self.inner.cas_root) {
            if let Ok(agents) = agent_store.list(None) {
                for status in &mut collection.statuses {
                    status.dead_or_stale_assignee =
                        status.assignee.as_ref().is_some_and(|assignee| {
                            agents.iter().any(|agent| {
                                (agent.name == *assignee || agent.id == *assignee)
                                    && matches!(
                                        agent.status,
                                        cas_types::AgentStatus::Stale
                                            | cas_types::AgentStatus::Shutdown
                                    )
                            })
                        });
                }
            }
        }
        let mut report =
            render_epic_status_collection(epic_id, parent_branch, &collection, &stacked_on, &retained_tasks, retained.is_partial());
        report.push_str(&retained.render());
        // cas-9452: merged-to-epic is not shipped. Same determination epic
        // close refuses on, printed as one token.
        let shipping = crate::mcp::tools::core::task::lifecycle::close_ops::epic_shipping(
            &close_project_root, &epic,
            declared_repo_context.as_ref().map(|context| context.target_branch.as_str()),
            None,
        ).status_token();
        report.push_str(&format!("\n{shipping}\n"));
        if let Some(gain) = crate::mcp::tools::core::task::lifecycle::review_loop::epic_loop_gain(&self.inner.cas_root, epic_id) {
            report.push_str(&gain.status_line());
        }
        // cas-fd4c: a successor stacked on an open predecessor epic must not
        // silently fall behind it until the predecessor lands.
        let mut stale_base = String::new();
        if let Some(branch) = epic.branch.as_deref().filter(|branch| !branch.trim().is_empty()) {
            use crate::mcp::tools::core::task::lifecycle::epic_lane;
            let blockers: Vec<String> = task_store
                .get_blockers(epic_id)
                .unwrap_or_default()
                .into_iter()
                .map(|task| task.id)
                .collect();
            if let Some((predecessor, predecessor_branch)) =
                epic_lane::open_predecessor_epic(task_store.as_ref(), &blockers)
            {
                stale_base = epic_lane::stale_base_note(
                    &close_project_root,
                    branch,
                    &predecessor,
                    &predecessor_branch,
                );
            }
        }
        report.push_str(&stale_base);
        let staged: Vec<_> = subtasks.iter().filter(|task| task.status == cas_types::TaskStatus::AwaitingMerge).filter_map(|task| task.deliverables.integration_batch.as_ref().map(|batch| (task, batch))).collect();
        if !staged.is_empty() {
            report.push_str("\nStaged integration batch receipts:\n");
            for (task, batch) in staged {
                report.push_str(&format!("- {}: {}@{} (delivery {})\n", task.id, batch.branch, batch.tip, batch.delivered_head));
            }
        }
        // cas-619f: independent QA state per child, including supervisor
        // waivers and their reasons. Omitted entirely when no child has a
        // round, so epics without user-facing work render as before.
        report.push_str(&crate::qa_pass::render_epic_qa_section(
            &self.inner.cas_root,
            &subtasks,
        ));
        // cas-da4b: measured ETA from queued CI rounds and reviews, rendered once for
        // whichever view is returned. Local reads only.
        let default_view = req.full != Some(true) && req.limit.is_none() && req.offset.is_none() && req.summary.is_none();
        let eta = crate::epic_eta::render_epic_eta(
            &self.inner.cas_root,
            &subtasks,
            chrono::Utc::now(),
            if default_view { 3 } else { usize::MAX },
        );
        if !default_view {
            report.push_str(&eta);
        }

        let project_tasks = task_store.list(None).map_err(|error| {
            Self::error(
                ErrorCode::INTERNAL_ERROR,
                format!("Failed to list encode chores: {error}"),
            )
        })?;
        let encode_chores = crate::mcp::tools::core::rules::render_pending_encode_chores(&project_tasks);
        report.push_str(&encode_chores);

        if default_view {
            let count = |state| subtasks.iter().filter(|task| task.status == state).count();
            let unknown = collection.statuses.iter().filter(|row| row.refs_unresolved).count();
            let unmerged = collection.statuses.iter().filter(|row| row.unmerged_count > 0).count();
            let content_issues = collection.statuses.iter().filter(|row| !row.dropped_paths.is_empty() || row.content_check_error.is_some()).count();
            let mut summary = format!(
                "Epic {epic_id}: {} children; {} open, {} in progress, {} blocked, {} awaiting merge, {} terminal\nParent branch: {parent_branch}\nChecked: {}/{}; partial={}\nUnmerged: {unmerged}; unreadable refs: {unknown}; content issues: {content_issues}\nRetained local work: {}; inventory partial={}\n{}\nNext: inspect full detail before merging or closing.\n",
                subtasks.len(), count(cas_types::TaskStatus::Open), count(cas_types::TaskStatus::InProgress),
                count(cas_types::TaskStatus::Blocked), count(cas_types::TaskStatus::AwaitingMerge),
                subtasks.iter().filter(|task| task.is_terminal()).count(),
                collection.statuses.len(), collection.total_children, collection.budget_exhausted,
                retained_tasks.len(), retained.is_partial(),
                shipping,
            );
            summary.push_str(&eta);
            summary.push_str(&stale_base);
            summary.push_str(&encode_chores);
            if !stacked_on.is_empty() {
                let quoted: Vec<_> = stacked_on.iter().map(|branch| format!("'{branch}'")).collect();
                let mut order = quoted.clone();
                order.push(format!("'{parent_branch}'"));
                summary.push_str(&format!(
                    "Stacked on: {} unlanded epic branch(es) — {}\nLanding order: {}\n",
                    stacked_on.len(), quoted.join(" → "), order.join(" → "),
                ));
            }
            if !collection.statuses.is_empty()
                && unmerged == 0 && content_issues == 0
                && unknown == 0 && retained_tasks.is_empty()
                && !retained.is_partial() && !collection.budget_exhausted
            {
                summary.push_str("✓ All child factory branches are merged into the parent epic branch.\n");
            }
            return Ok(Self::success(bounded_tool_summary(&summary, &format!("factory action=epic_status id={epic_id} full=true"))));
        }
        Ok(Self::success(report))
    }

    pub(in crate::mcp::tools::service) async fn factory_focus_epic(
        &self,
        req: FactoryRequest,
    ) -> Result<CallToolResult, McpError> {
        use crate::mcp::host::{McpHost, OperationError};
        use crate::mcp::tools::types::validate_delivery_mode;

        let factory_session = current_factory_session().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                "focus_epic requires an active factory session (CAS_FACTORY_SESSION is not set)",
            )
        })?;
        let requested_delivery_mode = validate_delivery_mode(req.delivery_mode.as_deref())
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;

        let clear = req.clear.unwrap_or(false);
        let epic_id = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if !clear && epic_id.is_none() {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, "focus_epic requires `id=<epic-id>` or `clear=true`"));
        }

        // cas-566b: the body is the operator facade the Commander hub also
        // calls; this arm keeps MCP's request parsing and error codes.
        // cas-5f28: a pinned focus is also a Cassy Cloud claim on the epic,
        // so a supervisor of this repository on another machine sees it, and
        // this one is told when such a peer already works it. Never refused.
        let pinned_epic = (!clear).then(|| epic_id.map(str::to_string)).flatten();
        let cas_root = self.inner.cas_root.clone();
        // The caller's registration, read once: a later reload by ID could
        // publish or claim for a successor that reused it.
        let registration = self.inner.registration();
        let focus_root = self.inner.cas_root.clone();
        let focus_session = factory_session.clone();
        let focus_id = pinned_epic.clone();
        let text = tokio::task::spawn_blocking(move || {
            McpHost::focus_epic(
                &focus_root,
                &focus_session,
                focus_id.as_deref(),
                requested_delivery_mode,
            )
        }).await.map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("focus worker failed: {error}")))?.map_err(
            |error| match error {
                OperationError::Failed(message) => Self::error(ErrorCode::INTERNAL_ERROR, message),
                OperationError::NotFound(message) | OperationError::Invalid(message) => {
                    Self::error(ErrorCode::INVALID_PARAMS, message)
                }
                stale @ OperationError::Stale(_) => {
                    Self::error(ErrorCode::INVALID_PARAMS, stale.to_string())
                }
            },
        )?;
        // cas-f707: peers see the new focus now, not at the next heartbeat.
        // In the background: a slow cloud never delays the focus reply, and
        // the daemon's heartbeat carries a focus change it missed.
        if let Some(agent) = registration.clone() {
            let cas_root = cas_root.clone();
            drop(tokio::task::spawn_blocking(move || {
                crate::cloud::presence::push_agent(&cas_root, &agent)
            }));
        }
        // cas-0078: the focus claim is recorded on the agent, so the daemon
        // renews it while the focus stands; clearing the focus releases it.
        // Both run off the async runtime within a budget.
        let budget = crate::cloud::peer_claims::PeerBudget::default();
        let shared = match (pinned_epic, registration) {
            (Some(epic), Some(agent)) => {
                use crate::cloud::peer_claims::Acquire;
                let claimed = {
                    let epic = epic.clone();
                    let cas_root = cas_root.clone();
                    let agent = agent.clone();
                    budget
                        .run(move || {
                            crate::cloud::peer_claims::claim_epic_focus(&cas_root, &epic, &agent)
                        })
                        .await
                };
                match claimed {
                    Ok(Some(Acquire::PeerHolds(hold))) => {
                        drop(crate::supervisor_notices::remote_focus_conflict(
                            &cas_root, &agent.id, &epic, &hold,
                        ));
                        hold.shared_epic_note(
                            &epic,
                            &crate::mcp::tools::core::guidance::caller_prefix(),
                        )
                    }
                    Ok(Some(Acquire::Unavailable(why))) | Err(why) => format!(
                        "\n\n⚠️  PEERS NOT CHECKED — Cassy Cloud is unreachable ({}), so whether a session on another machine already works {epic} could not be checked.",
                        crate::mcp::tools::truncate_str(&why, 200),
                    ),
                    Ok(_) => String::new(),
                }
            }
            (None, Some(agent)) if clear => {
                let _ = budget
                    .run(move || crate::cloud::peer_claims::release_epic_focus(&cas_root, &agent))
                    .await;
                String::new()
            }
            _ => String::new(),
        };
        Ok(Self::success(format!("{text}{shared}")))
    }
}
