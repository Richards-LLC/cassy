use super::*;

/// GH #840: a worker's own conflict-resolution merge can intentionally
/// replace the hunks from an earlier task commit before the final worker
/// tip is merged. That merge resolution is task content, not a dropped
/// delivery, even though the original non-merge commit's exact patch no
/// longer applies to the target tree.
#[test]
fn worker_merge_resolution_supersedes_earlier_content_without_drop_gh_840() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("conversation-history.ts"),
        "export type MessageReceipt = { id: string };\n",
    )
    .unwrap();
    git(p, &["add", "conversation-history.ts"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "feat(cas-test1): add conversation history",
        ],
    );

    // The integration target independently adds the same path, forcing
    // the worker's target-sync merge to carry an explicit resolution.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(
        p.join("conversation-history.ts"),
        "export type MessageReceipt = { source: string };\n",
    )
    .unwrap();
    git(p, &["add", "conversation-history.ts"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: advance integration history"],
    );
    git(p, &["checkout", "-q", "factory/worker"]);
    let merge = git_command(
        p,
        &[
            "merge",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    )
    .status()
    .expect("start worker target-sync merge");
    assert!(!merge.success(), "fixture must produce a merge conflict");
    std::fs::write(
        p.join("conversation-history.ts"),
        "export type MessageQueued = { id: string };\n",
    )
    .unwrap();
    git(p, &["add", "conversation-history.ts"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );

    // Keep a later ordinary task commit in the same worker branch, then
    // merge another target-only change to make the recorded anchor a
    // merge tip, matching the delivery shape from GH #840.
    std::fs::write(p.join("follow-up.rs"), "pub fn follow_up() {}\n").unwrap();
    git(p, &["add", "follow-up.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-test1): add follow-up"],
    );
    let later_content = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target-only.rs"), "// target-only\n").unwrap();
    git(p, &["add", "target-only.rs"]);
    git(p, &["commit", "-q", "-m", "chore: advance target again"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );
    let worker_tip = rev_parse_local(p, "HEAD");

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

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(worker_tip);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
        ),
        "a worker-owned merge resolution must count as delivered task content"
    );

    // A validated receipt may name that later content commit directly;
    // the merge-tip proof must honor it as the delivery boundary too.
    let receipt_window = window_at(0, "GH #840 receipt regression");
    let mut receipt_req = base_req(&task.id);
    receipt_req.commit_receipt = Some(later_content.clone());
    assert!(matches!(
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &receipt_req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: Some(&later_content),
                window: Some(&receipt_window),
            },
        ),
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
    ));
}

/// cas-3f8c, the cas-bf07 shape: an earlier task commit added
/// `headerLatencyLabel`, and the same task's later commit replaced it with
/// `headerConnectionChip`. The worker then synced the target, the
/// delivery merged, and a later target commit extended the import line.
/// The earlier commit's hunk was rewritten by the task itself, so it is
/// not dropped delivery content.
#[test]
fn a_hunk_the_same_task_later_rewrote_is_not_dropped_content_cas_3f8c() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let commit_main_ts = |body: &str, message: &str| {
        std::fs::write(p.join("main.ts"), body).unwrap();
        git(p, &["add", "main.ts"]);
        git(p, &["commit", "-q", "-m", message]);
    };
    commit_main_ts(
        "import { attach, headerLatencyLabel } from \"./connection-state\";\nexport const latency = headerLatencyLabel();\n",
        "fix(cas-test1): say Checking until the first latency sample",
    );
    commit_main_ts(
        "import { attach, headerConnectionChip } from \"./connection-state\";\nexport const latency = headerConnectionChip();\n",
        "fix(cas-test1): header chip reads the machine's state",
    );
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target-only.rs"), "// target-only\n").unwrap();
    git(p, &["add", "target-only.rs"]);
    git(p, &["commit", "-q", "-m", "chore: advance target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "Merge branch 'main' into factory/worker",
        ],
    );
    let worker_tip = rev_parse_local(p, "HEAD");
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
    // A later target change extends the delivered import line, so the
    // merge tip no longer matches the target for this path.
    commit_main_ts(
        "import { attach, headerConnectionChip, type AttachSnapshot } from \"./connection-state\";\nexport const latency = headerConnectionChip();\n",
        "feat: extend the connection-state import",
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(worker_tip);
    let req = base_req(&task.id);
    let outcome = run_factory_branch_merge_gate(&task, &req, "main", p);
    assert!(
        matches!(outcome, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)),
        "a hunk the task rewrote itself must not read as dropped: {outcome:?}"
    );
}

/// cas-90d8 (cas-07c9 shape): the delivered release-notes draft lands in
/// a merge, then `release: vX` renames it to the cut date and rewrites
/// only its date line. The delivered lines survive at the new path, so a
/// receipt naming the merge must not read as DELIVERY CONTENT DROPPED.
#[test]
fn renamed_delivery_file_keeps_its_content_cas_90d8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let draft = "docs/release-notes/2026-10-16-v9.99.0-slack.md";
    let published = "docs/release-notes/2026-10-17-v9.99.0-slack.md";
    let body = |date: &str| {
        format!(
            "# Cassy v9.99.0\n\nRelease date: {date}\n\n- Close gate measures merge tips.\n- Worker checks reuse seeded targets.\n- Slack threads post in order.\n- Commander shows supervisor updates.\n"
        )
    };
    std::fs::create_dir_all(p.join("docs/release-notes")).unwrap();
    std::fs::write(p.join(draft), body("2026-10-16")).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: draft v9.99.0 release notes"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let anchor = head_sha(p);
    git(p, &["mv", draft, published]);
    std::fs::write(p.join(published), body("2026-10-17")).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "release: v9.99.0"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let mut req = base_req(&task.id);
    req.commit_receipt = Some(anchor.clone());
    let outcome = run_factory_branch_merge_gate_with_attribution(
        &task,
        &req,
        "main",
        p,
        TaskCommitAttribution {
            receipt: Some(&anchor),
            window: None,
        },
    );
    assert!(
        !matches!(outcome, MergeStateGateOutcome::Reject(_)),
        "a renamed delivery whose lines survive must not read as dropped: {outcome:?}"
    );
}

