use super::{
    BranchCiState, CI_ADVISORY_POLICY_NOTICE, GhApiOutput,
    admit_branch_ci, require_code_validation,
    authorize_explicit_task_for_system_b_worker,
    declared_system_b_merge_target,
    derive_delivery_supervisor_authority, describe_branch_ci_state, describe_target_push_state,
    describe_target_reconcile, delivery_observation_failure_message,
    is_cas_pattern_worktree, is_factory_style_worktree,
    is_git_worktree, lookup_branch_ci_with, path_is_under, protected_default_branch_pr_error,
    resolve_worktree_merge_cleanup, target_diverged_error, worktree_merge_mcp_error,
};
use crate::worktree::git::{TargetPushOutcome, TargetReconcile};
use crate::worktree::{GitError, WorktreeError};
use std::path::Path;
use tempfile::TempDir;

fn gh_output(success: bool, status: &str, stdout: &[u8], stderr: &str) -> GhApiOutput {
    GhApiOutput {
        success,
        status: status.to_string(),
        stdout: stdout.to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

/// cas-0bc1: a pending-CI merge retry and merge admission decide on the
/// exact commit, so they read its checks as they are now. Only a standing
/// poll may be answered from the shared copy.
#[test]
fn only_standing_polls_may_read_a_shared_check_runs_answer_cas_0bc1() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let dir = env.home().join("gh");
    std::fs::create_dir_all(&dir).unwrap();
    let gh = dir.join("gh");
    crate::test_paths::warm_stub(
        &gh,
        &format!("#!/bin/sh\necho x >> '{d}/calls.log'\ncat '{d}/checks.json'\n", d = dir.display()),
    );
    let publish = |status: &str| {
        std::fs::write(dir.join("checks.json"), format!(r#"{{"check_runs":[{{"status":"{status}"}}]}}"#)).unwrap();
    };
    let calls = || std::fs::read_to_string(dir.join("calls.log")).map_or(0, |log| log.lines().count());
    let sha = "a".repeat(40);
    let status = |output: GhApiOutput| {
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["check_runs"][0]["status"]
            .as_str()
            .unwrap()
            .to_string()
    };

    publish("in_progress");
    assert_eq!(status(super::fetch_branch_ci(&sha, &dir, "org/repo", &gh)), "in_progress");
    publish("completed");
    assert_eq!(status(super::fetch_branch_ci(&sha, &dir, "org/repo", &gh)), "completed");
    assert_eq!(calls(), 2, "an admission read asks GitHub every time");

    env.set("GH_HOST", "enterprise.example");
    let public = super::standing_ci_reads(|| super::fetch_branch_ci(&sha, &dir, "org/repo", &gh));
    assert_eq!(crate::gh_budget::stored_check_runs("org/repo", &sha), Some(public.stdout));
    let mirrored = crate::gh_budget::check_runs_key("org/repo", &sha, &crate::gh_budget::ci_host());
    assert!(crate::gh_budget::remembered(&mirrored, std::time::Duration::from_secs(600)).is_none());
    crate::gh_budget::invalidate(&mirrored);
    publish("in_progress");
    let standing = super::standing_ci_reads(|| super::fetch_branch_ci(&sha, &dir, "org/repo", &gh));
    assert_eq!(status(standing), "completed", "a standing poll shares one answer");
    assert_eq!(calls(), 3);
    assert_eq!(
        status(super::fetch_branch_ci(&sha, &dir, "org/repo", &gh)),
        "in_progress",
        "the scope ended: the next admission read is fresh again",
    );
    assert_eq!(calls(), 4);

    let key = crate::gh_budget::check_runs_key("org/repo", &sha, super::branch_ci::BRANCH_CI_HOST);
    crate::gh_budget::remember(&key, br#"{"check_runs":[{"status":"in_progress"}]}"#);
    let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(9);
    for entry in std::fs::read_dir(env.home().join(".cas/gh-cache")).unwrap().flatten() {
        std::fs::File::options().write(true).open(entry.path()).and_then(|file| file.set_modified(aged)).unwrap();
    }
    publish("completed");
    let read = || super::fetch_branch_ci(&sha, &dir, "org/repo", &gh);
    assert_eq!(status(super::standing_ci_reads(read)), "in_progress");
    let candidate = super::branch_ci::standing_ci_reads_within(super::landing_candidate::CANDIDATE_CI_TTL, read);
    assert_eq!(status(candidate), "completed", "the queue sees a finished candidate run on its next pass");
}

/// cas-cf7d: a parked candidate commit GitHub does not have answered 422
/// to every merge-alert and idle-relay pass, 56 core calls an hour. A
/// standing poll remembers that answer as long as an unfinished one; the
/// next commit, an admission read and any other failure still ask GitHub.
#[cfg(unix)]
#[test]
fn standing_polls_remember_a_commit_github_does_not_have_cas_cf7d() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let dir = env.home().join("gh");
    std::fs::create_dir_all(&dir).unwrap();
    let gh = dir.join("gh");
    let log = dir.join("calls.log");
    // `gh api` prints GitHub's JSON body on stdout and its own line on stderr.
    let sha = "21a246ad2fb5d17da9bcb3b9aa054dfaba6b8d73";
    let next_commit = "b".repeat(40);
    let stub = |body: &str, stderr: &str| {
        crate::test_paths::warm_stub(
            &gh,
            &format!(
                "#!/bin/sh\necho x >> '{log}'\nprintf '%s' '{body}'\nprintf '%s\\n' '{stderr}' >&2\nexit 1\n",
                log = log.display(),
            ),
        );
    };
    let no_commit_body = format!(
        r#"{{"message":"No commit found for SHA: {sha}","documentation_url":"https://docs.github.com/rest/checks/runs#list-check-runs-for-a-git-reference","status":"422"}}"#
    );
    stub(&no_commit_body, &format!("gh: No commit found for SHA: {sha} (HTTP 422)"));
    let calls = || std::fs::read_to_string(&log).map_or(0, |log| log.lines().count());
    let standing = |sha: &str| super::standing_ci_reads(|| super::fetch_branch_ci(sha, &dir, "org/repo", &gh));
    let age_cache = |secs: u64| {
        let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        for entry in std::fs::read_dir(env.home().join(".cas/gh-cache")).unwrap().flatten() {
            let _ = std::fs::File::options().write(true).open(entry.path()).and_then(|file| file.set_modified(aged));
        }
    };

    for _ in 0..5 {
        let state = super::classify_branch_ci_response("factory/w", sha, standing(sha));
        assert!(matches!(state, BranchCiState::MissingCommit { .. }), "{state:?}");
    }
    assert_eq!(calls(), 1, "five passes over a commit GitHub lacks are one read");
    standing(next_commit.as_str());
    assert_eq!(calls(), 2, "a different commit is asked about fresh");
    super::fetch_branch_ci(sha, &dir, "org/repo", &gh);
    assert_eq!(calls(), 3, "an admission read always asks GitHub");
    age_cache(150);
    standing(sha);
    assert_eq!(calls(), 3, "remembered as long as an unfinished answer, past two minutes");
    age_cache(200);
    standing(sha);
    assert_eq!(calls(), 4, "and asked again at three minutes");

    stub("", "gh: Bad Gateway (HTTP 502)");
    let third_commit = "c".repeat(40);
    standing(third_commit.as_str());
    standing(third_commit.as_str());
    assert_eq!(calls(), 6, "any other failure is asked again every pass");
}

#[test]
fn delivery_observation_failure_names_idempotent_merge_recovery() {
    let message = delivery_observation_failure_message(
        "factory/worker",
        "cas-8045",
        "database is locked",
    );

    assert!(message.contains("database is locked"), "{message}");
    assert!(
        message.contains("worktree_merge id=factory/worker task_id=cas-8045"),
        "the recovery action must identify the exact delivery: {message}"
    );
}

#[cfg(unix)]
fn delivery_ci_fixture(code: bool, conclusion: Option<&str>) -> (TempDir, String, String) {
    let code_response = serde_json::json!({"check_runs": [{
        "name": "Scoped Validation (factory/PR)",
        "status": if conclusion.is_some() { "completed" } else { "in_progress" },
        "conclusion": conclusion,
        "html_url": "https://github.com/acme/cas/actions/runs/100"
    }]})
    .to_string();
    delivery_ci_fixture_with(code, &code_response, "")
}

/// `extra_cases` adds shell `case` arms to the fake gh, before its refusal.
#[cfg(unix)]
pub(super) fn delivery_ci_fixture_with(
    code: bool,
    code_response: &str,
    extra_cases: &str,
) -> (TempDir, String, String) {
    let temp = TempDir::new().unwrap();
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(temp.path())
            .args([
                "-c",
                "user.name=CI fixture",
                "-c",
                "user.email=ci@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["remote", "add", "origin", "https://github.com/acme/cas.git"]);
    std::fs::write(temp.path().join("README.md"), "base\n").unwrap();
    std::fs::write(temp.path().join("base.rs"), "// already integrated\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    git(&["switch", "-qc", "factory/ci-fixture"]);
    if code {
        std::fs::write(temp.path().join("validate.sh"), "exit 0\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "code delivery"]);
    }
    let code_sha = git(&["rev-parse", "HEAD"]);
    std::fs::write(temp.path().join("README.md"), "docs tip\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "docs tip"]);
    let tip = git(&["rev-parse", "HEAD"]);
    let docs_response = r#"{"check_runs":[{"name":"Docs Lint","status":"completed","conclusion":"success"},{"name":"Scoped Validation (factory/PR)","status":"completed","conclusion":"skipped"}]}"#;
    let fake_gh = temp.path().join("gh-fixture");
    crate::test_paths::warm_stub(&fake_gh, &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\nprintf '%s\\n' \"$4\" >> gh-requests.log\ncase \"$4\" in\n*/{code_sha}/check-runs) cat <<'JSON'\n{code_response}\nJSON\n;;\n*/{tip}/check-runs) cat <<'JSON'\n{docs_response}\nJSON\n;;\n{extra_cases}*) exit 97 ;;\nesac\n"
    ));
    (temp, code_sha, tip)
}

/// cas-5ea7: an eligible fast-lane tip is admitted on its merge checks
/// alone, so a red backend job on a frontend-only PR no longer refuses it,
/// while a red merge check still does.
#[cfg(unix)]
#[test]
fn fast_lane_admits_on_its_merge_checks_alone_cas_5ea7() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let lane = crate::fast_lane::FastLaneConfig {
        enabled: true,
        paths: vec!["**".into()],
        merge_checks: vec!["PR gate".into()],
        ..Default::default()
    };
    let run = |id: u64, name: &str, conclusion: &str| serde_json::json!({
        "id": id, "name": name, "status": "completed", "conclusion": conclusion,
        "html_url": format!("https://github.com/acme/cas/actions/runs/{id}/job/1"),
    });
    for (gate, expected_green) in [("success", true), ("failure", false)] {
        let checks = serde_json::json!({"check_runs": [
            run(1, "PR gate", gate),
            run(2, "PostgreSQL contracts", "failure"),
        ]});
        let (repo, code_sha, _tip) = delivery_ci_fixture_with(true, &checks.to_string(), "");
        env.set(crate::github_issue_attach::GH_BIN_ENV, repo.path().join("gh-fixture"));
        let normal = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        let BranchCiState::Red { job: Some(job), .. } = &normal else {
            panic!("{normal:?}")
        };
        assert!(
            admit_branch_ci(&normal)
                .expect_err("red CI refuses")
                .contains(job.as_str())
        );
        let state = super::fast_lane_ci(&lane, &code_sha, repo.path()).expect("GitHub readable").state;
        if expected_green {
            assert!(
                matches!(&state, BranchCiState::Green { test_checks, .. } if test_checks == &["PR gate".to_string()]),
                "{state:?}"
            );
            assert_eq!(admit_branch_ci(&state), Ok(()));
        } else {
            let BranchCiState::Red { job: Some(job), .. } = &state else {
                panic!("{state:?}")
            };
            assert_eq!(job, &lane.merge_checks[0]);
            assert!(
                admit_branch_ci(&state)
                    .expect_err("red gate refuses")
                    .contains(job.as_str())
            );
        }
    }
}

/// A docs tip can reuse completed code evidence. With only cancelled code
/// checks the merge stays pending until the replacement supplies a verdict.
#[cfg(unix)]
#[test]
fn cancelled_code_run_under_a_green_docs_tip_waits_for_validation() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let job = |name: &str, status: &str, conclusion: Option<&str>| serde_json::json!({
        "name": name, "status": status, "conclusion": conclusion,
        "html_url": "https://github.com/acme/cas/actions/runs/100/job/1"
    });
    let validated = job("Scoped Validation (factory/PR)", "completed", Some("success"));
    let lingering = job("Scoped Validation (fast)", "in_progress", None);
    let cancelled = job("Scoped Validation (factory/PR)", "completed", Some("cancelled"));
    for (jobs, workflow_conclusion, expected) in [
        // The incident: one job passed; GitHub still lists another as running.
        (vec![validated.clone(), lingering.clone()], "\"cancelled\"", "green"),
        (vec![cancelled], "\"cancelled\"", "replacement"),
        (vec![lingering.clone()], "\"cancelled\"", "replacement"),
        // That job's own run is still going, so this is genuinely pending.
        (vec![validated, lingering], "null", "pending"),
    ] {
        let (repo, code_sha, _tip) = delivery_ci_fixture_with(
            true,
            &serde_json::json!({"check_runs": jobs}).to_string(),
            &format!("*/actions/runs/100) printf '%s\\n' '{{\"conclusion\":{workflow_conclusion}}}' ;;\n"),
        );
        env.set(crate::github_issue_attach::GH_BIN_ENV, repo.path().join("gh-fixture"));

        let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        match expected {
            "green" => {
                assert!(matches!(&state, BranchCiState::Green { sha, .. } if *sha == code_sha), "{state:?}");
                assert_eq!(admit_branch_ci(&state), Ok(()));
            }
            "replacement" => {
                assert!(matches!(state, BranchCiState::CodePending { waiting_for_rerun: true, .. }));
                assert!(admit_branch_ci(&state).is_err());
            }
            _ => {
                assert!(matches!(state, BranchCiState::CodePending { .. }));
                assert!(admit_branch_ci(&state).is_err());
            }
        }
    }
}

/// cas-f9bf: pushing a docs tip cancels the code commit's lane run while the
/// tip's own run is still starting. The auto-retry rebinds to that newer run
/// and keeps waiting. With no newer run it still stops.
#[cfg(unix)]
#[test]
fn retry_rebinds_to_the_tip_run_that_cancelled_the_watched_run_cas_f9bf() {
    use crate::factory_ci_retry::CiStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let cancelled = serde_json::json!({"check_runs": [{
        "id": 501, "name": "Scoped Validation (factory/PR)", "status": "completed", "conclusion": "cancelled",
        "html_url": "https://github.com/acme/cas/actions/runs/41910660428/job/1",
    }]}).to_string();
    let (repo, code_sha, tip) = delivery_ci_fixture_with(true, &cancelled, "");
    let fake_gh = repo.path().join("gh-fixture");
    let green = r#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"success"}]}"#;
    let docs_green = r#"{"check_runs":[{"name":"Docs Lint","status":"completed","conclusion":"success"}]}"#;
    // An earlier green code run cannot clear a pending or red docs tip.
    for (tip_response, code_response, expected) in [
        (r#"{"check_runs":[{"name":"Docs Lint","status":"in_progress","conclusion":null}]}"#, green, CiStatus::Pending),
        (r#"{"check_runs":[{"name":"Docs Lint","status":"completed","conclusion":"failure"}]}"#, green, CiStatus::Red { sha: tip.clone(), detail: None }),
        (docs_green, green, CiStatus::Green { sha: tip.clone() }),
        (docs_green, r#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"failure"}]}"#, CiStatus::Red { sha: code_sha.clone(), detail: None }),
        (r#"{"check_runs":[{"name":"Classify CI diff","status":"in_progress","conclusion":null,"html_url":"https://github.com/acme/cas/actions/runs/41910920188/job/2"}]}"#, cancelled.as_str(), CiStatus::Pending),
        (r#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"failure"}]}"#, cancelled.as_str(), CiStatus::Red { sha: tip.clone(), detail: None }),
        (r#"{"check_runs":[]}"#, r#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"failure"}]}"#, CiStatus::Red { sha: code_sha.clone(), detail: None }),
        // cas-fef6: no newer run; the armed retry gets the run to re-run.
        (r#"{"check_runs":[]}"#, cancelled.as_str(), CiStatus::Cancelled { sha: code_sha.clone(), repo: "acme/cas".into(), runs: vec!["41910660428".into()], checks: vec![501] }),
    ] {
        crate::test_paths::warm_stub(&fake_gh, &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\ncase \"$4\" in\n*/{code_sha}/check-runs) printf '%s\\n' '{code_response}' ;;\n*/{tip}/check-runs) printf '%s\\n' '{tip_response}' ;;\n*) exit 97 ;;\nesac\n"
        ));
        env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
        let watched = if code_response == green || tip_response == docs_green { &tip } else { &code_sha };
        assert_eq!(super::retry_ci_status(None, None, &tip, "main", repo.path(), watched), expected, "tip CI: {tip_response}");
    }
}

/// cas-ce88: every armed pending-CI retry asked GitHub about its commit on
/// every 30 s pass, 750 core calls an hour at the Dec 4 peak. While CI runs,
/// forty passes are one read, and a finished commit is read once more fresh
/// before the retry acts on it.
#[cfg(unix)]
#[test]
fn pending_ci_retry_passes_share_one_checks_read_cas_ce88() {
    use crate::factory_ci_retry::CiStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    env.set("CAS_TEST_GH_BUDGET", "1");
    let (repo, _code_sha, tip) = delivery_ci_fixture_with(false, "", "");
    let fake_gh = repo.path().join("gh-fixture");
    let checks = repo.path().join("checks.json");
    let log = repo.path().join("calls.log");
    crate::test_paths::warm_stub(&fake_gh, &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\necho x >> '{log}'\ncat '{checks}'\n",
        log = log.display(),
        checks = checks.display(),
    ));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    let reads = || std::fs::read_to_string(&log).map_or(0, |log| log.lines().count());
    let status = || super::retry_ci_status(None, None, &tip, "main", repo.path(), &tip);
    let age_cache = |secs: u64| {
        let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        for entry in std::fs::read_dir(env.home().join(".cas/gh-cache")).unwrap().flatten() {
            let _ = std::fs::File::options().write(true).open(entry.path()).and_then(|file| file.set_modified(aged));
        }
    };

    std::fs::write(&checks, r#"{"check_runs":[{"name":"Docs Lint","status":"in_progress","conclusion":null}]}"#).unwrap();
    for _ in 0..40 {
        assert_eq!(status(), CiStatus::Pending);
    }
    assert_eq!(reads(), 1, "forty passes while CI runs share one read");
    age_cache(150);
    assert_eq!(status(), CiStatus::Pending);
    assert_eq!(reads(), 1, "an unfinished answer is shared past two minutes");
    age_cache(200);
    assert_eq!(status(), CiStatus::Pending);
    assert_eq!(reads(), 2, "and read again once it is three minutes old");

    // CI finishes and the CI watch drops the shared answer: the pass reads
    // the new answer, then the retry confirms it fresh before acting.
    std::fs::write(&checks, r#"{"check_runs":[{"name":"Docs Lint","status":"completed","conclusion":"success"}]}"#).unwrap();
    crate::gh_budget::invalidate(&crate::gh_budget::check_runs_key("acme/cas", &tip, "github.com"));
    assert_eq!(status(), CiStatus::Green { sha: tip.clone() });
    assert_eq!(reads(), 4);
}

#[cfg(unix)]
#[test]
fn displaced_heavy_slot_job_does_not_cancel_a_green_lane_cas_7dd2d() {
    use crate::factory_ci_retry::CiStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let incident: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../../cas-cli/tests/fixtures/ci_displaced_job/run-47460159236-check-runs.json"
    )).unwrap();
    let mut fan_in_cancelled = incident.clone();
    for check in fan_in_cancelled["check_runs"].as_array_mut().unwrap() {
        match check["name"].as_str().unwrap() {
            "Full lane / Fast Validation — suite archive build (heavy slot)" => check["conclusion"] = "skipped".into(),
            "Full lane / Fast Validation" => check["conclusion"] = "cancelled".into(),
            _ => {}
        }
    }
    for (checks, green) in [
        (incident, true),
        (fan_in_cancelled, false),
    ] {
        let (repo, code_sha, _tip) = delivery_ci_fixture_with(true, &checks.to_string(), "");
        env.set(crate::github_issue_attach::GH_BIN_ENV, repo.path().join("gh-fixture"));
        let state = super::lookup_branch_ci(&code_sha, "main", repo.path()).state;
        assert_eq!(admit_branch_ci(&state).is_ok(), green, "{state:?}");
        let status = super::retry_ci_status(None, None, &code_sha, "main", repo.path(), &code_sha);
        let expected = if green { CiStatus::Green { sha: code_sha.clone() } } else {
            CiStatus::Cancelled {
                sha: code_sha, repo: "acme/cas".into(), runs: vec!["47460159236".into()], checks: vec![145498159701],
            }
        };
        assert_eq!(status, expected);
    }
}

#[cfg(unix)]
#[test]
fn cancelled_slot_probe_run_is_not_code_ci_cas_631a() {
    use crate::factory_ci_retry::CiStatus;
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let run = |id: u64, name: &str, conclusion: &str, workflow: u64| serde_json::json!({
        "id": id, "name": name, "status": "completed", "conclusion": conclusion,
        "html_url": format!("https://github.com/acme/cas/actions/runs/{workflow}/job/{id}"),
    });
    let probe = "*/actions/workflows/mac-ci-runner-probe.yml/runs*) printf '%s\\n' '{\"workflow_runs\":[{\"id\":48715719319}]}' ;;\n";
    for (ci, green) in [("success", true), ("cancelled", false)] {
        let checks = serde_json::json!({"check_runs": [
            run(1, "Scoped Validation (factory/PR)", ci, 48713961054),
            run(2, "Linux CI slot probe 1", "cancelled", 48715719319),
            run(3, "Linux CI slot probe 2", "cancelled", 48715719319),
        ]});
        let (repo, code_sha, _tip) = delivery_ci_fixture_with(true, &checks.to_string(), probe);
        env.set(crate::github_issue_attach::GH_BIN_ENV, repo.path().join("gh-fixture"));
        let state = super::lookup_branch_ci(&code_sha, "main", repo.path()).state;
        assert_eq!(admit_branch_ci(&state).is_ok(), green, "{state:?}");
        let status = super::retry_ci_status(None, None, &code_sha, "main", repo.path(), &code_sha);
        let expected = if green { CiStatus::Green { sha: code_sha.clone() } } else {
            CiStatus::Cancelled { sha: code_sha, repo: "acme/cas".into(), runs: vec!["48713961054".into()], checks: vec![1] }
        };
        assert_eq!(status, expected);
    }
}

/// GH #2958: a code tip whose complete check page is a finished deployment
/// preview gets the empty list's advisory. Every less conclusive page refuses.
#[cfg(unix)]
#[test]
fn finished_preview_alone_is_advisory_and_inconclusive_checks_refuse_gh_2958() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let check = |id: u64, name: Option<&str>, conclusion: Option<&str>| serde_json::json!({
        "id": id, "name": name, "status": if conclusion.is_some() { "completed" } else { "in_progress" },
        "conclusion": conclusion, "html_url": format!("https://github.com/acme/cas/actions/runs/48715719319/job/{id}"),
    });
    let preview = serde_json::json!({"id": 1, "name": "Vercel Preview Comments", "app": {"slug": "vercel"},
        "status": "completed", "conclusion": "success"});
    let probe = "*/actions/workflows/mac-ci-runner-probe.yml/runs*) printf '%s\\n' '{\"workflow_runs\":[{\"id\":48715719319}]}' ;;\n";
    for (case, other, total, admitted) in [
        ("preview alone", None, Some(1), true),
        ("filtered slot probe", Some(check(2, Some("Linux CI slot probe 1"), Some("cancelled"))), Some(2), true),
        ("partial page", None, Some(101), false),
        ("no page total", None, None, false),
        ("skipped Full lane", Some(check(2, Some("Full lane"), Some("skipped"))), Some(2), false),
        ("unnamed success", Some(check(2, None, Some("success"))), Some(2), false),
        ("unfinished check", Some(check(2, Some("Vercel"), None)), Some(2), false),
        ("skipped tests", Some(check(2, Some("Frontend Vitest"), Some("skipped"))), Some(2), false),
    ] {
        let mut page = serde_json::json!({"check_runs": [preview.clone()]});
        page["check_runs"].as_array_mut().unwrap().extend(other);
        if let Some(total) = total { page["total_count"] = total.into(); }
        let (repo, code_sha, _) = delivery_ci_fixture_with(true, &page.to_string(), probe);
        env.set(crate::github_issue_attach::GH_BIN_ENV, repo.path().join("gh-fixture"));
        let state = super::lookup_branch_ci(&code_sha, "main", repo.path()).state;
        assert_eq!(admit_branch_ci(&state).is_ok(), admitted, "{case}: {state:?}");
        let receipt = describe_branch_ci_state(&code_sha, &state);
        assert!(!receipt.contains("CI state: green"), "{case}: {receipt}");
        if admitted {
            assert!(receipt.contains("Admission path: code CI receipt unconfirmed (advisory)"), "{case}: {receipt}");
            assert!(receipt.contains("observed: Vercel Preview Comments."), "{case}: {receipt}");
        }
    }
}

/// A target-sync merge can contain code in its first-parent diff even
/// though the lane delivers only documentation relative to that target.
#[cfg(unix)]
#[test]
fn docs_fix_after_red_target_sync_checks_current_green_tip_cas_4dd2() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, _) = delivery_ci_fixture(false, None);
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(repo.path())
            .args(["-c", "user.name=CI fixture", "-c", "user.email=ci@example.test"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["switch", "main"]);
    std::fs::write(repo.path().join("base.rs"), "// target code advanced\n").unwrap();
    git(&["add", "base.rs"]);
    git(&["commit", "-qm", "advance merge target"]);
    git(&["switch", "factory/ci-fixture"]);
    git(&["merge", "--no-ff", "main", "-m", "sync target before docs fix"]);
    let red_tip = git(&["rev-parse", "HEAD"]);
    let fake_gh = repo.path().join("gh-fixture");
    let red = serde_json::json!({"check_runs": [{
        "name": "Classify CI diff", "status": "completed", "conclusion": "failure"
    }]}).to_string();
    crate::test_paths::warm_stub(&fake_gh, &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\nprintf '%s\\n' '{red}'\n"
    ));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    let before = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
    assert!(matches!(before, BranchCiState::Red { ref sha, .. } if sha == &red_tip), "{before:?}");
    assert!(admit_branch_ci(&before).is_err());

    std::fs::write(repo.path().join("README.md"), "fixed release announcement\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-qm", "fix documentation lint"]);
    let fixed_tip = git(&["rev-parse", "HEAD"]);
    let green = serde_json::json!({"check_runs": [
        {"name": "Docs Lint", "status": "completed", "conclusion": "success"},
        {"name": "Scoped Validation (factory/PR)", "status": "completed", "conclusion": "skipped"}
    ]}).to_string();
    crate::test_paths::warm_stub(&fake_gh, &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\nprintf '%s\\n' \"$4\" >> fixed-requests.log\ncase \"$4\" in\n*/{fixed_tip}/check-runs) printf '%s\\n' '{green}' ;;\n*/{red_tip}/check-runs) printf '%s\\n' '{red}' ;;\n*) exit 97 ;;\nesac\n"
    ));
    let after = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
    assert!(matches!(&after, BranchCiState::Green { sha, .. } if sha == &fixed_tip),
        "a superseded target-sync failure must not gate the fixed docs tip: {after:?}");
    assert_eq!(admit_branch_ci(&after), Ok(()));
    let requests = std::fs::read_to_string(repo.path().join("fixed-requests.log")).unwrap();
    assert_eq!(requests.lines().count(), 1, "{requests}");
    assert!(requests.contains(&fixed_tip), "{requests}");

    // An ours-strategy merge discards a target code edit. It must still
    // require code CI even though its first-parent tree is unchanged.
    git(&["switch", "main"]);
    std::fs::write(repo.path().join("base.rs"), "// required target fix\n").unwrap();
    git(&["add", "base.rs"]);
    git(&["commit", "-qm", "target code fix"]);
    git(&["switch", "factory/ci-fixture"]);
    git(&["merge", "--no-ff", "-s", "ours", "main", "-m", "discard target fix"]);
    let resolution_tip = git(&["rev-parse", "HEAD"]);
    assert_eq!(
        super::delivery_ci_commit("factory/ci-fixture", "main", repo.path()).unwrap(),
        (resolution_tip.clone(), Some(resolution_tip)),
        "discarding target code must not be classified as documentation"
    );
}

/// Incident shape: lane-owned embedded skill edits, a target sync whose
/// classifier fails before validation, then a successful docs-only repair.
#[cfg(unix)]
#[test]
fn lane_code_classifier_failure_is_unconfirmed_after_docs_fix_cas_4dd2() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, _) = delivery_ci_fixture(false, None);
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(repo.path())
            .args(["-c", "user.name=CI fixture", "-c", "user.email=ci@example.test"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let skill = repo.path().join("cas-cli/src/builtins/skills/worker/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    for content in ["worker rules\n", "worker rules with test hygiene\n"] {
        std::fs::write(&skill, content).unwrap();
        git(&["add", "cas-cli/src/builtins"]);
        git(&["commit", "-qm", "lane-owned embedded skill change"]);
    }
    git(&["switch", "main"]);
    std::fs::write(repo.path().join("base.rs"), "// target code advanced\n").unwrap();
    git(&["add", "base.rs"]);
    git(&["commit", "-qm", "advance target"]);
    git(&["switch", "factory/ci-fixture"]);
    git(&["merge", "--no-ff", "main", "-m", "sync target"]);
    let sync_tip = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join("README.md"), "repair announcement lint\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-qm", "docs repair"]);
    let docs_tip = git(&["rev-parse", "HEAD"]);
    let classifier_url = "https://github.com/acme/cas/actions/runs/100/job/1";
    let fake_gh = repo.path().join("gh-fixture");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    for (classifier, validation, expected) in [
        ("failure", "skipped", "unconfirmed"),
        ("skipped", "skipped", "unconfirmed"),
        ("failure", "failure", "red"),
        ("failure", "in_progress", "pending"),
        ("failure", "success", "red"),
    ] {
        let code_response = serde_json::json!({"check_runs": [
            {"name": "Classify CI diff", "status": "completed", "conclusion": classifier,
             "html_url": classifier_url},
            {"name": "Scoped Validation (factory/PR)",
             "status": if validation == "in_progress" { "in_progress" } else { "completed" },
             "conclusion": if validation == "in_progress" { None } else { Some(validation) }},
            {"name": "Scoped Validation (fast)", "status": "completed", "conclusion": "skipped"},
            {"name": "Full lane", "status": "completed", "conclusion": "skipped"},
            {"name": "Docs Lint", "status": "completed", "conclusion": "skipped"}
        ]}).to_string();
        let docs_response = serde_json::json!({"check_runs": [
            {"name": "Classify CI diff", "status": "completed", "conclusion": "success"},
            {"name": "Docs Lint", "status": "completed", "conclusion": "success"},
            {"name": "Scoped Validation (factory/PR)", "status": "completed", "conclusion": "skipped"}
        ]}).to_string();
        crate::test_paths::warm_stub(&fake_gh, &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\ncase \"$4\" in\n*/{docs_tip}/check-runs) printf '%s\\n' '{docs_response}' ;;\n*/{sync_tip}/check-runs) printf '%s\\n' '{code_response}' ;;\n*) exit 97 ;;\nesac\n"
        ));
        let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        match expected {
            "unconfirmed" => {
                assert!(matches!(&state, BranchCiState::UnvalidatedCode { sha, .. } if sha == &sync_tip), "{state:?}");
                let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
                let refusal = admit_branch_ci(&state).unwrap_err();
                for text in [&receipt, &refusal] {
                    assert!(text.contains(classifier_url), "{text}");
                }
            }
            "pending" => {
                assert!(matches!(state, BranchCiState::CodePending { .. }));
                assert!(admit_branch_ci(&state).is_err());
            }
            _ => assert!(matches!(state, BranchCiState::Red { .. }), "{state:?}"),
        }
    }
}

#[cfg(unix)]
#[test]
fn docs_tip_cannot_mask_red_or_pending_delivery_code_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    for conclusion in [Some("failure"), None] {
        let (repo, code_sha, tip) = delivery_ci_fixture(true, conclusion);
        env.set(
            crate::github_issue_attach::GH_BIN_ENV,
            repo.path().join("gh-fixture"),
        );
        let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        assert!(admit_branch_ci(&state).is_err(), "{state:?}");
        assert_eq!(matches!(state, BranchCiState::Red { .. }), conclusion.is_some());
        let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
        assert!(
            receipt.contains(&format!("CI SHA: {code_sha}")),
            "{receipt}"
        );
        assert!(!receipt.contains(&format!("CI SHA: {tip}")), "{receipt}");
    }
}

#[cfg(unix)]
#[test]
fn pure_docs_delivery_is_admitted_on_docs_lint_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, tip) = delivery_ci_fixture(false, None);
    env.set(
        crate::github_issue_attach::GH_BIN_ENV,
        repo.path().join("gh-fixture"),
    );
    let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
    assert_eq!(admit_branch_ci(&state), Ok(()));
    let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
    assert!(receipt.contains("CI state: green"), "{receipt}");
    assert!(receipt.contains("passed: Docs Lint"), "{receipt}");
    assert!(receipt.contains(&format!("CI SHA: {tip}")), "{receipt}");
}

