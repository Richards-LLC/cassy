use super::*;
use crate::mcp::test_fixtures::premerge_verification::run;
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
  'run view') printf 'Validation\tTests\ttest turns_gear ... FAILED\n'; exit 0 ;;
  'api graphql') echo '{"data":{"repository":{"mergeQueue":null}}}'; exit 0 ;;
esac
case "$4" in
  */commits/*/check-runs)
    head=${4%/check-runs}
    if test -f "$CAS_ROOT/${head##*/}.red"; then
      echo '{"check_runs":[{"name":"Archive","status":"completed","conclusion":"success"},{"name":"Validation","status":"completed","conclusion":"failure","html_url":"https://github.com/org/landing/actions/runs/7/job/9"}]}'
    elif test -f "$CAS_ROOT/${head##*/}.green"; then
      echo '{"check_runs":[{"name":"Archive","status":"completed","conclusion":"success"},{"name":"Validation","status":"completed","conclusion":"success"}]}'
    else
      echo '{"check_runs":[{"name":"Archive","status":"completed","conclusion":"success"},{"name":"Validation","status":"in_progress"}]}'
    fi ;;
  */candidate.yml/runs*)
    head=${4#*head_sha=}; head=${head%%&*}
    repo='{"full_name":"org/landing"}'
    echo '{"total_count":1,"workflow_runs":[{"id":7,"path":".github/workflows/candidate.yml","event":"push","status":"in_progress","conclusion":null,"head_sha":"'$head'","head_branch":"'${4#*branch=}'","repository":'$repo',"head_repository":'$repo'}]}' ;;
  */runs/7/cancel) echo cancelled >> "$CAS_ROOT/cancelled" ;;
  *) exit 1 ;;