/// GH #1160: the final sync anchor comes after two migration renames and
/// an intentional revert. The old paths are absent at that anchor, but
/// attribution still measures their earlier task commits as dropped.
#[test]
fn reviewed_drop_before_delivery_anchor_closes_cas_f091() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let loose = "migrations/receipt.sql";
    let intermediate = "migrations/early/migration.sql";
    let final_path = "migrations/final/migration.sql";
    std::fs::create_dir_all(p.join("migrations")).unwrap();
    std::fs::write(p.join(loose), "CREATE TABLE receipt (id INT);\n").unwrap();
    std::fs::write(p.join("analytics.vue"), "delivered();\n").unwrap();
    git(p, &["add", "."]);
    git(
        p,
        &[
            "commit",
            "-qm",
            "cas-test1: deliver migration and analytics",
        ],
    );
    let introduction = head_sha(p);
    std::fs::create_dir_all(p.join("migrations/early")).unwrap();
    git(p, &["mv", loose, intermediate]);
    git(
        p,
        &[
            "commit",
            "-qm",
            "cas-test1: move migration into Prisma directory",
        ],
    );
    let moved = head_sha(p);
    git(p, &["mv", "migrations/early", "migrations/final"]);
    git(
        p,
        &["commit", "-qm", "cas-test1: rename migration directory"],
    );
    let renamed = head_sha(p);
    git(p, &["rm", "analytics.vue"]);
    git(
        p,
        &[
            "commit",
            "-qm",
            "revert: deliberately retire cas-test1 analytics",
        ],
    );
    let reverted = head_sha(p);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("sibling.txt"), "sibling\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-sibling: documentation"]);
    git(p, &["checkout", "factory/worker"]);
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "main",
            "-m",
            "cas-test1: sync target before parking",
        ],
    );
    let anchor = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--ff-only", "factory/worker"]);
    assert!(!p.join(loose).exists() && !p.join(intermediate).exists());
    assert!(p.join(final_path).exists());
    for receipt in [&moved, &renamed, &reverted] {
        assert!(git_commit_is_ancestor(p, receipt, &anchor));
        assert_ne!(receipt, &anchor);
    }
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    let req = base_req(&task.id);
    let mut window = window_at(0, "pre-anchor supersession");
    window.identity.task_id = Some(task.id.clone());
    let outcome = |window: &TaskCommitReceiptWindow| {
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: None,
                window: Some(window),
            },
        )
    };
    assert!(
        matches!(outcome(&window), MergeStateGateOutcome::Reject(_)),
        "unreviewed drops must still refuse"
    );
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {introduction} -- original delivery is not a replacement"
    ));
    assert!(
        matches!(outcome(&window), MergeStateGateOutcome::Reject(_)),
        "an old path touch without final-state coverage must refuse"
    );
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {moved},{renamed} -- analytics is not covered"
    ));
    assert!(
        matches!(outcome(&window), MergeStateGateOutcome::Reject(_)),
        "every dropped path needs a covering commit"
    );
    // cas-90d8: the migration's lines survive both renames, so only the
    // retired analytics file is dropped and needs the reviewed commit.
    window.supervisor_override_reason = Some(format!(
        "reviewed-drop: {reverted} -- reviewed analytics retirement"
    ));
    let result = outcome(&window);
    assert!(
        matches!(&result, MergeStateGateOutcome::ProceedWithNote(note)
        if note.contains("reviewed delivery content supersession accepted")
            && note.contains(&reverted)),
        "pre-anchor reviewed supersession must close: {result:?}"
    );
    let MergeStateGateOutcome::ProceedWithNote(accepted) = result else {
        unreachable!()
    };
    // GH #1401: a closed child's epic row must consume the accepted
    // decision, including when a prior read cached the unreviewed loss.
    task.status = TaskStatus::Closed;
    let report = |task: &Task| {
        let rows = collect_epic_branch_statuses(std::slice::from_ref(task), "main", p);
        let rendered = render_epic_status_report("cas-epic", "main", &rows);
        (rows.into_iter().next().unwrap(), rendered)
    };
    for notes in [
        String::new(),
        window.supervisor_override_reason.clone().unwrap(),
        accepted.replace(&format!("anchor={anchor};"), &format!("anchor={introduction};")),
        accepted.replace(&format!("superseding commits: {reverted};"),
            &format!("superseding commits: {introduction};")),
    ] {
        task.notes = notes;
        let (row, rendered) = report(&task);
        assert!(row.dropped_paths.contains(&"analytics.vue".to_string()), "{rendered}");
        assert!(row.blocks_epic_close(), "{rendered}");
        assert!(rendered.contains("reachable anchor content is absent"), "{rendered}");
    }
    task.notes = format!("[2026-10-28 15:00] {accepted}");
    let (row, rendered) = report(&task);
    assert!(row.dropped_paths.is_empty(), "{rendered}");
    assert!(!row.blocks_epic_close(), "{rendered}");
    let note = row.content_evolution_note.expect("accepted review remains visible");
    assert!(note.contains(&anchor) && note.contains(&reverted), "{note}");
    assert!(!rendered.contains("reachable anchor content is absent"), "{rendered}");
    task.notes.clear();
    assert!(report(&task).0.blocks_epic_close(), "removing acceptance must invalidate the cached verdict");
}

#[test]
fn reviewed_drop_requires_final_target_state_cas_f091() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let anchor = head_sha(p);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("work.rs"), "replacement();\n").unwrap();
    git(p, &["add", "."]);
    git(
        p,
        &["commit", "-qm", "reviewed replacement on sibling branch"],
    );
    let replacement = head_sha(p);
    assert!(!git_commit_is_ancestor(p, &anchor, &replacement));
    assert!(!git_commit_is_ancestor(p, &replacement, &anchor));
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "integrate reviewed replacement",
        ],
    );
    let paths = vec!["work.rs".to_string()];
    let review = format!("reviewed-drop: {replacement} -- reviewed sibling replacement");
    assert!(
        validated_delivery_drop_review(p, &anchor, "main", &paths, None)
            .unwrap()
            .is_none()
    );
    assert!(
        validated_delivery_drop_review(p, &anchor, "main", &paths, Some(&review))
            .unwrap()
            .unwrap()
            .contains(&replacement)
    );
    // The same reachable commit still touches the dropped path, but its
    // state no longer covers the target. It cannot authorize a later loss.
    std::fs::write(p.join("work.rs"), "unreviewed();\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "unreviewed later change"]);
    let error =
        validated_delivery_drop_review(p, &anchor, "main", &paths, Some(&review)).unwrap_err();
}

