use super::*;

fn advance_recorded_epic(
    repo: &std::path::Path,
    id: &str,
    branch: &str,
    integration: &str,
) -> Option<String> {
    advance_clean_epic_after_child_integration(
        repo,
        id,
        branch,
        integration,
        Some(&cas_types::EpicBranchOrigin {
            branch: branch.into(),
            host: "fixture".into(),
            device_id: None,
        }),
    )
}

#[test]
fn child_integration_advances_clean_epic_locally_and_on_origin() {
    let bare = tempfile::tempdir().unwrap();
    git_command(bare.path(), &["init", "-q", "--bare"])
        .status()
        .expect("init bare");
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/clean"]);
    let original_epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "-u", "origin", "main"]);
    git(p, &["push", "-q", "-u", "origin", "epic/clean"]);
    commit_file_at(p, "landed.rs", "// landed\n", "2026-08-15T02:00:00Z");
    let integration_tip = head_sha(p);
    git(p, &["push", "-q", "origin", "main"]);

    let note = advance_recorded_epic(p, "cas-epic", "epic/clean", "main")
        .expect("a behind epic must produce an advancement audit note");
    assert!(note.contains("ADVANCED"), "{note}");
    assert_eq!(
        resolve_branch_sha(p, "epic/clean"),
        Some(integration_tip.clone())
    );
    assert_eq!(
        resolve_branch_sha(p, "origin/epic/clean"),
        Some(integration_tip),
        "the shared epic ref, not merely the local branch, must advance"
    );
    assert_ne!(
        original_epic_tip,
        resolve_branch_sha(p, "epic/clean").unwrap()
    );

    git(p, &["push", "-q", "origin", "--delete", "epic/clean"]);
    git(p, &["fetch", "-q", "--prune", "origin"]);
    let retained_tip = resolve_branch_sha(p, "epic/clean");
    commit_file_at(p, "later.rs", "// later\n", "2026-08-15T02:01:00Z");
    git(p, &["push", "-q", "origin", "main"]);
    let note = advance_recorded_epic(p, "cas-epic", "epic/clean", "main").unwrap();
    assert!(note.contains("REFUSED"), "{note}");
    assert_eq!(resolve_branch_sha(p, "epic/clean"), retained_tip);
    let observed = git_command(
        p,
        &["ls-remote", "--heads", "origin", "refs/heads/epic/clean"],
    )
    .output()
    .unwrap();
    assert!(observed.status.success());
    assert!(
        observed.stdout.is_empty(),
        "close must never resurrect a deleted lane"
    );
}

#[test]
fn child_integration_refuses_divergent_epic_without_overwrite() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/diverged"]);
    commit_file_at(
        p,
        "epic-only.rs",
        "// preserve this\n",
        "2026-08-15T02:00:00Z",
    );
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    commit_file_at(
        p,
        "main-only.rs",
        "// landed elsewhere\n",
        "2026-08-15T02:01:00Z",
    );

    let note =
        advance_recorded_epic(p, "cas-epic", "epic/diverged", "main")
            .expect("divergence must be reported rather than silently skipped");
    assert!(
        note.contains("REFUSED") && note.contains("not auto-merge"),
        "{note}"
    );
    assert_eq!(
        resolve_branch_sha(p, "epic/diverged"),
        Some(epic_tip),
        "the close-side maintenance path must never overwrite epic-only work"
    );
}

#[test]
fn remote_advance_failure_is_reported_without_turning_into_a_close_error() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/offline"]);
    let epic_tip = head_sha(p);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "remote",
            "add",
            "origin",
            "/definitely/missing/cas-87e7-origin.git",
        ],
    );
    commit_file_at(p, "landed.rs", "// landed\n", "2026-08-15T02:00:00Z");

    let note =
        advance_recorded_epic(p, "cas-epic", "epic/offline", "main")
            .expect("remote failure must return an audit note, not an error");
    assert!(
        note.contains("FAILED_REMOTE") && note.contains("Child close remains valid"),
        "{note}"
    );
    assert_eq!(
        resolve_branch_sha(p, "epic/offline"),
        Some(epic_tip),
        "a failed remote push must not advance only the local ref and create split truth"
    );
}

