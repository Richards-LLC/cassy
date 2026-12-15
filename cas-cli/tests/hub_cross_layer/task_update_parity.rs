use super::*;

/// A task note without its `[YYYY-MM-DD HH:MM] ` stamp, so two updates made
/// a minute apart compare equal.
fn unstamped_notes(task: &cas_types::Task) -> Vec<String> {
    task.notes
        .split("\n\n")
        .map(|note| {
            note.split_once("] ")
                .filter(|(stamp, _)| stamp.starts_with('['))
                .map_or(note, |(_, body)| body)
                .to_string()
        })
        .collect()
}

pub(super) async fn supervisor_task_update(
    fixture: &OpsFixture,
    id: &str,
    assignee: &str,
    notes: Option<&str>,
) {
    let core = crate::mcp::CasCore::with_daemon(fixture.cas_dir.clone(), None, None);
    let request: crate::mcp::tools::TaskUpdateRequest = serde_json::from_value(serde_json::json!({
        "id": id,
        "assignee": assignee,
        "notes": notes,
    }))
    .unwrap();
    core.cas_task_update_with_target(request, None, None, false, None, None)
        .await
        .expect("the supervisor's task update succeeds");
}

/// O5 (S3): assigning from the hub runs the supervisor's `task_update`: the
/// same assignee and the same task note as that call, audited, followed by
/// FleetChanged, and answered with the inverse operation Undo sends.
/// Unassigning is the same operation with a null assignee.
#[tokio::test]
async fn operations_assign_task_matches_task_update() {
    let fixture = ops_fixture(operate_scopes());
    let mut events = fixture.events.subscribe();
    let hub_task = ready_task(&fixture, "cas-asg1");
    let mcp_task = ready_task(&fixture, "cas-asg2");

    let (status, body) = fixture
        .operate(assign_op(
            "6f1c2d3e-0000-4000-8000-000000000101",
            "cas-asg1",
            Some("swift-lark-3"),
            &hub_task.updated_at.to_rfc3339(),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let outcome = &body["outcome"];
    assert_eq!(outcome["kind"], "assign_task", "{body}");
    assert_eq!(outcome["task_id"], "cas-asg1");
    assert_eq!(outcome["assignee"], "swift-lark-3");
    assert!(outcome["prior_assignee"].is_null(), "{body}");

    let assigned = stored_task(&fixture, "cas-asg1");
    assert_eq!(assigned.assignee.as_deref(), Some("swift-lark-3"));
    assert_eq!(outcome["updated_at"], assigned.updated_at.to_rfc3339());
    let note = unstamped_notes(&assigned).pop().unwrap_or_default();
    assert!(
        note.contains("swift-lark-3") && note.contains("Commander"),
        "the assignment leaves a task note naming the assignee and Commander: {note:?}"
    );

    // The supervisor's own task update with that note yields the same task.
    supervisor_task_update(&fixture, "cas-asg2", "swift-lark-3", Some(&note)).await;
    let reference = stored_task(&fixture, "cas-asg2");
    assert_eq!(assigned.assignee, reference.assignee);
    assert_eq!(unstamped_notes(&assigned), unstamped_notes(&reference));
    assert_eq!(assigned.status, reference.status);
    assert_eq!(
        assigned.deliverables.handoff_branches,
        reference.deliverables.handoff_branches
    );
    assert_ne!(assigned.updated_at, hub_task.updated_at, "the update is stamped");
    let _ = mcp_task;

    // Undo is the inverse operation, preconditioned on the state just made.
    assert_eq!(
        outcome["inverse"],
        serde_json::json!({
            "op": {"kind": "assign_task", "task_id": "cas-asg1", "assignee": null},
            "expected": {"updated_at": assigned.updated_at.to_rfc3339(), "assignee": "swift-lark-3"},
        })
    );
    let audit = fixture.audit("operation:assign_task");
    let outcomes: Vec<_> = audit.iter().map(|row| row["outcome"].as_str().unwrap()).collect();
    assert_eq!(outcomes, ["requested", "allowed"], "{audit:?}");
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("FleetChanged is emitted")
        .unwrap();
    assert_eq!(event.kind, MachineEventKind::FleetChanged);

    // Unassign: the inverse, sent as Undo would send it.
    let mut undo = outcome["inverse"].clone();
    undo["op_id"] = "6f1c2d3e-0000-4000-8000-000000000102".into();
    let (status, body) = fixture.operate(undo).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["outcome"]["assignee"].is_null(), "{body}");
    assert_eq!(body["outcome"]["prior_assignee"], "swift-lark-3");
    let unassigned = stored_task(&fixture, "cas-asg1");
    assert_eq!(unassigned.assignee, None);
    supervisor_task_update(&fixture, "cas-asg2", "", None).await;
    assert_eq!(stored_task(&fixture, "cas-asg2").assignee, None);
}
