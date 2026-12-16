//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/blast_radius_park_tests.rs` that need the `cas` application.
//!
//! cas-d6eb: a blast-radius delivery learns at park, while its worker can
//! still widen proof_targets, which delivered modules its declaration and
//! test receipts miss; and a supervisor widening that only names modules the
//! worker's receipts already cover keeps the parked delivery instead of
//! reopening it for a fresh verification round.
use std::path::PathBuf;

use cas_types::{Agent, TaskStatus, TaskType};
use rmcp::handler::server::wrapper::Parameters;

use crate::mcp::tools::core::task::lifecycle::close_ops::blast_radius_park_tests::{
    ID, LANE, PROJECT, WORKER, call, fixture, git,
};
use crate::mcp::{CasCore, CasService};
use crate::store::{open_agent_store, open_task_store};
use crate::test_env_guard::TestEnvGuard;

/// A claim refusal waits for the park gates, so it must also stop a close that
/// never parks because the delivery is already on its target.
#[tokio::test]
async fn deferred_claim_refusal_stops_a_merged_delivery_close() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let repo = f.dir.path();
    git(repo, &["merge", "-q", "--no-ff", "-m", "merge the lane", LANE]);
    git(repo, &["push", "-q", "origin", "main"]);

    let refused = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": "the CI run passed",
    })).await;
    assert!(refused.starts_with("PROOF CLAIM RECEIPT REQUIRED"), "{refused}");
    assert_eq!(f.task().status, TaskStatus::InProgress);

    let retried = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": "gear turns",
    })).await;
    assert!(!retried.contains("PROOF CLAIM RECEIPT REQUIRED"), "{retried}");
}

/// AC2: a worker receipt in `widget` at the parked tip already covers
/// `widget::gear`; widening the declaration to name it changes nothing the
/// close accepts, so the parked delivery is kept. A widening the receipts do
/// not cover still takes the invalidating scope-fix path.
#[tokio::test]
async fn widening_covered_by_worker_receipts_keeps_the_parked_delivery_cas_d6eb() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    crate::factory_worker_check::record_passing_test_for_tests(
        &f.cas_dir(), &f.worker_path, &tip, "widget", "test(gear)",
    );
    // The receipt covers widget, so the delivery parks without a widening.
    let parked = call(&f.worker, serde_json::json!({"action": "close", "id": ID, "reason": "gear turns"})).await;
    assert!(parked.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parked}");
    let before = f.task();
    assert_eq!(before.status, TaskStatus::AwaitingMerge);

    let kept = call(
        &f.supervisor,
        serde_json::json!({
            "action": "update", "id": ID, "proof_scope_fix": true,
            "proof_targets": "unrelated,widget::gear", "reason": "name the delivered module",
        }),
    )
    .await;
    let after = f.task();
    assert!(kept.contains("verification and awaiting_merge status are kept"), "{kept}");
    assert_eq!(after.status, TaskStatus::AwaitingMerge);
    assert_eq!(after.proof_targets, ["unrelated", "widget::gear"]);
    assert_eq!(after.deliverables.factory_branch_anchor, before.deliverables.factory_branch_anchor);
    assert!(after.notes.contains("reviewed proof cycle is kept"), "{}", after.notes);

    let reset = call(
        &f.supervisor,
        serde_json::json!({
            "action": "update", "id": ID, "proof_scope_fix": true,
            "proof_targets": "unrelated,widget::gear,sprocket::chain", "reason": "untested crate",
        }),
    )
    .await;
    // It reaches the ordinary invalidating correction, which refuses an
    // unmerged delivery, instead of being kept.
    assert!(!reset.contains("are kept"), "an untested crate never keeps the cycle: {reset}");
    assert!(reset.contains("PROOF-SCOPE FIX REJECTED"), "{reset}");
    assert_eq!(f.task().proof_targets, ["unrelated", "widget::gear"]);
}

