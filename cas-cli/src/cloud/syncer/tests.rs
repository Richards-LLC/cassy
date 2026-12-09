use std::sync::Arc;
use std::time::Duration;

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
    let _env = crate::test_support::TestEnvGuard::temp_home();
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

    let _env = crate::test_support::TestEnvGuard::temp_home();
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

    let _env = crate::test_support::TestEnvGuard::temp_home();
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
        let _env = crate::test_support::TestEnvGuard::temp_home();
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

    let _env = crate::test_support::TestEnvGuard::temp_home();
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
async fn legacy_queued_entry_recovers_stored_origin_and_unknown_row_is_skipped() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use cas_store::{RuleStore, SqliteRuleStore, SqliteStore, Store};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let entries = SqliteStore::open_with_origin_project(temp.path(), Some("p")).unwrap();
    entries.init().unwrap();
    entries
        .add(&crate::types::Entry::new(
            "legacy-local".into(),
            "local".into(),
        ))
        .unwrap();
    let mut unknown = crate::types::Entry::new("legacy-unknown".into(), "unknown".into());
    unknown.origin_project = Some("unknown".into());
    entries.add(&unknown).unwrap();
    let rules = SqliteRuleStore::open_with_origin_project(temp.path(), Some("p")).unwrap();
    rules.init().unwrap();
    rules
        .add(&crate::types::Rule::new(
            "legacy-rule".into(),
            "rule".into(),
        ))
        .unwrap();

    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["legacy-local", "legacy-unknown", "legacy-missing"] {
        queue
            .enqueue(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","scope":"project"}}"#)),
            )
            .unwrap();
    }
    let config = CloudSyncerConfig::default();
    let max_retries = config.max_retries;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        config,
        "p".into(),
        temp.path(),
    );
    let mut old_rule_payload = serde_json::json!({"id": "legacy-rule", "scope": "project"});
    assert!(
        syncer
            .restore_queued_origin(&mut old_rule_payload, EntityType::Rule, "legacy-rule", "p")
            .unwrap()
    );
    assert_eq!(old_rule_payload["origin_project"], "p");
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();
    assert_eq!(result.pushed_entries, 1);
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1);
    for row in &remaining {
        assert_eq!(row.entity_id, "legacy-missing");
        assert_eq!(row.retry_count, max_retries);
        assert!(
            row.last_error
                .as_deref()
                .unwrap()
                .contains("no attributable origin_project")
        );
    }
    assert_eq!(queue.unauthored_skipped_count().unwrap(), 1);

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let payload = decode_push_body(&requests[0]);
    assert_eq!(payload["entries"][0]["origin_project"], "p");
}

#[test]
fn test_sync_result_totals() {
    let result = SyncResult {
        pushed_entries: 5,
        pushed_tasks: 3,
        pushed_rules: 2,
        pushed_skills: 1,
        pushed_sessions: 4,
        pulled_entries: 10,
        pulled_tasks: 5,
        pulled_rules: 0,
        pulled_skills: 2,
        ..Default::default()
    };

    assert_eq!(result.total_pushed(), 15); // 5+3+2+1+4
    assert_eq!(result.total_pulled(), 17);
    assert!(!result.has_errors());
}

#[test]
fn test_sync_result_with_sessions() {
    let result = SyncResult {
        pushed_sessions: 10,
        ..Default::default()
    };

    assert_eq!(result.total_pushed(), 10);
    assert_eq!(result.pushed_sessions, 10);
}

#[test]
fn test_sync_result_has_errors() {
    let mut result = SyncResult::default();
    assert!(!result.has_errors());

    result.errors.push("Test error".to_string());
    assert!(result.has_errors());
}

#[test]
fn heal_summary_is_quiet_for_noop_and_exact_when_edges_change() {
    assert_eq!(SyncResult::default().dependency_heal_summary(), None);

    let result = SyncResult {
        healed_task_dependencies_to_cloud: 2,
        healed_task_dependencies_from_cloud: 3,
        ..Default::default()
    };
    assert_eq!(
        result.dependency_heal_summary().as_deref(),
        Some("healed 2 edge(s) to cloud, 3 from cloud")
    );
}

#[test]
fn conflict_recording_tracks_directional_counts_and_details() {
    use chrono::Utc;

    let now = Utc::now();
    let mut result = SyncResult::default();
    result.record_conflict(SyncConflict {
        entity_type: "entry".to_string(),
        entity_id: "local-wins".to_string(),
        local_updated: now,
        remote_updated: now,
        local_revision: None,
        remote_revision: None,
        resolution: ConflictResolution::KeepRecent,
        action: ConflictAction::UseLocal,
    });
    result.record_conflict(SyncConflict {
        entity_type: "task".to_string(),
        entity_id: "remote-wins".to_string(),
        local_updated: now,
        remote_updated: now,
        local_revision: None,
        remote_revision: None,
        resolution: ConflictResolution::RemoteWins,
        action: ConflictAction::UseRemote,
    });

    assert_eq!(result.conflicts_resolved, 2);
    assert_eq!(result.conflicts_resolved_local, 1);
    assert_eq!(result.conflicts_resolved_remote, 1);
    assert_eq!(result.conflicts.len(), 2);

    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["conflicts_resolved_local"], 1);
    assert_eq!(json["conflicts_resolved_remote"], 1);
}

#[test]
fn concise_errors_groups_parked_rejections_without_server_json() {
    let result = SyncResult {
        errors: vec![
            "permanent cloud rejection: reason=project_mismatch; entity=tasks; id=cas-1; existing_project=other".to_string(),
            "permanent cloud rejection: reason=project_mismatch; entity=tasks; id=cas-2; existing_project=other".to_string(),
            "cloud skipped 1 row; server response: {\"tasks\":{\"skipped\":1}}".to_string(),
        ],
        ..Default::default()
    };

    let summary = result.concise_errors().join("\n");
    assert!(summary.contains("project_mismatch: 2 item(s) parked"));
    assert!(summary.contains("cas-1, cas-2"));
    assert!(summary.contains("cas cloud queue --verbose"));
    assert!(!summary.contains("{\"tasks\""));
}

#[test]
fn test_config_defaults() {
    let config = CloudSyncerConfig::default();
    assert_eq!(config.timeout, Duration::from_secs(30));
    assert_eq!(config.max_retries, 5);
    assert_eq!(config.batch_size, 50);
}

#[test]
fn test_config_backoff_duration() {
    let config = CloudSyncerConfig::default();

    // First attempt: ~1000ms (plus jitter)
    let d0 = config.backoff_duration(0);
    assert!(d0.as_millis() >= 1000);
    assert!(d0.as_millis() < 1200); // Allow for jitter

    // Second attempt: ~2000ms
    let d1 = config.backoff_duration(1);
    assert!(d1.as_millis() >= 2000);

    // Third attempt: ~4000ms
    let d2 = config.backoff_duration(2);
    assert!(d2.as_millis() >= 4000);
}

#[test]
fn test_config_backoff_caps_at_max() {
    let config = CloudSyncerConfig::default();

    // Very high attempt should be capped at 2^6 = 64x
    let d_high = config.backoff_duration(100);
    // 1000 * 64 = 64000ms max (plus jitter)
    assert!(d_high.as_millis() < 70000);
}

#[test]
fn test_conflict_resolution_default() {
    let strategy = ConflictResolution::default();
    assert_eq!(strategy, ConflictResolution::RemoteWins);
}

#[test]
fn test_config_default_team_conflict_resolution() {
    let config = CloudSyncerConfig::default();
    assert_eq!(
        config.team_conflict_resolution,
        ConflictResolution::RemoteWins
    );
}

#[test]
fn new_binds_project_identity_to_queue_root() {
    let temp = tempfile::tempdir().unwrap();
    crate::cloud::set_canonical_id_in_config_toml(temp.path(), "root-project").unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());

    let syncer = CloudSyncer::new(
        queue,
        crate::cloud::CloudConfig::default(),
        CloudSyncerConfig::default(),
    );

    assert_eq!(
        syncer.personal_push_project_id().unwrap(),
        "root-project",
        "a syncer must resolve identity from its queue root, not process cwd"
    );
}

#[test]
fn new_keeps_two_queue_root_identities_separate() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    crate::cloud::set_canonical_id_in_config_toml(first.path(), "project-one").unwrap();
    crate::cloud::set_canonical_id_in_config_toml(second.path(), "project-two").unwrap();

    let first_syncer = CloudSyncer::new(
        Arc::new(SyncQueue::open(first.path()).unwrap()),
        crate::cloud::CloudConfig::default(),
        CloudSyncerConfig::default(),
    );
    let second_syncer = CloudSyncer::new(
        Arc::new(SyncQueue::open(second.path()).unwrap()),
        crate::cloud::CloudConfig::default(),
        CloudSyncerConfig::default(),
    );

    assert_eq!(
        first_syncer.personal_push_project_id().unwrap(),
        "project-one"
    );
    assert_eq!(
        second_syncer.personal_push_project_id().unwrap(),
        "project-two"
    );
}

#[test]
fn test_conflict_action_variants() {
    // Test all ConflictAction variants exist
    let _use_remote = ConflictAction::UseRemote;
    let _use_local = ConflictAction::UseLocal;
    let _skip = ConflictAction::Skip;
}

#[test]
fn test_sync_conflict_creation() {
    use chrono::Utc;
    let conflict = SyncConflict {
        entity_type: "entry".to_string(),
        entity_id: "test-123".to_string(),
        local_updated: Utc::now(),
        remote_updated: Utc::now(),
        local_revision: None,
        remote_revision: None,
        resolution: ConflictResolution::RemoteWins,
        action: ConflictAction::UseRemote,
    };

    assert_eq!(conflict.entity_type, "entry");
    assert_eq!(conflict.entity_id, "test-123");
    assert_eq!(conflict.resolution, ConflictResolution::RemoteWins);
    assert_eq!(conflict.action, ConflictAction::UseRemote);

    // Should not panic
    conflict.log();
}

// ---------------------------------------------------------------------------
// PushResponse: defensive client read of server-side cross-project skips.
// cas-f645 — paired with cas-d656 / cas-0bdc on the server.
// ---------------------------------------------------------------------------

#[test]
fn push_response_default_has_no_skipped_field() {
    // Sanity: the legacy "trust the 200" path relies on the default having
    // `skipped == None` so skipped_count_for(_) returns 0.
    let resp = PushResponse::default();
    assert!(resp.skipped.is_none());
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));
    assert_eq!(resp.skipped_count_for("tasks"), Ok(0));
}

#[test]
fn push_response_parses_skipped_field() {
    // The forward-looking wire shape: server returns a per-entity-type map.
    let body = r#"{"skipped":{"entries":3,"tasks":0}}"#;
    let resp: PushResponse = serde_json::from_str(body).expect("must parse");
    assert_eq!(resp.skipped_count_for("entries"), Ok(3));
    // Explicit 0 in the map is still reported as 0.
    assert_eq!(resp.skipped_count_for("tasks"), Ok(0));
    // Entity types not in the map are also 0 — distinguishes "no skip" from
    // "we never sent any of these" downstream.
    assert_eq!(resp.skipped_count_for("rules"), Ok(0));
}

#[test]
fn push_response_parses_live_nested_skipped_field() {
    let body = r#"{"tasks":{"inserted":0,"updated":0,"skipped":1}}"#;
    let resp: PushResponse = serde_json::from_str(body).expect("must parse live response");
    assert_eq!(resp.skipped_count_for("tasks"), Ok(1));
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));
}

#[test]
fn push_response_rejects_unrecognized_or_conflicting_skip_signals() {
    let malformed: PushResponse = serde_json::from_str(r#"{"tasks":{"skipped":"one"}}"#).unwrap();
    assert!(malformed.skipped_count_for("tasks").is_err());

    let conflicting: PushResponse = serde_json::from_str(
        r#"{"skipped":{"tasks":1},"tasks":{"inserted":0,"updated":0,"skipped":2}}"#,
    )
    .unwrap();
    assert!(conflicting.skipped_count_for("tasks").is_err());
}

#[test]
fn itemized_rejections_allow_a_subset_of_skipped_rows() {
    let entity = serde_json::json!({
        "inserted": 0,
        "updated": 0,
        "skipped": 20,
        "rejected": (0..6)
            .map(|index| serde_json::json!({
                "id": format!("cas-rejected-{index}"),
                "reason": "scope_mismatch",
                "existing_canonical_id": "cas-src",
            }))
            .collect::<Vec<_>>()
    });
    let queued_ids = (0..20).map(|index| format!("cas-rejected-{index}"));

    let itemized = itemized_rejections_for(&entity, "tasks", 20, queued_ids)
        .expect("a well-formed rejection subset must be accepted")
        .expect("the rejection list is present");

    assert_eq!(itemized.len(), 6);
}

#[test]
fn itemized_rejections_fail_closed_when_malformed() {
    let rejection = |id: &str| {
        serde_json::json!({
            "id": id,
            "reason": "scope_mismatch",
            "existing_canonical_id": "cas-src",
        })
    };

    let over_count = serde_json::json!({
        "rejected": [rejection("cas-a"), rejection("cas-b")]
    });
    assert!(
        itemized_rejections_for(
            &over_count,
            "tasks",
            1,
            ["cas-a".to_string(), "cas-b".to_string()].into_iter(),
        )
        .unwrap_err()
        .contains("exceeds skipped count")
    );

    let unknown = serde_json::json!({"rejected": [rejection("cas-unknown")]});
    assert!(
        itemized_rejections_for(&unknown, "tasks", 1, ["cas-known".to_string()].into_iter())
            .unwrap_err()
            .contains("was not in this sub-batch")
    );

    let duplicate = serde_json::json!({
        "rejected": [rejection("cas-a"), rejection("cas-a")]
    });
    assert!(
        itemized_rejections_for(&duplicate, "tasks", 2, ["cas-a".to_string()].into_iter())
            .unwrap_err()
            .contains("duplicate id")
    );
}

#[test]
fn push_response_round_trips_optional_invalid_sibling() {
    let with_invalid = r#"{
        "tasks": {
            "inserted": 1,
            "updated": 0,
            "skipped": 1,
            "invalid": [{
                "id": "cas-malformed-revision",
                "reason": "invalid_revision",
                "detail": "updated_at must be an RFC3339 timestamp"
            }]
        }
    }"#;
    let parsed: PushResponse = serde_json::from_str(with_invalid).expect("must parse invalid[]");
    let failures = parsed
        .itemized_failures_for(
            "tasks",
            parsed.skipped_count_for("tasks").unwrap(),
            [
                "cas-valid".to_string(),
                "cas-malformed-revision".to_string(),
            ]
            .into_iter(),
        )
        .expect("invalid[] must be a valid itemized failure")
        .expect("invalid[] is present");

    assert_eq!(failures.len(), 1);
    let failure = failures
        .get("cas-malformed-revision")
        .expect("invalid row is mapped to its local queue id");
    match failure {
        PushItemizedFailure::Invalid(invalid) => {
            assert_eq!(invalid.reason.as_str(), "invalid_revision");
            assert_eq!(
                invalid.detail,
                serde_json::json!("updated_at must be an RFC3339 timestamp")
            );
        }
        PushItemizedFailure::Rejection(_) => panic!("invalid[] must not become rejected[]"),
    }

    // Omitting the new sibling is byte-for-byte the existing behavior: the
    // parsed response has no itemized failures and callers retain their
    // legacy aggregate/2xx handling.
    let without_invalid = r#"{"tasks":{"inserted":2,"updated":0,"skipped":0}}"#;
    let parsed: PushResponse =
        serde_json::from_str(without_invalid).expect("response without invalid[] must still parse");
    assert_eq!(parsed.skipped_count_for("tasks"), Ok(0));
    assert!(
        parsed
            .itemized_failures_for("tasks", 0, ["cas-valid".to_string()].into_iter())
            .unwrap()
            .is_none()
    );
}

#[test]
fn itemized_invalids_fail_closed_for_unknown_or_duplicate_rows() {
    let invalid = |id: &str| {
        serde_json::json!({
            "id": id,
            "reason": "invalid_revision",
            "detail": "malformed revision"
        })
    };

    let unknown = serde_json::json!({"invalid": [invalid("cas-unknown")]});
    assert!(
        itemized_invalids_for(&unknown, "tasks", 1, ["cas-known".to_string()].into_iter())
            .unwrap_err()
            .contains("was not in this sub-batch")
    );

    let duplicate = serde_json::json!({
        "invalid": [invalid("cas-a"), invalid("cas-a")]
    });
    assert!(
        itemized_invalids_for(&duplicate, "tasks", 2, ["cas-a".to_string()].into_iter())
            .unwrap_err()
            .contains("duplicate id")
    );
}

#[test]
fn team_response_parses_optional_invalid_sibling() {
    let body = r#"{
        "synced": {
            "entries": {
                "inserted": 0,
                "updated": 0,
                "skipped": 1,
                "invalid": [{
                    "id": "cas-invalid-entry",
                    "reason": "invalid_revision",
                    "detail": "revision is not monotonic"
                }]
            }
        }
    }"#;
    let response: TeamPushResponse = serde_json::from_str(body).expect("must parse team invalid[]");
    let entity = response
        .synced
        .as_object()
        .and_then(|synced| synced.get("entries"))
        .expect("team response keeps the entries result object");
    let failures = itemized_failures_for(
        entity,
        "synced.entries",
        1,
        ["cas-invalid-entry".to_string()].into_iter(),
    )
    .expect("team invalid[] must be a valid itemized failure")
    .expect("team invalid[] is present");
    assert!(matches!(
        failures.get("cas-invalid-entry"),
        Some(PushItemizedFailure::Invalid(invalid))
            if invalid.reason.as_str() == "invalid_revision"
                && invalid.detail == serde_json::json!("revision is not monotonic")
    ));
}

#[tokio::test]
async fn personal_push_keeps_itemized_invalid_revision_visible_in_queue_health() {
    use std::sync::Arc;

    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {
                "inserted": 1,
                "updated": 0,
                "skipped": 1,
                "invalid": [{
                    "id": "cas-invalid-entry",
                    "reason": "invalid_revision",
                    "detail": "updated_at must be an RFC3339 timestamp"
                }]
            }
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "cas-valid-entry",
            SyncOperation::Upsert,
            Some(r#"{"id":"cas-valid-entry","origin_project":"p"}"#),
        )
        .unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "cas-invalid-entry",
            SyncOperation::Upsert,
            Some(r#"{"id":"cas-invalid-entry","origin_project":"p"}"#),
        )
        .unwrap();

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert_eq!(
        result.pushed_entries, 1,
        "the valid neighbour is still reported as pushed"
    );
    assert_eq!(result.errors.len(), 1);
    assert!(result.errors[0].contains("cas-invalid-entry"));
    assert!(result.errors[0].contains("invalid_revision"));
    assert!(result.errors[0].contains("updated_at must be an RFC3339 timestamp"));

    let health = queue.health(5, chrono::Utc::now()).unwrap();
    assert!(health.last_error.unwrap().contains("cas-invalid-entry"));
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1, "the accepted neighbor is settled");
    assert_eq!(remaining[0].entity_id, "cas-invalid-entry");
    assert_eq!(remaining[0].retry_count, 1);
}

#[tokio::test]
async fn nul_rejection_preserves_task_payload_and_explains_cloud_blocker() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {"inserted": 0, "updated": 0, "skipped": 1},
            "rows": [{"entity_type": "tasks", "id": "cas-nul",
                "outcome": "rejected", "reason": "invalid_json_nul"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    // Actual incident: valid JSON whose decoded task notes contain U+0000.
    let payload = r#"{"id":"cas-nul","origin_project":"p","notes":"original\u0000text"}"#;
    queue
        .enqueue(
            EntityType::Task,
            "cas-nul",
            SyncOperation::Upsert,
            Some(payload),
        )
        .unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::TasksOnly).unwrap();
    assert_eq!(result.pushed_tasks, 0);
    assert_eq!(result.remaining_backlog.failed, 1);
    assert_eq!(
        result
            .remaining_backlog
            .rejected_by_reason
            .get("invalid_json_nul"),
        Some(&1)
    );
    let row = queue.list_all(10).unwrap().pop().unwrap();
    assert_eq!(
        row.payload.as_deref(),
        Some(payload),
        "original text must survive rejection"
    );
    let diagnostic = row.last_error.as_deref().unwrap();
    assert!(
        diagnostic.contains("U+0000 in task notes now round-trips losslessly"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("cas cloud queue --retry --retry-reason invalid_json_nul"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("repair-task-note-nuls"), "{diagnostic}");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        decode_push_body(&requests[0])["tasks"][0]["notes"],
        "original\0text"
    );
    assert!(
        queue.intentional_park_counts(None, 5).unwrap().is_empty(),
        "the remote rejection remains a retryable failure until the targeted retry"
    );
}

#[tokio::test]
async fn team_push_serializes_task_dependency_collection() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use flate2::read::GzDecoder;
    use std::io::Read;
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-cas-616e";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team_id}/sync/push")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "synced": {
                "task_dependencies": {
                    "inserted": 1,
                    "updated": 0,
                    "skipped": 0
                }
            }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue_for_team(
            EntityType::TaskDependency,
            "cas-616e-from:cas-616e-to:blocks",
            SyncOperation::Upsert,
            Some(
                r#"{"from_id":"cas-616e-from","to_id":"cas-616e-to","dep_type":"blocks","created_at":"2026-09-01T12:00:00Z","origin_project":"p"}"#,
            ),
            team_id,
        )
        .unwrap();

    let syncer = CloudSyncer::new(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    let result = tokio::task::spawn_blocking(move || syncer.push_team(team_id))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(result.pushed_task_dependencies, 1);
    assert!(queue.pending_for_team(team_id, 10, 5).unwrap().is_empty());

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let mut decoder = GzDecoder::new(requests[0].body.as_slice());
    let mut decoded = Vec::new();
    decoder.read_to_end(&mut decoded).unwrap();
    let payload: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
    assert_eq!(payload["task_dependencies"][0]["from_id"], "cas-616e-from");
    assert_eq!(payload["task_dependencies"][0]["dep_type"], "blocks");
}

