use super::*;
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
        let run = |args: &[&str]| super::super::tests::run(repo, args);
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::create_dir_all(repo.join("src/review")).unwrap();
        let commit = |file: &str, text: &str| super::super::tests::commit_file(repo, file, text, "fixture");
        let base = commit("src/consumer.rs", "fn caller() { crate::review::apply(); }\n");
        let head = commit("src/review/policy.rs", "pub fn apply() -> bool { false }\n");
        let (mut task, mut dispatch) = rows.pop().unwrap();
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.acceptance_criteria = "Apply review policy".into();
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
        assert_eq!(input["supervisor_decisions"], serde_json::json!([ruling]), "{change}");
        // Only a delivery that reaches guard code is Tier 2 (adversarial evidence owed).
        assert_eq!(input["verification_tier"], if change == "guard" { 2 } else { 1 }, "{change}");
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
        tasks.update(&owner).unwrap();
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

#[cfg(target_os = "linux")]
#[test]
fn merge_retry_replaces_only_a_failed_or_stalled_verifier_gh_2023_gh_2325() {
    for case in ["harness-failure", "stalled", "legacy-stalled", "heartbeat", "lane"] {
        merge_retry(case);
    }
}

#[cfg(target_os = "linux")]
fn age_claim(root: &Path, claim: &VerificationDispatch, by: chrono::Duration) {
    let aged = |at: &str| (chrono::DateTime::parse_from_rfc3339(at).unwrap() - by).to_rfc3339();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    for (table, key, id, columns) in [
        ("verification_dispatches", "id", Some(&claim.id), &["requested_at", "deadline_at"][..]),
        ("verification_capabilities", "id", claim.capability_id.as_ref(), &["issued_at", "expires_at", "bound_at"][..]),
        ("verification_handoffs", "capability_id", claim.capability_id.as_ref(), &["created_at", "bound_at"][..]),
        ("agents", "id", claim.verifier_agent_id.as_ref(), &["registered_at", "last_heartbeat"][..]),
    ] {
        for column in columns {
            let at: String = conn.query_row(
                &format!("SELECT {column} FROM {table} WHERE {key}=?1"), [id], |row| row.get(0),
            ).unwrap();
            conn.execute(&format!("UPDATE {table} SET {column}=?2 WHERE {key}=?1"),
                rusqlite::params![id, aged(&at)]).unwrap();
        }
    }
    let checkout = Path::new(&claim.repository.as_ref().unwrap().worktree_root)
        .parent().unwrap().join("owner.json");
    let mut owner: serde_json::Value = serde_json::from_slice(&std::fs::read(&checkout).unwrap()).unwrap();
    for field in ["created_at", "last_used_at"] {
        owner[field] = aged(owner[field].as_str().unwrap()).into();
    }
    std::fs::write(&checkout, owner.to_string()).unwrap();
}

