//! cas-2961: a worker's direct reply reaches an idle supervisor.
//!
//! Modelled on gabber message 2868195: the worker's task was parked at a tip
//! that had already landed, and its `status: ready` named a new tip (PR #4200).
//! CAS bound the reply to the parked anchor, filed it as a supervisor digest,
//! and nothing woke the supervisor for 8 h.
//! `crates/cas-factory-runtime/src/factory/daemon/runtime/worker_reply_wake_tests.rs` keeps the fixtures; these tests need the installed program.

use crate::ui::factory::daemon::FactoryDaemon;
use crate::ui::factory::daemon::runtime::test_mcp_hooks::test_hooks;
use rmcp::handler::server::wrapper::Parameters;

const WORKER: &str = "patient-cheetah-32";

const TASK: &str = "cas-21f1";

const PARKED_TIP: &str = "30287d77e474647ea8909f9219818cdfcd249e78";

/// A same-session worker whose parked delivery has already landed.
fn worker_with_landed_park(daemon: &FactoryDaemon) {
    let cas_dir = daemon.app.cas_dir();
    let mut worker =
        cas_types::Agent::new_with_role("worker-id".into(), WORKER.into(), cas_types::AgentRole::Worker);
    worker.factory_session = Some(daemon.session_name.clone());
    crate::store::open_agent_store(cas_dir).unwrap().register(&worker).unwrap();
    let mut task = cas_types::Task::new(TASK.into(), "conversation stage guard".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.assignee = Some(WORKER.into());
    task.deliverables.factory_branch_anchor = Some(PARKED_TIP.into());
    task.deliverables.green_merge_commit = Some("75e0297b77a45ac5190201821a991d9fa61b7133".into());
    crate::store::open_task_store(cas_dir).unwrap().add(&task).unwrap();
}

/// Send `kind=ready` through the real coordination tool, as the worker.
async fn worker_ready(daemon: &FactoryDaemon, body: &str) -> i64 {
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let service = test_hooks().service_for(&cas_dir, "worker-id".into());
    let request: cas_mcp::types::CoordinationRequest = serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "kind": "ready", "task_id": TASK,
        "summary": "Guard entry fixed: PR #4200", "message": body,
    }))
    .unwrap();
    service.coordination(Parameters(request)).await.unwrap();
    rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
        .query_row("SELECT MAX(id) FROM prompt_queue WHERE instr(prompt, ?) > 0", [body], |row| row.get(0))
        .expect("the ready row is queued")
}

fn age(daemon: &FactoryDaemon, id: i64, secs: i64) {
    rusqlite::Connection::open(daemon.app.cas_dir().join("cas.db")).unwrap().execute(
        "UPDATE prompt_queue SET created_at=?1, next_attempt_at=?1 WHERE id=?2",
        rusqlite::params![(chrono::Utc::now() - chrono::Duration::seconds(secs)).to_rfc3339(), id],
    ).unwrap();
}

async fn wake_attempt(daemon: &mut FactoryDaemon, id: i64) -> cas_store::WakeAttempt {
    daemon.process_prompt_queue().await.unwrap();
    crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes(daemon).await;
    crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap()
        .message_delivery_report(id).unwrap().unwrap().wake_attempt
}

#[tokio::test(flavor = "current_thread")]
async fn a_ready_naming_a_new_tip_wakes_the_idle_supervisor_cas_2961() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = crate::ui::factory::daemon::runtime::peer_mailbox_wake_tests::peer_fixture().await;
    worker_with_landed_park(&daemon);
    let id = worker_ready(&daemon, "status: ready\ntip: 0df66f60a6f180bbaa119d0d2b9d0eaebc0a655d on factory/patient-cheetah-32-guard-entry; worktree: clean\nci: PR #4200 to the epic just opened\nneed: merge #4200 into the epic").await;
    // Past the directed-message burst debounce, well inside 30 s.
    age(&daemon, id, 21);
    assert_eq!(wake_attempt(&mut daemon, id).await, cas_store::WakeAttempt::Fired,
        "a new delivery's ready must wake the idle supervisor with the whole message");
}

