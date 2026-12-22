use crate::factory::daemon::imports::*;
#[cfg(any(test, feature = "test-support"))]
use message_attention::MessageAttention;

mod commander;
mod delivery_attention;
mod delivery_probes;
mod delivery_receipts;
mod delivery_wakes;
mod event_dispatch;
mod prompt_queue;
mod queue_selection;
mod reminders;
mod shutdown;
mod spawn_queue;
mod spawn_verification;
mod worker_relays;

pub use cas_notices::provenance::SUPERVISOR_STARTUP_SOURCE;
pub use cas_notices::timing::{
    URGENT_TOOL_CALL_DETAIL, URGENT_TOOL_CALL_HOLD, delivery_stalled_threshold_before_abandonment,
};
pub use commander::{OperatorReplyRead, OperatorReplyRetry};
pub(super) use commander::commander_history_send;
pub use delivery_attention::{
    RelayOperatorAlert,
    TEAMS_POINTER_FALLBACK_AFTER_SECS,
    TEAMS_POINTER_FALLBACK_WINDOW_SECS,
    delivery_stalled_notice,
    teams_body_fallback_text,
};
pub(super) use delivery_attention::{
    IDLE_UNACKED_RELAY_AFTER,
    RELAY_OPERATOR_ESCALATION_AFTER_SECS,
    idle_unacked_relay_due,
    record_undelivered_relay_alerts,
    still_undelivered_relays,
    undelivered_relay_operator_alert,
    undelivered_supervisor_relay_candidates,
};
pub use delivery_probes::{
    DELIVERY_WATCHDOG_NUDGE,
    InboxDeferredWrite,
    LEGACY_DELIVERY_WATCHDOG_NUDGE,
    NormalDeliveryProbe,
    NormalDeliveryTurnEvidence,
    RecipientActivity,
    UrgentWakeProbe,
};
pub(super) use delivery_probes::{
    CLAUDE_STARTUP_TURN_TIMEOUT,
    DeferredInboxOutcome,
    NORMAL_DELIVERY_MAX_NUDGES,
    NormalDeliveryProbeAction,
    SUPERVISOR_RESTART_REQUESTS,
    UrgentProbeAction,
    UrgentWakeOutcome,
    classify_normal_delivery_turn,
    classify_urgent_wake,
    deferred_inbox_drain_phase,
    deferred_inbox_outcome,
    deferred_inbox_reaction_consumes,
    normal_delivery_evidence_phrase,
    normal_delivery_probe_action,
    normal_delivery_probe_due,
    normal_delivery_watchdog_flag_detail,
    normal_delivery_watchdog_nudge_record,
    urgent_probe_action,
    urgent_wake_is_unresolved,
};
pub use delivery_receipts::{gate_decline_activity, injection_status_reached_transport};
pub(super) use delivery_receipts::injection_event_status;
pub use delivery_wakes::{
    PaneWakeState,
    SILENCE_FOR_ACTIVE_RECIPIENT_WAKE,
    SupervisorWakeClass,
    ToolCallEvidence,
    WakeDecision,
    WakeOutcome,
    WakeSender,
    WorkerWaitState,
};
pub use delivery_wakes::{
    COMMANDER_PANE_HOLD,
    COMPOSER_HOLD_DETAIL,
};
pub(super) use delivery_wakes::{
    BUSY_RECIPIENT_RECHECK_INTERVAL,
    CLAUDE_ACTIVE_TRANSCRIPT_WINDOW,
    CLAUDE_FIRST_PROMPT_GRACE,
    CLAUDE_REDELIVERY_BASE_INTERVAL,
    CLAUDE_REDELIVERY_MAX_ATTEMPTS,
    CLAUDE_TURN_END_WAIT_MAX,
    ClaudeRedelivery,
    DECLINED_WAKE_RECHECK_BASE,
    DECLINED_WAKE_RECHECK_MAX,
    LIFECYCLE_MAX_RENUDGE_ATTEMPTS,
    LifecycleRedelivery,
    RecipientWakeEvidence,
    TurnAwareRetry,
    URGENT_TOOL_CALL_NOTICE,
    URGENT_TOOL_CALL_RECHECK,
    UrgentToolCallHold,
    claude_redelivery_decision_after_turn,
    claude_turn_aware_retry,
    claude_turn_aware_retry_with_evidence,
    declined_wake_recheck,
    lifecycle_redelivery_decision,
    row_needs_renudge_cadence,
    self_addressed_reminder,
    wake_retry_due_to_turn_end,
    wake_starved_needs_supervisor,
};
pub use event_dispatch::{
    DeferredWorkerDeath,
    FoldedGroupStep,
    GivenUpDeath,
    ObservedWorkerExit,
    clean_death_tail,
    closed_death_group,
    closed_death_groups,
    death_group_key,
    folded_group_step,
    record_worker_death_io,
    relay_death_group_io,
    worker_crash_cleanup_key,
    worker_death_record_key,
};
pub(super) use event_dispatch::{
    CRASH_CLEANUP_MAX_ATTEMPTS,
    DEATH_SWEEP_GIVE_UP_REPORT_WINDOW,
    UNSTAMPED_WORKER_DEATH_MAX_AGE,
    WORKER_DEATH_CORRELATION_WINDOW,
};
use queue_selection::worker_recipient_shut_down;
pub use queue_selection::{
    LifecycleTaskRead,
    QUEUE_SELECT_REPLIES_HOP,
    QUEUE_SELECT_ROWS_HOP,
    RowFacts,
    StallNudgeRead,
    read_row_facts,
    run_queue_select,
};
pub use reminders::{ReminderTriggerContext, fire_reminder, reminder_matches_factory_session};
pub(super) use reminders::ci_completed_candidates;
pub(super) use spawn_queue::{
    SPAWN_QUEUE_ORPHAN_AGE_SECS,
    SPAWN_QUEUE_STALL_AGE_SECS,
    spawn_request_orphaned,
    stalled_spawn_requests,
};
pub use spawn_verification::{
    enqueue_spawn_warning_notice,
    latest_spawn_brief,
    report_provision_failure,
    spawn_brief_note,
    worker_spawn_prompt,
};
pub(super) use spawn_verification::{append_spawn_audit, backfill_closed_rapid_response_windows};
#[cfg(any(test, feature = "test-support"))]
use commander::commander_history_turns;
#[cfg(any(test, feature = "test-support"))]
use delivery_attention::{
    PROMPT_POISON_SWEEP_INTERVAL,
    prompt_poison_sweep_due,
    prompt_poison_sweep_targets,
    registered_prompt_sweep_agents,
};
#[cfg(any(test, feature = "test-support"))]
pub(super) use delivery_attention::escalate_undelivered_supervisor_relays;
#[cfg(any(test, feature = "test-support"))]
use delivery_probes::{
    INBOX_DRAIN_TURN_WINDOW,
    NORMAL_DELIVERY_OBSERVE_WINDOW,
    URGENT_WAKE_OBSERVE_WINDOW,
    normal_delivery_probe_targets_worker,
};
#[cfg(any(test, feature = "test-support"))]
use delivery_wakes::{
    LIFECYCLE_RENUDGE_INTERVAL,
    MAX_CONSECUTIVE_WAKE_GATE_DECLINES,
    SILENCE_FOR_IDLE_RECIPIENT_WAKE,
    is_exact_agent_name_match,
};
#[cfg(any(test, feature = "test-support"))]
pub(super) use delivery_wakes::claude_redelivery_decision;
#[cfg(any(test, feature = "test-support"))]
use event_dispatch::{
    WORKER_DEATH_TAIL_MAX_CHARS,
    supervisor_exit_reason,
    take_unverified_spawn_on_exit,
    timeout_pane_tail,
    worker_exit_cause,
    worker_exit_info,
};
#[cfg(any(test, feature = "test-support"))]
use reminders::{
    ReminderScanInput,
    cancel_task_reminder,
    matches_event_filter,
    run_reminder_scan,
};
#[cfg(any(test, feature = "test-support"))]
use shutdown::{
    cancel_targeted_in_flight_spawn,
    enqueue_spawn_cancelled_notice,
    record_shutdown_outcome,
    shutdown_targets,
    spawn_predates_shutdown,
    take_spawn_cancellation,
};
#[cfg(any(test, feature = "test-support"))]
use spawn_queue::{
    describe_pending_spawn,
    spawn_provisioning_timed_out,
    spawn_queue_reset_report,
    take_next_pending_spawn,
};
#[cfg(any(test, feature = "test-support"))]
use spawn_verification::{
    append_spawn_audit_line,
    boot_hook_review_detail,
    boot_model_error_detail,
    codex_project_entry_missing,
    deliver_worker_task_brief,
    enqueue_preassign_failure_lifecycle_relay,
    enqueue_spawn_outcome_notice,
    ensure_worker_preassignment,
    preassign_failure_reason,
    registration_timeout_detail,
    report_spawn_warnings,
};

