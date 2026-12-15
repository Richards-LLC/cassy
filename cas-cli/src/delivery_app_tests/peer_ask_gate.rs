//! `peer_ask_gate` through the `cas` application: the operator notice an
//! override sends, and the real MCP `worktree_merge` path the gate holds.

use std::path::Path;

use rmcp::{ErrorData, model::CallToolResult};

use cas_delivery::peer_ask_gate::test_support::github_merge_refusal_with_owner;
use crate::mcp::CasCore;
use crate::peer_ask_gate::*;
use crate::ui::factory::OperatorReplyPayload;

fn sent_ask(conn: &rusqlite::Connection, cloud_id: &str, body: &str) {
    sent_ask_from(conn, "sup-soundwave", cloud_id, body);
}

fn sent_ask_from(conn: &rusqlite::Connection, sender: &str, cloud_id: &str, body: &str) {
    sent_message_from(conn, sender, cloud_id, body, Some("ask"));
}

fn sent_message_from(conn: &rusqlite::Connection, sender: &str, cloud_id: &str, body: &str, kind: Option<&str>) {
    let payload = serde_json::json!({
        "body": crate::cloud::peer_mailbox::attach_message_intent(body, kind, false).unwrap(),
        "recipient_agent_id": "p",
    });
    conn.execute(
        "INSERT INTO peer_message_outbox (sender_agent_id, sender_name, recipient, payload, state, created_at, next_attempt_at, cloud_id)
         VALUES (?3, 'cosmic-shark-29', 'lively-cheetah-57@prowl', ?1, 'sent', strftime('%s','now') - 60, 0, ?2)",
        rusqlite::params![payload.to_string(), cloud_id, sender],
    )
    .unwrap();
}

fn fixture() -> (crate::test_env_guard::TestEnvGuard, tempfile::TempDir, std::path::PathBuf, rusqlite::Connection) {
    let env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::store::open_prompt_queue_store(&root).unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    (env, temp, root, conn)
}

/// The operator turn a queued notice became.
struct OperatorNotice {
    kind: &'static str,
    summary: String,
    message: String,
}

fn operator_notice(prompt: &str) -> serde_json::Result<OperatorNotice> {
    let payload: OperatorReplyPayload = serde_json::from_str(prompt)?;
    Ok(OperatorNotice {
        kind: payload.kind.as_str(),
        summary: payload.summary,
        message: payload.message,
    })
}

/// The MCP core of the merging supervisor.
fn merge_core(root: &Path, supervisor: String) -> CasCore {
    let core = CasCore::with_daemon(root.to_path_buf(), None, None);
    core.set_agent_id_for_testing(supervisor);
    core
}

/// `worktree_merge` of `branch` for `task`, as the supervisor calls it.
async fn mcp_merge(core: &CasCore, branch: &str, task: &str) -> Result<CallToolResult, ErrorData> {
    core.worktree_merge(branch, false, Some(task), false, Some(false), false, None)
        .await
}

