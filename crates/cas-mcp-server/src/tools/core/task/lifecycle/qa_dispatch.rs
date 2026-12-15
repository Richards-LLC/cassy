//! Legacy QA round upkeep: claiming a round when its reviewer starts the QA
//! work item, and waiving or cancelling rounds. A park no longer opens a
//! round; nothing here gates a merge or a close.

use std::path::Path;

use crate::mcp::tools::core::imports::*;
use crate::qa_pass::QA_PASS_LABEL;
use cas_types::QaPass;

fn is_ancestor(repo: &Path, commit: &str, target: &str) -> bool {
    crate::bounded_process::Command::new("git")
        .args(["merge-base", "--is-ancestor", commit, target])
        .current_dir(repo)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The target ref to classify a delivery against (cas-3760, GH #1066): the
/// fresher of the local branch and `origin/<target>`. A stale local target
/// puts the merge-base before commits the delivery already absorbed, so an
/// unrelated `.scss` change on the target counted as this task's and marked a
/// CI-only delivery user-facing. The close gate reads origin the same way
/// (`live_target_ref`); a local target ahead of origin (merged here, not yet
/// pushed) is kept, so neither side's newer history is lost.
pub(crate) fn freshest_target_ref(repo: &Path, target_branch: &str) -> String {
    let origin = format!("origin/{target_branch}");
    let Some(origin_sha) = super::close_ops::resolve_branch_sha(repo, &origin) else {
        return target_branch.to_string();
    };
    match super::close_ops::resolve_branch_sha(repo, target_branch) {
        Some(local_sha) if is_ancestor(repo, &origin_sha, &local_sha) => target_branch.to_string(),
        _ => origin,
    }
}

impl CasCore {
    /// The caller's QA identity: its registered name (what `task.assignee`
    /// and therefore `implementer_agent_id` hold) plus its session id. The
    /// no-self-review comparison must see both spellings.
    pub(crate) fn qa_caller_identity(&self) -> Result<(String, String), McpError> {
        let id = self.get_agent_id()?;
        let name = self
            .open_agent_store()
            .ok()
            .and_then(|store| store.get(&id).ok())
            .map(|agent| agent.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| id.clone());
        Ok((name, id))
    }

    /// cas-619f: starting a QA work item claims its round for the caller,
    /// and refuses the delivery's implementer (under either identity).
    pub(crate) fn claim_qa_round_on_start(&self, qa_task: &Task, principal: Option<&str>) -> Result<Option<String>, McpError> {
        if !qa_task.labels.iter().any(|label| label == QA_PASS_LABEL) {
            return Ok(None);
        }
        let (name, id) = match principal {
            Some(id) => (self.open_agent_store()?.get(id)
                .map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e.to_string()))?.name, id.to_string()),
            None => self.qa_caller_identity()?,
        };
        let reject = |error: cas_store::StoreError| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(crate::gates::tag("G-17", format!("Cannot start QA task {}: {error}", qa_task.id))),
            data: None,
        };
        // Check the session id too: an assignee recorded as an id must not
        // slip past a name-only comparison.
        cas_store::assert_may_review_qa_task(&self.cas_root, &qa_task.id, &id).map_err(reject)?;
        let Some(pass) =
            cas_store::assert_may_review_qa_task(&self.cas_root, &qa_task.id, &name).map_err(reject)?
        else {
            return Ok(None);
        };
        if !pass.state.is_active() {
            return Ok(Some(format!(
                "\nQA round {} is {} — nothing to review; ask the supervisor for the current round.",
                pass.id, pass.state
            )));
        }
        // cas-d5c1 (GH #1023 finding 6): check the reviewer's credentials,
        // env files and test-account capacity before the round is claimed,
        // so a setup gap is a clear blocker instead of a stalled round.
        let preflight = self.qa_reviewer_preflight(qa_task, &pass);
        // gate[G-17 start]: QA preflight blocked (QA round claim at start)
        if let Some(report) = preflight.as_ref().filter(|report| !report.is_ready()) {
            return Err(McpError {
                code: ErrorCode::INVALID_PARAMS,
                message: Cow::from(crate::gates::tag("G-17", format!(
                    "QA PREFLIGHT BLOCKED: {} was not started and round {} for {} @{} was not \
                     claimed, because this reviewer's environment is not ready:\n{}\n\
                     Tell the supervisor: `{}coordination action=message target=supervisor \
                     blocker=true summary=\"QA preflight blocked {}\" message=\"...\"` with the \
                     lines above, then start {} again once they are fixed.",
                    qa_task.id,
                    pass.round,
                    pass.task_id,
                    pass.head8(),
                    report.render(),
                    crate::mcp::tools::core::guidance::caller_prefix(),
                    qa_task.id,
                    qa_task.id,
                ))),
                data: None,
            });
        }
        let claimed = cas_store::claim_qa_pass(&self.cas_root, &pass.task_id, &name, chrono::Utc::now())
            .map_err(reject)?;
        crate::qa_pass::sync::record(&self.cas_root, &pass.task_id)
            .map_err(|error| reject(cas_store::StoreError::Other(error.to_string())))?;
        let preflight_note = preflight
            .map(|report| format!("\nQA preflight:\n{}", report.render()))
            .unwrap_or_default();
        Ok(Some(format!(
            "\nIndependent QA round {} claimed for {} @{} — you are the reviewer; deadline {}.{preflight_note}",
            claimed.round,
            claimed.task_id,
            claimed.head8(),
            claimed.deadline_at.to_rfc3339()
        )))
    }

    /// cas-d5c1: the project's QA preflight for this reviewer, or `None` when
    /// the project declares none. The report is also recorded on the QA work
    /// item; it holds no secret values (see `qa_pass::preflight`).
    fn qa_reviewer_preflight(
        &self,
        qa_task: &Task,
        pass: &QaPass,
    ) -> Option<crate::qa_pass::preflight::PreflightReport> {
        let config = crate::config::Config::load(&self.cas_root).ok()?;
        let qa = config.qa();
        let repo_root = super::close_ops::resolve_close_gate_repo_root(&self.cas_root)
            .unwrap_or_else(|_| {
                self.cas_root
                    .parent()
                    .unwrap_or(&self.cas_root)
                    .to_path_buf()
            });
        let report = crate::qa_pass::preflight::run(
            &qa,
            &repo_root,
            crate::qa_pass::preflight::PreflightContext {
                delivery_task: &pass.task_id,
                qa_task: &qa_task.id,
                head: &pass.bound_head,
            },
        )?;
        if let Ok(store) = self.open_task_store() {
            let note = format!(
                "[{}] QA preflight for round {} @{}: {}\n{}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                pass.round,
                pass.head8(),
                if report.is_ready() {
                    "ready"
                } else {
                    "BLOCKED"
                },
                report.render()
            );
            let _ = store.append_note(&qa_task.id, &note);
        }
        Some(report)
    }

    /// cas-7877, cas-54b0: a cancelled QA work item's round will never be
    /// reviewed. Withdraw it by the round's own link to the work item, not
    /// by the item's label, and report what changed.
    pub(crate) fn withdraw_round_of_cancelled_qa_task(
        &self,
        qa_task_id: &str,
        reason: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> String {
        match cas_store::withdraw_qa_pass_for_qa_task(
            &self.cas_root,
            qa_task_id,
            &format!("QA task {qa_task_id} cancelled: {reason}"),
            now,
        ) {
            Ok(Some(pass)) => {
                if let Err(error) = crate::qa_pass::sync::record(&self.cas_root, &pass.task_id) {
                    return format!(" QA withdrawal sync receipt failed: {error}");
                }
                format!(
                " Independent QA round {} (pass {}) for {} @{} withdrawn.",
                pass.round,
                pass.id,
                pass.task_id,
                pass.head8()
            )
            },
            Ok(None) => String::new(),
            Err(error) => format!(
                " ⚠️ Its independent QA round could not be withdrawn: {error}. A supervisor can qa_waive it."
            ),
        }
    }

    /// Tell the reviewer of a superseded round to stop (cas-ce39).
    // gate[N-22 notice]: QA round superseded
    fn notify_superseded_reviewer(&self, retired: &QaPass, reviewer: &str, next_desc: &str) -> String {
        let queue = match crate::store::open_prompt_queue_store(&self.cas_root) {
            Ok(queue) => queue,
            Err(error) => {
                return format!(
                    " Reviewer {reviewer} could NOT be told (prompt queue unavailable: {error}); message them."
                );
            }
        };
        let body = format!(
            "STOP reviewing {task} @{old}: independent QA round {round} (pass {pass}) is superseded \
             because the implementer re-parked the delivery at a new tip. Do not record a verdict for \
             the old tip. Its QA task is cancelled. The review continues as {next_desc}; the \
             supervisor assigns it.",
            task = retired.task_id,
            old = retired.head8(),
            round = retired.round,
            pass = retired.id,
        );
        let source = format!(
            "{}superseded:{}",
            super::supervisor_push::QA_DISPATCH_SOURCE_PREFIX,
            retired.id
        );
        let factory_session = std::env::var("CAS_FACTORY_SESSION").ok();
        match queue.enqueue_idempotent(
            &source,
            reviewer,
            &body,
            factory_session.as_deref(),
            Some(&format!("QA round superseded: {}", retired.task_id)),
            Some(cas_store::NotificationPriority::High),
            &source,
            Some(&cas_store::QueueOrigin::Daemon),
        ) {
            Ok(_) => format!(" Reviewer {reviewer} told to stop."),
            Err(error) => {
                tracing::warn!(pass_id = %retired.id, error = %error, "cas-ce39: superseded-round notice not queued");
                format!(" Reviewer {reviewer} could NOT be told ({error}); message them.")
            }
        }
    }

}

