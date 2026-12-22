//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/close_ops/merge_state_gate_tests/delivery_content.rs` that need the `cas` application.

use cas_types::{Task, TaskStatus};
use tempfile::TempDir;

use crate::mcp::tools::core::task::lifecycle::close_ops::commit_receipt_gate::{
    ZeroCommitCloseOutcome, check_zero_commit_close, validate_task_commit_receipt,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::delivery_content_gate::{
    epic_anchor_content_presence, run_factory_branch_merge_gate,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_gate::{
    MergeStateGateOutcome, TaskCommitAttribution, run_factory_branch_merge_gate_with_attribution,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::delivery_content::{
    epic_merge_lane_fixture, f2eb_commit, lane_rewrote_file_then_synced_main,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::merge_state_gate_tests::{
    base_req, git, git_command, head_sha, init_factory_repo, rev_parse_local, window_at, worker_task,
};
use crate::mcp::tools::core::task::lifecycle::close_ops::{
    DeliveryContentPresence, collect_epic_branch_statuses, delivery_content_presence_on_target,
    delivery_content_presence_on_target_for_task, regenerated_artifact_drop_note,
};

#[test]
fn stale_merge_cannot_resurrect_lost_line_ownership_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "legacy();\nkeep();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "stale integration"]);
    // A stale side copies identical text without owning delivery.
    // A later edit of that copy must not resurrect the dropped line.
    git(p, &["checkout", "-b", "stale", &format!("{delivery}^1")]);
    std::fs::write(p.join("work.rs"), "legacy();\nkeep();\nunrelated();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "stale side"]);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "stale", "-m", "merge stale side"]);
    std::fs::write(p.join("work.rs"), "modern();\nkeep();\nunrelated();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "replace delivered line"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

#[test]
fn release_view_requires_transformation_proof_cas_9c84f() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::create_dir_all(p.join(".claude")).unwrap();
    std::fs::write(p.join(".claude/CODEMAP.md"), "delivered module\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "drop view"]);
    assert_eq!(delivery_content_presence_on_target_for_task(p, &delivery, "main", "cas-test1"),
        DeliveryContentPresence::Dropped { paths: vec![".claude/CODEMAP.md".into()] });
}

#[test]
fn unrelated_edit_cannot_explain_a_missing_line_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "drop delivery"]);
    std::fs::write(p.join("work.rs"), "unrelated();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "unrelated later path edit"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

/// GH #1404: the worker renames its migration while merging the target,
/// so the rename belongs to the delivery anchor itself. cas-68d2: its
/// migration ID changes too; the final tree, not the old blob, is delivery.
#[test]
fn migration_renamed_inside_own_anchor_merge_is_delivered_gh1404() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let old = "migrations/20261027200000_watched_creators.sql";
    let new = "migrations/20261027210000_watched_creators.sql";
    std::fs::create_dir_all(p.join("migrations")).unwrap();
    let body = |id| format!("-- migration {id}\nCREATE TABLE watched_creators (\n  id INT PRIMARY KEY,\n  name TEXT NOT NULL\n);\n");
    std::fs::write(p.join(old), body(289)).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-test1: add watched creators migration"]);
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("sibling.sql"), "CREATE TABLE sibling (id INT);\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-qm", "cas-beef: sibling migration"]);
    git(p, &["checkout", "factory/worker"]);
    git(p, &["merge", "--no-ff", "--no-commit", "main"]);
    git(p, &["mv", old, new]);
    std::fs::write(p.join(new), body(290)).unwrap();
    git(p, &["add", new]);
    git(p, &["commit", "-qm", "cas-test1: sync target and rename migration"]);
    let anchor = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "integrate delivery"]);

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let mut window = window_at(0, "anchor rename");
    window.identity.task_id = Some(task.id.clone());
    let outcome = || run_factory_branch_merge_gate_with_attribution(
        &task, &req, "main", p,
        TaskCommitAttribution { receipt: None, window: Some(&window) },
    );
    let delivered = outcome();
    assert!(
        matches!(delivered, MergeStateGateOutcome::Proceed | MergeStateGateOutcome::ProceedWithNote(_)),
        "the renumbered migration inside its own anchor must be delivered: {delivered:?}"
    );

    // Reachability and the old path's absence cannot excuse losing the
    // renamed file after integration.
    git(p, &["rm", new]);
    git(p, &["commit", "-qm", "drop renamed migration"]);
    let dropped = outcome();
    assert!(matches!(&dropped, MergeStateGateOutcome::Reject(_)), "{dropped:?}");
    // Matching bytes after lost ownership are still not delivery.
    std::fs::create_dir_all(p.join("migrations")).unwrap();
    std::fs::write(p.join(new), body(290)).unwrap();
    git(p, &["add", new]);
    git(p, &["commit", "-qm", "unrelated recreation of migration"]);
    let recreated = outcome();
    assert!(matches!(&recreated, MergeStateGateOutcome::Reject(_)), "{recreated:?}");
}

