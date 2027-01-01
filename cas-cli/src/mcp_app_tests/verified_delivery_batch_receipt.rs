//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/verified_delivery.rs` that need the `cas` application.

#[cfg(test)]
mod batch_landed_tests {
    use cas_types::{Task, TaskStatus};

    use crate::mcp::CasCore;
    use crate::mcp::tools::core::task::lifecycle::close_ops::verified_delivery::current;

    fn git(repo: &std::path::Path, args: &[&str]) -> String {
        let output = crate::bounded_process::Command::new("git")
            .arg("-C").arg(repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit(repo: &std::path::Path, path: &str, body: &str) -> String {
        std::fs::write(repo.join(path), body).unwrap();
        git(repo, &["add", path]);
        git(repo, &["commit", "-qm", path]);
        git(repo, &["rev-parse", "HEAD"])
    }

    #[test]
    fn batch_receipt_carries_an_anchor_past_the_reviewed_source_cas_47c2c() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["config", "user.name", "t"]);
        git(repo, &["config", "user.email", "t@example.invalid"]);
        let base = commit(repo, ".gitignore", ".cas/\nLEDGER.md\nvisual-qa/\nartifacts/\n");
        git(repo, &["checkout", "-q", "-b", "factory/w"]);
        let source = commit(repo, "work.txt", "delivery\n");
        git(repo, &["checkout", "-q", "main"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\nadvisory_only=false\n").unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("candidate-owner".into());
        let recorder = cas_types::Agent::new_with_role(
            "candidate-owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor,
        );
        core.open_agent_store().unwrap().register(&recorder).unwrap();
        let tasks = core.open_task_store().unwrap();
        let mut task = Task::new("cas-47c2".into(), "Batch member".into());
        task.origin_project = Some("fixture".into());
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(source.clone());
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            branch: "factory/w".into(), assignee: "worker".into(), base_sha: base.clone(),
        });
        tasks.add(&task).unwrap();
        let mut owner = Task::new("cas-47c3".into(), "Browser walk".into());
        owner.origin_project = task.origin_project.clone();
        owner.execution_note = Some("no-code".into());
        tasks.add(&owner).unwrap();

        let candidate = core.build_completion_candidate(&task, repo, "factory/w", "main").unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let mut verdict = cas_types::Verification::new("ver-47c2".into(), task.id.clone());
        verdict.provenance = cas_types::VerificationProvenance::System;
        verdict.dispatch_id = Some(dispatch.id.clone());
        cas_store::add_system_verification(&root, &verdict).unwrap();
        let connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(&connection, &dispatch.id, "candidate-owner", None, true).unwrap();

        git(repo, &["checkout", "-q", "factory/w"]);
        let anchor = commit(repo, "fix.txt", "correction after the solo review\n");
        git(repo, &["checkout", "-q", "main"]);
        git(repo, &["branch", "batch", "factory/w"]);
        let mut batch_task = Task::new("cas-47c4".into(), "Batch build".into());
        batch_task.origin_project = task.origin_project.clone();
        batch_task.status = TaskStatus::AwaitingMerge;
        batch_task.deliverables.factory_branch_anchor = Some(anchor.clone());
        batch_task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: cas_types::WorkTarget { repo_selector: "project:fixture".into(), target_branch: "main".into() },
            branch: "batch".into(), assignee: "worker".into(), base_sha: base,
        });
        tasks.add(&batch_task).unwrap();
        let batch = core.build_completion_candidate(&batch_task, repo, "batch", "main").unwrap();
        let batch_dispatch = cas_store::create_verification_dispatch_bound(
            &root, &batch_task.id, "candidate-owner", "candidate-owner",
            &cas_types::VerificationProofBoundary::task_at(batch.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let staging = batch.proof.head_commit.clone();
        git(repo, &["merge", "-q", "--ff-only", &staging]);
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        tasks.update(&task).unwrap();

        let reviewed = current(&root, &task).unwrap().unwrap();
        assert!(
            reviewed.merge_refusal(&root, repo, &task, "main", None).is_some(),
            "a landed anchor with no batch receipt must still wait for one",
        );
        assert!(
            core.verify_premerge_promotion(&task, &dispatch, &verdict.id, repo, "main").is_err(),
            "promotion waits for the same batch receipt",
        );

        cas_store::defer_qa_batch_evidence(&root, &task.id, &anchor).unwrap();
        let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
        let sweep = crate::qa_batch::production_tests::write_sweep(repo, &staging);
        let (ledger, artifact) = crate::qa_batch::production_tests::publish_walk(
            &artifacts, &root, repo, &owner, &task.id, &staging, &[(task.id.as_str(), Some(sweep.as_str()))],
        );
        let receipt = crate::qa_batch::prepare_receipt(
            &root, &recorder, "external-reviewer", std::slice::from_ref(&task.id), &staging,
            &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
        ).unwrap();
        cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
        assert!(
            reviewed.merge_refusal(&root, repo, &task, "main", None).is_some(),
            "a batch QA receipt without the batch's approved code verification carries nothing",
        );
        assert!(
            core.verify_premerge_promotion(&task, &dispatch, &verdict.id, repo, "main").is_err(),
            "promotion needs the batch's approved code verification too",
        );

        let mut batch_verdict = cas_types::Verification::new("ver-47c4".into(), batch_task.id.clone());
        batch_verdict.provenance = cas_types::VerificationProvenance::System;
        batch_verdict.dispatch_id = Some(batch_dispatch.id.clone());
        cas_store::add_system_verification(&root, &batch_verdict).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(&connection, &batch_dispatch.id, "candidate-owner", None, true).unwrap();
        assert_eq!(reviewed.merge_refusal(&root, repo, &task, "main", None), None);
        core.verify_premerge_promotion(&task, &dispatch, &verdict.id, repo, "main").unwrap();

        git(repo, &["checkout", "-q", "factory/w"]);
        let late = commit(repo, "late.txt", "pushed after the batch receipt\n");
        git(repo, &["checkout", "-q", "main"]);
        git(repo, &["merge", "-q", "--no-ff", "-m", "late", "factory/w"]);
        task.deliverables.factory_branch_anchor = Some(late);
        tasks.update(&task).unwrap();
        assert!(
            reviewed.merge_refusal(&root, repo, &task, "main", None).is_some(),
            "a correction the batch receipt never named is unreviewed",
        );
        assert!(
            core.verify_premerge_promotion(&task, &dispatch, &verdict.id, repo, "main").is_err(),
            "promotion refuses the same unnamed correction",
        );
    }
}
