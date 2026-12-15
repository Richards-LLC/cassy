use super::*;

/// GH #80: the lane carries prior-session commits the supervisor
/// deliberately refused to merge; the task's own work was cherry-picked
/// onto the parent and handed back as a `commit_receipt`. The receipt IS
/// the delivery evidence — close must pass, logging the lane residue.
#[test]
fn reused_lane_close_with_valid_receipt_proceeds_with_residue_note() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    // Two prior-session commits stranded on the reused lane.
    commit_file_at(p, "old-a.rs", "// a\n", "2020-01-01T00:00:00Z");
    commit_file_at(p, "old-b.rs", "// b\n", "2020-01-02T00:00:00Z");
    // This task's delivery, cherry-picked onto main as a new SHA.
    git(p, &["checkout", "-q", "main"]);
    commit_file_at(p, "delivery.rs", "// delivered\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p);
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains(&receipt),
                "note must record the accepted receipt: {note}"
            );
            assert!(
                note.contains("factory/worker") && note.contains("2 commit"),
                "note must log the unmerged lane residue: {note}"
            );
        }
        other => panic!("valid receipt must clear the lane guard, got {other:?}"),
    }
    let reused = init_factory_repo("worker");
    let p = reused.path();
    commit_file_at(p, "prior.rs", "fn prior_task() {}\n", "2020-01-01T00:00:00Z");
    let prior = head_sha(p);
    commit_file_at(p, "current.rs", "fn current_task() {}\n", "2026-08-04T12:00:00Z");
    let current_receipt = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "integrate reused lane"]);
    git(p, &["revert", "--no-edit", &prior]);
    validate_task_commit_receipt(p, &current_receipt, "main", &window)
        .expect("a receipt must not inherit an earlier task's reverted path on the reused lane");
}

/// cas-da3f (GH #382): a child whose parent epic has not been advanced
/// after a squash delivery to main must not deadlock. The receipt is the
/// integration commit (not the rewritten factory SHA), and the note must
/// preserve the exact stale-epic evidence for later status/review flows.
#[test]
fn lagging_clean_epic_accepts_receipt_fully_validated_on_integration_branch() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let epic = "epic/lagging-after-main-delivery";

    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", epic]);
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "factory/worker"]);
    commit_file_at(p, "delivered.rs", "// delivered\n", "2026-08-14T12:00:00Z");

    // GitHub-style squash delivery creates integration commit B rather
    // than retaining worker commit A in main's ancestry.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git_at(
        p,
        &["commit", "-q", "-m", "feat: delivered via squash"],
        "2026-08-14T12:01:00Z",
    );
    let receipt = head_sha(p);
    let integration_tip = receipt.clone();
    assert!(
        git_commit_is_ancestor(p, &epic_tip, &integration_tip),
        "precondition: epic must be a clean ancestor of main"
    );
    assert_ne!(epic_tip, integration_tip, "precondition: epic must lag");
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        epic,
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );

    match out {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains("CAS_CLOSE_LAGGING_EPIC_RECEIPT_V1"),
                "lagging-epic acceptance must be machine-readable: {note}"
            );
            assert!(
                note.contains("integration_branch=main")
                    && note.contains(&format!("epic_branch={epic}"))
                    && note.contains(&format!("epic_tip={epic_tip}"))
                    && note.contains(&format!("integration_tip={integration_tip}")),
                "lagging-epic note must retain resolved branch and exact tips: {note}"
            );
            assert!(
                note.contains(&receipt) && note.contains("accepted commit_receipt"),
                "the ordinary receipt proof must remain visible in the audit note: {note}"
            );
        }
        other => panic!(
            "clean-behind epic with a receipt fully valid on main must proceed, got {other:?}"
        ),
    }
}

/// A diverged epic cannot be advanced safely by a close gate. Even a
/// receipt valid on main must retain the normal epic-target rejection.
#[test]
fn divergent_epic_does_not_accept_main_receipt_fallback() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let epic = "epic/diverged-from-main";

    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", epic]);
    commit_file_at(
        p,
        "epic-only.rs",
        "// explicit epic work\n",
        "2026-08-14T11:00:00Z",
    );
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "factory/worker"]);
    commit_file_at(p, "delivered.rs", "// delivered\n", "2026-08-14T12:00:00Z");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--squash", "factory/worker"]);
    git_at(
        p,
        &["commit", "-q", "-m", "feat: delivered via squash"],
        "2026-08-14T12:01:00Z",
    );
    let receipt = head_sha(p);
    assert!(
        !git_commit_is_ancestor(p, &epic_tip, &receipt),
        "precondition: an epic with its own commit must diverge from main"
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        epic,
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );

    match out {
        MergeStateGateOutcome::Reject(message) => {
            assert!(
                message.contains("not an ancestor of epic/diverged-from-main"),
                "divergent epic must retain the detailed epic-target receipt rejection: {message}"
            );
            assert!(
                !message.contains("CAS_CLOSE_LAGGING_EPIC_RECEIPT_V1"),
                "a divergent epic must never receive the lagging-epic acceptance: {message}"
            );
        }
        other => panic!("divergent epic must remain fail-closed, got {other:?}"),
    }
}

/// GH #62 symptom 4: the delivery lives on a clean task-local branch that
/// was merged into the parent BEFORE close. The guard must resolve merge
/// state from the receipt's ancestry, not the registered lane name.
///
/// cas-b62d: the task-local branch must not be named
/// `factory/<assignee>-<task-id>`. Since cas-73b8 that is the worker's own
/// per-task branch, which the close gate measures directly (see
/// `merged_per_task_branch_is_measured_and_proceeds_cas_73b8`). The old
/// fixture name took that path and never reached the receipt-ancestry
/// logic this test exists for.
#[test]
fn clean_task_local_branch_merged_before_close_proceeds() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "unrelated.rs", "// other task\n", "2020-03-01T00:00:00Z");
    // Task work on its own branch, cut from main and merged into main.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "task-local/cas-test1"]);
    commit_file_at(p, "scoped.rs", "// scoped\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "task-local/cas-test1",
            "-m",
            "merge",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        "factory/worker",
        "the fixture must measure the lane, not a cas-73b8 per-task branch"
    );
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::ProceedWithNote(_)),
        "receipt merged into parent before close must clear the guard, got {out:?}"
    );
}

/// cas-73b8: a worker whose factory branch was frozen committed this task
/// on `factory/<assignee>-<task-id>`. The close gate measures that branch
/// itself, and once it is merged into the parent the guard proceeds with
/// nothing stranded, even though the lane carries another task's commit.
#[test]
fn merged_per_task_branch_is_measured_and_proceeds_cas_73b8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "unrelated.rs", "// other task\n", "2020-03-01T00:00:00Z");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-cas-test1"]);
    commit_file_at(p, "scoped.rs", "// scoped\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker-cas-test1",
            "-m",
            "merge",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    assert_eq!(
        close_measured_factory_branch(p, &task, "worker"),
        "factory/worker-cas-test1"
    );
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "a merged per-task branch strands nothing, got {out:?}"
    );
}

