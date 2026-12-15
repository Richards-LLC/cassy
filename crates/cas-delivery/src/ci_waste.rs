//! Factory CI waste guards (cas-fee3, gabber CI audit cassy#1513).
//!
//! Gabber spent 43% of 1,000 CI runs re-running a ready epic→staging PR on
//! every supervisor merge, and 15% on runs the next merge cancelled. Two small
//! guards follow: an epic PR opens as a draft, so the release PR is the one
//! CI gate, and a supervisor merging into the same branch many times in a
//! short window is told to batch.

use std::path::Path;
use crate::bounded_process::Command;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

use crate::bounded_process::{Deadline, run_command};

/// Merges into one branch inside [`BATCH_WINDOW_MINUTES`] that earn a
/// batching notice.
pub(crate) const BATCH_MERGE_THRESHOLD: usize = 3;
pub(crate) const BATCH_WINDOW_MINUTES: u32 = 30;

/// The refusal for `gh pr create` from an `epic/*` head without `--draft`.
/// The head is `--head`/`-H`, else the checked-out branch.
pub(crate) fn epic_pr_draft_refusal(
    command: &str,
    current_branch: impl Fn() -> Option<String>,
) -> Option<String> {
    for statement in command.split(['\n', ';', '|', '&']) {
        let tokens: Vec<&str> = statement
            .split_whitespace()
            .map(|token| token.trim_matches(|ch: char| matches!(ch, '\'' | '"' | '`')))
            .filter(|token| !token.is_empty())
            .collect();
        let Some(gh) = tokens.iter().position(|token| *token == "gh" || token.ends_with("/gh")) else {
            continue;
        };
        if tokens.get(gh + 1) != Some(&"pr") || tokens.get(gh + 2) != Some(&"create") {
            continue;
        }
        let args = &tokens[gh + 3..];
        if args.iter().any(|arg| matches!(*arg, "--draft" | "-d")) {
            continue;
        }
        let head = args
            .iter()
            .enumerate()
            .find_map(|(index, arg)| {
                arg.strip_prefix("--head=")
                    .map(str::to_string)
                    .or_else(|| matches!(*arg, "--head" | "-H").then(|| args.get(index + 1).map(|v| v.to_string())).flatten())
            })
            .or_else(&current_branch);
        let Some(head) = head.filter(|head| head.rsplit(':').next().is_some_and(|branch| branch.starts_with("epic/")))
        else {
            continue;
        };
        return Some(format!(
            "🚫 EPIC PR NOT DRAFT: open the {head} PR with `--draft`. Every merge into a ready epic PR reruns its full CI \
             and cancels the last run (gabber: 43% of all CI). The release PR is the gate: mark it ready with \
             `gh pr ready` only then. Note GitHub still runs `pull_request` workflows on drafts unless the \
             workflow skips them (`if: github.event.pull_request.draft == false`) and lists \
             `ready_for_review` in its `pull_request` types, so the checks run when the PR is marked ready \
             instead of the skipped draft run counting as a pass."
        ));
    }
    None
}

/// A batching notice when `target` has received [`BATCH_MERGE_THRESHOLD`]
/// or more merges in the last [`BATCH_WINDOW_MINUTES`] minutes.
pub(crate) fn merge_batching_notice(
    repo: &Path,
    target: &str,
    github_repo: Option<&str>,
) -> Option<String> {
    let now = Utc::now();
    let since = now - TimeDelta::minutes(i64::from(BATCH_WINDOW_MINUTES));
    let git_since = format!("--since={}", since.to_rfc3339());
    let output = Command::new("git")
        .args([
            "log",
            "--first-parent",
            "--merges",
            &git_since,
            "--format=%H",
            target,
            "--",
        ])
        .current_dir(repo)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    let merges = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .count();
    (merges >= BATCH_MERGE_THRESHOLD).then(|| {
        let timing = github_repo
            .and_then(|slug| cancelled_ci_time(repo, slug, target, since, now))
            .map_or_else(
                || "Cancelled CI run-minutes unavailable from GitHub.".into(),
                |time| time.notice(),
            );
        format!(
            "⏱️ Batch: {merges} merges into {target} in the last {BATCH_WINDOW_MINUTES} min. \
             {timing} Merge ready deliveries together."
        )
    })
}

