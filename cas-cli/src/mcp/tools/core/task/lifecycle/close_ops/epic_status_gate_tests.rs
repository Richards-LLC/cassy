//! cas-8f8f: per-child branch merge-state report + epic-close gate.
//!
//! Layered on top of the cas-95ce per-task gate. The report
//! rendering is a pure function of `Vec<EpicChildBranchStatus>`,
//! and the gate is a thin filter on top of `collect_epic_branch_statuses`
//! that rejects when any child has stranded factory commits.
//! Bypass-immunity is structural (the gate signature does not consume
//! supervisor_override), and this gate runs before the review queue
//! transition — same shape as cas-95ce.
use super::*;
use crate::bounded_process::Command;
use tempfile::TempDir;

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@test")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@test")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn epic_git_stdout(dir: &std::path::Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout)
        .expect("git output must be utf-8")
        .trim()
        .to_string()
}

/// Set up a tempdir git repo where `main` is the seed and each
/// of `workers` has a `factory/<name>` branch with `commits_per`
/// additive commits beyond `main`. Returns the tempdir handle.
fn init_epic_repo(workers_with_strands: &[(&str, usize)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    for (worker, n) in workers_with_strands {
        git(p, &["checkout", "-q", "-b", &format!("factory/{worker}")]);
        for i in 0..*n {
            let fname = format!("{worker}-{i}.rs");
            std::fs::write(p.join(&fname), format!("// {worker} {i}\n")).unwrap();
            git(p, &["add", &fname]);
            git(p, &["commit", "-q", "-m", &format!("feat: {fname}")]);
        }
        git(p, &["checkout", "-q", "main"]);
    }
    dir
}

fn child(id: &str, status: TaskStatus, assignee: Option<&str>) -> Task {
    let parked_branch = assignee.map(|name| format!("factory/{name}"));
    let mut task = Task {
        id: id.to_string(),
        title: format!("child {id}"),
        status,
        assignee: assignee.map(str::to_string),
        ..Default::default()
    };
    task.deliverables.parked_branch = parked_branch;
    task
}

fn epic(id: &str) -> Task {
    Task {
        id: id.to_string(),
        title: format!("epic {id}"),
        status: TaskStatus::InProgress,
        task_type: TaskType::Epic,
        ..Default::default()
    }
}

fn base_req(id: &str) -> TaskCloseRequest {
    TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: id.to_string(),
        reason: None,
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }
}

#[test]
fn epic_status_summary_pages_children_without_content_proof() {
    let dir = init_epic_repo(&[("alpha", 1), ("bravo", 1), ("charlie", 1)]);
    let subtasks = vec![
        child("cas-c1", TaskStatus::Closed, Some("alpha")),
        child("cas-c2", TaskStatus::Closed, Some("bravo")),
        child("cas-c3", TaskStatus::Closed, Some("charlie")),
    ];

    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        dir.path(),
        EpicStatusOptions {
            offset: 1,
            limit: Some(1),
            summary: true,
            budget: EPIC_STATUS_BUDGET,
        },
    );

    assert_eq!(collection.total_children, 3);
    assert_eq!(collection.offset, 1);
    assert_eq!(collection.requested_limit, Some(1));
    assert!(collection.summary);
    assert!(!collection.budget_exhausted);
    assert_eq!(collection.statuses.len(), 1);
    assert_eq!(collection.statuses[0].task_id, "cas-c2");
    assert!(collection.statuses[0].merge_evidence_note.is_none());
    assert!(collection.statuses[0].content_check_error.is_none());

    let report = render_epic_status_collection("cas-epic", "main", &collection, &[], &[], false);
    assert!(report.contains("View: summary (ancestry-only; delivery-content proofs omitted)"));
    assert!(report.contains("Page: children 2–2 of 3 (1 before, 1 after not shown)"));
}

#[test]
fn epic_status_budget_guard_labels_unchecked_children() {
    let dir = init_epic_repo(&[("alpha", 0)]);
    let subtasks = vec![
        child("cas-c1", TaskStatus::Closed, Some("alpha")),
        child("cas-c2", TaskStatus::Closed, Some("missing")),
    ];
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        dir.path(),
        EpicStatusOptions {
            offset: 0,
            limit: None,
            summary: false,
            budget: std::time::Duration::ZERO,
        },
    );

    assert!(collection.statuses.is_empty());
    assert!(collection.budget_exhausted);
    let report = render_epic_status_collection("cas-epic", "main", &collection, &[], &[], false);
    assert!(report.contains("Partial result"));
    assert!(report.contains("2 child task(s) not checked"));

    // A retained-worktree scan can fail even when the child branch read
    // succeeded. Unknown local work must suppress that branch's all-clear.
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks[..1], "main", dir.path(), EpicStatusOptions::full_unbounded(),
    );
    for inventory_partial in [true, false] {
        let report = render_epic_status_collection(
            "cas-epic", "main", &collection, &[], &[], inventory_partial,
        );
        assert_eq!(
            report.contains("All child factory branches are merged"),
            !inventory_partial,
            "unknown inventory must not claim all-clear: {report}",
        );
    }
}

#[test]
fn epic_status_summary_scales_to_60_children() {
    let workers: Vec<(&str, usize)> = (0..60)
        .map(|index| {
            (
                Box::leak(format!("worker-{index}").into_boxed_str()) as &str,
                1,
            )
        })
        .collect();
    let dir = init_epic_repo(&workers);
    let subtasks: Vec<Task> = workers
        .iter()
        .enumerate()
        .map(|(index, (worker, _))| {
            child(&format!("cas-c{index}"), TaskStatus::Closed, Some(worker))
        })
        .collect();
    let started = std::time::Instant::now();
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        dir.path(),
        EpicStatusOptions {
            offset: 0,
            limit: None,
            summary: true,
            budget: EPIC_STATUS_BUDGET,
        },
    );

    assert_eq!(collection.statuses.len(), 60);
    assert!(!collection.budget_exhausted);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "60-child summary took {:?}",
        started.elapsed()
    );
}

#[test]
fn epic_status_full_view_budget_stays_bounded_for_60_children() {
    let workers: Vec<(&str, usize)> = (0..60)
        .map(|index| {
            (
                Box::leak(format!("anchored-worker-{index}").into_boxed_str()) as &str,
                1,
            )
        })
        .collect();
    let dir = init_epic_repo(&workers);
    let subtasks: Vec<Task> = workers
        .iter()
        .enumerate()
        .map(|(index, (worker, _))| {
            let mut task = child(
                &format!("cas-anchored-{index}"),
                TaskStatus::Closed,
                Some(worker),
            );
            task.deliverables.factory_branch_anchor = Some(epic_git_stdout(
                dir.path(),
                &["rev-parse", &format!("factory/{worker}")],
            ));
            task
        })
        .collect();
    let started = std::time::Instant::now();
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        dir.path(),
        EpicStatusOptions {
            offset: 0,
            limit: None,
            summary: false,
            budget: EPIC_STATUS_BUDGET,
        },
    );

    assert!(collection.budget_exhausted || collection.statuses.len() == 60);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "60-child full view exceeded the MCP safety budget: {:?}",
        started.elapsed()
    );
    if collection.budget_exhausted {
        let report = render_epic_status_collection("cas-epic", "main", &collection, &[], &[], false);
        assert!(report.contains("Partial result"));
        assert!(report.contains("not checked"));
    }
}

/// An epic lane with `children` closed children, each merged into the
/// lane from a reusable worker lane that later moved on to other work,
/// as a real burn-down epic looks after its last child closes. With
/// `released`, the lane is merged into `main`.
fn released_epic_fixture(children: usize, released: bool) -> (TempDir, Vec<Task>) {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let lane = "epic/released-cas-0a27";
    git(p, &["branch", lane, "main"]);
    let workers = 8;
    for worker in 0..workers {
        git(p, &["branch", &format!("factory/w{worker}"), lane]);
    }
    let mut subtasks = Vec::new();
    for index in 0..children {
        let worker = format!("w{}", index % workers);
        let branch = format!("factory/{worker}");
        git(p, &["checkout", "-q", &branch]);
        let file = format!("child-{index}.rs");
        std::fs::write(p.join(&file), format!("// child {index}\n")).unwrap();
        git(p, &["add", &file]);
        git(p, &["commit", "-q", "-m", &format!("feat: child {index}")]);
        let anchor = epic_git_stdout(p, &["rev-parse", "HEAD"]);
        git(p, &["checkout", "-q", lane]);
        git(p, &["merge", "-q", "--no-ff", "-m", &format!("merge child {index}"), &branch]);
        let mut task = child(&format!("cas-rel-{index}"), TaskStatus::Closed, Some(&worker));
        task.deliverables.factory_branch_anchor = Some(anchor);
        subtasks.push(task);
    }
    // The reused lanes carry later, unrelated work past the epic.
    for worker in 0..workers {
        git(p, &["checkout", "-q", &format!("factory/w{worker}")]);
        let file = format!("later-{worker}.rs");
        std::fs::write(p.join(&file), "// later work\n").unwrap();
        git(p, &["add", &file]);
        git(p, &["commit", "-q", "-m", "feat: a later task"]);
    }
    git(p, &["checkout", "-q", "main"]);
    if released {
        git(p, &["merge", "-q", "--no-ff", "-m", "release", lane]);
    }
    (dir, subtasks)
}

/// cas-0a27: closing the released v41 epic proved about one child per
/// attempt in the 8 s budget. A released lane proves every closed child
/// with one ancestry check: a 40-child epic closes in one attempt, well
/// inside the budget, with each child's evidence recorded.
#[test]
fn released_epic_closes_in_one_attempt_with_every_child_proven_cas_0a27() {
    let (dir, subtasks) = released_epic_fixture(40, true);
    let task = epic("cas-rel-epic");
    let req = base_req(&task.id);
    let started = std::time::Instant::now();
    let outcome = run_epic_close_merge_gate(
        &task,
        &req,
        "epic/released-cas-0a27",
        dir.path(),
        &subtasks,
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(outcome, EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)),
        "a released 40-child epic must close in one attempt: {outcome:?}"
    );
    assert!(
        elapsed < EPIC_CLOSE_GATE_BUDGET / 4,
        "40 released children took {elapsed:?} of the {EPIC_CLOSE_GATE_BUDGET:?} budget"
    );

    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "epic/released-cas-0a27",
        dir.path(),
        EpicStatusOptions {
            offset: 0,
            limit: None,
            summary: false,
            budget: EPIC_CLOSE_GATE_BUDGET,
        },
    );
    assert!(!collection.budget_exhausted);
    assert_eq!(collection.statuses.len(), 40);
    for status in &collection.statuses {
        assert!(!status.blocks_epic_close(), "{status:?}");
        let note = status.merge_evidence_note.as_deref().unwrap_or_default();
        assert!(
            note.contains("is released") && note.contains("is an ancestor of `main`"),
            "{note}"
        );
    }
}

/// cas-0a27: an unreleased lane keeps the per-child proof, and an open
/// child of a released lane is still measured, not waved through.
#[test]
fn unreleased_epic_keeps_per_child_proofs_cas_0a27() {
    let (dir, mut subtasks) = released_epic_fixture(4, false);
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "epic/released-cas-0a27",
        dir.path(),
        EpicStatusOptions::full_unbounded(),
    );
    assert_eq!(collection.statuses.len(), 4);
    for status in &collection.statuses {
        assert!(!status.blocks_epic_close(), "{status:?}");
        assert!(
            !status
                .merge_evidence_note
                .as_deref()
                .unwrap_or_default()
                .contains("is released"),
            "{status:?}"
        );
    }

    // Released lane, but one child is still in progress with unmerged
    // work on its lane: it is measured and blocks.
    let (dir, _) = released_epic_fixture(0, true);
    let p = dir.path();
    git(p, &["checkout", "-q", "-b", "factory/open-worker", "main"]);
    std::fs::write(p.join("open.rs"), "// unmerged\n").unwrap();
    git(p, &["add", "open.rs"]);
    git(p, &["commit", "-q", "-m", "feat: open work"]);
    git(p, &["checkout", "-q", "main"]);
    subtasks = vec![child("cas-rel-open", TaskStatus::InProgress, Some("open-worker"))];
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks,
        "epic/released-cas-0a27",
        p,
        EpicStatusOptions::full_unbounded(),
    );
    assert!(collection.statuses[0].blocks_epic_close(), "{:?}", collection.statuses[0]);
}

#[test]
fn epic_close_gate_50_children_stays_below_mcp_deadline_cas_9f64() {
    let workers: Vec<String> = (0..50)
        .map(|index| format!("close-worker-{index}"))
        .collect();
    // The gate scales with child branches, not distinct commit objects.
    // Reuse one stranded commit so a busy full-suite run does not spend
    // its setup budget creating 50 commits before exercising the gate.
    let dir = init_epic_repo(&[("close-shared", 1)]);
    for worker in &workers {
        git(
            dir.path(),
            &[
                "branch",
                &format!("factory/{worker}"),
                "factory/close-shared",
            ],
        );
    }
    let subtasks: Vec<Task> = workers
        .iter()
        .enumerate()
        .map(|(index, worker)| {
            let mut task = child(
                &format!("cas-close-child-{index}"),
                TaskStatus::Closed,
                Some(worker),
            );
            task.deliverables.factory_branch_anchor = Some(epic_git_stdout(
                dir.path(),
                &["rev-parse", &format!("factory/{worker}")],
            ));
            task
        })
        .collect();
    let task = epic("cas-close-large");
    let req = base_req(&task.id);
    let started = std::time::Instant::now();
    let outcome = run_epic_close_merge_gate(&task, &req, "main", dir.path(), &subtasks);
    let elapsed = started.elapsed();

    // A Git subprocess already in flight can finish just after the 8s
    // deadline on a loaded host. The gate must still reject without a
    // close mutation and finish well before the MCP request deadline.
    assert!(
        elapsed < EPIC_CLOSE_GATE_BUDGET + std::time::Duration::from_secs(2),
        "50-child close gate exceeded the budget plus scheduling slack: {elapsed:?}"
    );
    assert!(
        matches!(
            outcome,
            EpicCloseGateOutcome::Reject(_) | EpicCloseGateOutcome::Incomplete(_)
        ),
        "synthetic stranded children must fail closed, got {outcome:?}"
    );
}

