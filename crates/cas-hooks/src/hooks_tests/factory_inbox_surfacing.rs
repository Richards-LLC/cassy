//! `factory_inbox_surfacing` tests that need nothing from the `cas` application.

use cas_store::PromptQueueStore;
use tempfile::TempDir;
use crate::handlers::handle_user_prompt_submit;
use crate::test_env_guard::TestEnvGuard;
use crate::test_fixtures::factory_inbox_surfacing::*;

/// Session isolation must hold on the surfacing path exactly as it does on the
/// drain: another factory session's mail is not this worker's mail.
#[test]
fn another_sessions_message_is_not_surfaced() {
    let mut env = TestEnvGuard::temp_home();
    worker_env(&mut env);
    let temp = TempDir::new().unwrap();
    let store = store_at(&temp);
    store
        .enqueue_with_session(
            "supervisor",
            WORKER,
            "other lane work",
            "a-different-session",
        )
        .unwrap();

    let output = handle_user_prompt_submit(&input("worker"), Some(temp.path())).unwrap();
    let surfaced = output
        .user_prompt_context()
        .is_some_and(|c| c.contains("other lane work"));
    assert!(!surfaced, "cross-session leakage on the surfacing path");
}

/// A non-factory session must be untouched: no identity, no queue read, no
/// injected context. This handler also runs for every solo Claude session.
#[test]
fn a_non_factory_session_surfaces_nothing() {
    let mut env = TestEnvGuard::temp_home();
    worker_env(&mut env);
    env.remove("CAS_AGENT_ROLE");
    let temp = TempDir::new().unwrap();
    let store = store_at(&temp);
    store
        .enqueue_with_session("supervisor", WORKER, "factory-only traffic", SESSION)
        .unwrap();

    let mut solo = input("worker");
    solo.agent_role = None;
    let output = handle_user_prompt_submit(&solo, Some(temp.path())).unwrap();
    let surfaced = output
        .user_prompt_context()
        .is_some_and(|c| c.contains("factory-only traffic"));
    assert!(!surfaced, "a solo session must not drain factory queues");
}

/// cas-7ce4: after cas-b5ad a busy Claude worker sees a claimed message at a
/// tool boundary, and Claude Code then renders the teams copy it held as the
/// next turn's teammate message. That turn must say the message was already
/// shown, by its `[cas #N …]` id, so the worker does not treat it as new; a
/// teams copy of a message never shown gets no such note.
#[test]
fn a_teams_copy_of_a_message_already_surfaced_mid_turn_is_marked_as_already_shown_cas_7ce4() {
    let mut env = TestEnvGuard::temp_home();
    worker_env(&mut env);
    let temp = TempDir::new().unwrap();
    let cas_root = crate::store::init_cas_dir(temp.path()).unwrap();
    let store = store_at_root(&cas_root);
    let mut worker = ClaudeTeamsWorkerDouble::new(&cas_root);

    let shown = store
        .enqueue_with_session("supervisor", WORKER, "Take (B), but keep the flag operator-only.", SESSION)
        .unwrap();
    assert!(store.claim_recipient_transport(shown, WORKER).unwrap());
    store.record_deferred_inbox(shown, 0).unwrap();
    // The tool boundary surfaced it mid-turn (cas-b5ad).
    let surfaced = store
        .surface_unseen_for_recipient_delivered_after(
            WORKER,
            Some(SESSION),
            10,
            chrono::Utc::now() - chrono::Duration::minutes(1),
        )
        .unwrap();
    assert_eq!(surfaced.len(), 1);

    worker.teams_inbox.push_back(format!(
        "[cas #{shown} supervisor-authored 40s first]\n\nTake (B), but keep the flag operator-only."
    ));
    let repeat = worker.next_teammate_turn().unwrap();
    assert!(repeat.contains(&format!("#{shown}")), "{repeat}");
    assert!(repeat.contains("already shown"), "{repeat}");
    assert_eq!(repeat.matches("Take (B), but keep the flag operator-only.").count(), 1, "{repeat}");

    // Claimed for the teams transport and never surfaced by a hook. It is
    // claimed after the last tool call: since cas-a1ed a tool call would
    // surface a held claim, and its copy would then rightly read as shown.
    let unseen = store
        .enqueue_with_session("supervisor", WORKER, "Also rebase onto the new tip.", SESSION)
        .unwrap();
    assert!(store.claim_recipient_transport(unseen, WORKER).unwrap());
    store.record_deferred_inbox(unseen, 0).unwrap();

    worker.teams_inbox.push_back(format!(
        "[cas #{unseen} supervisor-authored 5s first]\n\nAlso rebase onto the new tip."
    ));
    let fresh = worker.next_teammate_turn().unwrap();
    assert!(!fresh.contains("already shown"), "{fresh}");
}