#[tokio::test]
async fn cas_596d_successful_team_push_rearms_only_transient_exhausted_rows_once() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-401-403-auth-cas-596d";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team_id}/sync/push")))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2)
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let config = CloudSyncerConfig::default();
    let max_retries = config.max_retries;
    let dns_host = "cloud-auth-401-403.example.invalid";
    let dns_error = format!(
        "Network error: https://{dns_host}/api/teams/{team_id}/sync/push: resolve dns name '{dns_host}:443': No ip address for {dns_host}"
    );

    for (id, error, outcome) in [
        ("entry-dns-exhausted", dns_error.as_str(), None),
        (
            "entry-auth-exhausted",
            "Team push failed with status 401: unauthorized",
            None,
        ),
        (
            "entry-rejected-exhausted",
            "permanent cloud rejection: reason=project_mismatch",
            Some("rejected"),
        ),
        (
            "entry-stale-rejection-dns",
            dns_error.as_str(),
            Some("rejected"),
        ),
    ] {
        queue
            .enqueue_for_team(
                EntityType::Skill,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
                team_id,
            )
            .unwrap();
        let row_id = queue
            .list_all(20)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap()
            .id;
        for _ in 0..max_retries {
            queue.mark_failed(row_id, error).unwrap();
        }
        if let Some(outcome) = outcome {
            queue
                .record_row_outcome(row_id, outcome, Some("test"))
                .unwrap();
        }
    }

    queue
        .enqueue(
            EntityType::Skill,
            "entry-personal-dns-exhausted",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-personal-dns-exhausted","origin_project":"p"}"#),
        )
        .unwrap();
    let personal_row = queue
        .list_all(20)
        .unwrap()
        .into_iter()
        .find(|row| row.entity_id == "entry-personal-dns-exhausted")
        .unwrap();
    for _ in 0..max_retries {
        queue.mark_failed(personal_row.id, &dns_error).unwrap();
    }

    queue
        .enqueue(
            EntityType::Skill,
            "entry-personal-null-team-dns-exhausted",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-personal-null-team-dns-exhausted","origin_project":"p"}"#),
        )
        .unwrap();
    let legacy_personal_row = queue
        .list_all(20)
        .unwrap()
        .into_iter()
        .find(|row| row.entity_id == "entry-personal-null-team-dns-exhausted")
        .unwrap();
    let db = rusqlite::Connection::open(temp.path().join("cas.db")).unwrap();
    db.execute(
        "UPDATE sync_queue SET team_id = NULL WHERE id = ?1",
        [legacy_personal_row.id],
    )
    .unwrap();
    drop(db);
    for _ in 0..max_retries {
        queue
            .mark_failed(legacy_personal_row.id, &dns_error)
            .unwrap();
    }

    let enqueue_successful_push = |id: &str| {
        queue
            .enqueue_for_team(
                EntityType::Skill,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
                team_id,
            )
            .unwrap();
    };
    enqueue_successful_push("entry-cloud-contact-one");

    let syncer = Arc::new(CloudSyncer::new(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        config,
    ));
    let syncer_for_push = syncer.clone();
    let first = tokio::task::spawn_blocking(move || syncer_for_push.push_team(team_id))
        .await
        .unwrap()
        .unwrap();

    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(first.pushed_skills, 1);
    let row = |id: &str| {
        queue
            .list_all(20)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap()
    };
    let dns = row("entry-dns-exhausted");
    assert_eq!(
        dns.retry_count, 0,
        "a successful Cloud push re-arms DNS failures"
    );
    assert!(dns.last_error.is_none());
    for id in [
        "entry-auth-exhausted",
        "entry-rejected-exhausted",
        "entry-stale-rejection-dns",
    ] {
        assert_eq!(row(id).retry_count, max_retries, "{id} stays parked");
    }

    for _ in 0..max_retries {
        queue
            .mark_failed(dns.id, &dns_error)
            .unwrap();
    }
    enqueue_successful_push("entry-cloud-contact-two");
    let syncer_for_push = syncer.clone();
    let second = tokio::task::spawn_blocking(move || syncer_for_push.push_team(team_id))
        .await
        .unwrap()
        .unwrap();

    assert!(second.errors.is_empty(), "{:?}", second.errors);
    assert_eq!(second.pushed_skills, 1);
    assert_eq!(row("entry-dns-exhausted").retry_count, max_retries);

    let syncer_for_personal_push = syncer.clone();
    tokio::task::spawn_blocking(move || {
        syncer_for_personal_push.push_personal_payload(serde_json::Map::new(), "test-token")
    })
    .await
    .unwrap()
    .unwrap();
    let personal_dns = row("entry-personal-dns-exhausted");
    assert_eq!(
        personal_dns.retry_count, 0,
        "a successful personal push re-arms DNS failures"
    );
    assert!(personal_dns.last_error.is_none());
    assert_eq!(
        row("entry-personal-null-team-dns-exhausted").retry_count,
        0,
        "a successful personal push re-arms legacy NULL team rows"
    );

    for _ in 0..max_retries {
        queue.mark_failed(personal_dns.id, &dns_error).unwrap();
    }
    let syncer_for_personal_push = syncer.clone();
    tokio::task::spawn_blocking(move || {
        syncer_for_personal_push.push_personal_payload(serde_json::Map::new(), "test-token")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row("entry-personal-dns-exhausted").retry_count, max_retries);
}

#[tokio::test]
async fn team_push_failure_includes_body_and_trace_headers() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-c4c4-failure";
    Mock::given(method("POST"))
        .and(path(format!("/api/teams/{team_id}/sync/push")))
        .respond_with(
            ResponseTemplate::new(500)
                .insert_header("x-request-id", "request-c4c4")
                .insert_header("x-vercel-id", "iad1::request-c4c4")
                .set_body_string("team dependency batch failed"),
        )
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue_for_team(
            EntityType::TaskDependency,
            "cas-c4c4-from:cas-c4c4-to:blocks",
            SyncOperation::Upsert,
            Some(
                r#"{"from_id":"cas-c4c4-from","to_id":"cas-c4c4-to","dep_type":"blocks","created_at":"2026-09-01T12:00:00Z","origin_project":"p"}"#,
            ),
            team_id,
        )
        .unwrap();

    let syncer = CloudSyncer::new(
        queue,
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        // Keep all three real attempts without the 2 s + 4 s production backoff.
        CloudSyncerConfig {
            backoff_base_ms: 1,
            ..Default::default()
        },
    );
    let result = tokio::task::spawn_blocking(move || syncer.push_team(team_id))
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.errors.iter().any(|error| {
            error.contains("status 500")
                && error.contains("team dependency batch failed")
                && error.contains("x-request-id=request-c4c4")
                && error.contains("x-vercel-id=iad1::request-c4c4")
        }),
        "team push error lost response diagnostics: {:?}",
        result.errors
    );
}

#[test]
fn push_response_is_backward_compatible_with_legacy_payload() {
    // Older cloud builds may return shapes like {"synced": {...}} or just
    // an empty body. Either must deserialize into a PushResponse whose
    // skipped field is None, so the client falls back to legacy
    // mark-synced behavior rather than treating the absence as "all
    // skipped".
    let legacy_synced_shape = r#"{"synced":{"entries":5,"tasks":0,"rules":0,"skills":0,"sessions":0,
                     "verifications":0,"events":0,"prompts":0,"file_changes":0,
                     "commit_links":0,"agents":0,"worktrees":0}}"#;
    let resp: PushResponse = serde_json::from_str(legacy_synced_shape)
        .expect("legacy {synced:...} body must still deserialize");
    assert!(resp.skipped.is_none());
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));

    // Truly empty object — same expectation.
    let resp: PushResponse =
        serde_json::from_str("{}").expect("empty JSON object must deserialize");
    assert!(resp.skipped.is_none());
    assert_eq!(resp.skipped_count_for("entries"), Ok(0));
}

#[test]
fn push_response_skipped_count_threshold_drives_warn_path() {
    // This is the contract `push_batch` reads to decide whether to call
    // `mark_synced`: any non-zero count for the targeted entity type
    // triggers the warn-and-skip path; zero (or absent) triggers the
    // legacy mark-synced path. The test locks in the threshold so future
    // refactors of `skipped_count_for` can't silently change the gate.
    let body = r#"{"skipped":{"entries":1}}"#;
    let resp: PushResponse = serde_json::from_str(body).unwrap();
    assert!(
        resp.skipped_count_for("entries").unwrap() > 0,
        "warn-path must fire"
    );
    assert_eq!(
        resp.skipped_count_for("tasks"),
        Ok(0),
        "non-targeted entity types must not fire the warn-path"
    );
}

#[test]
fn push_response_parses_complete_per_row_outcomes() {
    let body = r#"{
        "tasks": {
            "inserted": 1,
            "updated": 1,
            "skipped": 1,
            "rows": [
                {"id": "task-inserted", "outcome": "inserted"},
                {"id": "task-updated", "outcome": "updated"},
                {"id": "task-skipped", "outcome": "skipped_lww"},
                {"id": "task-rejected", "outcome": "rejected", "reason": "project_mismatch"}
            ]
        }
    }"#;
    let response: PushResponse = serde_json::from_str(body).expect("per-row response parses");
    let rows = response
        .row_results_for(
            "tasks",
            [
                "task-inserted".to_string(),
                "task-updated".to_string(),
                "task-skipped".to_string(),
                "task-rejected".to_string(),
            ]
            .into_iter(),
        )
        .expect("row response validates")
        .expect("rows are present");

    assert!(matches!(
        rows["task-inserted"].outcome,
        PushRowOutcome::Inserted
    ));
    assert!(matches!(
        rows["task-updated"].outcome,
        PushRowOutcome::Updated
    ));
    assert!(matches!(
        rows["task-skipped"].outcome,
        PushRowOutcome::SkippedLww
    ));
    assert_eq!(
        rows["task-rejected"].reason.as_deref(),
        Some("project_mismatch")
    );
}

#[test]
fn push_response_rejects_incomplete_or_duplicate_per_row_outcomes() {
    let incomplete: PushResponse =
        serde_json::from_str(r#"{"entries":{"rows":[{"id":"entry-one","outcome":"inserted"}]}}"#)
            .unwrap();
    let error = incomplete
        .row_results_for(
            "entries",
            ["entry-one".to_string(), "entry-two".to_string()].into_iter(),
        )
        .unwrap_err();

    let duplicate: PushResponse = serde_json::from_str(
        r#"{"entries":{"rows":[
            {"id":"entry-one","outcome":"inserted"},
            {"id":"entry-one","outcome":"updated"}
        ]}}"#,
    )
    .unwrap();
    assert!(
        duplicate
            .row_results_for("entries", ["entry-one".to_string()].into_iter())
            .unwrap_err()
            .contains("duplicate id")
    );
}

#[tokio::test]
async fn push_response_aggregate_skip_acknowledges_the_whole_personal_batch() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 1}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "entry-accepted",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-accepted","origin_project":"p"}"#),
        )
        .unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "entry-lww-skipped",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-lww-skipped","origin_project":"p"}"#),
        )
        .unwrap();

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert!(result.errors.is_empty(), "LWW skips are acknowledgements");
    assert_eq!(result.pushed_entries, 2);
    assert!(queue.list_all(10).unwrap().is_empty());
}

#[tokio::test]
async fn push_response_per_row_rejection_is_parked_without_poisoning_neighbors() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {
                "inserted": 1,
                "updated": 0,
                "skipped": 1,
                "rows": [
                    {"id": "entry-good", "outcome": "updated"},
                    {"id": "entry-rejected", "outcome": "rejected", "reason": "project_mismatch"}
                ]
            }
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["entry-good", "entry-rejected"] {
        queue
            .enqueue(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    // GH #668: a partially rejected batch reports both halves. The accepted
    // neighbour is counted as pushed and the refusal is still an error, so a
    // per-row rejection no longer erases the rows the cloud did write.
    assert_eq!(
        result.pushed_entries, 1,
        "the accepted neighbour is reported"
    );
    assert_eq!(result.errors.len(), 1);
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].entity_id, "entry-rejected");
    assert_eq!(remaining[0].retry_count, 5);
    assert!(
        remaining[0]
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("project_mismatch"))
    );
}

#[test]
fn version_gate_requeues_only_after_minimum_and_is_idempotent() {
    let (_temp, queue) = {
        let temp = tempfile::tempdir().unwrap();
        // Pin the scratch root: the ephemeral-project guard refuses an unpinned
        // root under the temp directory, and a TempDir is exactly that.
        std::fs::write(
            temp.path().join("config.toml"),
            "[project]\ncanonical_id = \"p\"\n",
        )
        .unwrap();
        let queue = SyncQueue::open(temp.path()).unwrap();
        queue.init().unwrap();
        queue
            .enqueue(
                crate::cloud::EntityType::Task,
                "task-old-client",
                crate::cloud::SyncOperation::Upsert,
                Some(r#"{"id":"task-old-client","origin_project":"p"}"#),
            )
            .unwrap();
        queue
            .enqueue(
                crate::cloud::EntityType::Task,
                "task-new-enough",
                crate::cloud::SyncOperation::Upsert,
                Some(r#"{"id":"task-new-enough","origin_project":"p"}"#),
            )
            .unwrap();
        let ids = queue
            .pending(10, 5)
            .unwrap()
            .into_iter()
            .map(|item| item.id)
            .collect::<Vec<_>>();
        for _ in 0..5 {
            queue
                .mark_failed(
                    ids[0],
                    "Team push failed with status 400: Client version 3.4.2 is below minimum 3.5.0",
                )
                .unwrap();
            queue
                .mark_failed(
                    ids[1],
                    "Team push failed with status 400: Client version 3.4.2 is below minimum 3.4.9",
                )
                .unwrap();
        }
        (temp, queue)
    };

    assert_eq!(queue.requeue_version_gated_failures("3.4.8", 5).unwrap(), 0);
    assert!(
        queue
            .list_all(10)
            .unwrap()
            .iter()
            .all(|item| item.retry_count == 5 && item.last_error.is_some())
    );

    assert_eq!(queue.requeue_version_gated_failures("3.5.0", 5).unwrap(), 2);
    let requeued = queue.list_all(10).unwrap();
    assert!(
        requeued
            .iter()
            .all(|item| { item.retry_count == 0 && item.last_error.is_none() })
    );
    assert_eq!(queue.requeue_version_gated_failures("3.5.0", 5).unwrap(), 0);
}

#[tokio::test]
async fn version_gate_push_requeues_terminal_items_before_reading_pending_queue() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Entry,
            "entry-version-gated",
            SyncOperation::Upsert,
            Some(r#"{"id":"entry-version-gated","origin_project":"p"}"#),
        )
        .unwrap();
    let id = queue.pending(10, 5).unwrap()[0].id;
    for _ in 0..5 {
        queue
            .mark_failed(
                id,
                "Push failed with status 400: Client version 3.4.2 is below minimum 3.5.0",
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert!(result.errors.is_empty());
    assert_eq!(result.pushed_entries, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Cross-project team-task ownership (cas-2125).
// ---------------------------------------------------------------------------

fn team_task_fixture(
    id: &str,
    status: TaskStatus,
    project_id: &str,
    origin_project: &str,
    updated_at: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    let mut task = Task::new(id.to_string(), format!("task {id}"));
    task.status = status;
    task.updated_at = updated_at;
    if task.is_terminal() {
        task.closed_at = Some(updated_at);
        task.close_reason = Some("owner closed".to_string());
    }
    let mut raw = serde_json::to_value(task).unwrap();
    raw["project_id"] = serde_json::json!(project_id);
    raw["origin_project"] = serde_json::json!(origin_project);
    raw
}

fn team_dependency_fixture(
    dependency: &crate::types::Dependency,
    project_id: &str,
    operation: Option<&str>,
) -> serde_json::Value {
    let mut raw = serde_json::to_value(dependency).unwrap();
    raw["id"] = serde_json::json!(format!(
        "{}:{}:{}",
        dependency.from_id, dependency.to_id, dependency.dep_type
    ));
    raw["project_id"] = serde_json::json!(project_id);
    if let Some(operation) = operation {
        raw["operation"] = serde_json::json!(operation);
    }
    raw
}

async fn pull_team_task_fixtures(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_task: Option<Task>,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    pull_team_task_and_dependency_fixtures(
        project_id,
        tasks,
        local_task.into_iter().collect(),
        Vec::new(),
        Vec::new(),
    )
    .await
}

async fn pull_team_task_and_dependency_fixtures(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    task_dependencies: Vec<serde_json::Value>,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    pull_team_task_and_dependency_fixtures_with_pull_count(
        project_id,
        tasks,
        local_tasks,
        local_dependencies,
        task_dependencies,
        1,
    )
    .await
}

async fn pull_team_task_and_dependency_fixtures_with_pull_count(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    task_dependencies: Vec<serde_json::Value>,
    pull_count: usize,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    pull_team_fixtures_with_delivery(
        project_id,
        tasks,
        local_tasks,
        local_dependencies,
        task_dependencies,
        pull_count,
        None,
        None,
    )
    .await
}

async fn pull_team_fixtures_with_delivery(
    project_id: &str,
    tasks: Vec<serde_json::Value>,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    task_dependencies: Vec<serde_json::Value>,
    pull_count: usize,
    delivery_state: Option<cas_types::WorkerDeliveryState>,
    live_owner: Option<cas_types::Agent>,
) -> (
    tempfile::TempDir,
    SyncResult,
    Arc<dyn TaskStore>,
    Arc<SyncQueue>,
) {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use tempfile::TempDir;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let team_id = "team-cas-2125";
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team_id}/sync/pull")))
        .and(query_param("project_id", project_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [],
            "tasks": tasks,
            "rules": [],
            "skills": [],
            "task_dependencies": task_dependencies,
            "pulled_at": "2026-09-01T12:00:00Z",
            "team_id": team_id,
            "status": "ok",
        })))
        .expect(pull_count as u64)
        .mount(&server)
        .await;

    let temp = TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        format!("[project]\ncanonical_id = \"{project_id}\"\n"),
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    for mut local_task in local_tasks {
        if local_task.origin_project.is_none() {
            local_task.origin_project = Some(project_id.to_string());
        }
        task_store.add(&local_task).unwrap();
    }
    if let Some(owner) = live_owner {
        use cas_store::{AgentStore, SupervisorQueueStore};
        let agents = cas_store::SqliteAgentStore::open(temp.path()).unwrap();
        agents.init().unwrap();
        agents.register(&owner).unwrap();
        let local = task_store.list(None).unwrap().into_iter().next().unwrap();
        assert!(matches!(
            agents.try_claim(&local.id, &owner.id, 600, None).unwrap(),
            cas_types::ClaimResult::Success { .. }
        ));
        let lifecycle = cas_store::SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        lifecycle.init().unwrap();
        lifecycle
            .notify_idempotent(
                "owner-supervisor",
                "task_lifecycle",
                &serde_json::json!({"task_id": local.id, "transition": "task_started",
                "old_status": "open", "new_status": "in_progress", "actor": owner.id})
                .to_string(),
                cas_store::NotificationPriority::Normal,
                "live-owner-started",
            )
            .unwrap();
    }
    if let Some(state) = delivery_state {
        let local = task_store.list(None).unwrap().into_iter().next().unwrap();
        let input = cas_types::WorkerCompletionReceiptInput {
            task_id: local.id,
            worker_agent_id: "worker-replay".into(),
            repo_selector: "remote:github.com/org/replay".into(),
            source_branch: "factory/replay".into(),
            commit_sha: "a".repeat(40),
            merge_base_sha: "b".repeat(40),
            target_branch: "epic/replay".into(),
            target_sha: "c".repeat(40),
            proof_reference: "proof:replay".into(),
            scope_summary: "replay".into(),
            artifact_path: None,
        };
        let receipt =
            cas_store::build_worker_completion_receipt(&input, "replay", chrono::Utc::now());
        cas_store::create_worker_delivery(temp.path(), &receipt, state, "worker-replay").unwrap();
    }
    for dependency in local_dependencies {
        task_store.add_dependency(&dependency).unwrap();
    }
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();
    let syncer = CloudSyncer::new(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    let mut result = SyncResult::default();
    for _ in 0..pull_count {
        result = syncer
            .pull_team(
                team_id,
                project_id,
                store.as_ref(),
                task_store.as_ref(),
                rule_store.as_ref(),
                skill_store.as_ref(),
            )
            .unwrap();
    }
    (temp, result, task_store, queue)
}

#[tokio::test]
async fn team_pull_applies_and_deletes_task_dependencies_without_requeue() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-project";
    let from = Task::new("cas-616e-from".to_string(), "from".to_string());
    let to = Task::new("cas-616e-to".to_string(), "to".to_string());
    let existing = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Related);
    let pulled = Dependency::new(to.id.clone(), from.id.clone(), DependencyType::Blocks);
    let delete = team_dependency_fixture(&existing, project_id, Some("delete"));
    let upsert = team_dependency_fixture(&pulled, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from.clone(), to.clone()],
        vec![existing],
        vec![delete, upsert],
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "unexpected dependency pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_task_dependencies, 1);
    assert!(task_store.get_dependencies(&from.id).unwrap().is_empty());
    assert_eq!(task_store.get_dependencies(&to.id).unwrap().len(), 1);
    assert_eq!(
        task_store.get_dependencies(&to.id).unwrap()[0].dep_type,
        DependencyType::Blocks
    );
    assert!(queue.pending(10, 5).unwrap().is_empty());
}

#[tokio::test]
async fn team_pull_parks_dangling_task_dependency_without_error() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-project";
    let from = Task::new("cas-616e-dangling-from".to_string(), "from".to_string());
    let missing = Dependency::new(
        from.id.clone(),
        "cas-616e-missing".to_string(),
        DependencyType::Blocks,
    );
    let dangling = team_dependency_fixture(&missing, project_id, None);

    let (_temp, result, task_store, _queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from.clone()],
        Vec::new(),
        vec![dangling],
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "dangling dependency should be parked: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_task_dependencies, 0);
    assert!(task_store.get_dependencies(&from.id).unwrap().is_empty());
}

