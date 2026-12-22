//! Orphan process GC (cas-b7dd, GH #88).
//!
//! Containment (cas-99f5) stops *future* orphans; the server registry
//! (cas-7c93) tracks what agents start deliberately. This module cleans up
//! what already exists on a machine: processes still running inside a
//! worktree after whatever started them died, and registered servers whose
//! owning session is gone. Today the only remedy is `ps`/`lsof` archaeology
//! followed by a hand-typed `kill`.
//!
//! # Why this is the most dangerous code in the factory
//!
//! Every other GC in Cassy marks a record, renames a directory, or abandons a
//! queue row. This one sends signals to processes it did not start. Two
//! failure modes matter, and they pull in opposite directions:
//!
//! - **Killing something alive and wanted** — a developer's editor, a shared
//!   staging server, a test runner. Unrecoverable and infuriating.
//! - **Reporting a kill that killed nothing** — the `killpg`-on-a-non-leader
//!   trap the registry documents. The operator believes the port is free, and
//!   it is not.
//!
//! So: candidacy is narrow and evidence-based, every refusal is *named* in the
//! report rather than silently filtered, and the destructive path is gated
//! behind `force=true` AND an explicit `dry_run=false` — the same double gate
//! the target-cache GC uses, because a killed process is at least as
//! unrecoverable as a deleted cache.

use cas_runtime::process_liveness;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use super::server_registry::{RegisteredServer, ServerLiveness};

pub use crate::factory::sessions::orphan_gc::*;

/// Result of a cleanup pass. `killed`/`records_cleared` are zero on a dry run
/// by construction — nothing in `cleanup` acts unless `authorized`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupSummary {
    pub killed: Vec<u32>,
    pub records_cleared: Vec<String>,
    pub skipped: usize,
    pub would_kill: usize,
    pub errors: Vec<String>,
}

/// Act on a scanned report.
///
/// `authorized` is the caller's double gate (`force=true` AND an explicit
/// `dry_run=false`). When false this is a pure preview: it counts what it
/// *would* do and touches nothing.
///
/// Every kill revalidates the fingerprint immediately before signalling, so a
/// pid recycled between scan and execution is skipped rather than killed —
/// the same revalidate-at-execution contract the worktree and target-cache
/// GCs follow.
pub fn cleanup(cas_root: &Path, report: &OrphanReport, authorized: bool) -> CleanupSummary {
    let mut summary = CleanupSummary::default();

    for process in &report.processes {
        if !process.disposition.is_reapable() {
            summary.skipped += 1;
            continue;
        }
        if !authorized {
            summary.would_kill += 1;
            continue;
        }
        let killed = match process.process_group {
            Some(pgid) => kill_process_group_fingerprinted(pgid, process.starttime),
            None => super::server_registry::kill_process_tree_fingerprinted(
                process.pid,
                process.starttime,
            ),
        };
        match killed {
            Ok(true) => summary.killed.push(process.pid),
            Ok(false) => summary.skipped += 1,
            Err(error) => summary.errors.push(format!("pid {}: {error}", process.pid)),
        }
    }

    for server in &report.servers {
        match server.disposition {
            OrphanDisposition::RecordOnly => {
                if !authorized {
                    summary.would_kill += 1;
                    continue;
                }
                match super::server_registry::forget(cas_root, &server.record.id) {
                    Ok(()) => summary.records_cleared.push(server.record.id.clone()),
                    Err(error) => summary
                        .errors
                        .push(format!("registry {}: {error}", server.record.id)),
                }
            }
            OrphanDisposition::Reapable => {
                if !authorized {
                    summary.would_kill += 1;
                    continue;
                }
                // Route through the registry's own stop path: it re-checks the
                // fingerprint and signals the recorded pgid where required.
                // `killpg` on a non-leader names a group that does not exist
                // and silently kills nothing — the registry documents this,
                // and a "cleanup" that reports success while freeing no port
                // is worse than no cleanup at all.
                match super::server_registry::stop(cas_root, &server.record) {
                    Ok(outcome) => {
                        summary.killed.push(server.record.pid);
                        tracing::info!(
                            server = %server.record.name,
                            id = %server.record.id,
                            pid = server.record.pid,
                            outcome = ?outcome,
                            "cas-b7dd: reaped orphan server from a dead session"
                        );
                    }
                    Err(error) => summary
                        .errors
                        .push(format!("server {}: {error}", server.record.id)),
                }
            }
            _ => summary.skipped += 1,
        }
    }

    summary
}