#[test]
fn editing_an_inserted_neighbor_is_not_line_evolution_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "main"]);
    std::fs::write(p.join("work.rs"), "base();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "baseline"]);
    git(p, &["checkout", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("work.rs"), "delivered();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "-s", "ours", "factory/worker", "-m", "drop delivery"]);
    for content in ["base();\nneighbor();\n", "base();\nnew_neighbor();\n"] {
        std::fs::write(p.join("work.rs"), content).unwrap();
        git(p, &["add", "work.rs"]);
        git(p, &["commit", "-qm", "edit neighbor"]);
    }
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

#[test]
fn deleting_a_delivered_line_still_rejects_cas_0930() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("work.rs"), "delivered();\nkeep();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "cas-test1: delivery"]);
    let delivery = head_sha(p);
    git(p, &["checkout", "main"]);
    git(p, &["merge", "--no-ff", "factory/worker", "-m", "accept delivery"]);
    std::fs::write(p.join("work.rs"), "keep();\n").unwrap();
    git(p, &["add", "work.rs"]);
    git(p, &["commit", "-qm", "delete delivered line"]);
    assert_eq!(delivery_content_presence_on_target(p, &delivery, "main"),
        DeliveryContentPresence::Dropped { paths: vec!["work.rs".into()] });
}

/// cas-2ea6: the cas-9dee shape. A lane's reference-history ledger records
/// the hash of a draft it later rewrote away, so that version never ships.
/// The integration regenerates the ledger from the merged history inside
/// the merge, and the lane-only line is gone. The target's ledger equals a
/// fresh generator run for the dropped key, so the delivery is not
/// dropped. A target ledger that differs from a fresh run still refuses,
/// and a target generator without `--only` is never run.
#[test]
fn regenerated_reference_history_is_not_a_dropped_delivery_cas_2ea6() {
    const GENERATOR: &str = include_str!("../../../scripts/gen-builtin-reference-history.sh");
    const LEDGER: &str = "cas-cli/src/builtins/reference-history.json";
    let dir = init_factory_repo("worker");
    let p = dir.path();
    let write = |relative: &str, body: &str| {
        let path = p.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    };
    let generate = || {
        let run = crate::bounded_process::Command::new("bash")
            .arg("scripts/gen-builtin-reference-history.sh")
            .current_dir(p)
            .output()
            .unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(p.join(LEDGER)).unwrap()).unwrap()
    };
    git(p, &["checkout", "-q", "main"]);
    write("scripts/gen-builtin-reference-history.sh", GENERATOR);
    write("cas-cli/src/builtins/agents/task-verifier.body.md", "Verify the task.\n");
    write("cas-cli/src/builtins/agents/task-verifier.codex-wording.json", "{\"lines\": {}, \"text\": {}}\n");
    write("cas-cli/src/builtins/skills/demo/SKILL.md", "# Demo\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "builtins"]);
    generate();
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "ledger"]);

    // The lane drafts a reference and records it, then rewrites the draft;
    // its ledger keeps the draft's hash beside the shipped version's.
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    write("cas-cli/src/builtins/skills/demo/references/guide.md", "# Guide draft\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "cas-test1: draft the guide"]);
    let draft = generate();
    git(p, &["checkout", "-q", "--", LEDGER]);
    git(p, &["reset", "-q", "--hard", "HEAD~1"]);
    write("cas-cli/src/builtins/skills/demo/references/guide.md", "# Guide\n");
    git(p, &["add", "-A"]);
    git(p, &["commit", "-q", "-m", "cas-test1: add the guide"]);
    let mut lane = generate();
    let key = "skills/demo/references/guide.md";
    let mut hashes: Vec<serde_json::Value> = lane["files"][key].as_array().unwrap().clone();
    hashes.extend(draft["files"][key].as_array().unwrap().iter().cloned());
    hashes.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    hashes.dedup();
    lane["files"][key] = serde_json::Value::Array(hashes);
    write(LEDGER, &(serde_json::to_string_pretty(&lane).unwrap() + "\n"));
    git(p, &["commit", "-q", "-am", "cas-test1: record the guide in the ledger"]);
    let anchor = head_sha(p);

    // The integration regenerates the ledger from the merged history.
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "merge factory/worker cas-test1"]);
    generate();
    git(p, &["commit", "-q", "-a", "--amend", "--no-edit"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor.clone());
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::ProceedWithNote(note) => assert!(note.contains("cas-2ea6"), "{note}"),
        other => panic!("a ledger equal to a fresh run is delivered: {other:?}"),
    }

    // A target ledger that is not a fresh run (a hand edit drops the
    // shipped version's hash) still refuses.
    let mut stale = generate();
    stale["files"][key] = serde_json::json!([]);
    write(LEDGER, &(serde_json::to_string_pretty(&stale).unwrap() + "\n"));
    git(p, &["commit", "-q", "-am", "hand-edit the ledger"]);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED") && message.contains(LEDGER), "{message}")
        }
        other => panic!("a ledger that differs from a fresh run still refuses: {other:?}"),
    }

    // A target generator without `--only` ignores the arguments and
    // rewrites the caller's checkout: it is never run, and the drop stands.
    write(
        "scripts/gen-builtin-reference-history.sh",
        &format!("#!/usr/bin/env bash\necho rewritten > {LEDGER}\n"),
    );
    git(p, &["commit", "-q", "-am", "an older generator"]);
    assert!(matches!(
        run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p),
        MergeStateGateOutcome::Reject(_)
    ));
    let status = git_command(p, &["status", "--porcelain"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout), "", "the gate must not rewrite the checkout");
}