/// GH #62 symptom 3: an epic-less, zero-commit task inherited the lane's
/// 34 unrelated commits. No commit is attributable to this task's work
/// cycle, so the guard must not fire.
#[test]
fn zero_task_attributable_commits_proceeds_despite_lane_residue() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "other-1.rs", "// 1\n", "2020-01-01T00:00:00Z");
    commit_file_at(p, "other-2.rs", "// 2\n", "2020-01-02T00:00:00Z");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    // Work cycle started long after those commits were made.
    let window = window_at(1_700_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(
                note.contains("2 commit"),
                "residue must be logged, not fatal: {note}"
            );
        }
        other => {
            panic!("zero task-attributable commits must not trip the guard, got {other:?}")
        }
    }
}

/// GH #1028: an override cannot silently discard a pre-task delivery as
/// lane residue. A receipt identifies the historical tip for the normal
/// merge gate, and after integration it supplies the QA path attribution.
#[test]
fn supervisor_override_requires_receipt_for_pre_task_delivery_gh_1028() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "delivery.rs", "// delivered\n", "2020-01-01T00:00:00Z");
    let receipt = head_sha(p);
    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("adopt historical delivery".into());
    let mut window = window_at(1_700_000_000, "latest task lease claim/transfer");
    window.supervisor_override_reason = req.reason.clone();
    window.identity = task_commit_identity(&task, None);

    let close_gate = |request: &TaskCloseRequest, window: &TaskCommitReceiptWindow| {
        run_factory_branch_merge_gate_with_attribution(
            &task,
            request,
            "main",
            p,
            TaskCommitAttribution {
                receipt: request.commit_receipt.as_deref(),
                window: Some(window),
            },
        )
    };
    match close_gate(&req, &window) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains("commit_receipt"), "{message}");
        }
        other => panic!("historical delivery closed without receipt: {other:?}"),
    }

    let mut test_first_task = task.clone();
    test_first_task.execution_note = Some("test-first".into());
    match run_factory_branch_merge_gate_with_attribution(
        &test_first_task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    ) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains("commit_receipt"), "{message}");
        }
        other => panic!("test-first historical delivery closed without receipt: {other:?}"),
    }

    req.commit_receipt = Some(receipt.clone());
    window.identity.known_commits.push(receipt.clone());
    match close_gate(&req, &window) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
        }
        other => panic!("unmerged historical receipt closed: {other:?}"),
    }

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge delivery"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    assert!(matches!(close_gate(&req, &window), MergeStateGateOutcome::Proceed));
    assert!(
        task_attribution::paths(p, "main", &window, Some(&receipt))
            .is_some_and(|paths| paths.iter().any(|path| path == "delivery.rs")),
        "QA must inspect the historical delivery path after merge"
    );
}

/// The scoping must not become a bypass: commits made inside the task's
/// own work cycle and left unmerged still reject, and the count reported
/// is the task-attributable one (not the whole lane).
#[test]
fn task_attributable_unmerged_commits_still_reject() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "other-1.rs", "// 1\n", "2020-01-01T00:00:00Z");
    commit_file_at(p, "mine.rs", "// mine\n", "2026-08-04T12:00:00Z");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let window = window_at(1_700_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
            assert!(
                msg.contains("1 commit(s) from this task"),
                "rejection must count only task-attributable commits: {msg}"
            );
        }
        other => panic!("unmerged task-own commits must still reject, got {other:?}"),
    }
}

fn commit_file_with_message_at(dir: &std::path::Path, name: &str, message: &str, date: &str) {
    std::fs::write(dir.join(name), format!("// {name}\n")).unwrap();
    git_at(dir, &["add", name], date);
    git_at(dir, &["commit", "-q", "-m", message], date);
}

/// cas-2664: after cas-b412 merged, its worker started cas-f0a6 on the
/// same lane. Closing cas-b412 then counted cas-f0a6's commits as its own
/// stranded delivery. A commit naming another task is that task's work;
/// an unlabelled commit inside the window still counts (fail closed).
#[test]
fn next_task_commits_on_the_same_lane_are_not_attributed_cas_2664() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_with_message_at(p, "gate.rs", "fix(close): gate (cas-test1)", "2026-08-04T12:00:00Z");
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge cas-test1"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    commit_file_with_message_at(p, "snap.rs", "fix(close): snapshot gate (cas-f0a6)", "2026-08-04T13:00:00Z");
    commit_file_with_message_at(p, "more.rs", "test(close): cover it (cas-f0a6)", "2026-08-04T13:05:00Z");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let mut window = window_at(1_700_000_000, "task work cycle");
    window.identity = task_commit_identity(&task, None);
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(0)
    );
    // Also with a supervisor override and no receipt: the merged anchor
    // identifies the delivery, so the remainder is not pre-task work.
    window.supervisor_override_reason = Some("supervisor close of merged delivery".into());
    match run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    ) {
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => {}
        other => panic!("the next task's commits must not block this close, got {other:?}"),
    }

    // An unlabelled commit inside the window is still attributed.
    commit_file_with_message_at(p, "anon.rs", "wip", "2026-08-04T13:10:00Z");
    window.supervisor_override_reason = None;
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(1)
    );
}

/// cas-2664 (7), the cas-ef5e shape: lane commit → merge of the epic tip
/// into the lane (as the supervisor asked, to resolve overlap) → lane
/// commit. The merged-in epic content is other tasks' delivery; only the
/// lane's own commits are attributed, for paths, base and diff stat.
#[test]
fn target_merged_into_lane_is_not_attributed_to_the_task_cas_2664() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_with_message_at(p, "own-a.rs", "feat: first half (cas-test1)", "2026-08-04T12:00:00Z");
    git(p, &["checkout", "-q", "main"]);
    // Other tasks' deliveries land on the epic (target) meanwhile; one
    // names no task at all.
    commit_file_with_message_at(p, "epic-gate.rs", "fix(close): gate (cas-b412)", "2026-08-04T12:10:00Z");
    commit_file_with_message_at(p, "epic-hook.rs", "hook policy", "2026-08-04T12:20:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);
    git_at(
        p,
        &["merge", "-q", "--no-ff", "main", "-m", "Merge epic tip into factory/worker"],
        "2026-08-04T12:30:00Z",
    );
    commit_file_with_message_at(p, "own-b.rs", "feat: second half (cas-test1)", "2026-08-04T12:40:00Z");

    let task = worker_task("worker");
    let mut window = window_at(0, "task work cycle");
    window.identity = task_commit_identity(&task, None);
    let paths = task_attribution::paths(p, "main", &window, None).expect("attribution");
    assert_eq!(paths, vec!["own-a.rs".to_string(), "own-b.rs".to_string()]);
    let stat = task_attribution::diff_stat(p, "main", &window, None).expect("diff stat");
    assert!(!stat.stat.contains("epic-"), "{}", stat.stat);
    assert!(stat.stat.contains("own-a.rs") && stat.stat.contains("own-b.rs"), "{}", stat.stat);

    // A merge of a branch that is NOT on the target is still attributed.
    git(p, &["checkout", "-q", "-b", "side", "main"]);
    commit_file_with_message_at(p, "side.rs", "side work", "2026-08-04T12:50:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);
    git_at(p, &["merge", "-q", "--no-ff", "side", "-m", "merge side"], "2026-08-04T12:55:00Z");
    let paths = task_attribution::paths(p, "main", &window, None).expect("attribution");
    assert!(paths.contains(&"side.rs".to_string()), "{paths:?}");
    assert!(!paths.iter().any(|path| path.starts_with("epic-")), "{paths:?}");
}

#[test]
fn message_claims_other_task_matches_only_foreign_task_ids_cas_2664() {
    assert!(message_claims_other_task("fix (cas-f0a6)", Some("cas-b412")));
    assert!(!message_claims_other_task("fix (cas-b412)", Some("cas-b412")));
    assert!(!message_claims_other_task("fix cas-b412 per cas-f2eb", Some("cas-b412")));
    assert!(!message_claims_other_task("touch cas-cli and cas-src", Some("cas-b412")));
    assert!(!message_claims_other_task("wip", Some("cas-b412")));
    assert!(message_claims_other_task("CAS-F0A6: thing", Some("cas-b412")));
}

/// cas-08f9: a parked delivery bounced for a merge conflict. The worker
/// rebased (new commit ids, committed before the restart), then ran the
/// merge-recovery `task start`, which moved the lease window past those
/// commits and retired the old anchor. The rebased commits name the task,
/// so they are still this task's unmerged delivery: MERGE REQUIRED, not a
/// silent pass that later reads as "merged without a delivery".
#[test]
fn merge_recovery_rebase_before_restart_is_still_this_tasks_delivery_cas_08f9() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    // Someone else's residue on the reused lane.
    commit_file_at(p, "other-1.rs", "// 1\n", "2020-01-01T00:00:00Z");
    // The rebased delivery: made before the restart, message names the task.
    commit_file_with_message_at(
        p,
        "fix.rs",
        "hub-web: the fix (cas-test1)",
        "2026-08-04T12:00:00Z",
    );
    commit_file_with_message_at(
        p,
        "dist.js",
        "hub-web: rebuild dist for cas-test1",
        "2026-08-04T12:00:05Z",
    );

    let mut task = worker_task("worker");
    // The pre-rebase anchor survives only as history, under an id the
    // rebase replaced.
    task.deliverables.historical_factory_branch_anchors =
        vec!["0123456789abcdef0123456789abcdef01234567".to_string()];
    let req = base_req(&task.id);
    // The restart's lease claim is later than the rebase.
    let mut window = window_at(1_800_000_000, "latest task lease claim/transfer");
    window.identity = task_commit_identity(&task, None);

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
            assert!(
                msg.contains("2 commit(s) from this task"),
                "both rebased commits name the task; the residue does not: {msg}"
            );
        }
        other => {
            panic!("a rebased, unmerged delivery must not clear the guard, got {other:?}")
        }
    }
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(2)
    );
}