/// GH #1890: recovered deliveries keep receipts at the assigned worker's
/// actual checkout even when its path and branch no longer follow conventions.
#[tokio::test]
async fn recovered_close_counts_supervisor_module_receipts_cas_231c() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let recovered = f.cas_dir().join("worktrees/recovered-proof");
    git(f.dir.path(), &["worktree", "move", f.worker_path.to_str().unwrap(), recovered.to_str().unwrap()]);
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    let mut worker = agents.get("br-worker-session").unwrap();
    worker.metadata.insert("clone_path".into(), recovered.to_string_lossy().into_owned());
    agents.update(&worker).unwrap();
    let branch = "factory/retired-implementer";
    git(&recovered, &["checkout", "-qb", branch]);
    for module in ["registry", "receipts", "workflow", "lifecycle", "teams"] {
        std::fs::write(recovered.join(format!("crates/widget/src/{module}.rs")), "pub fn changed() {}\n").unwrap();
    }
    std::fs::create_dir_all(recovered.join("app/src")).unwrap();
    std::fs::write(recovered.join("app/Cargo.toml"), "[workspace]\n[package]\nname='nested'\nversion='0.1.0'\n").unwrap();
    std::fs::write(recovered.join("app/src/lib.rs"), "pub fn nested() {}\n").unwrap();
    git(&recovered, &["add", "."]);
    git(&recovered, &["commit", "-qm", "fix(cas-br01): recover six changed modules"]);
    git(&recovered, &["push", "-q", "origin", branch]);
    let tip = git(&recovered, &["rev-parse", "HEAD"]);
    let tasks = open_task_store(&f.cas_dir()).unwrap();
    let mut task = f.task();
    task.branch = Some(branch.into());
    task.deliverables.parked_branch = Some(branch.into());
    task.deliverables.factory_branch_anchor = Some(tip.clone());
    tasks.update(&task).unwrap();
    git(f.dir.path(), &["merge", "-q", "--ff-only", branch]);
    git(f.dir.path(), &["push", "-q", "origin", "main"]);
    let close = serde_json::json!({"action":"close", "id":ID, "reason":"recovered gear", "commit_receipt":tip});
    env.set("CAS_AGENT_ROLE", "supervisor");
    let logs = tempfile::tempdir().unwrap();
    for module in ["gear", "registry", "receipts", "workflow", "lifecycle", "teams", "nested"] {
        let log = logs.path().join(format!("{module}.log"));
        std::fs::write(&log, "Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n").unwrap();
        let package = if module == "nested" { "nested" } else { "widget" };
        let mut cargo_args = vec!["nextest".into(), "run".into(), "-p".into(), package.into(), "--lib".into(), "-E".into(), format!("test({module})")];
        if module == "nested" {
            cargo_args.extend(["--manifest-path".into(), "app/Cargo.toml".into()]);
        }
        let proof = serde_json::json!({
            "head":tip, "repo":recovered,
            "cargo_args":cargo_args,
            "log_path":log, "exit_code":0,
        });
        f.supervisor.factory(Parameters(serde_json::from_value(serde_json::json!({
            "action":"record_test_receipt", "task_id":ID, "payload":proof.to_string(),
        })).unwrap())).await.unwrap();
    }
    assert_eq!(crate::factory_worker_check::passing_test_receipts(&f.cas_dir(), &recovered, &tip).len(), 7);
    assert_eq!(crate::factory_worker_check::passing_test_packages(&f.cas_dir(), &recovered, &tip), ["nested", "widget"]);
    let closed = call(&f.supervisor, close).await;
    assert_eq!(f.task().status, TaskStatus::Closed, "{closed}");
    assert_eq!(f.task().proof_targets, ["unrelated"], "receipts must not rewrite the declaration");
}