#[tokio::test]
async fn heal_local_task_dependency_enqueues_team_upsert() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-local-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-local-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let (_temp, result, _task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![local],
        Vec::new(),
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    let all_pending = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    assert_eq!(all_pending.iter().filter(|row|row.entity_type==crate::cloud::EntityType::Task).count(),2,
        "both remote-missing endpoint tasks precede the edge");
    let pending=all_pending.into_iter().filter(|row|row.entity_type==crate::cloud::EntityType::TaskDependency).collect::<Vec<_>>();
    assert_eq!(pending.len(),1,"a local-only edge must be queued for team push");
    assert_eq!(
        pending[0].entity_id,
        "cas-heal-local-from:cas-heal-local-to:blocks"
    );
    assert_eq!(pending[0].operation, crate::cloud::SyncOperation::Upsert);
}

#[tokio::test]
async fn dependency_healer_skips_foreign_endpoint() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let mut from = Task::new("cas-heal-owned-from".to_string(), "from".to_string());
    from.origin_project = Some(project_id.to_string());
    let mut to = Task::new("cas-heal-foreign-to".to_string(), "to".to_string());
    to.origin_project = Some("other-project".to_string());
    let edge = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let (_temp, result, _task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![edge],
        Vec::new(),
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
    let parks=queue.intentional_park_counts(Some("team-cas-2125"),5).unwrap();
    assert_eq!(parks.get("dependency_endpoint_foreign"),Some(&1));
    assert_eq!(queue.failed_count_for_team("team-cas-2125",5).unwrap(),0);
}

#[tokio::test]
async fn cas_cb74_repaired_dependency_identity_drains_after_restart() {
    use crate::cloud::{CloudConfig, CloudSyncerConfig};
    use crate::store::{open_store_local, open_task_store_local, open_rule_store_local, open_skill_store_local};
    use crate::types::{Dependency, DependencyType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let project = "dependency-heal-project";
    let team = "team-cas-2125";
    let mut from = Task::new("cb74-owned".into(), "from".into());
    from.origin_project = Some(project.into());
    let mut to = Task::new("cb74-foreign".into(), "to".into());
    to.origin_project = Some("other-project".into());
    let edge = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    let (temp, _, tasks, queue) = pull_team_task_and_dependency_fixtures(
        project, vec![], vec![from, to.clone()], vec![edge], vec![],
    ).await;
    let original = queue.list_all(10).unwrap().remove(0);
    assert_eq!(original.last_reason.as_deref(), Some("dependency_endpoint_foreign"));
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"tasks":[], "task_dependencies":[]})))
        .mount(&server).await;
    Mock::given(method("POST")).and(path(format!("/api/teams/{team}/sync/push")))
        .respond_with(|request: &wiremock::Request| {
            let body = decode_push_body(request);
            let key = if body.get("tasks").is_some() { "tasks" } else { "task_dependencies" };
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{key:{"inserted":body[key].as_array().unwrap().len(),"updated":0,"skipped":0}}}))
        }).expect(2).mount(&server).await;
    let reopened = Arc::new(SyncQueue::open(temp.path()).unwrap());
    let syncer = CloudSyncer::new_for_project(reopened.clone(), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), temp.path());
    let store = open_store_local(temp.path()).unwrap();
    let rules = open_rule_store_local(temp.path()).unwrap();
    let skills = open_skill_store_local(temp.path()).unwrap();
    // A foreign endpoint must remain local, even across sync and restart.
    syncer.pull_team(team, project, store.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
    assert!(reopened.pending_for_team(team, 10, 5).unwrap().is_empty());
    assert_eq!(reopened.list_all(10).unwrap()[0].id, original.id);
    assert_eq!(reopened.list_all(10).unwrap()[0].created_at, original.created_at);
    assert_eq!(reopened.list_all(10).unwrap()[0].payload, original.payload);
    assert_eq!(tasks.get_dependencies("cb74-owned").unwrap().len(), 1);

    // Resetting a retry count cannot authorize a still-foreign endpoint.
    assert_eq!(reopened.retry_failed_for_reason("dependency_endpoint_foreign", 5).unwrap(), 1);
    assert_eq!(syncer.push_team(team).unwrap().pushed_task_dependencies, 0);
    assert_eq!(reopened.list_all(10).unwrap()[0].retry_count, 5);

    // Simulate an explicit, verified ownership repair; sync must revalidate it.
    to.origin_project = Some(project.into());
    tasks.update(&to).unwrap();
    // Request revalidation now rather than wait for the normal inventory
    // interval after the preceding refused attempt.
    assert_eq!(reopened.retry_failed_items(&[original.id], None, 5).unwrap(), 1);
    let tasks = open_task_store_local(temp.path()).unwrap();
    let repaired = syncer.pull_team(team, project, store.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
    assert_eq!(repaired.healed_task_dependencies_to_cloud, 1);
    let rows = reopened.pending_for_team(team, 10, 5).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.retry_count == 0));
    let repeated = syncer.pull_team(team, project, store.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
    assert_eq!(repeated.healed_task_dependencies_to_cloud, 0);
    assert_eq!(reopened.list_all(10).unwrap().len(), 3);
    let pushed = syncer.push_team(team).unwrap();
    assert_eq!(pushed.pushed_tasks, 2);
    assert_eq!(pushed.pushed_task_dependencies, 1);
    assert!(pushed.errors.is_empty(), "{:?}", pushed.errors);
    assert!(reopened.list_all(10).unwrap().is_empty());
    assert_eq!(syncer.push_team(team).unwrap().pushed_task_dependencies, 0);
    assert_eq!(tasks.get_dependencies("cb74-owned").unwrap().len(), 1);
}

#[tokio::test]
async fn heal_cloud_task_dependency_materializes_local_edge() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-cloud-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-cloud-to".to_string(), "to".to_string());
    let remote = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Related);
    let remote_wire = team_dependency_fixture(&remote, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        Vec::new(),
        vec![remote_wire],
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 1);
    let dependencies = task_store.get_dependencies("cas-heal-cloud-from").unwrap();
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].from_id, remote.from_id);
    assert_eq!(dependencies[0].to_id, remote.to_id);
    assert_eq!(dependencies[0].dep_type, remote.dep_type);
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_task_dependencies_with_matching_sets_is_quiet() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-match-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-match-to".to_string(), "to".to_string());
    let matching = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::ParentChild);
    let remote_wire = team_dependency_fixture(&matching, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![matching.clone()],
        vec![remote_wire],
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    let dependencies = task_store.get_dependencies("cas-heal-match-from").unwrap();
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].from_id, matching.from_id);
    assert_eq!(dependencies[0].to_id, matching.to_id);
    assert_eq!(dependencies[0].dep_type, matching.dep_type);
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_deleted_task_dependency_does_not_requeue_edge() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-delete-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-delete-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    let mut delete_wire = team_dependency_fixture(&local, project_id, Some("delete"));
    delete_wire
        .as_object_mut()
        .expect("dependency fixture is an object")
        .remove("created_at");
    let stale_upsert = team_dependency_fixture(&local, project_id, None);

    let (_temp, result, task_store, queue) = pull_team_task_and_dependency_fixtures(
        project_id,
        Vec::new(),
        vec![from, to],
        vec![local],
        vec![delete_wire, stale_upsert],
    )
    .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    assert!(
        task_store
            .get_dependencies("cas-heal-delete-from")
            .unwrap()
            .is_empty()
    );
    assert!(
        queue
            .pending_for_team("team-cas-2125", 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_local_task_dependency_is_idempotent_across_pulls() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "dependency-heal-project";
    let from = Task::new("cas-heal-repeat-from".to_string(), "from".to_string());
    let to = Task::new("cas-heal-repeat-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let (_temp, result, _task_store, queue) =
        pull_team_task_and_dependency_fixtures_with_pull_count(
            project_id,
            Vec::new(),
            vec![from, to],
            vec![local],
            Vec::new(),
            2,
        )
        .await;

    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(result.healed_task_dependencies_from_cloud, 0);
    let pending = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    assert_eq!(
        pending.len(),
        3,
        "repeated pulls must not duplicate endpoint or dependency rows"
    );
}

/// cas-86eb: real team-pull/SQLite replay of the cas-2c41 park followed
/// by a stale owner row. Default RemoteWins must not hide a merge request.
#[tokio::test]
async fn team_pull_stale_active_row_preserves_local_park_cas_86eb() {
    let project = "park-owner";
    let parked_at = chrono::DateTime::parse_from_rfc3339("2026-09-30T01:04:30Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let mut local = Task::new("cas-2c41-replay".into(), "parked delivery".into());
    local.status = TaskStatus::AwaitingMerge;
    local.updated_at = parked_at;
    local.deliverables.parked_branch = Some("factory/replay".into());
    local.notes = "[2026-09-30 01:04] Close rejected: MERGE REQUIRED".into();
    let mut remote = team_task_fixture(
        &local.id,
        TaskStatus::InProgress,
        project,
        project,
        parked_at - chrono::Duration::seconds(30),
    );
    // The server's whole-row revision is not a lifecycle generation.
    remote["revision"] = serde_json::json!(9999);

    let (_temp, result, store, queue) =
        pull_team_task_fixtures(project, vec![remote], Some(local)).await;

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let retained = store.get("cas-2c41-replay").unwrap();
    assert_eq!(retained.status, TaskStatus::AwaitingMerge);
    assert_eq!(
        retained.deliverables.parked_branch.as_deref(),
        Some("factory/replay")
    );
    assert_eq!(
        retained.updated_at, parked_at,
        "rejection must not advance local clock"
    );
    assert!(result.task_status_transitions.is_empty());
    assert_eq!(result.pulled_tasks, 0);
    assert_eq!(queue.list_conflicts(10).unwrap().len(), 1);
}

/// cas-b3f4: the lead corrects a task's proof scope (target) in the same
/// minute a peer parks it. The park wins the lifecycle on both machines and
/// the lead's target edit survives, whichever clock is newer; before the fix
/// the lead skipped the park as a lifecycle-timestamp loss (lead newer) or
/// took the peer's row wholesale and lost the target (peer newer).
#[tokio::test]
async fn team_pull_peer_park_beats_concurrent_scope_fix_and_keeps_target_cas_b3f4() {
    use crate::mcp::tools::core::task::audit::{parked_note, proof_scope_fix_note};
    let _env = crate::test_support::TestEnvGuard::temp_home();
    let project = "cas-b3f4-project";
    let at = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&chrono::Utc)
    };
    let wire = |task: &Task| {
        let mut raw = serde_json::to_value(task).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw["origin_project"] = serde_json::json!(project);
        raw
    };
    let target = cas_types::WorkTarget {
        repo_selector: format!("project:{project}"),
        target_branch: "main".into(),
    };
    let tip = "a".repeat(40);

    // The last case replays cas-7702: both rows record the start on the old
    // target, and the lead's later write lands 52 s after the park.
    for (peer_clock, lead_clock, started_elsewhere) in [
        ("2026-12-07T10:33:20Z", "2026-12-07T10:33:52Z", false),
        ("2026-12-07T10:33:52Z", "2026-12-07T10:33:20Z", false),
        ("2026-12-07T10:33:20Z", "2026-12-07T10:34:12Z", true),
    ] {
        let mut peer = Task::new("cas-b3f4-delivery".into(), "parked on the peer".into());
        peer.origin_project = Some(project.into());
        peer.assignee = Some("quiet-finch".into());
        peer.status = TaskStatus::AwaitingMerge;
        peer.updated_at = at(peer_clock);
        peer.deliverables
            .record_park(Some("factory/quiet-finch"), Some(tip.as_str()), None);
        peer.notes = parked_note(peer.updated_at, "MERGE REQUIRED");

        let mut lead = Task::new(peer.id.clone(), peer.title.clone());
        lead.origin_project = Some(project.into());
        lead.assignee = peer.assignee.clone();
        lead.updated_at = at(lead_clock);
        lead.deliverables.work_target = Some(target.clone());
        lead.deliverables.work_target_pinned = true;
        if started_elsewhere {
            let start = cas_types::FactoryBranchStart {
                work_target: cas_types::WorkTarget {
                    repo_selector: target.repo_selector.clone(),
                    target_branch: "epic/retired".into(),
                },
                assignee: "quiet-finch".into(),
                branch: "factory/quiet-finch".into(),
                base_sha: "b".repeat(40),
            };
            peer.deliverables.factory_branch_start = Some(start.clone());
            peer.deliverables.work_target = Some(target.clone());
            peer.deliverables.work_target_pinned = true;
            lead.deliverables.factory_branch_start = Some(start);
        }
        // The cas-7702 lead corrected the target hours before the park and
        // wrote no note afterwards.
        lead.notes = proof_scope_fix_note(
            if started_elsewhere { at("2026-12-07T06:00:00Z") } else { lead.updated_at },
            &cas_types::Agent::new("lead-id".into(), "lead".into()),
            "Setting target to main before it parks.",
            "Target is main.",
        );

        // The peer already holds its park and refuses the lead's Open row.
        let (_peer_temp, result, peer_store, _queue) =
            pull_team_task_fixtures(project, vec![wire(&lead)], Some(peer.clone())).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(peer_store.get(&peer.id).unwrap().status, TaskStatus::AwaitingMerge);

        // The lead pulls the park: it lands, and the target edit is kept.
        let (_lead_temp, result, lead_store, _queue) =
            pull_team_task_fixtures(project, vec![wire(&peer)], Some(lead.clone())).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.pulled_tasks, 1);
        let merged = lead_store.get(&lead.id).unwrap();
        assert_eq!(merged.status, TaskStatus::AwaitingMerge);
        assert_eq!(merged.deliverables.parked_branch.as_deref(), Some("factory/quiet-finch"));
        assert_eq!(merged.deliverables.factory_branch_anchor.as_deref(), Some(tip.as_str()));
        assert_eq!(merged.deliverables.work_target.as_ref(), Some(&target));
        assert!(merged.deliverables.work_target_pinned);
        assert!(merged.notes.contains(crate::mcp::tools::core::task::audit::PARKED_STATE));
        assert!(merged.notes.contains(crate::mcp::tools::core::task::audit::PROOF_SCOPE_FIX));

        // The peer takes the lead's merged row back and converges on it when
        // the lead's clock is the newer one; with the peer's clock ahead the
        // merged row ties the peer's own and the peer keeps its row.
        if lead.updated_at > peer.updated_at {
            let (_peer_temp, result, peer_store, _queue) =
                pull_team_task_fixtures(project, vec![wire(&merged)], Some(peer.clone())).await;
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let converged = peer_store.get(&peer.id).unwrap();
            assert_eq!(converged.status, TaskStatus::AwaitingMerge);
            assert_eq!(converged.deliverables.work_target.as_ref(), Some(&target));
            assert_eq!(converged.deliverables.parked_branch.as_deref(), Some("factory/quiet-finch"));
        }

        if started_elsewhere {
            // `cas cloud conflicts --accept-peer` restores the park from the
            // lead's Open row through this projection.
            let restored = crate::cloud::syncer::pull::peer_park_projection(&lead, &peer).unwrap();
            assert_eq!(restored.status, TaskStatus::AwaitingMerge);
            assert_eq!(restored.deliverables.work_target.as_ref(), Some(&target));
            assert_eq!(restored.deliverables.factory_branch_anchor.as_deref(), Some(tip.as_str()));

            // A park on a target that is neither the recorded start's nor the
            // lead's own stays refused.
            let mut stray = peer.clone();
            stray.deliverables.work_target = Some(cas_types::WorkTarget {
                repo_selector: target.repo_selector.clone(),
                target_branch: "epic/stray".into(),
            });
            let (_lead_temp, result, lead_store, _queue) =
                pull_team_task_fixtures(project, vec![wire(&stray)], Some(lead.clone())).await;
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            assert_eq!(lead_store.get(&lead.id).unwrap().status, TaskStatus::Open);
        }
    }
}

/// cas-095a: two stores hold the same parked source and both saw retarget B.
/// One retargets to C in the same minute while the other appends an unrelated
/// note afterward. The later row clock must not pick B over C on either store.
#[test]
fn parked_retarget_in_one_minute_survives_a_later_unrelated_note_cas_095a() {
    use crate::mcp::tools::core::task::audit::{parked_note, proof_scope_fix_note};
    use cas_types::{Agent, WorkTarget};
    let at = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&chrono::Utc)
    };
    let target = |branch: &str| WorkTarget {
        repo_selector: "project:replay".into(),
        target_branch: branch.into(),
    };
    let lead = Agent::new("lead-id".into(), "lead".into());
    let correction = |stamp: &str, branch: &str| {
        proof_scope_fix_note(
            at(stamp),
            &lead,
            "Retarget.",
            &format!("Work target is now project:replay @ {branch}."),
        )
    };
    let mut base = Task::new("cas-095a-replay".into(), "parked".into());
    base.assignee = Some("worker".into());
    base.status = TaskStatus::AwaitingMerge;
    base.deliverables.record_park(Some("factory/worker"), Some("a".repeat(40).as_str()), None);
    base.updated_at = at("2026-12-09T10:00:00Z");
    base.notes = parked_note(base.updated_at, "MERGE REQUIRED");
    base.notes.push_str(&format!("\n\n{}", correction("2026-12-09T10:05:10Z", "epic/b")));
    base.deliverables.work_target = Some(target("epic/b"));

    let mut retargeted = base.clone();
    retargeted.updated_at = at("2026-12-09T10:05:20Z");
    retargeted.deliverables.work_target = Some(target("epic/c"));
    retargeted.notes.push_str(&format!("\n\n{}", correction("2026-12-09T10:05:20Z", "epic/c")));
    let mut noted = base.clone();
    noted.updated_at = at("2026-12-09T10:05:50Z");
    noted.notes.push_str("\n\n[2026-12-09 10:05] 📝 PROGRESS unrelated bookkeeping");

    for (local, peer) in [(&noted, &retargeted), (&retargeted, &noted)] {
        let projected = crate::cloud::syncer::pull::parked_retarget_projection(local, peer).unwrap();
        assert_eq!(projected.deliverables.work_target, Some(target("epic/c")));
    }
}