#[test]
fn delivery_drop_review_requires_reachable_path_receipts_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    for path in ["work.rs", "other.rs"] {
        std::fs::write(p.join(path), "delivered();\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "reviewed resolution"]);
    let dropping = head_sha(p);
    for path in ["work.rs", "other.rs"] {
        std::fs::write(p.join(path), "reviewed_replacement();\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "replace both dropped paths"]);
    let resolution = head_sha(p);
    let paths = vec!["work.rs".into(), "other.rs".into()];
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {dropping} -- invalid dropping merge"))).is_err());
    let review = format!("reviewed-drop: {} -- reviewed replacement", &resolution[..10]);
    let accepted = validated_delivery_drop_review(p, &delivery, "main", &paths, Some(&review))
        .unwrap().unwrap();
    assert!(accepted.contains(&resolution) && accepted.contains(&delivery) && accepted.contains("other.rs"));
    for named in [&delivery, "--all", "deadbeef"] {
        assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
            Some(&format!("reviewed-drop: {named} -- rejected"))).is_err());
    }
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some("reviewed-drop: narrative without commits")).is_err());
    std::fs::write(p.join("work.rs"), "only one path();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "edit one dropped path"]);
    let partial = head_sha(p);
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {partial} -- incomplete coverage"))).unwrap_err().contains("other.rs"));
    std::fs::write(p.join("unrelated.rs"), "unrelated();\n").unwrap();
    git(p, &["add", "unrelated.rs"]);
    git(p, &["commit", "-qm", "unrelated"]);
    let unrelated = head_sha(p);
    let _ = validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {unrelated} -- wrong path"))).unwrap_err();
    git(p, &["checkout", "-b", "unmerged"]);
    std::fs::write(p.join("work.rs"), "not merged();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "unmerged replacement"]);
    let unmerged = head_sha(p);
    assert!(validated_delivery_drop_review(p, &delivery, "main", &paths,
        Some(&format!("reviewed-drop: {unmerged} -- not landed"))).is_err());
}

/// cas-24d8: a content gate that runs out of its budget refuses with a
/// typed, retryable message. A probe that expired surfaces as an error,
/// which some callers read as dropped content, so no verdict measured past
/// the deadline may be reported.
#[test]
fn content_gate_past_its_budget_refuses_instead_of_guessing_cas_24d8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(delivery.clone());
    let window = window_at(0, "expired budget");
    let _outer = crate::git_evidence::measurement::Scope::new(std::time::Duration::ZERO);
    let outcome = anchored_delivery_content_gate(
        &task,
        p,
        &delivery,
        "main",
        Some(&window),
        &window.identity,
        None,
        None,
    );
    assert!(
        matches!(&outcome, Some(MergeStateGateOutcome::Unresolved(message))
            if crate::gates::codes_in(message).contains(&"G-56")),
        "{outcome:?}"
    );
}

/// cas-96c27d31: a landing that is exactly Git's own merge is accepted from
/// that merge, whatever the delivery's size, and a later edit beside a
/// delivered line does not undo it. A landing resolution, or a later commit,
/// that removes a delivered line is still refused.
#[test]
fn a_delivery_that_landed_whole_is_proven_from_its_landing_merge_cas_96c27d31() {
    let judge = |landing_edit: Option<&str>, later_edit: Option<&str>| {
        let dir = init_factory_repo("worker");
        let p = dir.path();
        std::fs::write(p.join("kept.rs"), "kept();\n").unwrap();
        std::fs::write(p.join("work.rs"), "first();\nsecond();\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-qm", "cas-test1: delivery"]);
        let anchor = head_sha(p);
        git(p, &["checkout", "-q", "main"]);
        git(p, &["commit", "-q", "--allow-empty", "-m", "advance target"]);
        git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/worker"]);
        if let Some(content) = landing_edit {
            std::fs::write(p.join("work.rs"), content).unwrap();
        }
        git(p, &["commit", "-qam", "land factory/worker"]);
        let landing = head_sha(p);
        if let Some(content) = later_edit {
            std::fs::write(p.join("work.rs"), content).unwrap();
            git(p, &["commit", "-qam", "chore: later edit"]);
        }
        let mut task = worker_task("worker");
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor);
        (run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p), landing)
    };
    for later in [None, Some("first();\nsecond();\nbeside();\n")] {
        let (outcome, landing) = judge(None, later);
        assert!(matches!(&outcome, MergeStateGateOutcome::ProceedWithNote(note) if note.contains(&landing)),
            "{later:?}: {outcome:?}");
    }
    for (landing, later) in [(Some("first();\n"), None), (None, Some("first();\n"))] {
        let (outcome, _) = judge(landing, later);
        assert!(matches!(&outcome, MergeStateGateOutcome::Reject(message) if message.contains("Dropped path(s): work.rs")),
            "{landing:?} {later:?}: {outcome:?}");
    }

    // The target renamed the file before landing, so the delivered line lands
    // at a path the delivery never named and is lost there.
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let body: String = (0..40).map(|n| format!("line_{n}();\n")).collect();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("old.rs"), &body).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "seed"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("old.rs"), format!("{body}delivered();\n")).unwrap();
    git(p, &["commit", "-qam", "cas-test1: delivery"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(head_sha(p));
    git(p, &["checkout", "-q", "main"]);
    git(p, &["mv", "old.rs", "new.rs"]);
    git(p, &["commit", "-qm", "rename"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "land factory/worker"]);
    std::fs::write(p.join("new.rs"), &body).unwrap();
    git(p, &["commit", "-qam", "chore: lose the line"]);
    let outcome = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
    assert!(matches!(&outcome, MergeStateGateOutcome::Reject(_)), "{outcome:?}");
}

/// cas-24d8: the cas-cee5 shape. A delivered line followed by a long
/// ancestry of commits that never touch its file (built with one
/// fast-import) is proven present well inside a tight measurement budget.
/// Before the fix every edge spawned `git show` and `git diff`, about 2k
/// processes here, which exhausts the budget.
#[test]
fn long_unrelated_ancestry_is_measured_inside_a_tight_budget_cas_24d8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    let parent = {
        let out = crate::bounded_process::Command::new("git")
            .args(["rev-parse", &format!("{delivery}^")])
            .current_dir(p)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let mut stream = String::new();
    for index in 0..1000 {
        let message = format!("unrelated {index}\n");
        let content = format!("{index}\n");
        stream.push_str("commit refs/heads/long-target\n");
        stream.push_str("committer fixture <fixture@example.test> 1767225600 +0000\n");
        stream.push_str(&format!("data {}\n{message}", message.len()));
        if index == 0 {
            stream.push_str(&format!("from {delivery}\n"));
        }
        stream.push_str(&format!(
            "M 100644 inline other.txt\ndata {}\n{content}\n",
            content.len()
        ));
    }
    let mut import = crate::bounded_process::Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(p)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        import
            .stdin
            .take()
            .unwrap()
            .write_all(stream.as_bytes())
            .unwrap();
    }
    assert!(import.wait().unwrap().success(), "fast-import failed");
    let _budget =
        crate::git_evidence::measurement::Scope::new(std::time::Duration::from_secs(5));
    let presence = super::delivery_evolution::line_content_presence(
        p,
        &parent,
        &delivery,
        "long-target",
        "work.rs",
    );
    assert!(
        !crate::git_evidence::measurement::expired(),
        "the walk exhausted its budget"
    );
    assert_eq!(
        presence.unwrap(),
        Some(DeliveryContentPresence::Present {
            paths: vec!["work.rs".into()]
        })
    );
}

