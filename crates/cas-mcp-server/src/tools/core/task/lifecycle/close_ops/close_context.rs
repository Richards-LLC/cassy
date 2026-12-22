//! Close-call context: verification dispatch, close modes, no-code proof, receipts and authority errors.
use super::*;

/// Deadline for one explicit task-scoped verification dispatch.
pub(super) const VERIFICATION_DISPATCH_TIMEOUT_SECS: i64 = 600;

/// The measured source of a park, after its ordinary close gates ran.
#[derive(Clone, Copy)]
pub enum ParkSource {
    Delivery,
    NoDelivery,
}

/// Keep dispatch creation as one store transaction: another close may have
/// created its proof cycle after this close's earlier dispatch-state read.
#[derive(Debug)]
pub(super) enum CloseVerificationDispatch {
    Requested(cas_types::VerificationDispatch),
    AlreadyActive(cas_types::VerificationDispatch),
}

// gate[N-10 notice]: Close-path verification dispatch creation
// gate-audit[supervisor_recovery]: selector Records that a live supervisor may answer this dispatch; it never waives the ruling on the approach.
pub(super) fn request_close_verification_dispatch(
    cas_root: &std::path::Path,
    task_id: &str,
    requester_id: &str,
    owner_id: &str,
    boundary: &cas_types::VerificationProofBoundary,
    supervisor_recovery: bool,
    no_delivery_intent: Option<(&str, Option<&str>)>,
    renewal: Option<(&str, &Task, &Task)>,
    no_code_close: Option<(&Task, &Task)>,
    reviewed_proof: Option<&str>,
) -> Result<CloseVerificationDispatch, McpError> {
    if let Some(owed) = crate::tools::core::task::repeat_review::approach_ruling_owed(cas_root, task_id, None)
        .map_err(|error| McpError::new(ErrorCode::INTERNAL_ERROR, format!("Could not read the rejections of {task_id}: {error}"), None))?
    { return Err(owed); }
    let prerequisite = boundary.repository.as_ref().and_then(|proof| {
        crate::store::open_task_store(cas_root).map_err(|e| e.to_string())
            .and_then(|tasks| {
                let task = tasks.get(task_id).map_err(|e| e.to_string())?;
                crate::tools::core::workflow::verification_tools::epic_prerequisite(
                    cas_root, tasks.as_ref(), &task, &proof.head_commit,
                )
            })
            .map_or(Some(cas_store::ReviewPrerequisite::Owed), |found| found.map(|now| now.at_start()))
    });
    let persist = || -> cas_store::Result<CloseVerificationDispatch> {
        let conn = rusqlite::Connection::open(cas_root.join("cas.db"))?;
        cas_store::shared_db::install_busy_handler(&conn)?;
        let tx = cas_store::shared_db::begin_immediate_with_retry(&conn)?;
        if let Some((expired_id, _, _)) = renewal {
            let current = cas_store::get_latest_verification_dispatch_with_conn(&tx, task_id)?
                .ok_or_else(|| cas_store::StoreError::Other("Expired verification changed; retry close".into()))?;
            if current.id != expired_id || current.state != cas_types::VerificationDispatchState::TimedOut {
                if matches!(current.state, cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed) {
                    return Ok(CloseVerificationDispatch::AlreadyActive(current));
                }
                return Err(cas_store::StoreError::Other("Expired verification changed; retry close".into()));
            }
        }
        let (dispatch, already_active) = match cas_store::create_verification_dispatch_reviewing_with_conn(
            &tx, task_id, requester_id, owner_id, boundary, reviewed_proof,
            chrono::Utc::now() + chrono::Duration::seconds(VERIFICATION_DISPATCH_TIMEOUT_SECS),
            supervisor_recovery,
        ) {
            Ok(dispatch) => (dispatch, false),
            Err(cas_store::StoreError::VerificationDispatchConflict { dispatch }) => (*dispatch, true),
            Err(error) => return Err(error),
        };
        if !already_active && let Some(prerequisite) = &prerequisite {
            cas_store::record_review_prerequisite_with_conn(&tx, &dispatch.id, prerequisite)?;
        }
        // An existing cycle keeps its requester, owner and proof immutable.
        // Matching proof may still acquire this assignee's close declaration.
        let matching_proof = dispatch.owner_agent_id == owner_id
            && dispatch.receipt().map_err(cas_store::StoreError::Parse)? == boundary.receipt().map_err(cas_store::StoreError::Parse)?
            && dispatch.repository == boundary.repository;
        // cas-afd2: the corrected report and its fresh review become visible
        // together. Never rewrite an active cycle or a concurrently changed proof.
        if let Some((before, closing)) = no_code_close
            .or_else(|| renewal.map(|(_, before, closing)| (before, closing)))
            .filter(|_| matching_proof)
            && closing.execution_note.as_deref() == Some("no-code")
            && (before.external_ref != closing.external_ref || before.execution_note != closing.execution_note)
        {
            if already_active {
                return Err(cas_store::StoreError::Other("Active no-code proof cannot be changed by another close".into()));
            }
            // A close audit may already have saved this same inline pair.
            // Accept that pair or the original snapshot, never another proof.
            let changed = tx.execute(
                "UPDATE tasks SET execution_note=?1, external_ref=?2, updated_at=?3
                 WHERE id=?4 AND ((execution_note IS ?5 AND external_ref IS ?6)
                     OR (execution_note IS ?1 AND external_ref IS ?2))",
                rusqlite::params![closing.execution_note, closing.external_ref,
                    chrono::Utc::now().to_rfc3339(), task_id, before.execution_note, before.external_ref],
            )?;
            if changed != 1 {
                return Err(cas_store::StoreError::Other("No-code proof changed before verification renewal; retry close".into()));
            }
        }
        if let Some((reason, expected_assignee)) = no_delivery_intent.filter(|_| matching_proof) {
            let (encoded, assignee): (String, Option<String>) = tx.query_row(
                "SELECT deliverables, assignee FROM tasks WHERE id = ?1",
                [task_id], |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if assignee.as_deref() != expected_assignee {
                return Err(cas_store::StoreError::Other("Assignment changed before no-delivery dispatch; close intent was not saved".into()));
            }
            let mut deliverables: cas_types::TaskDeliverables = serde_json::from_str(&encoded)?;
            deliverables.no_delivery_close_intent = Some(cas_types::NoDeliveryCloseIntent {
                dispatch_id: dispatch.id.clone(), reason: reason.to_string(), assignee,
                no_code_proof: no_code_close.and_then(|(_, closing)| closing.external_ref.clone()),
            });
            tx.execute("UPDATE tasks SET deliverables = ?1 WHERE id = ?2",
                rusqlite::params![serde_json::to_string(&deliverables)?, task_id])?;
        }
        tx.commit()?;
        Ok(if already_active { CloseVerificationDispatch::AlreadyActive(dispatch) }
            else { CloseVerificationDispatch::Requested(dispatch) })
    };
    match persist() {
        Ok(outcome) => Ok(outcome),
        Err(error) => Err(McpError {
            code: ErrorCode::INTERNAL_ERROR,
            message: Cow::from(format!("Failed to persist verification dispatch: {error}")),
            data: None,
        }),
    }
}

/// Heartbeat staleness threshold (seconds) for deciding whether an assignee
/// is still considered active for verification-skip purposes. Aligned with
/// the same 5-minute window used by task-claim reclaim.
pub(super) const ASSIGNEE_STALE_SECS: i64 = 300;

tokio::task_local! {
    /// cas-eda0: present while Cassy itself closes a delivery it merged.
    pub(super) static CASSY_MERGE_CLOSE: ();
    /// GH #2282: present while Cassy closes a parked delivery it observed
    /// already contained in its recorded target.
    pub(super) static CONTAINED_RECONCILE_CLOSE: ();
    /// GH #2383: the exact dispatch owner Cassy acts for while it closes an
    /// approved verdict's saved close intent.
    pub(super) static VERDICT_CLOSE_OWNER: String;
}

/// GH #2383: run `close` as Cassy's close of an approved exact-dispatch
/// verdict. Train authority is the dispatch owner Cassy acts for, never the
/// verifier that recorded the verdict; every other gate is unchanged.
pub(crate) async fn as_verdict_owner_close<F: std::future::Future>(owner: String, close: F) -> F::Output {
    VERDICT_CLOSE_OWNER.scope(owner, as_cassy_merge_close(close)).await
}

pub(super) fn verdict_close_owner() -> Option<String> {
    VERDICT_CLOSE_OWNER.try_with(Clone::clone).ok()
}

/// GH #2282: run `close` as Cassy's reconcile of a parked delivery that
/// landed outside `worktree_merge`. With no reusable verdict, close
/// dispatches the post-merge verifier on the contained delivery instead of
/// refusing with G-70; an uncontained delivery is still refused.
pub(crate) async fn as_contained_reconcile_close<F: std::future::Future>(close: F) -> F::Output {
    CONTAINED_RECONCILE_CLOSE.scope((), close).await
}

pub(super) fn in_contained_reconcile_close() -> bool {
    CONTAINED_RECONCILE_CLOSE.try_with(|_| ()).is_ok()
}

/// cas-eda0: run `close` as Cassy's own post-merge close. Every ordinary
/// gate still applies; only the supervisor verification skip is withheld.
pub(crate) async fn as_cassy_merge_close<F: std::future::Future>(close: F) -> F::Output {
    CASSY_MERGE_CLOSE.scope((), close).await
}

pub(super) fn in_cassy_merge_close() -> bool {
    CASSY_MERGE_CLOSE.try_with(|_| ()).is_ok()
}

/// Prefix of every close response that found the task already closed.
pub(crate) const ALREADY_CLOSED_PREFIX: &str = "Already closed:";

pub(super) fn already_closed_message(task: &Task) -> String {
    let closed_at = task
        .closed_at
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "unknown time".to_string());
    format!(
        "{ALREADY_CLOSED_PREFIX} {} - {} (closed at {closed_at}). This call did not re-close \
         the task; closed_at and notes were left unchanged.",
        task.id, task.title
    )
}

