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
            assert!(message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{message}");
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
                assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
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
            assert_eq!(super::super::super::review_tier::tier_for_delivery(&task, p).unwrap().tier,
                super::super::super::review_tier::VerificationTier::Adversarial);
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
            issues: None, files_reviewed: Some("delivery.rs,second.rs".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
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
            let proof = super::super::super::repository_proof::capture_repository_proof_at_target(p, "main", vec![source.clone()]).unwrap();
            dispatch = cas_store::create_verification_dispatch_bound(&root, &task.id, "supervisor-id", "supervisor-id", &VerificationProofBoundary::task_at(proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap();
            core.cas_verification_add(Parameters(crate::mcp::tools::VerificationAddRequest {
                task_id: task.id.clone(), status: "approved".into(), summary: "Reviewed the landed target before later sibling work".into(), confidence: Some(1.0),
                issues: None, files_reviewed: Some("delivery.rs".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(dispatch.id.clone()),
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
                assert!(matches!(bad.get(&task.id), Some(super::super::super::merge_close::CassyMergeClose::Held(_))));
                let mut stale = inventory.clone(); stale.deliveries[0].generation = "retired-cycle".into();
                let bad = core.close_release_inventory_outcomes(&stale).await;
                assert!(matches!(bad.get(&task.id), Some(super::super::super::merge_close::CassyMergeClose::Held(_))));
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
                assert!(matches!(outcomes.get(&task.id), Some(super::super::super::merge_close::CassyMergeClose::Closed { .. })));
                assert_eq!(tasks.get(&task.id).unwrap().status, TaskStatus::Closed);
                super::release_parent::probe_deleted_parent_and_single_pending_cycle(&core, &root, p, &scope, &task.id).await;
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
        let proof = super::super::super::repository_proof::capture_repository_proof_with_anchors(p, wt.path(), vec![head.into()]).unwrap();
        cas_store::create_verification_dispatch_bound(&root, &task.id, "worker-id", "supervisor-id", &VerificationProofBoundary::task_at(proof), chrono::Utc::now() + chrono::Duration::minutes(10), false).unwrap()
    };
    let verdict = |id: String, status: &str| crate::mcp::tools::VerificationAddRequest {
        task_id: task.id.clone(), status: status.into(), summary: "Reviewed exact delivery boundary".into(), confidence: Some(0.99),
        issues: None, files_reviewed: Some("fixed.txt".into()), duration_ms: None, verification_type: None, verifier_capability: None, dispatch_id: Some(id),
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
                assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "{parent}: {msg}");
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
                assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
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
            MergeStateGateOutcome::Proceed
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
