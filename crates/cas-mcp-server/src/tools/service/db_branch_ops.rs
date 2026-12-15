//! `db_branch_create` / `db_branch_show` / `db_branch_delete` (cas-0033,
//! GH #1005 item 3), plus teardown when a task ends.
//!
//! Supervisor-only. The supervisor's `cas serve` runs `neonctl` with its own
//! Neon credential (cas-b3b4a: no Neon MCP upstream), so a worker never holds
//! `NEON_API_KEY` and never sees a connection string: it reads `.env.cas-db`
//! in its own worktree. The provider-independent logic is
//! in [`crate::db_branch`].

use crate::db_branch::{self, DbBranchRecord, note_line, task_ended};
use crate::mcp::tools::service::imports::*;

impl CasService {
    fn db_branch_note(&self, task_id: &str, text: &str) {
        if let Ok(store) = self.inner.open_task_store()
            && let Err(error) = store.append_note(task_id, &note_line(text))
        {
            tracing::warn!(task_id = %task_id, error = %error, "cas-0033: db branch note not recorded");
        }
    }

    /// The worktree `.env.cas-db` goes to: an explicit worker name
    /// (`target`), else the task's assignee.
    fn db_branch_worktree(
        &self,
        task: &cas_types::Task,
        target: Option<&str>,
    ) -> Result<std::path::PathBuf, McpError> {
        let named = target
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| task.assignee.clone())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!(
                        "{} has no assignee; assign a worker first or pass target=<worker name>",
                        task.id
                    ),
                )
            })?;
        db_branch::worker_worktree(&self.inner.cas_root, &named)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))
    }

    /// cas-b3b4a: Neon through `neonctl`, with this process's `NEON_API_KEY`
    /// or else neonctl's own login.
    fn db_branch_api(&self) -> Result<db_branch::NeonCli, McpError> {
        db_branch::NeonCli::from_env().ok_or_else(|| {
            Self::error(
                ErrorCode::INVALID_REQUEST,
                "db_branch needs neonctl: npm install -g neonctl, then neonctl auth (or set NEON_API_KEY)",
            )
        })
    }

    /// cas-f205: the production branch to give a read-only login, when the
    /// project has one and none is recorded yet.
    fn db_readonly_due(&self) -> Option<db_branch::NeonProjectBinding> {
        let binding = db_branch::project_binding(self.inner.cas_root.parent()?).ok()?;
        db_branch::readonly_due(db_branch::load_readonly(&self.inner.cas_root).as_ref(), &binding)
            .then_some(binding)
    }

    /// cas-f205: create the read-only production login with the supervisor's
    /// Neon credential. Runs in the background of a supervisor call and never
    /// fails it; one attempt per `RETRY_AFTER_SECS`.
    async fn db_readonly_ensure(&self, binding: db_branch::NeonProjectBinding) {
        static RESTING_UNTIL: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
        {
            let mut resting = RESTING_UNTIL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = std::time::Instant::now();
            if resting.is_some_and(|until| now < until) {
                return;
            }
            *resting = Some(now + std::time::Duration::from_secs(db_branch::RETRY_AFTER_SECS.unsigned_abs()));
        }
        let api = match self.db_branch_api() {
            Ok(api) => api,
            Err(error) => {
                tracing::warn!(error = %error.message, "cas-f205: no read-only production login: Neon is not reachable");
                return;
            }
        };
        let made = tokio::time::timeout(
            std::time::Duration::from_secs(90),
            db_branch::provision_readonly(&api, &self.inner.cas_root, &binding, chrono::Utc::now()),
        )
        .await;
        match made {
            Ok(Ok(record)) => {
                tracing::info!(project = %record.project_id, branch = %record.branch_id, "cas-f205: read-only production login ready");
            }
            Ok(Err(error)) => tracing::warn!(%error, "cas-f205: no read-only production login yet"),
            Err(_) => tracing::warn!("cas-f205: read-only production login timed out"),
        }
    }

    /// Provision a disposable branch for a task.
    pub(super) async fn db_branch_create(
        &self,
        req: &CoordinationRequest,
    ) -> Result<CallToolResult, McpError> {
        db_branch::role_gate(
            crate::harness_policy::is_supervisor_from_env(),
            "db_branch_create",
        )
        .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let task_id = req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "db_branch_create requires task_id",
                )
            })?;
        let task = self
            .inner
            .open_task_store()?
            .get(task_id)
            .map_err(|error| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("task {task_id}: {error}"),
                )
            })?;
        if matches!(
            task.status,
            cas_types::TaskStatus::Closed | cas_types::TaskStatus::Cancelled
        ) {
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("{task_id} has ended; a disposable branch is only for work in progress"),
            ));
        }
        let worktree = self.db_branch_worktree(&task, req.target.as_deref())?;
        let project_root = self
            .inner
            .cas_root
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| self.inner.cas_root.clone());
        let binding = db_branch::project_binding(&project_root)
            .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        {
            let api = self.db_branch_api()?;
            let record = db_branch::provision(
                &api,
                &self.inner.cas_root,
                &binding,
                task_id,
                &worktree,
                req.branch.as_deref(),
                chrono::Utc::now(),
            )
            .await
            .map_err(|message| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    format!("db_branch_create failed: {message}"),
                )
            })?;
            self.db_branch_note(
                task_id,
                &format!(
                    "created {} ({}) from {} in project {}; {} holds DATABASE_URL (mode 600, git-excluded). It is deleted when {task_id} closes.",
                    record.name,
                    record.branch_id,
                    record.parent_name,
                    record.project_id,
                    record.env_file.display()
                ),
            );
            Ok(Self::success(format!(
                "Created Neon branch {} ({}) for {task_id} from {} ({}).\nThe worker's DATABASE_URL is in {} (mode 600, git-excluded); the connection string is not shown here.\nIt expires in {}h and is deleted when {task_id} closes or is cancelled.",
                record.name,
                record.branch_id,
                record.parent_name,
                record.parent_id,
                record.env_file.display(),
                db_branch::TTL_HOURS,
            )))
        }
    }

    /// What branches exist, per task or for all tasks. Never shows a
    /// connection string.
    pub(super) async fn db_branch_show(
        &self,
        req: &CoordinationRequest,
    ) -> Result<CallToolResult, McpError> {
        db_branch::role_gate(
            crate::harness_policy::is_supervisor_from_env(),
            "db_branch_show",
        )
        .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let all = match req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(task_id) => vec![(
                task_id.to_string(),
                db_branch::load(&self.inner.cas_root, task_id),
            )],
            None => db_branch::load_all(&self.inner.cas_root),
        };
        let mut out = String::new();
        for (task_id, records) in &all {
            let shown: Vec<&DbBranchRecord> = records
                .iter()
                .filter(|record| req.task_id.is_some() || record.is_open())
                .collect();
            if shown.is_empty() {
                continue;
            }
            out.push_str(&format!("{task_id}:\n"));
            for record in shown {
                out.push_str(&db_branch::render_record(record));
                out.push('\n');
            }
        }
        if out.is_empty() {
            out.push_str("No disposable database branches recorded.\n");
        }
        Ok(Self::success(out))
    }

    /// Delete a task's branches now (all open ones, or `id=<branch id>`).
    pub(super) async fn db_branch_delete(
        &self,
        req: &CoordinationRequest,
    ) -> Result<CallToolResult, McpError> {
        db_branch::role_gate(
            crate::harness_policy::is_supervisor_from_env(),
            "db_branch_delete",
        )
        .map_err(|message| Self::error(ErrorCode::INVALID_PARAMS, message))?;
        let task_id = req
            .task_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "db_branch_delete requires task_id",
                )
            })?;
        let only = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let report = self
            .db_branch_teardown(task_id, |record| {
                only.as_deref()
                    .is_none_or(|id| record.branch_id == id || record.name == id)
            })
            .await?;
        let text = self.db_branch_report_text(task_id, &report, "deleted on request");
        Ok(Self::success(text))
    }

    async fn db_branch_teardown(
        &self,
        task_id: &str,
        select: impl Fn(&DbBranchRecord) -> bool,
    ) -> Result<db_branch::TeardownReport, McpError> {
        {
            let api = self.db_branch_api()?;
            db_branch::teardown(
                &api,
                &self.inner.cas_root,
                task_id,
                select,
                chrono::Utc::now(),
            )
            .await
            .map_err(|message| Self::error(ErrorCode::INTERNAL_ERROR, message))
        }
    }

    fn db_branch_report_text(
        &self,
        task_id: &str,
        report: &db_branch::TeardownReport,
        why: &str,
    ) -> String {
        let mut lines = Vec::new();
        for record in &report.deleted {
            let line = format!("deleted {} ({}): {why}", record.name, record.branch_id);
            self.db_branch_note(task_id, &line);
            lines.push(line);
        }
        for (record, error) in &report.failed {
            let line = format!(
                "could not delete {} ({}): {error}; it stays queued and is retried on the supervisor's next call",
                record.name, record.branch_id
            );
            self.db_branch_note(task_id, &line);
            lines.push(line);
        }
        if lines.is_empty() {
            format!("{task_id} has no open disposable database branch to delete.")
        } else {
            lines.join("\n")
        }
    }

    /// Called after a task close or cancel succeeds. Deletes the task's
    /// branches when this caller can reach Neon (the supervisor); otherwise
    /// queues them for the supervisor. Never fails the close.
    pub(super) async fn db_branch_after_task_end(&self, task_id: &str) {
        if db_branch::load(&self.inner.cas_root, task_id)
            .iter()
            .all(|record| !record.is_open())
        {
            return;
        }
        let tasks = self.inner.open_task_store().ok();
        if !task_ended(tasks.as_ref(), task_id) {
            // Parked for merge, awaiting verification, and so on: not ended yet.
            return;
        }
        if crate::harness_policy::is_supervisor_from_env()
            && let Ok(report) = self.db_branch_teardown(task_id, |_| true).await
        {
            let _ = self.db_branch_report_text(task_id, &report, "its task ended");
            return;
        }
        match db_branch::mark_pending_delete(&self.inner.cas_root, task_id) {
            Ok(marked) if !marked.is_empty() => {
                let names: Vec<String> = marked
                    .iter()
                    .map(|record| format!("{} ({})", record.name, record.branch_id))
                    .collect();
                self.db_branch_note(
                    task_id,
                    &format!(
                        "queued for deletion: {}. The supervisor's next coordination call deletes it.",
                        names.join(", ")
                    ),
                );
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(task_id = %task_id, error = %error, "cas-0033: could not queue db branch deletion");
            }
        }
    }

    /// Supervisor-side sweep: delete queued branches, branches whose task has
    /// ended, and branches whose worktree is gone (after `worktree_cleanup`);
    /// also starts the read-only production login when it is due. Cheap when
    /// nothing is due; a failure waits `RETRY_AFTER_SECS`.
    pub(super) async fn db_branch_sweep(&self) {
        if !crate::harness_policy::is_supervisor_from_env() {
            return;
        }
        if let Some(binding) = self.db_readonly_due() {
            let this = self.clone();
            tokio::spawn(async move { this.db_readonly_ensure(binding).await });
        }
        let all = db_branch::load_all(&self.inner.cas_root);
        if all
            .iter()
            .all(|(_, records)| records.iter().all(|record| !record.is_open()))
        {
            return;
        }
        let tasks = self.inner.open_task_store().ok();
        let now = chrono::Utc::now();
        for (task_id, records) in &all {
            let ended = task_ended(tasks.as_ref(), task_id);
            if !records
                .iter()
                .any(|record| db_branch::due_for_sweep(record, ended, now))
            {
                continue;
            }
            let why = if ended {
                "its task ended"
            } else {
                "it was queued or its worktree is gone"
            };
            match self
                .db_branch_teardown(task_id, |record| {
                    db_branch::due_for_sweep(record, ended, now)
                })
                .await
            {
                Ok(report) => {
                    let _ = self.db_branch_report_text(task_id, &report, why);
                }
                Err(error) => {
                    tracing::warn!(task_id = %task_id, error = %error.message, "cas-0033: db branch sweep skipped");
                    return;
                }
            }
        }
    }

    /// `gc_report` section: open branches past their task, worktree or TTL.
    pub(super) fn db_branch_gc_section(&self) -> String {
        let all = db_branch::load_all(&self.inner.cas_root);
        let tasks = self.inner.open_task_store().ok();
        let flags = db_branch::gc_flags(
            &all,
            |task_id| task_ended(tasks.as_ref(), task_id),
            chrono::Utc::now(),
        );
        if flags.is_empty() {
            return String::new();
        }
        let mut out = format!(
            "\nDisposable database branches needing attention ({}):\n",
            flags.len()
        );
        for flag in flags {
            out.push_str(&format!("  {flag}\n"));
        }
        out.push_str("Delete with `factory action=db_branch_delete task_id=<id>`; the supervisor's calls also retry queued deletions.\n");
        out
    }
}
