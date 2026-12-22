//! cas-a047: replays the pulse-card incident's PR-gate logs (runs 47416508714
//! and 47428859503, trimmed) through the daemon's observation, the merge
//! admission check and the shell guard.
use crate::deterministic_red::*;
use crate::ui::factory::daemon::runtime::ci_watch::{self, CiRun, DeliveryPrObservation};
use crate::ui::factory::daemon::runtime::lifecycle::apply_delivery_pr_observation;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const FIRST: &str = include_str!("../../tests/fixtures/ci_deterministic/pr-gate-47416508714.log");
const LATER: &str = include_str!("../../tests/fixtures/ci_deterministic/pr-gate-47428859503.log");
const BRANCH: &str = "epic/epic-agency-mode-roster-opportunities-brief-assess-cas-e1da";

pub struct Logs(pub HashMap<u64, String>);

impl FailedLogSource for Logs {
    fn failed_run_log(&self, run_id: u64) -> Result<Option<String>, String> {
        Ok(self.0.get(&run_id).cloned())
    }
}

fn run(id: u64, branch: &str, conclusion: &str) -> CiRun {
    serde_json::from_value(serde_json::json!({
        "id": id, "name": "PR gate", "head_branch": branch, "head_sha": format!("{id:0>40}"),
        "html_url": format!("https://github.test/runs/{id}"), "status": "completed",
        "conclusion": conclusion, "event": "pull_request",
    }))
    .unwrap()
}

fn project() -> (tempfile::TempDir, PathBuf) {
    let project = tempfile::tempdir().unwrap();
    let root = crate::store::init_cas_dir(project.path()).unwrap();
    crate::store::open_task_store(&root).unwrap().init().unwrap();
    (project, root)
}

/// Observe each run as one poll's `ci_completed` wake would deliver it.
fn observe_runs(root: &Path, logs: &[(u64, &str)]) {
    let transport = Logs(logs.iter().map(|(id, log)| (*id, log.to_string())).collect());
    for (id, _) in logs {
        observe(root, "factory-session", &transport, &[run(*id, BRANCH, "failure")]);
    }
}

fn diagnose_tasks(root: &Path) -> Vec<cas_types::Task> {
    let tasks = crate::store::open_task_store(root).unwrap().list(None).unwrap();
    tasks.into_iter().filter(|task| task.external_ref.as_deref().is_some_and(|r| r.starts_with("ci-deterministic:"))).collect()
}

fn supervisor_decision(root: &Path, task_id: &str, note: &str) {
    use cas_types::{Event, EventEntityType, EventType};
    let event = Event::new(EventType::TaskNoteAdded, EventEntityType::Task, task_id, "decision")
        .with_metadata(serde_json::json!({"note_type": "decision", "supervisor_decision": note}));
    crate::store::open_event_store(root).unwrap().record(&event).unwrap();
}

fn supervisor_wakes(root: &Path) -> usize {
    let rows = crate::store::open_prompt_queue_store(root).unwrap().peek_all(50).unwrap();
    rows.iter().filter(|row| row.target == "supervisor" && row.source.starts_with("lifecycle-wake:ci-deterministic:")).count()
}

