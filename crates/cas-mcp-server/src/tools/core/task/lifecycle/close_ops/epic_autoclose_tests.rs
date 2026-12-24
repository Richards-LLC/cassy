use super::super::*;
use super::*;
use crate::bounded_process::Command;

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

fn commit_file(dir: &std::path::Path, name: &str) {
    std::fs::write(dir.join(name), format!("// {name}\n")).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", &format!("feat: {name}")]);
}

/// `main` and an old `epic/old` cut from it. `factory/shipped` reached main
/// by merge, `factory/picked` by cherry-pick (new SHAs), and
/// `factory/unlanded` reached neither. None of them reached `epic/old`.
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    commit_file(p, "seed.txt");
    git(p, &["branch", "epic/old"]);
    for lane in ["shipped", "picked", "unlanded"] {
        git(p, &["checkout", "-q", "-b", &format!("factory/{lane}"), "main"]);
        commit_file(p, &format!("{lane}-1.rs"));
        commit_file(p, &format!("{lane}-2.rs"));
    }
    git(p, &["checkout", "-q", "main"]);
    git(p, &["merge", "-q", "--no-ff", "-m", "merge shipped", "factory/shipped"]);
    git(p, &["cherry-pick", "factory/picked~1", "factory/picked"]);
    dir
}

fn child(id: &str, lane: &str) -> Task {
    let mut task = Task {
        id: id.to_string(),
        title: format!("child {id}"),
        status: TaskStatus::Closed,
        assignee: Some(lane.to_string()),
        ..Default::default()
    };
    task.deliverables.parked_branch = Some(format!("factory/{lane}"));
    task
}

fn epic() -> Task {
    Task {
        id: "cas-epic".into(),
        title: "epic".into(),
        status: TaskStatus::InProgress,
        task_type: TaskType::Epic,
        ..Default::default()
    }
}

fn req() -> TaskCloseRequest {
    TaskCloseRequest {
        no_delivery: None,
        stranded_branch_override: None,
        id: "cas-epic".into(),
        reason: None,
        supervisor_override: None,
        search_manifest: None,
        commit_receipt: None,
    }
}

#[test]
fn cas_7f60_child_branch_already_on_main_is_not_stranded() {
    let dir = repo();
    let outcome = run_epic_close_merge_gate(
        &epic(),
        &req(),
        "epic/old",
        dir.path(),
        &[child("cas-c1", "shipped")],
    );
    match outcome {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains("cas-c1") && note.contains("main"), "{note}");
        }
        other => panic!("a lane already on main must not block: {other:?}"),
    }
}

#[test]
fn cas_7f60_cherry_picked_child_branch_is_not_stranded() {
    let dir = repo();
    let outcome = run_epic_close_merge_gate(
        &epic(),
        &req(),
        "epic/old",
        dir.path(),
        &[child("cas-c2", "picked")],
    );
    match outcome {
        EpicCloseGateOutcome::ProceedWithNote(note) => {
            assert!(note.contains("cas-c2") && note.contains("patch"), "{note}");
        }
        other => panic!("patch-equivalent content on main must not block: {other:?}"),
    }
}

#[test]
fn cas_7f60_unlanded_child_branch_is_still_refused() {
    let dir = repo();
    let outcome = run_epic_close_merge_gate(
        &epic(),
        &req(),
        "epic/old",
        dir.path(),
        &[child("cas-c1", "shipped"), child("cas-c3", "unlanded")],
    );
    match outcome {
        EpicCloseGateOutcome::Reject(msg) => {
            assert!(msg.contains("cas-c3"), "{msg}");
            assert!(!msg.contains("cas-c1 ("), "the shipped lane is not listed: {msg}");
        }
        other => panic!("real unlanded content must still block: {other:?}"),
    }
}

#[test]
fn cas_7f60_containment_measures_ancestry_then_patches() {
    let dir = repo();
    let p = dir.path();
    assert_eq!(
        landed_on_default_branch(p, "main", "factory/shipped"),
        Ok(DefaultBranchContainment::Ancestor)
    );
    assert_eq!(
        landed_on_default_branch(p, "main", "factory/picked"),
        Ok(DefaultBranchContainment::PatchEquivalent { commits: 2 })
    );
    assert_eq!(
        landed_on_default_branch(p, "main", "factory/unlanded"),
        Ok(DefaultBranchContainment::Unlanded { patches: 2 })
    );
    assert!(landed_on_default_branch(p, "main", "factory/missing").is_err());
    assert_eq!(default_branch_ref(p).as_deref(), Some("main"));
}

fn agent(id: &str, name: &str, status: cas_types::AgentStatus, silent_secs: i64) -> cas_types::Agent {
    let mut agent = cas_types::Agent::new(id.into(), name.into());
    agent.role = cas_types::AgentRole::Supervisor;
    agent.status = status;
    agent.factory_session = Some(format!("{name}-session"));
    agent.last_heartbeat = Utc::now() - chrono::Duration::seconds(silent_secs);
    agent
}