#[test]
fn concurrent_child_advance_is_recognized_only_when_remote_contains_target() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = git_command(bare.path(), &["init", "-q", "--bare"])
        .status()
        .expect("init bare");
    assert!(bare_status.success());
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["checkout", "-q", "-b", "epic/concurrent"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "-u", "origin", "main"]);
    git(p, &["push", "-q", "-u", "origin", "epic/concurrent"]);
    commit_file_at(p, "first.rs", "// first child\n", "2026-08-15T02:00:00Z");
    let first_tip = head_sha(p);
    // Simulate another child winning the remote update between this
    // closer's initial read and its non-force push rejection.
    git(
        p,
        &["push", "-q", "origin", "main:refs/heads/epic/concurrent"],
    );
    git(p, &["fetch", "-q", "origin", "epic/concurrent"]);
    assert_eq!(
        remote_epic_contains_integration(p, "epic/concurrent", &first_tip),
        resolve_branch_sha(p, "origin/epic/concurrent"),
        "the losing closer may converge only when the remote contains its integration target"
    );
    commit_file_at(
        p,
        "second.rs",
        "// later integration\n",
        "2026-08-15T02:01:00Z",
    );
    let later_tip = head_sha(p);
    assert!(
        remote_epic_contains_integration(p, "epic/concurrent", &later_tip).is_none(),
        "a remote advance that does not contain this closer's target is not a successful race"
    );
}

fn epic_task(assignee: Option<&str>) -> Task {
    Task {
        id: "cas-epic".to_string(),
        title: "the epic".to_string(),
        status: TaskStatus::InProgress,
        task_type: TaskType::Epic,
        assignee: assignee.map(str::to_string),
        ..Default::default()
    }
}

/// GH #1022: a parked anchor that already landed must not clear the gate
/// for a close whose receipt names a newer, unmerged commit. The close is
/// told to reopen the cycle with request_changes; a receipt on the target
/// still proceeds.
#[test]
fn landed_anchor_does_not_clear_a_newer_unmerged_receipt_gh1022() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let sha = |rev: &str| {
        let out = crate::bounded_process::Command::new("git")
            .arg("-C")
            .arg(p)
            .args(["rev-parse", rev])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    std::fs::write(p.join("delivered.rs"), "// delivered\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): deliver"]);
    let anchor = sha("HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "merge lane",
        ],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("follow_up.rs"), "// follow-up\n").unwrap();
    git(p, &["add", "follow_up.rs"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "feat(cas-test1): follow-up after merge",
        ],
    );
    let newer = sha("HEAD");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(newer.clone());
    match run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&newer),
            window: None,
        },
    ) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(crate::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
            assert!(message.contains(&newer), "{message}");
        }
        other => panic!("expected MERGE REQUIRED for the unmerged receipt, got {other:?}"),
    }

    req.commit_receipt = Some(anchor.clone());
    assert!(
        !matches!(
            run_factory_branch_merge_gate_with_attribution(
                &task,
                &req,
                "main",
                p,
                TaskCommitAttribution {
                    receipt: Some(&anchor),
                    window: None,
                },
            ),
            MergeStateGateOutcome::Reject(ref message) if message.contains("request_changes id=cas-test1")
        ),
        "a receipt already on the target must not take the landed-anchor rejection"
    );
}

// --- The 6 named tests (per cas-95ce design / acceptance criteria) ----