/// GH #2323: a record that outlives its response budget answered a bare
/// "mutation UNKNOWN", and its retry could write the receipt again. It now
/// answers a durable receipt, and an identical retry gets that receipt.
#[tokio::test(flavor = "multi_thread")]
async fn delayed_test_receipt_record_answers_a_durable_receipt_cas_c475() {
    use std::time::Duration;

    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let log = f.dir.path().join("gear.log");
    std::fs::write(&log, "Summary [ 0.01s] 1 test run: 1 passed, 0 skipped\n").unwrap();
    let proof = serde_json::json!({
        "head": tip, "repo": f.worker_path, "log_path": log, "exit_code": 0,
        "cargo_args": ["nextest", "run", "-p", "widget", "--lib", "-E", "test(gear)"],
    });
    let request = || serde_json::from_value::<cas_mcp::types::CoordinationRequest>(serde_json::json!({
        "action": "record_test_receipt", "task_id": ID, "payload": proof.to_string(),
    })).unwrap();
    let record = async |budget| f.supervisor
        .factory_with_budget_for_testing(request(), budget, Duration::ZERO).await
        .expect("a record past its budget answers a receipt, not an error").structured_content.unwrap();

    // A zero budget always loses to the record's Git work.
    let answer = record(Duration::ZERO).await;
    assert_eq!(answer["mutation_outcome"], "IN_PROGRESS");
    let retry = record(Duration::from_secs(30)).await;
    assert_eq!(retry["receipt_id"], answer["receipt_id"], "a retry finds the record, it does not repeat it");

    let path = PathBuf::from(answer["receipt_path"].as_str().unwrap());
    let settled = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let outcome: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            if outcome["state"] == "completed" { break outcome; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("the receipt reaches its final state");
    assert_eq!(settled["mutation_outcome"], "COMMITTED", "{settled}");
    assert_eq!(crate::factory_worker_check::passing_test_receipts(&f.cas_dir(), &f.worker_path, &tip).len(), 1);
    let late = record(Duration::from_secs(30)).await;
    assert_eq!((late["mutation_outcome"].as_str(), &late["receipt_id"]), (Some("COMMITTED"), &answer["receipt_id"]));
    let notes = f.task().notes;
    assert_eq!(notes.matches("SUPERVISOR-RECORDED TEST").count(), 1, "{notes}");
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_close_resolves_task_owned_evidence_cas_31cd() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{body_partial_json, method, path}};

    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let cloud = MockServer::start().await;
    Mock::given(method("POST")).and(path("/api/artifacts/begin"))
        .and(body_partial_json(serde_json::json!({"task_id": ID, "name": "review.log"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "artifact_id": "cloud-review", "upload_url": format!("{}/review", cloud.uri()),
        }))).expect(1).mount(&cloud).await;
    Mock::given(method("PUT")).and(path("/review"))
        .respond_with(ResponseTemplate::new(200)).expect(1).mount(&cloud).await;
    Mock::given(method("POST")).and(path("/api/artifacts/cloud-review/complete"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(1).mount(&cloud).await;
    Mock::given(method("POST")).and(path("/api/artifacts/begin"))
        .and(body_partial_json(serde_json::json!({"task_id": ID, "name": "receipt.log"})))
        .respond_with(ResponseTemplate::new(422).set_body_json(serde_json::json!({"error": "task_not_found"})))
        .expect(1).mount(&cloud).await;
    let cloud_config = f.cas_dir().join("cloud.json");
    std::fs::write(&cloud_config, serde_json::json!({"endpoint": cloud.uri(), "token": "test-token"}).to_string()).unwrap();
    std::fs::write(
        f.cas_dir().join("config.toml"),
        format!("[project]\ncanonical_id=\"{PROJECT}\"\n[qa]\nmode=\"batch\"\nevidence_gate=true\n"),
    )
    .unwrap();
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let record = || crate::factory_worker_check::record_passing_test_for_tests(
        &f.cas_dir(), &f.worker_path, &tip, "widget", "test(gear)",
    );
    record();
    std::fs::write(f.dir.path().join(".git/info/exclude"), "/target/\n").unwrap();
    let review = f.worker_path.join("target/review.log");
    std::fs::create_dir_all(review.parent().unwrap()).unwrap();
    std::fs::write(&review, "reviewed gear delivery\n").unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "publish", "task_id": ID, "path": review,
    })).unwrap();
    f.worker.artifact(Parameters(request)).await.unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&f.cas_dir()).unwrap();
    let publications = artifacts.list_for_task(ID).unwrap();
    let [proof] = publications.as_slice() else { panic!("expected one publication: {publications:?}") };
    assert_eq!(proof.status, "committed");
    artifacts.record_local(&cas_store::NewArtifact {
        id: "art-00000001".into(), task_id: "cas-other".into(), name: "foreign.log".into(),
        mime: "text/plain".into(), size_bytes: 1, sha256: "a".repeat(64),
    }).unwrap();
    for id in ["art-00000001", "art-00000002"] {
        let refused = call(&f.worker, serde_json::json!({
            "action": "close", "id": ID, "reason": format!("Reviewer reports tests passed {id}"),
        })).await;
        assert!(crate::gates::codes_in(&refused).contains(&"G-31"), "{refused}");
        assert_eq!(f.task().status, TaskStatus::InProgress);
    }
    let receipt = f.worker_path.join("target/receipt.log");
    std::fs::write(&receipt, "local gear evidence\n").unwrap();
    let reason = format!("Reviewer reports tests passed {}. Worker receipt `target/receipt.log`", proof.id);
    let parked = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": reason,
    })).await;
    assert!(parked.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parked}");
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge);
    let local = artifacts.list_for_task(ID).unwrap().into_iter().find(|row| row.name == "receipt.log").unwrap();
    assert_eq!(local.status, "local");
    assert!(local.cloud_artifact_id.is_none());
    assert_eq!(std::fs::read_to_string(&receipt).unwrap(), "local gear evidence\n");
    assert!(crate::artifacts::proof::from_notes(&f.task().notes, &local.id, ID).unwrap().is_none());
    let mut peer_task = f.task();
    let machine = serde_json::json!(Agent::get_or_generate_machine_id());
    peer_task.notes = peer_task.notes.replace(&format!("\"machine_id\":{machine}"), "\"machine_id\":\"different-fixture-host\"");
    assert!(crate::artifacts::proof::materialize_peer_evidence(&f.cas_dir(), &peer_task).is_err());
    std::fs::remove_file(cloud_config).unwrap();

    let repo = f.dir.path();
    git(repo, &["config", "user.name", "CAS Test"]);
    git(repo, &["config", "user.email", "cas@example.test"]);
    let tasks = open_task_store(&f.cas_dir()).unwrap();
    env.set("CAS_AGENT_ROLE", "supervisor");
    let cassy = CasCore::with_daemon(f.cas_dir(), None, None);
    cassy.set_agent_id_for_testing("br-supervisor-session".into());
    let preflight = cassy.prepare_premerge_verification(&f.task(), repo, LANE, "main")
        .expect_err("the required review is prepared before publication");
    let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), ID).unwrap()
        .unwrap_or_else(|| panic!("candidate dispatch missing: {preflight:?}"));

    assert!(matches!(dispatch.receipt().unwrap(), cas_types::VerificationReceipt::DeliveryCycle(_)));
    let child = Agent::new_sub_agent(
        "timeline-verifier".into(), "task-verifier".into(), dispatch.owner_agent_id.clone(),
    );
    cas_store::issue_and_bind_server_verifier_handoff(
        &f.cas_dir(), ID, &dispatch.id, "timeline-review", &child,
    ).unwrap();
    let verifier = CasCore::with_daemon(f.cas_dir(), None, None);
    verifier.set_agent_id_for_testing(child.id);
    let verifier = CasService::new(verifier, None);

    let approval = verifier.verification(Parameters(serde_json::from_value(serde_json::json!({
        "action": "add", "task_id": ID, "dispatch_id": dispatch.id,
        "status": "approved", "summary": "gear turns", "confidence": 1.0,
    })).unwrap())).await.expect("approve the candidate before merge");
    assert_ne!(approval.is_error, Some(true), "{approval:?}");

    git(repo, &["merge", "-q", "--no-ff", LANE, "-m", "merge lane"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let merge = git(repo, &["rev-parse", "HEAD"]);
    assert!(tasks.record_merge_admission(ID, &merge, cas_types::MergeCiAdmission::Green).unwrap());
    env.set("CAS_AGENT_ROLE", "worker");
    call(&f.worker, serde_json::json!({"action": "update", "id": ID, "status": "blocked"})).await;
    assert_eq!(f.task().status, TaskStatus::Blocked);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let verification = cas_store::get_verification_for_dispatch(&f.cas_dir(), &dispatch.id).unwrap().unwrap();
    cas_store::defer_qa_batch_evidence(&f.cas_dir(), ID, &tip).unwrap();
    std::fs::remove_dir_all(f.cas_dir().join("worker-checks")).unwrap();
    let mut unproven = f.task();
    unproven.deliverables.test_receipts.clear();
    tasks.update(&unproven).unwrap();
    rusqlite::Connection::open(f.cas_dir().join("cas.db")).unwrap()
        .execute("DELETE FROM artifacts WHERE id = ?1", [&proof.id]).unwrap();
    assert!(artifacts.get(&proof.id).unwrap().is_none());
    assert_eq!(crate::artifacts::lookup_metadata(&f.cas_dir(), None, &proof.id).unwrap().cloud_artifact_id, proof.cloud_artifact_id);
    let closed = cassy.close_green_merged_delivery_after_verdict(ID, Some(&verification.id)).await;
    assert!(matches!(closed, crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::Closed { .. }), "{}", closed.receipt(ID));
    let closed = f.task();
    assert_eq!(closed.status, TaskStatus::Closed);
    assert!(closed.notes.contains("Cassy close authority"), "{}", closed.notes);
    for code in ["G-61", "G-53"] {
        assert!(crate::gates::codes_in(&closed.notes).contains(&code), "{}", closed.notes);
    }
    assert!(cas_store::get_latest_worker_delivery(&f.cas_dir(), ID).unwrap().is_none());
    let rows = cas_store::delivery_reasons_for_task(&f.cas_dir(), ID).unwrap();
    let expected = ["parked", "verifier_queued", "verifier_running", "awaiting_merge_owner", "merged", "landed"];
    let timeline_codes: Vec<_> = rows.iter().map(|row| row.reason.as_str()).collect();
    assert_eq!(timeline_codes.first(), Some(&"parked"), "{timeline_codes:?}");
    assert_eq!(timeline_codes.last(), Some(&"landed"), "{timeline_codes:?}");
    assert_eq!(
        timeline_codes.iter().copied().filter(|code| expected.contains(code)).collect::<Vec<_>>(),
        expected,
    );
    assert!(cas_store::reason_spans(&rows).iter().all(|span| span.to.is_some()));
    let shown = call(&f.supervisor, serde_json::json!({"action": "show", "id": ID, "full": true})).await;
    assert!(shown.lines().any(|line| {
        let codes: Vec<_> = line.split_whitespace()
            .filter(|code| cas_store::DeliveryReason::parse(code).is_some()).collect();
        codes == timeline_codes
    }), "{shown}");
}

#[tokio::test]
async fn park_warns_for_missing_proof_without_red_first() {
    let mut env = TestEnvGuard::temp_home();
    for method in [None, Some("test-first")] {
        let f = fixture(&mut env);
        std::fs::create_dir_all(f.worker_path.join("docs/qa")).unwrap();
        std::fs::create_dir_all(f.worker_path.join("docs/product-overview.d")).unwrap();
        std::fs::write(f.worker_path.join("docs/product-overview.d/README.md"), "Fragments\n").unwrap();
        std::fs::write(f.worker_path.join("docs/qa/journeys.yaml"),
            "version: 1\njourneys:\n  - id: J-gear\n    name: Gear\n    status: live\n    owners: {frontend: [\"crates/widget/src/**\"]}\n").unwrap();
        git(&f.worker_path, &["add", "docs"]);
        git(&f.worker_path, &["commit", "-qm", &format!("fix({ID}): describe journey")]);
        git(&f.worker_path, &["push", "-q", "origin", LANE]);
        let mut task = f.task();
        task.task_type = TaskType::Bug;
        task.acceptance_criteria = "Gear turns both ways".into();
        task.execution_note = method.map(str::to_owned);
        open_task_store(&f.cas_dir()).unwrap().update(&task).unwrap();
        let reply = call(&f.worker, serde_json::json!({"action":"close", "id":ID, "reason":"Gear turns"})).await;
        let saved = f.task();
        let codes = crate::gates::codes_in(&saved.notes);
        for code in ["G-61", "G-167", "G-168"] {
            assert!(codes.contains(&code), "{code}: {reply}\n{}", saved.notes);
        }
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{reply}");
        assert!(f.task().notes.contains("[G-61]"));
    }
}

/// cas-28c5 / GH #1895: ef33 preserved its pushed checkpoint as a side
/// parent after rebasing onto synced main. Proof belongs to the live merge tip.
#[tokio::test]
async fn checkpoint_rebase_merge_parks_live_proof_cas_28c5() {
    let mut env = TestEnvGuard::temp_home();
    for (case, explicit, foreign, live_proof) in [
        ("measured tip", false, false, true),
        ("explicit receipt", true, false, true),
        ("foreign continuation", true, true, true),
        ("old proof only", false, false, false),
    ] {
        let f = fixture(&mut env);
        let repo = f.dir.path();
        let branch = format!("{LANE}-{ID}");
        let base = git(repo, &["rev-parse", "main"]);
        git(&f.worker_path, &["branch", "-m", &branch]);
        std::fs::create_dir_all(f.worker_path.join("changelog.d")).unwrap();
        std::fs::write(f.worker_path.join(format!("changelog.d/{ID}.md")),
            "### Fixed — Widget\n\n- **Gear turns** — Repair the gear.\n").unwrap();
        git(&f.worker_path, &["add", "changelog.d"]);
        git(&f.worker_path, &["commit", "-q", "--amend", "--no-edit"]);
        let checkpoint = git(&f.worker_path, &["rev-parse", "HEAD"]);
        git(&f.worker_path, &["push", "-q", "origin", &branch]);
        let tasks = open_task_store(&f.cas_dir()).unwrap();
        let mut task = f.task();
        task.deliverables.factory_branch_anchor = Some(checkpoint.clone());
        task.deliverables.parked_branch = Some(branch.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            assignee: WORKER.into(), branch: branch.clone(), base_sha: base,
            work_target: task.deliverables.work_target.clone().unwrap(),
        });
        tasks.update(&task).unwrap();
        if !live_proof {
            crate::factory_worker_check::record_passing_test_for_tests(
                &f.cas_dir(), &f.worker_path, &checkpoint, "widget", "test(gear)",
            );
        }
        // The synced target changes compiled crate inputs: an old receipt
        // cannot be reused through the documentation-only proof shortcut.
        std::fs::write(repo.join("crates/widget/src/embedded.md"), "synced compiled input\n").unwrap();
        git(repo, &["add", "crates/widget/src/embedded.md"]);
        git(repo, &["commit", "-q", "-m", "fix(cas-a0b1): target update"]);
        git(repo, &["push", "-q", "origin", "main"]);
        git(&f.worker_path, &["rebase", "origin/main"]);
        let rebased = git(&f.worker_path, &["rev-parse", "HEAD"]);
        assert_ne!(rebased, checkpoint);
        git(&f.worker_path, &["merge", "-q", "--no-ff", &checkpoint, "-m", "Merge preserved checkpoint"]);
        assert_eq!(git(&f.worker_path, &["rev-parse", "HEAD^{tree}"]), git(&f.worker_path, &["rev-parse", &format!("{rebased}^{{tree}}")]), "restoring ancestry must preserve the rebased tree");
        if foreign {
            std::fs::write(f.worker_path.join("foreign.txt"), "sibling work\n").unwrap();
            git(&f.worker_path, &["add", "foreign.txt"]);
            git(&f.worker_path, &["commit", "-q", "-m", "fix(cas-abcd): sibling delivery"]);
        }
        let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
        git(&f.worker_path, &["push", "-q", "origin", &branch]);
        if live_proof {
            crate::factory_worker_check::record_passing_test_for_tests(
                &f.cas_dir(), &f.worker_path, &tip, "widget", "test(gear)",
            );
        }
        let mut request = serde_json::json!({"action":"close", "id":ID, "reason":"Gear repair complete"});
        if explicit { request["commit_receipt"] = tip.clone().into(); }
        let output = call(&f.worker, request).await;
        let codes = crate::gates::codes_in(&output);
        let parked = f.task();
        if foreign {
            assert_eq!(parked.status, TaskStatus::InProgress, "{case}: {output}");
            assert!(!codes.contains(&"G-61"), "attribution must refuse before stale proof advice: {output}");
            assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(checkpoint.as_str()));
        } else {
            assert_eq!(parked.status, TaskStatus::AwaitingMerge, "{case}: {output}");
            assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(tip.as_str()));
            assert_eq!(parked.deliverables.parked_branch.as_deref(), Some(branch.as_str()));
        }
    }
}

