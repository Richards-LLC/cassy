//! MCP tests from `crates/cas-mcp-server/src/tools/core/task/lifecycle/qa_evidence_gate.rs` that need the `cas` application.

use std::path::{Path, PathBuf};

use cas_types::{Task, TaskType};

use crate::bounded_process::Command;
use crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::tests::{commit_file, git};
use crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::{
    delivered_head, fast_lane_visual_park_gate, ledger_preflight, qa_evidence_close_gate,
    qa_evidence_close_gate_for_paths, task_evidence_dir,
};
use crate::qa_evidence::{delivery_range, range_paths};

/// GH #2111: pulse-card sets origins/registry, so qa.mode resolves to
/// batch. Target ancestry cannot transfer implementer proof to per-task QA.
#[test]
fn pulse_card_batch_mode_owns_park_evidence_without_a_task_bundle() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    for (mode, expected) in [("", crate::config::QaMode::Batch), ("mode='per_task'\n", crate::config::QaMode::PerTask)] {
        for integration in [None, Some(false), Some(true)] {
            let temp = tempfile::tempdir().unwrap();
            let repo = temp.path();
            env.set_current_dir(repo);
            git(repo, &["init", "-q", "-b", "main"]);
            let base = commit_file(repo, "README.md", "base\n");
            git(repo, &["switch", "-q", "-c", "factory/worker"]);
            let path = "apps/frontend/app/src/components/auth/InspectionBanner.vue";
            let head = commit_file(repo, path, "<template>fixed</template>\n");
            if integration == Some(true) { git(repo, &["branch", "-f", "main", &head]); }
            let target = if integration.is_none() { "missing-target" } else { "main" };
            let root = crate::store::init_cas_dir(repo).unwrap();
            // Exact QA stanza from pulse-card; only the per-task control adds mode.
            std::fs::write(root.join("config.toml"), format!(
                "[qa]\n{mode}deployed_origins=['https://getpulsecard.com']\n[qa.registry]\nenforce='enforce'\n"
            )).unwrap();
            assert_eq!(crate::config::Config::load(&root).unwrap().qa().mode, expected);
            assert_eq!(crate::qa_batch::integration_state(repo, &head, target), integration);
            let mut task = Task::new("cas-72c6-replay".into(), "Inspection banner fix".into());
            task.assignee = Some("worker".into());
            task.deliverables.factory_branch_anchor = Some(head.clone());
            crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
            let changed = [path.to_string()];
            let check = || qa_evidence_close_gate_for_paths(
                &root, &task, repo, target, Some(&head), Some(&changed), Some(&base),
            );
            let batch_park = expected == crate::config::QaMode::Batch
                && integration != Some(true);
            let result = check();
            assert_eq!(result.is_ok(), integration != Some(true),
                "mode={expected}, integration={integration:?}: {result:?}");
            assert_eq!(cas_store::has_qa_batch_deferral(&root, &task.id).unwrap(),
                batch_park);
            if batch_park {
                let evidence = result.unwrap();
                assert!(evidence.visual_files.is_empty());
                // qa.visual_gate=release (the default): the release walk, not this park, asks for visuals.
                assert!(crate::gates::codes_in(&evidence.notes.join("\n")).is_empty(), "{:?}", evidence.notes);
                assert!(check().is_ok());
                // Once integrated, recorded staging evidence remains due.
                git(repo, &["branch", "-f", "main", &head]);
                assert!(qa_evidence_close_gate_for_paths(
                    &root, &task, repo, "main", Some(&head), Some(&changed), Some(&base),
                ).is_err());
            } else if expected == crate::config::QaMode::PerTask && integration == Some(true) {
                cas_store::defer_qa_batch_evidence(&root, &task.id, &head).unwrap();
                assert!(check().is_err());
            }
        }
    }
}

