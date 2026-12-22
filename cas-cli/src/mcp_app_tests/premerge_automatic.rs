//! MCP tests from `crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/automatic/tests.rs` that need the `cas` application.

use std::path::Path;

use cas_types::{
    RepositoryProofBoundary, Task, Verification, VerificationDispatch, VerificationProvenance,
    VerificationStatus,
};
use sha2::{Digest, Sha256};

use crate::bounded_process::Command;
use crate::mcp::CasCore;
use crate::mcp::tools::core::workflow::premerge_verification::automatic::{
    APPROACH_REVIEW, independent_prompt,
    HarnessRun, LAUNCH_ATTEMPTS, LaunchError, PROVIDER_POLICY_CODE, PROVIDER_POLICY_REFUSAL, Retry,
    attention, codex_exec_args, codex_verifier_model, launch_with_preparation, launch_with_runner,
    notice, notify_retired, owns, prompt, request_with_retry, retry_for_code,
};
use crate::mcp::tools::core::workflow::premerge_verification::{
    context_digest, materialize_parent_plan_artifacts,
};
use crate::mcp::tools::core::workflow::verification_tools::{INVALID_VERIFICATION_ISSUES, VERDICT_APPROACH_REQUIRED, VERDICT_COVERAGE_REQUIRED};
use crate::test_env_guard::TestEnvGuard;

#[test]
fn rereview_prompt_scopes_repair_and_expands_changed_scope_cas_8e19() {
    use cas_store::VerificationStore;
    let mut env = TestEnvGuard::temp_home();
    for change in ["repair", "merged_repair", "same_module", "new_module", "criteria", "parent_criteria", "legacy", "guard"] {
        let (dir, core, owner, mut rows) = contention_fixture(&["cas-8e19-fixture"]);
        env.set("CAS_ROOT", &core.cas_root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        let repo = dir.path();
        std::fs::write(core.cas_root.join("config.toml"), "[project]\ncanonical_id = \"fixture\"\n").unwrap();
        let run = |args: &[&str]| crate::mcp_app_tests::premerge_verification::run(repo, args);
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::create_dir_all(repo.join("src/review")).unwrap();
        let commit = |file: &str, text: &str| crate::mcp_app_tests::premerge_verification::commit_file(repo, file, text, "fixture");
        let base = commit("src/consumer.rs", "fn caller() { crate::review::apply(); }\n");
        let head = commit("src/review/policy.rs", "pub fn apply() -> bool { false }\n");
        let (mut task, mut dispatch) = rows.pop().unwrap();
        task.status = cas_types::TaskStatus::AwaitingMerge;
        // cas-b8ab's criteria and risk: six rounds, five later findings visible in round one.
        task.acceptance_criteria = "1. Confirm the catch-22 where a disconnected supervisor MCP refuses `Reload Cassy`. 2. Allow `admit_reload` to recover a supervisor whose live Cassy MCP is missing without falsely claiming \"Already current\".\n3. Keep the existing \"Already current\" short-circuit when exactly one live MCP server runs the installed build. 4. Add targeted regression tests and pass checks green.".into();
        task.risk = vec![cas_types::TaskRisk::Concurrency];
        task.notes = "history that must not enter delta context".repeat(100);
        task.deliverables.factory_branch_anchor = Some(head.clone());
        task.deliverables.parked_branch = Some("main".into());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector:"project:fixture".into(), target_branch:"main".into() },
            branch:"main".into(), assignee:owner.id.clone(), base_sha:base.clone(),
        });
        let mut parent = Task::new("cas-8e19-parent".into(), "Review parent".into());
        parent.task_type = cas_types::TaskType::Epic;
        parent.acceptance_criteria = "Parent obligations".into();
        parent.origin_project = Some("fixture".into());
        task.origin_project = parent.origin_project.clone();
        let tasks = core.open_task_store().unwrap();
        tasks.add(&parent).unwrap();
        tasks.update(&task).unwrap();
        tasks.add_dependency(&cas_types::Dependency::new(task.id.clone(), parent.id.clone(), cas_types::DependencyType::ParentChild)).unwrap();
        dispatch.repository = Some(RepositoryProofBoundary { repository_root:repo.to_string_lossy().into_owned(),
            worktree_root:repo.to_string_lossy().into_owned(), head_commit:head.clone(), state_digest:String::new(),
            target_branch:None, anchor_commits:vec![head.clone()], peer_premerge:None });
        let context = |task: &Task, dispatch: &VerificationDispatch| {
            prompt(&core, task, dispatch).unwrap().lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|value| value.get("review").is_some()).unwrap()
        };
        let first = context(&task, &dispatch);
        assert_eq!(first["review"]["mode"], "full");
        assert_eq!((first["review"]["base"].as_str(), first["review"]["head"].as_str()), (Some(base.as_str()), Some(head.as_str())));
        let areas: Vec<_> = first["review_areas"].as_array().unwrap().iter().map(|area| area["area"].as_str().unwrap()).collect();
        assert_eq!(areas, ["criterion 1", "criterion 2", "criterion 3", "criterion 4", "risk concurrency"]);
        assert_eq!(first["verification_tier"], 1);
        assert!(first.get("lane_ci_test_results").is_none(), "{change}");
        let mut rejected = Verification::new("ver-8e19".into(), task.id.clone());
        rejected.status = VerificationStatus::Rejected;
        rejected.dispatch_id = Some(dispatch.id.clone());
        rejected.provenance = VerificationProvenance::SupervisorDirect;
        rejected.agent_id = Some(owner.id.clone());
        rejected.issuer_agent_id = Some(owner.id.clone());
        rejected.issues.push(cas_types::VerificationIssue::new("src/review/policy.rs".into(), "correctness".into(), "Wrong result".into()));
        core.open_verification_store().unwrap().add(&rejected).unwrap();
        cas_store::request_changes_for_parked_delivery(&core.cas_root, &task.id, &owner.id, "Repair result").unwrap();
        // The supervisor's ruling on the rejection (cas-840a) must reach the next verifier, delta or full.
        core.set_agent_id_for_testing(owner.id.clone());
        let ruling = format!("AC1 reads by its outcome ({change})");
        tokio::runtime::Runtime::new().unwrap().block_on(core.cas_task_notes(rmcp::handler::server::wrapper::Parameters(
            crate::mcp::tools::TaskNotesRequest {
                id: task.id.clone(), note_type: "decision".into(), note: ruling.clone(), reason: None, supervisor_override: None,
            }
        ))).unwrap();
        task = tasks.get(&task.id).unwrap();
        if change == "merged_repair" { task.deliverables.factory_branch_start.as_mut().unwrap().base_sha = head.clone(); }
        if change == "legacy" { std::fs::remove_file(core.cas_root.join("verification-scopes").join(format!("{}.json", dispatch.id))).unwrap(); }
        let next = match change {
            "new_module" => commit("src/consumer.rs", "fn caller() { crate::review::apply(); }\nfn unrelated() {}\n"),
            "same_module" => commit("src/review/extra.rs", "pub fn extra() {}\n"),
            "guard" => commit("cas-cli/src/hooks/guard.rs", "pub fn refuse() {}\n"),
            _ => commit("src/review/policy.rs", "pub fn apply() -> bool { true }\n"),
        };
        if change == "criteria" { task.acceptance_criteria.push_str(" and changed behavior"); }
        if change == "parent_criteria" { parent.acceptance_criteria.push_str(" and new obligation"); tasks.update(&parent).unwrap(); }
        task.deliverables.factory_branch_anchor = Some(next.clone());
        tasks.update(&task).unwrap();
        let mut proof = dispatch.repository.clone().unwrap();
        proof.head_commit = next.clone();
        proof.anchor_commits = vec![next.clone()];
        dispatch = cas_store::create_verification_dispatch_bound(
            &core.cas_root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task_at(proof),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let input = context(&task, &dispatch);
        // GH #2969: a review outside the daemon gets the same areas over the whole
        // delivery, with the earlier findings, from Cassy alone.
        let independent = independent_prompt(&core, &task).unwrap().lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("review").is_some()).unwrap();
        assert_eq!(independent["review_areas"], input["review_areas"], "{change}");
        assert_eq!(independent["review"]["mode"], "full", "{change}");
        assert_eq!(independent["review"]["head"], next, "{change}");
        assert!(independent["review"]["base"].is_string(), "{change}");
        assert_eq!(independent["review"]["earlier_reviews"][0]["findings"].as_array().unwrap().len(), 1, "{change}");
        // cas-1182: a repeat review in either mode reads every rejection and its repair.
        assert_eq!(input["review"]["earlier_reviews"], independent["review"]["earlier_reviews"], "{change}");
        // A round from before scopes were recorded has no known head.
        let reviewed = if change == "legacy" { serde_json::Value::Null } else { serde_json::json!(head) };
        assert_eq!(input["review"]["earlier_reviews"][0]["reviewed_sha"], reviewed, "{change}");
        assert!(prompt(&core, &task, &dispatch).unwrap().contains(APPROACH_REVIEW), "{change}");
        assert_eq!(input["supervisor_decisions"], serde_json::json!([ruling]), "{change}");
        // Only a delivery that reaches guard code is Tier 2 (adversarial evidence owed).
        assert_eq!(input["verification_tier"], if change == "guard" { 2 } else { 1 }, "{change}");
        assert_eq!(independent["verification_tier"], input["verification_tier"], "{change}");
        if matches!(change, "repair" | "merged_repair" | "same_module") {
            assert_eq!(input["review"]["mode"], "delta", "{change}");
            assert_eq!(input["review"]["prior_reviewed_sha"], head);
            assert_eq!(input["review"]["head"], next);
            assert_eq!(input["review"]["prior_blocking_findings"].as_array().unwrap().len(), 1);
            assert!(!input["review"]["diff"].as_str().unwrap().is_empty());
            if change == "repair" { assert!(input["review"]["consumer_candidates"].as_array().unwrap().iter().any(|path| path == "src/consumer.rs")); }
            assert!(input["task"].get("notes").is_none());
            assert!(input["parent"].is_null());
        } else {
            assert_eq!(input["review"]["mode"], "full", "{change}");
            assert!(input["task"].get("notes").is_some());
        }
    }
}