#[tokio::test(flavor = "current_thread")]
async fn a_landed_worker_ready_stays_state_after_the_alarm_threshold_cas_2961() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = crate::ui::factory::daemon::runtime::peer_mailbox_wake_tests::peer_fixture().await;
    worker_with_landed_park(&daemon);
    let id = worker_ready(&daemon, &format!("status: ready\ntip: {PARKED_TIP} on factory/patient-cheetah-32-cas-21f1")).await;
    age(&daemon, id, 21);
    assert_eq!(wake_attempt(&mut daemon, id).await, cas_store::WakeAttempt::NotAttempted, "landed evidence has no wake of its own");
    age(&daemon, id, 10 * 60 + 1);
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
    let supervisor = daemon.app.supervisor_name().to_string();
    let alarm = || crate::ui::factory::daemon::runtime::queue_and_events::delivery_attention::escalate_undelivered_supervisor_relays(
        &cas_dir, queue.as_ref(), &daemon.session_name, &supervisor, "Claude", chrono::Utc::now());
    assert!(alarm().is_empty());
    assert_eq!(wake_attempt(&mut daemon, id).await, cas_store::WakeAttempt::NotAttempted);
    let named = queue.poll_named_for_recipient(&supervisor, Some(&daemon.session_name), &[id]).unwrap();
    assert_eq!(named.iter().map(|row| row.id).collect::<Vec<_>>(), vec![id]);
}

/// cas-922d: a worker's ask is the conversation. Its seventh in an hour must
/// not wait for the sender-pair cap, and it skips the 20 s burst debounce, so
/// an idle supervisor wakes on the first pass.
#[tokio::test(flavor = "current_thread")]
async fn a_capped_worker_ask_wakes_the_idle_supervisor_at_once_cas_922d() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, mut daemon) = crate::ui::factory::daemon::runtime::peer_mailbox_wake_tests::peer_fixture().await;
    let cas_dir = daemon.app.cas_dir().to_path_buf();
    let mut worker =
        cas_types::Agent::new_with_role("worker-id".into(), WORKER.into(), cas_types::AgentRole::Worker);
    worker.factory_session = Some(daemon.session_name.clone());
    crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
    let spent = chrono::Utc::now() - chrono::Duration::minutes(10);
    for lead in 0..6 {
        crate::supervisor_message_wakes::record(&cas_dir, 900_000 + lead, daemon.app.supervisor_name(),
            &["worker-id".to_string()], spent, spent).unwrap();
    }
    let service = test_hooks().service_for(&cas_dir, "worker-id".into());
    let request: cas_mcp::types::CoordinationRequest = serde_json::from_value(serde_json::json!({
        "action": "message", "target": "supervisor", "kind": "ask",
        "summary": "Which base?", "message": "Should cas-922d start from origin/main or the parked branch?",
    }))
    .unwrap();
    service.coordination(Parameters(request)).await.unwrap();
    let id: i64 = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
        .query_row("SELECT MAX(id) FROM prompt_queue WHERE instr(prompt, 'origin/main or the parked') > 0", [], |row| row.get(0))
        .expect("the ask is queued");
    assert_eq!(wake_attempt(&mut daemon, id).await, cas_store::WakeAttempt::Fired);
}

/// Send as a registered worker through the real coordination tool. Returns
/// the queue row and the send result.
async fn worker_sends(cas_dir: &std::path::Path, sender: &str, fields: serde_json::Value) -> (i64, String) {
    let body = fields["message"].as_str().unwrap().to_string();
    let mut request = serde_json::json!({"action": "message", "target": "supervisor", "summary": "Review of cas-21f1"});
    request.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    let sent = test_hooks().service_for(cas_dir, sender.into())
        .coordination(Parameters(serde_json::from_value(request).unwrap())).await.unwrap();
    assert_ne!(sent.is_error, Some(true), "{sent:?}");
    let receipt = sent.content.iter().filter_map(|c| c.as_text().map(|t| t.text.clone())).collect();
    let id = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap()
        .query_row("SELECT MAX(id) FROM prompt_queue WHERE instr(prompt, ?) > 0", [body], |row| row.get(0))
        .expect("the message is queued");
    (id, receipt)
}