#[test]
fn batch_park_warns_about_visual_evidence_without_losing_its_deferral() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    env.set_current_dir(repo);
    git(repo, &["init", "-q", "-b", "main"]);
    let base = commit_file(repo, "README.md", "base\n");
    git(repo, &["switch", "-q", "-c", "factory/worker"]);
    let head = commit_file(repo, "hub-web/src/Ranking.vue", "<template>Ranking</template>\n");
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\nvisual_gate='delivery'\napi_paths=['server/**']\n").unwrap();
    let task = Task::new("cas-0304-replay".into(), "Ranking panel".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    let park = || qa_evidence_close_gate_for_paths(&root, &task, repo, "main", Some(&head), None, Some(&base));
    let warned = || {
        let evidence = park().unwrap();
        assert_eq!(crate::gates::codes_in(&evidence.notes.join("\n")), ["G-171"]);
        assert!(evidence.visual_files.is_empty());
        assert!(cas_store::has_qa_batch_deferral(&root, &task.id).unwrap());
        assert!(cas_store::production_qa_batch_deferrals(&root).unwrap().contains(&task.id));
    };
    warned();

    let dir = task_evidence_dir(&root, &task).unwrap();
    let sweep = dir.join("visual-qa");
    std::fs::create_dir_all(&sweep).unwrap();
    macro_rules! captured {
        ($path:literal) => { include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/visual-qa-fixtures/batch-park/", $path)) };
    }
    let install = |target: &Path, fixture: &[u8], revision: &str, shot: &[u8], update_digest: bool| {
        let mut report: serde_json::Value = serde_json::from_slice(fixture).unwrap();
        report["build"]["revision"] = revision.into();
        report["generatedAt"] = chrono::Utc::now().to_rfc3339().into();
        let capture = &mut report["screenshots"][1];
        let name = capture["path"].as_str().unwrap().to_owned();
        if update_digest {
            capture["sha256"] = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(shot)).into();
        }
        std::fs::write(target.join(&name), shot).unwrap();
        std::fs::write(target.join("visual-qa.json"), report.to_string()).unwrap();
        name
    };
    let pass = captured!("pass/visual-qa.json");
    let capture = captured!("pass/127-0-0-1-52391-ranking-expanded-light-390x800.png");
    let name = install(&sweep, pass, &head, capture, false);
    std::fs::write(dir.join("unrelated.png"), capture).unwrap();

    let ledger = dir.join("LEDGER.md");
    let write_row = |verdict: &str, cell: &str, evidence: &str| {
        let passed = usize::from(verdict == "PASS");
        std::fs::write(&ledger, format!(
            "cells=1; PASS={passed}; FAIL=0; NOT EXERCISED={}\nlabels: real-build=1\n{}\n| M01 | {cell} | Ranking visible | Ranking visible | {verdict} | real-build | {evidence} | - |\n",
            1 - passed, crate::qa_ledger::HEADER,
        )).unwrap();
    };
    let cell = "/ranking/ [expanded]";
    let citation = |name: &str| format!("visual-qa/{name}");
    write_row("NOT EXERCISED: deferred to batch", cell, "-");
    warned();
    write_row("PASS", cell, "unrelated.png");
    warned();
    write_row("PASS", "/ranking/", &citation(&name));
    warned();
    write_row("PASS", cell, &citation(&name));
    std::fs::write(sweep.join(&name), captured!("pass/127-0-0-1-52391-ranking-light-390x800.png")).unwrap();
    warned();

    std::fs::write(sweep.join(&name), capture).unwrap();
    assert!(!park().unwrap().visual_files.is_empty());
    assert!(cas_store::has_qa_batch_deferral(&root, &task.id).unwrap());

    let gate_codes = || crate::gates::codes_in(&park().unwrap().notes.join("\n"));
    let corrupt = b"\x89PNG\x0d\x0a\x1a\x0a\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x06IDATx\x9c\xff\xff\xff\xff\x1d\xca|\x9e\x00\x00\x00\x00IEND\xaeB\x60\x82";
    install(&sweep, pass, &head, corrupt, true);
    let corrupt_codes = gate_codes();
    install(&sweep, pass, &base, capture, false);
    let wrong_tip_codes = gate_codes();
    let stale = install(&sweep, captured!("stale/visual-qa.json"), &head, captured!("stale/127-0-0-1-52573-ranking-expanded-light-390x800.png"), false);
    write_row("PASS", cell, &citation(&stale));
    let stale_build_codes = gate_codes();

    let baseline = dir.join("visual-qa-baseline");
    std::fs::create_dir_all(&baseline).unwrap();
    let scoped = install(&sweep, captured!("scoped-tip/visual-qa.json"), &head, captured!("scoped-tip/127-0-0-1-52460-ranking-expanded-light-390x800.png"), false);
    write_row("PASS", cell, &citation(&scoped));
    let baseline_run = |revision: &str| {
        install(&baseline, captured!("scoped-base/visual-qa.json"), revision, captured!("scoped-base/127-0-0-1-52519-ranking-expanded-light-390x800.png"), false);
    };
    baseline_run(&base);
    park().unwrap();
    baseline_run(&head);
    let wrong_base_codes = gate_codes();
    // qa.visual_gate=release: only this delivery's own failing sweep holds the park,
    // until a base sweep shows the findings predate it.
    std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\napi_paths=['server/**']\n").unwrap();
    let own_failure = park().unwrap_err();
    assert!(crate::gates::codes_in(&own_failure).contains(&"G-171"), "{own_failure}");
    baseline_run(&base);
    park().unwrap();

    git(repo, &["switch", "--detach", "-q", &base]);
    let api_head = commit_file(repo, "server/routes/ranking.ts", "export const ranking = [];\n");
    let api_task = Task::new("cas-0304-api".into(), "Ranking API".into());
    crate::store::open_task_store(&root).unwrap().add(&api_task).unwrap();
    assert!(qa_evidence_close_gate_for_paths(&root, &api_task, repo, "main", Some(&api_head), None, Some(&base)).is_ok());
    assert_eq!((corrupt_codes, wrong_tip_codes, wrong_base_codes, stale_build_codes),
        (vec!["G-171"], vec!["G-171"], vec!["G-171"], vec!["G-171"]));
}

