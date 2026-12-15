use crate::delivery_identity::{ContentBoundary, DeliveryIdentity};
use crate::mcp::tools::core::task::audit;
pub(crate) mod gate_text;
mod loaded_proof;
mod registry_upkeep;
mod report_quality;
mod fast_lane_gate;
mod proof_claims;
pub(crate) mod gate_preflight;
pub(crate) use gate_preflight::is_merge_handoff;
use crate::mcp::tools::core::task::close_refusal;
#[cfg(test)]
mod loaded_proof_tests;
pub(crate) mod task_attribution;
pub(crate) use task_attribution::squash_receipt_qa_anchor;
mod evidence_only;
mod delivery_evolution;
mod delivery_git;
mod gate_allocations;
mod snapshot_approval;
mod rule_references;
mod added_comments;
mod added_sleeps;
mod dead_code;
pub(crate) use super::qa_dispatch::freshest_target_ref;
mod epic_verdict_cache;
mod receipt_scope;
mod doc_fragment_gate;
mod merge_queue_proof;
pub(crate) mod verified_delivery;
pub(crate) mod parked_push;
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
use crate::mcp::tools::core::imports::*;
use cas_types::TaskRisk;
mod close_context;
use close_context::{
    already_closed_message, apply_no_code_close_proof, ASSIGNEE_STALE_SECS,
    CloseVerificationDispatch, delivery_audit_text_is_portable, ExternalVerificationCloseReceipt,
    in_cassy_merge_close, in_contained_reconcile_close, no_code_close_proof,
    NonIntegrationCloseReceipt, ParkSource, prepare_no_code_close_metadata,
    published_delivery_proof, request_close_verification_dispatch, TaskCloseDisposition,
    terminal_close_lock, validate_completion_artifact_path, verdict_close_owner,
};
pub(crate) use close_context::{
    ALREADY_CLOSED_PREFIX, as_cassy_merge_close, as_contained_reconcile_close,
    as_verdict_owner_close, close_cycle_verdict, delivery_audit_text_rejection,
    escape_close_reason_for_quoted_command, light_skip_decision_note, required_verification_type,
    SupervisorAuthorityError,
};
pub(super) use close_context::gate_supervisor_authority_error;
mod close_proofs;
pub(crate) use close_proofs::{
    assembly_proof_line, has_recorded_code_delivery, platform_risk_implausibility,
    retire_no_code_delivery_scope, shared_checkout_has_reviewable_changes,
    SharedCheckoutReviewScope, validate_supervisor_override, VerificationSkipReason,
};
use close_proofs::{
    BuildProofs, close_build_proofs, close_task_delivery_tip, concurrent_close_change,
    declared_risk_close_gaps, epic_assembly_proof_instruction, epic_build_proof_basis,
    has_delivery_to_measure, matching_assembly_proof, negative_result_missing_receipts,
    only_close_owned_changes, only_notes_changed, ops_only_epic_close_note, persist_close_flags,
    request_changes_role_gate, same_except_close_audit, snapshot_gate_range, validate_loaded_proof,
    validate_negative_result_reference, validate_risk_close_proofs_with_base_and_target_and_cache,
};
#[cfg(test)]
use close_proofs::{
    close_delivered_tip, validate_risk_close_proofs, validate_risk_close_proofs_with_base,
    validate_risk_close_proofs_with_base_and_head,
};
mod task_actions;
mod awaiting_merge_ops;
mod commit_identity;
pub(crate) use commit_identity::{
    AdditiveOnlyViolation, check_additive_only_branch_violations,
    check_value_only_branch_violations, classify_commit_receipt, clean_tree_receipt,
    commit_is_task_attributable, message_claims_other_task, message_references_task,
    ReceiptProvenance, task_commit_identity, task_commit_identity_in_repo, TaskCommitIdentity,
};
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
mod delivery_content_gate;
use delivery_content_gate::{
    accepted_delivery_drop_decisions, anchored_delivery_content_gate,
    delivery_content_anchor_at_close, DELIVERY_GATE_BUDGET, delivery_gate_timeout,
    epic_anchor_content_presence, reviewed_delivery_drop_reason,
};
pub(crate) use delivery_content_gate::validated_delivery_drop_review;
#[cfg(test)]
pub(crate) use delivery_content_gate::run_factory_branch_merge_gate;
mod delivery_branch_resolution;
pub(crate) use delivery_branch_resolution::{
    close_measured_factory_branch, count_task_attributable_unmerged_commits,
    has_recorded_no_delivery_state, merge_only_delivery, never_pushed_delivery_branch,
    no_code_task_without_own_commits, no_code_task_without_own_commits_judged, remote_branch_name,
    resolve_close_delivery_branch, task_changed_hands, task_delivery_branch,
    task_without_own_commits_judged, unpushed_delivery_tip, worker_task_branch_ref,
};
#[cfg(test)]
use delivery_branch_resolution::handoff_prior_holders;
use delivery_branch_resolution::{
    anchored_parked_delivery_branch, checkout_is_clean, measure_no_delivery,
    no_delivery_source_is_empty_or_sibling_only, peer_lane_tip, task_delivery_branch_candidates,
    unpushed_delivery_tip_refusal,
};
mod merge_gate;
pub(crate) use merge_gate::{
    count_unmerged_against_targets, count_unmerged_factory_commits, delivery_branch_tip,
    MergeStateGateOutcome, parked_delivery_head, resolve_or_fetch_commit,
    run_factory_branch_merge_gate_with_attribution, TaskCommitAttribution,
};
use merge_gate::{
    anchor_work_patches_equivalent_on_parent, commit_patches_cherry_equivalent_on_parent,
    commit_tip_tree_reachable_from, origin_remote_configured,
    run_factory_branch_merge_gate_for_delivery,
};
#[cfg(test)]
use merge_gate::resolve_trunk_refs;
mod close_merge_target;
pub(crate) use close_merge_target::{
    check_close_merge_reality, count_worker_branch_commits, effective_close_work_target,
    epic_shipping, EpicShipping, MergeRealityOutcome, resolve_close_gate_repo_root,
    resolve_close_parent_branch, resolve_system_b_worktree_path,
};
#[cfg(test)]
pub(crate) use close_merge_target::{
    check_factory_branch_merge_reality, check_factory_branch_merge_reality_with_delivery_mode,
};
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
mod commit_receipt_gate;
pub(crate) use commit_receipt_gate::{
    check_zero_commit_close, commit_is_merged_into_parent, find_squash_tree_match,
    observed_merged_delivery_tip, resolve_task_commit_receipt_sha,
    resolve_task_commit_receipt_window, TaskCommitReceiptWindow, validate_task_commit_receipt,
    ZeroCommitCloseOutcome,
};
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
mod epic_branch_status;
pub(crate) use epic_branch_status::{
    collect_epic_ancestry_merges, collect_epic_branch_statuses_with_options, commit_landed,
    commit_time, EPIC_CLOSE_GATE_BUDGET, EPIC_STATUS_BUDGET, EpicChildBranchStatus,
    EpicCloseGateOutcome, EpicStatusOptions, RefTips, render_epic_status_collection,
    validate_stranded_branch_override_reason,
};
#[cfg(test)]
use epic_branch_status::{
    EPIC_CHILD_PROOF_CAP, format_unix_timestamp, live_branch_merge_evidence,
    reanchored_delivery_content_in_parent, ReanchoredDeliveryContent,
};
use epic_branch_status::{child_delivery_target, EpicGitSnapshot};
#[cfg(test)]
pub(crate) use epic_branch_status::{
    CheckedRefRead, collect_epic_branch_statuses, forget_commit_facts, last_commit_unix,
    render_epic_status_report, render_epic_status_report_with_stack,
};
mod epic_close_gate;
pub(crate) use epic_close_gate::{BranchContentDirection, run_epic_close_merge_gate};
use epic_close_gate::{branch_content_direction_with_snapshot, git_stdout_lines, own_lane_subjects};
#[cfg(test)]
pub(crate) use epic_close_gate::branch_content_direction;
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
pub(crate) use pushed_receipt::{run_declared_pre_close_hook, validate_pushed_task_receipt};
#[cfg(test)]
pub(crate) use pushed_receipt::parked_anchor_advance_is_attributable;
use pushed_receipt::parked_anchor_advance_with_target_is_attributable;
mod content_presence;
pub(crate) use content_presence::{
    delivery_content_presence_from_base_on_target_for_task, delivery_content_presence_in_parent,
    delivery_content_presence_on_target, delivery_content_presence_on_target_for_task,
    DeliveryContentPresence, prewalk_task_deliveries, release_delivery_has_source,
    release_dropped_path_reverted, release_generated_output, squash_text_paths_survive,
    TaskDeliveryRange,
};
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
#[cfg(test)]
pub(crate) mod lifecycle_race_hook;

#[cfg(test)]
mod close_flag_race_tests;

#[cfg(test)]
mod risk_proof_tests;

#[cfg(test)]
mod delivery_audit_text_tests;