/// cas-bdd2: a merge tip whose resolution rebuilt a regenerable bundle and
/// carries source leaves the bundle to cas-baf7's rule instead of walking
/// it: the bundle is reported dropped, and the source is still measured.
#[test]
fn a_merge_tip_resolution_leaves_its_rebuilt_bundle_to_the_regeneration_rule_cas_bdd2() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(0);\n").unwrap();
    std::fs::write(p.join("hub-web/src/main.ts"), "base();\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "baseline"]);
    git(p, &["checkout", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("hub-web/src/main.ts"), "base();\ndelivered();\n").unwrap();
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(1);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: source and bundle"]);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(2);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "unrelated rebuild on the target"]);
    git(p, &["checkout", "factory/worker"]);
    let merged = git_command(p, &["merge", "--no-ff", "-q", "main", "-m", "cas-test1: sync target"])
        .output()
        .unwrap();
    if !merged.status.success() {
        std::fs::write(p.join("hub-web/dist/app.js"), "bundle(3);\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-qm", "cas-test1: sync target"]);
    }
    let tip = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "land worker"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "bundle(4);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "rebuild dist from merged source"]);
    let window = window_at(0, "bundle rebuilt on target");
    let presence = super::task_attribution::merge_tip_content_presence(
        p,
        "main",
        &tip,
        Some(&window),
        &window.identity,
        None,
    );
    let Some(DeliveryContentPresence::Dropped { paths }) = presence else {
        panic!("the rebuilt bundle is left to the regeneration rule: {presence:?}");
    };
    assert_eq!(paths, vec!["hub-web/dist/app.js".to_string()]);
    assert!(
        regenerated_artifact_drop_note(p, &tip, &paths).is_some(),
        "cas-baf7 accepts a bundle-only drop when the delivery carries source"
    );
}

/// cas-af3b: a failed optional blob probe must leave the ordinary line
/// proof available. Both the batched lookup and a later blob read can
/// fail while Git diffs remain readable.
#[test]
fn unreadable_reference_history_blobs_fall_back_to_line_proof_cas_af3b() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let path = p.join(REFERENCE_HISTORY_LEDGER);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let history = |hashes: &[&str]| {
        serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "files": {"skills/demo/references/guide.md": hashes},
        }))
        .unwrap()
    };
    std::fs::write(&path, history(&["base"])).unwrap();
    git(p, &["add", REFERENCE_HISTORY_LEDGER]);
    git(p, &["commit", "-qm", "baseline ledger"]);
    let parent = rev_parse_local(p, "HEAD");
    std::fs::write(&path, history(&["base", "delivered"])).unwrap();
    git(p, &["commit", "-qam", "cas-test1: add reference hash"]);
    let delivery = rev_parse_local(p, "HEAD");
    std::fs::write(p.join("unrelated-one.txt"), "one\n").unwrap();
    git(p, &["add", "unrelated-one.txt"]);
    git(p, &["commit", "-qm", "later unrelated edit one"]);
    let targets = [rev_parse_local(p, "HEAD"), {
        std::fs::write(p.join("unrelated-two.txt"), "two\n").unwrap();
        git(p, &["add", "unrelated-two.txt"]);
        git(p, &["commit", "-qm", "later unrelated edit two"]);
        rev_parse_local(p, "HEAD")
    }];

    let original_path = std::env::var_os("PATH").expect("PATH");
    let real_git = std::env::split_paths(&original_path)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("real git on PATH");
    let shim_dir = p.join("git-shim");
    std::fs::create_dir(&shim_dir).unwrap();
    let shim = shim_dir.join("git");
    std::fs::write(
        &shim,
        r#"#!/bin/sh
if [ "$1" = cat-file ]; then
  case "$CAS_AF3B_FAIL" in
    batch) [ "$2" = '--batch-check=%(objectname) %(objecttype)' ] && exit 87 ;;
    blob) [ "$2" = blob ] && exit 87 ;;
  esac
fi
exec "$CAS_AF3B_REAL_GIT" "$@"
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut env = TestEnvGuard::temp_home();
    env.set("CAS_AF3B_REAL_GIT", &real_git);
    env.set(
        "PATH",
        std::env::join_paths(
            std::iter::once(shim_dir.clone()).chain(std::env::split_paths(&original_path)),
        )
        .unwrap(),
    );
    for (mode, target) in ["batch", "blob"].into_iter().zip(targets) {
        env.set("CAS_AF3B_FAIL", mode);
        let presence = super::delivery_evolution::line_content_presence(
            p,
            &parent,
            &delivery,
            &target,
            REFERENCE_HISTORY_LEDGER,
        );
        assert_eq!(
            presence,
            Ok(Some(DeliveryContentPresence::Present {
                paths: vec![REFERENCE_HISTORY_LEDGER.to_string()],
            })),
            "{mode} failure must use the ordinary line proof"
        );
    }
}

