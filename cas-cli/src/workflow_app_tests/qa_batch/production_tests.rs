//! `qa_batch::production` through the `cas` application: batch receipts that
//! carry a production walk, merge admission, waivers and landing.

use super::BatchTestEvidence;
use crate::bounded_process::Command;
use crate::qa_batch::integration::Application;
use crate::qa_batch::production_tests::{
    CAPTURE, committed, git, native_capture, publish_text, publish_walk, walk_ledger, walk_text, write_sweep,
};
use crate::qa_batch::*;
use cas_types::{Agent, AgentRole, Task, TaskStatus};

#[test]
fn raw_merge_checks_one_pr_snapshot_without_probing_each_landed_delivery() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (directory, base) = committed(&[("hub-web/src/page.html", "before")]);
    let repo = directory.path();
    env.set_current_dir(repo);
    git(repo, &["checkout", "-qb", "factory/new"]);
    std::fs::write(repo.join("hub-web/src/page.html"), "after").unwrap();
    git(repo, &["commit", "-qam", "fix(cas-new): update page"]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='candidate-fixture'\n").unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let defer = |id: String, sha: &str| {
        let mut task = Task::new(id.clone(), id.clone());
        task.status = TaskStatus::Closed;
        task.origin_project = Some("candidate-fixture".into());
        task.deliverables.factory_branch_anchor = Some(sha.into());
        tasks.add(&task).unwrap();
        cas_store::defer_qa_batch_evidence(&root, &id, sha).unwrap();
    };
    for n in 0..534 {
        defer(format!("cas-old{n}"), &base);
    }
    defer("cas-new".into(), &source);

    let gh = root.join("gh");
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\necho \"$*\" >> .cas/calls\ncat .cas/pr.json\n");
    env.set("CAS_QA_GH", &gh);
    let response = root.join("pr.json");
    std::fs::write(&response, serde_json::json!({
        "headRefName": "factory/new", "headRefOid": source, "baseRefName": "main",
        "baseRefOid": base, "statusCheckRollup": [], "isDraft": false,
    }).to_string()).unwrap();
    let trace = root.join("git.trace");
    env.set("GIT_TRACE", &trace);
    let command = format!("gh pr merge 2994 --auto --merge --match-head-commit {source}");
    let denial = || Application.raw_merge_denial(&root, repo, "worker", &command).unwrap();
    assert!(denial().starts_with("PRODUCTION_BATCH_QA_REQUIRED"));
    let calls = std::fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1, "{calls}");
    let probes = std::fs::read_to_string(trace).unwrap().matches("built-in: git ").count();
    assert!((1..100).contains(&probes), "{probes} git calls for one new delivery");

    std::fs::write(response, "{}").unwrap();
    assert!(denial().starts_with("PRODUCTION_BATCH_QA_SCOPE_UNRESOLVED"));
}

