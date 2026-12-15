//! Lifecycle audit writers with the CLI's merge recovery instructions.
use super::lifecycle::close_ops::gate_text::PARK_SIGNAL;
use cas_project::task_audit;
pub(crate) use cas_project::task_audit::{
    CANCELLED, CLOSED, MERGE_RECOVERY, PARKED, PARKED_STATE, PROOF_SCOPE_FIX, PROOF_SCOPE_FIX_AT,
    REOPENED, RESET, REVIEW_SCOPE_RESET, UNBLOCKED, cancel_note, closed_note, parked_note,
    proof_scope_fix_note, reopen_note, reset_note,
};
use cas_types::DeliveryMode;
use chrono::{DateTime, Utc};

pub(crate) fn merge_recovery_guidance(mode: DeliveryMode) -> String {
    task_audit::merge_recovery_guidance_with_park_signal(mode, PARK_SIGNAL)
}

pub(crate) fn merge_recovery_note(at: DateTime<Utc>, branch: &str, mode: DeliveryMode) -> String {
    task_audit::merge_recovery_note_with_park_signal(at, branch, mode, PARK_SIGNAL)
}