#[cfg(target_os = "linux")]
fn merge_retry(case: &'static str) {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let run = |args: &[&str]| super::super::tests::run(repo, args);
    run(&["init", "-q", "-b", "epic/train"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
    std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
    super::super::tests::commit_file(repo, "README.md", "base\n", "base");
    let lane = root.join("worktrees/worker");
    run(&["worktree", "add", "-q", "-b", "factory/worker", lane.to_str().unwrap()]);
    let source = super::super::tests::commit_file(&lane, "README.md", "delivery\n", "delivery");
    env.set("CAS_ROOT", &root);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let daemon = crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
        cas_root: root.clone(),
        ..Default::default()
    });
    let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
    let mut owner = cas_types::Agent::new_with_role(
        "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
    );
    owner.factory_session = Some("gh-2023".into());
    owner.machine_id = Some(cas_types::Agent::get_or_generate_machine_id());
    core.open_agent_store().unwrap().register(&owner).unwrap();
    core.bind_agent_identity(owner.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
    let mut task = Task::new("cas-2023-retry".into(), "Retry after harness failure".into());
    task.status = cas_types::TaskStatus::AwaitingMerge;
    task.depth = cas_types::TaskDepth::Deep;
    task.assignee = Some("worker".into());
    task.deliverables.factory_branch_anchor = Some(source);
    task.deliverables.parked_branch = Some("factory/worker".into());
    core.open_task_store().unwrap().add(&task).unwrap();
    let socket = gui_socket_path("gh-2023");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let serve_launch = |attempt: usize, expected_dispatch: &str| {
        let mut ready = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        assert!(unsafe { libc::poll(&mut ready, 1, 10000) } > 0, "{case}: launch {attempt}");
        let (mut client, _) = listener.accept().unwrap();
        client.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        client.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        client.write_all(&encode_message(&DaemonMessage::Welcome {
            session_name: "gh-2023".into(),
            state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                epic_title: None, cols: 80, rows: 24 },
            scrollback: None, protocol_version: PROTOCOL_VERSION,
            capabilities: local_gui_capabilities(), pane_bootstrap: vec![],
            supervisor_commands: Vec::new(),
        }).unwrap()).unwrap();
        let mut header = [0; FRAME_HEADER_SIZE];
        client.read_exact(&mut header).unwrap();
        let mut body = vec![0; decode_length(&header)];
        client.read_exact(&mut body).unwrap();
        let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
        else {
            panic!("unexpected factory control");
        };
        assert_eq!(dispatch_id, expected_dispatch, "{case}");
        let harness_fails = case == "harness-failure" && attempt == 1;
        let output = root.join("verification-runs").join(&dispatch_id)
            .join(format!("attempt-{attempt}")).join("verdict.json");
        std::fs::create_dir_all(output.parent().unwrap()).unwrap();
        let (resume, provider_held) = std::sync::mpsc::channel::<()>();
        let started = super::factory_launch::launch_with(&root, "gh-2023", &dispatch_id,
            |core, task, dispatch| launch_with_preparation(core, task, dispatch, output, move |_| {
                if harness_fails {
                    let mut harness = Command::new("sh");
                    harness.args(["-c", "exit 1"]);
                    return Ok((harness, None));
                }
                provider_held.recv().ok();
                Err("provider released".into())
            }));
        client.write_all(&encode_message(&match &started {
            Ok(_) => DaemonMessage::VerifierLaunched { dispatch_id },
            Err(message) => DaemonMessage::Error {
                message: message.clone(), client_ref: Some(dispatch_id),
            },
        }).unwrap()).unwrap();
        started.unwrap().map(|review| (review, resume))
    };

    assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").is_err());
    let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
    let (first, resume_first) = serve_launch(1, &dispatch.id).expect("the first request claims the dispatch");
    let stalled = if case == "harness-failure" {
        first.join().unwrap();
        None
    } else {
        let claimed = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        assert_eq!(claimed.state, cas_types::VerificationDispatchState::Claimed);
        assert!(owns(&root, &claimed));
        age_claim(&root, &claimed, chrono::Duration::minutes(11));
        let child = claimed.verifier_agent_id.unwrap();
        match case {
            "legacy-stalled" => {
                rusqlite::Connection::open(root.join("cas.db")).unwrap()
                    .execute("UPDATE agents SET machine_id=NULL WHERE id=?1", [&child]).unwrap();
            }
            "heartbeat" => core.open_agent_store().unwrap().heartbeat(&child).unwrap(),
            "lane" => drop(crate::factory_review_scratch::create(
                &root, repo, &task.id, Some(&dispatch.id),
                &dispatch.repository.as_ref().unwrap().head_commit,
            ).unwrap()),
            _ => {}
        }
        Some(first)
    };
    let before = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
    assert_eq!(before.state, if stalled.is_some() {
        cas_types::VerificationDispatchState::Claimed
    } else {
        cas_types::VerificationDispatchState::Pending
    });

    let held = core
        .prepare_premerge_verification(&task, repo, "factory/worker", "epic/train")
        .err()
        .expect("an unreviewed delivery stays held");

    let second = serve_launch(2, &dispatch.id);
    let after = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
    let count = |sql: &str| -> i64 {
        rusqlite::Connection::open(root.join("cas.db")).unwrap()
            .query_row(sql, [&dispatch.id], |row| row.get(0)).unwrap()
    };
    let recoveries = count("SELECT COUNT(*) FROM events WHERE json_extract(metadata,'$.code')='expired_verifier_claim_recovered' AND json_extract(metadata,'$.dispatch_id')=?1");
    let claims = count("SELECT COUNT(*) FROM verification_capabilities WHERE dispatch_id=?1 AND verifier_agent_id IS NOT NULL");
    if matches!(case, "heartbeat" | "lane") {
        assert!(second.is_none(), "{case}");
        assert_eq!(serde_json::to_value(&after).unwrap(), serde_json::to_value(&before).unwrap(), "{case}");
        assert_eq!((recoveries, claims), (0, 1), "{case}");
        assert_eq!(super::super::queued_dispatch(&held), Some(dispatch.id.as_str()), "{case}: {held:?}");
        drop(resume_first);
        stalled.unwrap().join().unwrap();
        return;
    }
    assert_eq!(
        held.data.as_ref().map(|data| data["reason"].clone()),
        Some(serde_json::json!("verifier_replacement_scheduled")),
        "{case}: {held:?}"
    );
    let (replacement, finish) = second.expect("the retry's request claims the released dispatch");
    assert_eq!((&after.id, &after.repository), (&dispatch.id, &dispatch.repository), "{case}");
    assert_eq!(after.state, cas_types::VerificationDispatchState::Claimed, "{case}");
    assert!(after.verifier_agent_id.is_some() && after.verifier_agent_id != before.verifier_agent_id, "{case}");
    assert_eq!((recoveries, claims), (i64::from(stalled.is_some()), 2), "{case}");
    if let Some(stalled) = stalled {
        drop(resume_first);
        stalled.join().unwrap();
        let kept = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        assert_eq!(serde_json::to_value(&kept).unwrap(), serde_json::to_value(&after).unwrap(), "{case}");
    }
    drop(finish);
    replacement.join().unwrap();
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

/// cas-4fd6: the retry class comes from the code the daemon names, read
/// through the real request, not from words in the message. A NotLive owner
/// and an old daemon are never retried; six contention refusals still leave
/// the first attempt, then an exact-dispatch mismatch is terminal; a
/// transient failure whose text merely mentions a permanent code is retried.
#[cfg(target_os = "linux")]
#[test]
fn launch_retry_class_is_the_daemons_code_not_its_text_cas_4fd6() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
    use std::io::{Read, Write};
    let _env = TestEnvGuard::temp_home();
    let owner = "verifier_factory_owner: live registered supervisor required (agent a is supervisor with status Shutdown)";
    let busy = "verifier_factory_store_busy: held";
    let mut cases: Vec<(&str, Vec<Option<&str>>, Result<(), u32>)> = vec![
        ("owner", vec![Some(owner)], Err(1)),
        ("old-daemon", vec![None], Err(1)),
        ("text-only", vec![Some("verifier_factory_launch_failed: see verifier_factory_scope"); 4], Err(4)),
    ];
    let mut contended = vec![Some(busy); 6];
    contended.push(Some("verifier_handoff_not_active: vdispatch-test"));
    cases.push(("contended", contended, Err(1)));
    for (session, replies, expected) in cases {
        let socket = gui_socket_path(session);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let connections = replies.len();
        let daemon = std::thread::spawn(move || {
            for reply in replies {
                let (mut client, _) = listener.accept().unwrap();
                let capabilities = if reply.is_some() { local_gui_capabilities() } else { vec![] };
                client.write_all(&encode_message(&DaemonMessage::Welcome {
                    session_name: session.into(),
                    state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                        epic_title: None, cols: 80, rows: 24 },
                    scrollback: None, protocol_version: PROTOCOL_VERSION,
                    capabilities, pane_bootstrap: vec![],
                    supervisor_commands: Vec::new(),
                }).unwrap()).unwrap();
                let Some(message) = reply else { continue };
                let mut header = [0; FRAME_HEADER_SIZE];
                client.read_exact(&mut header).unwrap();
                let mut body = vec![0; decode_length(&header)];
                client.read_exact(&mut body).unwrap();
                let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
                else { panic!("unexpected factory control") };
                client.write_all(&encode_message(&DaemonMessage::Error {
                    message: message.into(), client_ref: Some(dispatch_id),
                }).unwrap()).unwrap();
            }
        });
        let attempts = std::cell::Cell::new(0);
        let result = request_with_retry(4, std::time::Duration::ZERO, std::time::Duration::from_secs(5), || {
            attempts.set(attempts.get() + 1);
            super::factory_launch::request(session, "vdispatch-test")
        });
        assert_eq!(result.map_err(|(spent, _)| spent), expected, "{session}");
        assert_eq!(attempts.get() as usize, connections, "{session}: one connection per attempt");
        daemon.join().unwrap();
    }
}

