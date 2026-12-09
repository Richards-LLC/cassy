//! Immutable task scope while an exact verification/delivery proof is active.
//!
//! Notes are an append-only progress surface and intentionally remain writable.
//! Every other public task-update field can change what is being reviewed, how
//! it closes, or who owns/routes it, so it is rejected until the exact proof
//! cycle reaches a terminal delivery state.

use std::path::Path;

use cas_types::{
    Task, TaskStatus, VerificationDispatch, VerificationDispatchState, VerificationProvenance,
    VerificationStatus, WorkerDeliveryState,
};

use super::TaskLifecycleGateError;
use crate::mcp::tools::TaskUpdateRequest;

#[derive(Debug, Clone, Copy)]
pub(crate) enum ProofScopeOperation<'a> {
    ParentLink,
    TaskUpdate {
        request: &'a TaskUpdateRequest,
        target_repo_supplied: bool,
        target_branch_supplied: bool,
    },
}

pub(crate) fn methodology_recovery_command(task_id: &str, methodology: &str) -> String {
    let proof = if methodology == "no-code" { " external_ref=<portable-reference>" } else { "" };
    format!(
        "{}task action=update id={task_id} proof_scope_fix=true execution_note={methodology:?}{proof} reason=\"correct recorded execution methodology\"",
        crate::mcp::tools::core::guidance::supervisor_prefix(),
    )
}

impl ProofScopeOperation<'_> {
    fn locked_fields(self) -> Vec<&'static str> {
        if matches!(self, Self::ParentLink) {
            return vec!["parent epic/work target"];
        }
        let Self::TaskUpdate {
            request,
            target_repo_supplied,
            target_branch_supplied,
        } = self
        else {
            return Vec::new();
        };
        let mut fields = Vec::new();
        macro_rules! supplied {
            ($field:ident) => {
                if request.$field.is_some() {
                    fields.push(stringify!($field));
                }
            };
        }
        supplied!(title);
        supplied!(priority);
        supplied!(labels);
        supplied!(description);
        supplied!(design);
        supplied!(acceptance_criteria);
        supplied!(demo_statement);
        supplied!(execution_note);
        supplied!(risk);
        supplied!(proof_targets);
        supplied!(external_ref);
        supplied!(assignee);
        // cas-d45f: blocked_by mutates ordering semantics, so it is scoped
        // like any other semantic field while proof is outstanding.
        supplied!(blocked_by);
        // Closing consumes the exact proof rather than changing what it
        // reviewed. The direct-close handler applies its verification,
        // delivery, repository, and hook gates after this scope guard.
        if request
            .status
            .as_deref()
            .is_some_and(|status| !status.eq_ignore_ascii_case("closed"))
        {
            fields.push("status");
        }
        supplied!(epic);
        supplied!(epic_verification_owner);
        supplied!(depth);
        if target_repo_supplied {
            fields.push("target_repo");
        }
        if target_branch_supplied {
            fields.push("target_branch");
        }
        fields
    }
}

pub(crate) fn delivery_state_locks_scope(state: WorkerDeliveryState) -> bool {
    matches!(
        state,
        WorkerDeliveryState::AwaitingVerification
            | WorkerDeliveryState::AwaitingMerge
            | WorkerDeliveryState::MergeAuthorized
            | WorkerDeliveryState::Merged
            | WorkerDeliveryState::CloseReady
    )
}

fn resolved_task_dispatch_remains_close_authoritative(
    cas_root: &Path,
    dispatch: &VerificationDispatch,
) -> Result<bool, String> {
    let verification = cas_store::get_verification_for_dispatch(cas_root, &dispatch.id)
        .map_err(|error| format!("exact verification lookup failed: {error}"))?
        .ok_or_else(|| "resolved task-only dispatch has no exact verdict".to_string())?;
    Ok(matches!(
        verification.status,
        VerificationStatus::Approved | VerificationStatus::Skipped
    ) && verification.provenance != VerificationProvenance::Legacy
        && verification.dispatch_id.as_deref() == Some(dispatch.id.as_str()))
}

/// Return the exact non-delivery proof that still authorizes close for this task.
///
/// This is shared with the supervisor-only fresh-scope recovery action so the
/// rejection predicate and its remediation cannot drift.
pub(crate) fn close_authoritative_task_proof_dispatch(
    cas_root: &Path,
    task_id: &str,
) -> Result<Option<VerificationDispatch>, String> {
    let Some(dispatch) = cas_store::get_latest_verification_dispatch(cas_root, task_id)
        .map_err(|error| format!("exact dispatch lookup failed: {error}"))?
    else {
        return Ok(None);
    };
    if dispatch.task_id != task_id
        || matches!(dispatch.receipt()?, cas_types::VerificationReceipt::TransactionReceipt { .. })
        || dispatch.state != VerificationDispatchState::Resolved
    {
        return Ok(None);
    }
    resolved_task_dispatch_remains_close_authoritative(cas_root, &dispatch)
        .map(|authoritative| authoritative.then_some(dispatch))
}

