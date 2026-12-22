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
use crate::bounded_process::Command;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use super::{ProjectRefreshReceipt, UpdateArgs};
use crate::cli::Cli;

const DEFAULT_JOBS: usize = 4;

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
fn run_pool<T: Send>(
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

/// Run `jobs` jobs through [`run_pool`], handing each result to `done` as it
/// arrives. A job that fails or panics is not retried inside the pool: once
/// every worker thread has finished, `fallback` redoes it on the calling
/// thread, one at a time, so the work never exceeds `width`. Returns how many
/// jobs fell back.
pub(super) fn run_with_fallback<T: Send>(
    jobs: usize,
    width: usize,
    work: impl Fn(usize) -> Result<T, String> + Sync,
    mut fallback: impl FnMut(usize, &str) -> T,
    mut done: impl FnMut(usize, T),
) -> usize {
    let mut failed: Vec<(usize, String)> = Vec::new();
    run_pool(jobs, width, work, |job, outcome| match outcome {
        Some(Ok(value)) => done(job, value),
        Some(Err(why)) => failed.push((job, why)),
        None => failed.push((job, "its thread panicked".to_owned())),
    });
    let fell_back = failed.len();
    for (job, why) in failed {
        done(job, fallback(job, &why));
    }
    fell_back
}

pub(super) const SWEEP_TOKEN_ENV: &str = "CAS_UPDATE_SWEEP_TOKEN";

const SWEEP_TOKEN_FILE: &str = ".sweep-token";

/// Whether `receipt_file` sits in the directory a running sweep made, which
/// holds that sweep's token, and `token` is that token. `--refresh-project`
/// writes into the named project, so only the sweep's own workers may use it.
pub(super) fn launched_by_sweep(receipt_file: &Path, token: Option<&str>) -> bool {
    let (Some(dir), Some(token)) = (receipt_file.parent(), token) else {
        return false;
    };
    !token.is_empty()
        && std::fs::read_to_string(dir.join(SWEEP_TOKEN_FILE)).is_ok_and(|saved| saved == token)
}

/// Beside its receipt, the file a worker writes when it waits for its database.
pub(super) fn busy_file(receipt_file: &Path) -> PathBuf {
    receipt_file.with_extension("busy")
}

const BUSY_POLL: std::time::Duration = std::time::Duration::from_millis(500);

pub(super) struct Workers {
    exe: PathBuf,
    flags: Vec<OsString>,
    receipts: tempfile::TempDir,
    token: String,
}

impl Workers {
    /// `None` when this process cannot launch itself again, as when an update
    /// has replaced its binary underneath it; the sweep then refreshes every
    /// project itself.
    pub(super) fn start(args: &UpdateArgs, cli: &Cli) -> Option<Self> {
        let exe = std::env::current_exe().ok().filter(|exe| exe.is_file())?;
        let receipts = tempfile::tempdir().ok()?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        std::fs::write(receipts.path().join(SWEEP_TOKEN_FILE), &token).ok()?;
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
        Some(Self { exe, flags, receipts, token })
    }

    /// Refresh `project` in a child process and read its receipt back, with
    /// whatever the child wrote to stderr. An `Err` says why the sweep must
    /// refresh the project itself. `busy` runs if the child reports that it is
    /// waiting for its database; its own output is held until it exits.
    pub(super) fn refresh(
        &self,
        index: usize,
        project: &Path,
        busy: impl FnOnce() + Send,
    ) -> Result<(ProjectRefreshReceipt, Vec<u8>), String> {
        let receipt_file = self.receipts.path().join(format!("{index}.json"));
        let busy_file = busy_file(&receipt_file);
        let output = std::thread::scope(|scope| {
            let (running, exited) = mpsc::channel::<()>();
            scope.spawn(move || {
                while exited.recv_timeout(BUSY_POLL) == Err(mpsc::RecvTimeoutError::Timeout) {
                    if busy_file.exists() {
                        return busy();
                    }
                }
            });
            let output = Command::new(&self.exe)
                .args(&self.flags)
                .env(SWEEP_TOKEN_ENV, &self.token)
                .arg("--refresh-project")
                .arg(project)
                .arg("--project-receipt")
                .arg(&receipt_file)
                .stdin(Stdio::null())
                .output();
            drop(running);
            output
        })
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
        assert_eq!(pool_width(Some("0"), 8), 4);
        assert_eq!(pool_width(Some("many"), 8), 4);
    }

    #[test]
    fn only_a_worker_holding_the_sweeps_token_may_refresh_a_project() {
        let sweep = tempfile::tempdir().unwrap();
        let receipt = sweep.path().join("0.json");
        std::fs::write(sweep.path().join(SWEEP_TOKEN_FILE), "secret").unwrap();
        assert!(launched_by_sweep(&receipt, Some("secret")));
        assert!(!launched_by_sweep(&receipt, Some("guess")));
        assert!(!launched_by_sweep(&receipt, Some("")));
        assert!(!launched_by_sweep(&receipt, None));
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(!launched_by_sweep(&elsewhere.path().join("0.json"), Some("secret")));
    }

    #[cfg(unix)]
    #[test]
    fn a_waiting_worker_is_reported_before_it_exits() {
        use std::os::unix::fs::PermissionsExt;
        let receipts = tempfile::tempdir().unwrap();
        let exe = receipts.path().join("worker");
        // Exits with 7 only once the report has arrived, else 8.
        let script = r#"#!/bin/sh
dir=$(dirname "$0")
touch "$dir/0.busy"
for _ in $(seq 200); do [ -e "$dir/seen" ] && exit 7; sleep 0.05; done
exit 8
"#;
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let seen = receipts.path().join("seen");
        let workers = Workers { exe, flags: Vec::new(), receipts, token: "token".into() };
        let result =
            workers.refresh(0, Path::new("project"), || std::fs::write(&seen, "").unwrap());
        assert!(result.err().unwrap().contains("7"), "reported only after the worker gave up");
    }

    #[test]
    fn failed_jobs_fall_back_after_the_pool_and_every_refresh_stays_within_the_width() {
        const WIDTH: usize = 3;
        let running = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let enter = || {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
        };
        let leave = || {
            std::thread::sleep(Duration::from_millis(20));
            running.fetch_sub(1, Ordering::SeqCst);
        };
        let mut results: Vec<Option<usize>> = vec![None; 8];

        let fell_back = run_with_fallback(
            8,
            WIDTH,
            |job| {
                enter();
                // The first jobs wait for a full pool; a serial one never gets there.
                let give_up = Instant::now() + Duration::from_secs(10);
                while job < WIDTH && running.load(Ordering::SeqCst) < WIDTH && Instant::now() < give_up {
                    std::thread::sleep(Duration::from_millis(1));
                }
                leave();
                assert_ne!(job, 5, "one project's refresh blows up");
                if job == 2 { Err("its worker exited".to_owned()) } else { Ok(job * 10) }
            },
            |job, _why| {
                enter();
                leave();
                job * 10 + 1
            },
            |job, value| {
                assert!(results[job].replace(value).is_none(), "job {job} reports once");
            },
        );

        assert_eq!(fell_back, 2, "the erroring job and the panicking one");
        assert_eq!(peak.load(Ordering::SeqCst), WIDTH, "jobs overlap, up to the width and no more, fallbacks included");
        let expected = [0, 10, 21, 30, 40, 51, 60, 70].map(Some);
        assert_eq!(results, expected);
    }
}
