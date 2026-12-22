//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/merge_gate.rs` that need the `cas` application.
//! The release-parent probe they share comes from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/release_parent.rs`.

use cas_types::{Task, TaskRisk, TaskStatus, TaskType, Verification};
use rmcp::handler::server::wrapper::Parameters;

use crate::git_evidence::{git_commit_is_ancestor, resolve_branch_sha};
use crate::mcp::CasCore;
use crate::mcp::tools::core::task::lifecycle::close_ops::commit_receipt_gate::validate_task_commit_receipt;
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_content_gate::{
    reviewed_delivery_drop_reason, run_factory_branch_merge_gate,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::{
    MergeStateGateOutcome, TaskCommitAttribution, run_factory_branch_merge_gate_with_attribution,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    base_req, commit_file_at, git, handoff_repo, head_sha, init_factory_repo, rev_parse_local,
    window_at, worker_task,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, delivery_content_presence_on_target_for_task, task_commit_identity,
    task_delivery_branch, verified_delivery,
};
#[cfg(unix)]
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    has_loaded_proof_note, scoped_proof_note_base,
};
use crate::release_reconcile::ParentOutcome;
use crate::test_env_guard::TestEnvGuard;

/// cas-fee3 / PR #1527: GitHub lands its own merge commit, never the
/// immutable synthetic commit the premerge verifier actually reviewed.
#[tokio::test]
async fn queue_landed_premerge_candidate_closes_cas_192b0() {
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store, open_worktree_store};
    use cas_types::{Agent, AgentRole, VerificationProofBoundary, WorkTarget, Worktree};
    for row in ["queue-landed", "methodology-cleared", "released-train", "queue-target-progress", "same-line-evolved", "batch-target-proof", "release-inventory-target", "source-absent", "partial-patch", "foreign-candidate", "corrected-after-park", "moved-base", "moved-base-partial", "stack-landed", "corrected-stack-landed", "corrected-stack-dropped"] {
        let mut env = TestEnvGuard::temp_home();
        let (dir, _bare) = handoff_repo();
        let p = dir.path();
        git(p, &["config", "user.name", "CAS fixture"]);
        git(p, &["config", "user.email", "cas@example.test"]);
        // cas-e06c: source and target independently edit nearby lines. The
        // reviewed merge lands intact, but reversing the source patch at
        // the merge-base fails because target changed its patch context.
        git(p, &["checkout", "-q", "main"]);
        std::fs::write(p.join("seed.txt"), "old\nmiddle\nbase\n").unwrap();
        git(p, &["commit", "-qam", "shared context before delivery"]);
        // cas-f822: generated output the delivery and the moved target both rewrite.
        let bundle = p.join("hub-web/dist/app.js");
        if row.starts_with("moved-base") {
            std::fs::create_dir_all(bundle.parent().unwrap()).unwrap();
            std::fs::write(&bundle, "a\nb\nc\nd\ne\nf\n").unwrap();
            git(p, &["add", "hub-web/dist/app.js"]);
            git(p, &["commit", "-qm", "build bundle"]);
        }
        if row == "release-inventory-target" {
            let skill = p.join("cas-cli/src/builtins/skills/codemap/SKILL.md");
            std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
            std::fs::write(skill, "fixture codemap instructions\n").unwrap();
            git(p, &["add", "."]); git(p, &["commit", "-qm", "skill revision"]);
        }
        if matches!(row, "released-train" | "partial-patch") {
            git(p, &["branch", "release-parent"]);
        }
        git(p, &["checkout", "-q", "factory/worker"]);
        git(p, &["merge", "-q", "main", "--no-edit"]);
        let release_start = head_sha(p);
        if row == "release-inventory-target" {
            std::fs::write(p.join("early.rs"), "early_delivery();\n").unwrap();
            git(p, &["add", "early.rs"]); git(p, &["commit", "-qm", "fix(cas-fee3): earlier task effect"]);
            std::fs::create_dir_all(p.join(".claude")).unwrap();
            std::fs::write(p.join(".claude/CODEMAP.md"), "delivered view\n").unwrap();
            std::fs::create_dir_all(p.join("changelog.d")).unwrap();
            std::fs::write(p.join("changelog.d/cas-fee3.md"), "### Fixed\n- proof entry\n").unwrap();
            git(p, &["add", ".claude/CODEMAP.md", "changelog.d/cas-fee3.md"]);
        }
        // cas-b811: the worker parked A, then pushed correction B onto
        // the lane; the candidate reviewed and the merge landed B.
        let parked = row.starts_with("corrected").then(|| {
            std::fs::write(p.join("first.rs"), "// first parked delivery\n").unwrap();
            git(p, &["add", "first.rs"]);
            git(p, &["commit", "-qm", "fix(cas-fee3): first parked delivery"]);
            head_sha(p)
        });
        std::fs::write(p.join("seed.txt"), "new\nmiddle\nbase\n").unwrap();
        git(p, &["add", "seed.txt"]);
        std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
        std::fs::write(p.join("second.rs"), "// second half of reviewed patch\n").unwrap();
        if row.starts_with("moved-base") {
            std::fs::write(&bundle, "A\nb\nc\nd\ne\nf\n").unwrap();
            git(p, &["add", "hub-web/dist/app.js"]);
        }
        if matches!(row, "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            let hook = p.join("cas-cli/src/hooks/probe.rs");
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(hook, "// reviewed enforcement change\n").unwrap();
            git(p, &["add", "cas-cli/src/hooks/probe.rs"]);
        }
        git(p, &["add", ".gitignore", "second.rs"]);
        git(p, &["commit", "-q", "-m", "fix(cas-fee3): delivery before queue landing"]);
        let source = head_sha(p);
        git(p, &["push", "-q", "origin", "factory/worker"]);
        git(p, &["checkout", "-q", "main"]);
        std::fs::write(p.join("seed.txt"), "old\nmiddle\ntarget\n").unwrap();
        git(p, &["commit", "-qam", "same-epic work beside the delivery"]);
        git(p, &["push", "-q", "origin", "main"]);
        let wt = tempfile::tempdir().unwrap();
        git(p, &["worktree", "add", "-q", wt.path().to_str().unwrap(), "factory/worker"]);
        let source = if row == "released-train" {
            // The incident's source already includes the reviewed target;
            // the synthetic candidate adds no file changes over the anchor.
            git(wt.path(), &["merge", "-q", "main", "--no-edit"]);
            git(wt.path(), &["push", "-q", "origin", "factory/worker"]);
            head_sha(wt.path())
        } else { source };
        let root = p.join(".cas");
        std::fs::create_dir_all(&root).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'cas-192b0-fixture'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
        open_store(&root).unwrap().init().unwrap();
        open_rule_store(&root).unwrap().init().unwrap();
        open_skill_store(&root).unwrap().init().unwrap();
        let tasks = open_task_store(&root).unwrap(); tasks.init().unwrap();
        let agents = open_agent_store(&root).unwrap(); agents.init().unwrap();
        agents.register(&Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
        let worktrees = open_worktree_store(&root).unwrap(); worktrees.init().unwrap();
        let worktree = Worktree::new(Worktree::generate_id(), "factory/worker".into(), "main".into(), wt.path().to_path_buf());
        worktrees.add(&worktree).unwrap();
        let mut task = worker_task("worker");
        task.id = "cas-fee3".into(); task.status = TaskStatus::AwaitingMerge;
        task.risk = vec![TaskRisk::None]; task.worktree_id = Some(worktree.id.clone());
        task.deliverables.factory_branch_anchor = Some(parked.clone().unwrap_or_else(|| source.clone()));
        task.deliverables.parked_branch = Some("factory/worker".into());
        task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:cas-192b0-fixture".into(), target_branch: "main".into() });
        if row == "methodology-cleared" { task.execution_note = Some("no-code".into()); }
        tasks.add(&task).unwrap();
        if matches!(row, "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
                work_target: task.deliverables.work_target.clone().unwrap(),
                assignee: "worker".into(), branch: "factory/worker".into(),
                base_sha: if row == "release-inventory-target" { release_start.clone() }
                    else { resolve_branch_sha(p, &format!("{source}^1")).unwrap() },
            });
            task.deliverables.parked_close_reason = Some("Reviewed delivery; scoped proof deferred to fixture assembly".into());
            tasks.update(&task).unwrap();
            assert_eq!(crate::mcp::tools::core::task::lifecycle::review_tier::tier_for_delivery(&task, p).unwrap().tier,
                crate::mcp::tools::core::task::lifecycle::review_tier::VerificationTier::Adversarial);
            std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'cas-192b0-fixture'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n[qa]\nevidence_gate = false\n").unwrap();
        }
        let core = CasCore::with_daemon(root.clone(), None, None);
        core.set_agent_id_for_testing("supervisor-id".into());
        let mut reviewed_task = task.clone();
        if row == "foreign-candidate" {
            reviewed_task.id = "cas-other".into(); tasks.add(&reviewed_task).unwrap();
        }
        let candidate = core.build_completion_candidate(&reviewed_task, p, "factory/worker", "main").unwrap();
        if row == "released-train" {
            assert_eq!(resolve_branch_sha(p, &format!("{source}^{{tree}}")).unwrap(), candidate.tree);
        }
        let mut dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "supervisor-id", "supervisor-id", &VerificationProofBoundary::task_at(candidate.proof.clone()), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
        let recorded = core.cas_verification_add(Parameters(crate::mcp::tools::VerificationAddRequest {
            task_id: task.id.clone(), status: "approved".into(), summary: "Reviewed premerge candidate before queue publication".into(), confidence: Some(1.0),
            coverage: None, approach: None, issues: None, files_reviewed: Some("delivery.rs,second.rs".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
        })).await;
        if row == "foreign-candidate" {
            let error = recorded.expect_err("another task's candidate cannot mint this task's verdict");

            // Legacy record reports this metadata error after persistence;
            // close must still refuse the foreign candidate's approval.
        } else {
            recorded.unwrap();
        }
        if row == "queue-target-progress" {
            std::fs::write(p.join("target-progress.txt"), "independent target work after review\n").unwrap();
            git(p, &["add", "target-progress.txt"]);
            git(p, &["commit", "-qm", "advance target after candidate review"]);
        }
        if row.starts_with("moved-base") {
            // The target rebuilds the bundle near the delivered line after review: the
            // landing is merge(B2, S) and the generated patch no longer matches.
            std::fs::write(&bundle, "a\nb\nc\nD\ne\nf\n").unwrap();
            git(p, &["commit", "-qam", "rebuild bundle after candidate review"]);
        }
        if row == "source-absent" {
            // Identical patch content without the bound source identity is insufficient.
            std::fs::write(p.join("delivery.rs"), "// task delivery\n").unwrap();
            std::fs::write(p.join("second.rs"), "// second half of reviewed patch\n").unwrap();
            std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
            std::fs::write(p.join("seed.txt"), "new\nmiddle\ntarget\n").unwrap();
            git(p, &["add", ".gitignore", "delivery.rs", "second.rs", "seed.txt"]);
        } else {
            if row.contains("stack") {
                // A stack PR lands the source through a nested merge, never as the landing's own second parent.
                git(p, &["checkout", "-q", "-b", "stack"]);
                git(p, &["merge", "-q", "--no-ff", "-m", "Merge commit into HEAD", "factory/worker"]);
                git(p, &["checkout", "-q", "main"]);
                git(p, &["merge", "-q", "--no-ff", "--no-commit", "stack"]);
            } else {
                git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/worker"]);
            }
            // The stacked landing keeps the parked anchor but drops the reviewed correction.
            if matches!(row, "partial-patch" | "moved-base-partial" | "corrected-stack-dropped") { git(p, &["rm", "-q", "-f", "second.rs"]); }
        }
        git(p, &["commit", "-q", "-m", "Merge pull request #1527: queue owns this commit"]);
        let landed = head_sha(p);
        if matches!(row, "released-train" | "partial-patch") {
            task.deliverables.green_merge_commit = Some(landed.clone());
            tasks.update(&task).unwrap();
        }
        assert_ne!(landed, candidate.proof.head_commit);
        if row == "corrected-after-park" {
            let parents = |sha: &str| (1..=2).map(|n| resolve_branch_sha(p, &format!("{sha}^{n}"))).collect::<Vec<_>>();
            assert_eq!(parents(&landed), parents(&candidate.proof.head_commit));
        }
        if matches!(row, "queue-landed" | "methodology-cleared" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target" | "corrected-after-park") {
            assert_eq!(resolve_branch_sha(p, &format!("{landed}^{{tree}}")).unwrap(), candidate.tree);
        }
        if row == "queue-target-progress" {
            assert_ne!(resolve_branch_sha(p, &format!("{landed}^{{tree}}")).unwrap(), candidate.tree);
        }
        if row == "source-absent" {
            assert_eq!(resolve_branch_sha(p, &format!("{landed}^{{tree}}")).unwrap(), candidate.tree);
        }
        assert!(!git_commit_is_ancestor(p, &candidate.proof.head_commit, "main"));
        if matches!(row, "released-train" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            // Publication records the reviewed mapping before sibling work
            // evolves the same file. Close must reuse that immutable map.
            git(p, &["push", "-q", "origin", "main"]);
            let verdict = cas_store::get_verification_for_dispatch(&root, &dispatch.id).unwrap().unwrap();
            core.verify_premerge_promotion(&task, &dispatch, &verdict.id, p, "main").unwrap();
        }
        if row == "batch-target-proof" {
            let proof = crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_at_target(p, "main", vec![source.clone()]).unwrap();
            dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "supervisor-id", "supervisor-id", &VerificationProofBoundary::task_at(proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            core.cas_verification_add(Parameters(crate::mcp::tools::VerificationAddRequest {
                task_id: task.id.clone(), status: "approved".into(), summary: "Reviewed the landed target before later sibling work".into(), confidence: Some(1.0),
                coverage: None, approach: None, issues: None, files_reviewed: Some("delivery.rs".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
            })).await.unwrap();
        }
        if row == "release-inventory-target" {
            std::fs::write(p.join(".claude/CODEMAP.md"), "release view\n").unwrap();
            std::fs::write(p.join("CHANGELOG.md"), "## [9.9.9] - 2026-11-10\n### Fixed\n- proof entry\n").unwrap();
            git(p, &["rm", "-q", "changelog.d/cas-fee3.md"]);
            git(p, &["add", ".claude/CODEMAP.md", "CHANGELOG.md"]);
            git(p, &["commit", "-qm", "release: v9.9.9"]);
        }
        let frozen_release = head_sha(p);
        if row == "release-inventory-target" {
            git(p, &["rm", "-q", "early.rs"]);
            git(p, &["commit", "-qm", "later target loses earlier task source"]);
        }
        if matches!(row, "same-line-evolved" | "batch-target-proof") {
            std::fs::write(p.join("delivery.rs"), "// later main work replaces the delivered line\n").unwrap();
            git(p, &["add", "delivery.rs"]);
            git(p, &["commit", "-q", "-m", "ordinary later evolution of the same delivered line"]);
        }
        // Later unrelated progress prevents full-target-tree equality being the proof.
        std::fs::write(p.join("later.txt"), "unrelated target progress\n").unwrap();
        git(p, &["add", "later.txt"]); git(p, &["commit", "-q", "-m", "advance target after queue publication"]);
        git(p, &["push", "-q", "origin", "main"]);
        if matches!(row, "released-train" | "partial-patch") {
            // cas-3806 / cas-abb0: after release, the published lane points
            // at main's merge, with the original train on its second parent.
            git(p, &["checkout", "-q", "release-parent"]);
            git(p, &["merge", "-q", "--no-ff", "main", "-m", "publish released train"]);
            git(p, &["push", "-q", "origin", "HEAD:main"]);
            assert!(git_commit_is_ancestor(p, &source, "origin/main"));
            assert!(!git_commit_is_ancestor(p, &candidate.proof.head_commit, "origin/main"));
        }
        if row == "methodology-cleared" {
            use crate::mcp::CasService;
            env.set("CAS_AGENT_ROLE", "supervisor");
            CasService::new(core.clone(), None).task(Parameters(serde_json::from_value(serde_json::json!({
                "action": "update", "id": task.id, "proof_scope_fix": true, "execution_note": "",
                "reason": "Correct the methodology label on the unchanged merged delivery",
            })).unwrap())).await.unwrap();
            task = tasks.get(&task.id).unwrap();
            assert!(task.execution_note.is_none());
            assert_eq!(cas_store::get_verification_dispatch(&root, &dispatch.id).unwrap().state,
                cas_types::VerificationDispatchState::Resolved);
        }
        // Probe the same containment guard as well as full close, so a
        // prior content gate cannot conceal a permissive partial-patch rule.
        match verified_delivery::current(&root, &task) {
            Err(_) if row == "foreign-candidate" => {},
            Ok(Some(reviewed)) => {
                if row == "released-train" {
                    let mut unpublished = task.clone();
                    unpublished.deliverables.green_merge_commit = Some(candidate.proof.head_commit.clone());
                    assert!(reviewed.merge_refusal(&root, p, &unpublished, "main", None).is_some());
                }
                assert_eq!(
                    reviewed.merge_refusal(&root, p, &task, "main", Some(&landed)).is_none(),
                    matches!(row, "queue-landed" | "methodology-cleared" | "released-train" | "queue-target-progress" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target" | "corrected-after-park" | "moved-base" | "stack-landed" | "corrected-stack-landed"), "containment guard: {row}",
                );
            },
            _ => panic!("missing task-bound review: {row}"),
        }
        if row.contains("stack") { continue; }
        if matches!(row, "same-line-evolved" | "batch-target-proof" | "release-inventory-target") {
            let ledger = p.join("release-ledger.md");
            let mut report = "# Release review\ncas-fee3 PASS\n".to_string();
            if row == "release-inventory-target" {
                let blob = |rev: &str, path: &str| resolve_branch_sha(p, &format!("{rev}:{path}")).unwrap();
                let manifest = crate::qa_batch::release_close::ReleaseTransformations {
                    project_id: "cas-192b0-fixture".into(), release_id: "v9.9.9".into(),
                    reviewed_sha: frozen_release.clone(), final_release_sha: frozen_release.clone(),
                    paths: vec![crate::qa_batch::release_close::ReleasePathTransformation {
                        path: ".claude/CODEMAP.md".into(), input_blobs: vec![blob(&source, ".claude/CODEMAP.md")],
                        output_blob: blob(&frozen_release, ".claude/CODEMAP.md"), producing_commit: frozen_release.clone(),
                        producer: "codemap".into(), producer_blob: blob(&frozen_release, "cas-cli/src/builtins/skills/codemap/SKILL.md"),
                    }],
                };
                report.push_str(&format!("\n```cassy-release-transformations\n{}\n```\n", serde_json::to_string(&manifest).unwrap()));
            }
            std::fs::write(&ledger, report).unwrap();
            let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
            let context = crate::artifacts::PublishContext {
                store: &artifacts,
                roots: crate::artifacts::paths::PublishRoots::new(&root, &p.join("artifacts"), &task.id),
                task_id: task.id.clone(), cloud: None,
            };
            let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact;
            let reviewed = if row == "release-inventory-target" { frozen_release.clone() } else { head_sha(p) };
            let receipt = crate::qa_batch::prepare_receipt(&root, &agents.get("supervisor-id").unwrap(), "supervisor-id", &[task.id.clone()], &reviewed, &artifact.id, &ledger, cas_store::RELEASE_VERDICT_SCHEMA).unwrap();
            cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
            let report = if row == "release-inventory-target" {
                use crate::qa_batch::{ReleaseScope, ReleaseProofRef, ReleaseProofKind};
                // Keep configured repository identity separate from local fixture transport.
                git(p, &["config", &format!("url.{}.insteadOf", _bare.path().to_str().unwrap()), "https://github.com/Example/Repo.git"]);
                git(p, &["remote", "set-url", "origin", "https://github.com/Example/Repo.git"]);
                let scope = ReleaseScope {
                    project_id: "cas-192b0-fixture".into(), repository: "Example/Repo".into(), release_id: "v9.9.9".into(),
                    reviewed_sha: frozen_release.clone(), final_release_sha: frozen_release.clone(),
                    promotion_pr: None, release_tag: None, constituent_epic_ids: Vec::new(), included_task_ids: vec![task.id.clone()],
                    no_code_members: Default::default(), proof_refs: vec![ReleaseProofRef {
                        kind: ReleaseProofKind::Review, artifact_id: artifact.id.clone(), sha256: artifact.sha256.clone(),
                        size_bytes: artifact.size_bytes, reviewed_sha: frozen_release.clone(), receipt_id: Some(receipt.id.clone()),
                    }],
                };
                let inventory = crate::qa_batch::resolve_release_inventory(&root, p, &scope).unwrap();
                let mut missing = inventory.clone(); missing.deliveries.clear();
                let bad = core.close_release_inventory_outcomes(&missing).await;
                assert!(matches!(bad.get(&task.id), Some(crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::Held(_))));
                let mut stale = inventory.clone(); stale.deliveries[0].generation = "retired-cycle".into();
                let bad = core.close_release_inventory_outcomes(&stale).await;
                assert!(matches!(bad.get(&task.id), Some(crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::Held(_))));
                // The earlier source commit is absent from today's moving target.
                // Full-range release measurement must retain it at the cut.
                let mut later_receipt = receipt.clone(); later_receipt.staging_sha = head_sha(p);
                let snapshot = tasks.get(&task.id).unwrap();
                let later = crate::qa_batch::release_close::ReleaseClose::for_receipt(&root, p, &snapshot, &later_receipt);
                let loss = later.scope(async { delivery_content_presence_on_target_for_task(p, &source, &head_sha(p), &task.id) }).await;
                assert!(matches!(loss, DeliveryContentPresence::Dropped { ref paths } if paths.contains(&"early.rs".into())));
                // cas-734b: recorded member approval survives a stale
                // whole-release proof; publication does not revalidate it.
                let mut stale_proof = inventory.clone(); stale_proof.scope.proof_refs[0].sha256 = "0".repeat(64);
                let outcomes = core.close_release_inventory_outcomes(&stale_proof).await;
                assert!(matches!(outcomes.get(&task.id), Some(crate::mcp::tools::core::task::lifecycle::merge_close::CassyMergeClose::Closed { .. })));
                assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed);
                probe_deleted_parent_and_single_pending_cycle(&core, &root, p, &scope, &task.id).await;
                outcomes.iter().map(|(id, outcome)| outcome.receipt(id)).collect::<Vec<_>>().join("\n")
            } else { core.close_release_covered_deliveries(&receipt).await };
            assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed, "{row}: {report}");
            assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id);
            continue;
        }
        let mut req = base_req(&task.id); req.commit_receipt = Some(landed);
        req.supervisor_override = Some(true); req.reason = Some("Reviewed queue delivery; scoped proof deferred to fixture assembly".into());
        let result = core.cas_task_close(Parameters(req)).await;
        let closed = tasks.get(&task.id).unwrap();
        assert_eq!(closed.status == TaskStatus::Closed, matches!(row, "queue-landed" | "methodology-cleared" | "released-train" | "queue-target-progress" | "same-line-evolved" | "batch-target-proof" | "release-inventory-target" | "corrected-after-park" | "moved-base"), "{row}: {result:?}");
        assert_eq!(cas_store::get_latest_verification_dispatch(&root, &task.id).unwrap().unwrap().id, dispatch.id,
            "close cannot silently replace the reviewed dispatch: {row}");
    }
}