fn journey_mapped_batch_repo(env: &mut crate::test_env_guard::TestEnvGuard) -> (tempfile::TempDir, PathBuf, String) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    env.set_current_dir(repo);
    git(repo, &["init", "-q", "-b", "main"]);
    commit_file(repo, "docs/qa/journeys.md", "### HUB-J27 · Supervisor commands\n");
    let base = commit_file(repo, "scripts/journeys-for-diff.py", "print('{\"journeys\": [{\"id\": \"HUB-J27\"}]}')\n");
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\nvisual_gate='delivery'\n").unwrap();
    (temp, root, base)
}

fn batch_visual_ask(root: &Path, repo: &Path, task: &Task, head: &str, base: &str) -> bool {
    let evidence = qa_evidence_close_gate_for_paths(root, task, repo, "main", Some(head), None, Some(base)).unwrap();
    crate::gates::codes_in(&evidence.notes.join("\n")).contains(&"G-171")
}

#[test]
fn batch_visual_ask_follows_the_delivery_rendered_paths_cas_f28b() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, base) = journey_mapped_batch_repo(&mut env);
    let repo = temp.path();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let backend = "cas-cli/src/ui/factory/daemon/runtime/supervisor_commands.rs";
    let style = "hub-web/src/app.css";
    let asked = [("cas-260d-replay", backend), ("cas-f28b-style", style)].map(|(id, path)| {
        git(repo, &["switch", "--detach", "-q", &base]);
        let head = commit_file(repo, path, "changed\n");
        let task = Task::new(id.into(), path.into());
        tasks.add(&task).unwrap();
        (path, batch_visual_ask(&root, repo, &task, &head, &base))
    });
    assert_eq!(asked, [(backend, false), (style, true)]);
}

#[test]
fn tip_bound_published_images_satisfy_the_batch_visual_ask_cas_f28b() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (temp, root, base) = journey_mapped_batch_repo(&mut env);
    let repo = temp.path();
    git(repo, &["switch", "--detach", "-q", &base]);
    let head = commit_file(repo, "hub-web/src/app.css", "changed\n");
    let tasks = crate::store::open_task_store(&root).unwrap();
    let id = "cas-4aaf-replay";
    tasks.add(&Task::new(id.into(), "Header ellipsis".into())).unwrap();
    let image = cas_store::PublishedArtifact {
        id: "art-f28b0001".into(), task_id: id.into(), name: "after-390-dark.png".into(),
        mime: "image/png".into(), size_bytes: 8, sha256: "a".repeat(64),
        cloud_artifact_id: Some("cloud-f28b".into()), status: "committed".into(),
        cloud_url: None, slack_permalink: None, created_at: chrono::Utc::now().to_rfc3339(),
        revocation: None,
    };
    crate::artifacts::proof::record_published(&root, &image).unwrap();
    let asked_after_citing = |commit: &str| {
        let at = chrono::Utc::now().format("%Y-%m-%d %H:%M");
        tasks.append_note(id, &format!("[{at}] 🧪 PLATFORM_PROOF capture at {commit}: {}", image.id)).unwrap();
        batch_visual_ask(&root, repo, &tasks.get(id).unwrap(), &head, &base)
    };
    assert_eq!([asked_after_citing(&base), asked_after_citing(&head)], [true, false]);
}

