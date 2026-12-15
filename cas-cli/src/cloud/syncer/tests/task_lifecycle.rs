use std::sync::Arc;

use super::fixtures::{
    decode_push_body,
    pull_team_fixtures_with_delivery,
};
use super::team_task_fixture;
use crate::cloud::SyncQueue;
use crate::cloud::syncer::*;
use crate::store::TaskStore;
use crate::types::{Task, TaskStatus};

/// A receiver can append a note after an owner closed the same delivery.
/// That body clock must not leave G-21 reading the old blocked status.
#[tokio::test]
async fn peer_receipted_close_reaches_dependency_gate_cas_223c() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use cas_types::{Dependency, DependencyType, PortablePremergeApproval, WorkTarget};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = "peer-terminal-fixture";
    for team in [false, true] {
        for case in ["merged", "unmerged", "open", "new-cycle", "foreign", "no-approval", "anchor", "target", "rework", "local-wins"] {
            let owner_dir = tempfile::tempdir().unwrap();
            let owner_root = crate::store::init_cas_dir(owner_dir.path()).unwrap();
            let mut closed = Task::new(format!("cas-223c-{case}"), "owner body".into());
            closed.origin_project = Some(project.into());
            closed.status = TaskStatus::Closed;
            closed.updated_at -= chrono::Duration::minutes(1);
            closed.closed_at = Some(closed.updated_at);
            closed.close_reason = Some("PASS immutable delivery receipt".into());
            closed.deliverables.factory_branch_anchor = Some("a".repeat(40));
            closed.deliverables.parked_branch = Some("factory/peer-worker".into());
            closed.deliverables.work_target = Some(WorkTarget {
                repo_selector:format!("project:{project}"), target_branch:"epic/train".into(),
            });
            closed.deliverables.green_merge_commit = Some("b".repeat(40));
            closed.deliverables.premerge_approval = Some(PortablePremergeApproval {
                verdict_id:"ver-peer".into(), dispatch_id:"vdispatch-peer".into(),
                approved_anchor:"a".repeat(40), delivery_cycle:0,
            });
            let mut local = closed.clone();
            local.title = "newer receiver body".into();
            local.notes = "[2026-11-21 21:00] Receiver discovery after the owner close".into();
            local.status = if case == "open" { TaskStatus::Open } else { TaskStatus::Blocked };
            local.closed_at = None;
            local.close_reason = None;
            local.deliverables.green_merge_commit = None;
            local.deliverables.premerge_approval = None;
            local.updated_at = chrono::Utc::now();
            if case == "new-cycle" { local.deliverables.delivery_cycle = 1; }
            if case == "unmerged" { closed.deliverables.green_merge_commit = None; }
            if case == "foreign" { closed.origin_project = Some("another-project".into()); }
            if case == "no-approval" { closed.deliverables.premerge_approval = None; }
            if case == "anchor" { local.deliverables.factory_branch_anchor = Some("c".repeat(40)); }
            if case == "target" { local.deliverables.work_target.as_mut().unwrap().target_branch = "epic/rework".into(); }
            if case == "rework" {
                local.notes = format!("[{}] {} actor=receiver reason=changed scope",
                    chrono::Utc::now().format("%Y-%m-%d %H:%M"), crate::mcp::tools::core::task::audit::REOPENED);
            }
            let owner_tasks = crate::store::open_task_store_local(&owner_root).unwrap();
            owner_tasks.add(&closed).unwrap();
            let remote = owner_tasks.get(&closed.id).unwrap();
            assert!(remote.updated_at < local.updated_at);
            let server = MockServer::start().await;
            let endpoint = if team { "/api/teams/peer-team/sync/pull" } else { "/api/sync/pull" };
            Mock::given(method("GET")).and(path(endpoint))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tasks":[remote], "team_id":"peer-team", "pulled_at":chrono::Utc::now().to_rfc3339(), "status":"ok"
                }))).mount(&server).await;
            let receiver_dir = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(receiver_dir.path()).unwrap();
            std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
            let tasks = crate::store::open_task_store_local(&root).unwrap();
            tasks.add(&local).unwrap();
            let dependent = Task::new("cas-223c-dependent".into(), "dependent".into());
            tasks.add(&dependent).unwrap();
            tasks.add_dependency(&Dependency::new(dependent.id.clone(), local.id.clone(), DependencyType::Blocks)).unwrap();
            assert_eq!(crate::mcp::tools::core::task::open_blocker_ids(&*tasks, &dependent.id).unwrap(), vec![local.id.clone()]);
            let queue = Arc::new(SyncQueue::open(&root).unwrap());
            queue.init().unwrap();
            let syncer = CloudSyncer::new_for_project(queue, CloudConfig {
                endpoint:server.uri(), token:Some("fixture-token".into()), ..Default::default()
            }, CloudSyncerConfig {
                team_conflict_resolution: if case == "local-wins" { ConflictResolution::LocalWins } else { ConflictResolution::RemoteWins },
                ..Default::default()
            }, project.into(), &root);
            for pull in 0..2 {
                let entries = crate::store::open_store_local(&root).unwrap();
                let rules = crate::store::open_rule_store_local(&root).unwrap();
                let skills = crate::store::open_skill_store_local(&root).unwrap();
                let result = if team {
                    syncer.pull_team("peer-team", project, &*entries, &*tasks, &*rules, &*skills)
                } else {
                    syncer.pull(&*entries, &*tasks, &*rules, &*skills,
                        &*crate::store::open_spec_store(&root).unwrap(), &*crate::store::open_event_store(&root).unwrap(),
                        &*crate::store::open_prompt_store(&root).unwrap(), &*crate::store::open_file_change_store(&root).unwrap(),
                        &*crate::store::open_commit_link_store(&root).unwrap())
                }.unwrap();
                assert!(result.errors.is_empty(), "team={team} {case}: {:?}", result.errors);
                let blockers = crate::mcp::tools::core::task::open_blocker_ids(&*tasks, &dependent.id).unwrap();
                let resolves = case == "merged" || (case == "local-wins" && !team);
                assert_eq!(blockers.is_empty(), resolves, "team={team} {case}: {blockers:?}");
                let received = tasks.get(&local.id).unwrap();
                // Completion projection preserves the newer body. A later
                // same-lifecycle refresh still honors team RemoteWins, as the
                // existing lifecycle/body strategy regression requires.
                let title = if team && resolves && pull == 1 { &remote.title } else { &local.title };
                assert_eq!(&received.title, title, "team={team} {case} pull={pull}");
                assert!(received.notes.contains(&local.notes));
                assert_eq!(received.status == TaskStatus::Closed, resolves);
                assert_eq!(tasks.get_dependencies(&dependent.id).unwrap().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn artifact_note_append_survives_personal_and_team_reconciliation_once() {
    use crate::mcp::CasCore;
    use crate::mcp::tools::TaskNotesRequest;
    use rmcp::handler::server::wrapper::Parameters;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let source = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(source.path()).unwrap();
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"note-project\"\n").unwrap();
    let source_store = crate::store::open_task_store_local(&root).unwrap();
    let mut task = Task::new("cas-note-proof".into(), "Proof round trip".into());
    task.origin_project = Some("note-project".into());
    source_store.add(&task).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
    artifacts.record_local(&cas_store::NewArtifact {
        id: "art-note-proof".into(), task_id: task.id.clone(), name: "LEDGER.md".into(),
        mime: "text/markdown".into(), size_bytes: 11,
        sha256: "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9".into(),
    }).unwrap();
    artifacts.mark_uploaded("art-note-proof", "cloud-note-proof").unwrap();
    artifacts.mark_committed("art-note-proof", None).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("note-test-agent".into());
    core.cas_task_notes(Parameters(TaskNotesRequest {
        id: task.id.clone(), note_type: "platform_proof".into(),
        note: "Epic flow walk\n\nLedger: art-note-proof\ncells=16; PASS=10; FAIL=1; NOT EXERCISED=5".into(),
        supervisor_override: None, reason: None,
    })).await.unwrap();
    let mut published = source_store.get(&task.id).unwrap();
    // Exercise an accepted Cloud reconciliation, rather than a stale-row skip.
    published.updated_at += chrono::Duration::hours(1);
    assert_eq!(published.notes.matches("Epic flow walk").count(), 1);
    let raw = published.notes.lines().filter(|line| !line.starts_with("ARTIFACT_PROOF:")).collect::<Vec<_>>().join("\n");
    let server = MockServer::start().await;
    for endpoint in ["/api/sync/pull", "/api/teams/note-team/sync/pull"] {
        Mock::given(method("GET")).and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks": [published], "pulled_at": "2026-10-27T20:00:00Z",
                "team_id": "note-team", "status": "ok"
            }))).mount(&server).await;
    }
    // Fresh peer, enriched source, a legacy raw/enriched duplicate, and an
    // enriched copy a legacy untimestamped paragraph was glued to must converge
    // without moving a proof onto an unrelated later note.
    let orphan_tail = "legacy orphan tail (no timestamp)";
    for team in [false, true] {
        for seed in [
            published.notes.clone(),
            String::new(),
            format!("{}\n\n{raw}", published.notes),
            format!("{}\n\n{orphan_tail}", published.notes),
        ] {
            let receiver = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(receiver.path()).unwrap();
            std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"note-project\"\n").unwrap();
            let tasks = crate::store::open_task_store_local(&root).unwrap();
            tasks.add(&task).unwrap();
            if !seed.is_empty() { tasks.append_trusted_note(&task.id, &seed).unwrap(); }
            let history = "[2026-10-27 19:00] unrelated history\nARTIFACT_PROOF: prior trusted receipt";
            tasks.append_trusted_note(&task.id, history).unwrap();
            tasks.append_note(&task.id, "[2026-10-27 21:00] later unrelated note").unwrap();
            let queue = Arc::new(SyncQueue::open(&root).unwrap());
            queue.init().unwrap();
            let syncer = CloudSyncer::new_for_project(queue, CloudConfig {
                endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
            }, CloudSyncerConfig::default(), "note-project".into(), &root);
            let entries = crate::store::open_store_local(&root).unwrap();
            let rules = crate::store::open_rule_store_local(&root).unwrap();
            let skills = crate::store::open_skill_store_local(&root).unwrap();
            for _ in 0..2 {
                let result = if team {
                    syncer.pull_team("note-team", "note-project", &*entries, &*tasks, &*rules, &*skills)
                } else {
                    syncer.pull(&*entries, &*tasks, &*rules, &*skills,
                        &*crate::store::open_spec_store(&root).unwrap(),
                        &*crate::store::open_event_store(&root).unwrap(),
                        &*crate::store::open_prompt_store(&root).unwrap(),
                        &*crate::store::open_file_change_store(&root).unwrap(),
                        &*crate::store::open_commit_link_store(&root).unwrap())
                }.unwrap();
                assert!(result.errors.is_empty(), "{:?}", result.errors);
                assert_eq!(result.pulled_tasks, 1, "Cloud row did not reconcile: {result:?}");
                let notes = tasks.get(&task.id).unwrap().notes;
                assert_eq!(notes.matches("Epic flow walk").count(), 1, "team={team}: {notes}");
                assert_eq!(notes.matches("cells=16").count(), 1, "duplicated receipt body: {notes}");
                assert!(notes.contains(&published.notes), "proof detached from receipt: {notes}");
                assert!(notes.contains(history), "unrelated proof lost: {notes}");
                assert_eq!(notes.matches("later unrelated note").count(), 1);
                assert_eq!(notes.matches(orphan_tail).count(), usize::from(seed.contains(orphan_tail)), "{notes}");
            }
        }
    }
}