/// A no-code close bypasses candidate preparation. Its real launcher must
/// resolve peer proof before a verifier command can be prepared.
#[tokio::test(flavor = "multi_thread")]
async fn peer_artifacts_are_verified_before_dispatch_cas_f6ca() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};
    let mut env = TestEnvGuard::temp_home();
    let bytes = b"peer design evidence\n";
    for (parent_scope, mode) in [
        (false, "good"), (false, "corrupt"), (false, "missing"),
        (true, "good"), (true, "corrupt"), (true, "missing"),
        (true, "revoked"), (true, "foreign-artifact"),
        (true, "foreign-project"), (true, "id-only"), (true, "unreferenced"),
        // GH #2397 (Nov 23): the epic's prose names an artifact another in-scope task published.
        (true, "other-task"),
    ] {
        let server = MockServer::start().await;
        let (_dir, core, _owner, mut rows) = contention_fixture(&["cas-f6ca-fixture"]);
        env.set("CAS_ROOT", &core.cas_root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        std::fs::write(core.cas_root.join("cloud.json"), serde_json::json!({
            "endpoint":server.uri(), "token":"fixture-token"
        }).to_string()).unwrap();
        let (mut task, dispatch) = rows.pop().unwrap();
        let publisher_dir = tempfile::tempdir().unwrap();
        let publisher = crate::store::init_cas_dir(publisher_dir.path()).unwrap();
        let mut parent = Task::new("cas-peer-parent".into(), "Peer epic plan".into());
        parent.task_type = cas_types::TaskType::Epic;
        parent.design = if mode == "unreferenced" { String::new() } else {
            format!("Plan: {}", if mode == "id-only" { "art-id-only" } else { "art-peer-plan" })
        };
        // Keep the identity with which contention_fixture created the
        // child; changing the receiver's pin afterwards makes it foreign.
        let project = crate::cloud::resolve_canonical_id(&core.cas_root).unwrap();
        parent.origin_project = Some(if mode == "foreign-project" { "foreign".into() } else { project });
        let mut sibling = Task::new("cas-peer-sibling".into(), "Another task's design brief".into());
        sibling.origin_project = parent.origin_project.clone();
        let owner = if mode == "other-task" { &sibling } else { &parent };
        let record = cas_store::PublishedArtifact {
            id:"art-peer-plan".into(), task_id:if parent_scope { owner.id.clone() } else { task.id.clone() }, name:"decision-brief.md".into(),
            mime:"text/markdown".into(), size_bytes:bytes.len() as u64,
            sha256:format!("{:x}", Sha256::digest(bytes)),
            cloud_artifact_id:Some("cloud-peer-plan".into()), status:"committed".into(),
            cloud_url:None, slack_permalink:None, created_at:"2026-11-21T15:00:00Z".into(), revocation:None,
        };
        if parent_scope {
            // Only publication notes cross machines: the reviewer never
            // shares the publisher's artifact database or cached bytes.
            let publishing_tasks = crate::store::open_task_store(&publisher).unwrap();
            publishing_tasks.add(owner).unwrap();
            let publishing_artifacts = cas_store::SqliteArtifactStore::open(&publisher).unwrap();
            publishing_artifacts.record_local(&cas_store::NewArtifact {
                id:record.id.clone(), task_id:record.task_id.clone(), name:record.name.clone(),
                mime:record.mime.clone(), size_bytes:record.size_bytes, sha256:record.sha256.clone(),
            }).unwrap();
            publishing_artifacts.mark_uploaded(&record.id, record.cloud_artifact_id.as_deref().unwrap()).unwrap();
            publishing_artifacts.mark_committed(&record.id, None).unwrap();
            crate::artifacts::proof::record_published(&publisher, &record).unwrap();
            let mut synced = publishing_tasks.get(&owner.id).unwrap();
            let mut notes = std::mem::take(&mut synced.notes);
            if mode == "foreign-artifact" {
                notes = notes.replace(&parent.id, "cas-unrelated-owner");
            }
            let receiving_tasks = core.open_task_store().unwrap();
            receiving_tasks.add(&synced).unwrap();
            receiving_tasks.append_trusted_note(&owner.id, &notes).unwrap();
            if mode == "other-task" {
                // The epic only mentions the sibling's artifact in an appended note.
                receiving_tasks.add(&parent).unwrap();
                receiving_tasks.append_trusted_note(&parent.id, "Design sign-off cites art-peer-plan from the sibling task").unwrap();
            }
            receiving_tasks.add_dependency(&cas_types::Dependency::new(
                task.id.clone(), parent.id.clone(), cas_types::DependencyType::ParentChild,
            )).unwrap();
        } else {
            let note = format!("ARTIFACT_PROOF: {}", serde_json::to_string(&record).unwrap());
            core.open_task_store().unwrap().append_trusted_note(&task.id, &note).unwrap();
        }
        task = core.open_task_store().unwrap().get(&task.id).unwrap();
        let expected = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
            &core.cas_root, if parent_scope { owner } else { &task }).unwrap().join("art-peer-plan-decision-brief.md");
        assert!(!expected.exists());
        let view = if mode == "missing" { ResponseTemplate::new(404) } else if mode == "revoked" { ResponseTemplate::new(410) } else {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "artifact_id":"cloud-peer-plan", "url":format!("{}/blob",server.uri()), "size_bytes":bytes.len()
            }))
        };
        Mock::given(method("GET")).and(path("/api/artifacts/cloud-peer-plan/url"))
            .respond_with(view).mount(&server).await;
        Mock::given(method("GET")).and(path("/blob"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(
                if mode == "corrupt" { vec![b'x'; bytes.len()] } else { bytes.to_vec() }
            )).mount(&server).await;
        // Repeat a successful launch with only an imported metadata row:
        // deleting its cached bytes must not turn that row into evidence.
        for attempt in 0..if mode == "good" { 2 } else { 1 } {
            let (prepared, received) = std::sync::mpsc::channel();
            let probe = expected.clone();
            let output = core.cas_root.join(format!("attempt-{attempt}.json"));
            let handle = launch_with_preparation(&core, &task, &dispatch, output, move |_| {
                prepared.send(std::fs::read(probe)).unwrap();
                Err("stop before launching the fixture verifier".into())
            }).unwrap().unwrap();
            handle.join().unwrap();
            let prepared = received.try_recv().ok();
            if matches!(mode, "good" | "other-task") {
                assert!(prepared.as_ref().is_some_and(|result| result.is_ok()),
                    "parent={parent_scope} attempt={attempt}: {prepared:?}; notices={:?}",
                    crate::store::open_prompt_queue_store(&core.cas_root).unwrap().peek_all(10).unwrap());
                assert_eq!(prepared.unwrap().unwrap(), bytes, "parent={parent_scope} attempt {attempt}");
                assert!(cas_store::SqliteArtifactStore::open(&core.cas_root).unwrap().get(&record.id).unwrap().is_some());
                let input = std::fs::read_to_string(core.cas_root.join("prompt.txt")).unwrap();
                let inputs: serde_json::Value = input.lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .find(|value: &serde_json::Value| value.get("artifacts").is_some()).unwrap();
                let reference = inputs["artifacts"].as_array().unwrap().iter()
                    .find(|reference| reference["artifact_id"] == record.id).unwrap();
                assert_eq!(Path::new(reference["path"].as_str().unwrap()), expected);
                if parent_scope { assert_eq!(reference["task_id"], owner.id); }
                std::fs::remove_file(&expected).unwrap();
                if parent_scope && attempt == 1 && mode == "good" {
                    let before = context_digest(&core.cas_root, &task).unwrap();
                    let mut sequence = record.clone();
                    sequence.id = "art-peer-sequence".into();
                    sequence.cloud_artifact_id = Some("cloud-peer-sequence".into());
                    core.open_task_store().unwrap().append_trusted_note(&parent.id, &format!(
                        "Sequence art-peer-sequence\nARTIFACT_PROOF: {}", serde_json::to_string(&sequence).unwrap(),
                    )).unwrap();
                    assert_ne!(context_digest(&core.cas_root, &task).unwrap(), before,
                        "new referenced parent proof invalidates the candidate context");
                }
            } else if mode == "unreferenced" {
                assert!(prepared.is_some());
                assert!(!expected.exists());
                assert!(server.received_requests().await.unwrap().is_empty());
            } else if matches!(mode, "foreign-artifact" | "id-only") {
                // GH #2397: a mention no in-scope task owns is missing context, not a refusal.
                assert!(prepared.is_some(), "an unresolvable mention refused the merge: {mode}");
                assert!(!expected.exists());
                assert!(server.received_requests().await.unwrap().is_empty());
                let input = std::fs::read_to_string(core.cas_root.join("prompt.txt")).unwrap();
                let inputs: serde_json::Value = input.lines()
                    .filter_map(|line| serde_json::from_str(line).ok())
                    .find(|value: &serde_json::Value| value.get("artifacts").is_some()).unwrap();
                assert!(inputs["artifacts"].as_array().unwrap().iter()
                    .any(|reference| reference["missing_context"].is_string()), "{mode}: {inputs}");
            } else {
                assert!(prepared.is_none(), "unverified bytes reached verifier preparation: {mode}");
                assert!(!expected.exists());
                if mode == "foreign-project" {
                    assert!(server.received_requests().await.unwrap().is_empty());
                }
            }
            assert_eq!(cas_store::get_verification_dispatch(&core.cas_root, &dispatch.id).unwrap().state,
                cas_types::VerificationDispatchState::Pending);
            assert!(cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().is_none());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn local_parent_proof_reaches_sibling_verifiers_gh_2901() {
    let mut env = TestEnvGuard::temp_home();
    for separate_owner in [true, false] {
        local_parent_proof_fixture(&mut env, separate_owner).await;
    }
}

async fn local_parent_proof_fixture(env: &mut TestEnvGuard, separate_owner: bool) {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};
    let server = MockServer::start().await;
    let (_dir, core, _owner, siblings) = contention_fixture(&["cas-2901-a", "cas-2901-b"]);
    env.set("CAS_ROOT", &core.cas_root);
    std::fs::write(core.cas_root.join("cloud.json"), serde_json::json!({
        "endpoint": server.uri(), "token": "fixture-token",
    }).to_string()).unwrap();
    let (status, error) = if separate_owner { (409_u16, "ambiguous_task") } else { (422, "task_not_found") };
    Mock::given(method("POST")).and(path("/api/artifacts/begin"))
        .respond_with(ResponseTemplate::new(status).set_body_json(serde_json::json!({"error": error})))
        .expect(1).mount(&server).await;

    let tasks = core.open_task_store().unwrap();
    let mut parent = Task::new("cas-2901-epic".into(), "Personal epic".into());
    parent.task_type = cas_types::TaskType::Epic;
    tasks.add(&parent).unwrap();
    for (task, _) in &siblings {
        tasks.add_dependency(&cas_types::Dependency::new(
            task.id.clone(), parent.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
    }
    let before = context_digest(&core.cas_root, &siblings[0].0).unwrap();
    let owner = if separate_owner {
        let owner = Task::new("cas-2901-owner".into(), "Proof owner".into());
        tasks.add(&owner).unwrap();
        // Keep the origin the store assigned so the scope probe can restore it.
        tasks.get(&owner.id).unwrap()
    } else {
        parent.clone()
    };
    let owner_dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
        &core.cas_root, &owner,
    ).unwrap();
    let source = owner_dir.join("checks/decision.md");
    let bytes = b"personal epic proof\n";
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, bytes).unwrap();
    let mut request = serde_json::json!({ "action": "publish", "task_id": owner.id, "path": source });
    if !separate_owner {
        request["notes"] = "Plan verified".into();
        request["note_type"] = "platform_proof".into();
    }
    let request = serde_json::from_value(request).unwrap();
    core.artifact_publish(rmcp::handler::server::wrapper::Parameters(request)).await.unwrap();
    let store = cas_store::SqliteArtifactStore::open(&core.cas_root).unwrap();
    let record = store.list_for_task(&owner.id).unwrap().pop().unwrap();
    assert_eq!(record.status, "local");
    if separate_owner {
        assert!(tasks.get(&owner.id).unwrap().notes.is_empty());
        tasks.append_note(&parent.id, &format!("See {} for the plan proof.", record.id)).unwrap();
    }
    let parent = tasks.get(&parent.id).unwrap();
    assert!(parent.notes.contains(&record.id));
    assert_eq!(parent.notes.contains("(local-only)"), !separate_owner);
    assert!(!parent.notes.contains("ARTIFACT_PROOF:"));

    for (task, dispatch) in &siblings {
        let (prepared, received) = std::sync::mpsc::channel();
        let output = core.cas_root.join("review.json");
        let input = output.with_file_name("prompt.txt");
        let id = record.id.clone();
        launch_with_preparation(&core, task, dispatch, output, move |_| {
            let proof = std::fs::read_to_string(input).unwrap().lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find_map(|value| value["artifacts"].as_array()?.iter()
                    .find(|reference| reference["artifact_id"] == id).cloned()).unwrap();
            let bytes = std::fs::read(proof["path"].as_str().unwrap()).unwrap();
            prepared.send((proof, bytes)).unwrap();
            Err("stop before launching the fixture verifier".into())
        }).unwrap().unwrap().join().unwrap();
        let (proof, reviewed) = received.try_recv().unwrap_or_else(|error| panic!(
            "{} never reached verifier preparation: {error}; notices={:?}", task.id,
            crate::store::open_prompt_queue_store(&core.cas_root).unwrap().peek_all(10).unwrap(),
        ));
        assert_eq!(reviewed, bytes);
        assert_eq!(proof["task_id"], owner.id);
        assert_eq!(proof["sha256"], record.sha256);
        assert_eq!(Path::new(proof["path"].as_str().unwrap()), source.canonicalize().unwrap());
    }
    let child = &siblings[0].0;
    assert_ne!(context_digest(&core.cas_root, child).unwrap(), before);

    if separate_owner {
        let mut foreign = owner.clone();
        foreign.origin_project = Some("foreign-project".into());
        tasks.update(&foreign).unwrap();
        let context = materialize_parent_plan_artifacts(&core.cas_root, child).unwrap();
        assert_eq!(context[0]["artifact_id"], record.id);
        assert!(context[0]["missing_context"].is_string());
        assert!(context[0].get("path").is_none());
        foreign.origin_project = owner.origin_project.clone();
        tasks.update(&foreign).unwrap();
    }

    std::fs::write(&source, vec![b'x'; bytes.len()]).unwrap();
    assert!(prompt(&core, child, &siblings[0].1).is_err());
    assert!(context_digest(&core.cas_root, child).is_err());
    std::fs::remove_file(&source).unwrap();
    let sibling_dir = owner_dir.with_file_name(&child.id);
    let wrong_scope = sibling_dir.join(&record.name);
    std::fs::create_dir_all(&sibling_dir).unwrap();
    std::fs::write(&wrong_scope, bytes).unwrap();
    assert!(materialize_parent_plan_artifacts(&core.cas_root, child).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&wrong_scope, &source).unwrap();
        assert!(materialize_parent_plan_artifacts(&core.cas_root, child).is_err());
        std::fs::remove_file(&source).unwrap();
    }
    std::fs::write(&source, bytes).unwrap();
    store.revoke(&record.id, "fixture", "withdrawn").unwrap();
    assert!(materialize_parent_plan_artifacts(&core.cas_root, child).is_err());

    let remote_dir = tempfile::tempdir().unwrap();
    let remote = crate::store::init_cas_dir(remote_dir.path()).unwrap();
    let project = parent.origin_project.as_deref().unwrap();
    std::fs::write(remote.join("config.toml"), format!("[project]\ncanonical_id = {project:?}\n")).unwrap();
    env.set("CAS_ROOT", &remote);
    let tasks = crate::store::open_task_store(&remote).unwrap();
    tasks.add(&parent).unwrap();
    if separate_owner {
        tasks.add(&owner).unwrap();
    }
    tasks.add(child).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(
        child.id.clone(), parent.id.clone(), cas_types::DependencyType::ParentChild,
    )).unwrap();
    let remote_evidence = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(&remote, &owner).unwrap();
    std::fs::create_dir_all(&remote_evidence).unwrap();
    std::fs::write(remote_evidence.join(&record.name), bytes).unwrap();
    if separate_owner {
        let context = materialize_parent_plan_artifacts(&remote, child).unwrap();
        assert_eq!(context[0]["artifact_id"], record.id);
        assert!(context[0]["missing_context"].is_string());
        assert!(context[0].get("path").is_none());
        tasks.append_note(&parent.id, &format!("Plan verified {} (local-only)", record.id)).unwrap();
    }
    assert!(materialize_parent_plan_artifacts(&remote, child).is_err());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// GH #2023: Codex `exec` runs with approval: never, so the verifier's
