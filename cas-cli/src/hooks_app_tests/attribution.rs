//! Hook tests from `crates/cas-hooks/src/handlers/handlers_events/attribution.rs` that need the `cas` application.

use crate::hooks::HookInput;
use crate::hooks::handlers::handlers_events::capture_file_change_for_attribution;
use crate::store::{open_agent_store, open_commit_link_store, open_file_change_store, open_task_store};
use crate::types::{Agent, AgentRole, Task, TaskStatus};
use crate::store::init_cas_dir;
use crate::test_env_guard::TestEnvGuard;
use crate::bounded_process::Command;

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        // Setup commits long predate the call a test replays.
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn git_output(dir: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).expect("git stdout")
}

fn worker_task_fixture(session: &str) -> (
    TestEnvGuard,
    tempfile::TempDir,
    std::path::PathBuf,
    Agent,
    Task,
    std::sync::Arc<dyn crate::store::TaskStore>,
) {
    let env = super::fixtures::home_env_with(&[
        ("CAS_FACTORY_MODE", None),
        ("CAS_SESSION_ID", None),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().to_path_buf();
    let cas_root = init_cas_dir(&repo).expect("init cas");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("seed.txt"), "seed\n").unwrap();
    git(&repo, &["add", "seed.txt"]);
    git(&repo, &["commit", "-q", "-m", "seed"]);
    git(&repo, &["checkout", "-q", "-b", "factory/test-worker"]);

    let agent_store = open_agent_store(&cas_root).expect("agent store");
    let mut agent = Agent::new(session.to_string(), "test-worker".to_string());
    agent.role = AgentRole::Worker;
    agent_store.register(&agent).expect("register worker");
    let task_store = open_task_store(&cas_root).expect("task store");
    let mut task = Task::new("cas-034e-test".to_string(), "commit anchor".to_string());
    task.status = TaskStatus::InProgress;
    task.assignee = Some("test-worker".to_string());
    task_store.add(&task).expect("add task");
    agent_store
        .try_claim(&task.id, &agent.id, 600, None)
        .expect("claim task");

    (env, temp, cas_root, agent, task, task_store)
}

#[test]
fn grok_camel_case_terminal_hook_records_anchor_and_attribution() {
    let (mut env, _temp, cas_root, agent, task, task_store) = worker_task_fixture("session-worker");
    env.set("CAS_AGENT_ROLE", "worker");
    env.set("CAS_FACTORY_WORKER_CLI", "grok");
    let repo = cas_root.parent().expect("repo");
    let work_path = repo.join("work.rs");
    std::fs::write(&work_path, "fn grok_work() {}\n").unwrap();
    git(repo, &["add", "work.rs"]);

    // Seed the uncommitted file-change record that commit attribution
    // links. The Grok terminal fixture below must turn this into a
    // committed attribution record as well as anchoring the active task.
    capture_file_change_for_attribution(
        &cas_root,
        &HookInput {
            session_id: agent.id.clone(),
            cwd: repo.display().to_string(),
            tool_input: Some(serde_json::json!({
                "file_path": work_path,
                "content": "fn grok_work() {}\n"
            })),
            ..Default::default()
        },
        "Write",
    );

    let output = Command::new("git")
        .args(["commit", "-m", "fix: grok hook work"])
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("grok fixture commit");
    assert!(output.status.success(), "grok fixture commit failed");
    let stdout = String::from_utf8(output.stdout).expect("commit stdout");
    let expected = git_output(repo, &["rev-parse", "HEAD"]).trim().to_string();

    // Exact Grok Build command-hook envelope: camelCase common/tool
    // fields, real terminal tool name, and toolResult (not
    // Claude's tool_response).
    let fixture = serde_json::json!({
        "hookEventName": "post_tool_use",
        "sessionId": agent.id,
        "cwd": repo,
        "workspaceRoot": repo,
        "permissionMode": "default",
        "toolName": "run_terminal_command",
        "toolInput": {"command": "git commit -m 'fix: grok hook work'"},
        "toolResult": {"exitCode": 0, "stdout": stdout},
        "toolUseId": "grok-tool-use-1",
        "toolInputTruncated": false,
        "timestamp": "2026-04-14T12:00:00Z"
    });
    let input: HookInput = serde_json::from_value(fixture).expect("Grok hook fixture");

    crate::hooks::handle_post_tool_use(&input, Some(&cas_root)).expect("Grok PostToolUse hook");

    let anchored = task_store.get(&task.id).expect("anchored task");
    assert_eq!(
        anchored.deliverables.factory_branch_anchor.as_deref(),
        Some(expected.as_str()),
        "Grok run_terminal_command must use Bash-equivalent anchoring"
    );

    let commit_link = open_commit_link_store(&cas_root)
        .expect("commit link store")
        .get(&expected)
        .expect("commit link lookup")
        .expect("Grok commit attribution");
    assert_eq!(commit_link.session_id, input.session_id);
    assert_eq!(commit_link.files_changed, vec!["work.rs"]);

    let committed_changes = open_file_change_store(&cas_root)
        .expect("file change store")
        .list_by_commit(&expected)
        .expect("committed attribution records");
    assert_eq!(committed_changes.len(), 1);
    assert_eq!(committed_changes[0].session_id, input.session_id);
}

/// Calls captured from one live Claude Code 2.1.355 session: a commit, one with
/// nothing to commit, the same failure swallowed by `|| true`, and a quiet one
/// followed by `git log`. Claude sends no exit code in any of them.
const CLAUDE_COMMITS: &str =
    include_str!("../../../crates/cas-core/src/hooks/fixtures/claude-2.1.355-git-commit.jsonl");
const CLAUDE_SESSION: &str = "8cf6cd2b-ccec-4543-98c3-b1766e4062f8";

/// Replay a captured call as it arrived. Only the SHA, the branch and the paths
/// become this repository's.
fn replay_claude(captured: &str, repo: &std::path::Path, cas_root: &std::path::Path, sha: &str) {
    let payload = captured
        .replace("8f7301e88c", &sha[..10])
        .replace("factory/zealous-phoenix-38", "factory/test-worker")
        .replace("/fixture/worktree", &repo.display().to_string());
    let input: HookInput = serde_json::from_str(&payload).unwrap();
    let event = input.hook_event_name.clone();
    crate::hooks::handle_hook_with_root(&event, input, || Some(cas_root)).expect("hook");
}

fn edit_file(cas_root: &std::path::Path, repo: &std::path::Path, file: &str) {
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join(file), "fn work() {}\n").unwrap();
    let input = HookInput {
        session_id: CLAUDE_SESSION.to_string(),
        cwd: repo.display().to_string(),
        tool_input: Some(serde_json::json!({"file_path": repo.join(file), "content": "fn work() {}\n"})),
        ..Default::default()
    };
    capture_file_change_for_attribution(cas_root, &input, "Write");
}