#[test]
fn worker_task_close_rejects_when_factory_branch_unmerged() {
    // Worker committed two new files on factory/worker{a,b}!e that never
    // landed on main. The gate must reject with stranded count + remediation.
    let dir = init_factory_repo("worker{a,b}!e");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);
    std::fs::write(dir.path().join("b.rs"), "// b\n").unwrap();
    git(dir.path(), &["add", "b.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: b"]);
    let target_tip = rev_parse_local(dir.path(), "main");
    let unreachable_tip = rev_parse_local(dir.path(), "factory/worker{a,b}!e");

    let task = worker_task("worker{a,b}!e");
    let req = base_req(&task.id);
    let mut env =
        TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_WORKER_CLI", Some("claude"))]);

    for (harness, coord) in [
        ("claude", "mcp__cas__coordination"),
        ("codex", "mcp__cs__coordination"),
        ("grok", "cas__coordination"),
        ("opencode", "cas_coordination"),
    ] {
        env.set("CAS_FACTORY_WORKER_CLI", harness);
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());

        match out {
            MergeStateGateOutcome::Reject(msg) => {
                assert!(msg.lines().any(crate::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
                // pin: the live close gate quotes the worker delivery ref.
                assert!(msg.contains("git push origin 'factory/worker{a,b}!e'"), "{msg}");
                let prefix = coord.strip_suffix("coordination").unwrap();
                assert!(msg.contains(&format!("{prefix}task action=close")), "{msg}");
                assert!(
                    msg.contains("mcp__cs__task action=request_changes"),
                    "{msg}"
                );
                assert!(
                    msg.contains("factory/worker{a,b}!e"),
                    "missing factory branch name: {msg}"
                );
                assert!(msg.contains("main"), "missing parent branch name: {msg}");
                assert!(
                    msg.contains("2 commit"),
                    "expected stranded count of 2 in message (anchored to 'commit' \
                         to avoid weak digit-anywhere match): {msg}"
                );
                assert!(
                    msg.contains(&format!(
                        "Close-gate receipt: targets=main@{target_tip},origin/main@absent"
                    )) && msg.contains(&unreachable_tip)
                        && msg.contains("origin_fetch_attempted=true"),
                    "rejection must name the exact checked ref tips, an unreachable commit, \
                         and whether a fetch was attempted: {msg}"
                );
                assert!(
                    msg.contains("supervisor_override=true"),
                    "remediation must call out bypass-immunity: {msg}"
                );
                assert!(
                    msg.contains("Open a PR targeting main"),
                    "plain (non-epic) parent branch must keep the PR-based \
                         remediation unchanged: {msg}"
                );
                assert!(
                    msg.contains("task action=request_changes") && msg.contains("reason="),
                    "declined-review remediation must name the supervisor verdict path: {msg}"
                );
                assert!(
                    msg.contains("negative_result=true")
                        && msg.contains("negative_result_artifact_path")
                        && msg.contains("negative_result_reference"),
                    "remediation must name the measured-negative-result receipt path: {msg}"
                );
                assert!(
                    msg.contains(&format!("`{coord} action=inbox_poll`"))
                        && msg.contains("`No unread messages`")
                        && !msg.contains("at most 10 rows")
                        && !msg.contains("at-most-once"),
                    "{harness} remediation must use its harness-resolved inbox API and \
                         require drain-until-empty polling, without polling internals \
                         (cas-90e8): {msg}"
                );
                let poll = msg.find("action=inbox_poll").expect("poll step");
                let push = msg.find("Push factory/worker{a,b}!e").expect("push step");
                let pr = msg.find("Open a PR targeting main").expect("PR step");
                assert!(
                    poll < push && poll < pr,
                    "polling must precede push/escalation steps for {harness}: {msg}"
                );
            }
            other => panic!("expected Reject for stranded factory branch, got {other:?}"),
        }
    }
}