/// GH #2105: the merge owner applies the parking machine's early row (which
/// carries a published proof), then the park itself arrives. Restoring the
/// proof used to mint an apply-time clock, so the park looked older than the
/// local row and was dropped; the owner kept seeing the task in progress.
#[tokio::test]
async fn park_after_proof_bearing_pull_is_not_outranked_by_the_apply_clock_gh2105() {
    use crate::mcp::CasCore;
    use crate::mcp::tools::TaskNotesRequest;
    use rmcp::handler::server::wrapper::Parameters;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = "park-sync-project";
    // Machine B (parking machine) publishes a proof on its task.
    let parking = tempfile::tempdir().unwrap();
    let b_root = crate::store::init_cas_dir(parking.path()).unwrap();
    std::fs::write(b_root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let b_tasks = crate::store::open_task_store_local(&b_root).unwrap();
    let mut task = Task::new("cas-park-sync".into(), "Park sync".into());
    task.origin_project = Some(project.into());
    b_tasks.add(&task).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&b_root).unwrap();
    artifacts.record_local(&cas_store::NewArtifact {
        id: "art-park-sync".into(), task_id: task.id.clone(), name: "LEDGER.md".into(),
        mime: "text/markdown".into(), size_bytes: 11,
        sha256: "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9".into(),
    }).unwrap();
    artifacts.mark_uploaded("art-park-sync", "cloud-park-sync").unwrap();
    artifacts.mark_committed("art-park-sync", None).unwrap();
    let core = CasCore::with_daemon(b_root.clone(), None, None);
    core.set_agent_id_for_testing("park-test-agent".into());
    core.cas_task_notes(Parameters(TaskNotesRequest {
        id: task.id.clone(), note_type: "platform_proof".into(),
        note: "Park proof\n\nLedger: art-park-sync\ncells=1; PASS=1".into(),
        supervisor_override: None, reason: None,
    })).await.unwrap();
    let mut working = b_tasks.get(&task.id).unwrap();
    working.status = TaskStatus::InProgress;
    working.updated_at = chrono::Utc::now() - chrono::Duration::seconds(2);
    let mut parked = working.clone();
    parked.status = TaskStatus::AwaitingMerge;
    parked.updated_at = working.updated_at + chrono::Duration::milliseconds(400);

    // Machine A (merge owner) pulls the working row first, then the park.
    let server = MockServer::start().await;
    for (row, first) in [(&working, true), (&parked, false)] {
        let mock = Mock::given(method("GET")).and(path("/api/sync/pull"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks": [row], "pulled_at": "2026-11-18T04:05:00Z", "team_id": "park-team", "status": "ok"
            })));
        if first { mock.up_to_n_times(1).mount(&server).await } else { mock.mount(&server).await }
    }
    let owner = tempfile::tempdir().unwrap();
    let a_root = crate::store::init_cas_dir(owner.path()).unwrap();
    std::fs::write(a_root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let a_tasks = crate::store::open_task_store_local(&a_root).unwrap();
    let mut local = task.clone();
    local.updated_at = working.updated_at - chrono::Duration::hours(1);
    a_tasks.add(&local).unwrap();
    let queue = Arc::new(SyncQueue::open(&a_root).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(queue, CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &a_root);
    let entries = crate::store::open_store_local(&a_root).unwrap();
    let rules = crate::store::open_rule_store_local(&a_root).unwrap();
    let skills = crate::store::open_skill_store_local(&a_root).unwrap();
    for expected in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let result = syncer.pull(&*entries, &*a_tasks, &*rules, &*skills,
            &*crate::store::open_spec_store(&a_root).unwrap(),
            &*crate::store::open_event_store(&a_root).unwrap(),
            &*crate::store::open_prompt_store(&a_root).unwrap(),
            &*crate::store::open_file_change_store(&a_root).unwrap(),
            &*crate::store::open_commit_link_store(&a_root).unwrap()).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(a_tasks.get(&task.id).unwrap().status, expected);
    }
}