#[test]
fn captured_claude_commit_records_file_links_and_doc_marks() {
    let (_env, _temp, cas_root, _agent, task, task_store) = worker_task_fixture(CLAUDE_SESSION);
    let repo = cas_root.parent().expect("repo");
    std::fs::write(cas_root.join("config.toml"), "[project_overview]\nwatch_dirs = [\"src\"]\n").unwrap();
    edit_file(&cas_root, repo, "src/work.rs");
    git(repo, &["add", "src/work.rs"]);
    git(repo, &["commit", "-q", "-m", "fix: work"]);
    let sha = git_output(repo, &["rev-parse", "HEAD"]).trim().to_string();

    replay_claude(CLAUDE_COMMITS.lines().next().unwrap(), repo, &cas_root, &sha);

    // Close rules read an anchor as a delivery, so Claude records none.
    assert_eq!(task_store.get(&task.id).unwrap().deliverables.factory_branch_anchor, None);
    let link = open_commit_link_store(&cas_root).unwrap().get(&sha).unwrap().expect("commit link");
    assert_eq!(link.files_changed, vec!["src/work.rs"]);
    assert_eq!(open_file_change_store(&cas_root).unwrap().list_by_commit(&sha).unwrap().len(), 1);
    for marks in ["codemap-pending.json", "project-overview-pending.json"] {
        let marks = std::fs::read_to_string(cas_root.join(marks)).expect(marks);
        assert!(marks.contains(&sha) && marks.contains("src/work.rs"), "{marks}");
    }
}

