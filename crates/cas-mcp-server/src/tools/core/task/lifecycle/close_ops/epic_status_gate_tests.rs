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

pub fn git(dir: &std::path::Path, args: &[&str]) {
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

pub fn epic_git_stdout(dir: &std::path::Path, args: &[&str]) -> String {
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
pub fn init_epic_repo(workers_with_strands: &[(&str, usize)]) -> TempDir {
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

pub fn child(id: &str, status: TaskStatus, assignee: Option<&str>) -> Task {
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

pub fn epic(id: &str) -> Task {
    Task {
        id: id.to_string(),
        title: format!("epic {id}"),
        status: TaskStatus::InProgress,
        task_type: TaskType::Epic,
        ..Default::default()
    }
}

pub fn base_req(id: &str) -> TaskCloseRequest {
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
    assert!(!report.contains("(no child tasks)"), "{report}");

    // The first child alone looks clean, but the next page has an unreadable ref.
    let collection = collect_epic_branch_statuses_with_options(
        &subtasks, "main", dir.path(),
        EpicStatusOptions { limit: Some(1), ..EpicStatusOptions::full_unbounded() },
    );
    let page = render_epic_status_collection("cas-epic", "main", &collection, &[], &[], false);
    assert!(!page.contains("All child factory branches are merged"), "{page}");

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
    let dir = init_epic_repo(&[("removed", 1), ("pending", 1)]);
    let p = dir.path();

    // A second reachable delivery was removed later without a supersession receipt.
    git(p, &["merge", "-q", "--ff-only", "factory/removed"]);
    let mut removed = child("cas-removed", TaskStatus::Closed, Some("removed"));
    removed.deliverables.factory_branch_anchor = Some(epic_git_stdout(p, &["rev-parse", "HEAD"]));
    git(p, &["rm", "-q", "removed-0.rs"]);
    git(p, &["commit", "-q", "-m", "remove helper"]);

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
    let children = [
        task,
        removed,
        child("cas-pending", TaskStatus::Closed, Some("pending")),
    ];
    let collect = |tasks: &[Task], offset, limit| {
        collect_epic_branch_statuses_with_options(
            tasks,
            "main",
            p,
            EpicStatusOptions { offset, limit, ..EpicStatusOptions::full_unbounded() },
        )
    };
    let render = |collection: &EpicStatusCollection, retained: &[String], partial| {
        render_epic_status_collection("cas-epic", "main", collection, &[], retained, partial)
    };
    let reachable = &children[..2];
    let mut complete = collect(reachable, 0, None);
    let review = render(&complete, &[], false);
    assert!(complete.statuses[0].blocks_epic_close(), "{review}");
    assert_eq!(complete.statuses[0].dropped_paths, ["shared.rs"], "{review}");
    assert_eq!(complete.statuses[1].dropped_paths, ["removed-0.rs"], "{review}");
    assert_eq!(review.matches("0 (content dropped)").count(), 2, "{review}");
    assert!(!review.contains("All child factory branches are merged"), "{review}");
    assert!(review.contains("Unmerged: 0 | content issues: 2"), "{review}");
    assert!(review.contains("stranded_branch_override"), "{review}");
    assert!(!review.contains("stranded factory commits"), "{review}");
    assert!(matches!(
        run_epic_close_merge_gate(&epic("cas-epic"), &base_req("cas-epic"), "main", p, reachable),
        EpicCloseGateOutcome::Reject(_)
    ));

    let mixed = render(&collect(&children, 0, None), &[], false);
    assert!(mixed.contains("1 child task(s) carry stranded factory commits"), "{mixed}");
    assert!(!mixed.contains("stranded_branch_override"), "{mixed}");

    // A page can hide a real loss before it, unmerged work after it, or both.
    let check_partial = |report: String| {
        assert!(report.contains("removed-0.rs") && report.contains("Review each listed path"), "{report}");
        assert!(!report.contains("stranded_branch_override"), "{report}");
        assert!(!report.contains("All child factory branches are merged"), "{report}");
    };
    for page in [
        collect(&children, 1, Some(1)),
        collect(&children, 0, Some(2)),
        collect(reachable, 1, None),
    ] {
        let report = render(&page, &[], false);
        assert!(report.contains("Review incomplete"), "{report}");
        check_partial(report);
    }
    check_partial(render(&complete, &[], true));
    check_partial(render(&complete, &["cas-removed".into()], false));
    complete.budget_exhausted = true;
    check_partial(render(&complete, &[], false));

    let mut missing = child("cas-missing", TaskStatus::Closed, Some("missing"));
    for parked in ["factory/missing", "factory/worker"] {
        missing.deliverables.parked_branch = Some(parked.into());
        let tasks = [children[1].clone(), missing.clone()];
        check_partial(render(&collect(&tasks, 0, None), &[], false));
    }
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
pub fn init_anchor_repo(land_work: bool) -> (TempDir, TempDir, String) {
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

#[cfg(test)]
mod lane_evidence;