#[path = "message_attention.rs"]
pub mod message_attention;

/// Test-only application entry points shared by the daemon's nested test modules.
#[cfg(any(test, feature = "test-support"))]
pub mod subdir_test_hooks {
    use cas_core::hooks::types::{HookInput, HookOutput, MachinePromptProvenance};
    use cas_store::{ObservationStatus, PromptQueueStore, QueuedPrompt, WakeAttempt};
    use cas_types::Agent;
    use chrono::{DateTime, Utc};
    use std::future::Future;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::OnceLock;

    static HOST: crate::host_slot::Slot<dyn SubdirTestMcpHooks> = OnceLock::new();

    pub fn install<H: SubdirTestMcpHooks + 'static>(host: &'static H) {
        crate::host_slot::install(&HOST, host as &'static dyn SubdirTestMcpHooks, std::any::TypeId::of::<H>());
    }

    pub fn subdir_hooks() -> &'static dyn SubdirTestMcpHooks {
        crate::host_slot::get(&HOST).expect("Cassy subdirectory test host is not installed")
    }

    /// One registered owner's coordination tool; requests are its JSON arguments.
    pub trait SubdirTestService {
        fn coordination(&self, request: serde_json::Value)
        -> Pin<Box<dyn Future<Output = ()> + '_>>;
    }

    pub trait SubdirTestMcpHooks: Send + Sync {
        fn publish_test_review<'a>(
            &'a self,
            root: &'a Path,
            task_id: &'a str,
            supervisor_id: &'a str,
        ) -> Pin<Box<dyn Future<Output = String> + 'a>>;
        fn queue_inspector(&self, root: &Path, supervisor_id: String) -> Box<dyn Fn(&str) -> String>;
        fn service_for_owner(&self, root: &Path, owner: &Agent) -> Box<dyn SubdirTestService>;

        fn awaiting_merge_source(&self, id: i64) -> String;
        fn closed_source(&self, id: i64) -> String;
        fn verification_dispatch_source_prefix(&self) -> &'static str;
        #[allow(clippy::too_many_arguments)]
        fn emit_verification_dispatch_handoff(
            &self,
            root: &Path,
            queue: &dyn PromptQueueStore,
            dispatch_id: &str,
            task_id: &str,
            owner_agent_id: &str,
            deadline: DateTime<Utc>,
            worker: &str,
            close_reason: Option<&str>,
            bound_head: Option<&str>,
            approved_verdict_id: Option<&str>,
        ) -> Result<(), String>;
        fn apply_factory_worker_metadata(&self, agent: &mut Agent, session: Option<&str>);
        fn register_agent(&self, root: &Path, id: &str, name: &str);
        fn session_agent_models(
            &self,
            session: &crate::factory::SessionInfo,
        ) -> Vec<crate::agent_model::AgentModel>;
        fn queued_message_provenance(&self, message: &QueuedPrompt) -> String;
        fn peer_copy_text(&self, from: &str, to: &str, message: &str) -> String;
        fn wake_attempt_narrative(&self, attempt: WakeAttempt, wake: ObservationStatus) -> String;
        fn consume_provenance(
            &self,
            root: &Path,
            recipient: &str,
            payload: &str,
        ) -> Option<MachinePromptProvenance>;
        fn render_surfaced(&self, rows: &[QueuedPrompt]) -> String;
        fn handle_user_prompt_submit(
            &self,
            input: &HookInput,
            root: Option<&Path>,
        ) -> Result<HookOutput, cas_runtime::error::MemError>;
        fn execute_is_wedged(&self, root: Option<&Path>, worker: &str, json: bool) -> anyhow::Result<()>;
        fn execute_debug(&self, root: Option<&Path>, worker: &str, tail: usize) -> anyhow::Result<()>;
        fn execute_worker_hook(&self, event: &str) -> anyhow::Result<()>;
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "message_attention_tests.rs"]
pub mod message_attention_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod commander_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod spawn_startup_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod usage_limit_relay_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod delivery_attention_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod delivery_receipt_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod delivery_retry_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod prompt_queue_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod recipient_wake_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod reminder_lifecycle_tests;