#[cfg(unix)]
#[test]
fn docs_tip_receipt_names_successful_delivery_code_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, code_sha, _) = delivery_ci_fixture(true, Some("success"));
    env.set(
        crate::github_issue_attach::GH_BIN_ENV,
        repo.path().join("gh-fixture"),
    );
    let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
    assert_eq!(admit_branch_ci(&state), Ok(()));
    let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
    assert!(
        receipt.contains(&format!("CI SHA: {code_sha}")),
        "{receipt}"
    );
    assert!(receipt.contains("passed: Scoped Validation"), "{receipt}");
}

#[cfg(unix)]
#[test]
fn docs_tip_cannot_mask_missing_or_docs_only_code_ci_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    for response in [
        r#"{"check_runs":[]}"#,
        r#"{"check_runs":[{"name":"Docs Lint","status":"completed","conclusion":"success"},{"name":"Scoped Validation (fast)","status":"completed","conclusion":"skipped"}]}"#,
    ] {
        let (repo, code_sha, _) = delivery_ci_fixture(true, Some("success"));
        let fake_gh = repo.path().join("gh-fixture");
        crate::test_paths::warm_stub(&fake_gh, &format!("#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\ncat <<'JSON'\n{response}\nJSON\n"));
        env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
        let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        if response.contains("Docs Lint") {
            let refusal = admit_branch_ci(&state).unwrap_err();

            assert!(refusal.contains(&code_sha), "{refusal}");
        } else {
            assert_eq!(admit_branch_ci(&state), Ok(()));
            let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
            assert!(
                receipt.contains(&format!("code validation not confirmed for {code_sha}")),
                "{receipt}"
            );
            assert!(!receipt.contains("CI state: green"), "{receipt}");
        }
    }
}