/// cas-eda0: cross-process exclusive lock for one task's terminal close
/// write. Best effort: if the lock cannot be taken the write proceeds as
/// before, guarded only by the re-read.
pub(super) fn terminal_close_lock(cas_root: &std::path::Path, task_id: &str) -> Option<std::fs::File> {
    use fs2::FileExt;
    let dir = cas_root.join("locks");
    std::fs::create_dir_all(&dir).ok()?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("task-close-{task_id}.lock")))
        .ok()?;
    match file.lock_exclusive() {
        Ok(()) => Some(file),
        Err(error) => {
            tracing::warn!(%task_id, %error, "terminal close lock unavailable");
            None
        }
    }
}

pub fn required_verification_type(task_type: TaskType) -> VerificationType {
    if task_type == TaskType::Epic {
        VerificationType::Epic
    } else {
        VerificationType::Task
    }

}

/// Select close's current proof cycle without granting approval or changing state.
/// A pending/new dispatch prevents an older legacy row from authorizing close.
/// Daemon merge relays use the same selection before asking a worker to close;
/// repository, promotion and all other close gates remain authoritative.
pub fn close_cycle_verdict(
    root: &std::path::Path,
    dispatch: Option<&cas_types::VerificationDispatch>,
    legacy: Option<&cas_types::Verification>,
) -> cas_store::Result<Option<cas_types::Verification>> {
    match dispatch {
        Some(dispatch) if dispatch.state == cas_types::VerificationDispatchState::Resolved => {
            // An unbound system rejection can veto reuse, but cannot be
            // attributed to the verifier or authorize a typed close.
            let (_, verdict) = cas_store::current_verification(root, &dispatch.task_id)?;
            Ok(verdict.filter(|row| row.dispatch_id.as_deref() == Some(&dispatch.id)))
        }
        None => Ok(legacy.filter(|row| row.dispatch_id.is_none()).cloned()),
        _ => Ok(None),
    }
}