/// cas-7f95: the cas-db9d shape. A delivery's changelog.d fragment lands,
/// then the release commit promotes it into CHANGELOG.md with the real
/// scripts/release_changelog.py and deletes the file. Closing afterwards
/// is no drop. It still is when the target later loses the entry, when a
/// non-release commit deleted the fragment, when the release commit did
/// not add the fragment's lines (they only sit in an older section), and
/// when the fragment names another task. An epic close also accepts its
/// children's fragments (supervisor decision).
#[test]
fn a_release_promoted_changelog_fragment_is_not_a_dropped_delivery_cas_7f95() {
    const PROMOTER: &str = include_str!("../../../scripts/release_changelog.py");
    const ENTRY: &str = "- **Kept entry** — Was: lost at release. Now: kept.";
    // (fragment owner, how the target removes the fragment)
    let build = |owner: &str, removal: &str, evolved: bool| {
        let dir = init_factory_repo("worker");
        let p = dir.path().to_path_buf();
        let fragment = format!("changelog.d/{owner}.md");
        let write = |relative: &str, body: &str| {
            let path = p.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        };
        let older = if removal == "older section" { format!("{ENTRY}\n") } else { String::new() };
        git(&p, &["checkout", "-q", "main"]);
        write("CHANGELOG.md", &format!("# Changelog\n\n## [Unreleased]\n\n## [1.0.0] - 2026-11-01\n\n- The base release.\n{older}"));
        write("scripts/release_changelog.py", PROMOTER);
        // cas-799e5: the cas-af35 shape also ships overview and bug-family
        // fragments plus rebuilt dist, which the release consolidates.
        write("docs/PRODUCT_OVERVIEW.md", "# Product overview\n\n## Factory\n\n- Existing capability.\n");
        write("docs/qa/journeys.yaml", "bug_families: {}\n");
        write("hub-web/dist/app.js", "bundle(1);\n");
        git(&p, &["add", "-A"]);
        git(&p, &["commit", "-q", "-m", "changelog"]);
        git(&p, &["checkout", "-q", "-B", "factory/worker", "main"]);
        if evolved {
            write(&fragment, "### Fixed — Factory\n\n- **Draft entry** — Was: first. Now: first.\n");
            write(&format!("docs/product-overview.d/{owner}.md"), "## Factory\n\n- A first draft.\n");
            git(&p, &["add", "-A"]);
            git(&p, &["commit", "-q", "-m", "cas-test1: draft fragments"]);
        }
        write(&fragment, &format!("### Fixed — Factory\n\n{ENTRY}\n"));
        write(&format!("docs/product-overview.d/{owner}.md"), "## Factory\n\n- Fresh activity shows without a phase.\n");
        write(&format!("docs/qa/bug-families/{owner}-activity.yaml"), &format!("tasks:\n  - {owner}\nsummary: activity without a phase\n"));
        write("hub-web/dist/app.js", "bundle(2);\n");
        write("src/feature.rs", "pub fn feature() {}\n");
        git(&p, &["add", "-A"]);
        git(&p, &["commit", "-q", "-m", "cas-test1: feature and changelog fragment"]);
        if evolved {
            git(&p, &["checkout", "-q", "main"]);
            write("unrelated.txt", "main moved on\n");
            git(&p, &["add", "-A"]);
            git(&p, &["commit", "-q", "-m", "unrelated main work"]);
            git(&p, &["checkout", "-q", "factory/worker"]);
            git(&p, &["merge", "--no-ff", "-q", "main", "-m", "Merge main into the delivery"]);
        }
        let anchor = head_sha(&p);
        // The release happens on the train before main ever has the fragment.
        git(&p, &["checkout", "-q", "-b", "epic/release", "main"]);
        git(&p, &["merge", "--no-ff", "-q", "factory/worker", "-m", "merge factory/worker cas-test1"]);
        match removal {
            "release" | "source drop" => {
                let promoted = crate::bounded_process::Command::new("python3")
                    .args(["scripts/release_changelog.py", "promote", "CHANGELOG.md", "1.0.1", "2026-11-04", "1.0.0"])
                    .current_dir(&p)
                    .output()
                    .unwrap();
                assert!(promoted.status.success(), "{}", String::from_utf8_lossy(&promoted.stderr));
                assert!(!p.join(&fragment).exists(), "the release promotion deletes the fragment");
                write("docs/qa/journeys.yaml", &format!("bug_families:\n  {owner}-activity:\n    tasks:\n      - {owner}\n    summary: activity without a phase\n"));
                git(&p, &["rm", "-q", &format!("docs/product-overview.d/{owner}.md"), &format!("docs/qa/bug-families/{owner}-activity.yaml")]);
                write("hub-web/dist/app.js", "bundle(3);\n");
                git(&p, &["add", "-A"]);
                git(&p, &["commit", "-q", "-m", "release: v1.0.1"]);
            }
            "chore" => {
                let changelog = std::fs::read_to_string(p.join("CHANGELOG.md")).unwrap();
                write("CHANGELOG.md", &changelog.replace("## [Unreleased]\n", &format!("## [Unreleased]\n\n{ENTRY}\n")));
                git(&p, &["rm", "-q", &fragment]);
                git(&p, &["commit", "-q", "-am", "chore: tidy changelog"]);
            }
            _ => {
                let changelog = std::fs::read_to_string(p.join("CHANGELOG.md")).unwrap();
                write("CHANGELOG.md", &changelog.replace("## [Unreleased]\n", "## [Unreleased]\n\n## [1.0.1] - 2026-11-04\n\n- Something else shipped.\n"));
                git(&p, &["rm", "-q", &fragment]);
                git(&p, &["commit", "-q", "-am", "release: v1.0.1"]);
            }
        }
        let release = head_sha(&p);
        git(&p, &["checkout", "-q", "main"]);
        git(&p, &["merge", "--no-ff", "--no-commit", "-q", "epic/release"]);
        if removal == "source drop" {
            write("src/feature.rs", "// lost feature\n");
        }
        git(&p, &["add", "-A"]);
        git(&p, &["commit", "-q", "-m", "merge released train"]);
        let mut task = worker_task("worker");
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        (dir, task, anchor, fragment, release)
    };
    let refused = |dir: &TempDir, task: &Task, fragment: &str, case: &str| {
        match run_factory_branch_merge_gate(task, &base_req(&task.id), "main", dir.path()) {
            MergeStateGateOutcome::Reject(_) => assert!(matches!(
                delivery_content_presence_on_target_for_task(dir.path(), task.deliverables.factory_branch_anchor.as_deref().unwrap(), "main", &task.id),
                DeliveryContentPresence::Dropped { paths } if paths.iter().any(|path| path == fragment)
            ), "{case}"),
            other => panic!("{case} must still refuse: {other:?}"),
        }
    };

    let (dir, task, _, fragment, release) = build("cas-test1", "release", false);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", dir.path()) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&task.id) && note.contains(&fragment) && note.contains(&release[..12]), "{note}")
        }
        other => panic!("a release-promoted fragment is delivered: {other:?}"),
    }
    assert!(
        matches!(
            check_zero_commit_close(
                dir.path(), "main", &task.id, &task.task_type, None, false,
                task.deliverables.factory_branch_anchor.as_deref(), None, None,
            ),
            ZeroCommitCloseOutcome::Proceed,
        ),
        "the parked close path accepts the released tree"
    );
    let p = dir.path();
    let changelog = std::fs::read_to_string(p.join("CHANGELOG.md")).unwrap();
    std::fs::write(p.join("CHANGELOG.md"), changelog.replace(&format!("{ENTRY}\n"), "")).unwrap();
    git(p, &["commit", "-q", "-am", "lose the promoted entry"]);
    refused(&dir, &task, &fragment, "a target that later loses the promoted entry");

    let (dir, task, _, _, _) = build("cas-test1", "source drop", false);
    refused(&dir, &task, "src/feature.rs", "a real source drop beside promoted metadata");
    let (dir, task, _, fragment, _) = build("cas-test1", "chore", false);
    refused(&dir, &task, &fragment, "a non-release commit that deletes the fragment");
    let (dir, task, _, fragment, _) = build("cas-test1", "older section", false);
    refused(&dir, &task, &fragment, "a release that did not add the fragment's lines");
    assert!(
        matches!(
            check_zero_commit_close(
                dir.path(), "main", &task.id, &task.task_type, None, false,
                task.deliverables.factory_branch_anchor.as_deref(), None, None,
            ),
            ZeroCommitCloseOutcome::AmbiguousCodeTask(_),
        ),
        "a release tag without the fragment's changelog lines stays dropped"
    );

    let (dir, task, anchor, fragment, release) = build("cas-other", "release", false);
    refused(&dir, &task, &fragment, "another task's fragment");
    let sibling = Task { id: "cas-other".into(), ..task.clone() };
    let (presence, note) = epic_anchor_content_presence(&task, &[task.clone(), sibling], dir.path(), &anchor, "main");
    assert!(
        matches!(presence, DeliveryContentPresence::Present { .. })
            && note.as_deref().is_some_and(|note| note.contains("cas-other") && note.contains(&fragment) && note.contains(&release[..12])),
        "an epic close accepts its child's promoted fragment: {presence:?} {note:?}"
    );

    let (dir, task, anchor, _, _) = build("cas-test1", "release", true);
    let (presence, note) = epic_anchor_content_presence(&task, std::slice::from_ref(&task), dir.path(), &anchor, "main");
    let accepted = match &presence {
        DeliveryContentPresence::Present { .. } | DeliveryContentPresence::Superseded { .. } => true,
        DeliveryContentPresence::Dropped { paths } => regenerated_artifact_drop_note(dir.path(), &anchor, paths).is_some(),
        DeliveryContentPresence::Unknown { .. } => false,
    };
    assert!(accepted, "an epic close accepts a fragment the task rewrote before the release folded it: {presence:?} {note:?}");
}