fn git(repo: &Path, args: &[&str]) {
    let status = crate::bounded_process::Command::new("git")
        .current_dir(repo)
        .args(["-c", "user.name=cas", "-c", "user.email=cas@test.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

/// A delivery branch off the held branch that changes one file.
fn delivery(repo: &Path, name: &str, path: &str) {
    git(repo, &["checkout", "-q", "-b", name, BRANCH]);
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, name).unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", name]);
    git(repo, &["checkout", "-q", BRANCH]);
}

#[test]
fn identical_consecutive_red_runs_hold_the_branch_until_a_touching_fix_lands() {
    let (_project, root) = project();
    // A repo of its own: `git add -A` in the project dir would commit `.cas`,
    // and checking the held branch back out would delete the store.
    let checkout = tempfile::tempdir().unwrap();
    let repo = checkout.path();
    git(repo, &["init", "-q", "-b", BRANCH]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    delivery(repo, "unrelated", "apps/backend/src/agency/agency.service.ts");
    delivery(repo, "fix", "apps/backend/src/ax/ax.integration.spec.ts");

    observe_runs(&root, &[(47416508714, FIRST)]);
    assert!(active_hold(&root, BRANCH).is_none());

    // The same run seen again, then two more identical reds: one task, one wake.
    observe_runs(&root, &[(47425740975, LATER), (47425740975, LATER), (47428859503, LATER)]);
    let hold = active_hold(&root, BRANCH).unwrap();
    assert_eq!(hold.signature, Signature {
        files: vec![
            "src/ask-pulse/adapt/ask-pulse-adapt.integration.spec.ts".into(),
            "src/ask-pulse/brand-ask.integration.spec.ts".into(),
            "src/ax/ax.integration.spec.ts".into(),
        ],
        panicked_in: vec![],
        first_error: Some(ci_watch::log_text(FIRST.lines().nth(7).unwrap()).trim().to_string()),
    });
    assert_eq!(hold.run_ids, [47416508714, 47425740975, 47428859503]);
    let tasks = diagnose_tasks(&root);
    assert_eq!(tasks.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), [hold.diagnose_task.as_str()]);
    assert_eq!(supervisor_wakes(&root), 1);

    let codes = |refusal: Option<String>| refusal.map(|text| crate::gates::codes_in(&text)).unwrap_or_default();
    let unrelated = || merge_admission(&root, repo, BRANCH, "unrelated", Some("cas-other"));
    assert_eq!(codes(unrelated().err()), ["G-179"]);

    let fix = merge_admission(&root, repo, BRANCH, "fix", Some("cas-other")).unwrap();
    assert_eq!(codes(unrelated().err()), ["G-179"]);

    let mut delivered = cas_types::Task::new("cas-other".into(), "fix".into());
    delivered.status = cas_types::TaskStatus::Closed;
    crate::store::open_task_store_cached(&root).unwrap().add(&delivered).unwrap();
    let land = |branch: &str| {
        git(repo, &["merge", "-q", "--no-ff", "-m", branch, branch]);
        DeliveryPrObservation {
            task_id: delivered.id.clone(), worker: "quiet-heron-97".into(), branch: branch.into(), pr_number: 2834,
            head_sha: git_output(repo, &["rev-parse", branch]).unwrap(), merge_commit: git_output(repo, &["rev-parse", "HEAD"]),
        }
    };
    apply_delivery_pr_observation(&root, &land("unrelated")).unwrap();
    assert!(active_hold(&root, BRANCH).is_some());
    let landed = land("fix");
    assert_eq!(fix.as_deref(), Some(landed.head_sha.as_str()));
    apply_delivery_pr_observation(&root, &landed).unwrap();
    assert!(active_hold(&root, BRANCH).is_none());
    assert_eq!(unrelated(), Ok(None));
}

/// cas-9262: replays main's red runs 49888196512 and 49891197314 (trimmed), a
/// Rust test whose log also echoes an unrelated `::error::` workflow line.
#[test]
fn a_rust_red_admits_a_fix_to_the_panicking_file_or_the_tests_module() {
    const TEST: &str = "workflow_app_tests::worker_lifecycle::a_close_during_a_checkpoint_never_parks_the_task_cas_669fc";
    const MODULE: &str = "cas-cli/src/workflow_app_tests/worker_lifecycle.rs";
    const HELPER: &str = "crates/cas-store/src/test_support.rs";
    let checkout = tempfile::tempdir().unwrap();
    let repo = checkout.path();
    git(repo, &["init", "-q", "-b", BRANCH]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    delivery(repo, "unrelated", "cas-cli/src/workflow_app_tests/qa_batch.rs");
    delivery(repo, "module", MODULE);
    delivery(repo, "helper", HELPER);

    for (panicked_in, admitted) in [(MODULE, &["module"][..]), (HELPER, &["module", "helper"])] {
        let (_project, root) = project();
        let logs = [
            include_str!("../../tests/fixtures/ci_deterministic/fast-validation-49888196512.log"),
            include_str!("../../tests/fixtures/ci_deterministic/fast-validation-49891197314.log"),
        ].map(|log| log.replace(MODULE, panicked_in));
        observe_runs(&root, &[(49888196512, &logs[0]), (49891197314, &logs[1])]);

        assert_eq!(active_hold(&root, BRANCH).unwrap().signature, Signature {
            files: vec![TEST.into()],
            panicked_in: vec![panicked_in.into()],
            first_error: Some(format!("panicked at {panicked_in}:230:112")),
        });
        assert_eq!(diagnose_tasks(&root)[0].title, format!("Diagnose deterministic CI failure on {BRANCH}: {TEST}"));
        for source in ["unrelated", "module", "helper"] {
            let admission = merge_admission(&root, repo, BRANCH, source, Some("cas-other"));
            assert_eq!(admission.is_ok(), admitted.contains(&source), "{panicked_in} {source}: {admission:?}");
        }
    }
}

/// A held project checked out on the held branch, tagged, with local bare
/// `origin` (the CI-watched repository) and `fork` remotes and a pre-push hook
/// that fails.
fn held_checkout() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let (project, root) = project();
    observe_runs(&root, &[(47416508714, FIRST), (47425740975, LATER)]);
    let repo = project.path();
    git(repo, &["init", "-q", "-b", BRANCH]);
    git(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    git(repo, &["tag", "v1"]);
    let hook = repo.join(".git/hooks/pre-push");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let remotes = tempfile::tempdir().unwrap();
    for remote in ["origin", "fork"] {
        let bare = remotes.path().join(remote);
        git(remotes.path(), &["init", "-q", "--bare", bare.to_str().unwrap()]);
        git(repo, &["remote", "add", remote, bare.to_str().unwrap()]);
    }
    (project, remotes, root)
}

fn refusal_codes(root: &Path, cwd: &Path, command: &str) -> Vec<&'static str> {
    shell_refusal(root, cwd, command).map(|text| crate::gates::codes_in(&text)).unwrap_or_default()
}

#[test]
fn a_push_that_writes_the_held_branch_of_the_watched_repo_is_refused() {
    let (project, _remotes, root) = held_checkout();
    let repo = project.path();

    for command in [
        format!("git push origin HEAD:{BRANCH}"),
        "git push -q origin HEAD".into(),
        format!("git push --tags origin HEAD:{BRANCH}"),
        format!("git -c remote.origin.push=HEAD:refs/heads/{BRANCH} push"),
        format!("git push --repo -n origin HEAD:{BRANCH}"),
        "gh run rerun 47425740975 --failed".into(),
    ] {
        assert_eq!(refusal_codes(&root, repo, &command), ["G-179"], "{command}");
    }
    for command in [
        format!("cd {} && git push origin HEAD", repo.display()),
        format!("pushd {} && git push origin HEAD", repo.display()),
        format!("git -C {} push origin HEAD", repo.display()),
    ] {
        assert_eq!(refusal_codes(&root, Path::new("/"), &command), ["G-179"], "{command}");
    }
}

#[test]
fn a_push_ending_in_an_option_that_takes_a_value_is_refused_and_writes_nothing() {
    let (project, remotes, root) = held_checkout();

    let command = format!("git push origin HEAD:{BRANCH} --repo");
    assert_eq!(refusal_codes(&root, project.path(), &command), ["G-179"], "{command}");
    let held = crate::bounded_process::Command::new("git")
        .current_dir(remotes.path().join("origin"))
        .args(["rev-parse", "--verify", "-q", &format!("refs/heads/{BRANCH}")])
        .status()
        .unwrap();
    assert!(!held.success(), "the guard's own probe wrote the held branch");
}

#[test]
fn a_push_that_writes_no_held_branch_of_the_watched_repo_is_allowed() {
    let (project, _remotes, root) = held_checkout();
    let repo = project.path();

    for command in [
        "git push --tags origin".to_string(),
        "git push --tags origin 2>&1".into(),
        format!("git push fork HEAD:{BRANCH}"),
        format!("git push origin HEAD:origin/{BRANCH}"),
    ] {
        assert!(refusal_codes(&root, repo, &command).is_empty(), "{command}");
    }
    git(repo, &["push", "-q", "--no-verify", "origin", BRANCH]);
    assert!(refusal_codes(&root, repo, &format!("git push origin HEAD:{BRANCH}")).is_empty());
}

#[test]
fn a_push_the_guard_cannot_judge_is_refused_while_held() {
    let (project, _remotes, root) = held_checkout();

    for command in ["git push origin \"$TARGET\"", "git push origin `git branch --show-current`", "git push nowhere HEAD"] {
        assert_eq!(refusal_codes(&root, project.path(), command), ["G-179"], "{command}");
    }
}

#[test]
fn identical_consecutive_red_runs_on_main_hold_it() {
    let (project, root) = project();
    git(project.path(), &["init", "-q", "-b", "main"]);
    git(project.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
    let transport = Logs(HashMap::from([(3, FIRST.to_string()), (5, LATER.to_string())]));
    let listing = [run(5, "main", "failure"), run(4, "factory/quiet-heron-97", "failure"), run(3, "main", "failure"), run(2, "main", "success")];

    observe(&root, "factory-session", &transport, &listing);
    observe(&root, "factory-session", &transport, &listing);

    assert_eq!(active_hold(&root, "main").unwrap().run_ids, [3, 5]);
    assert_eq!(diagnose_tasks(&root).len(), 1);
    assert_eq!(supervisor_wakes(&root), 1);
}

#[test]
fn identical_red_runs_on_main_hold_it_when_staging_is_the_integration_branch() {
    let (project, root) = project();
    git(project.path(), &["init", "-q", "-b", "main"]);
    git(project.path(), &["commit", "-q", "--allow-empty", "-m", "base"]);
    std::fs::write(root.join("config.toml"), "[factory]\nepic_base_branch = \"staging\"\n").unwrap();
    let transport = Logs(HashMap::from([(3, FIRST.to_string()), (5, LATER.to_string())]));

    observe(&root, "factory-session", &transport, &[run(5, "main", "failure"), run(3, "main", "failure")]);

    assert_eq!(active_hold(&root, "main").unwrap().run_ids, [3, 5]);
}

#[test]
fn consecutive_red_runs_with_different_failures_do_not_hold() {
    let (_project, root) = project();
    let different = LATER.replace("already exists", "does not exist");

    observe_runs(&root, &[(47416508714, FIRST), (47425740975, different.as_str())]);

    assert!(active_hold(&root, BRANCH).is_none());
    assert!(diagnose_tasks(&root).is_empty());
    assert_eq!(supervisor_wakes(&root), 0);
}

#[test]
fn only_a_live_supervisor_decision_with_a_reason_lifts_the_hold() {
    let (project, root) = project();
    observe_runs(&root, &[(47416508714, FIRST), (47425740975, LATER)]);
    let hold = active_hold(&root, BRANCH).unwrap();
    let merge = || merge_admission(&root, project.path(), BRANCH, "unrelated", Some("cas-other"));
    assert!(merge().is_err());

    let reason = format!("{OVERRIDE_MARKER} fixture fix is in review; land the migration now");
    let store = crate::store::open_task_store(&root).unwrap();
    let mut task = store.get(&hold.diagnose_task).unwrap();
    task.notes = reason.clone();
    store.update(&task).unwrap();
    assert!(merge().is_err());

    supervisor_decision(&root, &hold.diagnose_task, OVERRIDE_MARKER);
    assert!(merge().is_err());

    supervisor_decision(&root, &hold.diagnose_task, &reason);
    assert_eq!(merge(), Ok(None));
    assert_eq!(shell_refusal(&root, project.path(), "gh run rerun 47425740975"), None);
}
