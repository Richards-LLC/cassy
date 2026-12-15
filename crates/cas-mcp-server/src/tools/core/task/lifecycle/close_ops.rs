use crate::delivery_identity::{ContentBoundary, DeliveryIdentity};
use crate::tools::core::task::audit;
pub mod gate_text;
mod loaded_proof;
mod registry_upkeep;
mod report_quality;
mod fast_lane_gate;
mod proof_claims;
pub mod gate_preflight;
pub(crate) use gate_preflight::is_merge_handoff;
use crate::tools::core::task::close_refusal;
#[cfg(test)]
mod loaded_proof_tests;
pub mod task_attribution;
pub use task_attribution::squash_receipt_qa_anchor;
mod evidence_only;
mod delivery_evolution;
mod delivery_git;
mod gate_allocations;
mod snapshot_approval;
mod rule_references;
mod added_comments;
mod added_sleeps;
mod dead_code;
pub use super::qa_dispatch::freshest_target_ref;
mod epic_verdict_cache;
mod receipt_scope;
mod doc_fragment_gate;
mod merge_queue_proof;
pub(crate) mod verified_delivery;
pub mod parked_push;
mod park_pr;
mod epic_autoclose;
mod epic_selfclose;
mod epic_spec_acceptance;
mod release_parent;
mod scoped_proof;
use scoped_proof::{ScopedProofTargetCache, proof_target_matches_module, proof_target_segments, required_scoped_proof_targets, scoped_proof_base_matches, scoped_proof_note_base, scoped_proof_note_covers, scoped_proof_note_head, scoped_proof_receipt_field, suggested_scoped_proof_command, uncovered_blast_radius_scope};
#[cfg(test)]
use scoped_proof::{canonical_scoped_proof_targets, legacy_required_scoped_proof_targets, parse_scoped_proof_target_args, proof_validation_targets, proof_validation_targets_within, resolve_scoped_proof_targets_without_cache, scoped_proof_command, scoped_proof_note_receipt, scoped_proof_test_inventory, scoped_proof_test_target};
pub(crate) use scoped_proof::{SourceModule, changed_source_modules, receipts_cover_targets, uncovered_blast_radius_modules};
mod proof_text;
use proof_text::{close_reason_artifacts_root, has_at_least_three_runs, has_loaded_proof_note, has_parallelism_16, has_passing_result, has_recorded_gate_decision, has_target_scope, loaded_proof_missing_evidence, platform_proof_missing_evidence, strip_path_punctuation, tmpfs_receipt_path_in_close_reason};
mod lightweight_lint;
use lightweight_lint::{DiffEntry, added_diff_entries, run_lightweight_structural_lint_at_tip};
#[cfg(test)]
use lightweight_lint::{comment_run_is_commented_out_code, parse_hunk_new_start};
pub(crate) use lightweight_lint::LightweightLintOutcome;
#[cfg(test)]
pub(crate) use lightweight_lint::{run_lightweight_structural_lint, run_lightweight_structural_lint_with_scope};
// cas-269ab: the Git evidence probes and the epic-measurement deadline live
// in `crate::git_evidence`; these re-exports keep every existing path valid.
use crate::git_evidence::measurement as epic_measurement;
use epic_measurement::CommandExt as _;
pub(crate) use crate::git_evidence::{
    KnownUnmergedCount, fetch_parent_branch_best_effort, git_commit_is_ancestor, git_merge_base,
    known_unmerged_factory_commits, resolve_branch_sha,
};
use crate::git_evidence::{
    BoundedFetch, FETCH_TIMEOUT, git_commit_parent_count, git_ref_exists, is_safe_git_refname,
    run_bounded_git_fetch, tree_path_blob,
};