#[test]
fn epic_close_gate_reports_unchecked_children_when_budget_expires() {
    let dir = init_epic_repo(&[]);
    let subtasks: Vec<Task> = (0..3)
        .map(|index| {
            child(
                &format!("cas-partial-child-{index}"),
                TaskStatus::Closed,
                None,
            )
        })
        .collect();
    let task = epic("cas-partial-epic");
    let req = base_req(&task.id);

    let outcome = run_epic_close_merge_gate_with_budget(
        &task,
        &req,
        "main",
        dir.path(),
        &subtasks,
        std::time::Duration::ZERO,
    );

    match outcome {
        EpicCloseGateOutcome::Incomplete(message) => {
            assert!(message.contains("cas-partial-child-0"));
            assert!(message.contains("cas-partial-child-1"));
            assert!(message.contains("cas-partial-child-2"));
        }
        other => panic!("expired close budget must fail closed, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn epic_override_budget_bounds_missing_anchor_fetch_cas_9069() {
    use std::os::unix::fs::PermissionsExt;
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let helper = p.join("slow-upload-pack");
    std::fs::write(&helper, "#!/bin/sh\nsleep 2\nexit 1\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(p, &["remote", "add", "origin", p.to_str().unwrap()]);
    git(
        p,
        &[
            "config",
            "remote.origin.uploadpack",
            helper.to_str().unwrap(),
        ],
    );
    let children: Vec<_> = (0..139)
        .map(|index| {
            let mut task = child(
                &format!("cas-missing-{index}"),
                TaskStatus::Closed,
                Some("deleted"),
            );
            task.deliverables.factory_branch_anchor = Some(format!("{:040x}", index + 1));
            task
        })
        .collect();
    let task = epic("cas-override-missing");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("inspected all terminal child deliveries".into());
    let started = std::time::Instant::now();
    let outcome = run_epic_close_merge_gate_with_budget(
        &task,
        &req,
        "main",
        p,
        &children,
        std::time::Duration::from_millis(100),
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "fetch escaped close budget: {:?}",
        started.elapsed()
    );
    match outcome {
        EpicCloseGateOutcome::Incomplete(message) => {
            assert!(message.contains("checked 0 of 139"), "{message}");
            for task in children {
                assert!(
                    message.contains(&format!("  - {}\n", task.id)),
                    "missing unchecked {}",
                    task.id
                );
            }
        }
        other => panic!("unfinished fetch must leave children unchecked: {other:?}"),
    }
}

#[test]
fn epic_override_budget_bounds_reanchor_scan_cas_9069() {
    let _cap = epic_measurement::test_load::Guard::new(
        std::time::Duration::ZERO, std::time::Duration::from_millis(100),
    );
    let dir = init_epic_repo(&[("squashed", 1)]);
    let p = dir.path();
    let anchor = epic_git_stdout(p, &["rev-parse", "factory/squashed"]);
    let tree = epic_git_stdout(p, &["rev-parse", "main^{tree}"]);
    let mut tip = epic_git_stdout(p, &["rev-parse", "main"]);
    // Keep the delivered path absent across a long target history. The
    // lane was recycled at main, so reconciliation scans for a squash.
    for _ in 0..100 {
        let output = Command::new("git")
            .args([
                "commit-tree",
                &tree,
                "-p",
                &tip,
                "-m",
                "unrelated evolution",
            ])
            .current_dir(p)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@test")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@test")
            .output()
            .unwrap();
        assert!(output.status.success());
        tip = String::from_utf8(output.stdout).unwrap().trim().to_string();
    }
    git(p, &["update-ref", "refs/heads/main", &tip]);
    git(p, &["branch", "-f", "factory/squashed", &tip]);
    let mut children: Vec<_> = (0..139)
        .map(|index| {
            child(
                &format!("cas-scan-{index}"),
                TaskStatus::Closed,
                Some("deleted"),
            )
        })
        .collect();
    children[0].assignee = Some("squashed".into());
    children[0].deliverables.parked_branch = Some("factory/squashed".into());
    children[0].deliverables.factory_branch_anchor = Some(anchor);
    let task = epic("cas-override-scan");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("inspected terminal child delivery history".into());
    let started = std::time::Instant::now();
    let outcome = run_epic_close_merge_gate_with_budget(
        &task,
        &req,
        "main",
        p,
        &children,
        std::time::Duration::from_millis(100),
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "scan escaped close budget: {:?}",
        started.elapsed()
    );
    match outcome {
        EpicCloseGateOutcome::Incomplete(message) => {
            for child in children {
                assert!(
                    message.contains(&format!("  - {}\n", child.id)),
                    "missing unchecked {}",
                    child.id
                );
            }
        }
        other => panic!("unfinished proof must leave children unchecked: {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn epic_override_budget_bounds_stranded_audit_cas_9069() {
    use std::os::unix::fs::PermissionsExt;
    let dir = init_epic_repo(&[("stranded", 1)]);
    let p = dir.path();
    let helper = p.join("slow-upload-pack");
    std::fs::write(&helper, "#!/bin/sh\nsleep 5\nexit 1\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(p, &["remote", "add", "origin", p.to_str().unwrap()]);
    git(
        p,
        &[
            "config",
            "remote.origin.uploadpack",
            helper.to_str().unwrap(),
        ],
    );
    let mut children: Vec<_> = (0..139)
        .map(|index| {
            let mut task = child(
                &format!("cas-audit-{index}"),
                TaskStatus::Closed,
                Some("deleted"),
            );
            task.deliverables.factory_branch_anchor = Some(format!("{:040x}", index + 1));
            task
        })
        .collect();
    children[0] = child("cas-audit-0", TaskStatus::Closed, Some("stranded"));
    let task = epic("cas-override-audit");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.stranded_branch_override = Some("inspected terminal child deliveries against main".into());
    let started = std::time::Instant::now();
    let outcome = run_epic_close_merge_gate_with_budget(
        &task,
        &req,
        "main",
        p,
        &children,
        std::time::Duration::from_secs(2),
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "partial stranded gate escaped budget: {:?}",
        started.elapsed()
    );
    match outcome {
        EpicCloseGateOutcome::Reject(message) => {
            // A measured blocker is still mandatory for the ordinary
            // override. The distinct stranded override records this
            // whole output, including every child left unmeasured.
            assert!(message.contains("cas-audit-0"));
            let unchecked = message
                .split("Child task(s) not checked:")
                .nth(1)
                .expect("partial rejection must audit unchecked children");
            assert!(!unchecked.contains("  - cas-audit-0\n"));
            for child in children.iter().skip(1) {
                assert!(
                    unchecked
                        .lines()
                        .any(|line| line == format!("  - {}", child.id)),
                    "missing unchecked {}",
                    child.id
                );
            }
        }
        other => panic!("measured stranded child must still block ordinary override: {other:?}"),
    }
}

/// Build `count` closed children spread over `lanes` worker lanes, each
/// with its own delivery commit as anchor, and merge every lane to main.
fn merged_epic_children(p: &std::path::Path, count: usize, lanes: usize) -> Vec<Task> {
    let mut subtasks = Vec::new();
    for lane in 0..lanes {
        let worker = format!("lane-{lane}");
        git(p, &["checkout", "-q", "-b", &format!("factory/{worker}"), "main"]);
        for index in (lane..count).step_by(lanes) {
            let file = format!("child-{index:03}.txt");
            std::fs::write(p.join(&file), format!("child {index}\n")).unwrap();
            git(p, &["add", &file]);
            git(p, &["commit", "-q", "-m", &format!("feat: child {index}")]);
            let mut task = child(
                &format!("cas-big-{index:03}"),
                TaskStatus::Closed,
                Some(&worker),
            );
            task.deliverables.factory_branch_anchor =
                Some(epic_git_stdout(p, &["rev-parse", "HEAD"]));
            subtasks.push(task);
        }
        git(p, &["checkout", "-q", "main"]);
        git(
            p,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                &format!("merge {worker}"),
                &format!("factory/{worker}"),
            ],
        );
    }
    subtasks.sort_by(|left, right| left.id.cmp(&right.id));
    subtasks
}

fn full_view(budget: std::time::Duration) -> EpicStatusOptions {
    EpicStatusOptions {
        offset: 0,
        limit: None,
        summary: false,
        budget,
    }
}

#[test]
fn epic_child_cost_above_budget_makes_progress_cas_4151() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let delivered = merged_epic_children(p, 1, 1).pop().unwrap();
    let children = (0..4).map(|index| {
        let mut child = delivered.clone();
        child.id = format!("cas-cost-{index}");
        child
    }).collect::<Vec<_>>();
    let _load = epic_measurement::test_load::Guard::new(
        std::time::Duration::from_millis(150),
        EPIC_CHILD_PROOF_CAP,
    );
    for expected in 1..=children.len() {
        let started = std::time::Instant::now();
        let result = collect_epic_branch_statuses_with_options(
            &children, "main", p, full_view(std::time::Duration::from_millis(100)),
        );
        assert_eq!(result.statuses.len(), expected, "each call must finish one expensive child");
        assert_eq!(result.reused_verdicts, expected - 1);
        assert!(result.statuses.iter().all(|row| !row.blocks_epic_close()));
        assert!(started.elapsed() < EPIC_CLOSE_GATE_BUDGET + EPIC_CHILD_PROOF_CAP
            + std::time::Duration::from_secs(2));
    }
    let reused = collect_epic_branch_statuses_with_options(
        &children, "main", p, full_view(std::time::Duration::ZERO),
    );
    assert_eq!(reused.reused_verdicts, children.len());
    assert!(!reused.budget_exhausted);
}

#[test]
fn epic_child_hard_cap_discards_unfinished_proof_cas_4151() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let children = merged_epic_children(p, 1, 1);
    let started = std::time::Instant::now();
    {
        let _load = epic_measurement::test_load::Guard::new(
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(50),
        );
        let partial = collect_epic_branch_statuses_with_options(
            &children, "main", p, full_view(std::time::Duration::from_millis(20)),
        );
        assert!(partial.budget_exhausted);
        assert!(partial.statuses.is_empty(), "unfinished proof must stay unchecked");
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    let no_proof = collect_epic_branch_statuses_with_options(
        &children, "main", p, full_view(std::time::Duration::ZERO),
    );
    assert_eq!(no_proof.reused_verdicts, 0, "partial verdict must never be cached");
    assert!(no_proof.statuses.is_empty());
    let retry = collect_epic_branch_statuses_with_options(
        &children, "main", p, full_view(std::time::Duration::from_millis(20)),
    );
    assert_eq!(retry.statuses.len(), 1);
    assert!(!retry.statuses[0].blocks_epic_close());
    assert!(EPIC_CLOSE_GATE_BUDGET + EPIC_CHILD_PROOF_CAP < std::time::Duration::from_secs(55));
    assert!(EPIC_STATUS_BUDGET < EPIC_CHILD_PROOF_CAP);
}

/// cas-b412: v34 (cas-459b) had 141 children; every close retry restarted
/// at child zero and stopped in the same place, so the shipped epic could
/// never close. Verdicts proven by one attempt are reused by the next
/// without spending budget, so retries resume and the close completes.
#[test]
fn epic_close_gate_resumes_across_calls_for_150_children_cas_b412() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    // Every child deliberately costs more than the soft retry budget.
    // Distinct child IDs require 150 separately cached, complete proofs;
    // the first proof's hard cap prevents host load from starving retries.
    let delivered = merged_epic_children(p, 1, 1).pop().unwrap();
    let subtasks = (0..150).map(|index| {
        let mut child = delivered.clone();
        child.id = format!("cas-big-{index:03}");
        child
    }).collect::<Vec<_>>();
    let task = epic("cas-big-epic");
    let req = base_req(&task.id);

    // A budget far below the full proof cost forces partial attempts,
    // the same shape as the 8 s budget against the real 141-child epic.
    let budget = std::time::Duration::from_millis(20);
    let _load = epic_measurement::test_load::Guard::new(
        std::time::Duration::from_millis(30), EPIC_CHILD_PROOF_CAP,
    );
    let mut last_checked = 0usize;
    let mut partial_attempts = 0;
    let mut completed = false;
    let mut max_call = std::time::Duration::ZERO;
    for _ in 0..150 {
        let started = std::time::Instant::now();
        let outcome = run_epic_close_merge_gate_with_budget(&task, &req, "main", p, &subtasks, budget);
        let elapsed = started.elapsed();
        max_call = max_call.max(elapsed);
        assert!(elapsed < EPIC_CLOSE_GATE_BUDGET + EPIC_CHILD_PROOF_CAP
            + std::time::Duration::from_secs(2), "single call exceeded hard bound: {elapsed:?}");
        match outcome {
            EpicCloseGateOutcome::Incomplete(message) => {
                assert!(message.contains("EPIC CLOSE CHECK INCOMPLETE"), "{message}");
                let checked: usize = message
                    .split("checked ")
                    .nth(1)
                    .and_then(|rest| rest.split(' ').next())
                    .and_then(|number| number.parse().ok())
                    .expect("partial message names the checked count");
                assert!(
                    checked > last_checked,
                    "a retry must add proven progress: {checked} <= {last_checked}"
                );
                // Every child checked by earlier attempts is closed and
                // proven, so all of them are reused rather than re-proven.
                assert!(
                    message.contains(&format!("({last_checked} verdict(s) reused")),
                    "{message}"
                );
                last_checked = checked;
                partial_attempts += 1;
            }
            EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_) => {
                completed = true;
                break;
            }
            EpicCloseGateOutcome::Reject(message) => {
                panic!("merged children must never reject: {message}")
            }
        }
    }
    assert!(
        completed,
        "150 merged children must close within bounded retries (stopped at {last_checked})"
    );
    assert!(partial_attempts >= 1, "the budget must force at least one partial attempt");
    eprintln!("cas-4151 injected child delay=30ms > soft budget=20ms; proved 150 children; partial calls={partial_attempts}; max call={max_call:?}");

    // Every verdict is now stored: even a zero budget completes, and the
    // reused verdicts are identical to a fresh unbounded proof.
    let reused = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        p,
        full_view(std::time::Duration::ZERO),
    );
    assert!(!reused.budget_exhausted);
    assert_eq!(reused.reused_verdicts, 150);
    assert_eq!(reused.statuses.len(), 150);
    assert!(reused.statuses.iter().all(|status| !status.blocks_epic_close()));
    assert!(matches!(
        run_epic_close_merge_gate_with_budget(
            &task,
            &req,
            "main",
            p,
            &subtasks,
            std::time::Duration::ZERO,
        ),
        EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)
    ));
}

/// cas-b412: a stored verdict is reused only for identical Git inputs. A
/// moved target, a moved lane or a non-terminal child is re-proven.
#[test]
fn epic_verdict_cache_invalidates_on_moved_refs_and_skips_active_children_cas_b412() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let mut subtasks = merged_epic_children(p, 6, 2);
    subtasks[5].status = TaskStatus::InProgress;

    let fresh = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        p,
        full_view(std::time::Duration::MAX),
    );
    assert_eq!(fresh.reused_verdicts, 0);
    let again = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        p,
        full_view(std::time::Duration::MAX),
    );
    assert_eq!(again.reused_verdicts, 5, "the active child is never cached");
    assert_eq!(again.statuses, fresh.statuses);

    // Moving lane-0 invalidates exactly the children measured on it.
    git(p, &["checkout", "-q", "factory/lane-0"]);
    std::fs::write(p.join("late.txt"), "late\n").unwrap();
    git(p, &["add", "late.txt"]);
    git(p, &["commit", "-q", "-m", "late lane work"]);
    git(p, &["checkout", "-q", "main"]);
    let after_lane = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        p,
        full_view(std::time::Duration::MAX),
    );
    assert_eq!(after_lane.reused_verdicts, 2, "only lane-1's closed children reuse");
    // The late lane commit is measured, not served from the cache: each
    // lane-0 child is re-proven and its own merged anchor excludes it.
    let lane_zero: Vec<_> = after_lane
        .statuses
        .iter()
        .filter(|status| status.assignee.as_deref() == Some("lane-0"))
        .collect();
    assert_eq!(lane_zero.len(), 3);
    assert!(lane_zero.iter().all(|status| status.merge_evidence_note.is_some()));
    assert!(lane_zero.iter().all(|status| !status.blocks_epic_close()));

    // Moving the target invalidates every child.
    std::fs::write(p.join("target.txt"), "target\n").unwrap();
    git(p, &["add", "target.txt"]);
    git(p, &["commit", "-q", "-m", "advance target"]);
    let after_target = collect_epic_branch_statuses_with_options(
        &subtasks,
        "main",
        p,
        full_view(std::time::Duration::ZERO),
    );
    assert_eq!(after_target.reused_verdicts, 0);
    assert!(after_target.budget_exhausted);
}