#[test]
fn css_outside_a_custom_list_owes_visual_evidence_at_batch_and_fast_lane_park_cas_f28b() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    env.set_current_dir(repo);
    git(repo, &["init", "-q", "-b", "main"]);
    let base = commit_file(repo, "README.md", "base\n");
    git(repo, &["switch", "-q", "-c", "factory/worker"]);
    let head = commit_file(repo, "styles/app.css", "body { gap: 8px; }\n");
    let root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(root.join("config.toml"), "[qa]\nmode='batch'\nvisual_gate='delivery'\nuser_facing_paths=['web/**']\n").unwrap();
    let task = Task::new("cas-f28b-custom-css".into(), "Spacing".into());
    crate::store::open_task_store(&root).unwrap().add(&task).unwrap();
    let fast_lane = fast_lane_visual_park_gate(&root, &task, repo, "main", Some(&head), None, Some(&base))
        .unwrap_err();
    assert_eq!(
        (batch_visual_ask(&root, repo, &task, &head, &base), crate::gates::codes_in(&fast_lane).contains(&"G-171")),
        (true, true),
    );
}

#[test]
fn no_code_audit_report_named_ledger_is_not_a_qa_matrix() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    env.set_current_dir(dir.path());
    let root = crate::store::init_cas_dir(dir.path()).unwrap();
    let artifacts = dir.path().join("artifacts");
    let mut config = crate::config::Config::default();
    config
        .set("factory.artifacts_root", artifacts.to_str().unwrap())
        .unwrap();
    config.save(&root).unwrap();
    let mut task = Task::new("cas-audit".into(), "Audit tests".into());
    task.execution_note = Some("no-code".into());
    let task_dir =
        crate::config::project_factory_artifacts_root(&root, &artifacts).join(&task.id);
    std::fs::create_dir_all(&task_dir).unwrap();
    let ledger = task_dir.join("LEDGER.md");
    let audit = "# Test audit\n\n| layer | cost | where |\n|---|---|---|\n| unit | 3m | ci |\n\n| id | item | verdict | tests | evidence | fix | covering | confidence |\n|---|---|---|---|---|---|---|---|\n| L2 | a.rs:1 | dup | t | e | f | none needed: dead | high |\n";
    std::fs::write(&ledger, audit).unwrap();
    assert!(ledger_preflight(&root, &task, true).is_ok());
    // Declaring the canonical matrix restores validation.
    std::fs::write(&ledger, format!("schema: 2\n{audit}")).unwrap();
    assert!(ledger_preflight(&root, &task, true).is_err());
    // Code tasks keep checking every ledger.
    task.execution_note = None;
    std::fs::write(&ledger, audit).unwrap();
    assert!(ledger_preflight(&root, &task, true).is_err());
}

/// cas-1b4d: a merged delivery with deferred batch evidence closes inside
/// an operator's rapid-response window (skip ledgered) and is refused for
/// its batch receipt without one.
#[test]
fn rapid_response_window_skips_the_batch_debt_refusal_cas_1b4d() {
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    git(repo, &["init", "-q", "-b", "main"]);
    let base = commit_file(repo, "README.md", "base\n");
    let head = commit_file(repo, "src/lib.rs", "pub fn fixed() {}\n");
    let cas_root = crate::store::init_cas_dir(repo).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[qa]\nmode='per_task'\nevidence_gate=true\n").unwrap();
    let store = crate::store::open_task_store(&cas_root).unwrap();
    let mut epic = Task::new("cas-ep1c".into(), "Hotfix".into());
    epic.task_type = TaskType::Epic;
    store.add(&epic).unwrap();
    let mut task = Task::new("cas-de11".into(), "Fix".into());
    task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        work_target: cas_types::WorkTarget { repo_selector: "project:test".into(), target_branch: "main".into() },
        assignee: "worker".into(),
        branch: "factory/worker".into(),
        base_sha: base,
    });
    task.deliverables.factory_branch_anchor = Some(head.clone());
    store.add(&task).unwrap();
    store
        .add_dependency(&cas_types::Dependency::new(
            task.id.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild,
        ))
        .unwrap();
    cas_store::defer_qa_batch_evidence(&cas_root, &task.id, &head).unwrap();
    let refusal = qa_evidence_close_gate(&cas_root, &task, repo, "main", Some(&head)).unwrap_err();

    let window = crate::rapid_response::enable(
        &cas_root, store.as_ref(), &epic.id, chrono::Duration::hours(1), "outage", "revert", chrono::Utc::now(),
    )
    .unwrap();
    qa_evidence_close_gate(&cas_root, &task, repo, "main", Some(&head)).expect("the window skips the batch wait");
    assert_eq!(crate::rapid_response::ledger(&cas_root, &window)[0].check, "batch-qa-receipt");
}

