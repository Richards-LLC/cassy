use super::dispatch::extract_pull_request_number;
use super::inbox::resolve_inbox_recipient;
use super::receipts::{enrich_report_from_harness_artifact, interrupt_unconfirmed_message};
use super::{
    lifecycle_relay_is_stale_at_inbox_pop, recipient_transport_warning, withhold_lifecycle_at_inbox_pop,
};
use cas_store::DeliveryStage;

#[test]
fn claude_interrupt_timeout_is_an_explicit_failure_surface() {
    let message = interrupt_unconfirmed_message(269, None);
    assert!(message.contains("notification 269"));
    assert!(message.contains("message_status notification_id=269"));
}

/// cas-7a01 (GH #155): the combination that used to be completely
/// invisible — Cassy nudged the pane and no turn ever carried the message —
/// must be named, not left for an operator to infer from two fields.
#[test]
fn a_fired_nudge_with_no_surfacing_is_called_out() {
    let line = super::wake_attempt_narrative(
        cas_store::WakeAttempt::Fired,
        cas_store::ObservationStatus::Unobserved,
    );
    assert!(line.contains("DID nudge"), "{line}");
    assert!(line.contains("#155"), "{line}");
}

/// cas-badb (GH #1302): the sender sees received or pending. A pane
/// handoff is still pending; the recipient's own session seeing the
/// message is received.
#[test]
fn message_status_tells_the_sender_received_or_pending_cas_badb() {
    use cas_store::{PromptQueueStore, SurfacingSource};
    let temp = tempfile::tempdir().unwrap();
    let agents = crate::store::open_agent_store(temp.path()).unwrap();
    let mut sender = crate::types::Agent::new("sender".into(), "worker-a".into());
    sender.factory_session = Some("session".into());
    agents.register(&sender).unwrap();
    let queue = cas_store::SqlitePromptQueueStore::open(temp.path()).unwrap();
    queue.init().unwrap();
    let id = queue.enqueue_with_session("worker-a", "zen-hound", "please review", "session").unwrap();
    let verdict = |now| {
        let report = queue.message_delivery_report(id).unwrap().unwrap();
        super::recipient_verdict(&report, now, 1800)
    };
    let now = queue.message_delivery_report(id).unwrap().unwrap().enqueued_at;
    let pending = verdict(now);
    assert!(pending.starts_with("recipient: PENDING for zen-hound"), "{pending}");
    // pin: diagnostic deadlines must use the watchdog's capped policy, never promise unrecorded wakes/alerts.
    assert!(pending.contains("threshold 720s") && !pending.contains("every 60s"), "{pending}");
    let before_alert = verdict(now + chrono::Duration::seconds(776));
    assert!(!before_alert.contains("have been told"), "age is not proof of escalation: {before_alert}");

    let cas_store::PromptRetryDisposition::Scheduled { retry_at, attempts } = queue
        .record_retry(id, cas_store::PendingReason::AdapterRetryable, Some("transport unavailable"))
        .unwrap() else { panic!("first failure must retain recovery"); };
    let retry = verdict(now);
    // pin: expose the durable attempt count and exact next deadline, not an invented fixed cadence.
    assert!(retry.contains(&format!("delivery_attempts: {attempts}")) && retry.contains(&retry_at.to_rfc3339()), "{retry}");
    queue.mark_transport_delivered(id).unwrap();
    queue.record_recipient_surfaced(id, "zen-hound", SurfacingSource::TransportClaimed).unwrap();
    let claimed = verdict(now + chrono::Duration::seconds(776));
    // pin: a completed PTY handoff has no scheduled transport retry, and missing receipt is not proof of no turn.
    assert!(claimed.contains("next_attempt_at: none recorded") && !claimed.contains("no turn has started"), "{claimed}");
    let notice = queue.enqueue_delivery_stalled_bounce(id, "session", "delivery stalled", "delivery stalled")
        .unwrap().expect("an actionable failure must still alert its sender");
    let paused = verdict(now + chrono::Duration::seconds(776));
    // pin: paused escalation must cite the watchdog's persisted notice, not elapsed-time inference.
    assert!(
        paused.contains(&format!("notice {notice}")) && paused.contains("further notices paused"),
        "{paused}"
    );
    queue.record_recipient_surfaced(id, "zen-hound", SurfacingSource::TransportDelivered).unwrap();
    assert!(verdict(now).starts_with("recipient: PENDING"), "a pane handoff is not a read");
    queue.ack(id).unwrap();
    let received = verdict(now);
    assert!(received.starts_with("recipient: RECEIVED by zen-hound"), "{received}");
}