/// A pushed continuation must not replace the commit-time anchor on refusal.
#[tokio::test]
async fn refused_close_preserves_anchor_cas_8f6e() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let mut task = f.task();
    let anchor = git(&f.worker_path, &["rev-parse", "HEAD"]);
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    open_task_store(&f.cas_dir()).unwrap().update(&task).unwrap();
    std::fs::write(f.worker_path.join("crates/widget/src/gear.rs"), "pub fn turn() { let _ = 2; }\n").unwrap();
    git(&f.worker_path, &["commit", "-q", "-am", &format!("fix({ID}): finish the gear")]);
    git(&f.worker_path, &["push", "-q", "origin", LANE]);
    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let refused = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": "Supervisor tests passed.",
        "commit_receipt": tip,
    })).await;
    assert!(refused.contains("PROOF CLAIM RECEIPT REQUIRED"), "{refused}");
    let retained = f.task();
    assert_eq!(retained.status, TaskStatus::InProgress, "{refused}");
    assert_eq!(retained.deliverables.factory_branch_anchor.as_deref(), Some(anchor.as_str()), "{refused}");
    assert_eq!(retained.deliverables.historical_factory_branch_anchors, task.deliverables.historical_factory_branch_anchors);
}

#[tokio::test]
async fn rendered_fast_lane_batch_park_requires_visual_evidence() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let base = git(f.dir.path(), &["rev-parse", "main"]);
    let locale = "hub-web/src/locales/en.json";
    std::fs::create_dir_all(f.worker_path.join(locale).parent().unwrap()).unwrap();
    std::fs::write(f.worker_path.join(locale), "{\"ranking\":\"Ranking\"}\n").unwrap();
    git(&f.worker_path, &["add", locale]);
    git(&f.worker_path, &["commit", "-q", "-m", &format!("fix({ID}): localize ranking")]);
    git(&f.worker_path, &["push", "-q", "origin", LANE]);
    std::fs::write(f.cas_dir().join("config.toml"), format!(
        "[project]\ncanonical_id='{PROJECT}'\n[qa]\nmode='batch'\nvisual_gate='delivery'\n[fast_lane]\nenabled=true\npaths=['crates/**','hub-web/**']\nmerge_checks=['PR gate']\n"
    )).unwrap();
    let tasks = open_task_store(&f.cas_dir()).unwrap();
    let mut task = tasks.get(ID).unwrap();
    task.task_type = cas_types::TaskType::Bug;
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: task.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: LANE.into(), base_sha: base,
    });
    tasks.update(&task).unwrap();
    let head = git(&f.worker_path, &["rev-parse", "HEAD"]);
    let lane = crate::fast_lane::configured(&f.cas_dir()).unwrap();
    assert!(matches!(crate::fast_lane::evaluate_delivery(&lane, &task, &f.worker_path, "main", &head),
        crate::fast_lane::Eligibility::Eligible { .. }));
    let refusal = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": "Localization delivered", "commit_receipt": head,
    })).await;
    assert!(crate::gates::codes_in(&refusal).contains(&"G-171"), "{refusal}");
    assert_eq!(f.task().status, TaskStatus::InProgress, "{refusal}");
}