#[test]
fn cas_7f60_dead_owner_is_adoptable_with_evidence() {
    use cas_types::AgentStatus::*;
    let now = Utc::now();
    let agents = vec![
        agent("id-dead", "old-sup", Shutdown, 7_300),
        agent("id-crashed", "crashed-sup", Active, 3 * 3_600),
        agent("id-idle", "idle-sup", Active, 2 * 3_600),
        agent("id-nopid", "nopid-sup", Stale, 5 * 3_600),
        agent("id-live", "live-sup", Active, 30),
    ];
    // The process probe stands in for the daemon's liveness gate.
    let probe = |agent: &cas_types::Agent| match agent.name.as_str() {
        "crashed-sup" | "old-sup" => OwnerProcess::Dead,
        "nopid-sup" => OwnerProcess::Unknown,
        _ => OwnerProcess::Alive,
    };
    // By id, name and session: shut down, or its process is gone.
    let why = dead_owner_adoption("id-dead", &agents, now, probe).expect("shut down owner");
    assert!(why.contains("old-sup") && why.contains("shut down") && why.contains("2h"), "{why}");
    let why = dead_owner_adoption("crashed-sup", &agents, now, probe).expect("dead process");
    assert!(why.contains("harness process gone"), "{why}");
    assert!(dead_owner_adoption("old-sup-session", &agents, now, probe).is_some());
    // Age is never evidence: an owner idle for 2h with a live process, or
    // stale with no process recorded, keeps its epic.
    assert_eq!(dead_owner_adoption("idle-sup", &agents, now, probe), None);
    assert_eq!(dead_owner_adoption("nopid-sup", &agents, now, probe), None);
    // Live, unknown and empty owners are never adopted.
    assert_eq!(dead_owner_adoption("live-sup", &agents, now, probe), None);
    assert_eq!(dead_owner_adoption("someone-elsewhere", &agents, now, probe), None);
    assert_eq!(dead_owner_adoption("  ", &agents, now, probe), None);
    // Any live registration under the owner's name keeps the owner.
    let mut both = agents.clone();
    both.push(agent("id-dead-2", "old-sup", Active, 5));
    let probe_second_live = |agent: &cas_types::Agent| {
        if agent.id == "id-dead-2" { OwnerProcess::Alive } else { probe(agent) }
    };
    assert_eq!(dead_owner_adoption("old-sup", &both, now, probe_second_live), None);
}

/// The production probe reads the real process table: an idle owner whose
/// registered harness is this very test process is alive, however old its
/// heartbeat; one with no recorded process is unknown.
#[test]
fn cas_7f60_idle_owner_with_live_process_is_not_adopted() {
    let pid = std::process::id();
    let mut idle = agent("id-idle", "idle-sup", cas_types::AgentStatus::Active, 6 * 3_600);
    idle.pid = Some(pid);
    crate::daemon::stamp_pid_fingerprint(&mut idle, pid);
    assert_eq!(owner_process(&idle), OwnerProcess::Alive);
    assert_eq!(dead_owner_adoption("idle-sup", &[idle], Utc::now(), owner_process), None);
    let nopid = agent("id-nopid", "nopid-sup", cas_types::AgentStatus::Active, 6 * 3_600);
    assert_eq!(owner_process(&nopid), OwnerProcess::Unknown);
    assert_eq!(dead_owner_adoption("nopid-sup", &[nopid], Utc::now(), owner_process), None);
}

#[test]
fn a_restarted_supervisor_keeps_the_epics_its_predecessor_owned_cas_fe25() {
    use cas_store::AgentStore as _;
    let _env = crate::test_env_guard::TestEnvGuard::temp_home();
    let dir = tempfile::tempdir().unwrap();
    let agents = cas_store::SqliteAgentStore::open(dir.path()).unwrap();
    agents.init().unwrap();
    let mut old = cas_types::Agent::new_with_role("old-id".into(), "old-sup".into(), cas_types::AgentRole::Supervisor);
    old.machine_id = Some("fe25-machine".into());
    agents.register(&old).unwrap();
    agents.record_session_end(&old.id, Some("exit")).unwrap();
    agents.unregister(&old.id).unwrap();
    let mut next = cas_types::Agent::new_with_role("next-id".into(), "next-sup".into(), cas_types::AgentRole::Supervisor);
    next.machine_id = old.machine_id.clone();
    agents.register(&next).unwrap();

    // cas-3472: the successor never claimed the handoff; the ended session is
    // evidence by itself, on this machine, while nothing live answers to it.
    let core = CasCore::with_daemon(dir.path().to_path_buf(), None, None);
    let evidence = core.ended_owner_evidence(&next, "old-id").expect("the ended predecessor");
    assert!(evidence.contains("old-sup"), "{evidence}");
    assert!(core.ended_owner_evidence(&next, "old-sup").is_some(), "by name");
    assert!(core.ended_owner_evidence(&next, "elsewhere-id").is_none());
    let mut abroad = next.clone();
    abroad.machine_id = Some("another-machine".into());
    assert!(core.ended_owner_evidence(&abroad, "old-id").is_none(), "another machine's session");
    let mut reborn = cas_types::Agent::new_with_role("reborn-id".into(), "old-sup".into(), cas_types::AgentRole::Supervisor);
    reborn.machine_id = old.machine_id.clone();
    reborn.status = cas_types::AgentStatus::Stale;
    agents.register(&reborn).unwrap();
    assert!(core.ended_owner_evidence(&next, "old-sup").is_none(), "a registered session answers to the name, stale or not");
}

