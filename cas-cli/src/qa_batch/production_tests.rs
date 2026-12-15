use super::*;
use cas_types::{Agent, AgentRole, TaskStatus};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

const CAPTURE: &[u8] = include_bytes!("../../../scripts/visual-qa-fixtures/batch-park/pass/127-0-0-1-52391-ranking-expanded-light-390x800.png");

/// The file of the frame a sweep records for `state` (`None`: the page at rest) in the walk matrix.
fn frame_name(state: Option<&str>, width: u64, height: u64, scheme: &str) -> String {
    format!("frame-{}-{width}x{height}-{scheme}.png", state.unwrap_or("rest"))
}

/// A strict sweep bundle of build `revision` served at `origin` under `dir`: the fixture's frames,
/// and for each of `states` a frame at every viewport and scheme of the walk matrix. Returns the
/// fixture's `[expanded]` capture, which a ledger cites.
fn sweep_of(dir: &Path, origin: &str, revision: &str, states: &[Option<&str>]) -> String {
    let mut report: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../scripts/visual-qa-fixtures/batch-park/pass/visual-qa.json",
    )).unwrap();
    report["build"]["revision"] = revision.into();
    report["generatedAt"] = chrono::Utc::now().to_rfc3339().into();
    let page = format!("{origin}/ranking/");
    report["urls"] = serde_json::json!([page]);
    let (name, sha) = (report["screenshots"][1]["path"].as_str().unwrap().to_owned(), report["screenshots"][1]["sha256"].clone());
    let screenshots = report["screenshots"].as_array_mut().unwrap();
    screenshots.iter_mut().for_each(|shot| shot["url"] = page.clone().into());
    std::fs::create_dir_all(dir.join("visual-qa")).unwrap();
    std::fs::write(dir.join("visual-qa").join(&name), CAPTURE).unwrap();
    for state in states {
        for (width, height) in crate::qa_evidence::BATCH_SWEEP_VIEWPORTS {
            for scheme in crate::qa_evidence::BATCH_SWEEP_SCHEMES {
                let path = frame_name(*state, width, height, scheme);
                std::fs::write(dir.join("visual-qa").join(&path), CAPTURE).unwrap();
                let mut shot = serde_json::json!({
                    "path": path, "url": page, "scheme": scheme, "sha256": sha,
                    "viewport": {"name": format!("{width}x{height}"), "width": width, "height": height},
                });
                if let Some(state) = state {
                    shot["state"] = (*state).into();
                }
                screenshots.push(shot);
            }
        }
    }
    std::fs::write(dir.join("visual-qa/visual-qa.json"), report.to_string()).unwrap();
    format!("visual-qa/{name}")
}

/// A strict sweep bundle of build `revision` under `dir` with the walk matrix at rest: its report
/// and the capture a ledger cites.
pub(crate) fn write_sweep(dir: &Path, revision: &str) -> String {
    sweep_of(dir, "http://127.0.0.1:52391", revision, &[None])
}

/// The text of the ledger a walk of build `build` publishes covering `covering`: a row `(id, cited)`
/// each, citing the sweep capture `cited` or not run. A rendered delivery that selects no journey owes
/// the row whose id is its task id.
fn walk_text(covering: &str, build: &str, rows: &[(&str, Option<&str>)]) -> String {
    let passed = rows.iter().filter(|(_, cited)| cited.is_some()).count();
    let matrix: String = rows.iter().map(|(id, cited)| match cited {
        Some(path) => format!("| {id} | /ranking/ [expanded] | Ranking visible (src/index.html:1) | visible: Ranking | PASS | real-build | {path} | - |\n"),
        None => format!("| {id} | /ranking/ [expanded] | Ranking visible (src/index.html:1) | not run | NOT EXERCISED: browser unavailable | real-build | - | - |\n"),
    }).collect();
    format!(
        "schema: 2\nbuild: {build}\ncovers: {covering}\ncells={n}; FAIL=0; PASS={passed}; NOT EXERCISED={}\nlabels: real-build={n}\n{}\n{matrix}",
        rows.len() - passed, crate::qa_ledger::HEADER, n = rows.len(),
    )
}

/// The ledger the no-code walk task `owner` publishes in `dir` with this `text`. Its path and artifact id.
fn publish_text(
    artifacts: &cas_store::SqliteArtifactStore, root: &Path, dir: &Path, owner: &Task, text: &str,
) -> (std::path::PathBuf, String) {
    let ledger = dir.join("LEDGER.md");
    std::fs::write(&ledger, text).unwrap();
    let context = crate::artifacts::PublishContext {
        store: artifacts,
        roots: crate::artifacts::paths::PublishRoots::new(root, &dir.join("artifacts"), &owner.id),
        task_id: owner.id.clone(), cloud: None,
    };
    let artifact = crate::artifacts::publish(&context, &ledger).unwrap().artifact;
    (ledger, artifact.id)
}

