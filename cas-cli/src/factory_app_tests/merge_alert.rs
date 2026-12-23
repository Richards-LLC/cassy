//! Real delivery read → WorkerIdle prompt regressions; only GitHub is stubbed.
// Drives `cas_factory_runtime::factory::app::merge_alert_tests` through hosts only this application installs.

use crate::ui::factory::app::merge_alert_tests::*;
use crate::ui::factory::app::*;
use cas_types::{Task, TaskStatus};
use chrono::Utc;
use crate::store::open_prompt_queue_store;
use crate::ui::factory::director::DirectorData;
use std::fs;
use std::io::Write;
use std::time::Duration;

#[test]
fn cas_20d3_green_pushed_tip_signals_once_when_park_was_refused() {
    for status in [TaskStatus::InProgress, TaskStatus::Blocked] {
        let mut f = Fixture::new();
        f.in_progress();
        let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.status = status;
        // A refused park leaves the task active, with no parked branch or tip.
        task.deliverables.factory_branch_anchor = None;
        task.notes = "Close rejected: FAST ROWS REQUIRED".into();
        store.update(&task).unwrap();
        // The worker separately declares completion after the park refusal;
        // a rejected close by itself does not authorize the merge signal.
        f.mark_ready(&task.id);
        task = store.get(&task.id).unwrap();
        if status == TaskStatus::Blocked {
            git(f.repo.path(), &["switch", "-qc", "factory/merge-w-cas-9efb-test"]);
            git(f.repo.path(), &["push", "-q", "origin", "factory/merge-w-cas-9efb-test"]);
        }
        let branch = git(f.repo.path(), &["branch", "--show-current"]);
        let data = DirectorData::load_with_stores_for_project(
            &f.app.cas_dir, None, false, None, None,
        ).unwrap();
        f.app.set_director_data_for_test(data);
        let now = Utc::now();
        f.app.merge_alert_retries.now = Some(now);
        // A shared unfiltered snapshot cannot dispatch another supervisor's lane.
        let workers = std::mem::take(&mut f.app.worker_names);
        assert!(f.app.merge_alert_retry_events_at(now).is_empty());
        f.app.worker_names = workers;
        // No WorkerIdle, close, or merge_request event precedes this probe.
        let events = f.app.merge_alert_retry_events_at(now);
        for ci in [None, Some("failure")] {
            f.ci(ci);
            let (_, prompts, _) = f.app.revalidate_and_prompt_for_delivery(&events);
            assert!(prompts.iter().all(|prompt| prompt.merge_alert.is_none()));
        }
        // A settled failure is revisited on the slow same-SHA CI rerun cadence.
        f.app.merge_alert_retries.now = Some(now + chrono::Duration::minutes(10));
        f.ci(Some("success"));
        let (_, mut prompts, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        assert_eq!(prompts.len(), 1, "{status:?}");
        let prompt = &mut prompts[0];
        // pin: this heading is the supervisor's immediate merge trigger.
        assert!(prompt.text.contains("READY TO MERGE"), "{}", prompt.text);
        assert_eq!(prompt.merge_alert.as_ref().unwrap().factory_branch, branch);
        // pin: merge guidance must identify the resolved target and executable action.
        assert!(prompt.text.contains("epic/test"), "{}", prompt.text);
        // pin: the supervisor merges directly without a worker relay.
        assert!(prompt.text.contains("worktree_merge"), "{}", prompt.text);
        assert!(f.app.refresh_prompt_for_delivery(prompt));
        // Routing is production intent; localized wording cannot turn a green delivery red.
        prompt.text = prompt.text.replacen("READY TO MERGE", "Merge delivery now", 1);
        assert!(prompt.is_merge_ready());
        // The actual director producer, park relay and manual worker request
        // must reserve one shared wake, including before a task can park.
        let session = "readiness-fixture";
        let agents = crate::store::open_agent_store(&f.app.cas_dir).unwrap();
        let mut supervisor = cas_types::Agent::new("lead".into(), prompt.target.clone());
        supervisor.role = cas_types::AgentRole::Supervisor;
        supervisor.factory_session = Some(session.into());
        agents.register(&supervisor).unwrap();
        let mut worker = agents.get("merge-w").unwrap();
        worker.factory_session = Some(session.into());
        agents.update(&worker).unwrap();
        let queue = crate::store::open_prompt_queue_store(&f.app.cas_dir).unwrap();
        let director = crate::ui::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(
            &f.app.cas_dir, session, prompt,
        ).unwrap().expect("merge-ready prompt must enqueue");
        let row = queue.queued_prompt(director).unwrap().unwrap();
        assert!(crate::ui::factory::daemon::runtime::delivery::parse_merge_ready_prompt(
            &row.target, &row.prompt).unwrap().is_merge_ready());
        use crate::ui::factory::daemon::runtime::queue_and_events::{read_row_facts, WakeSender, SupervisorWakeClass};
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Ok(Some(_)))), "unparked green delivery remains actionable through the queue");
        assert_eq!(crate::ui::factory::daemon::FactoryDaemon::supervisor_wake_class(
            &WakeSender::Daemon, &prompt.target, &row.source, &row.prompt), Some(SupervisorWakeClass::MergeRequest));
        assert_eq!(crate::ui::factory::daemon::FactoryDaemon::supervisor_wake_class(
            &WakeSender::Unattributed, &prompt.target, &row.source, &row.prompt), None,
            "the director envelope cannot grant an unauthenticated wake");
        git(f.remote.path(), &["config", "uploadpack.hideRefs", &format!("refs/heads/{branch}")]);
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Err(_))), "an unavailable source fetch defers the sole action instead of consuming it");
        git(f.remote.path(), &["config", "--unset", "uploadpack.hideRefs"]);
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Ok(Some(_)))), "source recovery retains the original queued action");
        let head = &prompt.merge_alert.as_ref().unwrap().factory_tip;
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(head.clone());
        store.update(&task).unwrap();
        let lifecycle = format!(
            "<task-lifecycle transition=\"task_awaiting_merge\" task_id=\"{}\" old=\"in_progress\" new=\"awaiting_merge\" actor=\"merge-w\" notification_id=\"1\" occurrence=\"{}\" branch_tip=\"{head}\">MERGE REQUIRED</task-lifecycle>",
            task.id, Utc::now().to_rfc3339(),
        );
        queue.enqueue_idempotent("lifecycle-wake:1", &prompt.target, &lifecycle, Some(session), None, None,
            "park-1", Some(&cas_store::QueueOrigin::Daemon)).unwrap();
        let manual = format!(
            "manual proof remains readable\n<cas-merge-request>{{\"task_id\":\"{}\",\"branch_tip\":\"{head}\",\"target_branch\":\"epic/test\",\"target_branch_tip\":\"{}\"}}</cas-merge-request>",
            task.id, prompt.merge_alert.as_ref().unwrap().epic_sha,
        );
        let manual_id = queue.enqueue_urgent_with_outcome("merge-w", &prompt.target, &manual, Some(session), None, None,
            false, Some(&cas_store::QueueOrigin::RegisteredAgent { agent_id: worker.id.clone() })).unwrap().id();
        let rows = queue.peek_for_targets(&[&prompt.target], Some(session), 10).unwrap();
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), vec![director],
            "direct readiness and later park/manual evidence must create only one transport");
        let full = queue.poll_named_for_recipient(&prompt.target, Some(session), &[manual_id]).unwrap();
        // pin: explicit evidence reads preserve the complete submitted body.
        assert_eq!(full[0].prompt, manual, "manual evidence survives dedupe");
        // Restore this test's active-task scenario for its new-tip controls.
        task.status = status;
        task.deliverables.factory_branch_anchor = None;
        store.update(&task).unwrap();
        assert!(f.app.revalidate_and_prompt_for_delivery(&events).1.is_empty());
        std::fs::write(f.repo.path().join("delivery.rs"), "// next delivery\n").unwrap();
        git(f.repo.path(), &["commit", "-qam", "cas-9efb-test correction"]);
        let (_, unpushed, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        assert!(unpushed.iter().all(|prompt| prompt.merge_alert.is_none()));
        assert!(!f.app.refresh_prompt_for_delivery(prompt));
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready,
            Some(Ok(None))), "a newer local tip withdraws queued readiness for the old tip");
        git(f.repo.path(), &["push", "-q", "origin", &branch]);
        f.mark_ready(&task.id);
        let (_, mut newer, _) = f.app.revalidate_and_prompt_for_delivery(&events);
        assert_eq!(newer.len(), 1);
        let next = crate::ui::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(
            &f.app.cas_dir, session, &newer[0],
        ).unwrap().expect("newer pushed tip must enqueue");
        assert!(queue.peek_for_targets(&[&prompt.target], Some(session), 10).unwrap().iter().any(|row| row.id == next),
            "a different pushed tip gets its own action");
        let next_row = queue.queued_prompt(next).unwrap().unwrap();
        assert!(f.app.revalidate_and_prompt_for_delivery(&events).1.is_empty());
        git(f.repo.path(), &["push", "-q", "origin", "HEAD:epic/test"]);
        assert!(!f.app.refresh_prompt_for_delivery(&mut newer[0]));
        assert!(matches!(read_row_facts(&f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &next_row).director_ready,
            Some(Ok(None))), "integrated delivery must be withdrawn before queue transport");
    }
}

