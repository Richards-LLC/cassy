//! The host-wide sweep's bounded worker pool (cas-c738).
//!
//! A project's phases print through the process-wide stdout/stderr capture in
//! `capture_phase_documents`, so two projects cannot refresh inside one process
//! without mixing their output. Each concurrent project runs in a
//! `cas update --refresh-project` child instead, with its own stdout. The
//! threads here only wait for children and hand each receipt back to the
//! sweep's own thread, which does everything that is shared: the registry,
//! retired-setting notices and running sessions.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use super::{ProjectRefreshReceipt, UpdateArgs};
use crate::cli::Cli;

/// Projects refreshed at once when `CAS_UPDATE_JOBS` does not say.
const DEFAULT_JOBS: usize = 4;

/// The most `CAS_UPDATE_JOBS` can ask for.
const MAX_JOBS: usize = 16;

/// How many projects to refresh at once: the `CAS_UPDATE_JOBS` setting when it
/// is a positive number, else the machine's cores up to [`DEFAULT_JOBS`]. `1`
/// is the serial sweep.
pub(super) fn pool_width(setting: Option<&str>, cores: usize) -> usize {
    setting
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|jobs| *jobs > 0)
        .map_or_else(|| cores.clamp(1, DEFAULT_JOBS), |jobs| jobs.min(MAX_JOBS))
}

/// Run `jobs` jobs, at most `width` at a time, on threads of their own.
///
/// `done` receives each job's result on the calling thread as it finishes, in
/// completion order, so it may hold state no other thread may touch. A job
/// that panics reports `None` and leaves the others running.
pub(super) fn run_pool<T: Send>(
    jobs: usize,
    width: usize,
    work: impl Fn(usize) -> T + Sync,
    mut done: impl FnMut(usize, Option<T>),
) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel::<(usize, Option<T>)>();
        for _ in 0..width.clamp(1, jobs.max(1)) {
            let sender = sender.clone();
            let (next, work) = (&next, &work);
            scope.spawn(move || {
                loop {
                    let job = next.fetch_add(1, Ordering::SeqCst);
                    if job >= jobs {
                        break;
                    }
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(job))).ok();
                    if sender.send((job, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        for (job, result) in receiver {
            done(job, result);
        }
    });
}

/// The child processes of one sweep: this binary, asked to refresh one project.
pub(super) struct Workers {
    exe: PathBuf,
    flags: Vec<OsString>,
    /// Where each worker leaves its receipt; removed with the sweep.
    receipts: tempfile::TempDir,
}

impl Workers {
    /// `None` when this process cannot launch itself again, as when an update
    /// has replaced its binary underneath it; the sweep then refreshes every
    /// project itself.
    pub(super) fn start(args: &UpdateArgs, cli: &Cli) -> Option<Self> {
        let exe = std::env::current_exe().ok().filter(|exe| exe.is_file())?;
        let receipts = tempfile::tempdir().ok()?;
        let mut flags: Vec<OsString> = Vec::new();
        if cli.json {
            flags.push("--json".into());
        }
        if cli.verbose {
            flags.push("--verbose".into());
        }
        flags.push("update".into());
        if args.keep_backup {
            flags.push("--keep-backup".into());
        }
        Some(Self { exe, flags, receipts })
    }

    /// Refresh `project` in a child process and read its receipt back, with
    /// whatever the child wrote to stderr. An `Err` says why the sweep must
    /// refresh the project itself.
    pub(super) fn refresh(
        &self,
        index: usize,
        project: &Path,
    ) -> Result<(ProjectRefreshReceipt, Vec<u8>), String> {
        let receipt_file = self.receipts.path().join(format!("{index}.json"));
        let output = Command::new(&self.exe)
            .args(&self.flags)
            .arg("--refresh-project")
            .arg(project)
            .arg("--project-receipt")
            .arg(&receipt_file)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("could not start: {error}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let last = stderr.lines().rev().find(|line| !line.trim().is_empty());
            return Err(format!("{}: {}", output.status, last.unwrap_or("no output").trim()));
        }
        let bytes = std::fs::read(&receipt_file).map_err(|error| format!("no receipt: {error}"))?;
        let receipt = serde_json::from_slice::<ProjectRefreshReceipt>(&bytes)
            .map_err(|error| format!("unreadable receipt: {error}"))?;
        Ok((receipt, output.stderr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn pool_width_follows_the_setting_else_the_cores_up_to_four() {
        assert_eq!(pool_width(None, 8), 4);
        assert_eq!(pool_width(None, 2), 2);
        assert_eq!(pool_width(None, 0), 1);
        assert_eq!(pool_width(Some("1"), 8), 1);
        assert_eq!(pool_width(Some(" 6 "), 2), 6);
        assert_eq!(pool_width(Some("500"), 2), MAX_JOBS);
        // Neither zero nor words make a pool.
        assert_eq!(pool_width(Some("0"), 8), 4);
        assert_eq!(pool_width(Some("many"), 8), 4);
    }

    #[test]
    fn pool_runs_jobs_concurrently_within_its_width_and_isolates_a_panic() {
        const WIDTH: usize = 3;
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let mut results: Vec<Option<usize>> = vec![None; 8];
        let mut finished = 0;

        run_pool(
            8,
            WIDTH,
            |job| {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                // The first jobs wait for a full pool; a serial one never gets there.
                let give_up = Instant::now() + Duration::from_secs(10);
                while job < WIDTH && running.load(Ordering::SeqCst) < WIDTH && Instant::now() < give_up {
                    std::thread::sleep(Duration::from_millis(1));
                }
                std::thread::sleep(Duration::from_millis(20));
                running.fetch_sub(1, Ordering::SeqCst);
                assert_ne!(job, 5, "one project's refresh blows up");
                job * 10
            },
            |job, result| {
                finished += 1;
                results[job] = result;
            },
        );

        assert_eq!(finished, 8, "every job reports, even the one that panicked");
        assert_eq!(peak.load(Ordering::SeqCst), WIDTH, "jobs overlap, up to the width and no more");
        for (job, result) in results.iter().enumerate() {
            let expected = (job != 5).then_some(job * 10);
            assert_eq!(*result, expected, "job {job}");
        }
    }
}