/// The ledger the no-code walk task `owner` publishes in `dir` for build `build`, covering
/// `covering`, with these `rows` (see `walk_text`). Its path and artifact id.
pub(crate) fn publish_walk(
    artifacts: &cas_store::SqliteArtifactStore, root: &Path, dir: &Path, owner: &Task, covering: &str, build: &str, rows: &[(&str, Option<&str>)],
) -> (std::path::PathBuf, String) {
    publish_text(artifacts, root, dir, owner, &walk_text(covering, build, rows))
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
            let local = crate::cli::qa_ledger::check_task(&root, &ledger, &owner);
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
        let input = crate::hooks::HookInput {
            session_id: "raw-production-merge".into(), cwd: repo.display().to_string(),
            hook_event_name: "PreToolUse".into(), tool_name: Some("Bash".into()),
            agent_role: Some(role.into()),
            tool_input: Some(serde_json::json!({"command": command})),
            ..Default::default()
        };
        let output = crate::hooks::handlers::handle_pre_tool_use(&input, Some(&root)).unwrap();
        crate::gates::facts::hook_denial(&output).map(|reason| {
            assert!(crate::gates::codes_in(reason).contains(&"G-173"), "{reason}");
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
        "-m", &format!("{}fixture", crate::mcp::tools::core::workflow::premerge_verification::CANDIDATE_COMMIT_PREFIX),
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
    assert!(crate::cli::qa_ledger::check_task(&root, &ledger, &owner).diagnostics.iter().all(|d| d.code != "production_walk"));
    let error = receipt_at(&restyled).unwrap_err();
    assert_eq!(code(error.clone()), "PRODUCTION_BATCH_QA_CANDIDATE_UNRESOLVED");
    assert!(error.contains(&restyled), "{error}");
    let local = crate::cli::qa_ledger::check_task(&root, &ledger, &owner);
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
    let local = crate::cli::qa_ledger::check_task(&root, &ledger, &owner);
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
    let production_walk = crate::cli::qa_ledger::check_task(&root, &ledger, &owner).diagnostics.into_iter()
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

/// The ledger body and parsed rows of a walk of `head` whose PASS rows are `(id, cell, capture)`.
fn walk_ledger(head: &str, rows: &[(&str, &str, &str)]) -> (String, crate::qa_ledger::Report) {
    let matrix: String = rows.iter().map(|(id, cell, capture)| format!(
        "| {id} | {cell} | Ranking visible (src/index.html:1) | visible: Ranking | PASS | real-build | {capture} | - |\n",
    )).collect();
    let body = format!(
        "schema: 2\nbuild: {head}\ncovers: cas-walk\ncells={n}; FAIL=0; PASS={n}; NOT EXERCISED=0\nlabels: real-build={n}\n{}\n{matrix}",
        crate::qa_ledger::HEADER, n = rows.len(),
    );
    let report = crate::qa_ledger::parse(&body, 1);
    (body, report)
}

fn edit_report(dir: &Path, change: impl Fn(&mut serde_json::Value)) {
    let path = dir.join(crate::qa_evidence::BATCH_VISUAL_REPORT);
    let mut report: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut report);
    std::fs::write(path, report.to_string()).unwrap();
}

/// The result of validating a walk of `head` whose base sweep is served at 52391 and whose one
/// journey, `journey-a` with two steps, is swept at `origin`; each `edit_*` changes that sweep's report.
/// The batch also carries delivery `cas-bare`, which selects no journey: `base_row` is the id of the
/// PASS row citing the base sweep.
fn validate_walk(
    repo: &Path, ledger_dir: &Path, head: &str, origin: &str, base_row: &str,
    edit_base: impl Fn(&mut serde_json::Value), edit_journey: impl Fn(&mut serde_json::Value),
) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(ledger_dir);
    let base_capture = write_sweep(ledger_dir, head);
    let sweep_dir = ledger_dir.join("walk/journey-a");
    sweep_of(&sweep_dir, origin, head, &[Some("step-1"), Some("step-2")]);
    edit_report(ledger_dir, edit_base);
    edit_report(&sweep_dir, edit_journey);
    let step = format!("walk/journey-a/visual-qa/{}", frame_name(Some("step-1"), 390, 844, "light"));
    let (body, report) = walk_ledger(head, &[(base_row, "/ranking/ [expanded]", base_capture.as_str()), ("journey-a", "/ranking/ [step-1]", step.as_str())]);
    let candidate = cas_store::ProductionCandidate { base_sha: head.into(), source_sha: head.into(), tree: head.into() };
    production::Walk {
        candidate: Some((candidate, repo.to_path_buf())),
        carry: None,
        owed: production::Owed {
            journeys: std::collections::BTreeMap::from([("journey-a".to_owned(), 2)]),
            fallbacks: std::collections::BTreeSet::from(["cas-bare".to_owned()]),
        },
        ..Default::default()
    }.validate(&repo.join(".cas"), head, &body, &ledger_dir.join("LEDGER.md"), &report).map(drop)
}

/// cas-c706: the walk matrix and one served candidate are what a batch receipt requires.
#[test]
fn walk_validate_holds_a_sweep_missing_a_matrix_frame_or_from_another_served_candidate() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    std::fs::create_dir_all(repo.join("hub-web/dist")).unwrap();
    std::fs::write(repo.join("hub-web/dist/app.js"), "export const theme = 'rose';\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.test"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "candidate"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let ledger_dir = directory.path().join("ledger");
    let served = "http://127.0.0.1:52391";
    let keep = |_: &mut serde_json::Value| {};
    let walk = |origin: &str, edit_base: &dyn Fn(&mut serde_json::Value), edit_journey: &dyn Fn(&mut serde_json::Value)| {
        validate_walk(&repo, &ledger_dir, &head, origin, "cas-bare", edit_base, edit_journey)
    };
    walk(served, &keep, &keep).unwrap();
    for (result, code, frame) in [
        (walk(served, &|report| report["screenshots"].as_array_mut().unwrap().retain(|shot| shot["viewport"]["width"] != 320), &keep),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "320x568 light"),
        (walk(served, &keep, &|report| report["screenshots"].as_array_mut().unwrap().retain(|shot| shot["scheme"] != "dark")),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "[step-1] 320x568 dark"),
        (walk(served, &keep, &|report| report["screenshots"].as_array_mut().unwrap().retain(|shot| shot["state"] != "step-2")),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "[step-2] 320x568 light"),
        // cas-c706: the matched journey's PASS and another row's PASS on the base sweep do not
        // stand in for the unmatched delivery's own changed-state cell.
        (validate_walk(&repo, &ledger_dir, &head, served, "M01", &keep, &keep),
            "PRODUCTION_BATCH_QA_BROWSER_PASS_REQUIRED", "walk_fallback_missing=cas-bare"),
        (walk("http://127.0.0.1:52392", &keep, &keep), "PRODUCTION_BATCH_QA_BUILD_MISMATCH", "walk/journey-a ran on"),
        (walk(served, &keep, &|report| report["build"]["sha256"] = "b".repeat(64).into()), "PRODUCTION_BATCH_QA_BUILD_MISMATCH", "walk/journey-a ran on"),
    ] {
        let error = result.unwrap_err();
        assert!(error.starts_with(code) && error.contains(frame), "{frame}: {error}");
    }
}

/// cas-4fc9: in a project without a committed bundle, a delivery that selects no journey is bound to the
/// base sweep by the capture its own PASS row cites, whatever the row calls the cell. A capture the
/// sweep does not list, or whose bytes differ, still refuses, and the refusal names why per row.
#[test]
fn walk_fallback_row_is_bound_by_its_cited_capture_and_refusals_name_the_failing_condition() {
    let (directory, head) = committed(&[("apps/frontend/app/src/utils/index.ts", "export const formatDate = String;\n")]);
    let repo = directory.path();
    let ledger_dir = repo.join("ledger");
    let listed = write_sweep(&ledger_dir, &head);
    std::fs::write(ledger_dir.join("forged.png"), CAPTURE).unwrap();
    let validate = |capture: &str| {
        let (body, report) = walk_ledger(&head, &[("cas-f7ba", "Dashboard analytics events tab light-1440x900", capture)]);
        let candidate = cas_store::ProductionCandidate { base_sha: head.clone(), source_sha: head.clone(), tree: head.clone() };
        production::Walk {
            candidate: Some((candidate, repo.to_path_buf())),
            carry: None,
            owed: production::Owed { journeys: Default::default(), fallbacks: std::collections::BTreeSet::from(["cas-f7ba".to_owned()]) },
            ..Default::default()
        }.validate(&repo.join(".cas"), &head, &body, &ledger_dir.join("LEDGER.md"), &report).map(drop)
    };
    validate(&format!("visual-qa/{}", frame_name(None, 1440, 900, "light"))).unwrap();
    validate(&listed).unwrap();
    let mut altered = CAPTURE.to_vec();
    altered.push(0);
    std::fs::write(ledger_dir.join(&listed), altered).unwrap();
    for (capture, condition) in [("forged.png", "capture_not_in_sweep"), (listed.as_str(), "capture_bytes_differ")] {
        let error = validate(capture).unwrap_err();
        let fields: Vec<_> = error.split_ascii_whitespace().collect();
        assert!(fields.contains(&"walk_fallback_missing=cas-f7ba"), "{error}");
        assert!(fields.contains(&format!("walk_fallback_rows=line7:{condition}").as_str()), "{error}");
    }
}

/// A native journey capture and receipt bound to the existing candidate sweep.
fn native_capture(ledger_dir: &Path, head: &str, journey: &str) -> (String, serde_json::Value) {
    let sweep: serde_json::Value = serde_json::from_slice(&std::fs::read(ledger_dir.join(crate::qa_evidence::BATCH_VISUAL_REPORT)).unwrap()).unwrap();
    let sha = sweep["screenshots"][1]["sha256"].as_str().unwrap();
    std::fs::create_dir_all(ledger_dir.join(format!("journeys/{journey}"))).unwrap();
    let cited = format!("journeys/{journey}/J02.png");
    std::fs::write(ledger_dir.join(&cited), CAPTURE).unwrap();
    let captures = serde_json::json!([{
        "journey": journey, "status": "PASS", "path": cited, "sha256": sha,
        "url": "http://127.0.0.1:52392/commander/", "state": "step-2",
        "scheme": "light", "viewport": {"width": 1280, "height": 800},
        "generatedAt": chrono::Utc::now().to_rfc3339(), "source_sha": head,
        "dist_sha256": "d".repeat(64), "observedAssets": sweep["build"]["assets"],
    }]);
    let receipt = serde_json::json!({
        "schema": 1, "producer": "journey-eval", "head_sha": head,
        "created_at": chrono::Utc::now().to_rfc3339(), "suite_exit": 0, "errors": [],
        "selection_ids": [journey],
        "results": [{"id": journey, "status": "PASS", "passed": 1, "failed": 0, "skipped": 0}],
        "build": {"source_sha": head, "dist_sha256": "d".repeat(64)}, "captures": captures,
    });
    (cited, receipt)
}

/// The paired WebSocket journey's own frames count, with the same build,
/// freshness, native verdict and image checks as the strict browser sweep.
#[test]
fn walk_validate_accepts_native_journey_captures_and_refuses_unbound_evidence() {
    let (directory, head) = committed(&[("hub-web/dist/app.js", "candidate bundle")]);
    let repo = directory.path();
    let ledger_dir = repo.join("ledger");
    let base_capture = write_sweep(&ledger_dir, &head);
    let (cited, receipt) = native_capture(&ledger_dir, &head, "journey-a");
    let validate = |receipt: &serde_json::Value, id: &str, verdict: crate::qa_ledger::Verdict| {
        std::fs::write(ledger_dir.join(crate::qa_evidence::BATCH_JOURNEY_REPORT), receipt.to_string()).unwrap();
        let (body, mut report) = walk_ledger(&head, &[("M01", "/ranking/ [expanded]", base_capture.as_str()), (id, "/commander/ [step-2]", cited.as_str())]);
        report.rows[1].verdict = verdict;
        production::Walk {
            candidate: Some((cas_store::ProductionCandidate { base_sha: head.clone(), source_sha: head.clone(), tree: head.clone() }, repo.to_path_buf())),
            carry: None, owed: production::Owed { journeys: BTreeMap::from([("journey-a".into(), 2)]), ..Default::default() },
            ..Default::default()
        }.validate(&repo.join(".cas"), &head, &body, &ledger_dir.join("LEDGER.md"), &report).map(drop)
    };
    validate(&receipt, "journey-a", crate::qa_ledger::Verdict::Pass).unwrap();
    assert!(validate(&receipt, "journey-a", crate::qa_ledger::Verdict::Fail).is_err());
    let corruptions: &[(&str, fn(&mut serde_json::Value))] = &[
        ("candidate", |run| run["build"]["source_sha"] = "0".repeat(40).into()),
        ("candidate build", |run| run["captures"][0]["observedAssets"]["main"] = "0".repeat(64).into()),
        ("candidate build", |run| run["captures"][0]["dist_sha256"] = "0".repeat(64).into()),
        ("stale journey run", |run| run["created_at"] = "2000-01-01T00:00:00Z".into()),
        ("stale journey capture", |run| run["captures"][0]["generatedAt"] = "2000-01-01T00:00:00Z".into()),
        ("hash mismatch", |run| run["captures"][0]["sha256"] = "0".repeat(64).into()),
        ("did not all pass", |run| run["results"][0]["status"] = "FAIL".into()),
        ("passing native journey", |run| run["captures"][0]["status"] = "FAIL".into()),
        ("passing native journey", |run| run["captures"][0]["journey"] = "other-journey".into()),
    ];
    for (case, corrupt) in corruptions {
        let mut run = receipt.clone();
        corrupt(&mut run);
        assert!(validate(&run, "journey-a", crate::qa_ledger::Verdict::Pass).is_err(), "accepted corruption: {case}");
    }
    // The refusal a ledger check returns for a journey without evidence carries the shared rule's id.
    let refusal = validate(&receipt, "other-journey", crate::qa_ledger::Verdict::Pass).expect_err("a frame cannot attest another journey");
    let fields: Vec<_> = refusal.split_ascii_whitespace().collect();
    assert!(fields.contains(&format!("walk_journey_evidence={}", production::JOURNEY_EVIDENCE_ID).as_str()), "{refusal}");
    std::fs::write(ledger_dir.join(&cited), b"replaced after the run").unwrap();
    assert!(validate(&receipt, "journey-a", crate::qa_ledger::Verdict::Pass).is_err());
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
        crate::mcp::tools::core::task::lifecycle::qa_evidence_gate::check_batch_visual_evidence(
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

/// A repository whose HEAD commits `files`, and that commit.
fn committed(files: &[(&str, &str)]) -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    for (path, body) in files {
        let path = directory.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let repo = directory.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Fixture"]);
    git(repo, &["config", "user.email", "fixture@example.test"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "fixture"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    (directory, head)
}

/// cas-c706: the walk sweeps a journey only when the candidate registry names it a live main
/// journey with a rendered entry, and a journey the legacy catalog selects keeps its place though
/// no owner glob matches the changed path.
#[test]
fn walk_journeys_are_the_live_rendered_main_journeys_the_paths_select() {
    let journey = |id: &str, status: &str, url: &str, owners: &str| format!(
        "  - id: {id}\n    status: {status}\n    status_reason: Fixture\n    entry: {{url: '{url}', trigger: Open}}\n    steps: [Arrive, Reply]\n    owners: [{owners}]\n    invariants: [INV]\n",
    );
    let registry = |selection: &str, surface: &str, main: &str, journeys: &str| format!(
        "version: 1\nupdated: '2026-10-30'\nselection: {selection}\nsurfaces: ['{surface}']\nmain_journeys: [{main}]\ninvariants:\n  INV: {{statement: Arrived, check: Read state}}\njourneys:\n{journeys}",
    );
    let globs = [
        journey("flow", "live", "/flow", "'src/**'"), journey("side", "live", "/side", "'src/**'"),
        journey("terminal", "live", "cas task list", "'src/**'"), journey("dim", "dark", "/dim", "'src/**'"),
    ].concat();
    let (repo, head) = committed(&[("src/flow.ts", "flow"), (crate::qa_registry::DEFAULT_PATH, registry("globs", "src/**", "flow, terminal, dim", &globs).as_str())]);
    let walked = |repo: &Path, head: &str, path: &str| production::walk_journeys(repo, &crate::config::QaConfig::default(), head, &[path.to_owned()]).unwrap();
    assert_eq!(walked(repo.path(), &head, "src/flow.ts"), [("flow".to_owned(), 2)]);
    let catalog = "## hub-web\n\n### HUB-J1 · Reply\n\n- **Entry:** `/commander/`\n- **Touches:** `hub-web/src/reply.ts`\n- **Suite:** `hub-web/e2e/reply.journey.ts`\n";
    let legacy = journey("HUB-J1", "live", "/commander/", "'hub-web/src/reply.ts'");
    let (repo, head) = committed(&[
        ("scripts/journeys-for-diff.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/journeys-for-diff.py"))),
        ("docs/qa/journeys.md", catalog), (crate::qa_registry::DEFAULT_PATH, registry("legacy_catalog", "hub-web/**", "HUB-J1", &legacy).as_str()),
        ("hub-web/src/reply.ts", "export const reply = true;"), ("hub-web/src/new-view.ts", "export const view = true;"),
        ("hub-web/e2e/reply.journey.ts", "test('HUB-J1 reply', () => {});"),
    ]);
    assert_eq!(walked(repo.path(), &head, "hub-web/src/new-view.ts"), [("HUB-J1".to_owned(), 2)]);
}
