use super::*;
use crate::factory_delivery_wake::Parked;
use crate::mcp::tools::core::task::lifecycle::close_ops::blast_radius_park_tests::{
    Fixture, ID, LANE, PROJECT, call, fixture,
};
use crate::mcp::tools::core::workflow::stage_parked;
use cas_types::{TaskStatus, Worktree};
use std::fs;

const SESSION: &str = "landing";

fn landing_fixture(env: &mut TestEnvGuard) -> (Fixture, CasCore) {
    let f = fixture(env);
    let (repo, root) = (f.dir.path(), f.cas_dir());
    env.set("CAS_FACTORY_SESSION", SESSION);
    let core = CasCore::with_daemon(root.clone(), None, None);
    core.set_agent_id_for_testing("br-supervisor-session".into());
    let agents = core.open_agent_store().unwrap();
    for id in ["br-worker-session", "br-supervisor-session"] {
        let mut agent = agents.get(id).unwrap();
        agent.factory_session = Some(SESSION.into());
        agents.update(&agent).unwrap();
    }
    fs::write(root.join("config.toml"), format!(
        "[project]\ncanonical_id='{PROJECT}'\n[worktrees]\nenabled=true\n[verification]\nenabled=true\n"
    )).unwrap();
    run(repo, &["config", "user.name", "Fixture"]);
    run(repo, &["config", "user.email", "fixture@example.invalid"]);
    let remote = "git@github.com:org/landing.git";
    run(repo, &["config", &format!("url.{}.insteadOf", f._origin.path().display()), remote]);
    run(repo, &["remote", "set-url", "origin", remote]);
    commit_file(repo, ".github/landing-receipt.json",
        r#"{"version":1,"branches":["main"],"workflow":"CI","required_jobs":["Archive","Validation"]}"#, "policy");
    run(repo, &["push", "-q", "origin", "main"]);
    let gh = root.join("gh");
    crate::test_paths::warm_stub(&gh, r#"#!/bin/sh
case "$1 $2" in
  'repo view') echo '{"nameWithOwner":"org/landing"}'; exit 0 ;;
  'api graphql') echo '{"data":{"repository":{"mergeQueue":null}}}'; exit 0 ;;
esac
case "$4" in
  */commits/*/check-runs)
    head=${4%/check-runs}
    if test -f "$CAS_ROOT/${head##*/}.green"; then
      echo '{"check_runs":[{"name":"Archive","status":"completed","conclusion":"success"},{"name":"Validation","status":"completed","conclusion":"success"}]}'
    else
      echo '{"check_runs":[{"name":"Archive","status":"completed","conclusion":"success"},{"name":"Validation","status":"in_progress"}]}'
    fi ;;
  *) exit 1 ;;