/// The task's latest open dispatch when its verifier asked a question
/// (`supervisor_call`) that nobody has answered yet.
fn unanswered_supervisor_call_dispatch(cas_root: &Path, task_id: &str) -> Option<VerificationDispatch> {
    let dispatch = cas_store::get_latest_verification_dispatch(cas_root, task_id).ok().flatten()?;
    if matches!(
        dispatch.state,
        VerificationDispatchState::Resolved | VerificationDispatchState::Invalidated
    ) {
        return None;
    }
    let asked = cas_store::get_verification_for_dispatch(cas_root, &dispatch.id)
        .ok()
        .flatten()
        .is_some_and(|verdict| verdict.status == VerificationStatus::SupervisorCall);
    asked.then_some(dispatch)
}

fn exact_proof_locks_scope(cas_root: &Path, task: &Task) -> Result<bool, String> {
    // The task projection is itself authoritative enough to freeze semantic
    // mutation. Missing/corrupt backing proof must not turn PSR into a writable
    // legacy escape hatch.
    if matches!(
        task.status,
        TaskStatus::AwaitingMerge
    ) {
        return Ok(true);
    }

    let delivery = cas_store::get_latest_worker_delivery(cas_root, &task.id)
        .map_err(|error| format!("exact delivery lookup failed: {error}"))?;
    let dispatch = cas_store::get_latest_verification_dispatch(cas_root, &task.id)
        .map_err(|error| format!("exact dispatch lookup failed: {error}"))?;
    let Some(dispatch) = dispatch else {
        return match delivery {
            Some((_, transaction)) if delivery_state_locks_scope(transaction.state) => {
                Err("active delivery transaction has no exact verification dispatch".to_string())
            }
            _ => Ok(false),
        };
    };
    match dispatch.receipt()? {
        cas_types::VerificationReceipt::None | cas_types::VerificationReceipt::DeliveryCycle(_) => {
            if let Some((_, transaction)) = delivery
                && delivery_state_locks_scope(transaction.state)
            {
                return Err(
                    "active delivery transaction is not bound to the exact verification dispatch"
                        .to_string(),
                );
            }
            match dispatch.state {
                VerificationDispatchState::Pending
                | VerificationDispatchState::Claimed
                | VerificationDispatchState::TimedOut => Ok(true),
                VerificationDispatchState::Resolved => {
                    resolved_task_dispatch_remains_close_authoritative(cas_root, &dispatch)
                }
                VerificationDispatchState::Invalidated => Ok(false),
            }
        }
        cas_types::VerificationReceipt::TransactionReceipt { receipt_id, transaction_id } => {
            let Some((receipt, transaction)) =
                cas_store::get_worker_delivery_by_receipt(cas_root, receipt_id)
                    .map_err(|error| format!("exact delivery lookup failed: {error}"))?
            else {
                return Err(
                    "exact dispatch names a delivery receipt that is unavailable".to_string(),
                );
            };
            if receipt.task_id != task.id
                || transaction.task_id != task.id
                || transaction.receipt_id != receipt_id
                || transaction.id != transaction_id
            {
                return Err(
                    "exact dispatch and delivery receipt/transaction boundary disagree".to_string(),
                );
            }
            if let Some((latest_receipt, latest_transaction)) = delivery
                && (latest_receipt.id != receipt.id || latest_transaction.id != transaction.id)
                && delivery_state_locks_scope(latest_transaction.state)
            {
                return Err(
                    "latest active delivery transaction is not the exact dispatched proof"
                        .to_string(),
                );
            }
            Ok(delivery_state_locks_scope(transaction.state))
        }
    }
}

fn approved_repository_is_unchanged(cas_root: &Path, task: &Task) -> bool {
    let Ok(Some(dispatch)) = cas_store::get_latest_verification_dispatch(cas_root, &task.id) else {
        return false;
    };
    if dispatch.task_id != task.id || dispatch.state != VerificationDispatchState::Resolved {
        return false;
    }
    let Ok(Some(verdict)) = cas_store::get_verification_for_dispatch(cas_root, &dispatch.id) else {
        return false;
    };
    if verdict.status != VerificationStatus::Approved
        || verdict.provenance == VerificationProvenance::Legacy
        || verdict.dispatch_id.as_deref() != Some(dispatch.id.as_str())
    {
        return false;
    }
    dispatch.repository.as_ref().is_some_and(|proof| {
        matches!(
            super::repository_proof::evaluate_repository_proof(proof),
            Ok(super::repository_proof::RepositoryProofStatus::Unchanged)
        )
    })
}

