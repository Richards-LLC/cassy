use crate::factory_isolation::{DeferredWorkerCleanup, worker_cleanup_staging_lock};
use crate::factory::app::services;
use crate::store::{open_agent_store, open_task_store_cached};
use crate::factory::app::imports::*;
use crate::worktree::{RemoveOutcome, RescuedWork};

mod shutdown;
mod spawn;
mod spawn_base;
mod task_assignments;

pub use shutdown::{CrashCleanup, CrashCleanupOutcome, crash_cleanup_io};
pub use shutdown::{ShutdownReport, WORKER_CLEANUP_DEADLINE, WORKER_CLEANUP_WARN_AFTER, WorkerCleanupJob};
pub use spawn::{load_spawn_name_registry, spawn_provision_receipt, target_seed_receipt};
pub use spawn_base::{
    SpawnBaseSource, TaskBase, base_diverges_from_focus, preflight_spawn_base, resolve_spawn_base,
    resolve_spawn_worktree_repo, settle_pinned_target, spawn_base_provenance_notice,
    spawn_worktree_repo_root, task_epic_base,
};
#[cfg(any(test, feature = "test-support"))]
pub use task_assignments::{assign_task_to_new_worker, settle_retired_worker_bindings};
pub(crate) use task_assignments::classify_shutdown_tasks;
pub use task_assignments::{
    INTERRUPTED_HOLD_WHO, Interruption, RetiredWorkerSettlement, StartupHandoff, WorkerRetirement,
    assign_task_to_new_worker_with_review, enqueue_context_resume_brief,
    enqueue_recycle_resume_brief, held_by_worker, recycle_resume_brief, registered_worker_ids,
    release_preassign_if_bound, release_worker_task_bindings, settle_interrupted_worker_tasks,
    settle_retired_worker_bindings_reporting, settle_worker_task_bindings_detailed,
    startup_handoff,
};

#[cfg(any(test, feature = "test-support"))]
use shutdown::{worker_has_open_tasks, worker_registry_rows_for_shutdown};
#[cfg(any(test, feature = "test-support"))]
use spawn::{cleanup_cancelled_spawn_worktree_with_manager, validate_live_spawn_repo_root};
#[cfg(any(test, feature = "test-support"))]
use task_assignments::append_recycle_received_messages;

#[cfg(any(test, feature = "test-support"))]
pub(super) use spawn::resolve_live_worker_harness;

/// cas-7587 (GH #122): the epic branch a pre-assigned task belongs to,
/// resolved from the task store at spawn time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEpicBase {
    /// The task the spawn was requested for (`spawn_workers task_id=...`).
    pub task_id: String,
    /// The epic that owns that task (or the task itself when it *is* an epic).
    pub epic_id: String,
    /// Branch recorded on that epic. An empty value means the epic has no
    /// recorded branch authority; callers must not derive one from its title.
    pub branch: String,
    /// Whether `branch` currently resolves to a commit in the repository.
    pub branch_exists: bool,
    /// Retained for receipt compatibility with older task snapshots. Fresh
    /// resolution never synthesizes a title slug, so this is always false.
    pub branch_is_title_slug_fallback: bool,
    /// The WorkTarget explicitly declared by the task or its owning epic.
    /// It is delivery authority for both worker spawn and worktree merge.
    pub work_target: Option<SpawnWorkTarget>,
}

/// The concrete delivery branch a `spawn_workers task_id=...` request must
/// check out. This carries the owner so the receipt can say whether the task
/// itself or its parent epic provided the authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnWorkTarget {
    pub task_id: String,
    /// Portable selector for the repository whose target branch owns this
    /// spawn. A task's store remains in the factory session repository, but
    /// the worker's Git worktree may live in this sibling checkout.
    pub repo_selector: String,
    pub target_branch: String,
    pub owner: WorkTargetOwner,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkTargetOwner {
    Task,
    Epic { epic_id: String },
}

#[derive(Default)]
pub struct SettledBindings {
    pub held: usize,
    pub released: usize,
    pub released_ids: Vec<String>,
    pub preserved_deliveries: Vec<String>,
}

fn bool_prop(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

impl FactoryApp {
    /// Get the current epic state
    pub fn epic_state(&self) -> &EpicState {
        &self.epic_state
    }

    /// Handle epic state transitions based on detected events
    ///
    /// Returns true if state changed (for branch management).
    pub fn handle_epic_events(&mut self, events: &[DirectorEvent]) -> Vec<EpicStateChange> {
        let mut changes = Vec::new();

        for event in events {
            match event {
                DirectorEvent::EpicStarted {
                    epic_id,
                    epic_title,
                } => {
                    let source = self.source_for_detected_epic_started(epic_id);
                    if !self.can_adopt_detected_epic_started(epic_id, source) {
                        continue;
                    }
                    let previous = self.set_active_epic(epic_id, epic_title, source);

                    changes.push(EpicStateChange::Started {
                        epic_id: epic_id.clone(),
                        epic_title: epic_title.clone(),
                        previous_state: previous,
                    });
                }

                DirectorEvent::EpicCompleted { epic_id } => {
                    // Check if this is our current epic
                    if self.epic_state.epic_id() == Some(epic_id) {
                        let title = self
                            .epic_state
                            .epic_title()
                            .unwrap_or("Unknown")
                            .to_string();

                        // Transition to Completing state
                        self.epic_state = EpicState::Completing {
                            epic_id: epic_id.clone(),
                            epic_title: title.clone(),
                        };
                        self.current_epic_id = None;
                        self.current_epic_source = None;
                        self.clear_persisted_current_epic_id();

                        changes.push(EpicStateChange::Completed {
                            epic_id: epic_id.clone(),
                            epic_title: title,
                        });
                    }
                }

                _ => {}
            }
        }

        changes
    }

    /// Reset epic state to idle (after merge completes)
    pub fn reset_epic_state(&mut self) {
        self.epic_state = EpicState::Idle;
        self.current_epic_id = None;
        self.current_epic_source = None;
        self.clear_persisted_current_epic_id();
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "epic_spawn_readiness_tests.rs"]
pub mod spawn_readiness_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod spawn_base_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod tests;