/// Cassy server must be pre-approved and launchable from its own overrides.
#[test]
fn codex_verifier_preapproves_only_the_cassy_server_gh_2023() {
    let args = codex_exec_args("model", "high", Path::new("/out/verdict.json"));
    let mut config = toml::Table::new();
    for pair in args.windows(2).filter(|pair| pair[0] == "-c") {
        let (key, value) = pair[1].to_str().unwrap().split_once('=').unwrap();
        let value: toml::Table = toml::from_str(&format!("v = {value}")).unwrap();
        let mut table = &mut config;
        let path: Vec<_> = key.split('.').collect();
        for part in &path[..path.len() - 1] {
            table = table
                .entry(*part)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .unwrap();
        }
        table.insert(path[path.len() - 1].into(), value["v"].clone());
    }
    let servers = config.get("mcp_servers").and_then(|v| v.as_table());
    let cs = servers.and_then(|servers| servers.get("cs"));
    assert_eq!(
        cs.cloned(),
        Some(toml::Value::Table(
            toml::from_str(
                "command = \"cas\"\nargs = [\"serve\"]\ndefault_tools_approval_mode = \"approve\"",
            )
            .unwrap()
        )),
        "{config:?}"
    );
    assert_eq!(servers.map(|servers| servers.len()), Some(1), "{config:?}");
    assert!(args.windows(2).any(|pair| pair[0] == "--sandbox" && pair[1] == "read-only"));
    for (section, key) in [("features", "apps"), ("features", "plugins"), ("features", "memories"), ("skills", "include_instructions")] {
        assert_eq!(config[section][key].as_bool(), Some(false));
    }
}