/// Incident shape: code commits, then changelog-only commits pushed with
/// them. CI runs on pushed tips only, so the latest code commit has no runs
/// of its own; the newest run that includes it decides. Advisory remains
/// only when no run covers the code anywhere.
#[cfg(unix)]
#[test]
fn code_without_own_runs_follows_the_newest_covering_run_cas_e0509() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, _) = delivery_ci_fixture(false, None);
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(repo.path())
            .args(["-c", "user.name=CI fixture", "-c", "user.email=ci@example.test"])
            .args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let commit = |path: &str, message: &str| {
        std::fs::write(repo.path().join(path), format!("{message}\n")).unwrap();
        git(&["add", path]);
        git(&["commit", "-qm", message]);
        git(&["rev-parse", "HEAD"])
    };
    commit("store.rs", "delete the dead store");
    let code_sha = commit("search.rs", "delete the dead search modules");
    let mid = commit("CHANGELOG.md", "note the removal");
    let tip = commit("CHANGELOG.md", "reword the note");
    let pending = r#"{"check_runs":[{"name":"Classify CI diff","status":"in_progress","conclusion":null,"html_url":"https://github.com/acme/cas/actions/runs/7"}]}"#;
    let docs_only = r#"{"check_runs":[{"name":"Classify CI diff","status":"completed","conclusion":"success"},{"name":"Docs Lint","status":"completed","conclusion":"success"},{"name":"Scoped Validation (factory/PR)","status":"completed","conclusion":"skipped"}]}"#;
    let none = r#"{"check_runs":[]}"#;
    // A failed tip lookup must not hide an earlier covering run either.
    let outage = "outage";
    let fake_gh = repo.path().join("gh-fixture");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    for (tip_runs, mid_runs, expected) in [
        (pending, none, "pending"),
        (docs_only, none, "unvalidated"),
        (none, pending, "pending"),
        (outage, pending, "pending"),
        (outage, none, "unvalidated"),
        (none, none, "advisory"),
    ] {
        let tip_arm = if tip_runs == outage {
            "echo 'HTTP 502: Bad Gateway' >&2; exit 1".to_string()
        } else {
            format!("printf '%s\\n' '{tip_runs}'")
        };
        crate::test_paths::warm_stub(&fake_gh, &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\ncase \"$4\" in\n*/{tip}/check-runs) {tip_arm} ;;\n*/{mid}/check-runs) printf '%s\\n' '{mid_runs}' ;;\n*) printf '%s\\n' '{none}' ;;\nesac\n"
        ));
        let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        match expected {
            "pending" => {
                assert!(matches!(state, BranchCiState::Pending { .. } | BranchCiState::CodePending { .. }), "{state:?}");
                assert!(admit_branch_ci(&state).is_err());
            }
            "unvalidated" => {
                assert!(matches!(state, BranchCiState::UnvalidatedCode { .. }), "{state:?}");
                assert!(admit_branch_ci(&state).is_err());
            }
            "advisory" => {
                assert!(matches!(state, BranchCiState::CodeValidationUnconfirmed { .. }), "{state:?}");
                assert_eq!(admit_branch_ci(&state), Ok(()));
                let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
                assert!(receipt.contains(&code_sha), "{receipt}");
            }
            _ => unreachable!(),
        }
    }
}

