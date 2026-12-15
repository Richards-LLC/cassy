//! An approval for correction B cannot close the already-merged delivery A.
use super::*;
use crate::mcp::tools::core::workflow::premerge_verification::{self, Candidate};

#[cfg(test)]
mod missing_manifest_tests {
    use super::*;

    #[test]
    fn verified_delivery_missing_candidate_names_path_and_dispatch_cas_97b0() {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let run = |args: &[&str]| {
            let output = crate::bounded_process::Command::new("git")
                .arg("-C").arg(repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(args).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        // Candidate preparation runs git independently of the fixture helper.
        run(&["config", "user.name", "t"]);
        run(&["config", "user.email", "t@example.invalid"]);
        std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
        run(&["add", ".gitignore"]);
        run(&["commit", "-qm", "base"]);
        run(&["switch", "-qc", "factory/worker"]);
        std::fs::write(repo.join("delivery.txt"), "delivery\n").unwrap();
        run(&["add", "delivery.txt"]);
        run(&["commit", "-qm", "delivery"]);
        run(&["switch", "-q", "main"]);
        let root = crate::store::init_cas_dir(repo).unwrap();
        env.set("CAS_ROOT", &root);
        env.set("CAS_CLONE_PATH", repo);
        let core = CasCore::with_daemon(root.clone(), None, None);
        let task = Task::new("cas-97b0-fixture".into(), "Verified delivery".into());
        core.open_task_store().unwrap().add(&task).unwrap();
        let candidate = core.build_completion_candidate(&task, repo, "factory/worker", "main").unwrap();
        let dispatch = cas_store::create_verification_dispatch_bound(
            &root, &task.id, "supervisor", "supervisor",
            &cas_types::VerificationProofBoundary::task_at(candidate.proof.clone()),
            chrono::Utc::now() + chrono::Duration::minutes(10), false,
        ).unwrap();
        let mut verdict = cas_types::Verification::new("ver-97b0".into(), task.id.clone());
        verdict.provenance = cas_types::VerificationProvenance::System;
        verdict.dispatch_id = Some(dispatch.id.clone());
        cas_store::add_system_verification(&root, &verdict).unwrap();
        let connection = rusqlite::Connection::open(root.join("cas.db")).unwrap();
        cas_store::resolve_verification_dispatch_with_conn(
            &connection, &dispatch.id, "supervisor", None, true,
        ).unwrap();
        assert!(current(&root, &task).unwrap().is_some());
        let manifest = std::fs::read_dir(root.join("verification-candidates")).unwrap()
            .next().unwrap().unwrap().path().join("candidate.json");
        std::fs::remove_file(&manifest).unwrap();
        let refusal = match current(&root, &task) {
            Err(refusal) => refusal,
            Ok(_) => panic!("missing candidate must hold the verified delivery"),
        };
        assert!(refusal.contains(manifest.to_str().unwrap()), "{refusal}");
        assert!(refusal.contains(&dispatch.id), "{refusal}");
        assert!(refusal.contains("VERIFIED_DELIVERY_CANDIDATE_READ"), "{refusal}");

        // Completion-receipt close also prepares/reuses this candidate.
        // Missing metadata and filesystem failures must retain its location.
        let missing = core.build_completion_candidate(&task, repo, "factory/worker", "main").unwrap_err();
        assert_eq!(missing.code, ErrorCode::INVALID_PARAMS);
        assert!(missing.message.contains(manifest.to_str().unwrap()), "{missing}");
        assert!(missing.message.contains(&dispatch.id), "{missing}");
        std::fs::create_dir(&manifest).unwrap();
        let unreadable = core.build_completion_candidate(&task, repo, "factory/worker", "main").unwrap_err();
        assert_eq!(unreadable.code, ErrorCode::INVALID_PARAMS);
        assert!(unreadable.message.contains(manifest.to_str().unwrap()), "{unreadable}");
        std::fs::remove_dir(&manifest).unwrap();
        let directory = manifest.parent().unwrap();
        std::fs::remove_dir(directory).unwrap();
        std::fs::write(directory, "blocks candidate directory creation").unwrap();
        let blocked = core.build_completion_candidate(&task, repo, "factory/worker", "main").unwrap_err();
        assert_eq!(blocked.code, ErrorCode::INVALID_PARAMS);
        assert!(blocked.message.contains(directory.to_str().unwrap()), "{blocked}");
    }
}

#[cfg(test)]
mod batch_landed_tests {
    use super::*;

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
        std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='fixture'\n[qa]\nmode='batch'\n[verification]\nenabled=true\n").unwrap();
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

fn landing_reference(repo: &std::path::Path, task: &Task, target: &str) -> String {
    if !origin_remote_configured(repo) {
        target.to_string()
    } else {
        preferred_live_target_ref_for_delivery(repo, target, task.delivery_mode).0
    }
}

fn batch_covering_receipt(
    root: &std::path::Path,
    repo: &std::path::Path,
    task: &Task,
    target: &str,
    anchor: &str,
) -> Option<cas_store::QaBatchReceipt> {
    crate::qa_batch::satisfying_release_verdict(root, task, repo, target, anchor)
        .ok()
        .flatten()
        .or_else(|| crate::qa_batch::satisfying_receipt(root, task, repo, target, anchor).ok().flatten())
}

fn batch_receipt_covers(
    root: &std::path::Path,
    repo: &std::path::Path,
    task: &Task,
    target: &str,
    anchor: &str,
) -> bool {
    batch_covering_receipt(root, repo, task, target, anchor).is_some()
}

/// The batch whose candidate is the receipt's staging commit was itself
/// approved, and that approved candidate contains the parked anchor.
fn batch_code_review_approves(
    root: &std::path::Path,
    repo: &std::path::Path,
    anchor: &str,
    staging: &str,
) -> bool {
    let Some(batch) = premerge_verification::candidate_at_head(root, repo, staging) else {
        return false;
    };
    let Some(batch_task) = crate::store::open_task_store(root)
        .ok()
        .and_then(|tasks| tasks.get(&batch.task_id).ok())
    else {
        return false;
    };
    current(root, &batch_task).ok().flatten()
        .and_then(|reviewed| reviewed.candidate)
        .is_some_and(|reviewed| {
            reviewed.proof.head_commit == staging && git_commit_is_ancestor(repo, anchor, &reviewed.source_sha)
        })
}

/// Close and promotion share this one decision: the parked anchor is past the
/// candidate's reviewed source, landed on the target, a batch receipt names it,
/// and the batch that receipt walked carries an approved code verification.
pub(crate) fn batch_landed_anchor_carries_review(
    root: &std::path::Path,
    repo: &std::path::Path,
    task: &Task,
    candidate: &Candidate,
    target: &str,
) -> bool {
    let reference = landing_reference(repo, task, target);
    candidate.task_id == task.id
        && task.deliverables.factory_branch_anchor.as_deref().is_some_and(|anchor|
            git_commit_is_ancestor(repo, &candidate.source_sha, anchor)
                && git_commit_is_ancestor(repo, anchor, &reference)
                && batch_covering_receipt(root, repo, task, target, anchor).is_some_and(|receipt|
                    batch_code_review_approves(root, repo, anchor, &receipt.staging_sha)))
}

pub(super) struct ReviewedDelivery {
    pub(super) dispatch: String,
    pub(super) repository: cas_types::RepositoryProofBoundary,
    candidate: Option<Candidate>,
}

/// A recorded correction B on the reusable lane supersedes a preservation
/// ref A only when that ref cannot carry B and A is retained as its history.
pub(super) fn tracked_correction_branch(
    repo: &std::path::Path,
    task: &Task,
    assignee: &str,
) -> Option<String> {
    let parked = task.deliverables.parked_branch.as_deref()?;
    let anchor = task.deliverables.factory_branch_anchor.as_deref()?;
    let preserved = worker_task_branch_ref(repo, assignee, &task.id)?;
    (parked == format!("factory/{assignee}")
        && resolve_branch_sha(repo, parked).as_deref() == Some(anchor)
        && !git_commit_is_ancestor(repo, anchor, &preserved)
        && task
            .deliverables
            .historical_factory_branch_anchors
            .iter()
            .any(|old| git_commit_is_ancestor(repo, old, anchor)))
    .then(|| parked.to_string())
}

pub(super) fn current(
    root: &std::path::Path,
    task: &Task,
) -> Result<Option<ReviewedDelivery>, String> {
    let Some(dispatch) = cas_store::get_latest_verification_dispatch(root, &task.id)
        .map_err(|error| format!("Cannot read exact delivery verification: {error}"))?
    else {
        return Ok(None);
    };
    if dispatch.state != cas_types::VerificationDispatchState::Resolved {
        return Ok(None);
    }
    let verdict = cas_store::get_verification_for_dispatch(root, &dispatch.id)
        .map_err(|error| format!("Cannot read exact delivery verdict: {error}"))?;
    if !verdict.is_some_and(|verdict| {
        verdict.verification_type == VerificationType::Task
            && matches!(
                verdict.status,
                VerificationStatus::Approved | VerificationStatus::Skipped
            )
    }) {
        return Ok(None);
    }
    let candidate = premerge_verification::candidate_for_dispatch(root, &dispatch)?;
    // A validated carry-over has its own synthetic merge parents. Close must
    // consume that proof without rewriting the original dispatch or verdict.
    let repository = candidate.as_ref().map(|candidate| candidate.proof.clone())
        .or(dispatch.repository);
    Ok(repository.map(|repository| ReviewedDelivery {
        dispatch: dispatch.id,
        repository,
        candidate,
    }))
}

pub(super) fn landed_takeover(
    root: &std::path::Path,
    repo: &std::path::Path,
    task: &Task,
    target: &str,
) -> Result<Option<(String, String)>, String> {
    let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref() else {
        return Ok(None);
    };
    let verdict = crate::store::open_verification_store(root)
        .map_err(|error| format!("Cannot open takeover verification store: {error}"))?
        .get_latest_for_task(&task.id)
        .map_err(|error| format!("Cannot read takeover verification: {error}"))?;
    let Some(verdict) = verdict.filter(|verdict|
        verdict.verification_type == VerificationType::Task
            && verdict.status == VerificationStatus::Approved)
    else { return Ok(None) };
    let Some(dispatch_id) = verdict.dispatch_id.as_deref() else { return Ok(None) };
    let dispatch = cas_store::get_verification_dispatch(root, dispatch_id)
        .map_err(|error| format!("Cannot read takeover dispatch: {error}"))?;
    let Some(candidate) = premerge_verification::candidate_for_dispatch(root, &dispatch)?
    else { return Ok(None) };
    if candidate.task_id != task.id
        || candidate.source_sha == anchor
        || !task.deliverables.historical_factory_branch_anchors.contains(&candidate.source_sha)
    {
        return Ok(None);
    }
    if task.delivery_mode != cas_types::DeliveryMode::LocalMerge && origin_remote_configured(repo) {
        fetch_parent_branch_best_effort(repo, remote_branch_name(target));
    }
    let reference = if origin_remote_configured(repo) {
        preferred_live_target_ref_for_delivery(repo, target, task.delivery_mode).0
    } else {
        target.to_string()
    };
    Ok(git_commit_is_ancestor(repo, anchor, &reference)
        .then(|| (dispatch.id, anchor.to_string())))
}

/// A source that entered the target through a nested merge, as a stack PR does, has no first-parent
/// landing to inspect. The delivery is still whole when its released merge is on the target and
/// the reviewed source's full range, a correction past the parked anchor included, has its content
/// present there or superseded by later work.
fn stacked_landing_keeps_content(repo: &std::path::Path, task: &Task, candidate: &Candidate, landed: &str) -> bool {
    task.deliverables.green_merge_commit.as_deref().is_none_or(|merge| git_commit_is_ancestor(repo, merge, landed))
        && matches!(
            delivery_content_presence_on_target_for_task(repo, &candidate.source_sha, landed, &task.id),
            DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. })
}

impl ReviewedDelivery {
    fn premerge_source_is_contained(
        &self,
        repo: &std::path::Path,
        task: &Task,
        target: &str,
        reference: &str,
    ) -> bool {
        let Some(candidate) = self.candidate.as_ref() else {
            return false;
        };
        let Some(landed) = resolve_branch_sha(repo, reference) else {
            return false;
        };
        let target_matches = candidate.target_branch == target
            || (crate::qa_batch::release_close::delivery_base(repo, &candidate.source_sha, target).is_some()
                && task.deliverables.factory_branch_start.as_ref().is_some_and(|start|
                    start.work_target.target_branch == candidate.target_branch));
        // cas-b811: a correction pushed onto the parked lane is what the
        // candidate reviewed and the merge landed. The parked anchor must sit
        // inside that reviewed source; a later or unrelated anchor still refuses.
        if candidate.task_id != task.id
            || !target_matches
            || !task.deliverables.factory_branch_anchor.as_deref()
                .is_some_and(|anchor| git_commit_is_ancestor(repo, anchor, &candidate.source_sha))
            || !git_commit_is_ancestor(repo, &candidate.source_sha, &landed)
            || !git_stdout_lines(
                repo,
                &["show", "-s", "--format=%P", &self.repository.head_commit],
            )
            .is_ok_and(|parents| {
                parents == vec![format!("{} {}", candidate.target_sha, candidate.source_sha)]
            })
        {
            return false;
        }
        self.reviewed_landing_is_intact(repo, task, candidate, &landed)
            || stacked_landing_keeps_content(repo, task, candidate, &landed)
    }

    /// The landing of the reviewed source is the clean merge of it, or carries its complete patch.
    fn reviewed_landing_is_intact(&self, repo: &std::path::Path, task: &Task, candidate: &Candidate, landed: &str) -> bool {
        let Some(base) = git_merge_base(repo, &candidate.target_sha, &candidate.source_sha) else {
            return false;
        };
        // A released train can sit on the live target's second-parent history.
        // Retain its recorded landing as the traversal boundary, but only when
        // that merge contains this source and is itself on the live target.
        let landing_tip = task.deliverables.green_merge_commit.as_deref()
            .filter(|merge| {
                git_commit_is_ancestor(repo, &candidate.source_sha, merge)
                    && git_commit_is_ancestor(repo, merge, landed)
            })
            .unwrap_or(landed);
        // The first first-parent descendant of the source is its queue
        // landing. If that descendant's first parent IS the source, the source
        // itself landed by fast-forward. Never search for a later matching
        // patch: that could excuse a dropping merge followed by a repair.
        let landing = if landing_tip == candidate.source_sha {
            candidate.source_sha.clone()
        } else {
            let range = format!("{}..{landing_tip}", candidate.source_sha);
            let Some(first) = git_stdout_lines(
                repo,
                &[
                    "rev-list",
                    "--first-parent",
                    "--reverse",
                    "--ancestry-path",
                    &range,
                ],
            )
            .ok()
            .and_then(|history| history.into_iter().next()) else {
                return false;
            };
            let Some(parent) = resolve_branch_sha(repo, &format!("{first}^1")) else {
                return false;
            };
            if parent == candidate.source_sha {
                candidate.source_sha.clone()
            } else {
                first
            }
        };
        // Consume the same projection publication checked, including sibling
        // upkeep whose delivered hunks and context remain unchanged (cas-6c21).
        if candidate.verify_landing(&landing).is_ok() {
            return true;
        }
        // A later unrelated target advance can change the full landing tree.
        // Compare the actual merge delta with the reviewed candidate delta,
        // retaining full patch context and whitespace in the existing hash.
        if let Some(parent) = resolve_branch_sha(repo, &format!("{landing}^1"))
            && let Ok(reviewed) = premerge_verification::delivered_patch_id(
                repo, &candidate.target_sha, &candidate.tree,
            )
            && premerge_verification::delivered_patch_id(repo, &parent, &landing)
                .is_ok_and(|landed| landed == reviewed)
        {
            return true;
        }
        // The target moved from the reviewed base to the landing's and rebuilt generated output
        // the delivery also carries, so tree and full patch differ. The landing still is the
        // clean merge of this source when its source effect, generated output aside, is the
        // reviewed one.
        if git_stdout_lines(repo, &["show", "-s", "--format=%H %T %P", &landing])
            .ok()
            .and_then(|lines| lines.into_iter().next())
            .is_some_and(|line| crate::qa_batch::production::clean_landing(
                repo, &line, &candidate.source_sha,
                |base| crate::qa_pass::source_patch_id(repo, &self.repository.head_commit, &candidate.target_sha)
                    .is_some_and(|reviewed| crate::qa_pass::source_patch_id(repo, &landing, base) == Some(reviewed)),
            ).is_some())
        {
            return true;
        }
        // Prove the complete reviewed patch at that immutable landing. Later
        // ordinary edits to the same lines do not undo a legitimate delivery.
        // A private index keeps HEAD, the worktree and the real index untouched.
        reverse_delivery_patch_applies_to_tree(repo, &base, &candidate.source_sha, &landing, &[])
            .unwrap_or(false)
    }

    /// A batch receipt may cover later sibling edits after this exact
    /// committed target proof landed. It cannot bless a dirty worktree proof,
    /// an earlier anchor in place of a correction, or an unlanded review.
    pub(super) fn landed_proof_is_covered(
        &self,
        root: &std::path::Path,
        repo: &std::path::Path,
        task: &Task,
        target: &str,
    ) -> bool {
        let Some(anchor) = task.deliverables.factory_branch_anchor.as_deref() else {
            return false;
        };
        self.repository.target_branch.is_some()
            && self.repository.anchor_commits.iter().any(|bound| bound == anchor)
            && super::super::repository_proof::capture_repository_proof_at_target(
                repo, &self.repository.head_commit, self.repository.anchor_commits.clone(),
            ).is_ok_and(|bound| bound.state_digest == self.repository.state_digest)
            && self.merge_refusal(root, repo, task, target, None).is_none()
            && batch_receipt_covers(root, repo, task, target, anchor)
    }

    /// cas-6c33 (GH2254, GH2280): an older dispatch bound the closer's own
    /// checkout HEAD. When that head is off the target and none of its
    /// unlanded commits is this task's, the verdict reviewed no part of this
    /// delivery: it can neither authorize close nor demand that head merge.
    pub(super) fn bound_foreign_head(&self, repo: &std::path::Path, task: &Task, target: &str) -> bool {
        if self.candidate.is_some() || self.repository.peer_premerge.is_some() {
            return false;
        }
        let live_target = || if !origin_remote_configured(repo) {
            target.to_string()
        } else {
            preferred_live_target_ref_for_delivery(repo, target, task.delivery_mode).0
        };
        let head = &self.repository.head_commit;
        // A stale cached target can miss a head that has since landed; ask
        // the refreshed target before calling the head foreign.
        if git_commit_is_ancestor(repo, head, &live_target()) {
            return false;
        }
        if task.delivery_mode != cas_types::DeliveryMode::LocalMerge && origin_remote_configured(repo) {
            fetch_parent_branch_best_effort(repo, remote_branch_name(target));
        }
        let reference = live_target();
        if git_commit_is_ancestor(repo, head, &reference) {
            return false;
        }
        let Ok(unlanded) = git_stdout_lines(
            repo, &["rev-list", "--max-count=500", &format!("{reference}..{head}"), "--"],
        ) else {
            return false;
        };
        let identity = task_commit_identity(task, None);
        !unlanded.is_empty()
            && !unlanded.iter().any(|commit| commit_is_task_attributable(repo, commit, &identity))
    }

    pub(super) fn merge_refusal(
        &self,
        root: &std::path::Path,
        repo: &std::path::Path,
        task: &Task,
        target: &str,
        receipt: Option<&str>,
    ) -> Option<String> {
        // Synthetic origin refs do not displace a local-only project's
        // integration authority. Published projects answer for live origin.
        let reference = landing_reference(repo, task, target);
        // A queue publishes its own merge, not the synthetic reviewed commit.
        // The immutable candidate must bind this task's exact delivery and the
        // authoritative target must contain both its identity and all its patch.
        let contained = if self.candidate.is_some() {
            // Synthetic approval never falls back to a squash receipt or bare
            // commit ancestry when its bound source/patch check fails.
            self.premerge_source_is_contained(repo, task, target, &reference)
                || self.candidate.as_ref().is_some_and(|candidate|
                    batch_landed_anchor_carries_review(root, repo, task, candidate, target))
        } else {
            // Preserve an explicit canonical squash receipt only when its full
            // tree equals this exact verified head and it is on the authoritative
            // target. A receipt for earlier A cannot stand in for changed B.
            if receipt.is_some_and(|receipt| {
                git_commit_is_ancestor(repo, receipt, &reference)
                    && target_reachable_squash_of(
                        repo,
                        &self.repository.head_commit,
                        receipt,
                        target,
                    )
            }) {
                return None;
            }
            git_commit_is_ancestor(repo, &self.repository.head_commit, &reference)
        };
        // gate[G-65 close-after-merge integrity]: Exact approved SHA must land (verified delivery)
        (!contained).then(|| crate::gates::tag("G-65", format!(
            "MERGE REQUIRED: task {} was verified at exact head {} (dispatch {}), which is not contained in {reference}. An earlier merged anchor cannot authorize this correction. Merge this exact verified delivery into {target}, then retry close.",
            task.id, self.repository.head_commit, self.dispatch,
        )))
    }
}

impl CasCore {
    /// Follow an approved same-task correction on the worker's actual pushed
    /// lane. Do not move/push its old preservation ref (or trigger CI again).
    /// Ordinary upkeep, QA, merge, content and verification gates then judge B.
    pub(super) fn track_reviewed_correction(
        &self,
        tasks: &dyn cas_store::TaskStore,
        task: &Task,
        repo: &std::path::Path,
        target: &str,
        reviewed: &ReviewedDelivery,
        window: Option<&TaskCommitReceiptWindow>,
    ) -> Result<Option<Task>, String> {
        let Some(previous) = task.deliverables.factory_branch_anchor.as_deref() else {
            return Ok(None);
        };
        let head = &reviewed.repository.head_commit;
        if task.status != TaskStatus::AwaitingMerge
            || previous == head
            || !commit_is_merged_into_parent(repo, previous, target)
            || !git_commit_is_ancestor(repo, previous, head)
        {
            return Ok(None);
        }
        if super::super::repository_proof::verify_repository_proof(&reviewed.repository).is_err() {
            return Ok(None); // Ordinary close invalidates the drifted proof.
        }
        let Some(assignee) = task.assignee.as_deref() else {
            return Ok(None);
        };
        let branches = [
            crate::factory_isolation::worker_task_branch(assignee, &task.id),
            format!("factory/{assignee}"),
        ];
        for branch in branches {
            let pushed = if task.delivery_mode == cas_types::DeliveryMode::LocalMerge {
                branch.clone()
            } else {
                if crate::git_evidence::fetch_parent_branch_result(repo, &branch)
                    != BoundedFetch::Succeeded
                {
                    continue;
                }
                format!("origin/{branch}")
            };
            if resolve_branch_sha(repo, &pushed).as_deref() != Some(head) {
                continue;
            }
            // The resolved verdict authorizes resuming this task's plain
            // lane, but cannot erase sibling leases or foreign task commits.
            let mut correction = task.clone();
            correction.status = TaskStatus::InProgress;
            if !self.tip_is_own_task_lineage(
                tasks,
                &correction,
                repo,
                Some(&branch),
                previous,
                Some(head),
            ) || !parked_anchor_advance_with_target_is_attributable(
                repo,
                previous,
                head,
                &task.id,
                self.sibling_lease_boundary(tasks, task),
                target,
            ) {
                continue;
            }
            let ranges = window.and_then(|window| task_attribution::range_bounds(repo, target, window, Some(head)))
                .ok_or_else(|| format!("Cannot attribute reviewed correction {head}"))?;
            let paths = task_attribution::paths_from_ranges(repo, ranges.iter().map(|(base, tip)| (base.as_str(), tip.as_str())))
                .ok_or_else(|| format!("Cannot measure reviewed correction {head}"))?;
            if let Some(refusal) =
                receipt_scope::park_refusal(&self.cas_root, repo, task, &paths, head, target, Some(&ranges))
            {
                return Err(refusal);
            }
            let mut next = task.clone();
            next.deliverables
                .record_park(Some(&branch), Some(head), Some(assignee));
            if next.deliverables.factory_branch_anchor.as_deref() != Some(head) {
                next.deliverables.retain_factory_branch_anchor_as_history();
                next.deliverables.mint_or_append(head);
            }
            next.notes.push_str(&format!(
                "\n\n[{}] Reviewed correction: dispatch {} approved {head}; delivery now follows measured ref {pushed}, replacing merged anchor {previous}. Preservation refs were not pushed.",
                chrono::Utc::now().format("%Y-%m-%d %H:%M"), reviewed.dispatch,
            ));
            tasks.update_if_current(&next, task).map_err(|error| {
                format!("Reviewed delivery changed concurrently; retry close: {error}")
            })?;
            return tasks
                .get(&task.id)
                .map(Some)
                .map_err(|error| error.to_string());
        }
        Ok(None)
    }
}