// --- collect_epic_branch_statuses ---------------------------------------

#[test]
fn factory_epic_status_returns_clean_report_when_all_merged() {
    // All workers fully merged → all children show 0 unmerged.
    let dir = init_epic_repo(&[("alpha", 0), ("bravo", 0)]);
    let subtasks = vec![
        child("cas-c1", TaskStatus::Closed, Some("alpha")),
        child("cas-c2", TaskStatus::Closed, Some("bravo")),
    ];
    let statuses = collect_epic_branch_statuses(&subtasks, "main", dir.path());
    assert_eq!(statuses.len(), 2);
    assert!(
        statuses.iter().all(|s| s.unmerged_count == 0),
        "all children should report 0 unmerged: {statuses:?}"
    );
    assert!(
        statuses.iter().all(|s| s.factory_branch.is_some()),
        "every child has an assignee → every row has a factory branch"
    );

    let report = render_epic_status_report("cas-epic", "main", &statuses);
    assert!(report.contains("Epic cas-epic"));
    assert!(report.contains("factory/alpha"));
    assert!(report.contains("factory/bravo"));
    assert!(
        report.contains("All child factory branches are merged"),
        "clean report must include the all-merged confirmation: {report}"
    );
}

#[test]
fn factory_epic_status_reports_unmerged_per_worker() {
    // Two of three workers carry stranded commits; alpha is clean.
    let dir = init_epic_repo(&[("alpha", 0), ("bravo", 2), ("charlie", 5)]);
    let subtasks = vec![
        child("cas-c1", TaskStatus::Closed, Some("alpha")),
        child("cas-c2", TaskStatus::Closed, Some("bravo")),
        child("cas-c3", TaskStatus::Closed, Some("charlie")),
    ];
    let statuses = collect_epic_branch_statuses(&subtasks, "main", dir.path());
    assert_eq!(statuses.len(), 3);

    let by_id: std::collections::HashMap<_, _> =
        statuses.iter().map(|s| (s.task_id.as_str(), s)).collect();
    assert_eq!(by_id["cas-c1"].unmerged_count, 0, "alpha is clean");
    assert_eq!(by_id["cas-c2"].unmerged_count, 2, "bravo has 2 stranded");
    assert_eq!(by_id["cas-c3"].unmerged_count, 5, "charlie has 5 stranded");

    // Each row with stranded commits must carry a non-None last_commit_unix
    // (the branch exists locally and has at least one commit).
    assert!(by_id["cas-c2"].last_commit_unix.is_some());
    assert!(by_id["cas-c3"].last_commit_unix.is_some());

    let report = render_epic_status_report("cas-epic", "main", &statuses);
    assert!(
        report.contains("2 child task(s) carry stranded factory commits"),
        "report must summarize stranded count = 2 (bravo + charlie): {report}"
    );
}

/// A former path-touch shortcut accepted an edit of the retained base
/// after an ours merge discarded the delivery. That is now a drop fence:
/// post-integration activity cannot revive ownership lost at integration.
#[test]
fn ancestor_anchor_lost_at_integration_stays_dropped_after_base_edit_cas_9eae1() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();

    std::fs::write(p.join("shared.rs"), "fn value() { base(); }\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "seed shared file"]);
    git(p, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(p.join("shared.rs"), "fn value() { worker_v1(); }\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(p, &["commit", "-q", "-m", "worker delivery"]);
    let anchor = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    // A merge commit carries the anchor in its second parent but resolves
    // the exact delivery hunk to an evolved implementation.
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-s",
            "ours",
            "factory/worker",
            "-m",
            "integrate evolved worker delivery",
        ],
    );
    std::fs::write(p.join("shared.rs"), "fn value() { worker_v2(); }\n").unwrap();
    git(p, &["add", "shared.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "refactor(cas-bbbb): evolve integrated worker delivery"],
    );

    assert!(
        git_commit_is_ancestor(p, &anchor, "main"),
        "precondition: the delivery anchor must be reachable from main"
    );
    assert_eq!(
        count_unmerged_against_targets(p, "factory/worker", "main"),
        Some(0),
        "precondition: the worker branch tip is an ancestor of main"
    );
    let mut task = child("cas-evolved", TaskStatus::Closed, Some("worker"));
    task.deliverables.factory_branch_anchor = Some(anchor);
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&task), "main", p);
    let row = &statuses[0];
    assert_eq!(row.dropped_paths, vec!["shared.rs".to_string()]);
    assert!(row.blocks_epic_close(), "later edits of the retained base cannot revive lost delivery: {row:?}");
}

/// A later task may retire an anchor's line, but a merge resolution or
/// an unattributed deletion must retain the dropped-content fence.
#[test]
fn ancestor_anchor_retirement_distinguishes_task_rewrite_from_merge_loss_cas_5993() {
    for mode in ["named", "closed-child", "merge", "unnamed", "body-only"] {
        let dir = init_epic_repo(&[]);
        let p = dir.path();
        let baseline = "pub fn baseline() {}\n";
        std::fs::write(p.join("shared.rs"), baseline).unwrap();
        git(p, &["add", "shared.rs"]);
        git(p, &["commit", "-q", "-m", "seed shared file"]);
        git(p, &["checkout", "-q", "-b", "factory/worker"]);
        std::fs::write(p.join("shared.rs"), format!("{baseline}pub fn delivered() {{}}\n")).unwrap();
        git(p, &["add", "shared.rs"]);
        git(p, &["commit", "-q", "-m", "feat(cas-aaaa): deliver helper"]);
        let anchor = epic_git_stdout(p, &["rev-parse", "HEAD"]);
        let removal = if mode == "merge" {
            git(p, &["checkout", "-q", "-b", "factory/parallel"]);
            std::fs::write(p.join("parallel.txt"), "parallel work\n").unwrap();
            git(p, &["add", "parallel.txt"]);
            git(p, &["commit", "-q", "-m", "parallel work"]);
            git(p, &["checkout", "-q", "main"]);
            git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
            git(p, &["merge", "-q", "--no-ff", "--no-commit", "factory/parallel"]);
            // Both parents keep the helper; only the merge resolution
            // removes it, even though its subject names another task.
            std::fs::write(p.join("shared.rs"), baseline).unwrap();
            git(p, &["add", "shared.rs"]);
            git(p, &["commit", "-q", "-m", "merge(cas-bbbb): discard helper"]);
            epic_git_stdout(p, &["rev-parse", "HEAD"])
        } else {
            // Same reused lane, ordinary task rewrite before integration.
            std::fs::write(p.join("shared.rs"), baseline).unwrap();
            git(p, &["add", "shared.rs"]);
            let subject = match mode {
                "named" => "refactor(cas-bbbb): retire obsolete helper",
                "body-only" => "refactor: retire helper\n\nRelated incident cas-bbbb",
                _ => "refactor: retire helper",
            };
            git(p, &["commit", "-q", "-m", subject]);
            let removal = epic_git_stdout(p, &["rev-parse", "HEAD"]);
            git(p, &["checkout", "-q", "main"]);
            git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
            removal
        };
        assert!(git_commit_is_ancestor(p, &anchor, "main"));
        let mut task = child("cas-aaaa", TaskStatus::Closed, Some("worker"));
        task.deliverables.factory_branch_anchor = Some(anchor);
        let mut children = vec![task];
        if mode == "closed-child" {
            let before = collect_epic_branch_statuses(&children, "main", p);
            assert!(!before[0].dropped_paths.is_empty(), "no later task authority yet");
            let mut later = child("cas-bbbb", TaskStatus::Closed, Some("worker"));
            later.deliverables.factory_branch_anchor = Some(removal.clone());
            children.push(later);
        }
        let statuses = collect_epic_branch_statuses(&children, "main", p);
        let row = &statuses[0];
        let report = render_epic_status_report("cas-epic", "main", &statuses);
        if matches!(mode, "named" | "closed-child") {
            assert!(row.dropped_paths.is_empty(), "{mode}: {report}");
            assert!(!row.blocks_epic_close(), "{mode}: {report}");
            let note = row.content_evolution_note.as_deref().expect("supersession evidence");
            // pin: informational audit must identify the actual retiring SHA and task.
            assert!(note.contains(&format!("anchor superseded by {removal} (cas-bbbb)")), "{mode}: {note}");
            assert!(!report.contains("content dropped"), "{mode}: {report}");
        } else {
            assert_eq!(row.dropped_paths, vec!["shared.rs".to_string()], "{mode}: {report}");
            assert!(row.blocks_epic_close(), "{mode}: {report}");
            assert!(report.contains("content dropped"), "{mode}: {report}");
        }
    }
}

#[test]
fn measured_negative_result_has_no_delivery_for_epic_merge_accounting_cas_6c50() {
    let dir = init_epic_repo(&[("experimenter", 1)]);
    let mut negative = child("cas-negative", TaskStatus::Closed, Some("experimenter"));
    negative.deliverables.factory_branch_anchor =
        resolve_branch_sha(dir.path(), "factory/experimenter");
    negative.deliverables.negative_result = Some(cas_types::NegativeResultEvidence {
        artifact_path: "/durable/cas-negative/measurement.json".to_string(),
        reference: "https://github.com/pippenz/cas/pull/242".to_string(),
        rationale: "experiment regressed; do not ship".to_string(),
        supervisor_id: "supervisor-1".to_string(),
        supervisor_name: "watchful-leopard".to_string(),
    });

    let statuses =
        collect_epic_branch_statuses(std::slice::from_ref(&negative), "main", dir.path());
    assert_eq!(statuses[0].unmerged_count, 0);
    assert!(statuses[0].factory_branch.is_none());
    assert!(statuses[0].recorded_anchor.is_none());
    assert!(matches!(
        run_epic_close_merge_gate(
            &epic("cas-epic"),
            &base_req("cas-epic"),
            "main",
            dir.path(),
            &[negative],
        ),
        EpicCloseGateOutcome::Proceed
    ));
}

#[test]
fn cancelled_child_satisfies_epic_branch_close_gate_without_counting_delivery() {
    let dir = init_epic_repo(&[("cancelled-worker", 1)]);
    let mut cancelled = child(
        "cas-cancelled",
        TaskStatus::Cancelled,
        Some("cancelled-worker"),
    );
    cancelled.deliverables.factory_branch_anchor =
        resolve_branch_sha(dir.path(), "factory/cancelled-worker");
    cancelled.terminal_outcome = Some(cas_types::TaskTerminalOutcome::Cancelled {
        superseded_by: Some("https://github.com/example/repo/pull/258".into()),
    });

    assert!(!cancelled.counts_as_delivered());
    assert!(!cancelled.has_delivery_to_integrate());
    let statuses =
        collect_epic_branch_statuses(std::slice::from_ref(&cancelled), "main", dir.path());
    assert_eq!(statuses[0].unmerged_count, 0);
    assert!(statuses[0].factory_branch.is_none());
    assert!(statuses[0].recorded_anchor.is_none());
    assert!(matches!(
        run_epic_close_merge_gate(
            &epic("cas-epic"),
            &base_req("cas-epic"),
            "main",
            dir.path(),
            &[cancelled],
        ),
        EpicCloseGateOutcome::Proceed
    ));
}

// --- cas-2a99 (GH #131): dual-ref reads + spawn-base-aware anchor proof --
//
// Incident shape: a child's work merged into the epic, then the worker shut
// down and its worktree cleanup deleted the local `factory/<worker>` ref.
// `origin/factory/<worker>` still named the exact merged tip, yet the row
// reported stranded commits and the report threatened a close hard-block.

/// Give `p` a real `origin` remote (a bare repo in `bare`) so
/// `origin/<branch>` remote-tracking refs exist for the dual-ref read and
/// for trunk classification.
fn add_origin(p: &std::path::Path, bare: &std::path::Path) {
    git(bare, &["init", "-q", "--bare"]);
    git(p, &["remote", "add", "origin", bare.to_str().unwrap()]);
}

/// Commit `name` on the current branch of `p` and return its SHA.
fn commit_returning_sha(p: &std::path::Path, name: &str, body: &str) -> String {
    std::fs::write(p.join(name), body).unwrap();
    git(p, &["add", name]);
    git(p, &["commit", "-q", "-m", &format!("commit {name}")]);
    epic_git_stdout(p, &["rev-parse", "HEAD"])
}

#[test]
fn merged_child_with_deleted_local_ref_reads_origin_and_reports_zero() {
    // AC1: local factory ref gone, origin ref present and merged → the row
    // must report 0 unmerged, must NAME the ref it read, and must not
    // produce a hard-block footer.
    let dir = tempfile::tempdir().unwrap();
    let bare = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    commit_returning_sha(p, "seed.txt", "seed\n");
    add_origin(p, bare.path());
    git(p, &["push", "-q", "origin", "main"]);

    git(p, &["checkout", "-q", "-b", "epic/x"]);
    git(p, &["checkout", "-q", "-b", "factory/alpha"]);
    commit_returning_sha(p, "work.rs", "// work\n");
    // The worker pushed, the supervisor merged, then the worker shut down.
    git(p, &["push", "-q", "origin", "factory/alpha"]);
    git(p, &["checkout", "-q", "epic/x"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge alpha",
            "factory/alpha",
        ],
    );
    git(p, &["branch", "-q", "-D", "factory/alpha"]);

    // Precondition: exactly the incident shape.
    assert!(
        !git_ref_exists(p, "factory/alpha"),
        "local factory ref must be gone for this test to mean anything"
    );
    assert!(git_ref_exists(p, "origin/factory/alpha"));

    let subtasks = vec![child("cas-c1", TaskStatus::Closed, Some("alpha"))];
    let statuses = collect_epic_branch_statuses(&subtasks, "epic/x", p);
    let row = &statuses[0];

    assert_eq!(
        row.unmerged_count, 0,
        "merged child must report 0 unmerged, not a phantom count: {row:?}"
    );
    assert!(!row.refs_unresolved, "the origin ref resolved: {row:?}");
    assert_eq!(
        row.checked_ref_reads,
        vec![CheckedRefRead::Origin {
            requested: "factory/alpha".to_string(),
            read: "origin/factory/alpha".to_string(),
        }],
        "the row must record that it fell back to the origin ref"
    );
    assert!(
        row.last_commit_unix.is_some(),
        "the origin ref resolves, so a last-commit timestamp is readable"
    );

    let report = render_epic_status_report("cas-epic", "epic/x", &statuses);
    assert!(
        report.contains("origin/factory/alpha (local factory/alpha missing)"),
        "report must name the ref it actually read: {report}"
    );
    assert!(
        !report.contains("hard-blocked"),
        "a fully merged child must not threaten a close hard-block: {report}"
    );
    assert!(report.contains("All child factory branches are merged"));
}

