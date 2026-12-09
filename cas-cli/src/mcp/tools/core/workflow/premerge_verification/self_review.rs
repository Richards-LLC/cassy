use super::*;
use crate::mcp::tools::VerificationAddRequest;
use cas_types::{AgentRole, TaskStatus, VerificationProofBoundary};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Request {
    task_id: String,
    dispatch_id: String,
    close_reason: String,
    delivery_cycle: u32,
}

fn request_path(root: &Path, dispatch: &str) -> PathBuf {
    root.join("verification-runs")
        .join(dispatch)
        .join("self-review.json")
}

fn latest_path(root: &Path, task: &str) -> PathBuf {
    root.join("worker-self-reviews")
        .join(format!("{task}.json"))
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub(crate) fn is_dispatch(root: &Path, dispatch: &str) -> Result<bool, String> {
    Ok(cas_store::verification_dispatch_is_self_review(root, dispatch))
}

fn result_path(root: &Path, dispatch: &str) -> PathBuf {
    request_path(root, dispatch).with_file_name("self-verdict.json")
}

pub(super) fn record(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    child: &str,
    request: &VerificationAddRequest,
) -> Result<(), String> {
    let current = cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id)
        .map_err(|e| e.to_string())?;
    if current.state != cas_types::VerificationDispatchState::Claimed
        || current.verifier_agent_id.as_deref() != Some(child)
        || current.deadline_at <= chrono::Utc::now()
        || !automatic::owns(&core.cas_root, &current)
    {
        return Err("worker_self_review_claim_changed".into());
    }
    let mut verdict = super::super::verification_tools::review_content(core, request)?;
    verdict.id = format!("self-{}", dispatch.id);
    verdict.confidence = request.confidence;
    verdict.duration_ms = (chrono::Utc::now() - dispatch.requested_at)
        .num_milliseconds()
        .try_into()
        .ok();
    verdict.dispatch_id = Some(dispatch.id.clone());
    verdict.set_agent(child.into());
    let path = result_path(&core.cas_root, &dispatch.id);
    crate::cli::integrate::fs::atomic_write(
        &path,
        &serde_json::to_string(&verdict).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    cas_store::invalidate_verification_dispatch_for_repository_drift(&core.cas_root, &dispatch.id)
        .map_err(|e| e.to_string())?;
    attention(
        core,
        dispatch,
        &format!(
            "Worker self-review {}: {}. Findings: {}. Read verification action=self_review task_id={} before parking.",
            verdict.status,
            verdict.summary,
            serde_json::to_string(&verdict.issues).map_err(|e| e.to_string())?,
            dispatch.task_id
        ),
    )
}

pub(super) fn attention(
    core: &CasCore,
    dispatch: &VerificationDispatch,
    detail: &str,
) -> Result<(), String> {
    let queue = crate::store::open_prompt_queue_store(&core.cas_root).map_err(|e| e.to_string())?;
    let worker = core
        .open_agent_store()
        .map_err(|e| e.to_string())?
        .get(&dispatch.requester_agent_id)
        .map_err(|e| e.to_string())?;
    queue
        .enqueue_idempotent(
            "supervisor",
            &worker.name,
            detail,
            worker.factory_session.as_deref(),
            Some("Worker self-review"),
            Some(cas_store::NotificationPriority::Normal),
            &format!("worker-self-review:{}:{detail}", dispatch.id),
            Some(&cas_store::QueueOrigin::Daemon),
        )
        .map_err(|e| e.to_string())?;
    crate::ui::factory::daemon::runtime::delivery::wake_daemon_after_enqueue(&core.cas_root);
    Ok(())
}

// gate[G-170 notice]: Advisory worker self-review at the delivered source and review context
pub(crate) fn park_advisory(
    core: &CasCore,
    task: &Task,
    source: &str,
    reason: &str,
) -> Option<String> {
    let check = || -> Result<Option<String>, String> {
        let Ok(id) = core.get_registered_agent_id_read_only() else {
            return Ok(None);
        };
        let actor = core
            .open_agent_store()
            .map_err(|e| e.to_string())?
            .get(&id)
            .map_err(|e| e.to_string())?;
        if actor.role != AgentRole::Worker
            || ![Some(actor.id.as_str()), Some(actor.name.as_str())]
                .contains(&task.assignee.as_deref())
            || (actor.factory_session.is_none()
                && std::env::var("CAS_FACTORY_MODE").as_deref() != Ok("1"))
            || !core.load_config().verification_enabled()
            || task.execution_note.as_deref() == Some("no-code")
        {
            return Ok(None);
        }
        review_receipt(core, task, source, reason).map(Some)
    };
    match check() {
        Ok(receipt) => receipt,
        Err(detail) => {
            tracing::warn!(task_id = %task.id, %detail, "worker self-review advisory; park proceeds");
            let recorded = crate::store::open_event_store(&core.cas_root)
                .map_err(|error| error.to_string())
                .and_then(|store| crate::gates::facts::record_allowed(
                    store.as_ref(), &["G-170"], Some(&task.id),
                    &core.get_registered_agent_id_read_only().unwrap_or_default(), "mcp", &detail,
                ).map_err(|error| error.to_string()));
            let mut note = format!("SELF_REVIEW_ADVISORY: {detail}");
            if let Err(error) = recorded {
                tracing::warn!(task_id = %task.id, %error, "worker self-review advisory count unavailable");
                note.push_str(&format!("; count unavailable: {error}"));
            }
            Some(note)
        }
    }
}

pub(crate) fn review_receipt(
    core: &CasCore,
    task: &Task,
    source: &str,
    reason: &str,
) -> Result<String, String> {
    let request: Request = read(&latest_path(&core.cas_root, &task.id))?
        .ok_or("worker_self_review_missing")?;
    let dispatch = cas_store::get_verification_dispatch(&core.cas_root, &request.dispatch_id)
        .map_err(|e| e.to_string())?;
    let candidate = candidate_for_dispatch(&core.cas_root, &dispatch)?
        .ok_or("worker_self_review_candidate_missing")?;
    let mut reviewed = task.clone();
    reviewed.deliverables.parked_close_reason = Some(reason.trim().into());
    if request.task_id != task.id
        || request.delivery_cycle != task.deliverables.delivery_cycle
        || request.close_reason != reason.trim()
        || candidate.source_sha != source
        || context_digest(&core.cas_root, &reviewed)? != candidate.context_digest
    {
        return Err("worker_self_review_stale: source or review context changed".into());
    }
    candidate.validate(&core.cas_root, &reviewed)?;
    let verdict: Verification = read(&result_path(&core.cas_root, &dispatch.id))?
        .ok_or("worker_self_review_pending")?;
    if verdict.status != VerificationStatus::Approved {
        return Err(format!(
            "worker_self_review_failed: {}: {}. Findings: {}",
            verdict.status,
            verdict.summary,
            serde_json::to_string(&verdict.issues).map_err(|e| e.to_string())?
        ));
    }
    if dispatch.state != cas_types::VerificationDispatchState::Invalidated {
        return Err("worker_self_review_pending: verdict retirement incomplete".into());
    }
    Ok(format!(
        "SELF_REVIEW: dispatch={} source={} status={} receipt={}",
        dispatch.id,
        source,
        verdict.status,
        result_path(&core.cas_root, &dispatch.id).display()
    ))
}

impl CasCore {
    pub(crate) fn worker_self_review(
        &self,
        task_id: &str,
        head: Option<&str>,
        summary: Option<&str>,
    ) -> Result<CallToolResult, McpError> {
        self.worker_self_review_with(task_id, head, summary, |core, task, dispatch| {
            core.emit_premerge_review_handoff(task, dispatch)?;
            Ok(())
        })
    }

    pub(crate) fn worker_self_review_with(
        &self,
        task_id: &str,
        head: Option<&str>,
        summary: Option<&str>,
        launch: impl FnOnce(&Self, &Task, &VerificationDispatch) -> Result<(), McpError>,
    ) -> Result<CallToolResult, McpError> {
        let tasks = self.open_task_store()?;
        let task = tasks.get(task_id).map_err(fail)?;
        let actor = self
            .open_agent_store()?
            .get(&self.get_registered_agent_id_read_only()?)
            .map_err(fail)?;
        if actor.role != AgentRole::Worker
            || !actor.is_alive()
            || ![Some(actor.id.as_str()), Some(actor.name.as_str())]
                .contains(&task.assignee.as_deref())
            || task.status != TaskStatus::InProgress
        {
            return Err(fail(
                "worker_self_review_not_assigned: only the live assigned worker may review its InProgress task",
            ));
        }
        let Some(head) = head else {
            let request: Request = read(&latest_path(&self.cas_root, task_id))
                .map_err(fail)?
                .ok_or_else(|| fail("worker_self_review_required"))?;
            let verdict: Option<Verification> =
                read(&result_path(&self.cas_root, &request.dispatch_id)).map_err(fail)?;
            let dispatch =
                cas_store::get_verification_dispatch(&self.cas_root, &request.dispatch_id)
                    .map_err(fail)?;
            let candidate = candidate_for_dispatch(&self.cas_root, &dispatch).map_err(fail)?;
            return Ok(CallToolResult::success(vec![ContentBlock::text(
                serde_json::json!({
                    "dispatch_id": request.dispatch_id, "state": dispatch.state,
                    "head_sha": candidate.map(|candidate| candidate.source_sha), "verdict": verdict,
                })
                .to_string(),
            )]));
        };
        let reason = summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| fail("worker_self_review_summary_required"))?;
        if crate::mcp::tools::core::task::caller_note_marker_rejection(reason).is_some() {
            return Err(fail("worker_self_review_summary_invalid"));
        }
        let repo = crate::mcp::tools::core::task::repo_context::resolve_task_metadata_repo(
            &self.cas_root,
            &task,
        )
        .map_err(fail)?;
        let source = git(&repo, &["symbolic-ref", "--short", "HEAD"]).map_err(fail)?;
        if git(&repo, &["rev-parse", "HEAD"]).map_err(fail)? != head
            || !git(&repo, &["status", "--porcelain"])
                .map_err(fail)?
                .is_empty()
            || crate::mcp::tools::core::task::lifecycle::close_ops::close_measured_factory_branch(
                &repo,
                &task,
                &actor.name,
            ) != source
        {
            return Err(fail(
                "worker_self_review_tip_mismatch: use the clean assigned delivery branch's exact tip",
            ));
        }
        if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
            let remote = git(
                &repo,
                &[
                    "ls-remote",
                    "--exit-code",
                    "origin",
                    &format!("refs/heads/{source}"),
                ],
            )
            .map_err(fail)?;
            if remote.split_whitespace().next() != Some(head) {
                return Err(fail("worker_self_review_tip_not_pushed"));
            }
        }
        let parent = tasks.get_parent_epic(task_id).map_err(fail)?;
        let target = crate::mcp::tools::core::task::repo_context::effective_task_work_target(
            &task,
            parent.as_ref(),
        )
        .map(|target| target.target_branch)
        .or_else(|| parent.as_ref().and_then(|p| p.branch.clone()))
        .map(Ok)
        .unwrap_or_else(|| {
            crate::mcp::tools::core::task::repo_context::resolve_default_branch(&repo)
        })
        .map_err(fail)?;
        let mut reviewed = task.clone();
        reviewed.deliverables.parked_close_reason = Some(reason.into());
        crate::artifacts::proof::materialize_peer_evidence(&self.cas_root, &reviewed)
            .map_err(fail)?;
        materialize_parent_plan_artifacts(&self.cas_root, &reviewed).map_err(fail)?;
        let digest = context_digest(&self.cas_root, &reviewed).map_err(fail)?;
        if let Some(previous) =
            read::<Request>(&latest_path(&self.cas_root, task_id)).map_err(fail)?
        {
            let dispatch =
                cas_store::get_verification_dispatch(&self.cas_root, &previous.dispatch_id)
                    .map_err(fail)?;
            let old = candidate_for_dispatch(&self.cas_root, &dispatch).map_err(fail)?;
            if previous.close_reason == reason
                && previous.delivery_cycle == task.deliverables.delivery_cycle
                && old.as_ref().is_some_and(|old| {
                    old.source_sha == head
                        && old.context_digest == digest
                        && old.validate(&self.cas_root, &reviewed).is_ok()
                })
            {
                let result = read::<Verification>(&result_path(&self.cas_root, &dispatch.id))
                    .map_err(fail)?;
                let active = matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending
                        | cas_types::VerificationDispatchState::Claimed
                );
                if result
                    .as_ref()
                    .is_some_and(|result| result.status != VerificationStatus::Error)
                {
                    return self.worker_self_review(task_id, None, None);
                }
                if active {
                    launch(self, &reviewed, &dispatch)?;
                    return self.worker_self_review(task_id, None, None);
                }
            }
        }
        if cas_store::get_latest_verification_dispatch(&self.cas_root, task_id)
            .map_err(fail)?
            .is_some_and(|dispatch| {
                matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending
                        | cas_types::VerificationDispatchState::Claimed
                )
            })
        {
            return Err(fail(
                "worker_self_review_active: finish the current review before changing its source or context",
            ));
        }
        refresh_review_target(&repo, &target).map_err(fail)?;
        let candidate =
            self.build_verification_candidate(&reviewed, &repo, &source, &target, digest, None)?;
        let current = tasks.get(task_id).map_err(fail)?;
        if current.status != task.status
            || current.assignee != task.assignee
            || current.deliverables.delivery_cycle != task.deliverables.delivery_cycle
        {
            return Err(fail("worker_self_review_assignment_changed"));
        }
        let mut reviewed = current.clone();
        reviewed.deliverables.parked_close_reason = Some(reason.into());
        candidate
            .validate(&self.cas_root, &reviewed)
            .map_err(fail)?;
        let agents = self.open_agent_store()?;
        let owner =
            crate::mcp::tools::core::task::lifecycle::supervisor_push::resolve_worker_supervisor(
                agents.as_ref(),
                actor.factory_session.as_deref(),
            )
            .map(|owner| owner.agent_id)
            .unwrap_or(actor.id.clone());
        tasks.update_if_current(&reviewed, &current).map_err(fail)?;
        let conn = rusqlite::Connection::open(self.cas_root.join("cas.db")).map_err(fail)?;
        cas_store::shared_db::install_busy_handler(&conn).map_err(fail)?;
        let tx = cas_store::shared_db::begin_immediate_with_retry(&conn).map_err(fail)?;
        if cas_store::get_latest_verification_dispatch_with_conn(&tx, task_id)
            .map_err(fail)?
            .is_some_and(|dispatch| {
                matches!(
                    dispatch.state,
                    cas_types::VerificationDispatchState::Pending
                        | cas_types::VerificationDispatchState::Claimed
                )
            })
        {
            return Err(fail("worker_self_review_active"));
        }
        let dispatch = cas_store::create_verification_dispatch_reviewing_with_conn(
            &tx,
            task_id,
            &actor.id,
            &owner,
            &VerificationProofBoundary::task_at(candidate.proof),
            None,
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .map_err(fail)?;
        let request = Request {
            task_id: task_id.into(),
            dispatch_id: dispatch.id.clone(),
            close_reason: reason.into(),
            delivery_cycle: task.deliverables.delivery_cycle,
        };
        let path = request_path(&self.cas_root, &dispatch.id);
        std::fs::create_dir_all(path.parent().unwrap()).map_err(fail)?;
        write_once(&path, &request).map_err(fail)?;
        std::fs::create_dir_all(latest_path(&self.cas_root, task_id).parent().unwrap())
            .map_err(fail)?;
        crate::cli::integrate::fs::atomic_write(
            &latest_path(&self.cas_root, task_id),
            &serde_json::to_string(&request).map_err(fail)?,
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
        launch(self, &reviewed, &dispatch)?;
        self.worker_self_review(task_id, None, None)
    }
}