#[tokio::test]
async fn approved_correction_must_land_after_rejected_anchor_cas_53bb() {
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store, open_worktree_store};
    use cas_types::{Agent, AgentRole, VerificationProofBoundary, WorkTarget, Worktree};

    let mut env = TestEnvGuard::temp_home();
    let (dir, bare) = handoff_repo();
    let p = dir.path();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "fix(cas-53bb): initial delivery A"]);
    let a = head_sha(p);
    let preserved = "factory/worker-cas-53bb";
    git(p, &["branch", preserved]);
    git(p, &["push", "-q", "origin", "factory/worker", preserved]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge A"]);
    git(p, &["push", "-q", "origin", "main"]);
    let wt = tempfile::tempdir().unwrap();
    git(p, &["worktree", "add", "-q", wt.path().to_str().unwrap(), "factory/worker"]);

    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = 'cas-53bb-fixture'\n[verification]\nenabled = true\n[code_review]\nowner = 'worker'\n").unwrap();
    open_store(&root).unwrap().init().unwrap();
    open_rule_store(&root).unwrap().init().unwrap();
    open_skill_store(&root).unwrap().init().unwrap();
    let tasks = open_task_store(&root).unwrap();
    tasks.init().unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("worker-id".into(), "worker".into(), AgentRole::Worker)).unwrap();
    agents.register(&Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let worktrees = open_worktree_store(&root).unwrap();
    worktrees.init().unwrap();
    let worktree = Worktree::new(Worktree::generate_id(), "factory/worker".into(), "main".into(), wt.path().to_path_buf());
    worktrees.add(&worktree).unwrap();
    let mut task = worker_task("worker");
    task.id = "cas-53bb".into();
    task.status = TaskStatus::AwaitingMerge;
    task.risk = vec![TaskRisk::None];
    task.worktree_id = Some(worktree.id.clone());
    task.deliverables.factory_branch_anchor = Some(a.clone());
    task.deliverables.parked_branch = Some(preserved.into());
    task.deliverables.work_target = Some(WorkTarget { repo_selector: "project:cas-53bb-fixture".into(), target_branch: "main".into() });
    tasks.add(&task).unwrap();
    let supervisor = CasCore::with_daemon(root.clone(), None, None);
    supervisor.set_agent_id_for_testing("supervisor-id".into());
    let worker = CasCore::with_daemon(root.clone(), None, None);
    worker.set_agent_id_for_testing("worker-id".into());
    let dispatch = |head: &str| {
        let proof = crate::mcp::tools::core::task::lifecycle::repository_proof::capture_repository_proof_with_anchors(p, wt.path(), vec![head.into()]).unwrap();
        cas_store::create_verification_dispatch_bound(&root, &task.id, "worker-id", "supervisor-id", &VerificationProofBoundary::task_at(proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap()
    };
    let verdict = |id: String, status: &str| crate::mcp::tools::VerificationAddRequest {
        task_id: task.id.clone(), status: status.into(), summary: "Reviewed exact delivery boundary".into(), confidence: Some(0.99),
        coverage: Some(r#"{"task goal":"findings"}"#.into()), approach: None, issues: None, files_reviewed: Some("fixed.txt".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(id),
    };
    let first = dispatch(&a);
    supervisor.cas_verification_add(Parameters(verdict(first.id, "rejected"))).await.unwrap();
    std::fs::write(wt.path().join("fixed.txt"), "correction B\n").unwrap();
    git(wt.path(), &["add", "fixed.txt"]);
    git(wt.path(), &["commit", "-q", "-m", "fix(cas-53bb): correct rejected A at B"]);
    let b = head_sha(wt.path());
    // The worker pushes its actual lane, never the preservation ref.
    git(wt.path(), &["push", "-q", "origin", "factory/worker"]);
    let second = dispatch(&b);
    supervisor.cas_verification_add(Parameters(verdict(second.id, "approved"))).await.unwrap();
    // Exact-head containment remains mandatory even when a sibling owns
    // the live source and tracking must leave the parked boundary alone.
    let mut sibling = worker_task("worker");
    sibling.id = "cas-sibling".into();
    sibling.deliverables.factory_branch_anchor = Some(b.clone());
    tasks.add(&sibling).unwrap();
    let held = worker.cas_task_close(Parameters(base_req(&task.id))).await.unwrap();
    let handoff = held.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff)));
    let held = format!("{held:?}");
    assert!(handoff && held.contains(&b), "{held}");
    assert_eq!(tasks.get(&task.id).unwrap().deliverables.factory_branch_anchor.as_deref(), Some(a.as_str()));
    sibling.status = TaskStatus::Closed;
    tasks.update(&sibling).unwrap();
    let response = worker.cas_task_close(Parameters(base_req(&task.id))).await.unwrap();
    let handoff = response.content.iter().any(|content| matches!(content, rmcp::model::ContentBlock::Text(text) if text.text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff)));
    let text = format!("{response:?}");
    let parked = tasks.get(&task.id).unwrap();
    assert_ne!(parked.status, TaskStatus::Closed, "{text}");
    assert!(handoff && text.contains(&b), "{text}");
    assert_eq!(parked.deliverables.factory_branch_anchor.as_deref(), Some(b.as_str()), "{text}");
    // cas-50b2: the reviewed correction appends B to the parked cycle.
    let cycle = cas_store::delivery_cycles(&root, &task.id).unwrap();
    assert_eq!(cycle.iter().map(|c| (c.cycle, c.anchors.clone(), c.ended)).collect::<Vec<_>>(),
        [(1, vec![a.clone(), b.clone()], false)]);
    assert_eq!(parked.deliverables.parked_branch.as_deref(), Some("factory/worker"), "{text}");
    assert_eq!(task_delivery_branch(p, &parked).as_deref(), Some("factory/worker"));
    assert_eq!(rev_parse_local(p, &format!("origin/{preserved}")), a);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge correction B"]);
    git(p, &["push", "-q", "origin", "main"]);
    let closed = worker.cas_task_close(Parameters(base_req(&task.id))).await.unwrap();
    assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed, "{closed:?}");
    assert!(git_commit_is_ancestor(p, &b, "origin/main"));
    // Keep the backing remote alive through every close-time fetch.
    drop(bare);
}