#[test]
fn child_with_no_readable_ref_says_so_instead_of_reporting_zero() {
    // AC2: neither the local ref nor origin/<branch> resolves. Reporting
    // "0" there is a false all-clear — the inverse phantom.
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let subtasks = vec![child("cas-c1", TaskStatus::Closed, Some("ghost"))];
    let statuses = collect_epic_branch_statuses(&subtasks, "main", p);
    let row = &statuses[0];

    assert!(
        row.refs_unresolved,
        "neither factory/ghost nor origin/factory/ghost exists: {row:?}"
    );
    assert_eq!(
        row.checked_ref_reads,
        vec![CheckedRefRead::Missing {
            requested: "factory/ghost".to_string(),
        }]
    );

    let report = render_epic_status_report("cas-epic", "main", &statuses);
    assert!(
        report.contains("? (no ref)"),
        "unreadable row must show an explicit unknown, not a count: {report}"
    );
    assert!(
        report.contains("no readable branch ref"),
        "report must call out the unreadable ref: {report}"
    );
    assert!(
        !report.contains("✓ All child factory branches are merged into the parent"),
        "an unreadable ref must not be folded into the all-clear: {report}"
    );
}

/// Build the exact GH #131 anchor shape and return (tempdir, bare, anchor).
///
/// `main` carries an inherited spawn-base commit that never lands on the
/// epic. The anchor is the worker's pre-rebase work commit on top of it.
/// `land_work` picks whether the rebase preserved the work (the incident)
/// or dropped it (the integrity case).
fn init_anchor_repo(land_work: bool) -> (TempDir, TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let bare = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    commit_returning_sha(p, "seed.txt", "seed\n");
    git(p, &["checkout", "-q", "-b", "epic/x"]);
    git(p, &["checkout", "-q", "main"]);
    // Inherited spawn-base commit: on trunk, never on the epic.
    commit_returning_sha(p, "docs.md", "unrelated docs\n");
    add_origin(p, bare.path());
    git(p, &["push", "-q", "origin", "main"]);

    // Worker spawned from trunk, so it inherits docs.md, then does work.
    git(p, &["checkout", "-q", "-b", "factory/alpha"]);
    let anchor = commit_returning_sha(p, "work.rs", "// work\n");

    git(p, &["checkout", "-q", "epic/x"]);
    if land_work {
        // Rebase preserved the work: it is cherry-picked onto the epic and
        // the factory branch is reset to that landed tip.
        git(p, &["cherry-pick", &anchor]);
    }
    git(p, &["branch", "-q", "-f", "factory/alpha", "epic/x"]);
    git(p, &["push", "-q", "origin", "factory/alpha"]);
    // Worker shutdown removed the local ref.
    git(p, &["checkout", "-q", "epic/x"]);
    git(p, &["branch", "-q", "-D", "factory/alpha"]);
    (dir, bare, anchor)
}

#[test]
fn anchor_proof_ignores_inherited_spawn_base_commit_and_clears_merged_child() {
    // Supervisor test (1): anchor = work commit + trunk-reachable base
    // commit; the work was rebased and merged. The trunk-reachable commit
    // must not poison the proof, so the row clears and the epic's close is
    // not hard-blocked.
    let (dir, _bare, anchor) = init_anchor_repo(true);
    let p = dir.path();

    let mut t = child("cas-c1", TaskStatus::Closed, Some("alpha"));
    t.deliverables.factory_branch_anchor = Some(anchor.clone());

    // Precondition: without the exclusion this anchor genuinely looks
    // stranded — that is the bug being fixed, not a no-op test.
    assert!(
        count_unmerged_factory_commits(p, &anchor, "epic/x") > 0,
        "anchor must be non-ancestor of the epic for this test to bite"
    );
    assert!(
        !commit_patches_cherry_equivalent_on_parent(p, &anchor, "epic/x"),
        "the strict whole-range proof must still fail here (inherited \
             docs.md has no equivalent on the epic) — otherwise this test \
             would pass without the cas-2a99 change"
    );
    assert!(
        anchor_work_patches_equivalent_on_parent(p, &anchor, "epic/x"),
        "excluding the trunk-reachable spawn-base commit must leave only \
             the work commit, which IS cherry-equivalent on the epic"
    );

    let subtasks = vec![t];
    let statuses = collect_epic_branch_statuses(&subtasks, "epic/x", p);
    let row = &statuses[0];
    assert_eq!(
        row.unmerged_count, 0,
        "merged work must reconcile to 0 unmerged: {row:?}"
    );
    assert!(
        row.merge_evidence_note.is_some(),
        "the reconciliation must be recorded as an auditable note: {row:?}"
    );

    let report = render_epic_status_report("cas-epic", "epic/x", &statuses);
    assert!(
        !report.contains("hard-blocked"),
        "epic close must not be hard-blocked by fully merged work: {report}"
    );

    // The gate shares this collector — the epic's close must actually pass.
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"),
        &base_req("cas-epic"),
        "epic/x",
        p,
        &subtasks,
    );
    assert!(
        matches!(out, EpicCloseGateOutcome::ProceedWithNote(_)),
        "epic close must proceed (with the reconciliation note), got {out:?}"
    );
}

#[test]
fn anchor_proof_still_blocks_when_a_real_work_commit_was_dropped() {
    // Supervisor test (2): THE FENCE around the deliberate loosening. The
    // rebase dropped a genuine work commit that never landed anywhere. It
    // is not trunk-reachable, so it is not excluded, and the proof must
    // still fail even though the live branch is fully merged.
    let (dir, _bare, anchor) = init_anchor_repo(false);
    let p = dir.path();

    let mut t = child("cas-c1", TaskStatus::Closed, Some("alpha"));
    t.deliverables.factory_branch_anchor = Some(anchor.clone());

    // The live branch really is fully merged — the ONLY thing standing
    // between this and a false clear is the work-commit check.
    assert!(
        matches!(
            live_branch_merge_evidence(p, "factory/alpha", "epic/x"),
            Some((KnownUnmergedCount::KnownZero, _))
        ),
        "precondition: the live (origin) branch is known fully merged"
    );
    assert!(
        !anchor_work_patches_equivalent_on_parent(p, &anchor, "epic/x"),
        "a dropped work commit is never trunk-reachable, so it must not be \
             excluded and the proof must fail"
    );

    let subtasks = vec![t];
    let statuses = collect_epic_branch_statuses(&subtasks, "epic/x", p);
    let row = &statuses[0];
    assert!(
        row.unmerged_count > 0,
        "stranded work must still be reported: {row:?}"
    );
    assert!(
        row.merge_evidence_note.is_none(),
        "nothing was reconciled, so no supersession note: {row:?}"
    );

    let out = run_epic_close_merge_gate(
        &epic("cas-epic"),
        &base_req("cas-epic"),
        "epic/x",
        p,
        &subtasks,
    );
    assert!(
        matches!(out, EpicCloseGateOutcome::Reject(_)),
        "epic close must stay hard-blocked on genuinely dropped work, got {out:?}"
    );
}

#[test]
fn unresolvable_trunk_falls_back_to_strict_whole_range_proof() {
    // Fail-closed: with no origin/HEAD and no local main/master, nothing
    // can be classified as inherited. The exclusion must NOT widen to
    // everything — the proof degrades to the strict check.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "trunkless"]);
    commit_returning_sha(p, "seed.txt", "seed\n");
    git(p, &["checkout", "-q", "-b", "epic/x"]);
    git(p, &["checkout", "-q", "-b", "factory/alpha"]);
    let anchor = commit_returning_sha(p, "work.rs", "// work\n");

    assert!(
        resolve_trunk_refs(p).is_empty(),
        "fixture must have no resolvable trunk"
    );
    assert!(
        !anchor_work_patches_equivalent_on_parent(p, &anchor, "epic/x"),
        "with no trunk to classify against, unlanded work must still fail \
             the proof rather than being excluded as 'inherited'"
    );
}

// cas-aae6 (GH #110): a stacked epic cannot land alone, and epic_status is
// where the supervisor decides merge order — so the chain belongs here, not
// only in a creation message that scrolled away hours ago.

#[test]
fn epic_status_names_the_full_stack_and_landing_order() {
    let dir = init_epic_repo(&[("alpha", 1)]);
    let subtasks = vec![child("cas-c1", TaskStatus::Closed, Some("alpha"))];
    let statuses = collect_epic_branch_statuses(&subtasks, "epic/c", dir.path());

    let report = render_epic_status_report_with_stack(
        "cas-epic",
        "epic/c",
        &statuses,
        &["epic/a".to_string(), "epic/b".to_string()],
    );

    assert!(
        report.contains("Stacked on: 2 unlanded epic branch(es) — 'epic/a' → 'epic/b'"),
        "the ancestry must be named in full: {report}"
    );
    assert!(
        report.contains("Landing order: 'epic/a' → 'epic/b' → 'epic/c'")
            && report.contains("merging it merges them"),
        "the order the branches must land in is the actionable part: {report}"
    );
}

#[test]
fn epic_status_without_a_stack_is_byte_identical_to_before() {
    let dir = init_epic_repo(&[("alpha", 1)]);
    let subtasks = vec![child("cas-c1", TaskStatus::Closed, Some("alpha"))];
    let statuses = collect_epic_branch_statuses(&subtasks, "main", dir.path());

    let plain = render_epic_status_report("cas-epic", "main", &statuses);
    let empty_stack = render_epic_status_report_with_stack("cas-epic", "main", &statuses, &[]);

    assert_eq!(
        plain, empty_stack,
        "an unstacked epic must render exactly as it did before this feature"
    );
    assert!(
        !plain.contains("Stacked on"),
        "no stack language when there is no stack: {plain}"
    );
}

#[test]
fn epic_status_shows_the_stack_even_with_no_child_tasks() {
    let dir = init_epic_repo(&[]);
    let statuses = collect_epic_branch_statuses(&[], "epic/b", dir.path());

    let report = render_epic_status_report_with_stack(
        "cas-epic",
        "epic/b",
        &statuses,
        &["epic/a".to_string()],
    );

    assert!(
        report.contains("Stacked on: 1 unlanded epic branch(es) — 'epic/a'"),
        "an empty epic still has a landing constraint: {report}"
    );
    assert!(
        report.contains("(no child tasks)"),
        "the existing empty-epic body must survive: {report}"
    );
}

#[test]
fn factory_epic_status_handles_no_subtasks() {
    // Epic with zero children produces a "no child tasks" report.
    let dir = init_epic_repo(&[]);
    let statuses = collect_epic_branch_statuses(&[], "main", dir.path());
    assert!(statuses.is_empty());

    let report = render_epic_status_report("cas-epic-empty", "main", &statuses);
    assert!(
        report.contains("(no child tasks)"),
        "empty-subtasks report must emit the explicit no-children marker: {report}"
    );
}

#[test]
fn factory_epic_status_includes_assigneeless_children() {
    // Children without recorded task work are reported with em-dash
    // placeholders for branch / count so the report is complete; the
    // gate filters them out separately.
    let dir = init_epic_repo(&[]);
    let subtasks = vec![child("cas-orphan", TaskStatus::InProgress, None)];
    let statuses = collect_epic_branch_statuses(&subtasks, "main", dir.path());
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].factory_branch.is_none());
    assert_eq!(statuses[0].unmerged_count, 0);

    let report = render_epic_status_report("cas-epic", "main", &statuses);
    assert!(report.contains("cas-orphan"));
    assert!(
        report.contains("| — | — |"),
        "assigneeless rows must use em-dash for branch + unmerged columns: {report}"
    );
}

#[test]
fn epic_close_derives_live_branch_for_legacy_child_without_evidence() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let legacy_child = Task {
        id: "cas-legacy".to_string(),
        title: "legacy child without task receipt".to_string(),
        status: TaskStatus::Closed,
        assignee: Some("worker".to_string()),
        ..Default::default()
    };
    let statuses = collect_epic_branch_statuses(&[legacy_child], "main", dir.path());

    assert_eq!(statuses.len(), 1);
    assert_eq!(
        statuses[0].factory_branch.as_deref(),
        Some("factory/worker"),
        "without a recorded receipt, the live branch is the only available \
             merge-state evidence and must be checked rather than silently passed"
    );
    assert_eq!(
        statuses[0].unmerged_count, 1,
        "the legacy/no-receipt fallback must expose the stranded commit"
    );
}

#[test]
fn dangling_anchor_falls_back_to_parked_branch_for_epic_close() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let mut child = child("cas-dangling-anchor", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some("0".repeat(40));
    assert!(git_ref_exists(dir.path(), "main"));
    assert!(
        !git_ref_exists(
            dir.path(),
            child.deliverables.factory_branch_anchor.as_deref().unwrap()
        ),
        "syntactically valid but absent object IDs must not count as existing refs"
    );

    let unmerged =
        collect_epic_branch_statuses(std::slice::from_ref(&child), "main", dir.path());
    assert_eq!(
        unmerged[0].unmerged_count, 1,
        "an unresolvable anchor must fall back to the parked branch and expose stranded work"
    );
    assert!(
        unmerged[0].last_commit_unix.is_some(),
        "the fallback must inspect the parked branch rather than treating the child as evidence-free"
    );

    git(
        dir.path(),
        &["merge", "--no-ff", "-m", "merge worker", "factory/worker"],
    );
    let merged = collect_epic_branch_statuses(std::slice::from_ref(&child), "main", dir.path());
    assert_eq!(merged[0].unmerged_count, 0);
    assert!(merged[0].last_commit_unix.is_some());

    let task = epic("cas-epic-dangling-anchor");
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_epic_close_merge_gate(
                &task,
                &req,
                "main",
                dir.path(),
                std::slice::from_ref(&child),
            ),
            EpicCloseGateOutcome::Proceed
        ),
        "a dangling anchor must not block close once its parked branch is legitimately merged"
    );
}

#[test]
fn dangling_anchor_checks_stale_parked_and_current_assignee_branches() {
    let dir = init_epic_repo(&[("alice", 1), ("bob", 1)]);
    git(
        dir.path(),
        &["merge", "--no-ff", "-m", "merge alice", "factory/alice"],
    );

    let mut reassigned = child("cas-reassigned", TaskStatus::InProgress, Some("bob"));
    reassigned.deliverables.parked_branch = Some("factory/alice".to_string());
    reassigned.deliverables.factory_branch_anchor = Some("0".repeat(40));
    let task = epic("cas-epic-reassigned");
    let req = base_req(&task.id);

    match run_epic_close_merge_gate(
        &task,
        &req,
        "main",
        dir.path(),
        std::slice::from_ref(&reassigned),
    ) {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(
                message.contains("factory/alice"),
                "the rejection must name the historical parked branch: {message}"
            );
            assert!(
                message.contains("factory/bob"),
                "the rejection must name the current assignee branch: {message}"
            );
        }
        other => panic!("Bob's live stranded work must block epic close; got {other:?}"),
    }
}

