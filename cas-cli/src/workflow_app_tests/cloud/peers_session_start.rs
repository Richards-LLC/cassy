//! `cloud::peers_session_start` through the `cas` application: the block is
//! measured against the application's SessionStart budget.

use crate::cloud::coordinator::AgentInfo;
use crate::cloud::peers_detail::{PeerReport, assemble_peer_details};
use crate::cloud::peers_session_start::*;
use chrono::{Duration, Utc};
use serde_json::json;

const REPO: &str = "github.com/acme/widgets";
const PREFIX: &str = "mcp__cas__";

fn agent(id: &str, role: &str, machine: &str, age: i64) -> serde_json::Value {
    json!({
        "id": id, "name": id, "agent_type": "primary", "status": "active",
        "pid": null, "session_id": null, "machine_id": machine,
        "last_heartbeat": (Utc::now() - Duration::seconds(age)).to_rfc3339(),
        "active_tasks": 0, "user_id": "test-user", "team_id": "test-team", "project_id": "p",
        "metadata": {"role": role, "factory_session": format!("{id}-session"), "canonical_id": REPO,
                     "hostname": machine, "focus": "cas-epic"}
    })
}

fn report_from(agents: &[serde_json::Value], locks: &[serde_json::Value]) -> PeerReport {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let agents: Vec<AgentInfo> = agents
        .iter()
        .map(|a| serde_json::from_value(a.clone()).unwrap())
        .collect();
    let at = |l: &serde_json::Value, key: &str| {
        chrono::DateTime::parse_from_rfc3339(l[key].as_str().unwrap())
            .unwrap()
            .with_timezone(&Utc)
    };
    let leases: Vec<_> = locks
        .iter()
        .map(|l| crate::types::TaskLease {
            task_id: l["task_id"].as_str().unwrap().into(),
            agent_id: l["agent_id"].as_str().unwrap().into(),
            status: crate::types::LeaseStatus::Active,
            acquired_at: at(l, "renewed_at"),
            renewed_at: at(l, "renewed_at"),
            expires_at: at(l, "expires_at"),
            renewal_count: 1,
            epoch: 1,
            claim_reason: None,
        })
        .collect();
    let now = Utc::now();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut report = PeerReport::new(&root, None, true);
    report.status = "ready".into();
    report.canonical_id = Some(REPO.into());
    report.peers = assemble_peer_details(
        crate::cloud::peers::repo_peers(&agents, REPO, &[], None, now),
        &agents,
        &leases,
        &[],
        tasks.as_ref(),
        Some("test-user"),
        now,
    );
    report
}

#[test]
fn cas_97ff_block_fits_the_session_start_budget() {
    let mut agents: Vec<_> = (0..30)
        .map(|n| {
            let mut a = agent(&format!("peer-{n:02}-{}", "x".repeat(80)), "supervisor", &"m".repeat(90), 5);
            a["metadata"]["focus"] = json!("f".repeat(200));
            a
        })
        .collect();
    agents.extend((0..40).map(|n| agent(&format!("stale-{n}"), "supervisor", "s", 5_000)));
    let report = report_from(&agents, &[]);
    let full = render_session_start_peers(&report, PREFIX).unwrap();
    assert!(full.len() <= SESSION_START_PEERS_MAX_BYTES, "{} bytes", full.len());
    assert!(
        SESSION_START_PEERS_MAX_BYTES * 4 <= crate::hooks::handlers::session_budget::SESSION_START_BUDGET_BYTES,
        "the block stays a small share of the payload"
    );
    assert_eq!(
        full.lines().filter(|line| line.starts_with("- ")).count(),
        SESSION_START_PEER_ROWS,
        "{full}"
    );

    let compact = compact_session_start_peers(&report, PREFIX).unwrap();
    assert!(compact.len() < 200, "{compact}");
}