/// cas-08f9 counterpart: a commit that names the task but whose patch is
/// already on the target (it landed as a cherry-pick) is not stranded work.
#[test]
fn task_named_commit_already_on_target_as_an_equivalent_patch_is_not_attributed_cas_08f9() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_with_message_at(
        p,
        "fix.rs",
        "hub-web: the fix (cas-test1)",
        "2026-08-04T12:00:00Z",
    );
    let delivered = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git_at(p, &["cherry-pick", &delivered], "2026-08-04T13:00:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);

    let task = worker_task("worker");
    let mut window = window_at(1_800_000_000, "latest task lease claim/transfer");
    window.identity = task_commit_identity(&task, None);
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(0)
    );
    // A message naming another task (a longer id) is never attributed.
    commit_file_with_message_at(
        p,
        "other.rs",
        "fix: unrelated (cas-test10)",
        "2026-08-04T14:00:00Z",
    );
    assert_eq!(
        count_task_attributable_unmerged_commits(p, "factory/worker", "main", &window, None),
        Some(0)
    );
}

/// cas-08f9: the QA backstop's "cannot tell which commit" refusal never
/// claims a merge when the branch tip is not on the target.

/// GH #849: `request_changes` deliberately clears the active parked
/// anchor before the worker starts a fresh lease.  The declined delivery
/// is still this task's work, however; it must not become anonymous lane
/// residue merely because its commit predates the new lease.  This is the
/// pure gate shape from the production report (the factory tip is
/// unmerged on the target, regardless of whether an external PR is open).
#[test]
fn request_changes_fresh_cycle_still_rejects_prior_unmerged_delivery_gh_849() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(
        p,
        "declined.rs",
        "// declined delivery remains unmerged\n",
        "2026-08-17T21:00:00Z",
    );

    let cas_root = tempfile::tempdir().unwrap();
    let task_store = cas_store::SqliteTaskStore::open(cas_root.path()).unwrap();
    cas_store::TaskStore::init(&task_store).unwrap();
    let mut parked = worker_task("worker");
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.factory_branch_anchor = Some(head_sha(p));
    parked.deliverables.parked_branch = Some("factory/worker".to_string());
    cas_store::TaskStore::add(&task_store, &parked).unwrap();
    cas_store::request_changes_for_parked_delivery(
        cas_root.path(),
        &parked.id,
        "supervisor",
        "The delivery needs correction before re-delivery.",
    )
    .unwrap();

    // Model the real worker start after the supervisor's request_changes:
    // the active anchor is gone, but this remains the same task and the
    // existing delivery commit is still on its factory branch.
    let mut task = cas_store::TaskStore::get(&task_store, &parked.id).unwrap();
    assert!(task.deliverables.factory_branch_anchor.is_none());
    assert_eq!(
        task.deliverables
            .historical_factory_branch_anchors
            .as_slice(),
        [parked.deliverables.factory_branch_anchor.clone().unwrap()]
    );
    task.status = TaskStatus::InProgress;
    cas_store::TaskStore::update(&task_store, &task).unwrap();
    task = cas_store::TaskStore::get(&task_store, &parked.id).unwrap();

    let req = base_req(&task.id);
    // `request_changes` clears the active anchor and `task start` moves
    // the attribution window past this already-produced commit.  The
    // current implementation therefore reproduces the production false
    // Proceed unless this commit remains durable task identity.
    let mut window = window_at(1_800_000_000, "latest task lease claim/transfer");
    window.identity = task_commit_identity(&task, None);
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: None,
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Reject(_)),
        "a declined delivery still unmerged after request_changes/start must reject close, got {out:?}"
    );

    // The historical identity is not an approval shortcut: once the
    // target actually contains the delivery, the same fresh-cycle task
    // may proceed through the ordinary proof/review gates.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge declined delivery after fresh proof",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    assert!(
        matches!(
            run_factory_branch_merge_gate_with_attribution(
                &task,
                &req,
                "main",
                p,
                TaskCommitAttribution {
                    receipt: None,
                    window: Some(&window),
                },
            ),
            MergeStateGateOutcome::Proceed
        ),
        "after the target merge, the fresh-cycle task must pass the merge gate"
    );
}

/// A receipt that does not validate (here: not reachable from the parent)
/// must NOT clear the guard.
#[test]
fn invalid_receipt_does_not_clear_the_guard() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "mine.rs", "// mine\n", "2026-08-04T12:00:00Z");
    let receipt = head_sha(p); // on the lane, never merged to main

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(1_000_000_000, "latest task lease claim/transfer");

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("commit_receipt"),
                "rejection should explain why the supplied receipt was not accepted: {msg}"
            );
        }
        other => panic!("unmerged receipt must not clear the guard, got {other:?}"),
    }
}