impl CasCore {
    /// Both explicit waivers and close overrides retire the superseded work.
    pub(crate) fn waive_qa_round(
        &self, task_id: &str, supervisor: &str, implementer: &str,
        branch: &str, head: &str, reason: &str,
    ) -> cas_store::Result<(QaPass, String)> {
        let (waived, retired) = cas_store::waive_qa_pass_reporting_superseded(
            &self.cas_root, task_id, supervisor, implementer, branch, head, reason,
            chrono::Utc::now(),
        )?;
        let mut status = String::new();
        if let Some(retired) = retired {
            let reason = format!("Independent QA round {} for {} superseded by supervisor {}'s logged waiver {}: {}",
                retired.id, task_id, supervisor, waived.id, reason.trim());
            status = self.cancel_qa_task_with_reason(&retired, &reason, Some(task_id.into()));
            if let Some(reviewer) = retired.reviewer_agent_id.as_deref() {
                status.push_str(&self.notify_superseded_reviewer(
                    &retired, reviewer, &format!("logged supervisor waiver {}", waived.id),
                ));
            }
        }
        crate::qa_pass::sync::record(&self.cas_root, task_id)
            .map_err(|error| cas_store::StoreError::Other(error.to_string()))?;
        Ok((waived, status))
    }

    /// Explicit repair only; queue/status reads never call this bounded path.
    pub(crate) fn reconcile_obsolete_qa_tasks(
        &self, delivery: &str, limit: usize, supervisor: &str,
    ) -> cas_store::Result<Vec<String>> {
        let passes = cas_store::obsolete_qa_task_passes(&self.cas_root, delivery, limit)?;
        let store = self.open_task_store().map_err(|error| cas_store::StoreError::Other(error.to_string()))?;
        let mut cancelled = Vec::new();
        for pass in passes {
            let id = pass.qa_task_id.as_deref().expect("obsolete selection has a child");
            let reason = format!("Supervisor {supervisor} reconciled obsolete independent QA pass {} ({}) for closed delivery {delivery}; existing findings and evidence retained.",
                pass.id, pass.state);
            let receipt = self.cancel_qa_task_with_reason(&pass, &reason, Some(delivery.into()));
            if store.get(id)?.status != TaskStatus::Cancelled {
                return Err(cas_store::StoreError::Other(format!(
                    "QA reconciliation stopped after retiring {} child(ren): {receipt}; {id} was not retired. Re-read qa_status before retrying.", cancelled.len()
                )));
            }
            cancelled.push(id.to_owned());
            if let Some(reviewer) = pass.reviewer_agent_id.as_deref() {
                self.notify_superseded_reviewer(&pass, reviewer, "the delivery's existing QA decision");
            }
        }
        Ok(cancelled)
    }