#[test]
fn production_batch_requires_the_walked_candidate_and_carries_it_through_landing() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let directory = tempfile::tempdir().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let repo = directory.path();
    env.set_current_dir(repo);
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "export const theme = 'rose';\n").unwrap();
    let failing_generator = crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT;
    std::fs::create_dir_all(repo.join(failing_generator).parent().unwrap()).unwrap();
    std::fs::write(repo.join(failing_generator), "#!/usr/bin/env bash\nexit 3\n").unwrap();
    git(repo, &["add", ".gitignore", failing_generator, "hub-web/dist/app.js"]);
    git(repo, &["commit", "-qm", "base"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "factory/worker"]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/index.html"), "<h1>Ranking</h1>\n").unwrap();
    git(repo, &["add", "hub-web/src/index.html"]);
    git(repo, &["commit", "-qm", "feat(cas-rendered): ranking"]);
    let anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["commit", "--allow-empty", "-qm", "refresh candidate"]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    let configure = |extra: &str| std::fs::write(root.join("config.toml"), format!(
        "[project]\ncanonical_id='candidate-fixture'\n{extra}",
    )).unwrap();
    configure("");
    let agents = crate::store::open_agent_store(&root).unwrap();
    let recorder = Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    agents.register(&recorder).unwrap();
    agents.register(&Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new("cas-rendered".into(), "Ranking panel".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.origin_project = Some("candidate-fixture".into());
    task.deliverables.record_park(Some("factory/worker"), Some(&anchor), Some("worker"));
    tasks.add(&task).unwrap();
    let mut owner = Task::new("cas-batch".into(), "Browser walk".into());
    owner.origin_project = task.origin_project.clone();
    owner.execution_note = Some("no-code".into());
    tasks.add(&owner).unwrap();
    // GH #2831 (pulse-card): the delivery and the release walk are children of one epic.
    let mut epic = Task::new("cas-epic".into(), "Release".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.origin_project = task.origin_project.clone();
    tasks.add(&epic).unwrap();
    for child in [&task.id, &owner.id] {
        tasks.add_dependency(&cas_types::Dependency::new(
            child.clone(), epic.id.clone(), cas_types::DependencyType::ParentChild,
        )).unwrap();
    }
    cas_store::defer_qa_batch_evidence(&root, &task.id, &anchor).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
    std::fs::create_dir_all(repo.join("visual-qa")).unwrap();
    std::fs::write(repo.join("unrelated.png"), CAPTURE).unwrap();
    let sweep = |revision: &str| write_sweep(repo, revision);
    let code = |error: String| error.split_ascii_whitespace().next().unwrap().to_owned();
    // `check_named` is whether the ledger names the candidate `head` it is received at.
    let receive_text = |covering: &str, head: &str, text: &str, check_named: bool| {
        let (ledger, artifact) = publish_text(&artifacts, &root, repo, &owner, text);
        let receipt = prepare_receipt(
            &root, &recorder, "external-reviewer", &[covering.to_owned()], head,
            &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
        );
        // cas-0d3a: before publishing, `cas qa ledger check` refuses the ledger exactly when the
        // receipt for the candidate it names would.
        if check_named {
            let local = Application.ledger_check_task(&root, &ledger, &owner);
            let walk = local.diagnostics.iter().find(|d| d.code == "production_walk").map(|d| code(d.message.clone()));
            let expected = receipt.as_ref().err().cloned().map(code)
                .filter(|code| code.starts_with("PRODUCTION_") || code.starts_with("QA_BATCH_LEDGER_"));
            assert_eq!(walk, expected, "{:?}", local.diagnostics);
        }
        let receipt = receipt?;
        cas_store::record_qa_batch_receipt(&root, &receipt).map_err(|error| error.to_string())?;
        Ok::<_, String>(receipt)
    };
    let receive_for = |covering: &str, head: &str, build: &str, rows: &[(&str, Option<&str>)]| {
        receive_text(covering, head, &walk_text(covering, build, rows), head == build)
    };
    let receive = |head: &str, build: &str, cited: Option<&str>| receive_for(&task.id, head, build, &[(task.id.as_str(), cited)]);
    let candidate = production::merge_tree_candidate(repo, &base, &source).unwrap();
    let admit = || production::admit(&root, repo, "main", &candidate, Some(&source), None);
    // cas-fbe2: a raw `gh pr merge` goes through the real pre-tool entry; a `gh` stub reports
    // the PR's base and head. Returns the machine code of the denial, or None when it proceeds.
    let stubs = tempfile::tempdir().unwrap();
    let (gh, response) = (stubs.path().join("gh"), stubs.path().join("pr.json"));
    env.set("CAS_FBE2_RESPONSE", &response);
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\n[ \"$1 $2\" = 'pr view' ] || exit 92\n/bin/cat \"$CAS_FBE2_RESPONSE\"\n");
    env.set("CAS_QA_GH", &gh);
    let raw_merge = |role: &str, target: &str, pr_base: &str, command: &str| {
        std::fs::write(&response, serde_json::json!({
            "baseRefName": target, "baseRefOid": pr_base, "headRefOid": source,
        }).to_string()).unwrap();
        Application.raw_merge_denial(&root, repo, role, command).map(|reason| {
            assert!(crate::gates::codes_in(&reason).contains(&"G-173"), "{reason}");
            reason.split_ascii_whitespace().next().unwrap().to_owned()
        })
    };
    let pinned = format!("gh pr merge 7 --squash --match-head-commit {source}");
    configure("[qa]\napi_paths=['hub-web/src/index.html']\n");
    admit().unwrap();
    // cas-ab22: a delivery under a `!` exclusion is not rendered work.
    configure("[qa]\nuser_facing_paths=['web/**', '!hub-web/src/**']\n");
    admit().unwrap();
    configure("[qa]\nuser_facing_paths=['**/*.html', '!hub-web/src/**']\n");
    admit().unwrap();
    configure("[factory]\nepic_base_branch='staging'\n");
    admit().unwrap();
    configure("");
    let refused = || {
        let error = admit().unwrap_err();
        let fields: Vec<_> = error.split_ascii_whitespace().collect();
        assert_eq!(fields[..2], ["PRODUCTION_BATCH_QA_REQUIRED", format!("candidate_sha={source}").as_str()]);
        // GH #2831: the refusal names the command that records this candidate's receipt.
        // cas-0d3a: and the walk that receipt requires, from the validator's own rules.
        for field in [
            "action=batch_receipt".to_owned(), format!("staging_sha={source}"), format!("walk_build={source}"),
            format!("walk_bundle={}", crate::qa_evidence::BATCH_VISUAL_REPORT), "walk_journeys=none".to_owned(),
            format!("walk_fallbacks={}", task.id), format!("walk_journey_evidence={}", production::JOURNEY_EVIDENCE_ID),
        ] {
            assert!(fields.contains(&field.as_str()), "{field}: {error}");
        }
        assert!(fields.iter().any(|field| field.starts_with("walk_sweep=")), "{error}");
    };
    refused();
    // cas-0d3a: `cas qa ledger init` states the same walk for the walk task at that candidate.
    let build = format!("walk_build={source}");
    assert!(production::walk_requirements(&root, &owner, &source).is_some_and(|walk| walk.split_ascii_whitespace().any(|field| field == build)));
    assert_eq!(production::walk_requirements(&root, &owner, &base), None);
    configure("[qa]\nuser_facing_paths=['hub-web/src/**']\n");
    refused();
    configure("[qa]\nuser_facing_paths=['web/**']\n");
    refused();
    configure("");
    for role in ["supervisor", "worker"] {
        for data in [
            format!("printf '%s' '{pinned}' | wl-copy"),
            format!("gh issue create --title repro --body 'Steps:\nRun this; {pinned}\nExpected: no lookup.'"),
        ] {
            assert_eq!(raw_merge(role, "main", &base, &data), None, "{role}: {data}");
        }
        for command in [
            pinned.clone(),
            format!("true && {pinned}"),
            format!("true; {pinned}"),
            format!("echo $({pinned})"),
            format!("echo \"$({pinned})\""),
            format!("bash -c '{pinned}'"),
            format!("sh -c '{pinned}'"),
        ] {
            assert_eq!(raw_merge(role, "main", &base, &command).as_deref(), Some("PRODUCTION_BATCH_QA_REQUIRED"), "{role}: {command}");
        }
    }
    assert_eq!(raw_merge("supervisor", "staging", &base, &pinned), None);
    assert!(ensure_deferred_close(&root, &task, Some(&source), None).is_err());
    // cas-0d3a: no strict sweep bundle beside the ledger.
    assert_eq!(code(receive(&anchor, &anchor, Some("unrelated.png")).unwrap_err()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    let walked = sweep(&anchor);
    receive(&anchor, &anchor, Some(&walked)).unwrap();
    refused();
    assert_eq!(code(receive(&source, &base, Some(&walked)).unwrap_err()), "PRODUCTION_BATCH_QA_BUILD_MISMATCH");
    assert_eq!(code(receive(&source, &source, Some(&walked)).unwrap_err()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    let walked = sweep(&source);
    assert_eq!(code(receive(&source, &source, None).unwrap_err()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    assert_eq!(code(receive(&source, &source, Some("unrelated.png")).unwrap_err()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    // cas-c706: the delivery selects no journey, so its own row is its changed-state cell. An
    // unrelated PASS on the same sweep cannot stand in for that row left not exercised.
    let error = receive_for(&owner.id, &source, &source, &[("M01", Some(walked.as_str())), (task.id.as_str(), None)]).unwrap_err();
    assert_eq!(code(error.clone()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    assert!(error.split_ascii_whitespace().any(|field| field == format!("walk_fallback_missing={}", task.id)), "{error}");
    // cas-0d3a: a captured PASS row does not make up for a FAIL row beside it, nor for a dropped `build:`.
    let good = walk_text(&task.id, &source, &[(task.id.as_str(), Some(walked.as_str()))]);
    let failed = good.replace("cells=1; FAIL=0; PASS=1", "cells=2; FAIL=1; PASS=1").replace("real-build=1", "real-build=1, fixture=1")
        + "| M02 | /ranking/ [collapsed] | Ranking hidden (src/index.html:1) | visible: Ranking | FAIL | fixture | - | cas-defect |\n";
    for (text, refusal) in [
        (failed, "QA_BATCH_LEDGER_FAIL_CELLS"),
        (good.replace(&format!("build: {source}\n"), ""), "PRODUCTION_BATCH_QA_BUILD_MISMATCH"),
    ] {
        assert_eq!(code(receive_text(&task.id, &source, &text, true).unwrap_err()), refusal);
    }
    // GH #2831 (pulse-card): the walk is its own no-code task and its ledger covers only that
    // task; naming it records the receipt for every delivery the merge carries.
    // An epic that owns the delivery may carry the walk itself.
    let (ledger, artifact) = publish_walk(&artifacts, &root, repo, &epic, &epic.id, &source, &[(task.id.as_str(), Some(walked.as_str()))]);
    let epic_walk = prepare_receipt(&root, &recorder, "external-reviewer", &[epic.id.clone()], &source,
        &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA).unwrap();
    assert_eq!(epic_walk.task_heads.keys().collect::<Vec<_>>(), [&task.id]);
    let walk_receipt = receive_for(&owner.id, &source, &source, &[(task.id.as_str(), Some(walked.as_str()))]).unwrap();
    // The receipt names the walked deliveries, yet the verifier reads the walk owner's receipts to learn it was recorded.
    assert!(production::task_receipts(&root, &owner.id).iter().any(|receipt| receipt["id"] == walk_receipt.id.as_str()));
    admit().unwrap();
    for role in ["supervisor", "worker"] {
        assert_eq!(raw_merge(role, "main", &base, &pinned), None, "{role}");
    }
    let rest = "gh api -X PUT repos/{owner}/{repo}/pulls/7/merge -f merge_method=squash";
    assert_eq!(raw_merge("supervisor", "main", &base, &format!("{rest} -f sha={source}")), None);
    for command in [
        "gh pr merge 7 --squash".to_string(),
        format!("gh pr merge 7 --squash --match-head-commit {anchor}"),
        rest.to_string(),
        format!("{rest} -f sha={anchor}"),
        format!("{rest} -f sha={source} -f sha={source}"),
    ] {
        assert_eq!(raw_merge("supervisor", "main", &base, &command).as_deref(), Some("PRODUCTION_RAW_MERGE_PIN_REQUIRED"), "{command}");
    }
    let prepare = |candidate: &cas_store::ProductionCandidate| git(repo, &[
        "commit-tree", &candidate.tree, "-p", &candidate.base_sha, "-p", &candidate.source_sha,
        "-m", &format!("{}fixture", Application.candidate_prefix()),
    ]);
    let synthetic = prepare(&candidate);
    let waiver_candidate = || production::candidate_for_waiver(&root, repo, &task, "main", &source);
    assert!(waiver_candidate().is_err(), "nothing prepared: the failing generator runs");
    git(repo, &["update-ref", "refs/cas/verification-candidates/prepared", &synthetic]);
    assert_eq!(waiver_candidate(), Ok(Some(candidate.clone())), "the prepared candidate is bound without regenerating");
    let walked = sweep(&synthetic);
    let receipt = receive(&synthetic, &synthetic, Some(&walked)).unwrap();
    let (ledger, _) = publish_walk(&artifacts, &root, repo, &owner, &task.id, &synthetic, &[(task.id.as_str(), Some(walked.as_str()))]);
    std::fs::write(repo.join("functional-only.png"), CAPTURE).unwrap();
    let annotation = serde_json::json!({"frame":walked, "sha256":"0".repeat(64), "verdict":"FAIL",
        "reviewer":"external-reviewer", "design":"hub-web/DESIGN.md", "ux":"confirmation checked",
        "applicable_states":["pending", "empty", "confirmation"], "state_evidence":{}});
    let body = format!("{}\n## Frame index\n- M01: functional-only.png\n\ndesign-ux-review: {annotation}\n", std::fs::read_to_string(&ledger).unwrap());
    std::fs::write(&ledger, &body).unwrap();
    let context = crate::artifacts::PublishContext {
        store: &artifacts, roots: crate::artifacts::paths::PublishRoots::new(&root, &repo.join("artifacts"), &owner.id),
        task_id: owner.id.clone(), cloud: None,
    };
    let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact;
    let incomplete = prepare_receipt(&root, &recorder, "external-reviewer", &[task.id.clone()], &synthetic,
        &artifact.id, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA).unwrap();
    cas_store::record_qa_batch_receipt(&root, &incomplete).unwrap();
    let evidence = frame_review::for_task(&root, &task.id).into_iter()
        .find(|entry| entry["ledger_artifact_id"] == artifact.id).unwrap();
    // cas-c706: the sweep at rest adds one unreviewed frame per cell of the walk matrix to the
    // fixture's two captures and the ledger's `functional-only.png`.
    let matrix = crate::qa_evidence::BATCH_SWEEP_VIEWPORTS.len() * crate::qa_evidence::BATCH_SWEEP_SCHEMES.len();
    assert_eq!(evidence["evidence"]["counts"], serde_json::json!({
        "expected":3 + matrix, "reviewed":1, "missing":2 + matrix, "failed":1, "substituted":2, "missing_states":3, "invalid":0,
    }));
    assert!(evidence["evidence"]["frames"].as_array().unwrap().iter().any(|frame| frame["path"] == "functional-only.png"));
    assert_eq!(evidence["evidence"]["reviews"][0], annotation);
    assert_eq!(frame_review::for_ledger(&ledger), evidence["evidence"]);
    let events = cas_store::quality_events_for_task(&root, &task.id).unwrap();
    assert!(events.iter().any(|event| matches!(&event.payload, cas_store::QualityPayload::CheckRun {
        check_id, outcome: cas_store::CheckOutcome::Fail, ..
    } if check_id == "qa_frame_review_advisory")));
    assert!(tasks.get(&task.id).unwrap().notes.contains("\"missing_states\":3"));
    let assets = git(repo, &["rev-parse", &format!("{synthetic}:hub-web/dist")]);
    assert_eq!(receipt.production_asset_hash.as_deref(), Some(assets.as_str()));
    production::admit(&root, repo, "main", &candidate, Some(&synthetic), None).unwrap();
    assert!(ensure_deferred_close(&root, &task, Some(&source), None).is_err());
    let set_main = |to: &str| for reference in ["refs/heads/main", "refs/remotes/origin/main"] {
        git(repo, &["update-ref", reference, to]);
    };
    let admit_at = |base_sha: &str| {
        let candidate = production::merge_tree_candidate(repo, base_sha, &source).unwrap();
        let head = prepare(&candidate);
        assert_ne!(head, synthetic);
        production::admit(&root, repo, "main", &candidate, Some(&head), None)
    };
    let advance = |parent: &str, file: &str| {
        git(repo, &["checkout", "-q", "--detach", parent]);
        std::fs::write(repo.join(file), "changed\n").unwrap();
        git(repo, &["add", file]);
        git(repo, &["commit", "-qm", "advance production"]);
        let revision = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "factory/worker"]);
        revision
    };
    // A new prepared candidate keeps the old walk when its source and rendered assets match.
    let moved = advance(&base, "engine.rs");
    set_main(&moved);
    admit_at(&moved).unwrap();
    // cas-60c55: a candidate walked on the old base is still recorded once main has moved without
    // a rendered change; the receipt keeps the base it walked and names the one it was carried to.
    let carried = receive(&synthetic, &synthetic, Some(&walked)).unwrap();
    assert_eq!(carried.production_candidate, Some(candidate.clone()));
    assert_eq!(carried.production_carry, Some(cas_store::ProductionCarry {
        base_sha: moved.clone(), changed_paths: git(repo, &["diff", "--name-only", "--no-renames", &base, &moved]).lines().count(),
        built_sha: None,
    }));
    assert_eq!(raw_merge("supervisor", "main", &moved, &pinned), None);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-m", "land onto the moved base", "factory/worker"]);
    let landing = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/worker"]);
    set_main(&landing);
    assert_eq!(production::integrated_candidate(&root, repo, "main", &carried), Some(landing));
    // The main JS asset alone can change while the source paths and markup stay fixed.
    let changed_asset = advance(&moved, "hub-web/dist/app.js");
    set_main(&changed_asset);
    let assets = git(repo, &["rev-parse", &format!("{changed_asset}:hub-web/dist")]);
    let error = admit_at(&changed_asset).unwrap_err();
    assert!(error.split_ascii_whitespace().any(|field| field == format!("walk_asset_hash={assets}")), "{error}");
    assert_eq!(code(error), "PRODUCTION_BATCH_QA_REQUIRED");
    assert_eq!(raw_merge("supervisor", "main", &changed_asset, &pinned).as_deref(), Some("PRODUCTION_BATCH_QA_REQUIRED"));
    // A rendered path changed under the walk: refused at admission and at recording, and each
    // refusal names it.
    let restyled = advance(&moved, "restyle.html");
    set_main(&restyled);
    let error = admit_at(&restyled).unwrap_err();
    assert!(error.split_ascii_whitespace().any(|field| field == "drifted_paths=restyle.html"), "{error}");
    assert_eq!(code(error), "PRODUCTION_BATCH_QA_REQUIRED");
    let error = receive(&synthetic, &synthetic, Some(&walked)).unwrap_err();
    assert!(error.split_ascii_whitespace().any(|field| field == "drifted_paths=restyle.html"), "{error}");
    assert_eq!(code(error), "PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED");
    assert_eq!(raw_merge("supervisor", "main", &restyled, &pinned).as_deref(), Some("PRODUCTION_BATCH_QA_REQUIRED"));
    // cas-078c: a release branch cut before main's merge commit landed holds main's tree without
    // that commit. It records as walked; a main that adds a tree the walk never saw still refuses.
    // Its own directory: every receipt recorded so far names `LEDGER.md` beside the repo, and a
    // changed byte there is `LEDGER_CHANGED` for each of them.
    let walk_dir = repo.join("walk-cas-078c");
    std::fs::create_dir_all(&walk_dir).unwrap();
    let walked_source = write_sweep(&walk_dir, &source);
    let (ledger, artifact) = publish_walk(&artifacts, &root, &walk_dir, &owner, &task.id, &source, &[(task.id.as_str(), Some(walked_source.as_str()))]);
    let receipt_at = |main: &str| {
        set_main(main);
        prepare_receipt(&root, &recorder, "external-reviewer", &[task.id.clone()], &source, &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA)
    };
    git(repo, &["checkout", "-q", "--detach", &base]);
    git(repo, &["commit", "--allow-empty", "-qm", "merge commit the release branch never saw"]);
    let same_tree = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/worker"]);
    let resolved = receipt_at(&same_tree).unwrap();
    assert_eq!(resolved.production_candidate, Some(cas_store::ProductionCandidate {
        base_sha: same_tree.clone(), source_sha: source.clone(), tree: git(repo, &["rev-parse", &format!("{source}^{{tree}}")]),
    }));
    assert_eq!(resolved.production_carry, None);
    assert!(Application.ledger_check_task(&root, &ledger, &owner).diagnostics.iter().all(|d| d.code != "production_walk"));
    let error = receipt_at(&restyled).unwrap_err();
    assert_eq!(code(error.clone()), "PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED");
    assert!(error.contains(&restyled), "{error}");
    let local = Application.ledger_check_task(&root, &ledger, &owner);
    let walk = local.diagnostics.iter().find(|d| d.code == "production_walk").unwrap();
    assert_eq!(code(walk.message.clone()), "PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED");
    assert!(!walk.remedy.contains("walk_"), "{walk:?}");
    set_main(&base);
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "--no-ff", "-m", "land the checked tree", "factory/worker"]);
    let landed = git(repo, &["rev-parse", "HEAD"]);
    production::validate_landing(repo, &candidate, &synthetic, &landed, &base).unwrap();
    let receipt = satisfying_deferred_receipt(&root, &task, repo, "main", &landed).unwrap().unwrap();
    assert_eq!(receipt.staging_sha, synthetic);
    ensure_deferred_close(&root, &task, Some(&landed), None).unwrap();
    crate::qa_pass::sync::record_batch(&root, &receipt).unwrap();
    let mut task = tasks.get(&task.id).unwrap();
    let synced = crate::qa_pass::sync::take(&mut task.notes, &task.id);
    git(repo, &["push", "-q", "origin", "main"]);
    let peer = tempfile::tempdir().unwrap();
    git(peer.path(), &["clone", "-q", "-b", "main", origin.path().to_str().unwrap(), "."]);
    let peer_root = crate::store::init_cas_dir(peer.path()).unwrap();
    std::fs::copy(root.join("config.toml"), peer_root.join("config.toml")).unwrap();
    crate::store::open_task_store(&peer_root).unwrap().add(&task).unwrap();
    crate::qa_pass::sync::import(&peer_root, &task, &synced).unwrap();
    cas_store::defer_qa_batch_evidence(&peer_root, &task.id, &anchor).unwrap();
    assert!(!Command::new("git").arg("-C").arg(peer.path()).args(["cat-file", "-e", &synthetic]).output().unwrap().status.success());
    assert_eq!(satisfying_deferred_receipt(&peer_root, &task, peer.path(), "main", &landed)
        .unwrap().unwrap().staging_sha, synthetic);
    ensure_deferred_close(&peer_root, &task, Some(&landed), None).unwrap();
}

/// cas-9a64: a project with no `hub-web/dist` records its walk and the merge is admitted; the
/// bundle it commits under `qa.asset_root` binds that walk, and a refusal names that root.
#[test]
fn production_walk_binds_the_configured_asset_root_of_a_repo_without_hub_web() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let directory = tempfile::tempdir().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let repo = directory.path();
    env.set_current_dir(repo);
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::create_dir_all(repo.join("apps/site/dist")).unwrap();
    std::fs::write(repo.join("apps/site/dist/app.js"), "export const theme = 'rose';\n").unwrap();
    git(repo, &["add", ".gitignore", "apps/site/dist/app.js"]);
    git(repo, &["commit", "-qm", "base"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "factory/worker"]);
    std::fs::create_dir_all(repo.join("apps/site/src")).unwrap();
    std::fs::write(repo.join("apps/site/src/index.html"), "<h1>Ranking</h1>\n").unwrap();
    git(repo, &["add", "apps/site/src/index.html"]);
    git(repo, &["commit", "-qm", "feat(cas-rendered): ranking"]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='candidate-fixture'\n[qa]\nasset_root='apps/site/dist'\n").unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let recorder = Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    agents.register(&recorder).unwrap();
    agents.register(&Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new("cas-rendered".into(), "Ranking panel".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.origin_project = Some("candidate-fixture".into());
    task.deliverables.record_park(Some("factory/worker"), Some(&source), Some("worker"));
    tasks.add(&task).unwrap();
    let mut owner = Task::new("cas-batch".into(), "Browser walk".into());
    owner.origin_project = task.origin_project.clone();
    owner.execution_note = Some("no-code".into());
    tasks.add(&owner).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &task.id, &source).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
    let admit = |base: &str| production::admit_tip(&root, repo, "main", base, &source, None);
    let fields = |error: &str| error.split_ascii_whitespace().map(str::to_owned).collect::<Vec<_>>();

    // Unwalked: the refusal names the project's own asset root, never Cassy's.
    let error = admit(&base).unwrap_err();
    assert_eq!(fields(&error)[0], "PRODUCTION_BATCH_QA_REQUIRED");
    assert!(fields(&error).contains(&"walk_asset_root=apps/site/dist".to_owned()), "{error}");
    assert!(!error.contains("hub-web"), "{error}");

    // The walk of the candidate is recorded, and the ledger check agrees with the receipt.
    let walked = write_sweep(repo, &source);
    let text = walk_text(&task.id, &source, &[(task.id.as_str(), Some(walked.as_str()))]);
    let (ledger, artifact) = publish_text(&artifacts, &root, repo, &owner, &text);
    let local = Application.ledger_check_task(&root, &ledger, &owner);
    assert!(local.diagnostics.iter().all(|d| d.code != "production_walk"), "{:?}", local.diagnostics);
    let receipt = prepare_receipt(
        &root, &recorder, "external-reviewer", &[task.id.clone()], &source,
        &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
    ).unwrap();
    cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
    let bundle = git(repo, &["rev-parse", &format!("{source}:apps/site/dist")]);
    assert_eq!(receipt.production_asset_hash.as_deref(), Some(bundle.as_str()));
    admit(&base).unwrap();

    // Production moves under the walk with a rebuilt bundle and no changed source path.
    git(repo, &["checkout", "-q", "--detach", &base]);
    std::fs::write(repo.join("apps/site/dist/app.js"), "export const theme = 'violet';\n").unwrap();
    git(repo, &["commit", "-qam", "rebuild the bundle"]);
    let moved = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/worker"]);
    for reference in ["refs/heads/main", "refs/remotes/origin/main"] {
        git(repo, &["update-ref", reference, &moved]);
    }
    let error = admit(&moved).unwrap_err();
    assert_eq!(fields(&error)[0], "PRODUCTION_BATCH_QA_REQUIRED");
    assert!(fields(&error).contains(&"drifted_paths=apps/site/dist".to_owned()), "{error}");
}

/// cas-9b3a, `qa.visual_gate=release` (the default): a rendered delivery already merged into
/// production owes the release walk before the repository's first tag as after its last one, and
/// only a walk that validated a production candidate discharges it.
struct BehindMain {
    base: String,
    moved: String,
    source: String,
    receipt: Result<cas_store::QaBatchReceipt, String>,
    production_walk: Option<String>,
}

fn walk_then_moves(change: &str, on_branch: bool) -> BehindMain {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let directory = tempfile::tempdir().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let repo = directory.path();
    env.set_current_dir(repo);
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-qm", "base"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "factory/worker"]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/index.html"), "<h1>Ranking</h1>\n").unwrap();
    git(repo, &["add", "hub-web/src/index.html"]);
    git(repo, &["commit", "-qm", "feat(cas-rendered): ranking"]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='candidate-fixture'\n[qa]\nuser_facing_paths=['hub-web/**', '!hub-web/dist/**']\n").unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let recorder = Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    agents.register(&recorder).unwrap();
    agents.register(&Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new("cas-rendered".into(), "Ranking panel".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.origin_project = Some("candidate-fixture".into());
    task.deliverables.record_park(Some("factory/worker"), Some(&source), Some("worker"));
    tasks.add(&task).unwrap();
    let mut owner = Task::new("cas-batch".into(), "Browser walk".into());
    owner.origin_project = task.origin_project.clone();
    owner.execution_note = Some("no-code".into());
    tasks.add(&owner).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &task.id, &source).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
    let walked = write_sweep(repo, &source);
    let (ledger, artifact) = publish_walk(&artifacts, &root, repo, &owner, &task.id, &source, &[(task.id.as_str(), Some(walked.as_str()))]);

    git(repo, &["checkout", "-q", "--detach", if on_branch { &source } else { &base }]);
    std::fs::create_dir_all(repo.join(change).parent().unwrap()).unwrap();
    std::fs::write(repo.join(change), "version: 1\n").unwrap();
    git(repo, &["add", change]);
    git(repo, &["commit", "-qm", "advance production"]);
    let moved = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/worker"]);
    if !on_branch {
        for reference in ["refs/heads/main", "refs/remotes/origin/main"] {
            git(repo, &["update-ref", reference, &moved]);
        }
    }
    let receipt = prepare_receipt(&root, &recorder, "external-reviewer", &[task.id.clone()], if on_branch { &moved } else { &source },
        &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA);
    let production_walk = Application.ledger_check_task(&root, &ledger, &owner).diagnostics.into_iter()
        .find(|diagnostic| diagnostic.code == "production_walk").map(|diagnostic| diagnostic.message);
    BehindMain { base, moved, source, receipt, production_walk }
}

#[test]
fn a_walked_candidate_behind_main_records_as_carried_when_the_missing_commits_render_nothing() {
    let walk = walk_then_moves("scripts/ci/build-reload.sh", false);
    let receipt = walk.receipt.unwrap();
    assert_eq!(receipt.production_candidate.map(|candidate| (candidate.base_sha, candidate.source_sha)), Some((walk.base, walk.source)));
    assert_eq!(receipt.production_carry, Some(cas_store::ProductionCarry { base_sha: walk.moved, changed_paths: 1, built_sha: None }));
    assert_eq!(walk.production_walk, None);
}

#[test]
fn a_walked_candidate_behind_main_is_refused_when_the_missing_commits_change_hub_web_or_the_journey_registry() {
    for path in ["hub-web/src/panel.ts", "docs/qa/journeys.yaml"] {
        let walk = walk_then_moves(path, false);
        let error = walk.receipt.unwrap_err();
        assert!(error.starts_with("PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED"), "{error}");
        assert!(error.contains(&walk.moved), "{error}");
        assert!(error.split_ascii_whitespace().any(|field| field == format!("drifted_paths={path}")), "{error}");
        assert!(walk.production_walk.is_some_and(|message| message.starts_with("PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED")));
    }
}

#[test]
fn a_walk_of_an_earlier_build_records_as_carried_unless_a_rendered_path_changed_since() {
    let carried = walk_then_moves("docs/qa/journeys.yaml", true);
    let receipt = carried.receipt.unwrap();
    assert_eq!(receipt.staging_sha, carried.moved);
    assert_eq!(receipt.production_candidate.map(|candidate| (candidate.base_sha, candidate.source_sha)), Some((carried.base.clone(), carried.moved)));
    assert_eq!(receipt.production_carry, Some(cas_store::ProductionCarry { base_sha: carried.base, changed_paths: 1, built_sha: Some(carried.source) }));
    let refused = walk_then_moves("hub-web/src/panel.ts", true);
    let error = refused.receipt.unwrap_err();
    assert!(error.starts_with("PRODUCTION_BATCH_QA_BUILD_MISMATCH"), "{error}");
    assert!(error.split_ascii_whitespace().any(|field| field == format!("walked_build={}", refused.source)), "{error}");
    assert!(error.split_ascii_whitespace().any(|field| field == "drifted_paths=hub-web/src/panel.ts"), "{error}");
}

#[test]
fn a_landed_rendered_delivery_owes_the_release_walk_until_a_validated_walk_names_it() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let directory = tempfile::tempdir().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let repo = directory.path();
    env.set_current_dir(repo);
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "export const theme = 'rose';\n").unwrap();
    git(repo, &["add", ".gitignore", "hub-web/dist/app.js"]);
    git(repo, &["commit", "-qm", "base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "factory/worker"]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/index.html"), "<h1>Ranking</h1>\n").unwrap();
    git(repo, &["add", "hub-web/src/index.html"]);
    git(repo, &["commit", "-qm", "feat(cas-rendered): ranking"]);
    let anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "factory/gated", &base]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/gated.html"), "<h1>Fireworks</h1>\n").unwrap();
    git(repo, &["add", "hub-web/src/gated.html"]);
    git(repo, &["commit", "-qm", "fix(cas-gated): the show waits"]);
    let gated_anchor = git(repo, &["rev-parse", "HEAD"]);
    // The delivery merged with no walk of its own; the release candidate extends production.
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "land the ranking panel", "factory/worker"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "land the fireworks", "factory/gated"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let landed = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "release"]);
    git(repo, &["commit", "--allow-empty", "-qm", "release candidate"]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='candidate-fixture'\n").unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    let recorder = Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor);
    agents.register(&recorder).unwrap();
    agents.register(&Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new("cas-rendered".into(), "Ranking panel".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.origin_project = Some("candidate-fixture".into());
    task.deliverables.record_park(Some("factory/worker"), Some(&anchor), Some("worker"));
    tasks.add(&task).unwrap();
    let mut owner = Task::new("cas-batch".into(), "Browser walk".into());
    owner.origin_project = task.origin_project.clone();
    owner.execution_note = Some("no-code".into());
    tasks.add(&owner).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &task.id, &anchor).unwrap();
    let mut gated = Task::new("cas-gated".into(), "Fireworks wait".into());
    gated.status = TaskStatus::AwaitingMerge;
    gated.assignee = Some("worker".into());
    gated.origin_project = task.origin_project.clone();
    gated.deliverables.record_park(Some("factory/gated"), Some(&gated_anchor), Some("worker"));
    tasks.add(&gated).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &gated.id, &gated_anchor).unwrap();
    let artifacts = cas_store::SqliteArtifactStore::open(&root).unwrap();
    let admit = || production::admit_tip(&root, repo, "main", &landed, &source, None);
    let code = |error: String| error.split_ascii_whitespace().next().unwrap().to_owned();
    let owed = || {
        let mut owed: Vec<_> = production::release_deliveries(&root, repo, "main", &landed, &source).unwrap().into_iter().map(|(id, _)| id).collect();
        owed.sort();
        owed
    };

    assert_eq!(owed(), ["cas-gated", "cas-rendered"]);
    cas_store::waive_qa_pass(&root, &gated.id, "supervisor", "worker", "factory/gated", &base, "wrong tip", chrono::Utc::now()).unwrap();
    assert_eq!(owed(), ["cas-gated", "cas-rendered"]);
    cas_store::waive_qa_pass(&root, &gated.id, "supervisor", "worker", "factory/gated", &gated_anchor,
        "verifier approved and the journey is green", chrono::Utc::now()).unwrap();
    assert_eq!(owed(), ["cas-rendered"]);

    // No tag yet: the first release owes the walk.
    assert_eq!(code(admit().unwrap_err()), "PRODUCTION_BATCH_QA_REQUIRED");
    // The delivery landed after the last tag: the same.
    git(repo, &["tag", "v1", &base]);
    assert_eq!(code(admit().unwrap_err()), "PRODUCTION_BATCH_QA_REQUIRED");
    // A walk whose ledger leaves the delivery's row unexercised is refused, not recorded.
    let walked = write_sweep(repo, &source);
    let receive = |cited: Option<&str>| {
        let (ledger, artifact) = publish_walk(&artifacts, &root, repo, &owner, &owner.id, &source, &[(task.id.as_str(), cited)]);
        prepare_receipt(
            &root, &recorder, "external-reviewer", &[owner.id.clone()], &source,
            &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
        )
    };
    let error = receive(None).unwrap_err();
    assert_eq!(code(error.clone()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    assert!(error.split_ascii_whitespace().any(|field| field == format!("walk_fallback_missing={}", task.id)), "{error}");
    assert_eq!(code(admit().unwrap_err()), "PRODUCTION_BATCH_QA_REQUIRED");
    // An explicit receipt naming it with a still-pending rendered delivery owes it the same walk:
    // the pending delivery's candidate does not discharge it while its row stays unexercised.
    git(repo, &["checkout", "-qb", "factory/pending", &base]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/pending.html"), "<h1>Pending</h1>\n").unwrap();
    git(repo, &["add", "hub-web/src/pending.html"]);
    git(repo, &["commit", "-qm", "feat(cas-pending): pending panel"]);
    let pending_anchor = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "mixed", &source]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "mix in the pending panel", "factory/pending"]);
    let mixed = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "release"]);
    let mut pending = Task::new("cas-pending".into(), "Pending panel".into());
    pending.status = TaskStatus::AwaitingMerge;
    pending.assignee = Some("worker".into());
    pending.origin_project = task.origin_project.clone();
    pending.deliverables.record_park(Some("factory/pending"), Some(&pending_anchor), Some("worker"));
    tasks.add(&pending).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &pending.id, &pending_anchor).unwrap();
    let mixed_dir = repo.join("mixed-walk");
    std::fs::create_dir_all(&mixed_dir).unwrap();
    let cited = write_sweep(&mixed_dir, &mixed);
    let (ledger, artifact) = publish_walk(
        &artifacts, &root, &mixed_dir, &owner, &format!("{}, {}", task.id, pending.id), &mixed,
        &[(pending.id.as_str(), Some(cited.as_str())), (task.id.as_str(), None)],
    );
    let error = prepare_receipt(
        &root, &recorder, "external-reviewer", &[task.id.clone(), pending.id.clone()], &mixed,
        &artifact, &ledger, cas_store::QA_BATCH_RECEIPT_SCHEMA,
    ).unwrap_err();
    assert_eq!(code(error.clone()), "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED");
    assert!(error.split_ascii_whitespace().any(|field| field == format!("walk_fallback_missing={}", task.id)), "{error}");
    // The walk that cites a capture of the delivery is recorded with its candidate and clears the scope.
    let receipt = receive(Some(walked.as_str())).unwrap();
    assert!(receipt.production_candidate.is_some());
    cas_store::record_qa_batch_receipt(&root, &receipt).unwrap();
    admit().unwrap();
}

/// cas-6647 (replay of cas-36af): a waiver logged on the parked tip also admits the merge once
/// production moved on, while the delivery is the same tip with the same diff. One more delivery
/// commit after the waiver needs a walk or a new waiver.
#[test]
fn a_logged_waiver_carries_to_the_merge_candidate_until_the_delivery_changes() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let directory = tempfile::tempdir().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let repo = directory.path();
    env.set_current_dir(repo);
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    git(repo, &["add", ".gitignore"]);
    git(repo, &["commit", "-qm", "base"]);
    git(repo, &["push", "-q", "origin", "main"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "factory/worker"]);
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/index.html"), "<h1>Connection log</h1>\n").unwrap();
    git(repo, &["add", "hub-web/src/index.html"]);
    git(repo, &["commit", "-qm", "fix(cas-rendered): close button"]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    // The epic head a raw production merge carries: the delivery plus later epic work.
    git(repo, &["checkout", "-qb", "epic/release"]);
    std::fs::write(repo.join("epic.txt"), "epic\n").unwrap();
    git(repo, &["add", "epic.txt"]);
    git(repo, &["commit", "-qm", "epic work"]);
    let epic_head = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/worker"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='candidate-fixture'\n").unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    agents.register(&Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    let mut task = Task::new("cas-rendered".into(), "Close button".into());
    task.status = TaskStatus::AwaitingMerge;
    task.assignee = Some("worker".into());
    task.origin_project = Some("candidate-fixture".into());
    task.deliverables.record_park(Some("factory/worker"), Some(&source), Some("worker"));
    tasks.add(&task).unwrap();
    cas_store::defer_qa_batch_evidence(&root, &task.id, &source).unwrap();
    let admit = |base: &str, tip: &str| production::admit_tip(&root, repo, "main", base, tip, Some(&task.id));
    // A raw production PR merge names no task (G-173).
    let raw = |base: &str| production::admit_tip(&root, repo, "main", base, &epic_head, None);
    let code = |error: String| error.split_ascii_whitespace().next().unwrap().to_owned();

    // No waiver: refused, and the refusal names the waiver that would carry.
    let error = admit(&base, &source).unwrap_err();
    let fields: Vec<_> = error.split_ascii_whitespace().collect();
    for field in ["action=qa_waive".to_owned(), format!("task_id={}", task.id), format!("head_sha={source}")] {
        assert!(fields.contains(&field.as_str()), "{field}: {error}");
    }
    // The raw merge's refusal names the delivery's own waiver, never one at the epic head that qa_waive refuses.
    let error = raw(&base).unwrap_err();
    let fields: Vec<_> = error.split_ascii_whitespace().collect();
    assert_eq!((fields.contains(&format!("task_id={}", task.id).as_str()), fields.contains(&format!("delivery_tip={source}").as_str()),
        fields.contains(&format!("head_sha={epic_head}").as_str())), (true, true, false), "{error}");
    // A waiver into the epic branch is still bound to the production candidate.
    assert!(production::candidate_for_waiver(&root, repo, &task, "epic/release", &source).unwrap().is_some());
    let pass = cas_store::waive_qa_pass(&root, &task.id, "supervisor", "worker", "factory/worker", &source,
        "reviewed in person", chrono::Utc::now()).unwrap();
    let waived = production::merge_tree_candidate(repo, &base, &source).unwrap();
    crate::qa_pass::sync::record_production_waiver(&root, &pass, waived).unwrap();
    admit(&base, &source).unwrap();
    raw(&base).unwrap();

    // Production moves; the candidate is main plus the same tip.
    git(repo, &["checkout", "-q", "--detach", &base]);
    std::fs::write(repo.join("engine.rs"), "changed\n").unwrap();
    git(repo, &["add", "engine.rs"]);
    git(repo, &["commit", "-qm", "advance production"]);
    let moved = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "factory/worker"]);
    for reference in ["refs/heads/main", "refs/remotes/origin/main"] {
        git(repo, &["update-ref", reference, &moved]);
    }
    admit(&moved, &source).unwrap();

    // One delivery commit after the waiver is new work.
    std::fs::write(repo.join("hub-web/src/index.html"), "<h1>Connection log</h1>\n<p>more</p>\n").unwrap();
    git(repo, &["commit", "-qam", "more"]);
    let extended = git(repo, &["rev-parse", "HEAD"]);
    task.deliverables.factory_branch_anchor = Some(extended.clone());
    tasks.update(&task).unwrap();
    assert_eq!(code(admit(&moved, &extended).unwrap_err()), "PRODUCTION_BATCH_QA_REQUIRED");
}

/// GH #2879: each tip G-173 lists for a waiver is one `qa_waive` takes and records, for a delivery
/// whose merge with production conflicts, whose branch moved on, and that already landed.
#[test]
fn every_tip_the_production_gate_lists_takes_a_waiver_at_that_tip() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let directory = tempfile::tempdir().unwrap();
    let origin = tempfile::tempdir().unwrap();
    let repo = directory.path();
    env.set_current_dir(repo);
    git(origin.path(), &["init", "-q", "--bare", "-b", "main"]);
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["remote", "add", "origin", origin.path().to_str().unwrap()]);
    std::fs::write(repo.join(".gitignore"), ".cas/\n").unwrap();
    std::fs::create_dir_all(repo.join("hub-web/src")).unwrap();
    std::fs::write(repo.join("hub-web/src/page.html"), "<h1>Ranking</h1>\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    let deliver = |branch: &str, file: &str, text: &str| {
        git(repo, &["checkout", "-qb", branch, &base]);
        std::fs::write(repo.join("hub-web/src").join(file), text).unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-qm", &format!("fix({branch}): {file}")]);
        git(repo, &["rev-parse", "HEAD"])
    };
    let conflicting = deliver("factory/conflicting", "page.html", "<h1>Ranking list</h1>\n");
    let moved = deliver("factory/moved", "moved.html", "<h1>Moved</h1>\n");
    std::fs::write(repo.join("hub-web/src/next.html"), "<h1>Next</h1>\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "the lane's next task"]);
    let landed = deliver("factory/landed", "landed.html", "<h1>Landed</h1>\n");
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "land the panel", "factory/landed"]);
    std::fs::write(repo.join("hub-web/src/page.html"), "<h1>Ranking board</h1>\n").unwrap();
    git(repo, &["commit", "-qam", "hotfix"]);
    git(repo, &["push", "-q", "origin", "main"]);
    git(repo, &["branch", "-qD", "factory/landed"]);
    let main_tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-qb", "release"]);
    let merge = Command::new("git").arg("-C").arg(repo).args(["merge", "--no-ff", "--no-commit", conflicting.as_str()]).output().unwrap();
    assert!(!merge.status.success());
    std::fs::write(repo.join("hub-web/src/page.html"), "<h1>Ranking list board</h1>\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "merge the conflicting panel"]);
    git(repo, &["merge", "-q", "--no-ff", "-m", "merge the moved panel", moved.as_str()]);
    let source = git(repo, &["rev-parse", "HEAD"]);
    let root = crate::store::init_cas_dir(repo).unwrap();
    env.set("CAS_ROOT", &root);
    env.set("CAS_CLONE_PATH", repo);
    std::fs::write(root.join("config.toml"), "[project]\ncanonical_id='candidate-fixture'\n").unwrap();
    let agents = crate::store::open_agent_store(&root).unwrap();
    agents.register(&Agent::new_with_role("supervisor".into(), "supervisor".into(), AgentRole::Supervisor)).unwrap();
    agents.register(&Agent::new_with_role("worker".into(), "worker".into(), AgentRole::Worker)).unwrap();
    let tasks = crate::store::open_task_store(&root).unwrap();
    for (id, status, branch, tip) in [
        ("cas-conflicting", TaskStatus::AwaitingMerge, "factory/conflicting", &conflicting),
        ("cas-moved", TaskStatus::Closed, "factory/moved", &moved),
        ("cas-landed", TaskStatus::Closed, "factory/landed", &landed),
    ] {
        let mut task = Task::new(id.into(), id.into());
        task.status = status;
        task.assignee = Some("worker".into());
        task.origin_project = Some("candidate-fixture".into());
        task.deliverables.record_park(Some(branch), Some(tip), Some("worker"));
        tasks.add(&task).unwrap();
        cas_store::defer_qa_batch_evidence(&root, id, tip).unwrap();
    }
    assert_ne!(git(repo, &["rev-parse", "factory/moved"]), moved);

    let listed = production::release_deliveries(&root, repo, "main", &main_tip, &source).unwrap();
    assert_eq!(listed.len(), 3, "{listed:?}");
    for (id, tip) in &listed {
        let task = tasks.get(id).unwrap();
        assert_eq!(production::listed_tip(&root, repo, &task).as_ref(), Some(tip), "{id}");
        for target in ["main", "epic/release"] {
            assert!(production::candidate_for_waiver(&root, repo, &task, target, tip).is_ok(), "{id} into {target}");
        }
        cas_store::waive_qa_pass(&root, id, "supervisor", "worker", "factory/worker", tip, "reviewed in person", chrono::Utc::now()).unwrap();
    }
    assert!(production::release_deliveries(&root, repo, "main", &main_tip, &source).unwrap().is_empty());
    production::admit_tip(&root, repo, "main", &main_tip, &source, None).unwrap();
}