/// GH #473: a worker can be restarted after committing but before close.
/// The new lease timestamp is then after the real delivery commit, so a
/// timestamp-only attribution window must not mistake that commit for
/// somebody else's lane residue and accept an unmerged close.
#[test]
fn restarted_task_with_known_unmerged_delivery_receipt_still_requires_merge_gh_473() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(
        p,
        "delivery.rs",
        "// delivered but unmerged\n",
        "2026-08-17T21:00:00Z",
    );
    let receipt = head_sha(p);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let mut window = window_at(1_800_000_000, "restart claim after delivery commit");
    window.identity.known_commits.push(receipt.clone());

    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&receipt),
            window: Some(&window),
        },
    );
    match out {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains(&receipt), "{message}");
        }
        other => panic!(
            "an unmerged known delivery must not become zero-attributable after restart, got {other:?}"
        ),
    }
}

#[test]
fn attributable_count_is_none_when_git_state_is_unknowable() {
    let dir = tempfile::tempdir().unwrap();
    let window = window_at(1_700_000_000, "test");
    assert!(
        count_task_attributable_unmerged_commits(
            dir.path(),
            "factory/x",
            "main",
            &window,
            None,
        )
        .is_none(),
        "non-git dir must be Unknown (fall back to whole-branch count), not Some(0)"
    );
}

// --- cas-fdc9 (GH #66 / #56): target-ref resolution ---------------------
//
// #66: the guard measured "N commits not on staging" against the LOCAL
// staging ref, which a factory worktree never advances. A worker was told
// 9 commits were unmerged when exactly one was — and the printed
// remediation said to `git fetch`, which updates `origin/staging` and
// never moves the local branch the guard was reading. The advice could
// not fix the measurement, so workers chased merges that had landed.
//
// #56: a receipt naming a commit that does not exist in the repository
// the close is bound to was accepted as evidence.

/// Build a repo with an `origin` remote so the guard can see both a local
/// and a remote-tracking ref for `main`. Returns (worktree, origin).
fn init_repo_with_origin(worker: &str) -> (TempDir, TempDir) {
    let origin = tempfile::tempdir().unwrap();
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    let dir = init_factory_repo(worker);
    git(
        dir.path(),
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    git(dir.path(), &["push", "-q", "origin", "main"]);
    git(dir.path(), &["fetch", "-q", "origin"]);
    (dir, origin)
}

/// Advance `origin/main` beyond the local `main` ref, optionally merging
/// the worker's branch into it. The local `main` ref is deliberately left
/// where it was — that staleness is the whole bug.
fn advance_origin_main(
    dir: &std::path::Path,
    extra_commits: usize,
    merge_factory: Option<&str>,
) {
    git(dir, &["checkout", "-q", "-b", "origin-work", "main"]);
    for i in 0..extra_commits {
        let name = format!("other_{i}.rs");
        std::fs::write(dir.join(&name), format!("// other {i}\n")).unwrap();
        git(dir, &["add", &name]);
        git(dir, &["commit", "-q", "-m", &format!("feat: other {i}")]);
    }
    if let Some(branch) = merge_factory {
        git(
            dir,
            &["merge", "-q", "--no-ff", branch, "-m", "merge worker"],
        );
    }
    git(dir, &["push", "-q", "origin", "origin-work:main"]);
    git(dir, &["fetch", "-q", "origin"]);
    git(dir, &["checkout", "-q", branch_of_first_factory(dir)]);
}

/// The factory branch created by `init_factory_repo` — resolved back from
/// the repo so the helper above can return to it.
fn branch_of_first_factory(dir: &std::path::Path) -> &'static str {
    let _ = dir;
    "factory/worker"
}

#[test]
fn merged_work_is_zero_ahead_once_origin_is_consulted_even_with_a_stale_local_ref() {
    let (dir, _origin) = init_repo_with_origin("worker");
    let p = dir.path();
    std::fs::write(p.join("mine.rs"), "// mine\n").unwrap();
    git(p, &["add", "mine.rs"]);
    git(p, &["commit", "-q", "-m", "feat: mine"]);
    // Someone else advanced origin/main 8 times and merged this branch.
    advance_origin_main(p, 8, Some("factory/worker"));

    assert!(
        count_unmerged_factory_commits(p, "factory/worker", "main") > 0,
        "precondition: measured against the stale LOCAL ref the work looks unmerged"
    );
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(0),
        "work merged into origin/main must read as zero ahead"
    );
}

#[test]
fn reported_count_excludes_commits_already_on_the_remote_target() {
    // The #66 shape: local ref stale by 8 commits, exactly one commit of
    // this branch genuinely unmerged. The old measurement reported the
    // stale-base arithmetic; the fix must report 1.
    let (dir, _origin) = init_repo_with_origin("worker");
    let p = dir.path();
    advance_origin_main(p, 8, None);
    // The worker syncs onto the advanced remote target (fast-forward, so
    // no extra merge commit), then makes exactly one commit of their own.
    // The LOCAL `main` ref still points at the pre-advance tip.
    git(p, &["merge", "-q", "--ff-only", "origin/main"]);
    std::fs::write(p.join("mine.rs"), "// mine\n").unwrap();
    git(p, &["add", "mine.rs"]);
    git(p, &["commit", "-q", "-m", "feat: mine"]);

    let local = count_unmerged_factory_commits(p, "factory/worker", "main");
    assert!(
        local > 1,
        "precondition: the stale local ref inflates the count (got {local})"
    );
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(1),
        "only the genuinely unmerged commit may be counted"
    );
}

#[test]
fn target_count_matches_local_when_no_remote_ref_exists() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(1),
        "a local-only epic branch has no origin ref and must measure locally"
    );
}

#[test]
fn target_count_is_unknown_when_git_cannot_answer() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        count_unmerged_against_targets(dir.path(), "factory/worker", "main"),
        None,
        "unknowable git state must stay Unknown, never a manufactured zero"
    );
}

#[test]
fn merge_required_reports_the_remote_aware_count_and_no_fetch_advice() {
    let (dir, _origin) = init_repo_with_origin("worker");
    let p = dir.path();
    advance_origin_main(p, 8, None);
    git(p, &["merge", "-q", "--ff-only", "origin/main"]);
    std::fs::write(p.join("mine.rs"), "// mine\n").unwrap();
    git(p, &["add", "mine.rs"]);
    git(p, &["commit", "-q", "-m", "feat: mine"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, "main", p) {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("1 commit(s)"),
                "count must be measured against the remote target, not the stale \
                     local ref: {msg}"
            );
            assert!(
                !msg.contains("git fetch --prune` if it was already merged"),
                "must not tell the worker a fetch fixes a stale LOCAL branch ref — \
                     fetch never moves it, and following that advice manufactures \
                     merge requests for work already landed: {msg}"
            );
            assert!(
                msg.contains("origin/main"),
                "the refusal must name the remote ref it measured against: {msg}"
            );
        }
        other => panic!("genuinely unmerged commit must still reject, got {other:?}"),
    }
}


// --- Lower-level coverage on count_unmerged_factory_commits -------------

#[test]
fn count_returns_zero_for_non_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "factory/x", "main"),
        0,
        "non-git dir must degrade to 0"
    );
}

#[test]
fn count_matches_committed_delta() {
    let dir = init_factory_repo("worker");
    // 3 commits on factory/worker beyond main.
    for (i, name) in ["x.rs", "y.rs", "z.rs"].iter().enumerate() {
        std::fs::write(dir.path().join(name), format!("// {i}\n")).unwrap();
        git(dir.path(), &["add", name]);
        git(
            dir.path(),
            &["commit", "-q", "-m", &format!("feat: {name}")],
        );
    }
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "factory/worker", "main"),
        3,
        "count must equal commits on factory/worker beyond main"
    );
}