#[cfg(unix)]
#[test]
fn multi_commit_push_uses_tip_code_ci_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, code_sha, tip) = delivery_ci_fixture(true, Some("success"));
    let fake_gh = repo.path().join("gh-fixture");
    crate::test_paths::warm_stub(&fake_gh, &format!(
        "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\nprintf '%s\\n' \"$4\" >> gh-requests.log\ncase \"$4\" in\n*/{tip}/check-runs) printf '%s\\n' '{{\"check_runs\":[{{\"name\":\"Scoped Validation\",\"status\":\"completed\",\"conclusion\":\"success\"}}]}}' ;;\n*/{code_sha}/check-runs) printf '%s\\n' '{{\"check_runs\":[]}}' ;;\n*) exit 97 ;;\nesac\n"
    ));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
    assert_eq!(admit_branch_ci(&state), Ok(()));
    let receipt = describe_branch_ci_state("factory/ci-fixture", &state);
    assert!(receipt.contains("CI state: green"), "{receipt}");
    assert!(receipt.contains(&format!("CI SHA: {tip}")), "{receipt}");
    let requests = std::fs::read_to_string(repo.path().join("gh-requests.log")).unwrap();
    assert_eq!(requests.lines().count(), 1, "{requests}");
    assert!(requests.contains(&tip), "{requests}");
}

#[cfg(unix)]
#[test]
fn docs_tip_over_docs_only_code_ci_is_refused_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, code_sha, _) = delivery_ci_fixture(true, Some("success"));
    let fake_gh = repo.path().join("gh-fixture");
    crate::test_paths::warm_stub(&fake_gh, "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{\"nameWithOwner\":\"acme/cas\"}'; exit 0; fi\nprintf '%s\\n' '{\"check_runs\":[{\"name\":\"Docs Lint\",\"status\":\"completed\",\"conclusion\":\"success\"},{\"name\":\"Scoped Validation\",\"status\":\"completed\",\"conclusion\":\"skipped\"}]}'\n");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
    let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
    let refusal = admit_branch_ci(&state).unwrap_err();

    assert!(refusal.contains(&code_sha), "{refusal}");
}

#[cfg(unix)]
#[test]
fn missing_commit_ci_refuses_before_code_fallback_cas_e718() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, code_sha, tip) = delivery_ci_fixture(true, Some("success"));
    let fake_gh = repo.path().join("gh-fixture");
    for error in ["HTTP 422: No commit found for SHA", "HTTP 404: Not Found"] {
        crate::test_paths::warm_stub(&fake_gh, &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/cas\"}}'; exit 0; fi\ncase \"$4\" in\n*/{tip}/check-runs) printf '%s\\n' '{error}' >&2; exit 1 ;;\n*/{code_sha}/check-runs) printf '%s\\n' '{{\"check_runs\":[{{\"name\":\"Scoped Validation\",\"status\":\"completed\",\"conclusion\":\"success\"}}]}}' ;;\n*) exit 97 ;;\nesac\n"
        ));
        env.set(crate::github_issue_attach::GH_BIN_ENV, &fake_gh);
        let state = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path()).state;
        let refusal = admit_branch_ci(&state).expect_err("an unpushed tip cannot use an older green code receipt");
        assert!(refusal.contains("[G-107]") && refusal.contains(&tip), "{refusal}");
    }
}

#[cfg(unix)]
#[test]
fn moved_origin_with_upstream_uses_canonical_ci_and_refuses_red_cas_28c8() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, tip) = delivery_ci_fixture(true, Some("success"));
    for args in [
        [
            "remote",
            "set-url",
            "origin",
            "https://github.com/pippenz/cas.git",
        ],
        [
            "remote",
            "add",
            "upstream",
            "https://github.com/codingagentsystem/cas.git",
        ],
    ] {
        assert!(
            crate::bounded_process::Command::new("git")
                .current_dir(repo.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let gh = repo.path().join("gh-fixture");
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> canonical-requests.log\ncase \"$1 $2 $3\" in\n'repo view pippenz/cas') printf '%s\\n' '{{\"nameWithOwner\":\"Richards-LLC/cassy\"}}'; exit 0 ;;\nesac\ncase \"$4\" in\nrepos/Richards-LLC/cassy/commits/{tip}/check-runs) printf '%s\\n' '{{\"check_runs\":[{{\"name\":\"Scoped Validation\",\"status\":\"completed\",\"conclusion\":\"failure\"}}]}}' ;;\n*) printf '%s\\n' 'HTTP 422: No commit found for SHA' >&2; exit 1 ;;\nesac\n"
    ));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let lookup = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path());
    let receipt = super::describe_branch_ci_lookup("factory/ci-fixture", &lookup);
    assert!(
        receipt.contains("repos/Richards-LLC/cassy/commits/"),
        "{receipt}"
    );
    let state = lookup.state;
    let refusal = admit_branch_ci(&state).unwrap_err();
    assert!(refusal.contains("[G-108]"), "{refusal}");
    let requests = std::fs::read_to_string(repo.path().join("canonical-requests.log")).unwrap();
    assert_eq!(
        requests
            .lines()
            .filter(|line| line.starts_with("repo view"))
            .count(),
        1,
        "{requests}"
    );
    assert!(
        requests.contains(&format!(
            "repos/Richards-LLC/cassy/commits/{tip}/check-runs"
        )),
        "{requests}"
    );
    assert!(!requests.contains("codingagentsystem"), "{requests}");
}

#[cfg(unix)]
#[test]
fn canonical_repo_is_resolved_once_for_tip_and_code_ci_cas_28c8() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, code_sha, tip) = delivery_ci_fixture(true, Some("failure"));
    let gh = repo.path().join("gh-fixture");
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> canonical-requests.log\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"canonical/repo\"}}'; exit 0; fi\ncase \"$4\" in\nrepos/canonical/repo/commits/{tip}/check-runs) printf '%s\\n' '{{\"check_runs\":[{{\"name\":\"Docs Lint\",\"status\":\"completed\",\"conclusion\":\"success\"}}]}}' ;;\nrepos/canonical/repo/commits/{code_sha}/check-runs) printf '%s\\n' '{{\"check_runs\":[{{\"name\":\"Scoped Validation\",\"status\":\"completed\",\"conclusion\":\"failure\"}}]}}' ;;\n*) exit 97 ;;\nesac\n"
    ));
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let lookup = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path());
    let _ = admit_branch_ci(&lookup.state)
            .unwrap_err();
    let receipt = super::describe_branch_ci_lookup("factory/ci-fixture", &lookup);
    assert!(
        receipt.contains(&format!(
            "repos/canonical/repo/commits/{code_sha}/check-runs"
        )),
        "{receipt}"
    );
    let requests = std::fs::read_to_string(repo.path().join("canonical-requests.log")).unwrap();
    assert_eq!(
        requests
            .lines()
            .filter(|line| line.starts_with("repo view"))
            .count(),
        1,
        "{requests}"
    );
    assert_eq!(
        requests
            .lines()
            .filter(|line| line.starts_with("api"))
            .count(),
        2,
        "{requests}"
    );
}