/// cas-a1ed: a held Teams copy that Claude Code did render as a turn (message
/// 4189912 at 22:16:37Z, a UserPromptSubmit-served teammate turn) is recorded
/// as surfaced by that turn. It stays out of later turns' tool boundaries, and
/// the row stops looking undelivered.
#[test]
fn a_teams_copy_rendered_as_a_turn_is_recorded_and_not_shown_again_cas_a1ed() {
    let mut env = TestEnvGuard::temp_home();
    worker_env(&mut env);
    let mut worker = BusyClaudeWorker::new();
    worker.start_turn("turn-1", chrono::Utc::now() - chrono::Duration::minutes(10), "resume cas-223f");
    let body = "Decision: drop FactoryJobs and use submit_external.";
    let id = worker.supervisor_decides(body);

    let teammate_turn = format!(
        "<teammate-message teammate_id=\"supervisor\" summary=\"Decision\">\n[cas #{id} supervisor-authored 0s first]\n\n{body}\n</teammate-message>"
    );
    let mut turn = worker.hook.clone();
    turn.hook_event_name = "UserPromptSubmit".into();
    turn.user_prompt = Some(teammate_turn.clone());
    let output = handle_user_prompt_submit(&turn, Some(&worker.cas_root)).unwrap();
    let rendered = output.user_prompt_context().unwrap_or_default();
    assert!(!rendered.contains(body), "the turn already carries the body: {rendered}");
    assert_eq!(
        worker.receipt(id),
        Some(cas_store::SurfacingSource::HookSurfaced),
        "a body rendered into a turn is surfaced, not merely claimed"
    );

    worker.start_turn("turn-3", chrono::Utc::now(), "continue");
    let later = worker.call_tool(1024).unwrap_or_default();
    assert!(!later.contains(body), "a rendered copy is not shown a second time: {later}");
}

/// cas-a1ed review H1: a row whose body the daemon is typing into the pane
/// (claimed, not yet stamped Delivered) is not a held Teams copy. A tool call
/// deep in a long turn, where the hook cannot place the turn, must not show it
/// a second time.
#[test]
fn a_tool_call_does_not_replay_a_body_being_typed_into_the_pane_cas_a1ed() {
    let mut env = TestEnvGuard::temp_home();
    worker_env(&mut env);
    let mut worker = BusyClaudeWorker::new();
    worker.start_turn("turn-1", chrono::Utc::now() - chrono::Duration::minutes(25), "resume cas-d757");
    assert!(worker.call_tool(512 * 1024).is_none());

    let body = "Urgent: stop and rebase now.";
    let id = worker
        .store
        .enqueue_urgent("supervisor", WORKER, body, Some(SESSION), None, None, true)
        .unwrap();
    assert!(worker.store.claim_recipient_transport(id, WORKER).unwrap());
    let plain = worker.store.enqueue_with_session("supervisor", WORKER, "typed via PTY", SESSION).unwrap();
    assert!(worker.store.claim_recipient_transport(plain, WORKER).unwrap());

    let shown = worker.call_tool(16 * 1024).unwrap_or_default();
    assert!(!shown.contains(body) && !shown.contains("typed via PTY"), "{shown}");
    assert_eq!(worker.receipt(id), Some(cas_store::SurfacingSource::TransportClaimed));
    assert_eq!(worker.receipt(plain), Some(cas_store::SurfacingSource::TransportClaimed));
}

/// cas-6ccb review: an acknowledgement in any form ends the repeat:
/// message_ack, a reply with in_reply_to (which acks the row), or a later
/// message to the sender that implies a reply (`assumed_seen`).
#[test]
fn cas_6ccb_a_reply_to_the_sender_ends_the_repeat() {
    let mut env = TestEnvGuard::temp_home();
    worker_env(&mut env);
    let (_temp, cas_root) = teams_member_root();
    let store = store_at_root(&cas_root);
    let mut worker = ClaudeTeamsWorkerDouble::new(&cas_root);

    worker.start_turn("working through cas-x");
    let answered = "Which epic should this target?";
    store.enqueue_with_session("supervisor", WORKER, answered, SESSION).unwrap();
    assert_eq!(store.poll_unseen_for_recipient(WORKER, Some(SESSION), 10).unwrap().len(), 1);
    // The worker answers the supervisor (reply inference, cas-dcf2).
    let reply_at = chrono::Utc::now();
    store
        .ack_delivered_for_recipient(&[WORKER], &["supervisor"], Some(SESSION), reply_at)
        .unwrap();

    worker.start_later_turns();
    let next_turn = worker.take_turn("continuing my work");
    assert!(!next_turn.contains(answered), "{next_turn}");
}