#[test]
fn plain_git_merge_on_origin_is_a_proof_correction_observation_cas_d1ee() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    commit_file_at(
        repo,
        "delivered.rs",
        "// delivered\n",
        "2026-08-04T12:00:00Z",
    );
    let anchor = head_sha(repo);
    // Exactly the production topology: local main is stale, but the
    // remote-tracking target contains the plain supervisor merge.
    git(repo, &["update-ref", "refs/remotes/origin/main", &anchor]);
    assert!(!git_commit_is_ancestor(repo, &anchor, "main"));
    assert_eq!(
        observed_merged_delivery_tip(repo, &anchor, "main"),
        Some(anchor.clone())
    );
    assert_eq!(observed_merged_delivery_tip(repo, &anchor, "missing"), None);
    assert_eq!(observed_merged_delivery_tip(repo, "--help", "main"), None);

    let root = tempfile::tempdir().unwrap();
    let store = cas_store::SqliteTaskStore::open(root.path()).unwrap();
    cas_store::TaskStore::init(&store).unwrap();
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });
    cas_store::TaskStore::add(&store, &task).unwrap();
    let expected = task.updated_at;
    task.proof_targets.push("delivery".into());
    task.status = TaskStatus::Open;
    task.updated_at = chrono::Utc::now();
    let error = cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &task,
        expected,
        "supervisor",
        "widen proof",
    )
    .unwrap_err()
    .to_string();

    let merged = observed_merged_delivery_tip(repo, &anchor, "main").unwrap();
    cas_store::record_observed_delivery_merge(
        root.path(),
        &task.id,
        "commit:old",
        "main",
        &"0".repeat(40),
        &merged,
        "supervisor",
    )
    .unwrap();
    assert!(
        cas_store::correct_parked_delivery_proof_targets(
            root.path(),
            &task,
            expected,
            "supervisor",
            "widen proof"
        )
        .is_err(),
        "an observation for another delivery cannot authorize this cycle"
    );
    cas_store::record_observed_delivery_merge(
        root.path(),
        &task.id,
        &format!("commit:{anchor}"),
        "main",
        &anchor,
        &merged,
        "supervisor",
    )
    .unwrap();
    cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &task,
        expected,
        "supervisor",
        "widen proof",
    )
    .unwrap();
    assert_eq!(
        cas_store::TaskStore::get(&store, &task.id).unwrap().status,
        TaskStatus::Open
    );
    // Reporting the blocker must leave the administrative recovery exit
    // usable, rather than creating another status-dependent dead end.
    let mut blocked = cas_store::TaskStore::get(&store, &task.id).unwrap();
    blocked.status = TaskStatus::Blocked;
    blocked.updated_at = chrono::Utc::now();
    // Ordinary updates own their timestamp; the caller's timestamp is
    // not the persisted optimistic-lock token used by proof correction.
    let expected = cas_store::TaskStore::update(&store, &blocked).unwrap();
    blocked.status = TaskStatus::Open;
    blocked.updated_at = chrono::Utc::now();
    blocked.proof_targets.push("wider coverage".into());
    let error = cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &blocked,
        expected - chrono::Duration::seconds(1),
        "supervisor",
        "repair after blocker report",
    )
    .unwrap_err()
    .to_string();

    assert_eq!(
        cas_store::TaskStore::get(&store, &task.id).unwrap().status,
        TaskStatus::Blocked
    );
    cas_store::correct_parked_delivery_proof_targets(
        root.path(),
        &blocked,
        expected,
        "supervisor",
        "repair after blocker report",
    )
    .unwrap();
    assert_eq!(
        cas_store::TaskStore::get(&store, &task.id).unwrap().status,
        TaskStatus::Open
    );
}

#[test]
fn matching_epic_assembly_proves_supervisor_close_without_worker_receipt_cas_d1ee() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    let old = head_sha(repo);
    commit_file_at(repo, "delivery.rs", "// delivery\n", "2026-08-04T12:00:00Z");
    let delivery = head_sha(repo);
    let task = worker_task("worker");
    let notes = format!(
        "ASSEMBLY_PROOF: head={delivery} result=PASS command=cargo nextest run --workspace log=assembly.log"
    );
    let covered = matching_assembly_proof(&notes, repo, Some(&delivery));
    assert!(covered.is_some());
    let proofs = if covered.is_some() {
        BuildProofs::DeferredToAssembly
    } else {
        BuildProofs::Required
    };
    let mut task = task;
    task.risk = vec![TaskRisk::Concurrency];
    validate_risk_close_proofs_with_base_and_target_and_cache(
        &task,
        &["cas-cli/src/retrieval_eval.rs".into()],
        repo,
        repo,
        Some(&old),
        Some(&delivery),
        proofs,
        "macOS",
        &mut ScopedProofTargetCache::default(),
    )
    .unwrap();
    assert!(
        matching_assembly_proof(
            &format!("ASSEMBLY_PROOF: head={old} result=PASS"),
            repo,
            Some(&delivery)
        )
        .is_none()
    );
    assert!(
        matching_assembly_proof(
            &format!("{notes}\nASSEMBLY_PROOF: head={delivery} result=FAIL"),
            repo,
            Some(&delivery)
        )
        .is_none()
    );
    assert!(
        matching_assembly_proof("ASSEMBLY_PROOF: result=PASS", repo, Some(&delivery)).is_none()
    );
}

