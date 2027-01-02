//! Show the reviewer the passing runs recorded for a Rust delivery.

use super::*;
use crate::factory_worker_check::PassingTests;

const RECORD: &str = "tests.json";

pub(super) fn record(candidate: &Candidate, task: &Task) -> Result<(), String> {
    let repo = &candidate.repository;
    let head = &candidate.source_sha;
    if review_paths(repo, head, &candidate.target_sha)
        .is_some_and(|paths| !paths.iter().any(|path| path.ends_with(".rs")))
    {
        return Ok(());
    }
    // Carry rules use the worker checkout that produced earlier receipts.
    let checkout = crate::worktree::GitOperations::new(repo.to_path_buf())
        .list_worktrees().unwrap_or_default().into_iter()
        .find(|worktree| worktree.branch.as_deref() == Some(candidate.source_branch.as_str()))
        .map_or_else(|| repo.to_path_buf(), |worktree| worktree.path);
    let passing = PassingTests::new(&candidate.cas_root, &checkout, head)
        .with_target(&candidate.target_branch)
        .with_synced(&task.deliverables.test_receipts);
    let passed = passing.receipts();
    let not_run = if passed.is_empty() {
        vec!["No passing test receipts recorded for this delivery."]
    } else {
        vec![]
    };
    // What each shared build ran for whom, and what failed in one that split.
    let mut batches = Vec::new();
    for batch in passing.records().iter().filter_map(|(_, _, test)| test.batch.as_ref()) {
        if !batches.contains(&batch) { batches.push(batch); }
    }
    let mut evidence = serde_json::json!({"commit": head, "passed": passed, "not_run": not_run});
    if !batches.is_empty() {
        evidence["batches"] = serde_json::to_value(batches).map_err(|error| error.to_string())?;
    }
    std::fs::write(candidate.directory()?.join(RECORD), evidence.to_string())
        .map_err(|error| error.to_string())
}

/// The review input [`record`] left for this candidate.
pub(super) fn recorded(candidate: &Candidate) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(candidate.directory().ok()?.join(RECORD)).ok()?).ok()
}