#[cfg(test)]
mod supervisor_override_tests;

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

    pub async fn cas_task_close(
        &self,
        params: Parameters<TaskCloseRequest>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_close_with_completion(params, None, None, None, None, None)
            .await
    }

    pub async fn cas_task_close_with_completion(
        &self,
        params: Parameters<TaskCloseRequest>,
        completion_receipt: Option<String>,
        external_verification_receipt: Option<String>,
        negative_result: Option<NegativeResultCloseRequest>,
        inline_external_ref: Option<String>,
        inline_execution_note: Option<String>,
    ) -> Result<CallToolResult, McpError> {
        self.cas_task_close_with_dispositions(params, completion_receipt,
            external_verification_receipt, negative_result, None,
            inline_external_ref, inline_execution_note, None).await
    }

    pub async fn cas_task_close_with_dispositions(
        &self,
        Parameters(req): Parameters<TaskCloseRequest>,
        completion_receipt: Option<String>,
        external_verification_receipt: Option<String>,
        negative_result: Option<NegativeResultCloseRequest>,
        evidence_only: Option<EvidenceOnlyCloseRequest>,
        inline_external_ref: Option<String>,
        inline_execution_note: Option<String>,
        operator_decision: Option<String>,
    ) -> Result<CallToolResult, McpError> {
        let id = req.id.clone();
        let mut close = crate::async_runtime::heap_future(|| {
            self.close_task_with_dispositions_inner(Parameters(req), completion_receipt,
                external_verification_receipt, negative_result, evidence_only,
                inline_external_ref, inline_execution_note, operator_decision)
        });
        // This operation is thread-local: scope each poll, never an await
        // that could resume on another executor thread. The ancestry memo
        // (cas-9184) is carried between polls and installed within each.
        let mut ancestry = crate::git_evidence::AncestryMemo::default();
        let mut result = std::future::poll_fn(|cx| {
            let _operation = cas_store::shared_db::connection_operation("close");
            let _ancestry = ancestry.enter();
            std::future::Future::poll(close.as_mut(), cx)
        }).await;
        if let Err(error) = crate::mcp::tools::core::task::close_refusal::record(&self.cas_root, &id, &result) {
            tracing::warn!(task_id = %id, %error, "could not record latest close outcome for progress watchdog");
        }
        #[cfg(test)]
        lifecycle_race_hook::fire_before_handoff(&id);
        if result.as_ref().is_ok_and(|result| {
            result.is_error.unwrap_or(false)
                && !result.content.iter().any(|content| matches!(content,
                    rmcp::model::ContentBlock::Text(text) if text.text.lines().any(is_merge_handoff)))
        }) {
            return result;
        }
        let note = self.advance_queue_after_delivery(&id).await;
        match note {
            Ok(Some(note)) => if let Ok(result) = result.as_mut() {
                result.content.push(rmcp::model::ContentBlock::text(note));
            },
            Err(error) => tracing::warn!(task_id=%id, %error, "worker task queue advancement deferred"),
            Ok(None) => {},
        }
        self.autoclose_parent_epic(&id).await;
        result
    }

    // gate-audit[supervisor_override]: bypass G-33,G-51,G-53,G-68,G-74,G-61,G-78,G-83,G-125,G-171 Each accepted close waiver is carried to the final response after compaction.
    // gate-audit[stranded_branch_override]: bypass G-125 A live supervisor accepts measured stranded children; malformed waiver authority still refuses.
    // gate-audit[skip_verification]: selector Derived waiver outcome; the external supervisor_override acceptor supplies G-68 exactly once.
    // gate-audit[bypass_close_gates]: selector A measured non-delivery disposition selects applicable checks; it does not waive a delivered-code check.
    // gate-audit[evidence_only]: selector Chooses a separately authorized, measured non-integration terminal disposition.
    // gate-audit[negative_result]: selector Chooses a separately authorized, measured negative result; no code delivery is approved.
    // gate-audit[validate_supervisor_override]: selector Validation of authority; only explicit accepted_override_codes at actual waived checks count.
    // gate-audit[shipped_timeout_waiver]: selector Replays a previously issued exact-dispatch approval; lookup does not mint an override.
    // gate-audit[tags_from]: registry_upkeep.rs#finish
    // gate-audit[no_delivery]: selector Chooses the separately measured non-delivery disposition; does not approve a delivered-code bypass.
    // gate-audit[skip_reason]: selector Derived verification disposition; only actual waived gates contribute override codes.
    async fn close_task_with_dispositions_inner(
        &self,
        Parameters(mut req): Parameters<TaskCloseRequest>,
        completion_receipt: Option<String>,
        external_verification_receipt: Option<String>,
        negative_result: Option<NegativeResultCloseRequest>,
        evidence_only: Option<EvidenceOnlyCloseRequest>,
        inline_external_ref: Option<String>,
        inline_execution_note: Option<String>,
        operator_decision: Option<String>,
    ) -> Result<CallToolResult, McpError> {
        #[cfg(test)]
        crate::async_runtime::stack_probe::mark("close_body");
        let _phase = crate::mcp::tools::service::mutation_receipt::phase("close_gates");
        let caller_task = format!("{}task", self.guidance_prefix());
        if let Some(message) = [req.reason.as_deref(), req.stranded_branch_override.as_deref()]
            .into_iter()
            .flatten()
            .find_map(crate::mcp::tools::core::task::caller_note_marker_rejection)
        {
            return Err(Self::error(ErrorCode::INVALID_PARAMS, message));
        }
        let task_store = self.open_task_store()?;
        let mut task = task_store.get(&req.id).map_err(|e| McpError {
            code: ErrorCode::INVALID_PARAMS,
            message: Cow::from(format!("Task not found: {e}")),
            data: None,
        })?;
        if let Some(rebound) = self.rebind_inherited_start_before_park(task_store.as_ref(), &task) {
            task = rebound;
        }

        // gate[G-181 park integrity]: A close during a worker's context checkpoint would park partial work
        if matches!(task.status, TaskStatus::InProgress | TaskStatus::Blocked)
            && self.caller_is_task_assignee(&task)
            && self.get_agent_id().ok()
                .and_then(|id| self.open_agent_store().ok()?.get(&id).ok())
                .is_some_and(|agent| crate::worker_lifecycle::checkpoint_in_flight(&agent))
        {
            return Ok(Self::tool_error(crate::gates::tag("G-181", format!(
                "CHECKPOINT IN FLIGHT: Cassy asked you to checkpoint {id}, and a close would park partial work as awaiting_merge. \
                 Commit, push, write HANDOFF.md, then send `{prefix}coordination action=message target=supervisor kind=respawn task_id={id} summary=Checkpoint message=<return contract>`. \
                 The replacement worker continues this task and closes it when done.",
                id = task.id, prefix = crate::mcp::tools::core::guidance::caller_prefix(),
            ))));
        }

        if super::super::repeat_review::settle(&self.cas_root, &task.id)
            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?.is_some()
        {
            task = task_store.get(&req.id).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
        }

        if let Some(id) = verdict_close_owner().or_else(|| self.get_registered_agent_id_read_only().ok())
            && let Ok(actor) = self.open_agent_store()?.get(&id) && actor.role != cas_types::AgentRole::Worker {
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&task,&actor)
                .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST,error))?;
        }
        if let Err(message) = crate::qa_batch::release_close::validate_task(&self.cas_root, &task) {
            return Ok(Self::tool_error(message));
        }

        if !task.is_terminal()
            && let Err(message) = crate::phase_outcome::check(&self.cas_root, task_store.as_ref(), &task.id, true)
        {
            return Ok(close_refusal::gate("phase_outcome_gate", "provide_outcome_receipt", message));
        }
        let mut accepted_override_codes = Vec::new();
        if task.task_type == TaskType::Epic && !task.is_terminal() {
            if let Ok(actor) = self.get_agent_id() {
                if let Err(error) = crate::qa_post_release::arm_on_merge(&self.cas_root,&task,&actor) {
                    tracing::warn!(%error,epic=%task.id,"could not arm post-release fallback");
                }
            }
            if let Some(reason) = crate::qa_post_release::gate_with_overrides(&self.cas_root,&task,false,&mut accepted_override_codes) {
                return Ok(close_refusal::gate("post_release_gate", "complete_post_release_check", reason));
            }
            // An override use appends an audit note; do not overwrite it later.
            task = task_store.get(&req.id).map_err(|e|Self::error(ErrorCode::INTERNAL_ERROR,e.to_string()))?;
        }
        // cas-c202: the row every gate below is evaluated against. The terminal
        // write refuses if another actor reopened the task or corrected its
        // proof scope meanwhile, instead of writing this copy back over it.
        let close_snapshot = task.clone();
        // Track only this request's unpersisted suffix. Stored history may be
        // rewritten (for example to correct provenance) while gates run.
        let mut close_notes = CloseNoteTracker::new(task_store.as_ref(), &task);
        if let Some(note) = crate::qa_batch::release_close::binding_note(&self.cas_root, &task.id) {
            close_notes.record(&mut task, &note);
        }

        // GH #886: local `blocks` edges no longer serialize task start, but
        // they remain a close/merge gate. Check before any close disposition,
        // verification dispatch, or completion-receipt projection so every
        // close path (including awaiting-merge re-close) observes the same
        // invariant. Terminal tasks retain their existing idempotent close
        // behavior even if a dependency was added after they closed.
        // cas-4b22: a blocker whose own delivery is already on its target has
        // shipped; only its bookkeeping close is missing, so it no longer holds.
        if !task.is_terminal() {
            let mut held = Vec::new();
            for blocker in super::super::open_blocker_ids(task_store.as_ref(), &req.id)? {
                match task_store.get(&blocker).ok().and_then(|row| crate::qa_batch::shipped_anchor(&self.cas_root, &row)) {
                    Some(anchor) => close_notes.record(&mut task, &format!(
                        "Blocker {blocker} already shipped: its delivery {anchor} is on its target, so it does not hold this close."
                    )),
                    None => held.push(blocker),
                }
            }
            // gate[G-21 park as-of]: Open blocks dependency at close (shipped-blocker exemption)
            if !held.is_empty() {
                return Ok(Self::tool_error(crate::gates::tag("G-21", format!(
                    "Cannot close task {}: blocking dependencies are still open: {}. Close those blocker tasks first, \
                     or remove an incorrect `blocks` dependency with `{}task action=dep_remove id={} to_id=<blocker-id> dep_type=blocks`. \
                     A blocker whose delivery is already on its target no longer holds a close; these have none there.",
                    req.id, held.join(", "), crate::mcp::tools::core::guidance::caller_prefix(), req.id
                ))));
            }
        }

        let supervisor_override = req.supervisor_override.unwrap_or(false);
        if let Err(message) = validate_supervisor_override(
            supervisor_override,
            req.reason.as_deref(),
            !supervisor_override || self.resolve_live_supervisor_authority().is_ok(),
        ) {
            return Ok(Self::tool_error(message));
        }
        // gate[G-164 close-after-merge integrity]: Operator recovery decision for a contained historical delivery
        // GH #2270: the operator's recorded batch decision, not a per-task
        // override, authorizes this recovery. The containment proof runs later.
        let operator_recovery = match operator_decision.as_deref() {
            None => None,
            Some(id) => {
                let refusal = |why: String| Self::tool_error(crate::gates::tag("G-164", format!(
                    "OPERATOR RECOVERY DECISION REJECTED: {why}. The operator records one decision per epic with `cas task recovery-decision --scope <epic-id> --note \"...\"`; a live registered supervisor then closes each contained delivery with operator_decision=<id> commit_receipt=<containment commit> and no supervisor_override."
                )));
                if supervisor_override {
                    return Ok(refusal("operator_decision replaces supervisor_override and cannot be combined with it".into()));
                }
                if self.resolve_live_supervisor_authority().is_err() {
                    return Ok(refusal("only a live registered supervisor may cite an operator recovery decision".into()));
                }
                if req.commit_receipt.is_none() {
                    return Ok(refusal("cite the containment commit with commit_receipt".into()));
                }
                match crate::recovery_decision::authorize(&self.cas_root, task_store.as_ref(), &task.id, id) {
                    Ok(decision) => Some(decision),
                    Err(why) => return Ok(refusal(why)),
                }
            }
        };

        // This is a declaration for one attempt, never a sticky methodology
        // or a new close disposition. Delivered keeps its verification and
        // dirty-work checks even after absence of delivery has been proven.
        let no_delivery_declared = req.no_delivery.unwrap_or(false);
        if no_delivery_declared {
            if req.reason.as_deref().is_none_or(|reason| reason.trim().is_empty()) {
                return Ok(Self::tool_error(crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: no_delivery=true requires a non-empty reason for this attempt.")));
            }
            // gate[G-23 park integrity]: Close-disposition exclusivity
            if req.commit_receipt.is_some() || completion_receipt.is_some()
                || external_verification_receipt.is_some() || negative_result.is_some()
                || evidence_only.is_some() || inline_execution_note.is_some()
                || inline_external_ref.is_some() || supervisor_override
                || req.stranded_branch_override.is_some()
                || matches!(task.task_type, TaskType::Gate | TaskType::Epic)
            {
                return Ok(Self::tool_error(crate::gates::tag("G-23", "NO DELIVERY CLOSE REJECTED: no_delivery is a separate declaration for individual helpers; cannot combine it with delivery receipts, methodologies, overrides or other close dispositions.")));
            }
        }

        // cas-6c50 / GH #243: a measured negative result is a completed
        // outcome, not a delivery waiting to merge and not a changes request.
        // Validate its supervisor authority and all three receipts before any
        // close projection. Ordinary requests take the `None` path and retain
        // the existing gate sequence and response text unchanged.
        if evidence_only.is_some() && (negative_result.is_some()
            || completion_receipt.is_some() || external_verification_receipt.is_some()
            || task.task_type == TaskType::Gate || task.task_type == TaskType::Epic)
        {
            return Ok(Self::tool_error(crate::gates::tag("G-23", "EVIDENCE ONLY CLOSE REJECTED: evidence_only is a distinct non-integration disposition for individual report tasks; cannot combine with negative_result, completion_receipt, external_verification_receipt, Gate or Epic.")));
        }
        let evidence_only_receipt = match self.validate_nonintegration_close(
            &req.id, &req, evidence_only.as_ref(), "evidence_only") {
            Ok(receipt) => receipt,
            Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-24", message))),
        };
        if task.task_type == TaskType::Gate && completion_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag("G-23", format!(
                "GATE CLOSE REJECTED: task {} closes directly on a recorded DECISION note; a worker completion receipt is not applicable.",
                task.id
            ))));
        }
        if completion_receipt.is_some() && external_verification_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag(
                "G-23",
                "TASK CLOSE REJECTED: completion_receipt and external_verification_receipt are distinct delivery contracts and cannot be supplied together.",
            )));
        }
        if negative_result.is_some() && external_verification_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag(
                "G-23",
                "TASK CLOSE REJECTED: negative_result and external_verification_receipt are distinct close dispositions and cannot be supplied together.",
            )));
        }
        if task.task_type == TaskType::Gate && external_verification_receipt.is_some() {
            return Ok(Self::tool_error(crate::gates::tag("G-23", format!(
                "GATE CLOSE REJECTED: task {} has the Decision disposition; external_verification_receipt is not applicable.",
                task.id
            ))));
        }
        if task.task_type == TaskType::Gate && negative_result.is_some() {
            return Ok(Self::tool_error(crate::gates::tag("G-23", format!(
                "GATE CLOSE REJECTED: task {} has the Decision disposition; negative_result is not applicable.",
                task.id
            ))));
        }

        let negative_result_receipt =
            match self.validate_nonintegration_close(&req.id, &req, negative_result.as_ref(), "negative_result") {
                Ok(receipt) => receipt,
                Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-24", message))),
            };
        let verification_configured = self.load_config().verification_enabled();
        let policy = verification_policy(supervisor_harness_from_env(), worker_harness_from_env());
        let report_gate = if negative_result_receipt.is_none() && evidence_only_receipt.is_none()
            && task.task_type != TaskType::Gate
            && !matches!(task.status, TaskStatus::Closed | TaskStatus::Cancelled)
        {
            let mut effective = task.clone();
            let _ = prepare_no_code_close_metadata(
                &mut effective,
                inline_execution_note.as_deref(),
                inline_external_ref.as_deref(),
            );
            match super::report_proof::require_report_verdict(
                &self.cas_root, verification_configured, &close_snapshot, &effective,
            ).and_then(|gate| gate.retire_stale(&self.cas_root)) {
                Ok(gate) => gate,
                Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-68", message))),
            }
        } else {
            super::report_proof::ReportGate::Exempt
        };
        let report_covered = report_gate.covered();
        // gate-audit[published_delivery]: selector Immutable active-anchor ancestry proves an already-published delivery; it cannot authorize an unshipped or newer cycle.
        let published_delivery = (!report_covered && negative_result_receipt.is_none() && evidence_only_receipt.is_none()
            && completion_receipt.is_none() && external_verification_receipt.is_none()
            && !no_delivery_declared && inline_execution_note.is_none() && inline_external_ref.is_none())
            .then(|| published_delivery_proof(&self.cas_root, &task, req.commit_receipt.as_deref()))
            .flatten();
        let close_disposition = if task.task_type == TaskType::Gate {
            if let Err(message) = self.validate_gate_decision_close(&task) {
                return Ok(Self::tool_error(crate::gates::tag("G-26", message.to_string())));
            }
            TaskCloseDisposition::Decision
        } else if evidence_only_receipt.is_some() {
            TaskCloseDisposition::EvidenceOnly
        } else if negative_result_receipt.is_some() {
            TaskCloseDisposition::NegativeResult
        } else if published_delivery.is_some() {
            TaskCloseDisposition::PublishedDelivery
        } else {
            TaskCloseDisposition::Delivered
        };
        if let Some(proof) = published_delivery.as_ref() {
            close_notes.record(&mut task, &format!("MAIN_ANCESTRY_CLOSE: {}", serde_json::json!({
                "anchor": proof.anchor, "target": proof.target, "target_sha": proof.target_sha,
                "release_tag": proof.release_tag,
                "disposition": "already_published", "park_gates": "not_replayed_after_publication",
            })));
        }

        let external_verification_receipt = match self.validate_external_verification_close(
            &task,
            task_store.as_ref(),
            external_verification_receipt.as_deref(),
        ) {
            Ok(receipt) => receipt,
            Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-27", message))),
        };

        // cas-6d0b / cas-b269: short-circuit already-Closed before
        // merge/review/verification gates. Do not re-success, overwrite
        // closed_at, or demand CODE_REVIEW_REQUIRED.
        if super::stale_close_guard::is_terminal_closed(task.status)
            || task.status == TaskStatus::Closed
        {
            return Ok(Self::success(already_closed_message(&task)));
        }
        // gate[G-30 park integrity]: Cancelled task cannot be closed
        if task.status == TaskStatus::Cancelled {
            return Ok(Self::tool_error(crate::gates::tag("G-30", format!(
                "TASK CLOSE REJECTED: {} is cancelled without delivery, not closed/delivered. Reopen it first if work should resume; otherwise leave its cancellation history intact.",
                task.id
            ))));
        }

        // A delivery's refusals collect here, so one reply names every failure.
        // They are returned before anything can park, verify or close.
        let park_gated =
            close_disposition.requires_delivery_gates() && task.task_type != TaskType::Epic;
        let mut gate_refusals = Vec::new();

        // GH #1235: a reported/future proof is not completed evidence merely
        // because verification is disabled or another gate approves the task.
        if let Some(reason) = req.reason.as_deref() {
            let receipt_root = self
                .resolve_worker_worktree_path(&task, None)
                .ok()
                .flatten()
                .or_else(|| resolve_close_gate_repo_root(&self.cas_root).ok())
                .unwrap_or_else(|| {
                    self.cas_root.parent().unwrap_or(&self.cas_root).to_path_buf()
                });
            // gate[G-31 park integrity]: Proof claim receipt required
            if let Err(message) = proof_claims::validate_claims(reason, &self.cas_root, &receipt_root, &task.id) {
                let message = crate::gates::tag("G-31", message);
                if !park_gated {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
                }
                gate_refusals.push(message);
            }
        }

        // cas-099d, recurring after GH #272/#294/#304/#333: close-time
        // no-code intent is delivery metadata, not a separate task-scope edit.
        // Validate the bounded correction and its paired proof before any
        // verification dispatch or task projection can lock partial metadata.
        // An already-approved task with no stored methodology can still apply
        // the pair atomically in its final close write.
        if close_disposition.requires_delivery_gates()
            && let Err(message) = prepare_no_code_close_metadata(
                &mut task,
                inline_execution_note.as_deref(),
                inline_external_ref.as_deref(),
            )
        {
            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
        }

        if supervisor_override && is_supervisor_from_env() && req.reason.as_deref().is_some_and(|reason|
            tmpfs_receipt_path_in_close_reason(reason, close_reason_artifacts_root(&self.cas_root).as_deref()).is_some())
        { accepted_override_codes.push("G-33"); }
        // gate[G-33 park as-of]: Tmpfs proof receipt rejected
        if !(supervisor_override && is_supervisor_from_env())
            && let Some(reason) = req.reason.as_deref()
            && let Some(path) = tmpfs_receipt_path_in_close_reason(
                reason,
                close_reason_artifacts_root(&self.cas_root).as_deref(),
            )
        {
            let message = crate::gates::tag("G-33", format!(
                "TMPFS PROOF RECEIPT REJECTED: close reason cites `{path}` as evidence. Durable proof must not live on tmpfs. Store it under the configured [factory] artifacts_root/<project-key>/<task-id>/ (or another sanctioned durable artifacts root) and retry; harness scratchpads under /tmp are ephemeral and cannot be close evidence. If that path is discussion rather than a cited receipt, cite your durable artifact under artifacts_root/<project-key>/<task-id>/ in the same reason and the mention will pass. A supervisor may use supervisor_override=true only for a legitimate historical reference."
            ));
            if !park_gated {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
            }
            gate_refusals.push(message);
        }

        // gate[G-35 park as-of]: Shipped-timeout waiver
        // cas-4b22: supervisor policy. Shipped work may pass a timed-out
        // verifier dispatch only on a supervisor_override close whose reason
        // names that dispatch. Ordinary closes keep every timeout.
        let shipped_timeout_waiver = (supervisor_override
            && !report_covered
            && close_disposition.requires_delivery_gates())
        .then(|| shipped_timeout_waiver(&self.cas_root, &task, req.commit_receipt.as_deref(), req.reason.as_deref()))
        .flatten();
        if let Some(dispatch_id) = shipped_timeout_waiver.as_deref() {
            if let Err(error) = cas_store::timeout_verification_dispatch(&self.cas_root, &req.id, chrono::Utc::now()) {
                return Ok(Self::tool_error(crate::gates::tag("G-35", format!(
                    "⚠️ VERIFICATION DISPATCH INVALID\n\nTask {} could not record timed-out dispatch {dispatch_id}: {error}", req.id
                ))));
            }
            close_notes.record(&mut task, &format!(
                "[{}] ✅ DECISION supervisor_override passed timed-out verification dispatch {dispatch_id}: the delivery is already shipped (merged PR or queue run; commit_receipt on origin target). Reason: {}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                req.reason.as_deref().unwrap_or_default().trim(),
            ));
        }

        // An expired task-only review can be requested again, never waived.
        // Shipped, receipt-bound and epic recovery retain their exact boundary.
        let mut renew_expired_task_dispatch = None;

        // An explicitly persisted proof cycle is stronger than configuration,
        // depth, orphan, and review convenience paths. Once one exists, no
        // close projection may proceed until that exact dispatch resolves.
        // This guard also protects internal post-merge re-close calls.
        // A bound report gate already read the exact resolved dispatch.
        if close_disposition != TaskCloseDisposition::Decision
            && published_delivery.is_none()
            && report_gate.approval().is_none()
            && !crate::qa_batch::release_close::parent_dispatch_covered(&self.cas_root, &task.id)
            && shipped_timeout_waiver.is_none()
        {
            // gate[G-34 park as-of]: Exact verification dispatch must resolve (pending, claimed, unreadable, timed out)
            match cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id) {
                Err(error) => {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", format!(
                        "⚠️ VERIFICATION DISPATCH INVALID\n\nTask {} has unreadable exact dispatch state: {}. Cassy refuses to infer close authority.",
                        req.id, error
                    )))));
                }
                Ok(Some(dispatch))
                    if task.task_type != TaskType::Epic
                        && task.status != TaskStatus::AwaitingMerge
                        && task.deliverables.delivery_pr_merged_at.is_none()
                        && task.deliverables.delivery_pr_merge_commit.is_none()
                        && task.deliverables.green_merge_commit.is_none()
                        && dispatch.receipt_id.is_none()
                        && dispatch.delivery_transaction_id.is_none()
                        && (dispatch.state == cas_types::VerificationDispatchState::TimedOut
                            || (matches!(dispatch.state, cas_types::VerificationDispatchState::Pending | cas_types::VerificationDispatchState::Claimed)
                                && dispatch.deadline_at <= chrono::Utc::now())) =>
                {
                    cas_store::timeout_verification_dispatch(&self.cas_root, &req.id, chrono::Utc::now())
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, format!("Failed to persist verification timeout: {error}")))?;
                    persist_close_flags(task_store.as_ref(), &task, |task| task.pending_verification = false)
                        .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                    task.pending_verification = false;
                    renew_expired_task_dispatch = Some(dispatch.id);
                }
                Ok(Some(dispatch))
                    if matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Pending
                            | cas_types::VerificationDispatchState::Claimed
                    ) =>
                {
                    if dispatch.deadline_at <= chrono::Utc::now() {
                        let timed_out = cas_store::timeout_verification_dispatch(
                            &self.cas_root,
                            &req.id,
                            chrono::Utc::now(),
                        )
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to persist exact verification timeout: {error}"
                            )),
                            data: None,
                        })?
                        .ok_or_else(|| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(
                                "Exact verification timeout changed before persistence; retry close.",
                            ),
                            data: None,
                        })?;
                        persist_close_flags(task_store.as_ref(), &task, |task| {
                            task.pending_verification = false;
                        })
                            .map_err(|error| McpError {
                                code: ErrorCode::INTERNAL_ERROR,
                                message: Cow::from(format!(
                                    "Failed to project exact verification timeout: {error}"
                                )),
                                data: None,
                            })?;
                        return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", gate_text::verification_timeout_message(
                            &req.id,
                            required_verification_type(task.task_type),
                            gate_text::VerificationTimeout {
                                dispatch_id: &timed_out.id,
                                waited_mins: None,
                                recovery_action: None,
                            },
                            crate::mcp::tools::core::guidance::supervisor_prefix(),
                            crate::mcp::tools::core::guidance::caller_prefix(),
                            crate::harness_policy::is_worker_from_env(),
                        )))));
                    }
                    // cas-5c33: a dispatch whose bound proof no longer holds
                    // can never be resolved — `verification action=add`
                    // refuses it — so replaying its id wedges the task
                    // forever. Retire it here and fall through to mint a
                    // fresh cycle bound to the current state.
                    if let Some(repository) = dispatch.repository.as_ref()
                        && let Err(drift) = crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(
                            repository,
                        )
                    {
                        cas_store::invalidate_verification_dispatch_for_repository_drift(
                            &self.cas_root,
                            &dispatch.id,
                        )
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to retire the changed repository proof on dispatch {}: {error}",
                                dispatch.id
                            )),
                            data: None,
                        })?;
                        tracing::info!(
                            task_id = %req.id,
                            dispatch_id = %dispatch.id,
                            drift = %drift,
                            "retired a drifted verification dispatch; minting a fresh cycle"
                        );
                    } else {
                        // A dispatch prepared before a merged-content refusal
                        // must not hide that refusal on the next close. Reuse
                        // the read-only integration gate; passing it still
                        // requires this exact dispatch's independent verdict.
                        if close_disposition.requires_delivery_gates()
                            && task.status == TaskStatus::AwaitingMerge
                            && let Err(message) = self.guard_close_merge_state_with_review(
                                task_store.as_ref(),
                                &task,
                                None,
                                if supervisor_override { req.reason.as_deref() } else { None },
                            )
                        {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message.to_string())));
                        }
                        let sup_ver = format!("{}verification", crate::mcp::tools::core::guidance::supervisor_prefix());
                        let bound_head = dispatch
                            .repository
                            .as_ref()
                            .map(|proof| format!(" Bound head: {}.", proof.head_commit))
                            .unwrap_or_default();
                        return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", format!(
                            "⚠️ VERIFICATION REQUIRED\n\nTask {} cannot close until exact pending dispatch {} records its capability-bound verifier or registered supervisor-direct verdict.{} If the bound worker or verifier is unavailable, a registered supervisor can recover without them: {} action=add task_id={} dispatch_id={} status=approved summary=\"...\", then the supervisor must retry ordinary task close; never ask the worker to re-close. {}",
                            req.id, dispatch.id, bound_head, sup_ver, req.id, dispatch.id,
                            crate::cloud::peer_mailbox::verification_answers::RECOVERY
                        )))));
                    }
                }
                Ok(Some(dispatch))
                    if dispatch.state == cas_types::VerificationDispatchState::TimedOut =>
                {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-34", gate_text::verification_timeout_message(
                        &req.id,
                        required_verification_type(task.task_type),
                        gate_text::VerificationTimeout {
                            dispatch_id: &dispatch.id,
                            waited_mins: None,
                            recovery_action: None,
                        },
                        crate::mcp::tools::core::guidance::supervisor_prefix(),
                        crate::mcp::tools::core::guidance::caller_prefix(),
                        crate::harness_policy::is_worker_from_env(),
                    )))));
                }
                Ok(_) => {}
            }
        }

        // cas-b269/cas-85fd: urgent stop sets halt_task_work; block close
        // until the worker answers that exchange (or starts a new task).
        //
        // cas-60393 (AwaitingMerge) + cas-3894 (widened to InProgress): a
        // pre-existing halt armed by an EARLIER, unrelated urgent stop must
        // not obstruct re-close of the caller's OWN task. cas-a844 now lets
        // AwaitingMerge restart and clear the halt, but forcing that redundant
        // state transition complicates the merge hand-off. InProgress can hit
        // a genuine *mutual* deadlock, because the documented escape
        // ("start a new task") is itself refused by the verification jail
        // until this very task is closed. The exemption only skips *this*
        // check; the merge/verification/review gates below remain fully
        // authoritative, so a task whose work is not actually done yet still
        // bounces on those, exactly as before. Halt continues to block close
        // for every task/status/assignee the caller does not own as
        // AwaitingMerge or InProgress.
        if let Ok(agent_id) = self.get_agent_id() {
            if let Ok(agent_store) = self.open_agent_store() {
                if let Ok(mut agent) = agent_store.get(&agent_id) {
                    // cas-1145: a halt bound to a task id that was never
                    // created must not strand a healthy worker at close. Keep
                    // the metadata update durable before using the cleared
                    // view for this gate; update failure remains fail-closed.
                    let mut cleared_metadata = agent.metadata.clone();
                    match super::stale_close_guard::clear_missing_task_halt(
                        &mut cleared_metadata,
                        task_store.as_ref(),
                    ) {
                        Ok(true) => {
                            let previous_metadata = agent.metadata.clone();
                            agent.metadata = cleared_metadata;
                            if let Err(error) = agent_store.update(&agent) {
                                agent.metadata = previous_metadata;
                                tracing::warn!(
                                    agent_id = %agent_id,
                                    error = %error,
                                    "cas-1145: failed to persist phantom urgent-halt cleanup; keeping halt"
                                );
                            }
                        }
                        Ok(false) => {}
                        Err(error) => tracing::warn!(
                            agent_id = %agent_id,
                            error = %error,
                            "cas-1145: could not verify urgent-halt task; keeping halt"
                        ),
                    }
                    let halt_exempt = super::stale_close_guard::halt_exempt_for_owned_task(
                        task.status,
                        self.caller_is_task_assignee(&task),
                    );
                    // gate[G-36 park integrity]: Work halted (urgent stop)
                    if super::stale_close_guard::agent_task_work_halted(&agent.metadata)
                        && !halt_exempt
                    {
                        return Err(McpError {
                            code: ErrorCode::INVALID_PARAMS,
                            message: Cow::from(gate_preflight::refusal_reply(
                                gate_refusals,
                                super::stale_close_guard::halt_blocks_task_work_message(
                                    &format!(
                                        "{}task action=close",
                                        crate::mcp::tools::core::guidance::caller_prefix()
                                    ),
                                    super::stale_close_guard::halt_prompt_id(&agent.metadata),
                                ),
                            )),
                            data: None,
                        });
                    }
                }
            }
        }

        // cas-9fff: refuse silent cross-session epic close when
        // epic_verification_owner is set. Fail closed: unknown caller
        // identity is a rejection (not a fall-through). Callers who need
        // to take over must update epic_verification_owner first (or act
        // as the owner). Prevents a mis-routed director completion prompt
        // from racing the owning supervisor on `task close`.
        // The stranded-branch override can carry a branch verdict for every
        // child in a large epic. Keep that audit payload out of the close
        // critical path: the compact closed row is the durable outcome the
        // caller needs before its MCP deadline, and the full narrative is
        // appended from a detached task after that row commits.
        let mut deferred_epic_override_note = None;
        let mut epic_issue_warning = String::new();
        let mut spec_acceptance_warning = String::new();
        if task.task_type == TaskType::Epic {
            if let Some(authority) = crate::qa_batch::release_close::parent_authority(&self.cas_root, &task.id) {
                if let Some(owner) = task.epic_verification_owner.clone()
                    && let Ok(agents) = self.open_agent_store().and_then(|s| s.list(None).map_err(|e| Self::error(ErrorCode::INTERNAL_ERROR, e.to_string())))
                    && let Some(evidence) = epic_autoclose::dead_owner_adoption(&owner, &agents, chrono::Utc::now(), epic_autoclose::owner_process)
                {
                    task.epic_verification_owner = Some(authority.clone());
                    close_notes.record(&mut task, &format!("Release authority {authority} adopted orphaned epic ownership from {owner}: {evidence}. Review author identity is unchanged."));
                }
            } else if let Some(owner) = task.epic_verification_owner.clone() {
                let acting = self.acting_supervisor();
                let caller_id = acting.as_ref().map(|agent| agent.id.clone()).or_else(|| self.get_agent_id().ok());
                let caller_name = acting.as_ref().map(|agent| agent.name.clone()).or_else(|| std::env::var("CAS_AGENT_NAME").ok());
                let caller_session = acting.as_ref().and_then(|agent| agent.factory_session.clone()).or_else(|| std::env::var("CAS_SESSION_ID").ok());
                // gate[G-37 epic-close integrity]: Epic verification owner gate
                if let Err(msg) = epic_close_owner_gate(
                    &req.id,
                    &owner,
                    caller_id.as_deref(),
                    caller_name.as_deref(),
                    caller_session.as_deref(),
                ) && !self.adopt_dead_owner_epic(&mut close_notes, &mut task, &owner)
                {
                    return Err(McpError {
                        code: ErrorCode::INVALID_PARAMS,
                        message: Cow::from(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-37", msg.to_string()))),
                        data: None,
                    });
                }
            }
        }

        // cas-6538 (EPIC cas-1255 — per-task depth speed mode): a `depth=light`
        // task is the feel-driven, fast-iteration path. The close gate skips
        // the verification jail (no `task-verifier` dispatch /
        // `pending_verification` arming). The skip is recorded
        // as a decision note on the task (see `light_skip_decision_note`) so
        // the bypass is auditable.
        //
        // REGRESSION GUARD: this flag is the *only* condition that diverges
        // light from today's behavior. `Deep`/unset rows read back as `Deep`
        // (NULL→Deep, see cas-0344), so every existing close path is byte-for-
        // byte unchanged unless the task was explicitly created `depth=light`.
        //
        // SCOPE: the light skip deliberately does NOT touch the data-state
        // guards (merge-state cas-95ce/cas-762e, uncommitted-work cas-895d,
        // additive-only cas-bc1b). Those verify the work
        // physically exists / is merged — orthogonal to review rigor — and a
        // light task must still satisfy them. It also does not interact with
        // supervisor_override, which is reserved for the documented
        // verification and tmpfs-proof exceptions.
        let depth_light = task.depth == crate::types::TaskDepth::Light;

        // cas-ede8: every factory merge-enforcement gate must bind to the same
        // verified repository. `cas_root.parent()` is only correct for the
        // conventional `<repo>/.cas` layout; nested/custom Cassy roots otherwise
        // make the gates query a non-repository and silently proceed.
        //
        // Cassy also supports non-git stores (including verification-only MCP
        // usage) that never enter factory merge enforcement. Preserve that
        // behavior outside factory mode; once factory enforcement is active,
        // an unresolved repository is a hard rejection.
        let has_recorded_merge_evidence = if task.task_type == TaskType::Epic {
            task.branch.is_some()
        } else {
            task.worktree_id.is_some()
                || task.deliverables.factory_branch_anchor.is_some()
                || task.deliverables.parked_branch.is_some()
                || task
                    .assignee
                    .as_deref()
                    .and_then(|assignee| resolve_system_b_worktree_path(&self.cas_root, assignee))
                    .is_some()
        };
        let factory_merge_enforcement =
            std::env::var_os("CAS_FACTORY_MODE").is_some() && has_recorded_merge_evidence;
        let parent_epic = task_store.get_parent_epic(&req.id).ok().flatten();
        let close_work_target = effective_close_work_target(&task, parent_epic.as_ref());
        // An explicit task work target overrides the factory spawn repo.
        // Resolve once before any merge/reachability query and reuse it. A
        // child whose target still equals its parent's original default is an
        // implicit epic target, so late epic association can retarget the
        // close guard to the live epic lane without overriding a distinct
        // supervisor-selected task target.
        let mut declared_repo_context = match close_work_target.as_ref() {
            Some(target) => {
                match crate::mcp::tools::core::task::repo_context::resolve_repo_context(
                    &self.cas_root,
                    target,
                ) {
                    Ok(context) => Some(context),
                    // gate[G-38 park integrity]: Close repo/target resolution fail-closed (repo context, git repository, default branch)
                    Err(message) => return Ok(close_refusal::gate("work_target_gate", "resolve_work_target",
                        gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-38", message)))),
                }
            }
            None => None,
        };
        if let Some(target) = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
            && let Some(context) = declared_repo_context.as_mut()
        {
            context.target_branch = target;
        }
        // GH #2307: a child whose epic target is retired closes against the
        // trunk that already carries its receipt; the persisted target stays.
        if task.task_type != TaskType::Epic
            && task.delivery_mode != cas_types::DeliveryMode::LocalMerge
            && let Some(context) = declared_repo_context.as_mut()
            && let Some(receipt) = req.commit_receipt.as_deref()
                .and_then(|receipt| resolve_task_commit_receipt_sha(&context.repo_root, receipt).ok())
            && let Some(trunk) = task_attribution::published_trunk_for_gone_target(
                &context.repo_root, &context.target_branch, &[receipt.as_str()],
            )
        {
            close_notes.record(&mut task, &format!(
                "decision: target `{}` is retired and receipt {receipt} is on `{trunk}`, so close \
                 measured the delivery there (GH #2307).",
                context.target_branch,
            ));
            context.target_branch = trunk;
        }
        let resolved_close_repo = declared_repo_context
            .as_ref()
            .map(|context| Ok(context.repo_root.clone()))
            .unwrap_or_else(|| resolve_close_gate_repo_root(&self.cas_root));
        let close_repo_verified = resolved_close_repo.is_ok();
        let close_project_root = match resolved_close_repo {
            Ok(repo_root) => repo_root,
            Err(message) if factory_merge_enforcement => {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
            }
            Err(_) => self
                .cas_root
                .parent()
                .unwrap_or(&self.cas_root)
                .to_path_buf(),
        };

        let close_target = declared_repo_context.as_ref().map(|context| context.target_branch.clone())
            .or_else(|| resolve_close_parent_branch(
                task.worktree_id.as_deref().and_then(|id| self.open_worktree_store().ok()
                    .and_then(|store| store.get(id).ok()).map(|wt| wt.parent_branch)),
                parent_epic.as_ref().and_then(|epic| epic.branch.clone()),
                parent_epic.as_ref().and_then(|epic| epic.deliverables.work_target.as_ref()
                    .map(|target| target.target_branch.clone())),
                &close_project_root,
            ).ok());
        if close_disposition.requires_delivery_gates()
            && task.deliverables.no_delivery_close_intent.is_none()
            && task.task_type != TaskType::Epic
            && task.execution_note.as_deref() != Some("no-code")
            && inline_execution_note.as_deref() != Some("no-code")
            && !no_delivery_declared
            && !report_covered
            && let Some(branch) = task.assignee.as_deref()
                .map(|owner| close_measured_factory_branch(&close_project_root, &task, owner))
                .or_else(|| task_delivery_branch(&close_project_root, &task))
        {
            let local_tip = resolve_branch_sha(&close_project_root, &format!("refs/heads/{}", remote_branch_name(&branch)));
            let is_integrated = || local_tip.as_deref().is_some_and(|local| {
                close_target.as_deref().is_some_and(|target|
                    commit_is_merged_into_parent(&close_project_root, local, target)
                        || commit_tip_tree_reachable_from(&close_project_root, local, target)
                        || commit_patches_cherry_equivalent_on_parent(&close_project_root, local, target))
            });
            let tip = delivery_branch_tip(&close_project_root, &task, &branch);
            if !is_integrated()
                && (tip.is_none() || local_tip.as_deref().is_some_and(|local|
                    unpushed_delivery_tip(&close_project_root, &branch, local, task.delivery_mode).is_some()))
                && let Some(target) = close_target.as_deref()
            {
                fetch_parent_branch_best_effort(&close_project_root, target);
            }
            let source_integrated = is_integrated()
                || req.commit_receipt.as_deref().zip(declared_repo_context.as_ref()).is_some_and(
                    |(receipt, context)| receipt_is_on_target(context, receipt)
                        && self.resolve_live_supervisor_authority().is_ok());
            if let Some(tip) = tip {
                if !source_integrated
                    && let Some(local) = local_tip.as_deref()
                    && let Some(pushed) = unpushed_delivery_tip(&close_project_root, &branch, &local, task.delivery_mode)
                {
                    return Ok(Self::tool_error(crate::gates::tag("G-59", unpushed_delivery_tip_refusal(&branch, &local, Some(&pushed)))));
                }
                if task.status != TaskStatus::AwaitingMerge
                    && task.deliverables.factory_branch_anchor.is_none()
                    && task.deliverables.historical_factory_branch_anchors.is_empty()
                    && task.deliverables.factory_branch_start.as_ref().is_some_and(|start| tip == start.base_sha)
                {
                    return Ok(Self::tool_error(crate::gates::tag("G-59", "Empty delivery: the branch is still at the task's start base.")));
                }
                if !source_integrated && req.commit_receipt.as_deref().is_none_or(|receipt| {
                    !declared_repo_context.as_ref().map(|context| context.target_branch.clone())
                        .or_else(|| resolve_close_gate_default_branch(&close_project_root).ok())
                        .is_some_and(|target| commit_is_merged_into_parent(&close_project_root, receipt, &target))
                }) {
                    req.commit_receipt = Some(tip);
                }
            } else if !source_integrated && let Some(local) = local_tip.as_deref() {
                return Ok(Self::tool_error(crate::gates::tag("G-59", unpushed_delivery_tip_refusal(&branch, local, None))));
            }
        }

        // A start recorded on the preceding parked lane must not prevent
        // an independently proven integrated receipt from reaching close.
        // This only retires stale attribution; it never rebinds a branch or
        // skips the checkout, pre-close, merge, QA or verification gates.
        if let Some(receipt) = req.commit_receipt.as_deref()
            && task.deliverables.factory_branch_start.is_some()
        {
            let lease_history = self.open_agent_store()
                .map_err(|error| error.to_string())
                .and_then(|store| store.get_lease_history(&req.id, None).map_err(|error| error.to_string()))
                .unwrap_or_else(|error| {
                    tracing::warn!(task_id = %req.id, %error,
                        "integrated receipt recovery could not read lease history; using the task-creation window");
                    Vec::new()
                });
            task_attribution::recover_stale_start_for_integrated_receipt(
                &close_project_root, &mut task, receipt, &lease_history,
            );
        }

        // Resolve the worker checkout before the branch target so a degraded
        // close (where Cassy's own root is not inside a repository) can still
        // discover the standalone task's configured or detected trunk from
        // the task-owned System-A/System-B worktree.
        // Gates close as supervisor-authored Decisions, not worker deliveries.
        // Do not resolve or validate an assigned worker checkout for this
        // disposition: a detached, stale, or already-retired worker worktree
        // must not make the supervisor's recorded decision unclosable. Worker
        // delivery dispositions retain the resolution and branch gate below.
        // cas-46c2: once the immutable parked SHA is already on the declared
        // target, a supervisor's override close concerns that merged delivery.
        // The assignee may now be on another task's branch in the same
        // checkout; validating its current branch would reject the old task.
        let supervisor_closing_merged_anchor = declared_repo_context.as_ref().is_some_and(|context| {
            supervisor_merged_anchor_close(
                supervisor_override,
                task.deliverables.factory_branch_anchor.as_deref(),
                &context.repo_root,
                &context.target_branch,
            )
        });
        // cas-258f: an authenticated supervisor's explicit merged receipt
        // identifies this delivery independently of the assignee's mutable
        // checkout. This is repository evidence, not a review-gate waiver:
        // no supervisor_override is needed, and every normal close gate still
        // runs. Workers and unknown/stale callers retain checkout validation.
        let supervisor_closing_merged_receipt = req
            .commit_receipt
            .as_deref()
            .filter(|_| self.resolve_live_supervisor_authority().is_ok())
            .zip(declared_repo_context.as_ref())
            .is_some_and(|(receipt, context)| {
                fetch_parent_branch_best_effort(&context.repo_root, &context.target_branch);
                receipt_is_on_target(context, receipt)
            });
        // cas-9ffa: after request_changes a retired implementer's checkout
        // can belong to another task. A live supervisor may recover the
        // exact pushed correction through its declared WorkTarget instead.
        // This identifies code to lint/park; it never proves integration.
        let retired_receipt = if supervisor_override
            && published_delivery.is_none()
            && !supervisor_closing_merged_receipt
            && !supervisor_closing_merged_anchor
            && origin_remote_configured(&close_project_root)
            && matches!(self.compute_verification_skip_reason(&task, &req),
                VerificationSkipReason::AssigneeInactive { .. } | VerificationSkipReason::AssigneeUnregistered { .. })
        {
            match (declared_repo_context.as_ref(), req.commit_receipt.as_deref()) {
                (Some(context), Some(receipt)) => {
                    // gate[G-39 close-after-merge integrity]: Pushed task receipt rejected (retired implementer recovery)
                    match validate_pushed_task_receipt(&task, context, receipt) {
                        Ok(boundary) => Some(boundary),
                        Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-39", message)))),
                    }
                }
                _ => None,
            }
        } else { None };
        let recovery_branch = retired_receipt.as_ref().map(|(branch, _)| format!("origin/{branch}"));
        let worker_worktree_path = if matches!(close_disposition, TaskCloseDisposition::Decision | TaskCloseDisposition::EvidenceOnly | TaskCloseDisposition::PublishedDelivery)
            || supervisor_closing_merged_anchor
            || supervisor_closing_merged_receipt
            || retired_receipt.is_some()
        {
            None
        } else {
            match self.resolve_worker_worktree_path(&task, declared_repo_context.as_ref()) {
                Ok(path) => path,
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message))),
            }
        };
        if retired_receipt.is_some() {
            let context = declared_repo_context.as_ref().expect("recovery requires WorkTarget");
            match run_declared_pre_close_hook(&task, context, None,
                req.commit_receipt.as_deref(), true)
            {
                Ok(evidence) => task.deliverables.pre_close_hook = Some(evidence),
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-41", format!("PRE-CLOSE HOOK FAILED: {message}"))))),
            }
        }
        let standalone_target_repo = if close_repo_verified {
            close_project_root.clone()
        } else {
            worker_worktree_path
                .clone()
                .unwrap_or_else(|| close_project_root.clone())
        };

        // cas-e74c: resolve the work-cycle identity before the later
        // delivery/review gates. cas-a699 needs the same current-cycle
        // boundary used by the delivery and verification gates below.
        // GH #1370: absence must use this task's actual start source, just
        // as branch resolution does for legacy starts recorded before the
        // worker switched away from an earlier parked delivery (GH #1353).
        // A derived ref is not authority: first prove that neither local
        // nor origin recorded source holds this task's or unnamed work.
        // Keep the durable start untouched and use this view only for the
        // explicit no_delivery attempt, in both attribution and measurement.
        let no_delivery_task = no_delivery_declared.then(|| {
            let mut measured = task.clone();
            if let Some(start) = measured.deliverables.factory_branch_start.as_mut()
                && task.assignee.as_deref() == Some(start.assignee.as_str())
                && start.branch == format!("factory/{}", start.assignee)
                && let Some(branch) = worker_task_branch_ref(
                    &close_project_root, &start.assignee, &task.id,
                )
                && no_delivery_source_is_empty_or_sibling_only(&close_project_root, &task)
            {
                start.branch = branch.strip_prefix("origin/").unwrap_or(&branch).to_string();
            }
            measured
        });
        // gate[G-42 park integrity]: Task commit identity resolution
        let mut task_commit_identity = match task_commit_identity_in_repo(
            &close_project_root,
            no_delivery_task.as_ref().unwrap_or(&task),
            cas_store::get_latest_worker_delivery(&self.cas_root, &task.id)
                .ok()
                .flatten()
                .map(|(receipt, _)| receipt.commit_sha),
        ) {
            Ok(identity) => identity,
            Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-42", message)))),
        };
        // An approved proof can be followed by an administrative re-claim
        // before the worker retries close. Keep the exact delivery commits
        // bound to that still-valid dispatch in the identity set so a
        // supervisor-created merge receipt is not mistaken for unrelated
        // history solely because its epoch precedes the newest lease.
        let approved_dispatch = match report_gate.approval() {
            Some(approval) => Some(approval.dispatch.clone()),
            None => cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id)
                .ok()
                .flatten(),
        };
        let approved_verification = match report_gate.approval() {
            Some(approval) => Some(approval.verdict.clone()),
            None => approved_dispatch
                .as_ref()
                .filter(|dispatch| {
                    dispatch.state == cas_types::VerificationDispatchState::Resolved
                })
                .and_then(|dispatch| {
                    cas_store::get_verification_for_dispatch(&self.cas_root, &dispatch.id)
                        .ok()
                        .flatten()
                }),
        };
        include_approved_verification_delivery_commits(
            &mut task_commit_identity,
            &task.id,
            approved_dispatch.as_ref(),
            approved_verification.as_ref(),
        );
        // A supplied commit_receipt is not durable evidence until the close
        // gates accept it. It may still be needed to recognize a delivery
        // from an earlier continuation, though, because the latest lease
        // boundary can postdate that commit. Add it to the identity only when
        // it is the exact tip of the currently assigned factory branch. This
        // preserves the old-cycle attribution rule without treating an
        // arbitrary caller-selected target commit as task-owned.
        if let Some(receipt) = req.commit_receipt.as_deref()
            && let Some(current_tip) =
                current_factory_branch_receipt_for_identity(&close_project_root, &task, receipt)
            && !task_commit_identity
                .known_commits
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&current_tip))
        {
            task_commit_identity.known_commits.push(current_tip);
        }
        let (commit_receipt_window, has_recorded_qa_boundary) = {
            let lease_history = self
                .open_agent_store()
                .ok()
                .and_then(|store| store.get_lease_history(&req.id, None).ok())
                .unwrap_or_default();
            let has_recorded_boundary =
                task_attribution::has_recorded_delivery_boundary(&task, &lease_history);
            let mut window = resolve_task_commit_receipt_window(
                task.created_at,
                &lease_history,
                task_commit_identity.clone(),
            );
            // GH #2270: an operator recovery decision authorizes only a
            // reviewed drop; the drop proof itself still runs.
            if supervisor_override || operator_recovery.as_ref().is_some_and(|decision| decision.waives("G-56"))
                && req.reason.as_deref().is_some_and(|reason| reviewed_delivery_drop_reason(Some(reason)).is_some())
            {
                window.supervisor_override_reason = req.reason.clone();
            }
            (Some(window), has_recorded_boundary)
        };

        // cas-7f60: set when the epic's branch is gone and its children were
        // proven on the default branch; that branch's tip then stands in for
        // the hand-supplied commit_receipt the delivery-tip gate needs.
        let mut gone_epic_branch_receipt: Option<String> = None;
        // cas-c46f: when that tip only stands in, the children's anchors are
        // the deliveries the epic's CI proof must contain.
        let mut epic_ci_deliveries: Vec<String> = Vec::new();
        let mut published_epic_proof = None;
        let mut epic_squash_target = None;
        let mut ops_only_epic_note = None;
        let mut recovered_epic = None;
        // For Epics: Check that all worker branches are merged before verification
        // This ensures epic-level verification runs on the complete merged code
        if task.task_type == TaskType::Epic {
            let target_branch = match declared_repo_context
                .as_ref()
                .map(|context| context.target_branch.clone())
                .or_else(|| task.branch.clone())
            {
                Some(branch) => branch,
                None if close_repo_verified => {
                    match resolve_close_gate_default_branch(&close_project_root) {
                        Ok(branch) => branch,
                        Err(message) if factory_merge_enforcement => {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message)));
                        }
                        Err(_) => "master".to_string(),
                    }
                }
                None => "master".to_string(),
            };
            let mut subtasks = task_store.get_subtasks(&req.id).map_err(|error| McpError {
                code: ErrorCode::INTERNAL_ERROR,
                message: Cow::from(crate::gates::tag("G-125", format!(
                    "epic-close merge gate: failed to read subtasks of {}: {error}", req.id,
                ))),
                data: None,
            })?;
            recovered_epic = declared_repo_context.as_ref().and_then(|_| {
                crate::mcp::tools::core::task::repo_context::resolve_removed_epic_worktree_targets(
                    &self.cas_root, &close_project_root, &task, &mut subtasks,
                )
            });
            // GH #2377: unbound spec criteria warn; the close proceeds and its response lists them.
            if let Some(warning) = epic_spec_acceptance::at_close(&self.cas_root, &task, &subtasks) {
                close_notes.record(&mut task, &warning);
                crate::gates::facts::observe_refusal(&self.cas_root, Some(&task.id), &warning);
                spec_acceptance_warning = warning;
            }
            // gate[G-127 epic-close integrity]: Gone epic branch fallback and child retarget
            let published = (task.delivery_mode != cas_types::DeliveryMode::LocalMerge)
                .then(|| epic_autoclose::published_retired_epic_target(
                    &close_project_root, &target_branch, req.commit_receipt.as_deref(), &subtasks,
                ))
                .flatten();
            // Preserve the existing no-receipt recovery for legacy epics.
            let gone = published.as_ref().map(|(branch, _)| branch.clone()).or_else(|| {
                (req.commit_receipt.is_none() && epic_autoclose::children_prove_delivery(&subtasks))
                    .then(|| epic_autoclose::gone_epic_target(&close_project_root, &target_branch))
                    .flatten()
            });
            let (target_branch, gone_epic_branch) = match gone {
                Some(default) => (default, Some(target_branch)),
                None => (target_branch, None),
            };
            let target_branch = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
                .unwrap_or(target_branch);
            let unmerged =
                check_unmerged_epic_branches(&close_project_root, &req.id, &target_branch);
            // gate[G-124 epic-close integrity]: Epic unmerged worker branches (epic-id namespace check)
            if !unmerged.is_empty() {
                let branch_list = unmerged.join("\n  - ");
                let fallback = |message: String| if gone_epic_branch.is_some() { crate::gates::tag("G-127", message) } else { message };
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, fallback(crate::gates::tag("G-124", format!(
                    "⚠️ MERGE REQUIRED\n\n\
                    Epic {} has {} unmerged worker branch(es):\n  - {}\n\n\
                    Worker branches must be merged to {} before closing the epic.\n\n\
                    Merge the worker branches:\n\
                    1. Fetch all worker branches from remote\n\
                    2. Merge each branch to {}\n\
                    3. Run tests on the merged code\n\n\
                    After merging, call {tool_prefix}task action=close id={} again.",
                    req.id,
                    unmerged.len(),
                    branch_list,
                    target_branch,
                    target_branch,
                    req.id,
                    tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
                ))))));
            }

            // cas-8f8f: per-child factory-branch merge-state guard for
            // epic close. The check above (`check_unmerged_epic_branches`)
            // operates on the epic's own branch namespace; this gate
            // walks every child task's `factory/<assignee>` branch and
            // rejects when any has stranded commits relative to the
            // epic branch. Bypass-immune (data-state guard, not a
            // review gate). Diagnostic surface for in-flight queries
            // is `mcp__cas__factory action=epic_status id=<epic>`.
            let subtasks = if crate::qa_batch::release_close::parent_authority(&self.cas_root, &task.id).is_some() {
                subtasks.into_iter().map(|mut child| {
                    if let Some(target) = child.deliverables.work_target.as_mut() { target.target_branch = target_branch.clone(); }
                    child
                }).collect()
            } else { subtasks };
            let subtasks = match gone_epic_branch.as_deref() {
                Some(gone) => epic_autoclose::retarget_children(&subtasks, gone, &target_branch),
                None => subtasks,
            };
            let approved_epic_verdict = self.open_verification_store().ok()
                .and_then(|store| store.get_latest_for_task_by_type(&task.id, VerificationType::Epic).ok().flatten())
                .filter(|verdict| verdict.status == VerificationStatus::Approved)
                .map(|verdict| verdict.id);
            ops_only_epic_note = ops_only_epic_close_note(&task, &subtasks, approved_epic_verdict.as_deref());
            // cas-9452: closed children prove the content reached the epic
            // branch, not the default branch. Release closes carry their own
            // batch receipt, so only a close outside one is measured here.
            let unshipped = if crate::qa_batch::release_close::target(&self.cas_root, &task.id).is_none() {
                let task = recovered_epic.as_ref().unwrap_or(&task);
                let destination = declared_repo_context.as_ref().map(|context| context.target_branch.as_str());
                match epic_shipping(&close_project_root, &task, destination, req.commit_receipt.as_deref()) {
                    EpicShipping::Unshipped { default_branch, commits } => {
                        Some((task.branch.as_deref().unwrap_or(&target_branch), default_branch, commits))
                    }
                    EpicShipping::Shipped { default_branch, squash_receipt: Some(receipt) } => {
                        published_epic_proof = Some(receipt);
                        epic_squash_target = Some(default_branch);
                        None
                    }
                    _ => None,
                }
            } else {
                None
            };
            let epic_gate = match unshipped {
                Some((delivery_branch, default_branch, count)) => EpicCloseGateOutcome::Reject(format!(
                    "⚠️ EPIC NOT SHIPPED\n\n\
                     Epic {} is delivered on `{delivery_branch}`, which carries {count} commit(s) \
                     that `{default_branch}` does not have. Its children are closed because \
                     they merged into that branch, not because the work shipped.\n\n\
                     Merge `{delivery_branch}` into `{default_branch}` (or ship it in a release), \
                     then close the epic again.",
                    req.id
                )),
                None => run_epic_close_merge_gate(
                    &task,
                    &req,
                    &target_branch,
                    &close_project_root,
                    &subtasks,
                ),
            };
            match epic_gate {
                EpicCloseGateOutcome::Proceed => {}
                EpicCloseGateOutcome::ProceedWithNote(note) => {
                    close_notes.record(&mut task, &note);
                }
                // cas-b412: the store fact "every child is terminal" is
                // cheap and checked first. Only then may a live supervisor
                // (authenticated by validate_supervisor_override above) waive
                // the children the budget left unproven. Measured stranded
                // children never reach this arm; they reject below.
                EpicCloseGateOutcome::Incomplete(msg)
                    if supervisor_override
                        && req.stranded_branch_override.is_none()
                        && subtasks.iter().all(Task::is_terminal) =>
                {
                    deferred_epic_override_note = Some(format!(
                        "decision: supervisor override waived the incomplete epic close \
                         check for `{epic_id}`. All {count} child task(s) are terminal in \
                         the task store; no measured child blocked the close. Reason: {reason}\n\
                         Waived gate output follows verbatim:\n{msg}",
                        epic_id = req.id,
                        count = subtasks.len(),
                        reason = req.reason.as_deref().unwrap_or_default().trim(),
                    ));
                }
                EpicCloseGateOutcome::Reject(msg) | EpicCloseGateOutcome::Incomplete(msg) => {
                    // cas-b192: the gate is legitimately unsatisfiable for an
                    // epic whose lanes all landed by squash and were then
                    // refactored. Without a designed door supervisors improvise
                    // one — a real session reached for execution_note=no-code to
                    // escape this block and created a second defect that needed
                    // proof_scope_fix to unwind. The door is explicit,
                    // supervisor-only, and audited, and it only exists once the
                    // gate has actually blocked.
                    let Some(reason) = req.stranded_branch_override.as_deref() else {
                        let msg = crate::gates::tag("G-125", msg);
                        // The refusal was measured against the gone-branch fallback target.
                        let msg = if gone_epic_branch.is_some() { crate::gates::tag("G-127", msg) } else { msg };
                        return Ok(close_refusal::gate("epic_close_merge_gate", "reconcile_child_deliveries",
                            gate_preflight::refusal_reply(gate_refusals, msg)));
                    };
                    // gate[G-126 epic-close integrity]: Epic close override rejected (stranded_branch_override)
                    let narrative = match validate_stranded_branch_override_reason(reason) {
                        Ok(narrative) => narrative,
                        Err(error) => {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-126", format!(
                                "EPIC CLOSE OVERRIDE REJECTED: {error}"
                            )))));
                        }
                    };
                    accepted_override_codes.push("G-125");
                    let caller = match self.resolve_live_supervisor_authority() {
                        Ok(caller) => caller,
                        Err(error) => {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-126", match error {
                                SupervisorAuthorityError::Identity(error) => format!(
                                    "EPIC CLOSE OVERRIDE REJECTED: stranded_branch_override requires an authenticated registered supervisor; caller identity could not be resolved ({error})."
                                ),
                                SupervisorAuthorityError::Store(error) | SupervisorAuthorityError::StoreBusy(error) => format!(
                                    "EPIC CLOSE OVERRIDE REJECTED: supervisor authority could not be checked ({error})."
                                ),
                                SupervisorAuthorityError::NotRegistered { caller_id, error } => {
                                    format!(
                                        "EPIC CLOSE OVERRIDE REJECTED: caller `{caller_id}` is not a registered supervisor ({error})."
                                    )
                                }
                                SupervisorAuthorityError::NotLive(caller) => format!(
                                    "EPIC CLOSE OVERRIDE REJECTED: only a live registered supervisor may use stranded_branch_override. Caller `{}` has role {}.",
                                    caller.name, caller.role
                                ),
                            }))));
                        }
                    };
                    // The waived gate output is stored verbatim, but not before
                    // the close commit. A large epic can have dozens of verdicts;
                    // synchronously copying the resulting multi-kilobyte task
                    // notes row made the MCP response miss its 55s deadline
                    // (GH #515). The detached append below is idempotent and runs
                    // only after the Closed row is durable.
                    deferred_epic_override_note = Some(format!(
                        "decision: supervisor `{caller_name}` (role {caller_role}) overrode \
                             the epic stranded-branch gate for `{epic_id}`.\n\
                             Inspection narrative: {narrative}\n\
                             Waived gate output follows verbatim, including every measured \
                             branch verdict:\n{msg}",
                        caller_name = caller.name,
                        caller_role = caller.role,
                        epic_id = req.id,
                    ));
                }
            }
            // Carry the same published boundary through verification and
            // pre-close lint. The task's persisted WorkTarget remains intact.
            if let Some((branch, proof)) = published {
                if let Some(context) = declared_repo_context.as_mut() {
                    context.target_branch = branch;
                }
                published_epic_proof = Some(proof);
            }
            if let Some(gone) = gone_epic_branch.as_deref() {
                gone_epic_branch_receipt = published_epic_proof.clone().or_else(|| {
                    epic_autoclose::default_branch_ref(&close_project_root).and_then(|reference| {
                        resolve_branch_sha(&close_project_root, &format!("{reference}^{{commit}}"))
                    })
                });
                if req.commit_receipt.is_none() {
                    epic_ci_deliveries = subtasks
                        .iter()
                        .filter_map(|child| child.deliverables.factory_branch_anchor.clone())
                        .collect();
                }
                close_notes.record(
                    &mut task,
                    &format!(
                        "decision: epic branch `{gone}` is retired. Close measured the epic and \
                         its children against the default branch `{target_branch}`."
                    ),
                );
            }
            // cas-dd56: name the issues the children reference that are
            // still open, so a shipped epic does not leave them behind.
            // Bounded and offline-tolerant; it never blocks the close.
            epic_issue_warning = crate::issue_reconcile::epic_open_issue_warning(
                &subtasks,
                crate::github_issue_attach::default_repo_for(&self.cas_root).as_deref(),
                &crate::issue_reconcile::GhIssueStates::new(crate::issue_reconcile::GH_BUDGET),
            )
            .unwrap_or_default();
        }

        // cas-95ce / cas-4b3f / cas-cf64: per-task close-time merge-state
        // guard. Mirrors the shape of the epic check above, but at the
        // worker scope: when a non-epic task with an assignee is being
        // closed, reject if `factory/<assignee>` carries commits that
        // haven't landed on the real integration target. Runs BEFORE the
        // verification policy and the supervisor override —
        // `supervisor_override=true` cannot skip this guard because it is a
        // data-state check, not a review gate. See
        // `run_factory_branch_merge_gate` for the full skip matrix and EPIC
        // cas-754b for context.
        //
        // cas-cf64 fix (standalone-task backstop gap): cas-4b3f's fix for
        // BUG-close-guard-nonepic-task-targets-main over-corrected in two
        // ways: (a) it exempted Chore/Spike task types from this gate
        // outright, and (b) it skipped the gate entirely whenever no
        // parent-epic branch resolved. Both left a real hole: a standalone
        // Bug/Chore/Spike task that commits real code to
        // `factory/<assignee>` and never merges it closed cleanly — this
        // gate never ran, and the B2 "merge-reality" gate
        // (`check_factory_branch_merge_reality`) only refuses the
        // zero-commit case, so N>0 committed-unmerged commits sailed
        // through untouched.
        //
        // Fix: run this DATA-STATE check unconditionally for every
        // non-epic task with an assignee — dropping the type exemption.
        // Genuine review/docs/zero-commit tasks of ANY type are still
        // unaffected: `count_unmerged_factory_commits` naturally returns 0
        // when `factory/<assignee>` has nothing to strand, so
        // `run_factory_branch_merge_gate` still Proceeds for them exactly
        // as before — "review/docs tasks close on notes alone" holds
        // without needing a type-based carve-out. When no parent epic
        // branch resolves, resolve the REAL integration target
        // (`resolve_standalone_merge_target`: configured
        // `epic_base_branch`, falling back to git's detected default
        // branch) instead of skipping the gate or guessing `"main"`.
        // cas-7efe: single, authoritative parent-branch resolution for
        // every close-time gate below (merge gate, commit-claim gate,
        // additive-only gate, zero-commit gate, diff stat). Resolved once
        // and reused — previously four of these five sites independently
        // resolved via `task.worktree_id -> worktree_store.get(..).parent_branch`
        // with a silent `.unwrap_or_else(|| "main".to_string())` fallback,
        // which on an epic based on a non-`main` branch (e.g. `staging`)
        // evaluated every downstream gate against the wrong branch — the
        // root cause of the ZERO-COMMIT catch-22
        // (BUG-zero-commit-close-gate-catch22.md) and the 110KB diff-stat
        // overflow (BUG-task-close-returns-110kb-diffstat-overflowing-token-limit.md).
        // See `resolve_close_parent_branch` for the resolution order; it
        // never falls back to a bare `"main"` literal.
        let worktree_store_parent_branch = task.worktree_id.as_deref().and_then(|wt_id| {
            self.open_worktree_store()
                .ok()
                .and_then(|store| store.get(wt_id).ok())
                .map(|wt| wt.parent_branch.clone())
        });
        let epic_parent_branch = parent_epic.as_ref().and_then(|p| p.branch.clone());
        let epic_work_target_branch = parent_epic.as_ref().and_then(|p| {
            p.deliverables
                .work_target
                .as_ref()
                .map(|target| target.target_branch.clone())
        });
        let parent_branch_resolution = if let Some(context) = declared_repo_context.as_ref() {
            Ok(context.target_branch.clone())
        } else if close_repo_verified {
            resolve_close_parent_branch(
                worktree_store_parent_branch,
                epic_parent_branch,
                epic_work_target_branch,
                &close_project_root,
            )
        } else {
            resolve_close_parent_branch(
                worktree_store_parent_branch,
                epic_parent_branch,
                epic_work_target_branch,
                &standalone_target_repo,
            )
        };
        let parent_branch_resolution = crate::qa_batch::release_close::target(&self.cas_root, &task.id)
            .map(Ok).unwrap_or(parent_branch_resolution);
        let resolved_parent_branch = match parent_branch_resolution {
            Ok(branch) => branch,
            // A repository-less, non-factory close has no worker checkout and
            // therefore no branch-sensitive delivery gate. Keep that
            // lightweight path available without passing a fake ref to Git.
            Err(_) if !close_repo_verified && worker_worktree_path.is_none() => String::new(),
            Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, message))),
        };
        // gate[G-25 park integrity]: Evidence-only measurement (never-merge proof, workflow paths only)
        let measured_evidence = if let Some(receipt) = evidence_only_receipt.as_ref() {
            match evidence_only::measure(&close_project_root, &task, &resolved_parent_branch, &receipt.reference) {
                Ok(measured) => Some(measured),
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-25", format!("EVIDENCE ONLY CLOSE REJECTED: {message}"))))),
            }
        } else { None };

        // A resolved approval owns its exact correction head, even if the
        // previous rejected anchor already landed and its preservation ref
        // still points there. Track only an attributed, receipted pushed fix.
        let mut takeover_head = None;
        let reviewed_delivery = if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && task.execution_note.as_deref() != Some("no-code")
            // A legacy worktree alone locates a checkout; it does not bind
            // a factory delivery or declare an integration target.
            && (has_recorded_code_delivery(&task)
                || task.deliverables.work_target.is_some()
                || req.commit_receipt.is_some())
            && has_delivery_to_measure(&task)
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            let mut reviewed = match verified_delivery::current(&self.cas_root, &task) {
                Ok(reviewed) => reviewed,
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error))),
            };
            let repo = worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path());
            match verified_delivery::landed_takeover(&self.cas_root, repo, &task, &resolved_parent_branch) {
                Ok(Some((dispatch, head))) => {
                    if reviewed.as_ref().is_some_and(|reviewed| reviewed.dispatch == dispatch) {
                        if let Err(error) = cas_store::invalidate_verification_dispatch_for_repository_drift(&self.cas_root, &dispatch) {
                            return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error.to_string())));
                        }
                        close_notes.record(&mut task, &format!(
                            "Retired superseded candidate dispatch {dispatch}; takeover delivery {head} landed on {resolved_parent_branch} and requires its own verification.",
                        ));
                        reviewed = None;
                    }
                    takeover_head = Some(head);
                }
                Ok(None) => {}
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error))),
            }
            // cas-6c33: retire a review of an unrelated head; this close
            // then answers as a delivery with no reusable verdict.
            if let Some(foreign) = reviewed.as_ref()
                .filter(|reviewed| reviewed.bound_foreign_head(repo, &task, &resolved_parent_branch))
            {
                if let Err(error) = cas_store::invalidate_verification_dispatch_for_repository_drift(&self.cas_root, &foreign.dispatch) {
                    return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, format!(
                        "Cannot retire review dispatch {} bound to unrelated head {}: {error}",
                        foreign.dispatch, foreign.repository.head_commit,
                    ))));
                }
                close_notes.record(&mut task, &format!(
                    "Retired review dispatch {}: its bound head {} carries none of this task's commits and is not on {}.",
                    foreign.dispatch, foreign.repository.head_commit, resolved_parent_branch,
                ));
                reviewed = None;
            }
            if let Some(reviewed) = reviewed.as_ref() {
                match self.track_reviewed_correction(task_store.as_ref(), &task, repo, &resolved_parent_branch, reviewed, commit_receipt_window.as_ref()) {
                    Ok(Some(current)) => task = current,
                    Ok(None) => {}
                    Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, error))),
                }
            }
            reviewed
        } else { None };

        let delivery_branch = task.assignee.as_deref()
            .map(|assignee| close_measured_factory_branch(&close_project_root, &task, assignee))
            .or_else(|| task_delivery_branch(&close_project_root, &task));
        let branch_head = (close_disposition.requires_delivery_gates()
            && !no_delivery_declared
            && task.deliverables.no_delivery_close_intent.is_none()).then(|| {
            (!no_code_task_without_own_commits(&close_project_root, &task, &resolved_parent_branch, req.commit_receipt.as_deref()))
                .then(|| if task.status == TaskStatus::AwaitingMerge {
                    parked_delivery_head(&close_project_root, &task).ok().flatten()
                } else {
                    delivery_branch.as_deref().and_then(|branch| delivery_branch_tip(&close_project_root, &task, branch))
                })
                .flatten()
        }).flatten();
        let integrated_receipt = req.commit_receipt.as_deref().is_some_and(|receipt|
            commit_is_merged_into_parent(&close_project_root, receipt, &resolved_parent_branch));
        let receipt_source = req.commit_receipt.as_deref()
            .and_then(|receipt| resolve_branch_sha(&close_project_root, receipt));
        if branch_head.as_deref().is_some_and(|head|
            !commit_is_merged_into_parent(&close_project_root, head, &resolved_parent_branch)
                && (!integrated_receipt || receipt_source.as_deref().is_some_and(|source|
                    source != head && git_commit_is_ancestor(&close_project_root, source, head)))) {
            if req.commit_receipt.is_some() {
                close_notes.record(&mut task, "Advisory: commit_receipt is informational; the delivery branch tip is used.");
            }
            req.commit_receipt = branch_head.clone();
        }
        let parked_head = (task.status == TaskStatus::AwaitingMerge).then(|| branch_head.clone()).flatten();
        let delivery_receipt = req.commit_receipt.as_deref();
        // cas-a94f: empty attribution alone is ambiguous (cas-6b46). Only
        // an explicit fresh declaration plus positive absence measurements
        // can exempt a helper from delivery gates. Audit notes grant nothing
        // on the next attempt, and no methodology or synthetic receipt is set.
        // gate[G-47 park integrity]: No delivery close rejected (declaration and absence measurement)
        let empty_delivery = if no_delivery_declared {
            if recovery_branch.is_some() || !(close_repo_verified || worker_worktree_path.is_some()) {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: a verified repository without a recovery delivery is required."))));
            }
            let actor = match self.get_registered_agent_id_read_only()
                .and_then(|id| self.open_agent_store()?.get(&id).map_err(|error|
                    Self::error(ErrorCode::INVALID_REQUEST, error.to_string())))
            {
                Ok(actor) => actor,
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: registered caller required ({error}).")))))
            };
            let passes = match cas_store::list_qa_passes(&self.cas_root, &task.id) {
                Ok(passes) => passes,
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: QA history is unavailable ({error}).")))))
            };
            if passes.iter().any(|pass| !pass.is_withdrawn()) {
                return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: a recorded QA round still binds this task; a declaration cannot withdraw it."))));
            }
            match cas_store::get_latest_worker_delivery(&self.cas_root, &task.id) {
                Ok(None) => {}
                Ok(Some(_)) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", "NO DELIVERY CLOSE REJECTED: a worker delivery receipt is recorded.")))),
                Err(error) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: worker delivery history is unavailable ({error}).")))))
            }
            let repo = worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path());
            let measurement = match measure_no_delivery(
                repo, no_delivery_task.as_ref().unwrap_or(&task), &resolved_parent_branch, delivery_receipt,
                commit_receipt_window.as_ref(), actor.role == cas_types::AgentRole::Supervisor,
            ) {
                Ok(measurement) => measurement,
                Err(message) => return Ok(Self::tool_error(gate_preflight::refusal_reply(gate_refusals, crate::gates::tag("G-47", format!(
                    "NO DELIVERY CLOSE REJECTED: {message}")))))
            };
            close_notes.record(&mut task, &format!(
                "No delivery declared by {}: {}. {measurement} QA and factory-branch delivery gates do not apply for this attempt; verification and dirty-work checks remain required.",
                actor.id, req.reason.as_deref().unwrap_or("").trim(),
            ));
            true
        } else {
            false
        };

        // cas-0cd5: the implementer's QA evidence must be valid for the
        // delivered head before the delivery may park for merge (and before
        // its post-merge re-close can finish). Runs ahead of the merge gate
        // so an unevidenced user-facing delivery never parks. A live
        // supervisor's override (already validated above) waives it with a
        // logged reason.
        // cas-38e7: epics no longer need a full-suite journey receipt; the
        // merge queue runs the journeys once.
        let mut registry_upkeep_notices = Vec::new();
        let mut fast_lane_receipt_passed = false;
        let mut visual_park_files = Vec::new();
        if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && (has_delivery_to_measure(&task) || req.commit_receipt.is_some())
            && !empty_delivery
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            let evidence_repo = if close_repo_verified {
                close_project_root.clone()
            } else {
                worker_worktree_path
                    .clone()
                    .unwrap_or_else(|| close_project_root.clone())
            };
            // cas-bde8 (GH #978): judge only this task's own delivery, the
            // same task-attributed commits the close diff stat reports,
            // measured against the live (origin) target. A reused factory
            // branch otherwise charged an earlier, already-merged task's UI
            // commits to a backend-only task.
            // GH #1144: a batch-squash receipt carries sibling tasks' files;
            // judge this task's recorded delivery anchor instead.
            let squash_anchor = commit_receipt_window.as_ref().and_then(|window| {
                task_attribution::squash_receipt_qa_anchor(
                    &evidence_repo,
                    &resolved_parent_branch,
                    window,
                    &task,
                    req.commit_receipt.as_deref(),
                )
            });
            if let Some(anchor) = squash_anchor.as_deref() {
                close_notes.record(
                    &mut task,
                    &format!(
                        "QA evidence scoped to delivery anchor {anchor}: commit_receipt {} is a batch squash carrying that delivery's paths.",
                        req.commit_receipt.as_deref().unwrap_or("").trim()
                    ),
                );
            }
            let released_head = task.assignee.is_none().then(|| {
                super::qa_evidence_gate::delivered_head(
                    &task, &evidence_repo, &resolved_parent_branch, delivery_receipt,
                )
            }).flatten();
            let qa_receipt = squash_anchor.as_deref().or(delivery_receipt)
                .or(released_head.as_deref());
            // An integrated receipt without a recorded
            // boundary owns its own delta, not a creation-time Git window.
            let qa_window = commit_receipt_window.as_ref().filter(|_| has_recorded_qa_boundary);
            let attributed_paths = qa_window.and_then(|window| {
                task_attribution::qa_paths(
                    &evidence_repo,
                    &resolved_parent_branch,
                    window,
                    qa_receipt,
                )
            });
            // cas-5ea7: the hotfix fast lane defers upkeep and QA evidence at
            // park and owes a post-merge receipt instead of the QA evidence gate.
            let fast_lane_stage = fast_lane_gate::classify(
                &mut close_notes, &mut task, &self.cas_root, &evidence_repo,
                &resolved_parent_branch, qa_receipt,
            );
            let rule_head = super::qa_evidence_gate::delivered_head(
                &task, &evidence_repo, &resolved_parent_branch, qa_receipt,
            );
            if let Err(message) = self.check_rule_reference_delivery(
                &task,
                &evidence_repo,
                rule_head.as_deref(),
                req.reason.as_deref().unwrap_or(""),
                &resolved_parent_branch,
                TaskCommitAttribution { receipt: qa_receipt, window: commit_receipt_window.as_ref() },
            ) {
                gate_refusals.push(message);
            }
            // cas-d68f: name every symbol the delivery left without a caller.
            // gate[G-169 park as-of]: Delivery leaves symbols without callers (dead-code sweep)
            match dead_code::at_park(&evidence_repo, &resolved_parent_branch, rule_head.as_deref()) {
                Ok(None) => {}
                Ok(Some(note)) => close_notes.record(&mut task, &note),
                Err(message) if supervisor_override => {
                    accepted_override_codes.push("G-169");
                    close_notes.record(&mut task, &format!(
                        "✅ DECISION dead-code sweep waived by supervisor override: {}. Waived refusal: {message}",
                        req.reason.as_deref().unwrap_or("").trim()
                    ));
                }
                Err(message) => gate_refusals.push(crate::gates::tag("G-169", message)),
            }
            if let Some(note) = added_comments::at_park(&evidence_repo, &resolved_parent_branch, rule_head.as_deref()) {
                close_notes.record(&mut task, &note);
                registry_upkeep_notices.push(note);
            }
            if let Some(note) = added_sleeps::at_park(&evidence_repo, &resolved_parent_branch, rule_head.as_deref()) {
                close_notes.record(&mut task, &note);
                registry_upkeep_notices.push(note);
            }
            // cas-4b33: journey registry upkeep (G-49) runs as the lane lint
            // and CODEMAP/PRODUCT_OVERVIEW are regenerated at release prep, so
            // park no longer re-judges shared docs (G-50 removed).
            // cas-5d07: a report reaches the operator only as the report the
            // skill describes; not deferred by the fast lane.
            // gate[G-51 park as-of]: Report not ready for the operator (report quality)
            match report_quality::at_park(
                &mut close_notes, &mut task, &evidence_repo,
                &resolved_parent_branch, commit_receipt_window.as_ref(), qa_receipt,
                supervisor_override.then(|| req.reason.as_deref().unwrap_or("")),
            ) {
                Ok(notices) => registry_upkeep_notices.extend(notices),
                Err(message) => gate_refusals.push(crate::gates::tag("G-51", message)),
            }
            let qa_base = qa_window.and_then(|window| {
                let head = super::qa_evidence_gate::delivered_head(
                    &task, &evidence_repo, &resolved_parent_branch, qa_receipt,
                )?;
                task_attribution::delivery_base(
                    &evidence_repo, &resolved_parent_branch, window, Some(&head),
                )
            });
            if let Err(message) = super::qa_evidence_gate::ledger_preflight(&self.cas_root, &task, false) {
                gate_refusals.push(message);
            }
            let fast_lane_qa = match &fast_lane_stage {
                fast_lane_gate::LaneClose::Off => None,
                fast_lane_gate::LaneClose::Park => {
                    let proof = super::qa_evidence_gate::fast_lane_visual_park_gate(
                        &self.cas_root, &task, &evidence_repo, &resolved_parent_branch,
                        qa_receipt, attributed_paths.as_deref(), qa_base.as_deref(),
                    );
                    if proof.is_ok() {
                        close_notes.record(&mut task, "FAST LANE: QA evidence is deferred to the post-merge receipt.");
                    }
                    Some(proof.map_err(|message| crate::gates::tag("G-53", message)))
                }
                fast_lane_gate::LaneClose::Merged { .. } => {
                    let ledger = crate::config::Config::load(&self.cas_root)
                        .map(|config| crate::config::resolved_factory_artifact_paths(
                            &self.cas_root, config.factory().artifacts_root.as_deref(),
                        ).task_dirs(&task.id)[0].join("LEDGER.md"))
                        .unwrap_or_default();
                    match self.fast_lane_receipt_gate(
                        &mut close_notes, &mut task, &fast_lane_stage, &evidence_repo,
                        &resolved_parent_branch, &ledger,
                    ) {
                        fast_lane_gate::ReceiptGate::Passed => {
                            fast_lane_receipt_passed = true;
                            Some(Ok(super::qa_evidence_gate::DeliveryEvidence::default()))
                        }
                        // gate[G-54 close-after-merge as-of]: Fast-lane post-merge receipt (pending, failed, unreadable, revert needed, walk failed)
                        fast_lane_gate::ReceiptGate::Hold(message) => Some(Err(crate::gates::tag("G-54", message))),
                        fast_lane_gate::ReceiptGate::Failed(message) => {
                            // A failed receipt/revert requires a new source delivery;
                            // ordinary post-merge upkeep remains supervisor-owned.
                            let actor = self.get_agent_id().unwrap_or_else(|_| "cassy".into());
                            let recovery = super::merge_close::return_merged_delivery_for_source_fix(
                                &self.cas_root, &actor, &task, &evidence_repo,
                                &resolved_parent_branch, &message,
                            ).unwrap_or_else(|error| format!("Cassy could not return task {} for its source fix ({error}); run task action=request_changes id={}.", task.id, task.id));
                            gate_refusals.push(crate::gates::tag("G-54", format!("{message}\n\n{recovery}")));
                            return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                        }
                    }
                }
            };
            // gate[G-53 park as-of]: QA evidence rejected (implementer evidence bundle, pair coverage, batch deferral)
            match fast_lane_qa.unwrap_or_else(|| super::qa_evidence_gate::qa_evidence_close_gate_for_paths(
                &self.cas_root,
                &task,
                &evidence_repo,
                &resolved_parent_branch,
                qa_receipt,
                attributed_paths.as_deref(),
                qa_base.as_deref(),
            ).map_err(|message| crate::gates::tag("G-53", message))) {
                Ok(evidence) => {
                    visual_park_files = evidence.visual_files;
                    for note in evidence.notes {
                        close_notes.record(&mut task, &note);
                    }
                }
                Err(message) if task.task_type != TaskType::Epic
                    && crate::gates::codes_in(&message).contains(&"G-53")
                    && !crate::gates::codes_in(&message).contains(&"G-171") => {
                    close_notes.record(&mut task, &format!("Advisory: {message}"));
                    registry_upkeep_notices.push(message);
                }
                Err(message) if supervisor_override => {
                    accepted_override_codes.push("G-53");
                    if crate::gates::codes_in(&message).contains(&"G-171") {
                        accepted_override_codes.push("G-171");
                    }
                    close_notes.record(
                        &mut task,
                        &format!(
                            "✅ DECISION QA evidence gate waived by supervisor override: {}. Waived refusal: {message}",
                            req.reason.as_deref().unwrap_or("").trim()
                        ),
                    );
                }
                Err(message) => gate_refusals.push(message),
            }
        }

        // GH #2270: the operator decision covers only measured non-Tier-2
        // deliveries; an unmeasurable tier keeps every check.
        let operator_recovery_below_tier_two = operator_recovery.is_some()
            && super::review_tier::tier_for_delivery(&task, &close_project_root).is_some_and(|decision| {
                decision.tier != super::review_tier::VerificationTier::Adversarial
            });
        if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            // Renew the explicit review before handing this delivery to merge.
            // QA and content gates above still run before requesting it.
            && renew_expired_task_dispatch.is_none()
            && (has_delivery_to_measure(&task) || req.commit_receipt.is_some())
            && !empty_delivery
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            let mut merge_outcome = run_factory_branch_merge_gate_for_delivery(
                &task,
                &req,
                &resolved_parent_branch,
                &close_project_root,
                TaskCommitAttribution {
                    receipt: req.commit_receipt.as_deref(),
                    window: commit_receipt_window.as_ref(),
                },
                recovery_branch.as_deref(),
            );
            if crate::cloud::peer_mailbox::train_parks::host_worker(&self.cas_root,&task).is_some()
                && matches!(merge_outcome, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_))
            {
                if let MergeStateGateOutcome::ProceedWithNote(note) = &merge_outcome { close_notes.record(&mut task,note); }
                merge_outcome = MergeStateGateOutcome::Reject("MERGE REQUIRED\n\nWorker-host delivery requires its train owner's verification and close, including work already integrated into the target.".into());
            }
            match merge_outcome {
                MergeStateGateOutcome::Proceed => {}
                // cas-e74c: the delivery is proven integrated (or nothing on
                // the lane belongs to this task) — record the residue note
                // on the task and let the close continue.
                MergeStateGateOutcome::ProceedWithNote(note) => {
                    close_notes.record(&mut task, &note);
                }
                MergeStateGateOutcome::Unresolved(message) => {
                    gate_refusals.push(if message.ends_with("\n\n[G-56]") || message.ends_with("\n\n[G-55]") {
                        message
                    } else {
                        crate::gates::tag("G-55", message)
                    });
                    return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                }
                MergeStateGateOutcome::HistoricalDeliveryRejection(message) => {
                    // A reverted or unproven batch remains a historical
                    // reconciliation failure. Keep its existing lifecycle;
                    // its worker branch is not a new merge candidate.
                    gate_refusals.push(crate::gates::tag("G-55", message));
                    return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                }
                MergeStateGateOutcome::Reject(msg) => {
                    // MERGE REQUIRED is the park these refusals stand in front
                    // of; anything else this outcome carries is another refusal.
                    if !gate_refusals.is_empty() && !gate_preflight::is_merge_handoff(&msg) {
                        gate_refusals.push(msg.clone());
                    }
                    // Only a mergeable delivery may enter the merge queue.
                    // The merge-state gate has refreshed origin; measure that
                    // live target rather than a stale local train branch.
                    let measured_branch = recovery_branch.clone().or_else(|| {
                        task.assignee.as_deref().map(|assignee| {
                            close_measured_factory_branch(&close_project_root, &task, assignee)
                        }).or_else(|| task_delivery_branch(&close_project_root, &task))
                    });
                    let conflict_refusal = measured_branch.as_deref().and_then(|branch| {
                        match factory_branch_merge_conflict_paths(
                            &close_project_root, &resolved_parent_branch, branch,
                        ) {
                            Ok(paths) if paths.is_empty() => None,
                            Ok(paths) => Some(format!(
                                "PARK REFUSED: {branch} conflicts with {resolved_parent_branch}; conflicting paths: {}.\n\nAlternative: run `git merge {}` on {branch}, resolve and commit the conflicts, then close task {} again.",
                                paths.iter().map(|path| crate::worktree::GitOperations::visible_git_label(path)).collect::<Vec<_>>().join(", "),
                                freshest_target_ref(&close_project_root, &resolved_parent_branch), task.id,
                            )),
                            Err(error) => Some(format!(
                                "PARK REFUSED: cannot prove {branch} merges into {resolved_parent_branch}: {error}. No park was recorded.",
                            )),
                        }
                    });
                    let merge_conflicted = conflict_refusal.is_some();

                    // cas-627f: a worker looping `close` before the
                    // supervisor merges (the documented #1 worker failure
                    // mode) used to re-run `park_task_awaiting_merge` on
                    // EVERY retry — appending a duplicate audit note to
                    // `task.notes` and emitting a duplicate
                    // `WorkerVerificationBlocked` close-rejection activity
                    // event each time, unboundedly. Park (and record the
                    // rejection activity) only the first time a task
                    // transitions into `AwaitingMerge`; once it's already
                    // parked, a retry gets the same rejection message unless
                    // a new branch tip requires the delivery anchor to move.
                    let anchor = measured_branch.as_deref()
                        .and_then(|branch| delivery_branch_tip(&close_project_root, &task, branch));
                    // A parked delivery already integrated into the target has
                    // nothing left to merge. Reject also carries content
                    // refusals (G-56 dropped, unverifiable, review rejected):
                    // keep that decision, whether the source refs were cleaned
                    // up (re-parking would replace it with a missing-source
                    // error) or still exist (re-parking would confirm the park
                    // and answer COMMITTED while changing nothing).
                    if (anchor.is_none() || !is_merge_handoff(&msg))
                        && task.status == TaskStatus::AwaitingMerge
                        && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor| {
                            commit_is_merged_into_parent(
                                &close_project_root, anchor, &resolved_parent_branch,
                            )
                        })
                    {
                        if !gate_refusals.is_empty() {
                            return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                        }
                        return Ok(Self::tool_error(msg));
                    }
                    // cas-44e93: the merge reads the pushed branch, so a
                    // commit origin lacks can never be the delivery anchor.
                    // The anchor checks below judge a pushed tip, so they wait
                    // for the push; the tip's receipts can be read already.
                    // gate[G-59 park integrity]: Unpushed delivery tip (close refused at park)
                    let unpushed_refusal = measured_branch.as_deref().zip(anchor.as_deref()).and_then(|(branch, tip)| {
                        let pushed = unpushed_delivery_tip(&close_project_root, branch, tip, task.delivery_mode);
                        (pushed.is_some() || never_pushed_delivery_branch(&close_project_root, branch, task.delivery_mode))
                            .then(|| crate::gates::tag("G-59", unpushed_delivery_tip_refusal(branch, tip, pushed.as_deref())))
                    });
                    let tip_is_pushed = unpushed_refusal.is_none();
                    gate_refusals.extend(unpushed_refusal);
                    if let Some(tip) = anchor.as_deref()
                        && let Some(error) = gate_allocations::claim_refusal(
                            &close_project_root, task_store.as_ref(), &task, &resolved_parent_branch, tip,
                        )
                    {
                        gate_refusals.push(crate::gates::tag("G-160", error));
                    }
                    let mut parking = task.clone();
                    let park_anchor = anchor.clone();

                    if let Some(refusal) = conflict_refusal {
                        if task.status == TaskStatus::AwaitingMerge
                            && !task.deliverables.merge_conflicted
                        {
                            self.mark_awaiting_merge_conflicted(task_store.as_ref(), &task.id);
                        }
                        gate_refusals.push(crate::gates::tag("G-55", refusal));
                        return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                    }
                    // Focused-test receipts at this
                    // exact tip, read (never run) while the worker can still
                    // fix them; cas-d6eb: the blast-radius module check before
                    // parking locks the proof scope.
                    // Proof follows the accepted delivery boundary. An
                    // unattributed continuation cannot borrow its own receipt
                    // to prove the retained checkpoint. A genuine restoration
                    // merge has already advanced that boundary to the tip.
                    let receipt_tip = if tip_is_pushed && gate_refusals.is_empty() {
                        park_anchor.as_deref()
                    } else { anchor.as_deref() };
                    if (task.status != TaskStatus::AwaitingMerge
                        || !tip_is_pushed
                        || park_anchor != task.deliverables.factory_branch_anchor)
                        && let Some(tip) = receipt_tip
                        && let Some(window) = commit_receipt_window.as_ref()
                        && let Some(paths) =
                            task_attribution::paths(&close_project_root, &resolved_parent_branch, window, Some(tip))
                    {
                        let mut receipt_refusals = receipt_scope::park_refusals(
                            &self.cas_root,
                            worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                            &task,
                            &paths,
                            tip,
                            &resolved_parent_branch,
                            task_attribution::range_bounds(
                                &close_project_root, &resolved_parent_branch, window, Some(tip),
                            ).as_deref(),
                        );
                        receipt_refusals.retain(|diagnostic| {
                            if crate::gates::codes_in(diagnostic).iter()
                                .any(|code| matches!(*code, "G-61" | "G-167" | "G-168"))
                            {
                                parking.notes.push_str(&format!("\n\nAdvisory: {diagnostic}"));
                                registry_upkeep_notices.push(diagnostic.clone());
                                false
                            } else {
                                true
                            }
                        });
                        gate_refusals.extend(receipt_refusals);
                    }
                    // Every park must make cited proof portable before a peer
                    // verifier can be asked to review the delivery (cas-dae1).
                    let evidence_warning = if gate_refusals.is_empty() {
                        let mut evidence_task = task.clone();
                        evidence_task.deliverables.parked_close_reason = req.reason.clone();
                        match crate::artifacts::proof::publish_park_evidence(
                            &self.cas_root, &evidence_task,
                            worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                            &visual_park_files,
                        ) {
                            Ok(warning) => warning,
                            Err(refusal) => {
                                gate_refusals.push(refusal);
                                None
                            }
                        }
                    } else { None };
                    if !gate_refusals.is_empty() {
                        return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
                    }
                    if task.status == TaskStatus::AwaitingMerge
                        && is_merge_handoff(&msg)
                        && let Some(branch) = task.deliverables.parked_branch.as_deref().or(measured_branch.as_deref())
                        && self.resolve_live_supervisor_authority().is_ok()
                        && !cas_store::has_active_verification_dispatch(&self.cas_root, &task.id)
                            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                    {
                        let prefix = crate::mcp::tools::core::guidance::caller_prefix();
                        let command = format!("{prefix}factory action=worktree_merge id={branch} task_id={}", task.id);
                        return Ok(close_refusal::gate(
                            "worktree_merge_required",
                            &command,
                            format!("Task {} is already parked. To start merge admission, run `{command}`.", task.id),
                        ));
                    }
                    drop(_phase);
                    let allocation_warning = measured_branch.as_deref().zip(park_anchor.as_deref())
                        .and_then(|(branch, tip)| gate_allocations::check(
                            &close_project_root, task_store.as_ref(), &task, &resolved_parent_branch, tip,
                        ).err().map(|warning| format!("WARNING: {branch}: {warning}")));
                    if let Some(warning) = &allocation_warning {
                        parking.notes.push_str(&format!("\n\n{warning}"));
                    }
                    // cas-289b: carry this machine's passing receipts at the
                    // parked tip, so a close on another machine can count them.
                    let portable = exported_test_receipts(
                        &self.cas_root,
                        worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                        receipt_tip,
                        &resolved_parent_branch,
                    );
                    if !portable.is_empty() {
                        parking.deliverables.test_receipts = portable.clone();
                    }
                    if task.status != TaskStatus::AwaitingMerge {
                        // cas-00eb: a commit-time anchor recorded earlier in
                        // this cycle survives the park (`record_park`). When
                        // the measured tip descends from it through this
                        // task's own commits only, the tip is the delivery:
                        // advance first, so the park and its
                        // merge request all name the tip.
                        // cas-4b3f: snapshot the factory branch's current
                        // tip so later retries anchor to THIS task's own
                        // commit range, not whatever HEAD drifts to if a
                        // second task starts on the same branch.
                        #[cfg(test)]
                        lifecycle_race_hook::fire_before_park(&task.id);
                        if let Err(error) = self.park_task_awaiting_merge(
                            task_store.as_ref(),
                            &parking,
                            &task,
                            &close_snapshot,
                            "MERGE REQUIRED",
                            &msg,
                            anchor.clone(),
                            false,
                            measured_branch.clone(),
                            req.reason.as_deref(),
                            ParkSource::Delivery,
                        ) {
                            return Ok(Self::tool_error(format!("PARK REFUSED: {error}")));
                        }
                    } else {
                        // GH #744 / #743: a worker may push again after the
                        // first park. Re-anchor before the retry returns its
                        // merge-required refusal so the queued request and
                        // supervisor status describe the current tip.
                        // cas-e571: evidence publication only appended notes.
                        let current = task_store.get(&task.id).ok()
                            .filter(|current| same_except_close_audit(&task, current));
                        if let Err(error) = self.advance_awaiting_merge_anchor(
                            task_store.as_ref(),
                            current.as_ref().unwrap_or(&task),
                            &close_project_root,
                            &resolved_parent_branch,
                            anchor.as_deref(),
                        ) {
                            return Ok(Self::tool_error(format!("PARK REFUSED: {error}")));
                        }
                        // The advanced anchor keeps this machine's fresh receipts.
                        keep_fresh_test_receipts(task_store.as_ref(), &task.id, portable);
                        // A fully checked same-tip retry confirms the existing
                        // durable park without writing another anchor or cycle.
                        // Do not borrow a changed or unreadable task snapshot.
                        if let Some(parked) = current.as_ref()
                            && anchor.as_deref().zip(parked.deliverables.factory_branch_anchor.as_deref())
                                .is_some_and(|(tip, recorded)| tip == recorded)
                        {
                            crate::mcp::tools::service::mutation_receipt::task_disposition_committed(
                                &task.id,
                                &format!("task `{}` parked awaiting_merge on {} at {}", task.id,
                                    parked.deliverables.parked_branch.as_deref().unwrap_or("recorded delivery branch"),
                                    anchor.as_deref().expect("checked unchanged park anchor")),
                            );
                        }
                    }

                    // cas-0b77: where CI runs only on a pull request, park starts it.
                    if tip_is_pushed
                        && task.delivery_mode == cas_types::DeliveryMode::PushBranch
                        && !resolved_parent_branch.is_empty()
                        && let (Some(branch), Some(tip)) = (measured_branch.as_deref(), anchor.as_deref())
                    {
                        park_pr::open_in_background(
                            close_project_root.clone(),
                            task.title.clone(),
                            remote_branch_name(branch).to_string(),
                            tip.to_string(),
                            remote_branch_name(&resolved_parent_branch).to_string(),
                        );
                        // A park opens no QA round; the required check still needs its status.
                        crate::qa_pass::github_gate::publish_not_required(&self.cas_root, &close_project_root, tip);
                    }
                    if let Some(worker) = crate::cloud::peer_mailbox::train_parks::host_worker(&self.cas_root,&task) {
                        if self.get_agent_id()? != worker.id { return Err(Self::error(ErrorCode::INVALID_REQUEST,crate::gates::tag("G-113","Only the registered host worker may publish its park"))); }
                        if let Err(error) = crate::cloud::peer_mailbox::train_parks::publish_ready(&self.cas_root,&task,&worker) {
                            let mut reply = Self::tool_error(format!("Delivery is parked, but its owner notification is not durable: {error}. The close journal retains publication for daemon recovery; do not close again. code=park_publication_failed"));
                            reply.structured_content = Some(serde_json::json!({
                                "code": "park_publication_failed", "task_id": task.id,
                                "mutation_outcome": "COMMITTED",
                            }));
                            return Ok(reply);
                        }
                    }
                    let qa_anchor = anchor.clone();
                    // G7 never refuses a park: snapshot the attributed delivery.
                    let impact_warning = qa_anchor.as_deref().and_then(|head| {
                        self.attach_delivery_qa_impact(&task, &close_project_root,
                            &resolved_parent_branch, head).err()
                    }).map(|error| format!("\nWARNING: authoritative QA impact unavailable (non-blocking): {error:#}"))
                        .unwrap_or_default();
                    // Supervisors keep the full text: it names their exits.
                    let msg = if crate::harness_policy::is_worker_from_env() {
                        gate_text::parked_reply(&msg, qa_anchor.as_deref(), measured_branch.as_deref(), &resolved_parent_branch)
                    } else {
                        msg
                    };
                    let msg = format!("{msg}{impact_warning}{}", evidence_warning.unwrap_or_default());
                    let msg = match allocation_warning {
                        Some(warning) => format!("{msg}\n\n{warning}"),
                        None => msg,
                    };
                    let artifacts_root = self.load_config().factory().artifacts_root;
                    let msg = gate_text::upkeep_receipt(&self.cas_root,
                        artifacts_root.as_deref(), &task.id, "park", msg, &registry_upkeep_notices);
                    let msg = accepted_override_codes.iter().fold(msg, |message, code|
                        crate::gates::override_tag(code, message));
                    // Preserve the legacy error-shaped reply while naming
                    // this successful committed park for outcome consumers.
                    let mut reply = Self::tool_error(msg);
                    reply.structured_content = Some(serde_json::json!({
                        "code": "parked_awaiting_merge", "mutation_outcome": "COMMITTED",
                        "task_id": task.id,
                    }));
                    return Ok(reply);
                }
            }
            if !gate_refusals.is_empty() {
                return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
            }

            // Exact approved B must land, even when legacy branch selection
            // or patch-equivalence admitted its earlier merged anchor A.
            if let Some(reviewed) = reviewed_delivery.as_ref()
                && let Some(refusal) = reviewed.merge_refusal(&self.cas_root, &close_project_root, &task, &resolved_parent_branch, req.commit_receipt.as_deref())
            {
                return Ok(Self::tool_error(refusal));
            }
        }
        if !gate_refusals.is_empty() {
            return Ok(Self::tool_error(gate_preflight::park_reply(gate_refusals)));
        }

        // cas-87e7 (GH #382): a child delivery that is already proven on an
        // epic's declared integration branch is the authority to advance the
        // epic base.  The worker is not selecting a merge target here: the
        // parent epic declared both refs, and the ordinary merge gate above
        // already accepted this delivery.  Advancement is deliberately
        // best-effort.  A network failure, concurrent pusher, or divergent
        // epic must never turn a valid child close back into a deadlock; each
        // outcome is instead preserved on the child's audit trail.
        if close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic
            && close_repo_verified
            && let Some(epic) = parent_epic.as_ref()
            && !epic.is_terminal()
            && let (Some(epic_branch), Some(target)) = (
                crate::mcp::tools::core::task::repo_context::effective_epic_branch(epic),
                epic.deliverables.work_target.as_ref(),
            )
        {
            let integration_branch = target.target_branch.trim();
            let delivery_proven_on_integration = resolved_parent_branch == integration_branch
                || req.commit_receipt.as_deref().is_some_and(|receipt| {
                    commit_receipt_window.as_ref().is_some_and(|window| {
                        validate_task_commit_receipt(
                            &close_project_root,
                            receipt,
                            integration_branch,
                            window,
                        )
                        .is_ok()
                    })
                });
            if delivery_proven_on_integration {
                if let Some(note) = advance_clean_epic_after_child_integration(
                    &close_project_root,
                    &epic.id,
                    epic_branch,
                    integration_branch,
                    epic.deliverables.epic_branch_origin.as_ref(),
                ) {
                    close_notes.record(&mut task, &note);
                }
            }
        }

        // A trusted fast-lane receipt replaces batch QA, never its own approval.
        let depth_light = depth_light && !fast_lane_receipt_passed && !report_covered;
        // Check verification status if enabled
        let is_factory_worker = std::env::var("CAS_AGENT_ROLE")
            .map(|r| r.eq_ignore_ascii_case("worker"))
            .unwrap_or(false)
            && std::env::var("CAS_FACTORY_MODE").is_ok();
        let verification_enabled = verification_configured
            && (report_covered
                || if task.task_type == TaskType::Epic {
                    if is_supervisor_from_env() {
                        policy.epic_required()
                    } else {
                        true
                    }
                } else {
                    policy.task_required()
                });

        // Classify before orphan recovery: losing the implementer's session
        // cannot waive an enforcement delivery's own adversarial review.
        let delivery_verification_tier = (verification_enabled
            && !depth_light
            && close_disposition.requires_delivery_gates())
        .then(|| super::review_tier::tier_for_delivery(&task, &close_project_root))
        .flatten();
        let tier_two = delivery_verification_tier.as_ref().is_some_and(|decision| {
            decision.tier == super::review_tier::VerificationTier::Adversarial
        });

        let assignee_state = self.compute_verification_skip_reason(&task, &req);
        let skip_reason = if close_disposition == TaskCloseDisposition::PublishedDelivery {
            VerificationSkipReason::AlreadyShipped
        } else if close_disposition == TaskCloseDisposition::Decision {
            VerificationSkipReason::SupervisorDecision
        } else if close_disposition == TaskCloseDisposition::EvidenceOnly {
            VerificationSkipReason::SupervisorEvidenceOnly
        } else if !close_disposition.requires_delivery_gates() {
            VerificationSkipReason::SupervisorNegativeResult
        } else if verification_enabled && is_supervisor_from_env() && !in_cassy_merge_close()
            && req.supervisor_override.unwrap_or(false)
        {
            VerificationSkipReason::SupervisorBypass
        } else {
            VerificationSkipReason::None
        };
        // Orphan/supervisor convenience may not erase an explicit current
        // proof cycle. Once a typed dispatch exists, only its exact verdict or
        // named supervisor-direct recovery can authorize close.
        // A covered report is never skipped, sampled or recovered: its gate
        // read the dispatch and verdict once, so these probes are uncovered-only.
        let exact_dispatch_allows_skip = !report_covered && matches!(
            cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id),
            Ok(None)
                | Ok(Some(cas_types::VerificationDispatch {
                    state: cas_types::VerificationDispatchState::Invalidated,
                    ..
                }))
        );
        // GH #2226/#2244: the prescribed historical override must not loop
        // merely because a completed reviewer failed before giving a verdict.
        // Only the exact recorded delivery already on its target can recover;
        // pending/rejected reviews and unintegrated work retain their authority.
        let historical_error_recovery = (verification_enabled
            && !report_covered
            && matches!(skip_reason, VerificationSkipReason::SupervisorBypass)
            && close_disposition.requires_delivery_gates()
            && task.task_type != TaskType::Epic)
        .then(|| {
            let actor = self.resolve_live_supervisor_authority().ok()?;
            let receipt = resolve_task_commit_receipt_sha(&close_project_root, req.commit_receipt.as_deref()?).ok()?;
            let anchor = resolve_task_commit_receipt_sha(&close_project_root, task.deliverables.factory_branch_anchor.as_deref()?).ok()?;
            if receipt != anchor || !commit_is_merged_into_parent(&close_project_root, &receipt, &resolved_parent_branch) {
                return None;
            }
            let prior = self.open_verification_store().ok()?.get_latest_for_task(&task.id).ok()??;
            if prior.status != VerificationStatus::Error { return None; }
            match cas_store::get_latest_verification_dispatch(&self.cas_root, &task.id).ok()? {
                None if prior.dispatch_id.is_none() => {}
                Some(dispatch) if dispatch.state == cas_types::VerificationDispatchState::Resolved
                    && prior.dispatch_id.as_deref() == Some(dispatch.id.as_str()) => {}
                _ => return None,
            }
            Some((actor.id, receipt, prior))
        }).flatten();
        if let Some((actor, receipt, prior)) = &historical_error_recovery {
            close_notes.record(&mut task, &format!(
                "Historical integrated-delivery recovery: supervisor {actor} audited {receipt} on {resolved_parent_branch} after Error {} (dispatch {}). Original Error retained; no pre-merge approval created. Reason: {}",
                prior.id, prior.dispatch_id.as_deref().unwrap_or("legacy"), req.reason.as_deref().unwrap_or_default(),
            ));
        }
        // Legacy errors also retain their authority when no typed dispatch exists.
        let skip_verification = !report_covered && (published_delivery.is_some() || historical_error_recovery.is_some()
            || skip_reason.is_skip() && exact_dispatch_allows_skip
            && self.open_verification_store().is_ok_and(|store| {
                store.get_latest_for_task(&req.id).is_ok_and(|latest| latest.is_none_or(|row| {
                    row.dispatch_id.is_some()
                        || matches!(row.status, VerificationStatus::Approved | VerificationStatus::Skipped)
                }))
            }));

        if skip_verification && !depth_light && matches!(skip_reason, VerificationSkipReason::SupervisorBypass) {
            accepted_override_codes.push("G-68");
        }

        // Also allow supervisor to skip verification jail when they are the
        // task assignee for a non-epic task (fixes supervisor self-close deadlock).
        let supervisor_is_assignee = is_supervisor_from_env()
            && task.task_type != TaskType::Epic
            && self.caller_is_task_assignee(&task);

        // cas-6538: `depth_light` short-circuits the verification jail. The
        // jail arms `pending_verification=true` and demands a `task-verifier`
        // verdict before close; light tasks skip it entirely. For `Deep`/unset
        // (`!depth_light`) the condition is unchanged, so the jail arms exactly
        // as today.
        // cas-1b4d: a migration delivery under an open rapid-response window
        // keeps every gate and also needs the operator's human review.
        if close_disposition.requires_delivery_gates()
            && let Some(refusal) = crate::rapid_response::migration_review_refusal(&self.cas_root, &task)
        {
            return Ok(Self::tool_error(refusal));
        }
        // cas-1b4d: in an operator's rapid-response window close verification
        // is sampled: an unsampled task does not dispatch a new verifier, and
        // the skip back-fills when the window closes. A verdict or typed
        // dispatch already on record keeps the block below (its VERIFICATION
        // FAILED refusal and dispatch authority). Data-state guards are
        // unaffected.
        let no_verification_on_record = exact_dispatch_allows_skip
            && cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id)
                .is_ok_and(|dispatch| dispatch.is_none())
            && self
                .open_verification_store()
                .is_ok_and(|store| store.get_latest_for_task(&task.id).is_ok_and(|latest| latest.is_none()));
        let rapid_unsampled = verification_enabled
            && !report_covered
            && !fast_lane_receipt_passed
            && !skip_verification
            && !depth_light
            && no_verification_on_record
            && task.task_type != TaskType::Epic
            && !crate::rapid_response::verification_sampled(&task.id)
            && crate::rapid_response::active_for_task_at(&self.cas_root, &task, None).is_some_and(|window| {
                crate::rapid_response::record_skip(
                    &self.cas_root,
                    &window,
                    &task.id,
                    "verification",
                    "close verification not sampled (one task in four runs it)",
                )
            });
        // cas-5207: a delivery that changes nothing that runs has no independent
        // verifier. An existing dispatch or verdict keeps its authority, and the
        // delivery, CI and QA gates all sit outside this decision.
        let verification_tier = delivery_verification_tier.filter(|_| !skip_verification);
        let tier_skips_verifier = verification_tier.as_ref().is_some_and(|decision| {
            decision.tier == super::review_tier::VerificationTier::Mechanical
        }) && no_verification_on_record && !fast_lane_receipt_passed && !report_covered;
        if let Some(decision) = verification_tier.as_ref()
            && (decision.tier != super::review_tier::VerificationTier::Mechanical || tier_skips_verifier)
            && !task.notes.contains(&decision.note())
        {
            close_notes.record(&mut task, &decision.note());
        }
        // Code delivery approvals already exist at merge. Parent acceptance
        // retains its separate explicit release-evidence boundary.
        let parent_release_review = crate::qa_batch::release_close::parent_review(&self.cas_root, &task.id);
        let release_verdict_covers = parent_release_review.is_some() && !report_covered;
        // gate[G-68 park as-of]: Verification jail (VERIFICATION REQUIRED / FAILED / timed out)
        if takeover_head.is_some() || renew_expired_task_dispatch.is_some()
            || (verification_enabled
                && !skip_verification
                && !depth_light
                && !rapid_unsampled
                && !tier_skips_verifier
                && !release_verdict_covers
                && shipped_timeout_waiver.is_none())

        {
            // cas-5597: every factory worker's close parks; the merge verdict closes.
            let is_worker_without_subagents = crate::harness_policy::is_worker_from_env();

            // Check for approved verification
            if let Ok(verification_store) = self.open_verification_store() {
                // Determine verification type and agent based on task type
                let is_epic = task.task_type == TaskType::Epic;
                let verification_type = required_verification_type(task.task_type);
                let verifier_agent = "task-verifier";

                // Get the appropriate verification (by type for epics, any for tasks).
                // A bound report gate already carries its exact verdict.
                let task_wide_latest = if report_gate.approval().is_some() {
                    Ok(None)
                } else if is_epic {
                    verification_store.get_latest_for_task_by_type(&req.id, verification_type)
                } else {
                    verification_store.get_latest_for_task(&req.id)
                };
                let mut typed_dispatch = match report_gate.approval() {
                    Some(approval) => Some(approval.dispatch.clone()),
                    None => match cas_store::get_latest_verification_dispatch(&self.cas_root, &req.id) {
                        Ok(dispatch) => dispatch,
                        Err(error) => {
                            return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                                "⚠️ VERIFICATION DISPATCH INVALID\n\n\
                                     Task {} has unreadable durable verification-dispatch state: {}. \
                                     Cassy refuses to infer authority or recovery from corrupt metadata.",
                                req.id, error
                            ))));
                        }
                    },
                };
                let mut superseded_approved_verdict_id = None;
                let mut rejected_review_dispatch = None;

                let resolved_verdict = match report_gate.approval() {
                    Some(approval) => Ok(Some(approval.verdict.clone())),
                    None => close_cycle_verdict(&self.cas_root, typed_dispatch.as_ref(), None),
                };
                if let Some(dispatch) = typed_dispatch.as_ref()
                    && let Ok(Some(verdict)) = resolved_verdict.as_ref()
                    && verdict.status == VerificationStatus::Approved
                {
                    self.verify_premerge_promotion(&task, dispatch, &verdict.id, &close_project_root, &resolved_parent_branch)?;
                }

                // Revalidate repository-bound legacy proof even after a verdict
                // was recorded. This prevents an approval from authorizing file
                // or Git changes made after the verifier finished. Invalidation
                // is exact and task-scoped; this close can create a fresh cycle.
                // A rejected verdict is also terminal, but it is not reusable
                // close authority: preserve its audit narrative and clear the
                // typed slot so the retry below mints a new dispatch. This is
                // especially important for no-code tasks, where the proof
                // boundary and external_ref can remain byte-for-byte unchanged.
                if let Some(dispatch) = typed_dispatch.as_ref()
                    && let Ok(Some(verdict)) = resolved_verdict.as_ref()
                    && verdict.status == VerificationStatus::Rejected
                {
                    let rejection_note = format!(
                        "Verification rejected (dispatch {}; verdict {}): {}",
                        dispatch.id, verdict.id, verdict.summary
                    );
                    close_notes.record(&mut task, &rejection_note);
                    rejected_review_dispatch = Some(dispatch.id.clone());
                    typed_dispatch = None;
                }

                // gate[G-69 close-after-merge integrity]: Repository-proof revalidation after verdict
                if let Some(dispatch) = typed_dispatch.as_ref()
                    && let Some(repository) = dispatch.repository.as_ref()
                    && !reviewed_delivery.as_ref().is_some_and(|reviewed| {
                        reviewed.dispatch == dispatch.id && reviewed.landed_proof_is_covered(
                            &self.cas_root, &close_project_root, &task, &resolved_parent_branch,
                        )
                    })
                    && crate::mcp::tools::core::task::lifecycle::repository_proof::verify_repository_proof(
                        repository,
                    )
                    .is_err()
                {
                    if let Ok(Some(verdict)) = resolved_verdict.as_ref()
                        && matches!(
                            verdict.status,
                            VerificationStatus::Approved | VerificationStatus::Skipped
                        )
                    {
                        superseded_approved_verdict_id = Some(verdict.id.clone());
                    }
                    cas_store::invalidate_verification_dispatch_for_repository_drift(
                        &self.cas_root,
                        &dispatch.id,
                    )
                    .map_err(|error| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to invalidate changed repository proof: {error}"
                        )),
                        data: None,
                    })?;
                    typed_dispatch = None;
                }

                // Whether a prior verification row (of any status) already
                // exists. Used below to decide whether to persist a fresh
                // dispatch-request marker so the close attempt is durably
                // observable instead of fire-and-forget.
                let had_prior_verification = report_gate.approval().is_some()
                    || matches!(&task_wide_latest, Ok(Some(_)));

                // A verdict authorizes only the exact durable proof cycle it
                // resolved. Task-wide rows remain readable for legacy timeout
                // diagnostics but can never authorize a current close.
                let latest = match &report_gate {
                    super::report_proof::ReportGate::Exempt | super::report_proof::ReportGate::Bound(_)
                        if typed_dispatch.is_some() =>
                    {
                        resolved_verdict
                    }
                    super::report_proof::ReportGate::Exempt => {
                        close_cycle_verdict(&self.cas_root, None, task_wide_latest.as_ref().ok().and_then(|row| row.as_ref()))
                    }
                    _ => Ok(None),
                };

                // Typed state is authoritative for new dispatches. The legacy
                // Error row remains a readable fallback for pre-m211 databases,
                // but cannot grant authority.
                let now = chrono::Utc::now();

                if let Some(dispatch) = typed_dispatch.as_ref()
                    && matches!(
                        dispatch.state,
                        cas_types::VerificationDispatchState::Pending
                            | cas_types::VerificationDispatchState::Claimed
                    )
                    && dispatch.deadline_at <= now
                {
                    let timed_out = cas_store::timeout_verification_dispatch(
                        &self.cas_root,
                        &req.id,
                        now,
                    )
                    .map_err(|error| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!(
                            "Failed to persist verification timeout: {error}"
                        )),
                        data: None,
                    })?
                    .ok_or_else(|| McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(
                            "Exact verification timeout changed before persistence; retry close.",
                        ),
                        data: None,
                    })?;
                    persist_close_flags(task_store.as_ref(), &task, |task| {
                        task.pending_verification = false;
                    })
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!(
                                "Failed to recover timed-out task transition: {error}"
                            )),
                            data: None,
                        })?;
                    if let Ok(agent_store) = self.open_agent_store() {
                        let _ = agent_store.release_lease_for_task(
                            &req.id,
                            "Verification dispatch timed out: supervisor recovery required",
                        );
                    }
                    let elapsed_mins = (now - timed_out.requested_at).num_seconds() / 60;
                    let recovery_action = timed_out.recovery_action.to_string();
                    return Ok(Self::tool_error(crate::gates::tag("G-68", gate_text::verification_timeout_message(
                        &req.id,
                        required_verification_type(task.task_type),
                        gate_text::VerificationTimeout {
                            dispatch_id: &timed_out.id,
                            waited_mins: Some(elapsed_mins),
                            recovery_action: Some(&recovery_action),
                        },
                        crate::mcp::tools::core::guidance::supervisor_prefix(),
                        crate::mcp::tools::core::guidance::caller_prefix(),
                        crate::harness_policy::is_worker_from_env(),
                    ))));
                }

                // GH #2270, GH #2244: a historical factory delivery whose commit is
                // already on its target can never gain a pre-merge verdict. The
                // operator's recorded decision for its epic, cited with that
                // containment commit, authorizes the close; the content gate above
                // has already proven (or reviewed the drop of) its tree effect.
                // Tier 2 keeps its retained adversarial review. The cited commit
                // may be the containing merge, so the recorded delivery anchor
                // itself must also be on the target.
                let contained_recovery = (operator_recovery.as_ref().is_some_and(|decision| decision.waives("G-70"))
                    && operator_recovery_below_tier_two && !is_epic
                    && !in_cassy_merge_close()
                    && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor|
                        commit_is_merged_into_parent(&close_project_root, anchor, &resolved_parent_branch))
                    && self.resolve_live_supervisor_authority().is_ok())
                .then_some(req.commit_receipt.as_deref())
                .flatten()
                .and_then(|receipt| resolve_task_commit_receipt_sha(&close_project_root, receipt).ok())
                .filter(|sha| commit_is_merged_into_parent(&close_project_root, sha, &resolved_parent_branch));

                if operator_recovery.is_some() && contained_recovery.is_none()
                    && latest.is_ok()
                    && !matches!(&latest, Ok(Some(v)) if matches!(v.status,
                        VerificationStatus::Approved | VerificationStatus::Skipped | VerificationStatus::Rejected))
                {
                    return Ok(Self::tool_error(crate::gates::tag("G-164", format!(
                        "OPERATOR RECOVERY DECISION REJECTED: task {} is not a contained historical delivery the decision can close. It needs a non-Tier-2 factory delivery whose recorded anchor and cited commit_receipt are both on {resolved_parent_branch}.",
                        task.id
                    ))));
                }
                match latest {
                    Ok(None) | Ok(Some(_)) if contained_recovery.is_some() => {
                        close_notes.record(&mut task, &format!(
                            "DECISION: operator recovery decision {} ({}) closed integrated historical delivery {}, contained in {resolved_parent_branch}; no pre-merge approval existed and none was created.",
                            operator_recovery.as_ref().map(|decision| decision.id.as_str()).unwrap_or_default(),
                            operator_recovery.as_ref().map(|decision| decision.scope.as_str()).unwrap_or_default(),
                            contained_recovery.as_deref().unwrap_or_default()
                        ));
                    }
                    Ok(Some(v))
                        if (v.status == VerificationStatus::Approved
                            || v.status == VerificationStatus::Skipped)
                            && v.verification_type == verification_type =>
                    {
                        // Verification approved or explicitly skipped
                        // (supervisor bypass row from a prior orphaned close) —
                        // proceed with close. See cas-82d6.
                    }
                    Ok(Some(v)) if v.status == VerificationStatus::Rejected => {
                        // Verification rejected, block close
                        if crate::release_reconcile::active() && task.task_type != TaskType::Epic {
                            return Ok(Self::tool_error(crate::gates::tag("G-128", "RELEASE_MEMBER_REVIEW_REQUIRED: existing task review is missing; retained in the release receipt without issuing a post-release dispatch.")));
                        }
                        // Only auto-claim if the closing agent is the task's assignee.
                        // If a supervisor closes a worker's task, skip the lease to avoid
                        // locking the task to the supervisor.
                        let is_assignee = self.caller_is_task_assignee(&task);
                        if is_assignee {
                            self.auto_claim_for_verification(&req.id, task_store.as_ref())?;
                        }

                        let issue_count = v.issues.len();
                        let blocking = v
                            .issues
                            .iter()
                            .filter(|i| i.severity == crate::types::IssueSeverity::Blocking)
                            .count();

                        // Include new close reason if provided (may have been fixed)
                        let close_reason_note = if let Some(ref reason) = req.reason {
                            format!(
                                "\n\n## New Close Reason Provided\n\
                                ```\n{reason}\n```\n\n\
                                If resubmitting, ensure the close reason describes COMPLETED work only.\n\
                                Do not use language like 'remaining', 'beyond scope', 'will need to', etc."
                            )
                        } else {
                            String::new()
                        };

                        return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                            "⚠️ VERIFICATION FAILED\n\n\
                            Task {} has a rejected verification with {} issue(s) ({} blocking).\n\n\
                            Summary: {}\n\n\
                            {}{}\n\n\
                            {}",
                            req.id,
                            issue_count,
                            blocking,
                            v.summary,
                            if is_worker_without_subagents {
                                // cas-8aaf: use harness-appropriate tool aliases.
                                format!(
                                    "To fix: address the issues in this worker and commit; your next close parks the fix. {}",
                                    gate_text::WORKER_CLOSE_OWNERSHIP
                                )
                            } else {
                                format!(
                                    "To fix: address the issues, then retry {caller_task} action=close id={}; Cassy's daemon-owned verifier reviews the new dispatch.",
                                    req.id
                                )
                            },
                            close_reason_note,
                            if is_worker_without_subagents {
                                // cas-8aaf: use harness-appropriate coordination tool.
                                String::new()
                            } else {
                                format!(
                                    "{} A native Task/Agent verifier shares your MCP caller and cannot record a verdict.",
                                    gate_text::SUPERVISOR_CLOSE_RECOVERY
                                )
                            }
                        ))));
                    }
                    Ok(None) | Ok(Some(_)) => {
                        // No verification or pending/error status.
                        //
                        // GH #1712: an untyped "Dispatch requested" marker is audit
                        // only. The typed dispatch is the one wait this attempt can
                        // hold, so a marker left by an earlier attempt neither
                        // blocks nor times out here; this close mints its own
                        // dispatch below and names it to the caller.
                        //
                        // No worker-supplied review envelope is accepted; use the standard verification jail.
                        // Capture the repository boundary before mutating the task
                        // or its lease. If Git inspection fails, the close remains
                        // failure-atomic instead of leaving a pending task without a
                        // dispatch.
                        // A transactional delivery close runs after the
                        // supervisor has published the target and persisted
                        // CloseReady. Bind that post-merge cycle to the
                        // target checkout, even when the worker worktree is
                        // still present, so the proof describes the merged
                        // head rather than the source branch that was just
                        // consumed.
                        let post_merge_target = if task.status == TaskStatus::AwaitingMerge
                            && task.deliverables.factory_branch_anchor.is_some()
                        {
                            Some(close_project_root.clone())
                        } else {
                            req.commit_receipt
                                .as_deref()
                                .and_then(|receipt| {
                                    cas_store::get_latest_worker_delivery(
                                        &self.cas_root,
                                        &req.id,
                                    )
                                    .ok()
                                    .flatten()
                                    .and_then(|(delivery, transaction)| {
                                        if !matches!(
                                            transaction.state,
                                            cas_types::WorkerDeliveryState::Merged
                                                | cas_types::WorkerDeliveryState::CloseReady
                                                | cas_types::WorkerDeliveryState::Delivered
                                        ) {
                                            return None;
                                        }
                                        let resolved = resolve_task_commit_receipt_sha(
                                            &close_project_root,
                                            receipt,
                                        )
                                        .ok()?;
                                        (resolved == delivery.commit_sha).then_some(())
                                    })
                                })
                                .map(|_| close_project_root.clone())
                        };
                        // cas-5200: a never-parked task merged through a PR
                        // names its delivery with commit_receipt. Once that
                        // receipt is on the target, bind the dispatch exactly
                        // like the post-merge case. Measuring the worker
                        // worktree instead bound its HEAD — already the next
                        // task's local commit — as a delivered anchor, and a
                        // rebase of that next task voided the verdict
                        // (cas-3e66, cas-ba4a).
                        let supervisor_tier_two_recovery = tier_two
                            && !in_cassy_merge_close()
                            && self.resolve_live_supervisor_authority().is_ok()
                            && matches!(self.compute_verification_skip_reason(&task, &req),
                                VerificationSkipReason::NoAssignee
                                    | VerificationSkipReason::AssigneeInactive { .. }
                                    | VerificationSkipReason::AssigneeUnregistered { .. });
                        // A retired worker's recorded delivery is the recovery
                        // boundary even when close supplies no new receipt.
                        // It must still be proven on the declared target below.
                        let recovery_anchor = verification_tier.as_ref()
                            .filter(|_| supervisor_tier_two_recovery)
                            .map(|decision| decision.tip.as_str());
                        let mut merged_receipt = if post_merge_target.is_none() || supervisor_tier_two_recovery {
                            req.commit_receipt.as_deref().or(recovery_anchor).and_then(|receipt| {
                                let resolved =
                                    resolve_task_commit_receipt_sha(&close_project_root, receipt)
                                        .ok()?;
                                commit_is_merged_into_parent(
                                    &close_project_root,
                                    &resolved,
                                    &resolved_parent_branch,
                                )
                                .then_some(resolved)
                            })
                        } else {
                            None
                        };
                        let worker_proof_worktree = if post_merge_target.is_none() && merged_receipt.is_none() {
                            self.resolve_worker_worktree_path(&task, declared_repo_context.as_ref())
                                .map_err(|error| McpError {
                                    code: ErrorCode::INVALID_PARAMS,
                                    message: Cow::from(format!(
                                        "Failed to resolve verification worktree: {error}"
                                    )),
                                    data: None,
                                })?
                        } else {
                            None
                        };
                        // GH2240: with no worker checkout here, the closer's
                        // own checkout HEAD is not this delivery. A recorded
                        // lane whose tip is already on the target binds as a
                        // post-merge delivery instead.
                        // cas-6c33 (GH2254, GH2280): a peer machine's lane
                        // is here only as its pushed ref, or not at all.
                        // Bind that pushed tip, else the target tip.
                        let mut peer_lane_proof: Option<(String, Vec<String>)> = None;
                        if worker_proof_worktree.is_none() && post_merge_target.is_none()
                            && merged_receipt.is_none() && !is_epic
                            && task.deliverables.factory_branch_start.is_some()
                        {
                            // The merged check and a target binding read the
                            // target too; refresh it like the lane.
                            if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
                                fetch_parent_branch_best_effort(&close_project_root, remote_branch_name(&resolved_parent_branch));
                            }
                            let lane_tip = task.assignee.as_deref()
                                .map(|assignee| close_measured_factory_branch(&close_project_root, &task, assignee))
                                .or_else(|| task_delivery_branch(&close_project_root, &task))
                                .and_then(|branch| peer_lane_tip(&close_project_root, &branch, task.delivery_mode));
                            merged_receipt = lane_tip.clone()
                                .filter(|tip| commit_is_merged_into_parent(&close_project_root, tip, &resolved_parent_branch));
                            if merged_receipt.is_none() {
                                peer_lane_proof = Some(match lane_tip {
                                    Some(tip) => (tip.clone(), vec![tip]),
                                    None => (resolved_parent_branch.clone(), Vec::new()),
                                });
                            }
                        }
                        let post_merge_target = post_merge_target.or_else(|| {
                            merged_receipt.as_ref().map(|_| close_project_root.clone())
                        });
                        let use_target_branch_proof = post_merge_target.is_some();
                        let proof_worktree = post_merge_target
                            .or(worker_proof_worktree)
                            .unwrap_or_else(|| close_project_root.clone());
                        // Epics have no worker delivery transaction. Their declared
                        // target (or legacy epic branch) is the verification tree,
                        // even while the supervisor checkout carries unrelated work.
                        let epic_proof_ref = if published_epic_proof.is_some() {
                            published_epic_proof.clone()
                        } else if is_epic
                            && crate::mcp::tools::core::task::lifecycle::repository_proof::is_git_worktree(&close_project_root)
                        {
                            let branch = if gone_epic_branch_receipt.is_some() {
                                resolve_close_gate_default_branch(&close_project_root)
                            } else {
                                declared_repo_context.as_ref()
                                    .map(|context| context.target_branch.clone())
                                    .or_else(|| task.branch.clone())
                                    .map(Ok)
                                    .unwrap_or_else(|| resolve_close_gate_default_branch(&close_project_root))
                            }.map_err(|message| McpError {
                                code: ErrorCode::INVALID_PARAMS,
                                message: Cow::from(message),
                                data: None,
                            })?;
                            if task.delivery_mode != cas_types::DeliveryMode::LocalMerge {
                                fetch_parent_branch_best_effort(&close_project_root, &branch);
                            }
                            Some(req.commit_receipt.as_deref()
                                .and_then(|receipt| released_epic_merge_ref(&close_project_root, &task, &branch, receipt))
                                .unwrap_or_else(|| epic_live_branch_ref(&close_project_root, &branch, task.delivery_mode)))
                        } else {
                            None
                        };
                        if let Err(message) = super::qa_evidence_gate::ledger_preflight(&self.cas_root, &task, true) {
                            return Ok(Self::tool_error(message));
                        }

                        // gate[G-70 close-after-merge as-of]: Pre-merge approval missing for a merged factory delivery
                        if !is_epic && !empty_delivery
                            && takeover_head.is_none()
                            && !(supervisor_tier_two_recovery && merged_receipt.is_some())
                            && !(in_contained_reconcile_close()
                                && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor|
                                    commit_is_merged_into_parent(&close_project_root, anchor, &resolved_parent_branch)))
                            && task.deliverables.factory_branch_anchor.is_some()
                            && (task.deliverables.factory_branch_start.is_some()
                                || task.deliverables.parked_branch.as_deref().is_some_and(|branch| branch.starts_with("factory/")))
                        {
                            let refusal = if report_covered {
                                format!(
                                    "PRE-MERGE APPROVAL MISSING: no-code report {} has no approved independent verdict for its current report. Close does not dispatch a post-merge verifier. The report closes on a fresh approval that matches it: request changes so it is delivered and reviewed again.",
                                    task.id,
                                )
                            } else if let Some(dispatch) = rejected_review_dispatch.as_deref() {
                                gate_text::rejected_premerge_review(
                                    &task.id, dispatch, crate::mcp::tools::core::guidance::supervisor_prefix(),
                                )
                            } else {
                                format!(
                                    "PRE-MERGE APPROVAL MISSING: factory delivery {} has no reusable pre-merge verdict. Close does not dispatch a post-merge verifier. For a historical delivery already integrated, a live registered supervisor audits its ancestry and content, then uses `{}task action=close id={} commit_receipt={} supervisor_override=true reason=\"Reviewed the integrated historical delivery and missing pre-merge approval\"`. This records a recovery decision; it does not create a pre-merge approval. An already-contained worktree_merge cannot supply the missing verdict. Request changes only when a code correction is needed, then review that correction before publication.",
                                    task.id, crate::mcp::tools::core::guidance::supervisor_prefix(), task.id,
                                    task.deliverables.factory_branch_anchor.as_deref().unwrap_or("<integrated-delivery-sha>")
                                )
                            };
                            return Ok(Self::tool_error(crate::gates::tag("G-70", refusal)));
                        }
                        let proof_boundary = if crate::mcp::tools::core::task::lifecycle::repository_proof::is_git_worktree(
                                &proof_worktree,
                            ) {
                                // cas-5c33: bind the delivered commit identity
                                // alongside the tree snapshot. A worker that
                                // later merges or fast-forwards to start its
                                // next task moves HEAD without touching what
                                // the verifier reviewed; with nothing
                                // delivered the anchor list is empty and the
                                // strict whole-boundary contract still holds.
                                let anchor_commits = if epic_proof_ref.is_some() {
                                    // The whole epic tree is reviewed. Checkout HEAD
                                    // and worker delivery anchors are not its boundary.
                                    Vec::new()
                                } else if let Some((_, anchors)) = peer_lane_proof.as_ref() {
                                    anchors.clone()
                                } else {
                                    crate::mcp::tools::core::task::lifecycle::repository_proof::delivered_anchor_commits(
                                    &proof_worktree,
                                    // cas-5200/cas-a32c: after a merge the receipt
                                    // and parked anchor are the whole delivery;
                                    // the target checkout's HEAD never is.
                                    (!use_target_branch_proof)
                                        .then_some(resolved_parent_branch.as_str()),
                                    merged_receipt
                                        .as_deref()
                                        .or(req.commit_receipt.as_deref()),
                                    task.deliverables.factory_branch_anchor.as_deref(),
                                )
                                };
                                // A target-bound peer proof never reads this checkout's files.
                                let proof_checkout_clean = || peer_lane_proof.is_some() || checkout_is_clean(&proof_worktree);
                                let repository_proof = if let Some(reference) = takeover_head.as_deref().or(epic_proof_ref.as_deref())
                                    .or(peer_lane_proof.as_ref().map(|(reference, _)| reference.as_str()))
                                {
                                    crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                                        &close_project_root, reference, anchor_commits,
                                    )
                                } else if use_target_branch_proof {
                                    if let Some(context) = declared_repo_context.as_ref() {
                                        // A declared WorkTarget is authoritative
                                        // for the post-merge verification
                                        // boundary. The primary checkout may
                                        // be parked on a different branch while
                                        // this target is checked out in a linked
                                        // worktree; bind the target branch tip
                                        // instead of its incidental HEAD (GH #821).
                                        crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                                            &context.repo_root,
                                            &context.target_branch,
                                            anchor_commits,
                                        )
                                    } else {
                                        // GH2240: never the closer's incidental HEAD.
                                        crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(
                                            &close_project_root,
                                            &resolved_parent_branch,
                                            anchor_commits,
                                        )
                                    }
                                } else {
                                    crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_with_anchors(
                                        &close_project_root,
                                        &proof_worktree,
                                        anchor_commits,
                                    )
                                }
                                .and_then(|proof| {
                                    // cas-defb: a no-code delivery is its external
                                    // proof; pin the reviewed commit so a sibling
                                    // merge or the lane's next task cannot stale it.
                                    // cas-f43d: so is a factory task whose recorded
                                    // lane is measured as delivering nothing, from a
                                    // clean checkout, declared or not: the reviewed
                                    // tree is exactly that commit. A legacy task with
                                    // no lane start keeps the strict boundary.
                                    if epic_proof_ref.is_none()
                                        && (task.execution_note.as_deref() == Some("no-code")
                                            || (empty_delivery && proof_checkout_clean())
                                            || (task.deliverables.factory_branch_start.is_some() && measure_no_delivery(
                                                worker_worktree_path.as_deref().unwrap_or(close_project_root.as_path()),
                                                no_delivery_task.as_ref().unwrap_or(&task), &resolved_parent_branch,
                                                delivery_receipt, commit_receipt_window.as_ref(), false,
                                            ).is_ok() && proof_checkout_clean()))
                                    {
                                        crate::mcp::tools::core::task::lifecycle::repository_proof::pin_repository_proof_to_head(&proof)
                                    } else {
                                        Ok(proof)
                                    }
                                })
                                .map_err(|error| McpError {
                                    code: ErrorCode::INVALID_PARAMS,
                                    message: Cow::from(format!(
                                        "Failed to capture verification repository proof: {error}"
                                    )),
                                    data: None,
                                })?;
                                cas_types::VerificationProofBoundary::task_at(repository_proof)
                            } else {
                                // Lightweight stores may intentionally have no Git
                                // repository, leaving no repository state to bind.
                                cas_types::VerificationProofBoundary::task()
                            };

                        // Only auto-claim if the closing agent is the task's assignee.
                        // If a supervisor closes a worker's task, skip the lease to avoid
                        // locking the task to the supervisor.
                        let is_assignee = self.caller_is_task_assignee(&task);
                        if is_assignee {
                            self.auto_claim_for_verification(&req.id, task_store.as_ref())?;
                        }

                        // Mark only this task's close transition pending.
                        let agent_id = verdict_close_owner().filter(|_| is_epic).or_else(|| self.get_agent_id().ok());
                        let close_assignee = task.assignee.clone().or_else(|| agent_id.clone());
                        if let Err(e) = persist_close_flags(task_store.as_ref(), &task, |task| {
                            task.pending_verification = true;
                            if task.assignee.is_none() {
                                task.assignee = agent_id.clone();
                            }
                        }) {
                            tracing::warn!(task_id = %req.id, error = %e, "failed to set pending_verification on task");
                        }

                        // Include close reason in the message so verifier can check it.
                        // cas-90e8: one inline line, never a fenced echo of free text.
                        let close_reason_section = req
                            .reason
                            .as_deref()
                            .map(|reason| {
                                format!(
                                    "\n\n{}",
                                    gate_text::proposed_close_reason_line(reason, verifier_agent)
                                )
                            })
                            .unwrap_or_default();

                        let verification_desc = if is_epic {
                            "Epic verification runs on the merged epic branch to verify the complete implementation.\n\
                                The agent will check that all subtask implementations integrate correctly.\n\
                                The verifier MUST record verification_type=epic."
                        } else {
                            "The agent will check for TODO comments, stubs, incomplete implementations,\n\
                                AND validate the close reason doesn't admit incomplete work."
                        };

                        // Send verification blocked activity event (for supervisor visibility)
                        // gate[N-18 notice]: Worker verification-blocked activity
                        if let Ok(agent_id) = self.get_agent_id() {
                            let event = crate::mcp::socket::DaemonEvent::WorkerActivity {
                                session_id: agent_id,
                                event_type: "worker_verification_blocked".to_string(),
                                description: format!("Awaiting verification: {}", req.id),
                                entity_id: Some(req.id.clone()),
                            };
                            let _ = crate::mcp::socket::send_event(&self.cas_root, &event);
                        }

                        // A fresh cycle that replaced an approved verdict on
                        // changed files is also the revalidation gate's refusal.
                        let revalidated = |message: String| if superseded_approved_verdict_id.is_some() {
                            crate::gates::tag("G-69", message)
                        } else {
                            message
                        };
                        let requester_id = match verdict_close_owner().filter(|_| is_epic) {
                            Some(owner) => owner,
                            None => self.get_agent_id()?,
                        };
                        let owner_id = self.verification_dispatch_owner(&requester_id)?;
                        let supervisor_direct_recovery = self
                            .open_agent_store()?
                            .get(&requester_id)
                            .is_ok_and(|agent| {
                                agent.role == cas_types::AgentRole::Supervisor && agent.is_alive()
                            });
                        // GH #1930: retain the ordinary no-code close and its
                        // portable proof in the same transaction as its dispatch.
                        // The verdict resumes this request through ordinary gates.
                        let owns_claim = is_assignee && self.open_agent_store()?
                            .get_lease(&req.id)
                            .map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?
                            .is_some_and(|lease| lease.agent_id == requester_id);
                        let no_code_close = (!is_epic && !no_delivery_declared && owns_claim
                            && task.execution_note.as_deref() == Some("no-code"))
                            .then_some((&close_snapshot, &task));
                        let dispatch = match request_close_verification_dispatch(
                            &self.cas_root,
                            &req.id,
                            &requester_id,
                            &owner_id,
                            &proof_boundary,
                            supervisor_direct_recovery,
                            (no_delivery_declared || no_code_close.is_some()).then_some((req.reason.as_deref().unwrap_or_default(), close_assignee.as_deref())),
                            renew_expired_task_dispatch.as_deref().map(|id| (id, &close_snapshot, &task)),
                            no_code_close,
                            report_gate.proof_to_record().as_deref(),
                        )? {
                            CloseVerificationDispatch::Requested(dispatch) => dispatch,
                            CloseVerificationDispatch::AlreadyActive(dispatch) => {
                                // Do not adopt this cycle as the requested one,
                                // especially when a genuinely different proof
                                // boundary won the race. Its owner/verifier can
                                // still finish the original verdict unchanged.
                                let conflict = if dispatch.receipt().map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))? != proof_boundary.receipt().map_err(|e| Self::error(ErrorCode::INVALID_PARAMS, e))?
                                    || dispatch.repository != proof_boundary.repository
                                {
                                    "This close requested a different proof boundary. The active dispatch was neither reused nor replaced."
                                } else if dispatch.owner_agent_id != owner_id {
                                    "This close requested a different verification owner. The active dispatch was neither reused nor replaced."
                                } else {
                                    "The proof boundary and owner are unchanged; the requester differs."
                                };
                                // A retried close replaces a stopped automatic
                                // verifier once; a claimed dispatch is untouched.
                                let conflict = if !is_epic
                                    && self.daemon.is_some()
                                    && self.emit_premerge_review_handoff(&task, &dispatch)?.is_some()
                                {
                                    format!("{conflict} Cassy's daemon-owned verifier started on this exact dispatch.")
                                } else {
                                    conflict.to_string()
                                };
                                return Ok(Self::tool_error(revalidated(crate::gates::tag("G-68", gate_text::worker_verification_required(
                                    &req.id,
                                    &gate_text::worker_pending_dispatch(
                                        &req.id, &dispatch.id, &dispatch.owner_agent_id,
                                        &dispatch.deadline_at.to_string(), &conflict,
                                    ),
                                )))));
                            }
                        };

                        // cas-8725: a factory worker cannot spawn a verifier,
                        // so this close is parked until the supervisor records
                        // a verdict. Emit the handoff from CAS itself rather
                        // than only printing a message for the worker to
                        // retype: a hand-typed dispatch-id message is free
                        // text, and free text does not wake an idle supervisor
                        // (measured 2026-09-04, notification 24370 — the
                        // handoff sat unread for as long as it blocked the
                        // close). Best-effort: the printed instructions below
                        // remain the fallback, so a queue failure degrades to
                        // today's behaviour instead of losing the close.
                        // GH #1867: the daemon-owned verifier that reviews
                        // merge candidates owns this exact close dispatch too.
                        // A native Task/Agent child shares its parent's MCP
                        // caller and cannot record it, so the supervisor gets
                        // no handoff to staff unless startup fails.
                        let automatic_review = !is_epic
                            && self.daemon.is_some()
                            && self.emit_premerge_review_handoff(&task, &dispatch)?.is_some();
                        let mut dispatch_handoff_queued = false;
                        if is_factory_worker && !automatic_review {
                            match crate::store::open_prompt_queue_store(&self.cas_root) {
                                Ok(prompt_queue) => {
                                    match crate::mcp::tools::core::task::lifecycle::supervisor_push::emit_verification_dispatch_handoff(
                                        &self.cas_root,
                                        prompt_queue.as_ref(),
                                        &dispatch.id,
                                        &req.id,
                                        &dispatch.owner_agent_id,
                                        dispatch.deadline_at,
                                        // The post-update record: the close
                                        // above fills in an absent assignee,
                                        // and a handoff that says "worker"
                                        // when CAS knows the name is a worse
                                        // row than one that names it.
                                        close_assignee.as_deref().unwrap_or("worker"),
                                        req.reason.as_deref(),
                                        dispatch
                                            .repository
                                            .as_ref()
                                            .map(|proof| proof.head_commit.as_str()),
                                        superseded_approved_verdict_id.as_deref(),
                                    ) {
                                        Ok(()) => dispatch_handoff_queued = true,
                                        Err(error) => {
                                            tracing::warn!(task_id = %req.id, dispatch_id = %dispatch.id, error = %error, "cas-8725: verification-dispatch handoff not queued");
                                        }
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(task_id = %req.id, error = %error, "cas-8725: prompt queue unavailable for verification-dispatch handoff");
                                }
                            }
                        }

                        // Keep a pending marker for audit views, without
                        // claiming a check failed. Typed dispatch
                        // state and server-derived authority control new adds.
                        if !had_prior_verification {
                            if let Ok(ver_id) = verification_store.generate_id() {
                                let mut dispatch_row = Verification::new(ver_id, req.id.clone());
                                dispatch_row.verification_type = verification_type;
                                dispatch_row.status = VerificationStatus::Pending;
                                dispatch_row.agent_id = Some(owner_id.clone());
                                dispatch_row.provenance = cas_types::VerificationProvenance::System;
                                dispatch_row.issuer_agent_id = Some(requester_id);
                                dispatch_row.summary = format!(
                                    "Dispatch requested ({}) for task {}. This row will be superseded by the independent verifier's verdict.",
                                    dispatch.id, req.id
                                );
                                if let Err(e) = cas_store::add_system_verification(
                                    &self.cas_root,
                                    &dispatch_row,
                                ) {
                                    tracing::warn!(task_id = %req.id, error = %e, "failed to persist verification dispatch row");
                                }
                            }
                        }

                        let verification_gate = if is_factory_worker {
                            // cas-8aaf: use harness-appropriate coordination tool alias.
                            // Claude workers use mcp__cas__coordination, Codex workers
                            // use mcp__cs__coordination (CAS_FACTORY_WORKER_CLI drives
                            // the selection via worker_coordination_tool()).
                            let coord = format!(
                                "{}coordination",
                                crate::mcp::tools::core::guidance::caller_prefix()
                            );
                            // cas-7998: escape the free-text reason so a
                            // quote/newline can't break the quoted
                            // `message="..."` argument below.
                            let close_reason_hint = req
                                .reason
                                .as_deref()
                                .map(|r| {
                                    format!(
                                        " Close reason: {}.",
                                        escape_close_reason_for_quoted_command(r)
                                    )
                                })
                                .unwrap_or_default();
                            // cas-8725: when CAS queued the handoff itself,
                            // say so — a worker told to "forward this" sends a
                            // second, free-text copy that cannot wake anyone
                            // and buries the row that can. The command stays
                            // as the stated fallback for the case where the
                            // enqueue failed or the supervisor stays silent.
                            let bound_head = dispatch
                                .repository
                                .as_ref()
                                .map(|proof| format!(" Bound head: {}.", proof.head_commit))
                                .unwrap_or_default();
                            let superseded_verdict = superseded_approved_verdict_id
                                .as_deref()
                                .map(|id| format!(" Previous approved verdict: {id}."))
                                .unwrap_or_default();
                            gate_text::worker_dispatch_gate(&gate_text::WorkerDispatchGate {
                                task_id: &req.id,
                                dispatch_id: &dispatch.id,
                                owner: &dispatch.owner_agent_id,
                                deadline: &dispatch.deadline_at.to_string(),
                                context: &format!("{bound_head}{superseded_verdict}"),
                                handoff_queued: dispatch_handoff_queued,
                                automatic_review,
                                coord: &coord,
                                close_reason_hint: &close_reason_hint,
                            })
                        } else if automatic_review {
                            format!(
                                "Task {} close is pending verification dispatch {} owned by {} until {}. \
                                     Cassy's daemon-owned verifier is reviewing this exact dispatch; do not spawn another verifier. \
                                     A verdict needing attention notifies the owner.",
                                req.id, dispatch.id, dispatch.owner_agent_id, dispatch.deadline_at,
                            )
                        } else if supervisor_is_assignee {
                            // cas-7998: the supervisor self-verifies in their
                            // own harness, so the direct verification alias
                            // must match the supervisor CLI (mcp__cs__ for a
                            // Codex supervisor, mcp__cas__ for Claude).
                            let sup_ver = format!(
                                "{}verification",
                                crate::mcp::tools::core::guidance::supervisor_prefix()
                            );
                            format!(
                                "You implemented this task yourself. Review it and record the verdict directly; \
                                     a native Task/Agent verifier shares your MCP caller and cannot record it:\n\
                                     {sup_ver} action=add task_id={} dispatch_id={} \
                                     status=approved summary=\"Self-verified: <reason>\"",
                                req.id, dispatch.id
                            )
                        } else {
                            let bound_head = dispatch
                                .repository
                                .as_ref()
                                .map(|proof| format!(" Bound head: {}.", proof.head_commit))
                                .unwrap_or_default();
                            format!(
                                "Task {} close is pending verification dispatch {} owned by {} \
                                     until {}.{bound_head}\n\n\
                                     Cassy's daemon-owned verifier did not start for this dispatch \
                                     (epics and daemon-less sessions have none). A native Task/Agent \
                                     verifier shares your MCP caller and cannot record it; use the \
                                     supervisor recovery below.",
                                req.id,
                                dispatch.id,
                                dispatch.owner_agent_id,
                                dispatch.deadline_at,
                            )
                        };
                        let sup_ver = format!(
                            "{}verification",
                            crate::mcp::tools::core::guidance::supervisor_prefix()
                        );
                        let supervisor_recovery_hint = format!(
                            "If the bound worker or verifier is unavailable, a registered supervisor can recover without them: {sup_ver} action=add task_id={} dispatch_id={} status=approved summary=\"...\", then the supervisor must retry ordinary task close; never ask the worker to re-close. {}",
                            req.id, dispatch.id, crate::cloud::peer_mailbox::verification_answers::RECOVERY
                        );

                        // cas-90e8: a factory worker gets only the gate line with
                        // its handoff; the verifier brief, recovery hint and close
                        // reason are for the supervisor and verifier, who get them
                        // from the dispatch itself.
                        if is_factory_worker {
                            return Ok(Self::tool_error(revalidated(crate::gates::tag("G-68", gate_text::worker_verification_required(
                                &req.id,
                                &verification_gate,
                            )))));
                        }
                        return Ok(Self::tool_error(revalidated(crate::gates::tag("G-68", format!(
                            "⚠️ VERIFICATION REQUIRED\n\n\
                                Task {} requires verification before closing.\n\n\
                                {}{}\n\n\
                                {}\n\n\
                                {}{}\n\n\
                                {}",
                            req.id,
                            verification_gate,
                            verification_desc,
                            supervisor_recovery_hint,
                            close_reason_section.as_str(),
                            if is_worker_without_subagents {
                                // cas-8aaf: harness-appropriate supervisor verification tool.
                                gate_text::WORKER_CLOSE_OWNERSHIP.to_string()
                            } else {
                                String::new()
                            },
                            if is_worker_without_subagents {
                                // cas-8aaf: harness-appropriate coordination tool.
                                String::new()
                            } else {
                                format!(
                                    "After verification passes, retry {caller_task} action=close id={}.",
                                    req.id
                                )
                            }
                        )))));
                    }
                    Err(_) => {
                        // Verification store error, proceed anyway
                    }
                }
            } else if report_covered {
                return Ok(Self::tool_error(crate::gates::tag("G-68", format!(
                    "⚠️ VERIFICATION REQUIRED\n\nTask {} is a no-code report and the verification store could not be opened. \
                     Cassy does not close it without an approved independent verdict for the current report.",
                    req.id
                ))));
            }
        }

        // Check for worktree that needs merging (only for epics or tasks with worktrees)
        // This check happens AFTER verification passes
        if close_disposition.requires_delivery_gates()
            && let Some(worktree_id) = &task.worktree_id
        {
            let config = self.load_config();

            // Only trigger jail if worktrees are enabled and require_merge_on_epic_close is true
            let should_check_worktree = config
                .worktrees
                .as_ref()
                .map(|wc| wc.enabled && wc.require_merge_on_epic_close)
                .unwrap_or(false);

            if should_check_worktree {
                if let Ok(wt_store) = self.open_worktree_store() {
                    if let Ok(worktree) = wt_store.get(worktree_id) {
                        // Check if worktree still exists, is active, and hasn't been merged
                        // Skip jail if: removed, merged status, or has merged_at timestamp
                        let needs_merge = worktree.removed_at.is_none()
                            && worktree.status == WorktreeStatus::Active
                            && worktree.merged_at.is_none();

                        // gate[G-72 epic-close integrity]: Worktree merge required jail (System-A worktree)
                        if needs_merge {
                            // Set pending_worktree_merge flag to enable worktree jail
                            let agent_id = self.get_agent_id().ok();
                            if let Err(e) = persist_close_flags(task_store.as_ref(), &task, |task| {
                                task.pending_worktree_merge = true;
                                if task.assignee.is_none() {
                                    task.assignee = agent_id.clone();
                                }
                            }) {
                                tracing::warn!(task_id = %req.id, error = %e, "failed to set pending_worktree_merge on task");
                            }

                            return Ok(Self::tool_error(crate::gates::tag("G-72", format!(
                                "⚠️ WORKTREE MERGE REQUIRED\n\n\
                                Task {} has an associated worktree that needs to be merged before closing.\n\n\
                                📍 Worktree: {}\n\
                                🌿 Branch: {}\n\n\
                                🔒 WORKTREE JAIL ACTIVE: other tools are blocked until this worktree is merged.\n\n\
                                To merge and clean up: `{factory} action=worktree_merge id={} task_id={} cleanup=true`. \
                                That call is allowed through the jail. It refuses a dirty worktree; add force=true only \
                                if the uncommitted changes are disposable.\n\n\
                                After the merge completes, retry `{caller_task} action=close id={}`.",
                                req.id,
                                worktree.path.display(),
                                worktree.branch,
                                worktree.branch,
                                req.id,
                                req.id,
                                factory = format!(
                                    "{}factory",
                                    crate::mcp::tools::core::guidance::caller_prefix()
                                ),
                            ))));
                        }
                    }
                }
            }
        }

        // cas-895d + cas-bc1b (follow-up): close-gate checks that inspect
        // the worker's worktree are scoped *only* to tasks with an
        // isolated worker worktree (`task.worktree_id` set).
        //
        // Non-isolated tasks (`isolate=false` in spawn_workers) run
        // directly in the main cas-src worktree, which is routinely
        // dirty during an active session: supervisor edits in flight,
        // shared ops editing shared files, or simply unrelated drift.
        // Running either close gate against the main worktree would
        // reject every close in that mode and reintroduce the exact
        // wrong-worktree-scope bug cas-bc1b was filed to fix.
        //
        // `resolve_worker_worktree_path` returns `None` for non-isolated
        // tasks, and both gates below key off that Option to decide
        // whether to fire at all. For non-isolated tasks the close
        // path relies on structural lint and verification (task-verifier) as
        // the quality bar — those gates operate on commits and repository
        // state, not on an envelope supplied by the worker.
        // Supervisor overrides affect only the explicitly documented
        // verification and tmpfs-proof exceptions. Delivery-state gates
        // remain mandatory for every delivered close.
        let bypass_close_gates = !close_disposition.requires_delivery_gates();
        // Explicit work targets opt into a fail-closed executable gate on
        // every close path, independent of review owner/depth/bypass. This
        // keeps normal close aligned with direct update-to-closed: neither
        // may select a process-cwd or merely most-recent worker checkout.
        let declared_hook_evidence = if !close_disposition.requires_delivery_gates()
            || empty_delivery
            || task.execution_note.as_deref() == Some("no-code")
        {
            None
        } else if let Some(note) = ops_only_epic_note.as_deref() {
            close_notes.record(&mut task, note);
            None
        } else if let Some(context) = declared_repo_context.as_ref() {
            match run_declared_pre_close_hook(
                &task,
                context,
                worker_worktree_path.as_deref(),
                published_epic_proof.as_deref().or(req.commit_receipt.as_deref()),
                supervisor_override,
            ) {
                Ok(evidence) => Some(evidence),
                Err(message) => {
                    // Retargeting an unchanged scope cannot repair this gate.
                    // Preserve its real diagnostic for the next administrative
                    // retry using the existing close-rejection activity stream.
                    self.record_close_rejection_activity(&task.id, "PRE-CLOSE HOOK FAILED", &message);
                    return Ok(Self::tool_error(crate::gates::tag("G-41", format!(
                        "⚠️ PRE-CLOSE HOOK FAILED\n\n{message}"
                    ))));
                }
            }
        } else {
            None
        };

        // cas-895d: uncommitted work gate.
        //
        // The pre-cas-895d close path had no backstop checking that the
        // worker's claimed deliverables were actually committed. A
        // worker could complete a task, run tests, hit `task.close`, pass
        // verification, and successfully close — all while leaving the
        // actual edits **uncommitted** in the working tree. When the
        // worker's isolated worktree was later GC'd, the work was lost.
        //
        // The gate runs `git status --porcelain` scoped to the worker's
        // own worktree. Any non-`??` status line counts as uncommitted
        // tracked work — untracked files (`??`) are ignored because
        // they never belonged to the task in the first place.
        //
        // Scope: tasks with a resolved worker worktree only. Non-
        // isolated tasks skip this gate entirely per the comment above.
        //
        // Supervisors can explicitly override this gate with
        // `supervisor_override=true`, while non-supervisors get a hard reject
        // pointing them at the dirty files.
        //
        // Graceful degradation: if the worktree path is not a git repo
        // or git fails, the check silently no-ops. The gate is advisory
        // when git state is unknowable.
        //
        // cas-40c9 (GH #143): the gate now takes a full clean-tree receipt
        // rather than a bare "is the dirty list empty" answer. An empty list
        // used to mean *either* "the tree is clean" or "git could not be
        // consulted", and the close path treated both as a pass. The
        // cas-f102 incident is what that hides: a worker's `Edit` reported
        // REJECTED, the write landed on disk anyway, and the divergence
        // between the reviewed tip and the worker's tree surfaced only
        // because that worker volunteered a `git status`. Dirty still hard-
        // rejects exactly as before; the difference is that an unavailable
        // check, stray untracked paths, and a HEAD that is not the claimed
        // commit are now NAMED on the task instead of silently passed.
        if !bypass_close_gates {
            if let Some(worker_wt) = worker_worktree_path.as_ref() {
                let receipt = clean_tree_receipt(worker_wt);
                let uncommitted = &receipt.tracked_dirty;
                // gate[G-73 park integrity]: Uncommitted work in isolated worktree
                if !uncommitted.is_empty() {
                    let file_list = uncommitted
                        .iter()
                        .map(|u| format!("  {}  {}", u.status, u.path))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Ok(Self::tool_error(crate::gates::tag("G-73", format!(
                        "⚠️ UNCOMMITTED WORK\n\n\
                        task close rejected: the worker's tree has uncommitted tracked \
                        changes. Closing now would lose the work when the worktree is \
                        cleaned up.\n\n\
                        📂 Checked worktree: {}\n\n\
                        Dirty files:\n{file_list}\n\n\
                        To resolve:\n\
                        1. Review the diff: `git status`\n\
                        2. Stage and commit your changes with a meaningful message.\n\
                        3. Re-run `{tool_prefix}task action=close id={}`.\n\n\
                        Supervisors may override this gate with supervisor_override=true \
                        (logged as a decision note) when the worker is stuck and the \
                        work on disk is genuinely disposable.",
                        worker_wt.display(),
                        req.id,
                        tool_prefix = crate::mcp::tools::core::guidance::caller_prefix()
                    ))));
                }
                // Tree is not dirty — but "not dirty" is not automatically
                // "clean and matching". Name whatever the receipt could not
                // vouch for. Non-blocking by design: these are audit facts,
                // not fabrication claims, and turning them into rejections
                // would break every close in a non-git checkout.
                //
                // cas-8aba: classify the receipt before judging it. After a
                // MERGE REQUIRED rejection the correct receipt IS the
                // supervisor's merge commit, which can never equal the
                // worker's HEAD — reporting that as a divergence trained
                // everyone to ignore the guard.
                let provenance = match req.commit_receipt.as_deref() {
                    Some(claimed) => classify_commit_receipt(
                        worker_wt,
                        receipt.head.as_deref(),
                        claimed,
                        &resolved_parent_branch,
                    ),
                    None => ReceiptProvenance::Unknown,
                };
                if let Some(note) = req
                    .commit_receipt
                    .as_deref()
                    .and_then(|claimed| provenance.merge_evidence_note(claimed))
                {
                    close_notes.record(&mut task, &note);
                }
                if let Some(note) = receipt
                    .discrepancy_note_with_provenance(req.commit_receipt.as_deref(), &provenance)
                {
                    close_notes.record(&mut task, &note);
                }
                // cas-49c0: name main-checkout edits that match this delivery.
                if let Some(note) =
                    stray_main_checkout_edit_note(worker_wt, &resolved_parent_branch)
                {
                    close_notes.record(&mut task, &note);
                }
            }
        }

        // cas-e235 + cas-bc1b: additive-only execution_note backstop.
        //
        // If the worker declared `execution_note=additive-only`, reject
        // the close if git sees any modified, deleted, or renamed files
        // in the task's committed history.
        //
        // cas-bc1b: pre-fix, this check ran
        // `git diff --name-status HEAD` inside `self.cas_root.parent()`
        // (the *main* worktree) regardless of whether the task had an
        // attached worker worktree. Two cascading problems:
        //
        // 1. Factory workers commit their work on an isolated branch.
        //    The main worktree's `git status` has **no semantic
        //    relationship** to what the worker did — a stray dirty
        //    `Cargo.lock` in the main repo would fail an
        //    `additive-only` close on a pristine worker branch (the
        //    cas-4333 incident).
        // 2. Workers who do the right thing and commit everything on
        //    their branch produce an empty `git diff HEAD` inside
        //    their own worktree too, because the commits aren't
        //    "uncommitted diff". So the gate wouldn't see violations
        //    even in the correct worktree.
        //
        // Fix (option (a) from the task description): diff the worker
        // branch's committed history against its parent-branch merge
        // base (`git diff <parent>...HEAD` inside the worker's
        // worktree). Commits only — immune to CWD confusion.
        //
        // Non-isolated tasks skip this gate entirely: there's no
        // distinct worker branch to diff against `main`, so the check
        // has nothing to reason about. Earlier iterations fell through
        // to a legacy `git diff HEAD` path on the main worktree — that
        // path has been deleted in this commit because it reintroduced
        // the exact wrong-worktree-scope bug cas-bc1b was filed to fix.
        // gate[G-74 park integrity]: Execution-note diff contracts (additive-only / value-only)
        if close_disposition.requires_delivery_gates()
            && task.execution_note.as_deref() == Some("additive-only")
        {
            if let Some(worker_wt) = worker_worktree_path.as_ref() {
                // cas-7efe: use the single close-time resolver instead of
                // an independent worktree-only lookup that fell back to a
                // bare "main".
                let violations = commit_receipt_window
                    .as_ref()
                    .and_then(|window| {
                        task_attribution::violations(
                            worker_wt,
                            &resolved_parent_branch,
                            window,
                            &|status| matches!(status, 'M' | 'D' | 'R'),
                        )
                    })
                    .unwrap_or_else(|| {
                        check_additive_only_branch_violations(
                            worker_wt,
                            &resolved_parent_branch,
                            task.deliverables.factory_branch_anchor.as_deref(),
                            &task_commit_identity,
                        )
                    });
                if !violations.is_empty() {
                    let file_list = violations
                        .iter()
                        .map(|v| format!("  {} ({})", v.path, v.status))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if supervisor_override {accepted_override_codes.push("G-74");} else {
                    return Ok(Self::tool_error(crate::gates::tag("G-74", format!(
                        "⚠️ ADDITIVE-ONLY VIOLATION\n\n\
                        task close rejected: execution_note=additive-only but diff contains \
                        modifications.\n\n\
                        Modified/deleted/renamed files:\n{file_list}\n\n\
                        Use execution_note=null or test-first to modify existing files."
                    ))));
                    }
                }
            }
        }

        // cas-8ad8: copy and i18n changes legitimately modify existing
        // values, but must not be mislabeled as additive-only. value-only is
        // the complementary constrained posture: committed task changes may
        // modify existing files, but cannot add, delete, copy, or rename a
        // file. It intentionally does *not* bypass review or merge-delivery
        // gates below; unlike an additive-only task, it has a real modified
        // diff for those gates to inspect.
        if close_disposition.requires_delivery_gates()
            && task.execution_note.as_deref() == Some("value-only")
        {
            if let Some(worker_wt) = worker_worktree_path.as_ref() {
                let violations = commit_receipt_window
                    .as_ref()
                    .and_then(|window| {
                        task_attribution::violations(
                            worker_wt,
                            &resolved_parent_branch,
                            window,
                            &|status| status != 'M',
                        )
                    })
                    .unwrap_or_else(|| {
                        check_value_only_branch_violations(
                            worker_wt,
                            &resolved_parent_branch,
                            task.deliverables.factory_branch_anchor.as_deref(),
                            &task_commit_identity,
                        )
                    });
                if !violations.is_empty() {
                    let file_list = violations
                        .iter()
                        .map(|v| format!("  {} ({})", v.path, v.status))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if supervisor_override {accepted_override_codes.push("G-74");} else {
                    return Ok(Self::tool_error(crate::gates::tag("G-74", format!(
                        "⚠️ VALUE-ONLY VIOLATION\n\n\
                        task close rejected: execution_note=value-only permits only \
                        modifications to existing files.\n\n\
                        Added/deleted/copied/renamed files:\n{file_list}\n\n\
                        Use execution_note=additive-only for new-file-only work, or \
                        execution_note=null or test-first for broader changes."
                    ))));
                    }
                }
            }
        }

        // Resolve the effective committed-change signal used by the remaining
        // structural and delivery checks. The multi-persona review envelope is
        // no longer part of the close request or close gate.
        //
        // Delivery-state checks remain mandatory regardless of review
        // ownership or supervisor override. Supervisor overrides are
        // validated near the start of this method and apply only to the
        // documented verification/tmpfs paths.
        // cas-ee2b: resolve the effective "has reviewable changes" signal and
        // the parent branch for worker git operations.
        //
        // For isolated worker worktrees, checking the main repo's working-tree
        // state (`has_reviewable_changes(close_project_root)`) gives the wrong
        // answer: the main repo may have dirty files unrelated to the worker's
        // task (supervisor edits, other in-flight work). This caused false
        // CODE_REVIEW_REQUIRED on research/spike tasks with zero code commits
        // (the cas-cabc incident).
        //
        // Fix (cas-ee2b): for tasks with a resolved isolated worker worktree,
        // use `has_worker_committed_reviewable_changes` which inspects only
        // what the worker committed on their branch (merge-base..HEAD). For
        // non-isolated tasks, fall through to the existing main-repo check —
        // those workers share the main worktree so its state IS the task diff.
        //
        // cas-7efe: reuse the single close-time resolved parent branch
        // (computed once above) for lint / merge-reality / case-3
        // ambiguity, instead of an independent lookup that fell through to
        // a hard-coded `"main"` whenever `task.worktree_id` was unset — the
        // common System-B factory-isolation case (`spawn_workers
        // isolate=true` almost never sets `task.worktree_id`; see
        // `resolve_close_parent_branch`).
        //
        // cas-1932 (GH #62 symptom 2): the shared-checkout branch above read
        // "the checkout is dirty" as "the task wrote code". In the incident a
        // characterization-only spike closed in a main checkout carrying ~64
        // files of prior-factory WIP and was answered with
        // CODE_REVIEW_REQUIRED for changes it never made. Shared closes now
        // route on commits attributable to this task's work cycle; see
        // `shared_checkout_has_reviewable_changes` for the exact fallbacks
        // (code tasks with no no-code declaration, and unknowable git state,
        // keep the previous signal).
        // A supervisor-adopted historical receipt may predate the task floor.
        // The ordinary work-window probe intentionally omits it; the
        // receipt-scoped paths must still trigger review and QA on close.
        let receipt_has_reviewable = delivery_receipt.is_some_and(|receipt| {
            commit_receipt_window.as_ref().is_some_and(|window| {
                task_attribution::paths(
                    worker_worktree_path
                        .as_deref()
                        .unwrap_or(close_project_root.as_path()),
                    &resolved_parent_branch,
                    window,
                    Some(receipt),
                )
                .is_some_and(|paths| paths.iter().any(|path| is_reviewable_path(path)))
            })
        });
        // cas-ba4a: a parked delivery is judged on its anchor alone; the
        // branch-wide probes below would count the worker's next task.
        // GH #1133, #1147, #1151: a no-code task with no commit of its own
        // has no branch history to judge. The worker lane's unclaimed
        // commits belong to other tasks, not to this no-code declaration.
        let no_code_without_own_commits = no_code_task_without_own_commits(
            worker_worktree_path
                .as_deref()
                .unwrap_or(close_project_root.as_path()),
            &task,
            &resolved_parent_branch,
            delivery_receipt,
        );
        let effective_has_reviewable = receipt_has_reviewable
            || task.execution_note.as_deref() == Some("value-only")
            || if parked_head.is_some() || no_code_without_own_commits || empty_delivery {
                false
            } else if let Some(worker_wt) = worker_worktree_path.as_ref() {
                commit_receipt_window
                    .as_ref()
                    .and_then(|window| {
                        has_task_attributable_reviewable_changes(
                            worker_wt,
                            &resolved_parent_branch,
                            window,
                        )
                    })
                    .unwrap_or_else(|| {
                        has_worker_committed_reviewable_changes(worker_wt, &resolved_parent_branch)
                    })
            } else {
                shared_checkout_has_reviewable_changes(SharedCheckoutReviewScope {
                    task_type: task.task_type,
                    execution_note: task.execution_note.as_deref(),
                    attributable_reviewable_changes: commit_receipt_window.as_ref().and_then(
                        |window| {
                            has_task_attributable_reviewable_changes(
                                &close_project_root,
                                &resolved_parent_branch,
                                window,
                            )
                        },
                    ),
                    checkout_has_reviewable_changes: has_reviewable_changes(&close_project_root),
                })
            };

        let mut waived_risk_gate = None;
        let mut accepted_merge_queue_proof = None;
        if close_disposition.requires_delivery_gates() {
            let proof_repo = worker_worktree_path
                .as_deref()
                .unwrap_or(close_project_root.as_path());
            // cas-e9d6: a supervisor's (or Cassy's) close of a merged delivery
            // measures the merged anchor instead of the worker checkout, but
            // the worker's receipts for that exact anchor are keyed by its
            // worktree. Read them there, so both closes judge one evidence set.
            let merged_receipt_repo = (worker_worktree_path.is_none()
                && (supervisor_closing_merged_anchor || supervisor_closing_merged_receipt))
                .then(|| {
                    crate::factory_worker_check::assigned_worker_checkout(&self.cas_root, &task)
                        .ok()
                        .filter(|path| declared_repo_context.as_ref().is_some_and(|context| {
                            validate_pre_close_worktree(path, context, None).is_ok()
                        }))
                        .or_else(|| self.resolve_worker_worktree_path(&task, declared_repo_context.as_ref()).ok().flatten())
                })
                .flatten();
            let receipt_repo = merged_receipt_repo.as_deref().unwrap_or(proof_repo);
            let mut epic_has_recorded_delivery = !task_commit_identity.known_commits.is_empty();
            if task.task_type == TaskType::Epic
                && task.branch.is_none()
                && req.commit_receipt.is_none()
            {
                // The subtree is recursive. Read failures must not classify
                // an unmeasurable code epic as a branchless planning epic.
                let children = task_store.get_subtasks(&task.id).map_err(|error| McpError {
                    code: ErrorCode::INTERNAL_ERROR,
                    message: Cow::from(format!("epic delivery scope: cannot read children of {}: {error}", task.id)),
                    data: None,
                })?;
                for child in &children {
                    epic_has_recorded_delivery |= has_recorded_code_delivery(child);
                    let receipt = cas_store::get_latest_worker_delivery(&self.cas_root, &child.id)
                        .map_err(|error| McpError {
                            code: ErrorCode::INTERNAL_ERROR,
                            message: Cow::from(format!("epic delivery scope: cannot read delivery of {}: {error}", child.id)),
                            data: None,
                        })?;
                    epic_has_recorded_delivery |= receipt.is_some();
                }
            }
            // gate[G-71 epic-close integrity]: Epic delivery tip and epic build basis required
            let delivered_tip = match close_task_delivery_tip(
                recovered_epic.as_ref().unwrap_or(&task),
                proof_repo,
                published_epic_proof.as_deref().or(req.commit_receipt.as_deref()).or(gone_epic_branch_receipt.as_deref()),
                if supervisor_closing_merged_anchor {
                    task.deliverables.factory_branch_anchor.as_deref()
                } else {
                    parked_head.as_deref()
                },
                epic_has_recorded_delivery,
                ops_only_epic_note.is_some(),
            ) {
                Ok(tip) => tip,
                Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-71", message))),
            };
            let epic_assembly_basis = if let Some(proof) = crate::qa_batch::release_close::parent_integration(&self.cas_root, &task.id) {
                Some(proof)
            } else if task.task_type == TaskType::Epic {
                match epic_build_proof_basis(&task, delivered_tip.as_deref(), &epic_ci_deliveries, proof_repo, epic_squash_target.as_deref()) {
                    Ok(basis) => basis,
                    Err(message) => return Ok(Self::tool_error(crate::gates::tag("G-71", message))),
                }
            } else { None };
            let has_delivery_window = task.task_type != TaskType::Epic || delivered_tip.is_some();
            let tip_is_task_delivery = (task.task_type == TaskType::Epic && delivered_tip.is_some())
                || req.commit_receipt.is_some()
                || (supervisor_closing_merged_anchor
                    && task.deliverables.factory_branch_anchor.is_some())
                || parked_head.is_some()
                || worker_worktree_path.is_some();
            // cas-b36b: an epic answers for its own resolved tip even when
            // the supervisor checkout holds an unrelated branch. cas-f0a6:
            // a merged child's anchor similarly replaces the checkout HEAD.
            let attribution_receipt = if task.task_type == TaskType::Epic {
                delivered_tip.as_deref()
            } else {
                req.commit_receipt
                    .as_deref()
                    .or_else(|| {
                        supervisor_closing_merged_anchor
                            .then_some(task.deliverables.factory_branch_anchor.as_deref())
                            .flatten()
                    })
                    .or(parked_head.as_deref())
            };
            let delivered_paths = commit_receipt_window
                .as_ref()
                .filter(|_| has_delivery_window)
                .and_then(|window| {
                    // cas-2d27: no-code ops have external proof, not the
                    // supervisor checkout's unclaimed Rust delivery. Keep
                    // positively identified task commits and every recorded
                    // or explicitly supplied delivery on the ordinary path.
                    if task.execution_note.as_deref() == Some("no-code")
                        && !tip_is_task_delivery
                        && !has_recorded_code_delivery(&task)
                    {
                        return task_attribution::identified_paths(
                            proof_repo,
                            &resolved_parent_branch,
                            window,
                        );
                    }
                    task_attribution::paths(
                        proof_repo,
                        &resolved_parent_branch,
                        window,
                        attribution_receipt,
                    )
                });
            let changed_paths = delivered_paths
                .clone()
                .filter(|paths| !paths.is_empty())
                .unwrap_or_else(|| task.deliverables.files_changed.clone());
            // cas-9c1e: take the baseline from the same delivery ranges that
            // produced `changed_paths` above. The required proof targets are
            // derived from those paths, so deriving the base from anything
            // else lets the two disagree — and `merge-base(HEAD, target)` does
            // exactly that once the supervisor merges the branch before close:
            // it collapses onto the delivery commit, the proof surface becomes
            // empty, and no run can satisfy both checks. Fall back to the
            // merge-base only when the delivery cannot be attributed at all.
            let attributed_delivery_base = commit_receipt_window.as_ref().filter(|_| has_delivery_window).and_then(|window| {
                task_attribution::delivery_base(
                    proof_repo,
                    &resolved_parent_branch,
                    window,
                    attribution_receipt,
                )
            });
            let scoped_proof_base = declared_repo_context.as_ref().filter(|_| has_delivery_window).and_then(|context| {
                attributed_delivery_base
                    .clone()
                    .or_else(|| {
                        if task.task_type == TaskType::Epic {
                            return snapshot_gate_range(
                                proof_repo,
                                &context.target_branch,
                                None,
                                delivered_tip.as_deref(),
                                false,
                                true,
                            )
                            .and_then(|range| range.base);
                        }
                        scoped_proof_base_for_work_target(
                            proof_repo,
                            &context.repo_root,
                            &context.target_branch,
                        )
                    })
            });
            let target_repo = declared_repo_context
                .as_ref()
                .map(|context| context.repo_root.as_path())
                .unwrap_or(close_project_root.as_path());
            let mut scoped_proof_cache = ScopedProofTargetCache::default();
            if let Some(range) = snapshot_gate_range(
                proof_repo,
                &resolved_parent_branch,
                attributed_delivery_base.as_deref(),
                delivered_tip.as_deref(),
                !has_delivery_window || task.execution_note.as_deref() == Some("no-code"),
                tip_is_task_delivery,
            ) && let Some(error) = snapshot_approval::rejection(
                proof_repo,
                range.base.as_deref(),
                range.tip.as_deref(),
                &changed_paths,
                &task.notes,
                &task.id,
                crate::mcp::tools::core::guidance::caller_prefix(),
            ) {
                return Ok(Self::tool_error(crate::gates::tag("G-75", error)));
            }
            // cas-3efd: compile-only checks do not replace the
            // supervisor's epic-assembly run. An ASSEMBLY_PROOF on the parent
            // epic whose tested head contains this delivery also stands for a
            // supervisor's close of the child.
            let assembly_proof = parent_epic.as_ref().and_then(|epic| {
                matching_assembly_proof(&epic.notes, proof_repo, delivered_tip.as_deref())
                    .map(|line| (epic.id.clone(), line))
            });
            if let Some(receipt) = delivered_tip.as_deref().and_then(|head| {
                crate::factory_worker_check::passing_receipt(&self.cas_root, receipt_repo, head)
            }) && !task.notes.contains(&receipt)
            {
                let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                task.notes = format!("{}\n\n[{ts}] WORKER CHECK {receipt}", task.notes);
            }
            // cas-289b: receipts from the worker's machine travel on the task row.
            if task.risk.contains(&TaskRisk::BlastRadius) {
                let (uncovered, notice) = uncovered_blast_radius_scope(
                    proof_repo, &changed_paths, &task.proof_targets,
                );
                if !uncovered.is_empty() {
                    close_notes.record(&mut task, &crate::gates::tag("G-61", format!(
                        "Advisory: declared blast-radius scope omits source modules: {}{}",
                        uncovered.join(", "), notice,
                    )));
                }
            }
            let synced_receipts = task.deliverables.test_receipts.clone();
            let passing_tests = delivered_tip.as_deref().map(|head| {
                (head, crate::factory_worker_check::PassingTests::new(&self.cas_root, receipt_repo, head)
                    .with_target(&resolved_parent_branch)
                    .with_synced(&synced_receipts))
            });
            if let Some((_, tests)) = passing_tests.as_ref() {
                for receipt in tests.receipts() {
                    if !task.notes.contains(&receipt) {
                        let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                        task.notes = format!("{}\n\n[{ts}] WORKER TEST {receipt}", task.notes);
                    }
                }
            }
            // cas-2664: CONTRIBUTING says child closes reference the epic's
            // assembly proof instead of carrying scoped or loaded proofs. A
            // supervisor closing an epic child whose delivery is already on
            // the integration branch therefore defers too, even before the
            // ASSEMBLY_PROOF exists; the deferral note names the pending
            // proof. Standalone tasks and undelivered children still owe
            // their own proofs.
            let merged_epic_child = parent_epic.is_some()
                && delivered_tip.as_deref().is_some_and(|tip| {
                    commit_is_merged_into_parent(proof_repo, tip, &resolved_parent_branch)
                });
            // cas-74cb: an epic's own close answers with its assembly when it
            // has one; otherwise its scoped proof stays required.
            let closing_epic = task.task_type == TaskType::Epic;
            // gate[G-80 epic-close as-of]: Build proof / ASSEMBLY_PROOF for the epic tip
            let build_proofs = close_build_proofs(
                is_factory_worker,
                assembly_proof.is_some(),
                merged_epic_child,
                epic_assembly_basis.is_some(),
            );
            let refusal_epic_id = closing_epic.then(|| task.id.clone());
            let epic_refusal = move |message: String| {
                if let Some(epic_id) = refusal_epic_id.as_deref() {
                    let instruction = epic_assembly_proof_instruction(epic_id);
                    crate::gates::tag("G-80", format!("{message}\n\n{instruction}"))
                } else {
                    message
                }
            };
            if build_proofs == BuildProofs::DeferredToAssembly {
                let reference = match (&assembly_proof, parent_epic.as_ref()) {
                    _ if epic_assembly_basis.is_some() => {
                        epic_assembly_basis.clone().unwrap_or_default()
                    }
                    (Some((epic_id, line)), _) => format!("covered by {epic_id}'s {line}"),
                    (None, Some(epic)) => format!(
                        "pending {}'s integration proof (its merge-queue landing on the default branch, or an ASSEMBLY_PROOF of the epic tip)",
                        epic.id
                    ),
                    (None, None) => {
                        "pending the supervisor's assembly build of the integration branch"
                            .to_string()
                    }
                };
                let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                let note = format!(
                    "[{ts}] BUILD PROOF deferred to epic assembly (cas-4cbb): targeted worker receipts complement full-suite proof; {reference}."
                );
                if !task.notes.contains("BUILD PROOF deferred to epic assembly") {
                    task.notes = if task.notes.is_empty() {
                        note
                    } else {
                        format!("{}\n\n{}", task.notes, note)
                    };
                }
                // cas-b4cc: a deferred platform proof would otherwise surface
                // only at the supervisor's close. Record the mismatch now, on
                // the task the supervisor reviews, without touching the risk.
                if let Some(warning) = platform_risk_implausibility(&task, &changed_paths)
                    && !task.notes.contains("PLATFORM RISK LOOKS IMPLAUSIBLE")
                {
                    task.notes = format!("{}\n\n[{ts}] {warning}", task.notes);
                }
            }
            // cas-b38a: the blast-radius scope is derived from the delivered
            // diff. A delivered module whose crate the worker tested at the
            // delivered head is covered without a supervisor scope fix; a
            // crate with no test run still refuses.
            let receipt_scoped_task = match passing_tests.as_ref().and_then(|(head, tests)| {
                receipt_scope::for_tested_packages(
                    proof_repo, &task, &changed_paths, head, &tests.packages(),
                )
            }) {
                Some((judged, note)) => {
                    if !task.notes.contains(&note) {
                        let ts = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                        task.notes = format!("{}\n\n[{ts}] {note}", task.notes);
                    }
                    Some(judged)
                }
                None => None,
            };
            if validate_loaded_proof(&task).is_err() {
                let warning = close_notes.proof_warning(&self.cas_root, &mut task, "G-76", "loaded");
                registry_upkeep_notices.push(warning);
            }
            let gate_task = receipt_scoped_task.as_ref().unwrap_or(&task);
            // cas-fe831: direct-to-default deliveries have no epic assembly.
            // Cassy's post-merge close can read the queue receipt for its
            // recorded landing instead of demanding a second scoped suite.
            let build_proofs = if build_proofs == BuildProofs::Required {
                match merge_queue_proof::verify_for_target(
                    req.reason.as_deref().unwrap_or_default(),
                    proof_repo,
                    delivered_tip.as_deref(),
                    task.deliverables.green_merge_commit.as_deref()
                        .or(task.deliverables.delivery_pr_merge_commit.as_deref())
                        .or(task.deliverables.merge_commit.as_deref()),
                    &resolved_parent_branch,
                ) {
                    Ok(Some(proof)) => {
                        accepted_merge_queue_proof = Some(proof);
                        BuildProofs::ScopedByMergeQueue
                    }
                    Ok(None) | Err(_) => build_proofs,
                }
            } else {
                build_proofs
            };
            let required_platform = if no_code_without_own_commits
                && !effective_has_reviewable
                && changed_paths.is_empty()
                && !has_recorded_code_delivery(&task)
                && task.labels.iter().any(|label| label == "proof-platform:linux")
            {
                "Linux"
            } else {
                "macOS"
            };
            if let Err(message) = validate_risk_close_proofs_with_base_and_target_and_cache(
                gate_task,
                &changed_paths,
                proof_repo,
                target_repo,
                scoped_proof_base.as_deref(),
                delivered_tip.as_deref(),
                build_proofs,
                required_platform,
                &mut scoped_proof_cache,
            ) {
                if crate::gates::codes_in(&message).contains(&"G-79") {
                    let warning = close_notes.proof_warning(&self.cas_root, &mut task, "G-79", "scoped");
                    registry_upkeep_notices.push(warning);
                } else {
                    let measured_gaps = declared_risk_close_gaps(gate_task, &changed_paths, proof_repo, required_platform);
                    if !supervisor_override {
                        return Ok(Self::tool_error(epic_refusal(message)));
                    }
                    for code in crate::gates::codes_in(&message) {
                        match code {
                            "G-61" => accepted_override_codes.push("G-61"),
                            "G-78" => accepted_override_codes.push("G-78"),
                            _ => {},
                        }
                    }
                    let mut without_declared_risk = task.clone();
                    without_declared_risk.risk = vec![TaskRisk::None];
                    if validate_risk_close_proofs_with_base_and_target_and_cache(
                        &without_declared_risk,
                        &changed_paths,
                        proof_repo,
                        target_repo,
                        scoped_proof_base.as_deref(),
                        delivered_tip.as_deref(),
                        build_proofs,
                        required_platform,
                        &mut scoped_proof_cache,
                    ).is_err() {
                        let warning = close_notes.proof_warning(&self.cas_root, &mut task, "G-79", "scoped");
                        registry_upkeep_notices.push(warning);
                    }
                    if !measured_gaps.is_empty() {
                        waived_risk_gate = Some(measured_gaps.join("; "));
                    }
                }
            }
        }

        // `no-code` is an explicit operations/artifact contract, not a broad
        // review bypass. It must retain a portable proof pointer, and any code
        // committed during the task invalidates the declaration loudly.
        if close_disposition.requires_delivery_gates()
            && task.execution_note.as_deref() == Some("no-code")
            && !bypass_close_gates
        {
            if let Err(message) = apply_no_code_close_proof(
                &mut task,
                inline_external_ref.as_deref(),
                effective_has_reviewable,
            ) {
                return Ok(Self::tool_error(message));
            }
        }

        // cas-762e (B2): factory branch merge-reality gate.
        //
        // The cas-95ce gate (earlier in this function) already blocks when
        // factory/<assignee> has >0 stranded commits. But 0 unmerged commits
        // is ambiguous: either (a) the work was merged via PR — correct — or
        // (b) the worker never committed to their factory branch and the
        // commits landed elsewhere (the cas-073f bug). B2 distinguishes the
        // two cases: if the factory branch exists locally, has 0 commits
        // beyond the parent branch, AND was never pushed to origin (no remote
        // tracking ref), the close is refused.
        //
        // Skip conditions mirror the ordinary close gate:
        //   * Epic tasks — not a per-worker task.
        //   * `execution_note = "additive-only"` — no commit expected by spec.
        //   * `bypass_close_gates` — this close disposition has no delivery.
        //   * `!effective_has_reviewable` — zero diff; no commits needed.
        //   * `task.assignee.is_none()` — orphaned task; nothing to check.
        //   * Non-factory caller (`!is_factory_worker`) — supervisors are
        //     exempt because they may close on behalf of a worker.
        if is_factory_worker
            && task.task_type != TaskType::Epic
            && task.execution_note.as_deref() != Some("additive-only")
            && !bypass_close_gates
            && effective_has_reviewable
            && (close_repo_verified || worker_worktree_path.is_some())
        {
            if let Some(assignee) = task.assignee.as_deref() {
                // A local parked ref need not have been published under its
                // preservation name. Actual attributable, nonempty content
                // integrated on the target is stronger proof than origin's
                // tracking ref. Bare ancestry alone still proves nothing.
                let recorded_anchor = anchored_parked_delivery_branch(&close_project_root, &task)
                    .and(task.deliverables.factory_branch_anchor.as_deref());
                let integrated_delivery = req.commit_receipt.as_deref().or(recorded_anchor)
                    .zip(commit_receipt_window.as_ref())
                    .is_some_and(|(receipt, window)| validate_task_commit_receipt(
                        &close_project_root, receipt, &resolved_parent_branch, window,
                    ).is_ok());
                // cas-7efe: single close-time resolver, not a bare "main".
                if !integrated_delivery {
                    // gate[G-81 park integrity]: Merge reality check (zero commits, never pushed)
                    match check_close_merge_reality(
                        &close_project_root,
                        &task,
                        assignee,
                        &resolved_parent_branch,
                    ) {
                        MergeRealityOutcome::Proceed => {}
                        MergeRealityOutcome::Refuse(msg) => {
                            return Ok(Self::tool_error(crate::gates::tag("G-81", msg)));
                        }
                    }
                }
            }
        }

        // cas-ee2b: zero-reviewable-changes closes still need the
        // ambiguity guard, but no review envelope or finding claim is
        // accepted or validated at this boundary.
        if close_disposition.requires_delivery_gates()
            && !effective_has_reviewable
            && !empty_delivery
            && !bypass_close_gates
            && external_verification_receipt.is_none()
            && let Some(worker_wt) = worker_worktree_path.as_ref()
        {
            match check_zero_commit_close(
                worker_wt,
                &resolved_parent_branch,
                &req.id,
                &task.task_type,
                task.execution_note.as_deref(),
                false,
                task.deliverables.factory_branch_anchor.as_deref(),
                req.commit_receipt.as_deref(),
                commit_receipt_window.as_ref(),
            ) {
                ZeroCommitCloseOutcome::AmbiguousCodeTask(msg) => {
                    return Ok(Self::tool_error(msg));
                }
                ZeroCommitCloseOutcome::Proceed => {}
                ZeroCommitCloseOutcome::ProceedWithReceipt(note) => {
                    close_notes.record(&mut task, &note);
                }
            }
        }

        // cas-49f1: zero-hit search-manifest guardrail for investigation
        // (Spike) tasks. Never blocks close — worst case is a loud warning
        // note on the task's audit trail. Computed here (read-only) but
        // applied to `task.notes` after the mutable shadow below, alongside
        // the `depth_light` decision note — the eager clone-persist pattern
        // used by the code-review gate above gets silently overwritten by
        // the final `task_store.update(&task)` write, so a note that must
        // survive close has to land on the same in-memory `task` that write
        // uses.
        let search_manifest_warning = match run_search_manifest_gate(&task, &req) {
            SearchManifestGateOutcome::Proceed => None,
            SearchManifestGateOutcome::AppendWarningNote(note) => Some(note),
        };

        if let Err(message) = crate::qa_batch::ensure_deferred_close(
            &self.cas_root, &task, req.commit_receipt.as_deref(), commit_receipt_window.as_ref(),
        ) {
            if task.task_type != TaskType::Epic {
                close_notes.record(&mut task, &crate::gates::tag("G-83", format!("Advisory: {message}")));
            } else if !supervisor_override {
                return Ok(Self::tool_error(crate::gates::tag("G-83", message)));
            } else {
                accepted_override_codes.push("G-83");
                close_notes.record(&mut task, &format!(
                "[{}] ✅ DECISION supervisor_override waived deferred batch evidence ({message}): {}",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"),
                req.reason.as_deref().unwrap_or_default().trim(),
                ));
            }
        }

        let owner_train = crate::cloud::peer_mailbox::train_parks::owner_train(&self.cas_root, &task)
            .map_err(|error| Self::error(ErrorCode::INVALID_REQUEST, error))?;
        if owner_train.is_some()
            || crate::cloud::peer_mailbox::train_parks::parked(&task).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e))?.is_some() {
            let actor_id = match verdict_close_owner() { Some(owner) => owner, None => self.get_agent_id()? };
            let actor = self.open_agent_store()?.get(&actor_id).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e.to_string()))?;
            // gate-audit[train_owner_park]: G-113 Worker publication waits for
            // the pinned owner; it cannot turn an artifact-only close into a verdict.
            if actor.role == cas_types::AgentRole::Worker
                && task.task_type != TaskType::Epic
                && owner_train.is_some()
            {
                let mut parking = task.clone();
                // GH #2284: the positively measured no_delivery disposition
                // has no source, even without an execution_note methodology.
                let without_delivery = empty_delivery || no_code_without_own_commits
                    || measured_evidence.as_ref().is_some_and(|measured| measured.paths.is_empty());
                if without_delivery {
                    parking.deliverables.factory_branch_anchor = None;
                    parking.deliverables.historical_factory_branch_anchors.clear();
                    parking.deliverables.parked_branch = None;
                }
                let message = format!("PARKED {}; awaiting the train owner's review.", task.id);
                self.park_task_awaiting_merge(
                    task_store.as_ref(), &parking, &task, &close_snapshot,
                    "TRAIN OWNER REVIEW REQUIRED", &message, None, false, None,
                    req.reason.as_deref(),
                    if without_delivery { ParkSource::NoDelivery } else { ParkSource::Delivery },
                ).map_err(|error| Self::error(ErrorCode::INTERNAL_ERROR, error.to_string()))?;
                return Ok(Self::success(message));
            }
            crate::cloud::peer_mailbox::train_parks::authorize(&self.cas_root,&task,&actor).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e))?;
            crate::cloud::peer_mailbox::train_parks::require_admitted(&self.cas_root,&task).map_err(|e| Self::error(ErrorCode::INVALID_REQUEST,e))?;
        }
        // Proceed with close
        let now = chrono::Utc::now();
        // cas-062d: capture pre-close status for durable lifecycle push identity.
        let old_status_for_lifecycle = task.status;
        task.status = TaskStatus::Closed;
        if published_delivery.is_some() || crate::qa_batch::release_close::parent_review(&self.cas_root, &task.id).is_some() {
            task.pending_verification = false;
        }
        task.deliverables.no_delivery_close_intent = None;
        task.terminal_outcome = Some(close_disposition.terminal_outcome());
        task.closed_at = Some(now);
        task.updated_at = now;
        task.deliverables.pre_close_hook = declared_hook_evidence;
        if let Some(audit) = measured_evidence.as_ref().and_then(|measured| measured.audit.as_deref()) {
            let note = format!("[{}] DECISION: {audit}", now.format("%Y-%m-%d %H:%M"));
            task.notes = if task.notes.is_empty() { note } else { format!("{}\n\n{note}", task.notes) };
        }
        // GH #1151: an earlier park could anchor a no-code task to the
        // worker lane's other-task delivery. Every recorded anchor was shown
        // to be another task's, so none survives as this task's delivery
        // receipt for the epic close guard.
        // cas-b38a: an evidence-only review that measured no commit of the
        // task's own (an operations task whose work was elsewhere) retires
        // the same lane records.
        let evidence_without_own_commits = measured_evidence
            .as_ref()
            .is_some_and(|measured| measured.paths.is_empty());
        if (no_code_without_own_commits || evidence_without_own_commits)
            && close_disposition != TaskCloseDisposition::NegativeResult
        {
            let retired: Vec<String> = task
                .deliverables
                .factory_branch_anchor
                .take()
                .into_iter()
                .chain(std::mem::take(
                    &mut task.deliverables.historical_factory_branch_anchors,
                ))
                .chain(task.deliverables.parked_branch.take())
                .collect();
            // Nothing of the task's own is parked, so no conflict is either.
            task.deliverables.merge_conflicted = false;
            if !retired.is_empty() {
                let note = format!(
                    "[{}] DECISION: {} close retired lane records that are not this task's delivery: {}.",
                    now.format("%Y-%m-%d %H:%M"),
                    if no_code_without_own_commits {
                        "no-code"
                    } else {
                        "evidence-only"
                    },
                    retired.join(", ")
                );
                task.notes = if task.notes.is_empty() {
                    note
                } else {
                    format!("{}\n\n{note}", task.notes)
                };
            }
        }
        task.deliverables.negative_result =
            negative_result_receipt
                .as_ref()
                .map(|receipt| cas_types::NegativeResultEvidence {
                    artifact_path: receipt.artifact_path.clone(),
                    reference: receipt.reference.clone(),
                    rationale: receipt.rationale.clone(),
                    supervisor_id: receipt.supervisor_id.clone(),
                    supervisor_name: receipt.supervisor_name.clone(),
                });
        task.deliverables.evidence_only = evidence_only_receipt.as_ref().zip(measured_evidence.as_ref()).map(|(receipt, measured)| cas_types::EvidenceOnlyEvidence {
            artifact_path: receipt.artifact_path.clone(), reference: receipt.reference.clone(),
            rationale: receipt.rationale.clone(), supervisor_id: receipt.supervisor_id.clone(),
            supervisor_name: receipt.supervisor_name.clone(), commit_sha: measured.tip.clone(),
            base_sha: measured.base.clone(), paths: measured.paths.clone(),
        });
        // cas-eaf8: preserve the task-specific factory anchor after close.
        // The epic close guard needs this durable receipt to distinguish
        // this task's merged work from later, unrelated commits added when
        // the same worker branch is reused for another epic. The task-store
        // update boundary clears the anchor on every Closed -> non-Closed
        // transition before rework starts, preserving cas-cf64's stale-anchor
        // protection even when callers bypass the dedicated reopen action.

        // Capture deliverables on close
        let mut deliverables = task.deliverables.clone();
        if let Some(worktree_id) = &task.worktree_id {
            if let Ok(wt_store) = self.open_worktree_store() {
                if let Ok(worktree) = wt_store.get(worktree_id) {
                    if let Some(commit) = worktree.merge_commit.clone() {
                        deliverables.merge_commit = Some(commit);
                    }
                }
            }
        }
        task.deliverables = deliverables;

        // Explicit exemptions skip the verification gate but MUST still
        // write a durable `Skipped` verification row. Without this row, the
        // exact-task close gate treats the task as unverified on retry.
        //
        // cas-3bd4: the Skipped row now records the *actual* skip reason
        // (from `VerificationSkipReason::audit_reason`) instead of the
        // catch-all "assignee inactive or orphaned task" string.
        if skip_verification && verification_enabled {
            if let Ok(verification_store) = self.open_verification_store() {
                let needs_row = verification_store
                    .get_latest_for_task(&req.id)
                    .map(|v| {
                        !matches!(
                            v,
                            Some(ref r) if r.status == VerificationStatus::Approved
                                || r.status == VerificationStatus::Skipped
                        )
                    })
                    .unwrap_or(true);
                if needs_row {
                    if let Ok(ver_id) = verification_store.generate_id() {
                        let mut row = Verification::skipped(
                            ver_id,
                            req.id.clone(),
                            skip_reason.audit_reason(),
                        );
                        row.verification_type = if task.task_type == TaskType::Epic {
                            VerificationType::Epic
                        } else {
                            VerificationType::Task
                        };
                        row.provenance = cas_types::VerificationProvenance::System;
                        if let Ok(agent_id) = self.get_agent_id() {
                            row.agent_id = Some(agent_id);
                        }
                        if let Err(e) = cas_store::add_system_verification(&self.cas_root, &row) {
                            tracing::warn!(task_id = %req.id, error = %e, "failed to persist verification skip row");
                        }
                    }
                }
            }
        }

        // cas-6538: record an auditable decision note for the light-depth skip
        // BEFORE the close-reason note, so the bypass is permanently visible in
        // the task timeline. Persisted via the single `task_store.update(&task)`
        // below (the final write), which guarantees it survives — unlike the
        // earlier gate clone-persist paths that the final write overwrites.
        if depth_light {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let decision_note = format!("[{timestamp}] {}", light_skip_decision_note());
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if task.execution_note.as_deref() == Some("no-code") {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let reference = task.external_ref.as_deref().unwrap_or("<missing>");
            let decision_note = format!(
                "[{timestamp}] DECISION: no-code operations delivery accepted with recorded artifact/proof reference: {reference}"
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if let Some(receipt) = external_verification_receipt.as_ref() {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let decision_note = format!(
                "[{timestamp}] DECISION: supervisor {} ({}) accepted external production verification receipt {} as zero-commit delivery evidence for factory session {}. Evidence: {}",
                receipt.supervisor_name,
                receipt.supervisor_id,
                receipt.receipt_id,
                receipt.factory_session_id,
                receipt.evidence_reference,
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if supervisor_override {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let reason = req.reason.as_deref().unwrap_or_default().trim();
            let decision_note = format!(
                "[{timestamp}] DECISION: supervisor_override=true accepted. Reason: {reason}"
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
            if let Some(measurement) = waived_risk_gate.as_deref() {
                task.notes.push_str(&format!(
                    "\n\n[{timestamp}] DECISION: supervisor waived declared-risk close gate after measuring: {measurement}"
                ));
            }

        }
        if let Some(proof) = accepted_merge_queue_proof.as_deref() {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            task.notes.push_str(&format!(
                "\n\n[{timestamp}] Verified merge-queue scoped proof: {proof}"
            ));
        }

        // cas-6c50: persist the supervisor decision on the same in-memory
        // task as the final close write. The structured deliverables receipt
        // above supports machine checks; this note keeps the exceptional
        // no-merge decision human-readable in the ordinary task timeline.
        if let Some(receipt) = negative_result_receipt.as_ref() {
            let timestamp = now.format("%Y-%m-%d %H:%M");
            let decision_note = format!(
                "[{timestamp}] DECISION: supervisor {} ({}) accepted a measured negative result; the experimental delivery is intentionally not merged. Durable evidence: {}. Closed-unmerged PR/branch: {}. Rationale: {}",
                receipt.supervisor_name,
                receipt.supervisor_id,
                receipt.artifact_path,
                receipt.reference,
                receipt.rationale,
            );
            if task.notes.is_empty() {
                task.notes = decision_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, decision_note);
            }
        }

        if let Some(receipt) = task.deliverables.evidence_only.as_ref() {
            task.notes.push_str(&format!(
                "\n\n[{}] DECISION: supervisor {} ({}) accepted successful evidence-only delivery intentionally not merged. Durable evidence: {}. PR/branch: {}. Measured base: {}. Delivery: {}. Paths: {}. Rationale: {}",
                now.format("%Y-%m-%d %H:%M"), receipt.supervisor_name, receipt.supervisor_id,
                receipt.artifact_path, receipt.reference, receipt.base_sha, receipt.commit_sha,
                receipt.paths.join(", "), receipt.rationale));
        }

        // cas-49f1: apply the zero-hit search-manifest warning (computed
        // above, before the mutable shadow) directly to the in-memory task
        // so it survives the final `task_store.update(&task)` write below.
        if let Some(note) = search_manifest_warning {
            if task.notes.is_empty() {
                task.notes = note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, note);
            }
        }

        if let Some(reason) = &req.reason {
            task.close_reason = Some(reason.clone());
            let close_note = audit::closed_note(now, reason);
            if task.notes.is_empty() {
                task.notes = close_note;
            } else {
                task.notes = format!("{}\n\n{}", task.notes, close_note);
            }
        }

        // cas-eda0: Cassy's post-merge close and the worker's own close may
        // race. Serialize the terminal write per task across processes and
        // re-read under the lock: the loser reports the existing close and
        // writes, relays and notifies nothing.
        #[cfg(test)]
        lifecycle_race_hook::fire(&req.id);
        if let Err(message) = crate::qa_batch::release_close::revalidate_parent_children(&self.cas_root, &task.id) {
            return Ok(Self::tool_error(message));
        }
        let _terminal_close_lock = terminal_close_lock(&self.cas_root, &req.id);
        // gate[G-84 close-after-merge integrity]: Final-write compare-and-swap (changed while running)
        let close_refused = |change: &str| {
            let caller = crate::mcp::tools::core::guidance::caller_prefix();
            Self::tool_error(crate::gates::tag("G-84", format!(
                "CLOSE REFUSED: task {} changed while this close was running ({change}), for example a supervisor proof_scope_fix or request_changes. Nothing was closed and the newer state was kept. Reload it with `{caller}task action=show id={}`, then retry `{caller}task action=close id={}`.",
                req.id, req.id, req.id
            )))
        };
        let pending_notes = close_notes.pending(&task).to_owned();
        let mut current = task_store.get(&req.id).ok();
        let mut retried_notes = false;
        task.updated_at = loop {
            if let Some(current) = current.as_ref() {
                if current.status == TaskStatus::Closed {
                    return Ok(Self::success(already_closed_message(current)));
                }
                if let Some(change) = concurrent_close_change(&close_snapshot, &task, current) {
                    return Ok(close_refused(change));
                }
                // Keep the stored timeline verbatim, including repeated entries
                // and rewrites. The frozen suffix contains only this request's
                // unpersisted notes, so retrying cannot append them twice.
                task.notes = if pending_notes.is_empty() {
                    current.notes.clone()
                } else if current.notes.is_empty() {
                    pending_notes.clone()
                } else {
                    format!("{}\n\n{pending_notes}", current.notes)
                };
            }
            // cas-ec74: adopt the store-owned stamp for the Closed occurrence.
            // cas-c202: guard against corrections after the final re-read.
            #[cfg(test)]
            lifecycle_race_hook::fire_before_cas(&req.id);
            let written = match current.as_ref() {
                // The report proof is rechecked on the write transaction's own
                // connection, so a revocation cannot land after the check.
                Some(current) if report_gate.covered() => task_store.update_if_current_guarded(
                    &task, current,
                    &|conn: &rusqlite::Connection| report_gate
                        .recheck(conn, &close_snapshot, &task, current)
                        .map_err(|change| change.to_string()),
                ),
                Some(current) => task_store.update_if_current(&task, current),
                None if report_gate.approval().is_some() => {
                    return Ok(close_refused("its stored row could not be read"));
                }
                None => task_store.update(&task),
            };
            match written {
                Ok(stamp) => break stamp,
                Err(cas_store::StoreError::WriteGuardRefused(change)) => {
                    return Ok(close_refused(change.as_str()));
                }
                Err(cas_store::StoreError::Other(_)) if current.is_some() => {
                    let latest = task_store.get(&req.id).ok();
                    if let Some(latest) = latest.as_ref() {
                        if latest.status == TaskStatus::Closed {
                            return Ok(Self::success(already_closed_message(latest)));
                        }
                        if let Some(change) = concurrent_close_change(&close_snapshot, &task, latest) {
                            return Ok(close_refused(change));
                        }
                        if !retried_notes && only_notes_changed(current.as_ref().unwrap(), latest) {
                            retried_notes = true;
                            current = Some(latest.clone());
                            continue;
                        }
                    }
                    return Ok(close_refused("it was updated during the final write"));
                }
                Err(e) => {
                    return Err(McpError {
                        code: ErrorCode::INTERNAL_ERROR,
                        message: Cow::from(format!("Failed to update: {e}")),
                        data: None,
                    });
                }
            }
        };
        drop(_terminal_close_lock);
        // cas-b1dd: the Closed write is this request's terminal mutation.
        // Everything below is post-commit work (indexing, reminders, the
        // lifecycle outbox, dependents, leases); the dispatch may answer
        // the caller while it finishes.
        drop(_phase);
        crate::mcp::tools::service::mutation_receipt::task_disposition_committed(
            &req.id, &format!("task `{}` closed", req.id),
        );
        crate::fixy::after_task_change(&self.cas_root, &req.id);

        let epic_override_note_pending = deferred_epic_override_note.is_some();
        if let Some(note) = deferred_epic_override_note {
            append_close_decision_note_detached(task_store.clone(), task.id.clone(), note);
        }

        // Artifacts are validated under this task's configured durable root
        // before they can become receipt evidence. Index every supported text
        // artifact at the same close boundary; a search failure must never
        // roll back a completed task close, and `system reindex` can recover it.
        let artifact_config = crate::config::Config::load(&self.cas_root).ok();
        let configured_artifacts_root = artifact_config
            .as_ref()
            .and_then(|config| config.factory().artifacts_root);
        let artifacts_root = crate::config::project_factory_artifacts_root(
            &self.cas_root, &crate::config::resolved_factory_artifacts_root(configured_artifacts_root.as_deref()));
        let artifacts =
            crate::hybrid_search::artifacts::discover_task_artifacts(&artifacts_root, &task.id);
        if let Ok(search) = self.open_search_index()
            && let Err(error) = search.index_artifacts(&artifacts)
        {
            tracing::warn!(task_id = %task.id, error = %error, "close-time artifact indexing failed");
        }

        // GH #276: reminders armed while working a task carry frozen context.
        // Once the task closes, default reminders must not wake a successor
        // with obsolete draft IDs or decisions. `cross_session` is the explicit
        // opt-in to retain a reminder across this boundary; retained deliveries
        // are stamped at fire time with this task's current status and age.
        match crate::store::open_reminder_store(&self.cas_root) {
            Ok(store) => match store.cancel_pending_for_task(&req.id) {
                Ok(cancelled) if cancelled > 0 => tracing::info!(
                    task_id = %req.id,
                    cancelled,
                    "quarantined task-scoped reminders on task close"
                ),
                Ok(_) => {}
                Err(error) => tracing::error!(
                    task_id = %req.id,
                    error = %error,
                    "task closed but reminder quarantine failed"
                ),
            },
            Err(error) => tracing::error!(
                task_id = %req.id,
                error = %error,
                "task closed but reminder store could not open for quarantine"
            ),
        }

        // cas-062d / cas-17e4: durable Closed outbox push after successful close.
        {
            let actor = self
                .get_agent_id()
                .ok()
                .and_then(|id| {
                    self.open_agent_store()
                        .ok()
                        .and_then(|s| s.get(&id).ok())
                        .map(|a| a.name)
                })
                .unwrap_or_else(|| "unknown".into());
            let occurrence = super::supervisor_push::occurrence_from_updated_at(task.updated_at);
            if let Err(e) = self.push_task_lifecycle(
                &req.id,
                &task.title,
                old_status_for_lifecycle,
                TaskStatus::Closed,
                &actor,
                req.reason.as_deref(),
                super::supervisor_push::LifecycleTransition::Closed,
                &occurrence,
            ) {
                let key = super::supervisor_push::transition_key(
                    &req.id,
                    old_status_for_lifecycle,
                    TaskStatus::Closed,
                    std::env::var("CAS_FACTORY_SESSION").ok().as_deref(),
                    super::supervisor_push::LifecycleTransition::Closed,
                    &occurrence,
                );
                // gate[G-85 close-after-merge integrity]: Closed lifecycle outbox push failure
                return Err(Self::error(
                    ErrorCode::INTERNAL_ERROR,
                    crate::gates::tag("G-85", super::supervisor_push::lifecycle_push_failure_message(
                        &req.id,
                        TaskStatus::Closed,
                        super::supervisor_push::LifecycleTransition::Closed,
                        &key,
                        &e,
                    )),
                ));
            }

            crate::quality_ledger::task_closed(
                &self.cas_root,
                &req.id,
                Some(&actor),
                req.supervisor_override.unwrap_or(false),
                req.reason.as_deref(),
            );

            let _ = crate::hooks::handlers::session_hygiene::append_factory_session_event(
                &self.cas_root,
                "task_closed",
                &[
                    ("task_id", &req.id),
                    ("title", &task.title),
                    ("actor", &actor),
                    ("reason", req.reason.as_deref().unwrap_or("")),
                ],
            );
        }

        // Auto-unblock tasks that were blocked solely by this task.
        // This keeps dependency state and task status synchronized.
        let mut auto_unblocked_tasks: Vec<String> = Vec::new();
        let mut held_blocked_tasks: Vec<String> = Vec::new();
        if let Ok(dependents) = task_store.get_dependents(&req.id) {
            for dep in dependents
                .iter()
                .filter(|dep| dep.dep_type == DependencyType::Blocks)
            {
                if let Ok(mut dependent_task) = task_store.get(&dep.from_id) {
                    if dependent_task.status != TaskStatus::Blocked {
                        continue;
                    }
                    let local_blockers_cleared = task_store
                        .get_blockers(&dependent_task.id)
                        .map(|blockers| blockers.is_empty())
                        .unwrap_or(false);
                    // A task may be locally clear but still wait on an
                    // unresolved cloud-owned dependency. Never auto-unblock
                    // until both blocker domains agree; a storage failure is
                    // fail-closed here.
                    let external_blockers_cleared =
                        cas_store::ExternalTaskDependencyStore::open(&self.cas_root)
                            .and_then(|store| store.list_blocking_for_task(&dependent_task.id))
                            .map(|blockers| blockers.is_empty())
                            .unwrap_or(false);
                    if !(local_blockers_cleared && external_blockers_cleared) {
                        continue;
                    }
                    let hold = match super::super::block_hold::read(
                        task_store.as_ref(),
                        &dependent_task.id,
                    ) {
                        Ok(hold) => hold,
                        Err(error) => {
                            tracing::warn!(
                                task_id = %dependent_task.id,
                                error = %error,
                                "dependency blockers closed but structured hold state could not be read"
                            );
                            held_blocked_tasks.push(format!(
                                "{} — structured hold state could not be read",
                                dependent_task.id
                            ));
                            continue;
                        }
                    };
                    if let Some(hold) = hold {
                        let task_id = dependent_task.id.clone();
                        super::super::block_hold::record_auto_unblock_skipped(
                            &mut dependent_task,
                            &hold.reason,
                        );
                        if let Err(error) = task_store.update(&dependent_task) {
                            tracing::warn!(
                                task_id = %task_id,
                                error = %error,
                                "dependency blockers closed but the auto-unblock audit note could not be persisted"
                            );
                        }
                        held_blocked_tasks.push(format!("{task_id} — {}", hold.reason));
                        continue;
                    }
                    dependent_task.status = TaskStatus::Open;
                    dependent_task.updated_at = chrono::Utc::now();
                    let timestamp = dependent_task.updated_at.format("%Y-%m-%d %H:%M");
                    let unblock_note = format!(
                        "[{}] Auto-unblocked: all blockers closed (latest: {}).",
                        timestamp, req.id
                    );
                    if dependent_task.notes.is_empty() {
                        dependent_task.notes = unblock_note;
                    } else {
                        dependent_task.notes =
                            format!("{}\n\n{}", dependent_task.notes, unblock_note);
                    }
                    if let Ok(persisted_at) = task_store.update(&dependent_task) {
                        let dep_id = dependent_task.id.clone();
                        let occurrence =
                            super::supervisor_push::occurrence_from_updated_at(persisted_at);
                        // GH #673: an auto-unblock wakes the idle PTY worker, whose
                        // message delivery is the turn trigger.
                        match super::supervisor_push::queue_auto_unblock_worker_wake(
                            &self.cas_root,
                            &dependent_task,
                            &req.id,
                            &occurrence,
                        ) {
                            Ok(super::supervisor_push::AutoUnblockWakeResult::Queued {
                                worker_name,
                                prompt_id,
                                ..
                            }) => tracing::info!(
                                task_id = %dep_id,
                                worker = %worker_name,
                                prompt_id,
                                blocker = %req.id,
                                "cas-673: queued synthetic auto-unblock wake for worker"
                            ),
                            Ok(super::supervisor_push::AutoUnblockWakeResult::Skipped {
                                reason,
                            }) => tracing::debug!(
                                task_id = %dep_id,
                                blocker = %req.id,
                                %reason,
                                "cas-673: skipped synthetic auto-unblock wake"
                            ),
                            Err(error) => tracing::warn!(
                                task_id = %dep_id,
                                blocker = %req.id,
                                %error,
                                "cas-673: synthetic auto-unblock wake failed after auto-unblock"
                            ),
                        }
                        auto_unblocked_tasks.push(dep_id);
                    }
                }
            }
        }

        // Track epic completion with subtask count and duration
        if task.task_type == TaskType::Epic {
            let subtasks = task_store.get_subtasks(&req.id).unwrap_or_default();
            let duration_mins = task
                .closed_at
                .zip(Some(task.created_at))
                .map(|(closed, created)| (closed - created).num_minutes().max(0) as u64)
                .unwrap_or(0);
            crate::telemetry::track_epic_completed(subtasks.len(), duration_mins);
        }

        // Release any lease on this task (regardless of who owns it)
        let lease_msg = if let Ok(agent_store) = self.open_agent_store() {
            match agent_store.release_lease_for_task(&req.id, "Task closed") {
                Ok(true) => " (lease released)",
                Ok(false) => "",
                Err(_) => "",
            }
        } else {
            ""
        };
        // cas-5f28: a closed task's Cassy Cloud claim is released too
        // (cas-978d: off the caller).
        crate::cloud::peer_claims::release_task_claim_in_background(&self.cas_root, &req.id);
        // cas-8dbe: so are the file leases taken for it while editing.
        crate::cloud::file_leases::release_for_task(&self.cas_root, &req.id);

        self.retire_delivered_worker_cache(&task);

        crate::factory_review_scratch::reclaim_task_targets(&self.cas_root, &req.id).await;

        // Report the exemption actually applied, separately from implementer state.
        let verification_note = if skip_verification {
            skip_reason.response_suffix(verification_enabled)
        } else if !verification_enabled {
            String::new()
        } else if depth_light {
            " (verification not required — light-depth policy)".into()
        } else if tier_skips_verifier {
            " (verification not required — measured Tier 0 docs/tests delivery)".into()
        } else if rapid_unsampled {
            " (verification deferred — recorded rapid-response sampling policy)".into()
        } else if shipped_timeout_waiver.is_some() {
            " (verification waived — recorded shipped-timeout recovery)".into()
        } else {
            VerificationSkipReason::None.response_suffix(verification_enabled)
        };
        let verification_note = format!("{verification_note}{}", assignee_state.assignee_suffix());

        // Note about worktree status (merge already handled by worktree-merger agent)
        let worktree_msg = if let Some(worktree_id) = &task.worktree_id {
            if let Ok(wt_store) = self.open_worktree_store() {
                if let Ok(worktree) = wt_store.get(worktree_id) {
                    if worktree.removed_at.is_some() {
                        // A removal timestamp is historical state, not proof of a merge.
                        format!("\n🌳 Worktree removal recorded (branch: {}; recorded status: {})", worktree.branch, worktree.status)
                    } else {
                        // No removal timestamp does not prove the path still exists.
                        format!("\n⚠️ Worktree removal not recorded (path: {})", worktree.path.display())
                    }
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        // Check if this task is a subtask of an epic, and if all siblings are now closed
        let epic_close_msg = {
            // Get dependencies of this task to find its parent
            let deps = task_store.get_dependencies(&req.id).unwrap_or_default();
            let parent_dep = deps
                .iter()
                .find(|d| d.dep_type == cas_types::DependencyType::ParentChild);

            if let Some(dep) = parent_dep {
                // Get the parent task
                if let Ok(parent) = task_store.get(&dep.to_id) {
                    // Check if parent is an Epic
                    if parent.task_type == cas_types::TaskType::Epic
                        && parent.status != TaskStatus::Closed
                    {
                        // Get all subtasks of this epic
                        let subtasks = task_store.get_subtasks(&parent.id).unwrap_or_default();

                        // Check if all subtasks are now closed
                        let all_closed = subtasks.iter().all(Task::is_terminal);

                        if all_closed && !subtasks.is_empty() {
                            // In factory mode, workers shouldn't close epics - supervisor handles that
                            let is_factory_worker = std::env::var("CAS_AGENT_ROLE")
                                .map(|r| r.to_lowercase() == "worker")
                                .unwrap_or(false);

                            if is_factory_worker && !crate::release_reconcile::active() {
                                // Send real notification to supervisor via daemon event
                                if let Ok(agent_id) = self.get_agent_id() {
                                    let event = crate::mcp::socket::DaemonEvent::WorkerActivity {
                                        session_id: agent_id,
                                        event_type: "epic_subtasks_complete".to_string(),
                                        description: format!(
                                            "All subtasks of epic '{}' ({}) are complete — ready to close",
                                            parent.title, parent.id
                                        ),
                                        entity_id: Some(parent.id.clone()),
                                    };
                                    let _ = crate::mcp::socket::send_event(&self.cas_root, &event);
                                }

                                format!(
                                    "\n\n🎉 All subtasks of epic '{}' ({}) are now complete!\n\
                                     → The supervisor has been notified to close the epic.",
                                    parent.title, parent.id
                                )
                            } else {
                                format!(
                                    "\n\n🎉 All subtasks of epic '{}' ({}) are now complete!\n\
                                     → Consider closing the epic with: {tool_prefix}task action=close id={}",
                                    parent.title,
                                    parent.id,
                                    parent.id,
                                    tool_prefix =
                                        crate::mcp::tools::core::guidance::caller_prefix()
                                )
                            }
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        };

        // Check if commit nudge is enabled
        let commit_nudge = self.load_config().tasks().commit_nudge_on_close;
        let commit_nudge_msg =
            if commit_nudge && worktree_msg.is_empty() && epic_close_msg.is_empty() {
                "\n\n💡 Consider committing your changes for this completed task."
            } else {
                ""
            };

        let mut auto_unblock_msg = if auto_unblocked_tasks.is_empty() {
            String::new()
        } else {
            format!(
                "\n\n🔓 Auto-unblocked task(s): {}",
                auto_unblocked_tasks.join(", ")
            )
        };
        if !held_blocked_tasks.is_empty() {
            auto_unblock_msg.push_str(&format!(
                "\n\n⏸ Kept blocked after dependency closure: {}",
                held_blocked_tasks.join("; ")
            ));
        }

        let diff_stat_msg = if let Some(worker_wt) = worker_worktree_path.as_ref() {
            render_close_diff_stat(
                worker_wt,
                &resolved_parent_branch,
                commit_receipt_window.as_ref(),
                delivery_receipt.or(branch_head.as_deref()),
            )
        } else {
            String::new()
        };

        let mut receipt = format_close_success_message(
            &req.id,
            &task.title,
            &verification_note,
            lease_msg,
            &worktree_msg,
            &diff_stat_msg,
            &epic_close_msg,
            commit_nudge_msg,
            &auto_unblock_msg,
        );
        if epic_override_note_pending {
            receipt.push_str(
                "\n\nReceipt: epic close committed. The full stranded-branch override narrative is queued as a durable decision note.",
            );
        }
        if task.task_type == TaskType::Epic {
            let summary = registry_upkeep::epic_escape_summary(task_store.as_ref(), &task);
            append_close_decision_note(task_store.as_ref(), &mut task, &summary);
            receipt.push_str(&format!("\n\n{summary}"));
        }
        receipt.push_str(&epic_issue_warning);
        if !spec_acceptance_warning.is_empty() {
            receipt.push_str(&format!("\n\n{spec_acceptance_warning}"));
        }
        let routine_close = task.task_type != TaskType::Epic
            && auto_unblocked_tasks.is_empty()
            && held_blocked_tasks.is_empty()
            && epic_close_msg.is_empty()
            && epic_issue_warning.is_empty();
        if routine_close {
            let delivery = task
                .deliverables
                .merge_commit
                .as_deref()
                .or(delivery_receipt)
                .unwrap_or("none");
            let mut summary = format!(
                "Closed task: {}; delivery {delivery}; target {resolved_parent_branch}; next: none.",
                task.id,
            );
            for note in [verification_note.trim(), worktree_msg.trim()] {
                if !note.is_empty() {
                    summary.push('\n');
                    summary.push_str(note);
                }
            }
            if let Ok(compact) = gate_text::compact_receipt(
                &self.cas_root,
                configured_artifacts_root.as_deref(),
                &task.id,
                "close",
                &summary,
                &format!("{receipt}\n\n{}", registry_upkeep_notices.join("\n")),
            ) {
                receipt = compact;
            }
        } else {
            receipt = gate_text::upkeep_receipt(&self.cas_root,
                configured_artifacts_root.as_deref(), &task.id, "close", receipt, &registry_upkeep_notices);
        }
        if epic_override_note_pending { accepted_override_codes.push("G-125"); }
        for code in accepted_override_codes.into_iter().chain(close_notes.override_codes.iter().copied())
            .chain(crate::gates::override_codes_in(&registry_upkeep_notices.join("\n")))
        {
            receipt = crate::gates::override_tag(code, receipt);
        }
        Ok(Self::success(receipt))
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
            .and_then(crate::mcp::tools::core::task::caller_note_marker_rejection)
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
                    crate::mcp::tools::core::guidance::caller_prefix(),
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

#[cfg(test)]
mod merge_state_gate_tests;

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

#[cfg(test)]
#[path = "close_ops/recovery_delivery_tests.rs"]
mod recovery_delivery_tests;

#[cfg(test)]
#[path = "close_ops/no_code_close_tests.rs"]
mod no_code_close_tests;
#[cfg(test)]
#[path = "close_ops/blast_radius_park_tests.rs"]
mod blast_radius_park_tests;
#[cfg(test)]
#[path = "close_ops/dead_code_tests.rs"]
mod dead_code_tests;
#[cfg(test)]
#[path = "close_ops/g61_family_close_tests.rs"]
mod g61_family_close_tests;

#[cfg(test)]
#[path = "close_ops/merge_only_delivery_tests.rs"]
mod merge_only_delivery_tests;