/// cas-18aa: the cas-da9a shape, minimized. Round one of the task lands a
/// draft block in guarded.txt. Changes are requested, so round two starts
/// from the newer target and moves that block (the task's own later
/// commit); the target meanwhile evolves the same file elsewhere, before
/// and after the worker's last sync, and then lands round two. Every line
/// the task finally delivered is present and its round-one draft is gone
/// from the task's own final tree as well, so this is no drop. Losing the
/// moved block on the target still is. cas-e594: so is losing a draft
/// line the delivery kept that diffs as `+++i;`, and reintroducing a
/// draft-removed `-- note`, which diffs as `--- note`. Neither is a header.
#[test]
fn a_task_draft_it_later_replaced_is_not_dropped_by_target_evolution_cas_18aa() {
    // "": the clean replacement; "drop": the target loses the moved block;
    // "kept-plus": the target loses `++i;`, a draft line the delivery kept;
    // "reintroduced-dash": the target restores `-- note`, which the draft removed.
    let build = |variant: &str| {
        let dir = init_factory_repo("worker");
        let p = dir.path().to_path_buf();
        let lines = |edit: &dyn Fn(&mut Vec<String>)| {
            let mut file: Vec<String> = std::fs::read_to_string(p.join("guarded.txt"))
                .map(|text| text.lines().map(str::to_owned).collect())
                .unwrap_or_else(|_| (1..=40).map(|n| format!("line {n}")).collect());
            edit(&mut file);
            std::fs::write(p.join("guarded.txt"), file.join("\n") + "\n").unwrap();
        };
        let commit = |message: &str| {
            git(&p, &["add", "."]);
            git(&p, &["commit", "-qm", message]);
        };
        let on = |branch: &str| git(&p, &["checkout", "-q", branch]);
        on("main");
        lines(&|file| file[5] = "-- note".to_string());
        commit("baseline");
        // Round one: the draft lands.
        git(&p, &["checkout", "-q", "-B", "factory/worker", "main"]);
        lines(&|file| {
            file.splice(10..10, ["draft guard".to_string(), "draft check one".to_string(), "draft check two".to_string()]).for_each(drop);
            if variant == "kept-plus" {
                file.insert(13, "++i;".to_string());
            }
            if variant == "reintroduced-dash" {
                file.remove(5);
            }
        });
        commit("cas-test1: draft the guard");
        on("main");
        git(&p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "Merge branch 'factory/worker' cas-test1 round one"]);
        lines(&|file| file[30] = "line 31 evolved by another lane".to_string());
        commit("cas-test2: another lane edits guarded.txt");
        // Round two: from the newer target, the task moves its draft.
        git(&p, &["checkout", "-q", "-B", "factory/worker", "main"]);
        lines(&|file| {
            file.retain(|line| !line.starts_with("draft "));
            file.splice(20..20, ["moved guard".to_string(), "guard resolves its operands".to_string()]).for_each(drop);
        });
        commit("cas-test1: move the guard to its resolver");
        on("main");
        lines(&|file| file[33] = "line 34 evolved before the sync".to_string());
        commit("cas-test3: edit guarded.txt before the sync");
        on("factory/worker");
        git(&p, &["merge", "--no-ff", "-q", "main", "-m", "Merge main into factory/worker cas-test1"]);
        let anchor = head_sha(&p);
        on("main");
        lines(&|file| {
            file[36] = "line 37 evolved after the sync".to_string();
            file[3] = "line 4 evolved after the sync".to_string();
        });
        commit("merge(sync): target syncs guarded.txt after the worker's last sync");
        git(&p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "Merge branch 'factory/worker' cas-test1 round two"]);
        match variant {
            "drop" => lines(&|file| file.retain(|line| !line.contains("guard"))),
            "kept-plus" => lines(&|file| file.retain(|line| line != "++i;")),
            "reintroduced-dash" => lines(&|file| file.insert(5, "-- note".to_string())),
            _ => {}
        }
        if !variant.is_empty() {
            commit("cas-test4: the target changes what the task delivered");
        }
        (dir, anchor)
    };
    let window = window_at(0, "cas-18aa repro");
    let identity = TaskCommitIdentity { superseded_commits: Vec::new(), approved_merge_parents: Vec::new(), start_base: None, task_id: Some("cas-test1".into()), known_commits: Vec::new() };

    let (dir, anchor) = build("");
    let presence =
        super::task_attribution::merge_tip_content_presence(dir.path(), "main", &anchor, Some(&window), &identity, None);
    assert!(
        matches!(presence, Some(DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. })),
        "the task's own replaced draft is not a drop: {presence:?}"
    );

    let not_refused: Vec<_> = ["drop", "kept-plus", "reintroduced-dash"]
        .into_iter()
        .filter_map(|variant| {
            let (dir, anchor) = build(variant);
            let presence =
                super::task_attribution::merge_tip_content_presence(dir.path(), "main", &anchor, Some(&window), &identity, None);
            (!matches!(&presence, Some(DeliveryContentPresence::Dropped { paths }) if paths == &vec!["guarded.txt".to_string()]))
                .then(|| format!("{variant}: {presence:?}"))
        })
        .collect();
    assert!(not_refused.is_empty(), "changing what the task delivered must still refuse: {not_refused:#?}");
}

/// Replays immutable production delivery anchors. Run explicitly in a
/// checkout retaining the v34 history; normal shallow CI uses the fixtures.
#[test]
#[ignore = "requires the full v34 repository history"]
fn historical_delivery_replay_cas_0930() {
    let root = crate::test_paths::workspace_root();
    let repo = root.as_path();
    let v34 = "c2f3b0fa736a3a462f5f917642623cdf26607558";
    let mut failures = Vec::new();
    for (id, anchor, target) in [("cas-3400", "df25d701", v34), ("cas-bf07", "3d004014", v34),
        ("cas-d636", "92554045", v34), ("cas-598e", "04ba55c1", v34),
        ("cas-f29b8d6b", "14d345158b", "dca6e2f90dae7afcce3456d4ee9e10220e48a3b0")] {
        let anchor = resolve_task_commit_receipt_sha(repo, anchor).expect("historical anchor");
        let mut task = worker_task("historical");
        task.id = id.into();
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        let mut window = window_at(0, "historical delivery replay");
        window.identity = TaskCommitIdentity { superseded_commits: Vec::new(), approved_merge_parents: Vec::new(), start_base: None, task_id: Some(id.into()), known_commits: vec![anchor.clone()] };
        let started = std::time::Instant::now();
        let outcome = anchored_delivery_content_gate(&task, repo, &anchor, target,
            Some(&window), &window.identity, None, None);
        eprintln!("historical replay {id} anchor={anchor} target={target} in {:?}: {outcome:?}", started.elapsed());
        if id == "cas-d636" {
            let reviewed = anchored_delivery_content_gate(&task, repo, &anchor, target,
                Some(&window), &window.identity, None,
                Some("reviewed-drop: d18d4a824e -- cas-a355's audited timeout resolution intentionally supersedes the delivered journey"));
            eprintln!("historical replay {id} reviewed-drop=d18d4a824e: {reviewed:?}");
            let only_journey = matches!(&outcome, Some(MergeStateGateOutcome::Reject(message))
                if message.lines().any(|line| line == "Dropped path(s): hub-web/e2e/journeys/network-switch.journey.ts"));
            if !only_journey || !matches!(reviewed, Some(MergeStateGateOutcome::ProceedWithNote(_))) {
                failures.push(format!("{id}: without receipt={outcome:?}; reviewed={reviewed:?}"));
            }
        } else if !matches!(outcome, None | Some(MergeStateGateOutcome::ProceedWithNote(_))) {
            failures.push(format!("{id}: {outcome:?}"));
        }
    }
    assert!(failures.is_empty(), "historical delivery failures:\n{}", failures.join("\n"));
}

pub fn f2eb_commit(p: &std::path::Path, path: &str, content: &str, message: &str) -> String {
    std::fs::write(p.join(path), content).unwrap();
    git(p, &["add", path]);
    git(p, &["commit", "-q", "-m", message]);
    rev_parse_local(p, "HEAD")
}

fn f2eb_stat(p: &std::path::Path, receipt: &str) -> String {
    let mut window = window_at(0, "cas-f2eb fixture");
    window.identity = TaskCommitIdentity {
        superseded_commits: Vec::new(),
        approved_merge_parents: Vec::new(),
        start_base: None,
        task_id: Some("cas-test1".into()),
        known_commits: vec![receipt.to_string()],
    };
    render_close_diff_stat(p, "main", Some(&window), Some(receipt))
}