#[cfg(unix)]
async fn queue_proof_close_cas_4386(case: &str, supervisor_override: bool) -> (Task, String) {
    use crate::mcp::CasService;
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store};
    use cas_types::{Agent, AgentRole, WorkTarget};

    let automatic = case.starts_with("automatic-");
    let case = case.strip_prefix("automatic-").unwrap_or(case);
    let mut env = TestEnvGuard::temp_home();
    let (dir, bare) = handoff_repo();
    let p = dir.path();
    std::fs::create_dir_all(p.join("cas-cli/tests")).unwrap();
    std::fs::write(p.join("delivery.rs"), "pub fn delivery() {}\n").unwrap();
    std::fs::write(p.join("cas-cli/tests/queue_proof_test.rs"), "// integration target\n").unwrap();
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore", "cas-cli", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "test(cas-4386): delivery with scoped proof obligation"]);
    let delivery = head_sha(p);
    git(p, &["push", "-q", "origin", "factory/worker"]);
    let mut tree = rev_parse_local(p, "HEAD^{tree}");
    // A queue's synthetic commit and the landed commit may differ while
    // carrying the same tree. Keep that real Git boundary in the fixture.
    git(p, &["checkout", "-q", "-b", "queue"]);
    git(p, &["commit", "-q", "--allow-empty", "-m", "synthetic queue head"]);
    let mut queue = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/worker"]);
    if case == "dropped" {
        // A merge resolution discards the delivery. A deliberate later
        // edit would instead be legitimate supersession under the
        // existing content policy, and must remain accepted.
        git(p, &["rm", "-f", "delivery.rs"]);
    }
    git(p, &["commit", "-q", "-m", "land delivery"]);
    if case == "dropped" {
        tree = rev_parse_local(p, "HEAD^{tree}");
        git(p, &["checkout", "-q", "-b", "queue-dropped"]);
        git(p, &["commit", "-q", "--allow-empty", "-m", "queue proof of dropping merge"]);
        queue = head_sha(p);
        git(p, &["checkout", "-q", "main"]);
    }
    let landed = head_sha(p);
    assert_ne!(landed, queue);
    let before_delivery = rev_parse_local(p, "main~1");
    let before_tree = rev_parse_local(p, "main~1^{tree}");
    std::fs::write(p.join("later.txt"), "unrelated later main change\n").unwrap();
    git(p, &["add", "later.txt"]);
    git(p, &["commit", "-q", "-m", "advance main after the queue landing"]);
    git(p, &["push", "-q", "origin", "main"]);
    if case == "non-default-target" {
        git(p, &["branch", "staging", "main"]);
        git(p, &["push", "-q", "origin", "staging"]);
    }
    let tree = if case == "wrong-tree" { "a".repeat(40) } else { tree };
    let proof_head = if case == "before-delivery" { before_delivery } else { queue };
    let tree = if case == "before-delivery" { before_tree } else { tree };
    let mut run = serde_json::json!({
        "id": 4386, "event": "merge_group", "status": "completed", "conclusion": "success",
        "path": ".github/workflows/ci.yml", "head_sha": proof_head,
        "head_branch": "gh-readonly-queue/main/pr-1415-seed",
        "repository": {"full_name": "acme/epic"},
        "head_repository": {"full_name": "acme/epic"},
    });
    match case {
        "queue-wrapper" | "queue-wrapper-colon" => run["path"] = serde_json::json!(".github/workflows/full-validation.yml"),
        "failed" => run["conclusion"] = serde_json::json!("failure"),
        "pending" => run["status"] = serde_json::json!("in_progress"),
        "wrong-event" => run["event"] = serde_json::json!("pull_request"),
        "wrong-workflow" => run["path"] = serde_json::json!(".github/workflows/lane.yml"),
        "wrong-target" => run["head_branch"] = serde_json::json!("gh-readonly-queue/staging/pr-1415-seed"),
        "wrong-repo" => run["repository"]["full_name"] = serde_json::json!("other/repo"),
        _ => {}
    }
    let artifacts = if case == "no-gate-receipt" { serde_json::json!([]) } else {
        serde_json::json!([{"name": format!("merge-queue-validated-tree-{tree}"), "expired": case == "expired", "workflow_run": {"id": 4386}}])
    };
    let gh = env.home().join("gh");
    crate::test_paths::warm_stub(&gh, &format!(r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api repos/acme/epic/actions/artifacts?name=merge-queue-validated-tree-'*) printf '%s\n' '{{"artifacts":{artifacts}}}' ;;
'api repos/acme/epic/actions/runs/4386') printf '%s\n' '{run}' ;;
'api repos/acme/epic/actions/runs/4386/artifacts?per_page=100') printf '%s\n' '{{"total_count":{},"artifacts":{artifacts}}}' ;;
'api repos/acme/epic/git/commits/'*) printf '%s\n' '{{"sha":"{proof_head}","tree":{{"sha":"{tree}"}}}}' ;;
*) exit 97 ;;
esac
"#, artifacts.as_array().unwrap().len()));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    git(p, &["config", &format!("url.{}.insteadOf", bare.path().display()), "https://github.com/acme/epic"]);
    git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);

    let root = p.join(".cas");
    std::fs::create_dir_all(&root).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id = \"cas-4386-fixture\"\n[verification]\nenabled = false\n").unwrap();
    open_store(&root).unwrap().init().unwrap();
    open_rule_store(&root).unwrap().init().unwrap();
    open_skill_store(&root).unwrap().init().unwrap();
    let store = open_task_store(&root).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&root).unwrap();
    agents.init().unwrap();
    agents.register(&Agent::new_with_role("supervisor-id".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("supervisor-id".into());
    let service = CasService::new(core, None);
    let mut task = worker_task("worker");
    task.id = "cas-4386".into();
    task.status = TaskStatus::AwaitingMerge;
    task.risk = vec![match case {
        "platform" => TaskRisk::Platform,
        "concurrency" => TaskRisk::Concurrency,
        _ => TaskRisk::None,
    }];
    task.deliverables.factory_branch_anchor = Some(delivery.clone());
    task.deliverables.parked_branch = Some("factory/worker".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: "project:cas-4386-fixture".into(),
        target_branch: if case == "non-default-target" { "staging" } else { "main" }.into(),
    });
    // cas-fe831: replay cas-d4310's evidence at supervisor close: the
    // worker tested its exact tip, then the queue landed the delivery.
    // Its capped receipt deliberately has no SCOPED_PROOF base/head.
    task.notes = format!("WORKER TEST test: PASS {delivery} cas test(queue_proof) 1");
    if automatic {
        task.deliverables.green_merge_commit = Some(landed);
    }
    store.add(&task).unwrap();
    let reason = if case == "no-citation" || automatic { "Reviewed delivery" }
        else if case == "queue-wrapper-colon" { "Reviewed delivery; merge_group_run=4386:" }
        else { "Reviewed delivery; merge_group_run=4386" };
    let response = service.task(Parameters(serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "commit_receipt": delivery,
        "supervisor_override": supervisor_override, "reason": reason,
    })).unwrap())).await.unwrap();
    if matches!(case, "concurrency" | "no-citation") {
        let code = if case == "concurrency" { "G-76" } else { "G-79" };
        let events = crate::store::open_event_store(&root).unwrap()
            .list_by_type(cas_types::EventType::GateRefused, 100).unwrap();
        let facts: Vec<_> = events.iter().filter(|event| event.entity_id == code).collect();
        assert_eq!(facts.len(), 1, "{response:?}");
        assert_eq!(facts[0].metadata.as_ref().unwrap()["task_id"], task.id);
        assert_ne!(response.is_error, Some(true), "{response:?}");
    }
    (store.get(&task.id).unwrap(), format!("{response:?}"))
}

