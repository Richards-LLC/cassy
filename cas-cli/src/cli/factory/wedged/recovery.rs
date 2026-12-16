//! Worker termination and lease recovery.

use anyhow::{Context, Result, anyhow, bail};
use std::path::Path;
use std::time::Duration;

#[cfg(target_os = "macos")]
use crate::agent_id::{macos_bsd_info, process_executable};

#[cfg(target_os = "linux")]
use super::is_zombie_state;
#[cfg(target_os = "macos")]
use super::ResolvedWorker;
#[cfg(target_os = "macos")]
use cas_runtime::worker_process::macos_descendant_pids;
use super::{RealProcessTable, find_worker_pid, resolve_worker};

/// Convert `pid` to its process GROUP LEADER's pid via `getpgid()` (cas-a91b).
/// `find_worker_pid`'s environ-based fallback (Codex workers) can still
/// resolve a descendant rather than the actual session leader, since
/// `CAS_AGENT_NAME` is inherited by every child process. Converting through
/// the kernel's own process-group bookkeeping — rather than assuming the
/// resolved pid IS the pgid — is what makes `killpg` safe to call on it:
/// descendants stay in their parent's process group unless they explicitly
/// detach (`setsid`/`setpgid`), so `getpgid(descendant_pid)` correctly
/// returns the leader's pid. Returns `None` if the process is already gone
/// (`getpgid` fails, e.g. ESRCH) — callers fall back to the original pid,
/// which the subsequent liveness/kill checks handle as "already dead".
fn resolve_group_leader_pid(pid: u32) -> Option<u32> {
    let pgid = unsafe { libc::getpgid(pid as libc::pid_t) };
    if pgid < 0 { None } else { Some(pgid as u32) }
}

/// Pick which pid [`execute_kill`] targets: a live process-table match (by
/// agent-name/environ) always wins over the tracked agent-store pid, since
/// it's a direct identity proof rather than a value that might have been
/// clobbered (cas-f781). Falls back to the tracked pid when no live match
/// is found (offline host, non-Linux, or an unrecognized worker CLI).
pub(crate) fn pick_kill_pid(tracked_pid: Option<u32>, resolved_pid: Option<u32>) -> Option<u32> {
    resolved_pid.or(tracked_pid)
}

#[cfg(target_os = "macos")]
fn macos_kill_identity_matches(
    executable: &Path,
    cli: cas_mux::SupervisorCli,
    started_at_micros: u64,
    registered_at_micros: u64,
    stored_starttime: Option<u64>,
) -> std::result::Result<(), String> {
    let basename = executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    // The npm Claude Code package installs its native client as `claude.exe`
    // on macOS too (cas-9aa3).
    let basename = basename.strip_suffix(".exe").unwrap_or(&basename).to_string();
    let expected = match cli {
        cas_mux::SupervisorCli::Claude => "claude",
        cas_mux::SupervisorCli::Codex => "codex",
        cas_mux::SupervisorCli::Grok => "grok",
        cas_mux::SupervisorCli::OpenCode => "opencode",
        cas_mux::SupervisorCli::Agy => "agy",
    };
    // `cas serve` may overwrite the tracked PID, but it is an MCP child,
    // not the harness to which the lease belongs. Match the registered
    // harness instead of treating every Cassy executable as a worker.
    if basename != expected && !basename.starts_with(&format!("{expected}-")) {
        return Err(format!(
            "expected {expected} harness executable, found {}",
            if basename.is_empty() { "<unknown>" } else { &basename }
        ));
    }
    if started_at_micros > registered_at_micros {
        return Err("process started after agent registration (PID may be recycled)".into());
    }
    if stored_starttime.is_some_and(|stored| stored != started_at_micros) {
        return Err("process starttime fingerprint differs from the agent record".into());
    }
    Ok(())
}

/// The process `cas factory kill` must verify and stop on macOS, with the
/// fingerprint recorded for it. Eager MCP registration stores the `cas serve`
/// helper as `pid` and the harness as `ppid`; the helper is not the worker, so
/// the harness wins while its own fingerprint still matches (cas-9aa3).
#[cfg(target_os = "macos")]
fn macos_kill_target(w: &ResolvedWorker, kill_pid: Option<u32>) -> Option<(u32, Option<u64>)> {
    w.ppid
        .zip(w.ppid_starttime)
        .filter(|(ppid, stored)| crate::mcp::daemon::read_pid_starttime(*ppid) == Some(*stored))
        .map(|(ppid, stored)| (ppid, Some(stored)))
        .or_else(|| kill_pid.map(|pid| (pid, w.pid_starttime)))
}