/// cas-f2eb (landing-merge shape): the lane merges an epic tip carrying
/// another task's work the measured target does not hold yet. The close
/// diff stat attributes only the task's own commits, not the merged-in
/// epic content.
#[test]
fn close_diff_stat_excludes_epic_content_merged_into_the_lane_cas_f2eb() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    f2eb_commit(p, "worker.ts", "export const a = 1;\n", "fix(hub): first change (cas-test1)");
    git(p, &["checkout", "-q", "-b", "epic/newer", "main"]);
    f2eb_commit(p, "other.rs", "fn other() {}\n", "fix(task): another lane's work (cas-6fb6)");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "epic/newer", "-m", "Merge epic tip into cas-test1 lane"]);
    let receipt =
        f2eb_commit(p, "worker2.ts", "export const b = 2;\n", "fix(hub): QA follow-up (cas-test1)");
    let stat = f2eb_stat(p, &receipt);
    assert!(stat.contains("worker.ts") && stat.contains("worker2.ts"), "{stat}");
    assert!(!stat.contains("other.rs"), "merged-in epic content is not task content: {stat}");
}

/// cas-f2eb (cas-a7e0 shape): a supervisor commit on the target whose
/// subject claims another task, and whose body only tells this task's
/// worker to base on it, is not this task's delivery.
#[test]
fn close_diff_stat_ignores_a_target_commit_claimed_by_another_task_cas_f2eb() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    f2eb_commit(
        p,
        "draft.md",
        "draft\n",
        "chore(epic): stage drafts (cas-6fb6)\n\nWorkers on cas-test1 base on this.",
    );
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    let receipt =
        f2eb_commit(p, "worker.ts", "export const a = 1;\n", "feat(hub): add one file (cas-test1)");
    let stat = f2eb_stat(p, &receipt);
    assert!(stat.contains("worker.ts"), "{stat}");
    assert!(!stat.contains("draft.md"), "another task's target commit is not task content: {stat}");
}

/// cas-f38ca fixture (the cas-940f shape): the worker's lane branches
/// off an older epic, the epic then lands another task's work on
/// `update.rs` (a commit whose subject claims cas-6fb6 but whose body
/// mentions this task as context, then a follow-up that deletes one of
/// its lines), and the worker merges that newer epic before handing off.
/// Returns the repo, the worker's handoff merge and the task commit.
pub fn epic_merge_lane_fixture(other_body: &str) -> (TempDir, String) {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let commit = |path: &str, content: &str, message: &str| {
        std::fs::write(p.join(path), content).unwrap();
        git(p, &["add", path]);
        git(p, &["commit", "-q", "-m", message]);
    };
    git(p, &["checkout", "-q", "main"]);
    commit("update.rs", "fn update() {\n    old();\n}\n", "seed update.rs");
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    commit("worker.ts", "export const kept = 1;\n", "fix(hub): keep recorded times (cas-test1)");
    git(p, &["checkout", "-q", "-b", "factory/other", "main"]);
    commit(
        "update.rs",
        "fn update() {\n    moved();\n    refused();\n}\n",
        &format!("fix(task): re-parenting moves a target (cas-6fb6)\n\n{other_body}"),
    );
    commit(
        "update.rs",
        "fn update() {\n    moved();\n}\n",
        "test(task): parked re-parent refusals per path (cas-6fb6)",
    );
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/other", "-m", "Merge branch 'factory/other-cas-6fb6'"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "merge: retain reviewed fix and sync epic (cas-test1)"]);
    let handoff = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    (dir, handoff)
}

/// cas-f38ca: content the lane received from the epic through a merge is
/// not this task's delivery. `update.rs` is byte-identical on the anchor
/// and the target, the task never changed it, and a foreign commit's
/// contextual mention of the task does not make its lines the task's.
#[test]
fn epic_content_merged_into_the_lane_is_not_dropped_delivery_cas_f38ca() {
    let (dir, handoff) = epic_merge_lane_fixture("Context: dep_add no longer strands cas-test1.");
    let p = dir.path();
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => {}
        other => panic!("epic content merged into the lane is not a dropped delivery: {other:?}"),
    }
}

/// cas-f38ca: a path still attributed to the task (a commit with no task
/// claim of its own in the subject, mentioning only this task) whose
/// delivered blob is byte-identical on the target is present, not dropped.
#[test]
fn byte_identical_delivered_path_is_present_on_target_cas_f38ca() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("update.rs"), "keep();\n").unwrap();
    git(p, &["add", "update.rs"]);
    git(p, &["commit", "-q", "-m", "seed update.rs"]);
    git(p, &["branch", "-f", "main", "HEAD"]);
    std::fs::write(p.join("worker.ts"), "export const kept = 1;\n").unwrap();
    git(p, &["add", "worker.ts"]);
    git(p, &["commit", "-q", "-m", "fix(hub): worker change (cas-test1)"]);
    git(p, &["checkout", "-q", "-b", "factory/other", "main"]);
    std::fs::write(p.join("update.rs"), "keep();\nadded();\nremoved();\n").unwrap();
    git(p, &["add", "update.rs"]);
    git(p, &["commit", "-q", "-m", "chore: shared helper\n\nUnblocks cas-test1."]);
    std::fs::write(p.join("update.rs"), "keep();\nadded();\n").unwrap();
    git(p, &["add", "update.rs"]);
    git(p, &["commit", "-q", "-m", "chore: trim helper"]);
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/other", "-m", "Merge branch 'factory/other'"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "merge: sync epic (cas-test1)"]);
    let handoff = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Proceed => {}
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(!note.contains("regenerated build artifact"), "{note}")
        }
        other => panic!("a byte-identical delivered path is not dropped: {other:?}"),
    }
}