#[cfg(unix)]
#[test]
fn ssh_factory_worktree_confirms_green_lane_ci_cas_e1ca() {
    let mut env = crate::test_env_guard::TestEnvGuard::temp_home();
    let (repo, _, tip) = delivery_ci_fixture(true, Some("success"));
    let worker = repo.path().join(".cas/worktrees/alice");
    for args in [
        vec![
            "remote",
            "set-url",
            "origin",
            "git@github.com:Richards-LLC/cassy.git",
        ],
        vec![
            "worktree",
            "add",
            "-q",
            "-b",
            "factory/alice",
            worker.to_str().unwrap(),
        ],
    ] {
        assert!(
            crate::bounded_process::Command::new("git")
                .current_dir(repo.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let gh = repo.path().join("gh-fixture");
    crate::test_paths::warm_stub(
        &gh,
        &format!(
            "#!/bin/sh\ncase \"$1 $2 $3\" in\n'repo view Richards-LLC/cassy') printf '%s\\n' '{{\"nameWithOwner\":\"Richards-LLC/cassy\"}}'; exit 0 ;;\nesac\ncase \"$4\" in\nrepos/Richards-LLC/cassy/commits/{tip}/check-runs) printf '%s\\n' '{{\"check_runs\":[{{\"name\":\"Scoped Validation\",\"status\":\"completed\",\"conclusion\":\"success\"}}]}}' ;;\n*) exit 97 ;;\nesac\n"
        ),
    );
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let lookup = super::lookup_branch_ci("factory/alice", "main", &worker);
    assert_eq!(admit_branch_ci(&lookup.state), Ok(()));
    let receipt = super::describe_branch_ci_lookup("factory/alice", &lookup);
    assert!(
        receipt.contains(&format!(
            "repos/Richards-LLC/cassy/commits/{tip}/check-runs"
        )),
        "{receipt}"
    );
    assert!(receipt.contains("CI state: green"), "{receipt}");
    assert!(
        receipt.contains("Admission path: CI check-run (green)"),
        "{receipt}"
    );
    assert!(!receipt.contains("(advisory)"), "{receipt}");
}

#[cfg(unix)]
#[test]
fn canonical_repo_lookup_failure_never_queries_implicit_repo_cas_28c8() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, code_sha, _) = delivery_ci_fixture(true, Some("success"));
    let gh = repo.path().join("gh-fixture");
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\nprintf '%s\\n' \"$*\" >> canonical-requests.log\nexit 7\n");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let lookup = super::lookup_branch_ci("factory/ci-fixture", "main", repo.path());
    assert!(admit_branch_ci(&lookup.state).is_err());
    let receipt = super::describe_branch_ci_lookup("factory/ci-fixture", &lookup);
    assert!(
        receipt.contains(&format!("unconfirmed code validation for {code_sha}")),
        "{receipt}"
    );
    assert!(
        receipt.contains("endpoint unavailable: repository unresolved"),
        "{receipt}"
    );
    assert!(receipt.contains("canonical GitHub repository lookup failed for origin acme/cas (exit status: 7)"), "{receipt}");
    let requests = std::fs::read_to_string(repo.path().join("canonical-requests.log")).unwrap();
    assert_eq!(requests.lines().count(), 1, "{requests}");
    assert!(!requests.contains("api"), "{requests}");
    let (docs, _, tip) = delivery_ci_fixture(false, None);
    let gh = docs.path().join("gh-fixture");
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\nexit 1\n");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let lookup = super::lookup_branch_ci("factory/ci-fixture", "main", docs.path());
    assert_eq!(admit_branch_ci(&lookup.state), Ok(()));
    let receipt = super::describe_branch_ci_lookup("factory/ci-fixture", &lookup);
    assert!(receipt.contains(&format!("CI SHA: {tip}")), "{receipt}");
    assert!(receipt.contains("CI state unknown"), "{receipt}");
    assert!(!receipt.contains("code validation not confirmed"), "{receipt}");
    let gh = docs.path().join("gh-quota");
    crate::test_paths::warm_stub(&gh, "#!/bin/sh\necho 'GitHub API quota exhausted until 4:08 PM ET (graphql quota): not sent; Cassy retries after the reset' >&2\nexit 75\n");
    env.set(crate::github_issue_attach::GH_BIN_ENV, &gh);
    let lookup = super::lookup_branch_ci("factory/ci-fixture", "main", docs.path());
    let receipt = super::describe_branch_ci_lookup("factory/ci-fixture", &lookup);
    assert!(receipt.contains("gh endpoint deferred: canonical GitHub repository lookup for origin acme/cas: GitHub API quota exhausted until 4:08 PM ET"), "{receipt}");
    assert!(!receipt.contains("repository unresolved"), "{receipt}");
}

/// docs/review/pr-body.md is compiled into the binary: CI called it Rust while
/// the merge gate asked only for Docs Lint.
#[cfg(unix)]
#[test]
fn merge_gate_and_ci_agree_on_documentation_cas_0f70() {
    let _env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, _) = delivery_ci_fixture(false, None);
    let run = |program: &str, args: &[&str]| {
        let output = crate::bounded_process::Command::new(program)
            .current_dir(repo.path())
            .args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let commit = |path: &str, content: &str| {
        let file = repo.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
        run("git", &["add", path]);
        run("git", &["-c", "user.name=CI fixture", "-c", "user.email=ci@example.test", "commit", "-qm", path]);
    };
    let ci = crate::test_paths::workspace_root().join("scripts/classify-ci-diff.sh");
    run("git", &["switch", "-q", "main"]);
    commit("crates/cas-delivery/src/review_body.rs", "const BODY: &str = include_str!(\"../../../docs/review/pr-body.md\");\n");
    for (path, class) in [
        ("docs/review/pr-body.md", "rust-touched"),
        ("cas-cli/src/builtins/skills/guide.md", "rust-touched"),
        ("docs/guide.md", "docs-only"),
    ] {
        run("git", &["switch", "-qC", "factory/ci-fixture", "main"]);
        commit(path, "changed\n");
        let tip = run("git", &["rev-parse", "HEAD"]);
        assert_eq!(run("bash", &[ci.to_str().unwrap(), "main", &tip]), class, "{path}");
        assert_eq!(
            super::delivery_ci_commit("factory/ci-fixture", "main", repo.path()).unwrap(),
            (tip.clone(), (class == "rust-touched").then_some(tip)),
            "{path}"
        );
    }
}

#[cfg(unix)]
#[test]
fn unresolved_delivery_range_never_falls_back_to_docs_tip_cas_a9bd() {
    let mut env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, _, _) = delivery_ci_fixture(true, Some("success"));
    env.set(
        crate::github_issue_attach::GH_BIN_ENV,
        repo.path().join("gh-fixture"),
    );
    for (branch, target, subcommand) in [
        ("factory/ci-fixture", "missing-target", "merge-base"),
        ("missing-branch", "main", "rev-parse"),
    ] {
        let lookup = super::lookup_branch_ci(branch, target, repo.path());
        assert!(admit_branch_ci(&lookup.state).is_err());
        let receipt = super::describe_branch_ci_lookup(branch, &lookup);
        assert!(!receipt.contains("CI state: green"), "{receipt}");
        assert!(receipt.contains("gh endpoint not queried: delivery Git inspection failed"), "{receipt}");
        assert!(receipt.contains(&format!("git {subcommand} failed while inspecting delivery Git range (exit status: 128)")), "{receipt}");
        assert!(!receipt.contains("repository unresolved"), "{receipt}");
        assert!(!receipt.contains("fatal:"), "Git stderr must stay private: {receipt}");
    }
    let timed_out = super::ci_git(repo.path(), &["status"], crate::bounded_process::Deadline::after(std::time::Duration::ZERO)).unwrap_err();
    assert!(timed_out.contains("git status timed out"), "{timed_out}");
    let unavailable = super::ci_git(&repo.path().join("missing-directory"), &["status"], crate::bounded_process::Deadline::after(std::time::Duration::from_secs(2))).unwrap_err();
    assert!(unavailable.contains("git status could not start or complete"), "{unavailable}");
    assert!(!repo.path().join("gh-requests.log").exists());
}

#[cfg(unix)]
#[test]
fn delivery_range_selects_latest_embedded_code_below_docs_cas_a9bd() {
    let _env = crate::test_env_guard::TestEnvGuard::new();
    let (repo, original_code, _) = delivery_ci_fixture(true, Some("success"));
    let git = |args: &[&str]| {
        let output = crate::bounded_process::Command::new("git")
            .current_dir(repo.path())
            .args([
                "-c",
                "user.name=CI fixture",
                "-c",
                "user.email=ci@example.test",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    std::fs::create_dir_all(repo.path().join("cas-cli/src/builtins")).unwrap();
    std::fs::write(
        repo.path().join("cas-cli/src/builtins/guide.md"),
        "embedded\n",
    )
    .unwrap();
    git(&["add", "cas-cli/src/builtins/guide.md"]);
    git(&["commit", "-qm", "embedded Markdown is code"]);
    let latest_code = git(&["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join("README.md"), "last docs\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-qm", "docs tail"]);
    let selected =
        super::delivery_ci_commit("factory/ci-fixture", "main", repo.path()).unwrap();
    assert_eq!(
        selected,
        (git(&["rev-parse", "HEAD"]), Some(latest_code.clone()))
    );
    assert_ne!(latest_code, original_code);
}

#[test]
fn mocked_branch_ci_lookup_distinguishes_no_checks_from_gh_failure() {
    let no_checks = lookup_branch_ci_with("factory/fox", "deadbeef", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[]}"#,
            "",
        )
    });
    let no_checks_receipt = describe_branch_ci_state("factory/fox", &no_checks);
    assert!(
        no_checks_receipt.contains("repos/<unresolved-repository>/commits/deadbeef/check-runs"),
        "{no_checks_receipt}"
    );
    assert!(
        no_checks_receipt.contains("no CI checks found for deadbeef (no check runs for sha)"),
        "{no_checks_receipt}"
    );
    assert!(
        no_checks_receipt.contains("Admission path: no CI receipt (advisory)"),
        "{no_checks_receipt}"
    );
    assert!(
        no_checks_receipt.contains("Receipt id: none"),
        "{no_checks_receipt}"
    );
    assert_eq!(admit_branch_ci(&no_checks), Ok(()));
    assert!(
        format!("{no_checks_receipt}{CI_ADVISORY_POLICY_NOTICE}")
            .contains("Merge policy: merge proceeded because CI is advisory."),
        "{no_checks_receipt}"
    );
    assert!(
        !no_checks_receipt.contains("CI state unknown"),
        "{no_checks_receipt}"
    );

    let auth_failure = lookup_branch_ci_with("factory/fox", "deadbeef", |_, _| {
        gh_output(
            false,
            "exit status: 1",
            br#"{"message":"Bad credentials"}"#,
            "HTTP 401: Bad credentials\n",
        )
    });
    let auth_receipt = describe_branch_ci_state("factory/fox", &auth_failure);
    assert!(
        auth_receipt.contains("CI gh auth/transport failure"),
        "{auth_receipt}"
    );
    assert!(
        auth_receipt.contains("HTTP 401: Bad credentials"),
        "{auth_receipt}"
    );
    assert!(!auth_receipt.contains("CI state unknown"), "{auth_receipt}");
}

#[test]
fn mocked_branch_ci_lookup_distinguishes_no_checks_from_red() {
    let no_checks = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
        gh_output(true, "exit status: 0", br#"{"check_runs":[]}"#, "")
    });
    let no_checks_receipt = describe_branch_ci_state("factory/fox", &no_checks);
    assert!(
        no_checks_receipt.contains("no CI checks found for abc123 (no check runs for sha)"),
        "{no_checks_receipt}"
    );
    assert!(
        !no_checks_receipt.contains("CI state unknown"),
        "{no_checks_receipt}"
    );

    let red = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"failure","html_url":"https://github.com/acme/cas/actions/runs/42"}]}"#,
            "",
        )
    });
    let red_receipt = describe_branch_ci_state("factory/fox", &red);
    assert!(red_receipt.contains("CI RED"), "{red_receipt}");
    assert!(red_receipt.contains("abc123"), "{red_receipt}");
    assert!(red_receipt.contains("actions/runs/42"), "{red_receipt}");
    assert!(!red_receipt.contains("CI state unknown"), "{red_receipt}");
}