struct HandlerClose {
    is_error: bool,
    text: String,
    task: Task,
    notices: Vec<String>,
    closed_on_verdict: bool,
    /// origin/main once the child shipped.
    release: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Closer {
    Epic,
    LastChild,
    LastChildInVerifier,
}

/// The 2026-10-16 cleanup shape through the real handler: an epic owned by a
/// dead supervisor session, whose branch `epic/gone` exists neither locally
/// nor on origin, with one terminal child whose lane is deleted and whose
/// recorded delivery is `child_on_main` ? on origin/main : nowhere on main.
/// The live supervisor closes it with no receipt, no owner transfer and no
/// override.
#[cfg(unix)]
async fn close_finished_epic(child_on_main: bool, declared: Option<bool>) -> HandlerClose {
    close_finished_epic_with_spec(child_on_main, declared, &[], Closer::Epic, false, None).await
}

/// `close_finished_epic` with a live spec linked to the epic, one acceptance
/// criterion per entry of `spec_criteria`. `main_ci` puts the repository on
/// GitHub without a merge queue, moves main past the child's landing commit,
/// and answers check-runs for `[landing, moved tip]`.
#[cfg(unix)]
async fn close_finished_epic_with_spec(
    child_on_main: bool,
    declared: Option<bool>,
    spec_criteria: &[&str],
    closer: Closer,
    verified: bool,
    main_ci: Option<[&str; 2]>,
) -> HandlerClose {
    use crate::CasService;
    use crate::store::{open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store};
    use cas_types::{Agent, AgentRole, Dependency, DependencyType};

    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let bare = tempfile::tempdir().unwrap();
    git(bare.path(), &["init", "-q", "--bare"]);
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    git(p, &["init", "-q", "-b", "main"]);
    commit_file(p, "seed.txt");
    git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
    git(p, &["push", "-q", "origin", "main"]);
    if declared == Some(true) {
        git(p, &["branch", "epic/gone"]);
    }
    git(p, &["checkout", "-q", "-b", "factory/alpha"]);
    commit_file(p, "delivery.rs");
    let anchor = {
        let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(p).output().unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(p, &["checkout", "-q", "main"]);
    if child_on_main {
        git(p, &["merge", "-q", "--no-ff", "-m", "ship alpha", "factory/alpha"]);
        git(p, &["push", "-q", "origin", "main"]);
    }
    let release = resolve_branch_sha(p, "refs/remotes/origin/main").unwrap();
    // The lane is gone locally and was never on origin; the anchor object
    // stays in the repository, as it does after a squash or merge.
    git(p, &["branch", "-D", "factory/alpha"]);
    if let Some([landing_checks, tip_checks]) = main_ci {
        commit_file(p, "later.rs");
        git(p, &["push", "-q", "origin", "main"]);
        let tip = resolve_branch_sha(p, "refs/remotes/origin/main").unwrap();
        let gh = env.home().join("gh");
        crate::test_paths::warm_stub(&gh, &format!(r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api graphql') printf '%s\n' '{{"data":{{"repository":{{"mergeQueue":null}}}}}}' ;;
'api --method')
  case "$4" in
  repos/acme/epic/branches/main/protection/required_status_checks) printf '%s\n' '{{"checks":[]}}' ;;
  repos/acme/epic/commits/{release}/check-runs) printf '%s\n' '{landing_checks}' ;;
  repos/acme/epic/commits/{tip}/check-runs) printf '%s\n' '{tip_checks}' ;;
  *) exit 97 ;;
  esac ;;
*) exit 97 ;;
esac
"#));
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        let bare = bare.path().to_str().unwrap();
        git(p, &["config", &format!("url.{bare}.insteadOf"), "https://github.com/acme/epic"]);
        git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);
    }
    if !child_on_main {
        // Keep the unlanded commit reachable so it is measurable.
        git(p, &["tag", "unlanded-alpha", &anchor]);
    }

    let cas_dir = p.join(".cas");
    std::fs::create_dir_all(&cas_dir).unwrap();
    env.set("CAS_ROOT", &cas_dir);
    env.set("XDG_CONFIG_HOME", env.home().join(".config"));
    std::fs::write(cas_dir.join("config.toml"), format!(
        "[project]\ncanonical_id = \"epic-retirement-fixture\"\n[verification]\nenabled = {}\n",
        declared.is_some() || verified,
    )).unwrap();
    open_store(&cas_dir).unwrap().init().unwrap();
    open_rule_store(&cas_dir).unwrap().init().unwrap();
    open_skill_store(&cas_dir).unwrap().init().unwrap();
    let store = open_task_store(&cas_dir).unwrap();
    store.init().unwrap();
    let agents = open_agent_store(&cas_dir).unwrap();
    agents.init().unwrap();
    // cas-3472: the owner's session ended, so the registry dropped its row and
    // left only the session-end receipt. The live supervisor never claimed it.
    let dead = Agent::new_with_role("old-sup-id".into(), "old-sup".into(), AgentRole::Supervisor);
    agents.register(&dead).unwrap();
    cas_store::SqliteAgentStore::open(&cas_dir).unwrap().record_session_end(&dead.id, Some("exit")).unwrap();
    agents.unregister(&dead.id).unwrap();
    let actor = "cas-7f60-supervisor";
    agents
        .register(&Agent::new_with_role(actor.into(), "live-sup".into(), AgentRole::Supervisor))
        .unwrap();
    agents
        .register(&Agent::new_with_role("cas-fe25-verifier".into(), "fe25-verifier".into(), AgentRole::Standard))
        .unwrap();
    let core = CasCore::with_daemon(cas_dir.clone(), None, None);
    core.set_agent_id_for_testing(actor.into());
    let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);

    let mut epic = Task {
        id: "cas-7f60-epic".to_string(),
        title: "finished epic".to_string(),
        task_type: TaskType::Epic,
        status: TaskStatus::Open,
        branch: Some("epic/gone".to_string()),
        epic_verification_owner: Some("old-sup-id".to_string()),
        risk: vec![TaskRisk::None],
        ..Default::default()
    };
    if declared.is_some() {
        epic.deliverables.work_target = Some(cas_types::WorkTarget {
            repo_selector: "project:epic-retirement-fixture".into(),
            target_branch: "epic/gone".into(),
        });
    }
    store.add(&epic).unwrap();
    if !spec_criteria.is_empty() {
        use cas_store::{SpecStore, SqliteSpecStore};
        let specs = SqliteSpecStore::open(&cas_dir).unwrap();
        specs.init().unwrap();
        let mut spec = cas_types::Spec::epic("spec-0001".into(), "naming spec".into());
        spec.task_id = Some(epic.id.clone());
        spec.acceptance_criteria = spec_criteria.iter().map(ToString::to_string).collect();
        specs.add(&spec).unwrap();
    }
    let mut child = Task {
        id: "cas-7f60-child".to_string(),
        title: "shipped child".to_string(),
        status: TaskStatus::Closed,
        assignee: Some("alpha".to_string()),
        ..Default::default()
    };
    child.deliverables.factory_branch_anchor = Some(anchor);
    child.deliverables.parked_branch = Some("factory/alpha".to_string());
    child.deliverables.work_target = epic.deliverables.work_target.clone();
    store.add(&child).unwrap();
    store
        .add_dependency(&Dependency::new(child.id.clone(), epic.id.clone(), DependencyType::ParentChild))
        .unwrap();
    let last_child = Task {
        id: "cas-fe25-last".to_string(),
        title: "last open child".to_string(),
        task_type: TaskType::Chore,
        depth: cas_types::TaskDepth::Light,
        status: TaskStatus::Open,
        ..Default::default()
    };
    if closer != Closer::Epic {
        store.add(&last_child).unwrap();
        store
            .add_dependency(&Dependency::new(last_child.id.clone(), epic.id.clone(), DependencyType::ParentChild))
            .unwrap();
    }

    let request: cas_mcp::TaskRequest = serde_json::from_value(if closer == Closer::Epic {
        serde_json::json!({
            "action": "close",
            "id": epic.id,
            "reason": "all children terminal; content shipped to main",
            "commit_receipt": declared.filter(|_| child_on_main).map(|_| &release),
        })
    } else {
        serde_json::json!({ "action": "close", "id": last_child.id, "reason": "the last open child is done" })
    })
    .unwrap();
    let mut response = if closer == Closer::LastChildInVerifier {
        let verifier = CasCore::with_daemon(cas_dir.clone(), None, None);
        verifier.set_agent_id_for_testing("cas-fe25-verifier".into());
        as_verdict_owner_close(
            actor.to_string(),
            verifier.cas_task_close(Parameters(TaskCloseRequest {
                id: last_child.id.clone(),
                reason: Some("the last open child is done".into()),
                ..req()
            })),
        )
        .await
    } else {
        service.task(Parameters(request.clone())).await
    };
    let mut closed_on_verdict = false;
    if (declared.is_some() || verified) && child_on_main {
        let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
            .unwrap().unwrap_or_else(|| panic!("missing verification dispatch: {response:?}"));
        if declared.is_some() {
            assert_eq!(dispatch.repository.as_ref().unwrap().head_commit, release);
        }
        let verdict = service.verification(Parameters(serde_json::from_value(serde_json::json!({
            "action": "add", "task_id": epic.id, "dispatch_id": dispatch.id,
            "verification_type": "epic", "status": "approved",
            "summary": "The fixture's published delivery was verified.",
        })).unwrap())).await.unwrap();
        assert_ne!(verdict.is_error, Some(true), "{verdict:?}");
        closed_on_verdict = store.get(&epic.id).unwrap().status == TaskStatus::Closed;
        if closed_on_verdict {
            response = Ok(verdict);
        } else if closer == Closer::Epic {
            response = service.task(Parameters(request)).await;
        }
    }
    let (is_error, text) = match response {
        Ok(response) => (
            response.is_error == Some(true),
            response
                .content
                .iter()
                .filter_map(|content| match content {
                    rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Err(error) => (true, error.message.to_string()),
    };
    let notices = crate::store::open_supervisor_queue_store(&cas_dir)
        .unwrap()
        .list_pending(actor)
        .unwrap()
        .into_iter()
        .filter(|notice| serde_json::from_str::<serde_json::Value>(&notice.payload).unwrap()["kind"] == "epic_close_held")
        .map(|notice| notice.payload)
        .collect();
    HandlerClose {
        is_error,
        text,
        task: store.get(&epic.id).unwrap(),
        notices,
        closed_on_verdict,
        release,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cas_7f60_finished_epic_closes_with_dead_owner_and_gone_branch() {
    let run = close_finished_epic(true, None).await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert_eq!(
        run.task.epic_verification_owner.as_deref(),
        Some("cas-7f60-supervisor"),
        "the live supervisor adopted the epic"
    );
    // pin: the adoption is logged with the dead owner's evidence.
    assert!(run.task.notes.contains("adopted") && run.task.notes.contains("old-sup"), "{}", run.task.notes);
    // pin: the gone epic branch is judged on the default branch, on the record.
    assert!(run.task.notes.contains("epic/gone"), "{}", run.task.notes);
}

/// cas-c46f, the cas-0877 refusals: the factory kept merging, so main's tip
/// never had finished CI. A retired epic is proven by CI on the main commit
/// where its children landed, or any later green one; a refusal names it.
#[cfg(unix)]
#[tokio::test]
async fn epic_ci_binds_to_where_children_landed_not_moving_main_cas_c46f() {
    let checks = |status: &str, conclusion: &str| {
        format!(r#"{{"check_runs":[{{"name":"Tests","status":"{status}","conclusion":{conclusion}}}]}}"#)
    };
    let green = checks("completed", r#""success""#);
    let red = checks("completed", r#""failure""#);
    let pending = checks("in_progress", "null");
    for (case, landing, tip, closes) in [
        ("landing green, tip pending", &green, &pending, true),
        ("landing red, later tip green", &red, &green, true),
        ("nothing green yet", &pending, &pending, false),
    ] {
        let ci = Some([landing.as_str(), tip.as_str()]);
        let run = close_finished_epic_with_spec(true, None, &[], Closer::Epic, false, ci).await;
        assert_eq!(run.task.status == TaskStatus::Closed, closes, "{case}: {}", run.text);
        assert_eq!(run.is_error, !closes, "{case}: {}", run.text);
        if !closes {
            let receipt = format!("ASSEMBLY_PROOF: head={} result=PASS", run.release);
            assert!(run.text.contains(&receipt), "{case}: {}", run.text);
        }
    }
}

/// cas-0d51: a tracking-only epic (`branch=None`, `work_target=main`) closes
/// without `commit_receipt` (passing G-41 pre-close hook) and binds CI in a
/// confirmed no-queue GitHub repo to where its children landed rather than an
/// unrelated newer commit on moving `origin/main`.
#[cfg(unix)]
#[tokio::test]
async fn tracking_only_epic_closes_without_receipt_and_pins_ci_to_child_landing_cas_0d51() {
    use crate::CasService;
    use crate::store::{
        open_agent_store, open_rule_store, open_skill_store, open_store, open_task_store,
    };
    use cas_types::{Agent, AgentRole, Dependency, DependencyType};

    // Guard check: Task::effective_epic_branch excludes tracking-only epics even
    // if legacy state recorded an epic/ work_target.
    let mut legacy_tracking = Task::new("cas-0d51-legacy".into(), "Legacy".into());
    legacy_tracking.task_type = TaskType::Epic;
    legacy_tracking.labels = vec![cas_types::TRACKING_ONLY_EPIC_LABEL.into()];
    legacy_tracking.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:tracking-close-fixture".into(),
        target_branch: "epic/legacy".into(),
    });
    assert_eq!(legacy_tracking.effective_epic_branch(), None);

    let checks = |status: &str, conclusion: &str| {
        format!(
            r#"{{"check_runs":[{{"name":"Tests","status":"{status}","conclusion":{conclusion}}}]}}"#
        )
    };
    let green = checks("completed", r#""success""#);
    let red = checks("completed", r#""failure""#);
    let pending = checks("in_progress", "null");

    for (case, beta_on_main, explicit_receipt, first_checks, landing_checks, tip_checks, closes) in [
        ("last child landing green, moving tip pending", true, false, &pending, &green, &pending, true),
        ("only first child green; last child pending names last child landing SHA", true, false, &green, &pending, &pending, false),
        ("last child landing red, later moving tip green", true, false, &pending, &red, &green, true),
        ("explicit commit_receipt at last child landing still honored", true, true, &pending, &green, &pending, true),
        ("unlanded second child still blocks close", false, false, &green, &green, &green, false),
    ] {
        let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
        let bare = tempfile::tempdir().unwrap();
        git(bare.path(), &["init", "-q", "--bare"]);
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git(p, &["init", "-q", "-b", "main"]);
        commit_file(p, "seed.txt");
        git(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]);
        git(p, &["push", "-q", "origin", "main"]);

        // First delivered code child lands on origin/main.
        git(p, &["checkout", "-q", "-b", "factory/alpha"]);
        commit_file(p, "alpha.rs");
        let alpha_anchor = resolve_branch_sha(p, "HEAD").unwrap();
        git(p, &["checkout", "-q", "main"]);
        git(p, &["merge", "-q", "--no-ff", "-m", "ship alpha", "factory/alpha"]);
        git(p, &["push", "-q", "origin", "main"]);
        let landing_first = resolve_branch_sha(p, "refs/remotes/origin/main").unwrap();
        git(p, &["branch", "-D", "factory/alpha"]);

        // Second delivered code child lands later on origin/main (or stays unlanded).
        git(p, &["checkout", "-q", "-b", "factory/beta"]);
        commit_file(p, "beta.rs");
        let beta_anchor = resolve_branch_sha(p, "HEAD").unwrap();
        git(p, &["checkout", "-q", "main"]);
        if beta_on_main {
            git(p, &["merge", "-q", "--no-ff", "-m", "ship beta", "factory/beta"]);
            git(p, &["push", "-q", "origin", "main"]);
        } else {
            git(p, &["tag", "unlanded-beta", &beta_anchor]);
        }
        let landing = resolve_branch_sha(p, "refs/remotes/origin/main").unwrap();
        git(p, &["branch", "-D", "factory/beta"]);
        if beta_on_main {
            assert_ne!(landing_first, landing);
        }

        // Advance origin/main with an unrelated commit after the last child landing.
        commit_file(p, "unrelated_later.rs");
        git(p, &["push", "-q", "origin", "main"]);
        let moved_tip = resolve_branch_sha(p, "refs/remotes/origin/main").unwrap();
        assert_ne!(landing, moved_tip);

        // Unmerged commit used to verify explicit commit_receipt fails closed.
        let unmerged_receipt = if explicit_receipt {
            git(p, &["checkout", "-q", "-b", "probe/unmerged-receipt"]);
            commit_file(p, "unmerged_receipt.rs");
            let sha = resolve_branch_sha(p, "HEAD").unwrap();
            git(p, &["checkout", "-q", "main"]);
            Some(sha)
        } else {
            None
        };

        let gh = env.home().join("gh");
        let write_gh = |first: &str, last: &str, tip: &str| {
            crate::test_paths::warm_stub(
                &gh,
                &format!(
                    r#"#!/bin/sh
case "$1 $2" in
'repo view') printf '%s\n' '{{"nameWithOwner":"acme/epic"}}' ;;
'api graphql') printf '%s\n' '{{"data":{{"repository":{{"mergeQueue":null}}}}}}' ;;
'api --method')
  case "$4" in
  repos/acme/epic/branches/main/protection/required_status_checks) printf '%s\n' '{{"checks":[]}}' ;;
  repos/acme/epic/commits/{landing_first}/check-runs) printf '%s\n' '{first}' ;;
  repos/acme/epic/commits/{landing}/check-runs) printf '%s\n' '{last}' ;;
  repos/acme/epic/commits/{moved_tip}/check-runs) printf '%s\n' '{tip}' ;;
  *) exit 97 ;;
  esac ;;
*) exit 97 ;;
esac
"#
                ),
            );
        };
        if explicit_receipt {
            // Keep CI pending during approval so auto-close leaves the epic
            // open for the direct explicit commit_receipt close assertions.
            write_gh(first_checks, &pending, tip_checks);
        } else {
            write_gh(first_checks, landing_checks, tip_checks);
        }
        env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
        let bare_str = bare.path().to_str().unwrap();
        git(
            p,
            &["config", &format!("url.{bare_str}.insteadOf"), "https://github.com/acme/epic"],
        );
        git(p, &["config", "remote.origin.url", "https://github.com/acme/epic"]);

        let cas_dir = p.join(".cas");
        std::fs::create_dir_all(&cas_dir).unwrap();
        env.set("CAS_ROOT", &cas_dir);
        env.set("XDG_CONFIG_HOME", env.home().join(".config"));
        std::fs::write(
            cas_dir.join("config.toml"),
            "[project]\ncanonical_id = \"tracking-close-fixture\"\n[verification]\nenabled = true\n",
        )
        .unwrap();
        open_store(&cas_dir).unwrap().init().unwrap();
        open_rule_store(&cas_dir).unwrap().init().unwrap();
        open_skill_store(&cas_dir).unwrap().init().unwrap();
        let store = open_task_store(&cas_dir).unwrap();
        store.init().unwrap();
        let agents = open_agent_store(&cas_dir).unwrap();
        agents.init().unwrap();
        let actor = "cas-0d51-supervisor";
        agents
            .register(&Agent::new_with_role(
                actor.into(),
                "live-sup".into(),
                AgentRole::Supervisor,
            ))
            .unwrap();
        let core = CasCore::with_daemon(cas_dir.clone(), None, None);
        core.set_agent_id_for_testing(actor.into());
        let service = CasService::new(core, #[cfg(feature = "mcp-proxy")] None);

        let main_target = cas_types::WorkTarget {
            repo_selector: "project:tracking-close-fixture".into(),
            target_branch: "main".into(),
        };
        let mut epic = Task {
            id: "cas-0d51-track-epic".into(),
            title: "tracking-only epic".into(),
            task_type: TaskType::Epic,
            status: TaskStatus::InProgress,
            branch: None,
            labels: vec![cas_types::TRACKING_ONLY_EPIC_LABEL.into()],
            epic_verification_owner: Some(actor.into()),
            risk: vec![TaskRisk::None],
            ..Default::default()
        };
        epic.deliverables.work_target = Some(main_target.clone());
        store.add(&epic).unwrap();

        for (child_id, assignee, branch, anchor) in [
            ("cas-0d51-track-child-a", "alpha", "factory/alpha", alpha_anchor),
            ("cas-0d51-track-child-b", "beta", "factory/beta", beta_anchor),
        ] {
            let mut child_task = Task {
                id: child_id.into(),
                title: format!("shipped child {assignee}"),
                status: TaskStatus::Closed,
                assignee: Some(assignee.into()),
                ..Default::default()
            };
            child_task.deliverables.factory_branch_anchor = Some(anchor);
            child_task.deliverables.parked_branch = Some(branch.into());
            child_task.deliverables.work_target = Some(main_target.clone());
            store.add(&child_task).unwrap();
            store
                .add_dependency(&Dependency::new(
                    child_task.id.clone(),
                    epic.id.clone(),
                    DependencyType::ParentChild,
                ))
                .unwrap();
        }

        let mut close_payload = serde_json::json!({
            "action": "close",
            "id": epic.id,
            "reason": "all children landed on main",
        });
        if explicit_receipt {
            close_payload["commit_receipt"] = serde_json::json!(landing);
        }
        let close_req: cas_mcp::TaskRequest = serde_json::from_value(close_payload).unwrap();
        let mut response = service.task(Parameters(close_req.clone())).await;
        if beta_on_main {
            let dispatch = cas_store::get_latest_verification_dispatch(&cas_dir, &epic.id)
                .unwrap()
                .unwrap_or_else(|| panic!("{case}: missing verification dispatch: {response:?}"));
            let verdict = service
                .verification(Parameters(
                    serde_json::from_value(serde_json::json!({
                        "action": "add",
                        "task_id": epic.id,
                        "dispatch_id": dispatch.id,
                        "verification_type": "epic",
                        "status": "approved",
                        "summary": "Verified tracking-only epic delivery on main.",
                    }))
                    .unwrap(),
                ))
                .await
                .unwrap();
            assert_ne!(verdict.is_error, Some(true), "{case}: {verdict:?}");
            if explicit_receipt {
                assert_ne!(
                    store.get(&epic.id).unwrap().status,
                    TaskStatus::Closed,
                    "{case}: pending CI must hold auto-close open before explicit receipt close"
                );
                write_gh(first_checks, landing_checks, tip_checks);
                let bad_receipt_req: cas_mcp::TaskRequest = serde_json::from_value(serde_json::json!({
                    "action": "close",
                    "id": epic.id,
                    "reason": "attempt unmerged receipt",
                    "commit_receipt": unmerged_receipt.as_deref().unwrap(),
                }))
                .unwrap();
                let bad_resp = service.task(Parameters(bad_receipt_req)).await.unwrap();
                assert_eq!(
                    bad_resp.is_error,
                    Some(true),
                    "{case}: unmerged explicit commit_receipt must fail closed"
                );
                let bad_text = bad_resp
                    .content
                    .iter()
                    .filter_map(|content| match content {
                        rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(bad_text.contains("[G-41]"), "{case}: {bad_text}");
            }
            if store.get(&epic.id).unwrap().status != TaskStatus::Closed {
                response = service.task(Parameters(close_req)).await;
            } else {
                response = Ok(verdict);
            }
        }
        let (is_error, text) = match response {
            Ok(resp) => (
                resp.is_error == Some(true),
                resp.content
                    .iter()
                    .filter_map(|content| match content {
                        rmcp::model::ContentBlock::Text(text) => Some(text.text.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Err(error) => (true, error.message.to_string()),
        };
        let final_epic = store.get(&epic.id).unwrap();
        assert_eq!(final_epic.status == TaskStatus::Closed, closes, "{case}: {text}");
        assert_eq!(is_error, !closes, "{case}: {text}");
        if closes {
            let hook = final_epic
                .deliverables
                .pre_close_hook
                .as_ref()
                .unwrap_or_else(|| panic!("{case}: declared pre-close hook must run and record evidence"));
            assert_eq!(hook.repo_selector, "project:tracking-close-fixture", "{case}");
            assert_eq!(hook.target_branch, "main", "{case}");
            let expected_hook_tip = if explicit_receipt { &landing } else { &moved_tip };
            assert_eq!(hook.task_tip.as_deref(), Some(expected_hook_tip.as_str()), "{case}");
        } else if beta_on_main {
            assert!(text.contains("[G-71]"), "{case}: {text}");
            let expected_receipt = format!("ASSEMBLY_PROOF: head={landing} result=PASS");
            assert!(
                text.contains(&expected_receipt),
                "{case}: expected last-child landing SHA {landing}, got: {text}"
            );
        }
    }
}

/// GH #2377: spec criteria no delivered child or supervisor ruling names warn
/// in the close response; the epic still closes.
#[cfg(unix)]
#[tokio::test]
async fn unbound_spec_criteria_warn_and_the_epic_still_closes_gh_2377() {
    let run = close_finished_epic_with_spec(true, None, &["code uses the new names", "events are normalized"], Closer::Epic, false, None).await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    for needle in ["G-175", "SC1", "SC2"] {
        assert!(run.text.contains(needle), "{needle}: {}", run.text);
    }
    assert!(run.task.notes.contains("G-175"), "{}", run.task.notes);
}

#[cfg(unix)]
#[tokio::test]
async fn closing_the_last_child_closes_its_epic_cas_fe25() {
    for closer in [Closer::LastChild, Closer::LastChildInVerifier] {
        let run = close_finished_epic_with_spec(true, None, &[], closer, false, None).await;
        assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
        assert!(run.notices.is_empty(), "{:?}", run.notices);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_approved_epic_verdict_closes_the_epic_without_another_call_cas_fe25() {
    let run = close_finished_epic_with_spec(true, None, &[], Closer::LastChild, true, None).await;
    assert!(run.closed_on_verdict, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
}

#[cfg(unix)]
#[tokio::test]
async fn a_real_gap_keeps_the_epic_open_and_is_named_once_cas_fe25() {
    let run = close_finished_epic_with_spec(false, None, &[], Closer::LastChild, false, None).await;
    assert_ne!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert_eq!(run.notices.len(), 1, "{:?}", run.notices);
    assert!(run.notices[0].contains("cas-7f60-child"), "{}", run.notices[0]);
}

#[cfg(unix)]
#[tokio::test]
async fn cas_7f60_gone_branch_with_unlanded_child_is_still_refused() {
    let run = close_finished_epic(false, None).await;
    assert_ne!(run.task.status, TaskStatus::Closed, "{}", run.text);
    assert!(run.text.contains("cas-7f60-child"), "{}", run.text);
}

#[cfg(unix)]
#[tokio::test]
async fn deleted_epic_target_closes_on_published_default_cas_e8c6() {
    let run = close_finished_epic(true, Some(false)).await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
    let unlanded = close_finished_epic(false, Some(false)).await;
    assert_ne!(unlanded.task.status, TaskStatus::Closed, "{}", unlanded.text);
}

#[cfg(unix)]
#[tokio::test]
async fn stale_local_epic_target_closes_on_published_default_cas_e8c6() {
    let run = close_finished_epic(true, Some(true)).await;
    assert!(!run.is_error, "{}", run.text);
    assert_eq!(run.task.status, TaskStatus::Closed, "{}", run.text);
}

/// cas-04c6: a gone epic branch with nothing recorded to prove stays
/// fail-closed; only anchored, terminal children make it measurable.
#[test]
fn cas_7f60_gone_branch_needs_anchored_terminal_children() {
    let anchored = |id: &str| {
        let mut task = child(id, "lane");
        task.deliverables.factory_branch_anchor = Some("a".repeat(40));
        task
    };
    assert!(!children_prove_delivery(&[]), "no children: nothing to prove");
    assert!(children_prove_delivery(&[anchored("cas-a")]));
    let mut open = anchored("cas-open");
    open.status = TaskStatus::Open;
    assert!(!children_prove_delivery(&[anchored("cas-a"), open]), "open child");
    let mut unanchored_code = child("cas-code", "lane");
    unanchored_code.deliverables.files_changed = vec!["child.rs".into()];
    assert!(
        !children_prove_delivery(&[anchored("cas-a"), unanchored_code]),
        "code the gate cannot measure"
    );
    let ops_only = child("cas-ops", "lane");
    assert!(!children_prove_delivery(&[ops_only.clone()]), "no anchor at all");
    assert!(children_prove_delivery(&[anchored("cas-a"), ops_only]));
}