/// cas-ad92: status must tell a body rendered into a turn from one the
/// transport only claimed.
#[test]
fn recipient_receipt_separates_rendered_from_claimed() {
    use cas_store::SurfacingSource;
    let rendered = super::recipient_receipt_narrative(Some(SurfacingSource::HookSurfaced), None);
    let claimed = super::recipient_receipt_narrative(Some(SurfacingSource::TransportClaimed), None);
    assert!(rendered.contains("rendered —"), "{rendered}");
    assert!(claimed.contains("claimed, not rendered"), "{claimed}");
    assert!(super::recipient_receipt_narrative(None, None).is_empty());
    // cas-6ccb: a settled poll receipt says why, and that it is no ack.
    let settled = super::recipient_receipt_narrative(
        Some(SurfacingSource::InboxPoll),
        Some("withheld by inbox_poll: merge request for cas-1, no longer current against task/Git state"),
    );
    assert!(settled.starts_with("recipient_receipt: withheld by inbox_poll:"), "{settled}");
    assert!(settled.contains("not an acknowledgement"), "{settled}");
}

/// The three wake-attempt states must read differently. If two of them
/// render the same sentence, the split this task exists to create is
/// cosmetic.
#[test]
fn every_wake_attempt_state_reads_differently() {
    use cas_store::{ObservationStatus, WakeAttempt};
    let lines: Vec<String> = [
        WakeAttempt::Fired,
        WakeAttempt::Failed,
        WakeAttempt::NotAttempted,
    ]
    .into_iter()
    .map(|a| super::wake_attempt_narrative(a, ObservationStatus::Unobserved))
    .collect();
    let mut unique = lines.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(
        unique.len(),
        3,
        "wake states collapse to the same text: {lines:?}"
    );
}

/// A confirmed surfacing outranks whatever the nudge did: the message
/// demonstrably reached a turn.
#[test]
fn an_observed_wake_reports_the_surfacing_regardless_of_the_nudge() {
    use cas_store::{ObservationStatus, WakeAttempt};
    for attempt in [
        WakeAttempt::Fired,
        WakeAttempt::Failed,
        WakeAttempt::NotAttempted,
    ] {
        let line = super::wake_attempt_narrative(attempt, ObservationStatus::Observed);
        assert!(line.contains("injected into a turn"), "{attempt}: {line}");
    }
}

/// cas-ac7e (GH #130): the 7183 shape — delivered per the writer, with
/// nothing on the recipient's side to corroborate it — must be called out.
#[test]
fn a_delivered_row_without_a_recipient_stamp_warns() {
    let warning = recipient_transport_warning(DeliveryStage::Delivered, "fast-cobra-90", false);
    assert!(
        warning.is_some_and(|w| w.contains("MISSING")),
        "silently reporting stage=delivered here is exactly the blind spot #130 reported"
    );
}

#[test]
fn a_corroborated_delivery_does_not_warn() {
    assert_eq!(
        recipient_transport_warning(DeliveryStage::Delivered, "fast-cobra-90", true),
        None
    );
}

#[test]
fn a_broadcast_is_exempt_from_the_recipient_stamp_warning() {
    assert_eq!(
        recipient_transport_warning(DeliveryStage::Delivered, "all_workers", false),
        None,
        "a broadcast's per-recipient transport is its broadcast counts; warning here              would fire on every healthy broadcast and train operators to ignore it"
    );
}

#[test]
fn a_row_that_never_reached_delivered_does_not_warn() {
    for stage in [
        DeliveryStage::Enqueued,
        DeliveryStage::Selected,
        DeliveryStage::Gated,
        DeliveryStage::Confirmed,
    ] {
        assert_eq!(
            recipient_transport_warning(stage, "worker-1", false),
            None,
            "{stage} has made no delivery claim to contradict"
        );
    }
}

#[test]
fn registered_identity_precedes_environment_fallback() {
    assert_eq!(
        resolve_inbox_recipient(
            Some("registered-worker".to_string()),
            Some("env-worker".to_string()),
        ),
        Some("registered-worker".to_string())
    );
}

#[test]
fn environment_identity_is_used_when_registration_is_unavailable() {
    assert_eq!(
        resolve_inbox_recipient(None, Some("env-worker".to_string())),
        Some("env-worker".to_string())
    );
    assert_eq!(resolve_inbox_recipient(None, Some("  ".to_string())), None);
}