#[cfg(unix)]
#[tokio::test]
async fn merged_concurrency_close_warns_once_and_counts_g76_cas_d8b0() {
    let (task, text) = queue_proof_close_cas_4386("concurrency", false).await;
    assert_eq!(task.status, TaskStatus::Closed, "{text}");
    assert_eq!(task.risk, vec![TaskRisk::Concurrency]);
    assert_eq!(task.notes.matches("[G-76]").count(), 1, "{}", task.notes);
    assert!(!has_loaded_proof_note(&task.notes));
}

#[cfg(unix)]
#[tokio::test]
async fn merged_close_without_scoped_receipt_warns_once_and_counts_g79_cas_d8b0() {
    let (task, text) = queue_proof_close_cas_4386("no-citation", false).await;
    assert_eq!(task.status, TaskStatus::Closed, "{text}");
    assert_eq!(task.notes.matches("[G-79]").count(), 1, "{}", task.notes);
    assert!(scoped_proof_note_base(&task.notes).is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_close_reuses_landed_queue_proof_cas_4386() {
    for case in ["green", "queue-wrapper", "queue-wrapper-colon"] {
        let (task, text) = queue_proof_close_cas_4386(case, true).await;
        assert_eq!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(task.notes.contains("MERGE_QUEUE_PROOF:"), "{}", task.notes);
        assert!(task.notes.contains("run=4386"), "{}", task.notes);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn direct_to_main_close_reuses_queue_after_capped_receipt_cas_d4310_cas_fe831() {
    for case in ["green", "automatic-green", "automatic-queue-wrapper"] {
        let (task, text) = queue_proof_close_cas_4386(case, false).await;
        assert_eq!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(task.notes.contains("MERGE_QUEUE_PROOF:"), "{case}: {}", task.notes);
        assert!(!task.notes.contains("supervisor_override=true accepted"), "{case}: {}", task.notes);
        assert!(!task.notes.contains("SCOPED_PROOF:"), "{case}: {}", task.notes);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_close_warns_without_queue_proof_cas_4386() {
    for case in ["no-citation", "failed", "pending", "wrong-event", "wrong-workflow", "wrong-target", "wrong-repo", "wrong-tree", "before-delivery", "no-gate-receipt", "expired"] {
        let cases = if case == "no-citation" {
            vec![(case.to_string(), true)]
        } else {
            vec![(case.to_string(), true), (format!("automatic-{case}"), false)]
        };
        for (case, supervisor_override) in cases {
            let (task, text) = queue_proof_close_cas_4386(&case, supervisor_override).await;
            assert_eq!(task.status, TaskStatus::Closed, "{case}: {text}");
            assert_eq!(task.notes.matches("[G-79]").count(), 1, "{case}: {text}");
            assert!(!task.notes.contains("MERGE_QUEUE_PROOF:"), "{case}: {}", task.notes);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_queue_proof_keeps_delivery_content_gate_cas_4386() {
    for (case, supervisor_override) in [("dropped", true), ("automatic-dropped", false)] {
        let (task, text) = queue_proof_close_cas_4386(case, supervisor_override).await;
        assert_ne!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(text.contains("DELIVERY CONTENT DROPPED"), "{case}: {text}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ordinary_queue_proof_preserves_risk_and_target_gates_cas_fe831() {
    for (case, refusal) in [
        ("platform", "platform_proof"),
    ] {
        let (task, text) = queue_proof_close_cas_4386(case, false).await;
        assert_ne!(task.status, TaskStatus::Closed, "{case}: {text}");
        assert!(text.contains(refusal), "{case}: {text}");
    }
}

#[test]
fn request_changes_measures_current_delivery_and_reviewed_drop_is_explicit_cas_d1ee() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    commit_file_at(
        repo,
        "delivery.rs",
        "// original delivery\n",
        "2026-08-04T12:00:00Z",
    );
    let original = head_sha(repo);
    git(repo, &["checkout", "-q", "main"]);
    git(
        repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "reviewed integration resolution",
        ],
    );
    let current = head_sha(repo);
    git(repo, &["checkout", "-q", "factory/worker"]);
    git(repo, &["merge", "--ff-only", "main"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(original.clone());
    let req = base_req(&task.id);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &req, "main", repo),
        MergeStateGateOutcome::Reject(_)
    ));

    let mut window = window_at(0, "supervisor content review");
    window.supervisor_override_reason = Some("reviewed risk mismatch".into());
    let attribution = TaskCommitAttribution {
        receipt: None,
        window: Some(&window),
    };
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(&task, &req, "main", repo, attribution),
        MergeStateGateOutcome::Reject(_)
    ));
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {current} -- original lines intentionally replaced by the approved sibling"
    ));
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        repo,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    assert!(matches!(outcome, MergeStateGateOutcome::Reject(_)),
        "a dropping merge is not a superseding first-parent edit: {outcome:?}");
    assert!(reviewed_delivery_drop_reason(Some("reviewed-drop: ")).is_none());
    let _ = validate_task_commit_receipt(repo, &original, "main", &window)
        .unwrap_err();
    commit_file_at(
        repo,
        "unmerged.rs",
        "// never integrated\n",
        "2026-08-04T12:02:00Z",
    );
    let unmerged = head_sha(repo);
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        repo,
        TaskCommitAttribution {
            receipt: Some(&unmerged),
            window: Some(&window),
        },
    );
    assert!(
        matches!(outcome, MergeStateGateOutcome::Reject(_)),
        "reviewed drop must not waive unmerged work: {outcome:?}"
    );
    // Restore the exact already-approved target for the fresh-cycle case.
    git(repo, &["checkout", "-q", "-B", "factory/worker", &current]);

    let root = tempfile::tempdir().unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    cas_store::TaskStore::init(&store).unwrap();
    cas_store::TaskStore::add(&store, &task).unwrap();
    cas_store::request_changes_for_parked_delivery(
        root.path(),
        &task.id,
        "supervisor",
        "Re-deliver the approved current target; no code change required",
    )
    .unwrap();
    let mut fresh = cas_store::TaskStore::get(&store, &task.id).unwrap();
    assert!(fresh.deliverables.factory_branch_anchor.is_none());
    assert!(
        fresh
            .deliverables
            .historical_factory_branch_anchors
            .contains(&original)
    );
    fresh.status = TaskStatus::InProgress;
    // History remains attribution evidence, never the active content anchor.
    let mut fresh_window = window_at(0, "fresh reviewed delivery");
    fresh_window.identity = task_commit_identity(&fresh, None);
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &fresh,
        &req,
        "main",
        repo,
        TaskCommitAttribution {
            receipt: Some(&current),
            window: Some(&fresh_window),
        },
    );
    assert!(
        matches!(outcome, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)),
        "{outcome:?}"
    );
    fresh.status = TaskStatus::AwaitingMerge;
    fresh.deliverables.factory_branch_anchor = Some(current);
    assert!(matches!(
        run_factory_branch_merge_gate(&fresh, &req, "main", repo),
        MergeStateGateOutcome::ProceedWithNote(_)
    ));
}

#[tokio::test]
async fn missing_lane_scope_repair_closes_through_handler_cas_3067() {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, WorkTarget};

    let mut env = TestEnvGuard::temp_home();
    let (dir, _bare) = handoff_repo();
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/worker"]);
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(
        cas_dir.join("config.toml"),
        "[verification]\nenabled = false\n",
    )
    .unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-3067-supervisor";
    agents
        .register(&Agent::new_with_role(
            actor.into(),
            "supervisor".into(),
            AgentRole::Supervisor,
        ))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    let mut task = worker_task("worker");
    task.task_type = TaskType::Chore;
    task.risk = vec![TaskRisk::None];
    task.deliverables.files_changed = vec!["product.rs".into()];
    store.add(&task).unwrap();

    // Recorded code with missing delivery evidence must leave the task
    // active, without parking a nonexistent branch or merge-tree preflight.
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "Delivery claimed"
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    let text = response
        .content
        .into_iter()
        .filter_map(|content| match content {
            rmcp::model::ContentBlock::Text(text) => Some(text.text),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("FACTORY BRANCH MISSING"), "{text}");
    assert!(
        !text.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff)
            && !text.contains("merge-tree")
            && !text.contains("git push"),
        "{text}"
    );
    assert_eq!(store.get(&task.id).unwrap().status, TaskStatus::InProgress);
    assert!(
        store
            .get(&task.id)
            .unwrap()
            .deliverables
            .parked_branch
            .is_none()
    );

    // Reproduce the supervisor's real correction of stale code scope.
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.files_changed.clear();
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://example.test/cloud/pull/123".into());
    task.deliverables.work_target = Some(WorkTarget {
        repo_selector: p.to_str().unwrap().into(),
        target_branch: "main".into(),
    });
    // The deleted lane had no usable anchor; scope repair must not
    // discard a retained code anchor to authorize external delivery.
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.parked_branch = Some("factory/worker".into());
    store.update(&task).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "action": "update", "id": task.id, "proof_scope_fix": true,
        "target_repo": "", "reason": "Reviewed external-only delivery"
    }))
    .unwrap();
    let corrected = service.task(Parameters(request)).await.unwrap();
    assert_ne!(corrected.is_error, Some(true), "{corrected:?}");
    let repaired = store.get(&task.id).unwrap();
    assert_eq!(repaired.status, TaskStatus::Open);
    assert!(repaired.deliverables.work_target.is_none());
    assert!(repaired.deliverables.factory_branch_anchor.is_none());
    let request = serde_json::from_value(serde_json::json!({
        "action": "close", "id": task.id, "reason": "External delivery proven"
    }))
    .unwrap();
    let response = service.task(Parameters(request)).await.unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    let closed = store.get(&task.id).unwrap();
    assert_eq!(closed.status, TaskStatus::Closed, "{response:?}");
    assert!(
        closed.notes.contains("external_ref")
            && closed.notes.contains("missing locally and on origin"),
        "{}",
        closed.notes
    );
}