/// Replay of gabber PR #4249 (Nov 5): the soundwave supervisor asked
/// prowl to review the PR, then merged it without an answer. The merge
/// is held while the ask is open, released by a reply, and an explicit
/// override lets it through only with a reason the operator sees.
#[test]
fn a_merge_waits_on_the_supervisors_unanswered_peer_ask_cas_bddf9() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::TempDir::new().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    crate::store::open_prompt_queue_store(&root).unwrap();
    crate::store::open_task_store(&root)
        .unwrap()
        .add(&cas_types::Task::new("cas-0c7f".into(), "Final review of batch 22".into()))
        .unwrap();
    let conn = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    sent_ask(&conn, "ask-4249", "CAS_MERGE_HOLD {\"task_id\":\"cas-0c7f\",\"pr\":4249}\nBatch 22 is FROZEN: PR #4249. Please run tender-finch-34's final review (cas-0c7f).");
    sent_ask(&conn, "ask-4251", "CAS_MERGE_HOLD {\"pr\":4251}\nCan you review PR #4251?");
    let merge = |pr| {
        merge_refusal(&root, "sup-soundwave", "cosmic-shark-29", Some("gabber-factory"),
            &MergeSubject { pr: Some(pr), ..Default::default() })
    };

    let refused = merge(4249).expect("open ask holds its PR");
    assert!(refused.contains("ask-4249"), "{refused}");
    assert!(merge(4250).is_none(), "an ask about another PR holds nothing");
    assert!(
        merge_refusal(&root, "sup-other", "other", None, &MergeSubject { pr: Some(4249), ..Default::default() }).is_none(),
        "only the merging supervisor's own asks hold its merge"
    );

    crate::store::open_task_store(&root)
        .unwrap()
        .append_note("cas-0c7f", &format!("{OVERRIDE_MARKER} ask-4249: 3 green gates; prowl silent 7h"))
        .unwrap();
    assert!(merge(4249).is_none(), "a visible override lets the merge through");
    let notices = crate::store::open_supervisor_queue_store(&root)
        .unwrap()
        .list_pending("operator")
        .unwrap();
    assert!(notices.iter().any(|notice| notice.payload.contains("prowl silent 7h")), "{notices:?}");
    crate::supervisor_notices::adopt_operator_notices(&root, "gabber-factory").unwrap();
    let operator = crate::store::open_prompt_queue_store(&root).unwrap()
        .peek_all(10).unwrap().into_iter().find(|row| row.target == "operator").unwrap();
    let payload = operator_notice(&operator.prompt).unwrap();
    assert_eq!(payload.kind, "blocker");
    assert!(!regex::Regex::new(r"^[a-z0-9_]+$").unwrap().is_match(&payload.summary), "{:?}", payload.summary);
    assert!(!payload.message.contains("ask-4249"), "ask identity stays in machine metadata");
    let notice: serde_json::Value = serde_json::from_str(&notices[0].payload).unwrap();
    assert_eq!(notice["kind"], "peer_ask_override");
    assert_eq!(notice["summary"], payload.summary);
    let events = cas_store::quality_events_between(&root, None, None).unwrap();
    assert!(events.iter().any(|event| event.task_id.as_deref() == Some("cas-0c7f")), "{events:?}");
    conn.execute(
        "INSERT INTO prompt_queue (source, target, prompt) VALUES ('peer:lively-cheetah-57@prowl', 'cosmic-shark-29',
         '<cas-peer-message v=\"1\" id=\"r1\" from=\"lively-cheetah-57\" from_agent=\"p\" machine=\"prowl\" repo=\"gabber-studio\" in_reply_to=\"ask-4251\" kind=\"answer\"/>')",
        [],
    )
    .unwrap();
    assert!(merge(4251).is_none(), "a peer reply answers the ask");
}

#[tokio::test]
async fn unlinked_peer_answer_releases_the_worktree_merge_gate_cas_7435() {
    let (_env, _temp, root, conn) = fixture();
    crate::store::open_task_store(&root).unwrap()
        .add(&cas_types::Task::new("cas-7435".into(), "peer boundary".into())).unwrap();
    let supervisor = cas_types::Agent::new_with_role(
        "sup-soundwave".into(), "cosmic-shark-29".into(), cas_types::AgentRole::Supervisor,
    );
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    let core = merge_core(&root, supervisor.id);
    sent_ask(&conn, "ask-7435", "CAS_MERGE_HOLD {\"task_id\":\"cas-7435\"}\nPlease relay the file boundary for cas-7435 before merging.");
    let before = mcp_merge(&core, "factory/missing-worker", "cas-7435")
        .await.expect_err("the unanswered ask must hold the real MCP merge path");

    conn.execute(
        "INSERT INTO prompt_queue (source, target, prompt) VALUES (?1, ?2, ?3)",
        rusqlite::params!["peer:lively-cheetah-57@prowl", "cosmic-shark-29",
            "<cas-peer-message v=\"1\" id=\"answer-7435\" from=\"lively-cheetah-57\" from_agent=\"p\" machine=\"prowl\" repo=\"cassy\" kind=\"answer\"/>\nRelayed the file boundary."],
    ).unwrap();
    let after = mcp_merge(&core, "factory/missing-worker", "cas-7435")
        .await.expect_err("the missing source remains subject to normal merge guards");
}

