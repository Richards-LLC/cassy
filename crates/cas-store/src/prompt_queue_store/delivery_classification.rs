use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryClass {
    Wake,
    State,
    Delete,
}

pub fn delivery_class(kind: &str) -> DeliveryClass {
    explicit_class(kind).unwrap_or(DeliveryClass::Wake)
}

pub(super) fn explicit_class(kind: &str) -> Option<DeliveryClass> {
    use DeliveryClass::*;
    Some(match kind {
        "wake" | "ask" | "answer" | "blocker" | "secret" | "operator_commander_msg" | "worker_status:blocked"
        | "lifecycle_relay:task_blocked" | "worker_attention:progress_stalled"
        | "supervisor_unread" | "director_ci_failed"
        | "premerge_candidate_ready" | "director_ready_to_merge" | "task_awaiting_merge"
        | "task_closed"
        | "reminder_fired:time" | "peer_message:ask" | "peer_message:answer" | "peer_message:blocker" | "peer_message:secret"
        | "agent_msg:ask" | "agent_msg:answer"
        | "task_assignment" | "lifecycle:reopened" | "worker_stall_nudge"
        | "supervisor_mail" | "supervisor-handoff" | "delivery_stalled_operator" => Wake,
        "auto_clear_skipped_digest" | "lifecycle:closed" | "context_reset_notice" | "delete" => Delete,
        "merge_outcome_held" | "task_ready" | "train_merge"
        | "director_liveness" | "worker_status:in_progress" | "worker_status:partial"
        | "worker_idle" | "worker_stalled" | "ack_receipt" | "batch_receipt_offer"
        | "release_closeout" | "progress_close_refused" | "supervisor_digest:quiet"
        | "delivery_stalled_notice" | "batch_close_hold" | "repeat-review-train-detached"
        | "auto_clear_done" | "supervisor_boot_prompt"
        | "release_train_cut" | "worker_boot_prompt"
        // cas-f5dc: task start is the acceptance itself, and an approved merge held on
        // pending CI with its retry armed lands on green; neither has a supervisor action.
        | "task_started" | "premerge_retry_armed"
        | "peer_message:status" | "peer_message:receipt" | "peer_message:quiet" | "agent_msg:status"
        | "supervisor-wake-cap"
        | "state" | "notice_digest" | "supervisor_digest" | "worker_peer_copy" => State,
        // cas-5a84: one rule for every CAS supervisor notice: it wakes. A
        // per-kind list here stored merge_outcome as state, so an idle
        // supervisor learned of a landed merge 64 min late.
        _ if kind.starts_with("notice:") || kind.starts_with("merge_ready:") || kind.starts_with("cut_ready:")
            || kind.starts_with("reminder_fired:event:") => Wake,
        _ => return None,
    })
}

pub(super) fn record_default_wake(conn: &Connection, id: i64, source: &str, kind: Option<&str>) -> Result<()> {
    if let Some(kind) = kind.filter(|kind| explicit_class(kind).is_none()) {
        let fact = serde_json::json!({"default_wake":true,"source":source,"kind":kind});
        conn.execute("UPDATE prompt_queue SET attribution_json=json_set(
            CASE WHEN json_valid(attribution_json) AND json_type(attribution_json)='object' THEN attribution_json ELSE '{}' END,
            '$.delivery_classification',json(?2)) WHERE id=?1", params![id, fact.to_string()])?;
    }
    Ok(())
}

fn attribute<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.split_once(&format!(" {name}=\""))?.1.split('"').next()
}

pub(super) struct Event {
    pub kind: String,
    pub boundary: Option<(String, String)>,
}