fn kill_process_group_fingerprinted(pgid: u32, expected_starttime: Option<u64>) -> io::Result<bool> {
    let Some(expected) = expected_starttime else { return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refusing to signal a process group with no start-time fingerprint")); };
    if process_liveness::read_pid_starttime(pgid) != Some(expected) { return Ok(false); }
    #[cfg(unix)] {
        let rc = unsafe { libc::killpg(pgid as libc::pid_t, libc::SIGKILL) };
        if rc != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) { return Err(std::io::Error::last_os_error()); }
    }
    Ok(true)
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    use super::*;
    use crate::bounded_process::Command;
    use crate::factory::sessions::orphan_gc::tests::server_record;
    #[cfg(target_os = "linux")]
    use crate::factory::sessions::orphan_gc::tests::{
        PlantedProcess, kill_if_alive, plant_orphan, plant_orphan_command,
    };
    use std::time::{Duration, Instant};

    // ---------------------------------------------------------------
    // Planted orphans — the AC's end-to-end proof.
    // ---------------------------------------------------------------

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn planted_orphan_is_reported_and_reaped_only_when_authorized() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        let worktree = cas_root.join("worktrees/worker-a");
        std::fs::create_dir_all(&worktree).unwrap();

        // A wrapper sharing the runner's group must lose its child without
        // signalling that shared group (the npm-exec/node shape from GH #1248).
        let pid = plant_orphan_command(
            &worktree,
            "sh -c 'sleep 120 & echo $! > gc-child.pid; wait' >/dev/null 2>&1 </dev/null & echo $!",
        );
        let _wrapper = PlantedProcess(pid);
        let deadline = Instant::now() + Duration::from_secs(5);
        let child = loop {
            if let Some(child) = std::fs::read_to_string(worktree.join("gc-child.pid"))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok())
            {
                break child;
            }
            assert!(
                Instant::now() < deadline,
                "wrapper did not publish its child pid"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        let _child = PlantedProcess(child);
        assert_eq!(read_proc_stat(child).expect("child stat").ppid, pid);
        let live_sessions = HashSet::new();
        let protected = HashSet::new();

        let report = scan(&cas_root, &live_sessions, &protected, &HashSet::new());
        let found = report.processes.iter().find(|p| p.pid == pid);
        assert!(
            found.is_some(),
            "planted orphan {pid} must appear in the report; got {:?}",
            report.processes
        );
        let found = found.unwrap();
        assert_eq!(found.disposition, OrphanDisposition::Reapable);
        assert!(found.cwd.starts_with(&worktree));
        assert!(report.render().contains(&pid.to_string()));

        // Dry run (the default posture) must not kill anything.
        let preview = cleanup(&cas_root, &report, false);
        assert_eq!(preview.killed, Vec::<u32>::new());
        assert_eq!(preview.would_kill, 1);
        assert!(
            process_liveness::pid_alive(pid),
            "a preview must never kill: pid {pid} should still be alive"
        );

        assert!(
            process_liveness::pid_alive(child),
            "preview killed the child"
        );

        // Authorized run reaps the wrapper and its fingerprinted child.
        let done = cleanup(&cas_root, &report, true);
        assert_eq!(done.killed, vec![pid], "errors: {:?}", done.errors);

        for victim in [pid, child] {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && read_proc_stat(victim).is_some_and(|s| s.state != 'Z')
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            assert!(
                read_proc_stat(victim).is_none_or(|s| s.state == 'Z'),
                "wrapper {pid} and child {child} must both be dead; survivor {victim}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn a_live_workers_own_process_group_is_never_reaped() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        let worktree = cas_root.join("worktrees/worker-a");
        std::fs::create_dir_all(&worktree).unwrap();

        let pid = plant_orphan(&worktree);
        // Claim the orphan's process group as a live worker's.
        let pgid = read_proc_stat(pid).expect("stat").pgid;
        let protected: HashSet<u32> = [pgid].into_iter().collect();

        let report = scan(&cas_root, &HashSet::new(), &protected, &HashSet::new());
        let found = report
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .expect("still reported, but spared");
        assert_eq!(found.disposition, OrphanDisposition::SparedLiveOwner);

        let done = cleanup(&cas_root, &report, true);
        assert!(done.killed.is_empty(), "a live-owned process must survive");
        assert!(process_liveness::pid_alive(pid));
        kill_if_alive(pid);
    }

    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn deregistered_worker_pane_in_its_worktree_is_reported_and_group_reaped() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        let worktree = cas_root.join("worktrees/worker-a");
        std::fs::create_dir_all(&worktree).unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "exec sleep 120"]).current_dir(&worktree).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        unsafe { command.pre_exec(|| { if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) } }); }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && read_proc_stat(pid).is_none_or(|stat| stat.pgid != pid) { std::thread::sleep(Duration::from_millis(10)); }
        let roots: HashSet<PathBuf> = [worktree].into_iter().collect();
        let report = scan(&cas_root, &HashSet::new(), &HashSet::new(), &roots);
        let pane = report.processes.iter().find(|process| process.pid == pid).expect("synthetic pane reported");
        assert_eq!(pane.class, OrphanProcessClass::DeregisteredWorkerPane);
        assert_eq!(pane.disposition, OrphanDisposition::Reapable);
        let done = cleanup(&cas_root, &report, true);
        assert_eq!(done.killed, vec![pid]);
        child.wait().unwrap();
        assert!(read_proc_stat(pid).is_none(), "reaped direct child must not remain Z");
    }

    /// cas-4614 (GH #107) end-to-end, and the counterpart to
    /// `a_live_workers_own_process_group_is_never_reaped`: the same setup —
    /// an adopted process claimed by a live worker's process group — flips
    /// from spared to reapable purely because the process is named `rustc`.
    ///
    /// This is the real incident: a `cargo` was killed, its `rustc` children
    /// were adopted by init but stayed in the live worker's group, the report
    /// said "spared (live owner)", and one of them went on to block a later
    /// build in a different `CARGO_TARGET_DIR` for 57 minutes.
    #[cfg(target_os = "linux")]
    // app-test #[test]
    pub fn orphaned_rustc_in_a_live_workers_group_is_reaped() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        let worktree = cas_root.join("worktrees/worker-a");
        std::fs::create_dir_all(&worktree).unwrap();

        // `comm` is the basename of the running executable, so a copy of the
        // shell named `rustc` is indistinguishable from the real thing to the
        // scanner — which is exactly what we want to exercise.
        //
        // It must be the shell and not `sleep`: coreutils ships as a
        // multi-call binary that dispatches on argv[0] and exits with
        // "unknown program 'rustc'" when renamed. The shell keeps running
        // under any name.
        //
        // The `; true` is load-bearing. Given a single simple command, bash
        // execs it in place rather than forking, so the process would replace
        // itself with `sleep` and `comm` would read "sleep" — the first
        // version of this test failed exactly that way. A trailing statement
        // forces bash to stay resident as the parent.
        //
        // The pid comes from `$!` — the process this test started. Never
        // select build tools by name on a shared host: `pgrep -x rustc` will
        // cheerfully match another worker's live compile.
        let fake_rustc = temp.path().join("rustc");
        std::fs::copy("/bin/bash", &fake_rustc).expect("copy bash -> rustc");

        // GH #113 (cas-d9a9): on a loaded host the decoy can be gone before the
        // test ever stats it — the run that filed the bug panicked at
        // `read_proc_stat(pid).expect("stat")`. A plant that never came up is a
        // property of the host, not evidence about the GC, so re-plant instead
        // of failing. Every genuine-failure path below is still a hard panic,
        // and each one re-checks liveness first: a decoy that is demonstrably
        // still alive and unreaped fails the test on the first attempt, exactly
        // as before. Only "the process is gone" buys another attempt, so this
        // cannot mask a GC that declines to reap a live orphan.
        for attempt in 1..=PLANT_ATTEMPTS {
            let pid = {
                let output = Command::new("sh")
                    .arg("-c")
                    .arg(format!(
                        "{} -c 'sleep 120; true' >/dev/null 2>&1 </dev/null & echo $!",
                        fake_rustc.display()
                    ))
                    .current_dir(&worktree)
                    .output()
                    .expect("spawn fake rustc orphan");
                let pid: u32 = String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .parse()
                    .expect("orphan pid");
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if matches!(
                        parent_state(read_proc_stat(pid).map(|s| s.ppid).unwrap_or(1)),
                        ParentState::Reaped | ParentState::Gone
                    ) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                pid
            };

            // Guard before the first assertion: everything below can panic,
            // and a re-planted attempt must not leak the previous decoy.
            let _guard = PlantedProcess(pid);

            // Vanished (or already a zombie, which `scan` deliberately skips)
            // between plant and stat: nothing to observe, plant another one.
            let Some(stat) = read_proc_stat(pid).filter(|s| s.state != 'Z') else {
                continue;
            };
            assert_eq!(
                stat.comm, "rustc",
                "the planted orphan must look like rustc"
            );
            // Claim its process group as a live worker's — the exact condition
            // that used to spare it.
            let protected: HashSet<u32> = [stat.pgid].into_iter().collect();

            let report = scan(&cas_root, &HashSet::new(), &protected, &HashSet::new());
            let Some(found) = report.processes.iter().find(|p| p.pid == pid) else {
                // Absent from the report *and* still running is the real bug
                // this test exists to catch. Absent because it exited during
                // the scan is not.
                assert!(
                    !process_liveness::pid_alive(pid),
                    "planted rustc orphan {pid} is alive but missing from the report; \
                     got {:?}",
                    report.processes
                );
                continue;
            };
            assert!(
                found.build_tool,
                "comm rustc must set the build_tool flag (scan saw comm={:?})",
                found.comm
            );
            assert_eq!(
                found.disposition,
                OrphanDisposition::Reapable,
                "an orphaned build tool must not be spared by a live process group"
            );
            assert!(
                report
                    .render()
                    .contains("build tool with no parent to report to"),
                "the report must say why it is reapable despite the live owner"
            );

            let done = cleanup(&cas_root, &report, true);
            if !done.killed.contains(&pid) {
                // `kill_process_tree_fingerprinted` reports `Ok(false)` — skipped, not
                // killed — for a pid that exited between scan and cleanup. A
                // still-live pid means the GC genuinely refused to reap it.
                assert!(
                    !process_liveness::pid_alive(pid),
                    "the orphaned rustc should actually be reaped (summary: {done:?})"
                );
                continue;
            }
            // Proved it end to end; `_guard` reaps on the failure path too.
            return;
        }

        panic!(
            "planted `rustc` decoy exited before it could be observed in all \
             {PLANT_ATTEMPTS} attempts — the host could not keep a background \
             process alive, so this run proves nothing about the GC"
        );
    }

    /// How many times `orphaned_rustc_in_a_live_workers_group_is_reaped` will
    /// re-plant its decoy when the decoy dies before it can be observed.
    /// Consecutive plant failures are independent host-load events, so a
    /// handful of attempts makes the spurious-red probability negligible
    /// without ever weakening an assertion.
    #[cfg(target_os = "linux")]
    const PLANT_ATTEMPTS: usize = 5;

    // app-test #[test]
    pub fn stale_registry_entry_for_a_dead_session_is_reported_and_its_record_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();

        // A record whose process is genuinely gone. NOT pid 0: `kill(0, 0)`
        // signals the caller's own process group and reports success, so pid 0
        // reads as *alive* — it would classify Unverifiable, not Gone. Use a
        // pid we watched exit instead.
        let dead_pid = {
            let mut child = Command::new("true").spawn().expect("spawn");
            child.wait().expect("reap");
            child.id()
        };
        let mut record = server_record(dead_pid, false, Some("dead-session"));
        record.pid_starttime = None;
        super::super::server_registry::write_record(&cas_root, &record).unwrap();

        let report = scan(&cas_root, &HashSet::new(), &HashSet::new(), &HashSet::new());
        let found = report
            .servers
            .iter()
            .find(|s| s.record.id == record.id)
            .expect("stale registry entry must be reported");
        assert_eq!(found.disposition, OrphanDisposition::RecordOnly);
        assert!(report.render().contains("dead-session"));

        let preview = cleanup(&cas_root, &report, false);
        assert!(preview.records_cleared.is_empty());
        assert!(
            super::super::server_registry::find(&cas_root, &record.id)
                .unwrap()
                .is_some(),
            "a preview must leave the record in place"
        );

        let done = cleanup(&cas_root, &report, true);
        assert_eq!(done.records_cleared, vec![record.id.clone()]);
        assert!(
            super::super::server_registry::find(&cas_root, &record.id)
                .unwrap()
                .is_none(),
            "an authorized cleanup clears the stale record"
        );
    }

    // app-test #[test]
    pub fn shared_registry_entry_from_a_dead_session_survives_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let cas_root = temp.path().join(".cas");
        std::fs::create_dir_all(&cas_root).unwrap();

        // Point the record at a process that really is alive (this test
        // process), so liveness resolves Live and only the shared flag can
        // spare it.
        let self_pid = std::process::id();
        let mut record = server_record(self_pid, true, Some("dead-session"));
        record.pid_starttime = process_liveness::read_pid_starttime(self_pid);
        super::super::server_registry::write_record(&cas_root, &record).unwrap();

        let report = scan(&cas_root, &HashSet::new(), &HashSet::new(), &HashSet::new());
        let found = report
            .servers
            .iter()
            .find(|s| s.record.id == record.id)
            .expect("shared entry is still reported");
        assert_eq!(found.disposition, OrphanDisposition::SparedShared);

        let done = cleanup(&cas_root, &report, true);
        assert!(
            done.killed.is_empty(),
            "a shared server must never be reaped by GC"
        );
        assert!(
            super::super::server_registry::find(&cas_root, &record.id)
                .unwrap()
                .is_some(),
            "and its record must stay"
        );
    }
}
