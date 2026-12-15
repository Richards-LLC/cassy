//! cas-d6eb: a blast-radius delivery learns at park, while its worker can
//! still widen proof_targets, which delivered modules its declaration and
//! test receipts miss; and a supervisor widening that only names modules the
//! worker's receipts already cover keeps the parked delivery instead of
//! reopening it for a fresh verification round.
use super::*;
use crate::CasService;
use crate::store::{open_agent_store, open_store, open_task_store, open_worktree_store};
use crate::test_env_guard::TestEnvGuard;
use cas_types::{Agent, AgentRole, TaskRisk, WorkTarget};
use std::path::{Path, PathBuf};

pub const PROJECT: &str = "cas-d6eb-fixture";
pub const WORKER: &str = "br-worker";
pub const LANE: &str = "factory/br-worker";
pub const ID: &str = "cas-br01";

pub fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::bounded_process::Command::new("git")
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

pub async fn call(service: &CasService, request: serde_json::Value) -> String {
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

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub _origin: tempfile::TempDir,
    pub worker_path: PathBuf,
    pub worker: CasService,
    pub supervisor: CasService,
}

impl Fixture {
    pub fn cas_dir(&self) -> PathBuf {
        self.dir.path().join(".cas")
    }

    pub fn task(&self) -> Task {
        open_task_store(&self.cas_dir()).unwrap().get(ID).unwrap()
    }
}

/// A workspace with crate `widget`; the worker's pushed, unmerged lane
/// changes `widget::gear`; its task declares only an unrelated target.
pub fn fixture(env: &mut TestEnvGuard) -> Fixture {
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
        worker: CasService::new(worker, #[cfg(feature = "mcp-proxy")] None),
        supervisor: CasService::new(supervisor, #[cfg(feature = "mcp-proxy")] None),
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