#[test]
fn failed_launch_is_retried_unless_permanent_cas_d824() {
    let refusal = |retry, message: &str| LaunchError { retry, message: message.into() };
    let calls = std::cell::Cell::new(0);
    let transient = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::ZERO, || {
        calls.set(calls.get() + 1);
        if calls.get() < 3 { Err(refusal(Retry::Backoff, "verifier_factory_launch: busy")) } else { Ok(()) }
    });
    assert_eq!((transient, calls.get()), (Ok(()), 3));
    calls.set(0);
    let permanent = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::ZERO, || {
        calls.set(calls.get() + 1);
        Err(refusal(Retry::Never, "verifier_factory_scope: not this session"))
    });
    assert_eq!((permanent.is_err(), calls.get()), (true, 1));
    calls.set(0);
    let exhausted = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::ZERO, || {
        calls.set(calls.get() + 1);
        Err(refusal(Retry::Backoff, "verifier_factory_launch: busy"))
    });
    assert_eq!((exhausted.map_err(|(attempts, _)| attempts), calls.get()), (Err(4), 4));
}

#[test]
fn daemon_bound_owner_is_a_live_supervisor_even_when_its_process_is_another_harness_cas_d824() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    // The supervisor's own harness process, alive and not this daemon.
    let mut harness = Command::new("sleep").arg("30").spawn().unwrap();
    let mut owner = cas_types::Agent::new("supervisor-owner-d824".into(), "supervisor-owner".into());
    owner.role = cas_types::AgentRole::Supervisor;
    owner.pid = Some(harness.id());
    crate::mcp::daemon::stamp_pid_fingerprint(&mut owner, harness.id());
    crate::store::open_agent_store(&root).unwrap().register(&owner).unwrap();
    let bound = CasCore::with_daemon(root.clone(), None, None);
    bound.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let resolved = bound.resolve_live_supervisor_authority();
    // An identity inherited from the environment is still refused.
    let inherited = CasCore::with_daemon(root.clone(), None, None);
    env.set("CAS_SESSION_ID", &owner.id);
    let refused = inherited.resolve_live_supervisor_authority();
    harness.kill().unwrap();
    harness.wait().unwrap();
    assert_eq!(resolved.map(|agent| agent.id).ok(), Some(owner.id));
    assert!(refused.is_err());
}