#[test]
fn commit_receipt_is_judged_instead_of_the_live_factory_tip() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    commit_file(&repo, "README.md", "base\n");
    git(&repo, &["switch", "-q", "-c", "factory/worker"]);
    let rust_only = commit_file(&repo, "src/lib.rs", "pub fn fixed() {}\n");
    let hub_web = commit_file(&repo, "hub-web/dist/app.css", "body { color: red }\n");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[qa]\nmode='per_task'\n").unwrap();

    let mut task = Task::new("cas-e4d2-regression".to_string(), "Rust fix".to_string());
    task.assignee = Some("worker".to_string());

    assert_eq!(
        delivered_head(&task, &repo, "main", Some(&rust_only)).as_deref(),
        Some(rust_only.as_str())
    );
    assert_eq!(
        delivered_head(&task, &repo, "main", None).as_deref(),
        Some(hub_web.as_str()),
        "without a receipt the unmerged branch tip is still the delivery"
    );

    qa_evidence_close_gate(&cas_root, &task, &repo, "main", Some(&rust_only))
        .expect("a Rust-only receipt needs no QA evidence");
    let refusal = qa_evidence_close_gate(&cas_root, &task, &repo, "main", None)
        .expect("screenshots are advisory for an unmerged web surface");

    // A deleted lane must not replace its durable delivery with the
    // closing checkout's unrelated HEAD (cas-420af).
    task.deliverables.factory_branch_anchor = Some(rust_only.clone());
    git(&repo, &["switch", "-q", "main"]);
    git(&repo, &["branch", "-D", "factory/worker"]);
    assert_eq!(delivered_head(&task, &repo, "main", None), Some(rust_only));
}

fn merged_receipt_fixture_gh1181(
    first: &str,
    later: Option<&str>,
) -> (tempfile::TempDir, String) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    commit_file(&repo, "README.md", "base\n");
    git(&repo, &["switch", "-q", "-c", "factory/worker"]);
    commit_file(&repo, first, "first delivery\n");
    git(&repo, &["switch", "-q", "main"]);
    git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "Merge first PR",
        ],
    );
    let receipt = git(&repo, &["rev-parse", "HEAD"]);
    if let Some(later) = later {
        git(&repo, &["switch", "-q", "-c", "later-pr"]);
        commit_file(&repo, later, "later delivery\n");
        git(&repo, &["switch", "-q", "main"]);
        git(
            &repo,
            &["merge", "-q", "--no-ff", "later-pr", "-m", "Merge later PR"],
        );
    }
    std::fs::create_dir_all(temp.path().join(".cas")).unwrap();
    (temp, receipt)
}

#[test]
fn backend_merge_receipt_does_not_require_qa_for_later_ui_merge_gh1181() {
    let (temp, receipt) = merged_receipt_fixture_gh1181(
        "src/service.ts",
        Some("hub-web/dist/CoachReportPreview.vue"),
    );
    let repo = temp.path().join("repo");
    let mut task = Task::new("cas-8103".into(), "Backend delivery".into());
    task.assignee = Some("worker".into());
    qa_evidence_close_gate(
        &temp.path().join(".cas"),
        &task,
        &repo,
        "main",
        Some(&receipt),
    )
    .expect("the earlier backend merge must not own the later UI merge");
    let (from, to) = delivery_range(&repo, &receipt, "main", None).unwrap();
    assert_eq!(to, receipt);
    assert_eq!(
        range_paths(&repo, &from, &to),
        Some(vec!["src/service.ts".into()])
    );
}