pub(super) fn delivery_audit_text_is_portable(value: &str) -> bool {
    delivery_audit_text_rejection(value).is_none()
}

pub(crate) fn delivery_audit_text_rejection(value: &str) -> Option<&'static str> {
    if value.chars().any(char::is_control) {
        return Some("contains control characters");
    }
    let lower = value.to_ascii_lowercase();
    if [
        "-----begin private key",
        "-----begin rsa private key",
        "token=",
        "password=",
        "secret=",
        "authorization:",
        "bearer ",
        "sk-",
        "ghp_",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return Some("is secret-shaped");
    }
    if value.split_whitespace().any(|token| {
        let token = token.trim_matches(|ch: char| "(),[]{}<>\"'".contains(ch));
        token.starts_with('/')
            || (token.len() >= 3
                && token.as_bytes()[1] == b':'
                && matches!(token.as_bytes()[2], b'/' | b'\\'))
    }) {
        return Some("contains a local absolute path");
    }
    None
}

// gate[G-32 park integrity]: No-code intent and proof (code proof required, code intent violated, inline note rejected)
// gate-audit[has_reviewable_code]: input Measured delivery content decides whether the no-code declaration is truthful; not an override.
pub(super) fn no_code_close_proof<'a>(
    task_id: &str,
    execution_note: Option<&str>,
    external_ref: Option<&'a str>,
    has_reviewable_code: bool,
) -> Result<Option<&'a str>, String> {
    if execution_note != Some("no-code") {
        return Ok(None);
    }
    let proof_reference = external_ref.map(str::trim).filter(|value| !value.is_empty()).ok_or_else(|| {
        crate::gates::tag("G-32", format!(
            "⚠️ NO-CODE PROOF REQUIRED\n\nTask {task_id} declares execution_note=no-code, but no external_ref was supplied inline or persisted on the task. Retry close with `{caller}task action=close id={task_id} execution_note=no-code external_ref=<portable-reference>` so the paired metadata is validated before verification dispatch.",
            caller = crate::tools::core::guidance::caller_prefix(),
        ))
    })?;
    if let Some(reason) = delivery_audit_text_rejection(proof_reference) {
        return Err(crate::gates::tag("G-32", format!(
            "⚠️ NO-CODE PROOF REQUIRED\n\nTask {task_id} declares execution_note=no-code, but the supplied external_ref {reason}. Retry with `{caller}task action=close id={task_id} execution_note=no-code external_ref=<portable-reference>` so the paired metadata is validated before verification dispatch.",
            caller = crate::tools::core::guidance::caller_prefix(),
        )));
    }
    if has_reviewable_code {
        return Err(crate::gates::tag("G-32", format!(
            "⚠️ NO-CODE INTENT VIOLATED\n\nTask {task_id} declares execution_note=no-code, but its task-attributed branch history contains reviewable code changes. Ask a live registered supervisor to run `{}` to clear the methodology and invalidate the old proof cycle, then complete the ordinary review/merge gates; no-code cannot be used to bypass code delivery proof.",
            super::super::proof_scope::methodology_recovery_command(task_id, ""),
        )));
    }
    Ok(Some(proof_reference))
}