/// GH #2949: a worker's finished review waited 29 minutes for an idle Codex
/// supervisor: never selected, no wake attempt, until an operator turn's hook
/// showed it. The store files a quiet note and a non-blocked `kind=status` as
/// state, which no daemon pass selects. An actionable status (its `need:` asks
/// the supervisor to act) and an answer each wake the idle supervisor once.
/// A receipt, a wake=false status with a real need and routine status stay
/// quiet, and the later hook showing them is reported as passive, never as
/// their wake.
///
/// cas-88792539: a QA handoff whose status says `need: none` stays routine even
/// when its prose asks for a supervisor step. Its send result names the route
/// that wakes, and the same worker taking that route wakes the supervisor once.
#[tokio::test(flavor = "current_thread")]
async fn an_actionable_review_wakes_the_idle_codex_supervisor_once_gh_2949() {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::{fixture_child, fixture_for};
    if !fixture_child("factory_app_tests::worker_reply_wake::an_actionable_review_wakes_the_idle_codex_supervisor_once_gh_2949") {
        return;
    }
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    // A fresh idle pane each: the current answer control, then the #2949 fix.
    let handoff = "status: partial\nproof: qa-evidence.md, 6 of 6 rows PASS\nneed: none\nPlease record the QA receipt for cas-21f1; only the supervisor can.";
    let actionable = [
        ("worker-id", serde_json::json!({"kind": "answer",
            "message": "Review of cas-21f1: REQUEST CHANGES. The guard misses the parked anchor."}), 0, "immediate"),
        ("worker-id", serde_json::json!({"kind": "status",
            "message": "status: partial\nneed: direct the author to repair the cas-21f1 guard on the existing worker"}), 21, "debounced"),
        ("routine-id", serde_json::json!({"kind": "ask", "message": handoff}), 0, "immediate"),
    ];
    for (sender, fields, debounce_age, request) in actionable {
        let (root, mut daemon) = fixture_for(cas_mux::SupervisorCli::Codex).await;
        env.set("CAS_FACTORY_SESSION", &daemon.session_name);
        let cas_dir = daemon.app.cas_dir().to_path_buf();
        // One sender per status control: a pending status from the same
        // worker folds into its next one and loses its own id.
        for (id, name) in [("worker-id", WORKER), ("quiet-id", "quiet-heron-5"), ("routine-id", "steady-otter-7")] {
            let mut worker = cas_types::Agent::new_with_role(id.into(), name.into(), cas_types::AgentRole::Worker);
            worker.factory_session = Some(daemon.session_name.clone());
            crate::store::open_agent_store(&cas_dir).unwrap().register(&worker).unwrap();
        }
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let report = |id| queue.message_delivery_report(id).unwrap().unwrap();
        let sends = [
            worker_sends(&cas_dir, "worker-id", serde_json::json!({
                "kind": "receipt", "message": "Review receipt: started reviewing cas-21f1."})).await,
            worker_sends(&cas_dir, "quiet-id", serde_json::json!({"kind": "status", "wake": false,
                "message": "status: partial\nneed: approve the cas-21f1 review scope when convenient"})).await,
            worker_sends(&cas_dir, "routine-id", serde_json::json!({
                "kind": "status", "message": handoff})).await,
        ];
        assert_eq!(sends.each_ref().map(|(_, receipt)| receipt.contains("kind=ask")), [false, false, true], "{sends:?}");
        let quiet = sends.map(|(id, _)| id);
        for quiet in quiet {
            age(&daemon, quiet, debounce_age);
        }
        let (id, receipt) = worker_sends(&cas_dir, sender, fields).await;
        assert!(!receipt.contains("kind=ask"), "{receipt}");
        age(&daemon, id, debounce_age);
        wake_fires(&mut daemon, id).await;
        let input = std::fs::read_to_string(root.path().join("input")).unwrap();
        assert_eq!(input.matches(&format!("(msg {id})")).count(), 1, "one wake for #{id}: {input:?}");
        for quiet in quiet {
            let row = report(quiet);
            assert!(!input.contains(&format!("(msg {quiet})")), "{input:?}");
            assert_eq!((row.selected_at, row.wake_attempt), (None, cas_store::WakeAttempt::NotAttempted), "{row:?}");
        }
        assert!(supervisor_status(&cas_dir, id).await.contains(&format!("wake_request: {request}")));

        // The operator's next turn: its hook shows the quiet rows passively.
        env.set("CAS_AGENT_ROLE", "supervisor");
        env.set("CAS_AGENT_NAME", daemon.app.supervisor_name());
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let hook = cas_core::hooks::types::HookInput {
            session_id: "gh-2949-supervisor".into(),
            cwd: root.path().to_string_lossy().into_owned(),
            hook_event_name: "UserPromptSubmit".into(),
            user_prompt: Some("status?".into()),
            agent_role: Some("supervisor".into()),
            ..Default::default()
        };
        let turn = test_hooks().handle_user_prompt_submit(&hook, Some(cas_dir.as_path())).unwrap();
        let shown = turn.user_prompt_context().unwrap_or_default();
        for (quiet, stored) in quiet.into_iter().zip(["supervisor_digest:quiet", "supervisor_digest:quiet", "agent_msg:status"]) {
            assert!(shown.contains(&format!("#{quiet} ")), "{shown}");
            assert_eq!(report(quiet).wake_attempt, cas_store::WakeAttempt::NotAttempted, "a hook receipt is not a wake attempt");
            let text = supervisor_status(&cas_dir, quiet).await;
            let request = format!("wake_request: state (state:{stored})");
            for expected in [request.as_str(), "attempted no wake", "passive_surfacing:", "that turn was not its wake"] {
                assert!(text.contains(expected), "{expected}: {text}");
            }
            assert!(!text.contains("started with this message"), "{text}");
            assert!(!text.contains("sender settings unknown"), "{text}");
        }

        // Retirement leaves the routine status and its hook receipt in the queue.
        crate::store::open_agent_store(&cas_dir).unwrap().unregister("routine-id").unwrap();
        let retired = supervisor_status(&cas_dir, quiet[2]).await;
        for expected in [
            "wake_request: state (state:agent_msg:status)", "sender settings unknown",
            "attempted no wake", "passive_surfacing:",
        ] {
            assert!(retired.contains(expected), "{expected}: {retired}");
        }
    }
}