/// Reject mutations that could change a terminal task or an active exact proof.
///
/// This guard must run immediately after loading the task, before receipt
/// parsing, repository resolution, hook execution, dependency writes, or task
/// projection updates.
// gate[G-29 park integrity]: Delivery proof scope locked
pub(crate) fn guard_task_proof_scope(
    cas_root: &Path,
    task: &Task,
    operation: ProofScopeOperation<'_>,
) -> Result<(), TaskLifecycleGateError> {
    let reject = |message: String| TaskLifecycleGateError::ProofScope { message: crate::gates::tag("G-29", message) };
    let mut locked_fields = operation.locked_fields();
    // Blocked is an operational report, not a change to the reviewed scope.
    // Keep semantic fields locked in a mixed update and keep terminal tasks
    // immutable; the delivery transaction and proof remain intact.
    if let ProofScopeOperation::TaskUpdate { request, .. } = operation
        && !super::stale_close_guard::is_terminal_closed(task.status)
        && request.status.as_deref().is_some_and(|status| status.eq_ignore_ascii_case("blocked"))
    {
        locked_fields.retain(|field| *field != "status");
    }
    // cas-8a49 / GH #304: a no-code delivery cannot know its durable proof
    // reference until the artifact/report has actually been produced. Parking
    // the task must not freeze the one transition close still requires. This
    // exemption is deliberately one-way: once a non-empty proof exists it is
    // part of the reviewed scope and remains immutable under the ordinary
    // update path.
    if let ProofScopeOperation::TaskUpdate { request, .. } = operation
        && task
            .external_ref
            .as_deref()
            .is_none_or(|reference| reference.trim().is_empty())
        && request
            .external_ref
            .as_deref()
            .is_some_and(|reference| !reference.trim().is_empty())
    {
        locked_fields.retain(|field| *field != "external_ref");
    }
    // Clearing a constraint does not change the reviewed delivery. Require
    // an approved exact repository snapshot and an unchanged checkout; pending,
    // skipped, stale, and unbound proofs keep the ordinary scope lock.
    if let ProofScopeOperation::TaskUpdate { request, .. } = operation
        && request
            .execution_note
            .as_deref()
            .is_some_and(|note| note.trim().is_empty())
        && approved_repository_is_unchanged(cas_root, task)
    {
        locked_fields.retain(|field| *field != "execution_note");
    }
    if locked_fields.is_empty() {
        return Ok(());
    }
    let target_remedy = if matches!(
        operation,
        ProofScopeOperation::TaskUpdate {
            target_repo_supplied: true,
            ..
        } | ProofScopeOperation::TaskUpdate {
            target_branch_supplied: true,
            ..
        }
    ) {
        format!(
            " To repair a renamed delivery target, ask a live registered supervisor to run `{}task action=update id={} target_branch=<current-epic-lane> proof_scope_fix=true reason=\"repair target after epic rename\"`. This audits and invalidates the old proof cycle; ordinary close proofs still apply.",
            crate::mcp::tools::core::guidance::supervisor_prefix(),
            task.id
        )
    } else {
        String::new()
    };
    let methodology_remedy = if let ProofScopeOperation::TaskUpdate { request, .. } = operation
        && let Some(methodology) = request.execution_note.as_deref()
        && crate::mcp::tools::types::validate_execution_note(Some(methodology)).is_ok()
    {
        format!(" To correct the methodology, ask a live registered supervisor to run `{}`. This invalidates the old proof cycle and reopens the task; ordinary close proofs still apply.", methodology_recovery_command(&task.id, methodology))
    } else {
        String::new()
    };
    match exact_proof_locks_scope(cas_root, task) {
        Ok(false) => Ok(()),
        Ok(true) => {
            let remediation = if matches!(operation, ProofScopeOperation::ParentLink) {
                format!(
                    "Ask a registered supervisor to run `{}task action=request_changes id={} reason=\"re-link task to epic after proof scope changed\"`, then retry `{}task action=dep_add id={} to_id=<epic-id> dep_type=parent`.",
                    crate::mcp::tools::core::guidance::supervisor_prefix(),
                    task.id,
                    crate::mcp::tools::core::guidance::caller_prefix(),
                    task.id
                )
            } else {
                let supervisor = crate::mcp::tools::core::guidance::supervisor_prefix();
                match close_authoritative_task_proof_dispatch(cas_root, &task.id) {
                    Ok(Some(dispatch))
                        if task.status == TaskStatus::Blocked
                            && locked_fields == ["status"]
                            && approved_no_code_close_proof(cas_root, task, &dispatch) =>
                    {
                        let request = serde_json::json!({
                            "action": "close",
                            "id": task.id,
                            "reason": "No-code proof approved",
                        });
                        format!("To finish with the existing approval, ask a registered supervisor to run `{supervisor}task {request}`.")
                    }
                    Ok(Some(_)) => format!(
                        "To start a fresh reviewed scope, ask a registered supervisor to run `{supervisor}task action=reopen id={} reason=\"invalidate approved proof before rework\"`. Then start the task and retry the update.",
                        task.id
                    ),
                    _ => {
                        let base = "Complete or explicitly recover the active exact proof cycle before changing task scope.";
                        // GH #2405: a verifier's unanswered question holds this lock
                        // until the supervisor answers on that dispatch.
                        match unanswered_supervisor_call_dispatch(cas_root, &task.id) {
                            Some(dispatch) => format!(
                                "{base} {}",
                                crate::mcp::tools::core::workflow::premerge_verification::direct_verdict(&dispatch),
                            ),
                            None => base.to_string(),
                        }
                    }
                }
            };
            Err(reject(format!(
                "DELIVERY PROOF SCOPE LOCKED: task {} has an active exact verification/delivery proof boundary. Refusing review-relevant update fields [{}]. Append progress with notes only. {}{}{}",
                task.id,
                locked_fields.join(", "),
                remediation,
                methodology_remedy,
                target_remedy,
            )))
        }
        Err(reason) => Err(reject(format!(
            "DELIVERY PROOF SCOPE LOCKED: task {} exact proof state is inconsistent ({reason}). Refusing review-relevant update fields [{}] rather than reusing or invalidating ambiguous proof.{}",
            task.id,
            locked_fields.join(", "),
            methodology_remedy,
        ))),
    }
}

