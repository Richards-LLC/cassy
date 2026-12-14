use std::path::Path;
use std::time::{Duration, Instant};

use crate::bounded_process::Command;
use crate::gh_budget;
use crate::ui::factory::daemon::runtime::{ci_watch, merge_queue_ejection::FailedRunLookups};

/// `cas factory ci-watch-dry-run`: the daemon poll's GitHub reads at the
/// daemon's cadence for `minutes`, persisting nothing; returns the calls spent.
pub(super) fn ci_watch_dry_run(
    cas_dir: &Path,
    session: &str,
    minutes: u64,
) -> anyhow::Result<String> {
    let project = cas_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("project repository missing"))?;
    // The daemon watches main plus its workers' branches.
    let worktrees = Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(project)
        .output()?;
    let mut watched: std::collections::BTreeSet<String> =
        String::from_utf8_lossy(&worktrees.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("branch refs/heads/"))
            .filter(|branch| branch.starts_with("factory/"))
            .map(str::to_string)
            .collect();
    watched.insert("main".into());
    let started = Instant::now();
    let window = Duration::from_secs(minutes * 60);
    let (mut queued, mut armed, mut held) = Default::default();
    let lookups = FailedRunLookups::default();
    let mut polls = 0;
    while started.elapsed() < window {
        let poll = ci_watch::read_github(
            cas_dir, project, session, &watched, &queued, &armed, &held, &lookups,
        );
        polls += 1;
        let pending = match poll {
            Ok(poll) => {
                queued = poll.queue_poll.queued_prs;
                armed = poll.queue_poll.auto_merge_prs;
                held = poll.queue_poll.held_exits;
                poll.ci_wakes.1
            }
            Err(error) => {
                eprintln!("poll {polls}: {error}");
                false
            }
        };
        std::thread::sleep(ci_watch::ci_watch_interval(pending, !queued.is_empty()));
    }
    let usage = gh_budget::usage(started.elapsed() + Duration::from_secs(1), 10);
    let hours = started.elapsed().as_secs_f64() / 3600.0;
    let mut report = format!(
        "{polls} polls over {:.1} min, {} branches watched: {} gh calls ({:.0}/h), {} GraphQL ({:.0}/h), {} free 304s, {} deferred locally",
        started.elapsed().as_secs_f64() / 60.0,
        watched.len(),
        usage.total,
        usage.total as f64 / hours,
        usage.graphql,
        usage.graphql as f64 / hours,
        usage.not_modified,
        usage.refused
    );
    for (caller, class, n) in &usage.top {
        report.push_str(&format!(
            "\n  {n:>5}  {:>6.0}/h  {class}  ({caller})",
            *n as f64 / hours
        ));
    }
    Ok(report)
}
