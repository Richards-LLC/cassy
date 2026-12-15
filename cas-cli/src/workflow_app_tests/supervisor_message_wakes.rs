//! `supervisor_message_wakes` through the `cas` application: hooks and the factory queue.

use crate::supervisor_message_wakes::*;
use crate::store;
use cas_store::PromptQueueStore;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use crate::hooks::handlers::handlers_middle::factory_inbox::wake_named_ids;
use crate::state_snapshot::host::wake_db as db;
use crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueSelectRequest;
use crate::ui::factory::daemon::runtime::queue_and_events::{RowFacts, run_queue_select};
use cas_store::QueueOrigin;

fn transcript_usage(path: &Path, ids: &HashSet<i64>) -> anyhow::Result<HashMap<i64, Usage>> {
    crate::supervisor_message_wakes::transcript_usage(path, ids, wake_named_ids)
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf, cas_types::Agent) {
    let root = tempfile::tempdir().unwrap();
    let cas = crate::store::init_cas_dir(root.path()).unwrap();
    let mut peer = cas_types::Agent::new_with_role(
        "peer-id".into(),
        "peer".into(),
        cas_types::AgentRole::Supervisor,
    );
    peer.factory_session = Some("other-session".into());
    crate::store::open_agent_store(&cas)
        .unwrap()
        .register(&peer)
        .unwrap();
    (root, cas, peer)
}
fn enqueue(cas: &Path, peer: &cas_types::Agent, body: &str) -> i64 {
    crate::store::open_prompt_queue_store(cas)
        .unwrap()
        .enqueue_urgent_with_outcome(
            &peer.name,
            "supervisor",
            body,
            Some("wake-session"),
            Some("field report"),
            Some(cas_store::NotificationPriority::Normal),
            false,
            Some(&QueueOrigin::RegisteredAgent {
                agent_id: peer.id.clone(),
            }),
        )
        .unwrap()
        .id()
}
fn select(
    cas: &Path,
) -> crate::ui::factory::daemon::runtime::prompt_queue_jobs::QueueSelection {
    run_queue_select(
        &QueueSelectRequest {
            cas_dir: cas.into(),
            session_name: "wake-session".into(),
            supervisor_name: "wake-sup".into(),
            supervisor_cli: cas_mux::SupervisorCli::Claude,
            worker_names: vec![],
            dead_workers: Default::default(),
            replacement_workers: Default::default(),
            limit: 10,
            operator_replies: false,
            deferred_operator_replies: Default::default(),
            adopt_operator_notices: false,
        },
        1,
    )
    .unwrap()
}
fn age(cas: &Path) {
    rusqlite::Connection::open(cas.join("cas.db"))
        .unwrap()
        .execute(
            "UPDATE prompt_queue SET created_at=?1,next_attempt_at=?1",
            [(Utc::now() - chrono::Duration::seconds(21)).to_rfc3339()],
        )
        .unwrap();
}
#[test]
fn cas_bc4d_batching_errors_leave_action_selection_intact() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    for failure in ["config", "ledger", "park"] {
        let (_root, cas, peer) = setup();
        let ordinary = enqueue(&cas, &peer, "A peer field report");
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let lifecycle = queue.enqueue_urgent_with_outcome(
            "lifecycle-wake:test", "supervisor", "<ci-red-run>Review CI</ci-red-run>",
            Some("wake-session"), None, None, false, Some(&QueueOrigin::Daemon),
        ).unwrap().id();
        // Blockers and merge requests skip the debounce, so either would
        // make the batch due and leave nothing to park in this failure case.
        let blocker = (failure != "park").then(|| enqueue(&cas, &peer,
            &crate::prompt_revalidation::attach_blocker_envelope(
                "A decision is required", &peer.name, None,
            )));
        let merge = (failure != "park").then(|| enqueue(&cas, &peer, &crate::prompt_revalidation::attach_merge_request_envelope(
            "Please merge the delivery", &crate::prompt_revalidation::MergeRequestEnvelope {
                task_id: "cas-bc4d".into(), branch_tip: "delivery".into(),
                target_branch: "epic/test".into(), target_branch_tip: "base".into(),
                anchor_tip: None, commits_not_on_target_base: 1, pr_number: None,
                source_freshness_unavailable: None,
            },
        )));
        match failure {
            "config" => std::fs::write(cas.join("config.toml"), "[factory\n").unwrap(),
            "ledger" => {
                db(&cas).unwrap().lock().unwrap().execute_batch(
                    "DROP TABLE supervisor_message_wake_pairs"
                ).unwrap();
            }
            "park" => {
                rusqlite::Connection::open(cas.join("cas.db")).unwrap().execute_batch(&format!(
                    "CREATE TRIGGER fail_wake_park BEFORE UPDATE OF next_attempt_at ON prompt_queue
                     WHEN NEW.id={ordinary} AND NEW.next_attempt_at IS NOT NULL
                     BEGIN SELECT RAISE(FAIL,'wake park unavailable'); END;"
                )).unwrap();
            }
            _ => unreachable!(),
        }
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = logs.clone();
        let subscriber = tracing_subscriber::fmt().without_time().with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || Capture(sink.clone())).finish();
        let selected = tracing::subscriber::with_default(subscriber, || {
            let selected = select(&cas);
            select(&cas);
            select(&cas);
            let count = || String::from_utf8(logs.lock().unwrap().clone()).unwrap()
                .matches("supervisor_message_batching_failed").count();
            assert_eq!(count(), 1, "{failure}: persistent failure logged every pass");
            let later = Instant::now() + FAILURE_LOG_INTERVAL;
            warn_batching_failure(&cas, &anyhow::anyhow!("still unavailable"), later);
            warn_batching_failure(&cas, &anyhow::anyhow!("still unavailable"), later + Duration::from_secs(1));
            selected
        });
        for id in [Some(ordinary), Some(lifecycle), blocker, merge].into_iter().flatten() {
            assert!(selected.rows.iter().any(|row| row.id == id),
                "{failure}: batching failure must not lose selected row #{id}");
            assert!(selected.facts[&id].message_batch.is_empty());
        }
        let log = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        // pin: this incident stage identifies the optional batching failure.
        assert!(log.contains("WARN") && log.contains("supervisor_message_batching_failed"),
            "{failure}: unavailable batching must be visible: {log}");
        assert_eq!(log.matches("supervisor_message_batching_failed").count(), 2,
            "{failure}: log once initially and once after the interval, not on every pass: {log}");
    }
}
#[test]
fn waiting_leaders_skip_bad_timestamps_without_reloading_rows_cas_626af() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for corrupt in ["unused-source", "deadline"] {
        let (_root, cas, peer) = setup();
        let leader = enqueue(&cas, &peer, "Earlier report");
        let bad = enqueue(&cas, &peer, "Malformed parked row");
        let fresh = enqueue(&cas, &peer, "New report");
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let row = queue.queued_prompt(fresh).unwrap().unwrap();
        let now = row.created_at;
        let deadline = now + chrono::Duration::seconds(5);
        queue.park_for_busy_recipient(leader, Some(DEBOUNCE_DETAIL), deadline).unwrap();
        queue.park_for_busy_recipient(bad, Some(DEBOUNCE_DETAIL), now + chrono::Duration::seconds(8)).unwrap();
        let conn = Connection::open(cas.join("cas.db")).unwrap();
        if corrupt == "deadline" {
            conn.execute("UPDATE prompt_queue SET next_attempt_at='zz-invalid' WHERE id=?1", [bad]).unwrap();
        } else {
            // Deadline inheritance authenticates the origin, not the
            // display source. A full row reload needlessly decodes it.
            conn.execute("UPDATE prompt_queue SET source=x'FF' WHERE id=?1", [bad]).unwrap();
        }
        let mut rows = vec![row];
        let mut facts = HashMap::from([(fresh, RowFacts::default())]);
        schedule(&cas, "wake-session", "wake-sup", &[peer], &mut rows, &mut facts, now)
            .expect("malformed parked metadata must not disable healthy batching");
        assert!(rows.is_empty(), "the new report should still debounce");
        let actual: String = conn.query_row("SELECT next_attempt_at FROM prompt_queue WHERE id=?1", [fresh], |row| row.get(0)).unwrap();
        assert_eq!(DateTime::parse_from_rfc3339(&actual).unwrap().with_timezone(&Utc), deadline,
            "{corrupt}: the healthy leader's earlier deadline is retained");
    }
}
#[test]
fn cas_1e7e2_acknowledgements_wait_readable_for_the_next_turn() {
    let (_root, cas, peer) = setup();
    let ack = enqueue(&cas, &peer, "thanks, received");
    let receipt = enqueue(
        &cas,
        &peer,
        "[CAS reply: explicitly acknowledges notification_id=1]\n<cas-message-quiet/>\nAcknowledged.",
    );
    age(&cas);
    assert!(
        select(&cas).rows.is_empty(),
        "acknowledgements must never start a turn"
    );
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let readable = queue
        .surface_unseen_for_recipient("supervisor", Some("wake-session"), 20)
        .unwrap();
    assert_eq!(
        readable.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![ack]
    );
    let named = queue.poll_named_for_recipient("supervisor", Some("wake-session"), &[receipt]).unwrap();
    assert_eq!(named.iter().map(|row| row.id).collect::<Vec<_>>(), vec![receipt]);
}
#[test]
fn peer_cap_reports_eta_and_releases_linked_answer_cas_0e49() {
    use crate::cloud::peer_mailbox::{PeerEnvelope, PeerMessageKind, PeerScope, PeerSend, render_envelope};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    for scope in [PeerScope::Project, PeerScope::User] {
        let (_root, cas, _) = setup();
        crate::cloud::set_canonical_id_in_config_toml(&cas, "github.com/acme/project").unwrap();
        let mut supervisor = cas_types::Agent::new_with_role(
            "local-sup".into(), "wake-sup".into(), cas_types::AgentRole::Supervisor,
        );
        supervisor.factory_session = Some("wake-session".into());
        crate::store::open_agent_store(&cas).unwrap().register(&supervisor).unwrap();
        crate::cloud::CloudConfig {
            endpoint: "http://127.0.0.1:1".into(), token: Some("fixture-token".into()),
            ..Default::default()
        }.save_to_cas_dir(&cas).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-11-08T20:00:00Z").unwrap().with_timezone(&Utc);
        let spent = now - chrono::Duration::minutes(10);
        let eta = spent + chrono::Duration::hours(1);
        let repo = if scope == PeerScope::Project { "github.com/acme/project" } else { "github.com/acme/other-project" };
        let pair = format!("cloud:{repo}:remote-sup");
        for lead in 1..=6 {
            record(&cas, -lead, "wake-sup", std::slice::from_ref(&pair), spent, spent).unwrap();
        }
        let mut envelope = PeerEnvelope {
            id: "pm-release-go".into(), sender_name: "peer".into(),
            sender_agent_id: "remote-sup".into(), machine: "other-box".into(),
            session: Some("peer-session".into()), repo: repo.into(),
            in_reply_to: None, kind: Some(PeerMessageKind::Status), scope, user: None,
        };
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let enqueue_peer = |envelope: &PeerEnvelope| {
            let id = queue.enqueue_urgent_with_outcome(
                "peer:peer@other-box", "wake-sup",
                &format!("{}\nWindow open, start the run.", render_envelope(envelope)),
                Some("wake-session"), None, None, false, Some(&QueueOrigin::Daemon),
            ).unwrap().id();
            let mut row = queue.queued_prompt(id).unwrap().unwrap();
            row.created_at = now - chrono::Duration::minutes(1);
            row
        };
        let held = enqueue_peer(&envelope);
        let mut rows = vec![held.clone()];
        let mut facts = HashMap::from([(held.id, RowFacts::default())]);
        let agents = crate::store::open_agent_store(&cas).unwrap().list(None).unwrap();
        schedule(&cas, "wake-session", "wake-sup", &agents, &mut rows, &mut facts, now).unwrap();
        assert!(rows.is_empty());
        let conn = Connection::open(cas.join("cas.db")).unwrap();
        let notices: i64 = conn.query_row("SELECT COUNT(*) FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1, "a held peer send needs feedback to its sender");
        let payload: String = conn.query_row("SELECT payload FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        let notice: PeerSend = serde_json::from_str(&payload).unwrap();
        assert_eq!(notice.recipient_agent_id, envelope.sender_agent_id);
        assert_eq!(notice.project_id, "github.com/acme/project");
        assert_eq!(notice.scope, scope);
        assert_eq!(notice.recipient_project_id.as_deref(), (scope == PeerScope::User).then_some(repo));
        let attempts: i64 = conn.query_row("SELECT attempts FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(attempts, 0, "scheduler feedback must not perform network I/O");
        assert_eq!(notice.in_reply_to.as_deref(), Some(envelope.id.as_str()));
        assert!(notice.body.contains(&eta.to_rfc3339()));
        let retry: String = conn.query_row("SELECT next_attempt_at FROM prompt_queue WHERE id=?1", [held.id], |r| r.get(0)).unwrap();
        assert_eq!(DateTime::parse_from_rfc3339(&retry).unwrap().with_timezone(&Utc), now + chrono::Duration::minutes(1));
        rows = vec![held];
        schedule(&cas, "wake-session", "wake-sup", &agents, &mut rows, &mut facts, now).unwrap();
        let notices: i64 = conn.query_row("SELECT COUNT(*) FROM peer_message_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(notices, 1, "a scheduler retry must not repeat the notice");

        // A peer may use kind=status to answer an open release ask. The reply
        // link still makes this conversation rather than capped status traffic.
        envelope.id = "pm-release-answer".into();
        envelope.in_reply_to = Some("pm-open-release-ask".into());
        let reply = enqueue_peer(&envelope);
        rows = vec![reply.clone()];
        facts.insert(reply.id, RowFacts::default());
        schedule(&cas, "wake-session", "wake-sup", &agents, &mut rows, &mut facts, now).unwrap();
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), vec![reply.id]);
    }
}

#[test]
fn cas_1e7e2_pair_cap_holds_messages_and_surfaces_a_notice() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (_root, cas, peer) = setup();
    let now = Utc::now();
    for lead in 1..=6 {
        record(&cas, -lead, "wake-sup", &[peer.id.clone()], now, now).unwrap();
    }
    let capped = enqueue(&cas, &peer, "Additional field report requiring attention");
    age(&cas);
    assert!(select(&cas).rows.is_empty(), "seventh wake must be held");
    // A separate sender has its own budget, so this is a pair cap.
    let mut other = peer.clone();
    other.id = "second-peer".into();
    other.name = "second".into();
    crate::store::open_agent_store(&cas)
        .unwrap()
        .register(&other)
        .unwrap();
    let allowed = enqueue(&cas, &other, "Independent peer field report");
    age(&cas);
    let selected = select(&cas);
    assert!(selected.rows.iter().any(|row| row.id == allowed));
    let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
    let readable = queue
        .surface_unseen_for_recipient("supervisor", Some("wake-session"), 20)
        .unwrap();
    assert!(
        readable.iter().any(|row| row.id == capped),
        "cap retains the message for the next turn"
    );
    assert_eq!(
        readable
            .iter()
            .filter(|row| row.source == "supervisor-wake-cap")
            .count(),
        0,
        "state notices stay out of automatic hooks"
    );
    let notices = queue.peek_all(30).unwrap().into_iter().filter(|row| row.source == "supervisor-wake-cap" && row.target == "supervisor").collect::<Vec<_>>();
    assert_eq!(notices.len(), 1);
    let named = queue.poll_named_for_recipient("supervisor", Some("wake-session"), &[notices[0].id]).unwrap();
    assert_eq!(named.len(), 1);

    // cas-eea8: actionable worker messages must start a turn at arrival,
    // even after six status wakes. Status remains capped; wake=false stays quiet.
    use crate::prompt_revalidation::{
        MergeRequestDecision, MergeRequestEnvelope, WorkerActionKind,
        attach_blocker_envelope, attach_merge_request_envelope, attach_worker_action_envelope,
    };
    for kind in ["status", "ready", "merge_request", "blocker", "quiet-ready"] {
        let (_root, cas, _) = setup();
        let worker = cas_types::Agent::new_with_role(
            "worker-id".into(), "worker".into(), cas_types::AgentRole::Worker,
        );
        crate::store::open_agent_store(&cas).unwrap().register(&worker).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-11-23T18:00:00Z").unwrap().with_timezone(&Utc);
        let spent = now - chrono::Duration::minutes(10);
        for lead in 1..=6 {
            record(&cas, -lead, "wake-sup", std::slice::from_ref(&worker.id), spent, spent).unwrap();
        }
        let body = "The handoff needs supervisor attention";
        let prompt = match kind {
            "merge_request" => attach_merge_request_envelope(body, &MergeRequestEnvelope {
                task_id: "cas-eea8".into(), branch_tip: "delivery".into(),
                target_branch: "epic/test".into(), target_branch_tip: "base".into(),
                anchor_tip: None, commits_not_on_target_base: 1, pr_number: None,
                source_freshness_unavailable: None,
            }),
            "blocker" => attach_blocker_envelope(body, &worker.name, None),
            _ => attach_worker_action_envelope(
                &format!("{}{body}", if kind == "quiet-ready" { QUIET } else { "" }),
                if kind == "status" { WorkerActionKind::Status } else { WorkerActionKind::Ready },
                &worker.name, None,
            ),
        };
        let id = enqueue(&cas, &worker, &prompt);
        let queue = crate::store::open_prompt_queue_store(&cas).unwrap();
        let mut row = queue.queued_prompt(id).unwrap().unwrap();
        row.created_at = now;
        let mut rows = vec![row];
        let mut fact = RowFacts::default();
        if kind == "merge_request" {
            // Preserve production's per-task merge revalidation boundary.
            fact.merge_request = Some((None, MergeRequestDecision::Unverifiable));
        }
        let mut facts = HashMap::from([(id, fact)]);
        schedule(&cas, "wake-session", "wake-sup", &[worker], &mut rows, &mut facts, now).unwrap();
        let expected = if matches!(kind, "status" | "quiet-ready") { vec![] } else { vec![id] };
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), expected, "{kind}");
        if !expected.is_empty() {
            let retry: Option<String> = Connection::open(cas.join("cas.db")).unwrap()
                .query_row("SELECT next_attempt_at FROM prompt_queue WHERE id=?1", [id], |row| row.get(0)).unwrap();
            assert!(retry.is_none(), "{kind}: an actionable wake must not be parked");
        }
    }
}