/// Pass until `id`'s wake fires within the bound, then a few more passes.
async fn wake_fires(daemon: &mut FactoryDaemon, id: i64) {
    use crate::ui::factory::daemon::runtime::supervisor_single_turn_tests::settle_injected_writes;
    let queue = crate::store::open_prompt_queue_store(daemon.app.cas_dir()).unwrap();
    let fired = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while queue.message_delivery_report(id).unwrap().unwrap().wake_attempt != cas_store::WakeAttempt::Fired {
            daemon.process_prompt_queue().await.unwrap();
            settle_injected_writes(daemon).await;
            tokio::task::yield_now().await;
        }
    }).await;
    assert!(fired.is_ok(), "#{id} wakes the idle supervisor: {:?}", queue.message_delivery_report(id).unwrap());
    for _ in 0..3 {
        daemon.process_prompt_queue().await.unwrap();
        settle_injected_writes(daemon).await;
    }
}

async fn supervisor_status(cas_dir: &std::path::Path, id: i64) -> String {
    let result = test_hooks().service_for(cas_dir, "single-sup".into()).coordination(Parameters(
        serde_json::from_value(serde_json::json!({"action": "message_status", "notification_id": id})).unwrap(),
    )).await.unwrap();
    result.content.iter().filter_map(|c| c.as_text().map(|t| t.text.clone())).collect()
}