#[tokio::test]
async fn concurrent_team_note_push_preserves_new_artifact_through_guarded_pull_cas_d655() {
    use crate::cloud::{EntityType, SyncOperation};
    use std::sync::Mutex;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    for (team_scope, row_receipts) in [(true, true), (false, true), (true, false), (false, false)] {
        let _env = crate::test_env_guard::TestEnvGuard::temp_home();
        let project = "artifact-race-project";
        let team = "artifact-race-team";
        let prior_cursor = "2026-11-14T09:20:00Z";
        let mut original = Task::new("cas-artifact-race".into(), "Concurrent notes".into());
        original.origin_project = Some(project.into());
        original.updated_at = prior_cursor.parse().unwrap();
        original.notes = "[2026-11-14 09:16] shared history".into();
        let server = MockServer::start().await;
        let remote = Arc::new(Mutex::new((serde_json::to_value(&original).unwrap(), 7i64)));
        let writing = Arc::clone(&remote);
        Mock::given(method("POST"))
            .and(path(if team_scope { format!("/api/teams/{team}/sync/push") } else { "/api/sync/push".into() }))
            .respond_with(move |request: &wiremock::Request| {
                let mut task = decode_push_body(request)["tasks"][0].clone();
                let mut state = writing.lock().unwrap();
                // The real CAS predicate includes timestamp compatibility when
                // a client omits its observed revision.
                let accepted = task.get("revision").is_none()
                    || crate::cloud::wire_revision(&task) == Some(state.1);
                let id = task["id"].as_str().unwrap().to_string();
                if accepted {
                    state.1 += 1;
                    task.as_object_mut().unwrap().remove("revision");
                    state.0 = task;
                    let detail = serde_json::json!({"inserted":0,"updated":1,"skipped":0,
                        "accepted": {id.clone(): {"revision":state.1.to_string()}}});
                    let rows = serde_json::json!([{"entity_type":"tasks","id":id,"outcome":"updated"}]);
                    let mut body = if team_scope {
                        serde_json::json!({"synced":{"tasks":detail},"rows":rows})
                    } else { serde_json::json!({"tasks":detail,"rows":rows}) };
                    if !row_receipts { body.as_object_mut().unwrap().remove("rows"); }
                    ResponseTemplate::new(200).set_body_json(body)
                } else {
                    let detail = serde_json::json!({"inserted":0,"updated":0,"skipped":1,
                        "rejected":[{"id":id,"reason":"revision_conflict",
                            "current_revision":state.1.to_string()}]});
                    let rows = serde_json::json!([{"entity_type":"tasks","id":id,
                        "outcome":"rejected","reason":"revision_conflict"}]);
                    let mut body = if team_scope {
                        serde_json::json!({"synced":{"tasks":detail},"rows":rows})
                    } else { serde_json::json!({"tasks":detail,"rows":rows}) };
                    if !row_receipts { body.as_object_mut().unwrap().remove("rows"); }
                    ResponseTemplate::new(200).set_body_json(body)
                }
            }).mount(&server).await;
        let reading = Arc::clone(&remote);
        Mock::given(method("GET"))
            .and(path(if team_scope { format!("/api/teams/{team}/sync/pull") } else { "/api/sync/pull".into() }))
            .respond_with(move |_: &wiremock::Request| {
                let state = reading.lock().unwrap();
                let mut task = state.0.clone();
                task["revision"] = serde_json::json!(state.1.to_string());
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tasks":[task],"task_dependencies":[],"team_id":team,
                    "pulled_at":"2026-11-14T09:40:00Z","status":"ok"
                }))
            }).mount(&server).await;
        let mut machines = Vec::new();
        for _ in 0..2 {
            let temp = tempfile::tempdir().unwrap();
            let root = crate::store::init_cas_dir(temp.path()).unwrap();
            std::fs::write(root.join("config.toml"),
                format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
            let tasks = crate::store::open_task_store_local(&root).unwrap();
            tasks.add(&original).unwrap();
            let queue = Arc::new(SyncQueue::open(&root).unwrap());
            queue.init().unwrap();
            queue.record_revision(EntityType::Task, &original.id, 7).unwrap();
            queue.set_metadata(&if team_scope { format!("last_team_pull_at_{team}_{project}") } else { "last_pull_at".into() }, prior_cursor).unwrap();
            let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
                endpoint:server.uri(),token:Some("test-token".into()),..Default::default()
            }, CloudSyncerConfig::default(), project.into(), &root);
            machines.push((temp, root, tasks, queue, syncer));
        }
        let (_, publisher_root, publisher, publisher_queue, publisher_sync) = &machines[0];
        publisher.append_note(&original.id, "publisher's shared tail").unwrap();
        let artifacts = cas_store::SqliteArtifactStore::open(publisher_root).unwrap();
        artifacts.record_local(&cas_store::NewArtifact {
            id:"art-concurrent-proof".into(),task_id:original.id.clone(),name:"release-inputs.json".into(),
            mime:"application/json".into(),size_bytes:11,
            sha256:"b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9".into(),
        }).unwrap();
        artifacts.mark_uploaded("art-concurrent-proof", "cloud-concurrent-proof").unwrap();
        artifacts.mark_committed("art-concurrent-proof", None).unwrap();
        let proof = artifacts.get("art-concurrent-proof").unwrap().unwrap();
        crate::artifacts::proof::record_published(publisher_root, &proof).unwrap();
        let mut published = publisher.get(&original.id).unwrap();
        published.status = TaskStatus::Closed;
        published.updated_at = "2026-11-14T09:32:32Z".parse().unwrap();
        publisher.update(&published).unwrap();
        let (_, receiver_root, receiver, receiver_queue, receiver_sync) = &machines[1];
        let mut concurrent = original.clone();
        concurrent.status = TaskStatus::InProgress;
        concurrent.updated_at = "2026-11-14T09:35:00Z".parse().unwrap();
        concurrent.notes.push_str("\n\n[2026-11-14 09:35] receiver's independent append");
        receiver.update(&concurrent).unwrap();
        for (queue, task) in [(publisher_queue, &published), (receiver_queue, &concurrent)] {
            let payload = serde_json::to_string(task).unwrap();
            if team_scope {
                queue.enqueue_for_team(EntityType::Task, &task.id, SyncOperation::Upsert, Some(&payload), team).unwrap();
            } else { queue.enqueue(EntityType::Task, &task.id, SyncOperation::Upsert, Some(&payload)).unwrap(); }
        }
        let push = |syncer: &CloudSyncer| if team_scope { syncer.push_team(team) } else { syncer.push() };
        assert_eq!(push(publisher_sync).unwrap().pushed_tasks, 1);
        let rejected = push(receiver_sync).unwrap();
        // A retry before the pull must not fall back to unguarded timestamp LWW.
        let retried = push(receiver_sync).unwrap();
        assert!(crate::artifacts::lookup_metadata(receiver_root, None, &proof.id)
            .unwrap_err().downcast_ref::<crate::artifacts::MetadataUnavailable>().is_some());
        let entries = crate::store::open_store_local(receiver_root).unwrap();
        let rules = crate::store::open_rule_store_local(receiver_root).unwrap();
        let skills = crate::store::open_skill_store_local(receiver_root).unwrap();
        let result = if team_scope {
            receiver_sync.pull_team(team, project, &*entries, &**receiver, &*rules, &*skills)
        } else {
            receiver_sync.pull(&*entries, &**receiver, &*rules, &*skills,
                &*crate::store::open_spec_store(receiver_root).unwrap(),
                &*crate::store::open_event_store(receiver_root).unwrap(),
                &*crate::store::open_prompt_store(receiver_root).unwrap(),
                &*crate::store::open_file_change_store(receiver_root).unwrap(),
                &*crate::store::open_commit_link_store(receiver_root).unwrap())
        }.unwrap();
        assert!(result.conflicts_resolved > 0);
        let retained = receiver.get(&original.id).unwrap();
        assert_eq!(retained.status, concurrent.status);
        assert!(cas_store::task_note_markers::note_blocks(&concurrent.notes).iter().all(|block| retained.notes.contains(block)));
        let recovered = crate::artifacts::lookup_metadata(receiver_root, None, &proof.id).unwrap();
        assert_eq!(recovered.cloud_artifact_id, proof.cloud_artifact_id);
        assert_eq!(recovered.sha256, proof.sha256);
        assert_eq!(publisher_queue.revision(EntityType::Task, &original.id).unwrap(), Some(8));
        let delivered = push(receiver_sync).unwrap();
        assert_eq!(delivered.pushed_tasks, 1, "{delivered:?}");
        assert!(receiver_queue.pending_for_team(team, 10, 5).unwrap().is_empty());
        assert!(receiver_queue.pending(10, 5).unwrap().is_empty());
        assert_eq!(receiver_queue.revision(EntityType::Task, &original.id).unwrap(), Some(9));
        let state = remote.lock().unwrap();
        let delivered_task: Task = serde_json::from_value(state.0.clone()).unwrap();
        assert_eq!(delivered_task.status, concurrent.status);
        assert!(cas_store::task_note_markers::note_blocks(&concurrent.notes).iter().all(|block| delivered_task.notes.contains(block)));
        for notes in [&published.notes, &concurrent.notes] {
            for block in cas_store::task_note_markers::note_blocks(notes) {
                assert_eq!(delivered_task.notes.matches(block).count(), 1);
            }
        }
        drop(state);
        assert_eq!(rejected.pushed_tasks, 0);
        assert_eq!(retried.pushed_tasks, 0);
        assert!(server.received_requests().await.unwrap().iter().any(|request|
            request.url.query_pairs().any(|(key, value)| key == "since" && value == prior_cursor)));
    }
}