#[test]
fn supervisor_override_uses_merged_anchor_after_worker_branch_moves_cas_46c2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "delivered.rs", "// delivered\n", "2026-08-04T12:00:00Z");
    let anchor = head_sha(p);
    assert!(!supervisor_merged_anchor_close(true, Some(&anchor), p, "main"));
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", &anchor, "-m", "merge exact SHA"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["checkout", "-q", "-b", "factory/worker-cas-next"]);
    assert!(supervisor_merged_anchor_close(true, Some(&anchor), p, "main"));
    assert!(!supervisor_merged_anchor_close(false, Some(&anchor), p, "main"));
    assert!(!supervisor_merged_anchor_close(true, None, p, "main"));
    commit_file_at(p, "next.rs", "// unrelated next task\n", "2026-08-04T12:02:00Z");
    let next_head = head_sha(p);
    assert_eq!(close_delivered_tip(p, None, Some(&anchor)), Some(anchor.clone()));
    assert_ne!(close_delivered_tip(p, None, Some(&anchor)), Some(next_head.clone()));
    let assembly_head = rev_parse_local(p, "main");
    let assembly_note = format!("ASSEMBLY_PROOF: head={assembly_head} result=PASS");
    let line = assembly_proof_line(&assembly_note).unwrap();
    let tested_head = scoped_proof_receipt_field(&line, "head=").unwrap();
    let delivered = close_delivered_tip(p, None, Some(&anchor)).unwrap();
    assert!(git_commit_is_ancestor(p, &delivered, &tested_head));
    assert!(!git_commit_is_ancestor(p, &next_head, &tested_head));
    assert!(commit_is_merged_into_parent(p, &anchor, "main"));
}

/// cas-dc1b (M03): PreToolUse denies `git push origin` for local_merge
/// delivery, so MERGE REQUIRED must not tell such a worker to push or
/// open a PR; it asks the supervisor for the local merge instead. Both
/// the trunk-parent and epic-parent remediations are covered.
#[test]
fn local_merge_merge_required_remediation_never_suggests_a_push() {
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);
    git(dir.path(), &["branch", "epic/local-lane", "main"]);

    let mut task = worker_task("worker");
    task.delivery_mode = cas_types::DeliveryMode::LocalMerge;
    let req = base_req(&task.id);
    let _env = TestEnvGuard::with_optional_vars(&[
        ("CAS_FACTORY_WORKER_CLI", Some("claude")),
        ("CAS_FACTORY_SUPERVISOR_CLI", Some("claude")),
    ]);

    for parent in ["main", "epic/local-lane"] {
        match run_factory_branch_merge_gate(&task, &req, parent, dir.path()) {
            MergeStateGateOutcome::Reject(msg) => {
                assert!(msg.lines().any(crate::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parent}: {msg}");
                assert!(
                    !msg.contains("If this gate has now refused you twice"),
                    "routine merge handoff must not suggest a premise stop: {msg}"
                );
                assert!(!msg.contains("git push origin"), "{parent}: {msg}");
                assert!(!msg.contains("Open a PR targeting"), "{parent}: {msg}");
                assert!(msg.contains("merge_request=true"), "{parent}: {msg}");
                assert!(
                    msg.contains(&format!("task action=close id={}`", task.id)),
                    "{parent}: retry must be a complete command: {msg}"
                );
            }
            other => panic!("{parent}: expected Reject, got {other:?}"),
        }
    }
}

