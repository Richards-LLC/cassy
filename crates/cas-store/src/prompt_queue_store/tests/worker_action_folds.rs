//! Worker action folds: one pending wake per worker, never fewer messages,
//! and each message's own wake intent (cas-6021, GH #2949).

use super::*;

/// cas-6021 review: folding never loses or duplicates a message. An
/// empty or identical body is absorbed rather than repeated, a body
/// that would overflow the fold stays pending on its own, and a fold of
/// quiet messages stays quiet while a mixed one carries no raw marker.
#[test]
fn worker_action_folds_absorb_overflow_and_keep_quiet_cas_6021() {
    let (_temp, store) = create_test_store();
    let origin = QueueOrigin::RegisteredAgent { agent_id: "worker-agent-id".into() };
    let envelope = "<cas-worker-action kind=\"status\" worker=\"swift-fox\"></cas-worker-action>";
    let send = |body: &str| {
        let prompt = if body.is_empty() { envelope.to_string() } else { format!("{body}\n\n{envelope}") };
        match store
            .enqueue_worker_action_with_outcome(
                "swift-fox", "cosmic-bear-43", &prompt, "swift-fox", "session-1",
                Some("status"), None, false, &origin,
            )
            .unwrap()
        {
            EnqueueOutcome::Created(id) => id,
            other => panic!("{other:?}"),
        }
    };
    let row = |id: i64| -> (String, bool) {
        let conn = store.conn.lock().unwrap();
        conn.query_row(
            "SELECT prompt, processed_at IS NULL FROM prompt_queue WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    };
    let quiet = QUIET_MESSAGE_MARKER;

    // An identical body and an empty one are absorbed, not repeated.
    let first = send("same question");
    let second = send("same question");
    assert!(!row(first).1, "the identical body is superseded");
    assert_eq!(row(second).0, format!("same question\n\n{envelope}"));
    let empty = send("");
    let after_empty = send("next");
    assert!(!row(empty).1);
    assert!(!row(after_empty).0.contains(&empty.to_string()), "{}", row(after_empty).0);

    // A body too large to fold stays pending on its own.
    let large = send(&"x".repeat(7_000));
    let small = send(&"y".repeat(2_000));
    assert!(row(large).1, "an unfoldable body is left pending, never dropped");
    assert!(!row(small).0.contains(&large.to_string()));

    // Quiet messages fold into a quiet message, marked once.
    let (_temp, store) = create_test_store();
    let send = |body: &str| {
        match store
            .enqueue_worker_action_with_outcome(
                "swift-fox", "cosmic-bear-43", &format!("{body}\n\n{envelope}"), "swift-fox",
                "session-1", Some("status"), None, false, &origin,
            )
            .unwrap()
        {
            EnqueueOutcome::Created(id) => id,
            other => panic!("{other:?}"),
        }
    };
    send(&format!("{quiet}\nquiet one"));
    let both_quiet = send(&format!("{quiet}\nquiet two"));
    let mixed = {
        let id = send("loud three");
        let conn = store.conn.lock().unwrap();
        let prompt = |id: i64| -> String {
            conn.query_row("SELECT prompt FROM prompt_queue WHERE id = ?1", [id], |row| row.get(0)).unwrap()
        };
        (prompt(both_quiet), prompt(id))
    };
    assert!(mixed.0.starts_with(quiet) && mixed.0.matches(quiet).count() == 1, "{}", mixed.0);
    assert!(mixed.0.contains("quiet one") && mixed.0.contains("quiet two"), "{}", mixed.0);
    assert!(!mixed.1.contains(quiet), "a fold with a waking message carries no marker: {}", mixed.1);
    assert!(mixed.1.contains("quiet one") && mixed.1.contains("loud three"), "{}", mixed.1);

    // Absorbing an identical quiet resend must retain the earlier wake,
    // including when no labelled block needs to be added.
    let id = send(&format!("{quiet}\nloud three"));
    let prompt = store.queued_prompt(id).unwrap().unwrap().prompt;
    // pin: the daemon consumes this prefix as a wake opt-out; absorption cannot add it.
    assert!(!prompt.contains(quiet), "absorbed waking text must keep its wake: {prompt}");
    // Exercise absorption with no pre-existing fold as well.
    let (_temp, plain) = create_test_store();
    for body in ["same report".to_string(), format!("{quiet}\nsame report")] {
        plain.enqueue_worker_action_with_outcome(
            "swift-fox", "cosmic-bear-43", &format!("{body}\n\n{envelope}"), "swift-fox",
            "session-1", None, None, false, &origin,
        ).unwrap();
    }
    let rows = plain.peek_all(10).unwrap();
    assert_eq!(rows.len(), 1);
    // pin: the daemon consumes this prefix as a wake opt-out; absorption cannot add it.
    assert!(!rows[0].prompt.contains(quiet), "an identical quiet resend cannot cancel a wake: {}", rows[0].prompt);
}

/// GH #2949: only the current status's own `need:` wakes, and its own
/// wake=false opts it out. A quiet earlier need folded into routine
/// progress stays state; an earlier genuine need keeps its wake.
#[test]
fn status_need_wakes_only_for_the_current_unquieted_action_gh_2949() {
    let origin = QueueOrigin::RegisteredAgent { agent_id: "worker-agent-id".into() };
    let envelope = "<cas-worker-action kind=\"status\" worker=\"swift-fox\"></cas-worker-action>";
    let need = "status: partial\nneed: direct the author to repair the guard";
    let routine = "status: in_progress\nneed: none, still reviewing";
    let quiet_need = format!("{QUIET_MESSAGE_MARKER}\n{need}");
    let (wake, progress, quiet) = (None, Some("state:agent_msg:status"), Some("state:supervisor_digest:quiet"));
    for (earlier, current, kind) in [
        (None, need, wake),
        (None, routine, progress),
        (None, quiet_need.as_str(), quiet),
        (Some(quiet_need.as_str()), routine, progress),
        (Some(routine), quiet_need.as_str(), quiet),
        (Some(need), routine, wake),
    ] {
        let (_temp, store) = create_test_store();
        let send = |body: &str| match store
            .enqueue_worker_action_with_outcome(
                "swift-fox", "cosmic-bear-43", &format!("{body}\n\n{envelope}"), "swift-fox",
                "session-1", Some("status"), None, false, &origin,
            )
            .unwrap()
        {
            EnqueueOutcome::Created(id) => id,
            other => panic!("{other:?}"),
        };
        let folded = earlier.map(&send);
        let row = store.queued_prompt(send(current)).unwrap().unwrap();
        assert_eq!(row.kind.as_deref(), kind, "{earlier:?} then {current:?}: {}", row.prompt);
        if let Some(folded) = folded {
            assert!(row.prompt.contains(&format!("Earlier message #{folded}")), "{}", row.prompt);
        }
    }
}