/// GH #2318: start and park a team task through the production writer (each
/// transition queues its upsert), then lose the push to a newer cloud revision.
/// The parked local delivery outranks the cloud's older Open row, so the pull
/// skips applying it; that one pull must still rebase the rejected push on the
/// cloud revision, or the park never reaches the cloud.
#[tokio::test]
async fn one_pull_rebases_a_rejected_park_that_outranks_the_remote_open_row_gh_2318() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use std::sync::Mutex;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (project, team) = ("park-rebase-project", "park-rebase-team");
    let mut open = Task::new("cas-park-rebase".into(), "request_changes left this Open".into());
    open.origin_project = Some(project.into());
    open.updated_at = chrono::Utc::now() - chrono::Duration::hours(2);

    let server = MockServer::start().await;
    let remote = Arc::new(Mutex::new((serde_json::to_value(&open).unwrap(), 8i64)));
    let writing = Arc::clone(&remote);
    Mock::given(method("POST")).and(path(format!("/api/teams/{team}/sync/push")))
        .respond_with(move |request: &wiremock::Request| {
            let mut task = decode_push_body(request)["tasks"][0].clone();
            let mut state = writing.lock().unwrap();
            let id = task["id"].as_str().unwrap().to_string();
            let detail = if crate::cloud::wire_revision(&task) == Some(state.1) {
                state.1 += 1;
                task.as_object_mut().unwrap().remove("revision");
                state.0 = task;
                serde_json::json!({"inserted":0,"updated":1,"skipped":0,
                    "accepted": {id.clone(): {"revision": state.1.to_string(), "canonical_id": project}}})
            } else {
                serde_json::json!({"inserted":0,"updated":0,"skipped":1,
                    "rejected":[{"id":id,"reason":"revision_conflict","existing_canonical_id":project,
                        "current_revision":state.1.to_string()}]})
            };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"tasks":detail}}))
        }).mount(&server).await;
    let reading = Arc::clone(&remote);
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(move |_: &wiremock::Request| {
            let state = reading.lock().unwrap();
            let mut task = state.0.clone();
            // The team-pull producer overlays revision, project and team on the stored body.
            task["revision"] = serde_json::json!(state.1.to_string());
            task["project_id"] = serde_json::json!(project);
            task["team_id"] = serde_json::json!(team);
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks":[task],"task_dependencies":[],"team_id":team,
                "pulled_at":"2026-11-22T23:00:00Z","status":"ok"
            }))
        }).mount(&server).await;

    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let local: Arc<dyn TaskStore> = Arc::from(crate::store::open_task_store_local(&root).unwrap());
    local.add(&open).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    // The builder last saw revision 4; the owner's request_changes made it 8.
    queue.record_revision(EntityType::Task, &open.id, 4).unwrap();
    let config = CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()),
        team_id: Some(team.into()), team_only: true, ..Default::default()
    };
    let writer = crate::store::SyncingTaskStore::new(Arc::clone(&local), Arc::clone(&queue))
        .with_cloud_config(Arc::new(config.clone()));
    // Start, then park, through the production writer: each local status
    // transition must queue its own team upsert.
    for status in [TaskStatus::InProgress, TaskStatus::AwaitingMerge] {
        let current = local.get(&open.id).unwrap();
        let mut next = current.clone();
        next.status = status;
        writer.update_if_current(&next, &current).unwrap();
        let queued = queue.pending_for_team(team, 10, 5).unwrap();
        assert_eq!(queued.len(), 1, "{status:?} was not queued");
        let payload: serde_json::Value = serde_json::from_str(queued[0].payload.as_deref().unwrap()).unwrap();
        assert_eq!(payload["status"], serde_json::to_value(status).unwrap());
    }
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), config,
        CloudSyncerConfig::default(), project.into(), &root);

    assert_eq!(syncer.push_team(team).unwrap().pushed_tasks, 0);
    let pulled = syncer.pull_team(team, project,
        &*crate::store::open_store_local(&root).unwrap(), &*local,
        &*crate::store::open_rule_store_local(&root).unwrap(),
        &*crate::store::open_skill_store_local(&root).unwrap()).unwrap();
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
    assert_eq!(local.get(&open.id).unwrap().status, TaskStatus::AwaitingMerge);
    assert_eq!(queue.revision(EntityType::Task, &open.id).unwrap(), Some(8));

    assert_eq!(syncer.push_team(team).unwrap().pushed_tasks, 1);
    assert!(queue.pending_for_team(team, 10, 5).unwrap().is_empty());
    let state = remote.lock().unwrap();
    assert_eq!(state.0["status"], "awaiting_merge");
    assert_eq!(state.1, 9);
}