    /// Cancel the QA work item of a withdrawn round (cas-5c38) so no
    /// reviewer is spawned for a pass that no longer binds the delivery.
    pub(crate) fn cancel_withdrawn_qa_task(&self, pass: &QaPass, reason: &str) -> String {
        if let Err(error) = crate::qa_pass::sync::record(&self.cas_root, &pass.task_id) {
            return format!("QA withdrawal sync receipt failed: {error}");
        }
        let close_reason = format!(
            "Independent QA round {} for {} @{} withdrawn: {}",
            pass.round,
            pass.task_id,
            pass.head8(),
            reason.trim()
        );
        self.cancel_qa_task_with_reason(pass, &close_reason, None)
    }

    /// Cancel a round's QA work item with a full close reason, pointing at
    /// the work item that replaces it when there is one (cas-ce39).
    pub(crate) fn cancel_qa_task_with_reason(
        &self,
        pass: &QaPass,
        close_reason: &str,
        superseded_by: Option<String>,
    ) -> String {
        let Some(qa_task_id) = pass.qa_task_id.as_deref() else {
            return String::new();
        };
        let Ok(store) = self.open_task_store() else {
            return format!(" QA task {qa_task_id} could not be closed (task store unavailable).");
        };
        let Ok(mut qa_task) = store.get(qa_task_id) else {
            return String::new();
        };
        if qa_task.is_terminal() {
            return String::new();
        }
        if !qa_task.labels.iter().any(|label| label == QA_PASS_LABEL) {
            return format!(" QA task {qa_task_id} retained: it is not labeled as a QA work item.");
        }
        match cas_store::qa_task_has_current_round(&self.cas_root, qa_task_id) {
            Ok(true) => return format!(" QA task {qa_task_id} retained: a current round still uses it."),
            Ok(false) => {}
            Err(error) => return format!(" QA task {qa_task_id} could not be cancelled: {error}"),
        }
        let expected = qa_task.clone();
        let now = chrono::Utc::now();
        qa_task.status = TaskStatus::Cancelled;
        qa_task.closed_at = Some(now);
        qa_task.terminal_outcome =
            Some(cas_types::TaskTerminalOutcome::Cancelled { superseded_by });
        qa_task.close_reason = Some(close_reason.to_string());
        qa_task.pending_verification = false;
        match store.update_if_current(&qa_task, &expected) {
            Ok(_) => format!(" QA task {qa_task_id} cancelled."),
            Err(error) => format!(" QA task {qa_task_id} could not be cancelled: {error}"),
        }
    }
}