#[test]
fn worker_task_close_on_local_epic_branch_points_at_supervisor_merge_not_pr() {
    // cas-c631: when the parent branch is a local-only `epic/<slug>`
    // branch (the supervisor's EPIC workflow convention — never pushed
    // to origin), the remediation must NOT tell the worker to open a PR
    // against it (that `gh pr create --base epic/<slug>` call fails with
    // no matching origin ref — the exact recurring friction this task
    // fixes). It must instead hand the worker a push + supervisor-merge
    // handoff.
    let parent = "epic/epic-triage-fix-the-docs-requests-bug-backlog-veri-cas-fff9";
    let dir = init_factory_repo_with_parent("worker", parent);
    std::fs::write(dir.path().join("a.rs"), "// a\n").unwrap();
    git(dir.path(), &["add", "a.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: a"]);
    let expected_tip = resolve_branch_sha(dir.path(), "factory/worker")
        .expect("factory branch tip should resolve");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let mut env =
        TestEnvGuard::with_optional_vars(&[("CAS_FACTORY_WORKER_CLI", Some("claude"))]);

    for (harness, coord) in [
        ("claude", "mcp__cas__coordination"),
        ("codex", "mcp__cs__coordination"),
        ("grok", "cas__coordination"),
        ("opencode", "cas_coordination"),
    ] {
        env.set("CAS_FACTORY_WORKER_CLI", harness);
        env.set("CAS_FACTORY_SUPERVISOR_CLI", "codex");
        let out = run_factory_branch_merge_gate(&task, &req, parent, dir.path());

        match out {
            MergeStateGateOutcome::Reject(msg) => {
                assert!(msg.lines().any(crate::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
                let prefix = coord.strip_suffix("coordination").unwrap();
                assert!(msg.contains(&format!("{prefix}task action=close")), "{msg}");
                assert!(
                    msg.contains("mcp__cs__task action=request_changes"),
                    "{msg}"
                );
                assert!(
                    msg.contains("factory/worker"),
                    "missing factory branch name: {msg}"
                );
                assert!(msg.contains(parent), "missing parent branch name: {msg}");
                assert!(
                    msg.contains("supervisor_override=true"),
                    "remediation must still call out bypass-immunity: {msg}"
                );
                assert!(
                    !msg.contains("Open a PR targeting"),
                    "must NOT tell the worker to open a PR against a local-only \
                         epic branch: {msg}"
                );
                assert!(
                    msg.contains("do NOT run `gh pr create"),
                    "must explicitly warn against gh pr create on the missing \
                         origin ref: {msg}"
                );
                assert!(
                    msg.contains("supervisor to merge"),
                    "must hand the worker a supervisor-merge-request handoff: {msg}"
                );
                assert!(
                    msg.contains(&format!("`{coord} action=inbox_poll`"))
                        && msg.contains(&format!("`{coord} action=message"))
                        && msg.contains("`No unread messages`")
                        && !msg.contains("daemon transport delivery")
                        && !msg.contains("at-most-once"),
                    "{harness} remediation must use its harness-resolved inbox and \
                         message APIs and require drain-until-empty polling, without \
                         polling internals (cas-90e8): {msg}"
                );
                assert!(
                    msg.contains(&expected_tip),
                    "escalation template must include the current branch tip {expected_tip}: {msg}"
                );
                assert!(
                    msg.contains(&format!("task_id={}", task.id)),
                    "structured merge request must carry the parked task identity: {msg}"
                );
                assert!(
                    msg.contains("merge_request=true summary=\"...\" message=\"...\"")
                        && !msg.contains("Fresh after draining"),
                    "the merge request names its fields but does not dictate the \
                         worker's wording (cas-90e8): {msg}"
                );
                let poll = msg.find("action=inbox_poll").expect("poll step");
                let push = msg.find("Push factory/worker").expect("push step");
                let escalation = msg.find("action=message").expect("escalation step");
                assert!(
                    poll < push && poll < escalation,
                    "polling must precede push/escalation steps for {harness}: {msg}"
                );
            }
            other => panic!("expected Reject for stranded factory branch, got {other:?}"),
        }
    }
}

/// cas-355d (GH #141): when the `epic/<slug>` parent branch IS pushed to
/// origin, the rejection must not assert the opposite. The old wording
/// hardcoded "is a local-only epic branch (not pushed to origin) ... the
/// PR will fail" off the *name* alone, sending workers to re-push a branch
/// that was already published while the real gap — their branch not merged
/// into the epic tip — went unnamed.
#[test]
fn pushed_epic_branch_rejection_names_the_merge_gap_not_a_missing_push_cas_355d() {
    let bare = tempfile::tempdir().unwrap();
    let bare_status = crate::bounded_process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .current_dir(bare.path())
        .status()
        .expect("git init --bare");
    assert!(bare_status.success());

    let parent = "epic/x";
    let dir = init_factory_repo_with_parent("worker", parent);
    let p = dir.path();
    git(
        p,
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    // Publish the epic branch: origin/epic/x exists AND matches local.
    git(p, &["push", "-q", "origin", parent]);
    assert!(
        git_ref_exists(p, "origin/epic/x"),
        "precondition: origin/epic/x must resolve"
    );
    assert_eq!(
        resolve_branch_sha(p, parent),
        resolve_branch_sha(p, "origin/epic/x"),
        "precondition: local and origin epic tips must match"
    );

    // Unmerged worker commit → the gate rejects.
    std::fs::write(p.join("a.rs"), "// a\n").unwrap();
    git(p, &["add", "a.rs"]);
    git(p, &["commit", "-q", "-m", "feat: a"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, parent, p);

    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                !msg.contains("local-only"),
                "must not call a published epic branch local-only: {msg}"
            );
            assert!(
                !msg.contains("not pushed to origin"),
                "must not claim an unverified missing push: {msg}"
            );
            assert!(
                msg.contains("cached origin ref") && msg.contains("does not verify live publication"),
                "must state the scope of the observed ref: {msg}"
            );
            assert!(
                msg.contains("not merged into the epic tip"),
                "must name the real gap (unmerged worker branch): {msg}"
            );
            // The epic handoff STYLE is unchanged: still no PR instruction,
            // still a supervisor-merge request.
            assert!(
                !msg.contains("Open a PR targeting"),
                "epic parents never get PR instructions: {msg}"
            );
            assert!(
                msg.contains("NOT run `gh pr create --base epic/x`"),
                "must still steer away from gh pr create: {msg}"
            );
            assert!(
                msg.contains("supervisor to merge"),
                "must still hand off a supervisor merge: {msg}"
            );
        }
        other => panic!("expected Reject for stranded factory branch, got {other:?}"),
    }
}

#[test]
fn worker_task_close_succeeds_when_factory_branch_merged() {
    // factory/worker has no commits beyond main → 0 stranded → Proceed.
    let dir = init_factory_repo("worker");
    let task = worker_task("worker");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "fully-merged factory branch must allow close, got {out:?}"
    );
}