#[tokio::test]
async fn team_pull_delivery_transaction_rejects_even_newer_lifecycle_row() {
    let project = "delivery-owner";
    let mut local = Task::new("cas-86eb-delivery".into(), "parked delivery".into());
    local.status = TaskStatus::AwaitingMerge;
    local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    local.pending_worktree_merge = true;
    local.deliverables.parked_branch = Some("factory/replay".into());
    let mut raw = team_task_fixture(
        &local.id,
        TaskStatus::InProgress,
        project,
        project,
        local.updated_at + chrono::Duration::minutes(1),
    );
    // A valid remote action reaches the independent live-delivery veto.
    raw["notes"] = serde_json::json!(format!(
        "[{}] Decision: changes requested by supervisor. Correct delivery",
        (local.updated_at + chrono::Duration::minutes(1)).format("%Y-%m-%d %H:%M"),
    ));
    let (_temp, result, store, queue) = pull_team_fixtures_with_delivery(
        project,
        vec![raw],
        vec![local.clone()],
        Vec::new(),
        Vec::new(),
        1,
        Some(cas_types::WorkerDeliveryState::AwaitingMerge),
        None,
    )
    .await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let retained = store.get(&local.id).unwrap();
    assert!(retained.lifecycle_matches(&local));
    assert_eq!(retained.updated_at, local.updated_at);
    assert_eq!(result.pulled_tasks, 0);
    assert!(result.task_status_transitions.is_empty());
    let conflicts = queue.list_conflicts(10).unwrap();
    assert!(conflicts.iter().any(|conflict| {
        conflict.strategy == "task_lifecycle_guard"
            && conflict.winner_side == "local"
            && conflict
                .discarded_row_json
                .contains("local_mutation_or_delivery")
    }));
}