/// cas-7caf (GH2241): on a loaded Mac the daemon took longer than the
/// request's response deadline, the timed-out socket read surfaced as
/// "Resource temporarily unavailable (os error 35)", and four attempts gave
/// up while the daemon went on to launch the verifier anyway. A busy daemon
/// is contention: the request waits and asks again, spending no attempt,
/// and the replay sees the launch the daemon finished meanwhile.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_slower_than_the_response_deadline_is_waited_for_cas_7caf() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
        ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
        decode_length, encode_message, gui_socket_path, local_gui_capabilities,
    };
    use std::io::{Read, Write};
    let _env = TestEnvGuard::temp_home();
    let session = "slow-daemon";
    let socket = gui_socket_path(session);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let daemon = std::thread::spawn(move || {
        let mut held = Vec::new();
        for answer in [false, true] {
            let (mut client, _) = listener.accept().unwrap();
            client.write_all(&encode_message(&DaemonMessage::Welcome {
                session_name: session.into(),
                state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                    epic_title: None, cols: 80, rows: 24 },
                scrollback: None, protocol_version: PROTOCOL_VERSION,
                capabilities: local_gui_capabilities(), pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            }).unwrap()).unwrap();
            let mut header = [0; FRAME_HEADER_SIZE];
            client.read_exact(&mut header).unwrap();
            let mut body = vec![0; decode_length(&header)];
            client.read_exact(&mut body).unwrap();
            let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
            else { panic!("unexpected factory control") };
            if answer {
                client.write_all(&encode_message(&DaemonMessage::VerifierLaunched { dispatch_id })
                    .unwrap()).unwrap();
            } else {
                held.push(client); // busy: no answer before the deadline
            }
        }
    });
    let connections = std::cell::Cell::new(0);
    let result = request_with_retry(1, std::time::Duration::ZERO, std::time::Duration::from_secs(60), || {
        connections.set(connections.get() + 1);
        super::factory_launch::request(session, "vdispatch-test")
    });
    assert_eq!(result, Ok(()));
    assert_eq!(connections.get(), 2, "the deadline costs a wait, not the only attempt");
    daemon.join().unwrap();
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
    launch_with_runner(&core, &task, &dispatch, directory.join("verdict.json"), move |_, input, _| {
        seen.lock().unwrap().push(std::fs::read_to_string(input).map_err(|e| e.to_string())?);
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

/// cas-aeda replays cas-bf95 (Dec 4 3:48 PM ET): the daemon-owned review
/// was still working when the deadline read at launch killed it, and its
/// review was lost. A review whose output grows now runs past that
/// deadline and records its verdict; a silent review, and one at the
/// ceiling, are still stopped at their deadline before they print one.
#[test]
fn a_progressing_daemon_review_outlives_its_launch_deadline_until_the_ceiling_cas_aeda() {
    use crate::mcp::tools::core::workflow_bindings::test_fixtures::DISPATCH_CEILING;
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
    let verdict = r#"echo '{"status":"error","summary":"late review"}'"#;
    // (task, seconds until the launch deadline, request already at the ceiling, harness)
    let cases = [
        ("cas-aeda-progressing", 3, false, format!("echo reviewing >&2; sleep 5; {verdict}")),
        ("cas-aeda-stalled", 2, false, format!("sleep 5; {verdict}")),
        ("cas-aeda-ceiling", 2, true,
            format!("i=0; while [ $i -lt 25 ]; do echo reviewing >&2; sleep 0.2; i=$((i+1)); done; {verdict}")),
    ];
    let launched = cases.map(|(id, seconds, at_ceiling, script)| {
        let task = Task::new(id.into(), id.into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, &owner.id, &owner.id,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let directory = root.join("verification-runs").join(&dispatch.id);
        std::fs::create_dir_all(&directory).unwrap();
        let (db, dispatch_id) = (root.join("cas.db"), dispatch.id.clone());
        let handle = launch_with_preparation(&core, &task, &dispatch, directory.join("verdict.json"), move |_| {
            // The launch deadline starts with the harness, so building the
            // prompt cannot use it up.
            let deadline = chrono::Utc::now() + chrono::Duration::seconds(seconds);
            let requested = at_ceiling.then(|| (deadline - DISPATCH_CEILING).to_rfc3339());
            rusqlite::Connection::open(db).unwrap().execute(
                "UPDATE verification_dispatches SET deadline_at = ?2, requested_at = COALESCE(?3, requested_at) WHERE id = ?1",
                rusqlite::params![dispatch_id, deadline.to_rfc3339(), requested],
            ).unwrap();
            let mut command = Command::new("sh");
            command.arg("-c").arg(&script);
            Ok((command, None))
        }).unwrap().expect("the verifier was launched");
        (dispatch.id, directory, handle)
    });
    let [progressing, stalled, ceiling] = launched.map(|(id, directory, handle)| {
        handle.join().unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&root, &id).unwrap();
        let read = |name: &str| std::fs::read_to_string(directory.join(name)).unwrap();
        (verdict, read("harness.stdout"), read("harness.log"))
    });
    assert!(progressing.0.is_some(), "a progressing review records its verdict after its launch deadline");
    assert_eq!((stalled.0.is_none(), stalled.1.as_str()), (true, ""), "a silent review is stopped at its deadline");
    assert!(!ceiling.2.is_empty(), "the ceiling review was progressing");
    assert_eq!((ceiling.0.is_none(), ceiling.1.as_str()), (true, ""), "no extension passes the ceiling");
}

/// cas-3857 (2026-12-07): the verifier crashed with model_not_found on a
/// ChatGPT account whose catalogue lacks its model. It now runs the next
/// listed registry model and names the model it replaced. cas-1c89: the
/// verifier is gpt-6.3-astra; a catalogue without it keeps the stock gpt-6.1-sol.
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

    catalogue(&["gpt-6-sol", "gpt-6-astra", "gpt-5.6-sol"]);
    assert_eq!(codex_verifier_model(&account, &installed), Ok(("gpt-6-sol".to_string(), Some("gpt-6.3-astra".to_string()))));
    catalogue(&["gpt-6.1-sol", "gpt-6-sol"]);
    assert_eq!(codex_verifier_model(&account, &installed), Ok(("gpt-6.1-sol".to_string(), Some("gpt-6.3-astra".to_string()))));
    catalogue(&["gpt-6.3-astra", "gpt-6.1-sol"]);
    assert_eq!(codex_verifier_model(&account, &installed), Ok(("gpt-6.3-astra".to_string(), None)));
    catalogue(&["gpt-6-astra"]);
    assert!(codex_verifier_model(&account, &installed).is_err());
}

#[test]
fn automatic_verifier_records_exact_dispatch_without_hand_launch_cas_381f() {
    let child = std::env::var_os("CAS_TEST_PREMERGE_ACCOUNT_CHILD").is_some();
    let mut env = TestEnvGuard::temp_home();
    // cas-3f0a: the review broker binds the real GUI socket path,
    // HOME/.cas/factory-<session>.gui.sock (ui/factory/session.rs:252).
    // Production refuses an over-long one at startup (validate_daemon_start,
    // session.rs:238); the fixture's HOME under the capped runner's deep
    // TMPDIR exceeds macOS SUN_LEN, so HOME is a short alias of it.
    let socket_home = crate::test_paths::short_socket_tempdir();
    let home_alias = socket_home.path().join("h");
    std::os::unix::fs::symlink(env.home(), &home_alias).unwrap();
    env.set("HOME", &home_alias);
    let bin = env.home().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    env.set("CAS_TEST_HUB_PATH", &bin);
    env.remove("CODEX_HOME");
    // cas-c386: the default home is logged out and the logged-in account
    // has no usage yet, so no account is recommended on capacity alone.
    std::fs::create_dir_all(env.home().join(".codex")).unwrap();
    let account = env.home().join(".codex-review");
    std::fs::create_dir_all(account.join("sessions")).unwrap();
    std::fs::write(account.join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
    use std::os::unix::fs::PermissionsExt;
    let script = bin.join("codex");
    std::fs::write(
        &script,
        r#"#!/bin/sh
[ "$1" = --version ] && { echo 'codex-cli 0.174.0'; exit 0; }
codex_home=${CODEX_HOME:-"$HOME/.codex"}
if [ "$1" = login ]; then
    [ -f "$codex_home/auth.json" ] || exit 1
    echo 'Logged in using ChatGPT'
    exit 0
fi
if [ "$1" = exec ] && [ -n "$CAS_TEST_VERIFIER_ACCOUNTS" ]; then
    printf '%s\n' "${codex_home##*/}" >> "$CAS_TEST_VERIFIER_ACCOUNTS"
    if [ "${codex_home##*/}" = .codex ] || [ "$CAS_TEST_VERIFIER_STATUS" = all_exhausted ]; then
        echo 'ERROR: Your workspace is out of credits. Add credits to continue.' >&2
        exit 1
    fi
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = late_error ] || [ "$CAS_TEST_VERIFIER_STATUS" = harness_failed ] || [ "$CAS_TEST_VERIFIER_STATUS" = malformed ] || [ "$CAS_TEST_VERIFIER_STATUS" = target_move ] || [ "$CAS_TEST_VERIFIER_STATUS" = no_code ]; then
    while [ ! -f "$CAS_TEST_VERIFIER_GATE" ]; do sleep 0.05; done
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = target_move ] && ! mkdir "$CAS_TEST_VERIFIER_GATE-reviewed" 2>/dev/null; then
    echo '{"status":"supervisor_call","summary":"Review the new target before publication","confidence":0.95,"files_reviewed":"README.md","issues":"[]"}'
    exit 0
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = late_error ]; then
    echo 'Task is already Closed' >&2
    exit 1
fi
if [ "$CAS_TEST_VERIFIER_STATUS" = harness_failed ]; then
    echo 'old diagnostic excluded from bounded tail' >&2
    i=0; while [ "$i" -lt 12 ]; do echo 'retrying transport' >&2; i=$((i+1)); done
    echo '401 Unauthorized: Missing bearer or basic authentication in header' >&2
    exit 1
fi
[ -f "$CODEX_HOME/auth.json" ] || { echo '401 Unauthorized: Missing bearer' >&2; exit 1; }
[ "$CAS_INTERNAL_LLM" = 1 ] && [ -z "$CAS_AGENT_ROLE$CAS_AGENT_ID$CAS_SESSION_ID" ] || exit 2
while [ "$#" -gt 1 ] && [ "$1" != --model ]; do shift; done
expected_model=gpt-6.3-astra
if [ "$CAS_TEST_VERIFIER_STATUS" = narrow_catalogue ]; then
    printf '%s\n' "$2" >> "$CAS_TEST_VERIFIER_ACCOUNTS"
    expected_model=gpt-6-sol
fi
[ "$2" = "$expected_model" ] && [ "$3" = -c ] && [ "$4" = 'model_reasoning_effort="high"' ] || {
    printf 'unexpected verifier route: %s\n' "$*" >&2
    exit 2
}
cat "$CAS_TEST_VERIFIER_RESPONSE"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    // cas-bdde: a logged-in Claude CLI, written before any child runs.
    let claude = bin.join("claude");
    std::fs::write(&claude, r#"#!/bin/sh
[ "$1" = --version ] && { echo '9.9.9 (Claude Code)'; exit 0; }
if [ "$1" = -p ] && [ -n "$CAS_TEST_VERIFIER_ACCOUNTS" ]; then
    account=${CLAUDE_CONFIG_DIR##*/}
    printf '%s\n' "$account" >> "$CAS_TEST_VERIFIER_ACCOUNTS"
    [ "$3" = claude-opus-5-5 ] && [ "$5" = xhigh ] || { printf 'unexpected verifier route: %s\n' "$*" >&2; exit 2; }
    # cas-7323: the spare account answers; every other one is refused. A refusal
    # prints CAS_TEST_CLAUDE_STDOUT and may record CAS_TEST_CLAUDE_RECORD in the
    # run's own session transcript, where Claude Code writes it.
    [ "$account" = .claude-spare ] && { cat "$CAS_TEST_VERIFIER_RESPONSE"; exit 0; }
    if [ -n "$CAS_TEST_CLAUDE_RECORD" ]; then
        while [ "$#" -gt 1 ] && [ "$1" != --session-id ]; do shift; done
        transcripts="$CLAUDE_CONFIG_DIR/projects/$(pwd -P | sed 's/[^A-Za-z0-9]/-/g')"
        mkdir -p "$transcripts" && printf '%s\n' "$CAS_TEST_CLAUDE_RECORD" > "$transcripts/$2.jsonl"
    fi
    default_limit_message="You've hit your limit"
    echo "${CAS_TEST_CLAUDE_STDOUT-$default_limit_message}"
    exit 1
fi
echo '{"loggedIn":true}'
"#)
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    // cas-40040: the read-only sandbox preflight probes `bwrap` on PATH.
    // This test proves dispatch recording, not the host's namespace
    // policy, so the isolated PATH answers the probe as a capable host.
    let bwrap = bin.join("bwrap");
    std::fs::write(&bwrap, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Registry login probes use the CLI on PATH. Isolate that PATH in a
    // child test process, never mutate the library test process's PATH.
    if !child {
        let ambient = env.home().join("ambient-bin");
        std::fs::create_dir_all(&ambient).unwrap();
        let ambient_codex = ambient.join("codex");
        std::fs::write(&ambient_codex, r#"#!/bin/sh
[ "$1" = --version ] && { echo 'codex-cli 0.175.0'; exit 0; }
exec "$CAS_TEST_HUB_PATH/codex" "$@"
"#).unwrap();
        std::fs::set_permissions(&ambient_codex, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path =
            std::env::join_paths([ambient, bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::automatic_verifier_records_exact_dispatch_without_hand_launch_cas_381f"), "--nocapture"])
            .env("PATH", path)
            .env("CAS_TEST_PREMERGE_ACCOUNT_CHILD", "1")
            .output().unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        eprintln!("{}", String::from_utf8_lossy(&result.stderr));
        return;
    }
    for status in [
        "harness_failed",
        "approved",
        "rejected",
        "supervisor_call",
        "malformed",
        "late_error",
        "target_move",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| super::super::tests::run(repo, args);
        run(&["init", "-q", "-b", "epic/train"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.invalid"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        std::fs::write(root.join("config.toml"), "[worktrees]\nenabled = true\n[qa]\nmode = 'batch'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
        super::super::tests::commit_file(repo, "README.md", "heading\n\nbase\n\nfooter\n", "base");
        let lane = root.join("worktrees/worker");
        run(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/worker",
            lane.to_str().unwrap(),
        ]);
        let source =
            super::super::tests::commit_file(&lane, "README.md", "heading\n\ndelivery\n\nfooter\n", "delivery");
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "supervisor");
        let daemon =
            crate::mcp::daemon::EmbeddedDaemon::new(crate::mcp::daemon::EmbeddedDaemonConfig {
                cas_root: root.clone(),
                ..Default::default()
            });
        let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
        let owner = cas_types::Agent::new_with_role(
            "owner".into(),
            "supervisor".into(),
            cas_types::AgentRole::Supervisor,
        );
        core.open_agent_store().unwrap().register(&owner).unwrap();
        core.bind_agent_identity(
            owner.id.clone(),
            crate::mcp::AgentIdentitySource::ServerInternal,
        )
        .unwrap();
        let mut task = Task::new("cas-381f-auto".into(), "Automatic verifier fixture".into());
        // This fixture has a local-only target and no publication remote.
        task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
        task.status = cas_types::TaskStatus::AwaitingMerge;
        task.depth = cas_types::TaskDepth::Deep;
        task.assignee = Some("worker".into());
        task.acceptance_criteria = "Preserve the delivery".into();
        task.notes =
            "Supervisor adversarial note: preserve drafts. Receipt: scoped worker proof."
                .into();
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.parked_close_reason = Some("PASS fixture".into());
        // The delivery lane the approved merge lands on is the parent epic's.
        let mut epic = Task::new("cas-381f-epic".into(), "Train".into());
        epic.task_type = cas_types::TaskType::Epic;
        epic.branch = Some("epic/train".into());
        let tasks = core.open_task_store().unwrap();
        tasks.add(&epic).unwrap();
        tasks.add(&task).unwrap();
        tasks
            .add_dependency(&cas_types::Dependency::new(
                task.id.clone(),
                epic.id.clone(),
                cas_types::DependencyType::ParentChild,
            ))
            .unwrap();
        core.open_worktree_store()
            .unwrap()
            .add(&cas_types::Worktree::new(
                "factory/worker".into(),
                "factory/worker".into(),
                "epic/train".into(),
                lane,
            ))
            .unwrap();
        let response = if status == "malformed" {
            "not a verdict".into()
        } else {
            let verdict_status = if status == "target_move" { "approved" } else { status };
            let issues = if verdict_status == "approved" {
                r#"[{"category":"scope","problem":"Touches shared wiring","severity":"warning"},{"file":null,"category":"scope","problem":"Null file reads the same","severity":"warning"}]"#
            } else {
                "[]"
            };
            let verdict = serde_json::json!({"status": verdict_status, "summary": format!("{status}: operator draft probe"),
                "confidence":0.95,"files_reviewed":"README.md","issues":issues,
                "task_id":"cas-other","dispatch_id":"vdispatch-other", "verifier_capability":"forged",
                "verification_type":"epic", "duration_ms":0}).to_string();
            // cas-2b80b: `claude -p` prints the model's final text, which
            // can lead with prose and fence the object (serde: "expected
            // value at line 1 column 1"). The verdict is the last object.
            if verdict_status == "approved" {
                format!("Review complete; {{draft}} preserved.\n\n```json\n{verdict}\n```\n")
            } else {
                verdict
            }
        };
        let response_path = root.join("provider-response.json");
        std::fs::write(&response_path, response).unwrap();
        let gate = root.join("verifier-gate");
        env.set("CAS_TEST_VERIFIER_GATE", &gate);
        env.set("CAS_TEST_VERIFIER_RESPONSE", &response_path);
        env.set("CAS_TEST_VERIFIER_STATUS", status);
        // cas-f2dc: drive the real merge refusal with automatic review on;
        // the refusal leaves the one running verifier's dispatch in place.
        let held = core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train")
            .err().unwrap_or_else(|| panic!("{status}: an unreviewed delivery cannot merge"));
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id)
            .unwrap()
            .unwrap();
        assert_eq!(super::super::queued_dispatch(&held), Some(dispatch.id.as_str()), "{status}: {held:?}");
        let candidate = candidate_for_dispatch(&root, &dispatch).unwrap().unwrap();
        let directory = std::fs::read_dir(root.join("verification-runs").join(&dispatch.id))
            .unwrap().next().unwrap().unwrap().path();
        let output = directory.join("verdict.json");
        assert!(
            core.emit_premerge_review_handoff(&task, &dispatch)
                .unwrap()
                .is_none(),
            "a retried merge cannot launch a second reviewer"
        );
        if status == "late_error" {
            // The dispatch settles while the verifier is still in flight.
            let tasks = core.open_task_store().unwrap();
            let mut settled = tasks.get(&task.id).unwrap();
            settled.status = cas_types::TaskStatus::Closed;
            tasks.update(&settled).unwrap();
        }
        if status == "target_move" {
            // GH #1837: the approved review is about to finish against an
            // old target. The adjacent edit touches the delivered path,
            // so the stale result cannot approve or publish a new candidate.
            super::super::tests::commit_file(repo, "README.md",
                "new heading\n\nbase\n\nfooter\n", "target moved during review");
        }
        std::fs::write(&gate, "go").unwrap();
        let child_done = || {
            !core.open_agent_store().unwrap().list(None).unwrap().iter().any(|agent| {
                agent.metadata.contains_key(OWNER_KEY)
                    && agent.status == cas_types::AgentStatus::Active
            })
        };
        // The verdict paths finish their merge or notice around the child's
        // exit, so also wait for each status's own end state.
        let settled = || {
            child_done()
                && match status {
                    "approved" => Command::new("git")
                        .current_dir(repo)
                        .args(["merge-base", "--is-ancestor", &source, "epic/train"])
                        .status()
                        .is_ok_and(|s| s.success())
                        && !crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap().is_empty(),
                    "target_move" => cas_store::get_latest_verification_dispatch(&root, &task.id)
                        .unwrap().is_some_and(|latest| latest.id != dispatch.id
                            && cas_store::get_verification_for_dispatch(&root, &latest.id).unwrap()
                                .is_some_and(|verdict| verdict.status == VerificationStatus::SupervisorCall)),
                    "rejected" | "supervisor_call" => !crate::store::open_prompt_queue_store(&root)
                        .unwrap()
                        .peek_all(10)
                        .unwrap()
                        .is_empty(),
                    _ => true,
                }
        };
        for _ in 0..600 {
            if settled() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            settled(),
            "{status}: verifier never finished; child_done={} dispatch={:?} prompts={:?}",
            child_done(),
            cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
            crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap()
        );
        let claimed = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        if status == "target_move" {
            assert_eq!(claimed.state, cas_types::VerificationDispatchState::Invalidated);
            let latest = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_ne!(latest.id, dispatch.id);
            assert_ne!(latest.verifier_agent_id, claimed.verifier_agent_id);
            let verdict = cas_store::get_verification_for_dispatch(&root, &latest.id).unwrap().unwrap();
            assert_eq!(verdict.status, VerificationStatus::SupervisorCall);
            assert_eq!(verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
            assert!(!Command::new("git").current_dir(repo)
                .args(["merge-base", "--is-ancestor", &source, "epic/train"])
                .status().unwrap().success());
            continue;
        }
        if matches!(status, "harness_failed" | "malformed") {
            assert_eq!(claimed.state, cas_types::VerificationDispatchState::Pending);
            assert!(!owns(&root, &claimed));
        } else {
            assert!(owns(&root, &claimed));
        }
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap();
        if matches!(status, "malformed" | "harness_failed" | "late_error") {
            assert!(verdict.is_none(), "failed transport cannot approve");
        } else {
            let verdict = verdict.unwrap_or_else(|| {
                panic!(
                    "{status}: no verdict; output {:?}",
                    crate::store::open_prompt_queue_store(&root)
                        .unwrap()
                        .peek_all(10)
                        .unwrap()
                )
            });
            assert_eq!(verdict.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
            assert_eq!(
                verdict.provenance,
                cas_types::VerificationProvenance::TaskVerifier
            );
            assert_eq!(verdict.agent_id, claimed.verifier_agent_id);
            if status == "approved" {
                assert!(verdict.issues.len() == 2 && verdict.issues.iter().all(|issue|
                    issue.file.is_empty() && issue.location() == "(delivery-level)"), "{:?}", verdict.issues);
            }
        }
        let body = std::fs::read_to_string(output.with_file_name("prompt.txt")).unwrap();
        assert!(body.contains(&candidate.proof.worktree_root));
        assert!(body.contains("preserve drafts"));
        assert!(body.contains("scoped worker proof"));
        // cas-e17a: the verifier reads the evidence where park wrote it.
        let base = crate::config::resolved_factory_artifacts_root(None);
        let [evidence, _] = crate::config::factory_task_artifact_dirs(&root, &base, &task.id);
        assert!(body.contains(&evidence.display().to_string()), "{status}: {}", evidence.display());
        let prompts: Vec<_> = crate::store::open_prompt_queue_store(&root)
            .unwrap()
            .peek_all(20)
            .unwrap()
            .into_iter()
            .filter(|prompt| prompt.summary.as_deref() != Some("epic_close_held"))
            .collect();
        if status == "approved" {
            assert!(
                super::super::tests::run(
                    repo,
                    &["merge-base", "--is-ancestor", &source, "epic/train"]
                )
                .is_empty()
            );
            // GH #2365: the landed merge opens the supervisor's next step,
            // so it wakes it exactly once.
            assert_eq!(prompts.len(), 1, "a landed automatic merge wakes the supervisor once: {prompts:?}");
            assert!(prompts[0].prompt.contains(&dispatch.id), "{prompts:?}");
        } else if status == "late_error" {
            // A late verifier error on a settled dispatch stays silent.
            assert!(prompts.is_empty(), "no recovery notice: {prompts:?}");
        } else {
            assert_eq!(
                prompts.len(),
                1,
                "{status}: exactly one actionable notice: {prompts:?}"
            );
            assert!(
                prompts[0].prompt.contains(match status {
                    // The refused output itself, not just the parse error.
                    "malformed" => "not a verdict",
                    "harness_failed" =>
                        "401 Unauthorized: Missing bearer or basic authentication in header",
                    _ => "operator draft probe",
                }),
                "{status}: {:?}",
                prompts[0]
            );
            if status == "rejected" {
                assert!(!Command::new("git").current_dir(repo)
                    .args(["merge-base", "--is-ancestor", &source, "epic/train"])
                    .status().unwrap().success(), "rejected code never lands");
            }
            if status == "harness_failed" {
                let diagnostics =
                    std::fs::read_to_string(output.with_file_name("harness.log")).unwrap();
                assert!(
                    !prompts[0]
                        .prompt
                        .contains(diagnostics.lines().next().unwrap())
                );
            }
        }
        if status == "supervisor_call" {
            // cas-d5bb / cas-44eb: an answer is context for the verifier,
            // not a supervisor-authored final approval.
            let question = cas_store::get_verification_for_dispatch(&root, &dispatch.id)
                .unwrap().unwrap().summary;
            let answer = "Scope reviewed: preserve drafts and use the existing scoped receipt.";
            std::fs::write(&response_path, serde_json::json!({
                "status":"approved", "summary":"Independent verdict after scope answer",
                "confidence":0.95, "files_reviewed":"README.md", "issues":"[]",
            }).to_string()).unwrap();
            env.set("CAS_TEST_VERIFIER_STATUS", "approved");
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "task_id":task.id, "dispatch_id":dispatch.id,
                "status":"supervisor_call", "summary":answer,
            })).unwrap();
            runtime.block_on(core.cas_verification_add(
                rmcp::handler::server::wrapper::Parameters(request),
            )).unwrap();
            let resumed = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            assert_eq!(resumed.id, dispatch.id);
            assert_ne!(resumed.verifier_agent_id, claimed.verifier_agent_id);
            for _ in 0..600 {
                if settled() { break; }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(settled());
            let final_dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
            let final_verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            assert_eq!(final_dispatch.state, cas_types::VerificationDispatchState::Resolved);
            assert_eq!(final_verdict.status, VerificationStatus::Approved);
            assert_eq!(final_verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
            assert_eq!(final_verdict.agent_id, resumed.verifier_agent_id);
            let conversation = std::fs::read_dir(root.join("verification-runs").join(&dispatch.id))
                .unwrap().map(|entry| entry.unwrap().path().join("prompt.txt"))
                .filter(|path| path != &output.with_file_name("prompt.txt"))
                .map(|path| std::fs::read_to_string(path).unwrap())
                .find_map(|body| body.lines().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find_map(|value| value.get("supervisor_calls").cloned()))
                .unwrap();
            let summaries = conversation.as_array().unwrap().iter()
                .map(|call| call["summary"].as_str().unwrap()).collect::<Vec<_>>();
            assert!(summaries.contains(&question.as_str()));
            assert!(summaries.contains(&answer));
            assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().is_some());
        }
        if status == "harness_failed" {
            let old_child = dispatch.verifier_agent_id.as_deref().unwrap();
            let old_stderr = std::fs::read(output.with_file_name("harness.log")).unwrap();
            std::fs::write(&response_path, serde_json::json!({
                "status":"approved", "summary":"replacement reviewed the candidate",
                "confidence":0.95, "files_reviewed":"README.md", "issues":"[]",
            }).to_string()).unwrap();
            env.set("CAS_TEST_VERIFIER_STATUS", "approved");
            // GH #2135: the first attempt's deadline lapses before the retry,
            // so the replacement must refresh and review the same dispatch.
            rusqlite::Connection::open(root.join("cas.db")).unwrap().execute(
                "UPDATE verification_dispatches SET deadline_at = ?2 WHERE id = ?1",
                rusqlite::params![dispatch.id, (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()],
            ).unwrap();
            // Retry the merge's automatic handoff once, retaining its join
            // handle so completion needs no new timer or polling loop.
            let handle = core.emit_premerge_review_handoff(&task, &claimed).unwrap().unwrap();
            let replacement = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap();
            assert_eq!(replacement.id, dispatch.id);
            assert_ne!(replacement.verifier_agent_id.as_deref(), Some(old_child));
            assert!(core.emit_premerge_review_handoff(&task, &replacement).unwrap().is_none());
            let stale = CasCore::with_daemon(root.clone(), None, core.daemon.clone());
            stale.bind_agent_identity(old_child.into(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
            let request = serde_json::from_value(serde_json::json!({
                "task_id":task.id, "dispatch_id":dispatch.id, "status":"rejected",
                "summary":"stale child's competing verdict", "issues":"[]",
            })).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            assert!(runtime.block_on(stale.cas_verification_add(rmcp::handler::server::wrapper::Parameters(request))).is_err());
            handle.join().unwrap();
            let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            assert_eq!(verdict.status, VerificationStatus::Approved);
            assert_eq!(verdict.agent_id, replacement.verifier_agent_id);
            assert!(core.prepare_premerge_verification(&task, repo, "factory/worker", "epic/train").unwrap().is_some());
            assert_eq!(std::fs::read(output.with_file_name("harness.log")).unwrap(), old_stderr);
        }
        eprintln!(
            "AUTOMATIC_VERIFIER row={status} hand_launches=0 dispatch={} candidate={}",
            dispatch.id, candidate.proof.head_commit
        );
    }
    // GH #1867: a no-code close dispatch has no candidate proof. The same
    // daemon-owned verifier reviews it and records the exact verdict, and
    // the owner hears about either outcome. GH #2383: an approval of a
    // train delivery whose worker blocked on the wait closes it for the
    // train owner; a real gate stays held and is recorded on the task.
    for case in ["approved", "foreign-train", "rejected", "candidate-lane"] {
        let status = if case == "rejected" { "rejected" } else { "approved" };
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        super::super::tests::run(repo, &["init", "-q", "-b", "main"]);
        let root = crate::store::init_cas_dir(dir.path()).unwrap();
        std::fs::write(repo.join(".git/info/exclude"), ".cas\n").unwrap();
        super::super::tests::commit_file(repo, "README.md", "base\n", "base");
        std::fs::write(root.join("config.toml"), "[verification]\nenabled = true\n[worktrees]\nenabled = false\n[qa]\nmode = 'batch'\nevidence_gate = false\n").unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_AGENT_ROLE", "worker");
        env.set("CAS_FACTORY_MODE", "1");
        env.set("CAS_TEST_VERIFIER_STATUS", "no_code");
        let gate = root.join("verifier-gate");
        env.set("CAS_TEST_VERIFIER_GATE", &gate);
        let response = root.join("provider-response.json");
        std::fs::write(&response, serde_json::json!({"status": status,
            "summary": "no-code proof reviewed", "confidence": 0.9,
            "files_reviewed": "", "issues": "[]"}).to_string()).unwrap();
        env.set("CAS_TEST_VERIFIER_RESPONSE", &response);
        let daemon = crate::mcp::daemon::EmbeddedDaemon::new(
            crate::mcp::daemon::EmbeddedDaemonConfig { cas_root: root.clone(), ..Default::default() },
        );
        let core = CasCore::with_daemon(root.clone(), None, Some(std::sync::Arc::new(daemon)));
        let mut owner = cas_types::Agent::new_with_role(
            "owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        owner.factory_session = Some("no-code-session".into());
        core.open_agent_store().unwrap().register(&owner).unwrap();
        let mut worker = cas_types::Agent::new_with_role(
            "worker".into(), "worker".into(), cas_types::AgentRole::Worker,
        );
        worker.factory_session = owner.factory_session.clone();
        core.open_agent_store().unwrap().register(&worker).unwrap();
        core.bind_agent_identity(worker.id.clone(), crate::mcp::AgentIdentitySource::ServerInternal).unwrap();
        let mut candidate_head = None;
        if case == "candidate-lane" {
            use super::super::tests::{commit_file, run};
            run(repo, &["config", "user.name", "Fixture"]);
            run(repo, &["config", "user.email", "fixture@example.invalid"]);
            run(repo, &["checkout", "-q", "-b", "factory/walked"]);
            let walked_tip = commit_file(repo, "walked.rs", "delivery\n", "delivery");
            run(repo, &["checkout", "-q", "main"]);
            let mut walked = Task::new("cas-8d35-walked".into(), "Walked delivery".into());
            walked.status = cas_types::TaskStatus::AwaitingMerge;
            walked.deliverables.factory_branch_anchor = Some(walked_tip);
            core.open_task_store().unwrap().add(&walked).unwrap();
            let preparer = CasCore::with_daemon(root.clone(), None, None);
            preparer.set_agent_id_for_testing(owner.id.clone());
            let candidate = preparer.build_verification_candidate_sync(
                &walked, repo, "factory/walked", "main",
                super::super::context_digest(&root, &walked).unwrap(), None,
            ).unwrap();
            run(repo, &["checkout", "-q", "--detach", &candidate.proof.head_commit]);
            candidate_head = Some(candidate.proof.head_commit);
        }
        // Factory reviews cross the real local control boundary. A session
        // name alone cannot stand in for the daemon that claims the review.
        use crate::mcp::tools::core::workflow_bindings::test_fixtures::{
            ClientMessage, DaemonMessage, FRAME_HEADER_SIZE, PROTOCOL_VERSION, SessionState,
            decode_length, encode_message, gui_socket_path, local_gui_capabilities,
        };
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let session = owner.factory_session.clone().unwrap();
        let socket = gui_socket_path(&session);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let broker_root = root.clone();
        let (claimed, claim) = std::sync::mpsc::channel();
        let broker = std::thread::spawn(move || {
            let mut ready = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            assert!(unsafe { libc::poll(&mut ready, 1, 10000) } > 0);
            let (mut client, _) = listener.accept().unwrap();
            client.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            client.set_write_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            client.write_all(&encode_message(&DaemonMessage::Welcome {
                session_name: session.clone(),
                state: SessionState { focused_pane: None, panes: vec![], epic_id: None,
                    epic_title: None, cols: 80, rows: 24 },
                scrollback: None, protocol_version: PROTOCOL_VERSION,
                capabilities: local_gui_capabilities(), pane_bootstrap: vec![],
                supervisor_commands: Vec::new(),
            }).unwrap()).unwrap();
            let mut header = [0; FRAME_HEADER_SIZE];
            client.read_exact(&mut header).unwrap();
            let mut body = vec![0; decode_length(&header)];
            client.read_exact(&mut body).unwrap();
            let ClientMessage::LaunchVerifier { dispatch_id } = serde_json::from_slice(&body).unwrap()
                else { panic!("unexpected factory control"); };
            let review = super::super::factory_launch::launch(&broker_root, &session, &dispatch_id)
                .unwrap().unwrap();
            client.write_all(&encode_message(&DaemonMessage::VerifierLaunched {
                dispatch_id: dispatch_id.clone(),
            }).unwrap()).unwrap();
            claimed.send(dispatch_id).unwrap();
            review.join().unwrap();
            std::fs::remove_file(socket).unwrap();
        });
        let mut task = Task::new("cas-e50f-no-code".into(), "No-code close".into());
        task.status = cas_types::TaskStatus::InProgress;
        task.task_type = cas_types::TaskType::Chore;
        task.assignee = Some(worker.name.clone());
        task.risk = vec![cas_types::TaskRisk::None];
        task.execution_note = Some("no-code".into());
        task.external_ref = Some("artifact:cas-e50f/report".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let mut train = Task::new("cas-2383-train".into(), "Train".into());
        train.task_type = cas_types::TaskType::Epic;
        train.epic_verification_owner = Some(if case == "foreign-train" { "other-owner".into() } else { owner.id.clone() });
        core.open_task_store().unwrap().add(&train).unwrap();
        core.open_task_store().unwrap().add_dependency(&cas_types::Dependency::new(
            task.id.clone(), train.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let request = serde_json::from_value(serde_json::json!({
            "id": task.id, "reason": "External artifact published; no source changes",
        })).unwrap();
        let close = runtime.block_on(crate::async_runtime::heap_future(|| {
            core.cas_task_close(rmcp::handler::server::wrapper::Parameters(request))
        })).unwrap();
        assert_eq!(close.is_error, Some(true), "initial close must await review: {close:?}");
        let dispatch = cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap()
            .unwrap_or_else(|| panic!("real close did not dispatch: {close:?}"));
        assert_eq!(claim.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), dispatch.id);
        let dispatch = cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap();
        assert_eq!(dispatch.requester_agent_id, worker.id);
        assert_eq!(dispatch.owner_agent_id, owner.id);
        if let Some(head) = candidate_head {
            assert_eq!(dispatch.repository.as_ref().map(|proof| &proof.head_commit), Some(&head));
        }
        assert!(core.open_task_store().unwrap().get(&task.id).unwrap().pending_verification);
        assert!(owns(&root, &dispatch));
        assert_ne!(dispatch.verifier_agent_id.as_deref(), Some(worker.id.as_str()));
        assert_ne!(dispatch.verifier_agent_id.as_deref(), Some(owner.id.as_str()));
        // The worker records the documented verification wait (GH #2383).
        let wait = crate::mcp::tools::core::task::block_hold::verification_wait_note(&dispatch.id);
        let blocked = runtime.block_on(core.cas_task_update(rmcp::handler::server::wrapper::Parameters(
            serde_json::from_value(serde_json::json!({"id": task.id, "status": "blocked", "notes": wait})).unwrap(),
        ))).unwrap();
        assert_ne!(blocked.is_error, Some(true), "{blocked:?}");
        std::fs::write(&gate, "go").unwrap();
        broker.join().unwrap();
        let prompts = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(10).unwrap();
        let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap()
            .unwrap_or_else(|| panic!("{status}: no verdict; notices {prompts:?}"));
        assert_eq!(verdict.provenance, cas_types::VerificationProvenance::TaskVerifier);
        assert_eq!(verdict.dispatch_id.as_deref(), Some(dispatch.id.as_str()));
        assert_eq!(verdict.status.to_string(), status);
        assert_eq!(verdict.agent_id,
            cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().verifier_agent_id);
        let closed = core.open_task_store().unwrap().get(&task.id).unwrap();
        assert_eq!(closed.status == cas_types::TaskStatus::Closed, status == "approved",
            "{case}: {:?} notes {}; notices {prompts:?}", closed.status, closed.notes);
        // Approval closes and tells the worker; a held verdict queues its
        // own notice. Either way one row names the dispatch.
        assert_eq!(
            prompts.iter().filter(|row| row.prompt.contains(&dispatch.id)).count(),
            1,
            "{status}: {prompts:?}"
        );
        eprintln!("NO_CODE_CLOSE case={case} status={status} dispatch={} verifier={:?} verdict={}",
            dispatch.id, verdict.agent_id, verdict.id);
    }
    let claude_home = env.home().join(".claude-review");
    std::fs::create_dir_all(&claude_home).unwrap();
    let reset = (chrono::Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
    std::fs::write(
        claude_home.join(".cas-claude-usage.json"),
        serde_json::json!({"identity": null, "observed_at": chrono::Utc::now(), "windows": [
            {"name": "5h", "used_percent": 10.0, "reset_at": reset, "spend_dollars": null},
            {"name": "weekly", "used_percent": 20.0, "reset_at": reset, "spend_dollars": null},
        ]})
        .to_string(),
    )
    .unwrap();
    let launches = env.home().join("verifier-accounts");
    let response = env.home().join("quota-response.json");
    std::fs::write(&response, r#"{"status":"rejected","summary":"Fixture verdict"}"#).unwrap();
    env.set("CAS_TEST_VERIFIER_ACCOUNTS", &launches);
    env.set("CAS_TEST_VERIFIER_RESPONSE", &response);
    // cas-7323: Claude's refusal wording has drifted ("session limit", then
    // "5-hour limit", then "weekly limit"), so a refused account hands over to
    // the next one by what the run's own transcript records; the printed text
    // is the fallback. (id, printed text, transcript record, hands over)
    let refusal = |api_error: Option<&str>, text: &str| {
        let mut record = serde_json::json!({"type": "assistant", "isApiErrorMessage": true, "error": "rate_limit",
            "message": {"content": [{"type": "text", "text": text}]}});
        if let Some(api_error) = api_error {
            record["apiError"] = api_error.into();
        }
        Some(record.to_string())
    };
    let claude_cases = [
        ("cas-7323-record", "", refusal(Some("usage_limit_reached"), "Quota spent until Friday"), true),
        ("cas-7323-weekly", "You've hit your weekly limit · resets Nov 29, 4pm (America/New_York)", None, true),
        ("cas-7323-five-hour", "You've hit your 5-hour limit · resets 3pm", None, true),
        ("cas-7323-session", "You've hit your session limit · resets 3pm", None, true),
        ("cas-7323-mention", "Reviewer note: the author says you've hit your limit of retries", None, false),
        ("cas-7323-transient", "API Error: Request rejected (429)", refusal(None, "API Error: Request rejected (429)"), false),
    ];
    let mut ids = vec!["cas-credit-retry", "cas-credit-exhausted"];
    ids.extend(claude_cases.iter().map(|case| case.0));
    ids.push("cas-1c89-codex-delivery");
    ids.push("cas-verifier-catalogue");
    let (_dir, core, _, dispatches) = contention_fixture(&ids);
    env.set("CAS_ROOT", &core.cas_root);
    let catalogue = account.join("models_cache.json");
    std::fs::write(&catalogue, serde_json::json!({
        "fetched_at": chrono::Utc::now(), "client_version": "0.174.0",
        "models": [{"slug": "gpt-6-sol"}],
    }).to_string()).unwrap();
    env.set("CAS_TEST_VERIFIER_STATUS", "narrow_catalogue");
    let ((task, dispatch), quota_dispatches) = dispatches.split_last().unwrap();
    launch_local(&core, task, dispatch).unwrap().unwrap().join().unwrap();
    let attempts = std::fs::read_to_string(&launches).unwrap();
    assert_eq!(attempts.lines().collect::<Vec<_>>(), [".codex-review", "gpt-6-sol"]);
    let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Rejected);
    std::fs::remove_file(catalogue).unwrap();
    std::fs::write(env.home().join(".codex/auth.json"), "{}").unwrap();
    for ((task, dispatch), mode, attempts, status) in [
        (&quota_dispatches[0], "one_exhausted", vec![".codex", ".codex-review"], VerificationStatus::Rejected),
        (&quota_dispatches[1], "all_exhausted", vec![".codex-review", ".claude-review"], VerificationStatus::SupervisorCall),
    ] {
        env.set("CAS_TEST_VERIFIER_STATUS", mode);
        std::fs::write(&launches, "").unwrap();
        launch_local(&core, task, dispatch).unwrap().unwrap().join().unwrap();
        assert_eq!(std::fs::read_to_string(&launches).unwrap().lines().collect::<Vec<_>>(), attempts);
        let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
        assert_eq!(verdict.status, status);
        assert!(launch_local(&core, task, dispatch).unwrap().is_none());
        let prompts = crate::store::open_prompt_queue_store(&core.cas_root).unwrap().peek_all(10).unwrap();
        assert_eq!(prompts.iter().filter(|row| row.prompt.contains(&dispatch.id)).count(), 1);
        if status == VerificationStatus::SupervisorCall {
            assert!(waiting_on_exhausted_accounts(&verdict));
            for name in attempts {
                assert!(verdict.summary.contains(name));
            }
        }
    }
    let spare = env.home().join(".claude-spare");
    std::fs::create_dir_all(&spare).unwrap();
    // Busier than the first account, so it is only chosen once that one is refused.
    std::fs::write(
        spare.join(".cas-claude-usage.json"),
        serde_json::json!({"identity": null, "observed_at": chrono::Utc::now(), "windows": [
            {"name": "5h", "used_percent": 50.0, "reset_at": reset, "spend_dollars": null},
            {"name": "weekly", "used_percent": 60.0, "reset_at": reset, "spend_dollars": null},
        ]})
        .to_string(),
    )
    .unwrap();
    for ((task, dispatch), (id, stdout, record, hands_over)) in quota_dispatches[2..].iter().zip(claude_cases) {
        for folder in [&claude_home, &spare] {
            let _ = std::fs::remove_file(folder.join(crate::account_selection::EXHAUSTION_MARKER));
        }
        env.set("CAS_TEST_CLAUDE_STDOUT", stdout);
        match &record {
            Some(record) => env.set("CAS_TEST_CLAUDE_RECORD", record),
            None => env.remove("CAS_TEST_CLAUDE_RECORD"),
        }
        std::fs::write(&launches, "").unwrap();
        launch_local(&core, task, dispatch).unwrap().unwrap().join().unwrap();
        let attempted = std::fs::read_to_string(&launches).unwrap();
        let expected: &[&str] = if hands_over { &[".claude-review", ".claude-spare"] } else { &[".claude-review"] };
        assert_eq!(attempted.lines().collect::<Vec<_>>(), expected, "{id}");
        assert_eq!(crate::account_selection::exhausted_until(&claude_home).is_some(), hands_over, "{id}");
        if hands_over {
            let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
            assert_eq!(verdict.status, VerificationStatus::Rejected, "{id}");
        }
    }
    let provider = crate::accounts::Provider::Codex;
    let accounts = crate::account_registry::collect_for(provider, env.home(), false).unwrap();
    let policy = crate::account_selection::load_policy(Some(&core.cas_root));
    let now = chrono::Utc::now();
    assert!(crate::account_selection::launch_choice(&accounts, provider, now, &policy).recommended.is_none());
    let eligible = crate::account_selection::launch_choice(&accounts, provider, now + chrono::Duration::hours(1), &policy);
    assert_eq!(eligible.recommended.unwrap().account.name, "main");

    // cas-1c89 (#8070): a Codex delivery is reviewed by Claude Opus 5.5 first;
    // once every Claude account is spent it falls back to Codex gpt-6.3-astra.
    let (task, dispatch) = quota_dispatches.last().unwrap();
    let mut task = task.clone();
    let mut supervisor = cas_types::Agent::new_with_role("codex-supervisor".into(), "codex-supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.metadata.insert("supervisor_cli".into(), "codex".into());
    core.open_agent_store().unwrap().register(&supervisor).unwrap();
    task.assignee = Some(supervisor.name.clone());
    assert_eq!(verifier_order(delivery_harness(&core, &task)), [cas_mux::SupervisorCli::Claude, cas_mux::SupervisorCli::Codex]);
    let mut worker = cas_types::Agent::new_with_role("codex-delivery".into(), "codex-delivery".into(), cas_types::AgentRole::Worker);
    worker.metadata.insert("worker_cli".into(), "codex".into());
    core.open_agent_store().unwrap().register(&worker).unwrap();
    task.assignee = Some(worker.name.clone());
    for folder in [".codex", ".codex-review", ".claude-review"] {
        let _ = std::fs::remove_file(env.home().join(folder).join(crate::account_selection::EXHAUSTION_MARKER));
    }
    crate::account_selection::mark_exhausted(&spare, chrono::Utc::now()).unwrap();
    env.remove("CAS_TEST_CLAUDE_STDOUT");
    env.remove("CAS_TEST_CLAUDE_RECORD");
    env.set("CAS_TEST_VERIFIER_STATUS", "one_exhausted");
    std::fs::write(&launches, "").unwrap();
    launch_local(&core, &task, dispatch).unwrap().unwrap().join().unwrap();
    assert_eq!(std::fs::read_to_string(&launches).unwrap().lines().collect::<Vec<_>>(), [".claude-review", ".codex", ".codex-review"]);
    let verdict = cas_store::get_verification_for_dispatch(&core.cas_root, &dispatch.id).unwrap().unwrap();
    assert_eq!(verdict.status, VerificationStatus::Rejected);
}