// The spawn canary re-executes the test binary with its original exact test name.
#[cfg(any(test, feature = "test-support"))]
#[path = "queue_and_events/spawn_lifecycle_tests.rs"]
pub mod tests;

#[cfg(any(test, feature = "test-support"))]
pub mod worker_exit_tests;

/// cas-ac7e (GH #130): urgent interrupts must record their wake outcome
/// truthfully, and a wake that did not grant a turn must not consume the row.
#[cfg(any(test, feature = "test-support"))]
pub mod urgent_wake_probe_tests;

/// cas-f84d (GH #1023 finding 8): supervisor decisions to workers parked on
/// them. In the field, decisions to blocked or waiting workers (cas-f056,
/// cas-65d7, cas-e983) were recorded `wake_declined_by_policy: pane has not
/// been silent long enough`, and each needed an urgent interrupt.
#[cfg(any(test, feature = "test-support"))]
pub mod supervisor_decision_wake_tests;

/// cas-913c: notification 3539008. The supervisor's message reached
/// zen-condor-99 while its pane was still rendering a turn; the wake was
/// declined, Claude Code's file watcher drained the inbox copy, the busy pane
/// kept printing, and the row was consumed 0.86s after the write. The worker
/// then finished its turn and idled for 22 minutes without the message.
#[cfg(any(test, feature = "test-support"))]
pub mod declined_wake_retry_tests_cas_913c;