// --- cas-cf64 (P3): option-injection hardening --------------------------

#[test]
fn is_safe_git_refname_rejects_leading_dash_and_empty() {
    assert!(!is_safe_git_refname("-oProxyCommand=evil"));
    assert!(!is_safe_git_refname("--upload-pack=evil"));
    assert!(!is_safe_git_refname("-"));
    assert!(!is_safe_git_refname(""));
    assert!(is_safe_git_refname("factory/worker"));
    assert!(is_safe_git_refname("epic/some-slug"));
    assert!(is_safe_git_refname("main"));
}

#[test]
fn count_unmerged_factory_commits_fails_closed_on_unsafe_refname() {
    let dir = init_factory_repo("worker");
    // A leading-dash "branch name" must never reach the git shell-out —
    // fails CLOSED (u32::MAX, forcing Reject upstream), the opposite of
    // this function's normal graceful-degrade-to-0 posture, because an
    // invalid ref here signals corrupted data or an injection attempt,
    // not an ordinary unresolvable ref.
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "-oProxyCommand=evil", "main"),
        u32::MAX,
        "unsafe factory_branch must fail closed, not silently degrade to 0"
    );
    assert_eq!(
        count_unmerged_factory_commits(dir.path(), "factory/worker", "-oProxyCommand=evil"),
        u32::MAX,
        "unsafe parent_branch must fail closed, not silently degrade to 0"
    );
}

#[test]
fn merge_gate_rejects_unsafe_assignee_or_parent_branch_with_clear_message() {
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);

    // Unsafe parent_branch (as would be produced by a corrupted epic
    // `branch` field or a malformed API call).
    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "-oProxyCommand=evil", dir.path());
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("INVALID BRANCH NAME"),
                "must give a clear, actionable error, not a confusing \
                     huge-stranded-count message: {msg}"
            );
        }
        other => panic!("unsafe parent_branch must Reject, got {other:?}"),
    }

    // Unsafe assignee.
    let mut task = worker_task("-oProxyCommand=evil");
    task.assignee = Some("-oProxyCommand=evil".to_string());
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    match out {
        MergeStateGateOutcome::Reject(ref msg) if msg.contains("INVALID BRANCH NAME") => {}
        other => panic!("unsafe assignee must Reject with a clear message, got {other:?}"),
    }
}

// --- cas-4b3f (AC b): anchor to the task's own commits, not HEAD -------

/// Reproduces BUG-close-guard-branch-head-not-task-commits.md exactly:
/// worker commits task A's work, the gate rejects (first attempt) and
/// the caller snapshots the branch tip as `factory_branch_anchor`, the
/// supervisor merges that tip into `main` via `--no-ff`, and THEN the
/// worker starts task B serially on the *same* `factory/worker` branch
/// before task A's close is retried. Without the anchor fix, task A's
/// retry recomputes against the CURRENT branch HEAD (which now carries
/// task B's unrelated, still-unmerged commit) and false-rejects even
/// though task A's own commits are demonstrably in `main`.
#[test]
fn serial_second_task_on_same_branch_does_not_restrand_first_tasks_close() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    // Task A's commit.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task A"]);
    let task_a_tip = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();

    // Supervisor merges factory/worker (task A's tip) into main.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    // Worker starts task B serially on the SAME branch before task A's
    // close is retried.
    std::fs::write(p.join("b.rs"), "// b (task B, unrelated)\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B (unmerged)"]);

    // Sanity: without an anchor, the raw branch-name check DOES
    // (wrongly) see task B's commit as stranding the branch — this
    // pins the bug's precondition so the test can't silently pass
    // for the wrong reason.
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        1,
        "precondition: branch HEAD carries exactly task B's 1 unmerged commit"
    );

    // Task A's close, anchored to the tip captured at its first
    // rejection (simulating what `park_task_awaiting_merge` recorded).
    // Status must be AwaitingMerge too — cas-cf64 only trusts the
    // anchor in that status, matching what park_task_awaiting_merge
    // actually persists (both fields together, in the same update).
    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(task_a_tip);
    let req = base_req(&task_a.id);
    let out = run_factory_branch_merge_gate(&task_a, &req, "main", p);
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "task A's close must succeed once its OWN commits are merged, \
             regardless of task B's later unmerged work on the same branch, \
             got {out:?}"
    );
}

/// cas-fe81: sequential batch merges may edit adjacent context in one
/// file without removing any earlier lane's added hunk. Every lane must
/// remain provably delivered after the last merge.
#[test]
fn adjacent_same_file_batch_lanes_preserve_each_delivery_hunk_cas_fe81() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared file"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    std::fs::write(p.join("shared.rs"), "alpha\nworker\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: worker lane"]);
    let worker = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/second", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\nsecond\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: second lane"]);
    let second = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "-b", "factory/third", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\nthird\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: third lane"]);
    let third = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    for lane in ["factory/worker", "factory/second", "factory/third"] {
        git(p, &["merge", "-q", "--no-ff", lane]);
    }

    for delivery in [&worker, &second, &third] {
        assert_eq!(
            delivery_content_presence_on_target(p, delivery, "main"),
            DeliveryContentPresence::Present {
                paths: vec!["shared.rs".to_string()]
            },
            "adjacent sibling context must not erase delivery proof for {delivery}"
        );
    }
}

/// cas-aaf18: a merged worker delivery remains valid close evidence after
/// an administrative `request_changes` starts a fresh lease epoch, even
/// when adjacent sibling-lane changes defeat the normal context-sensitive
/// reverse-patch proof. This composes the GH #82 receipt-window exception
/// with cas-fe81's zero-context hunk-survival proof.
#[test]
fn administrative_restart_accepts_worker_receipt_after_adjacent_batch_merge_cas_aaf18() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "chore: seed shared file"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    let base = rev_parse_local(p, "main");

    // Worker delivery A, subsequently parked and batch-merged by the
    // supervisor before an administrative request_changes reopens it.
    std::fs::write(p.join("shared.rs"), "alpha\nworker\nbeta\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): worker delivery"],
    );
    let receipt = rev_parse_local(p, "HEAD");

    // A sibling lane changes adjacent context in the same file, which
    // makes the old reverse-patch-only proof fail while A's hunk survives.
    git(p, &["checkout", "-q", "-b", "factory/sibling", &base]);
    std::fs::write(p.join("shared.rs"), "alpha\nbeta\nsibling\ngamma\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "feat: sibling lane"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "factory/sibling"]);

    // `request_changes` reopens the parked task and the next worker start
    // moves the receipt window after A. The task itself predates A, and A
    // is task-attributable, so the administrative reset must not disown
    // the real merged receipt.
    let window = TaskCommitReceiptWindow {
        supervisor_override_reason: None,
        not_before: chrono::Utc::now() + chrono::Duration::hours(1),
        basis: "latest task lease claim/transfer after administrative request_changes",
        task_floor: chrono::Utc::now() - chrono::Duration::hours(1),
        identity: TaskCommitIdentity {
            superseded_commits: Vec::new(),
            approved_merge_parents: Vec::new(),
            start_base: None,
            task_id: Some("cas-test1".to_string()),
            known_commits: vec![receipt.clone()],
        },
    };
    let note = validate_task_commit_receipt(p, &receipt, "main", &window)
        .expect("worker receipt must close after administrative restart and adjacent merge");
    assert!(note.contains("earlier work cycle of this task"), "{note}");
    assert!(note.contains(&receipt), "{note}");
}

