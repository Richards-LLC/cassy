//! No review starts on a delivery whose own tests were never run (cas-311ba680).
//!
//! `scripts/ci-test-impact.py lane` names the set and the capped runner writes
//! a receipt per passing run. This only compares the two; it runs no test.
//! What cannot be known never blocks: the reviewer is told instead.

use super::*;
use crate::factory_worker_check::test_decision::{Suite, TestDecision, decide};

pub(crate) use crate::factory_worker_check::test_decision::lane_command;

const RECORD: &str = "tests.json";

/// Hold a review whose delivery changes Rust until its printed test set has
/// passed on the source commit. `None` when it changes no Rust. The decision
/// is the shared read-only one the green-delivery wake also reads.
pub(super) fn require(core: &CasCore, task: &Task, repo: &Path, source: &str, target: &str) -> Result<Option<serde_json::Value>, McpError> {
    let started = std::time::Instant::now();
    let head = git(repo, &["rev-parse", source]).map_err(fail)?;
    let base = review_target_for_mode(repo, target, task.delivery_mode).map_err(fail)?;
    let decision = decide(&core.cas_root, task, repo, source, &head, target, &base);
    let outcome = match &decision {
        TestDecision::NoRust => return Ok(None),
        TestDecision::Passed(_) => "passed",
        TestDecision::Missing(_) => "missing",
        TestDecision::Unknown(_) => "unknown",
    };
    tracing::info!(task_id = %task.id, head, outcome, elapsed_ms = started.elapsed().as_millis() as u64, "Pre-review test receipts");
    let missing = match decision {
        TestDecision::Passed(tests) => return Ok(Some(tests)),
        TestDecision::Unknown(reason) => return Ok(Some(serde_json::json!({"commit": head, "unknown": reason}))),
        TestDecision::Missing(missing) => missing,
        TestDecision::NoRust => return Ok(None),
    };
    // Reopens the worker's ready for this commit. The time keeps a repeated hold its own row.
    cas_store::note_delivery_reason(
        &core.cas_root, &task.id, &cas_store::DeliveryReason::held("tests_not_run"),
        Some(&format!("{head} {}", chrono::Utc::now().to_rfc3339())),
        &core.get_agent_id().unwrap_or_else(|_| "unregistered".to_string()),
    );
    let mut error = fail(format!(
        "task {}: review not started. These suites have no passing run at {}:\n{}\nThe worker runs each command once on that commit, then retry the merge. If a crate cannot be built here, the worker sends the supervisor a blocker with the build error; the supervisor's decision note `tests not run: <crate>: <reason>` lets the review start without it",
        task.id, short_sha(&head),
        missing.iter().map(|suite| format!("- {}: {}", suite.label(), suite.command)).collect::<Vec<_>>().join("\n"),
    ));
    error.data = Some(serde_json::json!({
        "reason": "tests_not_run", "commit": head, "suites": missing.iter().map(Suite::label).collect::<Vec<_>>(),
    }));
    Err(error)
}

pub(super) fn record(candidate: &Candidate, tests: &serde_json::Value) -> Result<(), String> {
    std::fs::write(candidate.directory()?.join(RECORD), tests.to_string()).map_err(|error| error.to_string())
}

/// The review input [`record`] left for this candidate.
pub(super) fn recorded(candidate: &Candidate) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(candidate.directory().ok()?.join(RECORD)).ok()?).ok()
}