#[cfg(any(test, feature = "test-support"))]
pub mod wake_recipient_regressions_gh1101;

#[cfg(any(test, feature = "test-support"))]
pub mod stalled_recipient_episode_tests_gh1119;

/// cas-ac97 (GH #1153): the delivered-unsurfaced watchdog end to end, over a
/// real PTY recipient that never takes a turn and a real Codex rollout.
#[cfg(any(test, feature = "test-support"))]
pub mod gh_1153_idle_pty_delivery_tests;

/// cas-366b: the `supervisor_injected` storms, replayed against today's
/// delivery decisions.
///
/// Storm 1 (2026-08-06 12:49–18:59 UTC): 704,169 `ok` rows across 105
/// prompt/recipient pairs, about 28,000 per pair, all to Claude teams-inbox
/// recipients. That was the GH #124 drain-then-re-append loop cas-ceae fixed
/// (`a_pending_worker_inbox_row_is_injected_exactly_once_cas_ceae`). Storm 2
/// (2026-10-05): about 20 `ok` rows per row over about 11 minutes. The copy was
/// written once (`deferred_inbox_at`), every wake was declined by policy
/// (`nudge_not_attempted`) and `wake_gate_declines` stayed 0. So the cadence
/// granted a re-offer every 30 s, each re-offer was an inbox-dedup no-op, and
/// it was still recorded as `ok`.
#[cfg(any(test, feature = "test-support"))]
pub mod injection_storm_regressions_cas_366b;

#[cfg(any(test, feature = "test-support"))]
pub mod stall_nudge_rework_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod supervisor_notice_wake_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "queue_control_tests.rs"]
pub mod queue_control_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "delivery_probe_tests.rs"]
pub mod delivery_probe_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "reminder_dispatch_tests.rs"]
pub mod reminder_dispatch_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "relay_retry_exhaustion_tests.rs"]
pub mod relay_retry_exhaustion_tests;