#[tokio::test]
async fn team_pull_authorized_reopen_requires_fresh_row_even_with_reopen_note() {
    for fresh in [false, true] {
        let project = "reopen-owner";
        let mut local = Task::new("cas-86eb-reopen".into(), "delivered".into());
        local.status = TaskStatus::Closed;
        local.closed_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        local.close_reason = Some("delivered cycle".into());
        let mut remote = local.clone();
        remote.status = TaskStatus::Open;
        remote.closed_at = None;
        remote.close_reason = None;
        remote.updated_at += chrono::Duration::seconds(if fresh { 1 } else { -1 });
        remote.notes = format!(
            "[{}] Reopened: actor=supervisor reason=regression",
            chrono::Utc::now().format("%Y-%m-%d %H:%M")
        );
        let mut raw = serde_json::to_value(remote).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw["origin_project"] = serde_json::json!(project);
        let (_temp, result, store, _queue) = pull_team_fixtures_with_delivery(
            project,
            vec![raw],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            Some(cas_types::WorkerDeliveryState::Delivered),
            None,
        )
        .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(
            store.get(&local.id).unwrap().status,
            if fresh {
                TaskStatus::Open
            } else {
                TaskStatus::Closed
            }
        );
        assert_eq!(result.pulled_tasks, usize::from(fresh));
    }
}