/// GH #1780 part 1: answering a supervisor's ask must not require the worker
/// to repeat kind=answer. Unsolicited status from that same worker stays capped.
#[tokio::test(flavor = "current_thread")]
async fn a_capped_workers_linked_reply_wakes_the_supervisor_cas_6c32() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for kind in [None, Some("status")] {
        let (_root, mut daemon) = crate::ui::factory::daemon::runtime::peer_mailbox_wake_tests::peer_fixture().await;
        worker_with_landed_park(&daemon);
        let cas_dir = daemon.app.cas_dir().to_path_buf();
        let spent = chrono::Utc::now() - chrono::Duration::minutes(10);
        for lead in 0..6 {
            crate::supervisor_message_wakes::record(
                &cas_dir, 900_000 + lead, daemon.app.supervisor_name(),
                &["worker-id".to_string()], spent, spent,
            ).unwrap();
        }
        let service = |agent: &str| test_hooks().service_for(&cas_dir, agent.into());
        let conn = rusqlite::Connection::open(cas_dir.join("cas.db")).unwrap();
        let queue = crate::store::open_prompt_queue_store(&cas_dir).unwrap();
        let session = daemon.session_name.clone();
        let supervisor = daemon.app.supervisor_name().to_string();
        let agents = crate::store::open_agent_store(&cas_dir).unwrap().list(None).unwrap();
        let held_by_policy = |id| {
            let mut rows = vec![queue.queued_prompt(id).unwrap().unwrap()];
            let mut facts = std::collections::HashMap::from([(id, crate::ui::factory::daemon::runtime::queue_and_events::RowFacts::default())]);
            crate::supervisor_message_wakes::schedule(
                &cas_dir, &session, &supervisor, &agents, &mut rows, &mut facts,
                chrono::Utc::now() + chrono::Duration::seconds(21),
            ).unwrap();
            rows.is_empty()
        };
        let last_row = |body: &str| conn.query_row(
            "SELECT MAX(id) FROM prompt_queue WHERE instr(prompt, ?1) > 0", [body], |row| row.get::<_, i64>(0),
        ).unwrap();
        let evidence = "The updated evidence is art-a757ae0e.";
        let worker = service("worker-id");
        let request = |reply_to: Option<i64>| {
            serde_json::from_value(serde_json::json!({
                "action": "message", "target": "supervisor", "kind": kind,
                "in_reply_to": reply_to, "summary": "Updated evidence",
                "message": evidence,
            })).unwrap()
        };
        worker.coordination(Parameters(request(None))).await.unwrap();
        let unsolicited = last_row(evidence);
        assert!(held_by_policy(unsolicited), "unsolicited {kind:?} traffic stays capped");
        worker.coordination(Parameters(request(Some(unsolicited)))).await.unwrap();
        let thread_reference = last_row(evidence);
        assert!(held_by_policy(thread_reference),
            "citing the worker's own {kind:?} message grants no answer authority");

        let instruction = serde_json::from_value(serde_json::json!({
            "action": "message", "target": WORKER,
            "summary": "Continue work", "message": "Continue the assigned implementation.",
        })).unwrap();
        service("local-sup").coordination(Parameters(instruction)).await.unwrap();
        let instructed = last_row("Continue the assigned implementation.");
        for attempt in 0..2 {
            let mut status: cas_mcp::types::CoordinationRequest = request(Some(instructed));
            if attempt == 1 {
                status.kind = Some("answer".into());
            }
            let body = format!("{evidence} Instruction update {attempt}.");
            status.message = Some(body.clone());
            worker.coordination(Parameters(status)).await.unwrap();
            let update = last_row(&body);
            assert!(held_by_policy(update),
                "repeated {kind:?} replies to non-ask instructions stay capped");
        }
        let ask_request = |body: &str| serde_json::from_value(serde_json::json!({
            "action": "message", "target": WORKER, "kind": "ask",
            "summary": "Evidence needed", "message": body,
        })).unwrap();
        // Answer authority must not override an explicit delivery opt-out.
        for receipt in [false, true] {
            let body = format!("Which evidence for quiet reply {receipt}?");
            service("local-sup").coordination(Parameters(ask_request(&body))).await.unwrap();
            let asked = last_row(&body);
            let mut quiet: cas_mcp::types::CoordinationRequest = request(Some(asked));
            if receipt {
                quiet.kind = Some("receipt".into());
            } else {
                quiet.wake = Some(false);
            }
            worker.coordination(Parameters(quiet)).await.unwrap();
            let quiet_answer = last_row(evidence);
            assert!(held_by_policy(quiet_answer),
                "linked {kind:?} reply stays quiet with receipt={receipt}");
        }
        let body = "Which artifact contains the updated evidence?";
        service("local-sup").coordination(Parameters(ask_request(body))).await.unwrap();
        let asked = last_row(body);
        worker.coordination(Parameters(request(Some(asked)))).await.unwrap();
        let answer = last_row(evidence);
        let mut attempt = wake_attempt(&mut daemon, answer).await;
        let report = queue.message_delivery_report(answer).unwrap().unwrap();
        // Selection and the durable transport claim can land on successive
        // daemon passes. A policy hold must still fail the first-answer check.
        if attempt == cas_store::WakeAttempt::NotAttempted
            && report.stage == cas_store::DeliveryStage::Selected
            && report.retry.next_attempt_at.is_none()
        {
            attempt = wake_attempt(&mut daemon, answer).await;
        }
        assert_eq!(attempt, cas_store::WakeAttempt::Fired,
            "linked {kind:?} answer must bypass the cap and burst debounce: {:?}",
            queue.message_delivery_report(answer).unwrap());
        for attempt in 0..2 {
            let mut repeated: cas_mcp::types::CoordinationRequest = request(Some(asked));
            if attempt == 1 {
                repeated.kind = Some("answer".into());
            }
            let body = format!("{evidence} Repeated answer {attempt}.");
            repeated.message = Some(body.clone());
            worker.coordination(Parameters(repeated)).await.unwrap();
            let id = last_row(&body);
            assert!(held_by_policy(id), "only the first {kind:?} answer to an ask gets a cap exemption");
        }
    }
}