/// cas-0c19: a task may evolve its own delivery in a second commit after
/// the first close attempt records the first commit as the parked anchor.
/// Once the whole branch tip is merged, the close gate must prove that
/// final tip, rather than misclassifying the older implementation's
/// replaced hunks as delivery content dropped by integration.
#[test]
fn same_task_descendant_tip_merged_with_evolved_hunks_proceeds_cas_0c19() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("review.rs"), "pub fn delivery() { legacy(); }\n").unwrap();
    git(p, &["add", "review.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-0c19): add delivery"]);
    let first_attempt_anchor = rev_parse_local(p, "HEAD");

    // The same task corrects its own implementation before the branch is
    // merged. This replaces the exact hunk from the parked first attempt.
    std::fs::write(p.join("review.rs"), "pub fn delivery() { evolved(); }\n").unwrap();
    git(p, &["add", "review.rs"]);
    git(p, &["commit", "-q", "-m", "fix(cas-0c19): evolve delivery"]);
    let merged_branch_tip = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    assert!(git_commit_is_ancestor(p, &first_attempt_anchor, "main"));
    assert!(git_commit_is_ancestor(p, &merged_branch_tip, "main"));
    assert_eq!(
        delivery_content_presence_on_target(p, &first_attempt_anchor, "main"),
        DeliveryContentPresence::Superseded {
            paths: vec!["review.rs".to_string()],
            commits: vec![merged_branch_tip.clone()],
        },
        "precondition: the old anchor's exact hunk was intentionally replaced"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &merged_branch_tip, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["review.rs".to_string()]
        },
        "precondition: the merged branch tip's final effect is present"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(first_attempt_anchor);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "same-task descendant tip merged intact must close rather than claim content loss"
    );
}

/// GH #846: after a supervisor merges a delivery, the worker's local
/// factory ref may be advanced to that supervisor merge commit before the
/// worker retries close. The recorded content commit remains the durable
/// receipt, but the live ref is now a merge whose first-parent history
/// does not contain the delivery commit. The close gate must honor that
/// receipt rather than treating the moved ref as an unprovable delivery.
#[test]
fn recorded_delivery_survives_worker_ref_advanced_to_supervisor_merge_gh_846() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("delivered.rs"), "// recorded delivery\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): recorded delivery"],
    );
    let delivery = rev_parse_local(p, "HEAD");

    // The supervisor merges the worker delivery into the target. The
    // worker's task receipt still names the non-merge content commit.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge recorded worker delivery",
        ],
    );
    let supervisor_merge = rev_parse_local(p, "HEAD");
    assert!(git_commit_is_ancestor(p, &delivery, "main"));

    // Reproduce the mutable worker ref moving to the supervisor's merge
    // tip. `update-ref` is used while `main` is checked out, avoiding a
    // worktree checkout that would alter the fixture's target branch.
    git(
        p,
        &["update-ref", "refs/heads/factory/worker", &supervisor_merge],
    );
    assert_eq!(rev_parse_local(p, "factory/worker"), supervisor_merge);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery.clone());
    let req = TaskCloseRequest {
        no_delivery: None,
        commit_receipt: Some(delivery.clone()),
        ..base_req(&task.id)
    };
    let window = window_at(0, "recorded delivery receipt");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: req.commit_receipt.as_deref(),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "a recorded delivery receipt must survive a worker ref move to the supervisor merge, got {out:?}"
    );
}

/// GH #873: after the supervisor merges the parked factory tip, the lane
/// ref may be fast-forwarded to that merge commit before the worker retries
/// close. The parked anchor remains the task's content boundary even when
/// the live ref is a merge whose first-parent effect is empty.
#[test]
fn parked_delivery_survives_lane_fast_forward_to_supervisor_merge_without_receipt_gh_873() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    for (name, body) in [
        ("first.rs", "// first delivery\n"),
        ("second.rs", "// second delivery\n"),
        ("third.rs", "// third delivery\n"),
    ] {
        std::fs::write(p.join(name), body).unwrap();
        git(p, &["add", name]);
        git(
            p,
            &["commit", "-q", "-m", &format!("feat(cas-test1): {name}")],
        );
    }
    let parked_anchor = rev_parse_local(p, "factory/worker");

    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge parked worker delivery",
        ],
    );
    let supervisor_merge = rev_parse_local(p, "main");
    git(
        p,
        &[
            "update-ref",
            "refs/heads/factory/worker",
            &supervisor_merge,
        ],
    );

    assert!(git_commit_is_ancestor(p, &parked_anchor, "main"));
    assert!(git_commit_parent_count(p, &supervisor_merge) >= 2);
    assert_eq!(rev_parse_local(p, "factory/worker"), supervisor_merge);

    let mut advanced = worker_task("worker");
    advanced.status = TaskStatus::AwaitingMerge;
    advanced.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut advanced,
            &supervisor_merge,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_none(),
        "a supervisor merge carrying the parked anchor must not become a new delivery boundary"
    );
    assert_eq!(
        advanced.deliverables.factory_branch_anchor.as_deref(),
        Some(parked_anchor.as_str())
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor.clone());
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "a parked delivery must close from its recorded content commit even when the lane ref is a supervisor merge"
    );

    let req = TaskCloseRequest {
        no_delivery: None,
        commit_receipt: Some(parked_anchor.clone()),
        ..base_req(&task.id)
    };
    let window = window_at(0, "recorded delivery receipt");
    let out = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: req.commit_receipt.as_deref(),
            window: Some(&window),
        },
    );
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "an original content commit receipt must be accepted when it is an ancestor of the merged target, got {out:?}"
    );

    // cas-189f: content proof can be Unknown for a real target-reachable
    // delivery (here B has no first-parent effect). Its supervisor merge
    // is still a container and must not replace the content boundary B.
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["commit", "-q", "--allow-empty", "-m", "feat(cas-test1): empty delivery boundary"]);
    let unknown_anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge unknown-content delivery"]);
    let supervisor_merge = rev_parse_local(p, "main");
    assert!(matches!(
        delivery_content_presence_on_target(p, &unknown_anchor, "main"),
        DeliveryContentPresence::Unknown { .. }
    ));
    let mut advanced = worker_task("worker");
    advanced.status = TaskStatus::AwaitingMerge;
    advanced.deliverables.factory_branch_anchor = Some(unknown_anchor.clone());
    assert!(CasCore::apply_awaiting_merge_anchor_advance(
        &mut advanced, &supervisor_merge, chrono::Utc::now(), Some(p), Some("main"),
    ).is_none(), "a target-reachable merge must retain B even when content proof is Unknown");
    assert_eq!(advanced.deliverables.factory_branch_anchor.as_deref(), Some(unknown_anchor.as_str()));
}

