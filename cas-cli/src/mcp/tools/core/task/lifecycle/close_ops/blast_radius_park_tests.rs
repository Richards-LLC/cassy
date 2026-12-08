//! cas-d6eb: a blast-radius delivery learns at park, while its worker can
//! still widen proof_targets, which delivered modules its declaration and
//! test receipts miss; and a supervisor widening that only names modules the
//! worker's receipts already cover keeps the parked delivery instead of
//! reopening it for a fresh verification round.
use super::*;
use crate::mcp::CasService;
use crate::store::{open_agent_store, open_store, open_task_store, open_worktree_store};
use crate::test_support::TestEnvGuard;
use cas_types::{Agent, AgentRole, TaskRisk, WorkTarget};
use std::path::{Path, PathBuf};

const PROJECT: &str = "cas-d6eb-fixture";
const WORKER: &str = "br-worker";
pub(super) const LANE: &str = "factory/br-worker";
pub(super) const ID: &str = "cas-br01";

pub(super) fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "CAS Test")
        .env("GIT_AUTHOR_EMAIL", "cas@example.test")
        .env("GIT_COMMITTER_NAME", "CAS Test")
        .env("GIT_COMMITTER_EMAIL", "cas@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub(super) async fn call(service: &CasService, request: serde_json::Value) -> String {
    let request = serde_json::from_value(request).unwrap();
    match service.task(Parameters(request)).await {
        Ok(result) => result
            .content
            .into_iter()
            .filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Err(error) => error.message.to_string(),
    }
}

pub(super) struct Fixture {
    pub(super) dir: tempfile::TempDir,
    _origin: tempfile::TempDir,
    pub(super) worker_path: PathBuf,
    pub(super) worker: CasService,
    supervisor: CasService,
}

impl Fixture {
    fn cas_dir(&self) -> PathBuf {
        self.dir.path().join(".cas")
    }

    fn task(&self) -> Task {
        open_task_store(&self.cas_dir()).unwrap().get(ID).unwrap()
    }
}

/// A workspace with crate `widget`; the worker's pushed, unmerged lane
/// changes `widget::gear`; its task declares only an unrelated target.
pub(super) fn fixture(env: &mut TestEnvGuard) -> Fixture {
    fixture_with_gear(env, "pub fn turn() {}\n", "pub fn turn() { let _ = 1; }\n")
}