pub(super) fn event(conn: &Connection, source: &str, prompt: &str, daemon: bool) -> Result<Event> {
    let mut boundary = None;
    let (quiet, unframed) = split_quiet_marker(prompt);
    let lifecycle = daemon.then(|| cas_types::parse_lifecycle_envelope(&unframed)).flatten();
    let kind = if prompt.contains("<cas-blocker ") {
        "notice:blocker".into()
    } else if daemon && quiet
        && source.strip_prefix("lifecycle:").and_then(|id| id.parse::<i64>().ok()).is_some()
        && lifecycle.as_ref().is_some_and(|event| event.new_status == cas_types::TaskStatus::Blocked) {
        "supervisor_digest:quiet".into()
    } else if lifecycle.as_ref().is_some_and(|event| event.new_status == cas_types::TaskStatus::Blocked) {
        "lifecycle_relay:task_blocked".into()
    } else if prompt.contains("<cas-worker-action kind=\"status\"")
        && prompt.lines().any(|line| line.trim() == "status: blocked") {
        "worker_status:blocked".into()
    } else if prompt.contains("<cas-message-kind kind=\"ask\"/>") {
        "agent_msg:ask".into()
    } else if prompt.contains("<cas-message-kind kind=\"answer\"/>") {
        "agent_msg:answer".into()
    } else if daemon && prompt.starts_with("<cas-peer-message ") {
        let tag = prompt.lines().next().unwrap_or_default();
        let kind = attribute(tag, "kind");
        // cas-7aca: a reply id makes an answer of an ask, never of a
        // receipt or status (worker-peer copies keep the original's id).
        if !matches!(kind, Some("status" | "receipt" | "quiet"))
            && attribute(tag, "in_reply_to").is_some_and(|id| !id.is_empty())
        {
            "peer_message:answer".into()
        } else {
            format!("peer_message:{}", kind.unwrap_or("ask"))
        }
    } else if daemon && (prompt.contains("<cas-assignment ")
        || cas_types::parse_verification_dispatch_envelope(prompt).is_some()
        || prompt.trim() == "\u{1}cas-control:context-reset\u{1}") {
        "task_assignment".into()
    } else if quiet {
        "supervisor_digest:quiet".into()
    } else if daemon && prompt.starts_with("<cas-supervisor-notice ") {
        let tag = prompt.lines().next().unwrap_or_default();
        let notice = attribute(tag, "kind").unwrap_or_default();
        if !matches!(notice, "premerge_candidate_ready" | "premerge_verification" | "merge_outcome") {
            return Ok(Event { kind: format!("notice:{notice}"), boundary });
        }
        let id = attribute(tag, "notification_id").and_then(|id| id.parse::<i64>().ok());
        let payload: Option<String> = if let Some(id) = id
            && table_exists(conn, "supervisor_queue")? {
            conn.query_row("SELECT payload FROM supervisor_queue WHERE id=?1", [id], |row| row.get(0)).optional()?
        } else { None };
        let payload: serde_json::Value = payload.as_deref().and_then(|json| serde_json::from_str(json).ok()).unwrap_or_default();
        let context = &payload["context"];
        if notice == "premerge_verification" {
            let armed = context["reason"].as_str() == Some(cas_types::CI_PENDING_RETRY_ARMED);
            let kind = if armed { "premerge_retry_armed".to_string() } else { format!("notice:{notice}") };
            return Ok(Event { kind, boundary });
        }
        // A hold whose continuation is automatic is state; every other merge
        // outcome, and a notice without the producer's flag, wakes.
        if notice == "merge_outcome" {
            let kind = if context["no_action"] == true { "merge_outcome_held".to_string() } else { format!("notice:{notice}") };
            return Ok(Event { kind, boundary });
        }
        // The merge-ready boundary folds a repeat candidate into the one wake.
        boundary = context["task_id"].as_str().zip(context["branch_tip"].as_str())
            .map(|(task, tip)| (task.into(), tip.into()));
        notice.into()
    } else if daemon && let Some(id) = crate::parse_reminder_delivery_id(prompt) {
        // cas-3866: a fired reminder is the wake its owner armed, so a green
        // ci_completed wakes as surely as a red one.
        let event: Option<Option<String>> = if table_exists(conn, "reminders")? {
            conn.query_row("SELECT trigger_event FROM reminders WHERE id=?1 AND trigger_type='event'", [id],
                |row| row.get(0)).optional()?
        } else { None };
        match event {
            Some(event) => format!("reminder_fired:event:{}", event.as_deref().unwrap_or("unknown")),
            None => "reminder_fired:time".into(),
        }
    } else if let Some(envelope) = lifecycle {
        match envelope.transition.as_deref() {
            Some("task_blocked") => "lifecycle_relay:task_blocked".into(),
            Some("task_reopened") => "lifecycle:reopened".into(),
            Some("task_close_rejected") => "wake".into(),
            Some("task_awaiting_merge") => {
                boundary = envelope.branch_tip.map(|tip| (envelope.task_id, tip));
                "task_awaiting_merge".into()
            }
            transition => transition.unwrap_or("task_lifecycle").into(),
        }
    } else if daemon && prompt.starts_with("<worker-attention ") {
        let kind = attribute(prompt.split('>').next().unwrap_or_default(), "kind").unwrap_or_default();
        match kind {
            "worker_stalled" => "worker_stalled:decision".into(),
            "worker_progress_stalled" | "progress_stalled" => "worker_attention:progress_stalled".into(),
            "worker_approval_pending" | "workers_died_together" | "pr_lane_failed" | "merged_close_blocked"
            | "delivery_pr_merge_timeout" | "sweep_failed" | "supervisor_stalled" => "notice:blocker".into(),
            _ => kind.into(),
        }
    } else if daemon && cas_types::parse_ci_red_run_envelope(prompt).is_some() {
        "director_ci_failed".into()
    } else if prompt.contains("<cas-worker-action kind=\"status\"") {
        "agent_msg:status".into()
    } else if daemon && prompt.contains("<cas-director-ready>") {
        "director_ready_to_merge".into()
    } else if !daemon {
        "wake".into()
    } else {
        source.into()
    };
    Ok(Event { kind, boundary })
}