#[test]
fn automatic_context_carries_configured_qa_mode_cas_8f8b() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let task = Task::new("cas-8f8b-context".into(), "Review context".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, "owner", "owner",
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    // cas-ac975: the criteria-only switch (default on) drops the Quality phase; off restores it.
    const QUALITY_SECTIONS: [&str; 5] = ["## Phase 2: Quality", "PLAN-FIT", "RULING-FIT", "MODEL-BOUNDARY", "SIMPLICITY"];
    for (mode, criteria_only) in [(crate::config::QaMode::Batch, None), (crate::config::QaMode::PerTask, Some(false))] {
        let switch = criteria_only.map(|on| format!("[verification]\ncriteria_only = {on}\n")).unwrap_or_default();
        std::fs::write(root.join("config.toml"), format!("[qa]\nmode = '{mode}'\n{switch}")).unwrap();
        // Each configured server loads its mode once; this is not a
        // hot-reload contract for an already-running server.
        let core = CasCore::with_daemon(root.clone(), None, None);
        let input = prompt(&core, &task, &dispatch).unwrap();
        let present = QUALITY_SECTIONS.map(|section| input.contains(section));
        assert_eq!(present, [criteria_only.is_some(); 5], "criteria_only={criteria_only:?}");
        let context = input.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("qa").is_some())
            .unwrap_or(serde_json::Value::Null);
        assert_eq!(context["qa"]["mode"], serde_json::to_value(mode).unwrap());
        // GH #2047: repair history must not exceed the harness's 1 MiB input
        // limit. Keep the full source available rather than dropping criteria.
        let mut large = task.clone();
        large.notes = "history 🦀\n".repeat(120_000);
        large.acceptance_criteria = "Keep the caller's result exactly.".into();
        let input = prompt(&core, &large, &dispatch).unwrap();
        assert!(input.len() < 524_288, "prompt bytes: {}", input.len());
        let pointer = input.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|value| value["review_input_file"].as_str().map(str::to_owned))
            .expect("oversized input stays available in a bound file");
        let full: serde_json::Value = serde_json::from_slice(&std::fs::read(pointer).unwrap()).unwrap();
        assert_eq!(full["task"], serde_json::to_value(&large).unwrap());
        assert_eq!(full["dispatch"], serde_json::to_value(&dispatch).unwrap());
        assert_eq!(full["qa"]["mode"], serde_json::to_value(mode).unwrap());
    }
}

/// A real store with one live supervisor owner and a pending dispatch per task.
fn contention_fixture(tasks: &[&str]) -> (tempfile::TempDir, CasCore, cas_types::Agent, Vec<(Task, VerificationDispatch)>) {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let dispatches = tasks.iter().map(|id| {
        let task = Task::new((*id).into(), (*id).into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        (task, dispatch)
    }).collect();
    (dir, core, owner, dispatches)
}

/// The daemon launch, stopped right after its claim so no harness runs.
fn claim(core: &CasCore, task: &Task, dispatch: &VerificationDispatch) -> Result<(), String> {
    let output = core.cas_root.join(format!("{}.json", dispatch.id));
    let handle = launch_with_preparation(core, task, dispatch, output, |_| Err("stop after claim".into()))?;
    handle.expect("the dispatch was pending").join().unwrap();
    Ok(())
}

/// cas-111e (cas-2820, Nov 17 10:44 AM ET): a second dispatch for the same
/// supervisor hit "already awaiting SubagentStart" four times in seconds.
/// It now waits for the first spawn to bind and then launches.
#[test]
fn second_dispatch_queues_behind_a_pending_subagent_start_cas_111e() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, owner, dispatches) = contention_fixture(&["cas-111e-a", "cas-111e-b"]);
    env.set("CAS_ROOT", &core.cas_root);
    let [(first_task, first), (task, second)] = dispatches.try_into().unwrap();
    cas_store::issue_server_verifier_handoff(&core.cas_root, &first_task.id, &first.id, &owner.id, "toolu_first").unwrap();
    let root = core.cas_root.clone();
    let parent = owner.id.clone();
    let binder = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        let child = cas_types::Agent::new_sub_agent("task-verifier-first".into(), "task-verifier".into(), parent.clone());
        cas_store::bind_server_verifier_handoff_and_register_child(&root, &parent, &child).unwrap();
    });
    let calls = std::cell::Cell::new(0);
    let launched = request_with_retry(LAUNCH_ATTEMPTS, std::time::Duration::from_millis(50), std::time::Duration::from_secs(20), || {
        calls.set(calls.get() + 1);
        claim(&core, &task, &second).map_err(|message| LaunchError { retry: retry_for_code(&message), message })
    });
    binder.join().unwrap();
    assert_eq!(launched, Ok(()));
    assert!(calls.get() > 1, "the second start waited for the first to bind");
}

#[test]
fn slow_dispatch_preparation_returns_claim_before_provider_ready_cas_2efe() {
    use std::sync::mpsc;
    use std::time::Duration;

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let task = Task::new("cas-2efe".into(), "Slow verifier preparation".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (returned_tx, returned_rx) = mpsc::channel();
    let caller = core.clone();
    let review_task = task.clone();
    let review_dispatch = dispatch.clone();
    // Gate the external provider preparation, not the verifier/store logic.
    let request = std::thread::spawn(move || {
        let result = launch_with_preparation(
            &caller, &review_task, &review_dispatch,
            caller.cas_root.join("verdict.json"), move |_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Err("injected provider startup failure".into())
            },
        );
        returned_tx.send(result).unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let returned = returned_rx.recv_timeout(Duration::from_secs(5));
    let live = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    let duplicate = if returned.is_ok() {
        Some(launch_with_preparation(
            &core, &task, &dispatch, root.join("duplicate.json"),
            |_| panic!("a claimed dispatch must not probe another provider"),
        ).unwrap())
    } else { None };
    release_tx.send(()).unwrap();
    request.join().unwrap();
    let handle = returned.expect("merge must return while provider preparation is gated")
        .unwrap().unwrap();
    assert_eq!(live.id, dispatch.id);
    assert_eq!(live.state, cas_types::VerificationDispatchState::Claimed);
    assert!(owns(&root, &live));
    assert!(duplicate.unwrap().is_none());
    handle.join().unwrap();
    let recovered = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(recovered.state, cas_types::VerificationDispatchState::Pending);
    assert!(!owns(&root, &recovered));
}

#[test]
fn cas_ce3e_launched_verifier_survives_attention_failure() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let core = CasCore::with_daemon(root.clone(), None, None);
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let task = Task::new("cas-ce3e-launch".into(), "Launch notification failure".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    crate::store::open_supervisor_queue_store(&root).unwrap();
    rusqlite::Connection::open(root.join("cas.db")).unwrap().execute_batch(
        "CREATE TRIGGER fail_notice BEFORE INSERT ON supervisor_queue
             BEGIN SELECT RAISE(FAIL, 'injected notification failure'); END;",
    ).unwrap();
    assert!(attention(&core, &dispatch, "fallback").is_err());
    let directory = root.join("verification-runs").join(&dispatch.id);
    std::fs::create_dir_all(&directory).unwrap();
    // The provider boundary exits immediately; the real launch, dispatch
    // claim, notice and child cleanup still run against the actual store.
    let mut command = Command::new("sh");
    command.args(["-c", "exit 1"]);
    let result = launch_with_preparation(
        &core, &task, &dispatch, directory.join("verdict.json"),
        move |_| Ok((command, Some("fallback".into()))),
    );
    let handle = result.expect("a notice failure must not report a failed launch")
        .expect("the verifier was launched");
    handle.join().unwrap();
    let recovered = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert!(!owns(&root, &recovered));
    assert_eq!(recovered.state, cas_types::VerificationDispatchState::Pending);
}

/// cas-f5dc (Dec 4 8:59 AM ET): "Approved; automatic merge held ... Automatic
/// retry armed" woke an idle supervisor with nothing to do, since Cassy retries
/// the merge on green. That hold is readable state; another hold still wakes.
#[test]
fn approved_hold_with_ci_retry_armed_is_state_and_other_holds_wake_cas_f5dc() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, _owner, dispatches) = contention_fixture(&["cas-f5dc-armed", "cas-f5dc-other"]);
    env.set("CAS_ROOT", &core.cas_root);
    let conn = rusqlite::Connection::open(core.cas_root.join("cas.db")).unwrap();
    let cases = [
        (cas_types::CI_PENDING_RETRY_ARMED, cas_store::DeliveryClass::State),
        ("candidate_preparation_pending", cas_store::DeliveryClass::Wake),
    ];
    for ((_task, dispatch), (reason, class)) in dispatches.into_iter().zip(cases) {
        let occurrence = format!("{}:approved", dispatch.id);
        notice(&core, &dispatch, "Approved; automatic merge held", &occurrence, "approved", Some(reason)).unwrap();
        let kind: Option<String> = conn
            .query_row("SELECT kind FROM prompt_queue WHERE instr(prompt, ?1) > 0", [&dispatch.id], |row| row.get(0))
            .unwrap();
        assert_eq!(cas_store::delivery_class(kind.as_deref().unwrap_or("wake")), class, "{reason}");
    }
}