/// cas-7178: a park opens no QA round, so a fresh delivery has no QA row to
/// publish a status from. With `qa.github_status` on, the park itself must put
/// success on the pushed tip, or the required `cassy/independent-qa` check is
/// never met and the PR cannot merge. With it off, nothing is published.
#[cfg(unix)]
#[tokio::test]
async fn park_publishes_the_qa_not_required_status_only_when_enabled_cas_7178() {
    let mut env = TestEnvGuard::temp_home();
    let (gh, log) = (env.home().join("gh-stub"), env.home().join("gh.log"));
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then echo '{{\"nameWithOwner\":\"acme/app\"}}'; exit 0; fi\necho \"$@\" >> '{}'\n",
        log.display(),
    ));
    env.set("CAS_QA_GH", &gh);

    let mut tip = String::new();
    for enabled in [false, true] {
        let f = fixture(&mut env);
        // Origin is a GitHub URL; the local bare repository is only its transport.
        let url = "https://github.com/acme/app.git";
        git(f.dir.path(), &["remote", "set-url", "origin", url]);
        git(f.dir.path(), &["config", &format!("url.{}.insteadOf", f._origin.path().display()), url]);
        let config = f.cas_dir().join("config.toml");
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, format!("{text}[qa]\ngithub_status = {enabled}\n")).unwrap();

        let reply = call(&f.worker, serde_json::json!({"action": "close", "id": ID, "reason": "Gear turns"})).await;
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{reply}");
        tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    }

    let posts = || std::fs::read_to_string(&log).unwrap_or_default()
        .lines().filter(|line| line.contains("statuses/")).map(str::to_owned).collect::<Vec<_>>();
    for _ in 0..100 {
        if !posts().is_empty() { break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(posts(), [format!(
        "api --method POST repos/acme/app/statuses/{tip} -f state=success -f context=cassy/independent-qa -f description=Independent QA not required for this delivery"
    )], "one status, from the enabled park only");
}