/// A worker's Bash tool runs each command in its own process group, so
/// `killpg` on the harness misses those shells, and a recursive shell keeps
/// forking while it is being killed (cas-9aa3). Stop the harness and every
/// same-user descendant until all are stopped and no new one appears (a
/// stopped process cannot fork), then SIGKILL the descendants; the caller's
/// `killpg` ends the harness group. Syscalls only, so this works while the
/// user's process slots are exhausted and fork fails. Returns the count
/// killed, or `None` when the tree could not be enumerated or did not settle:
/// cleanup is then unconfirmed and the caller keeps the lease.
#[cfg(target_os = "macos")]
fn kill_descendant_tree(root: u32) -> Option<usize> {
    let uid = unsafe { libc::getuid() };
    // A zombie or reaped process has no BSD info and no children left.
    let settled = |pid: u32| macos_bsd_info(pid).is_none_or(|info| info.pbi_status == libc::SSTOP);
    let mut owned = std::collections::BTreeSet::new();
    let mut confirmed = false;
    // SAFETY: signalling an identity-verified pid has no effect on this process.
    unsafe { libc::kill(root as libc::pid_t, libc::SIGSTOP) };
    'rounds: for _ in 0..400 {
        let mut pending = vec![root];
        let mut fresh = false;
        while let Some(parent) = pending.pop() {
            let Some(children) = macos_descendant_pids(parent) else {
                if parent == root || macos_bsd_info(parent).is_some() {
                    break 'rounds;
                }
                continue;
            };
            for child in children {
                if macos_bsd_info(child).is_some_and(|info| info.pbi_uid == uid) {
                    if owned.insert(child) {
                        fresh = true;
                        unsafe { libc::kill(child as libc::pid_t, libc::SIGSTOP) };
                    }
                    pending.push(child);
                }
            }
        }
        if !fresh && settled(root) && owned.iter().all(|pid| settled(*pid)) {
            confirmed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for pid in &owned {
        unsafe { libc::kill(*pid as libc::pid_t, libc::SIGKILL) };
    }
    confirmed.then_some(owned.len())
}

#[cfg(target_os = "macos")]
fn verify_macos_tracked_worker(w: &ResolvedWorker, pid: u32, fingerprint: Option<u64>) -> Result<()> {
    let executable = process_executable(pid)
        .with_context(|| format!("cannot read executable path for tracked pid {pid}; refusing kill"))?;
    let started_at = crate::mcp::daemon::read_pid_starttime(pid)
        .ok_or_else(|| anyhow!("cannot read start time for tracked pid {pid}; refusing kill"))?;
    let registered_at = u64::try_from(w.registered_at.timestamp_micros())
        .map_err(|_| anyhow!("invalid registration time for `{}`; refusing kill", w.name))?;
    macos_kill_identity_matches(&executable, w.cli, started_at, registered_at, fingerprint)
        .map_err(|reason| anyhow!("tracked pid {pid} identity mismatch: {reason}; refusing kill"))
}

/// Decide whether `execute_kill` should proceed to reset the worker's
/// task leases, given the kill verdict and (for the `Go` case) whether
/// death was actually confirmed after the SIGKILL was delivered. cas-f781
/// AC b: a still-alive process — whether because the kill was refused or
/// because it demonstrably survived the signal — must never have its lease
/// reset out from under it.
pub(crate) fn decide_post_kill_action(
    verdict: &KillVerdict,
    death_confirmed_after_kill: bool,
) -> bool {
    match verdict {
        KillVerdict::AlreadyDead => true,
        KillVerdict::Go => death_confirmed_after_kill,
        KillVerdict::RefuseFingerprintMismatch | KillVerdict::RefuseNoFingerprint => false,
    }
}

/// Whether `pid` is currently a zombie (exited but not yet reaped by its
/// parent). Linux-only (`/proc`); non-Linux always reports `false` — see
/// `verify_death` doc for why that's the safe default there.
#[cfg(target_os = "linux")]
fn pid_is_zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .is_some_and(|raw| is_zombie_state(&raw))
}

#[cfg(not(target_os = "linux"))]
fn pid_is_zombie(_pid: u32) -> bool {
    false
}