#[tokio::test]
async fn parked_retarget_converges_and_resolves_a_retained_legacy_reopen() {
    use crate::mcp::tools::core::task::audit::{parked_note, proof_scope_fix_note, reopen_note};
    use crate::store::{open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local};
    use cas_store::AgentStore;
    use cas_types::{Agent, AgentRole, FactoryBranchStart, PortablePremergeApproval, WorkTarget, WorkerCompletionReceiptInput, WorkerDeliveryState};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};

    let mut env = crate::test_support::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("checkout");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid"])
            .args(args).current_dir(&repo).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "--bare", "../origin.git"]);
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["branch", "epic/train"]);
    git(&["remote", "add", "origin", "../origin.git"]);
    let branch = "factory/worker";
    git(&["checkout", "-qb", branch]);
    git(&["commit", "-q", "--allow-empty", "-m", "delivery"]);
    let tip = git(&["rev-parse", "HEAD"]);
    git(&["push", "-q", "origin", branch, "main"]);

    let root = crate::store::init_cas_dir(&repo).unwrap();
    let project = "park-retarget-fixture";
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id='{project}'\n")).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", &repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("CAS_SESSION_ID", "retarget-supervisor");
    let core = crate::mcp::CasCore::with_daemon(root.clone(), None, None);
    let supervisor = Agent::new_with_role("retarget-supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    core.open_agent_store().unwrap().register(&supervisor).unwrap();
    core.set_agent_id_for_testing(supervisor.id.clone());
    let service = crate::mcp::CasService::new(core, None);
    let store = open_task_store_local(&root).unwrap();

    let mut peer = Task::new("cas-retarget-replay".into(), "Retarget a parked delivery".into());
    peer.origin_project = Some(project.into());
    peer.assignee = Some("worker".into());
    peer.status = TaskStatus::AwaitingMerge;
    peer.pending_worktree_merge = true;
    peer.updated_at -= chrono::Duration::minutes(5);
    let target = WorkTarget { repo_selector: format!("project:{project}"), target_branch: "epic/train".into() };
    peer.deliverables.work_target = Some(target.clone());
    peer.deliverables.factory_branch_start = Some(FactoryBranchStart {
        work_target: target.clone(), assignee: "worker".into(), branch: branch.into(), base_sha: base.clone(),
    });
    peer.deliverables.record_park(Some(branch), Some(&tip), None);
    peer.deliverables.parked_close_reason = Some("Complete at the recorded source".into());
    peer.deliverables.premerge_approval = Some(PortablePremergeApproval {
        verdict_id: "ver-old-target".into(), dispatch_id: "dispatch-old-target".into(),
        approved_anchor: tip.clone(), delivery_cycle: 0,
    });
    peer.notes = parked_note(peer.updated_at, "MERGE REQUIRED");
    store.add(&peer).unwrap();
    let peer = store.get(&peer.id).unwrap();
    let receipt = cas_store::build_worker_completion_receipt(&WorkerCompletionReceiptInput {
        task_id: peer.id.clone(), worker_agent_id: "worker".into(), repo_selector: target.repo_selector,
        source_branch: branch.into(), commit_sha: tip, merge_base_sha: base.clone(),
        target_branch: target.target_branch, target_sha: base, proof_reference: "proof:worker".into(),
        scope_summary: "parked delivery".into(), artifact_path: None,
    }, "worker", peer.updated_at);
    cas_store::create_worker_delivery(&root, &receipt, WorkerDeliveryState::AwaitingMerge, "worker").unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "update", "id": peer.id, "proof_scope_fix": true,
        "target_branch": "main", "reason": "The train retired.",
    })).unwrap();
    let response = service.task(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let corrected = store.get(&peer.id).unwrap();
    assert_eq!(corrected.status, TaskStatus::AwaitingMerge);
    assert!(corrected.pending_worktree_merge && corrected.same_parked_source(&peer));
    assert!(corrected.deliverables.premerge_approval.is_none());
    assert_eq!(corrected.deliverables.parked_close_reason, peer.deliverables.parked_close_reason);

    let wire = |task: &Task| {
        let mut raw = serde_json::to_value(task).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw
    };
    let (peer_dir, result, peer_store, _) = pull_team_fixtures_with_delivery(
        project, vec![wire(&corrected)], vec![peer.clone()], Vec::new(), Vec::new(),
        1, Some(WorkerDeliveryState::AwaitingMerge), None,
    ).await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(peer_store.get(&peer.id).unwrap().lifecycle_matches(&corrected));
    assert_eq!(cas_store::get_latest_worker_delivery(peer_dir.path(), &peer.id).unwrap().unwrap().1.state,
        WorkerDeliveryState::Stale);

    let mut legacy = corrected.clone();
    legacy.status = TaskStatus::Open;
    legacy.pending_worktree_merge = false;
    store.update_if_current(&legacy, &corrected).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/api/teams/retarget-team/sync/pull"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": [wire(&peer)], "team_id": "retarget-team", "status": "ok",
            "pulled_at": chrono::Utc::now().to_rfc3339(),
        }))).mount(&server).await;
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();
    let pull = |strategy| {
        let syncer = CloudSyncer::new_for_project(queue.clone(), CloudConfig {
            endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
        }, CloudSyncerConfig { team_conflict_resolution: strategy, ..Default::default() },
            project.into(), &root);
        let result = syncer.pull_team("retarget-team", project, &*open_store_local(&root).unwrap(),
            &*store, &*open_rule_store_local(&root).unwrap(), &*open_skill_store_local(&root).unwrap()).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    };
    pull(ConflictResolution::LocalWins);
    assert_eq!(store.get(&peer.id).unwrap().status, TaskStatus::Open);
    let conflict = queue.list_conflicts(10).unwrap().into_iter()
        .find(|row| row.strategy == "task_lifecycle_guard").unwrap();
    crate::cli::cloud::resolve_parked_retarget_conflict(&root, &queue, conflict.id, true).unwrap();
    let restored = store.get(&peer.id).unwrap();
    assert!(restored.lifecycle_matches(&corrected));

    let mut reopened = restored.clone();
    reopened.status = TaskStatus::Open;
    reopened.pending_worktree_merge = false;
    reopened.notes.push_str(&format!("\n\n{}", reopen_note(
        chrono::Utc::now(), TaskStatus::AwaitingMerge, false, &supervisor, "New work is required.",
    )));
    store.update_if_current(&reopened, &restored).unwrap();
    pull(ConflictResolution::KeepRecent);
    assert_eq!(store.get(&peer.id).unwrap().status, TaskStatus::Open);
    assert!(queue.list_conflicts(10).unwrap().iter().any(|row|
        row.strategy == "task_lifecycle_guard" && row.discarded_row_json.contains("lifecycle_timestamp")));

    // cas-7702: the scope fix retargeted a started task, and a later no-op write
    // kept the receiver's row newer than the park. The refused park is restored.
    let replay_target = |branch: &str| WorkTarget {
        repo_selector: format!("project:{project}"), target_branch: branch.into(),
    };
    let replay_start = FactoryBranchStart {
        work_target: replay_target("epic/train"), assignee: "worker".into(), branch: branch.into(),
        base_sha: peer.deliverables.factory_branch_start.clone().unwrap().base_sha,
    };
    let replay_tip = peer.deliverables.factory_branch_anchor.clone().unwrap();
    let parked_at = chrono::Utc::now() - chrono::Duration::minutes(30);
    let scope_fix = proof_scope_fix_note(
        parked_at - chrono::Duration::hours(1), &supervisor, "The train retired.", "Work target is now main.",
    );
    let mut replay_peer = Task::new("cas-7702-replay".into(), "Park refused as a lifecycle loss".into());
    replay_peer.origin_project = Some(project.into());
    replay_peer.assignee = Some("worker".into());
    replay_peer.status = TaskStatus::AwaitingMerge;
    replay_peer.pending_worktree_merge = true;
    replay_peer.updated_at = parked_at;
    replay_peer.deliverables.work_target = Some(replay_target("main"));
    replay_peer.deliverables.work_target_pinned = true;
    replay_peer.deliverables.factory_branch_start = Some(replay_start.clone());
    replay_peer.deliverables.record_park(Some(branch), Some(&replay_tip), None);
    replay_peer.notes = format!("{scope_fix}\n\n{}", parked_note(parked_at, "MERGE REQUIRED"));
    let mut replay_local = Task::new(replay_peer.id.clone(), replay_peer.title.clone());
    replay_local.origin_project = Some(project.into());
    replay_local.assignee = Some("worker".into());
    replay_local.updated_at = parked_at + chrono::Duration::seconds(52);
    replay_local.deliverables.work_target = Some(replay_target("main"));
    replay_local.deliverables.work_target_pinned = true;
    replay_local.deliverables.factory_branch_start = Some(replay_start);
    replay_local.notes = scope_fix;
    store.add(&replay_local).unwrap();
    let replay_local = store.get(&replay_peer.id).unwrap();
    queue.record_conflict(
        "task", &replay_peer.id,
        &serde_json::json!({"local": replay_local, "rejected_remote": replay_peer, "reason": "lifecycle_timestamp"}).to_string(),
        "local", "task_lifecycle_guard", None, None,
    ).unwrap();
    let conflict = queue.list_conflicts(20).unwrap().into_iter()
        .find(|row| row.entity_id == replay_peer.id).unwrap();
    crate::cli::cloud::resolve_parked_retarget_conflict(&root, &queue, conflict.id, true).unwrap();
    let restored = store.get(&replay_peer.id).unwrap();
    assert_eq!(restored.status, TaskStatus::AwaitingMerge);
    assert_eq!(restored.deliverables.factory_branch_anchor.as_deref(), Some(replay_tip.as_str()));
    assert_eq!(restored.deliverables.work_target, Some(replay_target("main")));
}

#[tokio::test]
async fn team_pull_tied_or_stale_lifecycle_fields_keep_local_evidence() {
    for offset in [0, -1] {
        let project = "park-evidence";
        let mut local = Task::new("cas-86eb-evidence".into(), "parked".into());
        local.status = TaskStatus::AwaitingMerge;
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        local.pending_worktree_merge = true;
        local.deliverables.factory_branch_anchor = Some("a".repeat(40));
        local.deliverables.parked_branch = Some("factory/replay".into());
        let mut remote = local.clone();
        remote.updated_at += chrono::Duration::seconds(offset);
        remote.pending_worktree_merge = false;
        remote.deliverables = Default::default();
        let mut raw = serde_json::to_value(remote).unwrap();
        raw["project_id"] = serde_json::json!(project);
        raw["origin_project"] = serde_json::json!(project);
        let (_temp, result, store, queue) =
            pull_team_task_fixtures(project, vec![raw], Some(local.clone())).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let retained = store.get(&local.id).unwrap();
        assert!(retained.lifecycle_matches(&local));
        assert_eq!(retained.updated_at, local.updated_at);
        assert_eq!(result.pulled_tasks, 0);
        assert_eq!(
            queue.list_conflicts(10).unwrap()[0].strategy,
            "task_lifecycle_guard"
        );
    }
}

#[tokio::test]
async fn team_pull_preserves_live_started_owner_cas_c4a52() {
    use cas_store::SupervisorQueueStore;
    // A foreign machine can upload an old Open copy with a newer whole-row
    // clock. Neither clock order authorizes undoing a live worker's start.
    for offset in [-1, 60] {
        let project = "live-owner";
        let owner = cas_types::Agent::new("live-worker-id".into(), "live-worker".into());
        let mut local = Task::new("cas-c4a52-live".into(), "started work".into());
        local.status = TaskStatus::InProgress;
        local.assignee = Some(owner.name.clone());
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        let mut raw = team_task_fixture(
            &local.id,
            TaskStatus::Open,
            project,
            project,
            local.updated_at + chrono::Duration::seconds(offset),
        );
        raw["assignee"] = serde_json::json!("dead-foreign-worker");
        raw["revision"] = serde_json::json!(9999);
        let (temp, result, store, queue) = pull_team_fixtures_with_delivery(
            project,
            vec![raw],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            None,
            Some(owner),
        )
        .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let retained = store.get(&local.id).unwrap();
        assert_eq!(
            retained.status,
            TaskStatus::InProgress,
            "clock offset {offset}"
        );
        assert_eq!(retained.assignee, local.assignee);
        assert_eq!(retained.updated_at, local.updated_at);
        assert!(result.task_status_transitions.is_empty());
        assert_eq!(result.pulled_tasks, 0);
        assert_eq!(
            queue.list_conflicts(10).unwrap()[0].strategy,
            "task_lifecycle_guard"
        );
        let lifecycle = cas_store::SqliteSupervisorQueueStore::open(temp.path()).unwrap();
        let started = lifecycle
            .get_by_transition_key("live-owner-started")
            .unwrap()
            .unwrap();
        assert_eq!(started.event_type, "task_lifecycle");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&started.payload).unwrap()["transition"],
            "task_started"
        );
    }
}

#[tokio::test]
async fn team_pull_status_only_resume_preserves_assigned_execution_cas_45e7() {
    use cas_store::AgentStore;
    use crate::store::{open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let project = "resume-without-lease";
    let team = "team-cas-45e7";
    let server = MockServer::start().await;
    let temp = tempfile::TempDir::new().unwrap();
    std::fs::write(temp.path().join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let tasks = open_task_store_local(temp.path()).unwrap();
    let entries = open_store_local(temp.path()).unwrap();
    let rules = open_rule_store_local(temp.path()).unwrap();
    let skills = open_skill_store_local(temp.path()).unwrap();
    let agents = cas_store::SqliteAgentStore::open(temp.path()).unwrap();
    agents.init().unwrap();
    let owner = cas_types::Agent::new_with_role("worker-45e7-id".into(), "worker-45e7".into(), cas_types::AgentRole::Worker);
    agents.register(&owner).unwrap();
    let mut local = Task::new("cas-45e7-live".into(), "resume work".into());
    local.origin_project = Some(project.into());
    local.assignee = Some(owner.name.clone());
    local.status = TaskStatus::InProgress;
    tasks.add(&local).unwrap();
    assert!(matches!(agents.try_claim(&local.id, &owner.id, 600, None).unwrap(), cas_types::ClaimResult::Success { .. }));
    local.status = TaskStatus::Blocked;
    tasks.update(&local).unwrap();
    agents.release_lease(&local.id, &owner.id).unwrap();
    // The supervisor's status-only update writes the task without claiming it.
    local.status = TaskStatus::InProgress;
    local.updated_at = tasks.update(&local).unwrap();
    assert!(agents.get_lease(&local.id).unwrap().is_none());
    let syncer = CloudSyncer::new(queue, CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default());

    for (offset, remote_status, applies, reassign) in [
        (-60, TaskStatus::Open, false, false),
        (60, TaskStatus::Open, false, false),
        (120, TaskStatus::Blocked, true, false),
        (180, TaskStatus::InProgress, true, true),
    ] {
        if reassign {
            // Restore assigned intent without a lease, then lose its owner.
            local.status = TaskStatus::InProgress;
            local.updated_at = tasks.update(&local).unwrap();
            let mut departed = owner.clone();
            departed.status = cas_types::AgentStatus::Shutdown;
            agents.update(&departed).unwrap();
        }
        let before = tasks.get(&local.id).unwrap();
        let mut remote = local.clone();
        remote.status = remote_status;
        if reassign {
            remote.assignee = Some("peer-worker".into());
        }
        remote.updated_at += chrono::Duration::seconds(offset);
        let mut raw = serde_json::to_value(&remote).unwrap();
        raw["project_id"] = serde_json::json!(project);
        server.reset().await;
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{team}/sync/pull")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [raw], "rules": [], "skills": [],
                "pulled_at": remote.updated_at, "team_id": team, "status": "ok",
            })))
            .mount(&server).await;
        let result = syncer.pull_team(team, project, entries.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref()).unwrap();
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        let stored = tasks.get(&local.id).unwrap();
        assert_eq!(stored.status, if applies { remote_status } else { before.status }, "offset={offset}");
        assert_eq!(stored.assignee, if applies { remote.assignee.clone() } else { before.assignee.clone() });
        if !applies {
            assert_eq!(stored.updated_at, before.updated_at);
            assert_eq!(result.pulled_tasks, 0);
            assert!(result.task_status_transitions.is_empty());
        } else {
            assert_eq!(stored.updated_at, remote.updated_at);
            assert_eq!(result.pulled_tasks, 1);
            assert_eq!(result.task_status_transitions.len(), usize::from(before.status != remote_status));
        }
    }
}


#[tokio::test]
async fn team_pull_newer_remote_lifecycle_updates_still_apply() {
    for (before, after) in [
        (TaskStatus::Open, TaskStatus::InProgress),
        (TaskStatus::InProgress, TaskStatus::Closed),
        (TaskStatus::InProgress, TaskStatus::Cancelled),
        (TaskStatus::Blocked, TaskStatus::InProgress),
        (TaskStatus::AwaitingMerge, TaskStatus::InProgress),
        (TaskStatus::AwaitingMerge, TaskStatus::Closed),
    ] {
        let project = "fresh-owner";
        let mut local = Task::new("cas-86eb-fresh".into(), "fresh lifecycle".into());
        local.status = before;
        let owner = cas_types::Agent::new("live-worker-id".into(), "live-worker".into());
        local.assignee = Some(owner.name.clone());
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        let mut raw = team_task_fixture(
            &local.id,
            after,
            project,
            project,
            local.updated_at + chrono::Duration::minutes(1),
        );
        if before == TaskStatus::AwaitingMerge {
            raw["notes"] = serde_json::json!(format!(
                "[{}] Decision: changes requested by supervisor. Correct delivery",
                (local.updated_at + chrono::Duration::minutes(1)).format("%Y-%m-%d %H:%M"),
            ));
        }
        if !matches!(after, TaskStatus::Closed | TaskStatus::Cancelled) {
            raw["assignee"] = serde_json::json!(local.assignee);
        }
        let (_temp, result, store, _queue) = pull_team_fixtures_with_delivery(
            project,
            vec![raw],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            None,
            Some(owner),
        )
        .await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        assert_eq!(result.pulled_tasks, 1);
        assert_eq!(store.get(&local.id).unwrap().status, after);
        assert_eq!(result.task_status_transitions.len(), 1);
    }
}

#[tokio::test]
async fn team_pull_reports_peer_close_blocked_by_local_lifecycle_cas_33bc() {
    for (offset, reason) in [
        (-1, "lifecycle_timestamp"),
        (60, "local_mutation_or_delivery_or_live_execution"),
    ] {
        let project = "peer-close-owner";
        let mut local = Task::new("cas-peer-closed".into(), "peer delivery".into());
        local.status = TaskStatus::AwaitingMerge;
        local.updated_at = chrono::Utc::now() - chrono::Duration::minutes(2);
        local.deliverables.parked_branch = Some("factory/replay".into());
        let remote = team_task_fixture(
            &local.id,
            TaskStatus::Closed,
            project,
            project,
            local.updated_at + chrono::Duration::seconds(offset),
        );
        let (temp, result, store, queue) = pull_team_fixtures_with_delivery(
            project,
            vec![remote],
            vec![local.clone()],
            Vec::new(),
            Vec::new(),
            1,
            Some(cas_types::WorkerDeliveryState::AwaitingMerge),
            None,
        )
        .await;

        assert_eq!(store.get(&local.id).unwrap().status, TaskStatus::AwaitingMerge);
        assert_eq!(result.pulled_tasks, 0);
        assert!(result.task_status_transitions.is_empty());
        assert!(result.errors.iter().any(|error| {
            error.contains(&local.id)
                && error.contains("awaiting_merge")
                && error.contains(reason)
                && error.contains("cas cloud conflicts --json")
        }), "peer close must name the skipped row and guard: {:?}", result.errors);

        // cas-45f4: after the cursor advances, both pull paths must still
        // surface the journaled guard even when Cloud sends no task rows.
        use crate::store::{
            open_commit_link_store, open_event_store, open_file_change_store,
            open_prompt_store, open_rule_store_local, open_skill_store_local,
            open_spec_store, open_store_local,
        };
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let team_id = "team-cas-2125";
        let watermark = "2026-09-01T12:00:00Z";
        assert_eq!(
            queue.get_metadata(&format!("last_team_pull_at_{team_id}_{project}")).unwrap().as_deref(),
            Some(watermark),
        );
        // Give the personal scope an established cursor too.
        queue.set_metadata("last_pull_at", watermark).unwrap();
        for endpoint in [super::pull::PULL_PATH.to_string(), format!("/api/teams/{team_id}/sync/pull")] {
            Mock::given(method("GET"))
                .and(path(endpoint))
                .and(query_param("since", watermark))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "entries": [], "tasks": [], "rules": [], "skills": [],
                    "pulled_at": watermark, "team_id": team_id, "status": "ok",
                })))
                .expect(2)
                .mount(&server)
                .await;
        }
        let pull = |team: bool| {
            // A new syncer proves that the warning survives process-local state.
            let syncer = CloudSyncer::new_for_project(
                queue.clone(),
                crate::cloud::CloudConfig {
                    endpoint: server.uri(), token: Some("test-token".into()),
                    ..Default::default()
                },
                CloudSyncerConfig::default(), project.into(), temp.path(),
            );
            let entries = open_store_local(temp.path()).unwrap();
            let rules = open_rule_store_local(temp.path()).unwrap();
            let skills = open_skill_store_local(temp.path()).unwrap();
            if team {
                syncer.pull_team(team_id, project, entries.as_ref(), store.as_ref(), rules.as_ref(), skills.as_ref())
            } else {
                syncer.pull(
                    entries.as_ref(), store.as_ref(), rules.as_ref(), skills.as_ref(),
                    open_spec_store(temp.path()).unwrap().as_ref(),
                    open_event_store(temp.path()).unwrap().as_ref(),
                    open_prompt_store(temp.path()).unwrap().as_ref(),
                    open_file_change_store(temp.path()).unwrap().as_ref(),
                    open_commit_link_store(temp.path()).unwrap().as_ref(),
                )
            }.unwrap()
        };
        let journal_count = queue.list_conflicts(100).unwrap().len();
        for team in [false, true] {
            let second = pull(team);
            assert_eq!(second.pulled_tasks, 0);
            assert_eq!(second.errors, result.errors, "guard must persist on empty pull (team={team})");
            assert_eq!(queue.list_conflicts(100).unwrap().len(), journal_count, "reporting must not journal the conflict again");
        }
        let mut resolved = store.get(&local.id).unwrap();
        resolved.status = TaskStatus::Closed;
        store.update(&resolved).unwrap();
        for team in [false, true] {
            assert!(pull(team).errors.is_empty(), "resolved guard must stop surfacing (team={team})");
        }
    }
}

#[tokio::test]
async fn successful_pull_keeps_applied_data_when_guard_report_read_fails_cas_963f() {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store,
        open_prompt_store, open_rule_store_local, open_skill_store_local,
        open_spec_store, open_store_local, open_task_store_local,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    for team in [false, true] {
        let project = "guard-read-project";
        let team_id = "guard-read-team";
        let watermark = "2026-10-23T01:00:00Z";
        let server = MockServer::start().await;
        let endpoint = if team {
            format!("/api/teams/{team_id}/sync/pull")
        } else {
            super::pull::PULL_PATH.to_string()
        };
        Mock::given(method("GET"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "rules": [], "skills": [], "team_id": team_id,
                "tasks": [team_task_fixture("cas-963f-applied", TaskStatus::Open,
                    project, project, chrono::Utc::now())],
                "pulled_at": watermark, "status": "ok",
            })))
            .expect(1)
            .mount(&server)
            .await;
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(temp.path().join("config.toml"),
            format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
        let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
        queue.init().unwrap();
        let entries = open_store_local(temp.path()).unwrap();
        let tasks = open_task_store_local(temp.path()).unwrap();
        let rules = open_rule_store_local(temp.path()).unwrap();
        let skills = open_skill_store_local(temp.path()).unwrap();
        let specs = open_spec_store(temp.path()).unwrap();
        let events = open_event_store(temp.path()).unwrap();
        let prompts = open_prompt_store(temp.path()).unwrap();
        let changes = open_file_change_store(temp.path()).unwrap();
        let commits = open_commit_link_store(temp.path()).unwrap();
        // Break only the advisory journal read in this disposable database.
        // Normal row application and pull cursor writes remain available.
        rusqlite::Connection::open(temp.path().join("cas.db")).unwrap()
            .execute_batch("DROP TABLE sync_conflicts").unwrap();
        let syncer = CloudSyncer::new_for_project(
            queue.clone(),
            crate::cloud::CloudConfig {
                endpoint: server.uri(), token: Some("test-token".into()),
                ..Default::default()
            },
            CloudSyncerConfig::default(), project.into(), temp.path(),
        );
        let pulled = if team {
            syncer.pull_team(team_id, project, entries.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref())
        } else {
            syncer.pull(entries.as_ref(), tasks.as_ref(), rules.as_ref(), skills.as_ref(),
                specs.as_ref(), events.as_ref(), prompts.as_ref(), changes.as_ref(), commits.as_ref())
        };
        assert_eq!(tasks.get("cas-963f-applied").unwrap().status, TaskStatus::Open);
        let cursor = if team { format!("last_team_pull_at_{team_id}_{project}") } else { "last_pull_at".into() };
        assert_eq!(queue.get_metadata(&cursor).unwrap().as_deref(), Some(watermark));
        let result = pulled.expect("advisory guard read must not fail an already applied pull");
        assert_eq!(result.pulled_tasks, 1);
        assert!(result.errors.iter().any(|error| error.contains("guarded peer closes")
            && error.contains("sync_conflicts")), "team={team}: {:?}", result.errors);
    }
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