use super::TaskLifecycleGateError;
use crate::harness_policy::{
    is_supervisor_from_env, supervisor_harness_from_env,
    verification_policy, worker_harness_from_env,
};
use crate::tools::core::imports::*;
use cas_types::TaskRisk;
pub mod close_context;
use close_context::{
    already_closed_message, apply_no_code_close_proof, ASSIGNEE_STALE_SECS,
    CloseVerificationDispatch, delivery_audit_text_is_portable, ExternalVerificationCloseReceipt,
    in_cassy_merge_close, in_contained_reconcile_close, no_code_close_proof,
    NonIntegrationCloseReceipt, prepare_no_code_close_metadata,
    published_delivery_proof, request_close_verification_dispatch, TaskCloseDisposition,
    terminal_close_lock, validate_completion_artifact_path, verdict_close_owner,
};
pub use close_context::{close_cycle_verdict};
pub use close_context::{required_verification_type};
pub(crate) use close_context::{ALREADY_CLOSED_PREFIX, as_cassy_merge_close, as_contained_reconcile_close, as_verdict_owner_close, delivery_audit_text_rejection, escape_close_reason_for_quoted_command, light_skip_decision_note, SupervisorAuthorityError};
pub(super) use close_context::gate_supervisor_authority_error;
pub use close_context::ParkSource;
pub mod close_proofs;
pub use close_proofs::{assembly_proof_line};
pub(crate) use close_proofs::{has_recorded_code_delivery, platform_risk_implausibility, retire_no_code_delivery_scope, shared_checkout_has_reviewable_changes, SharedCheckoutReviewScope, validate_supervisor_override, VerificationSkipReason};
use close_proofs::{
    BuildProofs, close_build_proofs, close_task_delivery_tip, concurrent_close_change,
    declared_risk_close_gaps, epic_assembly_proof_instruction, epic_build_proof_basis,
    has_delivery_to_measure, matching_assembly_proof, negative_result_missing_receipts,
    only_close_owned_changes, only_notes_changed, ops_only_epic_close_note,
    request_changes_role_gate, same_except_close_audit, snapshot_gate_range, validate_loaded_proof,
    validate_negative_result_reference, validate_risk_close_proofs_with_base_and_target_and_cache,
};
pub use close_proofs::persist_close_flags;
#[cfg(test)]
use close_proofs::{
    close_delivered_tip, validate_risk_close_proofs, validate_risk_close_proofs_with_base,
    validate_risk_close_proofs_with_base_and_head,
};
mod task_actions;
mod awaiting_merge_ops;
pub mod commit_identity;
pub use commit_identity::{commit_is_task_attributable, message_references_task, task_commit_identity};
pub(crate) use commit_identity::{AdditiveOnlyViolation, check_additive_only_branch_violations, check_value_only_branch_violations, classify_commit_receipt, clean_tree_receipt, CleanTreeReceipt, message_claims_other_task, ReceiptProvenance, task_commit_identity_in_repo, TaskCommitIdentity, UncommittedEntry};
use commit_identity::{
    commit_ids_match, current_factory_branch_receipt_for_identity,
    include_approved_verification_delivery_commits, merge_tip_contains_recorded_anchor,
    retain_foreign_violations, stray_main_checkout_edit_note,
};
#[cfg(test)]
pub(crate) use commit_identity::check_uncommitted_work;
mod regenerated_artifacts;
pub(crate) use regenerated_artifacts::{
    factory_branch_merge_conflict_paths, regenerated_artifact_drop_note,
};
use regenerated_artifacts::{
    is_reference_history_regeneration, parse_reference_history, PromotionAudit,
    REFERENCE_HISTORY_LEDGER, REFERENCE_HISTORY_REGEN_SUBJECT, ReferenceHistory,
    regenerable_build_artifact, target_identical_delivered_paths,
    without_promoted_changelog_fragments, without_promoted_doc_fragments,
    without_regenerated_artifacts, without_regenerated_history,
};
pub(super) use regenerated_artifacts::{artifact_left_to_regeneration_rule, delivery_source_paths};
pub mod delivery_content_gate;
use delivery_content_gate::{
    accepted_delivery_drop_decisions, anchored_delivery_content_gate,
    delivery_content_anchor_at_close, DELIVERY_GATE_BUDGET, delivery_gate_timeout,
    epic_anchor_content_presence, reviewed_delivery_drop_reason,
};
pub use delivery_content_gate::validated_delivery_drop_review;
#[cfg(test)]
pub(crate) use delivery_content_gate::run_factory_branch_merge_gate;
pub mod delivery_branch_resolution;
pub use delivery_branch_resolution::{close_measured_factory_branch, task_delivery_branch};
pub(crate) use delivery_branch_resolution::{count_task_attributable_unmerged_commits, has_recorded_no_delivery_state, merge_only_delivery, never_pushed_delivery_branch, no_code_task_without_own_commits, no_code_task_without_own_commits_judged, remote_branch_name, resolve_close_delivery_branch, task_changed_hands, task_without_own_commits_judged, unpushed_delivery_tip, worker_task_branch_ref};
#[cfg(test)]
use delivery_branch_resolution::handoff_prior_holders;
use delivery_branch_resolution::{
    anchored_parked_delivery_branch, checkout_is_clean, measure_no_delivery,
    no_delivery_source_is_empty_or_sibling_only, peer_lane_tip, task_delivery_branch_candidates,
    unpushed_delivery_tip_refusal,
};
pub mod merge_gate;
pub use merge_gate::{delivery_branch_tip};
pub(crate) use merge_gate::{count_unmerged_against_targets, count_unmerged_factory_commits, MergeStateGateOutcome, parked_delivery_head, resolve_or_fetch_commit, run_factory_branch_merge_gate_with_attribution, TaskCommitAttribution};
use merge_gate::{
    anchor_work_patches_equivalent_on_parent, commit_patches_cherry_equivalent_on_parent,
    commit_tip_tree_reachable_from, origin_remote_configured,
    run_factory_branch_merge_gate_for_delivery,
};
#[cfg(test)]
use merge_gate::resolve_trunk_refs;
pub mod close_merge_target;
pub use close_merge_target::{effective_close_work_target, resolve_close_gate_repo_root, resolve_close_parent_branch};
pub(crate) use close_merge_target::{check_close_merge_reality, check_factory_branch_merge_reality_with_delivery_mode, count_worker_branch_commits, epic_shipping, EpicShipping, MergeRealityOutcome, resolve_system_b_worktree_path};
#[cfg(test)]
pub(crate) use close_merge_target::check_factory_branch_merge_reality;
use close_merge_target::{
    format_close_success_message, is_safe_path_component, receipt_is_on_target,
    resolve_close_gate_default_branch, resolve_standalone_merge_target,
    resolve_system_b_worktree_path_for_repo, scoped_proof_base_for_work_target,
    supervisor_merged_anchor_close, system_b_expected_branch, validate_pre_close_worktree,
};
#[cfg(test)]
use close_merge_target::{DEFAULT_WORKTREE_BASE_PATH_TEMPLATE, system_b_worktree_base};
mod close_diff_stat;
use close_diff_stat::{
    epic_live_branch_ref, get_diff_stat_for_range, preferred_diff_target_ref,
    preferred_live_target_ref_for_delivery, released_epic_merge_ref, render_close_diff_stat,
    resolve_epic_close_anchor, TaskAttributedDiffStat,
};
pub(crate) use close_diff_stat::{get_worker_diff_stat, preferred_diff_target_ref_for_delivery};
pub mod commit_receipt_gate;
pub use commit_receipt_gate::TaskCommitReceiptWindow;
pub use commit_receipt_gate::{commit_is_merged_into_parent, find_squash_tree_match, resolve_task_commit_receipt_window};
pub(crate) use commit_receipt_gate::{check_zero_commit_close, observed_merged_delivery_tip, resolve_task_commit_receipt_sha, validate_task_commit_receipt, ZeroCommitCloseOutcome};
use commit_receipt_gate::{
    advance_clean_epic_after_child_integration, append_close_decision_note,
    append_close_decision_note_detached, CloseNoteTracker, COMMIT_RECEIPT_CLOCK_SKEW_SECS,
    commit_receipt_rejection, exported_test_receipts, keep_fresh_test_receipts,
    shipped_timeout_waiver, squash_preserves_tree, target_reachable_squash_of,
    task_commit_receipt_since, update_close_snapshot_preserving_notes,
    validate_lagging_epic_receipt_on_integration_branch,
};
#[cfg(test)]
use commit_receipt_gate::{delivery_is_proven_on_parent, remote_epic_contains_integration};
pub mod epic_branch_status;
pub use epic_branch_status::{collect_epic_ancestry_merges, collect_epic_branch_statuses_with_options, commit_landed, commit_time, EpicStatusCollection, EpicStatusOptions, RefTips};
pub(crate) use epic_branch_status::{CheckedRefRead, EPIC_CLOSE_GATE_BUDGET, EPIC_STATUS_BUDGET, EpicChildBranchStatus, EpicCloseGateOutcome, last_commit_unix, render_epic_status_collection, validate_stranded_branch_override_reason};
#[cfg(test)]
use epic_branch_status::{
    EPIC_CHILD_PROOF_CAP, format_unix_timestamp, live_branch_merge_evidence,
    reanchored_delivery_content_in_parent, ReanchoredDeliveryContent,
};
use epic_branch_status::{child_delivery_target, EpicGitSnapshot};
#[cfg(any(test, feature = "test-support"))]
pub use epic_branch_status::collect_epic_branch_statuses;
#[cfg(any(test, feature = "test-support"))]
pub use epic_branch_status::{forget_commit_facts};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use epic_branch_status::{render_epic_status_report, render_epic_status_report_with_stack};
mod epic_close_gate;
pub(crate) use epic_close_gate::{
    branch_content_direction, BranchContentDirection, run_epic_close_merge_gate,
};
use epic_close_gate::{branch_content_direction_with_snapshot, git_stdout_lines, own_lane_subjects};
#[cfg(test)]
use epic_close_gate::{branch_content_direction_against_ref, run_epic_close_merge_gate_with_budget};
mod reviewable_changes;
pub(crate) use reviewable_changes::{
    has_reviewable_changes, has_task_attributable_reviewable_changes,
    has_worker_committed_reviewable_changes, is_reviewable_path, run_search_manifest_gate,
    SearchManifestGateOutcome,
};
use reviewable_changes::parse_name_status_filtered;
mod pushed_receipt;
#[cfg(test)]
use pushed_receipt::parked_anchor_delivery_ref;
pub(crate) use pushed_receipt::{
    parked_anchor_advance_is_attributable, run_declared_pre_close_hook,
    validate_pushed_task_receipt,
};
use pushed_receipt::parked_anchor_advance_with_target_is_attributable;
pub mod content_presence;
pub use content_presence::{DeliveryContentPresence, TaskDeliveryRange};
pub use content_presence::{delivery_content_presence_from_base_on_target_for_task, delivery_content_presence_on_target, delivery_content_presence_on_target_for_task, prewalk_task_deliveries, release_delivery_has_source, release_dropped_path_reverted, release_generated_output};
pub(crate) use content_presence::{delivery_content_presence_in_parent, squash_text_paths_survive};
use content_presence::{
    commit_changes_path, delivered_patch_stands_on_target,
    delivery_content_presence_in_parent_for_paths, delivery_content_presence_on_target_for_paths,
    git_branch_name, reverse_delivery_patch_applies_to_tree, shipped_delivery_content_target,
};
pub(super) use content_presence::{
    delivery_content_presence_in_parent_leaving_artifacts, measure_in_parallel,
    prewalk_in_parent_deliveries,
};

