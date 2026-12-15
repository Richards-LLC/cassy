use super::*;

/// A supervisor close can win the create race after a worker's earlier
/// read. Exercise that same production dispatcher deterministically.
#[test]
fn concurrent_supervisor_dispatch_returns_pending_to_worker_cas_3792() {
    for cycle_bound in [false,true] {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    let tasks = crate::store::open_task_store_local(&root).unwrap();
    let mut task = Task::new("cas-racing-close".into(), "No delivery".into());
    task.assignee = Some("worker".into());
    tasks.add(&task).unwrap();
    let boundary = cas_types::VerificationProofBoundary { receipt_id: cycle_bound.then(|| "dc-close".to_string()), ..cas_types::VerificationProofBoundary::task() };
    let original = cas_store::create_verification_dispatch_bound(
        &root,
        "cas-racing-close",
        "supervisor",
        "supervisor",
        &boundary,
        chrono::Utc::now() + chrono::Duration::minutes(10),
        false,
    )
    .unwrap();

    for claimed in [false, true] {
        if claimed {
            cas_store::claim_verification_dispatch_bound(
                &root,
                &original.id,
                "supervisor",
                "verifier",
                "capability",
            )
            .unwrap();
        }
        let before = cas_store::get_verification_dispatch(&root, &original.id).unwrap();
        let different_boundary = cas_types::VerificationProofBoundary::delivery(
            "wcr-other-proof".into(),
            "transaction-for-other-proof".into(),
        );
        for (requester, owner, requested) in [
            // First row is the RED reproducer: requester is the ONLY
            // changed field, not the owner or full proof boundary.
            ("worker", "supervisor", &boundary),
            ("supervisor", "other-owner", &boundary),
            ("supervisor", "supervisor", &different_boundary),
        ] {
            let mut current = tasks.get(&task.id).unwrap();
            current.deliverables.no_delivery_close_intent = None;
            tasks.update(&current).unwrap();
            let outcome = request_close_verification_dispatch(
                &root,
                &original.task_id,
                requester,
                owner,
                requested,
                false,
                Some(("Measured no source delivery", Some("worker"))),
                None,
                None,
                None,
            )
            .expect("active dispatch is verification-pending, never INTERNAL_ERROR");
            match outcome {
                CloseVerificationDispatch::AlreadyActive(active) => assert_eq!(active, before),
                other => panic!(
                    "must return the exact active dispatch without reusing its authority: {other:?}"
                ),
            }
            let intent = tasks.get(&task.id).unwrap().deliverables.no_delivery_close_intent;
            if requester == "worker" {
                let saved = intent.expect("matching active proof must retain the worker's no-delivery declaration");
                assert_eq!(saved.dispatch_id, original.id);
                assert_eq!(saved.assignee.as_deref(), Some("worker"));
            } else {
                assert!(intent.is_none(), "different owner/proof must not acquire close intent");
            }
            assert_eq!(
                cas_store::get_latest_verification_dispatch(&root, &original.task_id)
                    .unwrap()
                    .unwrap(),
                before
            );
        }
    }
    }
}