#[tokio::test]
async fn team_pull_duplicate_task_id_prefers_owner_closed_row() {
    let now = chrono::Utc::now();
    let tasks = vec![
        // The owner row is older and keyed by the owner project. The foreign
        // replica row is newer and active; wire order must not decide status.
        team_task_fixture(
            "cas-2125-owner-closed",
            TaskStatus::Closed,
            "owner-project",
            "owner-project",
            now - chrono::Duration::hours(1),
        ),
        team_task_fixture(
            "cas-2125-owner-closed",
            TaskStatus::Open,
            "replica-project",
            "owner-project",
            now,
        ),
    ];
    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("owner-project", tasks, None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    let task = task_store.get("cas-2125-owner-closed").unwrap();
    assert_eq!(task.status, TaskStatus::Closed);
    assert_eq!(task.origin_project.as_deref(), Some("owner-project"));
    let conflicts = queue.list_conflicts(10).unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].strategy, "owner_wins");
    assert!(conflicts[0].discarded_row_json.contains("replica-project"));
}

#[tokio::test]
async fn team_pull_single_foreign_open_row_is_parked_before_local_insert() {
    let task = team_task_fixture(
        "cas-2125-foreign-absent",
        TaskStatus::Open,
        "foreign-project",
        "foreign-project",
        chrono::Utc::now(),
    );
    let (_temp, result, task_store, _queue) =
        pull_team_task_and_dependency_fixtures_with_pull_count(
            "replica-project",
            vec![task],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            2,
        )
        .await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert!(
        task_store.get("cas-2125-foreign-absent").is_err(),
        "foreign team task must be parked instead of becoming doctor contamination"
    );
}

#[tokio::test]
async fn team_pull_materializes_an_accepted_proposal_from_target_scope() {
    let mut task = team_task_fixture(
        "cas-0123456789abcdef",
        TaskStatus::Open,
        "target-project",
        "origin-project",
        chrono::Utc::now(),
    );
    task["proposal_provenance"] = serde_json::json!({
        "server_attested": {
            "proposal_id": "proposal-1",
            "target_task_id": "cas-0123456789abcdef",
            "creator_user_id": "user-1",
            "team_id": "team-cas-2125",
            "origin_project_canonical_id": "origin-project",
            "target_project_canonical_id": "target-project",
            "received_at": "2026-08-13T12:00:00Z",
            "client_request_id": "request-1"
        },
        "client_asserted": {}
    });

    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("target-project", vec![task], None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_tasks, 1);
    let task = task_store
        .get("cas-0123456789abcdef")
        .expect("accepted target task must be locally visible after team pull");
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.origin_project.as_deref(), Some("origin-project"));
    assert!(task.notes.contains("proposal_id: \"proposal-1\""));
}

/// cas-a8e2: Cloud echoes `received_at` in another format than the accept
/// response did. A local row whose notes already hold the accept-time block,
/// pulled with a remote row whose notes carry two copies, ends with exactly one
/// provenance block, so the row executes in its target (cas-8a252).
#[tokio::test]
async fn team_pull_keeps_one_provenance_block_across_received_at_formats_cas_a8e2() {
    let attested = |received_at: &str| {
        serde_json::json!({
            "server_attested": {
                "proposal_id": "proposal-1",
                "target_task_id": "cas-0123456789abcdef",
                "creator_user_id": "user-1",
                "team_id": "team-cas-2125",
                "origin_project_canonical_id": "origin-project",
                "target_project_canonical_id": "target-project",
                "received_at": received_at,
                "client_request_id": "request-1"
            },
            "client_asserted": {}
        })
    };
    let rendered = |received_at: &str| {
        let mut raw = serde_json::json!({"notes": "", "proposal_provenance": attested(received_at)});
        render_task_proposal_provenance(&mut raw);
        raw["notes"].as_str().unwrap().to_string()
    };
    let earlier = chrono::Utc::now() - chrono::Duration::minutes(5);
    let mut local = Task::new("cas-0123456789abcdef".into(), "task cas-0123456789abcdef".into());
    local.origin_project = Some("origin-project".into());
    local.updated_at = earlier;
    local.notes = format!("[2026-10-17 21:30] accepted\n\n{}", rendered("2026-10-17T21:26:11.708274+00:00"));
    let mut task = team_task_fixture(
        "cas-0123456789abcdef",
        TaskStatus::Open,
        "target-project",
        "origin-project",
        chrono::Utc::now(),
    );
    let space = "2026-10-17 21:26:11.708274+00";
    task["notes"] = serde_json::json!(format!("{}\n\n{}", rendered("2026-10-17T21:26:11.708274+00:00"), rendered(space)));
    task["proposal_provenance"] = attested(space);

    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("target-project", vec![task], Some(local)).await;

    assert!(result.errors.is_empty(), "unexpected pull errors: {:?}", result.errors);
    let task = task_store.get("cas-0123456789abcdef").unwrap();
    assert_eq!(task.notes.matches("--- BEGIN SERVER-ATTESTED PROPOSAL PROVENANCE ---").count(), 1, "{}", task.notes);
    assert_eq!(task.notes.matches("--- BEGIN CLIENT-ASSERTED PROPOSAL PROVENANCE ---").count(), 1, "{}", task.notes);
    assert!(task.notes.contains("[2026-10-17 21:30] accepted"), "ordinary notes survive: {}", task.notes);
}

#[tokio::test]
async fn team_pull_parks_malformed_task_and_continues_to_valid_neighbor() {
    let valid = team_task_fixture(
        "cas-c4c4-valid-neighbor",
        TaskStatus::Open,
        "owner-project",
        "owner-project",
        chrono::Utc::now(),
    );
    let mut malformed = team_task_fixture(
        "cas-36fd",
        TaskStatus::Open,
        "owner-project",
        "owner-project",
        chrono::Utc::now(),
    );
    malformed["status"] = serde_json::json!(42);

    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("owner-project", vec![malformed, valid], None).await;

    assert!(
        result.errors.iter().any(|error| {
            error.contains("task deserialize error") && error.contains("id=cas-36fd")
        }),
        "malformed row must retain its id and reason: {:?}",
        result.errors
    );
    assert!(task_store.get("cas-c4c4-valid-neighbor").is_ok());
    assert!(task_store.get("cas-36fd").is_err());
    let conflicts = queue.list_conflicts(10).unwrap();
    assert!(conflicts.iter().any(|conflict| {
        conflict.entity_id == "cas-36fd"
            && conflict.strategy == "pull_deserialize"
            && conflict.discarded_row_json.contains("cas-36fd")
    }));
}

/// cas-7a63: the cloud stamps `project_id` with the requested scope, so a
/// row without its own origin must not inherit the puller's project.
#[tokio::test]
async fn team_pull_null_origin_row_is_parked_not_stamped_with_the_puller_project() {
    let mut task = serde_json::to_value(Task::new(
        "cas-a1cf-null-origin".to_string(),
        "legacy row with only a scope stamp".to_string(),
    ))
    .unwrap();
    task["origin_project"] = serde_json::Value::Null;
    task["project_id"] = serde_json::json!("server-project");

    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("server-project", vec![task], None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_tasks, 0);
    assert!(
        task_store.get("cas-a1cf-null-origin").is_err(),
        "an originless row must be parked, never stamped with the requested scope"
    );
    let conflicts = queue.list_conflicts(10).unwrap();
    assert!(conflicts.iter().any(|conflict| {
        conflict.entity_id == "cas-a1cf-null-origin" && conflict.strategy == "pull_missing_origin"
    }));
}

/// A foreign project's closed task that shares a short id with a live local
/// task, arriving without `origin_project` and carrying the scope echo
/// `project_id = <puller>`. This is the 2026-09-24 team pull (GH #1000) that
/// replaced cas-f539 and cas-d852.
fn foreign_legacy_row_with_scope_echo(id: &str, scope: &str) -> serde_json::Value {
    let mut foreign = Task::new(
        id.to_string(),
        "E1.8 — Migrate refund readers to read from payments".to_string(),
    );
    foreign.status = TaskStatus::Closed;
    foreign.close_reason = Some("payments refund readers migrated".to_string());
    foreign.closed_at = Some(chrono::Utc::now());
    foreign.updated_at = chrono::Utc::now();
    let mut raw = serde_json::to_value(foreign).unwrap();
    raw["origin_project"] = serde_json::Value::Null;
    raw["project_id"] = serde_json::json!(scope);
    raw
}

fn local_owned_task(id: &str, origin: &str) -> Task {
    let mut local = Task::new(
        id.to_string(),
        "hub-web: reconnecting status stays in the composer".to_string(),
    );
    local.origin_project = Some(origin.to_string());
    local.description = "local work in flight".to_string();
    local.updated_at = chrono::Utc::now() - chrono::Duration::hours(1);
    local
}

fn assert_local_task_untouched(task_store: &Arc<dyn TaskStore>, expected: &Task) {
    let stored = task_store.get(&expected.id).unwrap();
    assert_eq!(stored.title, expected.title);
    assert_eq!(stored.description, expected.description);
    assert_eq!(stored.status, TaskStatus::Open);
    assert_eq!(stored.close_reason, None);
    assert_eq!(stored.origin_project, expected.origin_project);
    assert!(
        !stored.notes.contains("CAS_SYNC_STATUS"),
        "no sync status provenance may be appended to the local task: {}",
        stored.notes
    );
}

#[tokio::test]
async fn team_pull_never_overwrites_a_local_task_with_a_colliding_unattributed_row() {
    let local = local_owned_task("cas-f539", "p");
    let (_temp, result, task_store, queue) = pull_team_task_fixtures(
        "p",
        vec![foreign_legacy_row_with_scope_echo("cas-f539", "p")],
        Some(local.clone()),
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(result.pulled_tasks, 0);
    assert!(result.task_status_transitions.is_empty());
    assert_local_task_untouched(&task_store, &local);
    assert!(
        queue.quarantined_ids("task").unwrap().is_empty(),
        "quarantining the bare id would hide the local task from the board"
    );
    assert_eq!(
        queue.pull_id_collision_ids().unwrap(),
        vec!["cas-f539".to_string()]
    );
    let conflict = queue
        .list_conflicts(10)
        .unwrap()
        .into_iter()
        .find(|conflict| conflict.strategy == crate::cloud::PULL_ID_COLLISION)
        .expect("the foreign row is kept in the conflict journal");
    assert_eq!(conflict.winner_side, "local");
    assert!(
        conflict
            .discarded_row_json
            .contains("payments refund readers")
    );
}

#[tokio::test]
async fn team_pull_foreign_origin_collision_keeps_the_local_task_on_the_board() {
    let local = local_owned_task("cas-20a3", "p");
    let foreign = team_task_fixture(
        "cas-20a3",
        TaskStatus::Closed,
        "p",
        "gabber-studio",
        chrono::Utc::now(),
    );
    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("p", vec![foreign], Some(local.clone())).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_local_task_untouched(&task_store, &local);
    assert!(queue.quarantined_ids("task").unwrap().is_empty());
    assert_eq!(
        queue.pull_id_collision_ids().unwrap(),
        vec!["cas-20a3".to_string()]
    );
}

#[tokio::test]
async fn team_pull_stale_legacy_copy_of_the_same_task_is_not_reported_as_a_collision() {
    let local = local_owned_task("cas-9d1e", "p");
    let mut legacy = serde_json::to_value(local.clone()).unwrap();
    legacy["origin_project"] = serde_json::Value::Null;
    legacy["project_id"] = serde_json::json!("p");
    legacy["status"] = serde_json::json!("closed");
    let (_temp, result, task_store, queue) =
        pull_team_task_fixtures("p", vec![legacy], Some(local.clone())).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_local_task_untouched(&task_store, &local);
    assert!(queue.quarantined_ids("task").unwrap().is_empty());
    assert!(queue.pull_id_collision_ids().unwrap().is_empty());
}

#[tokio::test]
async fn team_pull_unattributed_row_without_a_local_task_stays_quarantined() {
    let (_temp, result, task_store, queue) = pull_team_task_fixtures(
        "p",
        vec![foreign_legacy_row_with_scope_echo("cas-9cfa", "p")],
        None,
    )
    .await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert!(
        task_store.get("cas-9cfa").is_err(),
        "a foreign legacy row must not be materialized under the puller's project"
    );
    assert!(queue.quarantined_ids("task").unwrap().contains("cas-9cfa"));
    assert!(queue.pull_id_collision_ids().unwrap().is_empty());
}

#[tokio::test]
async fn team_pull_task_without_any_project_identity_is_parked() {
    let mut task = serde_json::to_value(Task::new(
        "cas-a1cf-no-identity".to_string(),
        "unattributed task".to_string(),
    ))
    .unwrap();
    task["origin_project"] = serde_json::Value::Null;
    task.as_object_mut().unwrap().remove("project_id");
    task.as_object_mut().unwrap().remove("project_canonical_id");

    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("requested-project", vec![task], None).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert!(
        task_store.get("cas-a1cf-no-identity").is_err(),
        "a task without an origin or server project must remain parked"
    );
}

#[tokio::test]
async fn team_pull_foreign_open_row_cannot_reopen_local_owner_close() {
    let now = chrono::Utc::now();
    let tasks = vec![team_task_fixture(
        "cas-2125-local-closed",
        TaskStatus::Open,
        "foreign-project",
        "foreign-project",
        now,
    )];
    let mut local = Task::new(
        "cas-2125-local-closed".to_string(),
        "owner closed task".to_string(),
    );
    local.status = TaskStatus::Closed;
    local.origin_project = Some("owner-project".to_string());
    local.closed_at = Some(now - chrono::Duration::hours(1));
    local.close_reason = Some("owner closed".to_string());
    local.updated_at = now - chrono::Duration::hours(1);
    let (_temp, result, task_store, _queue) =
        pull_team_task_fixtures("replica-project", tasks, Some(local)).await;

    assert!(
        result.errors.is_empty(),
        "unexpected pull errors: {:?}",
        result.errors
    );
    assert_eq!(
        task_store.get("cas-2125-local-closed").unwrap().status,
        TaskStatus::Closed
    );
}

// ---------------------------------------------------------------------------
// GH #640 client half (cas-cf1f): deletion tombstones and snapshot-scoped heal.
//
// The cloud's `task_dependencies` collection is filtered by `since` exactly
// like every other entity, so an incremental envelope is NOT a statement about
// which edges the cloud holds. Diffing the full local edge set against it made
// every untouched local edge look cloud-missing and re-queued it on every pull
// (measured on this host: 1,371 rows enqueued by a single pull). Reconciliation
// therefore runs only against a complete snapshot, and received tombstones are
// persisted so a later local push cannot resurrect a deleted edge.
// ---------------------------------------------------------------------------

const TOMBSTONE_TEAM: &str = "team-cas-cf1f";

fn dependency_tombstone_fixture(
    dependency: &crate::types::Dependency,
    project_id: &str,
    deleted_at: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    // Shape pinned by petra-stella-cloud PR #60: the live row is updated in
    // place, so a tombstone keeps from_id/to_id/dep_type/created_at and adds
    // `deleted`/`deleted_at` while `updated_at` becomes the delete time.
    let mut raw = team_dependency_fixture(dependency, project_id, None);
    raw["deleted"] = serde_json::json!(true);
    raw["deleted_at"] = serde_json::json!(deleted_at.to_rfc3339());
    raw["updated_at"] = serde_json::json!(deleted_at.to_rfc3339());
    raw
}

struct DependencyPullFixture {
    _temp: tempfile::TempDir,
    result: SyncResult,
    task_store: Arc<dyn TaskStore>,
    queue: Arc<SyncQueue>,
    _server: wiremock::MockServer,
}

#[allow(clippy::too_many_arguments)]
async fn pull_team_dependency_scenario(
    project_id: &str,
    local_tasks: Vec<Task>,
    local_dependencies: Vec<crate::types::Dependency>,
    envelope_edges: Vec<serde_json::Value>,
    snapshot_edges: Option<Vec<serde_json::Value>>,
    expected_snapshot_calls: u64,
    watermark: Option<&str>,
    reconciled_at: Option<&str>,
    ledger: Vec<(String, chrono::DateTime<chrono::Utc>)>,
) -> DependencyPullFixture {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use tempfile::TempDir;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let envelope = ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "entries": [],
        "tasks": [],
        "rules": [],
        "skills": [],
        "task_dependencies": envelope_edges,
        "pulled_at": "2026-09-03T18:00:00Z",
        "team_id": TOMBSTONE_TEAM,
        "status": "ok",
    }));
    // The incremental envelope and the reconciliation snapshot are separate
    // requests with disjoint matchers, so a test can prove which one ran.
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TOMBSTONE_TEAM}/sync/pull")))
        .and(query_param("project_id", project_id))
        .and(query_param_is_missing("types"))
        .respond_with(envelope)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TOMBSTONE_TEAM}/sync/pull")))
        .and(query_param("types", "task_dependencies"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "task_dependencies": snapshot_edges.clone().unwrap_or_default(),
            "pulled_at": "2026-09-03T18:00:00Z",
            "team_id": TOMBSTONE_TEAM,
            "status": "ok",
        })))
        .expect(expected_snapshot_calls)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{TOMBSTONE_TEAM}/sync/pull")))
        .and(query_param("types", "tasks"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"tasks":[]})))
        .mount(&server).await;

    let temp = TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        format!("[project]\ncanonical_id = \"{project_id}\"\n"),
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    if let Some(watermark) = watermark {
        queue
            .set_metadata(
                &format!("last_team_pull_at_{TOMBSTONE_TEAM}_{project_id}"),
                watermark,
            )
            .unwrap();
    }
    if let Some(reconciled_at) = reconciled_at {
        queue
            .set_metadata(
                &format!("last_dependency_reconcile_at_{TOMBSTONE_TEAM}_{project_id}"),
                reconciled_at,
            )
            .unwrap();
    }
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    for mut task in local_tasks {
        if task.origin_project.is_none() {
            task.origin_project = Some(project_id.to_string());
        }
        task_store.add(&task).unwrap();
    }
    for dependency in &local_dependencies {
        task_store.add_dependency(dependency).unwrap();
    }
    for (entity_id, deleted_at) in ledger {
        let mut parts = entity_id.splitn(3, ':');
        let from_id = parts.next().unwrap_or_default().to_string();
        let to_id = parts.next().unwrap_or_default().to_string();
        let dep_type = parts.next().unwrap_or_default().to_string();
        queue
            .record_dependency_tombstone(&entity_id, &from_id, &to_id, &dep_type, deleted_at)
            .unwrap();
    }
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();
    let syncer = CloudSyncer::new(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    let result = syncer
        .pull_team(
            TOMBSTONE_TEAM,
            project_id,
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
        )
        .unwrap();

    DependencyPullFixture {
        _temp: temp,
        result,
        task_store,
        queue,
        _server: server,
    }
}

#[tokio::test]
async fn pulled_tombstone_deletes_the_local_edge_and_pins_it() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::ParentChild);
    local.created_at = chrono::Utc::now() - chrono::Duration::hours(4);
    let deleted_at = chrono::Utc::now() - chrono::Duration::hours(1);
    let tombstone = dependency_tombstone_fixture(&local, project_id, deleted_at);

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local.clone()],
        vec![tombstone],
        None,
        0,
        None,
        None,
        Vec::new(),
    )
    .await;

    assert!(
        fixture.result.errors.is_empty(),
        "unexpected errors: {:?}",
        fixture.result.errors
    );
    assert_eq!(fixture.result.deleted_task_dependencies, 1);
    assert!(
        fixture
            .task_store
            .get_dependencies(&from.id)
            .unwrap()
            .is_empty(),
        "the tombstoned edge must be gone locally"
    );
    let recorded = fixture
        .queue
        .dependency_tombstone("cas-cf1f-from:cas-cf1f-to:parent-child")
        .unwrap()
        .expect("the tombstone must be persisted so a later push cannot resurrect the edge");
    assert_eq!(recorded.timestamp(), deleted_at.timestamp());
    assert!(
        fixture
            .queue
            .pending_for_team(TOMBSTONE_TEAM, 10, 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn heal_never_repushes_an_edge_a_recorded_tombstone_deleted() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-stale-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-stale-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    local.created_at = chrono::Utc::now() - chrono::Duration::days(2);
    let entity_id = "cas-cf1f-stale-from:cas-cf1f-stale-to:blocks".to_string();

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local],
        Vec::new(),
        None,
        0,
        None,
        None,
        vec![(entity_id, chrono::Utc::now() - chrono::Duration::hours(6))],
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 0);
    assert_eq!(fixture.result.skipped_task_dependencies_by_tombstone, 1);
    assert!(
        fixture
            .queue
            .pending_for_team(TOMBSTONE_TEAM, 10, 5)
            .unwrap()
            .is_empty(),
        "a tombstoned edge must never be queued back to the cloud"
    );
    assert!(
        fixture
            .task_store
            .get_dependencies(&from.id)
            .unwrap()
            .is_empty(),
        "the local edge converges to deleted rather than lingering unsynced"
    );
}