#[test]
fn merged_parked_anchor_does_not_follow_reused_factory_branch() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");
    std::fs::write(p.join("a.rs"), "// task A\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "task A"]);
    let anchor_a = rev_parse_local(p, "factory/worker");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "--hard", &base]);
    std::fs::write(p.join("b.rs"), "// unrelated task B\n").unwrap();
    git(p, &["add", "b.rs"]);
    git(p, &["commit", "-q", "-m", "task B"]);
    let tip_b = rev_parse_local(p, "factory/worker");
    assert!(!git_commit_is_ancestor(p, &anchor_a, &tip_b));

    let mut task_a = worker_task("worker");
    task_a.status = TaskStatus::AwaitingMerge;
    task_a.deliverables.factory_branch_anchor = Some(anchor_a.clone());
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut task_a,
            &tip_b,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_none(),
        "merged task A must not absorb task B's branch tip"
    );
    assert_eq!(
        task_a.deliverables.factory_branch_anchor.as_deref(),
        Some(anchor_a.as_str())
    );
}

#[test]
fn unmerged_parked_task_can_advance_its_own_branch_tip() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("first.rs"), "// first delivery\n").unwrap();
    git(p, &["add", "first.rs"]);
    git(p, &["commit", "-q", "-m", "first delivery"]);
    let first = rev_parse_local(p, "factory/worker");
    std::fs::write(p.join("second.rs"), "// continuation\n").unwrap();
    git(p, &["add", "second.rs"]);
    git(p, &["commit", "-q", "-m", "same-task continuation"]);
    let second = rev_parse_local(p, "factory/worker");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(first);
    assert!(
        CasCore::apply_awaiting_merge_anchor_advance(
            &mut task,
            &second,
            chrono::Utc::now(),
            Some(p),
            Some("main"),
        )
        .is_some(),
        "a task must still be able to update its delivery before merge"
    );
    assert_eq!(task.deliverables.factory_branch_anchor, Some(second));
}

/// cas-ba4a: only this task's own continuation may replace its parked
/// anchor — never a commit naming another task, one made after a sibling
/// task's lease began, or a force-pushed lane that drops the anchor.
#[test]
fn parked_anchor_advance_requires_this_tasks_own_continuation_cas_ba4a() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let base = rev_parse_local(p, "main");
    let parked = commit_local(p, "a.rs", "task A delivery");
    let continuation = commit_local(p, "a2.rs", "fix(cas-a0a0): review follow-up");
    assert!(parked_anchor_advance_is_attributable(
        p,
        &parked,
        &continuation,
        "cas-a0a0",
        None
    ));
    assert!(
        !parked_anchor_advance_is_attributable(p, &parked, &parked, "cas-a0a0", None),
        "the same tip is not an advance"
    );
    assert!(
        !parked_anchor_advance_is_attributable(
            p,
            &parked,
            &continuation,
            "cas-a0a0",
            Some(chrono::Utc::now().timestamp())
        ),
        "a commit made after a sibling task's lease began is that task's"
    );

    let foreign = commit_local(p, "b.rs", "feat(cas-b0b0): next task");
    assert!(!parked_anchor_advance_is_attributable(
        p, &parked, &foreign, "cas-a0a0", None
    ));

    git(p, &["reset", "-q", "--hard", &base]);
    let forced = commit_local(p, "c.rs", "untagged work");
    assert!(
        !parked_anchor_advance_is_attributable(p, &parked, &forced, "cas-a0a0", None),
        "a force-pushed lane no longer carries the parked delivery"
    );
}





/// cas-43d2: a worker that merges its target between RED and GREEN keeps
/// its plain-lane lineage; the target's commits are not its subjects.
#[test]
fn target_merge_between_red_and_green_keeps_own_lane_lineage_cas_43d2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let red = commit_local(p, "a.rs", "test(cas-a0a0): red");
    git(p, &["checkout", "-q", "main"]);
    commit_local(p, "m.rs", "unrelated target work");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "-m", "Merge main into factory/worker", "main"]);
    let green = commit_local(p, "b.rs", "fix(cas-a0a0): green");
    let mut task = worker_task("worker");
    task.id = "cas-a0a0".to_string();
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![task.clone()]);
    assert!(core.tip_is_own_task_lineage(
        &store, &task, p, Some("factory/worker"), &red, Some(&green),
    ));
}


/// cas-43d2: a parked push delivery never advances to a commit origin
/// lacks; once that commit is pushed, the same advance succeeds.
#[test]
fn parked_anchor_never_advances_to_an_unpushed_commit_cas_43d2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    let parked_at = commit_local(p, "a.rs", "task A delivery");
    git(p, &["push", "-q", "origin", "main", "factory/worker"]);
    let mut parked = worker_task("worker");
    parked.id = "cas-a0a0".to_string();
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.factory_branch_anchor = Some(parked_at.clone());
    let own = commit_local(p, "a2.rs", "fix(cas-a0a0): review follow-up");
    let temp = tempfile::tempdir().unwrap();
    let core = CasCore::with_daemon(temp.path().join(".cas"), None, None);
    let store = crate::store::mock::MockTaskStore::with_tasks(vec![parked.clone()]);
    let anchor = |store: &crate::store::mock::MockTaskStore| {
        use cas_store::TaskStore;
        store.get(&parked.id).unwrap().deliverables.factory_branch_anchor
    };
    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&own)).unwrap();
    assert_eq!(anchor(&store), Some(parked_at), "an unpushed commit is not the delivery");
    git(p, &["push", "-q", "origin", "factory/worker"]);
    // cas-16e1: the lane's own origin branch answers before any scan of
    // every remote ref.
    let trace = temp.path().join("git-trace.log");
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    env.set("GIT_TRACE", &trace);
    core.advance_awaiting_merge_anchor(&store, &parked, p, "main", Some(&own)).unwrap();
    drop(env);
    assert_eq!(anchor(&store), Some(own), "the pushed continuation advances it");
    let scans = std::fs::read_to_string(&trace).unwrap_or_default().lines()
        .filter(|line| line.contains("for-each-ref") && line.contains("refs/remotes/origin")).count();
    assert_eq!(scans, 0);
}

#[test]
fn parked_delivery_head_uses_the_branch_even_with_a_missing_anchor() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let parked_at = commit_local(p, "a.rs", "task delivery");
    let tip = commit_local(p, "b.rs", "continued delivery");
    let mut task = worker_task("worker");
    task.deliverables.factory_branch_anchor = Some(parked_at);
    assert_eq!(parked_delivery_head(p, &task), Ok(None));
    task.status = TaskStatus::AwaitingMerge;
    assert_eq!(parked_delivery_head(p, &task), Ok(Some(tip.clone())));
    task.deliverables.factory_branch_anchor = Some("d".repeat(40));
    assert_eq!(parked_delivery_head(p, &task), Ok(Some(tip)));
}