#[test]
fn ui_merge_receipt_keeps_its_own_qa_requirement_after_later_backend_merge_gh1181() {
    for later in [None, Some("src/service.ts")] {
        let (temp, receipt) = merged_receipt_fixture_gh1181("hub-web/dist/own.vue", later);
        // This attribution control exercises individual evidence ownership.
        std::fs::write(temp.path().join(".cas/config.toml"), "[qa]\nmode='per_task'\n").unwrap();
        let repo = temp.path().join("repo");
        let mut task = Task::new("cas-8104".into(), "UI delivery".into());
        task.assignee = Some("worker".into());
        let refusal = qa_evidence_close_gate(
            &temp.path().join(".cas"),
            &task,
            &repo,
            "main",
            Some(&receipt),
        )
        .expect_err("the receipt's own UI still requires QA, even at the current target");

        assert!(!refusal.contains("src/service.ts"), "{refusal}");
    }
}

#[test]
fn worker_tip_merge_uses_its_integration_merge_range_gh1181() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    commit_file(&repo, "README.md", "base\n");
    git(&repo, &["switch", "-q", "-c", "factory/worker"]);
    commit_file(&repo, "src/service.ts", "backend delivery\n");
    let own_commit = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["switch", "-q", "main"]);
    commit_file(&repo, "hub-web/dist/epic.vue", "incoming epic UI\n");
    git(&repo, &["switch", "-q", "factory/worker"]);
    git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "main",
            "-m",
            "Sync epic into worker",
        ],
    );
    let worker_tip = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["switch", "-q", "main"]);
    git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "factory/worker",
            "-m",
            "Integrate worker delivery",
        ],
    );
    let integration = git(&repo, &["rev-parse", "HEAD"]);
    std::fs::create_dir_all(temp.path().join(".cas")).unwrap();
    let mut task = Task::new("cas-8105".into(), "Backend delivery after sync".into());
    task.assignee = Some("worker".into());
    // cas-cca7: measured from the pre-sync anchor (the task's last own
    // commit), the first ancestry-path merge is the lane's own target
    // sync, whose first-parent diff is the incoming epic UI. Both heads
    // must resolve to the integration merge and the task-only paths.
    for head in [&worker_tip, &own_commit] {
        qa_evidence_close_gate(&temp.path().join(".cas"), &task, &repo, "main", Some(head))
            .expect("a worker sync merge must not adopt the epic's UI as its own delivery");
        let (from, to) = delivery_range(&repo, head, "main", None).unwrap();
        assert_eq!(to, integration, "head {head}");
        assert_eq!(
            range_paths(&repo, &from, &to),
            Some(vec!["src/service.ts".into()])
        );
    }
}

/// cas-bde8 (GH #978): task A's UI commits on a reused factory branch were
/// merged by PR, but the local `main` was never refreshed. Backend-only
/// task B, next on the same branch, is judged against `origin/main`, where
/// A's commits already live, so it owes no web QA evidence.
#[test]
fn a_stale_local_target_does_not_charge_the_previous_tasks_ui_to_this_task() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    commit_file(&repo, "README.md", "base\n");
    git(&repo, &["switch", "-q", "-c", "factory/worker"]);
    let task_a = commit_file(&repo, "hub-web/dist/app.css", "body { color: red }\n");
    // The PR merged A into the remote main; local main is stale.
    git(&repo, &["switch", "-q", "--detach", "main"]);
    git(
        &repo,
        &["merge", "-q", "--no-ff", "-m", "Merge PR: task A", &task_a],
    );
    let merged = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", &merged]);
    git(&repo, &["switch", "-q", "factory/worker"]);
    commit_file(&repo, "src/lib.rs", "pub fn backend() {}\n");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    let mut task = Task::new("cas-bde8-b".to_string(), "Backend fix".to_string());
    task.assignee = Some("worker".to_string());

    qa_evidence_close_gate(&cas_root, &task, &repo, "main", None)
        .expect("task B's own diff is backend-only against origin/main");
}