#[test]
fn cas_1e7e2_token_cost_uses_only_the_matched_completed_harness_turn() {
    let dir = tempfile::tempdir().unwrap();
    for (name, records, expected) in [
        (
            "claude-bare",
            serde_json::json!([
                {"type":"user","timestamp":"2026-10-20T17:00:00Z","message":{"content":"[cas #42 peer] field report"}},
                {"type":"assistant","message":{"id":"a","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":5}}},
                {"type":"user","message":{"content":[{"type":"tool_result","content":"tool response"}]}},
                {"type":"assistant","message":{"id":"a","stop_reason":"end_turn","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":9}}}
            ]),
            (100, 9),
        ),
        (
            "claude",
            serde_json::json!([
                // Claude inserts a newline inside its pasted-content wrapper (cas-7176).
                {"type":"user","timestamp":"2026-10-20T17:00:00Z","message":{"content":"\n\n<pasted_content id=\"x\">\n[cas #42 peer] field report\n</pasted_content>"}},
                {"type":"assistant","message":{"id":"a","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":5}}},
                {"type":"user","message":{"content":[{"type":"tool_result","content":"tool response"}]}},
                {"type":"assistant","message":{"id":"a","stop_reason":"end_turn","usage":{"input_tokens":10,"cache_read_input_tokens":90,"output_tokens":9}}},
                {"type":"user","message":{"content":"Operator quoting [cas #99 peer] unrelated next turn"}},
                {"type":"assistant","message":{"id":"b","stop_reason":"end_turn","usage":{"input_tokens":999,"output_tokens":999}}}
            ]),
            (100, 9),
        ),
        (
            "codex",
            serde_json::json!([
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"output_tokens":100}}}},
                {"type":"response_item","timestamp":"2026-10-20T17:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Message from peer: \n[cas #42 peer] field report"}]}},
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":700,"output_tokens":140}}}},
                {"type":"event_msg","payload":{"type":"task_complete"}},
                {"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"unrelated"}]}},
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":999,"output_tokens":999}}}}
            ]),
            (200, 40),
        ),
        (
            // cas-7aca: a typed wake line plus the snapshot.
            "codex-wake",
            serde_json::json!([
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"output_tokens":100}}}},
                {"type":"response_item","timestamp":"2026-10-20T17:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"wake: status from peer (msg 42) · state below\n<cas-state>\nworkers: 1\n</cas-state>"}]}},
                {"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":700,"output_tokens":140}}}},
                {"type":"event_msg","payload":{"type":"task_complete"}}
            ]),
            (200, 40),
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            records
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r.to_string() + "\n")
                .collect::<String>(),
        )
        .unwrap();
        let usage = transcript_usage(&path, &HashSet::from([42, 99])).unwrap();
        assert!(
            !usage.contains_key(&99),
            "quoted ids never attribute wake cost"
        );
        assert!(usage[&42].complete, "{name}");
        assert_eq!((usage[&42].input, usage[&42].output), expected, "{name}");
        assert_eq!(
            usage[&42].started,
            Some(
                DateTime::parse_from_rfc3339("2026-10-20T17:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
    }
}