#[test]
fn merge_request_pr_number_extraction_accepts_urls_and_labels() {
    assert_eq!(
        extract_pull_request_number("queued https://github.test/org/repo/pull/932"),
        Some(932)
    );
    assert_eq!(extract_pull_request_number("PR #933 merged"), Some(933));
    assert_eq!(extract_pull_request_number("no pull request here"), None);
}

/// cas-8cbe: a compacted progress relay's card names `inbox_poll
/// notification_id=N`; that named read shows the event even after the
/// task moved on. A parked relay that went stale stays withheld.
#[test]
fn a_named_progress_relay_is_shown_after_its_task_moves_on() {
    let relay = |source: &str, transition: &str, new: &str| cas_store::QueuedPrompt {
        reference_only: false,
        id: 7,
        source: source.to_string(),
        target: "supervisor".to_string(),
        prompt: format!(
            "<task-lifecycle transition=\"{transition}\" task_id=\"cas-f9b7\" old=\"open\" \
                 new=\"{new}\" actor=\"w\" notification_id=\"1\" \
                 occurrence=\"2026-10-17T15:17:19Z\">\nTask cas-f9b7 — t\n</task-lifecycle>"
        ),
        created_at: chrono::Utc::now(),
        processed_at: None,
        factory_session: None,
        summary: None,
        priority: cas_store::NotificationPriority::Normal,
        acked_at: None,
        urgent: false,
        origin: Some(cas_store::QueueOrigin::Daemon),
        operator: None,
        recipient_device_id: None,
        kind: None,
        attachments: Vec::new(),
    };
    let mut task = cas_types::Task::new("cas-f9b7".into(), "t".into());
    task.status = cas_types::TaskStatus::Closed;
    let started = relay("lifecycle:1", "task_started", "in_progress");
    let parked = relay("lifecycle-wake:2", "task_awaiting_merge", "awaiting_merge");
    assert!(withhold_lifecycle_at_inbox_pop(&started, false, Some(&task)));
    assert!(!withhold_lifecycle_at_inbox_pop(&started, true, Some(&task)));
    assert!(withhold_lifecycle_at_inbox_pop(&parked, true, Some(&task)));
}

#[test]
fn unreadable_task_never_withholds_a_lifecycle_relay_at_inbox_pop() {
    let prompt = "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"cas-live\" old=\"in_progress\" new=\"awaiting_merge\" actor=\"worker\" notification_id=\"1\" occurrence=\"2026-08-14T14:00:00Z\">\nMERGE REQUIRED\n</task-lifecycle>";
    assert!(
        !lifecycle_relay_is_stale_at_inbox_pop(prompt, None),
        "a read failure is uncertainty, not evidence that a live relay is moot"
    );
}

#[test]
fn message_report_is_enriched_only_by_target_codex_rollout_records() {
    use cas_store::ObservationStatus;

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join("project");
    std::fs::create_dir_all(&cas_root).unwrap();
    let codex_home = temp.path().join("codex-home");
    let sessions = codex_home.join("sessions/2099/01/01");
    std::fs::create_dir_all(&sessions).unwrap();
    // Exercise the live legacy-row shape: factory registration has no
    // clone_path metadata, so status resolves the convention worktree.
    let clone_path = cas_root.join("worktrees/worker-a");
    std::fs::create_dir_all(&clone_path).unwrap();
    let rollout = sessions.join("rollout-live-worker-session.jsonl");
    std::fs::write(
        &rollout,
        format!(
            concat!(
                "{{\"timestamp\":\"2099-01-01T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"cwd\":{:?},\"originator\":\"codex-tui\",\"source\":\"cli\"}}}}\n",
                "{{\"timestamp\":\"2099-01-01T00:00:02Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"observed-turn\"}}}}\n",
                "{{\"timestamp\":\"2099-01-01T00:00:02.500Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"Message from supervisor: act\"}}],\"internal_chat_message_metadata_passthrough\":{{\"turn_id\":\"observed-turn\"}}}}}}\n",
                "{{\"timestamp\":\"2099-01-01T00:00:03Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"internal_chat_message_metadata_passthrough\":{{\"turn_id\":\"observed-turn\"}}}}}}\n"
            ),
            clone_path.display().to_string()
        ),
    )
    .unwrap();

    env.set("CAS_ROOT", &cas_root);
    env.set("CODEX_HOME", &codex_home);

    let agent_store = crate::store::open_agent_store(&cas_root).unwrap();
    let mut agent =
        cas_types::Agent::new("live-worker-session".to_string(), "worker-a".to_string());
    agent.role = cas_types::AgentRole::Worker;
    agent.factory_session = Some("factory-1".to_string());
    agent
        .metadata
        .insert("worker_cli".to_string(), "codex".to_string());
    agent_store.register(&agent).unwrap();

    let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let message_id = queue
        .enqueue_with_session("supervisor", "worker-a", "act", "factory-1")
        .unwrap();
    queue.mark_transport_delivered(message_id).unwrap();
    let mut report = queue.message_delivery_report(message_id).unwrap().unwrap();
    assert_eq!(report.wake, ObservationStatus::Unobserved);
    assert!(
        serde_json::to_value(&report)
            .unwrap()
            .get("prompt")
            .is_none()
    );

    enrich_report_from_harness_artifact(&cas_root, &mut report);

    assert_eq!(report.wake, ObservationStatus::Observed);
    assert_eq!(report.reaction, ObservationStatus::Observed);
    assert!(report.wake_evidence.as_deref().is_some_and(|evidence| {
        evidence.contains("task_started") && evidence.contains("rollout-live-worker")
    }));
}