#[test]
fn a_review_retired_past_its_deadline_drops_the_queued_merge_once_cas_e5de() {
    let mut env = TestEnvGuard::temp_home();
    let (_dir, core, owner, mut rows) = contention_fixture(&["cas-e5de-retired", "cas-e5de-replaced"]);
    env.set("CAS_ROOT", &core.cas_root);
    let (replaced_task, replaced) = rows.pop().unwrap();
    let (task, dispatch) = rows.pop().unwrap();
    let root = core.cas_root.clone();
    let (retire_root, id) = (root.clone(), dispatch.id.clone());
    let output = root.join(format!("{}.json", dispatch.id));
    launch_with_preparation(&core, &task, &dispatch, output, move |_| {
        cas_store::invalidate_verification_dispatch_for_proof_drift(&retire_root, &id).map_err(|e| e.to_string())?;
        let expired = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        rusqlite::Connection::open(retire_root.join("cas.db")).unwrap()
            .execute("UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1", rusqlite::params![id, expired])
            .unwrap();
        Err::<(Command, Option<String>), String>("review ran past its deadline".into())
    }).unwrap().unwrap().join().unwrap();

    let retired = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(retired.state, cas_types::VerificationDispatchState::Invalidated);
    assert!(retired.deadline_at < chrono::Utc::now());
    notify_retired(&core, &dispatch);
    let told: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .query_row("SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0", [&dispatch.id], |row| row.get(0))
        .unwrap();
    assert_eq!(told, 1, "the dropped queued merge wakes the owner once");

    cas_store::invalidate_verification_dispatch_for_proof_drift(&root, &replaced.id).unwrap();
    let successor = cas_store::create_verification_dispatch_bound(
        &root, &replaced_task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    notify_retired(&core, &replaced);
    notify_retired(&core, &replaced);
    let told_replaced: i64 = rusqlite::Connection::open(root.join("cas.db")).unwrap()
        .query_row(
            "SELECT COUNT(*) FROM prompt_queue WHERE instr(prompt, ?1) > 0 AND instr(prompt, ?2) > 0",
            [&replaced.id, &successor.id], |row| row.get(0),
        ).unwrap();
    assert_eq!(told_replaced, 1, "a replaced review still drops its queued merge once, naming its successor");
}

#[tokio::test]
async fn rejected_landed_delivery_cas_88bd() {
    use super::recovery_delivery::{BRANCH, TASK, git, merge_into, parked_for};
    use rmcp::handler::server::wrapper::Parameters;

    let mut env = TestEnvGuard::temp_home();
    let (fixture, core, _) = parked_for(&mut env, "main").await;
    let root = &core.cas_root;
    merge_into(fixture.dir.path(), "main", BRANCH, "Merge submitted worker delivery");
    crate::factory_delivery_wake::reconcile_contained(root, "reconcile-fixture").await.unwrap();
    let dispatch = cas_store::get_latest_verification_dispatch(root, TASK).unwrap().unwrap();
    let findings = serde_json::json!([{
        "file":"service.py", "category":"correctness", "severity":"blocking", "impact":"correctness",
        "problem":"Lost draft", "triage":{"severity":"data_loss", "reach":"secondary", "repro":"replayed on the delivery"}
    }]);
    let review = serde_json::json!({
        "task_id":TASK, "dispatch_id":dispatch.id, "coverage":r#"{"task goal":"findings"}"#, "status":"rejected",
        "summary":"Delivery needs correction", "issues":findings.to_string()
    });
    core.cas_verification_add(Parameters(serde_json::from_value(review).unwrap())).await.unwrap();
    let verdict = cas_store::get_verification_for_dispatch(root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Rejected);
    notify_retired(&core, &dispatch).unwrap();
    let rows = crate::store::open_supervisor_queue_store(root).unwrap().poll(&dispatch.owner_agent_id, 20).unwrap();
    let notice = rows.iter().map(|row| serde_json::from_str::<serde_json::Value>(&row.payload).unwrap())
        .find(|notice| notice["kind"] == "merge_outcome").unwrap();
    let detail = notice["detail"].as_str().unwrap();
    assert!(detail.contains(&verdict.summary) && detail.contains(&verdict.issues[0].problem), "{detail}");
    // The repair must identify the actual landing, not the queued candidate.
    let landing = git(fixture.dir.path(), &["rev-parse", "main"]);
    assert!(detail.contains(&landing[..12]), "{detail}");
}

/// GH #2141: Codex's safety filter refused a review of a credential-read
/// guard; the harness exited 1 and the dispatch was released with no
/// review. The refusal is now the dispatch's infrastructure ERROR, its
/// output stays on disk, and the supervisor gets the exact-dispatch route.
#[test]
fn provider_policy_refusal_is_an_infrastructure_error_with_a_supervisor_route_gh_2141() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let task = Task::new("cas-2141-guard".into(), "Credential-read guard".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    let directory = root.join("verification-runs").join(&dispatch.id);
    std::fs::create_dir_all(&directory).unwrap();
    let output = directory.join("verdict.json");
    // The captured provider failure from the incident.
    let mut refused = Command::new("sh");
    refused.args(["-c", "echo 'ERROR: This content was flagged for possible cybersecurity risk. If this seems wrong, try rephrasing your request.' >&2; exit 1"]);
    launch_with_preparation(&core, &task, &dispatch, output.clone(), move |_| Ok((refused, None)))
        .unwrap().unwrap().join().unwrap();

    let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Error);
    assert!(verdict.summary.starts_with(PROVIDER_POLICY_CODE), "{}", verdict.summary);
    let pending = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(pending.state, cas_types::VerificationDispatchState::Pending);
    assert!(std::fs::read_to_string(output.with_file_name("harness.log")).unwrap().contains(PROVIDER_POLICY_REFUSAL));
    let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
    assert_eq!(prompts.len(), 1, "{prompts:?}");
    assert!(prompts[0].prompt.contains(&format!("dispatch_id={}", dispatch.id)), "{:?}", prompts[0]);
}

