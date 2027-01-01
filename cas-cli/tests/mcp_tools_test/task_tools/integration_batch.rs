//! GH1097: a supervisor stages a pinned batch, then ordinary close recognizes its squash.
use crate::support::*;
use cas::mcp::{CasCore, CasService};
use cas::store::open_task_store;
use cas::types::{Agent, AgentRole, Task, TaskStatus};
use rmcp::handler::server::wrapper::Parameters;
use std::path::Path;
use std::process::Command;

const TASK: &str = "cas-b401";
fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Batch QA")
        .env("GIT_AUTHOR_EMAIL", "batch@example.test")
        .env("GIT_COMMITTER_NAME", "Batch QA")
        .env("GIT_COMMITTER_EMAIL", "batch@example.test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().into()
}
fn commit(repo: &Path, path: &str, body: &str) -> String {
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, body).unwrap();
    git(repo, &["add", path]);
    git(repo, &["commit", "-q", "-m", &format!("{TASK}: {path}")]);
    git(repo, &["rev-parse", "HEAD"])
}
fn fixture(env: &mut TestEnvGuard) -> (tempfile::TempDir, CasCore, CasCore, String) {
    let (temp, worker) = setup_cas(env);
    let repo = temp.path();
    std::fs::write(
        repo.join(".cas/config.toml"),
        "[verification]\nenabled=false\n[qa]\nmode='per_task'\n",
    )
    .unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    commit(repo, "README.md", "seed\n");
    git(repo, &["checkout", "-q", "-b", "factory/test-agent"]);
    commit(repo, "src/one.rs", "pub fn one() {}\n");
    let head = commit(repo, "src/two.rs", "pub fn two() {}\n");
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    let mut epic = Task::new("cas-be01".into(), "Integration batch epic".into());
    epic.task_type = cas::types::TaskType::Epic;
    epic.branch = Some("main".into());
    tasks.add(&epic).unwrap();
    let mut task = Task::new(TASK.into(), "Batch delivery".into());
    task.assignee = Some("test-agent".into());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(head.clone());
    task.deliverables.parked_branch = Some("factory/test-agent".into());
    open_task_store(&repo.join(".cas"))
        .unwrap()
        .add(&task)
        .unwrap();
    tasks
        .add_dependency(&cas::types::Dependency::new(
            TASK.into(),
            "cas-be01".into(),
            cas::types::DependencyType::ParentChild,
        ))
        .unwrap();
    git(repo, &["branch", "batch/X", &head]);
    let id = format!("batch-supervisor-{}", std::process::id());
    cas::store::open_agent_store(&repo.join(".cas"))
        .unwrap()
        .register(&Agent::new_with_role(
            id.clone(),
            "batch-supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let supervisor = CasCore::with_daemon(repo.join(".cas"), None, None);
    supervisor.set_agent_id_for_testing(id);
    (temp, worker, supervisor, head)
}
async fn stage(core: CasCore, head: &str) -> Result<String, String> {
    stage_task(core, TASK, head).await
}
async fn stage_task(core: CasCore, id: &str, head: &str) -> Result<String, String> {
    let request = serde_json::from_value(
        serde_json::json!({"action":"update", "id":id, "merged_into":format!("batch/X@{head}")}),
    )
    .map_err(|err| err.to_string())?;
    CasService::new(core, None)
        .task(Parameters(request))
        .await
        .map(extract_text)
        .map_err(|err| err.to_string())
}
async fn close(core: CasCore, receipt: Option<&str>) -> String {
    close_task(core, TASK, receipt).await
}
async fn close_task(core: CasCore, id: &str, receipt: Option<&str>) -> String {
    let request = serde_json::from_value(
        serde_json::json!({"action":"close", "id":id, "commit_receipt":receipt}),
    )
    .unwrap();
    match CasService::new(core, None).task(Parameters(request)).await {
        Ok(result) => extract_text(result),
        Err(err) => err.to_string(),
    }
}
fn squash(repo: &Path, drop_path: Option<&str>) {
    git(repo, &["checkout", "-q", "main"]);
    // Target advances after the batch was cut; its first parent is not the batch base.
    commit(repo, "later.txt", "target advanced\n");
    git(repo, &["merge", "--squash", "batch/X"]);
    if let Some(path) = drop_path {
        if path == "extra" {
            std::fs::write(repo.join("extra.txt"), "unrecorded squash change\n").unwrap();
            git(repo, &["add", "extra.txt"]);
        } else {
            git(repo, &["rm", "-q", "-f", path]);
        }
    }
    git(
        repo,
        &["commit", "-q", "-m", "Squashed integration batch X"],
    );
    git(repo, &["checkout", "-q", "factory/test-agent"]);
}

fn publication_fixture(env: &mut TestEnvGuard) -> (tempfile::TempDir, CasService) {
    let (temp, _, supervisor, _) = fixture(env);
    let repo = temp.path();
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    let mut child = tasks.get(TASK).unwrap();
    child.status = TaskStatus::Closed;
    tasks.update(&child).unwrap();
    let mut epic = tasks.get("cas-be01").unwrap();
    epic.branch = Some("batch/X".into());
    tasks.update(&epic).unwrap();
    git(repo, &["checkout", "-q", "batch/X"]);
    (temp, CasService::new(supervisor, None))
}

async fn published_status(repo: &Path, service: &CasService, version: &str, build: &str) -> String {
    git(repo, &["tag", version, build]);
    let mut event = cas_store::NewQualityEvent::new(format!("release|{version}"), cas_store::QualityPayload::Release {
        commit_to_main_minutes: None, main_to_published_minutes: None, ejections: 0, rescues: 0,
    });
    event.release_version = Some(version.into());
    cas_store::record_quality_event(&repo.join(".cas"), &event).unwrap();
    let req = serde_json::from_value(serde_json::json!({"action":"epic_status", "id":"cas-be01"})).unwrap();
    extract_text(service.factory_request(Parameters(req)).await.unwrap())
}

#[tokio::test]
async fn publication_rejects_stripped_executable_mode() {
    let mut env = TestEnvGuard::temp_home();
    let (temp, service) = publication_fixture(&mut env);
    let repo = temp.path();
    git(repo, &["config", "core.filemode", "false"]);
    std::fs::write(repo.join("run"), "#!/bin/sh\nexit 0\n").unwrap();
    git(repo, &["add", "--chmod=+x", "run"]);
    git(repo, &["commit", "-qm", "add executable"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-qm", "land epic", "batch/X"]);
    let intact = published_status(repo, &service, "v1.0.0", "HEAD").await;
    assert!(intact.contains("Published: confirmed v1.0.0"), "{intact}");
    git(repo, &["update-index", "--chmod=-x", "run"]);
    git(repo, &["commit", "-qm", "strip executable bit"]);
    let stripped = published_status(repo, &service, "v1.0.1", "HEAD").await;
    assert!(stripped.contains("Published: unknown"), "{stripped}");
}

#[tokio::test]
async fn publication_requires_the_complete_ordinary_epic_range() {
    let mut env = TestEnvGuard::temp_home();
    let (temp, service) = publication_fixture(&mut env);
    let repo = temp.path();
    let earlier = commit(repo, "first.txt", "earlier epic work\n");
    let tip = commit(repo, "last.txt", "final epic work\n");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-qm", "land epic", "batch/X"]);
    let unbounded = published_status(repo, &service, "v1.0.0", &tip).await;
    assert!(unbounded.contains("Published: unknown"), "{unbounded}");
    let landed = published_status(repo, &service, "v1.0.1", "HEAD").await;
    assert!(landed.contains("Published: confirmed v1.0.1"), "{landed}");
    git(repo, &["revert", "--no-edit", &earlier]);
    let reverted = published_status(repo, &service, "v1.0.2", "HEAD").await;
    assert!(reverted.contains("Published: unknown"), "{reverted}");
}

#[tokio::test]
async fn cas_4b26f_matching_batch_squash_auto_closes() {
    let mut env = TestEnvGuard::temp_home();
    for receipt_kind in ["auto", "squash", "anchor"] {
        let (temp, worker, supervisor, head) = fixture(&mut env);
        stage(supervisor.clone(), &head).await.unwrap();
        let service = CasService::new(supervisor, None);
        let shown = extract_text(
            service
                .task(Parameters(
                    serde_json::from_value(serde_json::json!({"action":"show", "id":TASK}))
                        .unwrap(),
                ))
                .await
                .unwrap(),
        );
        assert!(
            shown.contains("Staged in integration batch: batch/X@") && shown.contains(&head),
            "{shown}"
        );
        env.set("CAS_AGENT_ROLE", "supervisor");
        let report = extract_text(
            service
                .factory(Parameters(
                    serde_json::from_value(
                        serde_json::json!({"action":"epic_status", "id":"cas-be01", "full":true}),
                    )
                    .unwrap(),
                ))
                .await
                .unwrap(),
        );
        env.remove("CAS_AGENT_ROLE");
        assert!(
            report.contains("Staged integration batch receipts:") && report.contains(&head),
            "{report}"
        );
        let staged = open_task_store(&temp.path().join(".cas"))
            .unwrap()
            .get(TASK)
            .unwrap();
        assert_eq!(
            staged.deliverables.integration_batch.as_ref().unwrap().tip,
            head
        );
        squash(temp.path(), None);
        let squash_tip = git(temp.path(), &["rev-parse", "main"]);
        let receipt = match receipt_kind {
            "squash" => Some(squash_tip.as_str()),
            "anchor" => Some(&head[..10]),
            _ => None,
        };
        let text = close(worker, receipt).await;
        let task = open_task_store(&temp.path().join(".cas"))
            .unwrap()
            .get(TASK)
            .unwrap();
        assert_eq!(task.status, TaskStatus::Closed, "{text}");
        env.set("CAS_AGENT_ROLE", "supervisor");
        let report = extract_text(
            service
                .factory(Parameters(
                    serde_json::from_value(
                        serde_json::json!({"action":"epic_status", "id":"cas-be01", "full":true}),
                    )
                    .unwrap(),
                ))
                .await
                .unwrap(),
        );
        env.remove("CAS_AGENT_ROLE");

        let row = report.lines().find(|line| line.starts_with("| cas-b401 |")).unwrap();

        assert_eq!(
            task.deliverables.factory_branch_anchor.as_deref(),
            Some(head.as_str())
        );
        if let Some(scope) = task.deliverables.pre_close_hook.as_ref() {
            assert_eq!(scope.task_tip.as_deref(), Some(head.as_str()));
        }
        assert!(
            task.notes.contains("integration batch") && task.notes.contains(&head),
            "{}",
            task.notes
        );
    }
}

#[tokio::test]
async fn cas_d8b4_batch_squash_survives_target_evolution() {
    let mut env = TestEnvGuard::temp_home();
    for (receipt_kind, change) in [("anchor", "evolved"), ("squash", "evolved"), ("anchor", "reverted"), ("anchor", "labelled")] {
        let (temp, _, supervisor, head) = fixture(&mut env);
        let repo = temp.path();
        git(repo, &["checkout", "-q", "batch/X"]);
        // Binary evolution cannot use the ordinary line-ownership fallback.
        let batch_tip = commit(repo, "asset.bin", "batch\0version");
        git(repo, &["checkout", "-q", "factory/test-agent"]);
        squash(repo, None);
        let receipt = git(repo, &["rev-parse", "main"]);
        git(repo, &["checkout", "-q", "main"]);
        if change == "reverted" {
            git(repo, &["revert", "--no-edit", &receipt]);
        } else if change == "labelled" {
            std::fs::write(repo.join("src/one.rs"), "pub fn replacement() {}\n").unwrap();
            git(repo, &["add", "src/one.rs"]);
            git(repo, &["commit", "-q", "-m", "Revert published batch path"]);
        } else {
            commit(repo, "asset.bin", "later\0version");
        }
        git(repo, &["checkout", "-q", "factory/test-agent"]);
        // Historical tasks can be staged after the squash and subsequent edits.
        stage(supervisor.clone(), &batch_tip).await.unwrap();
        let receipt = if receipt_kind == "anchor" { &head } else { &receipt };
        let request = serde_json::from_value(serde_json::json!({
            "action":"close", "id":TASK, "commit_receipt":receipt,
            "supervisor_override":true, "reason":"Reconcile historical merged delivery"
        })).unwrap();
        let text = extract_text(CasService::new(supervisor.clone(), None)
            .task(Parameters(request)).await.unwrap());
        let tasks = open_task_store(&repo.join(".cas")).unwrap();
        let task = tasks.get(TASK).unwrap();
        if change != "evolved" {
            assert_eq!(task.status, TaskStatus::AwaitingMerge, "a reverted squash is not delivered: {text}");
            assert!(text.contains("MERGE REQUIRED"), "{text}");
            continue;
        }
        assert_eq!(task.status, TaskStatus::Closed, "{text}");
        assert_eq!(task.deliverables.factory_branch_anchor.as_deref(), Some(head.as_str()));
    }
}

#[tokio::test]
async fn cas_4b26f_dropped_batch_path_is_rejected() {
    let mut env = TestEnvGuard::temp_home();
    for dropped in ["src/two.rs", "src/sibling.rs", "extra"] {
        let (temp, worker, supervisor, _) = fixture(&mut env);
        // The batch includes a sibling's work outside this task's own branch.
        // Even when this task's two files landed, partial batch proof must fail.
        git(temp.path(), &["checkout", "-q", "batch/X"]);
        std::fs::write(temp.path().join("src/sibling.rs"), "pub fn sibling() {}\n").unwrap();
        git(temp.path(), &["add", "src/sibling.rs"]);
        git(
            temp.path(),
            &["commit", "-q", "-m", "cas-b402: sibling delivery"],
        );
        let batch_tip = git(temp.path(), &["rev-parse", "HEAD"]);
        git(temp.path(), &["checkout", "-q", "factory/test-agent"]);
        stage(supervisor, &batch_tip).await.unwrap();
        squash(temp.path(), Some(dropped));
        let refused = close(worker, None).await;
        assert!(
            refused.contains("MERGE REQUIRED") && refused.contains("extra or missing paths"),
            "{refused}"
        );
        assert_eq!(
            open_task_store(&temp.path().join(".cas"))
                .unwrap()
                .get(TASK)
                .unwrap()
                .status,
            TaskStatus::AwaitingMerge
        );
    }
}

#[tokio::test]
async fn cas_4b26f_non_supervisor_cannot_stage_batch() {
    let mut env = TestEnvGuard::temp_home();
    let (temp, worker, _, head) = fixture(&mut env);
    let refused = stage(worker, &head).await.unwrap_err();
    assert!(refused.contains("registered supervisor"), "{refused}");
    let task = open_task_store(&temp.path().join(".cas"))
        .unwrap()
        .get(TASK)
        .unwrap();
    assert!(!task.notes.contains("integration batch"));
}

#[tokio::test]
async fn cas_dbab_reclose_squash_after_rejected_verification() {
    let mut env = TestEnvGuard::temp_home();
    // The delivery precedes the retry's lease, without wall-clock sleeps.
    env.set(
        "GIT_COMMITTER_DATE",
        (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339(),
    );
    let (temp, worker, supervisor, head) = fixture(&mut env);
    let repo = temp.path();
    let cas_dir = repo.join(".cas");
    let tasks = open_task_store(&cas_dir).unwrap();
    let mut task = tasks.get(TASK).unwrap();
    task.created_at = chrono::Utc::now() - chrono::Duration::minutes(10);
    // Creation time is immutable on update; seed the historical task at add.
    tasks.delete(TASK).unwrap();
    tasks.add(&task).unwrap();
    tasks
        .add_dependency(&cas::types::Dependency::new(
            TASK.into(),
            "cas-be01".into(),
            cas::types::DependencyType::ParentChild,
        ))
        .unwrap();
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--squash", "factory/test-agent"]);
    git(repo, &["commit", "-q", "-m", "Squash delivery (#3814)"]);
    let receipt = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/test-agent"]);
    env.remove("GIT_COMMITTER_DATE");
    std::fs::write(cas_dir.join("config.toml"),
        "[verification]\nenabled=true\nadvisory_only=false\n[code_review]\nowner=\"worker\"\n[qa]\nmode='per_task'\n").unwrap();
    let first = close(worker.clone(), Some(&receipt)).await;
    assert!(first.contains("PRE-MERGE APPROVAL MISSING"), "{first}");
    assert!(cas_store::get_latest_verification_dispatch(&cas_dir, TASK).unwrap().is_none());
    // Seed the historical dispatch explicitly: new close attempts no longer
    // create it, but an old rejected verdict must remain auditable on retry.
    let dispatch = cas_store::create_verification_dispatch(
        &cas_dir, TASK, "legacy-worker", &format!("batch-supervisor-{}", std::process::id()),
        chrono::Utc::now() + chrono::Duration::minutes(10),
    ).unwrap();
    let service = CasService::new(supervisor.clone(), None);
    let rejected = service.verification(Parameters(serde_json::from_value(serde_json::json!({
        "action":"add", "task_id":TASK, "coverage":r#"{"task goal":"findings"}"#, "status":"rejected", "summary":"Ledger evidence incomplete; code unchanged",
        "dispatch_id":dispatch.id
    })).unwrap())).await.unwrap();
    assert_eq!(
        cas::store::open_verification_store(&cas_dir)
            .unwrap()
            .get_latest_for_task(TASK)
            .unwrap()
            .unwrap()
            .status,
        cas::types::VerificationStatus::Rejected,
        "{}",
        extract_text(rejected)
    );
    for status in ["blocked", "open"] {
        service
            .task(Parameters(
                serde_json::from_value(serde_json::json!({
                    "action":"update", "id":TASK, "status":status
                }))
                .unwrap(),
            ))
            .await
            .unwrap();
    }
    cas::store::open_agent_store(&cas_dir)
        .unwrap()
        .try_claim(
            TASK,
            &format!("test-session-{}", std::process::id()),
            1800,
            None,
        )
        .unwrap();
    let retried = close(worker, Some(&receipt)).await;
    assert!(retried.contains("PRE-MERGE APPROVAL MISSING"), "{retried}");
    let next = cas_store::get_latest_verification_dispatch(&cas_dir, TASK).unwrap().unwrap();
    assert_eq!(dispatch.id, next.id, "retry cannot dispatch a post-merge verifier");
    assert_eq!(cas_store::get_verification_for_dispatch(&cas_dir, &dispatch.id).unwrap().unwrap().status,
        cas::types::VerificationStatus::Rejected, "the old rejection is retained");
    assert_ne!(tasks.get(TASK).unwrap().status, TaskStatus::Closed, "{retried}");
    assert_eq!(git(repo, &["rev-parse", "main"]), receipt, "retry cannot rewrite the published squash");
    assert_eq!(git(repo, &["rev-parse", "factory/test-agent"]), head);
    assert_eq!(
        tasks
            .get(TASK)
            .unwrap()
            .deliverables
            .factory_branch_anchor
            .as_deref(),
        Some(head.as_str())
    );
}

#[tokio::test]
async fn cas_dbab_merged_into_prefers_origin_over_stale_local_batch() {
    let mut env = TestEnvGuard::temp_home();
    let (temp, _, supervisor, _) = fixture(&mut env);
    git(temp.path(), &["checkout", "-q", "batch/X"]);
    let tip = commit(temp.path(), "sibling.txt", "other delivery\n");
    git(
        temp.path(),
        &["update-ref", "refs/remotes/origin/batch/X", &tip],
    );
    git(temp.path(), &["reset", "--hard", "HEAD^"]);
    git(temp.path(), &["checkout", "-q", "factory/test-agent"]);
    let result = stage(supervisor, &tip).await.unwrap();
    let task = open_task_store(&temp.path().join(".cas"))
        .unwrap()
        .get(TASK)
        .unwrap();
    assert_eq!(
        task.deliverables
            .integration_batch
            .as_ref()
            .map(|batch| batch.tip.as_str()),
        Some(tip.as_str()),
        "{result}"
    );
}

#[tokio::test]
async fn cas_47c2c_landed_batch_with_rebuilt_dist_closes_both_members() {
    const SECOND: &str = "cas-b402";
    let mut env = TestEnvGuard::temp_home();
    let (temp, worker, supervisor, _) = fixture(&mut env);
    let repo = temp.path();
    let tasks = open_task_store(&repo.join(".cas")).unwrap();
    let write = |path: &str, body: &str| {
        std::fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
        std::fs::write(repo.join(path), body).unwrap();
    };

    git(repo, &["checkout", "-q", "factory/test-agent"]);
    write("src/two.rs", "pub fn two() { /* rebuilt */ }\n");
    write("hub-web/dist/chunk-a-OLD.js", "member one bundle\n");
    git(repo, &["add", "src", "hub-web"]);
    git(repo, &["commit", "-q", "-m", &format!("{TASK}: rebuild bundle")]);
    let one = git(repo, &["rev-parse", "HEAD"]);
    let mut first = tasks.get(TASK).unwrap();
    first.deliverables.factory_branch_anchor = Some(one);
    tasks.update(&first).unwrap();

    git(repo, &["checkout", "-q", "-b", "factory/second-agent", "main"]);
    write("src/three.rs", "pub fn three() {}\n");
    write("hub-web/dist/chunk-b-OLD.js", "member two bundle\n");
    git(repo, &["add", "src", "hub-web"]);
    git(repo, &["commit", "-q", "-m", &format!("{SECOND}: second member")]);
    let two = git(repo, &["rev-parse", "HEAD"]);
    let mut second = Task::new(SECOND.into(), "Second batch delivery".into());
    second.assignee = Some("test-agent".into());
    second.status = TaskStatus::AwaitingMerge;
    second.deliverables.factory_branch_anchor = Some(two);
    second.deliverables.parked_branch = Some("factory/second-agent".into());
    tasks.add(&second).unwrap();
    tasks
        .add_dependency(&cas::types::Dependency::new(
            SECOND.into(),
            "cas-be01".into(),
            cas::types::DependencyType::ParentChild,
        ))
        .unwrap();

    git(repo, &["branch", "-D", "batch/X"]);
    git(repo, &["checkout", "-q", "-b", "batch/X", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "batch: member one", "factory/test-agent"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "batch: member two", "factory/second-agent"]);
    git(repo, &["rm", "-q", "hub-web/dist/chunk-a-OLD.js", "hub-web/dist/chunk-b-OLD.js"]);
    write("hub-web/dist/chunk-NEW.js", "rebuilt from merged source\n");
    git(repo, &["add", "hub-web"]);
    git(repo, &["commit", "-q", "-m", "build: rebuild Commander bundle"]);
    let batch_tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "Merge batch X", "batch/X"]);
    git(repo, &["checkout", "-q", "factory/test-agent"]);

    for id in [TASK, SECOND] {
        let staged = stage_task(supervisor.clone(), id, &batch_tip).await;
        assert!(staged.is_ok(), "{id}: {staged:?}");
        let text = close_task(worker.clone(), id, None).await;
        let task = tasks.get(id).unwrap();
        assert_eq!(task.status, TaskStatus::Closed, "{id}: {text}");
        assert!(task.deliverables.integration_batch.is_some(), "{id} closed through the staged batch");
    }
}