/// cas-9fff: gate epic close when `epic_verification_owner` is set.
///
/// Fail closed: the caller must present an identity that matches `owner`.
/// An unknown / absent identity is a rejection (not a silent fall-through),
/// so a mis-routed completion prompt cannot close an owned epic without
/// credentials.
pub(crate) fn epic_close_owner_gate(
    epic_id: &str,
    owner: &str,
    caller_id: Option<&str>,
    caller_name: Option<&str>,
    caller_session: Option<&str>,
) -> Result<(), TaskLifecycleGateError> {
    // cas-cc74: trim owner + identity facets so write-boundary normalize and
    // close compare stay consistent (exact match after trim).
    let owner = owner.trim();
    let matches_owner = [caller_id, caller_name, caller_session]
        .into_iter()
        .flatten()
        .any(|id| id.trim() == owner);
    if matches_owner {
        return Ok(());
    }
    let has_identity = [caller_id, caller_name, caller_session]
        .into_iter()
        .flatten()
        .any(|s| !s.trim().is_empty());
    if !has_identity {
        return Err(TaskLifecycleGateError::OwnerIdentityUnknown {
            epic_id: epic_id.to_string(),
            owner: owner.to_string(),
        });
    }
    Err(TaskLifecycleGateError::OwnerMismatch {
        epic_id: epic_id.to_string(),
        owner: owner.to_string(),
    })
}