fn cancelled_ci_time(
    repo: &Path,
    slug: &str,
    target: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<CancelledRunTime> {
    let _background = crate::gh_budget::background();
    let deadline = Deadline::after(Duration::from_secs(2));
    let binary = crate::github_repo::gh_binary();
    let read = |args: &[&str]| {
        let remaining = deadline.remaining();
        if remaining.is_zero() {
            return None;
        }
        let mut command = Command::new(&binary);
        command
            .current_dir(repo)
            .env("GH_HOST", "github.com")
            .arg("api")
            .args(args);
        let output = run_command(&mut command, deadline, remaining).ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice::<Value>(&output.stdout).ok()
    };
    let listing = read(&[
        "--method",
        "GET",
        "--cache",
        "30s",
        &format!("repos/{slug}/actions/runs"),
        "-f",
        &format!("branch={target}"),
        "-f",
        "status=cancelled",
        "-f",
        "per_page=100",
    ])?;
    cancelled_run_time(&listing, slug, target, since, now, |id, attempt| {
        read(&[
            "--cache",
            "30m",
            &format!("repos/{slug}/actions/runs/{id}/attempts/{attempt}/jobs?per_page=100"),
        ])
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct CancelledRunTime {
    millis: i64,
    measured: usize,
    missing: usize,
    incomplete_listing: bool,
}

impl CancelledRunTime {
    fn notice(&self) -> String {
        let mut notice = if self.measured == 0 && (self.missing > 0 || self.incomplete_listing) {
            "Cancelled CI run-minutes unavailable for this window.".to_string()
        } else {
            format!(
                "{:.2} cancelled CI run-minutes measured on this branch.",
                self.millis as f64 / 60_000.0
            )
        };
        if self.missing > 0 {
            notice.push_str(&format!(
                " Excluded {} cancelled runs with missing or invalid timing evidence.",
                self.missing
            ));
        }
        if self.incomplete_listing {
            notice.push_str(" The GitHub run list was incomplete.");
        }
        notice
    }
}

fn cancelled_run_time(
    listing: &Value,
    slug: &str,
    target: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    mut jobs: impl FnMut(u64, u64) -> Option<Value>,
) -> Option<CancelledRunTime> {
    let runs = listing["workflow_runs"].as_array()?;
    let mut time = CancelledRunTime {
        incomplete_listing: listing["total_count"].as_u64() != Some(runs.len() as u64),
        ..CancelledRunTime::default()
    };
    for run in runs {
        if run["status"] != "completed"
            || run["conclusion"] != "cancelled"
            || run["head_branch"] != target
            || !run["head_repository"]["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(slug))
            || !matches!(run["event"].as_str(), Some("push" | "pull_request"))
            || timestamp(&run["updated_at"]).is_some_and(|updated| updated < since)
        {
            continue;
        }
        match run_span(run, &mut jobs) {
            Some((start, end)) if (since..=now).contains(&end) => {
                time.millis += (end - start).num_milliseconds();
                time.measured += 1;
            }
            Some(_) => {}
            None => time.missing += 1,
        }
    }
    Some(time)
}

fn run_span(
    run: &Value,
    jobs: &mut impl FnMut(u64, u64) -> Option<Value>,
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let start = timestamp(&run["run_started_at"])?;
    let response = jobs(run["id"].as_u64()?, run["run_attempt"].as_u64()?)?;
    let jobs = response["jobs"].as_array()?;
    if response["total_count"].as_u64()? != jobs.len() as u64 {
        return None;
    }
    let end = jobs
        .iter()
        .filter(|job| job["conclusion"] != "skipped")
        .map(|job| timestamp(&job["completed_at"]))
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .max()?;
    (end >= start).then_some((start, end))
}

fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// gabber: the long-lived epic→staging PR reran the full battery on
    /// each of 53 merges. A ready epic PR is refused; a draft is not.
    #[test]
    fn an_epic_pr_opens_as_a_draft_cas_fee3() {
        let none = || None;
        let refused = epic_pr_draft_refusal(
            "gh pr create --base staging --head epic/rebuild-cas-0ab0 --title Rebuild",
            none,
        )
        .expect("a ready epic PR is refused");
        assert!(refused.contains("--draft"), "{refused}");
        assert!(
            epic_pr_draft_refusal("gh pr create --base staging --head epic/rebuild-cas-0ab0 --draft", none).is_none()
        );
        assert!(
            epic_pr_draft_refusal("gh pr create --base staging --title Rebuild", || Some("epic/rebuild-cas-0ab0".into()))
                .is_some(),
            "a PR from a checked-out epic branch is an epic PR"
        );
        assert!(
            epic_pr_draft_refusal("gh pr create --base main --head factory/w-cas-1", none).is_none(),
            "a delivery PR is not an epic PR"
        );
    }

    #[test]
    fn repeated_merges_into_one_branch_earn_a_batching_notice_cas_fee3() {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path();
        let git = |args: &[&str]| {
            let out = crate::bounded_process::Command::new("git")
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .current_dir(repo)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q", "-b", "epic/x"]);
        git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        let merge = |n: usize| {
            git(&["checkout", "-q", "-b", &format!("w{n}")]);
            git(&["commit", "-q", "--allow-empty", "-m", &format!("work {n}")]);
            git(&["checkout", "-q", "epic/x"]);
            git(&["merge", "-q", "--no-ff", "-m", &format!("merge {n}"), &format!("w{n}")]);
        };
        merge(1);
        merge(2);
        assert!(merge_batching_notice(repo, "epic/x", None).is_none());
        merge(3);
        assert!(merge_batching_notice(repo, "epic/x", None).is_some());
    }

    #[test]
    fn cancelled_ci_time_uses_attempt_completion_and_excludes_unmeasurable_runs() {
        use serde_json::json;

        let slug = "Richards-LLC/cassy";
        let target = "factory/ready-otter-3";
        let run = |id: u64, branch: &str, start: Value| {
            json!({
                "id": id, "run_attempt": 1, "head_branch": branch, "head_repository": {"full_name": slug},
                "event": "push", "status": "completed", "conclusion": "cancelled", "run_started_at": start,
                "updated_at": "2026-12-05T04:16:54Z"
            })
        };
        let listing = json!({"total_count": 5, "workflow_runs": [
            run(47474960633, target, json!("2026-12-05T03:45:08Z")),
            run(2, target, json!("2026-12-05T03:40:00Z")),
            run(3, target, json!("2026-12-05T04:00:00Z")),
            run(4, target, Value::Null),
            run(5, "another-branch", json!("2026-12-05T04:00:00Z"))
        ]});
        let job = |id: u64, conclusion: &str, completed_at: &str| {
            json!({
                "id": id, "conclusion": conclusion, "completed_at": completed_at,
            })
        };
        let now = timestamp(&json!("2026-12-05T04:17:00Z")).unwrap();
        let since = now - TimeDelta::minutes(30);
        let timing = cancelled_run_time(&listing, slug, target, since, now, |id, attempt| {
            assert_eq!(attempt, 1);
            let jobs = match id {
                47474960633 => vec![
                    job(145532659912, "cancelled", "2026-12-05T03:47:41Z"),
                    job(145532659314, "success", "2026-12-05T04:06:48Z"),
                    job(145540843171, "success", "2026-12-05T04:16:53Z"),
                ],
                2 => vec![job(1, "cancelled", "2026-12-05T03:46:59Z")],
                3 => vec![json!({"conclusion": "cancelled", "completed_at": null})],
                _ => panic!("unexpected attempt lookup for run {id}"),
            };
            Some(json!({"total_count": jobs.len(), "jobs": jobs}))
        })
        .unwrap();
        assert_eq!(
            timing,
            CancelledRunTime {
                millis: 1_905_000,
                measured: 1,
                missing: 2,
                incomplete_listing: false,
            }
        );
    }
}