#[test]
fn captured_claude_commit_that_made_nothing_records_nothing() {
    let (_env, _temp, cas_root, ..) = worker_task_fixture(CLAUDE_SESSION);
    let repo = cas_root.parent().expect("repo");
    let head = git_output(repo, &["rev-parse", "HEAD"]).trim().to_string();
    edit_file(&cas_root, repo, "src/work.rs");

    for refused in CLAUDE_COMMITS.lines().skip(1) {
        replay_claude(refused, repo, &cas_root, &head);
        let changes = open_file_change_store(&cas_root).unwrap();
        assert_eq!(changes.list_uncommitted(CLAUDE_SESSION).unwrap().len(), 1, "{refused}");
        assert!(!cas_root.join("codemap-pending.json").exists(), "{refused}");
    }
}

/// The captured quiet call with the command and output of a real one: nothing was
/// committed, and `git rev-parse HEAD` printed the commit that was already there.
#[test]
fn claude_failed_quiet_commit_that_prints_head_records_nothing() {
    let (_env, _temp, cas_root, ..) = worker_task_fixture(CLAUDE_SESSION);
    let repo = cas_root.parent().expect("repo");
    let head = git_output(repo, &["rev-parse", "HEAD"]).trim().to_string();
    edit_file(&cas_root, repo, "src/work.rs");
    let mut call: serde_json::Value =
        serde_json::from_str(CLAUDE_COMMITS.lines().nth(3).unwrap()).unwrap();
    call["tool_input"]["command"] =
        "git commit -q -m \"qa: cas-5131 local walk spec (not pushed)\"; git rev-parse HEAD".into();
    call["tool_response"]["stdout"] =
        format!("nothing added to commit but untracked files present\n{head}").into();

    replay_claude(&call.to_string(), repo, &cas_root, &head);

    let changes = open_file_change_store(&cas_root).unwrap();
    assert_eq!(changes.list_uncommitted(CLAUDE_SESSION).unwrap().len(), 1);
    assert!(open_commit_link_store(&cas_root).unwrap().get(&head).unwrap().is_none());
}

/// Commit now, unlike `git`, so the reflog dates the commit inside the call.
fn commit_now(repo: &std::path::Path, args: &[&str]) -> String {
    git_output(repo, &[&["commit", "-q", "--allow-empty"], args].concat());
    git_output(repo, &["rev-parse", "HEAD"]).trim().to_string()
}

#[test]
fn claude_commit_is_told_apart_from_another_process_and_from_the_one_it_amended() {
    let (_env, _temp, cas_root, ..) = worker_task_fixture(CLAUDE_SESSION);
    let repo = cas_root.parent().expect("repo");
    let changes = open_file_change_store(&cas_root).unwrap();
    let calls: Vec<_> = CLAUDE_COMMITS.lines().collect();

    // The captured quiet call made nothing; another process had just committed.
    edit_file(&cas_root, repo, "src/one.rs");
    let foreign = commit_now(repo, &["-m", "another process"]);
    replay_claude(calls[3], repo, &cas_root, &foreign);
    assert_eq!(changes.list_uncommitted(CLAUDE_SESSION).unwrap().len(), 1);

    // The same quiet call makes its commit, then the other process commits again.
    let quiet = commit_now(repo, &["-m", "nothing to commit, quiet"]);
    let foreign = commit_now(repo, &["-m", "another process"]);
    replay_claude(calls[3], repo, &cas_root, &foreign);
    assert_eq!(changes.list_by_commit(&quiet).unwrap().len(), 1);

    // `gitOperation` names the first commit of a call, here the replaced one.
    edit_file(&cas_root, repo, "src/two.rs");
    let subject = "fix(cas-02fd1144): count an automatic background move as running";
    let replaced = commit_now(repo, &["-m", subject]);
    let amended = commit_now(repo, &["--amend", "-m", &format!("{subject}\n\nbody")]);
    replay_claude(calls[0], repo, &cas_root, &replaced);
    assert_eq!(changes.list_by_commit(&amended).unwrap().len(), 1);
}