#[cfg(test)]
mod verification_dispatch_tests;

#[cfg(test)]
#[path = "close_ops/epic_delivery_window_tests.rs"]
mod epic_delivery_window_tests;

/// Test-only lifecycle boundaries for concurrent corrections and handoffs.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code))]
pub mod lifecycle_race_hook;

#[cfg(test)]
mod close_flag_race_tests;

#[cfg(test)]
mod risk_proof_tests;

#[cfg(test)]
mod delivery_audit_text_tests;

#[cfg(test)]
mod supervisor_override_tests;

mod close_prepare;
mod close_verify_and_commit;

/// The close attempt after the delivery checks that can refuse or park it.
struct CloseAfterParkChecks<'a> {
    req: TaskCloseRequest,
    inline_external_ref: Option<String>,
    phase: crate::tools::service::mutation_receipt::Phase,
    caller_task: String,
    task_store: &'a std::sync::Arc<dyn cas_store::TaskStore>,
    task: Task,
    close_snapshot: Task,
    close_notes: CloseNoteTracker<'a>,
    accepted_override_codes: Vec<&'static str>,
    registry_upkeep_notices: Vec<String>,
    close_disposition: TaskCloseDisposition,
    supervisor_override: bool,
    operator_recovery: Option<crate::recovery_decision::RecoveryDecision>,
    operator_recovery_below_tier_two: bool,
    no_delivery_declared: bool,
    no_delivery_task: Option<Task>,
    empty_delivery: bool,
    evidence_only_receipt: Option<NonIntegrationCloseReceipt>,
    negative_result_receipt: Option<NonIntegrationCloseReceipt>,
    external_verification_receipt: Option<ExternalVerificationCloseReceipt>,
    measured_evidence: Option<evidence_only::Measurement>,
    published_delivery: Option<close_context::PublishedDeliveryProof>,
    parent_epic: Option<Task>,
    close_project_root: std::path::PathBuf,
    declared_repo_context: Option<crate::tools::core::task::repo_context::RepoContext>,
    close_repo_verified: bool,
    resolved_parent_branch: String,
    worker_worktree_path: Option<std::path::PathBuf>,
    supervisor_closing_merged_anchor: bool,
    supervisor_closing_merged_receipt: bool,
    task_commit_identity: TaskCommitIdentity,
    commit_receipt_window: Option<TaskCommitReceiptWindow>,
    branch_head: Option<String>,
    parked_head: Option<String>,
    gone_epic_branch_receipt: Option<String>,
    epic_ci_deliveries: Vec<String>,
    published_epic_proof: Option<String>,
    epic_squash_target: Option<String>,
    ops_only_epic_note: Option<String>,
    recovered_epic: Option<Task>,
    deferred_epic_override_note: Option<String>,
    epic_issue_warning: String,
    spec_acceptance_warning: String,
    report_gate: super::report_proof::ReportGate,
    report_covered: bool,
    shipped_timeout_waiver: Option<String>,
    renew_expired_task_dispatch: Option<String>,
    takeover_head: Option<String>,
    reviewed_delivery: Option<verified_delivery::ReviewedDelivery>,
    depth_light: bool,
    is_factory_worker: bool,
    verification_enabled: bool,
    tier_two: bool,
    assignee_state: VerificationSkipReason,
    skip_reason: VerificationSkipReason,
    skip_verification: bool,
    supervisor_is_assignee: bool,
    rapid_unsampled: bool,
    verification_tier: Option<super::review_tier::TierDecision>,
    tier_skips_verifier: bool,
    release_verdict_covers: bool,
}