/// cas-5132: per check, the newest non-cancelled run at the SHA decides.
/// A cancelled run is superseded, never red; a real failure stays red;
/// a classifier with no test jobs registered yet is pending.
#[test]
fn cas_5132_cancelled_runs_are_superseded_and_classifier_only_is_pending() {
    let state = |runs: &str| {
        lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
            gh_output(true, "exit status: 0", format!(r#"{{"check_runs":[{runs}]}}"#).as_bytes(), "")
        })
    };
    let cancelled = r#"{"id":1,"name":"Fast Validation","status":"completed","conclusion":"cancelled"}"#;
    let success = r#"{"id":2,"name":"Fast Validation","status":"completed","conclusion":"success"}"#;
    let failure = r#"{"id":3,"name":"Fast Validation","status":"completed","conclusion":"failure"}"#;
    let classifier = r#"{"id":4,"name":"Classify CI diff","status":"completed","conclusion":"success"}"#;
    assert!(matches!(state(&format!("{cancelled},{success}")), BranchCiState::Green { .. }));
    assert!(matches!(state(cancelled), BranchCiState::Pending { .. }));
    assert!(matches!(state(&format!("{cancelled},{success},{failure}")), BranchCiState::Red { .. }));
    // cas-53bb: publishing a second ref at the same SHA can register a
    // queued duplicate after this check already completed. The newest
    // completed conclusion remains the verdict; other check names still
    // owe their own completion.
    let queued = r#"{"id":4,"name":"Fast Validation","status":"queued","conclusion":null}"#;
    assert!(matches!(state(&format!("{success},{queued}")), BranchCiState::Green { .. }));
    assert!(matches!(state(&format!("{success},{failure},{queued}")), BranchCiState::Red { .. }));
    assert!(matches!(state(queued), BranchCiState::Pending { .. }));
    let runs: Vec<serde_json::Value> = serde_json::from_str(&format!("[{success},{queued}]")).unwrap();
    assert!(!super::check_runs_still_running(&runs));
    assert!(matches!(state(classifier), BranchCiState::Pending { .. }));
    assert!(matches!(
        require_code_validation(state(classifier)),
        BranchCiState::CodePending { .. }
    ));
}

#[test]
fn cancelled_factory_workflow_is_pending_despite_failed_rollup() {
    let dir = TempDir::new().unwrap();
    let cwd = dir.path();
    let gh = cwd.join("gh");
    let sha = "a".repeat(40);
    crate::test_paths::warm_stub(&gh, &format!(
        "#!/bin/sh\ncase \"$4\" in\n\
             'repos/org/repo/commits/{sha}/check-runs') cat checks.json ;;\n\
             'repos/org/repo/actions/runs?head_sha={sha}&status=cancelled') cat workflows.json ;;\n\
             *) exit 1 ;;\nesac\n"
    ));
    let check = |name: &str, conclusion: &str, run: u64, id: u64| serde_json::json!({
        "name": name, "status": "completed", "conclusion": conclusion, "id": id,
        "html_url": format!("https://github.com/org/repo/actions/runs/{run}/job/{id}")
    });
    let rollup = "Full lane / Fast Validation";
    let scoped = "Full lane / Scoped Validation (fast)";
    let mut checks = vec![check(rollup, "failure", 77, 11), check(scoped, "cancelled", 77, 12)];
    let state = |checks: &[serde_json::Value], workflows: &str| {
        std::fs::write(cwd.join("checks.json"), serde_json::json!({"check_runs": checks}).to_string()).unwrap();
        std::fs::write(cwd.join("workflows.json"), workflows).unwrap();
        let output = super::fetch_branch_ci(&sha, cwd, "org/repo", &gh);
        require_code_validation(super::classify_code_ci_response("factory/fox", &sha, output))
    };
    let cancelled = r#"{"workflow_runs":[{"id":77,"conclusion":"cancelled"}]}"#;
    let pending = state(&checks, cancelled);
    assert!(matches!(&pending, BranchCiState::CodePending { waiting_for_rerun: true, .. }));
    assert_eq!(super::ci_refusal_reason(&pending), cas_store::DeliveryReason::CiPending);
    let refusal = admit_branch_ci(&pending).unwrap_err();
    assert!(crate::gates::codes_in(&refusal).contains(&"G-108"));

    let standing = super::standing_ci_reads(|| state(&checks, cancelled));
    assert_eq!(super::ci_refusal_reason(&standing), cas_store::DeliveryReason::CiPending);

    let red = state(&checks, r#"{"workflow_runs":[]}"#);
    assert_eq!(super::ci_refusal_reason(&red), cas_store::DeliveryReason::CiRed);

    checks.extend([check(rollup, "success", 78, 13), check(scoped, "success", 78, 14)]);
    assert!(matches!(state(&checks, cancelled), BranchCiState::Green { .. }));
}

#[test]
fn mocked_branch_ci_lookup_renders_green_and_pending_states() {
    let green = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[{"name":"Fast Validation","status":"completed","conclusion":"success","html_url":"https://github.com/acme/cas/actions/runs/43"}]}"#,
            "",
        )
    });
    let green_receipt = describe_branch_ci_state("factory/fox", &green);
    assert!(green_receipt.contains("CI state: green"), "{green_receipt}");
    assert!(
        green_receipt.contains("Admission path: CI check-run (green)"),
        "{green_receipt}"
    );
    assert!(
        green_receipt.contains("Receipt id: https://github.com/acme/cas/actions/runs/43"),
        "{green_receipt}"
    );
    assert!(green_receipt.contains("abc123"), "{green_receipt}");
    assert!(green_receipt.contains("actions/runs/43"), "{green_receipt}");

    let pending = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[{"name":"Fast Validation","status":"in_progress","conclusion":null,"html_url":"https://github.com/acme/cas/actions/runs/44"}]}"#,
            "",
        )
    });
    let pending_receipt = describe_branch_ci_state("factory/fox", &pending);
    assert!(
        pending_receipt.contains("CI state: pending"),
        "{pending_receipt}"
    );
    assert!(
        pending_receipt.contains("actions/runs/44"),
        "{pending_receipt}"
    );
}

#[test]
fn vercel_preview_alone_never_reports_ci_green_gh_1032() {
    let preview_only = lookup_branch_ci_with("factory/fox", "80ce2914d", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[{"name":"Vercel Preview Comments","app":{"slug":"vercel"},"status":"completed","conclusion":"success","html_url":"https://vercel.com/preview/42"}]}"#,
            "",
        )
    });
    let receipt = describe_branch_ci_state("factory/fox", &preview_only);
    assert!(!receipt.contains("CI state: green"), "{receipt}");
    assert!(receipt.contains("no test check-runs found"), "{receipt}");
    assert!(receipt.contains("Vercel Preview Comments"), "{receipt}");
    assert_eq!(admit_branch_ci(&preview_only), Ok(()));

    let with_tests = lookup_branch_ci_with("factory/fox", "80ce2914d", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[{"name":"Frontend Vitest","app":{"slug":"github-actions"},"status":"completed","conclusion":"success","html_url":"https://github.com/acme/cas/actions/runs/43"},{"name":"TypeScript","app":{"slug":"github-actions"},"status":"completed","conclusion":"success"},{"name":"ESLint","app":{"slug":"github-actions"},"status":"completed","conclusion":"success"},{"name":"Vercel Preview Comments","app":{"slug":"vercel"},"status":"completed","conclusion":"success","html_url":"https://vercel.com/preview/42"}]}"#,
            "",
        )
    });
    let receipt = describe_branch_ci_state("factory/fox", &with_tests);
    assert!(receipt.contains("CI state: green"), "{receipt}");
    assert!(receipt.contains("Frontend Vitest, TypeScript, ESLint"), "{receipt}");
    assert!(!receipt.contains("passed: Vercel"), "{receipt}");
    assert!(receipt.contains("Receipt id: https://github.com/acme/cas/actions/runs/43"), "{receipt}");
    assert!(!receipt.contains("vercel.com"), "{receipt}");

    let skipped_tests = lookup_branch_ci_with("factory/fox", "80ce2914d", |_, _| {
        gh_output(
            true,
            "exit status: 0",
            br#"{"check_runs":[{"name":"Frontend Vitest","status":"completed","conclusion":"skipped"},{"name":"Vercel Preview Comments","status":"completed","conclusion":"success"}]}"#,
            "",
        )
    });
    let receipt = describe_branch_ci_state("factory/fox", &skipped_tests);
    assert!(!receipt.contains("CI state: green"), "{receipt}");
    assert!(receipt.contains("test check-runs did not execute successfully"), "{receipt}");
}

#[test]
fn pending_holds_but_green_and_no_checks_remain_admitted() {
    let pending = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
        gh_output(true, "exit status: 0", br#"{"check_runs":[{"status":"in_progress","conclusion":null}]}"#, "")
    });
    assert!(admit_branch_ci(&pending).is_err());
    for response in [
        br#"{"check_runs":[{"status":"completed","conclusion":"success"}]}"#.as_slice(),
        br#"{"check_runs":[]}"#.as_slice(),
    ] {
        let state = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
            gh_output(true, "exit status: 0", response, "")
        });
        assert_eq!(admit_branch_ci(&state), Ok(()));
    }
    let unavailable = lookup_branch_ci_with("factory/fox", "abc123", |_, _| {
        gh_output(false, "timed out", b"", "gh api timed out")
    });
    assert_eq!(admit_branch_ci(&unavailable), Ok(()));
    assert!(admit_branch_ci(&require_code_validation(unavailable)).is_err());
}

#[test]
fn mocked_branch_ci_lookup_redacts_tokens_but_keeps_first_stderr_line() {
    let state = lookup_branch_ci_with("factory/fox", "deadbeef", |_, _| {
        gh_output(
            false,
            "exit status: 1",
            br#"{"message":"Bad credentials"}"#,
            "HTTP 401: token ghp_super_secret_value\nsecond detail is omitted\n",
        )
    });
    let receipt = describe_branch_ci_state("factory/fox", &state);
    assert!(receipt.contains("HTTP 401: token [REDACTED]"), "{receipt}");
    assert!(!receipt.contains("ghp_super_secret_value"), "{receipt}");
    assert!(!receipt.contains("second detail is omitted"), "{receipt}");
}

// -----------------------------------------------------------------
// cas-5ee0 (GH #137): the merge receipt must state push state.
// -----------------------------------------------------------------