/// Poll pid liveness briefly after SIGKILL. The signal-delivery syscall
/// returning success is not proof of death — the kernel needs a scheduling
/// tick to actually reap the process — and cas-f781 AC b requires the lease
/// reset to wait for genuinely-confirmed death rather than assume the kill
/// worked. 10 x 20ms = 200ms ceiling: generous for an already-signalled
/// process while keeping `cas factory kill` responsive.
///
/// cas-a91b: a killed process GROUP LEADER becomes a zombie under its
/// original parent (typically the daemon that spawned it, not this `cas
/// factory kill` invocation) — `pid_alive` (`kill(pid, 0)`) reports a zombie
/// as alive, since its `/proc` entry still exists until reaped. Without the
/// zombie check, `verify_death` would time out and return `false` for a
/// worker that is, for all practical purposes, dead — leaving its task
/// stuck InProgress with no way to reclaim it short of a manual reset.
fn verify_death(pid: u32) -> bool {
    for _ in 0..10 {
        if !crate::mcp::daemon::pid_alive(pid) || pid_is_zombie(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !crate::mcp::daemon::pid_alive(pid) || pid_is_zombie(pid)
}

/// `cas factory kill <worker>`: SIGKILL the worker process and release any
/// active Cassy lease. Idempotent — already-dead worker still runs the cleanup.
///
/// PID-recycling guard (cas-4513 adversarial P0): before delivering SIGKILL,
/// we verify the agent's stored `pid_starttime` fingerprint matches the
/// process currently at that PID. On a busy host the kernel can recycle a
/// PID between the agent row being written and `kill` being called;
/// without the fingerprint guard we could SIGKILL an unrelated process.
/// When the fingerprint check fails, we refuse unless `--force` is set.
/// Legacy agents without a stored fingerprint also require `--force`.
/// On macOS, a live tracked PID additionally needs a matching harness path
/// and a process start no later than registration; `--force` cannot bypass
/// that identity check.
///
/// Process resolution (cas-f781 P0): the agent store's `pid` column is not
/// trusted blindly — it can be overwritten by an unrelated process's
/// self-registration (an MCP-server child stomping the real `claude
/// --agent-name <worker>` pid with its own). Before falling back to that
/// tracked pid, we scan the live process table for a process whose own
/// argv/environ identifies it as `worker` and prefer that instead
/// ([`pick_kill_pid`]). The resolved target is killed via the process
/// GROUP (`killpg`, see `send_sigkill`), not a single pid, since workers are
/// spawned as session leaders and may have forked children of their own.
///
/// Lease reset only fires after death is independently confirmed
/// ([`decide_post_kill_action`] + [`verify_death`]) — a kill that was
/// refused (fingerprint mismatch / no fingerprint) or that demonstrably
/// didn't take never resets the task lease out from under a still-running
/// worker.
// gate-audit[fingerprint_override]: selector Derived G-143 acceptance from the explicit force request; final producer tags that exception.
pub(crate) fn execute_kill(cas_root: Option<&Path>, worker: &str, force: bool) -> Result<()> {
    let cas_root =
        cas_root.ok_or_else(|| anyhow!("--cas-root required or run from a Cassy project"))?;
    let w = resolve_worker(cas_root, worker)?;
    let mut summary = Vec::<String>::new();

    let resolved_pid = find_worker_pid(&RealProcessTable, &w.name);
    #[cfg(not(target_os = "macos"))]
    let kill_pid = pick_kill_pid(w.pid, resolved_pid);
    #[cfg(target_os = "macos")]
    let (kill_pid, tracked_identity_verified) = match macos_kill_target(&w, pick_kill_pid(w.pid, resolved_pid)) {
        Some((pid, fingerprint)) if crate::mcp::daemon::pid_alive(pid) => {
            verify_macos_tracked_worker(&w, pid, fingerprint)?;
            (Some(pid), true)
        }
        // ESRCH: the tracked process is already dead.
        Some((pid, _)) => (Some(pid), false),
        None => bail!(
            "no tracked PID or process identity for `{}`; refusing lease reset",
            w.name
        ),
    };
    #[cfg(not(target_os = "macos"))]
    let tracked_identity_verified = false;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    if resolved_pid.is_none() {
        bail!(
            "cannot verify process identity for `{}` on this platform; refusing to kill or reset its leases",
            w.name
        );
    }
    if let (Some(tracked), Some(resolved)) = (w.pid, resolved_pid) {
        if tracked != resolved {
            summary.push(format!(
                "process-table scan resolved a live process for `{}` at pid {resolved} \
                 (agent-name match) — overriding stale tracked pid {tracked}",
                w.name
            ));
        }
    }
    let scan_confirmed = (resolved_pid.is_some() && kill_pid == resolved_pid)
        || tracked_identity_verified;

    // Inner scope so the SqliteAgentStore / SqliteTaskStore connections
    // opened by `reset_worker_tasks` drop (and any WAL checkpoints fire)
    // BEFORE we print the summary. cas-4513 adversarial P2.
    let death_confirmed = {
        match kill_pid {
            Some(pid) => {
                // A scan-resolved pid is already authoritatively identified
                // by its own live argv/environ — the starttime fingerprint
                // gate exists to guard a *tracked* pid that might describe
                // the wrong (recycled) process, which doesn't apply here.
                let verdict = if scan_confirmed {
                    if crate::mcp::daemon::pid_alive(pid) {
                        KillVerdict::Go
                    } else {
                        KillVerdict::AlreadyDead
                    }
                } else {
                    kill_verdict(pid, w.pid_starttime, force)
                };
                let fingerprint_override=force && !scan_confirmed && matches!(kill_verdict(pid,w.pid_starttime,false), KillVerdict::RefuseFingerprintMismatch|KillVerdict::RefuseNoFingerprint);
                let death_after_attempt = match &verdict {
                    KillVerdict::Go => {
                        // cas-a91b: convert to the actual process GROUP
                        // LEADER before signaling — `pid` may be a descendant
                        // that inherited CAS_AGENT_NAME in its environ
                        // (find_worker_pid's Codex fallback), not the leader
                        // itself. `killpg`/`verify_death` only make sense
                        // against the real pgid; falling back to the raw
                        // `pid` when the process just vanished mid-resolve is
                        // fine — the ESRCH/pid_alive checks downstream still
                        // handle that safely.
                        let group_pid = resolve_group_leader_pid(pid).unwrap_or(pid);
                        #[cfg(target_os = "macos")]
                        let tree_cleaned = !tracked_identity_verified || match kill_descendant_tree(pid) {
                            Some(killed) => {
                                summary.push(format!("SIGKILL delivered to {killed} descendant process(es) of {pid}"));
                                true
                            }
                            None => {
                                summary.push(format!("descendants of {pid} could not be enumerated or stopped; cleanup unconfirmed"));
                                false
                            }
                        };
                        #[cfg(not(target_os = "macos"))]
                        let tree_cleaned = true;
                        match send_sigkill(group_pid) {
                            Ok(()) => {
                                if fingerprint_override {summary.push(crate::gates::override_tag("G-143",""));}
                                summary.push(format!(
                                    "SIGKILL delivered to process group {group_pid}"
                                ));
                                verify_death(group_pid) && tree_cleaned
                            }
                            Err(e) => {
                                summary.push(format!("SIGKILL failed for pid {group_pid}: {e}"));
                                // cas-a91b: do NOT fall through to verify_death
                                // on a failed/refused kill — a failure here
                                // must never be treated as "confirmed dead".
                                false
                            }
                        }
                    }
                    KillVerdict::AlreadyDead => {
                        summary.push(format!("pid {pid} already dead — skipping SIGKILL"));
                        true
                    }
                    KillVerdict::RefuseFingerprintMismatch => {
                        summary.push(crate::gates::refusal_tag("G-143",""));
                        summary.push(format!(
                            "pid {pid} SKIPPED: starttime fingerprint mismatch (PID recycled). Pass --force to override."
                        ));
                        false
                    }
                    KillVerdict::RefuseNoFingerprint => {
                        summary.push(crate::gates::refusal_tag("G-143",""));
                        summary.push(format!(
                            "pid {pid} SKIPPED: no starttime fingerprint recorded (legacy agent). Pass --force to override."
                        ));
                        false
                    }
                };
                let reset_ok = decide_post_kill_action(&verdict, death_after_attempt);
                if !reset_ok {
                    summary.push(format!(
                        "death not verified for pid {pid} — lease NOT reset (worker may still be running)"
                    ));
                }
                reset_ok
            }
            None => {
                summary.push(
                    "worker has no PID recorded and no live process resolved by agent-name — treating as dead"
                        .into(),
                );
                true
            }
        }
    };

    if death_confirmed {
        // Release leases + reset task status to Open. cas-4513 correctness P2
        // flagged that just releasing the lease (like the pre-fix code did)
        // leaves tasks stuck at InProgress with no assignee, so a fresh worker
        // can never claim them. Match the MCP `cas_task_reset` semantics:
        // release lease + status=Open + clear assignee, covers both
        // InProgress and Blocked task states (adversarial P2).
        match reset_worker_tasks(cas_root, &w.name) {
            Ok(n) if n > 0 => summary.push(format!(
                "reset {n} task(s) held by {}: released lease + status→Open + cleared assignee",
                w.name
            )),
            Ok(_) => summary.push("no active leases to release".into()),
            Err(e) => summary.push(format!("task reset failed: {e}")),
        }
    } else {
        summary.push(format!(
            "skipping lease reset for `{}` — worker death not confirmed",
            w.name
        ));
    }

    let response=summary.join("\n");
    crate::gates::facts::observe_cli_output(cas_root,&response);
    println!("kill-worker `{}` completed:", w.name);
    for line in summary {
        println!("  - {line}");
    }
    Ok(())
}

/// Decision for the SIGKILL stage of `execute_kill`, separated so the
/// PID-recycling guard logic is testable without real processes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KillVerdict {
    /// PID is alive AND fingerprint matches (or force override).
    Go,
    /// PID is already gone — cleanup still runs, kill is a no-op.
    AlreadyDead,
    /// PID is alive but fingerprint mismatch — refuse unless forced.
    RefuseFingerprintMismatch,
    /// PID is alive, no fingerprint stored (legacy agent) — refuse
    /// unless forced. Preserves PID-recycling safety for registrations
    /// predating cas-ea46.
    RefuseNoFingerprint,
}

// gate[G-143 kill]: Worker PID fingerprint safety
// gate-audit[force]: bypass G-143 CLI producer tags accepted PID-fingerprint overrides.
// gate-audit[accepted_by]: execute_kill
// gate-audit[forward]: G-143 Pure PID-fingerprint verdict; execute_kill emits the refusal code.
fn kill_verdict(pid: u32, expected_starttime: Option<u64>, force: bool) -> KillVerdict {
    if !crate::mcp::daemon::pid_alive(pid) {
        return KillVerdict::AlreadyDead;
    }
    if force {
        return KillVerdict::Go;
    }
    match expected_starttime {
        None => KillVerdict::RefuseNoFingerprint,
        Some(expected) => {
            if crate::mcp::daemon::read_pid_starttime(pid) == Some(expected) {
                KillVerdict::Go
            } else {
                KillVerdict::RefuseFingerprintMismatch
            }
        }
    }
}

fn send_sigkill(pgid: u32) -> Result<()> {
    // cas-f781: kill the process GROUP, not just the single recorded pid.
    // Workers are spawned as session leaders (portable_pty calls setsid()
    // before exec), so pid == pgid for the actual leader — killpg here also
    // reaps any children the worker forked (e.g. an in-flight tool
    // subprocess), where a bare `kill(pid)` would leave those running.
    // `pgid` must already be a real process-group id by the time this is
    // called — callers convert via `resolve_group_leader_pid` first
    // (cas-a91b), since a raw resolved pid can be a descendant rather than
    // the leader (see `find_worker_pid`'s environ-fallback ambiguity).
    // SAFETY: libc::killpg with SIGKILL has no side effects on this process.
    let rc = unsafe { libc::killpg(pgid as libc::pid_t, libc::SIGKILL) };
    if rc == 0 {
        return Ok(());
    }
    let errno = std::io::Error::last_os_error();
    if errno.raw_os_error() == Some(libc::ESRCH) {
        // cas-a91b adversarial P1: ESRCH means "no process group with this
        // id exists" — but that's only trustworthy as "the worker's group is
        // dead" if `pgid` doesn't independently resolve to a still-alive
        // process. If it does, we passed the wrong number (e.g. a
        // descendant's raw pid that was never actually a valid pgid) and
        // silently treating this as success would let a live worker's task
        // lease get reset out from under it — the exact destructive bug this
        // task exists to close. Refuse instead of guessing.
        if crate::mcp::daemon::pid_alive(pgid) {
            bail!(
                "killpg({pgid}) returned ESRCH but pid {pgid} is still alive — refusing to \
                 treat this as a successful kill (the resolved target was not a valid process \
                 group; the worker may still be running)"
            );
        }
        return Ok(());
    }
    Err(errno.into())
}

/// Fully reset every active task held by `worker_name`: release lease,
/// force status to Open, clear assignee. Matches the MCP `cas_task_reset`
/// semantics (see `task_claiming.rs` cas_task_reset) so a supervisor
/// running `cas factory kill` doesn't have to chase up with a second
/// `action=reset` per task to make them claimable again. Covers both
/// `InProgress` and `Blocked` assignment states (cas-4513 adversarial P2).
fn reset_worker_tasks(cas_root: &Path, worker_name: &str) -> Result<usize> {
    use cas_store::{AgentStore, SqliteAgentStore, SqliteTaskStore, TaskStore};
    use cas_types::TaskStatus;
    let task_store = SqliteTaskStore::open(cas_root).with_context(|| "open task store")?;
    let agent_store = SqliteAgentStore::open(cas_root).with_context(|| "open agent store")?;
    let assigned: Vec<_> = task_store
        .list(None)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| {
            matches!(t.status, TaskStatus::InProgress | TaskStatus::Blocked)
                && t.assignee.as_deref() == Some(worker_name)
        })
        .collect();
    let mut reset_count = 0usize;
    for mut t in assigned {
        // Same three steps as `cas_task_reset` (task_claiming.rs):
        //   1. Force-release any active lease (idempotent — Ok(false)
        //      when no lease exists).
        //   2. Set task.status = Open.
        //   3. Clear task.assignee.
        let _ = agent_store.release_lease_for_task(&t.id, "Wedged worker recovery");
        t.status = TaskStatus::Open;
        t.assignee = None;
        crate::factory_isolation::retire_branch_binding(&mut t.deliverables);
        t.updated_at = chrono::Utc::now();
        if task_store.update(&t).is_ok() {
            cas_store::release_qa_claim_for_task(cas_root, &t.id)
                .with_context(|| format!("release QA pass claim for reset task {}", t.id))?;
            reset_count += 1;
        }
    }
    Ok(reset_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_verdict_refuses_legacy_agent_without_force() {
        // cas-4513 adversarial P0: legacy agent (no pid_starttime) must
        // NOT auto-kill without --force. Use a PID guaranteed alive on
        // every Linux host: PID 1 (init).
        let verdict = kill_verdict(1, None, false);
        assert_eq!(verdict, KillVerdict::RefuseNoFingerprint);
    }

    #[test]
    fn kill_verdict_force_overrides_missing_fingerprint() {
        // Force path documented in the skill: legacy agent with operator-
        // confirmed PID can be killed via --force.
        let verdict = kill_verdict(1, None, true);
        assert_eq!(verdict, KillVerdict::Go);
    }

    #[test]
    fn kill_verdict_dead_pid_is_already_dead_regardless_of_force() {
        // Use u32::MAX-1 which is out-of-range → kill(pid,0) returns ESRCH.
        let verdict = kill_verdict(u32::MAX - 1, None, false);
        assert_eq!(verdict, KillVerdict::AlreadyDead);
        let verdict_force = kill_verdict(u32::MAX - 1, None, true);
        assert_eq!(verdict_force, KillVerdict::AlreadyDead);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_verdict_refuses_fingerprint_mismatch() {
        // cas-4513 adversarial P0: a live PID with the wrong starttime
        // is treated as a recycled PID and refused (the core protection).
        // PID 1 on Linux has some real starttime; passing 0 guarantees mismatch.
        let verdict = kill_verdict(1, Some(0), false);
        assert_eq!(verdict, KillVerdict::RefuseFingerprintMismatch);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_verdict_go_on_fingerprint_match_self() {
        // Use our own pid + our own starttime — must classify Go.
        let my_pid = std::process::id();
        let my_starttime =
            crate::mcp::daemon::read_pid_starttime(my_pid).expect("self should have starttime");
        let verdict = kill_verdict(my_pid, Some(my_starttime), false);
        assert_eq!(verdict, KillVerdict::Go);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_group_leader_pid_converts_descendant_to_actual_leader() {
        // cas-a91b: prove getpgid() correctly walks a descendant pid back to
        // its real process-group leader — the fix that makes killpg safe to
        // call on whatever find_worker_pid resolved, even when that's a
        // descendant rather than the leader itself. Spawn a detached leader
        // (own session/group, distinct from the `cargo test` process group)
        // whose script backgrounds a child in the SAME group, then confirm
        // resolve_group_leader_pid(child_pid) == leader_pid.

        let tmp = tempfile::tempdir().unwrap();
        let pidfile = tmp.path().join("child.pid");
        let script = format!("sleep 5 & echo $! > {} ; wait", pidfile.display());

        let mut cmd = crate::bounded_process::Command::new("sh");
        cmd.arg("-c").arg(&script);
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut leader = cmd.spawn().expect("spawn detached leader");
        let leader_pid = leader.id();

        let mut child_pid: Option<u32> = None;
        for _ in 0..50 {
            if let Ok(s) = std::fs::read_to_string(&pidfile) {
                if let Ok(p) = s.trim().parse::<u32>() {
                    child_pid = Some(p);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let child_pid = child_pid.expect("background child pid should appear");

        assert_eq!(
            resolve_group_leader_pid(child_pid),
            Some(leader_pid),
            "a descendant's group leader must resolve to the actual session leader"
        );
        assert_eq!(
            resolve_group_leader_pid(leader_pid),
            Some(leader_pid),
            "the leader's own group leader is itself (pid == pgid via setsid())"
        );

        // Clean up: killpg the real group so nothing outlives the test.
        let _ = send_sigkill(leader_pid);
        let _ = leader.wait();
    }

    #[cfg(unix)]
    #[test]
    fn send_sigkill_refuses_esrch_when_target_pid_still_alive() {
        // cas-a91b P1: killpg() on an ordinary (non-leader) pid returns
        // ESRCH because no process group has that id — but if the
        // underlying process is still alive, blindly treating ESRCH as
        // "already dead" silently no-ops the kill while the caller believes
        // it succeeded. This is the exact destructive path: a live worker's
        // task lease would then get reset out from under it. Use a plain
        // child process (NOT a session/group leader — it stays in this
        // test's own process group) as the "wrong pid resolved" stand-in.
        let mut child = crate::bounded_process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn plain child");
        let pid = child.id();
        assert!(crate::mcp::daemon::pid_alive(pid));

        let result = send_sigkill(pid);
        assert!(
            result.is_err(),
            "send_sigkill must refuse (return Err), not silently succeed, when killpg(pid) \
             returns ESRCH but pid is still alive: {result:?}"
        );

        // This test process is the child's real parent — kill + reap directly
        // rather than relying on the (deliberately refused) send_sigkill.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn verify_death_treats_zombie_as_confirmed_dead() {
        // cas-a91b P3: a killed process GROUP LEADER becomes a zombie under
        // its original parent (not `cas factory kill`) — pid_alive
        // (kill(pid,0)) reports a zombie as alive, since its /proc entry
        // persists until reaped. Without zombie detection, verify_death
        // would time out (200ms) and return false for an effectively-dead
        // worker, leaving its task stuck InProgress.
        let mut child = crate::bounded_process::Command::new("true")
            .spawn()
            .expect("spawn short-lived child");
        let pid = child.id();
        // A zombie exists once the child exits but before THIS process (its
        // parent) reaps it via wait(). Do not assume a fixed delay is enough:
        // factory churn can defer scheduling this short-lived child beyond an
        // arbitrary 100ms sleep. Poll only this test-owned PID for a bounded
        // interval, so unrelated host zombies cannot affect the assertion.
        let mut became_zombie = false;
        for _ in 0..100 {
            if pid_is_zombie(pid) {
                became_zombie = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let confirmed_dead = became_zombie && verify_death(pid);
        let _ = child.wait(); // reap even when an assertion below fails
        assert!(
            became_zombie,
            "owned child should become a zombie within one second (exited, not yet reaped)"
        );
        assert!(
            confirmed_dead,
            "a zombie must be treated as confirmed-dead, not timed-out-alive"
        );
    }

    #[test]
    fn pick_kill_pid_prefers_resolved_over_stale_tracked_pid() {
        // cas-f781 AC a: a live process-table match must win over a stale
        // tracked child pid, even though the tracked pid also exists.
        assert_eq!(pick_kill_pid(Some(9999), Some(4242)), Some(4242));
    }

    #[test]
    fn pick_kill_pid_falls_back_to_tracked_when_no_scan_match() {
        assert_eq!(pick_kill_pid(Some(9999), None), Some(9999));
    }

    #[test]
    fn pick_kill_pid_none_when_nothing_available() {
        assert_eq!(pick_kill_pid(None, None), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_kill_requires_harness_path_and_pre_registration_start() {
        let codex = Path::new("/Applications/Codex.app/Contents/MacOS/codex");
        assert!(
            macos_kill_identity_matches(codex, cas_mux::SupervisorCli::Codex, 100, 101, None)
                .is_ok()
        );
        let recycled =
            macos_kill_identity_matches(codex, cas_mux::SupervisorCli::Codex, 102, 101, None)
                .unwrap_err();
        assert!(recycled.contains("after agent registration"), "{recycled}");
        let foreign = macos_kill_identity_matches(
            Path::new("/usr/bin/sleep"),
            cas_mux::SupervisorCli::Codex,
            100,
            101,
            None,
        )
        .unwrap_err();
        assert!(foreign.contains("expected codex"), "{foreign}");
        let mcp_child = macos_kill_identity_matches(
            Path::new("/usr/local/bin/cas"),
            cas_mux::SupervisorCli::Codex,
            100,
            101,
            None,
        )
        .unwrap_err();
        assert!(mcp_child.contains("expected codex"), "{mcp_child}");
        let fingerprint = macos_kill_identity_matches(
            codex,
            cas_mux::SupervisorCli::Codex,
            100,
            101,
            Some(99),
        )
        .unwrap_err();
        assert!(fingerprint.contains("fingerprint"), "{fingerprint}");
    }

    /// cas-9aa3: the npm package's native client is `claude.exe`, and eager
    /// MCP registration records the `cas serve` helper as `pid` beside the
    /// harness `ppid`. Kill verifies the fingerprint-matched harness instead of
    /// refusing on the helper; a stale harness fingerprint falls back.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_kill_targets_the_registered_harness_not_its_mcp_helper_cas_9aa3() {
        let npm_claude = Path::new("/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe");
        assert!(macos_kill_identity_matches(npm_claude, cas_mux::SupervisorCli::Claude, 100, 101, None).is_ok());
        let mut harness = crate::bounded_process::Command::new("sleep").arg("30").spawn().unwrap();
        let helper = std::process::id();
        let started = crate::mcp::daemon::read_pid_starttime(harness.id()).unwrap();
        let mut w = ResolvedWorker {
            name: "w".into(),
            pid: Some(helper),
            registered_at: chrono::Utc::now(),
            pid_starttime: crate::mcp::daemon::read_pid_starttime(helper),
            ppid: Some(harness.id()),
            ppid_starttime: Some(started),
            clone_path: None,
            session_id: "s".into(),
            cli: cas_mux::SupervisorCli::Claude,
            transcript_path: None,
            account_dir: None,
            factory_session: None,
        };
        assert_eq!(macos_kill_target(&w, Some(helper)), Some((harness.id(), Some(started))));
        w.ppid_starttime = Some(started + 1);
        assert_eq!(macos_kill_target(&w, Some(helper)), Some((helper, w.pid_starttime)));
        harness.kill().unwrap();
        harness.wait().unwrap();
    }

    /// cas-9aa3: a recursive shell in its own process group survives `killpg`
    /// of the harness and keeps forking. The tree kill stops and kills every
    /// descendant, including ones forked mid-kill, and leaves an unrelated
    /// process alone. Bounded: the respawner forks at most 200 sleeps.
    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tree_kill_stops_a_respawning_tree_across_process_groups_cas_9aa3() {
        let tmp = tempfile::tempdir().unwrap();
        let sleeper = tmp.path().join("sleep");
        std::os::unix::fs::symlink("/bin/sleep", &sleeper).unwrap();
        let pidfile = tmp.path().join("respawner.pid");
        let script = format!(
            "set -m; ( i=0; while [ $i -lt 200 ]; do {s} 30 & i=$((i+1)); sleep 0.01; done; wait ) & echo $! > {p}; wait",
            s = sleeper.display(),
            p = pidfile.display()
        );
        let mut command = crate::bounded_process::Command::new("/bin/sh");
        command.args(["-c", &script]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        // SAFETY: setsid() is async-signal-safe; it keeps the tree out of
        // this test's process group, like a factory harness.
        unsafe {
            command.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
        }
        let mut root = command.spawn().unwrap();
        let mut sibling = crate::bounded_process::Command::new(&sleeper).arg("30").spawn().unwrap();
        let mut respawner = None;
        for _ in 0..100 {
            respawner = std::fs::read_to_string(&pidfile).ok().and_then(|pid| pid.trim().parse::<u32>().ok());
            if respawner.is_some() { break; }
            std::thread::sleep(Duration::from_millis(20));
        }
        let respawner = respawner.expect("respawner pid");
        std::thread::sleep(Duration::from_millis(100));
        assert_ne!(resolve_group_leader_pid(respawner), Some(root.id()), "the respawner must escape killpg");
        let tree = || {
            let output = crate::bounded_process::Command::new("pgrep").args(["-f", &sleeper.display().to_string()]).output().unwrap();
            String::from_utf8_lossy(&output.stdout).lines().filter_map(|pid| pid.trim().parse::<u32>().ok())
                .filter(|pid| *pid != sibling.id()).collect::<Vec<_>>()
        };
        assert!(!tree().is_empty(), "the respawner has forked");

        assert!(kill_descendant_tree(root.id()).is_some_and(|killed| killed > 1));
        send_sigkill(root.id()).unwrap();
        root.wait().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(tree(), Vec::<u32>::new(), "no descendant escapes the tree kill");
        assert!(crate::mcp::daemon::pid_alive(sibling.id()), "an unrelated process survives");
        sibling.kill().unwrap();
        sibling.wait().unwrap();

        // A root whose children cannot be listed (here an unreaped zombie) is
        // "enumeration unavailable", not "no children": cleanup is unconfirmed,
        // so execute_kill keeps the lease.
        let mut exited = crate::bounded_process::Command::new("/usr/bin/true").spawn().unwrap();
        while crate::mcp::daemon::read_pid_starttime(exited.id()).is_some() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(kill_descendant_tree(exited.id()), None);
        exited.wait().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_process_executable_reads_the_current_binary() {
        let actual = process_executable(std::process::id()).unwrap();
        let expected = std::env::current_exe().unwrap();
        assert_eq!(actual.file_name(), expected.file_name());
        assert!(crate::mcp::daemon::read_pid_starttime(std::process::id()).is_some());
    }

    #[test]
    fn decide_post_kill_action_resets_when_already_dead() {
        assert!(decide_post_kill_action(&KillVerdict::AlreadyDead, false));
    }

    #[test]
    fn decide_post_kill_action_resets_only_if_death_confirmed_after_go() {
        assert!(decide_post_kill_action(&KillVerdict::Go, true));
        assert!(!decide_post_kill_action(&KillVerdict::Go, false));
    }

    #[test]
    fn decide_post_kill_action_never_resets_on_refused_kill() {
        // cas-f781 AC b: a still-alive process — kill refused, never
        // attempted — must never have its lease reset out from under it.
        assert!(!decide_post_kill_action(
            &KillVerdict::RefuseFingerprintMismatch,
            false
        ));
        assert!(!decide_post_kill_action(
            &KillVerdict::RefuseNoFingerprint,
            false
        ));
        // Even if the process happened to die of unrelated causes right
        // after the refusal, the gate keys only off the verdict for the
        // refuse cases — a refused kill is never a green light to reset.
        assert!(!decide_post_kill_action(
            &KillVerdict::RefuseFingerprintMismatch,
            true
        ));
    }

    #[cfg(unix)]
    #[test]
    fn send_sigkill_terminates_the_whole_process_group_not_just_the_leader() {
        // cas-f781 AC a: prove `send_sigkill` uses killpg semantics — a
        // bare `kill(leader_pid)` would leave a backgrounded sibling in the
        // same process group alive. Spawn a detached session leader (own
        // pgid, distinct from the `cargo test` process group) whose script
        // backgrounds a second long-lived process in the same group, then
        // confirm BOTH die from a single send_sigkill(leader_pid) call.

        let tmp = tempfile::tempdir().unwrap();
        let pidfile = tmp.path().join("child.pid");
        let script = format!("sleep 30 & echo $! > {} ; wait", pidfile.display());

        let mut cmd = crate::bounded_process::Command::new("sh");
        cmd.arg("-c").arg(&script);
        // SAFETY: setsid() is async-signal-safe; standard pattern for
        // detaching a test child into its own session/process group so
        // this test can't touch the surrounding `cargo test` process group.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut leader = cmd.spawn().expect("spawn detached leader");
        let leader_pid = leader.id();

        let mut child_pid: Option<u32> = None;
        for _ in 0..50 {
            if let Ok(s) = std::fs::read_to_string(&pidfile) {
                if let Ok(p) = s.trim().parse::<u32>() {
                    child_pid = Some(p);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let child_pid = child_pid.expect("background child pid should appear");

        assert!(crate::mcp::daemon::pid_alive(leader_pid));
        assert!(crate::mcp::daemon::pid_alive(child_pid));

        send_sigkill(leader_pid).expect("killpg should succeed");

        // `leader` is a direct child of THIS test process, so once killed
        // it's a zombie (kill(pid,0)/pid_alive would report it "alive"
        // forever) until its parent reaps it — use `wait()` rather than
        // `verify_death` to confirm the leader specifically.
        let status = leader.wait().expect("wait on killed leader");
        assert!(
            !status.success(),
            "leader should have been SIGKILLed, not exited cleanly"
        );

        // `child_pid` (the backgrounded grandchild) is NOT a child of this
        // test process — it's reparented away once the shell dies, so
        // `pid_alive` polling is the right liveness check here, exactly as
        // `execute_kill` uses it in production.
        assert!(
            verify_death(child_pid),
            "background sibling in the same process group should ALSO die via killpg \
             — a bare kill(leader_pid) would leave it running"
        );
    }
}