/// cas-a836 (Nov 12, 2:33 PM ET): soundwave's supervisor ran request_changes
/// on cas-98d2 and cas-e50f, deliveries parked on prowl. request_changes
/// commits through cas-store directly, so nothing was queued for Cloud and
/// prowl kept both tasks AwaitingMerge until a supervisor mirrored the verdict.
/// Reopen and standalone verification verdicts share the direct-write path;
/// no later note or request_changes may mask a verdict that was never queued.
#[tokio::test]
async fn peer_verdicts_reopen_the_owning_store_cas_a836() {
    use rmcp::handler::server::wrapper::Parameters;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let server = MockServer::start().await;
    let row = |id: &str, status: TaskStatus| {
        let mut task = Task::new(id.into(), "Peer-owned delivery".into());
        task.origin_project = Some("review-project".into());
        task.status = status;
        task.assignee = Some("owner-worker".into());
        task.updated_at -= chrono::Duration::hours(1);
        task
    };
    let (mut parked, closed) = (row("cas-a836-parked", TaskStatus::AwaitingMerge), row("cas-a836-closed", TaskStatus::Closed));
    let target = cas_types::WorkTarget { repo_selector:"project:review-project".into(), target_branch:"epic/review".into() };
    parked.deliverables.work_target = Some(target.clone());
    parked.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target:target, assignee:"owner-worker".into(), branch:"factory/owner-worker".into(), base_sha:"0".repeat(40),
    });
    parked.deliverables.record_park(Some("factory/owner-worker"), Some(&"a".repeat(40)), Some("owner-worker"));
    let verdict_cases = [
        ("cas-a836-approved-delivery", "approved", true, TaskStatus::AwaitingMerge),
        ("cas-a836-rejected-delivery", "rejected", true, TaskStatus::Blocked),
        ("cas-a836-approved-task", "approved", false, TaskStatus::InProgress),
        ("cas-a836-rejected-task", "rejected", false, TaskStatus::InProgress),
    ];
    let machine = |logged_in: bool| {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"review-project\"\n").unwrap();
        if logged_in {
            CloudConfig {
                endpoint: server.uri(), token: Some("test-token".into()),
                team_id: Some("review-team".into()), ..Default::default()
            }.save_to_cas_dir(&root).unwrap();
        }
        let tasks = crate::store::open_task_store_local(&root).unwrap();
        tasks.add(&parked).unwrap();
        tasks.add(&closed).unwrap();
        for (id, _, delivery, _) in verdict_cases {
            let mut task = row(id, TaskStatus::InProgress);
            task.pending_verification = true;
            if delivery {
                // The real park path records this anchor and mints its delivery cycle.
                task.deliverables.factory_branch_anchor = Some("a".repeat(40));
            } else {
                task.task_type = cas_types::TaskType::Epic;
            }
            tasks.add(&task).unwrap();
        }
        let mut invalid_proof = row("cas-a836-invalid-proof", TaskStatus::InProgress);
        invalid_proof.pending_verification = true;
        tasks.add(&invalid_proof).unwrap();
        (dir, root)
    };
    let (_reviewer_dir, reviewer) = machine(true);
    let (_owner_dir, owner) = machine(false);

    env.set("CAS_AGENT_ROLE", "supervisor");
    let core = crate::mcp::CasCore::with_daemon(reviewer.clone(), None, None);
    core.set_agent_id_for_testing("peer-supervisor".into());
    core.open_agent_store().unwrap().register(&cas_types::Agent::new_with_role(
        "peer-supervisor".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    )).unwrap();
    for (id, status, delivery, expected) in verdict_cases {
        let deadline = chrono::Utc::now() + chrono::Duration::minutes(10);
        let dispatch = if delivery {
            let input = cas_types::WorkerCompletionReceiptInput {
                task_id: id.into(), worker_agent_id: "owner-worker".into(),
                repo_selector: "remote:github.com/org/review".into(),
                source_branch: "factory/owner-worker".into(), commit_sha: "a".repeat(40),
                merge_base_sha: "b".repeat(40), target_branch: "epic/review".into(),
                target_sha: "c".repeat(40), proof_reference: "proof:review".into(),
                scope_summary: "review".into(), artifact_path: None,
            };
            let receipt = cas_store::build_worker_completion_receipt(&input, "owner-worker", chrono::Utc::now());
            cas_store::create_worker_delivery_with_dispatch(
                &reviewer, &receipt, cas_types::WorkerDeliveryState::AwaitingVerification,
                "owner-worker", "peer-supervisor", deadline,
            ).unwrap().1
        } else {
            cas_store::create_verification_dispatch_bound(
                &reviewer, id, "owner-worker", "peer-supervisor",
                &cas_types::VerificationProofBoundary::task(), deadline, false,
            ).unwrap()
        };
        let result = core.cas_verification_add(Parameters(serde_json::from_value(serde_json::json!({
            "task_id": id, "dispatch_id": dispatch.id, "status": status,
            "verification_type": if delivery { "task" } else { "epic" },
            "summary": "Standalone peer verdict",
        })).unwrap())).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{id}: {result:?}");
        let local = crate::store::open_task_store_local(&reviewer).unwrap().get(id).unwrap();
        assert_eq!(local.status, expected, "{id}");
        assert!(!local.pending_verification, "{id}");
        let queue = SyncQueue::open(&reviewer).unwrap();
        let queued = queue.pending_for_team("review-team", 20, 5).unwrap();
        assert!(queued.iter().any(|item| item.entity_id == id), "verdict not queued: {id}");
    }
    // A rejected stale proof takes an early return before the verdict
    // transaction. Its direct pending-flag clear must also reach the owner.
    let missing = reviewer.join("unavailable-proof-root").to_string_lossy().into_owned();
    let invalid_dispatch = cas_store::create_verification_dispatch_bound(
        &reviewer, "cas-a836-invalid-proof", "owner-worker", "peer-supervisor",
        &cas_types::VerificationProofBoundary::task_at(cas_types::RepositoryProofBoundary {
            peer_premerge: None, repository_root: missing.clone(), worktree_root: missing,
            head_commit: "d".repeat(40), state_digest: "e".repeat(64),
            target_branch: None, anchor_commits: Vec::new(),
        }), chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    assert!(core.cas_verification_add(Parameters(serde_json::from_value(serde_json::json!({
        "task_id": "cas-a836-invalid-proof", "dispatch_id": invalid_dispatch.id,
        "status": "approved", "summary": "Proof is no longer available",
    })).unwrap())).await.is_err());
    assert_eq!(cas_store::get_verification_dispatch(&reviewer, &invalid_dispatch.id).unwrap().state,
        cas_types::VerificationDispatchState::Invalidated);
    let decision = "Verifier rejected the delivery; add the missing guard.";
    core.cas_task_request_changes(Parameters(crate::mcp::tools::TaskRequestChangesRequest { class_audit: None,
        id: parked.id.clone(), reason: decision.into(),
    })).await.unwrap();

    // cas-08e0: transport the real queue before any later note can mask a
    // missing verdict, then repeat with the actual AC-update handler.
    let remote = Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let writing = remote.clone();
    Mock::given(method("POST")).and(path("/api/teams/review-team/sync/push"))
        .respond_with(move |request: &wiremock::Request| {
            let body = decode_push_body(request);
            let rows = body["tasks"].as_array().expect("task push envelope");
            let mut remote = writing.lock().unwrap();
            // Cloud 82b49ba9: lib/sync-push.ts:393-495, sync-push-response.ts,
            // and teams/[teamId]/sync/{push,pull}/route.ts. Persist decimal
            // revisions across HTTP requests and apply actual CAS/legacy LWW.
            assert_eq!(body["project_canonical_id"], "review-project");
            let (mut inserted, mut updated, mut skipped) = (0, 0, 0);
            let mut accepted = serde_json::Map::new();
            let mut rejected = Vec::new();
            let mut outcomes = Vec::new();
            for row in rows {
                let id = row["id"].as_str().unwrap().to_string();
                let previous = remote.get(&id);
                let revision = previous.and_then(crate::cloud::wire_revision);
                let expected = crate::cloud::wire_revision(row);
                let accepts = previous.is_none() || match expected {
                    Some(expected) => revision == Some(expected),
                    None => row["updated_at"].as_str().unwrap().parse::<chrono::DateTime<chrono::Utc>>().unwrap()
                        > previous.unwrap()["updated_at"].as_str().unwrap().parse::<chrono::DateTime<chrono::Utc>>().unwrap(),
                };
                if accepts {
                    let outcome = if previous.is_none() { inserted += 1; "inserted" } else { updated += 1; "updated" };
                    let next = (revision.unwrap_or(0) + 1).to_string();
                    let mut persisted = row.clone();
                    persisted["revision"] = serde_json::json!(next);
                    persisted["project_id"] = serde_json::json!("review-project");
                    persisted["team_id"] = serde_json::json!("review-team");
                    remote.insert(id.clone(), persisted);
                    accepted.insert(id.clone(), serde_json::json!({"revision":next,"canonical_id":"review-project"}));
                    outcomes.push(serde_json::json!({"entity_type":"tasks","id":id,"outcome":outcome}));
                } else {
                    skipped += 1;
                    if expected.is_some() {
                        rejected.push(serde_json::json!({"id":id,"reason":"revision_conflict","current_revision":revision.unwrap().to_string()}));
                        outcomes.push(serde_json::json!({"entity_type":"tasks","id":id,"outcome":"rejected","reason":"revision_conflict"}));
                    } else {
                        outcomes.push(serde_json::json!({"entity_type":"tasks","id":id,"outcome":"skipped_lww"}));
                    }
                }
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "synced":{"tasks":{"inserted":inserted,"updated":updated,"skipped":skipped,"accepted":accepted,"rejected":rejected}},
                "rows":outcomes,"canonical_id":"review-project"
            }))
        }).mount(&server).await;
    let reading = remote.clone();
    Mock::given(method("GET")).and(path("/api/teams/review-team/sync/pull"))
        .respond_with(move |_: &wiremock::Request| {
            let rows: Vec<_> = reading.lock().unwrap().values().cloned().collect();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "tasks": rows, "pulled_at": chrono::Utc::now().to_rfc3339(),
                "team_id": "review-team", "status": "ok"
            }))
        }).mount(&server).await;
    let source_queue = Arc::new(SyncQueue::open(&reviewer).unwrap());
    let pusher = CloudSyncer::new_for_project(source_queue.clone(), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), "review-project".into(), &reviewer);
    let queue = Arc::new(SyncQueue::open(&owner).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(queue, CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), "review-project".into(), &owner);
    let tasks = crate::store::open_task_store_local(&owner).unwrap();
    let round_trip = || {
        let pushed = pusher.push_team("review-team").unwrap();
        assert!(pushed.errors.is_empty(), "{:?}", pushed.errors);
        assert!(pushed.pushed_tasks > 0);
        assert!(source_queue.pending_for_team("review-team", 20, 5).unwrap().is_empty());
        let result = syncer.pull_team(
            "review-team", "review-project",
            &*crate::store::open_store_local(&owner).unwrap(), &*tasks,
            &*crate::store::open_rule_store_local(&owner).unwrap(),
            &*crate::store::open_skill_store_local(&owner).unwrap(),
        ).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let returned = tasks.get(&parked.id).unwrap();
        assert_eq!(returned.status, TaskStatus::Open);
        assert!(returned.notes.contains(decision));
        assert_eq!(returned.assignee, parked.assignee);
        result
    };
    round_trip();
    let acceptance = "A peer-owned delivery reopens with the supervisor decision and amended acceptance criteria.";
    core.cas_task_update(Parameters(serde_json::from_value(serde_json::json!({
        "id": parked.id, "acceptance_criteria": acceptance,
    })).unwrap())).await.unwrap();
    round_trip();
    assert_eq!(tasks.get(&parked.id).unwrap().acceptance_criteria, acceptance);

    let discovery = "Peer verifier found the guard missing on the retry path.";
    core.cas_task_notes(Parameters(crate::mcp::tools::TaskNotesRequest {
        id: parked.id.clone(), note_type: "discovery".into(), note: discovery.into(),
        supervisor_override: None, reason: None,
    })).await.unwrap();
    core.cas_task_reopen(Parameters(crate::mcp::tools::TaskReopenRequest {
        id: closed.id.clone(), reason: Some("Regression found after release.".into()),
    })).await.unwrap();
    let result = round_trip();

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let returned = tasks.get(&parked.id).unwrap();
    assert_eq!(returned.status, TaskStatus::Open, "request_changes never reached the owner");
    assert!(returned.notes.contains(discovery), "discovery note lost");
    assert_eq!(returned.assignee, parked.assignee);
    assert_eq!(tasks.get(&closed.id).unwrap().status, TaskStatus::Open, "reopen never reached the owner");
    for (id, _, _, expected) in verdict_cases {
        let received = tasks.get(id).unwrap();
        assert_eq!(received.status, expected, "{id}");
        assert!(!received.pending_verification, "{id}");
        assert_eq!(received.assignee.as_deref(), Some("owner-worker"));
    }
    let invalidated = tasks.get("cas-a836-invalid-proof").unwrap();
    assert_eq!(invalidated.status, TaskStatus::InProgress);
    assert!(!invalidated.pending_verification);

    // GH #2105: the builder received request_changes through the real pull.
    // Re-park through the production syncing writer, then advance the owner's
    // body clock before its real HTTP pull observes that completed delivery.
    let builder_tasks: Arc<dyn crate::store::TaskStore> = Arc::from(crate::store::open_task_store_local(&owner).unwrap());
    let builder_queue = Arc::new(SyncQueue::open(&owner).unwrap());
    let builder_config = Arc::new(CloudConfig {
        endpoint:server.uri(), token:Some("test-token".into()), team_id:Some("review-team".into()), team_only:true,
        ..Default::default()
    });
    let builder_writer = crate::store::SyncingTaskStore::new(builder_tasks.clone(), builder_queue.clone())
        .with_cloud_config(builder_config.clone());
    let mut repair = builder_tasks.get(&parked.id).unwrap();
    assert_eq!(repair.status, TaskStatus::Open);
    repair.status = TaskStatus::InProgress;
    builder_writer.update(&repair).unwrap();
    repair = builder_tasks.get(&parked.id).unwrap();
    repair.status = TaskStatus::AwaitingMerge;
    repair.deliverables.record_park(Some("factory/owner-worker"), Some(&"b".repeat(40)), Some("owner-worker"));
    repair.notes.push_str(&format!("\n\n{}", crate::mcp::tools::core::task::audit::parked_note(chrono::Utc::now(), "MERGE REQUIRED")));
    let expected = builder_tasks.get(&parked.id).unwrap();
    builder_writer.update_if_current(&repair, &expected).unwrap();
    assert!(!builder_queue.pending_for_team("review-team", 20, 5).unwrap().is_empty());
    let reviewer_tasks = crate::store::open_task_store_local(&reviewer).unwrap();
    let bookkeeping = "[2026-11-21 23:00] Owner bookkeeping after builder re-park";
    reviewer_tasks.append_note(&parked.id, bookkeeping).unwrap();
    assert!(reviewer_tasks.get(&parked.id).unwrap().updated_at > builder_tasks.get(&parked.id).unwrap().updated_at);
    let builder_pusher = CloudSyncer::new_for_project(builder_queue, (*builder_config).clone(),
        CloudSyncerConfig::default(), "review-project".into(), &owner);
    let baseline = reviewer_tasks.get(&parked.id).unwrap();
    let decision_block = baseline.notes.rsplit("\n\n").find(|block|
        block.contains(cas_store::REQUEST_CHANGES_AUDIT_PREFIX)).unwrap();
    let park_block = repair.notes.rsplit("\n\n").find(|block|
        block.contains(crate::mcp::tools::core::task::audit::PARKED_STATE)).unwrap();
    for case in ["no-ack", "park-before-ack", "new-owner-decision", "valid"] {
        let mut incoming = repair.clone();
        let mut receiver = baseline.clone();
        match case {
            "no-ack" => incoming.notes = incoming.notes.split("\n\n")
                .filter(|block| block.trim() != decision_block.trim()).collect::<Vec<_>>().join("\n\n"),
            "park-before-ack" => incoming.notes = format!("{park_block}\n\n{}",
                incoming.notes.split("\n\n").filter(|block| block.trim() != park_block.trim())
                    .collect::<Vec<_>>().join("\n\n")),
            "new-owner-decision" => receiver.notes.push_str(&format!("\n\n{}",
                cas_store::request_changes_audit_note(chrono::Utc::now(), "A new owner review", "Keep the correction branch"))),
            _ => {}
        }
        let current = builder_tasks.get(&parked.id).unwrap();
        builder_writer.update_if_current(&incoming, &current).unwrap();
        let current = reviewer_tasks.get(&parked.id).unwrap();
        reviewer_tasks.update_if_current(&receiver, &current).unwrap();
        assert!(reviewer_tasks.get(&parked.id).unwrap().updated_at > builder_tasks.get(&parked.id).unwrap().updated_at);
        let pushed = builder_pusher.push_team("review-team").unwrap();
        assert!(pushed.errors.is_empty(), "{case}: {pushed:?}");
        assert!(pushed.pushed_tasks > 0);
        assert_eq!(remote.lock().unwrap()[&parked.id]["status"], "awaiting_merge");
        let pulled = pusher.pull_team("review-team", "review-project",
            &*crate::store::open_store_local(&reviewer).unwrap(), &*reviewer_tasks,
            &*crate::store::open_rule_store_local(&reviewer).unwrap(),
            &*crate::store::open_skill_store_local(&reviewer).unwrap()).unwrap();
        assert!(pulled.errors.is_empty(), "{case}: {pulled:?}");
        let received = reviewer_tasks.get(&parked.id).unwrap();
        assert_eq!(received.status, if case == "valid" { TaskStatus::AwaitingMerge } else { TaskStatus::Open }, "{case}");
        if case == "valid" { assert_eq!(received.deliverables.factory_branch_anchor, Some("b".repeat(40))); }
        assert!(received.notes.contains(bookkeeping));
    }

}