#[test]
fn refused_issues_return_to_the_verifier_and_its_correction_records_cas_b1f1() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let task = Task::new("cas-b1f1-issues".into(), "Refused issues".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let dispatch = cas_store::create_verification_dispatch_bound(
        &root, &task.id, &owner.id, &owner.id,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::minutes(10), false,
    ).unwrap();
    let directory = root.join("verification-runs").join(&dispatch.id);
    std::fs::create_dir_all(&directory).unwrap();
    let mut answers = [
        serde_json::json!([{"file": 7, "category": "scope", "problem": "Omits the migration"}]),
        serde_json::json!([{"category": "scope", "problem": "Omits the migration"}]),
    ].map(|issues| serde_json::json!({"status": "error", "summary": "reviewed", "issues": issues.to_string()}))
        .into_iter();
    let prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = prompts.clone();
    launch_with_runner(&core, &task, &dispatch, directory.join("verdict.json"), move |_, _, output| {
        seen.lock().unwrap().push(std::fs::read_to_string(output.with_file_name("prompt.txt")).map_err(|e| e.to_string())?);
        let mut run = Command::new("true").output().map_err(|e| e.to_string())?;
        run.stdout = answers.next().ok_or("the verifier was asked a third time")?.to_string().into_bytes();
        Ok((HarnessRun::Exited(run), None))
    }).unwrap().unwrap().join().unwrap();

    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2, "one correction round");
    assert!(!prompts[0].contains(INVALID_VERIFICATION_ISSUES));
    assert!(prompts[1].starts_with(prompts[0].as_str()) && prompts[1].contains(INVALID_VERIFICATION_ISSUES), "{}", prompts[1]);
    let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.issues.len(), 1);
    assert!(verdict.issues[0].file.is_empty());
}

/// GH #2969: a rejection that does not say what it checked reads as complete.
/// Three planted defects and the clean areas are recorded in one verdict.
#[test]
fn a_rejection_records_only_with_every_review_area_gh_2969() {
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    env.set("CAS_ROOT", &root);
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    core.open_agent_store().unwrap().register(&owner).unwrap();
    let finding = |line: u32| serde_json::json!({"file":"src/send.rs", "line":line, "category":"stale state",
        "impact":"correctness", "problem":format!("Sends the old quote {line}"),
        "triage":{"reach":"main", "repro":"edit the quote after queueing it"}});
    let issues = serde_json::json!([finding(3), finding(9), finding(27)]).to_string();
    let partial = serde_json::json!({"criterion 1":"findings"});
    let whole = serde_json::json!({"criterion 1":"findings", "criterion 2":"clean", "risk concurrency":"findings"});
    let answer = |status: &str, coverage: Option<&serde_json::Value>| serde_json::json!({"status":status,
        "summary":"reviewed", "issues":if status == "rejected" { issues.as_str() } else { "[]" }, "coverage":coverage});
    let judged = |coverage: Option<&serde_json::Value>, approach: serde_json::Value| { let mut verdict = answer("rejected", coverage); verdict["approach"] = approach; verdict };
    let (why, simplest) = ("Every kept row is old evidence", "Name the row in the error");
    use VerificationStatus::{Approved, Rejected, SupervisorCall};
    for (id, answers, expected) in [
        ("cas-2969-absent", vec![answer("rejected", None), answer("rejected", Some(&whole))], Rejected),
        ("cas-2969-partial", vec![answer("rejected", Some(&partial)), answer("rejected", Some(&whole))], Rejected),
        // cas-1182: a second rejection also judges the approach; an approval owes nothing.
        ("cas-1182-repeat", vec![judged(Some(&whole), serde_json::json!({"stands":false})),
            judged(Some(&whole), serde_json::json!({"stands":false, "why":why, "simplest":simplest}))], Rejected),
        // Codex is never asked for coverage (cas-416f), but still judges the approach.
        ("cas-1182-repeat-codex", vec![judged(None, serde_json::json!({"stands":false})),
            judged(None, serde_json::json!({"stands":false, "why":why, "simplest":simplest}))], Rejected),
        ("cas-1182-repeat-approved", vec![answer("approved", None)], Approved),
        ("cas-2969-approved", vec![answer("approved", None)], Approved),
        ("cas-2969-statusless", vec![serde_json::json!({"summary":"reviewed"}), answer("approved", None)], Approved),
        ("cas-2969-call", vec![answer("supervisor_call", None)], SupervisorCall),
        // cas-416f: Codex keeps the wording that never asks for coverage, in both prompt modes.
        ("cas-416f-codex", vec![answer("rejected", None)], Rejected),
        ("cas-416f-codex-full", vec![answer("rejected", None)], Rejected),
    ] {
        let codex = id.contains("codex");
        if id == "cas-416f-codex-full" { std::fs::write(root.join("config.toml"), "[verification]\ncriteria_only = false\n").unwrap(); }
        let mut task = Task::new(id.into(), "Send the current quote".into());
        task.acceptance_criteria = "1. The sent quote is current. 2. A cancelled quote is never sent.".into();
        task.risk = vec![cas_types::TaskRisk::Concurrency];
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let repeat = id.starts_with("cas-1182-repeat");
        if repeat {
            let mut earlier = Verification::new(format!("ver-{id}"), task.id.clone());
            earlier.status = Rejected;
            core.open_verification_store().unwrap().add(&earlier).unwrap();
        }
        let directory = root.join("verification-runs").join(&dispatch.id);
        std::fs::create_dir_all(&directory).unwrap();
        let rounds = answers.len();
        let mut answers = answers.into_iter();
        let prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = prompts.clone();
        launch_with_runner(&core, &task, &dispatch, directory.join("verdict.json"), move |_, prompt, output| {
            let cli = if codex { cas_mux::SupervisorCli::Codex } else { cas_mux::SupervisorCli::Claude };
            let input = prompt.write_for(cli, output)?;
            seen.lock().unwrap().push(std::fs::read_to_string(input).map_err(|e| e.to_string())?);
            let mut run = Command::new("true").output().map_err(|e| e.to_string())?;
            run.stdout = answers.next().ok_or("the verifier was asked again")?.to_string().into_bytes();
            Ok((HarnessRun::Exited(run), None))
        }).unwrap().unwrap().join().unwrap();

        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), rounds, "{id}");
        let (text, shared) = if id == "cas-416f-codex-full" {
            (crate::builtins::ReviewerText::FullVerifier, include_str!("../../../crates/cas-mcp-server/src/tools/core/workflow/premerge_verification/full_prompt/task-verifier.body.md"))
        } else {
            (crate::builtins::ReviewerText::CriteriaVerifier, include_str!("../builtins/agents/task-verifier.body.md"))
        };
        let own = if codex { crate::builtins::codex_reviewer_text(text, shared).unwrap() } else { shared.to_owned() };
        assert_ne!(own == shared, codex, "{id}: only Codex has its own wording");
        assert!(prompts[0].starts_with(&own), "{id}");
        let inputs = prompts[0].lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("review").is_some()).unwrap();
        assert_eq!(inputs.get("review_areas").is_none(), codex, "{id}");
        if codex {
            let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            assert_eq!((verdict.status, verdict.blocking_count()), (Rejected, 3), "{id}");
            if !repeat { continue; }
        }
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
        assert_eq!(verdict.status, expected, "{id}");
        if repeat && expected == Rejected {
            let refusal = prompts[1].strip_prefix(prompts[0].as_str()).unwrap();
            let refusal = refusal.split_once("Your refused output").unwrap().0;
            assert!(prompts[0].contains(APPROACH_REVIEW), "{id}");
            assert!(refusal.contains(VERDICT_APPROACH_REQUIRED), "{id}: {refusal}");
            assert!(!refusal.contains(VERDICT_COVERAGE_REQUIRED), "{id}: {refusal}");
            let missing: Vec<_> = refusal.split_once("Missing: [").unwrap().1.split_once(']').unwrap().0
                .split(", ").map(|part| part.split(' ').next().unwrap()).collect();
            assert_eq!(missing, ["why", "simplest"], "{id}: {refusal}");
            assert!(verdict.summary.contains(why) && verdict.summary.contains(simplest), "{id}: {}", verdict.summary);
        } else if expected == Rejected {
            let refusal = prompts[1].strip_prefix(prompts[0].as_str()).unwrap();
            assert!(refusal.contains(VERDICT_COVERAGE_REQUIRED), "{id}: {refusal}");
            let named = ["criterion 2", "risk concurrency"].iter().filter(|area| refusal.contains(**area)).count();
            assert_eq!(named, 2, "{id}: {refusal}");
            assert_eq!(verdict.blocking_count(), 3, "{id}");
            assert!(verdict.summary.contains("criterion 2: clean"), "{id}: {}", verdict.summary);
        }
    }
}