/// cas-baf7 (cas-06e9 shape): two Commander tasks each commit source plus
/// a rebuilt `hub-web/dist` bundle. The second integration resolves the
/// bundle conflict by rebuilding dist from the merged source, so neither
/// branch's minified line survives verbatim. Both deliveries close on their
/// present source. A delivery whose source the integration dropped, or one
/// that delivered only bundle output, is still refused.
#[test]
fn rebuilt_dist_bundle_does_not_drop_source_deliveries_cas_baf7() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 0;\n").unwrap();
    std::fs::write(p.join("hub-web/src/b.ts"), "export const b = 0;\n").unwrap();
    std::fs::write(p.join("hub-web/dist/app.js"), "var bundle=\"a0b0\";\n").unwrap();
    git(p, &["add", "hub-web"]);
    git(p, &["commit", "-q", "-m", "build: seed Commander"]);
    let delivery = |branch: &str, source: &str, line: &str, bundle: &str| {
        git(p, &["checkout", "-q", "-B", branch, "main"]);
        std::fs::write(p.join(source), line).unwrap();
        std::fs::write(p.join("hub-web/dist/app.js"), bundle).unwrap();
        git(p, &["add", "hub-web"]);
        git(p, &["commit", "-q", "-m", &format!("feat: {source} with rebuilt bundle")]);
        rev_parse_local(p, "HEAD")
    };
    let worker = delivery(
        "factory/worker",
        "hub-web/src/a.ts",
        "export const a = 1;\n",
        "var bundle=\"a1b0\";\n",
    );
    let other = delivery(
        "factory/other",
        "hub-web/src/b.ts",
        "export const b = 1;\n",
        "var bundle=\"a0b1\";\n",
    );
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/other", "-m", "merge other"]);
    // The bundle conflicts; the supervisor rebuilds dist from merged source.
    let _ = git_command(p, &["merge", "--no-ff", "--no-commit", "factory/worker"]).status();
    std::fs::write(p.join("hub-web/dist/app.js"), "var bundle=\"a1b1\";\n").unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(p, &["commit", "-q", "--no-edit", "-m", "merge worker; rebuild Commander bundle"]);

    for (assignee, anchor) in [("worker", &worker), ("other", &other)] {
        let mut task = worker_task(assignee);
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        let outcome = run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p);
        match outcome {
            MergeStateGateOutcome::ProceedWithNote(note) => assert!(
                note.contains("regenerated build artifact path(s) hub-web/dist/app.js")
                    && note.contains("hub-web/src/")
                    || assignee == "other",
                "{note}"
            ),
            // The first integration's bundle was evolved by a later
            // first-parent commit, which the gate already accepts.
            MergeStateGateOutcome::Proceed if assignee == "other" => {}
            other => panic!("{assignee}: a rebuilt bundle must not drop source delivery: {other:?}"),
        }
    }

    // The integration also discarded this delivery's source: still dropped.
    let lost = delivery(
        "factory/lost",
        "hub-web/src/a.ts",
        "export const a = 2;\n",
        "var bundle=\"a2b1\";\n",
    );
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/lost", "-m", "merge lost (dropped)"]);
    let mut task = worker_task("lost");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(lost);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
            assert!(message.contains("hub-web/src/a.ts"), "{message}");
        }
        other => panic!("dropped source must still be refused: {other:?}"),
    }

    // A bundle-only delivery has no source to prove: still dropped.
    git(p, &["checkout", "-q", "-B", "factory/bundle", "main"]);
    std::fs::write(p.join("hub-web/dist/app.js"), "var bundle=\"hand-edited\";\n").unwrap();
    git(p, &["add", "hub-web/dist/app.js"]);
    git(p, &["commit", "-q", "-m", "build: hand-edited bundle"]);
    let bundle = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/bundle", "-m", "merge bundle (dropped)"]);
    let mut task = worker_task("bundle");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(bundle);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}")
        }
        other => panic!("a bundle-only drop has no source proof: {other:?}"),
    }
}

