//! Task ready and start entry points, and the start-response helpers.
use super::*;

/// cas-5f28: refusal for a start whose task a peer on another machine holds.
// gate-audit[forward]: G-15 Pure renderer; task-start caller tags the peer-claim refusal.
pub(super) fn peer_claim_refusal(task_id: &str, hold: &crate::cloud::peer_claims::PeerHold) -> String {
    let prefix = crate::mcp::tools::core::guidance::caller_prefix();
    format!(
        "⛔ HELD BY A PEER — task {task_id} is claimed by {} (a session of this repository on another machine or clone) until {}.\n\
         Starting it here would duplicate their work. Ask them first: \
         {prefix}coordination action=message target={} summary=\"{task_id}\" message=\"Are you still on {task_id}? I'd like to take it.\"\n\
         If it is safe to take over (they stopped, or the operator decided): \
         {prefix}task action=start id={task_id} force=true",
        hold.describe(),
        hold.until(),
        hold.name(),
    )
}

fn needs_target_footer(needs_target: &[(Task, String)]) -> String {
    const NAMED: usize = 10;
    if needs_target.is_empty() {
        return String::new();
    }
    let prefix = crate::mcp::tools::core::guidance::caller_prefix();
    let mut footer = format!(
        "\nNeeds a target ({})\nLand or refresh the lane, or retarget with `{prefix}task action=update id=<id> target_branch=<trunk>`.\n",
        needs_target.len(),
    );
    for (task, why) in needs_target.iter().take(NAMED) {
        footer.push_str(&format!("- [{}] P{} {} - {} ({why})\n", task.id, task.priority.0, task.task_type, task.title));
    }
    if needs_target.len() > NAMED {
        footer.push_str(&format!("…and {} more\n", needs_target.len() - NAMED));
    }
    footer
}

/// cas-5f28: advisory when a peer on another machine works the same epic.
pub(super) fn shared_epic_note(epic_id: &str, hold: &crate::cloud::peer_claims::PeerHold) -> String {
    hold.shared_epic_note(epic_id, &crate::mcp::tools::core::guidance::caller_prefix())
}

pub(super) fn no_code_external_ref_guidance(task: &Task) -> String {
    if task.execution_note.as_deref() != Some("no-code") {
        return String::new();
    }
    let [title, schema] = crate::qa_ledger::DECLARATION_MARKERS;
    format!(
        "\n\n📎 No-code close requirement: record a non-empty portable `external_ref` for the produced report/artifact before closing. Local absolute paths and secret-shaped values are not durable proof references.\n\
         QA ledger: a `LEDGER.md` in the task artifacts must pass `cas qa ledger check` only when it declares the canonical QA matrix with a `{title}` title, a `{schema}` header or the matrix header row; any other report is not parsed as QA evidence."
    )
}

/// Task start carries the no-code close requirement, or for any other task
/// the one-line test principle (cas-5a52).
pub(super) fn start_guidance(task: &Task) -> String {
    let no_code = no_code_external_ref_guidance(task);
    if no_code.is_empty() {
        format!("\n\n🧪 {}", crate::task_assignment::TEST_PRINCIPLE)
    } else {
        no_code
    }
}