#[test]
fn unmet_phase_suppresses_cached_and_queued_merge_prompts() {
    let mut f = Fixture::new();
    let mut ready = f.relay().pop().expect("green parked delivery is actionable");
    let store = crate::store::open_task_store_local(&f.app.cas_dir).unwrap();
    let mut phase = Task::new("cas-reader-phase".into(), "Reader phase".into());
    phase.task_type = cas_types::TaskType::Epic;
    store.add(&phase).unwrap();
    store.add_dependency(&cas_types::Dependency {
        from_id: "cas-9efb-test".into(), to_id: phase.id.clone(),
        dep_type: cas_types::DependencyType::Blocks,
        created_at: chrono::Utc::now(), created_by: None,
    }).unwrap();
    crate::phase_outcome::record_note(&f.app.cas_dir, store.as_ref(), &phase.id, "outcome_target", r#"{"stability":{"min":95}}"#).unwrap();
    crate::phase_outcome::record_note(&f.app.cas_dir, store.as_ref(), &phase.id, "outcome_receipt", &crate::model_eval::fixture_receipt(&f.app.cas_dir, &phase.id, serde_json::json!({"stability":{"min":95}}), serde_json::json!({"stability": 72.7})).to_string()).unwrap();
    assert!(f.relay().is_empty(), "a cached READY receipt cannot bypass a new outcome miss");
    assert!(!crate::ui::factory::director::refresh_ci_merge_signal(
        &mut ready, &f.app.director_data, &f.app.cas_dir, f.repo.path()));
    let envelope: crate::prompt_revalidation::MergeRequestEnvelope = serde_json::from_value(serde_json::json!({
        "task_id":"cas-9efb-test", "branch_tip":git(f.repo.path(), &["rev-parse","HEAD"]),
        "target_branch":"epic/test", "target_branch_tip":git(f.repo.path(), &["rev-parse","origin/epic/test"]),
    })).unwrap();
    let queue = crate::store::open_prompt_queue_store(&f.app.cas_dir).unwrap();
    let text = crate::prompt_revalidation::attach_merge_request_envelope("merge delivered work", &envelope);
    let row_id = queue.enqueue("merge-w", "supervisor", &text).unwrap();
    let row = queue.peek_all(10).unwrap().into_iter().find(|r| r.id == row_id).unwrap();
    let facts = crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(
        &f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row);
    assert!(facts.outcome_hold.unwrap().contains("72.7"));
    crate::phase_outcome::record_note(&f.app.cas_dir, store.as_ref(), &phase.id, "outcome_receipt", &crate::model_eval::fixture_receipt(&f.app.cas_dir, &phase.id, serde_json::json!({"stability":{"min":95}}), serde_json::json!({"stability": 99})).to_string()).unwrap();
    let facts = crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(
        &f.app.cas_dir, queue.as_ref(), Some(store.as_ref()), &[], &row);
    assert!(facts.outcome_hold.is_none());
    assert!(crate::ui::factory::director::refresh_ci_merge_signal(
        &mut ready, &f.app.director_data, &f.app.cas_dir, f.repo.path()));
}

#[test]
fn remote_crown_gets_one_ready_wake_for_the_green_delivery() {
    let mut f = Fixture::new();
    git(f.repo.path(), &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/epic/test"]);
    let root = f.app.cas_dir.clone();
    let sender = cas_types::Agent::new_with_role("local-supervisor".into(), f.app.supervisor_name.clone(), cas_types::AgentRole::Supervisor);
    crate::store::open_agent_store(&root).unwrap().register(&sender).unwrap();
    let now = Utc::now();
    let holder = crate::cloud::crown::Holder {
        agent_id: "remote-holder".into(), name: "remote-holder".into(), machine: "peer".into(),
        renewed_at: now, expires_at: now + chrono::Duration::minutes(5), epoch: 1, renewal_count: 0,
    };
    let project = crate::cloud::resolve_canonical_id(&root).unwrap();
    crate::cloud::crown::record(&root, &project, &holder, now).unwrap();
    let db = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    let count = || db.query_row("SELECT count(*) FROM peer_message_outbox", [], |row| row.get::<_, i64>(0)).unwrap();
    f.ci(None);
    assert!(f.relay().is_empty());
    assert_eq!(count(), 0);
    f.ci(Some("success"));
    assert!(f.relay().is_empty());
    assert!(f.relay().is_empty());
    assert_eq!(count(), 1);
    let payload: String = db.query_row("SELECT payload FROM peer_message_outbox", [], |row| row.get(0)).unwrap();
    let message: crate::cloud::peer_mailbox::PeerSend = serde_json::from_str(&payload).unwrap();
    assert_eq!(message.recipient_agent_id, holder.agent_id);
    assert_eq!(message.sender_agent_id, sender.id);
    assert_eq!(message.project_id, project);
    assert_eq!(crate::cloud::peer_mailbox::split_message_intent(&message.body).0, Some(crate::cloud::peer_mailbox::PeerMessageKind::Ready));

    // cas-25ad: while the holder is live this supervisor's crown tick leaves
    // it the crown. Once its presence lapses, the tick takes the crown, and
    // the green delivery wakes this supervisor to merge it, not the holder.
    use crate::cloud::crown::{Standing, Supervisor, observe, test_cloud};
    crate::cloud::CloudConfig { endpoint: "http://127.0.0.1:9".into(), token: Some("token".into()), ..Default::default() }
        .save_to_cas_dir(&root)
        .unwrap();
    test_cloud::occupy(&root, Supervisor { agent_id: holder.agent_id.clone(), name: holder.name.clone(), machine: holder.machine.clone() });
    assert!(matches!(observe(&root, &sender.id), Some(Standing::Other(held)) if held.agent_id == holder.agent_id));
    assert!(f.relay().is_empty(), "a live holder still gets the merge");
    test_cloud::depart(&root);
    assert!(matches!(observe(&root, &sender.id), Some(Standing::Taken(taker, _)) if taker.agent_id == sender.id));
    let prompts = f.relay();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].is_merge_ready());
    assert_eq!(count(), 1, "nothing more goes to the departed holder");

    let queue = crate::store::open_prompt_queue_store(&root).unwrap();
    let store = crate::store::open_task_store_local(&root).unwrap();
    let queued = crate::ui::factory::daemon::runtime::delivery::enqueue_merge_ready_prompt(&root, "crown-session", &prompts[0]).unwrap().expect("crown holder merge prompt must enqueue");
    let row = queue.queued_prompt(queued).unwrap().unwrap();
    let ready = || crate::ui::factory::daemon::runtime::queue_and_events::read_row_facts(
        &root, queue.as_ref(), Some(store.as_ref()), &[], &row).director_ready;
    assert!(!matches!(ready(), Some(Ok(None))), "the crown's holder keeps its queued merge");
    let next = crate::cloud::crown::Holder { agent_id: "next-holder".into(), name: "next-holder".into(), epoch: 2, ..holder.clone() };
    crate::cloud::crown::record(&root, &project, &next, Utc::now()).unwrap();
    assert!(matches!(ready(), Some(Ok(None))), "a queued merge is withdrawn once another supervisor holds the crown");
}