#[test]
fn reviewed_drop_ignores_regenerated_chunks_beside_dropped_source_cas_47c2c() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    git(p, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
    std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 0;\n").unwrap();
    git(p, &["add", "hub-web"]);
    git(p, &["commit", "-q", "-m", "build: seed Commander"]);
    git(p, &["checkout", "-q", "-B", "factory/worker", "main"]);
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 1;\n").unwrap();
    std::fs::write(p.join("hub-web/dist/chunk-OLD.js"), "var a=1;\n").unwrap();
    std::fs::create_dir_all(p.join(".codex/agents")).unwrap();
    std::fs::write(p.join(".codex/agents/task-verifier.toml"), "name = \"projection\"\n").unwrap();
    git(p, &["add", "hub-web", ".codex"]);
    git(p, &["commit", "-q", "-m", "cas-test1: a with its bundle chunk and generated projection"]);
    let anchor = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/worker", "-m", "merge (dropped)"]);
    std::fs::write(p.join("hub-web/src/a.ts"), "export const a = 2;\n").unwrap();
    git(p, &["add", "hub-web"]);
    git(p, &["commit", "-q", "-m", "feat: a moves past the delivery"]);
    let superseding = rev_parse_local(p, "HEAD");

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let req = base_req(&task.id);
    let judge = |reason: Option<String>| {
        let mut window = window_at(0, "cas-47c2c");
        window.identity.task_id = Some(task.id.clone());
        window.supervisor_override_reason = reason;
        run_factory_branch_merge_gate_with_attribution(
            &task, &req, "main", p,
            TaskCommitAttribution { receipt: None, window: Some(&window) },
        )
    };

    match judge(None) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.lines().any(|line| line == "Dropped path(s): hub-web/src/a.ts"), "{message}");
            assert!(!message.contains("chunk-OLD") && !message.contains("task-verifier.toml"), "{message}");
        }
        other => panic!("dropped source must be refused without a review: {other:?}"),
    }
    match judge(Some(format!("reviewed-drop: {superseding} -- a.ts moved on"))) {
        MergeStateGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains(&superseding) && note.contains("2 regenerated build artifact path(s)"), "{note}");
        }
        other => panic!("a review of the source alone must cover the delivery: {other:?}"),
    }
}