impl CasCore {
    // gate[G-27 park integrity]: External verification receipt rejected
    // gate-audit[forward]: G-27 External proof validation; close producer tags the refusal.
    fn validate_external_verification_close(
        &self,
        task: &cas_types::Task,
        task_store: &dyn cas_store::TaskStore,
        receipt_id: Option<&str>,
    ) -> Result<Option<ExternalVerificationCloseReceipt>, String> {
        let Some(receipt_id) = receipt_id else {
            return Ok(None);
        };
        let receipt_id = receipt_id.trim();
        let well_formed = receipt_id.strip_prefix("dr-").is_some_and(|digest| {
            digest.len() == 24 && digest.bytes().all(|b| b.is_ascii_hexdigit())
        });
        if !well_formed {
            return Err(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: external_verification_receipt must be a complete delegation receipt ID in the form dr-<24 hexadecimal characters>."
                    .to_string(),
            );
        }

        let caller = self.resolve_live_supervisor_authority().map_err(|error| match error {
            SupervisorAuthorityError::Identity(error) => format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: an authenticated live registered supervisor is required; caller identity could not be resolved ({error})."
            ),
            SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: supervisor authority could not be checked ({error})."
            ),
            SupervisorAuthorityError::NotRegistered { caller_id, error } => format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: caller `{caller_id}` is not a registered supervisor ({error})."
            ),
            SupervisorAuthorityError::NotLive(caller) => format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: only a live registered supervisor may present external delivery evidence. Caller `{}` has role {}.",
                caller.name, caller.role
            ),
        })?;
        let factory_session_id = caller
            .factory_session
            .as_deref()
            .map(str::trim)
            .filter(|session| !session.is_empty())
            .ok_or_else(|| {
                "EXTERNAL VERIFICATION RECEIPT REJECTED: the registered supervisor is not bound to a current factory session."
                    .to_string()
            })?;

        let expected_epic_id = if task.task_type == TaskType::Epic {
            task.id.clone()
        } else {
            task_store
                .get_parent_epic(&task.id)
                .map_err(|error| {
                    format!(
                        "EXTERNAL VERIFICATION RECEIPT REJECTED: failed to resolve the task's epic ({error})."
                    )
                })?
                .map(|epic| epic.id)
                .ok_or_else(|| {
                    "EXTERNAL VERIFICATION RECEIPT REJECTED: external production verification requires the closing task to belong to an epic."
                        .to_string()
                })?
        };

        let receipt_store = cas_store::SqliteDelegationReceiptStore::open(&self.cas_root)
            .map_err(|error| {
                format!(
                    "EXTERNAL VERIFICATION RECEIPT REJECTED: delegation receipt store could not be opened ({error})."
                )
            })?;
        let receipt = receipt_store.get(receipt_id).map_err(|_| {
            format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: delegation receipt `{receipt_id}` was not found in this Cassy project."
            )
        })?;
        if receipt.task_id != task.id {
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` belongs to task `{}`, not closing task `{}`.",
                receipt.task_id, task.id
            ));
        }
        if receipt.epic_id != expected_epic_id {
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` belongs to epic `{}`, not current epic `{expected_epic_id}`.",
                receipt.epic_id
            ));
        }
        if receipt.factory_session_id != factory_session_id {
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` belongs to factory session `{}`, not the registered supervisor's current factory session `{factory_session_id}`.",
                receipt.factory_session_id
            ));
        }
        if receipt.gate_kind != cas_store::EXTERNAL_PRODUCTION_VERIFICATION_GATE {
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` has gate `{}`; expected `{}`.",
                receipt.gate_kind,
                cas_store::EXTERNAL_PRODUCTION_VERIFICATION_GATE
            ));
        }
        if receipt.state != cas_store::DelegationReceiptState::Completed {
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` is `{}`; a completed receipt is required.",
                receipt.state
            ));
        }
        if receipt.terminal_verdict != Some(cas_store::DelegationVerdict::Pass) {
            let verdict = receipt
                .terminal_verdict
                .map(|verdict| verdict.to_string())
                .unwrap_or_else(|| "missing".to_string());
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` has terminal verdict `{verdict}`; pass is required."
            ));
        }
        let evidence_reference = receipt
            .evidence_reference
            .as_deref()
            .map(str::trim)
            .filter(|reference| !reference.is_empty())
            .ok_or_else(|| {
                format!(
                    "EXTERNAL VERIFICATION RECEIPT REJECTED: completed passing receipt `{receipt_id}` has no non-empty evidence reference."
                )
            })?;
        if let Some(reason) = delivery_audit_text_rejection(evidence_reference) {
            return Err(format!(
                "EXTERNAL VERIFICATION RECEIPT REJECTED: receipt `{receipt_id}` evidence reference {reason}."
            ));
        }

        Ok(Some(ExternalVerificationCloseReceipt {
            receipt_id: receipt.id,
            evidence_reference: evidence_reference.to_string(),
            factory_session_id: factory_session_id.to_string(),
            supervisor_id: caller.id,
            supervisor_name: caller.name,
        }))
    }

    /// Reopen a closed/blocked task, or reset one exact approved task-only scope.
    ///
    /// cas-3c23: reopening a Closed/merged task is a supervisor-only action.
    /// A factory worker told (by a stale director re-dispatch or coordination
    /// message) to work an already-Closed ticket must NOT be able to reopen
    /// it unilaterally — that's exactly the thrash loop cas-a7c8 diagnosed
    /// (reopen → re-verify already-shipped code → re-close, stomping main).
    /// The same supervisor-only gate applies to unblocking (cas-cd24): a
    /// blocked task is typically waiting on a supervisor decision (e.g. an
    /// acceptance criterion the worker correctly flagged as wrong), so
    /// lifting the block is kept a supervisor action too, for the same
    /// "don't let a stale signal cause unilateral state thrash" reason.
    ///
    /// cas-cd24: `reopen` previously only accepted `Closed` tasks —
    /// `Blocked` tasks had no documented path back to `Open` via this verb,
    /// forcing `update status=open` as an undiscoverable workaround that
    /// also silently dropped the `reason` (see
    /// `BUG-blocked-tasks-cannot-be-reopened.md`). Closed→Open behavior
    /// (status flip, `closed_at`/`factory_branch_anchor` reset) is
    /// unchanged; Blocked→Open is new and does not touch those
    /// closed-specific fields.
    ///
    /// cas-e1b5: a nonterminal task with the exact latest nonlegacy
    /// Approved/Skipped Resolved task-only dispatch may also be reopened to
    /// start a fresh review scope. The named dispatch is invalidated before
    /// moving the task to Open. Delivery-bound, rejected/error, superseded,
    /// and ordinary task states retain the existing rejection behavior.
    pub async fn cas_task_reopen(
        &self,
        Parameters(req): Parameters<TaskReopenRequest>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(message) = req
            .reason
            .as_deref()
            .and_then(crate::tools::core::task::caller_note_marker_rejection)
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        let task_store = self.open_task_store()?;

        let mut task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;
        let original_updated_at = task.updated_at;

        if task.status == TaskStatus::Cancelled {
            self.cancellation_supervisor().map_err(|message| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    message.replace("TASK CANCEL", "TASK REOPEN"),
                )
            })?;
        } else if !is_supervisor_from_env() {
            // gate[H-45 mcp]: MCP lifecycle role gates (supervisor-only actions)
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                crate::gates::tag("H-45", format!(
                    "task reopen rejected: only supervisors may reopen a closed or \
                     blocked task (CAS_AGENT_ROLE=supervisor). Task {} stays as-is. \
                     Message your supervisor if you believe this task needs rework \
                     or its blocker should be lifted — do not reopen it yourself.",
                    req.id
                )),
            ));
        }

        let fresh_scope_dispatch =
            super::proof_scope::close_authoritative_task_proof_dispatch(&self.cas_root, &task.id)
                .map_err(|reason| {
                    Self::error(
                        ErrorCode::INVALID_PARAMS,
                        format!(
                            "task fresh-scope recovery rejected: exact proof state for {} is unreadable ({reason})",
                            task.id
                        ),
                    )
                })?;

        if task.status != TaskStatus::Closed
            && task.status != TaskStatus::Cancelled
            && task.status != TaskStatus::Blocked
            && fresh_scope_dispatch.is_none()
        {
            let already_reopened = task.status == TaskStatus::Open
                && cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
                    .ok()
                    .flatten()
                    .is_some_and(|dispatch| {
                        dispatch.state == cas_types::VerificationDispatchState::Invalidated
                    });
            if already_reopened {
                return Ok(Self::success(format!(
                    "Reopened task idempotently: {} - {}",
                    req.id, task.title
                )));
            }
            return Err(Self::error(
                ErrorCode::INVALID_PARAMS,
                format!(
                    "Task is already {} (only closed or blocked tasks can be \
                     reopened, unless an exact Resolved task-only proof must be \
                     invalidated before fresh review scope). To change status \
                     directly, use: `{}task action=update id={} status=open`.",
                    task.status,
                    crate::tools::core::guidance::caller_prefix(),
                    req.id
                ),
            ));
        }

        let old_status = task.status;
        let reason = req
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .ok_or_else(|| {
                Self::error(
                    ErrorCode::INVALID_PARAMS,
                    "task reopen rejected: a non-empty reason is required to preserve the terminal-state audit trail",
                )
            })?;
        super::super::repeat_review::admit_repair(&self.cas_root, &task.id)?;
        let clear_blocked_hold = old_status == TaskStatus::Blocked;
        task.deliverables.no_delivery_close_intent = None;
        task.status = TaskStatus::Open;
        if matches!(old_status, TaskStatus::Closed | TaskStatus::Cancelled) {
            // cas-cd24: closed-specific resets stay gated to the closed
            // path so Closed→Open behavior is byte-for-byte unchanged
            // (AC2) — a Blocked task was never closed, so `closed_at` is
            // already `None` and clearing `factory_branch_anchor` here
            // would be a no-op at best, dead code at worst.
            task.closed_at = None;
            task.terminal_outcome = None;
            // A reopened task starts a fresh delivery cycle. Do not let the
            // daemon attribute a reused factory branch to the prior landed PR.
            task.deliverables.delivery_pr_number = None;
            task.deliverables.delivery_pr_merge_commit = None;
            task.deliverables.delivery_pr_merged_at = None;
            task.deliverables.factory_branch_start = None;
            // cas-cf64 (P2, anchor freshness — Scenario B): a stale
            // `factory_branch_anchor` from a PRIOR close/park cycle must not
            // survive a reopen as active authority. Preserve it as historical
            // task identity so an unmerged prior delivery cannot be relabeled
            // lane residue after a fresh lease, while
            // `park_task_awaiting_merge` starts the new cycle without an active
            // anchor.
            task.deliverables
                .retain_factory_branch_anchor_as_history();
        }
        task.updated_at = chrono::Utc::now();

        let actor_id = self.get_agent_id().map_err(|error| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("task reopen rejected: attributed actor is unavailable: {error}"),
            )
        })?;
        let actor = self.open_agent_store()?.get(&actor_id).map_err(|error| {
            Self::error(
                ErrorCode::INVALID_PARAMS,
                format!("task reopen rejected: attributed actor is unavailable: {error}"),
            )
        })?;
        // Terminal exits must be independently intelligible after replication:
        // the actor and the reason are both embedded in the note, rather than
        // relying on ephemeral caller context or a generic updated_at stamp.
        let reopen_note = audit::reopen_note(
            task.updated_at, old_status, fresh_scope_dispatch.is_some(), &actor, reason,
        );
        if task.notes.is_empty() {
            task.notes = reopen_note;
        } else {
            task.notes = format!("{}\n\n{}", task.notes, reopen_note);
        }
        let direct_write = (fresh_scope_dispatch.is_some() && old_status != TaskStatus::Closed)
            || matches!(old_status, TaskStatus::Closed | TaskStatus::Cancelled);
        if let Some(dispatch) = fresh_scope_dispatch
            .as_ref()
            .filter(|_| old_status != TaskStatus::Closed)
        {
            cas_store::invalidate_verification_dispatch_and_reopen_task_exact(
                &self.cas_root,
                &dispatch.id,
                &task,
                old_status,
            )
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!(
                    "Failed to atomically invalidate exact reviewed scope {} and reopen task {}: {error}",
                    dispatch.id, task.id
                )),
                data: None,
            })?;
        } else if matches!(old_status, TaskStatus::Closed | TaskStatus::Cancelled) {
            cas_store::reopen_terminal_task_atomic(
                &self.cas_root,
                &task,
                old_status,
                original_updated_at,
                cas_store::ParentDependencyUpdate::Unchanged,
            )
            .map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!(
                    "Failed to atomically invalidate proof cycle and reopen task {}: {error}",
                    task.id
                )),
                data: None,
            })?;
        } else {
            task.updated_at = task_store.update(&task).map_err(|e| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(format!("Failed to update: {e}")),
                data: None,
            })?;
        }

        let sync = direct_write
            .then(|| crate::store::publish_direct_task_write(&self.cas_root, &req.id).err())
            .flatten()
            .map(|error| format!("\nCloud sync of this reopen failed ({error}); peer machines will not see it until the task's next write."))
            .unwrap_or_default();

        if clear_blocked_hold {
            task_store
                .patch_execution_state(&req.id, &serde_json::json!({"blocked_hold": null}))
                .map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!(
                        "Task was reopened, but its structured blocked hold could not be cleared: {error}"
                    )),
                    data: None,
                })?;
        }

        let suffix = if fresh_scope_dispatch.is_some() && old_status != TaskStatus::Closed {
            " (invalidated the exact approved proof and opened a fresh verification scope)"
        } else {
            ""
        };
        Ok(Self::success(format!(
            "Reopened task: {} - {}{}{sync}",
            req.id, task.title, suffix
        )))
    }

}