#[test]
fn worker_close_requires_a_sweep_capture_and_ignores_native_journey_receipts() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (directory, head) = committed(&[("hub-web/dist/app.js", "candidate bundle")]);
    let repo = directory.path();
    env.set_current_dir(repo);
    let root = crate::store::init_cas_dir(repo).unwrap();
    let dir = repo.join("ledger");
    let swept = write_sweep(&dir, &head);
    let (native, receipt) = native_capture(&dir, &head, "HUB-J7");
    let task = Task::new("cas-walk".into(), "Close evidence".into());
    let close = |receipt: &serde_json::Value, id: &str, cell: &str, capture: &str, verdict: &str| {
        std::fs::write(dir.join(crate::qa_evidence::BATCH_JOURNEY_REPORT), receipt.to_string()).unwrap();
        let (body, _) = walk_ledger(&head, &[(id, cell, capture)]);
        let body = if verdict == "FAIL" {
            body.replace("FAIL=0; PASS=1", "FAIL=1; PASS=0").replace("| PASS |", "| FAIL |")
        } else { body };
        std::fs::write(dir.join("LEDGER.md"), body).unwrap();
        Application.visual_evidence(
            &root, &task, &dir, repo, &head, None,
        )
    };
    // Native PASS and FAIL rows cannot replace worker close's route-sweep evidence.
    for verdict in ["PASS", "FAIL"] {
        assert!(close(&receipt, "HUB-J7", "/commander/ [step-2]", &native, verdict).is_err());
    }
    // A stale or failed evaluation beside a valid sweep does not change close admission.
    let mut stale = receipt.clone();
    stale["created_at"] = "2000-01-01T00:00:00Z".into();
    let mut failed = receipt.clone();
    failed["results"][0]["status"] = "FAIL".into();
    for receipt in [&receipt, &stale, &failed] {
        close(receipt, "M01", "/ranking/ [expanded]", &swept, "PASS").unwrap();
    }
}