#[tokio::test]
async fn shipped_anchor_closes_without_replaying_park_paperwork_cas_4cbf() {
    use crate::mcp::CasService;
    use cas_types::{Agent, AgentRole, FactoryBranchStart, WorkTarget};
    let mut env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-qm", "base"]);
    let base = rev_parse_local(repo, "HEAD");
    std::fs::write(repo.join("release.rs"), "fn shipped() {}\n").unwrap();
    git(repo, &["add", "release.rs"]);
    git(repo, &["commit", "-qm", "fix(cas-4cbf1): shipped implementation"]);
    let shipped = rev_parse_local(repo, "HEAD");
    git(repo, &["update-ref", "refs/remotes/origin/main", &shipped]);
    git(repo, &["tag", "v0.1.0", &shipped]);
    git(repo, &["checkout", "-qb", "unshipped"]);
    std::fs::write(repo.join("pending.rs"), "fn pending() {}\n").unwrap();
    git(repo, &["add", "pending.rs"]);
    git(repo, &["commit", "-qm", "new unshipped cycle"]);
    let unshipped = rev_parse_local(repo, "HEAD");
    git(repo, &["checkout", "-q", "main"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"),
        "[project]\ncanonical_id='shipped-close-fixture'\n[verification]\nenabled=false\n").unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    env.set("CAS_AGENT_ROLE", "supervisor");
    let _cwd = env.enter_dir(repo);
    let actor = "shipped-close-supervisor";
    crate::store::open_agent_store(&root).unwrap().register(&Agent::new_with_role(
        actor.into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    let store = crate::store::open_task_store(&root).unwrap();
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);
    for (index, case) in ["shipped", "unshipped", "retired", "new-cycle", "foreign-receipt", "rejected"].into_iter().enumerate() {
        let id = format!("cas-4cbf{}", index + 1);
        let mut task = worker_task("retired-peer-worker");
        task.id = id.clone();
        task.status = TaskStatus::AwaitingMerge;
        task.task_type = TaskType::Bug;
        task.risk = vec![TaskRisk::None];
        task.origin_project = Some("shipped-close-fixture".into());
        task.worktree_id = Some("retired-peer-worktree".into());
        let target = WorkTarget { repo_selector: "project:shipped-close-fixture".into(), target_branch: "main".into() };
        task.deliverables.work_target = Some(target.clone());
        task.deliverables.factory_branch_start = Some(FactoryBranchStart {
            work_target: target, branch: "factory/retired-peer-worker".into(), assignee: "retired-peer-worker".into(),
            base_sha: if case == "new-cycle" { unshipped.clone() } else { base.clone() },
        });
        task.deliverables.factory_branch_anchor = (case != "retired").then(||
            if case == "unshipped" { unshipped.clone() } else { shipped.clone() });
        if case == "retired" { task.deliverables.historical_factory_branch_anchors.push(shipped.clone()); }
        store.add(&task).unwrap();
        cas_store::create_verification_dispatch_bound(&root, &id, "task-verifier", actor,
            &cas_types::VerificationProofBoundary::task(),
            chrono::Utc::now() + chrono::Duration::hours(1), false).unwrap();
        cas_store::timeout_verification_dispatch(&root, &id,
            chrono::Utc::now() + chrono::Duration::hours(2)).unwrap();
        if case == "rejected" {
            let mut verdict = Verification::rejected("ver-shipped-rejected".into(), id.clone(), "fixture rejection".into(), Vec::new());
            verdict.provenance = cas_types::VerificationProvenance::System;
            cas_store::add_system_verification(&root, &verdict).unwrap();
        }
        let response = service.task(Parameters(serde_json::from_value(serde_json::json!({
            "action":"close", "id":id, "reason":"shipped delivery ancestry proof",
            "commit_receipt":if case == "foreign-receipt" { &base } else if case == "unshipped" { &unshipped } else { &shipped },
        })).unwrap())).await.unwrap();
        let closes = case == "shipped";
        assert_eq!(response.is_error == Some(true), !closes, "{case}: {response:?}");
        assert_eq!(store.get(&id).unwrap().status == TaskStatus::Closed, closes, "{case}");
    }
}

/// cas-4b22 (GH #1513): a delivery already shipped by a merged PR closes
/// through one supervisor override with its merge SHA. A blocker whose
/// own delivery is on its target no longer holds the close, and the
/// timed-out verifier dispatch passes only when the reason names it.
#[tokio::test]
async fn shipped_override_close_passes_batch_pending_blocker_and_named_timeout_cas_5bbe() {
    use crate::mcp::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
        open_worktree_store,
    };
    use cas_types::{Agent, AgentRole, Dependency, DependencyType, WorkTarget, Worktree};

    let mut env = TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join(".gitignore"), ".cas/\n").unwrap();
    git(p, &["add", ".gitignore"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    let blocker_anchor = rev_parse_local(p, "HEAD");
    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    std::fs::write(
        cas_dir.join("config.toml"),
        "[project]\ncanonical_id = \"cas-4b22-fixture\"\n\n[verification]\nenabled = false\n",
    )
    .unwrap();
    let worktrees = tempfile::tempdir().unwrap();
    let wt = worktrees.path().join("brisk-otter-4b22");
    git(p, &["worktree", "add", "-q", "-b", "factory/brisk-otter-4b22", wt.to_str().unwrap(), "main"]);
    std::fs::write(wt.join("delivery.rs"), "// cas-4b22 delivery\n").unwrap();
    git(&wt, &["add", "delivery.rs"]);
    git(&wt, &["commit", "-q", "-m", "fix(cas-4b22-a): delivery"]);
    let receipt = rev_parse_local(&wt, "HEAD");
    git(p, &["merge", "-q", "--ff-only", "factory/brisk-otter-4b22"]);
    git(p, &["update-ref", "refs/remotes/origin/main", &receipt]);

    env.set("CAS_ROOT", &cas_dir);
    env.set("CAS_AGENT_ROLE", "supervisor");
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let worktree_store = open_worktree_store(&cas_dir).unwrap();
    worktree_store.init().unwrap();
    worktree_store
        .add(&Worktree::new("wt-4b22".into(), "factory/brisk-otter-4b22".into(), "main".into(), wt.clone()))
        .unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    let actor = "cas-4b22-supervisor";
    agents
        .register(&Agent::new_with_role(actor.into(), "supervisor".into(), AgentRole::Supervisor))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, None);

    let target = WorkTarget { repo_selector: "project:cas-4b22-fixture".into(), target_branch: "main".into() };
    let mut blocker = worker_task("idle-heron-4b22");
    blocker.id = "cas-4b22-blocker".into();
    blocker.status = TaskStatus::AwaitingMerge;
    blocker.deliverables.factory_branch_anchor = Some(blocker_anchor);
    blocker.deliverables.work_target = Some(target.clone());
    // Replay the administrative post-merge return and evidence-only restart.
    let accepted = blocker.deliverables.factory_branch_anchor.clone().unwrap();
    cas_store::record_observed_delivery_merge(&cas_dir, &blocker.id, "factory/idle-heron-4b22",
        "main", &accepted, &receipt, actor).unwrap();
    cas_store::defer_qa_batch_evidence(&cas_dir, &blocker.id, &accepted).unwrap();
    blocker.status = TaskStatus::Blocked;
    store.add(&blocker).unwrap();
    assert_eq!(crate::qa_batch::shipped_anchor(&cas_dir, &blocker), Some(accepted.clone()));
    blocker.deliverables.decline_factory_branch_anchor();
    store.update(&blocker).unwrap();
    // Merged, closed and reopened for rework: only history names the old tip.
    let mut reopened = worker_task("idle-heron-4b22");
    reopened.id = "cas-4b22-reopened".into();
    reopened.status = TaskStatus::Open;
    reopened.deliverables.historical_factory_branch_anchors = vec![accepted.clone()];
    reopened.deliverables.work_target = blocker.deliverables.work_target.clone();
    store.add(&reopened).unwrap();
    let mut task = worker_task("brisk-otter-4b22");
    task.id = "cas-4b22-a".into();
    task.task_type = TaskType::Bug;
    task.risk = vec![TaskRisk::None];
    task.worktree_id = Some("wt-4b22".into());
    task.deliverables.factory_branch_anchor = Some(receipt.clone());
    task.deliverables.delivery_pr_number = Some(1513);
    task.deliverables.delivery_pr_merged_at = Some(chrono::Utc::now());
    task.deliverables.work_target = Some(target);
    store.add(&task).unwrap();
    for to in [&blocker.id, &reopened.id] {
        store
            .add_dependency(&Dependency::new(task.id.clone(), to.clone(), DependencyType::Blocks))
            .unwrap();
    }
    let dispatch = cas_store::create_verification_dispatch_bound(
        &cas_dir, &task.id, "task-verifier", actor,
        &cas_types::VerificationProofBoundary::task(),
        chrono::Utc::now() + chrono::Duration::hours(1), false,
    )
    .unwrap();
    cas_store::timeout_verification_dispatch(&cas_dir, &task.id, chrono::Utc::now() + chrono::Duration::hours(2))
        .unwrap()
        .unwrap();
    let close = |reason: String, commit_receipt: &str| {
        let request = serde_json::from_value(serde_json::json!({
            "action": "close", "id": task.id, "supervisor_override": true,
            "reason": reason, "commit_receipt": commit_receipt,
        }))
        .unwrap();
        let service = &service;
        async move {
            let response = service.task(Parameters(request)).await.unwrap();
            let text = response.content.into_iter().filter_map(|content| match content {
                rmcp::model::ContentBlock::Text(text) => Some(text.text),
                _ => None,
            }).collect::<Vec<_>>().join("\n");
            (response.is_error == Some(true), text)
        }
    };

    let named = format!("shipped by PR 1513; verifier dispatch {} timed out", dispatch.id);
    let (refused, text) = close(named.clone(), &receipt).await;
    assert!(refused, "{text}");
    assert!(text.contains("blocking dependencies are still open: cas-4b22-reopened."), "a reopened blocker holds: {text}");
    store.remove_dependency(&task.id, &reopened.id).unwrap();

    // Another task's commit on origin/main is not this task's shipped receipt.
    let foreign = accepted.clone();
    let (refused, text) = close(named.clone(), &foreign).await;
    assert!(refused, "{text}");
    let latest = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(latest.id, dispatch.id);
    assert_eq!(latest.state, cas_types::VerificationDispatchState::TimedOut);

    let (refused, text) = close("shipped by PR 1513".into(), &receipt).await;
    assert!(refused, "{text}");
    let latest = cas_store::get_latest_verification_dispatch(&cas_dir, &task.id).unwrap().unwrap();
    assert_eq!(latest.id, dispatch.id);
    assert_eq!(latest.state, cas_types::VerificationDispatchState::TimedOut);
    assert!(!text.contains("blocking dependencies"), "shipped blocker must not hold: {text}");
    assert_ne!(store.get(&task.id).unwrap().status, TaskStatus::Closed);

    let (refused, text) = close(named, &receipt).await;
    assert!(!refused, "{text}");
    let closed = store.get(&task.id).unwrap();
    assert_eq!(closed.status, TaskStatus::Closed, "{text}");
    assert!(closed.notes.contains("Blocker cas-4b22-blocker already shipped"), "{}", closed.notes);
    assert!(closed.notes.contains(&format!("passed timed-out verification dispatch {}", dispatch.id)), "{}", closed.notes);
}

async fn probe_deleted_parent_and_single_pending_cycle(
    core: &CasCore,
    root: &std::path::Path,
    repo: &std::path::Path,
    scope: &crate::qa_batch::ReleaseScope,
    leaf: &str,
) {
    use cas_types::{Agent, AgentRole, AgentStatus, Dependency, DependencyType, WorkTarget};
    let tasks = core.open_task_store().unwrap();
    let agents = core.open_agent_store().unwrap();
    let mut retired = Agent::new_with_role(
        "retired-parent-owner".into(),
        "retired-owner".into(),
        AgentRole::Supervisor,
    );
    retired.status = AgentStatus::Shutdown;
    agents.register(&retired).unwrap();
    let mut parents = Vec::new();
    for id in [
        "cas-release-epic",
        "cas-release-train",
        "cas-release-pending",
    ] {
        let mut parent = Task::new(id.into(), id.into());
        parent.task_type = TaskType::Epic;
        parent.branch = Some(format!("epic/deleted-{id}"));
        parent.epic_verification_owner = Some(retired.id.clone());
        parent.deliverables.work_target = Some(WorkTarget {
            repo_selector: format!("project:{}", scope.project_id),
            target_branch: "main".into(),
        });
        parent.notes = format!(
            "ASSEMBLY_PROOF: head={} result=PASS command=fixture log=fixture.log",
            scope.final_release_sha
        );
        tasks.add(&parent).unwrap();
        parents.push(parent);
    }
    for (child, parent) in [
        (leaf, "cas-release-epic"),
        ("cas-release-epic", "cas-release-train"),
        (leaf, "cas-release-pending"),
    ] {
        tasks
            .add_dependency(&Dependency::new(
                child.into(),
                parent.into(),
                DependencyType::ParentChild,
            ))
            .unwrap();
    }
    let mut review_scope = scope.clone();
    review_scope.constituent_epic_ids =
        vec!["cas-release-train".into(), "cas-release-pending".into()];
    let mut manifest = serde_json::json!({
        "project_id": scope.project_id, "release_id": scope.release_id,
        "reviewed_sha": scope.reviewed_sha, "final_release_sha": scope.final_release_sha,
        "epics": [
            {"task_id": parents[0].id, "generation": parents[0].updated_at.to_rfc3339(), "child_ids":[leaf], "acceptance":"pass"},
            {"task_id": parents[1].id, "generation": parents[1].updated_at.to_rfc3339(), "child_ids":[parents[0].id, leaf], "acceptance":"pass"},
            // A signed row with an incomplete child set grants no acceptance.
            {"task_id": parents[2].id, "generation": parents[2].updated_at.to_rfc3339(), "child_ids":[], "acceptance":"pass"}
        ]
    });
    let ledger = repo.join("parent-release-review.md");
    std::fs::write(
        &ledger,
        format!("# Parent acceptance\n{leaf} PASS\n```cassy-release-epics\n{manifest}\n```\n"),
    )
    .unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(root).unwrap();
    let context = crate::artifacts::PublishContext {
        store: &artifacts,
        roots: crate::artifacts::paths::PublishRoots::new(root, &repo.join("artifacts"), leaf),
        task_id: leaf.into(),
        cloud: None,
    };
    let artifact = crate::artifacts::publish(&context, &ledger)
        .unwrap()
        .artifact;
    let receipt = crate::qa_batch::prepare_receipt(
        root,
        &agents.get("supervisor-id").unwrap(),
        "supervisor-id",
        &[leaf.into()],
        &scope.reviewed_sha,
        &artifact.id,
        &ledger,
        cas_store::RELEASE_VERDICT_SCHEMA,
    )
    .unwrap();
    cas_store::record_qa_batch_receipt(root, &receipt).unwrap();
    review_scope.proof_refs = vec![crate::qa_batch::ReleaseProofRef {
        kind: crate::qa_batch::ReleaseProofKind::Review,
        artifact_id: artifact.id,
        sha256: artifact.sha256,
        size_bytes: artifact.size_bytes,
        reviewed_sha: scope.reviewed_sha.clone(),
        receipt_id: Some(receipt.id),
    }];
    let inventory = crate::qa_batch::resolve_release_inventory(root, repo, &review_scope).unwrap();
    let pending = core
        .close_release_parent(&inventory, "cas-release-pending")
        .await;
    let ParentOutcome::Pending { dispatch_id, owner } = pending else {
        panic!("{pending:?}");
    };
    assert_eq!(owner, "supervisor-id");
    // A cycle receipt is nontransactional and keeps this exact pending parent review.
    let connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
    connection.execute("UPDATE verification_dispatches SET receipt_id='dc-parent' WHERE id=?1",[&dispatch_id]).unwrap();
    drop(connection);

    let again = core
        .close_release_parent(&inventory, "cas-release-pending")
        .await;
    assert!(
        matches!(again, ParentOutcome::Pending { dispatch_id: ref id, .. } if id == &dispatch_id)
    );
    for id in ["cas-release-epic", "cas-release-train"] {
        let outcome = core.close_release_parent(&inventory, id).await;
        assert_eq!(outcome, ParentOutcome::Closed, "{id}: {outcome:?}");
        let closed = tasks.get(id).unwrap();
        assert_eq!(closed.status, TaskStatus::Closed);
        assert!(
            closed
                .epic_verification_owner
                .as_deref()
                .unwrap()
                .starts_with("release:")
        );
        assert!(
            cas_store::get_latest_verification_dispatch(root, id)
                .unwrap()
                .is_none()
        );
    }
    // Acceptance arriving after the pending checkpoint consumes that same
    // release boundary; no second verifier or timeout wake survives the close.
    manifest["epics"][2]["child_ids"] = serde_json::json!([leaf]);
    let accepted_ledger = repo.join("parent-release-accepted.md");
    std::fs::write(
        &accepted_ledger,
        format!("# Parent acceptance\n{leaf} PASS\n```cassy-release-epics\n{manifest}\n```\n"),
    )
    .unwrap();
    let accepted_artifact = crate::artifacts::publish(&context, &accepted_ledger)
        .unwrap()
        .artifact;
    let accepted = crate::qa_batch::prepare_receipt(
        root,
        &agents.get("supervisor-id").unwrap(),
        "supervisor-id",
        &[leaf.into()],
        &scope.reviewed_sha,
        &accepted_artifact.id,
        &accepted_ledger,
        cas_store::RELEASE_VERDICT_SCHEMA,
    )
    .unwrap();
    cas_store::record_qa_batch_receipt(root, &accepted).unwrap();
    review_scope.proof_refs = vec![crate::qa_batch::ReleaseProofRef {
        kind: crate::qa_batch::ReleaseProofKind::Review,
        artifact_id: accepted_artifact.id,
        sha256: accepted_artifact.sha256,
        size_bytes: accepted_artifact.size_bytes,
        reviewed_sha: scope.reviewed_sha.clone(),
        receipt_id: Some(accepted.id),
    }];
    let resumed = crate::qa_batch::resolve_release_inventory(root, repo, &review_scope).unwrap();
    let completed = core
        .close_release_parent(&resumed, "cas-release-pending")
        .await;
    assert_eq!(completed, ParentOutcome::Closed, "{completed:?}");
    let retired = cas_store::get_latest_verification_dispatch(root, "cas-release-pending")
        .unwrap()
        .unwrap();
    assert_eq!(retired.id, dispatch_id);
    assert_eq!(
        retired.state,
        cas_types::VerificationDispatchState::Invalidated
    );
}
