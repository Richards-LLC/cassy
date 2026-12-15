//! `quality_ledger` through the `cas` application: a receipt-bound review's
//! cycle and the quality-turn backfill come from the application.

use crate::quality_ledger::*;
use cas_store::{CheckOutcome, CheckStage, QualityPayload};
use chrono::{Duration, Utc};

mod estimates;

#[test]
fn review_backfill_binds_the_reviewed_cycle_without_recounting_legacy_checks() {
    for cycle_bound in [false,true] {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = cas_types::Task::new("cas-rounds".into(), "Returned delivery".into());
    task.deliverables.factory_branch_anchor = Some("a".repeat(40));
    tasks.add(&task).unwrap();
    let cycle = cas_store::delivery_cycles(&root, &task.id).unwrap()[0].cycle_id.clone();
    let dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "worker", "supervisor",
        &cas_types::VerificationProofBoundary { receipt_id:cycle_bound.then(||cycle.clone()), ..cas_types::VerificationProofBoundary::task_at(cas_types::RepositoryProofBoundary {
            peer_premerge: None, repository_root: "/fixture".into(), worktree_root: "/fixture".into(),
            head_commit: if cycle_bound { "c".repeat(40) } else { "a".repeat(40) }, state_digest: "state".into(), target_branch: None,
            anchor_commits: if cycle_bound { vec![] } else { vec!["a".repeat(40)] },
        }) }, Utc::now() + Duration::minutes(10), false).unwrap();
    // The task has already advanced; a backfill must retain cycle 1.
    task = tasks.get(&task.id).unwrap();
    task.deliverables.decline_factory_branch_anchor();
    task.deliverables.delivery_cycle = 2;
    task.deliverables.factory_branch_anchor = Some("b".repeat(40));
    tasks.update(&task).unwrap();
    let mut verdict = cas_types::Verification::new("ver-round".into(), task.id.clone());
    verdict.provenance = cas_types::VerificationProvenance::TaskVerifier;
    verdict.status = cas_types::VerificationStatus::Rejected;
    verdict.dispatch_id = Some(dispatch.id.clone());
    check_run(&root, Check { natural_key: format!("verifier|{}", verdict.id), check_id: "task_verifier",
        stage: CheckStage::Verifier, outcome: CheckOutcome::Fail, task_id: Some(&task.id),
        sha: None, minutes: None, link: None, actor: None });
    assert!(verification_recorded(&root, &verdict));
    assert!(!verification_recorded(&root, &verdict));
    let events = cas_store::quality_events_for_task(&root, &task.id).unwrap();
    assert_eq!(events.len(), 2);
    let QualityPayload::CheckRun { review: Some(review), .. } = &events[1].payload else { panic!("missing review evidence") };
    assert_eq!(review.cycle_id.as_deref(), Some(cycle.as_str()));
    assert_eq!(review.provenance, "independent");
    assert_eq!(review.supersedes.as_deref(), Some(events[0].id.as_str()));
    verdict.id = "ver-direct".into();
    verdict.provenance = cas_types::VerificationProvenance::SupervisorDirect;
    verdict.dispatch_id = None;
    assert!(verification_recorded(&root, &verdict));
    let events = cas_store::quality_events_for_task(&root, &task.id).unwrap();
    let QualityPayload::CheckRun { review: Some(review), .. } = &events[2].payload else { panic!("missing direct verdict") };
    assert_eq!(review.cycle_id, None);
    assert_eq!(review.provenance, "supervisor_direct");
    verdict.id = "ver-peer".into();
    verdict.provenance = cas_types::VerificationProvenance::PeerAttested;
    verdict.dispatch_id = Some(dispatch.id);
    assert!(verification_recorded(&root, &verdict));
    let events = cas_store::quality_events_for_task(&root, &task.id).unwrap();
    let QualityPayload::CheckRun { review: Some(peer), .. } = &events[3].payload else { panic!("missing peer verdict") };
    assert_eq!(peer.provenance, "legacy");
    verdict.provenance = cas_types::VerificationProvenance::TaskVerifier;
    verdict.dispatch_id = None;
    assert!(verification_recorded(&root, &verdict));
    assert!(!verification_recorded(&root, &verdict));
    let events = cas_store::quality_events_for_task(&root, &task.id).unwrap();
    let QualityPayload::CheckRun { review: Some(enriched), .. } = &events[4].payload else { panic!("missing peer enrichment") };
    assert_eq!(enriched.provenance, "independent");
    assert_eq!(enriched.cycle_id, peer.cycle_id);
    assert_eq!(enriched.supersedes.as_deref(), Some(events[3].id.as_str()));
    verdict.provenance = cas_types::VerificationProvenance::PeerAttested;
    assert!(!verification_recorded(&root, &verdict));
    }
}

#[test]
fn backfill_does_not_count_dispatch_markers_as_failed_checks() {
    use cas_store::{RetrievalHitIdentity, RetrievalStore};
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let project = env.home().join("ledger-project");
    std::fs::create_dir_all(&project).unwrap();
    let root = crate::store::init_cas_dir(&project).unwrap();
    env.set("CAS_ROOT", &root);
    let task = cas_types::Task::new("cas-marker".into(), "Pending review".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    // The old producer persisted an Error before any verifier was run.
    let mut marker = cas_types::Verification::new("ver-marker".into(), task.id.clone());
    marker.provenance = cas_types::VerificationProvenance::System;
    marker.status = cas_types::VerificationStatus::Error;
    marker.summary = "Dispatch requested (vdispatch-marker) — waiting for review".into();
    cas_store::add_system_verification(&root, &marker).unwrap();
    let mut error = cas_types::Verification::new("ver-real-error".into(), task.id);
    error.status = cas_types::VerificationStatus::Error;
    error.summary = "Verifier tool failed to open the evidence".into();
    crate::store::open_verification_store(&root).unwrap().add(&error).unwrap();

    // Lifetime retrieval evidence is real, but its time scope cannot be
    // recovered from the totals. Backfill must not date it as a new sample.
    let retrieval = cas_store::SqliteRetrievalStore::open(&root).unwrap();
    retrieval.record_query(
        "prior-query", "query", "ambient_transition", "current-default-v1",
        Some("prior-session"),
        &[RetrievalHitIdentity { result_id: "mem-1".into(), document_type: "entry".into(), rank: 0 }],
    ).unwrap();

    backfill(&root, Utc::now() - Duration::minutes(1)).unwrap();
    assert_eq!(backfill(&root, Utc::now() - Duration::days(2)).unwrap(), 0);
    let events = cas_store::quality_events_between(&root, None, None).unwrap();
    assert!(events.iter().all(|event| !matches!(event.payload, QualityPayload::FeatureFeedback { .. })),
        "backfill invented a release-window measurement from lifetime evidence: {events:?}");
    let checks: Vec<_> = events.iter().filter_map(|event| match &event.payload {
        QualityPayload::CheckRun { check_id, outcome, .. } => Some((check_id.as_str(), *outcome)),
        _ => None,
    }).collect();
    assert_eq!(checks, [("task_verifier", CheckOutcome::Error)], "only the real failed check counts");
}