esac
"#);
    env.set(crate::github_issue_attach::GH_BIN_ENV, gh);
    crate::test_paths::warm_stub(&f._origin.path().join("hooks/post-receive"), r#"#!/bin/sh
while read old new ref; do
  case "$ref" in
    refs/heads/factory/candidate/*) test "$new" != 0000000000000000000000000000000000000000 && echo "$new" >> publications ;;
    refs/heads/main) test -f rebuilds && cp rebuilds rebuilds-at-landing; while test -f hold-closeout; do sleep 0.1; done ;;
  esac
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
        stage_parked(&root, repo, "main", &parked, &[]).unwrap();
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
            stage_parked(&root, repo, "main", &parked[..1], &[]).unwrap();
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
            let stage = |peer: &Parked| stage_parked(&root, repo, "main", std::slice::from_ref(peer), &[]).unwrap();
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
            stage(peer);
            assert_eq!(publications(), built, "nobody asked to merge the peer");
            arm_merge(&core, repo, &peer.task, &peer.branch);
            let mut stale = task.clone();
            stale.title.push_str(" with changed scope");
            tasks.update(&stale).unwrap();
            stage(peer);
            assert_eq!(publications(), built, "the approved verdict no longer covers the review context");
            stale.title = task.title.clone();
            tasks.update(&stale).unwrap();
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
    stage_parked(&root, repo, "main", &[Parked { task: ID.into(), branch: LANE.into(), sha: code }], &[]).unwrap();
    let held = core.worktree_merge(LANE, false, Some(ID), true, Some(false), false, None).await.unwrap_err();
    let dispatch = cas_store::get_latest_verification_dispatch(&root, ID).unwrap().unwrap();
    assert_eq!(held.data.as_ref().unwrap()["dispatch_id"], dispatch.id, "{held}");
    assert!(!pushes.exists(), "{held}");
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_waits_for_the_changed_crates_tests_cas_311ba680() {
    const WIDGET: &str = "test(gear::) | test(inverse::) | test(other_target::)";
    for case in ["carried", "narrowed", "ruled", "no_rust"] {
        let mut env = TestEnvGuard::temp_home();
        let (f, core) = landing_fixture(&mut env);
        let (repo, root, lane) = (f.dir.path(), f.cas_dir(), &f.worker_path);
        for (name, script) in [
            ("ci-test-impact.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/ci-test-impact.py"))),
            ("ci_download.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/ci_download.py"))),
            ("ci_rust_inputs.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/ci_rust_inputs.py"))),
            ("rust_test_source.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/rust_test_source.py"))),
        ] {
            commit_file(repo, &format!("scripts/{name}"), script, "lane script");
        }
        if case == "carried" {
            commit_file(repo, "crates/widget/Cargo.toml", "[package]\nname='widget'\n[features]\nextra=[]\nforeign=[]\n", "optional tests");
            let lib = fs::read_to_string(repo.join("crates/widget/src/lib.rs")).unwrap();
            commit_file(repo, "crates/widget/src/lib.rs", &format!(r#"{lib}
#[cfg(feature = "foreign")] mod other_target {{ #[test] fn unavailable() {{}} }}
#[cfg(not(feature = "foreign"))] mod inverse {{ #[test] fn native() {{}} }}
"#), "conditional tests");
            commit_file(repo, "cas-cli/Cargo.toml", "[package]\nname='cas'\n[features]\ndefault=['dep:widget']\n[dependencies]\nwidget={path='../crates/widget',optional=true,features=['extra']}\n", "feature consumer");
            commit_file(repo, "Cargo.toml", "[workspace]\nresolver='2'\nmembers=['crates/widget','cas-cli','runtime']\n", "members");
            commit_file(repo, "scripts/check-test-shape.py", include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/check-test-shape.py")), "shape");
            commit_file(repo, "runtime/Cargo.toml", "[package]\nname='cas-runtime'\n[features]\nextra=[]\n[target.'cfg(windows)'.dependencies]\nwidget={path='../crates/widget',features=['foreign']}\n", "runtime");
            commit_file(repo, "runtime/src/lib.rs", r#"
#[cfg(feature = "extra")] mod gated;
mod config { mod mod_tests { #[test] fn serialized_factory_fields_have_registry_entries_cas_f7b9() {} } }
"#, "config guard");
            commit_file(repo, "cas-cli/src/lib.rs", r#"
mod cli { mod tests { #[test] fn help() {} } }
mod test_support { #[test] fn lib_test_process_env_mutation_is_isolated() {} }
mod gates { mod registry_tests {
    #[test] fn delivery_touches_audited_site() {
        std::fs::write(std::env::var("CAS_GATE_AUDIT_SELECT_OUT").unwrap(), "1").unwrap();
    }
    #[test] fn additional_audit() {
        let path = std::path::PathBuf::from(std::env::var("CAS_TEST_WORKSPACE_ROOT").unwrap()).join("target/additional-audit");
        std::fs::write(path, "passed").unwrap();
    }
    #[test] fn every_registered_refusal_site_emits_its_code() {
        std::fs::write(std::env::var("CAS_GATE_AUDIT_COMPLETE").unwrap(),
            std::env::var("CAS_TEST_WORKSPACE_ROOT").unwrap()).unwrap();
    }
} }
"#, "workspace guards");
        } else {
            commit_file(repo, "Cargo.toml", "[workspace]\nmembers = [\"crates/widget\"]\n", "members");
        }
        run(repo, &["push", "-q", "origin", "main"]);
        run(lane, &["merge", "-q", "--no-edit", "main"]);
        if case == "carried" {
            let manifest = fs::read_to_string(lane.join("crates/widget/Cargo.toml")).unwrap();
            commit_file(lane, "crates/widget/Cargo.toml", &format!("{manifest}# test every module\n"), "whole widget");
            commit_file(lane, "runtime/src/gated.rs", "#[test] fn unavailable() {}\n", "edit an inactive runtime module");
        }
        let tested = if case == "no_rust" {
            run(lane, &["checkout", "-q", "main", "--", "crates"]);
            commit_file(lane, "tools/turn.py", "print('turn')\n", "feat(cas-br01): turn tool")
        } else {
            let test = match case {
                "narrowed" => "#[test] fn spins() {}\n#[rstest] #[case(1)] fn turns(#[case] _n: u8) {}",
                "carried" => "#[test] fn turns() {}\n#[cfg(feature = \"extra\")] #[test] fn shifts() {}",
                _ => "#[test] fn turns() {}",
            };
            commit_file(lane, "crates/widget/src/gear.rs", &format!("pub fn turn() {{}}\n{test}\n"), "fix(cas-br01): turn gear")
        };
        // Run the feature consumer and widget together before main moves.
        // Keep the original log and receipt for the positive carry case.
        let grouped = if case == "carried" {
            use crate::factory_worker_check::{execute_at, targeted_test, test_receipt_path};
            env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
            env.set("CAS_FACTORY_BUILD_GUARD", "off");
            env.set("NEXTEST_PROFILE", "default");
            fs::create_dir_all(lane.join("target")).unwrap();
            let emission = ["nextest", "run", "-p", "cas", "--lib", "-E",
                "test(=gates::registry_tests::every_registered_refusal_site_emits_its_code)"].map(str::to_owned);
            execute_at(&root, &emission, lane, std::path::Path::new("cargo")).unwrap();
            assert_eq!(fs::read_to_string(lane.join("target/additional-audit")).unwrap(), "passed");
            let args = ["nextest", "run", "-p", "cas", "--lib", "-E", "test(cli::tests::) | test(gates::registry_tests::)",
                "--and", "nextest", "run", "-p", "widget", "--lib", "-E", WIDGET,
                "--and", "nextest", "run", "-p", "cas-runtime", "--lib", "-E", "test(gated::)"].map(str::to_owned);
            execute_at(&root, &args, lane, std::path::Path::new("cargo")).unwrap();
            let path = test_receipt_path(&root, &lane.canonicalize().unwrap(), &tested, &targeted_test(&args[8..15]).unwrap());
            let original = fs::read(&path).unwrap();
            let receipt: serde_json::Value = serde_json::from_slice(&original).unwrap();
            let log = fs::read_to_string(receipt["test"]["selected_log"].as_str().unwrap()).unwrap();
            assert!(log.contains("gear::shifts") && log.contains("inverse::native") && !log.contains("other_target::"), "{log}");
            fs::remove_file(&path).unwrap();
            Some((path, original))
        } else { None };
        // Main gives the changed crate a test module the worker never saw.
        commit_file(repo, "crates/widget/src/cog.rs", "#[test] fn meshes() {}\n", "cog");
        let library = fs::read_to_string(repo.join("crates/widget/src/lib.rs")).unwrap();
        commit_file(repo, "crates/widget/src/lib.rs", &format!("{library}mod cog;\n"), "cog module");
        run(repo, &["push", "-q", "origin", "main"]);
        run(lane, &["merge", "-q", "--no-edit", "main"]);
        run(lane, &["push", "-q", "origin", LANE]);
        env.set("CAS_AGENT_ROLE", "worker");
        let parked = call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
        assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{case}: {parked}");
        let passed = |package: &str, filter: &str|
            crate::factory_worker_check::record_passing_test_for_tests(&root, lane, &tested, package, filter);
        let waits = |suites: &[&str]| {
            let held = core.prepare_premerge_verification(&f.task(), repo, LANE, "main").unwrap_err();
            let data = held.data.as_ref().unwrap();
            assert_eq!((&data["reason"], &data["suites"]), (&"tests_not_run".into(), &serde_json::json!(suites)), "{case}: {held}");
            assert!(cas_store::get_latest_verification_dispatch(&root, ID).unwrap().is_none(), "{case}");
        };
        let note = serde_json::json!({"action":"notes","id":ID,"note_type":"decision","notes":"tests not run: widget: needs a GPU"});
        if case == "ruled" {
            call(&f.worker, note.clone()).await;
        }
        env.set("CAS_AGENT_ROLE", "supervisor");
        if case != "no_rust" {
            if grouped.is_none() { waits(&["cas --lib", "widget --lib"]); }
            // One named test in the crate is not the crate's suite.
            passed("widget", "test(gear::other)");
            if grouped.is_none() {
                passed("cas", "test(gates::registry_tests::)");
            }
            let tip = run(lane, &["rev-parse", "HEAD"]);
            for repeat in [false, true, false, true] {
                if !repeat { waits(&["widget --lib"]); }
                env.set("CAS_AGENT_ROLE", "worker");
                f.worker.message_send(serde_json::from_value(serde_json::json!({
                    "action":"message", "target":"supervisor", "kind":"ready", "task_id":ID,
                    "summary":"suites pass", "message":format!("tip: {tip}\nneed: retry the merge"),
                })).unwrap()).await.unwrap();
                env.set("CAS_AGENT_ROLE", "supervisor");
                let kind: String = rusqlite::Connection::open(root.join("cas.db")).unwrap()
                    .query_row("SELECT kind FROM prompt_queue ORDER BY id DESC LIMIT 1", [], |row| row.get(0)).unwrap();
                assert_eq!(kind == "state:merge_ready_duplicate", repeat, "{case}: {kind}");
                assert!(repeat || kind.starts_with("merge_ready:"), "{case}: {kind}");
            }
        }
        match case {
            "carried" => {
                passed("widget", WIDGET);
                // Standalone widget omits the extra tests enabled by cas.
                waits(&["widget --lib"]);
                let (path, original) = grouped.unwrap();
                let mut receipt: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                let log = std::path::PathBuf::from(receipt["test"]["selected_log"].as_str().unwrap());
                let standalone = fs::read_to_string(&log).unwrap();
                fs::write(&log, format!("{standalone}worker-build {tested} cas,cas-runtime,widget {WIDGET}\n")).unwrap();
                receipt["test"]["batch_packages"] = serde_json::json!(["cas", "cas-runtime", "widget"]);
                fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
                waits(&["widget --lib"]);
                assert!(!crate::factory_worker_check::PassingTests::new(&root, lane, &tested).portable()
                    .iter().any(|r| r.package == "widget" && r.filter == WIDGET));
                fs::write(path, original).unwrap();
            }
            "ruled" => drop(call(&f.supervisor, note).await),
            "narrowed" => {
                env.set("CAS_FACTORY_DISABLE_TARGET_SEED", "1");
                env.set("CAS_FACTORY_BUILD_GUARD", "off");
                let config = fs::read_to_string(root.join("config.toml")).unwrap();
                fs::write(root.join("config.toml"), format!("{config}[factory]\nepic_base_branch='main'\n")).unwrap();
                let (cargo, fault, log) = (root.join("cargo"), root.join("fault"), root.join("record.log"));
                let gear = "        PASS [ 0.01s] (1/1) widget gear::turns::case_1";
                let summary = "     Summary [ 0.01s] 1 test run: 1 passed, 0 skipped";
                cas_workflow::test_fixtures::factory_worker_check::fake_nextest(&cargo, &[
                    ("widget", "gear::turns::case_1"), ("widget", "gear::spins"), ("widget", "cog::meshes")
                ], &format!(r#"
[ "$1" = locate-project ] && {{ echo '{}/Cargo.toml'; exit 0; }}
cog='        PASS [ 0.01s] (1/1) widget cog::meshes'
case "$*" in
  *=gear::turns*) echo '     Summary [ 0.01s] 0 tests run: 0 passed, 1 skipped'; exit 0 ;;
esac
case "$(cat '{}' 2>/dev/null)" in
  fail) printf '%s\n' '        FAIL [ 0.01s] (1/1) widget gear::turns::case_1' '     Summary [ 0.01s] 1 test run: 0 passed, 1 failed, 0 skipped'; exit 100 ;;
  hide) printf '%s\n' "$cog" '{summary}'; exit 0 ;;
esac
case "$*" in
  *"gear::turns)"*) printf '%s\n' '{gear}' '{summary}' ;;
  *) printf '%s\n' "$cog" '        PASS [ 0.01s] (2/3) widget gear::spins' '{gear}' '     Summary [ 0.01s] 3 tests run: 3 passed, 0 skipped' ;;
esac
"#, lane.display(), fault.display()));
                let args = |filter: &str| ["nextest", "run", "-p", "widget", "--lib", "-E", filter].map(str::to_owned);
                let check = |filter: &str| crate::factory_worker_check::execute_at(&root, &args(filter), lane, &cargo);
                let head = run(lane, &["rev-parse", "HEAD"]);
                let (suite, narrow, exact) = ("test(cog::) | test(gear::)", "test(gear::turns)", "test(=gear::turns)");
                let record = |filter: &str, lines: &str, exit_code: i32| {
                    fs::write(&log, lines).unwrap();
                    crate::factory_worker_check::record_supervisor_test(&core, ID, &serde_json::json!({
                        "head": head, "repo": lane, "log_path": log, "exit_code": exit_code, "cargo_args": args(filter),
                    }).to_string())
                };
                let passing = format!("{gear}\n{summary}\n");
                for lost in ["narrow fails", "crate retry fails", "crate retry hides it", "record fails", "record shows no test"] {
                    check(suite).unwrap();
                    let mut task = f.task();
                    task.deliverables.test_receipts = crate::factory_worker_check::PassingTests::new(&root, lane, &head).portable();
                    assert!(task.deliverables.test_receipts.iter().any(|row| row.filter == suite));
                    core.open_task_store().unwrap().update(&task).unwrap();
                    fs::write(&fault, if lost == "crate retry hides it" { "hide" } else { "fail" }).unwrap();
                    match lost {
                        "narrow fails" => drop(check(narrow).unwrap_err()),
                        "crate retry fails" => drop(check(exact).unwrap_err()),
                        "crate retry hides it" => drop(check(exact).unwrap_err()),
                        "record fails" => drop(record(narrow, &passing, 100).unwrap_err()),
                        _ => drop(record(narrow, &format!("{summary}\n"), 0).unwrap_err()),
                    }
                    fs::remove_file(&fault).unwrap();
                    eprintln!("withdrawn when {lost}");
                    waits(&["widget --lib"]);
                }
                let partial = "PASS [ 0.01s] widget cog::meshes\nPASS [ 0.01s] widget gear::spins\nSummary [ 0.01s] 2 tests run: 2 passed, 0 skipped\n";
                record(suite, partial, 0).unwrap_err();
                waits(&["widget --lib"]);
                check(suite).unwrap();
                // A pass writes its own receipt and changes no other.
                let others = || {
                    let mut filters: Vec<String> = crate::factory_worker_check::PassingTests::new(&root, lane, &head)
                        .filters()
                        .into_iter()
                        .map(|(_, _, filter)| filter)
                        .collect();
                    filters.retain(|filter| filter != narrow && filter != exact);
                    filters
                };
                let before = others();
                assert!(before.contains(&suite.to_owned()), "{before:?}");
                check(narrow).unwrap();
                assert_eq!(others(), before, "narrow pass");
                check(exact).unwrap();
                assert_eq!(others(), before, "crate retry pass");
                let ran = crate::factory_worker_check::Selection::parse(&args(narrow)).unwrap();
                let path = crate::factory_worker_check::selection_receipt_path(&root, lane, &head, &ran);
                let receipt: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                crate::factory_worker_check::record_supervisor_test(&core, ID, &serde_json::json!({
                    "head": head, "repo": lane, "log_path": receipt["test"]["selected_log"], "exit_code": 0, "cargo_args": args(narrow),
                }).to_string()).unwrap();
                assert_eq!(others(), before, "recorded pass");
            }
            _ => {}
        }
        let held = core.prepare_premerge_verification(&f.task(), repo, LANE, "main").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, ID).unwrap()
            .unwrap_or_else(|| panic!("{case}: {held}"));
        let tests = automatic::prompt(&core, &f.task(), &dispatch).unwrap().lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|value| value.get("tests").cloned()).unwrap();
        match case {
            "carried" => assert!(tests["passed"].to_string().contains(&format!("{tested} widget --lib {WIDGET} 3")), "{tests}"),
            "narrowed" => assert!(tests["passed"].to_string().contains("widget --lib test(cog::) | test(gear::) 3"), "{tests}"),
            "ruled" => assert!(tests["not_run"].to_string().contains("widget --lib: needs a GPU"), "{tests}"),
            _ => assert!(tests.is_null(), "{tests}"),
        }
    }
}

/// A pushed peer delivery `id`, parked on `factory/{name}`.
fn park_peer(f: &Fixture, core: &CasCore, id: &str, name: &str) {
    let (repo, root) = (f.dir.path(), f.cas_dir());
    let (branch, lane) = (format!("factory/{name}"), root.join("worktrees").join(name));
    run(repo, &["worktree", "add", "-q", "-b", &branch, lane.to_str().unwrap(), "main"]);
    core.open_worktree_store().unwrap().add(&Worktree::new(branch.clone(), branch.clone(), "main".into(), lane.clone())).unwrap();
    let sha = commit_file(&lane, &format!("{name}.rs"), "fn peer() {}\n", &format!("feat({id}): {name}"));
    run(&lane, &["push", "-q", "origin", &branch]);
    let mut task = Task::new(id.into(), name.into());
    task.status = TaskStatus::AwaitingMerge;
    task.deliverables.work_target = f.task().deliverables.work_target;
    task.deliverables.factory_branch_anchor = Some(sha);
    task.deliverables.parked_branch = Some(branch);
    core.open_task_store().unwrap().add(&task).unwrap();
}

/// The supervisor asked to merge `id`; its armed request waits for CI.
fn arm_merge(core: &CasCore, repo: &std::path::Path, id: &str, branch: &str) {
    let task = core.open_task_store().unwrap().get(id).unwrap();
    let (branch, sha) = (branch.to_string(), task.deliverables.factory_branch_anchor.unwrap());
    crate::factory_ci_retry::arm(&core.cas_root, &crate::factory_ci_retry::Retry {
        task: id.into(), worktree: branch.clone(), branch, sha: sha.clone(), ci_sha: sha, target: "main".into(),
        repo: repo.to_path_buf(), supervisor: "br-supervisor-session".into(), session: SESSION.into(),
        force: false, allow_trunk: false, cleanup: Some(false), armed_at: Some(chrono::Utc::now()), delivery: None,
        ci_rerun: Vec::new(), fast_lane: false, gate_hold: None, unparked: None,
    }).unwrap();
}

/// Replays the gaps of Dec 21, 2026 with the daemon's own passes: approved
/// deliveries wait while a run ends returned, red and green. One staging pass
/// publishes the next candidate each time, also while a landing's closeout is
/// still at work. The red delivery ends the same way whether the closeouts
/// pass visits it before or after main moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_pass_after_a_finished_run_publishes_the_next_candidate_cas_01b4() {
    use cas_factory_runtime::factory::daemon::runtime::merge_line::MergeLine;

    for visited_before_main_moves in [true, false] {
        let mut env = TestEnvGuard::temp_home();
        let (f, core) = landing_fixture(&mut env);
        let (repo, root) = (f.dir.path(), f.cas_dir());
        let tasks = core.open_task_store().unwrap();
        env.set("CAS_AGENT_ROLE", "worker");
        let lane_sha = run(repo, &["rev-parse", LANE]);
        crate::factory_worker_check::record_passing_test_for_tests(&root, &f.worker_path, &lane_sha, "widget", "test(gear)");
        call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
        env.set("CAS_AGENT_ROLE", "supervisor");
        let peers = [("cas-br02", "red"), ("cas-br03", "green"), ("cas-br04", "last")];
        for (id, name) in peers {
            park_peer(&f, &core, id, name);
        }
        let approve = |id: &str| {
            let task = tasks.get(id).unwrap();
            core.prepare_premerge_verification(&task, repo, task.deliverables.parked_branch.as_deref().unwrap(), "main").unwrap_err();
            let dispatch = cas_store::get_latest_verification_dispatch(&root, id).unwrap().unwrap();
            record_approval(&root, &dispatch, &dispatch.owner_agent_id);
        };
        let pushes = f._origin.path().join("publications");
        let publications = || fs::read_to_string(&pushes).unwrap_or_default().lines().map(str::to_owned).collect::<Vec<_>>();
        let main = || run(repo, &["ls-remote", "origin", "refs/heads/main"]).split_whitespace().next().unwrap().to_string();
        let armed = |id: &str| crate::factory_ci_retry::is_armed(&root, id);
        // The members of the candidate one staging pass published as number `count`.
        let next = async |line: &mut MergeLine, count: usize| {
            line.stage(&root, SESSION);
            line.staged().await;
            let built = publications();
            assert_eq!(built.len(), count, "one staging pass publishes candidate {count}");
            let head = built[count - 1].clone();
            let log = run(repo, &["log", "--format=%s", &format!("origin/main..{head}")]);
            let members = [ID].into_iter().chain(peers.map(|(id, _)| id))
                .filter(|id| log.contains(&format!("({id})"))).collect::<Vec<_>>();
            (head, members)
        };
        let mut line = MergeLine::default();

        approve(ID);
        approve("cas-br02");
        arm_merge(&core, repo, ID, LANE);
        arm_merge(&core, repo, "cas-br02", "factory/red");
        let (_, batch) = next(&mut line, 1).await;
        assert_eq!(batch, [ID, "cas-br02"]);
        core.worktree_merge("factory/green", false, Some("cas-br03"), false, Some(false), false, None).await.unwrap_err();
        let review = cas_store::get_latest_verification_dispatch(&root, "cas-br03").unwrap().unwrap();
        assert!(record_queued_merge(&root, &review.id));
        record_approval(&root, &review, &review.owner_agent_id);
        core.continue_premerge_after_verdict(&review, VerificationStatus::Approved).await.unwrap();

        let returned = call(&f.supervisor, serde_json::json!({"action":"request_changes","id":ID,"reason":"turn it back"})).await;
        assert_eq!(f.task().status, TaskStatus::Open, "{returned}");
        assert_eq!(fs::read_to_string(root.join("cancelled")).unwrap(), "cancelled\n", "the call itself cancels the run");
        let (alone, members) = next(&mut line, 2).await;
        assert_eq!(members, ["cas-br02"]);

        fs::write(root.join(format!("{alone}.red")), "").unwrap();
        let (green, members) = next(&mut line, 3).await;
        assert_eq!(members, ["cas-br03"]);
        approve("cas-br04");
        arm_merge(&core, repo, "cas-br04", "factory/last");
        assert!(armed("cas-br02"), "its request ends in the closeouts pass");
        if visited_before_main_moves {
            line.close_out(&root, SESSION);
            line.closed_out().await;
            assert!(!armed("cas-br02"));
        }

        // main has the delivery and its merge call has yet to finish or close it.
        let hold = f._origin.path().join("hold-closeout");
        fs::write(&hold, "").unwrap();
        fs::write(root.join(format!("{green}.green")), "").unwrap();
        line.stage(&root, SESSION);
        line.staged().await;
        line.close_out(&root, SESSION);
        while main() != green {
            assert!(line.closing_out(), "the closeouts pass ended without landing {green}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (_, members) = next(&mut line, 4).await;
        assert!(line.closing_out() && armed("cas-br03"), "the closeout is still running");
        assert_eq!(tasks.get("cas-br03").unwrap().status, TaskStatus::AwaitingMerge);
        assert_eq!(armed("cas-br02"), !visited_before_main_moves);
        assert_eq!(members, ["cas-br04"], "neither the landed delivery nor the red one is proven again");
        fs::remove_file(&hold).unwrap();
        line.closed_out().await;

        // A restarted daemon builds nothing twice and loses nothing.
        line = MergeLine::default();
        for _ in 0..2 {
            line.stage(&root, SESSION);
            line.staged().await;
            line.close_out(&root, SESSION);
            line.closed_out().await;
        }
        assert_eq!(publications().len(), 4);
        assert_eq!(main(), green);
        assert_eq!(tasks.get("cas-br03").unwrap().deliverables.green_merge_commit, Some(green));
        assert_eq!([ID, "cas-br02", "cas-br03", "cas-br04"].map(armed), [false, false, false, true]);
        let told = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(50).unwrap().into_iter()
            .filter(|row| row.source.starts_with("lifecycle-wake:merge-ci-retry:cas-br02:") || row.source.starts_with("lifecycle-wake:ci-red-run:"))
            .map(|row| row.prompt).collect::<Vec<_>>();
        assert!(told.len() == 1 && told[0].contains("turns_gear"), "{told:?}");
    }
}

/// Replays 1:24 AM on Dec 22, 2026: a run passed for deliveries approved on an
/// older main, whose merges take long to regenerate, while another waited. Ten
/// minutes later main had not moved, because each landing check regenerated
/// the same merge again. One closeouts pass now signs in all three members
/// and lands them, before it regenerates anything for the one that waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_passed_run_lands_before_other_merge_work_cas_01b4() {
    use cas_factory_runtime::factory::daemon::runtime::merge_line::MergeLine;

    let mut env = TestEnvGuard::temp_home();
    let (f, core) = landing_fixture(&mut env);
    let (repo, root) = (f.dir.path(), f.cas_dir());
    let tasks = core.open_task_store().unwrap();
    let rebuilds = f._origin.path().join("rebuilds");
    commit_file(repo, crate::worktree::git::REGENERATE_ARTIFACTS_SCRIPT, &format!(
        "set -e\necho \"$(git rev-parse $2^1) $(git rev-parse $2^2)\" >> {}\nmkdir -p cas-cli/src/builtins\n\
         git ls-files '*.rs' > cas-cli/src/builtins/reference-history.json\ngit add cas-cli\n\
         git diff --cached --quiet || git commit -qm regenerate\n", rebuilds.display()), "generator");
    run(repo, &["push", "-q", "origin", "main"]);
    env.set("CAS_AGENT_ROLE", "worker");
    let lane_sha = run(repo, &["rev-parse", LANE]);
    crate::factory_worker_check::record_passing_test_for_tests(&root, &f.worker_path, &lane_sha, "widget", "test(gear)");
    call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
    env.set("CAS_AGENT_ROLE", "supervisor");
    for (id, name) in [("cas-br02", "second"), ("cas-br03", "waiting"), ("cas-br04", "unasked"), ("cas-br05", "third")] {
        park_peer(&f, &core, id, name);
    }
    // Docs only, so exempt from review, and nobody asked to merge it.
    let docs = root.join("worktrees/unasked");
    run(&docs, &["reset", "-q", "--hard", "HEAD^"]);
    let sha = commit_file(&docs, "docs/unasked.md", "Guide\n", "docs(cas-br04): unasked");
    run(&docs, &["push", "-q", "-f", "origin", "factory/unasked"]);
    let mut task = tasks.get("cas-br04").unwrap();
    task.deliverables.factory_branch_anchor = Some(sha);
    tasks.update(&task).unwrap();
    assert!(core.prepare_premerge_verification(&task, repo, "factory/unasked", "main").unwrap().is_none(), "exempt");
    let members = [(ID, LANE), ("cas-br02", "factory/second"), ("cas-br05", "factory/third")];
    for id in members.map(|(id, _)| id).into_iter().chain(["cas-br03"]) {
        let task = tasks.get(id).unwrap();
        // A generator that takes long moves the preparation to the background.
        while cas_store::get_latest_verification_dispatch(&root, id).unwrap().is_none() {
            core.prepare_premerge_verification(&task, repo, task.deliverables.parked_branch.as_deref().unwrap(), "main").unwrap_err();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
    let approve = |id: &str| {
        let dispatch = cas_store::get_latest_verification_dispatch(&root, id).unwrap().unwrap();
        record_approval(&root, &dispatch, &dispatch.owner_agent_id);
    };
    for (id, branch) in members {
        approve(id);
        arm_merge(&core, repo, id, branch);
    }
    commit_file(repo, "docs/elsewhere.md", "main moved on\n", "docs: elsewhere");
    run(repo, &["push", "-q", "origin", "main"]);

    let mut line = MergeLine::default();
    line.stage(&root, SESSION);
    line.staged().await;
    let head = fs::read_to_string(f._origin.path().join("publications")).unwrap().trim().to_string();
    let merges = run(repo, &["log", "--first-parent", "--format=%s", &format!("origin/main..{head}")]);
    assert!(members.iter().all(|(id, _)| merges.contains(&format!("({id})"))) && merges.lines().count() == 3, "{merges}");
    approve("cas-br03");
    arm_merge(&core, repo, "cas-br03", "factory/waiting");
    fs::write(root.join(format!("{head}.green")), "").unwrap();
    let before = fs::read_to_string(&rebuilds).unwrap();
    line.stage(&root, SESSION);
    line.staged().await;
    assert_eq!(fs::read_to_string(&rebuilds).unwrap(), before, "a proven candidate waits for no other build");
    line.close_out(&root, SESSION);
    line.closed_out().await;
    assert_eq!(run(repo, &["ls-remote", "origin", "refs/heads/main"]).split_whitespace().next(), Some(head.as_str()),
        "one closeouts pass signs in every member and lands the run");
    let landing = fs::read_to_string(f._origin.path().join("rebuilds-at-landing")).unwrap();
    let waiting = tasks.get("cas-br03").unwrap().deliverables.factory_branch_anchor.unwrap();
    assert!(!landing.strip_prefix(&before).unwrap().contains(&waiting), "the waiting delivery's merge came first: {landing}");
    let built = fs::read_to_string(&rebuilds).unwrap();
    let mut pairs = std::collections::BTreeMap::<&str, usize>::new();
    built.lines().for_each(|pair| *pairs.entry(pair).or_default() += 1);
    assert!(pairs.values().all(|runs| *runs == 1), "the same merge was regenerated again: {pairs:#?}");
    let kept = run(repo, &["for-each-ref", "--format=%(refname)", "refs/cas/rebuilt-merges"]);
    assert_eq!(kept.lines().count(), pairs.len(), "each successful rebuild is kept once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stack_lands_from_one_run_cas_cbd8c25d() {
    use cas_factory_runtime::factory::daemon::runtime::merge_line::MergeLine;

    let mut env = TestEnvGuard::temp_home();
    let (f, core) = landing_fixture(&mut env);
    let (repo, root) = (f.dir.path(), f.cas_dir());
    let tasks = core.open_task_store().unwrap();
    let lines = |second: &str, fourth: &str| format!("one\n{second}\nthree\n{fourth}\nfive\n");
    commit_file(repo, "lines.rs", &lines("two", "four"), "lines");
    run(repo, &["push", "-q", "origin", "main"]);
    env.set("CAS_AGENT_ROLE", "worker");
    let lane_sha = run(repo, &["rev-parse", LANE]);
    crate::factory_worker_check::record_passing_test_for_tests(&root, &f.worker_path, &lane_sha, "widget", "test(gear)");
    call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
    env.set("CAS_AGENT_ROLE", "supervisor");
    let deliver = |id: &str, name: &str, base: &str, path: &str, body: &str| {
        park_peer(&f, &core, id, name);
        let lane = root.join("worktrees").join(name);
        run(&lane, &["reset", "-q", "--hard", base]);
        let sha = commit_file(&lane, path, body, &format!("feat({id}): {name}"));
        run(&lane, &["push", "-q", "-f", "origin", &format!("factory/{name}")]);
        let mut task = tasks.get(id).unwrap();
        task.deliverables.factory_branch_anchor = Some(sha);
        tasks.update(&task).unwrap();
    };
    deliver("cas-br03", "between", "main", "lines.rs", &lines("TWO", "four"));
    deliver("cas-br02", "beside", "main", "lines.rs", &lines("two", "FOUR"));
    deliver("cas-br04", "top", LANE, "crates/widget/src/gear.rs", "pub fn turn() { let _ = 2; }\n");
    let all = [(ID, LANE), ("cas-br02", "factory/beside"), ("cas-br03", "factory/between"), ("cas-br04", "factory/top")];
    for (id, branch) in all {
        core.prepare_premerge_verification(&tasks.get(id).unwrap(), repo, branch, "main").unwrap_err();
        let dispatch = cas_store::get_latest_verification_dispatch(&root, id).unwrap().unwrap();
        record_approval(&root, &dispatch, &dispatch.owner_agent_id);
        arm_merge(&core, repo, id, branch);
    }
    commit_file(repo, "docs/elsewhere.md", "main moved on\n", "docs: elsewhere");
    run(repo, &["push", "-q", "origin", "main"]);

    let mut line = MergeLine::default();
    let mut pass = async || {
        line.stage(&root, SESSION);
        line.staged().await;
        line.close_out(&root, SESSION);
        line.closed_out().await;
    };
    let publications = || fs::read_to_string(f._origin.path().join("publications")).unwrap().lines().map(str::to_owned).collect::<Vec<_>>();
    let main = || run(repo, &["ls-remote", "origin", "refs/heads/main"]).split_whitespace().next().unwrap().to_string();
    let members = |head: &str| {
        let log = run(repo, &["log", "--first-parent", "--reverse", "--format=%s", &format!("origin/main..{head}")]);
        log.lines().map(|line| all.iter().find(|(id, _)| line.contains(&format!("({id})"))).unwrap().0).collect::<Vec<_>>()
    };
    pass().await;
    let head = publications()[0].clone();
    let batch = members(&head);
    eprintln!("candidate {head} holds {batch:?}");
    fs::write(root.join(format!("{head}.green")), "").unwrap();
    pass().await;
    assert_eq!(main(), head, "one green run lands {batch:?}");
    assert!(batch.windows(2).any(|pair| pair == [ID, "cas-br04"]) && batch.len() == 3, "{batch:?}");
    pass().await;
    for id in &batch {
        let task = tasks.get(id).unwrap();
        assert_eq!(task.status, TaskStatus::Closed, "{id}: {}", task.notes);
    }

    // The one left out changed two lines from "between", so it needs its own review and run.
    let review = cas_store::get_latest_verification_dispatch(&root, "cas-br03").unwrap().unwrap();
    assert_eq!(review.state, cas_types::VerificationDispatchState::Pending);
    record_approval(&root, &review, &review.owner_agent_id);
    arm_merge(&core, repo, "cas-br03", "factory/beside");
    pass().await;
    let built = publications();
    let green = built.last().unwrap();
    assert_eq!((built.len(), members(green)), (2, vec!["cas-br03"]));
    fs::write(root.join(format!("{green}.green")), "").unwrap();
    run(repo, &["merge", "-q", "--ff-only", "origin/main"]);
    commit_file(repo, "docs/elsewhere.md", "main moved again\n", "docs: elsewhere again");
    run(repo, &["push", "-q", "origin", "main"]);
    pass().await;
    pass().await;
    let told = crate::store::open_prompt_queue_store(&root).unwrap().peek_all(50).unwrap().into_iter()
        .filter(|row| row.prompt.contains("passed CI but did not land")).map(|row| row.prompt).collect::<Vec<_>>();
    assert!(told.len() == 1 && told[0].contains(&green[..12]) && told[0].contains("main moved to"), "{told:?}");
}

/// The deliveries of a proven candidate go first, a candidate proven during
/// the pass ends it, and one that cannot land holds nothing back.
#[tokio::test]
async fn proven_deliveries_merge_first_without_starving_the_rest_cas_01b4() {
    use crate::factory_ci_retry::{Retry, arm, is_armed, retry_pending_after};
    use cas_workflow::landing_line::{LandingLine, ProvenCandidate};

    let _env = TestEnvGuard::temp_home();
    let temp = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(temp.path()).unwrap();
    let mut supervisor = cas_types::Agent::new_with_role("owner".into(), "supervisor".into(), cas_types::AgentRole::Supervisor);
    supervisor.factory_session = Some("line".into());
    crate::store::open_agent_store(&root).unwrap().register(&supervisor).unwrap();
    // Each request has expired, so one attempt ends it.
    // Several others, so directory order alone does not put the proven one first.
    let others = (0..8).map(|n| format!("cas-other{n}")).collect::<Vec<_>>();
    for task in others.iter().map(String::as_str).chain(["cas-proven"]) {
        let mut parked = cas_types::Task::new(task.into(), task.into());
        parked.status = cas_types::TaskStatus::AwaitingMerge;
        parked.deliverables.factory_branch_anchor = Some("a".repeat(40));
        crate::store::open_task_store_local(&root).unwrap().add(&parked).unwrap();
        arm(&root, &Retry { task: task.into(), worktree: "worker".into(), branch: "factory/worker".into(),
            sha: "a".repeat(40), ci_sha: "a".repeat(40), target: "main".into(), repo: temp.path().into(),
            supervisor: supervisor.id.clone(), session: "line".into(), force: false, allow_trunk: false,
            cleanup: None, armed_at: None, delivery: None, ci_rerun: Vec::new(), fast_lane: false,
            gate_hold: None, unparked: None }).unwrap();
    }
    let candidate = |head: &str, tasks: &[&str]| ProvenCandidate {
        head: head.repeat(40), repo: temp.path().into(), target: "main".into(),
        tasks: tasks.iter().map(|task| task.to_string()).collect(),
    };
    let first = candidate("b", &["cas-proven", "cas-unasked"]);
    let line = LandingLine::default();
    line.set_proven(vec![first.clone(), candidate("c", &["cas-later"])]);
    retry_pending_after(&root, "line", &line, std::slice::from_ref(&first)).await.unwrap();
    assert!(!is_armed(&root, "cas-proven"), "the proven delivery had its turn");
    assert!(others.iter().all(|task| is_armed(&root, task)), "the newly proven candidate goes before other work");

    // It did not land. The next pass still reaches every other request.
    assert!(!line.has_newer(&line.proven()) && line.tried_heads() == [first.head.clone()]);
    let unlanded = || crate::store::open_prompt_queue_store(&root).unwrap().peek_all(20).unwrap().into_iter()
        .filter(|row| row.prompt.contains("passed CI but did not land")).map(|row| row.prompt).collect::<Vec<_>>();
    assert!(unlanded().is_empty(), "one failed try is only logged");
    for _ in 0..2 {
        retry_pending_after(&root, "line", &line, &line.proven()).await.unwrap();
    }
    assert!(!others.iter().any(|task| is_armed(&root, task)));
    let told = unlanded();
    let about = told.iter().filter(|prompt| prompt.contains(&"b".repeat(12))).collect::<Vec<_>>();
    assert!(about.len() == 1 && about[0].contains("cas-unasked: no automatic merge is armed for it"), "{told:?}");
}

/// An independent review rejects the parked tip it read: the worker gets the
/// delivery back and nothing is staged, published or merged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_rejection_returns_a_parked_delivery_unpublished_cas_201c7102() {
    let mut env = TestEnvGuard::temp_home();
    let (f, core) = landing_fixture(&mut env);
    let (repo, root) = (f.dir.path(), f.cas_dir());
    env.set("CAS_AGENT_ROLE", "worker");
    let sha = run(repo, &["rev-parse", LANE]);
    crate::factory_worker_check::record_passing_test_for_tests(&root, &f.worker_path, &sha, "widget", "test(gear)");
    let parked = call(&f.worker, serde_json::json!({"action":"close","id":ID,"reason":"gear turns"})).await;
    assert_eq!(f.task().status, TaskStatus::AwaitingMerge, "{parked}");
    env.set("CAS_AGENT_ROLE", "supervisor");
    let target = run(f._origin.path(), &["rev-parse", "main"]);
    let latest = || cas_store::get_latest_verification_dispatch(&root, ID).unwrap();
    let add = async |status: &str, dispatch: Option<&str>| {
        let result = core.cas_verification_add(rmcp::handler::server::wrapper::Parameters(serde_json::from_value(serde_json::json!({
            "task_id":ID, "status":status, "summary":"The gear turns backwards", "dispatch_id":dispatch,
            "coverage":r#"{"criterion 1":"findings","risk blast-radius":"clean"}"#,
        })).unwrap())).await;
        result.map(|result| format!("{result:?}")).map_err(|error| error.message.to_string())
    };
    let review_id = || {
        let text = format!("{:?}", core.verification_review_prompt(Some(ID)).unwrap());
        text.split("dispatch_id=").nth(1).unwrap().split(';').next().unwrap().to_owned()
    };

    // The recorded incident: without a review's own id, only a merge has a dispatch.
    let refused = add("rejected", None).await.unwrap_err();
    assert!(refused.contains("review_prompt"), "{refused}");
    let tasks = core.open_task_store().unwrap();
    let mut original = f.task();
    original.acceptance_criteria = "The gear turns forwards.".into();
    original.deliverables.factory_branch_start = Some(cas_types::FactoryBranchStart {
        assignee: "br-worker".into(), branch: LANE.into(), base_sha: run(repo, &["merge-base", "main", &sha]),
        work_target: original.deliverables.work_target.clone().unwrap(),
    });
    tasks.update(&original).unwrap();
    let review = review_id();
    assert!(review.contains(&sha), "{review}");
    // It never becomes approval authority.
    let refused = add("approved", Some(&review)).await.unwrap_err();
    assert!(refused.contains("INDEPENDENT_REVIEW_REJECTS_ONLY"), "{refused}");

    // Neither changed criteria, an unparked push nor a re-parked tip takes it.
    let mut changed = original.clone();
    changed.acceptance_criteria.push_str("\nAlso reverse.");
    tasks.update(&changed).unwrap();
    assert!(add("rejected", Some(&review)).await.unwrap_err().contains("INDEPENDENT_REVIEW_STALE"));
    let mut restored = f.task();
    restored.acceptance_criteria = original.acceptance_criteria.clone();
    tasks.update(&restored).unwrap();
    let moved = commit_file(&f.worker_path, "crates/widget/src/gear.rs", "pub fn turn() { let _ = 2; }\n", "fix(cas-br01): turn again");
    let refused = add("rejected", Some(&review)).await.unwrap_err();
    assert!(refused.contains("INDEPENDENT_REVIEW_TIP_MOVED"), "{refused}");
    // Another checkout pushes, or merges, while every ref here stays put.
    run(&f.worker_path, &["reset", "-q", "--hard", &sha]);
    let clone = root.join("clone");
    run(repo, &["clone", "-q", f._origin.path().to_str().unwrap(), clone.to_str().unwrap()]);
    run(&clone, &["config", "user.name", "Fixture"]);
    run(&clone, &["config", "user.email", "fixture@example.invalid"]);
    run(&clone, &["checkout", "-q", LANE]);
    commit_file(&clone, "crates/widget/src/gear.rs", "pub fn turn() { let _ = 3; }\n", "fix(cas-br01): elsewhere");
    run(&clone, &["push", "-q", "origin", LANE]);
    let refused = add("rejected", Some(&review)).await.unwrap_err();
    assert!(refused.contains("INDEPENDENT_REVIEW_TIP_MOVED"), "{refused}");
    run(&clone, &["push", "-qf", "origin", &format!("{sha}:refs/heads/{LANE}"), &format!("{sha}:refs/heads/main")]);
    let refused = add("rejected", Some(&review)).await.unwrap_err();
    assert!(refused.contains("INDEPENDENT_REVIEW_MERGED"), "{refused}");
    run(&clone, &["push", "-qf", "origin", &format!("{target}:refs/heads/main")]);
    run(&f.worker_path, &["reset", "-q", "--hard", &moved]);
    run(&f.worker_path, &["push", "-q", "origin", LANE]);
    let mut changed = f.task();
    changed.deliverables.factory_branch_anchor = Some(moved.clone());
    tasks.update(&changed).unwrap();
    assert!(add("rejected", Some(&review)).await.unwrap_err().contains("INDEPENDENT_REVIEW_STALE"));
    assert!(latest().is_none(), "a refused verdict left a dispatch behind");

    let review = review_id();
    let recorded = add("rejected", Some(&review)).await.unwrap();
    assert!(recorded.contains("request_changes"), "{recorded}");
    let dispatch = latest().unwrap();
    assert_eq!(dispatch.state, cas_types::VerificationDispatchState::Resolved);
    let retried = add("rejected", Some(&review)).await.unwrap();
    assert!(retried.contains("idempotent retry"), "{retried}");
    let held = core.worktree_merge(LANE, false, Some(ID), false, Some(false), false, None).await;
    assert!(format!("{held:?}").contains("INDEPENDENT_REVIEW_REJECTED"), "{held:?}");
    assert_eq!(latest().unwrap().id, dispatch.id, "the merge replaced a rejected review");

    let returned = call(&f.supervisor, serde_json::json!({"action":"request_changes","id":ID,"reason":"Independent review: turn it forwards"})).await;
    let task = f.task();
    assert_eq!((task.status, &task.assignee), (TaskStatus::Open, &original.assignee), "{returned}");
    assert_eq!(run(f._origin.path(), &["rev-parse", "main"]), target);
    assert!(!f._origin.path().join("publications").exists() && !crate::factory_ci_retry::is_armed(&root, ID));

    // The same commit parked again is another delivery cycle.
    let mut parked = f.task();
    parked.status = TaskStatus::AwaitingMerge;
    parked.deliverables.factory_branch_anchor = Some(moved.clone());
    parked.deliverables.parked_branch = Some(LANE.into());
    tasks.update(&parked).unwrap();
    assert!(add("rejected", Some(&review)).await.unwrap_err().contains("INDEPENDENT_REVIEW_STALE"));

    // The repair is reviewed as a change to what this rejection covered.
    let repaired = commit_file(&f.worker_path, "crates/widget/src/gear.rs", "pub fn turn() { let _ = 4; }\n", "fix(cas-br01): turn forwards");
    run(&f.worker_path, &["push", "-q", "origin", LANE]);
    crate::factory_worker_check::record_passing_test_for_tests(&root, &f.worker_path, &repaired, "widget", "test(gear)");
    let mut parked = f.task();
    parked.deliverables.factory_branch_anchor = Some(repaired);
    tasks.update(&parked).unwrap();
    let held = core.prepare_premerge_verification(&parked, repo, LANE, "main").unwrap_err();
    let next = latest().unwrap();
    assert_ne!(next.id, dispatch.id, "{held}");
    let scope = review_scope::inputs(&core, &parked, None, &next).unwrap();
    assert_eq!((scope["mode"].as_str(), scope["prior_reviewed_sha"].as_str()), (Some("delta"), Some(moved.as_str())), "{scope}");
}