#[tokio::test]
async fn heal_pushes_an_edge_recreated_after_its_tombstone() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-readd-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-readd-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    local.created_at = chrono::Utc::now() - chrono::Duration::minutes(5);
    let entity_id = "cas-cf1f-readd-from:cas-cf1f-readd-to:blocks".to_string();

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local],
        Vec::new(),
        None,
        0,
        None,
        None,
        vec![(
            entity_id.clone(),
            chrono::Utc::now() - chrono::Duration::hours(3),
        )],
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 1);
    assert_eq!(fixture.result.skipped_task_dependencies_by_tombstone, 0);
    let pending = fixture
        .queue
        .pending_for_team(TOMBSTONE_TEAM, 10, 5)
        .unwrap();
    assert_eq!(pending.len(), 3, "missing endpoint tasks accompany the edge");
    let pending=pending.into_iter().filter(|row|row.entity_type==crate::cloud::EntityType::TaskDependency).collect::<Vec<_>>();
    assert_eq!(pending.len(),1);
    assert_eq!(pending[0].entity_id, entity_id);
    assert!(
        fixture
            .queue
            .dependency_tombstone(&entity_id)
            .unwrap()
            .is_none(),
        "a newer local edge retires its tombstone"
    );
    assert_eq!(
        fixture.task_store.get_dependencies(&from.id).unwrap().len(),
        1
    );
}

#[tokio::test]
async fn incremental_pull_does_not_reheal_edges_outside_the_since_window() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-churn-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-churn-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::ParentChild);

    // Watermarked pull, reconciliation already done minutes ago: the partial
    // envelope must not be mistaken for the cloud's full edge set.
    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from, to],
        vec![local],
        Vec::new(),
        Some(Vec::new()),
        0,
        Some("2026-09-03T17:48:41.321Z"),
        Some(&(chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339()),
        Vec::new(),
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 0);
    assert!(
        fixture
            .queue
            .pending_for_team(TOMBSTONE_TEAM, 10, 5)
            .unwrap()
            .is_empty(),
        "an incremental envelope must never re-queue the local edge set"
    );
}

#[tokio::test]
async fn incremental_pull_reconciles_against_the_full_snapshot_when_due() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-due-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-due-to".to_string(), "to".to_string());
    let local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from, to],
        vec![local],
        Vec::new(),
        Some(Vec::new()),
        1,
        Some("2026-09-03T17:48:41.321Z"),
        Some(&(chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339()),
        Vec::new(),
    )
    .await;

    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 1);
    let pending = fixture
        .queue
        .pending_for_team(TOMBSTONE_TEAM, 10, 5)
        .unwrap();
    assert_eq!(pending.len(), 3, "missing endpoint tasks accompany the edge");
    let pending=pending.into_iter().filter(|row|row.entity_type==crate::cloud::EntityType::TaskDependency).collect::<Vec<_>>();
    assert_eq!(pending.len(),1);
    assert_eq!(
        pending[0].entity_id,
        "cas-cf1f-due-from:cas-cf1f-due-to:blocks"
    );
}

#[tokio::test]
async fn reconciliation_snapshot_tombstone_deletes_the_local_edge() {
    use crate::types::{Dependency, DependencyType};

    let project_id = "tombstone-project";
    let from = Task::new("cas-cf1f-snap-from".to_string(), "from".to_string());
    let to = Task::new("cas-cf1f-snap-to".to_string(), "to".to_string());
    let mut local = Dependency::new(from.id.clone(), to.id.clone(), DependencyType::Blocks);
    local.created_at = chrono::Utc::now() - chrono::Duration::days(1);
    let tombstone = dependency_tombstone_fixture(
        &local,
        project_id,
        chrono::Utc::now() - chrono::Duration::hours(2),
    );

    let fixture = pull_team_dependency_scenario(
        project_id,
        vec![from.clone(), to],
        vec![local],
        Vec::new(),
        Some(vec![tombstone]),
        1,
        Some("2026-09-03T17:48:41.321Z"),
        None,
        Vec::new(),
    )
    .await;

    assert_eq!(fixture.result.deleted_task_dependencies, 1);
    assert_eq!(fixture.result.healed_task_dependencies_to_cloud, 0);
    assert!(
        fixture
            .task_store
            .get_dependencies(&from.id)
            .unwrap()
            .is_empty()
    );
    assert!(
        fixture
            .queue
            .dependency_tombstone("cas-cf1f-snap-from:cas-cf1f-snap-to:blocks")
            .unwrap()
            .is_some()
    );
}

/// GH #668: the deployed cloud returns per-row verdicts in a TOP-LEVEL `rows`
/// array (verified against /api/sync/push on 2026-09-03). A row the cloud kept
/// a newer version of leaves the queue and is reported as an acknowledgement,
/// not as a failure.
#[tokio::test]
async fn top_level_rows_ack_lww_skips_and_park_rejections_by_reason() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 2},
            "rows": [
                {"entity_type": "entries", "id": "entry-written", "outcome": "inserted"},
                {"entity_type": "entries", "id": "entry-kept-newer", "outcome": "skipped_lww"},
                {
                    "entity_type": "entries",
                    "id": "entry-refused",
                    "outcome": "rejected",
                    "reason": "project_mismatch"
                }
            ],
            "canonical_id": "test-project"
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["entry-written", "entry-kept-newer", "entry-refused"] {
        queue
            .enqueue(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert_eq!(
        result.skipped_lww_acked, 1,
        "the LWW loss is an acknowledgement"
    );
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 1, "only the refused row is retained");
    assert_eq!(remaining[0].entity_id, "entry-refused");
    assert_eq!(
        result
            .remaining_backlog
            .rejected_by_reason
            .get("project_mismatch")
            .copied(),
        Some(1),
        "the cloud's reason is persisted for reporting"
    );
    assert!(
        result.remaining_backlog.failed_errors[0].contains("cas cloud projects"),
        "the diagnostic carries the remediation for its reason: {:?}",
        result.remaining_backlog.failed_errors
    );
}

// Replay the deployed Cloud envelope: two old project identities own the
// duplicates, while an unrelated accepted row must still leave the queue.
async fn duplicate_project_rejection_scenario(team: bool) {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let counts = serde_json::json!({"tasks": {"inserted": 1, "updated": 0, "skipped": 2}});
    let mut response = if team {
        serde_json::json!({"synced": counts})
    } else {
        counts
    };
    response["rows"] = serde_json::json!([
        {"entity_type": "tasks", "id": "cas-new", "outcome": "inserted"},
        {"entity_type": "tasks", "id": "cas-old-a", "outcome": "rejected",
         "reason": "duplicate_of_other_project", "existing_canonical_id": "accounting"},
        {"entity_type": "tasks", "id": "cas-old-b", "outcome": "rejected",
         "reason": "duplicate_of_other_project", "existing_canonical_id": "petra-stella-accounting"}
    ]);
    Mock::given(method("POST"))
        .and(path(if team {
            "/api/teams/accounting-team/sync/push"
        } else {
            "/api/sync/push"
        }))
        .respond_with(ResponseTemplate::new(200).set_body_json(response))
        .expect(1)
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"richards-llc-accounting\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let tasks = crate::store::open_task_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["cas-new", "cas-old-a", "cas-old-b"] {
        let mut task = Task::new(id.into(), "Accounting work".into());
        task.origin_project = Some("richards-llc-accounting".into());
        tasks.add(&task).unwrap();
        let payload = serde_json::to_string(&task).unwrap();
        if team {
            queue
                .enqueue_for_team(
                    EntityType::Task,
                    id,
                    SyncOperation::Upsert,
                    Some(&payload),
                    "accounting-team",
                )
                .unwrap();
        } else {
            queue
                .enqueue(EntityType::Task, id, SyncOperation::Upsert, Some(&payload))
                .unwrap();
        }
    }
    let config = CloudSyncerConfig::default();
    let max_retries = config.max_retries;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        config,
        "richards-llc-accounting".into(),
        temp.path(),
    );
    let result = if team {
        syncer.push_team("accounting-team").unwrap()
    } else {
        syncer.push_scoped(PushScope::TasksOnly).unwrap()
    };
    assert_eq!(result.pushed_tasks, 1, "{:?}", result.errors);
    let remaining = queue.list_all(10).unwrap();
    assert_eq!(remaining.len(), 2, "only the duplicates stay parked");
    for (id, owner) in [
        ("cas-old-a", "accounting"),
        ("cas-old-b", "petra-stella-accounting"),
    ] {
        assert!(result.concise_errors().iter().any(|error| {
            error.contains(id) && error.contains(&format!("existing_project={owner}"))
        }));
        let row = remaining.iter().find(|row| row.entity_id == id).unwrap();
        assert_eq!(row.retry_count, max_retries);
        assert_eq!(
            row.last_reason.as_deref(),
            Some("duplicate_of_other_project")
        );
        let visible = row
            .last_error
            .as_deref()
            .unwrap()
            .split("; server response:")
            .next()
            .unwrap();
        assert!(
            visible.contains(&format!("existing_project={owner}")),
            "{visible}"
        );
        assert!(
            visible.contains("cas cloud project --adopt-aliases"),
            "{visible}"
        );
        assert!(visible.contains("retire the local duplicate"), "{visible}");
        assert!(!visible.contains("unrecognized"), "{visible}");
    }
}

#[tokio::test]
async fn duplicate_project_rejection_names_owner_and_remedy_personal() {
    duplicate_project_rejection_scenario(false).await;
}

#[tokio::test]
async fn duplicate_project_rejection_names_owner_and_remedy_team() {
    duplicate_project_rejection_scenario(true).await;
}

#[test]
fn duplicate_project_rejection_without_owner_keeps_legacy_response_compatible() {
    let row: PushRowResult = serde_json::from_value(serde_json::json!({
        "id": "cas-old", "outcome": "rejected", "reason": "duplicate_of_other_project"
    }))
    .unwrap();
    assert_eq!(row.rejection_context(), "duplicate_of_other_project");
    assert!(!row.rejection_is_retryable());
}

/// A cloud build that answers with aggregate counts only must behave exactly as
/// it did before per-row results existed.
#[tokio::test]
async fn responses_without_rows_keep_the_legacy_aggregate_behaviour() {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation, SyncQueue};
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": {"inserted": 1, "updated": 0, "skipped": 1}
        })))
        .mount(&server)
        .await;

    let temp = tempdir().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    for id in ["entry-one", "entry-two"] {
        queue
            .enqueue(
                EntityType::Entry,
                id,
                SyncOperation::Upsert,
                Some(&format!(r#"{{"id":"{id}","origin_project":"p"}}"#)),
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let result = syncer.push_scoped(PushScope::EntriesOnly).unwrap();

    assert!(result.errors.is_empty());
    assert_eq!(result.pushed_entries, 2);
    assert_eq!(
        result.skipped_lww_acked, 1,
        "an aggregate skip is still reported as a kept-newer row"
    );
    assert!(queue.list_all(10).unwrap().is_empty());
    assert!(result.remaining_backlog.rejected_by_reason.is_empty());
}

/// Every reason the deployed cloud can return maps to a distinct, actionable
/// remediation; an unknown reason says so instead of inventing a fix.
#[test]
fn every_push_reason_has_its_own_remediation() {
    for reason in [
        "project_mismatch",
        "project_identity_conflict",
        "duplicate_of_other_project",
        "scope_mismatch",
        "revision_conflict",
        "invalid_json_nul",
        "version_gate",
        "sync_limit_exceeded",
    ] {
        let hint = push_reason_hint(reason);
        assert!(
            !hint.starts_with("unrecognized"),
            "{reason} must name its own repair"
        );
    }
    assert!(push_reason_hint("brand_new_server_reason").starts_with("unrecognized"));
}

#[test]
fn batch_identity_error_recovers_its_structured_reason() {
    for reason in ["project_identity_conflict", "duplicate_of_other_project"] {
        let error = crate::error::CasError::Other(format!(
            "Push failed with status 409: {}",
            serde_json::json!({"error": reason})
        ));
        assert_eq!(push_reason_from_error(&error).as_deref(), Some(reason));
    }
}

// ---------------------------------------------------------------------------
// cas-c32f: revision-based conflict resolution.
//
// The cloud owns a monotonic per-row `revision` and increments it on every
// accepted write, so it is the only trustworthy answer to "which side is
// newer". Comparing it BEFORE `updated_at` is what stops a machine with a
// wrong clock from silently winning or losing a conflict. When either side has
// no revision the timestamp path must behave exactly as it always did.
// ---------------------------------------------------------------------------

fn revision_syncer() -> (tempfile::TempDir, CloudSyncer) {
    use crate::cloud::{CloudConfig, CloudSyncerConfig};

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new(
        queue,
        CloudConfig {
            endpoint: "https://cloud.invalid".to_string(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
    );
    (temp, syncer)
}

#[tokio::test]
async fn a_slow_clock_cannot_lose_a_conflict_it_wins_on_revision() {
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    // Local machine's clock is an hour behind, but it holds the newer server
    // revision. Under pure timestamp LWW the remote row would win and the
    // local edit would be silently discarded.
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-slow-clock",
        now - chrono::Duration::hours(1),
        now,
        Some(9),
        Some(8),
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseLocal);

    let conflicts = syncer.take_conflict_log();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].local_revision, Some(9));
    assert_eq!(conflicts[0].remote_revision, Some(8));
    assert!(conflicts[0].decided_by_revision());
    assert_eq!(conflicts[0].strategy_label(), "revision");
}

#[tokio::test]
async fn a_fast_clock_cannot_win_a_conflict_it_loses_on_revision() {
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    // The mirror image: the local clock runs an hour ahead, but the remote row
    // carries the newer revision and must win anyway.
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-fast-clock",
        now + chrono::Duration::hours(1),
        now,
        Some(3),
        Some(4),
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseRemote);
    assert!(syncer.take_conflict_log()[0].decided_by_revision());
}

#[tokio::test]
async fn revision_ten_beats_revision_nine() {
    // Guards the wire format: `revision` arrives as a decimal STRING, so a
    // lexicographic comparison would rank "9" above "10" and invert every
    // conflict from a row's tenth edit onward.
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-ten",
        now,
        now - chrono::Duration::minutes(1),
        crate::cloud::parse_wire_revision(Some(&serde_json::json!("9"))),
        crate::cloud::parse_wire_revision(Some(&serde_json::json!("10"))),
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseRemote);
}

#[tokio::test]
async fn equal_revisions_fall_through_to_the_timestamp_comparison() {
    // Equal revisions mean both sides descend from the same server state, so
    // an unpushed local edit must still be recognisable by its timestamp.
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    let action = syncer.resolve_conflict_with_revisions(
        "task",
        "cas-c32f-equal",
        now,
        now - chrono::Duration::minutes(5),
        Some(4),
        Some(4),
        ConflictResolution::KeepRecent,
    );
    assert_eq!(action, ConflictAction::UseLocal);
    let conflict = &syncer.take_conflict_log()[0];
    assert!(!conflict.decided_by_revision());
    assert_eq!(conflict.strategy_label(), "timestamp_lww");
}

#[tokio::test]
async fn a_missing_revision_on_either_side_keeps_the_timestamp_path_unchanged() {
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    let older = now - chrono::Duration::hours(1);

    // Backward compatibility: a row this client has never pulled, or a cloud
    // build that does not send revisions, must resolve exactly as before —
    // including when the side WITHOUT a revision is the one that wins.
    for (local_revision, remote_revision) in [(None, None), (Some(9), None), (None, Some(9))] {
        assert_eq!(
            syncer.resolve_conflict_with_revisions(
                "task",
                "cas-c32f-compat",
                older,
                now,
                local_revision,
                remote_revision,
                ConflictResolution::KeepRecent,
            ),
            ConflictAction::UseRemote,
            "newer remote timestamp must win when revisions are incomplete"
        );
        assert_eq!(
            syncer.resolve_conflict_with_revisions(
                "task",
                "cas-c32f-compat",
                now,
                older,
                local_revision,
                remote_revision,
                ConflictResolution::KeepRecent,
            ),
            ConflictAction::UseLocal,
            "newer local timestamp must win when revisions are incomplete"
        );
        assert_eq!(
            syncer.resolve_conflict_with_revisions(
                "task",
                "cas-c32f-compat",
                now,
                now,
                local_revision,
                remote_revision,
                ConflictResolution::KeepRecent,
            ),
            ConflictAction::Skip,
            "identical timestamps must still skip the write"
        );
    }
}

#[tokio::test]
async fn an_explicit_operator_strategy_outranks_the_revisions() {
    // RemoteWins/LocalWins are deliberate operator choices, not a guess about
    // which row is newer, so revisions must not override them.
    let (_temp, syncer) = revision_syncer();
    let now = chrono::Utc::now();
    assert_eq!(
        syncer.resolve_conflict_with_revisions(
            "task",
            "cas-c32f-operator",
            now,
            now,
            Some(99),
            Some(1),
            ConflictResolution::RemoteWins,
        ),
        ConflictAction::UseRemote
    );
    assert_eq!(
        syncer.resolve_conflict_with_revisions(
            "task",
            "cas-c32f-operator",
            now,
            now,
            Some(1),
            Some(99),
            ConflictResolution::LocalWins,
        ),
        ConflictAction::UseLocal
    );
    for conflict in syncer.take_conflict_log() {
        assert!(!conflict.decided_by_revision());
    }
}

#[tokio::test]
async fn the_revision_ledger_is_monotonic_and_scoped_per_entity_type() {
    use crate::cloud::EntityType;

    let (_temp, syncer) = revision_syncer();
    let queue = syncer.queue();
    queue
        .record_revision(EntityType::Task, "cas-c32f-led", 5)
        .unwrap();
    // A replayed older envelope must not roll the ledger backwards: the base
    // revision we send later is what decides whether our push is accepted.
    queue
        .record_revision(EntityType::Task, "cas-c32f-led", 3)
        .unwrap();
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-led").unwrap(),
        Some(5)
    );
    queue
        .record_revision(EntityType::Task, "cas-c32f-led", 6)
        .unwrap();
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-led").unwrap(),
        Some(6)
    );

    // The same id under another entity type is an independent row.
    assert_eq!(
        queue.revision(EntityType::Entry, "cas-c32f-led").unwrap(),
        None
    );
    queue
        .record_revision(EntityType::Entry, "cas-c32f-led", 2)
        .unwrap();
    assert_eq!(
        queue.revision(EntityType::Entry, "cas-c32f-led").unwrap(),
        Some(2)
    );
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-led").unwrap(),
        Some(6)
    );


}

// --- cas-c32f milestone 2: the base revision on the wire, and the receipts ---

fn decode_push_body(request: &wiremock::Request) -> serde_json::Value {
    use flate2::read::GzDecoder;
    use std::io::Read;

    let mut decoder = GzDecoder::new(request.body.as_slice());
    let mut decoded = Vec::new();
    if decoder.read_to_end(&mut decoded).is_ok() {
        if let Ok(value) = serde_json::from_slice(&decoded) {
            return value;
        }
    }
    serde_json::from_slice(&request.body).unwrap_or(serde_json::Value::Null)
}

#[test]
fn accepted_revisions_are_read_from_either_envelope() {
    let detail = serde_json::json!({"accepted":{"cas-ok":{"revision":"6","canonical_id":"cas-src"}}});
    for body in [serde_json::json!({"tasks":detail}), serde_json::json!({"synced":{"tasks":detail}})] {
        let response: PushResponse = serde_json::from_value(body).unwrap();
        assert_eq!(response.accepted_revisions_for("tasks").get("cas-ok"), Some(&6));
    }
}

#[test]
fn a_stale_base_waits_for_reconciliation_rather_than_retrying() {
    // A stale base requires a real pull and payload reconciliation before retry.
    // The shared queue/advice policy must agree on this prerequisite.
    let conflict = PushRowResult {
        id: "cas-stale".to_string(),
        outcome: PushRowOutcome::Rejected,
        reason: Some("revision_conflict".to_string()),
        existing_canonical_id: None,
    };
    assert!(!conflict.rejection_is_retryable());
    // An unknown reason still parks — losing a diagnostic row is worse.
    let unknown = PushRowResult {
        id: "cas-unknown".to_string(),
        outcome: PushRowOutcome::Rejected,
        reason: Some("something_new".to_string()),
        existing_canonical_id: None,
    };
    assert!(!unknown.rejection_is_retryable());
}

#[tokio::test]
async fn push_declares_the_stored_base_revision_and_omits_it_when_unknown() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {
                "inserted": 0, "updated": 2, "skipped": 0,
                "accepted": {
                    "cas-c32f-known": {"revision": "8", "canonical_id": "p"},
                    "cas-c32f-new": {"revision": "1", "canonical_id": "p"}
                }
            },
            "rows": [
                {"entity_type": "tasks", "id": "cas-c32f-known", "outcome": "updated"},
                {"entity_type": "tasks", "id": "cas-c32f-new", "outcome": "inserted"}
            ]
        })))
        .mount(&server)
        .await;

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    // One row whose revision we have observed, one we have never pulled.
    queue
        .record_revision(EntityType::Task, "cas-c32f-known", 7)
        .unwrap();
    for id in ["cas-c32f-known", "cas-c32f-new"] {
        queue
            .enqueue(
                EntityType::Task,
                id,
                crate::cloud::SyncOperation::Upsert,
                Some(&serde_json::json!({"id": id, "title": "t"}).to_string()),
            )
            .unwrap();
    }

    let _rules = crate::store::open_rule_store_local(temp.path()).unwrap();
    let rule_payload = serde_json::json!({"id":"rule-unguarded","origin_project":"p"});
    queue.record_revision(EntityType::Rule, "rule-unguarded", 7).unwrap();
    queue.enqueue(EntityType::Rule, "rule-unguarded", crate::cloud::SyncOperation::Upsert,
        Some(&rule_payload.to_string())).unwrap();
    Mock::given(method("POST")).and(path("/api/sync/push"))
        .and(|request: &wiremock::Request| decode_push_body(request).get("rules").is_some())
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "rules":{"inserted":1,"updated":0,"skipped":0},
            "rows":[{"entity_type":"rules","id":"rule-unguarded","outcome":"inserted"}]
        }))).with_priority(1).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    tokio::task::spawn_blocking(move || syncer.push())
        .await
        .unwrap()
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let body: serde_json::Value = requests
        .iter()
        .find_map(|request| {
            let decoded = decode_push_body(request);
            decoded
                .get("tasks")
                .is_some_and(|tasks| !tasks.as_array().unwrap_or(&vec![]).is_empty())
                .then_some(decoded)
        })
        .expect("a task push must have been sent");
    let tasks = body["tasks"].as_array().unwrap();
    let known = tasks
        .iter()
        .find(|task| task["id"] == "cas-c32f-known")
        .unwrap();
    let fresh = tasks
        .iter()
        .find(|task| task["id"] == "cas-c32f-new")
        .unwrap();
    // Known row declares its base as a decimal STRING; unknown row omits the
    // key entirely, which is what selects the server's timestamp path. A
    // placeholder would be dropped by the server as an unparseable revision.
    assert_eq!(known["revision"], serde_json::json!("7"));
    assert!(
        fresh.get("revision").is_none(),
        "a row with no observed revision must omit the key, not send a placeholder"
    );

    let rule = requests.iter().map(decode_push_body)
        .find_map(|body| body.get("rules").and_then(serde_json::Value::as_array)
            .and_then(|rows| rows.first()).cloned()).expect("rule reached the push endpoint");
    assert_eq!(rule, rule_payload);

    // The echoed revisions are stored, so the next push declares a base the
    // server will accept without a re-pull first.
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-known").unwrap(),
        Some(8)
    );
    assert_eq!(
        queue.revision(EntityType::Task, "cas-c32f-new").unwrap(),
        Some(1)
    );
}