/// cas-42e1 (GH #703): when origin has MOVED, the receipt used to announce
/// the exact opposite of reality — "origin/<target> ... is BEHIND" — and
/// prescribe `git push origin <target>`, the one command that cannot
/// succeed. Both halves are asserted here, positively and negatively.
#[test]
fn merge_receipt_names_origin_as_ahead_and_gives_a_remedy_that_can_work() {
    for target in ["epic/{a,b}!e", "epic/control\u{85}label"] {
        let outcome = TargetPushOutcome::NonFastForward {
            sha: "42d81bd9aaaabbbbccccddddeeeeffff00001111".into(),
            remote_sha: Some("c2698df216cd9abe7db530ec1d035f6a378d1d06".into()),
            reason: "fetch first".into(),
        };
        let advice = describe_target_push_state(target, &outcome);
        // pin: printed commands must preserve the target as one shell argument.
        if target.chars().any(char::is_control) {
            assert!(advice.contains("\\u{85}") && !advice.contains("git "), "{advice:?}");
        } else {
            assert!(advice.contains("git fetch origin 'epic/{a,b}!e'")
                && advice.contains("git merge 'origin/epic/{a,b}!e'"), "{advice}");
        }
    }
    let note = describe_target_push_state(
        "staging",
        &TargetPushOutcome::NonFastForward {
            sha: "42d81bd9aaaabbbbccccddddeeeeffff00001111".to_string(),
            remote_sha: Some("c2698df216cd9abe7db530ec1d035f6a378d1d06".to_string()),
            reason: "! [rejected] staging -> staging (fetch first)".to_string(),
        },
    );

    assert!(note.contains("NOT PUSHED"), "{note}");
    assert!(note.contains("origin/staging"), "{note}");
    assert!(
        note.contains("AHEAD"),
        "the remote carries the extra commits; saying BEHIND inverts the diagnosis: {note}"
    );
    assert!(
        !note.contains("is BEHIND"),
        "the old inverted claim must be gone: {note}"
    );
    // Both tips must be named so the operator can see the divergence.
    assert!(note.contains("42d81bd9"), "{note}");
    assert!(note.contains("c2698df2"), "{note}");
    // The remedy must reconcile first, and must not be a bare push.
    assert!(note.contains("git fetch origin staging"), "{note}");
    assert!(note.contains("git merge origin/staging"), "{note}");
    assert!(
        !note.contains("REQUIRED NEXT STEP: git push origin staging"),
        "a bare push is exactly what cannot succeed here: {note}"
    );
    assert!(
        note.contains("Never force-push"),
        "force-pushing a shared target must be ruled out explicitly: {note}"
    );
}

#[test]
fn merge_receipt_shouts_when_the_merge_is_local_only() {
    let note = describe_target_push_state(
        "main",
        &TargetPushOutcome::NotPushed {
            sha: Some("42d81bd9aaaabbbbccccddddeeeeffff00001111".to_string()),
            remote_sha: Some("c2698df216cd9abe7db530ec1d035f6a378d1d06".to_string()),
            reason: "Permission denied (publickey)".to_string(),
        },
    );

    // A failed attempt may leave publication unknown; a cached remote
    // SHA cannot establish that origin is behind.
    assert!(note.contains("PUSH NOT CONFIRMED"), "{note}");
    assert!(note.contains("origin/main"), "{note}");
    assert!(note.contains("cached origin/main") && !note.contains("is BEHIND"), "{note}");
    assert!(note.contains("git push origin main"), "{note}");
    assert!(
        note.contains("Permission denied (publickey)"),
        "the real git reason must survive: {note}"
    );
    // Short SHAs on both sides so the two tips are visibly different.
    assert!(note.contains("42d81bd9aaaa"), "{note}");
    assert!(note.contains("c2698df216cd"), "{note}");
}

/// The other half of the same contract: a real divergence must still be
/// refused before any merge, and must keep the recovery that does work
/// there, so narrowing the classification did not weaken the guard.
#[test]
fn a_truly_diverged_target_still_refuses_before_merging() {
    let advice = target_diverged_error("", "epic/{a,b}!e", "aaaa", "bbbb", 2, 3);
    // pin: the real divergence renderer must quote both recovery commands.
    assert!(advice.contains("git fetch origin 'epic/{a,b}!e'")
        && advice.contains("git merge 'origin/epic/{a,b}!e'"), "{advice}");
    let error = target_diverged_error(
        "",
        "main",
        "42d81bd9aaaabbbbccccddddeeeeffff00001111",
        "c2698df216cd9abe7db530ec1d035f6a378d1d06",
        2,
        3,
    );

    assert!(error.starts_with("TARGET_DIVERGED_FROM_ORIGIN"), "{error}");

    // Here the fetch/merge/retry recipe is the recovery that works.

    // A refused divergence never reaches a merge receipt.
    assert!(
        describe_target_reconcile(
            "main",
            &TargetReconcile::Diverged {
                local: "42d81bd9aaaabbbbccccddddeeeeffff00001111".to_string(),
                remote: "c2698df216cd9abe7db530ec1d035f6a378d1d06".to_string(),
                ahead: 2,
                behind: 3,
            },
        )
        .is_empty(),
        "divergence is refused before the merge, so it must produce no receipt note"
    );
}

#[test]
fn protected_default_branch_error_names_the_interactive_pr_route() {
    for (source, target) in [
        ("factory/{a,b}!e", "main"),
        ("factory/safe", "epic/{a,b}!e"),
        ("factory/safe", "epic/control\u{85}label"),
        ("factory/control\u{85}label", "main"),
    ] {
        let advice = protected_default_branch_pr_error(source, target,
            &TargetPushOutcome::ProtectedDefaultBranch {
                sha: "42d81bd9aaaabbbbccccddddeeeeffff00001111".into(),
                remote_sha: None, reason: "GH013".into(),
            }, None).unwrap();
        // pin: one unsafe ref suppresses the whole Git/gh/cas command group.
        if source.chars().chain(target.chars()).any(char::is_control) {
            assert!(advice.contains("\\u{85}") && !advice.contains("git ")
                && !advice.contains("gh pr ") && !advice.contains("cas worktree"), "{advice:?}");
        } else if source.contains('{') {
            assert!(advice.contains("git push -u origin 'factory/{a,b}!e'"), "{advice}");
        } else {
            assert!(advice.contains("git fetch origin 'epic/{a,b}!e'"), "{advice}");
        }
    }
    let error = protected_default_branch_pr_error(
        "factory/warm-cheetah-6",
        "main",
        &TargetPushOutcome::ProtectedDefaultBranch {
            sha: "42d81bd9aaaabbbbccccddddeeeeffff00001111".to_string(),
            remote_sha: Some("c2698df216cd9abe7db530ec1d035f6a378d1d06".to_string()),
            reason:
                "remote: error: GH013: Repository rule violations found for refs/heads/main."
                    .to_string(),
        },
        Some("cas-fixture"),
    )
    .expect("protected branch must produce a typed PR handoff");

    assert!(
        error.starts_with("PROTECTED_DEFAULT_BRANCH_REQUIRES_PR"),
        "{error}"
    );

    assert!(!error.contains("--auto"), "{error}");

    assert!(error.contains("GH013"), "{error}");
}

#[test]
fn merge_receipt_states_push_state_without_crying_wolf() {
    let pushed = describe_target_push_state(
        "epic/thing",
        &TargetPushOutcome::Pushed {
            sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
        },
    );
    assert!(
        pushed.contains("pushed epic/thing -> origin/epic/thing"),
        "{pushed}"
    );
    assert!(pushed.contains("0123456789ab"), "{pushed}");
    assert!(!pushed.contains("NOT PUSHED") && !pushed.contains("PUSH NOT CONFIRMED"), "{pushed}");

    // The three benign states must never render the loud warning: a
    // receipt that warns on every local-only repo trains supervisors
    // to ignore the one time it matters.
    for outcome in [
        TargetPushOutcome::NoRemote,
        TargetPushOutcome::RemoteBranchAbsent,
        TargetPushOutcome::AlreadyCurrent {
            sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
        },
    ] {
        let note = describe_target_push_state("main", &outcome);
        assert!(!note.contains("NOT PUSHED") && !note.contains("PUSH NOT CONFIRMED"), "{outcome:?} -> {note}");
        assert!(note.contains("Push state:"), "{outcome:?} -> {note}");
        assert!(outcome.is_published());
    }
}

#[test]
fn merge_receipt_push_state_survives_a_short_or_odd_sha() {
    // Defensive: receipt prose must not panic on a sha shorter than the
    // display width (or a non-ASCII boundary) — it is rendered on the
    // failure path, where inputs are least trustworthy.
    let note = describe_target_push_state(
        "main",
        &TargetPushOutcome::NotPushed {
            sha: None,
            remote_sha: None,
            reason: "local ref `main` did not resolve to a commit".to_string(),
        },
    );
    assert!(note.contains("unresolved"), "{note}");
    assert!(note.contains("(no origin ref)"), "{note}");

    let short = describe_target_push_state(
        "main",
        &TargetPushOutcome::Pushed {
            sha: "abc".to_string(),
        },
    );
    assert!(short.contains("abc"), "{short}");
}

#[test]
fn delivery_resume_authority_is_derived_only_from_live_registered_supervisor() {
    let mut supervisor =
        cas_types::Agent::new("sup-session".to_string(), "supervisor".to_string());
    supervisor.role = cas_types::AgentRole::Supervisor;
    assert_eq!(
        derive_delivery_supervisor_authority(&supervisor)
            .unwrap()
            .agent_id,
        "sup-session"
    );

    let mut worker = cas_types::Agent::new("worker-session".to_string(), "worker".to_string());
    worker.role = cas_types::AgentRole::Worker;
    assert!(derive_delivery_supervisor_authority(&worker).is_err());

    supervisor.status = cas_types::AgentStatus::Shutdown;
    assert!(derive_delivery_supervisor_authority(&supervisor).is_err());
}


#[test]
fn is_git_worktree_true_when_git_entry_present() {
    let temp = TempDir::new().unwrap();
    let wt_path = temp.path().join("alice");
    std::fs::create_dir_all(wt_path.join(".git")).unwrap();

    assert!(is_git_worktree(&wt_path));
}

#[test]
fn is_git_worktree_false_when_path_missing() {
    let temp = TempDir::new().unwrap();
    assert!(!is_git_worktree(&temp.path().join("ghost")));
}

#[test]
fn is_git_worktree_false_when_directory_exists_but_not_a_git_worktree() {
    // A stray non-git directory (e.g. leftover cruft) must not be
    // mistaken for a live factory worktree.
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("bob");
    std::fs::create_dir_all(&path).unwrap();

    assert!(!is_git_worktree(&path));
}

#[test]
fn cas_pattern_matches_factory_branch_outside_cas_dir() {
    let repo = Path::new("/repo");
    let cas = Path::new("/repo/.cas");
    let factory_base = Path::new("/repo/.cas/worktrees");
    let path = Path::new("/tmp/elsewhere/worker");
    assert!(is_cas_pattern_worktree(
        path,
        Some("factory/hv-food-qa"),
        cas,
        factory_base,
        repo,
    ));
}

#[test]
fn cas_pattern_matches_epic_branch_outside_cas_dir() {
    let repo = Path::new("/repo");
    let cas = Path::new("/repo/.cas");
    let factory_base = Path::new("/repo/.cas/worktrees");
    let path = Path::new("/tmp/ozer-epic-ea3e-hv");
    assert!(is_cas_pattern_worktree(
        path,
        Some("epic/integrate-cas-ea3e"),
        cas,
        factory_base,
        repo,
    ));
    assert!(!is_factory_style_worktree(
        path,
        "epic/integrate-cas-ea3e",
        cas,
        factory_base,
    ));
}

#[test]
fn cas_pattern_rejects_main_checkout_and_unrelated_branches() {
    let repo = Path::new("/repo");
    let cas = Path::new("/repo/.cas");
    let factory_base = Path::new("/repo/.cas/worktrees");
    assert!(!is_cas_pattern_worktree(
        repo,
        Some("staging"),
        cas,
        factory_base,
        repo,
    ));
    assert!(!is_cas_pattern_worktree(
        Path::new("/tmp/hand-made"),
        Some("feature/hand-made"),
        cas,
        factory_base,
        repo,
    ));
}

#[test]
fn path_is_under_matches_prefix() {
    let base = Path::new("/proj/.cas/worktrees");
    assert!(path_is_under(Path::new("/proj/.cas/worktrees/alice"), base));
    assert!(!path_is_under(Path::new("/proj/other"), base));
}

