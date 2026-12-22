use super::BranchCiState;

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