#[test]
fn message_report_uses_opencode_mapping_for_wake_and_reaction() {
    use cas_mux::{
        OpenCodeSessionEvent, OpenCodeSessionEventKind, OpenCodeSessionState,
        persist_opencode_session_state,
    };
    use cas_store::ObservationStatus;

    let temp = tempfile::tempdir().unwrap();
    let cas_root = temp.path().join("project");
    std::fs::create_dir_all(&cas_root).unwrap();
    let clone_path = cas_root.join("worktrees/opencode-worker");
    std::fs::create_dir_all(&clone_path).unwrap();
    let session_id = "opencode-opencode-worker";
    let event_at = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let mut state = OpenCodeSessionState::new(session_id, clone_path.display().to_string());
    state.apply(OpenCodeSessionEvent {
        at: event_at,
        kind: OpenCodeSessionEventKind::RootCreated {
            session_id: "ses_mapped-worker".to_string(),
            directory: clone_path.display().to_string(),
        },
    });
    state.apply(OpenCodeSessionEvent {
        at: event_at + 1,
        kind: OpenCodeSessionEventKind::ToolBefore {
            session_id: "ses_mapped-worker".to_string(),
            name: "bash".to_string(),
            call_id: Some("call-1".to_string()),
        },
    });
    state.apply(OpenCodeSessionEvent {
        at: event_at + 2,
        kind: OpenCodeSessionEventKind::ToolAfter {
            session_id: "ses_mapped-worker".to_string(),
            call_id: Some("call-1".to_string()),
            success: true,
        },
    });
    persist_opencode_session_state(
        &cas_mux::opencode_session_state_path(&cas_root, session_id),
        &state,
    )
    .unwrap();

    let agent_store = crate::store::open_agent_store(&cas_root).unwrap();
    let mut agent =
        cas_types::Agent::new(session_id.to_string(), "opencode-worker".to_string());
    agent.role = cas_types::AgentRole::Worker;
    agent.factory_session = Some("factory-1".to_string());
    agent
        .metadata
        .insert("worker_cli".to_string(), "opencode".to_string());
    agent_store.register(&agent).unwrap();

    let queue = crate::store::open_prompt_queue_store(&cas_root).unwrap();
    let message_id = queue
        .enqueue_with_session("supervisor", "opencode-worker", "act", "factory-1")
        .unwrap();
    queue.mark_transport_delivered(message_id).unwrap();
    let mut report = queue.message_delivery_report(message_id).unwrap().unwrap();
    report.delivered_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
        event_at.saturating_sub(1_000) as i64,
    );

    enrich_report_from_harness_artifact(&cas_root, &mut report);

    assert_eq!(report.wake, ObservationStatus::Observed);
    assert_eq!(report.reaction, ObservationStatus::Observed);
    assert!(
        report
            .wake_evidence
            .as_deref()
            .is_some_and(|evidence| evidence.contains("ses_mapped-worker"))
    );
    assert!(
        report
            .reaction_evidence
            .as_deref()
            .is_some_and(|evidence| evidence.contains("completed tool attribution"))
    );
    assert_eq!(report.wake_observed_at, report.reaction_observed_at);
}
