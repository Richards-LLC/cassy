//! Application services the workflow modules call back into.
//!
//! The `cas` application owns MCP handlers, hooks, the factory UI and the
//! CLI, which all depend on this crate. It installs one [`WorkflowHost`] when
//! its library loads; each workflow module reaches those services through
//! [`Application`], which dereferences to the installed host.
//!
//! A unit test here has no `cas` application. A path that reaches the host
//! panics; test it from `cas-cli/src/workflow_app_tests` instead.

use crate::start_advice::StaffingGates;
use std::sync::OnceLock;

/// Every hook the workflow modules call, one supertrait per module.
pub trait WorkflowHost:
    Send
    + Sync
    + crate::account_registry::AccountWorkflowHooks
    + crate::accounts::FinalRootCleanupHooks
    + crate::backlog_hygiene::TaskWorkflowHooks
    + crate::cloud::CloudWorkflowHooks
    + crate::deterministic_red::CiWorkflowHooks
    + crate::factory_binary_skew::BinarySkewHooks
    + crate::factory_build_routing::BuildRoutingHooks
    + crate::factory_capacity_wait::FactoryCapacityHooks
    + crate::factory_ci_retry::CiRetryHooks
    + crate::factory_delivery_wake::DeliveryWakeHooks
    + crate::factory_review_scratch::ReviewScratchHooks
    + crate::factory_session_scope::SessionScopeHooks
    + crate::factory_target_cache::TargetCacheHooks
    + crate::factory_worker_check::WorkerCheckHooks
    + crate::finding_triage::FindingTriageHooks
    + crate::github_issue_attach::IssueAttachmentHooks
    + crate::qa_batch::integration::DeliveryEvidence
    + crate::qa_batch::integration::ReviewEvidence
    + crate::qa_impact::io::ImpactHooks
    + crate::qa_walk_progress::WalkHooks
    + crate::quality_ledger::QualityHooks
    + crate::release_reconcile::ReleaseHooks
    + crate::state_snapshot::host::SnapshotHooks
    + crate::supervisor_auto_clear::AutoClearHooks
    + crate::supervisor_continuity::ContinuityHooks
    + crate::supervisor_notices::NoticeHooks
    + crate::worker_lifecycle::WorkerHooks
    + crate::worker_task_queue::QueueHooks
{
    /// Authenticate the MCP request core or the core built for a CLI receipt.
    fn supervisor_context<'a>(
        &self,
        core: &'a dyn std::any::Any,
    ) -> Option<(&'a std::path::Path, String)>;
}

/// The installed application. Each module's `Application` is this handle;
/// method calls on it reach the host's hooks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Application;

impl std::ops::Deref for Application {
    type Target = dyn WorkflowHost;

    #[track_caller]
    fn deref(&self) -> &Self::Target {
        host()
    }
}

static HOST: OnceLock<(&'static dyn WorkflowHost, &'static StaffingGates)> = OnceLock::new();

/// Install the application's host. The first install wins.
pub fn install(host: &'static dyn WorkflowHost, gates: &'static StaffingGates) {
    let _ = HOST.set((host, gates));
}

pub(crate) fn staffing_gates() -> &'static StaffingGates {
    HOST.get().expect("cas-workflow host not installed").1
}

/// The installed host, if the `cas` application has registered one.
/// Returns `None` in standalone `cas_workflow` unit tests.
pub(crate) fn try_host() -> Option<&'static dyn WorkflowHost> {
    HOST.get().map(|(host, _)| *host)
}

/// The installed host.
///
/// # Panics
///
/// When no host is installed: a `cas_workflow` unit test reached an
/// application service.
#[track_caller]
pub fn host() -> &'static dyn WorkflowHost {
    match try_host() {
        Some(host) => host,
        None => panic!(
            "cas-workflow host not installed; call cas_workflow::host::install first \
             (a unit test that reaches it belongs in cas-cli/src/workflow_app_tests)"
        ),
    }
}
