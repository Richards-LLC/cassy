//! `peer_ask_gate` tests that need nothing from the `cas` application.

use std::path::Path;
use rmcp::{ErrorData, model::CallToolResult};
use crate::CasCore;
use crate::test_fixtures::peer_ask_gate::*;
use crate::test_fixtures::peer_ask_gate::fixture;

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