/// GH #1989: path history cannot report a loss when the authored final
/// snapshot is byte-identical on the target, even after a dropping merge.
#[test]
fn byte_identical_target_restoration_is_present_gh1989() {
    let dir = init_factory_repo("worker");
    let repo = dir.path();
    std::fs::write(repo.join("own.ts"), "export const delivered = 1;\n").unwrap();
    git(repo, &["add", "own.ts"]);
    git(repo, &["commit", "-qm", "fix(cas-test1): delivered snapshot"]);
    let anchor = rev_parse_local(repo, "HEAD");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-s", "ours", "factory/worker", "-m", "integrate without content"]);
    std::fs::write(repo.join("own.ts"), "export const delivered = 1;\n").unwrap();
    git(repo, &["add", "own.ts"]);
    git(repo, &["commit", "-qm", "chore: restore final snapshot"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    assert_eq!(tree_path_blob(repo, &anchor, "own.ts"), tree_path_blob(repo, "main", "own.ts"));
    assert!(matches!(run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", repo),
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)));
}

/// cas-0424 fixture, the cas-5459 shape: a lane rewrites `merge.txt` in two
/// task commits (the second takes the first's replaced line back to its
/// base text), then syncs `main`, whose own commit also touched the file,
/// so a sync merge changed the path. Returns the repo on `main` and the
/// lane's tip.
pub fn lane_rewrote_file_then_synced_main() -> (TempDir, String) {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let edit = |changes: &[(&str, &str)], message: &str| {
        let mut text = std::fs::read_to_string(p.join("merge.txt")).unwrap();
        for (from, to) in changes {
            assert!(text.contains(from), "{from:?} missing from merge.txt");
            text = text.replacen(from, to, 1);
        }
        std::fs::write(p.join("merge.txt"), text).unwrap();
        git(p, &["commit", "-q", "-a", "-m", message]);
    };
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(
        p.join("merge.txt"),
        "struct Receipt {\n    kind: Kind,\n}\n\nfn finish() {\n    if interrupted {\n        result = interrupted();\n    } else if let Some(q) = &queued\n        && record(root, q)\n    {\n        result = Ok(answer(q));\n    }\n    done();\n}\n\nfn tail() {\n    end();\n}\n",
    )
    .unwrap();
    git(p, &["add", "merge.txt"]);
    git(p, &["commit", "-q", "-m", "seed merge.txt"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    edit(
        &[
            ("    kind: Kind,\n}", "    kind: Kind,\n    allow: bool,\n}"),
            ("&& record(root, q)", "&& record(root, q, allow)"),
        ],
        "feat(cas-test1): carry allow through the receipt",
    );
    edit(
        &[
            ("&& record(root, q, allow)", "&& record(root, q)"),
            ("    if interrupted {", "    let held = queued.is_some();\n    if interrupted {"),
        ],
        "fix(cas-test1): hold on the verdict instead",
    );
    git(p, &["checkout", "-q", "main"]);
    edit(&[("    end();\n", "    end();\n    flush();\n")], "fix(cas-other): flush at the end");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync main (cas-test1)"]);
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    (dir, anchor)
}

/// cas-0424: a commit that landed on `main` after the lane's last sync,
/// and only added a line beside the delivered hunks, left every delivered
/// line in place. The anchor's own patch still reverse-applies on the
/// target, so G-56 must not call the file dropped (cas-5459, cas-30c2).
#[test]
fn a_later_merge_that_only_extended_a_delivered_file_is_not_a_drop_cas_0424() {
    let (dir, anchor) = lane_rewrote_file_then_synced_main();
    let p = dir.path();
    std::fs::write(
        p.join("merge.txt"),
        std::fs::read_to_string(p.join("merge.txt"))
            .unwrap()
            .replacen("        result = Ok(answer(q));\n", "        result = Ok(answer(q));\n        notify(q);\n", 1),
    )
    .unwrap();
    git(p, &["commit", "-q", "-a", "-m", "fix(cas-later): notify once queued"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_) => {}
        other => panic!("a delivered file a later merge only extended is not dropped: {other:?}"),
    }
}

/// A target-sync merge with no task-attributed content must remain
/// fail-closed; the presence of a merge commit alone is not delivery.
#[test]
fn merge_tip_without_task_content_still_rejects_delivery_cas_f7c8() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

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

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let req = base_req(&task.id);
    match run_factory_branch_merge_gate(&task, &req, "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(
                message.contains("DELIVERY CONTENT UNVERIFIABLE"),
                "{message}"
            );
        }
        other => panic!("an empty target-sync delivery must reject, got {other:?}"),
    }
    let window = window_at(0, "task work cycle");
    assert!(matches!(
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
        MergeStateGateOutcome::Reject(_)
    ));
}

/// cas-f0a6 fixture: `epic` carries a merged worker anchor that touched
/// only `hub.ts`; `main` then changed `view.snap`, and the epic synced
/// main afterwards. The supervisor checkout sits on `main`. Returns
/// (dir, anchor).
fn merged_anchor_with_foreign_snapshot_change() -> (TempDir, String) {
    let dir = init_factory_repo_with_parent("worker", "main");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("view.snap"), "v1\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "seed snapshot"]);
    git(p, &["checkout", "-q", "-b", "epic"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "epic"]);
    std::fs::write(p.join("hub.ts"), "export const hub = 1;\n").unwrap();
    git(p, &["add", "hub.ts"]);
    git(p, &["commit", "-q", "-m", "feat: hub (cas-test1)"]);
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "epic"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "merge worker"]);
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("view.snap"), "v2\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "unrelated snapshot update on main"]);
    git(p, &["checkout", "-q", "epic"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync main"]);
    git(p, &["checkout", "-q", "main"]);
    (dir, anchor)
}

/// cas-f0a6: closing a merged anchor without commit_receipt used to pair
/// the anchor with `merge-base(checkout HEAD, target)` and, with no
/// attributed paths, demand approval for main's unrelated snapshot change.
#[test]
fn merged_anchor_close_ignores_foreign_snapshot_change_cas_f0a6() {
    let (dir, anchor) = merged_anchor_with_foreign_snapshot_change();
    let p = dir.path();

    // The old range really did sweep in the foreign snapshot, backwards.
    let old_base = git_merge_base(p, "HEAD", "epic").expect("merge base");
    assert!(
        snapshot_approval::rejection(p, Some(&old_base), Some(&anchor), &[], "", "cas-test1", "mcp__cas__")
            .is_some_and(|error| error.contains("view.snap")),
        "fixture must reproduce the false SNAPSHOT APPROVAL REQUIRED"
    );

    // Attribution now walks the merged anchor, not the checkout HEAD.
    let mut window = window_at(0, "task work cycle");
    window.supervisor_override_reason = Some("supervisor close of merged anchor".into());
    let paths = task_attribution::paths(p, "epic", &window, Some(&anchor))
        .expect("anchor attribution");
    assert_eq!(paths, vec!["hub.ts".to_string()]);
    let base = task_attribution::delivery_base(p, "epic", &window, Some(&anchor));
    let range = snapshot_gate_range(p, "epic", base.as_deref(), Some(&anchor), false, true)
        .expect("code delivery is gated");
    assert_eq!(
        snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &paths, "", "cas-test1", "mcp__cas__"),
        None
    );

    // Even with no attribution at all, a merged tip adds nothing beyond
    // its target, so there is nothing unattributed to approve.
    let range = snapshot_gate_range(p, "epic", None, Some(&anchor), false, true)
        .expect("code delivery is gated");
    assert_eq!(range.base.as_deref(), Some(anchor.as_str()));
    assert_eq!(
        snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &[], "", "cas-test1", "mcp__cas__"),
        None
    );
}