// --- cas-b192: content direction, not raw reachability -------------------
//
// Reproduced against the real refs before any of this was written: merging
// `factory/young-jaguar-27` into `origin/main` as the old guidance
// instructed stops on 11 conflicts, and resolving them the way an operator
// naturally would exits 0 while deleting 2,700 shipped lines. These fixtures
// are the miniature of exactly that situation.

/// Build a repo whose lane landed by squash and was then refactored on
/// main, the shape that makes reachability and content disagree.
///
/// `lane_extra` optionally adds a file that never reaches main — the
/// adversarial mixed case: a stale lane that nonetheless holds real work.
fn init_squash_landed_repo(lane_extra: Option<(&str, &str)>) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);

    // The lane delivers feature.rs v1.
    git(p, &["checkout", "-q", "-b", "factory/lane"]);
    std::fs::write(p.join("feature.rs"), "fn feature() { v1 }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "feat: deliver feature v1"]);
    if let Some((name, body)) = lane_extra {
        std::fs::write(p.join(name), body).unwrap();
        git(p, &["add", name]);
        git(
            p,
            &["commit", "-q", "-m", "feat: work that never reached main"],
        );
    }

    // Main receives the same content by another route (squash), so the
    // lane's commits are unreachable while its content has landed.
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("feature.rs"), "fn feature() { v1 }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "squash: land the epic"]);
    dir
}

#[test]
fn content_direction_calls_a_squash_landed_lane_present_not_unmerged() {
    // The noble-octopus-51 shape: reachability says unmerged, content says
    // landed, and content is right.
    let dir = init_squash_landed_repo(None);
    let p = dir.path();
    assert!(
        !crate::bounded_process::Command::new("git")
            .args(["merge-base", "--is-ancestor", "factory/lane", "main"])
            .current_dir(p)
            .status()
            .unwrap()
            .success(),
        "fixture must be unreachable from main, otherwise it proves nothing"
    );
    assert!(matches!(
        branch_content_direction(p, "factory/lane", "main"),
        BranchContentDirection::ContentPresent { .. }
    ));
}

#[test]
fn content_direction_calls_a_superseded_lane_behind_not_absent() {
    // Main evolves the delivered file after the lane branched: merging the
    // lane would re-open v1 over the shipped v2.
    let dir = init_squash_landed_repo(None);
    let p = dir.path();
    std::fs::write(p.join("feature.rs"), "fn feature() { v2 refactored }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: evolve feature to v2"]);

    match branch_content_direction(p, "factory/lane", "main") {
        BranchContentDirection::BehindTarget {
            stale_paths,
            candidate_paths,
        } => {
            assert_eq!(stale_paths, vec!["feature.rs".to_string()]);
            assert!(
                candidate_paths.is_empty(),
                "nothing here is unlanded: {candidate_paths:?}"
            );
        }
        other => panic!("a superseded lane must read as BehindTarget, got {other:?}"),
    }
}

#[test]
fn content_direction_rescues_real_work_stranded_in_a_stale_lane() {
    // THE CASE THAT DECIDES WHETHER THE FIX IS REAL: a lane that is behind
    // on its delivered file AND carries a file main has never seen. A
    // verdict that discards the whole branch would lose `rescue.rs`.
    let dir = init_squash_landed_repo(Some(("rescue.rs", "fn rescue() {}\n")));
    let p = dir.path();
    std::fs::write(p.join("feature.rs"), "fn feature() { v2 refactored }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: evolve feature to v2"]);

    match branch_content_direction(p, "factory/lane", "main") {
        BranchContentDirection::BehindTarget {
            stale_paths,
            candidate_paths,
        } => {
            assert_eq!(stale_paths, vec!["feature.rs".to_string()]);
            assert_eq!(
                candidate_paths,
                vec!["rescue.rs".to_string()],
                "genuinely unlanded work must be named, never silently dropped"
            );
        }
        other => panic!("mixed stale/new lane must read as BehindTarget, got {other:?}"),
    }
}

#[test]
fn content_direction_still_calls_genuine_work_absent() {
    // The guard must keep working where merging IS correct, otherwise the
    // fix trades a destructive instruction for a useless one.
    let dir = init_epic_repo(&[("worker", 1)]);
    assert!(matches!(
        branch_content_direction(dir.path(), "factory/worker", "main"),
        BranchContentDirection::ContentAbsent { .. }
    ));
}

#[test]
fn content_direction_says_unknown_rather_than_guessing() {
    let dir = init_epic_repo(&[("worker", 1)]);
    assert!(matches!(
        branch_content_direction(dir.path(), "factory/does-not-exist", "main"),
        BranchContentDirection::Unknown { .. }
    ));
}

#[test]
fn epic_close_proceeds_when_a_lane_content_landed_by_squash() {
    // The twin, end to end: reachability says 1 unmerged commit, content
    // says landed, so the epic must close WITHOUT merging anything.
    let dir = init_squash_landed_repo(None);
    let landed = child("cas-twin", TaskStatus::Closed, Some("lane"));
    let task = epic("cas-epic-twin");
    let req = base_req(&task.id);

    let statuses =
        collect_epic_branch_statuses(std::slice::from_ref(&landed), "main", dir.path());
    assert_eq!(
        statuses[0].unmerged_count, 0,
        "a lane whose content is fully on main is not stranded"
    );
    assert!(
        statuses[0]
            .merge_evidence_note
            .as_deref()
            .is_some_and(|note| note.contains("squash, ancestry lost")),
        "must reuse the existing reconciliation vocabulary: {:?}",
        statuses[0].merge_evidence_note
    );
    assert!(
        matches!(
            run_epic_close_merge_gate(
                &task,
                &req,
                "main",
                dir.path(),
                std::slice::from_ref(&landed),
            ),
            EpicCloseGateOutcome::ProceedWithNote(_)
        ),
        "squash-landed content must not hard-block the epic close"
    );
}

#[test]
fn epic_retarget_checks_child_squash_against_its_delivered_target_gh1038() {
    let dir = init_squash_landed_repo(None);
    let p = dir.path();
    let anchor = epic_git_stdout(p, &["rev-parse", "factory/lane"]);
    // A later child deliberately removes the shipped route on main.
    git(p, &["rm", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "remove superseded feature route"]);
    // The epic is then retargeted to a follow-up branch from before the
    // squash. That branch cannot be evidence for this already-shipped child.
    git(p, &["checkout", "-q", "-b", "epic/follow-up", "main~2"]);

    let mut landed = child("cas-shipped", TaskStatus::Closed, Some("lane"));
    landed.deliverables.factory_branch_anchor = Some(anchor);
    landed.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:fixture".into(),
        target_branch: "main".into(),
    });
    let task = epic("cas-epic-retargeted");
    let req = base_req(&task.id);
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&landed), "epic/follow-up", p);
    assert!(!statuses[0].blocks_epic_close(), "{statuses:?}");
    assert!(matches!(
        run_epic_close_merge_gate(&task, &req, "epic/follow-up", p, &[landed.clone()]),
        EpicCloseGateOutcome::ProceedWithNote(_)
    ));

    // Without its own target the child is measured against the follow-up
    // branch, which lacks it. cas-7f60 (GH #1232): the default branch
    // already carries its patch, so it is not stranded; the decision
    // note records that measurement instead of a hard block.
    landed.deliverables.work_target = None;
    match run_epic_close_merge_gate(&task, &req, "epic/follow-up", p, &[landed]) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains("cas-7f60") && note.contains("main"), "{note}");
        }
        other => panic!("content already on main must not hard-block: {other:?}"),
    }
}

#[test]
fn content_reconciliation_does_not_clear_a_branch_that_delivers_nothing() {
    // Caught by an existing test while building cas-b192, and worth pinning
    // directly: a recycled / reset-to-parent branch trivially has "nothing
    // the target lacks", but that says nothing about whether THIS child's
    // delivery landed. Reading it as proof would have replaced a confidently
    // destructive guard with a confidently permissive one.
    let dir = init_epic_repo(&[("worker", 0)]);
    assert!(
        matches!(
            branch_content_direction(dir.path(), "factory/worker", "main"),
            BranchContentDirection::ContentPresent { paths } if paths.is_empty()
        ),
        "an empty branch still gets no merge instruction"
    );
    let mut recycled = child("cas-recycled", TaskStatus::Closed, Some("worker"));
    recycled.deliverables.factory_branch_anchor = Some("0".repeat(40));
    let statuses =
        collect_epic_branch_statuses(std::slice::from_ref(&recycled), "main", dir.path());
    assert!(
        statuses[0].merge_evidence_note.is_none(),
        "an empty branch must never be minted into merge evidence: {:?}",
        statuses[0].merge_evidence_note
    );
}

/// Build a repo whose LOCAL `main` deliberately trails `origin/main`, the
/// condition that made the guard offer a merge for already-landed work
/// (cas-69f0). The lane's content is on origin/main and nowhere else.
fn init_stale_local_main_repo() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    let remote = p.join("origin.git");
    let work = p.join("work");
    git(p, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    git(p, &["init", "-q", "-b", "main", work.to_str().unwrap()]);
    let w = work.as_path();
    git(w, &["config", "user.email", "t@example.test"]);
    git(w, &["config", "user.name", "t"]);
    git(w, &["remote", "add", "origin", remote.to_str().unwrap()]);
    std::fs::write(w.join("seed.txt"), "seed\n").unwrap();
    git(w, &["add", "seed.txt"]);
    git(w, &["commit", "-q", "-m", "seed"]);
    git(w, &["push", "-q", "origin", "main"]);

    // The lane delivers a file.
    git(w, &["checkout", "-q", "-b", "factory/lane"]);
    std::fs::write(w.join("delivered.rs"), "fn delivered() {}\n").unwrap();
    git(w, &["add", "delivered.rs"]);
    git(w, &["commit", "-q", "-m", "feat: deliver"]);

    // That content lands on the REMOTE main by another route (squash),
    // while the local main ref is deliberately left where it was.
    git(w, &["checkout", "-q", "main"]);
    std::fs::write(w.join("delivered.rs"), "fn delivered() {}\n").unwrap();
    git(w, &["add", "delivered.rs"]);
    git(w, &["commit", "-q", "-m", "squash: land the lane"]);
    git(w, &["push", "-q", "origin", "main"]);
    git(w, &["update-ref", "refs/heads/main", "HEAD~1"]);
    dir
}

#[test]
fn stale_local_target_does_not_produce_a_false_merge_instruction() {
    let dir = init_stale_local_main_repo();
    let w = dir.path().join("work");
    let p = w.as_path();
    // Precondition: the fixture really is stale, or it proves nothing.
    let local = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "main"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let remote = String::from_utf8(
        crate::bounded_process::Command::new("git")
            .args(["rev-parse", "origin/main"])
            .current_dir(p)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert_ne!(
        local.trim(),
        remote.trim(),
        "fixture must leave local main behind origin/main"
    );

    // Pin the defect itself: measured against the stale LOCAL ref alone,
    // this reads ContentAbsent and the guard would print a merge command
    // for content that is already on the real integration branch.
    let stale_only = branch_content_direction_against_ref(p, "factory/lane", "main");
    assert!(
        matches!(stale_only, BranchContentDirection::ContentAbsent { .. }),
        "fixture must reproduce the stale-ref misread, else the fix proves nothing: {stale_only:?}"
    );
    assert!(stale_only.merge_instruction_is_safe());

    // The combined reading is the fix.
    let direction = branch_content_direction(p, "factory/lane", "main");
    assert!(
        matches!(direction, BranchContentDirection::ContentPresent { .. }),
        "content on origin/main must read ContentPresent despite a stale local ref: {direction:?}"
    );
    assert!(
        !direction.merge_instruction_is_safe(),
        "no merge instruction may be offered for already-landed content"
    );

    let landed = child("cas-stale-ref", TaskStatus::Closed, Some("lane"));
    let task = epic("cas-epic-stale-ref");
    let req = base_req(&task.id);
    match run_epic_close_merge_gate(&task, &req, "main", p, std::slice::from_ref(&landed)) {
        EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_) => {}
        EpicCloseGateOutcome::Reject(message) | EpicCloseGateOutcome::Incomplete(message) => {
            assert!(
                !message.contains("git merge --no-ff"),
                "a stale local ref must not resurrect the destructive instruction: {message}"
            );
        }
    }
}

#[test]
fn stale_local_target_still_reports_genuinely_absent_work() {
    // The fix must not make everything look present: work on neither the
    // local nor the remote target is still absent and still mergeable.
    let dir = init_stale_local_main_repo();
    let w = dir.path().join("work");
    let p = w.as_path();
    git(p, &["checkout", "-q", "-b", "factory/newlane", "main"]);
    std::fs::write(p.join("brand-new.rs"), "fn brand_new() {}\n").unwrap();
    git(p, &["add", "brand-new.rs"]);
    git(p, &["commit", "-q", "-m", "feat: never pushed anywhere"]);
    let direction = branch_content_direction(p, "factory/newlane", "main");
    assert!(
        matches!(direction, BranchContentDirection::ContentAbsent { .. }),
        "work absent from both readings is still absent: {direction:?}"
    );
    assert!(direction.merge_instruction_is_safe());
}

#[test]
fn override_narrative_must_record_what_was_inspected() {
    assert!(validate_stranded_branch_override_reason("   ").is_err());
    assert!(validate_stranded_branch_override_reason("ok").is_err());
    assert!(validate_stranded_branch_override_reason("LGTM").is_err());
    assert!(validate_stranded_branch_override_reason("trust me").is_err());
    let good = validate_stranded_branch_override_reason(
        "  diffed all 11 delivered paths against main; content present and later \
             refactored by PR #406  ",
    )
    .expect("a substantive narrative is accepted");
    assert!(
        good.starts_with("diffed all 11") && good.ends_with("PR #406"),
        "narrative is stored trimmed but verbatim: {good}"
    );
}

#[test]
fn refusal_offers_the_designed_door_instead_of_an_improvised_one() {
    // cas-b192: the old text said the guard "cannot be bypassed", which left
    // a supervisor at 05:45 with two options — follow the destructive
    // instruction, or invent a workaround. One real session invented
    // execution_note=no-code and created a second defect.
    let dir = init_epic_repo(&[("worker", 1)]);
    let unmerged = child("cas-real", TaskStatus::Closed, Some("worker"));
    let task = epic("cas-epic-door");
    let req = base_req(&task.id);
    match run_epic_close_merge_gate(
        &task,
        &req,
        "main",
        dir.path(),
        std::slice::from_ref(&unmerged),
    ) {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(
                message.contains("stranded_branch_override"),
                "the refusal must name the designed override: {message}"
            );
            assert!(
                message.contains("execution_note=no-code"),
                "must warn off the improvised workaround that caused a second defect: {message}"
            );
        }
        other => panic!("expected a rejection to inspect, got {other:?}"),
    }
}