impl CasCore {
    /// List ready tasks
    pub async fn cas_task_ready(
        &self,
        Parameters(req): Parameters<TaskReadyBlockedRequest>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(hold) = cas_store::project_hold::notice(&self.cas_root) {
            return Ok(Self::success(hold));
        }
        let task_store = self.open_task_store()?;

        let (mut tasks, mut needs_target) = super::super::list_ready_tasks(&self.cas_root, task_store.as_ref())
            .map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to list ready tasks: {e}")),
                data: None,
            })?;
        if let Some(ref epic_id) = req.epic {
            let subtask_ids = task_store
                .get_subtasks(epic_id)
                .map_err(|e| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("Failed to get subtasks for epic {epic_id}: {e}")),
                    data: None,
                })?
                .into_iter()
                .map(|task| task.id)
                .collect::<std::collections::HashSet<_>>();
            tasks.retain(|task| subtask_ids.contains(&task.id));
            needs_target.retain(|(task, _)| subtask_ids.contains(&task.id));
        }

        for task in &mut tasks { crate::finding_triage::apply(&self.cas_root, task); }

        let project_scope = super::super::ProjectScope::current(&self.cas_root);
        let hidden_foreign = if req.include_foreign {
            0
        } else {
            tasks
                .iter()
                .filter(|task| !project_scope.shows(task))
                .count()
        };
        if !req.include_foreign {
            tasks.retain(|task| project_scope.shows(task));
            needs_target.retain(|(task, _)| project_scope.shows(task));
        }
        let needs_target_footer = needs_target_footer(&needs_target);

        // Apply sorting. cas-06f9 (GH #104): unspecified means priority order
        // here, not creation order — this is the "what should I pick up next"
        // surface, and incidental ordering combined with the cap below is what
        // buried thirteen ready P0s behind P2/P3 follow-ups.
        let sort_opts = crate::mcp::tools::ready_blocked_sort_options(
            req.sort.as_deref(),
            req.sort_order.as_deref(),
        );
        sort_tasks(&mut tasks, &sort_opts);

        if tasks.is_empty() {
            let msg = if req.epic.is_some() {
                "No ready tasks in this epic"
            } else {
                "No ready tasks"
            };
            let mut output = msg.to_string();
            output.push_str(&needs_target_footer);
            if let Some(footer) = super::super::foreign_tasks_hidden_footer(hidden_foreign) {
                output.push_str("\n");
                output.push_str(&footer);
            }
            return Ok(Self::success(output));
        }

        // cas-06f9 (GH #104): the cap stays (an unbounded dump is its own
        // problem) but it is no longer silent — the header carries the true
        // total and the footer says how to see the rest. "Ready tasks (10)"
        // read as a drained queue when 30 were waiting.
        let limit = req.limit.unwrap_or(10);
        let total = tasks.len();
        let shown = total.min(limit);
        let mut output =
            crate::mcp::tools::truncated_list_header("Ready tasks", total, shown, &sort_opts);
        for task in tasks.iter().take(limit) {
            let open_blocker_ids = super::super::open_blocker_ids(task_store.as_ref(), &task.id)?;
            let blocker_warning = if open_blocker_ids.is_empty() {
                String::new()
            } else {
                format!(
                    " ⚠️ open blockers: {}",
                    open_blocker_ids.join(", ")
                )
            };
            output.push_str(&format!(
                "- [{}] P{} {} - {}{}\n",
                task.id, task.priority.0, task.task_type, task.title, blocker_warning
            ));
        }
        output.push_str(&crate::mcp::tools::truncated_list_footer(total, shown));
        output.push_str(&needs_target_footer);
        if let Some(footer) = super::super::foreign_tasks_hidden_footer(hidden_foreign) {
            output.push_str("\n");
            output.push_str(&footer);
        }

        Ok(Self::success(output))
    }

    /// Start a task
    pub async fn cas_task_start(
        &self,
        Parameters(req): Parameters<IdRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_start_with_options(Parameters(TaskStartRequest {
            id: req.id,
            brief: None,
            force: None,
        }))
        .await
    }

    /// Start a task with optional context-affordable output.
    pub async fn cas_task_start_with_options(
        &self,
        Parameters(req): Parameters<TaskStartRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.start_task_and_refresh_worker_launch(req, None).await
    }

    pub(crate) async fn task_start_for_queue(
        &self, req: TaskStartRequest, principal: crate::worker_task_queue::QueueStartPrincipal<'_>,
    ) -> Result<CallToolResult, McpError> {
        self.start_task_and_refresh_worker_launch(req, Some(principal)).await
    }

    async fn start_task_and_refresh_worker_launch(
        &self, req: TaskStartRequest, principal: Option<crate::worker_task_queue::QueueStartPrincipal<'_>>,
    ) -> Result<CallToolResult, McpError> {
        let worker = principal.as_ref().map(|principal| principal.agent().clone());
        let task_id = req.id.clone();
        let mut result = self.start_task_with_principal(req, principal).await?;
        let worker = match worker {
            Some(worker) => Some(worker),
            None => self.get_agent_id().ok().and_then(|id| self.open_agent_store().ok()?.get(&id).ok()),
        };
        if result.is_error != Some(true)
            && let Some(worker) = worker
            && let Some(text) = crate::worker_sandbox_profile::refresh_worker_launch(&self.cas_root, &worker, &task_id)
        {
            result.content.push(rmcp::model::ContentBlock::text(text));
        }
        Ok(result)
    }
}