/// GH #819: the worker syncs the current target into its factory branch
/// before `worktree_merge`, leaving a merge tip with no first-parent tree
/// effect. The task's earlier first-parent content commits are the
/// delivery proof; the sync merge itself is not.
#[test]
fn merge_tip_uses_task_content_commits_for_delivery_proof_cas_f7c8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(p.join("first.rs"), "// first task change\n").unwrap();
    git(p, &["add", "first.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat(cas-test1): first delivery"],
    );
    std::fs::write(p.join("second.rs"), "// second task change\n").unwrap();
    git(p, &["add", "second.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-test1): second delivery"],
    );

    // Advance main independently, then reproduce the worker's sync
    // commit with the same tree content. The following merge is real
    // history but has an empty first-parent tree effect.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance integration target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("target.rs"), "// current target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "sync integration target"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "sync current integration target",
        ],
    );
    let merge_tip = rev_parse_local(p, "HEAD");
    assert!(
        git_command(
            p,
            &["diff", "--quiet", &format!("{merge_tip}^1"), &merge_tip],
        )
        .status()
        .expect("git diff")
        .success(),
        "precondition: the target-sync merge tip has no first-parent tree effect"
    );

    // Mirrors worktree_merge: the target branch now contains the worker
    // merge tip, but its first-parent tree effect remains empty.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge worker delivery",
        ],
    );
    assert!(git_commit_is_ancestor(p, &merge_tip, "main"));
    assert!(matches!(delivery_content_presence_on_target(p, &merge_tip, "main"), DeliveryContentPresence::Unknown { .. }));

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "a target-sync merge tip must be proven from task content commits"
    );
}

#[test]
fn reverted_executable_bit_is_dropped_cas_afbc_improvements() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["config", "core.filemode", "false"]);
    git(p, &["checkout", "-q", "main"]);
    let path = "release.sh";
    std::fs::write(p.join(path), "echo release\n").unwrap();
    git(p, &["add", path]);
    git(p, &["update-index", "--chmod=-x", path]);
    git(p, &["commit", "-qm", "seed release script"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "--ff-only", "main"]);
    git(p, &["update-index", "--chmod=+x", path]);
    git(p, &["commit", "-qm", "cas-test1: make release executable"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "merge executable delivery"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Present { paths: vec![path.into()] });
    for changed_text in [false, true] {
        if changed_text {
            std::fs::write(p.join(path), "echo later release\n").unwrap();
            git(p, &["add", path]);
        }
        git(p, &["update-index", "--chmod=-x", path]);
        git(p, &["commit", "-qm", "revert executable mode"]);
        assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
            DeliveryContentPresence::Dropped { paths: vec![path.into()] });
        git(p, &["update-index", "--chmod=+x", path]);
        git(p, &["commit", "-qm", "restore executable mode"]);
        assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
            DeliveryContentPresence::Present { paths: vec![path.into()] });
    }
    git(p, &["checkout", "-qb", "factory/added"]);
    let added_base = head_sha(p);
    let added = "added.sh";
    std::fs::write(p.join(added), "echo added\n").unwrap();
    git(p, &["add", added]);
    git(p, &["update-index", "--chmod=-x", added]);
    git(p, &["commit", "-qm", "add a non-executable script"]);
    let added_delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/added", "-m", "merge added script"]);
    git(p, &["update-index", "--chmod=+x", added]);
    git(p, &["commit", "-qm", "make the added script executable on main"]);
    assert_eq!(delivery_content_presence_on_target(p, &added_delivery, "main"),
        DeliveryContentPresence::Present { paths: vec![added.into()] });
    assert!(crate::delivery_identity::effect_stands(p, &added_base, &added_delivery, "main", added).unwrap());
    git(p, &["update-index", "--chmod=-x", added]);
    git(p, &["commit", "-qm", "seed non-executable rename script"]);
    let rename_base = head_sha(p);
    git(p, &["checkout", "-qb", "factory/renamed"]);
    std::fs::write(p.join(added), "echo added\necho delivered\n").unwrap();
    git(p, &["add", added]);
    git(p, &["update-index", "--chmod=+x", added]);
    git(p, &["commit", "-qm", "cas-test1: change script text and executable mode"]);
    let renamed_delivery = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/renamed", "-m", "merge rename delivery"]);
    let renamed = "renamed.sh";
    git(p, &["mv", added, renamed]);
    git(p, &["update-index", "--chmod=-x", renamed]);
    git(p, &["commit", "-qm", "rename script and drop executable mode"]);
    for shared in [false, true] {
        delivery_evolution::forget_walks();
        if shared {
            delivery_evolution::prewalk_line_content_presence(p, "main", &[delivery_evolution::LineRequest {
                parent: rename_base.clone(), delivery: renamed_delivery.clone(), path: added.into(),
            }]);
        }
        assert_eq!(delivery_content_presence_on_target(p, &renamed_delivery, "main"),
            DeliveryContentPresence::Dropped { paths: vec![added.into()] });
        // The ordinary-anchor fallback re-walks dropped paths and must not
        // turn a reverted mode into Superseded by line ownership alone.
        assert_eq!(
            task_attribution::ordinary_anchor_content_presence(p, "main", &renamed_delivery, &TaskCommitIdentity::default()),
            DeliveryContentPresence::Dropped { paths: vec![added.into()] });
    }
    assert!(!crate::delivery_identity::mode_effect_stands(
        p, &rename_base, &renamed_delivery, "main", added, added,
    ).unwrap());
    git(p, &["update-index", "--chmod=+x", renamed]);
    git(p, &["commit", "-qm", "restore renamed script executable mode"]);
    for shared in [false, true] {
        delivery_evolution::forget_walks();
        if shared {
            delivery_evolution::prewalk_line_content_presence(p, "main", &[delivery_evolution::LineRequest {
                parent: rename_base.clone(), delivery: renamed_delivery.clone(), path: added.into(),
            }]);
        }
        assert_eq!(delivery_content_presence_on_target(p, &renamed_delivery, "main"),
            DeliveryContentPresence::Present { paths: vec![added.into()] });
    }
}

/// GH #895: GitHub updates a worker branch by merging the target into it,
/// then the target accepts the PR and an unrelated commit. The receipt
/// names the worker's last content commit, not the target-sync merge tip.
#[test]
fn receipt_survives_target_sync_merge_and_later_unrelated_target_commit_gh895() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let upload = "apps/frontend/app/src/composables/useUpload.ts";
    std::fs::create_dir_all(p.join("apps/frontend/app/src/composables")).unwrap();
    std::fs::write(p.join(upload), "export const upload = 1;\n").unwrap();
    git(p, &["add", upload]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): add upload"]);
    std::fs::write(p.join(upload), "export const upload = 2;\n").unwrap();
    git(p, &["add", upload]);
    git(p, &["commit", "-q", "-m", "fix(cas-test1): finish upload"]);
    let receipt = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("en.json"), "{}\n").unwrap();
    git(p, &["add", "en.json"]);
    git(p, &["commit", "-q", "-m", "advance target for CI"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "update worker branch"]);
    let merge_tip = rev_parse_local(p, "HEAD");
    assert!(
        git_command(p, &["diff", "--quiet", &format!("{merge_tip}^1"), &merge_tip, "--", upload])
            .status()
            .unwrap()
            .success(),
        "target-sync merge must not itself change the delivery path"
    );

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "accept delivery"]);
    std::fs::write(p.join("en.json"), "{\"later\":true}\n").unwrap();
    git(p, &["add", "en.json"]);
    git(p, &["commit", "-q", "-m", "unrelated locale edit"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip.clone());
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(receipt.clone());
    let window = window_at(0, "GH #895 receipt regression");
    assert!(validate_task_commit_receipt(p, &receipt, "main", &window).is_ok());
    assert_eq!(
        delivery_content_anchor_at_close(p, &merge_tip, "factory/worker", "main", Some(&receipt)),
        receipt
    );
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: Some(&receipt),
                window: Some(&window),
            },
        ),
        MergeStateGateOutcome::Proceed
    ));
}