/// The final delivery may be only the bundle, or a source-only sync
/// merge. worktree_merge keeps target dist, then regenerates it separately.
#[test]
fn delivery_evolution_accepts_worktree_merge_regenerated_dist_cas_c765() {
    for (sync_tip, dropped_source, provenance) in [
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        let dir = init_factory_repo("worker");
        let p = dir.path();
        let source = "hub-web/src/main.ts";
        let dist = "hub-web/dist/app.js";
        std::fs::create_dir_all(p.join("hub-web/src")).unwrap();
        std::fs::create_dir_all(p.join("hub-web/dist")).unwrap();
        git(p, &["checkout", "main"]);
        f2eb_commit(p, source, "base();\n", "seed source");
        f2eb_commit(p, dist, "bundle(0);\n", "seed dist");
        git(p, &["checkout", "-B", "factory/worker", "main"]);
        f2eb_commit(
            p,
            source,
            "base();\ndelivered();\n",
            "feat(cas-test1): source",
        );
        let mut anchor = f2eb_commit(p, dist, "bundle(1);\n", "build(cas-test1): dist");
        git(p, &["checkout", "main"]);
        f2eb_commit(p, "sibling.txt", "sibling\n", "sibling delivery");
        if sync_tip {
            git(p, &["checkout", "factory/worker"]);
            git(
                p,
                &["merge", "--no-ff", "main", "-m", "sync sources (cas-test1)"],
            );
            anchor = head_sha(p);
            git(p, &["checkout", "main"]);
        }
        // Model merge=cas-generated keeping the target bundle, while
        // all task source is integrated in the merge's tree.
        git(
            p,
            &[
                "merge",
                "--no-ff",
                "--no-commit",
                "-s",
                "ours",
                "factory/worker",
            ],
        );
        std::fs::write(
            p.join(source),
            if dropped_source {
                "base();\n"
            } else {
                "base();\ndelivered();\n"
            },
        )
        .unwrap();
        git(p, &["add", source]);
        git(p, &["commit", "-qm", "merge worker sources"]);
        let merge = head_sha(p);
        let mut task = worker_task("worker");
        task.status = TaskStatus::AwaitingMerge;
        task.deliverables.factory_branch_anchor = Some(anchor.clone());
        let req = base_req(&task.id);
        // A source-only integration without the rebuild still refuses.
        if !sync_tip {
            assert!(matches!(
                run_factory_branch_merge_gate(&task, &req, "main", p),
                MergeStateGateOutcome::Reject(_)
            ));
        }
        let subject = "build(hub-web): regenerate dist from merged sources";
        let message = if provenance {
            format!(
                "{subject}\n\nRebuilt by scripts/regenerate-generated-artifacts.sh after merging {} (cas-0c988).",
                &merge[..9]
            )
        } else {
            subject.to_string()
        };
        let regeneration = f2eb_commit(p, dist, "bundle(merged);\n", &message);
        let outcome = run_factory_branch_merge_gate(&task, &req, "main", p);
        if dropped_source || !provenance {
            assert!(
                matches!(outcome, MergeStateGateOutcome::Reject(_)),
                "{outcome:?}"
            );
            continue;
        }
        // pin: close audit must name the actual regeneration commit and proven source path.
        assert!(
            matches!(&outcome, MergeStateGateOutcome::ProceedWithNote(note)
                if note.contains(&regeneration) && note.contains(source)),
            "{outcome:?}"
        );
        let row = collect_epic_branch_statuses(&[task.clone()], "main", p).remove(0);
        assert!(!row.blocks_epic_close(), "{row:?}");
        let receipt =
            validate_task_commit_receipt(p, &anchor, "main", &window_at(0, "regenerated delivery"))
                .unwrap();
        if !sync_tip {
            assert!(receipt.contains(&regeneration), "{receipt}");
        }
        // A later sibling rebuild must still credit the earlier delivery.
        git(p, &["checkout", "-b", "sibling"]);
        f2eb_commit(p, "sibling.txt", "updated sibling\n", "sibling update");
        git(p, &["checkout", "main"]);
        git(
            p,
            &["merge", "--no-ff", "sibling", "-m", "merge later sibling"],
        );
        let later_merge = head_sha(p);
        let later = f2eb_commit(
            p,
            dist,
            "bundle(later);\n",
            &format!(
                "{subject}\n\nRebuilt by scripts/regenerate-generated-artifacts.sh after merging {} (cas-0c988).",
                &later_merge[..9]
            ),
        );
        let outcome = run_factory_branch_merge_gate(&task, &req, "main", p);
        assert!(
            matches!(&outcome, MergeStateGateOutcome::ProceedWithNote(note) if note.contains(&later)),
            "{outcome:?}"
        );
        // A dist-only handoff cannot borrow an older rebuild's authority
        // for a subsequent manual deletion.
        if !sync_tip {
            git(p, &["rm", dist]);
            git(p, &["commit", "-qm", "remove dist"]);
            assert!(matches!(
                run_factory_branch_merge_gate(&task, &req, "main", p),
                MergeStateGateOutcome::Reject(_)
            ));
        }
    }
}