#[test]
fn behind_target_is_never_treated_as_proof_that_content_landed() {
    // A hole in an EARLIER VERSION OF THIS FIX, kept as a permanent guard.
    // I briefly cleared any lane whose every differing delivery path had
    // since been moved on the target, reasoning that a moved path was
    // "superseded". It is not: the target touching a file does not mean the
    // target absorbed this lane's change. Here the lane's function never
    // reaches main, main rewrites the same file for unrelated reasons, and
    // that rule would have silently discarded real work — the permissive
    // twin of the destructive bug this task exists to fix.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    std::fs::write(p.join("seed.txt"), "seed\n").unwrap();
    git(p, &["add", "seed.txt"]);
    git(p, &["commit", "-q", "-m", "seed"]);
    git(p, &["checkout", "-q", "-b", "factory/lane"]);
    std::fs::write(
        p.join("feature.rs"),
        "fn existing() {}\nfn only_on_the_lane() {}\n",
    )
    .unwrap();
    git(p, &["add", "feature.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "feat: lane work that never lands"],
    );
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("feature.rs"), "fn existing() { /* rewritten */ }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(
        p,
        &["commit", "-q", "-m", "refactor: unrelated rewrite on main"],
    );

    let child_task = child("cas-lost", TaskStatus::Closed, Some("lane"));
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&child_task), "main", p);
    assert!(
        statuses[0].unmerged_count > 0,
        "content that never landed must keep blocking even though the target \
             moved the same path: {:?}",
        statuses[0].merge_evidence_note
    );
    assert!(
        statuses[0].merge_evidence_note.is_none(),
        "a moved path is not merge evidence: {:?}",
        statuses[0].merge_evidence_note
    );
}

#[test]
fn respawn_lane_with_no_task_commits_is_never_called_stranded() {
    // cas-5c10 shape, live: a task delivered by one worker and then
    // administratively closed by a freshly spawned second worker gets the
    // second lane named in the remediation too, though it authored nothing.
    // The false-positive set otherwise grows with every respawn.
    let dir = init_epic_repo(&[("original", 1)]);
    let p = dir.path();
    git(
        p,
        &[
            "merge",
            "--no-ff",
            "-m",
            "land original",
            "factory/original",
        ],
    );
    // The respawn lane is just the reconciled base: zero task commits.
    git(p, &["branch", "factory/respawn", "main"]);
    assert!(matches!(
        branch_content_direction(p, "factory/respawn", "main"),
        BranchContentDirection::ContentPresent { .. }
    ));
    let mut respawned = child("cas-respawn", TaskStatus::Closed, Some("respawn"));
    respawned.deliverables.parked_branch = Some("factory/original".to_string());
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&respawned), "main", p);
    assert_eq!(
        statuses[0].unmerged_count, 0,
        "a zero-commit respawn lane over a landed delivery strands nothing"
    );
    let task = epic("cas-epic-respawn");
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_epic_close_merge_gate(&task, &req, "main", p, std::slice::from_ref(&respawned)),
            EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)
        ),
        "a respawn must not resurrect a solved epic block"
    );
}

/// cas-6d70 extends cas-dbbf: shared-lane history need not name another
/// task. A merged per-task branch alone determines the child's lane state.
#[test]
fn merged_per_task_lanes_ignore_shared_worker_history_cas_6d70() {
    let dir = init_epic_repo(&[]);
    let bare = tempfile::tempdir().unwrap();
    let p = dir.path();
    add_origin(p, bare.path());
    let mut children = Vec::new();
    for (id, worker) in [("cas-b47c", "solid-newt-84"), ("cas-5f3b", "keen-otter-36")] {
        let branch = crate::factory_isolation::worker_task_branch(worker, id);
        git(p, &["checkout", "-q", "-b", &branch, "main"]);
        commit_returning_sha(p, &format!("{id}.rs"), "fn delivered() {}\n");
        git(p, &["checkout", "-q", "main"]);
        git(p, &["merge", "--no-ff", "-q", "-m", "land task", &branch]);
        git(p, &["push", "-q", "origin", &branch]);

        let shared = format!("factory/{worker}");
        git(p, &["checkout", "-q", "-b", &shared, "main"]);
        // Unlabelled unrelated history defeats the old attribution heuristic.
        commit_returning_sha(p, &format!("{worker}.rs"), "fn unrelated() {}\n");
        git(p, &["checkout", "-q", "main"]);
        assert_eq!(count_unmerged_factory_commits(p, &shared, "main"), 1);

        let mut delivered = child(id, TaskStatus::Closed, Some(worker));
        if id == "cas-b47c" {
            delivered.deliverables.parked_branch = Some(branch.clone());
            git(p, &["branch", "-q", "-D", &branch]);
        } // cas-5f3b leaves the legacy bare receipt; discover its local task ref.
        children.push(delivered);
    }
    let statuses = collect_epic_branch_statuses(&children, "main", p);
    for (row, delivered) in statuses.iter().zip(&children) {
        let branch = crate::factory_isolation::worker_task_branch(
            delivered.assignee.as_deref().unwrap(), &delivered.id,
        );
        assert_eq!(row.unmerged_count, 0, "shared history must not strand {row:?}");
        assert_eq!(row.factory_branch.as_deref(), Some(branch.as_str()));
        assert!(row.additional_factory_branches.is_empty(), "{row:?}");
        assert_eq!(row.checked_ref_reads.len(), 1, "{row:?}");
        assert!(!row.refs_unresolved, "{row:?}");
    }
    assert!(matches!(statuses[0].checked_ref_reads[0], CheckedRefRead::Origin { .. }));
    let report = render_epic_status_report("cas-epic", "main", &statuses);
    assert!(report.contains("All child factory branches are merged"), "{report}");
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"), &base_req("cas-epic"), "main", p, &children,
    );
    assert!(matches!(out, EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)), "{out:?}");
}

#[test]
fn unmerged_per_task_commit_still_blocks_epic_close_cas_6d70() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let branch = "factory/worker-cas-b47c";
    git(p, &["branch", "factory/worker", "main"]);
    git(p, &["checkout", "-q", "-b", branch]);
    commit_returning_sha(p, "undelivered.rs", "fn undelivered() {}\n");
    git(p, &["checkout", "-q", "main"]);
    let mut delivered = child("cas-b47c", TaskStatus::Closed, Some("worker"));
    delivered.deliverables.parked_branch = Some(branch.to_string());
    let children = [delivered];
    let statuses = collect_epic_branch_statuses(&children, "main", p);
    assert_eq!(statuses[0].unmerged_count, 1, "{statuses:?}");
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"), &base_req("cas-epic"), "main", p, &children,
    );
    assert!(matches!(out, EpicCloseGateOutcome::Reject(_)), "{out:?}");
}

#[test]
fn prior_holders_unmerged_task_lane_blocks_epic_close_cas_b28c() {
    let dir = init_epic_repo(&[("current", 2), ("previous", 3)]);
    let p = dir.path();
    let current = "factory/current-cas-b28c";
    let previous = "factory/previous-cas-b28c";
    git(p, &["branch", current, "main"]);
    git(p, &["checkout", "-q", "-b", previous, "main"]);
    commit_returning_sha(p, "undelivered.rs", "fn undelivered() {}\n");
    git(p, &["checkout", "-q", "main"]);
    let mut reassigned = child("cas-b28c", TaskStatus::Closed, Some("current"));
    reassigned.deliverables.parked_branch = Some(previous.to_string());
    let children = [reassigned];

    let statuses = collect_epic_branch_statuses(&children, "main", p);
    let row = &statuses[0];
    assert_eq!(row.unmerged_count, 1, "prior holder's work must remain visible: {row:?}");
    assert_eq!(row.factory_branch.as_deref(), Some(current));
    assert_eq!(row.additional_factory_branches, [previous]);
    assert_eq!(row.checked_ref_reads.len(), 2);
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"), &base_req("cas-epic"), "main", p, &children,
    );
    assert!(matches!(out, EpicCloseGateOutcome::Reject(_)), "{out:?}");
}

/// cas-dbbf fallback: without a per-task ref, only commits attributable to
/// this child (or with unknown ownership) strand the reused bare lane.
#[test]
fn bare_lane_foreign_task_attribution_without_task_refs_cas_b28c() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();
    let branch = "factory/worker";
    git(p, &["checkout", "-q", "-b", branch, "main"]);
    commit_returning_sha(p, "delivered.rs", "fn delivered() {}\n");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "-q", "-m", "land task", branch]);
    git(p, &["checkout", "-q", branch]);
    std::fs::write(p.join("next.rs"), "fn next_task() {}\n").unwrap();
    git(p, &["add", "next.rs"]);
    git(p, &["commit", "-q", "-m", "feat: next task (cas-0be7)"]);
    git(p, &["checkout", "-q", "main"]);
    let children = [child("cas-b28c", TaskStatus::Closed, Some("worker"))];
    assert!(!git_ref_exists(p, "factory/worker-cas-b28c"));
    assert_eq!(count_unmerged_factory_commits(p, branch, "main"), 1);

    let statuses = collect_epic_branch_statuses(&children, "main", p);
    assert_eq!(statuses[0].unmerged_count, 0, "foreign-task residue must clear");
    assert_eq!(statuses[0].factory_branch.as_deref(), Some(branch));
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"), &base_req("cas-epic"), "main", p, &children,
    );
    assert!(matches!(out, EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)), "{out:?}");

    git(p, &["checkout", "-q", branch]);
    std::fs::write(p.join("follow-up.rs"), "fn follow_up() {}\n").unwrap();
    git(p, &["add", "follow-up.rs"]);
    git(p, &["commit", "-q", "-m", "fix: own follow-up (cas-b28c)"]);
    git(p, &["checkout", "-q", "main"]);
    let statuses = collect_epic_branch_statuses(&children, "main", p);
    assert!(statuses[0].unmerged_count > 0, "own work must still strand bare lane");
    let out = run_epic_close_merge_gate(
        &epic("cas-epic"), &base_req("cas-epic"), "main", p, &children,
    );
    assert!(matches!(out, EpicCloseGateOutcome::Reject(_)), "{out:?}");
}

#[test]
fn epic_close_still_blocks_a_behind_lane_rather_than_assuming_it_landed() {
    // Fail-closed: being behind is not proof that nothing was lost. The fix
    // must stop the destructive ADVICE without weakening the GATE.
    let dir = init_squash_landed_repo(Some(("rescue.rs", "fn rescue() {}\n")));
    let p = dir.path();
    std::fs::write(p.join("feature.rs"), "fn feature() { v2 refactored }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: evolve feature to v2"]);

    let stale = child("cas-stale", TaskStatus::Closed, Some("lane"));
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&stale), "main", p);
    assert!(
        statuses[0].unmerged_count > 0,
        "a behind lane carrying possibly-unlanded work must keep blocking"
    );
}

#[test]
fn epic_close_never_prints_a_merge_command_for_a_behind_branch() {
    // The whole point of cas-b192: the text an operator is handed at 05:45
    // must not tell them to run a merge that reverts shipped work.
    let dir = init_squash_landed_repo(Some(("rescue.rs", "fn rescue() {}\n")));
    let p = dir.path();
    std::fs::write(p.join("feature.rs"), "fn feature() { v2 refactored }\n").unwrap();
    git(p, &["add", "feature.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: evolve feature to v2"]);

    let stale_child = child("cas-stale", TaskStatus::Closed, Some("lane"));
    let task = epic("cas-epic-stale");
    let req = base_req(&task.id);
    match run_epic_close_merge_gate(&task, &req, "main", p, std::slice::from_ref(&stale_child))
    {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(
                !message.contains("git merge --no-ff factory/lane"),
                "a behind branch must never be handed a merge command: {message}"
            );
            assert!(
                message.contains("rescue.rs"),
                "possibly-unlanded work must be surfaced for inspection: {message}"
            );
        }
        other => panic!("a stale lane must still block close, got {other:?}"),
    }
}

#[test]
fn epic_close_still_prints_the_merge_command_for_genuinely_absent_work() {
    // Regression guard on the fix itself: real unmerged work must still get
    // actionable remediation.
    let dir = init_epic_repo(&[("worker{a,b}!e", 1)]);
    let unmerged = child("cas-real", TaskStatus::Closed, Some("worker{a,b}!e"));
    let task = epic("cas-epic-real");
    let req = base_req(&task.id);
    match run_epic_close_merge_gate(
        &task,
        &req,
        "main",
        dir.path(),
        std::slice::from_ref(&unmerged),
    ) {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(
                message.contains("git merge --no-ff 'factory/worker{a,b}!e'"),
                "genuine unmerged work must still be mergeable: {message}"
            );
            assert!(
                message.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff),
                "headline must stay actionable when merging is correct: {message}"
            );
        }
        other => panic!("genuine unmerged work must block close, got {other:?}"),
    }
}

/// cas-54ca: missing task-specific evidence must not turn UNKNOWN into
/// VERIFIED-MERGED. Codex workers do not currently receive the commit-time
/// PostToolUse hook, so this legacy/no-receipt shape occurs in practice.
#[test]
fn epic_close_rejects_unmerged_child_without_recorded_evidence() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let child_without_receipt = Task {
        id: "cas-no-receipt".to_string(),
        title: "child with no commit-time receipt".to_string(),
        status: TaskStatus::Closed,
        assignee: Some("worker".to_string()),
        ..Default::default()
    };
    assert!(
        child_without_receipt
            .deliverables
            .factory_branch_anchor
            .is_none()
    );
    assert!(child_without_receipt.deliverables.parked_branch.is_none());
    let task = epic("cas-epic-no-receipt");
    let req = base_req(&task.id);

    let out =
        run_epic_close_merge_gate(&task, &req, "main", dir.path(), &[child_without_receipt]);
    assert!(
        matches!(out, EpicCloseGateOutcome::Reject(_)),
        "an unmerged assignee branch with no recorded anchor or parked branch \
             must fail closed; got {out:?}"
    );
}

// --- run_epic_close_merge_gate ------------------------------------------

#[test]
fn epic_close_rejects_when_any_child_factory_unmerged() {
    // 3 children, 1 has stranded commits → gate Rejects with detail.
    let dir = init_epic_repo(&[("alpha", 0), ("bravo", 3)]);
    let subtasks = vec![
        child("cas-c1", TaskStatus::Closed, Some("alpha")),
        child("cas-c2", TaskStatus::InProgress, Some("bravo")),
    ];
    let task = epic("cas-754b-test");
    let req = base_req(&task.id);

    let out = run_epic_close_merge_gate(&task, &req, "main", dir.path(), &subtasks);
    match out {
        EpicCloseGateOutcome::Reject(msg) => {
            assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing header: {msg}");
            assert!(msg.contains("cas-754b-test"), "missing epic id: {msg}");
            assert!(msg.contains("cas-c2"), "missing offending child id: {msg}");
            assert!(msg.contains("factory/bravo"), "missing branch: {msg}");
            assert!(msg.contains("3 commit"), "missing stranded count: {msg}");
            assert!(
                !msg.contains("cas-c1"),
                "must not list clean children in the rejection: {msg}"
            );
            assert!(
                msg.contains("supervisor_override=true"),
                "rejection must call out bypass-immunity: {msg}"
            );
            assert!(
                msg.contains("epic_status"),
                "rejection must point at the diagnostic action: {msg}"
            );
            assert!(
                msg.contains("If cleanup already removed the worktree")
                    && msg.contains("git merge --no-ff factory/bravo")
                    && msg.contains("origin/factory/bravo"),
                "rejection must provide a branch-based remediation after worktree cleanup: {msg}"
            );
        }
        other => panic!("expected Reject for stranded child branch, got {other:?}"),
    }
}