fn foreign_lane(root: &std::path::Path) -> (std::sync::Arc<dyn cas_store::TaskStore>, cas_types::Task, cas_types::Task) {
    let tasks = crate::store::open_task_store(root).unwrap();
    let mut epic = cas_types::Task::new("cas-bb45-epic".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    let mut task = cas_types::Task::new("cas-bb45-task".into(), "delivery".into());
    task.assignee = Some("factory/daring-kestrel-83".into());
    tasks.add(&epic).unwrap();
    tasks.add(&task).unwrap();
    tasks.add_dependency(&cas_types::Dependency::new(
        task.id.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild,
    )).unwrap();
    (tasks, epic, task)
}

fn realbuddy(agent: &str) -> Option<String> {
    (agent == "daring-kestrel-83").then(|| "realbuddy@example.com".to_string())
}

#[test]
fn a_raw_merge_of_another_users_pr_needs_the_operators_decision_cas_bb45() {
    let (mut env, temp, root, _conn) = fixture();
    let (tasks, epic, mut task) = foreign_lane(&root);
    let gh = temp.path().join("fake-gh");
    let stub = |head: &str| crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\nprintf '%s' '{{\"number\":4300,\"headRefName\":\"{head}\",\"headRefOid\":\"abc\"}}'\n"));
    stub("factory/daring-kestrel-83");
    env.set(crate::qa_pass::github_gate::GH_BIN_ENV, &gh);
    let git = |args: &[&str]| assert!(
        crate::bounded_process::Command::new("git").args(args).current_dir(temp.path()).status().unwrap().success());
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "https://github.com/acme/cassy.git"]);
    let merge = |command: &str, owner: &dyn Fn(&str) -> Option<String>| github_merge_refusal_with_owner(
        &root, temp.path(), command, "sup-soundwave", "cosmic-shark-29", None, &mut Vec::new(), owner);

    for command in [
        "gh pr merge 4300 --merge",
        "gh pr merge factory/daring-kestrel-83 --merge",
        "gh pr merge 4300 --repo acme/cassy --merge",
    ] {
        let refused = merge(command, &realbuddy).unwrap_or_else(|| panic!("{command} must be held"));
        assert!(refused.contains("ANOTHER USER'S DELIVERY") && refused.contains(&task.id), "{refused}");
    }
    assert!(merge("gh pr merge 4300 --merge", &|_| None).is_none(), "an agent of the supervisor's own account merges freely");
    assert!(merge("gh pr merge 4300 --repo acme/other --merge", &realbuddy).is_none(), "the same branch in another repository is another delivery");

    stub("feature/unrelated");
    assert!(merge("gh pr merge 4300 --merge", &realbuddy).is_none(), "a PR no delivery binds is not another user's");
    task.deliverables.delivery_pr_number = Some(4300);
    tasks.update(&task).unwrap();
    assert!(merge("gh pr merge 4300 --merge", &realbuddy).is_some(), "the recorded PR number binds the delivery");
    assert!(merge("gh pr merge 4300 --repo acme/other --merge", &realbuddy).is_none(), "the same PR number in another repository is another delivery");

    crate::recovery_decision::record(&root, tasks.as_ref(), &epic.id, "RealBuddy's lane is approved", chrono::Utc::now()).unwrap();
    assert!(merge("gh pr merge 4300 --merge", &realbuddy).is_none(), "the operator's decision releases it");
}

/// Verifier ver-37f17bf1f171 (2): `gh pr merge` with a branch or with no
/// argument resolves its PR like the QA merge guard and is held too.
#[test]
fn a_branch_or_bare_pr_merge_is_held_by_its_ask_cas_bddf9() {
    let (mut env, temp, root, conn) = fixture();
    sent_ask(&conn, "ask-branch", "CAS_MERGE_HOLD {\"pr\":4249}\nPlease review PR #4249 before staging.");
    let gh = temp.path().join("fake-gh");
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\nprintf '%s' '{\"number\":4249}'\n");
    env.set(crate::qa_pass::github_gate::GH_BIN_ENV, &gh);
    for command in ["gh pr merge release/rebuild-batch-22 --merge", "gh pr merge --squash"] {
        let refused = github_merge_refusal(&root, temp.path(), command, "sup-soundwave", "cosmic-shark-29", None)
            .unwrap_or_else(|| panic!("{command} must be held"));
        assert!(refused.contains("ask-branch"), "{refused}");
    }
}
