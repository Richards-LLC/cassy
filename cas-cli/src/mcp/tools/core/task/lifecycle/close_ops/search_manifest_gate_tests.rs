//! Unit tests for the cas-49f1 zero-hit search-manifest guardrail
//! ([`run_search_manifest_gate`]). Covers the cas-94a3 regression
//! scenario directly: a manifest where one search step (the
//! operator-turn grep pattern) returned 0 hits while sibling greps
//! against the same corpus returned hundreds.
use super::*;

fn spike_task() -> Task {
    Task {
        id: "cas-test-spike".to_string(),
        title: "investigation task".to_string(),
        status: TaskStatus::InProgress,
        task_type: TaskType::Spike,
        ..Default::default()
    }
}

fn code_task() -> Task {
    Task {
        id: "cas-test-code".to_string(),
        title: "code task".to_string(),
        status: TaskStatus::InProgress,
        task_type: TaskType::Task,
        ..Default::default()
    }
}

fn req_with_manifest(id: &str, manifest_json: Option<&str>) -> TaskCloseRequest {
    TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.to_string(),
        reason: None,
        supervisor_override: None,
        search_manifest: manifest_json.map(str::to_string),
        commit_receipt: None,
    }
}

/// cas-94a3 regression: the `"type":"human"` grep returned 0 hits in
/// every one of 4 project sweeps while the sibling `"type":"user"`
/// grep returned 207. A manifest reporting that exact shape must
/// produce a warning note, not a silent Proceed.
#[test]
fn cas_94a3_zero_hit_step_amid_nonzero_siblings_is_flagged() {
    let t = spike_task();
    let manifest = serde_json::json!([
        {"command": "grep -o '\"message\":{\"type\":\"human\"[^}]*}' project-a/*.jsonl", "hits": 0},
        {"command": "grep -c '\"type\":\"user\"' project-a/*.jsonl", "hits": 207},
    ])
    .to_string();
    let req = req_with_manifest(&t.id, Some(&manifest));
    match run_search_manifest_gate(&t, &req) {
        SearchManifestGateOutcome::AppendWarningNote(note) => {
            assert!(
                note.contains("ZERO_HIT_SEARCH_WARNING"),
                "note must be loud: {note}"
            );
            assert!(
                note.contains("type\":\"human"),
                "note must name the offending command: {note}"
            );
        }
        SearchManifestGateOutcome::Proceed => {
            panic!("a zero-hit search step must not pass silently")
        }
    }
}

#[test]
fn manifest_with_all_nonzero_hits_proceeds_silently() {
    let t = spike_task();
    let manifest = serde_json::json!([
        {"command": "grep -c foo file", "hits": 3},
        {"command": "grep -c bar file", "hits": 12},
    ])
    .to_string();
    let req = req_with_manifest(&t.id, Some(&manifest));
    assert!(matches!(
        run_search_manifest_gate(&t, &req),
        SearchManifestGateOutcome::Proceed
    ));
}

#[test]
fn missing_manifest_proceeds_silently_even_for_spike() {
    let t = spike_task();
    let req = req_with_manifest(&t.id, None);
    assert!(matches!(
        run_search_manifest_gate(&t, &req),
        SearchManifestGateOutcome::Proceed
    ));
}

/// AC3: ordinary code tasks must be entirely unaffected — the gate
/// doesn't even look at the manifest for a non-Spike task, so a
/// zero-hit entry there is never surfaced.
#[test]
fn ordinary_code_task_is_never_gated_even_with_zero_hit_manifest() {
    let t = code_task();
    let manifest = serde_json::json!([{"command": "grep -c foo file", "hits": 0}]).to_string();
    let req = req_with_manifest(&t.id, Some(&manifest));
    assert!(matches!(
        run_search_manifest_gate(&t, &req),
        SearchManifestGateOutcome::Proceed
    ));
}

#[test]
fn malformed_manifest_json_is_flagged_not_silently_ignored() {
    let t = spike_task();
    let req = req_with_manifest(&t.id, Some("not json at all"));
    match run_search_manifest_gate(&t, &req) {
        SearchManifestGateOutcome::AppendWarningNote(note) => {
            assert!(note.contains("WARNING"), "note must warn: {note}");
        }
        SearchManifestGateOutcome::Proceed => {
            panic!("malformed manifest must not proceed silently")
        }
    }
}