#[test]
fn epic_close_succeeds_when_all_children_merged() {
    let dir = init_epic_repo(&[("alpha", 0), ("bravo", 0), ("charlie", 0)]);
    let subtasks = vec![
        child("cas-c1", TaskStatus::Closed, Some("alpha")),
        child("cas-c2", TaskStatus::Closed, Some("bravo")),
        child("cas-c3", TaskStatus::Closed, Some("charlie")),
    ];
    let task = epic("cas-epic-clean");
    let req = base_req(&task.id);

    let out = run_epic_close_merge_gate(&task, &req, "main", dir.path(), &subtasks);
    assert!(
        matches!(out, EpicCloseGateOutcome::Proceed),
        "all-merged epic must allow close, got {out:?}"
    );
}

/// cas-eaf8: a worker branch is a long-lived execution lane, not a
/// task receipt. Once task A's recorded anchor is merged into epic 1,
/// later task B work for epic 2 on the same live branch must not
/// re-strand epic 1.
#[test]
fn epic_close_uses_child_anchor_when_worker_branch_is_reused() {
    let dir = init_epic_repo(&[("worker", 1), ("pending", 1)]);
    let p = dir.path();
    let task_a_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);

    // Integrate task A into epic 1 (represented by main).
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    // Reuse the worker's one long-lived branch for task B on epic 2.
    git(p, &["checkout", "-q", "factory/worker"]);
    std::fs::write(p.join("task-b.rs"), "// unrelated epic 2 work\n").unwrap();
    git(p, &["add", "task-b.rs"]);
    git(p, &["commit", "-q", "-m", "feat: task B on epic 2"]);

    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        1,
        "precondition: the reused live branch carries epic 2 work"
    );
    assert!(
        commit_is_merged_into_parent(p, &task_a_anchor, "main"),
        "precondition: task A's own anchor is merged into epic 1"
    );

    let mut task_a = child("cas-task-a", TaskStatus::Closed, Some("worker"));
    task_a.deliverables.factory_branch_anchor = Some(task_a_anchor);
    task_a.deliverables.parked_branch = Some("factory/worker".to_string());
    let task = epic("cas-epic-1");
    let req = base_req(&task.id);

    let out = run_epic_close_merge_gate(&task, &req, "main", p, &[task_a.clone()]);
    assert!(
        matches!(
            out,
            EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)
        ),
        "epic 1 must close based on task A's merged anchor, regardless of \
             task B's later commit on the reused worker branch; got {out:?}"
    );

    let mut pending = child("cas-unmerged", TaskStatus::Closed, Some("pending"));
    pending.deliverables.factory_branch_anchor =
        Some(epic_git_stdout(p, &["rev-parse", "factory/pending"]));
    let children = [task_a, pending];
    for summary in [false, true] {
        let collection = collect_epic_branch_statuses_with_options(
            &children,
            "main",
            p,
            EpicStatusOptions {
                summary,
                ..EpicStatusOptions::full_unbounded()
            },
        );
        assert_eq!(
            collection.statuses[0].unmerged_count, 0,
            "a merged child's receipt excludes later lane work (summary={summary})"
        );
        assert!(
            collection.statuses[1].unmerged_count > 0,
            "the other child's own unmerged anchor must remain visible (summary={summary})"
        );
    }
    assert!(
        matches!(
            run_epic_close_merge_gate(&task, &req, "main", p, &children),
            EpicCloseGateOutcome::Reject(_)
        ),
        "genuinely unmerged child work must still block epic close"
    );
}

/// cas-ba4a: A's anchor merged into the epic and a later epic commit
/// evolved the same file (Superseded); the worker lane was then
/// force-pushed to unrelated next-task work. The lane is not A's
/// delivery, so the child is not stranded and the epic may close.
#[test]
fn epic_close_measures_a_merged_superseded_anchor_not_a_force_pushed_lane_cas_ba4a() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let p = dir.path();
    let seed = epic_git_stdout(p, &["rev-parse", "main"]);
    let task_a_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);
    std::fs::write(p.join("worker-0.rs"), "// worker 0, evolved on the epic\n").unwrap();
    git(p, &["add", "worker-0.rs"]);
    git(p, &["commit", "-q", "-m", "refactor: evolve worker-0"]);

    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["reset", "-q", "--hard", &seed]);
    std::fs::write(p.join("next-task.rs"), "// next task\n").unwrap();
    git(p, &["add", "next-task.rs"]);
    git(p, &["commit", "-q", "-m", "feat: next task"]);
    git(p, &["checkout", "-q", "main"]);
    assert!(!git_commit_is_ancestor(p, &task_a_anchor, "factory/worker"));

    let mut task_a = child("cas-task-a", TaskStatus::Closed, Some("worker"));
    task_a.deliverables.factory_branch_anchor = Some(task_a_anchor);
    let rows = collect_epic_branch_statuses(&[task_a.clone()], "main", p);
    assert_eq!(rows[0].unmerged_count, 0, "{:?}", rows[0]);
    assert!(rows[0].content_evolution_note.is_some(), "{:?}", rows[0]);

    let task = epic("cas-epic-1");
    let out = run_epic_close_merge_gate(&task, &base_req(&task.id), "main", p, &[task_a]);
    assert!(
        matches!(
            out,
            EpicCloseGateOutcome::Proceed | EpicCloseGateOutcome::ProceedWithNote(_)
        ),
        "got {out:?}"
    );
}

/// cas-ba4a: the child's anchor exists only on origin (its lane was
/// force-pushed locally and the delivery squash-merged into the epic). The
/// gate fetches the anchor by SHA and proves its content instead of
/// reading the force-pushed lane as "content absent".
#[test]
fn epic_close_fetches_a_missing_child_anchor_by_sha_cas_ba4a() {
    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(
        remote.path(),
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    let author = tempfile::tempdir().unwrap();
    let a = author.path();
    git(a, &["init", "-q", "-b", "main"]);
    std::fs::write(a.join("seed.txt"), "seed\n").unwrap();
    git(a, &["add", "seed.txt"]);
    git(a, &["commit", "-q", "-m", "seed"]);
    git(
        a,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git(a, &["push", "-q", "origin", "main"]);
    git(a, &["checkout", "-q", "-b", "factory/worker"]);
    std::fs::write(a.join("delivery.rs"), "// task A delivery\n").unwrap();
    git(a, &["add", "delivery.rs"]);
    git(a, &["commit", "-q", "-m", "feat: task A delivery"]);
    let task_a_anchor = epic_git_stdout(a, &["rev-parse", "HEAD"]);
    // The PR ref keeps the delivery on origin after the lane moves on.
    git(a, &["push", "-q", "origin", "HEAD:refs/pull/1/head"]);

    // `--no-local` transfers only objects reachable from the cloned
    // heads; a local-path clone would hardlink the whole object store,
    // anchor included.
    let clone = tempfile::tempdir().unwrap();
    let p = clone.path();
    git(
        p,
        &[
            "clone",
            "-q",
            "--no-local",
            remote.path().to_str().unwrap(),
            p.to_str().unwrap(),
        ],
    );
    assert!(
        resolve_branch_sha(p, &format!("{task_a_anchor}^{{commit}}")).is_none(),
        "precondition: the anchor is not in this checkout"
    );
    // Squash-merge A's content into the epic, then force the lane to
    // unrelated next-task work.
    std::fs::write(p.join("delivery.rs"), "// task A delivery\n").unwrap();
    git(p, &["add", "delivery.rs"]);
    git(p, &["commit", "-q", "-m", "squash: task A delivery (#1)"]);
    git(
        p,
        &["checkout", "-q", "-b", "factory/worker", "origin/main"],
    );
    std::fs::write(p.join("next-task.rs"), "// next task\n").unwrap();
    git(p, &["add", "next-task.rs"]);
    git(p, &["commit", "-q", "-m", "feat: next task"]);
    git(p, &["checkout", "-q", "main"]);

    let mut task_a = child("cas-task-a", TaskStatus::Closed, Some("worker"));
    task_a.deliverables.factory_branch_anchor = Some(task_a_anchor.clone());
    let rows = collect_epic_branch_statuses(&[task_a], "main", p);
    assert!(
        resolve_branch_sha(p, &format!("{task_a_anchor}^{{commit}}")).is_some(),
        "the gate fetched the anchor by SHA"
    );
    assert_eq!(rows[0].unmerged_count, 0, "{:?}", rows[0]);
    assert!(!rows[0].blocks_epic_close(), "{:?}", rows[0]);
}

#[test]
fn epic_close_accepts_merged_live_tip_when_recorded_anchor_was_superseded() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let p = dir.path();
    let recorded_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);

    git(p, &["checkout", "-q", "factory/worker"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "--amend",
            "-m",
            "feat: worker patch with amended metadata",
        ],
    );
    let live_tip = epic_git_stdout(p, &["rev-parse", "HEAD"]);
    assert_ne!(recorded_anchor, live_tip);
    assert!(
        git_ref_exists(p, &recorded_anchor),
        "the superseded commit object must remain resolvable"
    );

    let remote = tempfile::tempdir().unwrap();
    git(remote.path(), &["init", "-q", "--bare"]);
    git(
        p,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git(p, &["push", "-q", "-u", "origin", "factory/worker"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge amended tip",
            "factory/worker",
        ],
    );

    assert_eq!(
        count_unmerged_factory_commits(p, &recorded_anchor, "main"),
        1,
        "precondition: the superseded recorded commit is not an ancestor of main"
    );
    assert!(matches!(
        known_unmerged_factory_commits(p, "factory/worker", "main"),
        KnownUnmergedCount::KnownZero
    ));
    assert!(matches!(
        known_unmerged_factory_commits(p, "origin/factory/worker", "main"),
        KnownUnmergedCount::KnownZero
    ));

    let mut child = child("cas-superseded-anchor", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(recorded_anchor.clone());
    child.deliverables.parked_branch = Some("factory/worker".to_string());
    let task = epic("cas-epic-superseded-anchor");
    let req = base_req(&task.id);

    match run_epic_close_merge_gate(&task, &req, "main", p, &[child.clone()]) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&recorded_anchor), "{note}");
            assert!(
                note.contains(&live_tip) || note.contains("accepted squash re-anchor"),
                "{note}"
            );
            assert!(
                note.contains("superseded") || note.contains("task-specific effect survives"),
                "{note}"
            );
        }
        other => panic!("merged live tip must clear a superseded anchor; got {other:?}"),
    }

    let statuses = collect_epic_branch_statuses(&[child], "main", p);
    let report = render_epic_status_report(&task.id, "main", &statuses);
    assert!(
        report.contains("Recorded/live merge-evidence reconciliation"),
        "{report}"
    );
    assert!(report.contains(&recorded_anchor), "{report}");
    assert!(report.contains("factory/worker"), "{report}");
    assert!(
        report.contains(&live_tip) || report.contains("accepted squash re-anchor"),
        "{report}"
    );
}

/// GH #404 / cas-32ee: an epic integration squash can carry a child's
/// patch, followed by a routine bundle rebuild that changes the same file.
/// The original factory anchor is no longer an ancestor, so epic close
/// must re-anchor at the accepted squash and reuse child-close evolution
/// proof instead of reporting the old anchor as stranded.
#[test]
fn epic_close_accepts_squash_then_evolved_child_and_uses_live_lane_count_cas_32ee() {
    let dir = init_epic_repo(&[]);
    let p = dir.path();

    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::write(p.join("hub-web/dist/app.js"), "const version = 'base';\n").unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(p, &["commit", "-q", "-m", "build: seed Commander bundle"]);
    git(p, &["branch", "-f", "factory/worker", "main"]);
    git(p, &["checkout", "-q", "factory/worker"]);

    std::fs::write(
        p.join("hub-web/dist/app.js"),
        "const version = 'delivered-child';\n",
    )
    .unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "fix(cas-child): ship Commander change",
        ],
    );
    let anchor = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--squash", "factory/worker"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "integrate: Commander child batch (cas-child)",
        ],
    );
    let integration = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    std::fs::write(
        p.join("hub-web/dist/app.js"),
        "const version = 'rebuilt-after-integration';\n",
    )
    .unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "build: rebuild Commander bundle after integration",
        ],
    );
    let rebuild = epic_git_stdout(p, &["rev-parse", "HEAD"]);

    // A factory lane can be realigned after delivery. Its current tip is
    // the only valid stranded-count source; the preserved anchor remains
    // delivery evidence and must not contribute a stale count.
    git(p, &["branch", "-f", "factory/worker", "main"]);
    assert_eq!(
        count_unmerged_factory_commits(p, "factory/worker", "main"),
        0,
        "precondition: the live lane is fully integrated"
    );
    assert!(
        count_unmerged_factory_commits(p, &anchor, "main") > 0,
        "precondition: the historical squash anchor remains non-ancestral"
    );

    assert_eq!(
        reanchored_delivery_content_in_parent(p, &anchor, "main"),
        Some(ReanchoredDeliveryContent::Superseded {
            integration: integration.clone(),
            paths: vec!["hub-web/dist/app.js".to_string()],
            commits: vec![rebuild.clone()],
        })
    );

    let mut child = child("cas-child", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(anchor.clone());
    child.deliverables.parked_branch = Some("factory/worker".to_string());
    let statuses = collect_epic_branch_statuses(std::slice::from_ref(&child), "main", p);
    let row = &statuses[0];
    assert_eq!(row.unmerged_count, 0, "{row:?}");
    assert_eq!(row.checked_refs_label(), "factory/worker");
    let evolution = row
        .content_evolution_note
        .as_deref()
        .expect("the squash re-anchor and rebuild must be named");
    assert!(evolution.contains(&integration), "{evolution}");
    assert!(evolution.contains(&rebuild), "{evolution}");

    match run_epic_close_merge_gate(
        &epic("cas-epic-evolved-squash"),
        &base_req("cas-epic-evolved-squash"),
        "main",
        p,
        &[child],
    ) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&integration), "{note}");
            assert!(note.contains(&rebuild), "{note}");
        }
        other => panic!("evolved squash child must not strand the epic: {other:?}"),
    }
}

