//! Fixtures shared by `mcp_tests::cloud_peers_detail` and `cas-cli/src/workflow_app_tests/cloud/peers_detail.rs`.

use crate::cloud::coordinator::AgentInfo;
use crate::types::{LeaseStatus, TaskLease};
use chrono::{Duration, Utc};
use serde_json::json;

pub const REPO: &str = "github.com/acme/widgets";

pub fn agent(id: &str, role: &str, session: &str, machine: &str, repo: &str, age: i64) -> AgentInfo {
    serde_json::from_value(json!({
        "id": id, "name": id, "agent_type": "worker", "status": "active",
        "pid": null, "session_id": null, "machine_id": machine,
        "last_heartbeat": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
        "active_tasks": 0, "user_id": "test-user", "team_id": "test-team", "project_id": "test-project",
        "metadata": {"role": role, "factory_session": session, "canonical_id": repo,
                     "hostname": machine, "focus": "cas-epic", "branch": format!("factory/{id}")}
    }))
    .unwrap()
}

pub fn lease(id: &str, owner: &str, status: LeaseStatus, expires: i64) -> TaskLease {
    TaskLease {
        task_id: id.into(),
        agent_id: owner.into(),
        status,
        acquired_at: Utc::now() - Duration::minutes(10),
        renewed_at: Utc::now() - Duration::seconds(30),
        expires_at: Utc::now() + Duration::seconds(expires),
        renewal_count: 1,
        epoch: 1,
        claim_reason: None,
    }
}