/// cas-ff65 (GH #202): a local-only epic ref is shared by the supervisor's
/// merge and the worker's close gate. Once `worktree_merge` updates that
/// ref, the very next close must resolve the moved ref and proceed; it must
/// not wait for a periodic repository-view refresh.
#[test]
fn immediate_close_after_local_epic_merge_proceeds_cas_ff65() {
    let parent = "epic/close-live-ref";
    let dir = init_factory_repo_with_parent("worker", parent);
    let p = dir.path();

    std::fs::write(p.join("delivered.rs"), "// worker delivery\n").unwrap();
    git(p, &["add", "delivered.rs"]);
    git(p, &["commit", "-q", "-m", "feat: delivered work"]);

    let task = worker_task("worker");
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, parent, p),
            MergeStateGateOutcome::Reject(_)
        ),
        "precondition: unmerged worker work must require a merge"
    );

    // Mirrors the supervisor's local-only epic merge. There is
    // deliberately no origin remote to rescue this path: the moved local
    // ref itself is the authority the immediate close must observe.
    git(p, &["checkout", "-q", parent]);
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
    git(p, &["checkout", "-q", "factory/worker"]);

    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, parent, p),
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "the close immediately following a local epic merge must see the live ref"
    );
}

/// Negative companion to the immediate-merge regression: local-only
/// branches remain fail-closed until the supervisor actually integrates
/// the worker tip.
#[test]
fn local_only_epic_without_merge_still_rejects_cas_ff65() {
    let parent = "epic/close-live-ref";
    let dir = init_factory_repo_with_parent("worker", parent);
    let p = dir.path();
    std::fs::write(p.join("stranded.rs"), "// not merged\n").unwrap();
    git(p, &["add", "stranded.rs"]);
    git(p, &["commit", "-q", "-m", "feat: stranded work"]);
    let target_tip = rev_parse_local(p, parent);
    let unreachable_tip = rev_parse_local(p, "factory/worker");

    let task = worker_task("worker");
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, parent, p) {
        MergeStateGateOutcome::Reject(msg) => assert!(
            msg.contains(&format!(
                "targets={parent}@{target_tip},origin/{parent}@absent"
            )) && msg.contains(&unreachable_tip)
                && msg.contains("origin_fetch_attempted=true"),
            "local-only rejection must carry the self-diagnosing receipt: {msg}"
        ),
        other => panic!(
            "an unchanged local-only epic ref must still reject genuinely unmerged work, got {other:?}"
        ),
    }
}