/// cas-3857 (2026-12-07): the verifier crashed with model_not_found on a
/// ChatGPT account whose catalogue lacks its model. It now runs the next
/// listed registry model and names the model it replaced.
#[test]
fn verifier_runs_the_next_listed_model_when_the_account_lacks_its_recipe_cas_3857() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
    let mut account = crate::account_selection::tests::row(crate::accounts::Provider::Codex, "review", 6, 30.0, 10.0);
    account.folder = home.path().to_path_buf();
    let catalogue = |slugs: &[&str]| std::fs::write(home.path().join("models_cache.json"), serde_json::json!({
        "fetched_at": chrono::Utc::now(), "client_version": "99.0.0",
        "models": slugs.iter().map(|slug| serde_json::json!({"slug": slug})).collect::<Vec<_>>(),
    }).to_string()).unwrap();
    let installed = || Some("codex-cli 99.0.0".to_string());

    let recipe = cas_factory::reviewer_recipe_for_cli(cas_mux::SupervisorCli::Codex).unwrap().model.clone();

    catalogue(&["gpt-6-sol", "gpt-6-astra", "gpt-5.6-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok(("gpt-6-sol".to_string(), Some(recipe.clone()))));
    catalogue(&["gpt-6.1-sol", "gpt-6-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok(("gpt-6.1-sol".to_string(), Some(recipe.clone()))));
    catalogue(&["gpt-6.2-sol", "gpt-6.1-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok(("gpt-6.2-sol".to_string(), Some(recipe.clone()))));
    catalogue(&[&recipe, "gpt-6.1-sol"]);
    assert_eq!(codex_verifier_model(&Default::default(), &account, &installed), Ok((recipe.clone(), None)));
    catalogue(&["gpt-6-astra"]);
    assert!(codex_verifier_model(&Default::default(), &account, &installed).is_err());
}

#[test]
fn verifier_dispatch_references_flow_md_and_invalidates_digest_cas_60ea() {
    use cas_store::VerificationStore;

    let mut env = TestEnvGuard::temp_home();
    let (dir, core, owner, mut rows) = contention_fixture(&["cas-60ea-verifier"]);
    env.set("CAS_ROOT", &core.cas_root);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let repo = dir.path();
    let run = |args: &[&str]| crate::mcp_app_tests::premerge_verification::run(repo, args);
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    let commit = |file: &str, text: &str| {
        crate::mcp_app_tests::premerge_verification::commit_file(repo, file, text, "fixture")
    };
    let base = commit("src/flow.rs", "pub fn step() -> bool { false }\n");
    let head = commit("src/flow.rs", "pub fn step() -> bool { true }\n");
    let (mut task, mut dispatch) = rows.pop().unwrap();
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(head.clone());
    task.deliverables.parked_branch = Some("main".into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget {
            repo_selector: "project:fixture".into(),
            target_branch: "main".into(),
        },
        branch: "main".into(),
        assignee: owner.id.clone(),
        base_sha: base,
    });
    core.open_task_store().unwrap().update(&task).unwrap();
    dispatch.repository = Some(RepositoryProofBoundary {
        repository_root: repo.to_string_lossy().into_owned(),
        worktree_root: repo.to_string_lossy().into_owned(),
        head_commit: head.clone(),
        state_digest: String::new(),
        target_branch: None,
        anchor_commits: vec![head.clone()],
        peer_premerge: None,
    });
    let parse_inputs = |rendered: &str| {
        rendered
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("review").is_some())
            .unwrap()
    };

    let digest_without = context_digest(&core.cas_root, &task).unwrap();
    let prompt_without = prompt(&core, &task, &dispatch).unwrap();
    let inputs_without = parse_inputs(&prompt_without);
    assert!(inputs_without["flow_evidence"].is_null(), "{inputs_without}");
    assert!(!prompt_without.contains("FLOW.md"), "{prompt_without}");

    let evidence_dir = crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::task_evidence_dir(
        &core.cas_root,
        &task,
    ).unwrap();
    std::fs::create_dir_all(&evidence_dir).unwrap();
    let flow_path = evidence_dir.join("FLOW.md");
    std::fs::write(
        &flow_path,
        "| Outcome | Required result | Code line |\n| --- | --- | --- |\n| Retry | Refuse without table | src/flow.rs:1 |\n",
    ).unwrap();

    let digest_with = context_digest(&core.cas_root, &task).unwrap();
    assert_ne!(digest_without, digest_with);
    let prompt_with = prompt(&core, &task, &dispatch).unwrap();
    let inputs_with = parse_inputs(&prompt_with);
    assert_eq!(inputs_with["flow_evidence"]["name"], "FLOW.md");
    assert_eq!(inputs_with["flow_evidence"]["path"], flow_path.to_string_lossy().as_ref());
    assert!(prompt_with.contains("FLOW.md"), "{prompt_with}");
    assert!(prompt_with.contains(&flow_path.display().to_string()), "{prompt_with}");

    // Delta re-review mode also carries FLOW.md.
    let mut rejected = Verification::new("ver-60ea-delta".into(), task.id.clone());
    rejected.status = VerificationStatus::Rejected;
    rejected.dispatch_id = Some(dispatch.id.clone());
    rejected.provenance = VerificationProvenance::SupervisorDirect;
    rejected.agent_id = Some(owner.id.clone());
    rejected.issuer_agent_id = Some(owner.id.clone());
    rejected.issues.push(cas_types::VerificationIssue::new(
        "src/flow.rs".into(),
        "correctness".into(),
        "Missing edge".into(),
    ));
    core.open_verification_store().unwrap().add(&rejected).unwrap();
    cas_store::request_changes_for_parked_delivery(&core.cas_root, &task.id, &owner.id, "Repair").unwrap();
    let next = commit("src/flow.rs", "pub fn step() -> bool { !false }\n");
    let mut task = core.open_task_store().unwrap().get(&task.id).unwrap();
    task.deliverables.factory_branch_anchor = Some(next.clone());
    task.notes.push_str("\n\n[2026-12-22 08:00] Fixed waits kept in tests\n- a.spec.ts:5 waitForTimeout: wall time\n\n[G-180]");
    core.open_task_store().unwrap().update(&task).unwrap();
    let mut proof = dispatch.repository.clone().unwrap();
    proof.head_commit = next.clone();
    proof.anchor_commits = vec![next];
    let delta_dispatch = cas_store::create_verification_dispatch_bound(
        &core.cas_root,
        &task.id,
        &owner.id,
        &owner.id,
        &cas_types::VerificationProofBoundary::task_at(proof),
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    ).unwrap();
    let delta_prompt = prompt(&core, &task, &delta_dispatch).unwrap();
    let delta_inputs = parse_inputs(&delta_prompt);
    assert_eq!(delta_inputs["review"]["mode"], "delta");
    assert_eq!(delta_inputs["flow_evidence"]["name"], "FLOW.md");
    assert!(delta_inputs["task"]["test_smells"].as_str().unwrap().contains("a.spec.ts:5 waitForTimeout: wall time"), "{delta_inputs}");
    assert_eq!(delta_inputs["flow_evidence"]["path"], flow_path.to_string_lossy().as_ref());
    assert!(delta_prompt.contains("FLOW.md"), "{delta_prompt}");
}