/// cas-f38ca: the same shape still refuses an integration that discarded
/// the task's own delivery, and names only the task's path.
#[test]
fn epic_merge_lane_still_rejects_a_discarded_delivery_cas_f38ca() {
    let (dir, handoff) = epic_merge_lane_fixture("Context: dep_add no longer strands cas-test1.");
    let p = dir.path();
    git(p, &["merge", "-q", "--no-ff", "-s", "ours", "factory/worker", "-m", "Merge branch 'factory/worker' (dropped)"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
            assert!(message.contains("worker.ts"), "{message}");
            assert!(!message.contains("update.rs"), "{message}");
        }
        other => panic!("a discarded delivery must still be refused: {other:?}"),
    }
}

/// cas-f38ca: byte identity alone never clears a delivery the task itself
/// reverted; the anchor and target both lack the file, exactly as the
/// task's base did, so the delivery is still refused (cas-0930).
#[test]
fn reverted_delivery_identical_to_base_still_rejects_cas_f38ca() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("copy.txt"), "delivery\n").unwrap();
    git(p, &["add", "copy.txt"]);
    git(p, &["commit", "-q", "-m", "feat: delivery (cas-test1)"]);
    let delivery = rev_parse_local(p, "HEAD");
    git(p, &["revert", "--no-edit", &delivery]);
    git(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("target.rs"), "target();\n").unwrap();
    git(p, &["add", "target.rs"]);
    git(p, &["commit", "-q", "-m", "advance target"]);
    git(p, &["checkout", "-q", "factory/worker"]);
    git(p, &["merge", "-q", "--no-ff", "main", "-m", "sync target (cas-test1)"]);
    let handoff = rev_parse_local(p, "HEAD");
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "integrate"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(handoff);
    match run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p) {
        MergeStateGateOutcome::Reject(message) => {
            assert!(message.contains("copy.txt"), "{message}")
        }
        other => panic!("a reverted delivery must still be refused: {other:?}"),
    }
}