#[test]
fn worker_task_close_with_bypass_still_rejects_on_unmerged() {
    // Confirms `supervisor_override=true` does NOT skip the
    // merge-state guard. Demonstrated at the type level — the
    // gate function does not consume the bypass flag — and at
    // the behavioral level by setting bypass=Some(true) on the
    // request and asserting the gate still rejects.
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("evil.rs"), "// stranded\n").unwrap();
    git(dir.path(), &["add", "evil.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: stranded"]);

    let task = worker_task("worker");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("supervisor wants to skip review".to_string());

    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    match out {
        MergeStateGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("supervisor_override=true"),
                "rejection message must spell out bypass-immunity policy: {msg}"
            );
        }
        other => panic!("supervisor_override must NOT skip merge-state guard, got {other:?}"),
    }
}

#[test]
fn worker_task_close_skipped_for_epic_type() {
    // The epic-close path is owned by check_unmerged_epic_branches
    // (line 161-182) which works at the epic-id branch namespace.
    // This per-task guard MUST NOT fire on epic-type tasks even
    // if their `assignee` field happens to be set (e.g.,
    // supervisor self-assigned an epic).
    let dir = init_factory_repo("worker");
    std::fs::write(dir.path().join("c.rs"), "// c\n").unwrap();
    git(dir.path(), &["add", "c.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: c"]);

    let task = epic_task(Some("worker"));
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "epic-type task must skip the per-task guard, got {out:?}"
    );
}

#[test]
fn worker_task_close_skipped_for_no_assignee() {
    // Orphan tasks have no factory branch convention to resolve.
    // The guard must Proceed (covered by NoAssignee verification
    // policy elsewhere; here we just need it not to false-reject).
    let dir = init_factory_repo("worker");
    // Stranded commits exist on factory/worker, but our task has no assignee.
    std::fs::write(dir.path().join("d.rs"), "// d\n").unwrap();
    git(dir.path(), &["add", "d.rs"]);
    git(dir.path(), &["commit", "-q", "-m", "feat: d"]);

    let mut task = worker_task("worker");
    task.assignee = None;
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "no-assignee task must skip the guard, got {out:?}"
    );
}

#[test]
fn worker_task_close_handles_missing_factory_branch() {
    // Worker convention is `factory/<assignee>`, but for a fresh
    // repo where no such branch ref exists, the guard must
    // Proceed (treat-as-merged) instead of false-rejecting. This
    // mirrors check_additive_only_branch_violations' graceful
    // degradation when git can't reason about history.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    // Note: no `factory/ghost` branch is created.

    let task = worker_task("ghost");
    let req = base_req(&task.id);
    let out = run_factory_branch_merge_gate(&task, &req, "main", dir.path());
    assert!(
        matches!(out, MergeStateGateOutcome::Proceed),
        "missing factory branch must be treated as merged (graceful pass), got {out:?}"
    );
}

#[test]
fn cleared_no_code_missing_factory_branch_closes_on_external_proof_cas_3067() {
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = init_factory_repo("deleted-worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    git(p, &["branch", "-D", "factory/deleted-worker"]);
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    let mut task = worker_task("deleted-worker");
    task.status = TaskStatus::Open;
    task.task_type = TaskType::Chore;
    task.execution_note = Some("no-code".into());
    task.external_ref = Some("https://github.com/example/cloud/pull/123".into());
    // Result of the supervisor's proof_scope_fix target_repo="": the
    // active code target and delivery anchor have been cleared.
    task.deliverables.work_target = None;
    task.deliverables.factory_branch_anchor = None;
    task.deliverables.parked_branch = Some("factory/deleted-worker".into());
    let outcome = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    match outcome {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(task.external_ref.as_deref().unwrap()), "{note}");
            assert!(note.contains("factory/deleted-worker"), "{note}");
            assert!(note.contains("missing"), "{note}");
        }
        other => panic!("cleared no-code delivery must use external proof, not count a missing ref: {other:?}"),
    }
}