// --- cas-369f: force ≠ cleanup; System-B default preserve -------------

#[test]
fn resolve_merge_cleanup_system_b_defaults_to_preserve() {
    assert!(
        !resolve_worktree_merge_cleanup(None, true, true),
        "System-B mid-session default must preserve even if config cleanup_on_close=true"
    );
    assert!(!resolve_worktree_merge_cleanup(None, true, false));
}


#[test]
fn per_task_merge_id_uses_worker_worktree_and_task_branch_gh_1040() {
    assert!(
        super::per_task_merge_identities("factory/daring-jay-42-cas-1e7d")
            .any(|split| split == ("daring-jay-42", "cas-1e7d")),
    );
    assert!(
        super::per_task_merge_identities("factory/daring-jay-42-gh-77")
            .any(|split| split == ("daring-jay-42", "gh-77")),
        "a task prefix other than cas- parses too",
    );
    assert_eq!(
        super::system_b_merge_source("factory/daring-jay-42-cas-1e7d", Some("cas-1e7d")),
        ("daring-jay-42".to_string(), "factory/daring-jay-42-cas-1e7d".to_string()),
    );
    assert_eq!(
        super::system_b_merge_source("factory/daring-jay-42", Some("cas-1e7d")),
        ("daring-jay-42".to_string(), "factory/daring-jay-42".to_string()),
    );
}

#[test]
fn resolve_merge_cleanup_explicit_true_wins() {
    assert!(resolve_worktree_merge_cleanup(Some(true), true, false));
    assert!(resolve_worktree_merge_cleanup(Some(true), false, false));
}

#[test]
fn resolve_merge_cleanup_explicit_false_wins() {
    assert!(!resolve_worktree_merge_cleanup(Some(false), true, true));
    assert!(!resolve_worktree_merge_cleanup(Some(false), false, true));
}

#[test]
fn resolve_merge_cleanup_system_a_uses_config() {
    assert!(resolve_worktree_merge_cleanup(None, false, true));
    assert!(!resolve_worktree_merge_cleanup(None, false, false));
}

#[test]
fn conflict_error_names_paths_restored_checkout_and_manual_options() {
    for (source, visible) in [
        ("factory/worker", "factory/worker"),
        ("factory/control\u{85}label", "factory/control\\u{85}label"),
        ("factory/line\u{2028}label", "factory/line\\u{2028}label"),
        (
            "factory/paragraph\u{2029}label",
            "factory/paragraph\\u{2029}label",
        ),
    ] {
        let error = worktree_merge_mcp_error(
            WorktreeError::Git(GitError::MergeConflictPaths(vec![
                "src/one.rs".to_string(),
                "src/two.rs".to_string(),
                "src/bidi\u{202e}name.rs".to_string(),
                "src/line\u{2028}name.rs".to_string(),
            ])),
            source,
            "epic/example",
        );
        let message = error.message.as_ref();

        assert!(message.contains("CONTENT CONFLICT"));
        assert!(message.contains("src/one.rs"));
        assert!(message.contains("src/two.rs"));
        assert!(message.contains("src/bidi\\u{202e}name.rs"), "{message:?}");
        assert!(message.contains("src/line\\u{2028}name.rs"), "{message:?}");
        assert!(!message.contains('\u{202e}'), "{message:?}");
        assert!(message.contains(visible), "{message:?}");
        assert!(!message.contains('\u{85}'), "{message:?}");
        assert!(!message.contains(['\u{2028}', '\u{2029}']), "{message:?}");
        assert_eq!(error.code, super::ErrorCode::INTERNAL_ERROR);
        assert!(message.contains("epic/example"));
    }
}

#[test]
fn pre_existing_checkout_residue_error_names_original_state() {
    let error = worktree_merge_mcp_error(
        WorktreeError::Git(GitError::MergeInProgress("UU src/leftover.rs".to_string())),
        "factory/unrelated",
        "epic/example",
    );
    let message = error.message.as_ref();

    assert!(message.contains("PRE-EXISTING MERGE RESIDUE"));
    assert!(message.contains("MERGE_HEAD"));
    assert!(message.contains("src/leftover.rs"));
    assert!(message.contains("factory/unrelated"));

    let dirty_error = worktree_merge_mcp_error(
        WorktreeError::Git(GitError::MergeCheckoutDirty(
            "added src/staged.rs".to_string(),
        )),
        "factory/unrelated",
        "epic/example",
    );
    let dirty_message = dirty_error.message.as_ref();
    assert!(dirty_message.contains("PRE-EXISTING TARGET CHECKOUT RESIDUE"));
    assert!(dirty_message.contains("src/staged.rs"));
    assert!(dirty_message.contains("force=true"));
    // cas-4702 / GH #73: the refusal must say it is scoped to the
    // intersecting paths and name the sanctioned fallback.
    assert!(dirty_message.contains("paths this merge would write"));
    assert!(dirty_message.contains("does NOT touch is ignored"));
    assert!(dirty_message.contains("git worktree add --detach"));

    // The Git subprocess's text is untrusted even when branch names are safe.
    let detail = "UU path\u{1b}[31m\u{202e}spoof\u{2028}line\u{2029}end\n M second\tfile.rs\n";
    for git_error in [
        GitError::MergeInProgress(detail.into()),
        GitError::MergeCheckoutDirty(detail.into()),
        GitError::CommandFailed(detail.into()),
    ] {
        let message = worktree_merge_mcp_error(
            WorktreeError::Git(git_error),
            "factory/worker",
            "epic/example",
        )
        .message
        .into_owned();
        assert!(
            message.contains("path\\u{1b}[31m\\u{202e}spoof\\u{2028}line\\u{2029}end"),
            "{message:?}"
        );
        assert!(
            !message.contains(['\u{1b}', '\u{202e}', '\u{2028}', '\u{2029}', '\t']),
            "{message:?}"
        );
        assert!(
            message.contains("end\n M second\\tfile.rs\n"),
            "{message:?}"
        );
    }
}

// -----------------------------------------------------------------------
// cas-f8bc (GH #106): the deadlock's exit depends on rule 2 — an assignee
// match authorizes the merge with NO lease. The behindness fix is only a
// real exit if that stays true, so pin it.
// -----------------------------------------------------------------------

fn agent_store_with_worker(
    cas_dir: &Path,
    worker: &str,
) -> std::sync::Arc<dyn cas_store::AgentStore> {
    let store = crate::store::open_agent_store(cas_dir).expect("open agent store");
    let mut agent = cas_types::Agent::new(format!("{worker}-session"), worker.to_string());
    agent.role = cas_types::AgentRole::Worker;
    store.register(&agent).expect("register worker");
    store
}

fn task_assigned_to(assignee: Option<&str>) -> cas_types::Task {
    let mut task = cas_types::Task::new("cas-b001".to_string(), "standalone fix".to_string());
    task.assignee = assignee.map(str::to_string);
    task
}

#[test]
fn assignee_match_authorizes_system_b_merge_without_any_lease_cas_f8bc() {
    let temp = TempDir::new().unwrap();
    let store = agent_store_with_worker(temp.path(), "wolf");

    // No lease was ever taken — this is the post-assignment state the
    // behindness fix unblocks.
    assert!(
        store.get_lease("cas-b001").expect("lease read").is_none(),
        "precondition: no lease exists for the task"
    );

    authorize_explicit_task_for_system_b_worker(
        &task_assigned_to(Some("wolf")),
        "wolf",
        store.as_ref(),
    )
    .expect("assignee match must authorize the merge with no lease (GH #106 exit)");
}

#[test]
fn unassigned_leaseless_task_is_still_refused_cas_f8bc() {
    let temp = TempDir::new().unwrap();
    let store = agent_store_with_worker(temp.path(), "wolf");

    let error = authorize_explicit_task_for_system_b_worker(
        &task_assigned_to(None),
        "wolf",
        store.as_ref(),
    )
    .expect_err("the conservative rule must survive: this is what asks for the assignment");
}

#[test]
fn foreign_assignee_is_still_refused_cas_f8bc() {
    let temp = TempDir::new().unwrap();
    let store = agent_store_with_worker(temp.path(), "wolf");

    let error = authorize_explicit_task_for_system_b_worker(
        &task_assigned_to(Some("other-worker")),
        "wolf",
        store.as_ref(),
    )
    .expect_err("cas-bd5f must keep refusing a foreign task's epic");
}

/// GH #421: the MCP task surface writes WorkTarget, not the old
/// `epic.branch` field. A branchless parent must therefore merge through
/// its declared target instead of demanding an unwriteable legacy field.
#[test]
fn declared_merge_target_uses_work_targets_before_legacy_branch_cas_0f97() {
    let mut task = cas_types::Task::new("cas-child".into(), "child".into());
    let mut epic = cas_types::Task::new("cas-epic".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/live-lane".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "epic/declared-lane".into(),
    });
    task.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "release/task-lane".into(),
    });

    assert_eq!(
        declared_system_b_merge_target(&task, Some(&epic), "cas-child")
            .expect("task WorkTarget is merge authority")
            .branch,
        "release/task-lane"
    );

    task.deliverables.work_target = None;
    assert_eq!(
        declared_system_b_merge_target(&task, Some(&epic), "cas-child")
            .expect("recorded epic branch outranks epic WorkTarget")
            .branch,
        "epic/live-lane"
    );

    epic.branch = None;
    let resolved = declared_system_b_merge_target(&task, Some(&epic), "cas-child")
        .expect("branchless epic WorkTarget must replace the legacy field");
    assert_eq!(resolved.branch, "epic/declared-lane");
}

/// GH #1216 (cas-cf8e0): an epic created with target_branch=epic/x
/// records epic/x as both its branch and its WorkTarget, and its child
/// inherits it. worktree_merge must land on epic/x, as the epic's lane.
#[test]
fn declared_merge_target_for_an_adopted_explicit_epic_lane_gh_1216() {
    let lane = cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "epic/violet-log-hygiene".into(),
    };
    let mut epic = cas_types::Task::new("cas-c3da".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/violet-log-hygiene".into());
    epic.deliverables.work_target = Some(lane.clone());
    let mut child = cas_types::Task::new("cas-c3da-child".into(), "child".into());
    child.deliverables.work_target = Some(lane);

    let resolved = declared_system_b_merge_target(&child, Some(&epic), &child.id)
        .expect("the adopted lane resolves");
    assert_eq!(resolved.branch, "epic/violet-log-hygiene");
    assert!(resolved.epic_lane, "{}", resolved.reason);
    assert!(!resolved.trunk_fallback);
}

#[test]
fn declared_merge_target_moves_duplicate_child_default_to_live_epic_lane_cas_d22d() {
    let mut epic = cas_types::Task::new("cas-d22d-epic".into(), "epic".into());
    epic.task_type = cas_types::TaskType::Epic;
    epic.branch = Some("epic/live-lane".into());
    epic.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });

    let mut child = cas_types::Task::new("cas-d22d-child".into(), "child".into());
    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "main".into(),
    });
    let resolved = declared_system_b_merge_target(&child, Some(&epic), &child.id)
        .expect("duplicate epic default must resolve through the live epic lane");
    assert_eq!(resolved.branch, "epic/live-lane");
    assert!(!resolved.trunk_fallback);

    child.deliverables.work_target = Some(cas_types::WorkTarget {
        repo_selector: "project:test".into(),
        target_branch: "release/operator-selected".into(),
    });
    assert_eq!(
        declared_system_b_merge_target(&child, Some(&epic), &child.id)
            .expect("distinct child target remains authoritative")
            .branch,
        "release/operator-selected"
    );
}