fn fixture_with_gear(env: &mut TestEnvGuard, base: &str, checkpoint: &str) -> Fixture {
    // Task identity precedes its delivery; store setup can exceed the
    // attribution clock-skew allowance on a busy disk.
    let mut task = Task::new(ID.into(), "turn the gear".into());
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare"]);
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n/Cargo.lock\n/target/\n").unwrap();
    std::fs::write(repo.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/*\"]\n").unwrap();
    std::fs::create_dir_all(repo.join("crates/widget/src")).unwrap();
    std::fs::write(repo.join("crates/widget/Cargo.toml"), "[package]\nname = \"widget\"\n").unwrap();
    std::fs::write(
        repo.join("crates/widget/src/lib.rs"),
        "pub mod gear;\npub const EMBEDDED: &str = include_str!(\"embedded.md\");\npub const RELEASE_RUBRIC: &str = include_str!(\"../../../docs/RELEASE_SLACK_RUBRIC.md\");\n",
    )
    .unwrap();
    std::fs::write(repo.join("crates/widget/src/embedded.md"), "embedded prompt v1\n").unwrap();
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs/RELEASE_SLACK_RUBRIC.md"), "release rubric v1\n").unwrap();
    std::fs::write(repo.join("crates/widget/src/gear.rs"), base).unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "seed"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(repo, &["checkout", "-q", "-b", LANE]);
    if checkpoint != base {
        std::fs::write(repo.join("crates/widget/src/gear.rs"), checkpoint).unwrap();
        git(repo, &["commit", "-q", "-am", &format!("fix({ID}): turn the gear")]);
    }
    git(repo, &["push", "-q", "origin", LANE]);
    git(repo, &["checkout", "-q", "main"]);

    let cas_dir = repo.join(".cas");
    crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_FACTORY_MODE", "1");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        format!("[project]\ncanonical_id=\"{PROJECT}\"\n[verification]\nenabled=false\n"),
    )
    .unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_worktree_store(&cas_dir).unwrap().init().unwrap();
    open_task_store(&cas_dir).unwrap().init().unwrap();
    let worker_path = cas_dir.join("worktrees").join(WORKER);
    std::fs::create_dir_all(worker_path.parent().unwrap()).unwrap();
    git(repo, &["worktree", "add", "-q", worker_path.to_str().unwrap(), LANE]);
    std::fs::create_dir_all(worker_path.join(".cas")).unwrap();
    std::fs::write(worker_path.join(".cas/config.toml"), format!("[project]\ncanonical_id=\"{PROJECT}\"\n")).unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("br-worker-session".into(), WORKER.into(), AgentRole::Worker)).unwrap();
    agents.register(&Agent::new_with_role("br-supervisor-session".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let worker = CasCore::with_daemon(cas_dir.clone(), None, None);
    worker.set_agent_id_for_testing("br-worker-session".into());
    let supervisor = CasCore::with_daemon(cas_dir.clone(), None, None);
    supervisor.set_agent_id_for_testing("br-supervisor-session".into());

    task.status = TaskStatus::InProgress;
    task.assignee = Some(WORKER.into());
    task.risk = vec![TaskRisk::BlastRadius];
    task.proof_targets = vec!["unrelated".into()];
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: format!("project:{PROJECT}"),
        target_branch: "main".into(),
    });
    open_task_store(&cas_dir).unwrap().add(&task).unwrap();
    agents.try_claim(ID, "br-worker-session", 1800, Some("assigned")).unwrap();
    Fixture {
        dir,
        _origin: origin,
        worker_path,
        worker: CasService::new(worker, None),
        supervisor: CasService::new(supervisor, None),
    }
}

/// Declaration-only risk validation resolves real mounts without relying on
/// receipt-derived scope or accepting lookalike filenames.
#[test]
fn declared_parent_covers_only_real_sibling_test_mounts_cas_ba56() {
    let repo = tempfile::tempdir().unwrap();
    let src = repo.path().join("cas-cli/src/nested");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("gear_tests.rs"), "#[test] fn turns() {}\n").unwrap();
    let changed = vec![
        "cas-cli/src/nested/gear.rs".into(),
        "cas-cli/src/nested/gear_tests.rs".into(),
    ];
    let mut task = Task::new("cas-ba56-declaration".into(), "parent proof".into());
    task.risk = vec![TaskRisk::BlastRadius];
    for target in [
        "cas-cli nested::gear",
        "gear",
        "cas nested::gear::tests",
        "cas-cli/src/nested/gear.rs",
    ] {
        task.proof_targets = vec![target.into()];
        for (body, covered) in [
            (
                "#[cfg(test)]\n#[path = \"gear_tests.rs\"]\nmod tests;\n",
                true,
            ),
            ("#[path=\"gear_tests.rs\"] pub(crate) mod tests;\n", true),
            ("#[path = \"gear_tests.rs\"] mod gear_tests;\n", true),
            ("// #[path = \"gear_tests.rs\"] mod tests;\n", false),
            (
                "const EXAMPLE: &str = r#\"#[path = \"gear_tests.rs\"] mod tests;\"#;\n",
                false,
            ),
            ("#[path = \"other_tests.rs\"] mod tests;\n", false),
            ("mod tests {}\n", false),
            ("mod gear_tests;\n", false),
            ("#[path = \"gear_tests.rs\"] mod", false),
        ] {
            std::fs::write(src.join("gear.rs"), body).unwrap();
            let (uncovered, _) = uncovered_blast_radius_scope(repo.path(), &changed, &task.proof_targets);
            assert_eq!(uncovered.is_empty(), covered, "{target}, {body:?}: {uncovered:?}");
        }
    }
    // A mod.rs parent can mount the same sibling, even when only the tests
    // changed. No changed-file heuristic may stand in for the declaration.
    std::fs::remove_file(src.join("gear.rs")).unwrap();
    std::fs::create_dir(src.join("gear")).unwrap();
    std::fs::write(
        src.join("gear/mod.rs"),
        "#[path = \"../gear_tests.rs\"] mod tests;\n",
    )
    .unwrap();
    task.proof_targets = vec!["cas-cli nested::gear".into()];
    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &changed[1..],
        repo.path(),
        repo.path(),
        None,
        None,
        BuildProofs::DeferredToAssembly,
        "macOS",
        &mut ScopedProofTargetCache::default(),
    )
    .expect("mounted tests remain covered without a changed parent");

    // cas-087d: a single close may change several mounted siblings whose
    // filenames describe their scope rather than repeat their parent's name.
    let named = repo.path().join("cas-cli/src/named");
    std::fs::create_dir(&named).unwrap();
    let mut changed = Vec::new();
    task.proof_targets.clear();
    for (parent, tests, target) in [
        ("peers", "peers_scope_tests", "named::peers"),
        ("peer_mailbox", "peer_mailbox_user_scope_tests", "named::peer_mailbox"),
        // cas-623f: match a tested child through the actual adjacent parent,
        // not just the physical directory's already-covered ancestor path.
        ("close_ops", "close_ops/blast_radius_park_tests", "named::close_ops::tests"),
    ] {
        let test_file = named.join(format!("{tests}.rs"));
        std::fs::create_dir_all(test_file.parent().unwrap()).unwrap();
        std::fs::write(test_file, "#[test] fn scoped() {}\n").unwrap();
        std::fs::write(
            named.join(format!("{parent}.rs")),
            format!("#[cfg(test)]\n#[path = \"{tests}.rs\"] mod tests;\n"),
        ).unwrap();
        changed.push(format!("cas-cli/src/named/{tests}.rs"));
        task.proof_targets.push(format!("cas-cli {target}"));
    }
    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task, &changed, repo.path(), repo.path(), None, None,
        BuildProofs::DeferredToAssembly, "macOS", &mut ScopedProofTargetCache::default(),
    ).expect("actual path mounts cover differently named sibling test files");

    std::fs::write(
        named.join("peers.rs"),
        "// #[path = \"peers_scope_tests.rs\"] mod tests;\n",
    ).unwrap();
    assert_eq!(
        uncovered_blast_radius_modules(repo.path(), &changed, &task.proof_targets),
        ["named::peers_scope_tests"],
        "a comment cannot claim a differently named sibling",
    );

    // Two real mounting parents must not silently grant either parent's alias.
    std::fs::write(
        named.join("close_ops/alternate.rs"),
        "#[path = \"blast_radius_park_tests.rs\"] mod tests;\n",
    ).unwrap();
    task.proof_targets.push("cas-cli named::close_ops::alternate::tests".into());
    let (uncovered, _) = uncovered_blast_radius_scope(repo.path(), &changed[2..], &task.proof_targets);
    assert!(!uncovered.is_empty());
    task.proof_targets.push("cas-cli named::close_ops::blast_radius_park_tests".into());
    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task, &changed[2..], repo.path(), repo.path(), None, None,
        BuildProofs::DeferredToAssembly, "macOS", &mut ScopedProofTargetCache::default(),
    ).expect("an explicit physical module target resolves ambiguous parent aliases");
}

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

    for claimed in [None, Some(false), Some(true)] {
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
    let advisory_dispatch = claimed.map(|claimed| {
        git(f.dir.path(), &["config", "user.name", "CAS Test"]);
        git(f.dir.path(), &["config", "user.email", "cas@example.test"]);
        let agents = open_agent_store(&f.cas_dir()).unwrap();
        let mut worker = agents.get("br-worker-session").unwrap();
        worker.metadata.insert("clone_path".into(), f.worker_path.display().to_string());
        agents.update(&worker).unwrap();
        let mut task = f.task();
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(),
            branch: LANE.into(), assignee: WORKER.into(),
            base_sha: git(f.dir.path(), &["rev-parse", "main"]),
        });
        open_task_store(&f.cas_dir()).unwrap().update(&task).unwrap();
        let boundary = super::super::repository_proof::capture_repository_proof_with_anchors(
            f.dir.path(), &f.worker_path, vec![tip.clone()],
        ).unwrap();
        let independent = cas_store::create_verification_dispatch_bound(
            &f.cas_dir(), ID, "br-worker-session", "br-supervisor-session",
            &cas_types::VerificationProofBoundary::task_at(boundary),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        (claimed, independent)
    });
    if let Some((_, independent)) = &advisory_dispatch {
        let refused = call(&f.worker, serde_json::json!({
            "action": "close", "id": ID, "reason": reason,
        })).await;
        assert!(crate::gates::codes_in(&refused).contains(&"G-34"), "{refused}");
        assert_eq!(f.task().status, TaskStatus::InProgress);
        cas_store::invalidate_verification_dispatch_for_repository_drift(&f.cas_dir(), &independent.id).unwrap();
    }
    let advisory_dispatch = advisory_dispatch.map(|(claimed, _)| {
        f.worker.inner.worker_self_review_with(ID, Some(&tip), Some(&reason), |_, _, _| Ok(())).unwrap();
        let dispatch = cas_store::get_latest_verification_dispatch_including_self_review(&f.cas_dir(), ID).unwrap().unwrap();
        assert!(cas_store::verification_dispatch_is_self_review(&f.cas_dir(), &dispatch.id));
        if claimed {
            cas_store::claim_verification_dispatch_bound(
                &f.cas_dir(), &dispatch.id, &dispatch.owner_agent_id, "self-review-child", "self-review-capability",
            ).unwrap();
        }
        dispatch
    });
    let since = chrono::Utc::now();
    let parked = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": reason,
    })).await;
    assert!(parked.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parked}");
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge);
    let events = crate::store::open_event_store(&f.cas_dir()).unwrap();
    let counts = crate::gates::facts::summarize(events.as_ref(), since).unwrap();
    assert_eq!(counts["G-170"].refused, 1);
    let facts = events.list_by_type(cas_types::EventType::GateRefused, 100).unwrap();
    let advisory = facts.iter().find(|event| event.entity_id == "G-170").unwrap();
    let metadata = advisory.metadata.as_ref().unwrap();
    assert_eq!(metadata["outcome"], "allowed");
    assert_eq!(metadata["task_id"], ID);
    assert!(f.task().notes.lines().any(|line| line.contains("SELF_REVIEW_ADVISORY:")));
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

    if let Some(advisory) = advisory_dispatch {
        assert_ne!(dispatch.id, advisory.id);
        assert!(!cas_store::verification_dispatch_is_self_review(&f.cas_dir(), &dispatch.id));
        assert_eq!(cas_store::get_verification_dispatch(&f.cas_dir(), &advisory.id).unwrap().state,
            cas_types::VerificationDispatchState::Invalidated);
        assert!(cas_store::get_verification_for_dispatch(&f.cas_dir(), &advisory.id).unwrap().is_none());
    }
    let verifier = if claimed.is_none() {
        assert!(matches!(dispatch.receipt().unwrap(), cas_types::VerificationReceipt::DeliveryCycle(_)));
        let child = Agent::new_sub_agent(
            "timeline-verifier".into(), "task-verifier".into(), dispatch.owner_agent_id.clone(),
        );
        cas_store::issue_and_bind_server_verifier_handoff(
            &f.cas_dir(), ID, &dispatch.id, "timeline-review", &child,
        ).unwrap();
        let verifier = CasCore::with_daemon(f.cas_dir(), None, None);
        verifier.set_agent_id_for_testing(child.id);
        Some(CasService::new(verifier, None))
    } else {
        None
    };

    let approval = verifier.as_ref().unwrap_or(&f.supervisor).verification(Parameters(serde_json::from_value(serde_json::json!({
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
    assert!(matches!(closed, super::super::merge_close::CassyMergeClose::Closed { .. }), "{}", closed.receipt(ID));
    let closed = f.task();
    assert_eq!(closed.status, TaskStatus::Closed);
    assert!(closed.notes.contains("Cassy close authority"), "{}", closed.notes);
    for code in ["G-61", "G-53"] {
        assert!(crate::gates::codes_in(&closed.notes).contains(&code), "{}", closed.notes);
    }
    if claimed.is_none() {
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
    }
}

#[tokio::test]
async fn park_warns_for_missing_checklist_and_proof_without_red_first() {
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
        for code in ["G-166", "G-61", "G-167", "G-168"] {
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



/// An early metadata refusal must retain the uncited proof claim collected first.
#[tokio::test]
async fn close_reports_collected_and_later_refusals_cas_8f6e() {
    let mut env = TestEnvGuard::temp_home();
    let f = fixture(&mut env);
    let mut task = f.task();
    task.execution_note = Some("test-first".into());
    open_task_store(&f.cas_dir()).unwrap().update(&task).unwrap();
    let refused = call(&f.worker, serde_json::json!({
        "action": "close", "id": ID, "reason": "Supervisor tests passed.",
        "execution_note": "no-code", "external_ref": "https://example.test/proof",
    })).await;
    assert!(refused.contains("PROOF CLAIM RECEIPT REQUIRED"), "{refused}");
    assert!(refused.contains("INLINE NO-CODE INTENT REJECTED"), "{refused}");
    assert_eq!(f.task().status, TaskStatus::InProgress);
    assert_eq!(f.task().execution_note.as_deref(), Some("test-first"));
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

/// cas-5ea7, through the real close: an eligible hotfix parks with its QA
/// evidence deferred; after the lane merge Cassy's close is held while the
/// receipt runs, reruns a failed receipt once, and, with the first parent's
/// result unreadable, opens a revert PR and returns the task. A worker cannot
/// forge the lane state that puts a delivery on this path.
#[tokio::test]
async fn a_missing_or_failed_fast_lane_receipt_holds_the_close_cas_5ea7() {
    let mut env = TestEnvGuard::temp_home();
    for outcome in ["success", "failure", "ineligible", "oversize", "qa-revert", "qa-fix", "qa-default"] {
    env.set("CAS_AGENT_ROLE", "worker");
    let f = fixture(&mut env);
    let paths = if outcome == "ineligible" { "frontend/**" } else { "crates/**" };
    let eligible = !matches!(outcome, "ineligible" | "oversize");
    env.set("CAS_FACTORY_SESSION", "fast-lane-qa-test");
    let agents = open_agent_store(&f.cas_dir()).unwrap();
    for id in ["br-worker-session", "br-supervisor-session"] {
        let mut agent = agents.get(id).unwrap();
        agent.factory_session = Some("fast-lane-qa-test".into());
        agents.update(&agent).unwrap();
    }
    let [artifacts, legacy] = crate::config::factory_task_artifact_dirs(
        &f.cas_dir(), &env.home().join(".cas/artifacts"), ID,
    );
    for directory in [&artifacts, &legacy] {
        assert!(directory.starts_with(env.home()));
        if directory.exists() { std::fs::remove_dir_all(directory).unwrap(); }
    }
    if outcome == "oversize" {
        for index in 0..10 {
            std::fs::write(f.worker_path.join(format!("crates/widget/note-{index}.md")), "Hotfix notes\n").unwrap();
        }
        git(&f.worker_path, &["add", "crates/widget"]);
        git(&f.worker_path, &["commit", "-q", "-m", &format!("fix({ID}): over-size delivery")]);
        git(&f.worker_path, &["push", "-q", "origin", LANE]);
    }

    std::fs::write(
        f.cas_dir().join("config.toml"),
        format!(
            "[project]\ncanonical_id=\"{PROJECT}\"\n[verification]\nenabled=true\n[qa]\nmode=\"batch\"\nevidence_gate=false\nindependent_pass=false\n[fast_lane]\nenabled=true\npaths=[\"{paths}\"]\nmerge_checks=[\"PR gate\"]\nreceipt_checks=[\"Post-merge receipt\"]\nreceipt_statuses=[\"Vercel\"]\n"
        ),
    )
    .unwrap();
    let tasks = open_task_store(&f.cas_dir()).unwrap();
    let mut bug = tasks.get(ID).unwrap();
    bug.task_type = cas_types::TaskType::Bug;
    bug.proof_targets = vec!["widget gear".into()];
    bug.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: bug.deliverables.work_target.clone().unwrap(),
        assignee: WORKER.into(), branch: LANE.into(),
        base_sha: git(f.dir.path(), &["rev-parse", "main"]),
    });
    bug.notes.push_str("\n✅ DECISION no journey impact: isolated widget function with no browser route\n");
    tasks.update(&bug).unwrap();

    let forged = call(&f.worker, serde_json::json!({
        "action": "notes", "id": ID, "notes": "FAST_LANE_PROOF: merge head=a merge=b at=2026-11-03T21:05:32Z",
    })).await;
    assert!(forged.contains("cannot contain FAST_LANE_PROOF"), "{forged}");

    let tip = git(&f.worker_path, &["rev-parse", "HEAD"]);
    crate::factory_worker_check::record_passing_test_for_tests(
        &f.cas_dir(), &f.worker_path, &tip, "widget", "test(gear)",
    );
    let parked = call(&f.worker, serde_json::json!({"action": "close", "id": ID, "reason": "gear turns"})).await;
    assert!(parked.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parked}");
    let notes = f.task().notes;
    if eligible {
        assert!(notes.contains("FAST LANE ELIGIBLE head="), "{notes}");
        assert!(notes.contains("QA evidence is deferred to the post-merge receipt"), "{notes}");
    }

    // The lane merge, as worktree_merge records it, behind a GitHub origin
    // that Git rewrites to the local bare repository.
    let repo = f.dir.path();
    git(repo, &["config", "user.name", "CAS Test"]);
    git(repo, &["config", "user.email", "cas@example.test"]);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let premerge = CasCore::with_daemon(f.cas_dir(), None, None);
    premerge.set_agent_id_for_testing("br-supervisor-session".into());
    // Ordinary code and eligible fast lanes both need review before merge.
    let held = premerge.prepare_premerge_verification(&f.task(), repo, LANE, "main")
        .expect_err("code publication requires its pre-merge verifier");
    assert!(held.message.contains("[G-104]"), "{held}");
    let dispatch = cas_store::get_latest_verification_dispatch(&f.cas_dir(), ID).unwrap().unwrap();
    if eligible {
        f.supervisor.verification(Parameters(serde_json::from_value(serde_json::json!({
            "action": "add", "task_id": ID, "dispatch_id": dispatch.id,
            "status": "approved", "summary": "gear turns before publication", "confidence": 1.0,
        })).unwrap())).await.expect("approve before the lane merge");
    }
    git(repo, &["merge", "-q", "--no-ff", LANE, "-m", "merge lane"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let merge = git(repo, &["rev-parse", "HEAD"]);
    let bare = git(repo, &["config", "--get", "remote.origin.url"]);
    git(repo, &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/cas.git"]);
    git(repo, &["config", "remote.origin.url", "https://github.com/acme/cas.git"]);
    git(repo, &["config", "user.name", "CAS Test"]);
    git(repo, &["config", "user.email", "cas@example.test"]);
    tasks.record_merge_admission(ID, &merge, cas_types::MergeCiAdmission::Green).unwrap();
    let now = chrono::Utc::now();
    if eligible {
    tasks.append_trusted_note(
        ID,
        &format!("[{}] {}", now.format("%Y-%m-%d %H:%M"), crate::fast_lane::merge_note(&tip, &merge, now)),
    ).unwrap();
    }

    let state = f.dir.path().join("gh-state");
    std::fs::create_dir_all(&state).unwrap();
    let gh = state.join("gh");
    std::fs::write(&gh, format!(
        "#!/bin/sh\nS='{s}'\nif [ \"$1 $2\" = 'repo view' ]; then echo '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\n\
         echo \"$*\" >> \"$S/calls\"\ncase \"$1 $4\" in\n\
         'api repos/acme/cas/commits/{merge}/check-runs') cat \"$S/checks.json\" ;;\n\
         'api repos/acme/cas/commits/{merge}/status') echo '{{\"statuses\":[{{\"context\":\"Vercel\",\"state\":\"success\"}}]}}' ;;\n\
         'run --failed'|'run '*) exit 0 ;;\n\
         'pr '*) echo https://github.com/acme/cas/pull/9 ;;\n\
         *) exit 97 ;;\nesac\n",
        s = state.display(),
    )).unwrap();
    std::fs::set_permissions(&gh, <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755)).unwrap();
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let receipt = |status: &str, conclusion: Option<&str>| std::fs::write(
        state.join("checks.json"),
        serde_json::json!({"check_runs": [{
            "id": 5, "name": "Post-merge receipt", "status": status, "conclusion": conclusion,
            "html_url": "https://github.com/acme/cas/actions/runs/77/job/1",
        }]}).to_string(),
    ).unwrap();

    env.set("CAS_AGENT_ROLE", "supervisor");
    let cassy = CasCore::with_daemon(f.cas_dir(), None, None);
    cassy.set_agent_id_for_testing("br-supervisor-session".into());

    receipt("in_progress", None);
    let pending = cassy.close_green_merged_delivery(ID).await.receipt(ID);
    if !eligible {
        assert!(pending.contains("[G-34]"), "an ineligible delivery cannot close without its pending pre-merge approval: {pending}");
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge);
        assert_eq!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), ID).unwrap().unwrap().id, dispatch.id,
            "close must not replace the missing pre-merge approval with a post-merge dispatch");
        continue;
    }
    assert!(pending.contains("FAST LANE RECEIPT PENDING"), "{pending}");
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge);
    let wakes = crate::store::open_reminder_store(&f.cas_dir()).unwrap().list_all_pending().unwrap();
    assert!(wakes.iter().any(|wake| wake.trigger_event.as_deref() == Some("ci_completed")), "{wakes:?}");

    if outcome.starts_with("qa-") {
        receipt("completed", Some("success"));
        std::fs::create_dir_all(&artifacts).unwrap();
        std::fs::write(artifacts.join("qa-failure.txt"), "The hotfix journey failed\n").unwrap();
        std::fs::write(artifacts.join("LEDGER.md"), format!(
            "# Failed hotfix walk\n\nbuild: {merge}\nscope: hotfix journey\nsurface: fixture\nbudget: 1 minute\ncells=1; PASS=0; FAIL=1; NOT EXERCISED=0; NOT A ROUTE=0\nlabels: fixture=1\n\n| id | cell | expected | observed | verdict | label | evidence path | defect task |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n| Q1 | Turn the gear | Gear turns | Journey is broken | FAIL | fixture | qa-failure.txt | {ID} |\n",
        )).unwrap();
        let held = if outcome == "qa-fix" {
            // The worker owns the production walk and may record its FAIL
            // after the automatic merge close has already waited for it.
            env.set("CAS_AGENT_ROLE", "worker");
            let held = call(&f.worker, serde_json::json!({
                "action": "close", "id": ID, "reason": "post-merge production walk recorded",
            })).await;
            env.set("CAS_AGENT_ROLE", "supervisor");
            held
        } else {
            cassy.close_green_merged_delivery(ID).await.receipt(ID)
        };
        let queue = crate::store::open_prompt_queue_store(&f.cas_dir()).unwrap();
        let asks = queue.peek_operator_replies("fast-lane-qa-test", 100).unwrap()
            .into_iter().filter(|row| row.kind.as_deref() == Some("ask")).collect::<Vec<_>>();
        assert_eq!(asks.len(), 1, "a failed QA walk sends one Commander ask: {held}");
        let payload: crate::ui::factory::OperatorReplyPayload = serde_json::from_str(&asks[0].prompt).unwrap();
        assert_eq!(payload.options, ["Revert", "Fix-forward"]);
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "wait for the operator, rather than returning before a choice: {held}");
        let again = cassy.close_green_merged_delivery(ID).await.receipt(ID);
        assert_eq!(queue.peek_operator_replies("fast-lane-qa-test", 100).unwrap().into_iter()
            .filter(|row| row.kind.as_deref() == Some("ask")).count(), 1, "retry reuses the question: {again}");
        assert!(!std::fs::read_to_string(state.join("calls")).unwrap().contains("pr create"));
        let attribution = crate::ui::factory::MessageAttribution {
            device_id: Some("paired-test-device".into()),
            credential_id: Some("test-credential".into()),
            operator_label: Some("Fixture operator".into()),
            operator_verified: outcome != "qa-default",
            ..Default::default()
        };
        let choice = if outcome == "qa-revert" { "Revert" } else { "Fix-forward" };
        // This is the real Commander enqueue boundary. Its hub-stamped
        // attribution is fixture input; an unverified reply cannot authorize.
        crate::ops::fleet::enqueue_commander_message(
            &f.cas_dir(), "fast-lane-qa-test", "supervisor", choice, None,
            false, Some(asks[0].id), &attribution,
        ).unwrap();
        crate::fast_lane_walk::tick(&f.cas_dir(), chrono::Utc::now()).unwrap();
        if outcome == "qa-default" {
            assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "a claimed operator identity is not an answer");
            let deadline = asks[0].created_at + chrono::Duration::minutes(15);
            crate::fast_lane_walk::tick(&f.cas_dir(), deadline - chrono::Duration::milliseconds(1)).unwrap();
            assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "no early default");
            crate::fast_lane_walk::tick(&f.cas_dir(), deadline).unwrap();
        }
        let returned = f.task();
        assert_eq!(returned.status, TaskStatus::Open, "the selected action returns ownership to the worker: {}", returned.notes);
        assert_eq!(returned.assignee.as_deref(), Some(WORKER));
        let calls = std::fs::read_to_string(state.join("calls")).unwrap();
        let reverts = calls.lines().filter(|line| line.starts_with("pr create ")).count();
        assert_eq!(reverts, usize::from(outcome != "qa-fix"), "{outcome}: {calls}");
        if outcome != "qa-fix" {
            git(f._origin.path(), &["rev-parse", "--verify", &format!("refs/heads/fast-lane-revert/{ID}")]);
            assert!(returned.notes.contains("Revert PR: https://github.com/acme/cas/pull/9"));
        } else {
            assert!(!returned.notes.contains("FAST_LANE_PROOF: revert"));
        }
        assert!(returned.notes.contains(if outcome == "qa-default" { "fifteen-minute default" } else { "verified Commander reply" }));
        // A fresh runner reads persisted completion, rather than repeating a
        // PR or choosing again after a late response / process restart.
        crate::fast_lane_walk::tick(&f.cas_dir(), asks[0].created_at + chrono::Duration::minutes(16)).unwrap();
        let after = std::fs::read_to_string(state.join("calls")).unwrap();
        assert_eq!(after.lines().filter(|line| line.starts_with("pr create ")).count(), reverts);
        continue;
    }
    if outcome == "success" {
        receipt("completed", Some("success"));
        let closed = cassy.close_green_merged_delivery(ID).await.receipt(ID);
        assert_eq!(f.task().status, TaskStatus::Closed, "the pre-merge PASS plus trusted receipt closes without a batch verdict: {closed}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&f.cas_dir(), ID).unwrap().unwrap().id, dispatch.id);
        continue;
    }
    receipt("completed", Some("failure"));
    let rerun = cassy.close_green_merged_delivery(ID).await.receipt(ID);
    assert!(rerun.contains("rerunning once"), "{rerun}");
    // pin: the exact gh invocation is the rerun behaviour under test.
    assert!(std::fs::read_to_string(state.join("calls")).unwrap().contains("run rerun 77 --failed"));
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge);

    let reverted = cassy.close_green_merged_delivery(ID).await.receipt(ID);
    assert!(reverted.contains("Revert PR: https://github.com/acme/cas/pull/9") && reverted.contains("unknown or unreadable"), "{reverted}");
    let returned = f.task();
    assert_eq!(returned.status, TaskStatus::Open, "the hotfix returns to its worker: {reverted}");
    assert!(returned.notes.contains("FAST_LANE_PROOF: revert merge="), "{}", returned.notes);
    git(f._origin.path(), &["rev-parse", "--verify", &format!("refs/heads/fast-lane-revert/{ID}")]);
    }
}
