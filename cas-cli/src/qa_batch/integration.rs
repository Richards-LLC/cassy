//! Cassy task lifecycle and merge workflow dependencies used by batch QA.

#[cfg(test)]
pub(in crate::qa_batch) use crate::mcp::tools::core::task::lifecycle::close_ops::lifecycle_race_hook;
pub(in crate::qa_batch) use crate::mcp::tools::core::task::lifecycle::{
    close_ops::{resolve_task_commit_receipt_window, task_attribution, task_commit_identity},
    merge_close::CassyMergeClose,
    report_proof::read_report_verdict,
    review_tier::{FORCE_VERIFIER_LABEL, VerificationTier, tier_for_delivery},
};
pub(in crate::qa_batch) use crate::mcp::tools::core::task::{
    repo_context::resolve_default_branch, task_owned_by_project,
};
pub(in crate::qa_batch) use crate::mcp::tools::core::workflow::{
    delivery_tip_ci_conclusion,
    premerge_verification::{
        CANDIDATE_COMMIT_PREFIX, cycle::approved as approved_dispatch, prepared_merge_tree,
        regenerated_merge_tree,
    },
};