/// cas-3f8c: a real drop still rejects, and the refusal now names the
/// delivered lines the target lacks. The earlier hunk survives the same
/// task's later commit, but the integration discarded the delivery.
#[test]
fn a_real_drop_still_rejects_and_names_the_missing_lines_cas_3f8c() {
    let dir = init_factory_repo("worker");
    let p = dir.path();
    std::fs::write(p.join("main.ts"), "export const keep = 1;\n").unwrap();
    git(p, &["add", "main.ts"]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): keep"]);
    std::fs::write(
        p.join("main.ts"),
        "export const keep = 1;\nexport const other = 2;\n",
    )
    .unwrap();
    git(p, &["add", "main.ts"]);
    git(p, &["commit", "-q", "-m", "feat(cas-test1): other"]);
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
    // The integration keeps the target's tree: the delivery is lost.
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
            "merge worker delivery (resolution dropped it)",
        ],
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(worker_tip);
    let req = base_req(&task.id);
    let MergeStateGateOutcome::Reject(message) =
        run_factory_branch_merge_gate(&task, &req, "main", p)
    else {
        panic!("a delivery the integration discarded must still be rejected");
    };
    assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
    assert!(message.contains("main.ts"), "{message}");
    assert!(message.contains("`export const keep = 1;`"), "{message}");
}

/// cas-0424: the same delivery whose hunk the target then really reverted
/// no longer reverse-applies, so G-56 still names the file.
#[test]
fn a_delivered_hunk_the_target_reverted_still_rejects_cas_0424() {
    let (dir, anchor) = lane_rewrote_file_then_synced_main();
    let p = dir.path();
    git(p, &["merge", "-q", "--no-ff", "factory/worker", "-m", "Merge branch 'factory/worker'"]);
    std::fs::write(
        p.join("merge.txt"),
        std::fs::read_to_string(p.join("merge.txt"))
            .unwrap()
            .replacen("    let held = queued.is_some();\n", "", 1),
    )
    .unwrap();
    git(p, &["commit", "-q", "-a", "-m", "chore: drop the held flag"]);
    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(anchor);
    let MergeStateGateOutcome::Reject(message) =
        run_factory_branch_merge_gate(&task, &base_req(&task.id), "main", p)
    else {
        panic!("a delivered hunk the target reverted must still be rejected");
    };
    assert!(message.contains("DELIVERY CONTENT DROPPED"), "{message}");
    assert!(message.contains("merge.txt"), "{message}");
}

/// cas-2598: review can require deleting content that was present when a
/// task first parked. Once that descendant lane tip is merged, content
/// proof must evaluate the final tip (whose effect is the deletion), not
/// the historical parked anchor (whose addition is now intentionally
/// absent from both the lane and target trees).
#[test]
fn post_park_review_fix_deletion_closes_cas_2598() {
    let dir = init_factory_repo("worker");
    let p = dir.path();

    std::fs::write(
        p.join("generated.pyc"),
        b"review must remove this artifact\n",
    )
    .unwrap();
    git(p, &["add", "generated.pyc"]);
    git(
        p,
        &[
            "commit",
            "-q",
            "-m",
            "feat(cas-2598): accidentally add generated artifact",
        ],
    );
    let parked_anchor = rev_parse_local(p, "HEAD");

    std::fs::remove_file(p.join("generated.pyc")).unwrap();
    git(p, &["add", "generated.pyc"]);
    git(
        p,
        &["commit", "-q", "-m", "fix(cas-2598): apply review deletion"],
    );
    let reviewed_tip = rev_parse_local(p, "HEAD");

    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "factory/worker"]);

    assert_eq!(
        delivery_content_presence_on_target(p, &parked_anchor, "main"),
        DeliveryContentPresence::Dropped {
            paths: vec!["generated.pyc".to_string()]
        },
        "precondition: the stale park-time anchor misreads the reviewed deletion as dropped"
    );
    assert_eq!(
        delivery_content_presence_on_target(p, &reviewed_tip, "main"),
        DeliveryContentPresence::Present {
            paths: vec!["generated.pyc".to_string()]
        },
        "precondition: the merged lane tip proves the intentional deletion"
    );

    let mut task = worker_task("worker");
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.factory_branch_anchor = Some(parked_anchor);
    let req = base_req(&task.id);
    assert!(
        matches!(
            run_factory_branch_merge_gate(&task, &req, "main", p),
            MergeStateGateOutcome::Proceed
        ),
        "an integrated post-park review deletion must not be reported as dropped delivery"
    );
}