#[tokio::test]
async fn a_rejected_stale_base_remains_guarded_until_reconciliation() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {
                "inserted": 0, "updated": 0, "skipped": 1,
                "rejected": [{
                    "id": "cas-c32f-lost", "reason": "revision_conflict",
                    "existing_canonical_id": "p", "current_revision": "12"
                }]
            },
            "rows": [{
                "entity_type": "tasks", "id": "cas-c32f-lost",
                "outcome": "rejected", "reason": "revision_conflict"
            }]
        })))
        .mount(&server)
        .await;

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .record_revision(EntityType::Task, "cas-c32f-lost", 4)
        .unwrap();
    queue
        .enqueue(
            EntityType::Task,
            "cas-c32f-lost",
            crate::cloud::SyncOperation::Upsert,
            Some(&serde_json::json!({"id": "cas-c32f-lost", "title": "t"}).to_string()),
        )
        .unwrap();

    let syncer = CloudSyncer::new_for_project(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".to_string(),
        temp.path(),
    );
    let _ = tokio::task::spawn_blocking(move || syncer.push())
        .await
        .unwrap();

    // A rejected write cannot authorize timestamp LWW or a fabricated base.
    assert_eq!(queue.revision(EntityType::Task, "cas-c32f-lost").unwrap(), Some(4));
    assert!(queue.pending(10, 5).unwrap().is_empty());
    let parked = queue.pending(10, i32::MAX).unwrap();
    assert_eq!(parked.len(), 1);
    assert_eq!(parked[0].last_reason.as_deref(), Some("revision_conflict"));

}

/// The comparison has to fire on a REAL pull, not only through the unit-level
/// API: the revision travels on the raw wire row while the decision is taken
/// deep inside a typed upsert helper. This drives a whole team pull to prove
/// the two ends are actually connected.
#[tokio::test]
async fn a_real_pull_lets_a_higher_local_revision_beat_a_newer_remote_timestamp() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let project_id = "revision-pull-project";
    let team_id = "team-cas-c32f";
    let now = chrono::Utc::now();

    // The cloud row is an hour NEWER by the clock but a revision BEHIND: this
    // is the skewed-clock case, and the local row must survive it.
    let mut remote = Task::new("cas-c32f-pull".to_string(), "remote title".to_string());
    remote.updated_at = now + chrono::Duration::hours(1);
    remote.origin_project = Some(project_id.to_string());
    let mut wire = serde_json::to_value(&remote).unwrap();
    wire["project_id"] = serde_json::json!(project_id);
    wire["revision"] = serde_json::json!("4");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/api/teams/{team_id}/sync/pull")))
        .and(query_param("project_id", project_id))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [wire], "rules": [], "skills": [],
            "task_dependencies": [],
            "pulled_at": "2026-09-03T22:00:00Z",
            "team_id": team_id,
            "status": "ok",
        })))
        .mount(&server)
        .await;

    let temp = tempfile::TempDir::new().unwrap();
    // Pin the scratch root: the ephemeral-project guard refuses an unpinned
    // root under the temp directory, and a TempDir is exactly that.
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();

    let mut local = Task::new("cas-c32f-pull".to_string(), "local title".to_string());
    local.updated_at = now;
    local.origin_project = Some(project_id.to_string());
    task_store.add(&local).unwrap();
    // This machine holds revision 7; the incoming row is revision 4.
    queue
        .record_revision(EntityType::Task, "cas-c32f-pull", 7)
        .unwrap();
    // A pending local change makes the discarded-row journal fire.
    queue
        .enqueue(
            EntityType::Task,
            "cas-c32f-pull",
            SyncOperation::Upsert,
            Some("{}"),
        )
        .unwrap();

    let syncer = CloudSyncer::new(
        Arc::clone(&queue),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".to_string()),
            ..Default::default()
        },
        CloudSyncerConfig {
            // "keep whichever is newer" is the question revisions arbitrate.
            // The default team strategy is RemoteWins, a deliberate operator
            // choice that revisions must NOT override.
            team_conflict_resolution: ConflictResolution::KeepRecent,
            ..CloudSyncerConfig::default()
        },
    );
    syncer
        .pull_team(
            team_id,
            project_id,
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
        )
        .unwrap();

    assert_eq!(
        task_store.get("cas-c32f-pull").unwrap().title,
        "local title",
        "a newer remote TIMESTAMP must not overwrite a higher local REVISION"
    );
}

/// The Sep 29 repair queued an old edge whose unchanged endpoints had never
/// reached the team. Sorting the queue cannot publish rows that are absent.
#[tokio::test]
async fn cas_fd42_healing_stages_missing_historical_endpoint_tasks() {
    use crate::types::{Dependency, DependencyType};
    let project = "fd42-project";
    let mut child = Task::new("fd42-child".into(), "old child".into());
    child.status = TaskStatus::Closed;
    let mut parent = Task::new("fd42-parent".into(), "old parent".into());
    parent.status = TaskStatus::Closed;
    let edge = Dependency::new(
        child.id.clone(),
        parent.id.clone(),
        DependencyType::ParentChild,
    );
    let (_temp, result, _tasks, queue) = pull_team_task_and_dependency_fixtures(
        project,
        Vec::new(),
        vec![child, parent],
        vec![edge],
        Vec::new(),
    )
    .await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    let pending = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    let task_ids: std::collections::BTreeSet<_> = pending
        .iter()
        .filter(|row| row.entity_type == crate::cloud::EntityType::Task)
        .map(|row| row.entity_id.as_str())
        .collect();
    assert_eq!(
        task_ids,
        std::collections::BTreeSet::from(["fd42-child", "fd42-parent"]),
        "unchanged historical endpoints must be staged ahead of the healed edge"
    );
    assert_eq!(
        pending
            .iter()
            .filter(|row| row.entity_type == crate::cloud::EntityType::TaskDependency)
            .count(),
        1
    );
}

#[tokio::test]
async fn cas_fd42_team_push_names_origin_null_memory_park() {
    use crate::cloud::{CloudConfig, CloudSyncerConfig, EntityType, SyncOperation};
    use cas_store::{SqliteStore, Store};
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"fd42-project\"\n",
    )
    .unwrap();
    let store = SqliteStore::open(temp.path()).unwrap();
    store.init().unwrap();
    let entry = crate::types::Entry::new("fd42-legacy-memory".into(), "legacy local memory".into());
    store.add(&entry).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue_for_team(
            EntityType::Entry,
            &entry.id,
            SyncOperation::Upsert,
            Some(&serde_json::to_string(&entry).unwrap()),
            "fd42-team",
        )
        .unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "fd42-project".into(),
        temp.path(),
    );
    syncer.push_team("fd42-team").unwrap();
    let row = queue.list_all(10).unwrap().pop().unwrap();
    assert_eq!(row.last_outcome.as_deref(), Some("parked"));
    assert_eq!(row.last_reason.as_deref(), Some("unattributed_origin"));
    assert_eq!(
        store.get(&entry.id).unwrap().origin_project,
        None,
        "the pushing project must never invent legacy provenance"
    );
    // The original three rows are already terminal, so no pending iteration
    // runs. Their old client-only diagnostic still gets a named safety park.
    queue.record_row_outcome(row.id, "", None).unwrap();
    queue
        .park_failed(row.id, "row has no attributable origin_project", 5)
        .unwrap();
    syncer.push_team("fd42-team").unwrap();
    assert_eq!(
        queue
            .intentional_park_counts(Some("fd42-team"), 5)
            .unwrap()
            .get("unattributed_origin"),
        Some(&1)
    );
    assert_eq!(queue.failed_count_for_team("fd42-team", 5).unwrap(), 0);
}

#[tokio::test]
async fn cas_fd42_existing_remote_endpoints_are_not_republished() {
    use crate::types::{Dependency, DependencyType};
    let project = "fd42-project";
    let remote = vec![
        team_task_fixture(
            "fd42-child",
            TaskStatus::Closed,
            project,
            project,
            chrono::Utc::now(),
        ),
        team_task_fixture(
            "fd42-parent",
            TaskStatus::Closed,
            project,
            project,
            chrono::Utc::now(),
        ),
    ];
    let locals = vec![
        Task::new("fd42-child".into(), "child".into()),
        Task::new("fd42-parent".into(), "parent".into()),
    ];
    let edge = Dependency::new(
        "fd42-child".into(),
        "fd42-parent".into(),
        DependencyType::ParentChild,
    );
    let (_temp, result, _tasks, queue) =
        pull_team_task_and_dependency_fixtures(project, remote, locals, vec![edge], Vec::new())
            .await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    let rows = queue.pending_for_team("team-cas-2125", 10, 5).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].entity_type,
        crate::cloud::EntityType::TaskDependency
    );
}

/// Full and watermarked pulls use separate inventory requests. Seed the exact
/// terminal orphan shape, including a recent reconcile watermark.
async fn fd42_repair_fixture(
    incremental: bool,
    inventory: serde_json::Value,
    delete_parent: bool,
) -> (
    tempfile::TempDir,
    Arc<SyncQueue>,
    SyncResult,
    CloudSyncer,
    wiremock::MockServer,
) {
    use crate::cloud::{CloudConfig, CloudSyncerConfig, EntityType, SyncOperation};
    use crate::store::{
        open_rule_store_local, open_skill_store_local, open_store_local, open_task_store_local,
    };
    use crate::types::{Dependency, DependencyType};
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id=\"fd42-project\"\n",
    )
    .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let tasks = open_task_store_local(temp.path()).unwrap();
    for id in ["fd42-child", "fd42-parent"] {
        let mut task = Task::new(id.into(), id.into());
        task.origin_project = Some("fd42-project".into());
        task.status = TaskStatus::Closed;
        tasks.add(&task).unwrap();
    }
    let edge = Dependency::new(
        "fd42-child".into(),
        "fd42-parent".into(),
        DependencyType::ParentChild,
    );
    tasks.add_dependency(&edge).unwrap();
    let payload=serde_json::to_string(&serde_json::json!({"from_id":edge.from_id,"to_id":edge.to_id,"dep_type":"parent-child","created_at":edge.created_at,"origin_project":"fd42-project"})).unwrap();
    queue
        .enqueue_for_team(
            EntityType::TaskDependency,
            "fd42-child:fd42-parent:parent-child",
            SyncOperation::Upsert,
            Some(&payload),
            "fd42-team",
        )
        .unwrap();
    let row = queue.list_all(10).unwrap().pop().unwrap();
    queue
        .record_row_outcome(row.id, "rejected", Some("orphan_dependency"))
        .unwrap();
    queue.park_failed(row.id, "orphan_dependency", 5).unwrap();
    if delete_parent {
        queue
            .enqueue_for_team(
                EntityType::Task,
                "fd42-parent",
                SyncOperation::Delete,
                None,
                "fd42-team",
            )
            .unwrap();
    }
    if incremental {
        queue
            .set_metadata(
                "last_team_pull_at_fd42-team_fd42-project",
                "2026-09-30T00:00:00Z",
            )
            .unwrap();
        queue
            .set_metadata(
                "last_dependency_reconcile_at_fd42-team_fd42-project",
                &chrono::Utc::now().to_rfc3339(),
            )
            .unwrap();
    }
    let envelope = if incremental {
        serde_json::json!({"tasks":[],"task_dependencies":[]})
    } else {
        let mut value = inventory.clone();
        value["task_dependencies"] = serde_json::json!([]);
        value
    };
    Mock::given(method("GET"))
        .and(path("/api/teams/fd42-team/sync/pull"))
        .and(query_param_is_missing("types"))
        .respond_with(ResponseTemplate::new(200).set_body_json(envelope))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/teams/fd42-team/sync/pull"))
        .and(query_param("types", "task_dependencies"))
        .and(query_param_is_missing("since"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"task_dependencies":[]})),
        )
        .expect(if incremental { 1 } else { 0 })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/teams/fd42-team/sync/pull"))
        .and(query_param("types", "tasks"))
        .and(query_param_is_missing("since"))
        .respond_with(ResponseTemplate::new(200).set_body_json(inventory))
        .expect(if incremental { 1 } else { 0 })
        .mount(&server)
        .await;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "fd42-project".into(),
        temp.path(),
    );
    let result = syncer
        .pull_team(
            "fd42-team",
            "fd42-project",
            store.as_ref(),
            tasks.as_ref(),
            open_rule_store_local(temp.path()).unwrap().as_ref(),
            open_skill_store_local(temp.path()).unwrap().as_ref(),
        )
        .unwrap();
    (temp, queue, result, syncer, server)
}

#[tokio::test]
async fn cas_fd42_watermarked_pull_repairs_terminal_orphan_backlog() {
    let (_temp, queue, result, _syncer, _server) =
        fd42_repair_fixture(true, serde_json::json!({"tasks":[]}), false).await;
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.healed_task_dependencies_to_cloud, 1);
    let rows = queue.pending_for_team("fd42-team", 10, 5).unwrap();
    assert_eq!(rows.len(), 3);
    let edge = rows
        .iter()
        .find(|row| row.entity_type == crate::cloud::EntityType::TaskDependency)
        .unwrap();
    assert_eq!(edge.retry_count, 0);
    assert_eq!(edge.last_reason, None);
}

#[tokio::test]
async fn cas_fd42_incomplete_task_inventory_cannot_resurrect_endpoints() {
    let (_temp, queue, result, _syncer, _server) =
        fd42_repair_fixture(true, serde_json::json!({"status":"ok"}), false).await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("missing tasks inventory"))
    );
    assert!(
        queue
            .pending_for_team("fd42-team", 10, 5)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        queue.list_all(10).unwrap()[0].last_reason.as_deref(),
        Some("orphan_dependency")
    );
}

#[tokio::test]
async fn cas_fd42_pending_endpoint_delete_keeps_edge_intentionally_parked() {
    let (_temp, queue, result, _syncer, _server) =
        fd42_repair_fixture(false, serde_json::json!({"tasks":[]}), true).await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    let rows = queue.list_all(10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        queue
            .intentional_park_counts(Some("fd42-team"), 5)
            .unwrap()
            .get("dependency_endpoint_deleted"),
        Some(&1)
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.entity_type == crate::cloud::EntityType::Task)
            .count(),
        1
    );
}

#[tokio::test]
async fn cas_fd42_remote_task_tombstone_keeps_edge_intentionally_parked() {
    let (_temp,queue,result,_syncer,_server)=fd42_repair_fixture(true,serde_json::json!({"tasks":[{"id":"fd42-parent","project_id":"fd42-project","deleted":true}]}),false).await;
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        queue
            .pending_for_team("fd42-team", 10, 5)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        queue
            .intentional_park_counts(Some("fd42-team"), 5)
            .unwrap()
            .get("dependency_endpoint_deleted"),
        Some(&1)
    );
}

#[tokio::test]
async fn cas_fd42_failed_task_push_withholds_dependent_edge() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let (_temp, queue, _result, syncer, server) =
        fd42_repair_fixture(false, serde_json::json!({"tasks":[]}), false).await;
    Mock::given(method("POST")).and(path("/api/teams/fd42-team/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"tasks":{"inserted":1,"updated":0,"skipped":1}},"rows":[
            {"entity_type":"tasks","id":"fd42-child","outcome":"rejected","reason":"scope_mismatch"},
            {"entity_type":"tasks","id":"fd42-parent","outcome":"inserted"}]})))
        .expect(1).mount(&server).await;
    let result = syncer.push_team("fd42-team").unwrap();
    assert_eq!(result.pushed_task_dependencies, 0);
    assert!(
        result
            .errors
            .iter()
            .any(|error| error.contains("scope_mismatch"))
    );
    let edge = queue
        .list_all(10)
        .unwrap()
        .into_iter()
        .find(|row| row.entity_type == crate::cloud::EntityType::TaskDependency)
        .unwrap();
    // cas-9b5d: a terminally parked endpoint withholds the edge by parking
    // it with a named reason, not by leaving it pending forever where it
    // could fill a push batch. Retrying scope_mismatch releases both.
    assert_eq!(edge.retry_count, 5);
    assert_eq!(
        edge.last_reason.as_deref(),
        Some("dependency_endpoint_unavailable")
    );
    let error = edge.last_error.unwrap();
    assert!(error.contains("fd42-child"), "{error}");
    assert!(error.contains("scope_mismatch"), "{error}");
}

#[tokio::test]
async fn cas_fd42_repaired_backlog_pushes_tasks_before_dependency() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};
    let (_temp, queue, _result, syncer, server) =
        fd42_repair_fixture(false, serde_json::json!({"tasks":[]}), false).await;
    Mock::given(method("POST")).and(path("/api/teams/fd42-team/sync/push"))
        .respond_with(|request:&wiremock::Request| {
            let body=decode_push_body(request);
            if body.get("tasks").is_some() {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"tasks":{"inserted":2,"updated":0,"skipped":0}}}))
            } else {
                assert!(body.get("task_dependencies").is_some(),"{body}");
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"task_dependencies":{"inserted":1,"updated":0,"skipped":0}}}))
            }
        }).expect(2).mount(&server).await;
    let result = syncer.push_team("fd42-team").unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 2);
    assert_eq!(result.pushed_task_dependencies, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
    let requests = server.received_requests().await.unwrap();
    let writes = requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .collect::<Vec<_>>();
    assert!(decode_push_body(writes[0]).get("tasks").is_some());
    assert!(
        decode_push_body(writes[1])
            .get("task_dependencies")
            .is_some()
    );
}

/// cas-9b5d fixture: a pinned personal store whose push replies acknowledge
/// every task and dependency it receives, with a deliberately small batch so
/// the prowl head-of-line shape (one full batch of waiting edges) is cheap.
async fn cas_9b5d_personal_fixture(
    batch_size: usize,
) -> (
    tempfile::TempDir,
    Arc<SyncQueue>,
    CloudSyncer,
    wiremock::MockServer,
) {
    use crate::cloud::CloudConfig;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(|request: &wiremock::Request| {
            let body = decode_push_body(request);
            let mut reply = serde_json::Map::new();
            for key in ["tasks", "task_dependencies"] {
                if let Some(rows) = body.get(key).and_then(|rows| rows.as_array()) {
                    reply.insert(
                        key.to_string(),
                        serde_json::json!({"inserted": rows.len(), "updated": 0, "skipped": 0}),
                    );
                }
            }
            ResponseTemplate::new(200).set_body_json(serde_json::Value::Object(reply))
        })
        .mount(&server)
        .await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    crate::store::open_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig {
            batch_size,
            ..Default::default()
        },
        "p".into(),
        temp.path(),
    );
    (temp, queue, syncer, server)
}