#[test]
fn squash_merged_child_anchors_reconcile_before_stranded_summary_cas_65e0() {
    let dir = init_epic_repo(&[("alpha", 1), ("bravo", 1), ("charlie", 1)]);
    let bare = tempfile::tempdir().unwrap();
    let p = dir.path();
    let local_parent_before_prs = epic_git_stdout(p, &["rev-parse", "main"]);
    let alpha_anchor = epic_git_stdout(p, &["rev-parse", "factory/alpha"]);
    let bravo_anchor = epic_git_stdout(p, &["rev-parse", "factory/bravo"]);
    let charlie_anchor = epic_git_stdout(p, &["rev-parse", "factory/charlie"]);
    add_origin(p, bare.path());

    // GitHub's squash button leaves both factory refs and their recorded
    // anchors non-ancestral even though their content is now on main.
    for worker in ["alpha", "bravo"] {
        git(
            p,
            &["merge", "-q", "--squash", &format!("factory/{worker}")],
        );
        git(p, &["commit", "-q", "-m", &format!("squash {worker}")]);
    }
    git(p, &["push", "-q", "origin", "main"]);
    git(p, &["reset", "-q", "--hard", &local_parent_before_prs]);

    assert!(count_unmerged_factory_commits(p, &alpha_anchor, "main") > 0);
    assert!(count_unmerged_factory_commits(p, &bravo_anchor, "main") > 0);
    assert!(
        commit_tip_tree_reachable_from(p, &alpha_anchor, "origin/main"),
        "the first squash preserves alpha's exact tip tree in remote parent history"
    );
    assert!(
        anchor_work_patches_equivalent_on_parent(p, &bravo_anchor, "origin/main"),
        "the later squash preserves bravo's patch even though main also carries alpha"
    );
    assert!(
        !anchor_work_patches_equivalent_on_parent(p, &charlie_anchor, "origin/main"),
        "charlie is the genuinely absent control"
    );

    let mut alpha = child("cas-alpha", TaskStatus::Closed, Some("alpha"));
    alpha.deliverables.factory_branch_anchor = Some(alpha_anchor);
    let mut bravo = child("cas-bravo", TaskStatus::Closed, Some("bravo"));
    bravo.deliverables.factory_branch_anchor = Some(bravo_anchor);
    let mut charlie = child("cas-charlie", TaskStatus::Closed, Some("charlie"));
    charlie.deliverables.factory_branch_anchor = Some(charlie_anchor);
    let children = vec![alpha, bravo, charlie];

    let statuses = collect_epic_branch_statuses(&children, "main", p);
    let by_id: std::collections::HashMap<_, _> = statuses
        .iter()
        .map(|row| (row.task_id.as_str(), row))
        .collect();
    assert_eq!(
        by_id["cas-alpha"].unmerged_count, 0,
        "tree-identical squash content must reconcile even while the factory ref stays non-ancestral"
    );
    assert_eq!(
        by_id["cas-bravo"].unmerged_count, 0,
        "patch-equivalent squash content must reconcile independently for every child"
    );
    assert!(
        by_id["cas-charlie"].unmerged_count > 0,
        "affirmatively absent content must remain stranded"
    );

    let report = render_epic_status_report("cas-epic", "main", &statuses);
    assert_eq!(
        report
            .lines()
            .filter(|line| {
                line.starts_with("| cas-") && line.contains("merged (squash, ancestry lost)")
            })
            .count(),
        2,
        "each proven squash merge must be named explicitly: {report}"
    );
    assert!(
        report.contains("1 child task(s) carry stranded factory commits"),
        "only the genuinely absent child may receive hard-block wording: {report}"
    );

    let squash_only = &children[..2];
    assert!(matches!(
        run_epic_close_merge_gate(
            &epic("cas-epic-squash"),
            &base_req("cas-epic-squash"),
            "main",
            p,
            squash_only,
        ),
        EpicCloseGateOutcome::ProceedWithNote(_)
    ));

    match run_epic_close_merge_gate(
        &epic("cas-epic-mixed"),
        &base_req("cas-epic-mixed"),
        "main",
        p,
        &children,
    ) {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(message.contains("cas-charlie"), "{message}");
            assert!(!message.contains("cas-alpha"), "{message}");
            assert!(!message.contains("cas-bravo"), "{message}");
        }
        other => panic!("the absent child must still block epic close, got {other:?}"),
    }
}

#[test]
fn epic_close_rejects_recycled_worker_branch_that_does_not_prove_old_anchor() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let p = dir.path();
    let stranded_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);

    git(p, &["branch", "-D", "factory/worker"]);
    git(p, &["checkout", "-q", "-b", "factory/worker", "main"]);
    std::fs::write(
        p.join("replacement-task.rs"),
        "// unrelated replacement work\n",
    )
    .unwrap();
    git(p, &["add", "replacement-task.rs"]);
    git(p, &["commit", "-q", "-m", "feat: replacement task"]);
    git(p, &["checkout", "-q", "main"]);
    git(
        p,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge replacement task",
            "factory/worker",
        ],
    );

    assert!(git_ref_exists(p, &stranded_anchor));
    assert_eq!(
        count_unmerged_factory_commits(p, &stranded_anchor, "main"),
        1
    );
    assert!(matches!(
        known_unmerged_factory_commits(p, "factory/worker", "main"),
        KnownUnmergedCount::KnownZero
    ));

    let mut child = child("cas-recycled-worker", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(stranded_anchor.clone());
    let task = epic("cas-epic-recycled-worker");
    match run_epic_close_merge_gate(&task, &base_req(&task.id), "main", p, &[child]) {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(message.contains(&stranded_anchor), "{message}");
        }
        other => panic!("a recycled branch cannot prove the old task; got {other:?}"),
    }
}

#[test]
fn epic_close_rejects_worker_branch_reset_to_parent_without_anchor_content() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let p = dir.path();
    let stranded_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);
    git(p, &["branch", "-f", "factory/worker", "main"]);

    assert!(git_ref_exists(p, &stranded_anchor));
    assert_eq!(
        count_unmerged_factory_commits(p, &stranded_anchor, "main"),
        1
    );
    assert!(matches!(
        known_unmerged_factory_commits(p, "factory/worker", "main"),
        KnownUnmergedCount::KnownZero
    ));

    let mut child = child("cas-reset-worker", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(stranded_anchor.clone());
    let task = epic("cas-epic-reset-worker");
    match run_epic_close_merge_gate(&task, &base_req(&task.id), "main", p, &[child]) {
        EpicCloseGateOutcome::Reject(message) => {
            assert!(message.contains(&stranded_anchor), "{message}");
        }
        other => panic!("reset-to-parent cannot prove the task was merged; got {other:?}"),
    }
}

#[test]
fn epic_close_accepts_content_proof_when_parked_branch_vanished() {
    let dir = init_epic_repo(&[("alice", 1), ("bob", 0)]);
    let p = dir.path();
    let stranded_anchor = epic_git_stdout(p, &["rev-parse", "factory/alice"]);
    git(p, &["cherry-pick", "--no-commit", &stranded_anchor]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "integrate alice patch under rewritten commit",
        ],
    );
    git(p, &["branch", "-D", "factory/alice"]);

    assert_eq!(
        count_unmerged_factory_commits(p, &stranded_anchor, "main"),
        1,
        "the recorded SHA remains non-ancestral"
    );
    assert!(
        commit_patches_cherry_equivalent_on_parent(p, &stranded_anchor, "main"),
        "the anchor has task-specific content proof, so only the vanished \
             parked branch should prevent reconciliation"
    );
    assert!(matches!(
        known_unmerged_factory_commits(p, "factory/bob", "main"),
        KnownUnmergedCount::KnownZero
    ));

    let mut reassigned = child("cas-missing-parked", TaskStatus::Closed, Some("bob"));
    reassigned.deliverables.parked_branch = Some("factory/alice".to_string());
    reassigned.deliverables.factory_branch_anchor = Some(stranded_anchor.clone());
    let task = epic("cas-epic-missing-parked");
    match run_epic_close_merge_gate(&task, &base_req(&task.id), "main", p, &[reassigned]) {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&stranded_anchor), "{note}");
            assert!(
                note.contains("factory/alice unresolved")
                    || note.contains("accepted squash re-anchor"),
                "{note}"
            );
            assert!(
                note.contains("task-specific content is proven")
                    || note.contains("task-specific effect survives"),
                "{note}"
            );
        }
        other => panic!(
            "affirmative anchor content proof must outrank a vanished historical branch; got {other:?}"
        ),
    }
}

/// cas-eaf8: task-specific anchoring must retain the guard's teeth.
/// A child's own recorded anchor that is not on the epic branch still
/// hard-blocks epic close.
#[test]
fn epic_close_rejects_genuinely_unmerged_child_anchor() {
    let dir = init_epic_repo(&[("worker", 1)]);
    let p = dir.path();
    let unmerged_anchor = epic_git_stdout(p, &["rev-parse", "factory/worker"]);
    let mut child = child("cas-unmerged", TaskStatus::Closed, Some("worker"));
    child.deliverables.factory_branch_anchor = Some(unmerged_anchor);
    child.deliverables.parked_branch = Some("factory/worker".to_string());
    let task = epic("cas-epic-blocked");
    let req = base_req(&task.id);

    match run_epic_close_merge_gate(&task, &req, "main", p, &[child]) {
        EpicCloseGateOutcome::Reject(msg) => {
            assert!(msg.lines().any(crate::mcp::tools::core::task::lifecycle::close_ops::gate_preflight::is_merge_handoff), "missing hard block: {msg}");
            assert!(msg.contains("cas-unmerged"), "missing child id: {msg}");
            assert!(
                msg.contains("factory/worker"),
                "missing parked branch: {msg}"
            );
        }
        other => panic!("genuinely unmerged child anchor must Reject, got {other:?}"),
    }
}

#[test]
fn epic_close_with_bypass_still_rejects_on_unmerged_child() {
    // Bypass-immunity at the structural level — gate has no
    // bypass parameter — and behavioral level — even with
    // bypass=Some(true) on the request, the gate rejects.
    let dir = init_epic_repo(&[("alpha", 1)]);
    let subtasks = vec![child("cas-c1", TaskStatus::InProgress, Some("alpha"))];
    let task = epic("cas-epic-bypass");
    let mut req = base_req(&task.id);
    req.supervisor_override = Some(true);
    req.reason = Some("supervisor wants to skip review".to_string());

    let out = run_epic_close_merge_gate(&task, &req, "main", dir.path(), &subtasks);
    match out {
        EpicCloseGateOutcome::Reject(msg) => {
            assert!(
                msg.contains("supervisor_override=true"),
                "rejection must spell out bypass-immunity policy: {msg}"
            );
        }
        other => panic!("supervisor_override must NOT skip the epic merge gate, got {other:?}"),
    }
}

#[test]
fn epic_close_gate_skips_non_epic_tasks() {
    // Symmetrical to cas-95ce's per-task gate: this one only fires
    // on Epic-type tasks.
    let dir = init_epic_repo(&[("alpha", 5)]);
    let subtasks = vec![child("cas-c1", TaskStatus::InProgress, Some("alpha"))];
    let task = child("cas-not-epic", TaskStatus::InProgress, None); // non-epic
    let req = base_req(&task.id);

    let out = run_epic_close_merge_gate(&task, &req, "main", dir.path(), &subtasks);
    assert!(
        matches!(out, EpicCloseGateOutcome::Proceed),
        "non-epic task must skip this gate, got {out:?}"
    );
}

// --- snapshot test on report shape --------------------------------------

#[test]
fn epic_status_report_snapshot_shape_is_stable() {
    // Pin the exact report layout. Future contributors changing
    // the markdown structure must update this assertion deliberately.
    let statuses = vec![
        EpicChildBranchStatus {
            task_id: "cas-aaaa".to_string(),
            task_status: TaskStatus::Closed,
            assignee: Some("alpha".to_string()),
            dead_or_stale_assignee: false,
            recorded_anchor: None,
            factory_branch: Some("factory/alpha".to_string()),
            additional_factory_branches: Vec::new(),
            unmerged_count: 0,
            last_commit_unix: Some(1735689600), // 2025-01-01 00:00 UTC
            merge_evidence_note: None,
            content_evolution_note: None,
            dropped_paths: Vec::new(),
            content_check_error: None,
            // cas-2a99: the incident shape — local ref gone after worker
            // shutdown, count read from the origin fallback.
            checked_ref_reads: vec![CheckedRefRead::Origin {
                requested: "factory/alpha".to_string(),
                read: "origin/factory/alpha".to_string(),
            }],
            refs_unresolved: false,
            content_directions: Vec::new(),
        },
        EpicChildBranchStatus {
            task_id: "cas-bbbb".to_string(),
            task_status: TaskStatus::InProgress,
            assignee: Some("bravo".to_string()),
            dead_or_stale_assignee: false,
            recorded_anchor: None,
            factory_branch: Some("factory/bravo".to_string()),
            additional_factory_branches: Vec::new(),
            unmerged_count: 2,
            last_commit_unix: Some(1735776000), // 2025-01-02 00:00 UTC
            merge_evidence_note: None,
            content_evolution_note: None,
            dropped_paths: Vec::new(),
            content_check_error: None,
            checked_ref_reads: vec![CheckedRefRead::Local {
                requested: "factory/bravo".to_string(),
            }],
            refs_unresolved: false,
            content_directions: Vec::new(),
        },
        EpicChildBranchStatus {
            task_id: "cas-cccc".to_string(),
            task_status: TaskStatus::InProgress,
            assignee: None,
            dead_or_stale_assignee: false,
            recorded_anchor: None,
            factory_branch: None,
            additional_factory_branches: Vec::new(),
            unmerged_count: 0,
            last_commit_unix: None,
            merge_evidence_note: None,
            content_evolution_note: None,
            dropped_paths: Vec::new(),
            content_check_error: None,
            checked_ref_reads: Vec::new(),
            refs_unresolved: false,
            content_directions: Vec::new(),
        },
    ];
    let report = render_epic_status_report("cas-754b", "epic/foo", &statuses);

    // Status column uses TaskStatus's Display impl (snake_case:
    // closed, in_progress) per round-1 cas-code-review fix —
    // matches the rest of the CLI's status rendering.
    let expected = "\
Epic cas-754b — factory branch status\n\
Parent branch: epic/foo\n\
\n\
| Task | Status | Assignee | Factory branch | Checked ref | Unmerged | Last commit |\n\
|------|--------|----------|----------------|-------------|----------|-------------|\n\
| cas-aaaa | closed | alpha | factory/alpha | origin/factory/alpha (local factory/alpha missing) | 0 | 2025-01-01 00:00 UTC |\n\
| cas-bbbb | in_progress | bravo | factory/bravo | factory/bravo | 2 | 2025-01-02 00:00 UTC |\n\
| cas-cccc | in_progress | — | — | — | — | — |\n\
\n\
⚠️  1 child task(s) carry stranded factory commits. \
Epic close will be hard-blocked until they are merged.\n";

    assert_eq!(
        report, expected,
        "report shape regressed; review and update if intentional"
    );
}

// --- Lower-level helpers ------------------------------------------------

#[test]
fn format_unix_timestamp_is_iso_utc() {
    // 1735689600 = 2025-01-01T00:00:00Z
    assert_eq!(format_unix_timestamp(1735689600), "2025-01-01 00:00 UTC");
}

#[test]
fn last_commit_unix_returns_none_for_missing_branch() {
    let dir = init_epic_repo(&[]);
    assert_eq!(last_commit_unix(dir.path(), "factory/ghost"), None);
}

#[test]
fn last_commit_unix_returns_some_for_existing_branch() {
    let dir = init_epic_repo(&[("alpha", 1)]);
    let ts = last_commit_unix(dir.path(), "factory/alpha");
    assert!(ts.is_some(), "branch with commits must yield Some(ts)");
    assert!(ts.unwrap() > 0);
}
