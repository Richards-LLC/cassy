//! cas-0b77: a repository whose workflows run only on `pull_request` gives a
//! pushed factory branch no checks, so `worktree_merge` refuses with "no test
//! check-runs". Park opens a draft PR into the target so CI starts then.
//! GitHub marks the PR merged when the merge lands on the target; the
//! merge-queue route readies it (`protected_pr::prepare`).
use std::path::{Path, PathBuf};
use crate::bounded_process::Command;
use std::time::Duration;

use serde_yaml::Value;

use crate::bounded_process::{Deadline, run_command};

const STEP: Duration = Duration::from_secs(30);
const BODY: &str = "Draft opened at park so this repository's pull_request CI runs on the delivery. It merges through the factory merge gate.";

/// Open the PR off the park's call: GitHub being slow or refusing never
/// delays or fails a park, and the next re-park tries again.
pub(super) fn open_in_background(repo: PathBuf, title: String, branch: String, tip: String, target: String) {
    std::thread::spawn(move || {
        if let Err(error) = open(&repo, &crate::github_repo::gh_binary(), &title, &branch, &tip, &target) {
            tracing::warn!(%branch, %target, %error, "park did not open the delivery PR");
        }
    });
}

/// The PR URL when this call opened one: `None` when the repository's CI
/// already runs on a push to `branch` or no workflow runs on a PR into
/// `target`, or when a PR for the branch is open already.
fn open(repo: &Path, gh: &Path, title: &str, branch: &str, tip: &str, target: &str) -> Result<Option<String>, String> {
    if !needs_pull_request(&workflows_at(repo, tip), branch, target) {
        return Ok(None);
    }
    let slug = crate::github_repo::resolve_origin(repo, gh, STEP)?.canonical;
    let run = |args: &[&str]| -> Result<String, String> {
        let mut command = Command::new(gh);
        command.current_dir(repo).env("GH_HOST", "github.com").args(args);
        let output = run_command(&mut command, Deadline::after(STEP), STEP)
            .map_err(|_| format!("gh {} unavailable or timed out", args[0]))?;
        if !output.status.success() {
            // Provider diagnostics may include credentials.
            return Err(format!("gh {} {} failed", args[0], args[1]));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let existing = run(&["pr", "list", "--repo", &slug, "--base", target, "--head", branch, "--state", "open", "--json", "number", "--jq", "length"])?;
    if existing != "0" {
        return Ok(None);
    }
    run(&["pr", "create", "--draft", "--repo", &slug, "--base", target, "--head", branch, "--title", title, "--body", BODY]).map(Some)
}

/// The workflow files at `tip`, which is what a push or the PR's merge ref runs.
fn workflows_at(repo: &Path, tip: &str) -> Vec<String> {
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(repo).args(args);
        run_command(&mut command, Deadline::after(STEP), STEP)
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let Some(listing) = git(&["ls-tree", "--name-only", tip, ".github/workflows/"]) else {
        return Vec::new();
    };
    listing
        .lines()
        .filter(|path| path.ends_with(".yml") || path.ends_with(".yaml"))
        .filter_map(|path| git(&["show", &format!("{tip}:{path}")]))
        .collect()
}

/// A workflow runs on a PR into `target` and none runs on a push to `branch`.
fn needs_pull_request(workflows: &[String], branch: &str, target: &str) -> bool {
    let mut on_pull_request = false;
    for text in workflows {
        let Some(on) = serde_yaml::from_str::<Value>(text).ok().and_then(|workflow| workflow.get("on").cloned()) else {
            continue;
        };
        if runs_on(&on, "push", branch) {
            return false;
        }
        on_pull_request |= runs_on(&on, "pull_request", target);
    }
    on_pull_request
}

/// `on: push`, `on: [push, pull_request]` or `on: { push: { branches: [...] } }`.
fn runs_on(on: &Value, event: &str, branch: &str) -> bool {
    match on {
        Value::String(only) => only == event,
        Value::Sequence(events) => events.iter().any(|name| name.as_str() == Some(event)),
        Value::Mapping(events) => events.get(event).is_some_and(|filter| branch_allowed(filter, branch)),
        _ => false,
    }
}

fn branch_allowed(filter: &Value, branch: &str) -> bool {
    let (only, ignored) = (patterns(filter, "branches"), patterns(filter, "branches-ignore"));
    // A push filtered only by tags never runs for a branch.
    if only.is_empty() && ignored.is_empty() && (filter.get("tags").is_some() || filter.get("tags-ignore").is_some()) {
        return false;
    }
    (only.is_empty() || matches_any(&only, branch)) && !matches_any(&ignored, branch)
}

fn patterns(filter: &Value, key: &str) -> Vec<String> {
    match filter.get(key) {
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Sequence(many)) => many.iter().filter_map(|pattern| pattern.as_str().map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

/// GitHub filter order: a later `!pattern` removes what an earlier one matched.
fn matches_any(patterns: &[String], branch: &str) -> bool {
    patterns.iter().fold(false, |matched, pattern| match pattern.strip_prefix('!') {
        Some(excluded) => matched && !glob(excluded.as_bytes(), branch.as_bytes()),
        None => matched || glob(pattern.as_bytes(), branch.as_bytes()),
    })
}

/// GitHub's branch globs: `*` stops at `/`, `**` does not, `?` is one non-`/` character.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern {
        [] => text.is_empty(),
        [b'*', b'*', rest @ ..] => (0..=text.len()).any(|used| glob(rest, &text[used..])),
        [b'*', rest @ ..] => (0..=text.len())
            .take_while(|&used| used == 0 || text[used - 1] != b'/')
            .any(|used| glob(rest, &text[used..])),
        [b'?', rest @ ..] => text.first().is_some_and(|c| *c != b'/') && glob(rest, &text[1..]),
        [c, rest @ ..] => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A repository with `workflow` committed, its tip and a `gh` stub that logs its calls.
    fn fixture(workflow: &str) -> (tempfile::TempDir, String, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["remote", "add", "origin", "https://github.com/acme/app.git"]);
        std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        std::fs::write(repo.join(".github/workflows/ci.yml"), workflow).unwrap();
        git(repo, &["add", "."]);
        git(repo, &["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", "ci"]);
        let tip = git(repo, &["rev-parse", "HEAD"]);
        let (gh, log) = (dir.path().join("gh-stub"), dir.path().join("gh.log"));
        crate::test_paths::warm_stub(&gh, &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'repo view' ]; then printf '%s\\n' '{{\"nameWithOwner\":\"acme/app\"}}'; exit 0; fi\necho \"$@\" >> '{log}'\nif [ \"$1 $2\" = 'pr list' ]; then echo 0; fi\nif [ \"$1 $2\" = 'pr create' ]; then echo https://github.com/acme/app/pull/7; fi\n",
            log = log.display(),
        ));
        (dir, tip, gh, log)
    }

    /// The pulse-card incident: CI only on `pull_request`, so the factory branch got no checks.
    /// A repository that runs CI on a factory push (Cassy's own lane) gets no PR.
    #[test]
    fn park_opens_a_draft_pr_only_where_ci_waits_for_one_cas_0b77() {
        for waits_for_a_pr in [
            "name: CI\non:\n  pull_request:\n  push:\n    branches: [main]\n",
            "name: CI\non:\n  pull_request:\n  push:\n    tags-ignore: ['v*']\n",
        ] {
            let (dir, tip, gh, log) = fixture(waits_for_a_pr);
            let url = open(dir.path(), &gh, "Card", "factory/w-1", &tip, "epic/cards").unwrap();
            assert_eq!(url.as_deref(), Some("https://github.com/acme/app/pull/7"), "{waits_for_a_pr}");
            let calls = std::fs::read_to_string(&log).unwrap();
            assert!(calls.contains("pr create --draft --repo acme/app --base epic/cards --head factory/w-1 --title Card"), "{calls}");
        }

        for push_triggered in [
            "name: CI\non:\n  push:\n    branches:\n      - \"factory/**\"\n",
            "name: CI\non: [push, pull_request]\n",
        ] {
            let (dir, tip, gh, log) = fixture(push_triggered);
            assert_eq!(open(dir.path(), &gh, "Card", "factory/w-1", &tip, "main").unwrap(), None);
            assert!(!log.exists(), "no gh call for {push_triggered}");
        }
    }
}