esac
"#);
    env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
    crate::test_paths::warm_stub(&f._origin.path().join("hooks/post-receive"), r#"#!/bin/sh
while read old new ref; do
  case "$ref" in refs/heads/factory/candidate/*) test "$new" != 0000000000000000000000000000000000000000 && echo "$new" >> publications ;; esac
done
"#);
    core.open_worktree_store().unwrap().add(&Worktree::new(
        LANE.into(), LANE.into(), "main".into(), f.worker_path.clone(),
    )).unwrap();
    (f, core)
}

/// Replay a normal park, the daemon's pass, review and the automatic CI retry
/// against a local bare origin. Only GitHub's job results are simulated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_before_integration_cas_1cd6() {
    for (mixed, ahead) in [(true, false), (false, false), (false, true)] {
        let mut env = TestEnvGuard::temp_home();
        let (f, core) = landing_fixture(&mut env);
        let (repo, root) = (f.dir.path(), f.cas_dir());
        let pushes = f._origin.path().join("publications");
        let publications = || fs::read_to_string(&pushes).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
        let published = run(repo, &["rev-parse", "origin/main"]);
        if ahead {
            // Local main includes the gear change. Only its docs follow-up is
            // new locally, but the published target still needs both changes.
            run(&f.worker_path, &["merge", "-q", "--no-edit", "main"]);
            run(repo, &["merge", "-q", "--ff-only", LANE]);
            commit_file(&f.worker_path, "docs/guide.md", "Turn the gear\n", "docs(cas-br01): update guide");
            run(&f.worker_path, &["push", "-q", "origin", LANE]);
        }
        let good = Parked { task: ID.into(), branch: LANE.into(), sha: run(repo, &["rev-parse", LANE]) };
        let mut parked = vec![good];
        let tasks = core.open_task_store().unwrap();
        let worktrees = core.open_worktree_store().unwrap();
        let lane = root.join("worktrees/peer");
        if mixed {
            let branch = "factory/peer";
            run(repo, &["worktree", "add", "-q", "-b", branch, lane.to_str().unwrap(), "main"]);
            worktrees.add(&Worktree::new(branch.into(), branch.into(), "main".into(), lane.clone())).unwrap();
            let sha = commit_file(&lane, "peer.rs", "fn broken() {}\n", "peer");
            run(&lane, &["push", "-q", "origin", branch]);
            let mut task = Task::new("cas-br02".into(), "Peer".into());
            task.status = TaskStatus::AwaitingMerge;
            task.deliverables.work_target = f.task().deliverables.work_target;
            task.deliverables.factory_branch_anchor = Some(sha.clone());
            task.deliverables.parked_branch = Some(branch.into());
            tasks.add(&task).unwrap();
            parked.push(Parked { task: task.id, branch: branch.into(), sha });
        }
        env.set("CAS_AGENT_ROLE", "worker");
        crate::factory_worker_check::record_passing_test_for_tests(&root, &f.worker_path, &parked[0].sha, "widget", "test(gear)");
        let start = std::time::Instant::now();
        let result = call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{result}");
        env.set("CAS_AGENT_ROLE", "supervisor");
        stage_parked(&root, repo, "main", &parked).unwrap();
        let first = publications();
        let good = &parked[0];
        if ahead {
            run(repo, &["update-ref", "refs/remotes/origin/main", "main"]);
        }
        let held = core.worktree_merge(LANE, false, Some(ID), false, Some(false), false, None).await.unwrap_err();
        assert!(first.is_empty(), "automatic staging published before review: {first:?}");
        assert!(publications().is_empty(), "direct merge published before approval: {held}");
        let latest = |id: &str| cas_store::get_latest_verification_dispatch(&root, id).unwrap().unwrap();
        let review = latest(ID);
        assert_eq!(held.data.as_ref().unwrap()["dispatch_id"], review.id, "{held}");
        if ahead {
            let paths = |base: &str| run(repo, &["diff", "--name-only", base, LANE]);
            eprintln!("local={:?} published={:?} auto={first:?} direct={:?} dispatch={}",
                paths("main"), paths(&published), publications(), review.id);
            assert_eq!(paths("main"), "docs/guide.md");
            assert_eq!(paths(&published), "crates/widget/src/gear.rs\ndocs/guide.md");
            assert_eq!(candidate_for_dispatch(&root, &review).unwrap().unwrap().target_sha, published);
            let input = automatic::prompt(&core, &f.task(), &review).unwrap().lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|value| value.get("verification_tier").is_some()).unwrap();
            assert_eq!(input["verification_tier"], 1, "the verifier reviews production code");
        }
        assert!(record_queued_merge(&root, &review.id));
        eprintln!("mixed={mixed} {:?} first review, auto={first:?}, direct={:?}", start.elapsed(), publications());
        if mixed {
            let peer = &parked[1];
            let mut task = tasks.get(&peer.task).unwrap();
            core.prepare_premerge_verification(&task, repo, &peer.branch, "main").unwrap_err();
            let dispatch = latest(&peer.task);
            let mut rejection = Verification::new("ver-rejected".into(), peer.task.clone());
            rejection.status = VerificationStatus::Rejected;
            rejection.provenance = VerificationProvenance::SupervisorDirect;
            rejection.agent_id = Some(dispatch.owner_agent_id.clone());
            rejection.issuer_agent_id = rejection.agent_id.clone();
            rejection.dispatch_id = Some(dispatch.id.clone());
            record_supervisor_rejection(&root, &rejection, &dispatch);
            eprintln!("{:?} peer rejected, pushes={:?}", start.elapsed(), publications());
            task.status = TaskStatus::InProgress;
            tasks.update(&task).unwrap();
            stage_parked(&root, repo, "main", &parked[..1]).unwrap();
            assert!(publications().is_empty());
        }
        record_approval(&root, &review, &review.owner_agent_id);
        let detail = core.continue_premerge_after_verdict(&review, VerificationStatus::Approved).await.unwrap();
        let built = publications();
        eprintln!("{:?} approved, pushes={built:?}", start.elapsed());
        assert_eq!(built.len(), 1, "{detail}");
        assert!(!landed(repo, &good.sha, "origin/main") && crate::factory_ci_retry::is_armed(&root, ID), "{detail}");
        let head = built.last().unwrap();
        if ahead {
            assert_eq!(run(repo, &["rev-parse", &format!("{head}^1")]), published);
            assert_eq!(run(repo, &["rev-parse", &format!("{head}^2")]), good.sha);
            continue;
        }
        fs::write(root.join(format!("{head}.green")), "").unwrap();
        crate::factory_ci_retry::retry_pending(&root, SESSION).await.unwrap();
        assert_eq!(run(repo, &["rev-parse", "origin/main"]), *head, "{:?}", cas_store::delivery_reasons_for_task(&root, ID));
        let rejected = built.iter().filter(|sha| mixed && landed(repo, &parked[1].sha, sha)).count();
        eprintln!("mixed={mixed} first merge {:?}, publications={} rejected={rejected}", start.elapsed(), built.len());
        assert_eq!(rejected, 0);
        assert!(landed(repo, &good.sha, head));
        if mixed {
            let peer = &mut parked[1];
            let old = latest(&peer.task);
            let mut task = tasks.get(&peer.task).unwrap();
            // Even if a rejected tip is still parked, the daemon must not
            // publish it or start a replacement review on its own.
            task.status = TaskStatus::AwaitingMerge;
            tasks.update(&task).unwrap();
            let stage = |peer: &Parked| stage_parked(&root, repo, "main", std::slice::from_ref(peer)).unwrap();
            stage(peer);
            assert_eq!(publications(), built);
            assert_eq!(latest(&peer.task).id, old.id);
            peer.sha = commit_file(&lane, "peer.rs", "fn fixed() {}\n", "repair peer");
            run(&lane, &["push", "-q", "origin", &peer.branch]);
            task.deliverables.factory_branch_anchor = Some(peer.sha.clone());
            tasks.update(&task).unwrap();
            stage(peer);
            core.prepare_premerge_verification(&task, repo, &peer.branch, "main").unwrap_err();
            let fresh = latest(&peer.task);
            assert_ne!(fresh.id, old.id);
            stage(peer);
            assert_eq!(publications(), built);
            record_approval(&root, &fresh, &fresh.owner_agent_id);
            let mut stale = task.clone();
            stale.title.push_str(" with changed scope");
            tasks.update(&stale).unwrap();
            stage(peer);
            assert_eq!(publications(), built, "the approved verdict no longer covers the review context");
            tasks.update(&task).unwrap();
            stage(peer);
            let repaired = publications();
            assert_eq!(repaired.len(), 2);
            assert_eq!(run(repo, &["rev-parse", &format!("{}^2", repaired[1])]), peer.sha);
            eprintln!("fresh review {} -> {}, corrected candidate {}", old.id, fresh.id, repaired[1]);
        }
    }
}

/// Returning a docs-only delivery retires its exemption, even on the same lane.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_code_cannot_inherit_docs_review_cas_1cd6() {
    use rmcp::handler::server::wrapper::Parameters;

    let mut env = TestEnvGuard::temp_home();
    let (f, core) = landing_fixture(&mut env);
    let (repo, root) = (f.dir.path(), f.cas_dir());
    let lane = &f.worker_path;
    run(lane, &["revert", "--no-commit", "HEAD"]);
    let docs = commit_file(lane, "docs/guide.md", "Guide\n", "docs(cas-br01): document gear");
    run(lane, &["push", "-q", "origin", LANE]);
    env.set("CAS_AGENT_ROLE", "worker");
    let parked = call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear guide"})).await;
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{parked}");
    env.set("CAS_AGENT_ROLE", "supervisor");
    assert!(core.prepare_premerge_verification(&f.task(), repo, LANE, "main").unwrap().is_none());
    let returned = call(&f.supervisor, serde_json::json!({"action":"request_changes","id":ID,"reason":"also turn the gear"})).await;
    assert_eq!(f.task().status, TaskStatus::Open, "{returned}");
    let agents = core.open_agent_store().unwrap();
    let mut worker = agents.get("br-worker-session").unwrap();
    worker.metadata.insert("clone_path".into(), lane.display().to_string());
    agents.update(&worker).unwrap();
    env.set("CAS_AGENT_ROLE", "worker");
    f.worker.coordination(Parameters(serde_json::from_value(serde_json::json!({
        "action":"inbox_poll",
    })).unwrap())).await.unwrap();
    let started = call(&f.worker, serde_json::json!({"action":"start","id":ID})).await;
    let task = f.task();
    assert_eq!(task.status, TaskStatus::InProgress, "{started}");
    assert_eq!(task.deliverables.historical_factory_branch_anchors.last(), Some(&docs));
    assert!(task.deliverables.factory_branch_anchor.is_none());
    let code = commit_file(lane, "crates/widget/src/gear.rs", "pub fn turn() { let _ = 2; }\n", "fix(cas-br01): turn gear");
    run(lane, &["push", "-q", "origin", LANE]);
    env.set("CAS_AGENT_ROLE", "supervisor");
    assert!(cas_store::get_latest_verification_dispatch(&root, ID).unwrap().is_none());
    let held = core.worktree_merge(LANE, false, Some(ID), true, Some(false), false, None).await.unwrap_err();
    let pushes = f._origin.path().join("publications");
    assert!(!pushes.exists(), "{held}");
    assert_eq!(held.data.as_ref().unwrap()["reason"], "delivery_not_parked");
    eprintln!("docs={docs} resumed={code} candidates=0 hold={held}");

    // Even a live docs anchor cannot cover a moved source or a target
    // against which the docs commit also reverts the gear change.
    let mut snapshot = task;
    snapshot.deliverables.factory_branch_anchor = Some(docs.clone());
    let gear = run(repo, &["rev-parse", &format!("{docs}^")]);
    for (source, target) in [(LANE, "main"), (docs.as_str(), gear.as_str())] {
        let held = core.prepare_premerge_verification(&snapshot, repo, source, target).unwrap_err();
        assert_eq!(held.data.as_ref().unwrap()["reason"], "delivery_not_parked");
    }

    env.set("CAS_AGENT_ROLE", "worker");
    crate::factory_worker_check::record_passing_test_for_tests(&root, lane, &code, "widget", "test(gear)");
    let parked = call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{parked}");
    env.set("CAS_AGENT_ROLE", "supervisor");
    stage_parked(&root, repo, "main", &[Parked { task: ID.into(), branch: LANE.into(), sha: code }]).unwrap();
    let held = core.worktree_merge(LANE, false, Some(ID), true, Some(false), false, None).await.unwrap_err();
    let dispatch = cas_store::get_latest_verification_dispatch(&root, ID).unwrap().unwrap();
    assert_eq!(held.data.as_ref().unwrap()["dispatch_id"], dispatch.id, "{held}");
    assert!(!pushes.exists(), "{held}");
}

/// cas-7c9e (cas-41d9): a stylesheet that reached the lane by merging main made
/// a backend delivery owe screenshots. Only what the task changed counts,
/// including a merge conflict its worker resolved and an earlier branch of the
/// task merged into a replacement lane (cas-a348).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_merged_in_from_main_are_not_the_deliverys_own_cas_7c9e() {
    for (case, rendered) in [
        ("backend", false), ("own_style", true), ("resolved", true), ("adopted", true),
        ("adopted_synced", true), ("adopted_backend", false),
    ] {
        let mut env = TestEnvGuard::temp_home();
        let (f, core) = landing_fixture(&mut env);
        let (repo, root, lane) = (f.dir.path(), f.cas_dir(), &f.worker_path);
        let config = fs::read_to_string(root.join("config.toml")).unwrap();
        fs::write(root.join("config.toml"), format!("{config}[qa]\nmode='batch'\nvisual_gate='delivery'\n")).unwrap();
        let mut task = f.task();
        let start = run(repo, &["merge-base", "main", LANE]);
        task.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
            work_target: task.deliverables.work_target.clone().unwrap(), branch: LANE.into(),
            assignee: task.assignee.clone().unwrap(), base_sha: start.clone(),
        });
        core.open_task_store().unwrap().update(&task).unwrap();
        let restyle = |style: &str| {
            let sha = commit_file(repo, "site/app.css", style, "restyle");
            run(repo, &["push", "-q", "origin", "main"]);
            sha
        };
        let mut merged = restyle("body {color: red;}\n");
        run(lane, &["merge", "-q", "--no-edit", "main"]);
        match case {
            "own_style" => { commit_file(lane, "site/own.css", "p { margin: 0; }\n", "style(cas-br01): own page"); }
            "resolved" => {
                // Formatting alone is no visual change, so only the resolution makes this file the delivery's.
                commit_file(lane, "site/app.css", "body { color: red; }\n", "style(cas-br01): format");
                merged = restyle("body {color: blue;}\n");
                assert!(!crate::bounded_process::Command::new("git").args(["merge", "-q", "main"])
                    .current_dir(lane).output().unwrap().status.success(), "the merge must conflict");
                commit_file(lane, "site/app.css", "body { color: green; }\n", "Merge main");
            }
            "adopted" | "adopted_synced" | "adopted_backend" => {
                run(lane, &["checkout", "-q", "-b", "factory/replaced", "main"]);
                let own = if case == "adopted_backend" { "crates/widget/src/own.rs" } else { "site/own.css" };
                commit_file(lane, own, "// own\n", "fix(cas-br01): own file");
                if case != "adopted" {
                    merged = restyle("body {color: blue;}\n");
                    run(lane, &["merge", "-q", "--no-edit", "main"]);
                }
                run(lane, &["checkout", "-q", LANE]);
                run(lane, &["merge", "-q", "--no-ff", "--no-edit", "factory/replaced"]);
                commit_file(lane, "crates/widget/src/gear.rs", "pub fn turn() { let _ = 2; }\n", "fix(cas-br01): turn on");
            }
            _ => {}
        }
        run(lane, &["push", "-q", "origin", LANE]);
        let head = run(lane, &["rev-parse", "HEAD"]);
        env.set("CAS_AGENT_ROLE", "worker");
        crate::factory_worker_check::record_passing_test_for_tests(&root, lane, &head, "widget", "test(gear)");
        let parked = call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{case}: {parked}");
        env.set("CAS_AGENT_ROLE", "supervisor");
        core.prepare_premerge_verification(&f.task(), repo, LANE, "main").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, ID).unwrap().unwrap();
        let inputs = |prompt: String| prompt.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|value| value.get("qa").is_some()).unwrap();
        let input = inputs(automatic::prompt(&core, &f.task(), &dispatch).unwrap());
        assert_eq!(input["qa"]["rendered_surface"], rendered, "{case}");
        assert_eq!(input["review"]["base"], merged, "{case}");

        // A review after the landing measures the same delivery. The backend lane's tip is its
        // own merge of main; landed by fast-forward, only the start still bounds it.
        let (landing, base) = if case == "backend" { ("--ff-only", &start) } else { ("--no-ff", &merged) };
        run(repo, &["merge", "-q", landing, "--no-edit", LANE]);
        run(repo, &["push", "-q", "origin", "main"]);
        let landed = inputs(automatic::independent_prompt(&core, &f.task()).unwrap());
        assert_eq!(landed["review"]["base"], *base, "{case}");
        assert_eq!(crate::qa_batch::production::is_rendered_delivery(&root, repo, &f.task(), "main"), rendered,
            "{case}: the release walk reads the landed delivery's files");
    }
}