fn approved_no_code_close_proof(cas_root: &Path, task: &Task, dispatch: &VerificationDispatch) -> bool {
    task.execution_note.as_deref() == Some("no-code")
        && task.external_ref.as_deref().is_some_and(|reference| {
            !reference.trim().is_empty()
                && super::close_ops::delivery_audit_text_rejection(reference.trim()).is_none()
        })
        && cas_store::get_verification_for_dispatch(cas_root, &dispatch.id).is_ok_and(|verdict| {
            verdict.is_some_and(|verdict| verdict.status == VerificationStatus::Approved)
        })
        && super::report_proof::require_report_verdict(cas_root, true, task, task).is_ok_and(|gate| {
            !gate.covered() || gate.approval().is_some_and(|approval| approval.dispatch.id == dispatch.id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cas_store::VerificationStore;
    use cas_types::{VerificationProofBoundary, WorkerCompletionReceiptInput};
    use tempfile::TempDir;

    const FIXTURE_SUPERVISOR_ID: &str = "proof-scope-fixture-supervisor";

    /// Persist a supervisor-direct verdict with the same exact durable
    /// authority production derives before calling the generic store. These
    /// tests exercise proof-scope behavior, not forged-provenance rejection.
    fn add_exact_supervisor_fixture_verdict(
        root: &Path,
        mut verification: cas_types::Verification,
        dispatch: &VerificationDispatch,
    ) -> cas_types::Verification {
        let agent_store = crate::store::open_agent_store(root).expect("agent store");
        let mut supervisor = cas_types::Agent::new(
            FIXTURE_SUPERVISOR_ID.to_string(),
            "proof-scope-fixture-supervisor".to_string(),
        );
        supervisor.role = cas_types::AgentRole::Supervisor;
        agent_store
            .register(&supervisor)
            .expect("register durable fixture supervisor");

        verification.provenance = cas_types::VerificationProvenance::SupervisorDirect;
        verification.agent_id = Some(FIXTURE_SUPERVISOR_ID.to_string());
        verification.issuer_agent_id = Some(FIXTURE_SUPERVISOR_ID.to_string());
        verification.dispatch_id = Some(dispatch.id.clone());
        cas_store::SqliteVerificationStore::open(root)
            .expect("verification store")
            .add(&verification)
            .expect("persist exact supervisor fixture verdict");
        let conn = rusqlite::Connection::open(root.join("cas.db")).expect("db");
        cas_store::resolve_verification_dispatch_with_conn(
            &conn,
            &dispatch.id,
            FIXTURE_SUPERVISOR_ID,
            None,
            true,
        )
        .expect("resolve exact fixture dispatch");
        verification
    }

    fn empty_update() -> TaskUpdateRequest {
        TaskUpdateRequest {
            blocked_by: None,
            id: "cas-scope".to_string(),
            title: None,
            notes: None,
            priority: None,
            labels: None,
            description: None,
            design: None,
            acceptance_criteria: None,
            demo_statement: None,
            execution_note: None,
            risk: None,
            door: None,
            review_dispatch_id: None,
            proof_targets: None,
            external_ref: None,
            assignee: None,
            origin_project: None,
            status: None,
            epic: None,
            epic_verification_owner: None,
            depth: None,
        }
    }

    #[test]
    fn notes_and_exact_close_are_exempt_from_scope_locking() {
        let mut notes = empty_update();
        notes.notes = Some("progress".to_string());
        assert!(
            ProofScopeOperation::TaskUpdate {
                request: &notes,
                target_repo_supplied: false,
                target_branch_supplied: false,
            }
            .locked_fields()
            .is_empty()
        );

        let mut close = empty_update();
        close.status = Some("closed".to_string());
        assert!(
            ProofScopeOperation::TaskUpdate {
                request: &close,
                target_repo_supplied: false,
                target_branch_supplied: false,
            }
            .locked_fields()
            .is_empty(),
            "the direct-close handler consumes the exact proof after this guard"
        );

        let mut all = empty_update();
        all.title = Some("title".into());
        all.priority = Some(1);
        all.labels = Some("label".into());
        all.description = Some("description".into());
        all.design = Some("design".into());
        all.acceptance_criteria = Some("acceptance".into());
        all.demo_statement = Some("demo".into());
        all.execution_note = Some("test-first".into());
        all.external_ref = Some("ref".into());
        all.assignee = Some("worker".into());
        all.blocked_by = Some("cas-blocker".into());
        all.status = Some("open".into());
        all.epic = Some("cas-epic".into());
        all.epic_verification_owner = Some("supervisor".into());
        all.depth = Some("light".into());
        assert_eq!(
            ProofScopeOperation::TaskUpdate {
                request: &all,
                target_repo_supplied: true,
                target_branch_supplied: true,
            }
            .locked_fields(),
            [
                "title",
                "priority",
                "labels",
                "description",
                "design",
                "acceptance_criteria",
                "demo_statement",
                "execution_note",
                "external_ref",
                "assignee",
                "blocked_by",
                "status",
                "epic",
                "epic_verification_owner",
                "depth",
                "target_repo",
                "target_branch",
            ]
        );
    }

    #[test]
    fn blocked_report_preserves_exact_scope_and_mixed_updates_stay_locked_cas_d1ee() {
        let root = TempDir::new().unwrap();
        let mut task = Task::new("cas-blocked-scope".into(), "parked proof".into());
        task.status = TaskStatus::AwaitingMerge;
        let mut request = empty_update();
        request.status = Some("blocked".into());
        fn operation(request: &TaskUpdateRequest) -> ProofScopeOperation<'_> {
            ProofScopeOperation::TaskUpdate {
                request,
                target_repo_supplied: false,
                target_branch_supplied: false,
            }
        }
        guard_task_proof_scope(root.path(), &task, operation(&request)).unwrap();
        request.title = Some("different review scope".into());
        let error = guard_task_proof_scope(root.path(), &task, operation(&request)).unwrap_err();

        request.title = None;
        task.status = TaskStatus::Closed;
        // With no active exact proof there is no proof-scope lock. Terminal
        // status policy belongs to cas_task_update, which must still reject
        // this status change (covered by its handler regression).
        guard_task_proof_scope(root.path(), &task, operation(&request)).unwrap();
    }

    #[test]
    fn parent_link_scope_lock_names_the_supervisor_recovery_path_cas_edba() {
        let root = TempDir::new().unwrap();
        let mut task = Task::new("cas-edba-fixture".into(), "parked delivery".into());
        task.status = TaskStatus::AwaitingMerge;

        let error = guard_task_proof_scope(root.path(), &task, ProofScopeOperation::ParentLink)
            .expect_err("a parent link that would retarget a parked delivery must be locked");
    }

    fn receipt_input(task_id: &str) -> WorkerCompletionReceiptInput {
        WorkerCompletionReceiptInput {
            task_id: task_id.to_string(),
            worker_agent_id: "worker-session".into(),
            repo_selector: "remote:github.com/org/repo".into(),
            source_branch: "factory/worker".into(),
            commit_sha: "a".repeat(40),
            merge_base_sha: "b".repeat(40),
            target_branch: "main".into(),
            target_sha: "c".repeat(40),
            proof_reference: "proof:scope".into(),
            scope_summary: "locked delivery scope".into(),
            artifact_path: None,
        }
    }

    #[test]
    fn exact_delivery_locks_scope_through_close_ready_but_not_after_delivery() {
        for state in [
            WorkerDeliveryState::AwaitingVerification,
            WorkerDeliveryState::AwaitingMerge,
            WorkerDeliveryState::MergeAuthorized,
            WorkerDeliveryState::Merged,
            WorkerDeliveryState::CloseReady,
        ] {
            let root = TempDir::new().unwrap();
            let mut task = Task::new(format!("cas-{state}"), "scope".into());
            task.status = TaskStatus::AwaitingMerge;
            let receipt = cas_store::build_worker_completion_receipt(
                &receipt_input(&task.id),
                "worker",
                chrono::Utc::now(),
            );
            cas_store::create_worker_delivery_with_dispatch(
                root.path(),
                &receipt,
                state,
                "worker-session",
                "supervisor-session",
                chrono::Utc::now() + chrono::Duration::minutes(10),
            )
            .unwrap();
            let mut update = empty_update();
            update.title = Some("changed".into());
            let error = guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: &update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .unwrap_err();
        }

        let root = TempDir::new().unwrap();
        let mut delivered = Task::new("cas-delivered".into(), "delivered".into());
        delivered.status = TaskStatus::Closed;
        let receipt = cas_store::build_worker_completion_receipt(
            &receipt_input(&delivered.id),
            "worker",
            chrono::Utc::now(),
        );
        cas_store::create_worker_delivery_with_dispatch(
            root.path(),
            &receipt,
            WorkerDeliveryState::Delivered,
            "worker-session",
            "supervisor-session",
            chrono::Utc::now() + chrono::Duration::minutes(10),
        )
        .unwrap();
        let mut update = empty_update();
        update.title = Some("reopened scope".into());
        assert!(
            guard_task_proof_scope(
                root.path(),
                &delivered,
                ProofScopeOperation::TaskUpdate {
                    request: &update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .is_ok(),
            "a terminal delivery must not prevent the existing authorized reopen path"
        );

    }

    /// GH #82 steps 4-5: `update` refused because a proof boundary was ACTIVE
    /// while `request_changes` refused because there was NO exact boundary.
    /// The lock may keep freezing scope, but the negative-verdict path must be
    /// exempt from it, so at least one recovery path always works.
    #[test]
    fn proof_scope_lock_and_request_changes_cannot_both_refuse_a_parked_task() {
        for with_delivery in [false, true] {
            let root = TempDir::new().unwrap();
            let task_store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
            cas_store::TaskStore::init(&task_store).unwrap();
            let mut task = Task::new("cas-deadlock".into(), "parked delivery".into());
            task.status = TaskStatus::AwaitingMerge;
            task.assignee = Some("worker".into());
            task.deliverables.parked_branch = Some("factory/worker".into());
            cas_store::TaskStore::add(&task_store, &task).unwrap();

            if with_delivery {
                // A delivery exists but its dispatch never resolved: the exact
                // boundary lookup used to report "no boundary" here.
                let receipt = cas_store::build_worker_completion_receipt(
                    &receipt_input(&task.id),
                    "worker",
                    chrono::Utc::now(),
                );
                cas_store::create_worker_delivery_with_dispatch(
                    root.path(),
                    &receipt,
                    WorkerDeliveryState::AwaitingMerge,
                    "worker-session",
                    "supervisor-session",
                    chrono::Utc::now() + chrono::Duration::minutes(10),
                )
                .unwrap();
            }

            let mut update = empty_update();
            update.execution_note = Some(String::new());
            let locked = guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: &update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .expect_err("a parked delivery still freezes review-relevant update fields");
            assert!(locked.contains("DELIVERY PROOF SCOPE LOCKED"));

            cas_store::request_changes_for_parked_delivery(
                root.path(),
                &task.id,
                "supervisor-session",
                "Declining this delivery; the scope is not what was asked for.",
            )
            .expect("the negative-verdict path must be exempt from the proof scope lock");

            let reopened = cas_store::TaskStore::get(&task_store, &task.id).unwrap();
            assert_eq!(reopened.status, TaskStatus::Open);
            assert_eq!(reopened.assignee.as_deref(), Some("worker"));
        }
    }

    #[test]
    fn approved_unchanged_delivery_allows_only_posture_clear() {
        for cycle_bound in [false,true] {
        let root = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "--allow-empty",
                "-qm",
                "seed",
            ],
        ] {
            assert!(
                crate::bounded_process::Command::new("git")
                    .args(args)
                    .current_dir(repo.path())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let proof = super::super::repository_proof::capture_repository_proof_with_anchors(
            repo.path(),
            repo.path(),
            vec![],
        )
        .unwrap();
        let mut task = Task::new("cas-clear-posture".into(), "reviewed delivery".into());
        task.execution_note = Some("value-only".into());
        cas_store::create_verification_dispatch_bound(
            root.path(),
            &task.id,
            "requester",
            FIXTURE_SUPERVISOR_ID,
            &VerificationProofBoundary { receipt_id: cycle_bound.then(|| "dc-posture".to_string()), ..VerificationProofBoundary::task_at(proof) },
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let mut update = empty_update();
        update.execution_note = Some(String::new());
        let check = |update: &TaskUpdateRequest| {
            guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
        };
        assert!(check(&update).is_err(), "pending proof cannot be changed");
        let dispatch = cas_store::get_latest_verification_dispatch(root.path(), &task.id)
            .unwrap()
            .unwrap();
        add_exact_supervisor_fixture_verdict(
            root.path(),
            cas_types::Verification::approved(
                "ver-clear".into(),
                task.id.clone(),
                "approved exact repository".into(),
            ),
            &dispatch,
        );
        assert!(
            check(&update).is_ok(),
            "clearing posture preserves unchanged approved delivery"
        );
        update.title = Some("different scope".into());
        assert!(check(&update).is_err());
        update.title = None;
        update.execution_note = Some("no-code".into());
        assert!(
            check(&update).is_err(),
            "replacing a methodology remains locked"
        );
        update.execution_note = Some(String::new());
        std::fs::write(repo.path().join("changed.rs"), "changed scope").unwrap();
        assert!(
            check(&update).is_err(),
            "changed repository needs fresh verification"
        );
        }
    }

    #[test]
    fn task_only_exact_dispatch_also_freezes_review_scope() {
        let root = TempDir::new().unwrap();
        let task = Task::new("cas-task-proof".into(), "task proof".into());
        cas_store::create_verification_dispatch_bound(
            root.path(),
            &task.id,
            "requester",
            FIXTURE_SUPERVISOR_ID,
            &VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let mut update = empty_update();
        update.acceptance_criteria = Some("changed".into());
        let pending_error = guard_task_proof_scope(
            root.path(),
            &task,
            ProofScopeOperation::TaskUpdate {
                request: &update,
                target_repo_supplied: false,
                target_branch_supplied: false,
            },
        )
        .unwrap_err();

        let dispatch = cas_store::get_latest_verification_dispatch(root.path(), &task.id)
            .unwrap()
            .unwrap();
        let mut verification = cas_types::Verification::approved(
            "ver-task-proof".into(),
            task.id.clone(),
            "approved exact task scope".into(),
        );
        verification = add_exact_supervisor_fixture_verdict(root.path(), verification, &dispatch);

        let error = guard_task_proof_scope(
            root.path(),
            &task,
            ProofScopeOperation::TaskUpdate {
                request: &update,
                target_repo_supplied: false,
                target_branch_supplied: false,
            },
        )
        .expect_err("an approved resolved verdict must keep its reviewed scope frozen");

        verification.status = VerificationStatus::Skipped;
        verification.summary = "explicitly skipped exact task scope".into();
        cas_store::SqliteVerificationStore::open(root.path())
            .unwrap()
            .update(&verification)
            .unwrap();
        let _ = guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: &update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .unwrap_err();
    }

    #[test]
    fn scope_lock_offers_the_answer_command_only_for_an_unanswered_supervisor_call_gh2405() {
        let root = TempDir::new().unwrap();
        let mut task = Task::new("cas-asked".into(), "verifier asked".into());
        task.external_ref = Some("artifact:reports/original.html".into());
        cas_store::create_verification_dispatch_bound(
            root.path(),
            &task.id,
            "requester",
            FIXTURE_SUPERVISOR_ID,
            &VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let dispatch = cas_store::get_latest_verification_dispatch(root.path(), &task.id)
            .unwrap()
            .unwrap();
        let mut update = empty_update();
        update.external_ref = Some("artifact:reports/replacement.html".into());
        let refuse = || {
            guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: &update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .expect_err("an open exact dispatch locks scope")
            .to_string()
        };

        let waiting = refuse();
        assert!(!waiting.contains(&dispatch.id), "no question, no answer route: {waiting}");

        // The guard reads only the verdict's status; a registered supervisor
        // is the cheapest durable authority the store accepts for the row.
        let mut asker = cas_types::Agent::new(FIXTURE_SUPERVISOR_ID.to_string(), "asker".to_string());
        asker.role = cas_types::AgentRole::Supervisor;
        crate::store::open_agent_store(root.path()).unwrap().register(&asker).unwrap();
        let mut question = cas_types::Verification::new("ver-question".into(), task.id.clone());
        question.status = VerificationStatus::SupervisorCall;
        question.provenance = VerificationProvenance::SupervisorDirect;
        question.agent_id = Some(FIXTURE_SUPERVISOR_ID.to_string());
        question.issuer_agent_id = Some(FIXTURE_SUPERVISOR_ID.to_string());
        question.dispatch_id = Some(dispatch.id.clone());
        question.summary = "SUPERVISOR CALL: needs a ruling".into();
        cas_store::SqliteVerificationStore::open(root.path())
            .unwrap()
            .add(&question)
            .unwrap();

        let asked = refuse();
        assert!(asked.contains("verification action=add"), "{asked}");
        assert!(asked.contains(&format!("task_id={}", task.id)), "{asked}");
        assert!(asked.contains(&format!("dispatch_id={}", dispatch.id)), "{asked}");
    }

    #[test]
    fn parked_task_allows_only_initial_external_ref_proof_write() {
        let root = TempDir::new().unwrap();
        let mut task = Task::new("cas-no-code-proof".into(), "no-code report".into());
        task.status = TaskStatus::AwaitingMerge;
        task.execution_note = Some("no-code".into());

        let mut initial_proof = empty_update();
        initial_proof.external_ref = Some("artifact:reports/cas-no-code-proof.html".into());
        assert!(
            guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: &initial_proof,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .is_ok(),
            "parking must not deadlock the first proof reference close requires"
        );

        task.external_ref = initial_proof.external_ref.clone();
        let mut replacement = empty_update();
        replacement.external_ref = Some("artifact:reports/replacement.html".into());
        let error = guard_task_proof_scope(
            root.path(),
            &task,
            ProofScopeOperation::TaskUpdate {
                request: &replacement,
                target_repo_supplied: false,
                target_branch_supplied: false,
            },
        )
        .expect_err("an existing approved proof reference remains scope-locked");

        assert!(error.contains("external_ref"));

        let mut proof_plus_scope_change = empty_update();
        proof_plus_scope_change.external_ref = Some("artifact:reports/first.html".into());
        proof_plus_scope_change.title = Some("changed reviewed scope".into());
        task.external_ref = None;
        let error = guard_task_proof_scope(
            root.path(),
            &task,
            ProofScopeOperation::TaskUpdate {
                request: &proof_plus_scope_change,
                target_repo_supplied: false,
                target_branch_supplied: false,
            },
        )
        .expect_err("the proof exception must not unlock sibling scope fields");
    }

    #[test]
    fn rejected_resolved_task_proof_does_not_strand_rework() {
        for receipt_id in [None, Some("dc-rework")] {
        let root = TempDir::new().unwrap();
        let task = Task::new("cas-rejected-proof".into(), "rejected proof".into());
        let dispatch = cas_store::create_verification_dispatch_bound(
            root.path(),
            &task.id,
            "requester",
            FIXTURE_SUPERVISOR_ID,
            &VerificationProofBoundary { receipt_id: receipt_id.map(str::to_string), ..VerificationProofBoundary::task() },
            chrono::Utc::now() + chrono::Duration::minutes(10),
            false,
        )
        .unwrap();
        let verification = cas_types::Verification::rejected(
            "ver-rejected-proof".into(),
            task.id.clone(),
            "scope needs rework".into(),
            Vec::new(),
        );
        add_exact_supervisor_fixture_verdict(root.path(), verification, &dispatch);

        let mut update = empty_update();
        update.acceptance_criteria = Some("corrected scope".into());
        assert!(
            guard_task_proof_scope(
                root.path(),
                &task,
                ProofScopeOperation::TaskUpdate {
                    request: &update,
                    target_repo_supplied: false,
                    target_branch_supplied: false,
                },
            )
            .is_ok(),
            "a rejected verdict cannot authorize close and must not permanently lock rework"
        );
        }
    }

    #[test]
    fn active_delivery_without_its_exact_dispatch_fails_closed() {
        let root = TempDir::new().unwrap();
        let task = Task::new("cas-orphan-delivery".into(), "orphan delivery".into());
        let receipt = cas_store::build_worker_completion_receipt(
            &receipt_input(&task.id),
            "worker",
            chrono::Utc::now(),
        );
        cas_store::create_worker_delivery(
            root.path(),
            &receipt,
            WorkerDeliveryState::AwaitingVerification,
            "supervisor-session",
        )
        .unwrap();
        let mut update = empty_update();
        update.description = Some("changed".into());
        let error = guard_task_proof_scope(
            root.path(),
            &task,
            ProofScopeOperation::TaskUpdate {
                request: &update,
                target_repo_supplied: false,
                target_branch_supplied: false,
            },
        )
        .unwrap_err();
    }
}