fn cas_9b5d_enqueue_task(queue: &SyncQueue, id: &str) {
    use crate::cloud::{EntityType, SyncOperation};
    queue
        .enqueue(
            EntityType::Task,
            id,
            SyncOperation::Upsert,
            Some(&format!(r#"{{"id":"{id}","title":"{id}","origin_project":"p"}}"#)),
        )
        .unwrap();
}

fn cas_9b5d_enqueue_edge(queue: &SyncQueue, from: &str, to: &str) {
    use crate::cloud::{EntityType, SyncOperation};
    queue
        .enqueue(
            EntityType::TaskDependency,
            &format!("{from}:{to}:blocks"),
            SyncOperation::Upsert,
            Some(&format!(
                r#"{{"from_id":"{from}","to_id":"{to}","dep_type":"blocks","origin_project":"p"}}"#
            )),
        )
        .unwrap();
}

/// cas-9b5d (prowl gabber-studio): the endpoint tasks were rejected as
/// team_owned_project and parked, and the oldest pending batch was made of
/// edges waiting on them. The edges waited forever, every round pushed
/// nothing, and the push stopped "after making no progress" on every daemon
/// tick, so the thousands of rows behind them were never sent.
#[tokio::test]
async fn cas_9b5d_parked_endpoints_do_not_wedge_the_personal_push() {
    let (_temp, queue, syncer, server) = cas_9b5d_personal_fixture(2).await;
    let max_retries = CloudSyncerConfig::default().max_retries;
    for id in ["parked-a", "parked-b"] {
        cas_9b5d_enqueue_task(&queue, id);
        let row = queue
            .list_all(10)
            .unwrap()
            .into_iter()
            .find(|row| row.entity_id == id)
            .unwrap();
        queue
            .record_row_outcome(row.id, "rejected", Some("team_owned_project"))
            .unwrap();
        queue
            .park_failed(
                row.id,
                "cloud rejected tasks: reason=team_owned_project",
                max_retries,
            )
            .unwrap();
    }
    cas_9b5d_enqueue_edge(&queue, "parked-a", "parked-b");
    cas_9b5d_enqueue_edge(&queue, "parked-b", "parked-a");
    cas_9b5d_enqueue_task(&queue, "live-task");

    let result = syncer.push().unwrap();

    assert!(
        !result
            .errors
            .iter()
            .any(|error| error.contains("no progress")),
        "{:?}",
        result.errors
    );
    assert_eq!(result.pushed_tasks, 1, "the row behind the edges is sent");
    assert_eq!(result.pushed_task_dependencies, 0, "edges stay withheld");
    let rows = queue.list_all(10).unwrap();
    assert!(rows.iter().all(|row| row.entity_id != "live-task"));
    let edges: Vec<_> = rows
        .iter()
        .filter(|row| row.entity_type == crate::cloud::EntityType::TaskDependency)
        .collect();
    assert_eq!(edges.len(), 2);
    for edge in edges {
        assert_eq!(edge.retry_count, max_retries, "edge leaves the pending queue");
        assert_eq!(
            edge.last_reason.as_deref(),
            Some("dependency_endpoint_unavailable")
        );
        let error = edge.last_error.as_deref().unwrap();
        assert!(error.contains("team_owned_project"), "{error}");
    }
    assert_eq!(
        queue
            .intentional_park_counts(None, max_retries)
            .unwrap()
            .get("dependency_endpoint_unavailable"),
        Some(&2)
    );
    let posts = server.received_requests().await.unwrap();
    assert!(posts.iter().all(|request| {
        decode_push_body(request)
            .get("task_dependencies")
            .is_none()
    }));
}

/// cas-9b5d: edges older than their still-pending endpoint tasks must not
/// fill the FIFO batch either, or the endpoints are never reached.
#[tokio::test]
async fn cas_9b5d_edges_ahead_of_pending_endpoints_do_not_fill_the_batch() {
    let (_temp, queue, syncer, server) = cas_9b5d_personal_fixture(2).await;
    cas_9b5d_enqueue_edge(&queue, "late-a", "late-b");
    cas_9b5d_enqueue_edge(&queue, "late-b", "late-a");
    cas_9b5d_enqueue_task(&queue, "late-a");
    cas_9b5d_enqueue_task(&queue, "late-b");

    let result = syncer.push().unwrap();

    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 2);
    assert_eq!(result.pushed_task_dependencies, 2);
    assert!(queue.list_all(10).unwrap().is_empty());
    let posts = server.received_requests().await.unwrap();
    let first = decode_push_body(&posts[0]);
    assert!(first.get("tasks").is_some(), "{first}");
    assert!(first.get("task_dependencies").is_none(), "{first}");
}

/// cas-9b5d: one automatic daemon sync (`sync_with_sessions`) against a mock
/// cloud, for a store that is personal, team-linked, or team-only. Returns the
/// requests per endpoint, the queue and the sync result.
async fn cas_9b5d_daemon_sync(
    team_id: Option<&str>,
    team_only: bool,
) -> (
    std::collections::BTreeMap<&'static str, usize>,
    tempfile::TempDir,
    Arc<SyncQueue>,
    SyncResult,
) {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/sync/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": {"inserted": 1, "updated": 0, "skipped": 0}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(super::pull::PULL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [],
            "pulled_at": "2026-10-16T12:00:00Z",
        })))
        .mount(&server)
        .await;
    if let Some(team_id) = team_id {
        Mock::given(method("GET"))
            .and(path(format!("/api/teams/{team_id}/sync/pull")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "entries": [], "tasks": [], "rules": [], "skills": [],
                "task_dependencies": [],
                "pulled_at": "2026-10-16T12:00:00Z",
                "team_id": team_id,
                "status": "ok",
            })))
            .mount(&server)
            .await;
    }

    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let store = open_store_local(temp.path()).unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    let rule_store = open_rule_store_local(temp.path()).unwrap();
    let skill_store = open_skill_store_local(temp.path()).unwrap();
    let spec_store = open_spec_store(temp.path()).unwrap();
    let event_store = open_event_store(temp.path()).unwrap();
    let prompt_store = open_prompt_store(temp.path()).unwrap();
    let file_change_store = open_file_change_store(temp.path()).unwrap();
    let commit_link_store = open_commit_link_store(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    queue
        .enqueue(
            EntityType::Task,
            "personal-row",
            SyncOperation::Upsert,
            Some(r#"{"id":"personal-row","title":"personal-row","origin_project":"p"}"#),
        )
        .unwrap();
    // petra-stella-cloud's frozen personal watermark (cas-59d9 preflight).
    queue
        .set_metadata("last_pull_at", "2026-10-02T14:27:08.386Z")
        .unwrap();
    if let Some(team_id) = team_id {
        // gabber-studio's stuck team watermark (cas-59d9 preflight).
        queue
            .set_metadata(
                &format!("last_team_pull_at_{team_id}_p"),
                "2026-10-15T21:52:10.801Z",
            )
            .unwrap();
    }

    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            team_id: team_id.map(str::to_string),
            team_only,
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer
        .sync_with_sessions(
            store.as_ref(),
            task_store.as_ref(),
            rule_store.as_ref(),
            skill_store.as_ref(),
            spec_store.as_ref(),
            event_store.as_ref(),
            prompt_store.as_ref(),
            file_change_store.as_ref(),
            commit_link_store.as_ref(),
            &[],
        )
        .unwrap();

    let mut calls = std::collections::BTreeMap::new();
    for request in server.received_requests().await.unwrap() {
        let key = match (request.method.as_str(), request.url.path()) {
            ("POST", "/api/sync/push") => "personal_push",
            ("GET", super::pull::PULL_PATH) => "personal_pull",
            ("GET", p) if p.ends_with("/sync/pull") => "team_pull",
            ("POST", p) if p.ends_with("/sync/push") => "team_push",
            _ => "other",
        };
        *calls.entry(key).or_default() += 1;
    }
    (calls, temp, queue, result)
}

/// cas-9b5d: prowl's team-linked stores (team_id set, team_only off) pushed
/// personal rows the cloud refused as team_owned_project every daemon tick,
/// and never pulled team scope, so gabber-studio's team watermark stayed at
/// a manual sync from the day before. The daemon must follow cas-421e: team
/// scope only, personal rows left queued and untouched.
#[tokio::test]
async fn cas_9b5d_team_linked_daemon_sync_uses_team_scope_only() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(Some("team-1"), false).await;

    assert_eq!(calls.get("personal_push"), None, "{calls:?}");
    assert_eq!(calls.get("personal_pull"), None, "{calls:?}");
    assert!(calls.get("team_pull").is_some_and(|n| *n >= 1), "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        queue
            .get_metadata("last_team_pull_at_team-1_p")
            .unwrap()
            .as_deref(),
        Some("2026-10-16T12:00:00Z"),
        "the team watermark advances"
    );
    assert_eq!(
        queue.get_metadata("last_pull_at").unwrap().as_deref(),
        Some("2026-10-02T14:27:08.386Z"),
        "the personal watermark is untouched"
    );
    let rows = queue.list_all(10).unwrap();
    assert_eq!(rows.len(), 1, "the personal row stays queued");
    assert_eq!(rows[0].entity_id, "personal-row");
    assert_eq!(rows[0].team_id.as_deref().unwrap_or(""), "");
    assert_eq!(rows[0].retry_count, 0);
    assert_eq!(rows[0].last_error, None);
}

/// cas-9b5d control: team-only stores already synced in team scope.
#[tokio::test]
async fn cas_9b5d_team_only_daemon_sync_stays_team_scoped() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(Some("team-1"), true).await;

    assert_eq!(calls.get("personal_push"), None, "{calls:?}");
    assert_eq!(calls.get("personal_pull"), None, "{calls:?}");
    assert!(calls.get("team_pull").is_some_and(|n| *n >= 1), "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        queue.personal_row_count().unwrap(),
        1,
        "team-only routing cannot erase unacknowledged personal transport"
    );
    assert_eq!(
        queue
            .get_metadata("last_team_pull_at_team-1_p")
            .unwrap()
            .as_deref(),
        Some("2026-10-16T12:00:00Z")
    );
}

/// cas-9b5d control: a personal store keeps its personal push and pull.
#[tokio::test]
async fn cas_9b5d_personal_daemon_sync_is_unchanged() {
    let (calls, _temp, queue, result) = cas_9b5d_daemon_sync(None, false).await;

    assert_eq!(calls.get("personal_push"), Some(&1), "{calls:?}");
    assert_eq!(calls.get("personal_pull"), Some(&1), "{calls:?}");
    assert_eq!(calls.get("team_pull"), None, "{calls:?}");
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.pushed_tasks, 1);
    assert!(queue.list_all(10).unwrap().is_empty());
    assert_eq!(
        queue.get_metadata("last_pull_at").unwrap().as_deref(),
        Some("2026-10-16T12:00:00Z")
    );
}

/// GH1268: only an exact, itemized equivalent write retires personal transport.
/// All stores and the HTTP boundary are disposable; no live queue is opened.
#[tokio::test]
async fn cas_5986_team_linked_mixed_transport_requires_exact_delivery_cas_d152() {
    for (explicit_team, team_only) in [(true, false), (true, true), (false, false)] {
        check(explicit_team, team_only).await;
    }

    async fn check(explicit_team: bool, team_only: bool) {
    use crate::cloud::{CloudConfig, EntityType, SyncOperation};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "[project]\ncanonical_id = \"p\"\n",
    )
    .unwrap();
    let tasks = crate::store::open_task_store_local(temp.path()).unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let mut legacy = crate::types::Task::new("legacy".into(), "Legacy personal copy".into());
    legacy.origin_project = Some("p".into());
    tasks.add(&legacy).unwrap();
    queue.enqueue(EntityType::Task, "legacy", SyncOperation::Upsert,
        Some(&serde_json::to_string(&legacy).unwrap())).unwrap();
    for id in [
        "absent",
        "different",
        "duplicate",
        "lww",
        "transformed",
        "raced",
        "aggregate",
    ] {
        let mut value = serde_json::json!({"id":id, "scope":"project", "origin_project":"p", "title":"personal"});
        if id == "transformed" {
            value.as_object_mut().unwrap().remove("scope");
        }
        let kind = if id == "aggregate" {
            EntityType::Skill
        } else {
            EntityType::Task
        };
        queue
            .enqueue(kind, id, SyncOperation::Upsert, Some(&value.to_string()))
            .unwrap();
        if id != "absent" {
            if id == "different" {
                value["title"] = "team".into();
            }
            queue
                .enqueue_for_team(
                    kind,
                    id,
                    SyncOperation::Upsert,
                    Some(&value.to_string()),
                    "team-1",
                )
                .unwrap();
        }
    }
    let race_queue = queue.clone();
    Mock::given(method("POST")).and(path("/api/teams/team-1/sync/push"))
        .respond_with(move |request: &wiremock::Request| {
            let body = decode_push_body(request);
            if body.get("skills").is_some() {
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({"synced":{"skills":1}}));
            }
            let replacement = serde_json::json!({"id":"raced", "scope":"project", "origin_project":"p", "title":"newer mutation"}).to_string();
            race_queue.enqueue(EntityType::Task, "raced", SyncOperation::Upsert, Some(&replacement)).unwrap();
            race_queue.enqueue_for_team(EntityType::Task, "raced", SyncOperation::Upsert, Some(&replacement), "team-1").unwrap();
            let mut rows = vec![
                    serde_json::json!({"id":"different","outcome":"updated"}),
                    serde_json::json!({"id":"duplicate","outcome":"inserted"}),
                    serde_json::json!({"id":"lww","outcome":"skipped_lww"}),
                    serde_json::json!({"id":"transformed","outcome":"inserted"}),
                    serde_json::json!({"id":"raced","outcome":"inserted"})
                ];
            let has_legacy = body["tasks"].as_array().unwrap().iter().any(|row| row["id"] == "legacy");
            if has_legacy {
                rows.push(serde_json::json!({"id":"legacy","outcome":"inserted"}));
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "canonical_id":"p", "synced":{"tasks":{"inserted":3 + usize::from(has_legacy),"updated":1,"skipped":1}},
                "rows":rows
            }))
        }).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            team_id: explicit_team.then(|| "team-1".into()),
            team_auto_promote: Some(true),
            team_only,
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer.push_team("team-1").unwrap();
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let personal = queue.personal_delivery_snapshots().unwrap();
    assert_eq!(
        personal
            .iter()
            .map(|row| row.entity_id.as_str())
            .collect::<Vec<_>>(),
        if explicit_team { vec![
            "absent",
            "different",
            "lww",
            "transformed",
            "raced",
            "aggregate"
        ] } else { vec!["legacy", "absent", "different", "duplicate", "lww", "transformed", "raced", "aggregate"] }
    );
    let remaining_team = queue.pending_for_team("team-1", 20, 5).unwrap();
    assert_eq!(
        remaining_team.len(),
        1,
        "HTTP acknowledgment cannot consume a newer queued team mutation"
    );
    assert_eq!(remaining_team[0].entity_id, "raced");
    assert_eq!(
        queue
            .list_metadata()
            .unwrap()
            .iter()
            .filter(|(key, _)| key.starts_with("team_delivery_ack:")).count(),
        usize::from(!explicit_team),
        "only an explicit team link consumes delivery receipts"
    );
    }
}

/// cas-abad: Cloud answers a personal pull for a team-owned project with an
/// empty envelope flagged `team_owned_project`. That is not an inventory: a
/// full `cas cloud pull` healed every local edge (and its endpoint tasks)
/// against it and staged them all for personal push (rocketship-template,
/// 2026-10-19: 412 task + 919 dependency rows from one pull).
#[tokio::test]
async fn personal_pull_of_a_team_owned_project_stages_nothing_cas_abad() {
    use crate::store::{
        open_commit_link_store, open_event_store, open_file_change_store, open_prompt_store,
        open_rule_store_local, open_skill_store_local, open_spec_store, open_store_local,
        open_task_store_local,
    };
    use crate::types::{Dependency, DependencyType};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(super::pull::PULL_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [], "tasks": [], "rules": [], "skills": [], "task_dependencies": [],
            "team_owned_project": {"team_id": "team-cas-abad"},
            "pulled_at": "2026-10-19T14:40:52Z",
        })))
        .mount(&server)
        .await;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("config.toml"), "[project]\ncanonical_id = \"p\"\n").unwrap();
    let task_store = open_task_store_local(temp.path()).unwrap();
    for id in ["cas-abad-from", "cas-abad-to"] {
        let mut task = Task::new(id.to_string(), id.to_string());
        task.origin_project = Some("p".into());
        task_store.add(&task).unwrap();
    }
    task_store
        .add_dependency(&Dependency::new("cas-abad-from".into(), "cas-abad-to".into(), DependencyType::Blocks))
        .unwrap();
    let queue = Arc::new(SyncQueue::open(temp.path()).unwrap());
    queue.init().unwrap();
    let syncer = CloudSyncer::new_for_project(
        queue.clone(),
        crate::cloud::CloudConfig {
            endpoint: server.uri(),
            token: Some("test-token".into()),
            ..Default::default()
        },
        CloudSyncerConfig::default(),
        "p".into(),
        temp.path(),
    );
    let result = syncer
        .pull(
            open_store_local(temp.path()).unwrap().as_ref(),
            task_store.as_ref(),
            open_rule_store_local(temp.path()).unwrap().as_ref(),
            open_skill_store_local(temp.path()).unwrap().as_ref(),
            open_spec_store(temp.path()).unwrap().as_ref(),
            open_event_store(temp.path()).unwrap().as_ref(),
            open_prompt_store(temp.path()).unwrap().as_ref(),
            open_file_change_store(temp.path()).unwrap().as_ref(),
            open_commit_link_store(temp.path()).unwrap().as_ref(),
        )
        .unwrap();
    assert_eq!(result.healed_task_dependencies_to_cloud, 0);
    assert!(
        queue.list_all(10).unwrap().is_empty(),
        "an empty team-owned envelope is not an inventory to heal against"
    );
    assert_eq!(task_store.list_dependencies(None).unwrap().len(), 1, "local edges are untouched");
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

    let mut env = crate::test_support::TestEnvGuard::temp_home();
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

/// cas-3d8b (GH #1000): the quarantine ledger is keyed by bare task id, so an
/// entry older than a local task this project created under the same id hid
/// that task's peer updates from every pull and deleted its queued pushes. A
/// row that already existed when it was quarantined stays quarantined.
///
/// cas-581f: the same entry also hid a peer row this project owns that had no
/// local twin and was created after the entry, so soundwave never received
/// prowl's `cas-d9c2` and `cas-727d`. The wire row's own creation time now
/// decides, and nothing is read from a local task that does not exist.
#[tokio::test]
async fn stale_quarantine_entry_for_a_later_local_task_no_longer_blocks_pull_or_push_cas_3d8b() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig, EntityType, SyncOperation};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_support::TestEnvGuard::temp_home();
    let (project, team) = ("stale-quarantine-project", "stale-quarantine-team");
    let (stale, leaked, reissued) =
        ("cas-stale-quarantine", "cas-leaked-quarantine", "cas-reissued-quarantine");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();

    let old = |id: &str| {
        let mut task = Task::new(id.into(), "local task".into());
        task.origin_project = Some(project.into());
        task.updated_at = chrono::Utc::now() - chrono::Duration::hours(2);
        task
    };
    // The leaked row existed locally when it was quarantined; the other id was
    // quarantined first and a new task took the same bare id afterwards.
    tasks.add(&old(leaked)).unwrap();
    for id in [stale, leaked, reissued] {
        queue.quarantine_row("task", id, "purge-foreign peer-evidence row from verified delete-set").unwrap();
    }
    let mut live = old(stale);
    live.created_at = chrono::Utc::now() + chrono::Duration::seconds(1);
    tasks.add(&live).unwrap();
    queue.enqueue_for_team(EntityType::Task, stale, SyncOperation::Upsert,
        Some(&serde_json::to_string(&live).unwrap()), team).unwrap();

    let parked_at = chrono::Utc::now() - chrono::Duration::hours(1);
    let rows = [stale, leaked, reissued].map(|id| {
        let mut raw = team_task_fixture(id, TaskStatus::AwaitingMerge, project, project, parked_at);
        let created = if id == leaked { chrono::Duration::hours(-3) } else { chrono::Duration::seconds(1) };
        raw["created_at"] = serde_json::json!(chrono::Utc::now() + created);
        raw
    });
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": rows, "task_dependencies": [], "team_id": team,
            "pulled_at": "2026-11-22T23:00:00Z", "status": "ok"
        }))).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &root);

    let pulled = syncer.pull_team(team, project,
        &*crate::store::open_store_local(&root).unwrap(), &*tasks,
        &*crate::store::open_rule_store_local(&root).unwrap(),
        &*crate::store::open_skill_store_local(&root).unwrap()).unwrap();
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);

    assert_eq!(tasks.get(stale).unwrap().status, TaskStatus::AwaitingMerge, "peer park never applied");
    assert_eq!(queue.pending_for_team(team, 10, 5).unwrap().len(), 1, "queued push was deleted");
    assert_eq!(tasks.get(reissued).unwrap().status, TaskStatus::AwaitingMerge, "reissued owner row never arrived");
    assert_eq!(tasks.get(leaked).unwrap().status, TaskStatus::Open, "a quarantined row must stay out");
    assert_eq!(queue.quarantined_ids("task").unwrap().into_iter().collect::<Vec<_>>(), [leaked.to_string()]);
}

/// cas-581f: another process holding the write lock past the queue
/// connection's own busy wait failed the whole team pull on its first
/// occurrence ("database is locked") while the CLI exited 0. The pull retries.
#[tokio::test]
async fn team_pull_survives_a_write_lock_held_past_the_busy_wait_cas_581f() {
    use crate::cloud::{CloudConfig, CloudSyncer, CloudSyncerConfig};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _env = crate::test_support::TestEnvGuard::temp_home();
    let (project, team) = ("busy-pull-project", "busy-pull-team");
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    std::fs::write(root.join("config.toml"), format!("[project]\ncanonical_id = \"{project}\"\n")).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let queue = Arc::new(SyncQueue::open(&root).unwrap());
    queue.init().unwrap();

    // A foreign row is parked through the queue connection's write path.
    let foreign = team_task_fixture("cas-busy-foreign", TaskStatus::Open, "another-project", "another-project", chrono::Utc::now());
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path(format!("/api/teams/{team}/sync/pull")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tasks": [foreign], "task_dependencies": [], "team_id": team,
            "pulled_at": "2026-11-22T23:00:00Z", "status": "ok"
        }))).mount(&server).await;
    let syncer = CloudSyncer::new_for_project(Arc::clone(&queue), CloudConfig {
        endpoint: server.uri(), token: Some("test-token".into()), ..Default::default()
    }, CloudSyncerConfig::default(), project.into(), &root);

    // Open every store first: opening one can write, and must not meet the lock.
    let (entries, rules, skills) = (
        crate::store::open_store_local(&root).unwrap(),
        crate::store::open_rule_store_local(&root).unwrap(),
        crate::store::open_skill_store_local(&root).unwrap(),
    );
    let holder = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5_500));
        holder.execute_batch("COMMIT").unwrap();
    });

    let pulled = syncer.pull_team(team, project, &*entries, &*tasks, &*rules, &*skills);
    release.join().unwrap();

    let pulled = pulled.expect("a lock held past one busy wait must not fail the pull");
    assert!(pulled.errors.is_empty(), "{:?}", pulled.errors);
    assert!(queue.list_conflicts(10).unwrap().iter().any(|row| row.entity_id == "cas-busy-foreign"),
        "foreign row was not parked after the retry");
}