#[cfg(test)]
mod awaiting_merge_anchor_tests;

#[cfg(test)]
mod parent_branch_resolver_tests;

#[cfg(test)]
mod additive_only_tests;

#[cfg(test)]
mod lightweight_lint_tests;

#[cfg(test)]
mod search_manifest_gate_tests;

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod merge_state_gate_tests;

#[cfg(test)]
mod merge_conflict_detection_tests;

#[cfg(test)]
mod system_b_worktree_resolution_tests;

#[cfg(test)]
mod epic_status_gate_tests;

#[cfg(test)]
mod zero_change_close_tests;

#[cfg(test)]
mod merge_reality_tests;

#[cfg(test)]
mod epic_close_owner_gate_tests;

#[cfg(test)]
mod zero_diff_spike_close_tests;

#[cfg(test)]
mod identical_delivery_tests;

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod recovery_delivery_tests;

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
pub mod no_code_close_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
#[path = "close_ops/blast_radius_park_tests.rs"]
pub mod blast_radius_park_tests;
#[cfg(test)]
#[path = "close_ops/dead_code_tests.rs"]
mod dead_code_tests;
#[cfg(test)]
#[path = "close_ops/g61_family_close_tests.rs"]
mod g61_family_close_tests;

#[cfg(test)]
#[path = "close_ops/merge_only_delivery_tests.rs"]
mod merge_only_delivery_tests;