pub(super) fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)", [table], |row| row.get(0))?)
}

pub(super) fn automatic_merge_pending(conn: &Connection, task: &str, head: &str) -> Result<bool> {
    if !table_exists(conn, "verification_dispatches")? || !agents_table_exists(conn)? {
        return Ok(false);
    }
    let mut statement = conn.prepare(
        "SELECT d.id FROM verification_dispatches d JOIN agents a ON a.id=d.verifier_agent_id
          WHERE d.task_id=?1 AND d.state IN ('pending','claimed') AND a.status IN ('active','idle')
            AND julianday(d.deadline_at) > julianday('now')
            AND CASE WHEN json_valid(a.metadata) THEN json_extract(a.metadata,'$.automatic_premerge_dispatch')=d.id ELSE 0 END
            AND CASE WHEN json_valid(d.repository_proof) THEN
              EXISTS(SELECT 1 FROM json_each(d.repository_proof,'$.anchor_commits') WHERE value=?2) ELSE 0 END",
    )?;
    for id in statement.query_map(params![task, head], |row| row.get::<_, String>(0))? {
        if !crate::verification_store::self_review_with_conn(conn, &id?) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cas-b1a5: every attention kind the daemon wake gate accepts is also a wake
    /// to the store, so the two cannot disagree about a declared kind. worker_idle
    /// is typed to an idle pane but held as a digest row.
    #[test]
    fn the_store_wakes_on_every_attention_kind_the_gate_wakes_on() {
        let dir = tempfile::tempdir().unwrap();
        let queue = SqlitePromptQueueStore::open(dir.path()).unwrap();
        queue.init().unwrap();
        let conn = queue.conn.lock().unwrap();
        for kind in cas_types::SUPERVISOR_WAKE_ATTENTION_KINDS {
            let prompt = format!(
                "<worker-attention kind=\"{kind}\" worker=\"w\" notification_id=\"1\">Recovery is required.</worker-attention>"
            );
            let stored = event(&conn, "lifecycle-wake:worker-attention:1", &prompt, true).unwrap().kind;
            let expected = if *kind == "worker_idle" { DeliveryClass::State } else { DeliveryClass::Wake };
            assert_eq!(delivery_class(&stored), expected, "{kind}");
        }
    }

    #[test]
    fn required_actions_and_state_use_real_transport_and_hook_selection() {
        use crate::{SqliteSupervisorQueueStore, SupervisorQueueStore, SqliteReminderStore, ReminderStore};
        let dir = tempfile::tempdir().unwrap();
        let queue = SqlitePromptQueueStore::open(dir.path()).unwrap();
        queue.init().unwrap();
        let notices = SqliteSupervisorQueueStore::open(dir.path()).unwrap();
        notices.init().unwrap();
        let reminders = SqliteReminderStore::open(dir.path()).unwrap();
        reminders.init().unwrap();
        use crate::AgentStore;
        let agents = crate::SqliteAgentStore::open(dir.path()).unwrap();
        agents.init().unwrap();
        agents.register(&cas_types::Agent::new_with_role(
            "supervisor".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        )).unwrap();
        let time = reminders.create("supervisor", Some("supervisor"), "watchdog", crate::ReminderTriggerType::Time,
            Some(Utc::now()), None, None, 3600, None).unwrap();
        let event = reminders.create("supervisor", Some("supervisor"), "completion", crate::ReminderTriggerType::Event,
            None, Some("task_completed"), None, 3600, None).unwrap();
        let at = Utc::now().to_rfc3339();
        let mut cases = vec![
            ("worker", "a question without a kind".into(), None, DeliveryClass::Wake),
            ("worker", "question <cas-message-kind kind=\"ask\"/>".into(), None, DeliveryClass::Wake),
            ("worker", "answer <cas-message-kind kind=\"answer\"/>".into(), None, DeliveryClass::Wake),
            ("director", "<cas-blocker worker=\"w\">blocked</cas-blocker>".into(), None, DeliveryClass::Wake),
            ("director", format!("<task-lifecycle transition=\"task_blocked\" task_id=\"cas-x\" new=\"blocked\" occurrence=\"{at}\">blocked</task-lifecycle>"), None, DeliveryClass::Wake),
            ("director", "<ci-red-run branch=\"main\" head_sha=\"abc\" run_id=\"1\">red</ci-red-run>".into(), None, DeliveryClass::Wake),
            ("supervisor", crate::format_reminder_delivery(time, "watchdog", None), None, DeliveryClass::Wake),
            // cas-3866, supervisor decision 9:15 AM ET Dec 1: a fired reminder
            // wakes whoever it was set for, supervisor included.
            ("supervisor", crate::format_reminder_delivery(event, "completion", None), None, DeliveryClass::Wake),
            ("worker", "status: in_progress\n<cas-worker-action kind=\"status\" worker=\"w\"></cas-worker-action>".into(), None, DeliveryClass::State),
            ("worker", "status: blocked\n<cas-worker-action kind=\"status\" worker=\"w\"></cas-worker-action>".into(), None, DeliveryClass::Wake),
            ("context_reset_notice", "reset".into(), None, DeliveryClass::Delete),
            ("director", "restart".into(), Some(("factory_binary_skew", serde_json::json!({}))), DeliveryClass::Wake),
            ("director", "capacity".into(), Some(("capacity_wait", serde_json::json!({"decision_required":true}))), DeliveryClass::Wake),
            // cas-5a84: every notice kind wakes; merge_outcome is the refused merge
            // an idle supervisor heard of 47 min late.
            ("director", "capacity".into(), Some(("capacity_wait", serde_json::json!({}))), DeliveryClass::Wake),
            ("director", "batch hold".into(), Some(("batch_close_hold", serde_json::json!({}))), DeliveryClass::Wake),
            ("director", "batch receipt".into(), Some(("batch_receipt_offer", serde_json::json!({}))), DeliveryClass::Wake),
            ("director", "merge refused".into(), Some(("merge_outcome", serde_json::json!({"task_status":"awaiting_merge"}))), DeliveryClass::Wake),
            // A merge held on an automatic continuation is state the inbox still reads.
            ("director", "merge held".into(), Some(("merge_outcome", serde_json::json!({"task_status":"awaiting_merge","no_action":true}))), DeliveryClass::State),
            ("director", "sync".into(), Some(("train_main_sync", serde_json::json!({"rebase_required":true}))), DeliveryClass::Wake),
            // cas-f5dc: the task start is the acceptance, so its relay is state.
            ("director", format!("<task-lifecycle transition=\"task_started\" task_id=\"cas-x\" old=\"open\" new=\"in_progress\" actor=\"w\" occurrence=\"{at}\">started</task-lifecycle>"), None, DeliveryClass::State),
        ];
        for (kind, class) in [
            ("ask", DeliveryClass::Wake),
            ("answer", DeliveryClass::Wake),
            ("blocker", DeliveryClass::Wake),
            ("secret", DeliveryClass::Wake),
            ("status", DeliveryClass::State),
            ("receipt", DeliveryClass::State),
            ("quiet", DeliveryClass::State),
        ] {
            cases.push(("peer:remote@box", format!(
                "<cas-peer-message v=\"1\" id=\"pm-{kind}\" from=\"remote\" from_agent=\"remote-sup\" machine=\"box\" session=\"remote-session\" repo=\"github.com/acme/widgets\" kind=\"{kind}\"/>\nPlease coordinate."
            ), None, class));
        }
        let peer = |kind| format!(
            "<cas-peer-message v=\"1\" id=\"pm-{kind}\" from=\"remote\" from_agent=\"remote-sup\" machine=\"box\" session=\"remote-session\" repo=\"github.com/acme/widgets\" kind=\"{kind}\"/>\nPlease coordinate."
        );
        // cas-7aca: a worker-peer receipt copy keeps the original's reply id.
        for (kind, class) in [("receipt", DeliveryClass::State), ("ask", DeliveryClass::Wake)] {
            cases.push(("peer:remote@box", peer(kind).replacen(" kind=", " in_reply_to=\"pm-ask\" kind=", 1), None, class));
        }
        let mut defaults = vec![
            ("train_ci_red", "The train CI is red; inspect the failed run.".into(), "train_ci_red"),
            ("task-assignment", "You are assigned cas-x. Run task start id=cas-x.".into(), "task-assignment"),
            ("supervisor", "Task cas-x is now unblocked: run task start id=cas-x.".into(), "supervisor"),
            ("supervisor", "Task cas-x is Open again: repair the rejected delivery.".into(), "supervisor"),
            ("supervisor", "Task cas-x requires merge conflict repair.".into(), "supervisor"),
            ("supervisor", "Task cas-x requires a source fix after merge.".into(), "supervisor"),
            ("supervisor", "Task cas-x requires automatic premerge repair.".into(), "supervisor"),
            ("supervisor", "Task cas-x changes requested: resume the task.".into(), "supervisor"),
            ("supervisor", "The obsolete request is superseded; continue cas-x.".into(), "supervisor"),
            ("qa-dispatch:pass-x", format!("<cas-qa-dispatch pass_id=\"pass-x\" task_id=\"cas-x\" qa_task_id=\"cas-qa\" round=\"1\" bound_head=\"{}\" deadline=\"{at}\">Review this delivery.</cas-qa-dispatch>", "a".repeat(40)), "qa-dispatch:pass-x"),
            ("qa-dispatch:superseded:pass-x", "Stop the superseded QA round.".into(), "qa-dispatch:superseded:pass-x"),
            ("qa-verdict:pass-x", "QA passed; merge the reviewed delivery.".into(), "qa-verdict:pass-x"),
            ("qa-verdict:pass-x", "QA rejected; coordinate repair.".into(), "qa-verdict:pass-x"),
            ("qa-verdict:pass-x:implementer", "QA rejected; repair the delivery.".into(), "qa-verdict:pass-x:implementer"),
            ("lifecycle-wake:worker-died:1", "<worker-died worker_id=\"w\" worker_name=\"worker\" incident=\"exit-1\" notification_id=\"1\">Reassign unattended tasks.</worker-died>".into(), "lifecycle-wake:worker-died:1"),
            ("epic-design-review", "Staffing is paused; complete design review.".into(), "epic-design-review"),
            ("lifecycle-wake:missing-watch", "Repair the missing durable delivery watch.".into(), "lifecycle-wake:missing-watch"),
            ("director", "Task regressed to Open; recover the worker.".into(), "director"),
            ("director", "Resolve the rejected close or held merge.".into(), "director"),
            ("director", "Verify integrated epic work and close it.".into(), "director"),
            ("director", "A new event requires a decision.".into(), "director"),
            ("lifecycle-wake:train:ready", peer("ready"), "peer_message:ready"),
            ("peer:remote@box", peer("epic_split_decided"), "peer_message:epic_split_decided"),
            ("peer-claims", "Your claim was lost; stop work or coordinate.".into(), "peer-claims"),
            ("violet-activity:channel", "Addressed mention: please investigate.".into(), "violet-activity:channel"),
            ("violet-activity:thread", "Claimed thread reply: please repair.".into(), "violet-activity:thread"),
            ("release-train", "Update the successor train source base.".into(), "release-train"),
            ("lifecycle-wake:spawn-preassign-failed:1", "Assign the promised task explicitly.".into(), "lifecycle-wake:spawn-preassign-failed:1"),
            ("director", "Inspect cleanup before reusing the worker name.".into(), "director"),
            ("daemon", "Deferred inbox handoff failed; repair delivery.".into(), "daemon"),
            ("integrated-delivery-recovery", "Reconcile the integrated delivery before proceeding.".into(), "integrated-delivery-recovery"),
            ("supervisor-auto-clear", "Save judgement before the context reset.".into(), "supervisor-auto-clear"),
            ("worker-check", "Detached job exited with EXIT 1. Continue the assigned task.".into(), "worker-check"),
        ];
        for kind in ["worker_unavailable", "verification_dispatch_expired", "merge_queue_ejected", "worker_delivery_stalled"] {
            defaults.push(("lifecycle-wake:worker-attention:1", format!(
                "<worker-attention kind=\"{kind}\" worker=\"w\" notification_id=\"1\">Recovery is required.</worker-attention>"
            ), kind));
        }
        defaults.push(("lifecycle-wake:worker-attention:2", "<worker-attention kind=\"worker_stalled\" worker=\"w\" task_id=\"cas-x\" notification_id=\"2\">Escalated stall.</worker-attention>".into(), "worker_stalled:decision"));
        defaults.push(("lifecycle-wake:worker-attention:3", "<worker-attention kind=\"worker_delivery_stalled\" worker=\"w\" task_id=\"cas-x\" notification_id=\"3\">Reconcile the merged PR approval.</worker-attention>".into(), "worker_delivery_stalled"));
        defaults.push(("merge-queue-ejection", "Start the returned task now.".into(), "merge-queue-ejection"));
        for kind in ["verification_close_recovery", "post_merge_close_recovery", "release_post_publish",
            "release_post_publish_failed", "train_drop", "epic_orphaned", "integration_conflict", "epic_ready",
            "reminder_expiring", "train_merge", "send_outcome", "registration_outcome", "reminder_cancelled"] {
            cases.push(("supervisor-notice:1", format!(
                "<cas-supervisor-notice kind=\"{kind}\" notification_id=\"999999\">\nRecovery is required.\n</cas-supervisor-notice>"
            ), None, DeliveryClass::Wake));
        }
        let mut default_facts = std::collections::HashMap::new();
        for (source, body, kind) in defaults {
            default_facts.insert((source, body.clone()), kind.to_string());
            cases.push((source, body, None, DeliveryClass::Wake));
        }
        for event_kind in ["task_blocked", "ci_red"] {
            let id = reminders.create("supervisor", Some("supervisor"), "action", crate::ReminderTriggerType::Event,
                None, Some(event_kind), None, 3600, None).unwrap();
            cases.push(("supervisor", crate::format_reminder_delivery(id, "action", None), None, DeliveryClass::Wake));
        }
        cases.push(("lifecycle:blocked", format!("{QUIET_MESSAGE_MARKER}\n<task-lifecycle transition=\"task_blocked\" task_id=\"cas-x\" new=\"blocked\" occurrence=\"{at}\">Wait requires a decision.</task-lifecycle>"), None, DeliveryClass::Wake));
        cases.push(("worker", format!("{QUIET_MESSAGE_MARKER}\nstatus: blocked\n<cas-worker-action kind=\"status\" worker=\"w\"></cas-worker-action>"), None, DeliveryClass::Wake));
        for (source, class) in [("lifecycle:1", DeliveryClass::State), ("lifecycle-wake:1", DeliveryClass::Wake)] {
            cases.push((source, format!("{QUIET_MESSAGE_MARKER}\n<task-lifecycle transition=\"task_blocked\" task_id=\"cas-x\" new=\"blocked\" occurrence=\"{at}\">wait</task-lifecycle>"), None, class));
        }
        let mut wakes = Vec::new();
        let mut state = Vec::new();
        for (index, (source, mut body, notice, class)) in cases.into_iter().enumerate() {
            if let Some((kind, context)) = notice {
                let n = notices.notify("supervisor", "supervisor_notice", &serde_json::json!({"kind":kind,"context":context}).to_string(), NotificationPriority::Normal).unwrap();
                body = format!("<cas-supervisor-notice kind=\"{kind}\" notification_id=\"{n}\">\n{body}\n</cas-supervisor-notice>");
            }
            let origin = if source == "worker" { QueueOrigin::RegisteredAgent { agent_id:"w".into() } } else { QueueOrigin::Daemon };
            let id = match queue.enqueue_idempotent(source, "supervisor", &body, Some("session"), None, None, &format!("case-{index}"), Some(&origin)).unwrap() {
                EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
            };
            let stored = queue.conn.lock().unwrap().query_row("SELECT kind FROM prompt_queue WHERE id=?1", [id], |row| row.get::<_, Option<String>>(0)).unwrap();
            assert_eq!(delivery_class(stored.as_deref().unwrap_or("wake")), class);
            if let Some(expected) = default_facts.get(&(source, body.clone())) {
                assert_eq!(stored.as_deref(), Some(expected.as_str()), "{source}");
                assert!(matches!(queue.enqueue_idempotent(source, "supervisor", &body, Some("session"), None, None,
                    &format!("case-{index}"), Some(&origin)).unwrap(), EnqueueIdempotentResult::AlreadyExists(existing) if existing == id));
                let count: i64 = queue.conn.lock().unwrap().query_row("SELECT COUNT(*) FROM prompt_queue WHERE id=?1 AND kind=?2
                    AND json_extract(attribution_json,'$.delivery_classification.default_wake')=1
                    AND json_extract(attribution_json,'$.delivery_classification.kind')=kind
                    AND json_extract(attribution_json,'$.delivery_classification.source')=source",
                    params![id, expected], |row| row.get(0)).unwrap();
                assert_eq!(count, 1);
            }
            match class { DeliveryClass::Wake => wakes.push(id), _ => state.push(id) }
        }
        for (index, status) in ["rejected", "supervisor_call", "approved", "decision"].iter().enumerate() {
            let n = notices.notify("supervisor", "supervisor_notice", &serde_json::json!({"kind":"premerge_verification","context":{"delivery_status":status,"task_id":"cas-x","branch_tip":"a".repeat(40)}}).to_string(), NotificationPriority::Normal).unwrap();
            let body = format!("<cas-supervisor-notice kind=\"premerge_verification\" notification_id=\"{n}\">\nverdict\n</cas-supervisor-notice>");
            let id = match queue.enqueue_idempotent("director", "supervisor", &body, Some("session"), None, None, &format!("verdict-{index}"), Some(&QueueOrigin::Daemon)).unwrap() {
                EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
            };
            wakes.push(id);
        }
        let operator = queue.enqueue_operator_message("commander", "supervisor", "operator instruction", Some("session"), None, None, false,
            None, &OperatorStamp { operator:"Operator".into(), device_id:"paired".into(), device_label:"phone".into(),
                scopes:vec!["message:send".into()], verified:true }).unwrap().id();
        wakes.push(operator);
        let mut operator_actions = Vec::new();
        for kind in ["ask", "blocker", "secret"] {
            let body = serde_json::json!({"schema_version":2,"reply_to":null,"message":"Please respond", "summary":"DEPLOY_KEY",
                "device_id":"*","kind":kind,"attachments":[]}).to_string();
            let id = queue.enqueue_urgent_with_outcome("supervisor", "operator", &body, Some("session"), None, None, false,
                Some(&QueueOrigin::RegisteredAgent { agent_id:"supervisor".into() })).unwrap().id();
            queue.stamp_operator_reply(id, kind, &[]).unwrap();
            operator_actions.push(id);
        }
        let replies = queue.peek_operator_replies("session", 100).unwrap();
        assert_eq!(replies.iter().map(|row| row.id).collect::<Vec<_>>(), operator_actions);
        assert!(replies.iter().all(|row| delivery_class(row.kind.as_deref().unwrap()) == DeliveryClass::Wake));
        assert_eq!(queue.peek_for_targets(&["supervisor"], Some("session"), 100).unwrap().iter().map(|row| row.id).collect::<Vec<_>>(), wakes);
        assert_eq!(queue.count_unseen_for_recipient("supervisor", Some("session")).unwrap(), wakes.len());
        let rows = queue.surface_for_recipient_within_budget("supervisor", Some("session"), HookDrain::Unseen, 100, 100_000).unwrap().rows;
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), wakes);
        assert!(queue.surface_for_recipient_within_budget("supervisor", Some("session"), HookDrain::NoticeDigest, 100, 100_000).unwrap().rows.is_empty());
        assert_eq!(queue.poll_named_for_recipient("supervisor", Some("session"), &state).unwrap().len(), state.len());
        assert_eq!(delivery_class("unknown-future-kind"), DeliveryClass::Wake);

        let old = match queue.enqueue_idempotent("task-assignment", "worker", &format!("{QUIET_MESSAGE_MARKER}\nold assignment"),
            Some("session"), None, None, "upgrade", Some(&QueueOrigin::Daemon)).unwrap() {
            EnqueueIdempotentResult::Created(id) | EnqueueIdempotentResult::AlreadyExists(id) => id,
        };
        assert!(!queue.peek_for_targets(&["worker"], Some("session"), 100).unwrap().iter().any(|row| row.id == old));
        assert!(queue.rewrite_pending(old, "<cas-assignment task_id=\"cas-x\" intent=\"continue\">Continue cas-x.</cas-assignment>", None).unwrap());
        assert!(queue.peek_for_targets(&["worker"], Some("session"), 100).unwrap().iter().any(|row| row.id == old));

        let origin = QueueOrigin::RegisteredAgent { agent_id:"w".into() };
        let ready = queue.enqueue_worker_action_with_outcome("worker", "supervisor", "Need a decision.\n<cas-worker-action kind=\"ready\" worker=\"w\"></cas-worker-action>",
            "w", "session", None, None, false, &origin).unwrap().id();
        for body in ["status: in_progress\nfolded update".to_string(), format!("{QUIET_MESSAGE_MARKER}\nstatus: in_progress\nfolded update")] {
            let folded = queue.enqueue_worker_action_with_outcome("worker", "supervisor", &format!("{body}\n<cas-worker-action kind=\"status\" worker=\"w\"></cas-worker-action>"),
                "w", "session", None, None, false, &origin).unwrap().id();
            let rows = queue.peek_for_targets(&["supervisor"], Some("session"), 100).unwrap();
            assert!(rows.iter().any(|row| row.id == folded));
            assert!(!rows.iter().any(|row| row.id == ready));
        }
    }
}