pub(super) fn apply_no_code_close_proof(
    task: &mut cas_types::Task,
    inline_external_ref: Option<&str>,
    has_reviewable_code: bool,
) -> Result<(), String> {
    let inline = inline_external_ref.map(str::to_string);
    let persisted = task.external_ref.clone();
    let effective = inline.as_deref().or(persisted.as_deref());
    let proof = no_code_close_proof(
        &task.id,
        task.execution_note.as_deref(),
        effective,
        has_reviewable_code,
    )?;
    if inline.is_some() {
        task.external_ref = proof.map(str::to_string);
    }
    Ok(())
}

/// Validate the close-only no-code correction before any verification or task
/// projection can persist it. The correction is intentionally narrow: an
/// absent methodology may become `no-code`, and an existing `no-code` posture
/// may be repeated, but close cannot rewrite a methodology the verifier may
/// already have approved. The portable proof is part of the same declaration,
/// so both fields reach the pending verification projection together.
pub(super) fn prepare_no_code_close_metadata(
    task: &mut cas_types::Task,
    inline_execution_note: Option<&str>,
    inline_external_ref: Option<&str>,
) -> Result<(), String> {
    let validated_inline = match inline_execution_note {
        Some(raw) => {
            let validated = crate::tools::types::validate_execution_note(Some(raw))
                .map_err(|message| crate::gates::tag("G-32", message))?;
            if validated.as_deref() != Some("no-code") {
                return Err(crate::gates::tag("G-32", format!(
                    "INLINE EXECUTION NOTE REJECTED: task close accepts only execution_note=no-code, paired with a portable external_ref. Record other execution methodologies with `{}task action=update id={} execution_note=<methodology>` before requesting verification.",
                    crate::tools::core::guidance::caller_prefix(),
                    task.id,
                )));
            }
            if let Some(stored) = task.execution_note.as_deref()
                && stored != "no-code"
            {
                return Err(crate::gates::tag("G-32", format!(
                    "INLINE NO-CODE INTENT REJECTED: Task {} already records execution_note={stored}. task close may set no-code only when execution_note is empty or already no-code; it cannot replace a reviewed methodology. Ask a live registered supervisor to run `{}` to correct it and invalidate the old proof cycle, then retry close with portable proof; delivered code still requires ordinary delivery gates.",
                    task.id,
                    super::super::proof_scope::methodology_recovery_command(&task.id, "no-code"),
                )));
            }
            validated
        }
        None => None,
    };

    let effective_execution_note = validated_inline
        .as_deref()
        .or(task.execution_note.as_deref());
    if effective_execution_note != Some("no-code") {
        return Ok(());
    }

    let inline = inline_external_ref.map(str::to_string);
    let persisted = task.external_ref.clone();
    let effective_external_ref = inline.as_deref().or(persisted.as_deref());
    let proof = no_code_close_proof(&task.id, Some("no-code"), effective_external_ref, false)?
        .map(str::to_string);

    if validated_inline.is_some() {
        task.execution_note = Some("no-code".to_string());
    }
    if inline.is_some() {
        task.external_ref = proof;
    }
    Ok(())
}