/// cas-bde8 (GH #978): a squash-merged PR leaves task A's commits outside
/// the target's ancestry, so no branch diff can separate them. The close
/// path's task-attributed paths can, and they are what is judged.
#[test]
fn attributed_paths_judge_only_this_tasks_delivery_after_a_squash_merge() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    commit_file(&repo, "README.md", "base\n");
    git(&repo, &["switch", "-q", "-c", "factory/worker"]);
    let task_a = commit_file(&repo, "hub-web/dist/app.css", "body { color: red }\n");
    // Squash merge: the remote main carries A's change as a new commit.
    // It needs its own message: with commit_file's message (the path), the
    // same parent, tree and author inside one clock second, git computes
    // A's own id, A becomes an ancestor of origin/main, and the fixture is
    // no longer a squash merge (cas-e5ac: red in CI, empty branch diff).
    git(&repo, &["switch", "-q", "--detach", "main"]);
    // main predates A, so its checkout has no hub-web/dist yet.
    std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
    std::fs::write(repo.join("hub-web/dist/app.css"), "body { color: red }\n").unwrap();
    git(&repo, &["add", "hub-web/dist/app.css"]);
    git(&repo, &["commit", "-q", "-m", "Task A (#1) (squashed)"]);
    let squashed = git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(squashed, task_a, "the squash commit is a new commit");
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", &squashed],
    );
    let a_is_ancestor = Command::new("git")
        .args(["merge-base", "--is-ancestor", &task_a, "origin/main"])
        .current_dir(&repo)
        .status()
        .expect("run git")
        .success();
    assert!(
        !a_is_ancestor,
        "a squash merge leaves task A's commit outside origin/main's ancestry"
    );
    git(&repo, &["switch", "-q", "factory/worker"]);
    commit_file(&repo, "src/lib.rs", "pub fn backend() {}\n");
    let cas_root = temp.path().join(".cas");
    std::fs::create_dir_all(&cas_root).unwrap();
    std::fs::write(cas_root.join("config.toml"), "[qa]\nmode='per_task'\n").unwrap();
    let mut task = Task::new("cas-bde8-squash".to_string(), "Backend fix".to_string());
    task.assignee = Some("worker".to_string());

    let own = vec!["src/lib.rs".to_string()];
    qa_evidence_close_gate_for_paths(
        &cas_root,
        &task,
        &repo,
        "main",
        None,
        Some(own.as_slice()),
        None,
    )
    .expect("only this task's backend change is judged");
    // Without attribution the branch diff still sees A's UI: this is why
    // the close path passes the attributed paths.
    let refusal = qa_evidence_close_gate(&cas_root, &task, &repo, "main", None)
        .expect("unmerged UI evidence is advisory even without attribution");

    // An empty set from a selected delivery range is authoritative.
    // Callers pass None when attribution found no delivery range.
    qa_evidence_close_gate_for_paths(
        &cas_root,
        &task,
        &repo,
        "main",
        None,
        Some(Vec::<String>::new().as_slice()),
        None,
    )
    .expect("an attributed merge-only delivery has no UI change");

    // cas-cab8: a spike that made no commits sits on the target's tip, whose
    // last commit changed UI and a guard workflow. With nothing naming a
    // delivery, that tip is not the spike's, so no journey or Tier 2 proof
    // is owed.
    git(&repo, &["switch", "-q", "factory/worker"]);
    git(&repo, &["reset", "-q", "--hard", "origin/main"]);
    let spike = |id: &str| {
        let mut spike = Task::new(id.to_string(), "Spike".to_string());
        spike.task_type = TaskType::Spike;
        spike.assignee = Some("worker".to_string());
        spike
    };
    qa_evidence_close_gate(&cas_root, &spike("cas-cab8-empty"), &repo, "main", None)
        .expect("an empty delivery owes no journeys or adversarial probe");
    // Adversarial probe: the same spike that does change guard code is still
    // Tier 2, and the target's UI commit is still not charged to it.
    std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    commit_file(&repo, ".github/workflows/lane.yml", "name: lane\n");
    let refusal = qa_evidence_close_gate(&cas_root, &spike("cas-cab8-guard"), &repo, "main", None)
        .expect_err("a spike that changes guard code is Tier 2");
    assert!(refusal.contains("G-52") && refusal.contains(".github/workflows/lane.yml"), "{refusal}");
}