/// cas-f0a6: the fix must not hide a snapshot the delivery really changed,
/// whether attributed or measured from an unmerged tip; a no-code task
/// with no attributed paths is not gated at all.
#[test]
fn snapshot_change_in_delivery_still_requires_approval_cas_f0a6() {
    let (dir, _) = merged_anchor_with_foreign_snapshot_change();
    let p = dir.path();
    git(p, &["checkout", "-q", "-B", "factory/snapper", "epic"]);
    std::fs::write(p.join("view.snap"), "v3\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "feat: regenerate view (cas-test1)"]);
    let tip = rev_parse_local(p, "HEAD");

    // Unmerged tip, no attribution: its own range carries the snapshot.
    let range = snapshot_gate_range(p, "epic", None, Some(&tip), false, true).unwrap();
    let error = snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &[], "", "cas-test1", "mcp__cas__")
        .expect("an unapproved snapshot change must be refused");
    assert!(error.contains("view.snap"), "{error}");

    // Merged anchor attributed through the anchor receipt: still gated.
    git(p, &["checkout", "-q", "epic"]);
    git(p, &["merge", "-q", "--no-ff", "factory/snapper", "-m", "merge snapper"]);
    let mut window = window_at(0, "task work cycle");
    window.supervisor_override_reason = Some("supervisor close of merged anchor".into());
    let paths = task_attribution::paths(p, "epic", &window, Some(&tip)).unwrap();
    assert_eq!(paths, vec!["view.snap".to_string()]);
    let base = task_attribution::delivery_base(p, "epic", &window, Some(&tip));
    let range = snapshot_gate_range(p, "epic", base.as_deref(), Some(&tip), false, true).unwrap();
    let error = snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &paths, "", "cas-test1", "mcp__cas__")
        .expect("a merged anchor that changed a snapshot still needs approval");
    assert!(error.contains("view.snap"), "{error}");

}

/// cas-f0a6 (cas-5c7a repro): a no-code close, or a close with no
/// receipt, no merged anchor and no worker checkout, attributes no diff.
/// The supervisor checkout here sits on `epic`, whose snapshot differs
/// from the task's `main` target; the old fallback demanded approval.
#[test]
fn no_code_or_anchorless_close_attributes_no_snapshot_diff_cas_f0a6() {
    let (dir, _) = merged_anchor_with_foreign_snapshot_change();
    let p = dir.path();
    git(p, &["checkout", "-q", "epic"]);
    std::fs::write(p.join("view.snap"), "epic-only\n").unwrap();
    git(p, &["add", "view.snap"]);
    git(p, &["commit", "-q", "-m", "epic snapshot change by another task"]);
    let head = rev_parse_local(p, "HEAD");

    // The old fallback measured the supervisor HEAD against `main`.
    let old_base = git_merge_base(p, "HEAD", "main").expect("merge base");
    assert!(
        snapshot_approval::rejection(p, Some(&old_base), Some(&head), &[], "", "cas-5c7a", "mcp__cas__")
            .is_some_and(|error| error.contains("view.snap")),
        "fixture must reproduce the cas-5c7a false SNAPSHOT APPROVAL REQUIRED"
    );

    // No-code: never gated, even with an attributable-looking base.
    assert_eq!(snapshot_gate_range(p, "main", None, Some(&head), true, true), None);
    assert_eq!(snapshot_gate_range(p, "main", Some(&old_base), Some(&head), true, true), None);
    // Code task closed with no receipt, anchor or worker checkout: the
    // HEAD is not this task's delivery, so nothing is attributed.
    assert_eq!(snapshot_gate_range(p, "main", None, Some(&head), false, false), None);
    assert_eq!(snapshot_gate_range(p, "main", Some(&old_base), Some(&head), false, false), None);
    // The same HEAD as a real task delivery is still gated.
    let range = snapshot_gate_range(p, "main", None, Some(&head), false, true).unwrap();
    assert!(
        snapshot_approval::rejection(p, range.base.as_deref(), range.tip.as_deref(), &[], "", "cas-5c7a", "mcp__cas__")
            .is_some()
    );
}

/// cas-b412 / cas-f2eb: a fix committed inside a merge resolution has no
/// task-attributed non-merge commit, so content proof cannot decide and
/// the close fails closed. A live supervisor's `reviewed-content:` review
/// naming the delivery commit settles it with an audited decision; a
/// review naming an unrelated commit or no commit is refused.
#[test]
fn reviewed_content_settles_undecidable_merge_resolution_delivery_cas_b412() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "// target\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance integration target"]);
    let unrelated = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "--no-commit", "main"]);
    std::fs::write(p.join("fix.rs"), "// round-2 fix\n").unwrap();
    git(p, &["add", "fix.rs"]);
    git(p, &["commit", "-q", "-m", "merge main; round-2 fix in the resolution"]);
    let merge_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    // Edited while landing, so the landing merge itself proves nothing.
    git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/worker"]);
    std::fs::write(p.join("target.rs"), "// target, edited while landing\n").unwrap();
    git(p, &["commit", "-qam", "ship delivery"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip.clone());
    let req = base_req(&task.id);
    let gate = |reason: Option<String>| {
        let mut window = window_at(0, "task work cycle");
        window.supervisor_override_reason = reason;
        run_factory_branch_merge_gate_with_attribution(
            &task,
            &req,
            "main",
            p,
            TaskCommitAttribution {
                receipt: None,
                window: Some(&window),
            },
        )
    };

    match gate(None) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT UNVERIFIABLE"), "{message}");
            assert!(message.contains("reviewed-content:"), "{message}");
        }
        other => panic!("an undecidable delivery must fail closed, got {other:?}"),
    }
    match gate(Some(format!(
        "reviewed-content: {} -- fix.rs is in the merge resolution and on main",
        &merge_tip[..12]
    ))) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains("reviewed delivery content accepted"), "{note}");
            assert!(note.contains(&merge_tip), "{note}");
            assert!(note.contains("fix.rs is in the merge resolution"), "{note}");
        }
        other => panic!("a reviewed merge-resolution delivery must close, got {other:?}"),
    }
    match gate(Some(format!("reviewed-content: {unrelated} -- wrong commit"))) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY REVIEW REJECTED"), "{message}");
        }
        other => panic!("a commit outside the delivery must be refused, got {other:?}"),
    }
    match gate(Some("reviewed-content: looked at it, fine".to_string())) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY REVIEW REJECTED"), "{message}");
        }
        other => panic!("a narrative without commits must be refused, got {other:?}"),
    }
}

/// GH #1018: the task's unnamed content commit becomes target-reachable
/// after the worker's target-sync merge ships. The recorded merge tip and
/// current work window must still prove its non-merge content.
#[test]
fn shipped_unnamed_content_under_merge_tip_closes_gh_1018() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    commit_file_at(p, "delivered.rs", "// shipped\n", "2026-08-04T12:00:00Z");
    git(p, &["checkout", "-q", "main"]);
    commit_file_at(p, "target.rs", "// target\n", "2026-08-04T12:01:00Z");
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync target"]);
    let merge_tip = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "ship delivery"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(merge_tip);
    let mut window = window_at(1_700_000_000, "task work cycle");
    window.not_before = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let req = base_req(&task.id);
    assert!(matches!(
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
        MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)
    ));
}