/// GH #2260: --auto can publish immediately on an unprotected target.
/// The actual pre-tool boundary must judge this PR head's check evidence,
/// including when no required checks exist.
#[test]
fn raw_pr_merge_is_flagged_for_pr_head_checks_without_protection_gh2260() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let gh = dir.path().join("gh");
    let response = dir.path().join("pr.json");
    env.set("CAS_2260_RESPONSE", &response);
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\n[ \"$1 $2\" = 'pr view' ] || exit 92\n/bin/cat \"$CAS_2260_RESPONSE\"\n");
    env.set("CAS_QA_GH", &gh);
    // Captured verbatim from gh pr view 1920 --repo Richards-LLC/cassy
    // --json headRefOid,statusCheckRollup on 2026-11-21. Variant rows alter
    // only check outcomes; the response envelope and CheckRun shape are real.
    let captured: serde_json::Value = serde_json::from_str(include_str!("../../tests/fixtures/gh-pr-view-1920.json")).unwrap();
    let check_run = |status: &str, conclusion: serde_json::Value| {
        let mut check = captured["statusCheckRollup"][0].clone();
        check["status"] = status.into();
        check["conclusion"] = conclusion;
        if status == "IN_PROGRESS" { check["completedAt"] = serde_json::Value::Null; }
        check
    };
    for role in ["supervisor", "worker"] {
        for (check, code) in [
            (check_run("IN_PROGRESS", serde_json::Value::Null), Some("PR_CI_PENDING")),
            (check_run("COMPLETED", "FAILURE".into()), Some("PR_CI_FAILED")),
            (serde_json::json!({"__typename":"StatusContext","context":"backend","state":"PENDING"}), Some("PR_CI_PENDING")),
            (serde_json::json!({"__typename":"StatusContext","context":"backend","state":"ERROR"}), Some("PR_CI_FAILED")),
            (check_run("COMPLETED", "SUCCESS".into()), None),
            (check_run("COMPLETED", "SKIPPED".into()), None),
        ] {
            let mut payload = captured.clone();
            payload["statusCheckRollup"].as_array_mut().unwrap().push(check.clone());
            std::fs::write(&response, serde_json::to_vec(&payload).unwrap()).unwrap();
            let input = crate::hooks::HookInput {
                session_id: "unprotected-pr-merge".into(),
                cwd: dir.path().display().to_string(),
                hook_event_name: "PreToolUse".into(), tool_name: Some("Bash".into()),
                agent_role: Some(role.into()),
                tool_input: Some(serde_json::json!({"command":"gh pr merge 2260 --repo acme/private --auto --merge"})),
                ..Default::default()
            };
            let output = crate::hooks::handlers::handle_pre_tool_use(&input, Some(&root)).unwrap();
            let warned = crate::test_support::pretool_warned(&output);
            assert!(!crate::test_support::pretool_blocked(&output), "{role} {check}: {output:?}");
            assert_eq!(warned.contains(&"G-108"), code.is_some(), "{role} {check}: {warned:?}");
        }
    }
    drop(env);
    // Exercise the active-worker producer, which supersedes the idle relay.
    // Assert executable command routing/head identity, never prose wording.
    for target in ["main", "master"] {
        let mut f = Fixture::new();
        f.in_progress();
        git(f.repo.path(), &["branch", target, "epic/test"]);
        git(f.repo.path(), &["push", "-q", "origin", target]);
        let store = crate::store::open_task_store_local(f.app.cas_dir()).unwrap();
        let mut task = store.get("cas-9efb-test").unwrap();
        task.deliverables.work_target.as_mut().unwrap().target_branch = target.into();
        store.update(&task).unwrap();
        f.app.set_director_data_for_test(DirectorData::load_with_stores_for_project(
            f.app.cas_dir(), None, false, None, None,
        ).unwrap());
        let prompt = f.relay().into_iter().find(|prompt| prompt.is_merge_ready()).unwrap();
        let evidence = prompt.merge_alert.as_ref().unwrap();
        let commands: Vec<_> = prompt.text.split('`').skip(1).step_by(2).collect();
        let merges: Vec<_> = commands.iter().flat_map(|command| crate::qa_pass::github_gate::github_merges_in(command)).collect();
        assert_eq!(merges.len(), 1, "{target}: {:?}", commands);
        assert_eq!(merges[0].match_head.as_deref(), Some(evidence.factory_tip.as_str()));
        assert!(commands.iter().any(|command| command.split_whitespace().collect::<Vec<_>>()
            == ["gh", "pr", "view", "<number>", "--json", "headRefOid,statusCheckRollup"]));
    }
}