/// Validate the optional durable artifact selected for a completion receipt.
///
/// This is deliberately performed before new receipt persistence:
/// receipt metadata is immutable, so accepting an out-of-contract path would
/// make the durable audit record itself misleading. Canonical paths prevent a
/// `..` component or symlink from escaping either the configured root or this
/// task's dedicated directory.
pub(super) fn validate_completion_artifact_path(
    cas_root: &std::path::Path,
    task_id: &str,
    artifact_path: &str,
) -> Result<(), TaskLifecycleGateError> {
    let reject = |message: String| TaskLifecycleGateError::ArtifactPath { message };
    let mut task_components = std::path::Path::new(task_id).components();
    if !matches!(task_components.next(), Some(std::path::Component::Normal(_)))
        || task_components.next().is_some()
    {
        return Err(reject("artifact task id must be one directory name, not an absolute path or traversal".into()));
    }
    if artifact_path.trim().is_empty() || artifact_path.len() > 4096 {
        return Err(reject(
            "artifact_path must be a non-empty path no longer than 4096 bytes.".to_string(),
        ));
    }
    let artifact_path = std::path::Path::new(artifact_path);
    if !artifact_path.is_absolute() {
        return Err(reject(
            "artifact_path must be an absolute path under the configured [factory] artifacts_root/<project-key>/<task-id>/."
                .to_string(),
        ));
    }

    let config = crate::config::Config::load(cas_root)
        .map_err(|error| reject(format!("could not load [factory] artifacts_root: {error}")))?;
    let configured_root =
        crate::config::resolved_factory_artifacts_root(config.factory().artifacts_root.as_deref());
    let canonical_artifact = artifact_path.canonicalize().map_err(|error| reject(format!(
        "completion artifact path gate: could not resolve {}: {error}. artifact_path must name an existing durable file or directory under configured [factory] artifacts_root/<project-key>/<task-id>/.",
        artifact_path.display(),
    )))?;
    let dirs = crate::config::factory_task_artifact_dirs(cas_root, &configured_root, task_id);
    let permitted = dirs
        .iter()
        .filter_map(|dir| crate::config::canonical_factory_task_artifact_dir(&configured_root, dir))
        .any(|dir| canonical_artifact.starts_with(dir));
    if !permitted {
        return Err(reject(format!(
            "artifact_path must resolve beneath this project's [factory] artifacts_root/<project-key>/<task-id>/ ({}), or its legacy artifacts_root/<task-id>/ ({}).",
            dirs[0].display(),
            dirs[1].display()
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NonIntegrationCloseReceipt {
    pub(super) artifact_path: String,
    pub(super) reference: String,
    pub(super) rationale: String,
    pub(super) supervisor_id: String,
    pub(super) supervisor_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ExternalVerificationCloseReceipt {
    pub(super) receipt_id: String,
    pub(super) evidence_reference: String,
    pub(super) factory_session_id: String,
    pub(super) supervisor_id: String,
    pub(super) supervisor_name: String,
}

#[derive(Debug)]
pub enum SupervisorAuthorityError {
    Identity(String),
    Store(String),
    /// cas-5d2e: the store was busy, so authority is unknown; retry later.
    StoreBusy(String),
    NotRegistered { caller_id: String, error: String },
    NotLive(cas_types::Agent),
}

/// A bookkeeping close of a parked delivery already on the repository's
/// published default branch. It approves no new code and never consults the
/// former worker's mutable checkout or historical/retired anchors.
#[derive(Debug)]
pub(super) struct PublishedDeliveryProof {
    pub(super) anchor: String,
    pub(super) target: String,
    pub(super) target_sha: String,
    pub(super) release_tag: String,
}

pub(super) fn published_delivery_proof(
    root: &std::path::Path,
    task: &Task,
    receipt: Option<&str>,
) -> Option<PublishedDeliveryProof> {
    if task.status != TaskStatus::AwaitingMerge
        || matches!(task.task_type, TaskType::Epic | TaskType::Gate)
    {
        return None;
    }
    let (repo, _) = crate::qa_batch::task_context(root, task).ok()?;
    let anchor = task.deliverables.factory_branch_anchor.as_deref()?;
    if !delivery_git::oid(anchor) { return None; }
    let anchor = crate::qa_batch::commit(&repo, anchor)?;
    if let Some(receipt) = receipt
        && crate::qa_batch::commit(&repo, receipt).as_deref() != Some(anchor.as_str())
    {
        return None;
    }
    if let Some(start) = task.deliverables.factory_branch_start.as_ref()
        && !git_commit_is_ancestor(&repo, &start.base_sha, &anchor)
    {
        return None;
    }
    // Publication cannot erase a current rejection. Missing or unreadable
    // verification state leaves the ordinary close gates in control.
    let (_, latest) = cas_store::current_verification(root, &task.id).ok()?;
    if latest.is_some_and(|verdict| verdict.status == VerificationStatus::Rejected) { return None; }
    let branch = crate::tools::core::task::repo_context::resolve_default_branch(&repo).ok()?;
    let target = format!("refs/remotes/origin/{branch}");
    let target_sha = crate::qa_batch::commit(&repo, &target)?;
    if !git_commit_is_ancestor(&repo, &anchor, &target_sha) { return None; }
    // A fresh main merge still owes its queue/receipt and correction gates.
    // This recovery is for shipped releases, whose version tag contains the
    // active delivery and is itself contained in the published default tip.
    let tags = crate::git_evidence::git_text(&repo,
        &["tag", "--list", "v*", "--contains", &anchor, "--merged", &target_sha])?;
    let release_tag = tags.lines().filter_map(|tag| {
        let version = semver::Version::parse(tag.strip_prefix('v')?).ok()?;
        Some((version, tag.to_string()))
    }).max_by(|left, right| left.0.cmp(&right.0))?.1;
    Some(PublishedDeliveryProof { anchor, target, target_sha, release_tag })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskCloseDisposition {
    Delivered,
    PublishedDelivery,
    NegativeResult,
    EvidenceOnly,
    Decision,
}

impl TaskCloseDisposition {
    pub(super) fn requires_delivery_gates(self) -> bool {
        matches!(self, Self::Delivered)
    }

    pub(super) fn terminal_outcome(self) -> cas_types::TaskTerminalOutcome {
        match self {
            Self::Delivered | Self::PublishedDelivery => cas_types::TaskTerminalOutcome::Delivered,
            Self::NegativeResult => cas_types::TaskTerminalOutcome::NegativeResult,
            Self::EvidenceOnly => cas_types::TaskTerminalOutcome::EvidenceOnly,
            Self::Decision => cas_types::TaskTerminalOutcome::Decision,
        }
    }
}

// gate-audit[forward]: G-26 Pure renderer; gate-close authority validation tags its refusal.
pub(in super::super) fn gate_supervisor_authority_error(
    operation: &str,
    error: SupervisorAuthorityError,
) -> String {
    match error {
        SupervisorAuthorityError::Identity(error) => format!(
            "GATE {operation} REJECTED: gate tasks require an authenticated registered supervisor; caller identity could not be resolved ({error})."
        ),
        SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => format!(
            "GATE {operation} REJECTED: supervisor authority could not be checked ({error})."
        ),
        SupervisorAuthorityError::NotRegistered { caller_id, error } => format!(
            "GATE {operation} REJECTED: caller `{caller_id}` is not a registered supervisor ({error})."
        ),
        SupervisorAuthorityError::NotLive(caller) => format!(
            "GATE {operation} REJECTED: only a live registered supervisor may start or close a gate. Caller `{}` has role {}.",
            caller.name, caller.role
        ),
    }
}

/// Audit text recorded on a `depth=light` task at close time, stating exactly
/// which rigor gates were skipped and why. Kept as a
/// self-contained `pub(crate)` fn (not an inline literal) so the wording
/// is unit-testable and stays in one place. The caller prepends a
/// `[timestamp]` and appends it to the task notes timeline.
pub(crate) fn light_skip_decision_note() -> String {
    "decision: depth=light close (speed mode) — skipped the verification jail \
     (no task-verifier dispatch; pending_verification left false). Reason: task \
     depth=light. Data-state guards (merge-state, uncommitted-work, \
     additive-only) still ran."
        .to_string()
}

/// cas-7998: sanitize a free-text close reason for safe embedding inside a
/// double-quoted `message="..."` argument of a suggested coordination command.
///
/// The verification-jail guidance prints a ready-to-run coordination call such
/// as `mcp__cas__coordination action=message ... message="Task X is ready to
/// close. Close reason: <reason>. ..."`. A raw reason containing a double quote
/// would prematurely terminate that quoted argument, and an embedded newline
/// would split the single-line command — in both cases the worker copies a
/// broken instruction. Collapse every run of whitespace (spaces, tabs,
/// newlines, CRs) into a single space and backslash-escape `\` then `"` so the
/// resulting text always stays inside one balanced double-quoted argument.
pub(crate) fn escape_close_reason_for_quoted_command(reason: &str) -> String {
    let collapsed = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    // Escape backslashes first so a pre-existing `\` before a quote can't
    // combine with the quote-escape we add and break the escaping.
    collapsed.replace('\\', "\\\\").replace('"', "\\\"")
}
