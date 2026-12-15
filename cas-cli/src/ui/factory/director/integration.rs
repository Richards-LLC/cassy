//! Single adapter for cas-cli policy until the Wave 6 cas-factory-runtime
//! extraction. The director shares transcript checks with is-wedged,
//! liveness with worker_status and delivery validation with task close.

use std::path::Path;

use crate::{
    cli,
    mcp::tools::{
        core::task::lifecycle::merge_close,
        service::{factory_ops, worker_liveness},
    },
};

pub(super) use cli::factory::wedged::{
    BackgroundProcessState, TRANSCRIPT_FRESH_WINDOW, activity_fresh_window, resolve_worker,
    transcript_has_in_flight_tool_call, transcript_mtime_age,
};
pub(super) use factory_ops::{worker_liveness_for_agent, worker_stall_evidence};
pub(super) use worker_liveness::child_progress;
pub(crate) use worker_liveness::{Liveness, Observation};

#[cfg(test)]
pub(super) use cli::{
    director_integration_tests::{
        assert_codex_rollout, for_each_terminal_notice, route_qa_rejection,
    },
    factory::wedged::{CODEX_TRANSCRIPT_FRESH_WINDOW, GROK_TRANSCRIPT_FRESH_WINDOW},
};

/// Before park, a CI signal must prove both publication and task ownership.
pub(super) fn is_pushed_task_delivery(
    repo: &Path,
    task: &cas_types::Task,
    branch: &str,
    tip: &str,
) -> bool {
    merge_close::pushed_delivery_tip(repo, task, branch, tip).is_ok()
        && merge_close::delivery_tip_belongs_to_task(repo, task, branch, tip)
}
