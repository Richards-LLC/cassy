//! Factory worker liveness triage and recovery verbs (cas-4513).
//!
//! When a Claude Code worker's React-Ink UI throws an unhandled rejection it
//! dumps the Bun-bundled minified source + JS stack into stdout; the Bun event
//! loop does NOT exit on unhandled rejection, so the process stays alive with
//! its PID visible, but tool calls never complete. The supervisor sees a
//! "crashed-looking" pane, a fresh heartbeat (daemon-faked), and no way to
//! distinguish "alive but starved", "wedged in JS crash screen", or "actually
//! dead" without manual triage.
//!
//! This module adds three operator verbs to `cas factory`:
//!
//! * `is-wedged <worker>` — classify the worker as Alive / Wedged / Starved /
//!   Dead / Unverified by combining PID liveness, transcript mtime, worktree
//!   edit recency, and a content grep for the Bun/React-Ink crash-screen
//!   signature. Exits with a differentiated code so supervisor skills can
//!   script. `Dead` requires at least two independent signals to agree
//!   (cas-f781) — a pid-only "gone" reading that's contradicted by a fresh
//!   transcript or worktree edit reports `Unverified` instead, since that
//!   combination is what a stale/wrong tracked pid looks like while the
//!   real worker is still alive.
//! * `debug <worker>` — print the tail of the worker's transcript JSONL so a
//!   supervisor can see the last in-flight tool call without attaching the
//!   TUI. Essential triage input before deciding to kill.
//! * `kill <worker>` — SIGKILL the worker (SIGTERM doesn't exit cleanly on
//!   the Bun wedge) and best-effort release the Cassy lease.
//!
//! See `cas-cli/src/mcp/tools/service/factory_ops.rs::resolve_transcript`
//! (cas-900b) for the transcript path resolver used by `is-wedged` / `debug`.
//!
//! Harness-awareness (cas-058f, EPIC cas-8888 Phase 4): the module doc above
//! describes Claude's Bun/React-Ink failure mode specifically — Grok workers
//! have a structurally different transcript layout (directory-per-session
//! with a `signals.json` turn/token counter file, no known crash-screen
//! signature) and are resolved/classified differently; see
//! [`resolve_worker`]'s harness branch and [`effective_transcript_age`] /
//! [`effective_crash_signature`]. Codex rollouts live under
//! `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` and are matched by
//! `session_meta.cwd` (cas-c655); classification also refuses to declare
//! Starved solely on a missing transcript when the process is busy or the
//! worktree was recently written.

use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(crate) use crate::agent_id::process_commandline;
use crate::mcp::tools::service::factory_ops::{
    resolve_worker_transcript_path_for_account, worker_cli_from_agent, worker_scope_paths,
};
use crate::mcp::tools::service::opencode_liveness;

mod process;
mod recovery;
mod transcript;

pub(crate) use process::*;
pub(crate) use recovery::*;
pub(crate) use transcript::*;

use transcript::{effective_crash_signature, read_last_lines};

/// How long an unread Claude Code team permission request must remain pending
/// before it is an operator-visible approval hang rather than a transient
/// routing delay. The inbox is the authoritative signal because Claude can
/// suspend before writing the corresponding `tool_use` to its transcript.
pub(crate) const LEADER_APPROVAL_PENDING_THRESHOLD_SECS: u64 = 5 * 60;

const PENDING_COMMAND_EXCERPT_CHARS: usize = 240;

/// A Claude Code team permission request that is still waiting in the lead's
/// inbox. This deliberately carries a bounded command excerpt: it is enough
/// to identify the blocked operation without copying a potentially large or
/// secret-bearing tool payload into every status poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingPermission {
    pub request_id: Option<String>,
    pub tool_name: String,
    pub command_excerpt: String,
    pub age_secs: u64,
}

fn command_excerpt(command: &str) -> String {
    let collapsed = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut excerpt: String = collapsed
        .chars()
        .take(PENDING_COMMAND_EXCERPT_CHARS)
        .collect();
    if collapsed.chars().count() > PENDING_COMMAND_EXCERPT_CHARS {
        excerpt.push('…');
    }
    excerpt
}

fn claude_config_root(account_dir: Option<&str>) -> Option<PathBuf> {
    let expand_home = |value: &str| {
        value.strip_prefix("~/").map_or_else(
            || PathBuf::from(value),
            |suffix| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(suffix))
                    .unwrap_or_else(|| PathBuf::from(value))
            },
        )
    };
    let configured = account_dir
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(expand_home)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        });
    configured.or_else(|| {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".claude"))
    })
}

fn pending_permission_from_inbox(
    inbox: &serde_json::Value,
    worker_name: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<PendingPermission> {
    let mut newest: Option<(chrono::DateTime<chrono::Utc>, PendingPermission)> = None;
    for entry in inbox.as_array()? {
        if entry.get("from").and_then(serde_json::Value::as_str) != Some(worker_name)
            || entry.get("read").and_then(serde_json::Value::as_bool) != Some(false)
        {
            continue;
        }
        let Some(text) = entry.get("text").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Ok(request) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if request.get("type").and_then(serde_json::Value::as_str) != Some("permission_request") {
            continue;
        }
        let timestamp = entry
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&chrono::Utc));
        let Some(timestamp) = timestamp else {
            continue;
        };
        let tool_name = request
            .get("tool_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let command = request
            .get("input")
            .and_then(|input| input.get("command"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let pending = PendingPermission {
            request_id: request
                .get("request_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            tool_name,
            command_excerpt: command_excerpt(command),
            age_secs: (now - timestamp).num_seconds().max(0) as u64,
        };
        if newest
            .as_ref()
            .is_none_or(|(newest_timestamp, _)| timestamp > *newest_timestamp)
        {
            newest = Some((timestamp, pending));
        }
    }
    newest.map(|(_, pending)| pending)
}

/// Read Claude Code's durable team-lead inbox. This is intentionally
/// best-effort: missing/unreadable state means the caller must fall back to
/// transcript and process evidence, never that a permission wait is present.
pub(crate) fn pending_permission_for_worker(
    worker_name: &str,
    factory_session: Option<&str>,
    account_dir: Option<&str>,
) -> Option<PendingPermission> {
    let session = factory_session?.trim();
    if session.is_empty() {
        return None;
    }
    let path = claude_config_root(account_dir)?
        .join("teams")
        .join(session)
        .join("inboxes")
        .join("team-lead.json");
    let body = std::fs::read_to_string(path).ok()?;
    let inbox = serde_json::from_str(&body).ok()?;
    pending_permission_from_inbox(&inbox, worker_name, chrono::Utc::now())
}

/// A pending team permission request is a hang only when the worker process
/// remains alive and the process table proves there is no child doing the
/// requested work. `Unavailable` is not treated as an empty process list.
pub(crate) fn is_leader_approval_hang(
    pid_alive: bool,
    pending_permission: Option<&PendingPermission>,
    background_processes: &BackgroundProcessState,
) -> bool {
    pid_alive
        && pending_permission
            .is_some_and(|pending| pending.age_secs >= LEADER_APPROVAL_PENDING_THRESHOLD_SECS)
        && matches!(
            background_processes,
            BackgroundProcessState::Available(processes) if processes.is_empty()
        )
}

/// Evidence collected by [`classify_worker`], surfaced verbatim in
/// `cas factory is-wedged` output so a supervisor can audit the decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerEvidence {
    pub pid: Option<u32>,
    pub pid_alive: bool,
    pub transcript_path: Option<PathBuf>,
    pub transcript_mtime_age_secs: Option<u64>,
    pub crash_signature_match: bool,
    /// Age since the most recently modified dirty file under the worker's
    /// worktree (per `git status --porcelain`), if resolvable. Second
    /// corroborating signal for the Dead/Unverified split (cas-f781 AC c).
    pub worktree_edit_age_secs: Option<u64>,
    /// Raw session_id the classification resolved against (reported so the
    /// supervisor can grep the projects tree manually if they distrust the
    /// resolution, per the cas-900b always-surface-session-id contract).
    pub session_id: String,
    /// True when the transcript's trailing window has an outstanding tool
    /// call (cas-7e85) — see [`has_in_flight_tool_call`]. Surfaced so a
    /// supervisor reading `is-wedged` output can see WHY a stale-looking
    /// transcript still classified Alive.
    pub in_flight_tool_call: bool,
    /// Live user-work descendants of the resolved worker pane. This is
    /// intentionally process-tree evidence rather than durable hook state:
    /// backgrounded builds continue after the harness reports no in-flight
    /// tool call (cas-058e).
    pub background_processes: BackgroundProcessState,
    /// Unread Claude team-lead permission request, if one was found for this
    /// worker. This signal is independent of transcript `tool_use` records.
    pub pending_permission: Option<PendingPermission>,
}

/// Shared positive-work predicate for every liveness surface. A transcript
/// can say that no tool call is in flight while a background `cargo`/`rustc`
/// descendant is still running, so neither signal alone is authoritative.
pub(crate) fn has_active_work(
    in_flight_tool_call: bool,
    background_processes: &BackgroundProcessState,
) -> bool {
    in_flight_tool_call || background_processes.is_active()
}

/// Liveness classification produced by [`classify_worker`]. The variants are
/// intentionally operator-facing — they match the names a supervisor would
/// use in a runbook, not any internal state model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkerLivenessState {
    /// PID alive, transcript fresh, no crash signature. Worker is running.
    Alive,
    /// PID alive, transcript fresh, crash signature matched. Worker is in
    /// the Bun/React-Ink wedge — SIGKILL + respawn is the recovery.
    Wedged,
    /// PID alive, no child process is doing the work, and Claude's team-lead
    /// inbox has held an unread permission request past the operator grace
    /// window. The request may not have a transcript `tool_use` record at all.
    ApprovalHang,
    /// PID alive, transcript stale (no writes in
    /// [`TRANSCRIPT_FRESH_WINDOW`]). Likely scheduler-starved or hung on a
    /// tool call. Often resolves with patience; not automatically fatal.
    Starved,
    /// PID gone AND a second signal corroborates it (transcript stale AND
    /// worktree not recently edited). The cleanup path is the same as
    /// SIGKILL-after-wedge (release lease, prune worktree). Not an error —
    /// just means the worker already exited.
    Dead,
    /// PID probe says gone, but the transcript is still fresh or the
    /// worktree was recently edited — a contradiction. cas-f781: this is
    /// exactly what a stale/wrong tracked pid looks like while the real
    /// worker is still alive and working. Never auto-reset a lease off this
    /// state alone; investigate with `debug` first.
    Unverified,
}

impl WorkerLivenessState {
    /// Process exit code for the `is-wedged` subcommand. Different values so
    /// supervisor bash scripts can branch without parsing stdout.
    ///
    /// Keep in sync with the `STATE_EXIT_CODES` constant asserted in
    /// `classify_worker_state_exit_codes_are_pinned`.
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            WorkerLivenessState::Alive => 0,
            WorkerLivenessState::Wedged => 1,
            WorkerLivenessState::ApprovalHang => 5,
            WorkerLivenessState::Starved => 2,
            WorkerLivenessState::Dead => 3,
            WorkerLivenessState::Unverified => 4,
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            WorkerLivenessState::Alive => "alive",
            WorkerLivenessState::Wedged => "wedged",
            WorkerLivenessState::ApprovalHang => "approval-hang",
            WorkerLivenessState::Starved => "starved",
            WorkerLivenessState::Dead => "dead",
            WorkerLivenessState::Unverified => "unverified",
        }
    }
}

/// Pure classifier — takes pre-measured inputs so tests drive it without
/// touching the real PID table or filesystem. The orchestrating
/// [`classify_worker`] wrapper does the measurement; keeping the decision
/// logic separate means the 4-way branch is exhaustively unit-testable
/// without ptrace or tempdir dependencies.
///
/// `fresh_window` is harness-specific (see [`activity_fresh_window`]).
/// `process_busy` is true when the resolved worker PID is consuming CPU
/// (cas-c655: codex mid-inference must not be Starved solely because the
/// rollout path was unresolved or cold).
///
/// **cas-de95:** a **missing/unresolved** transcript (`transcript_mtime_age =
/// None`) is missing evidence, not proof of inactivity. Without a positive
/// progress signal (worktree / CPU) it classifies [`WorkerLivenessState::Unverified`]
/// rather than Starved — so director/auto-nudge paths must not treat telemetry
/// absence as starvation.
///
/// **cas-7e85:** `in_flight_tool_call` (from [`has_in_flight_tool_call`]) is
/// OR'd into the freshness determination — an outstanding tool call proves
/// the worker is actively waiting on real work regardless of how stale the
/// transcript mtime looks, so it counts as "fresh" for every downstream
/// branch (Alive/Wedged vs Starved/Dead). This is the single piece of
/// evidence shared verbatim between `cas factory is-wedged` and the
/// director's `WorkerStalled` gate (`events.rs::transcript_confirms_stall`)
/// — by construction, the alert and its own recommended `is-wedged` triage
/// command can no longer disagree about this specific signal.
pub(crate) fn classify_from_evidence(
    pid_alive: bool,
    transcript_mtime_age: Option<Duration>,
    crash_signature: bool,
    worktree_recent_edit_age: Option<Duration>,
    process_busy: bool,
    fresh_window: Duration,
    in_flight_tool_call: bool,
) -> WorkerLivenessState {
    classify_from_evidence_with_background(
        pid_alive,
        transcript_mtime_age,
        crash_signature,
        worktree_recent_edit_age,
        process_busy,
        fresh_window,
        in_flight_tool_call,
        false,
    )
}

/// Extended classifier used by the live process-tree orchestrator. Kept
/// separate from [`classify_from_evidence`] so existing pure callers retain a
/// compact fixture shape while both activity signals still meet at one branch.
pub(crate) fn classify_from_evidence_with_background(
    pid_alive: bool,
    transcript_mtime_age: Option<Duration>,
    crash_signature: bool,
    worktree_recent_edit_age: Option<Duration>,
    process_busy: bool,
    fresh_window: Duration,
    in_flight_tool_call: bool,
    background_process_active: bool,
) -> WorkerLivenessState {
    // Distinguish unresolved (None) from resolved-but-stale (Some(age ≥ window)).
    let transcript_resolved = transcript_mtime_age.is_some();
    let fresh = (in_flight_tool_call || background_process_active)
        || transcript_mtime_age
            .map(|age| age < fresh_window)
            .unwrap_or(false);
    let worktree_recent = worktree_recent_edit_age
        .map(|age| age < fresh_window)
        .unwrap_or(false);
    if !pid_alive {
        // cas-f781 AC c: a pid-only "not alive" reading must never emit
        // Dead by itself — require a second independent signal to
        // corroborate. If the transcript is still fresh OR the worktree
        // was recently edited while the pid probe says gone, that's a
        // contradiction: the concrete cas-f781 repro is a stale/wrong
        // tracked pid reading dead while the real worker process keeps
        // writing to its transcript and worktree. Report Unverified so a
        // caller (e.g. a supervisor auto-reset) doesn't treat one
        // contradicted signal as ground truth for a destructive action.
        return if fresh || worktree_recent {
            WorkerLivenessState::Unverified
        } else {
            WorkerLivenessState::Dead
        };
    }
    match (fresh, crash_signature) {
        (true, true) => WorkerLivenessState::Wedged,
        (true, false) => WorkerLivenessState::Alive,
        // Positive activity overrides a cold/missing transcript (cas-c655).
        (false, _) if worktree_recent || process_busy => WorkerLivenessState::Alive,
        // cas-de95: unresolved transcript + no other progress signal →
        // Unverified (investigate), not Starved. A resolved but stale
        // transcript with no activity remains genuine Starved.
        (false, _) if !transcript_resolved => WorkerLivenessState::Unverified,
        (false, _) => WorkerLivenessState::Starved,
    }
}

/// Age since the most recently modified path in the worker's scope — the "is
/// this worktree actively being edited" signal (cas-f781 AC c, third
/// corroborating signal alongside pid liveness and transcript mtime). Normal
/// worktrees use `git status --porcelain`; while `MERGE_HEAD` exists the shared
/// probe uses the branch's merge-base..HEAD contribution paths, so staged
/// incoming merge files cannot masquerade as this worker's activity/drift.
/// `.git/objects` and `target/` churn constantly regardless of real edits and
/// are never considered.
///
/// cas-c655: also considers the current branch tip (`git log -1 --format=%ct`)
/// so a worker that just committed/pushed (clean tree, fresh HEAD) still
/// counts as active. Takes the freshest (minimum age) of dirty-file mtime
/// and HEAD commit age.
///
/// `None` when `clone_path` isn't a git worktree, git isn't on `PATH`, and
/// neither dirty files nor HEAD resolve — callers must treat `None` as
/// "no signal", never as "confirmed clean".
pub(crate) fn worktree_recent_edit_age(clone_path: &Path) -> Option<Duration> {
    let dirty = worktree_dirty_file_age(clone_path);
    let tip = worktree_branch_tip_age(clone_path);
    match (dirty, tip) {
        (Some(d), Some(t)) => Some(d.min(t)),
        (Some(d), None) => Some(d),
        (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

fn worktree_dirty_file_age(clone_path: &Path) -> Option<Duration> {
    let mut newest: Option<Duration> = None;
    for rel in worker_scope_paths(clone_path).ok()? {
        if let Some(age) = transcript_mtime_age(&clone_path.join(rel)) {
            newest = Some(newest.map_or(age, |cur: Duration| cur.min(age)));
        }
    }
    newest
}

/// Age of `HEAD` on the worktree's current branch (`git log -1 --format=%ct`).
/// Used so a just-committed clean tree still counts as active (cas-c655).
pub(crate) fn worktree_branch_tip_age(clone_path: &Path) -> Option<Duration> {
    let output = crate::bounded_process::Command::new("git")
        .arg("-C")
        .arg(clone_path)
        .arg("log")
        .arg("-1")
        .arg("--format=%ct")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let ts: u64 = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .ok()?;
    let commit_time = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(ts))?;
    SystemTime::now().duration_since(commit_time).ok()
}

/// Orchestrator that combines PID liveness, transcript mtime, and signature
/// grep. Called by all three verbs with the same inputs so a Wedged decision
/// in one surfaces consistently in the others.
///
/// `pid_alive_probe` is injectable so tests don't need to exercise the real
/// `kill(pid, 0)` path (cas-2749's `pid_alive` helper covers production).
/// `process_busy_probe` is injectable for the same reason (cas-c655 CPU
/// activity signal). `cli` (cas-058f) selects the harness-appropriate
/// freshness/crash-signature logic — see [`effective_transcript_age`] /
/// [`effective_crash_signature`] / [`activity_fresh_window`].
#[cfg(test)]
pub(crate) fn classify_worker<F, G, H>(
    pid: Option<u32>,
    transcript_path: Option<&Path>,
    clone_path: Option<&Path>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    pid_alive_probe: F,
    worktree_age_probe: G,
    process_busy_probe: H,
) -> (WorkerLivenessState, WorkerEvidence)
where
    F: FnOnce(u32) -> bool,
    G: FnOnce(&Path) -> Option<Duration>,
    H: FnOnce(u32) -> bool,
{
    // cas-5a88: no host process-tree read. A fixed test pid can exist on the
    // CI host with live children, which flipped this classifier's verdict.
    classify_worker_with_probes(
        pid,
        transcript_path,
        clone_path,
        session_id,
        cli,
        pid_alive_probe,
        worktree_age_probe,
        process_busy_probe,
        |_: u32| BackgroundProcessState::Unavailable,
        None,
    )
}

/// Classify a worker with an optional Claude team permission request. The
/// ordinary classifier remains available to pure callers that do not have a
/// worker identity from which to resolve the team inbox.
pub(crate) fn classify_worker_with_pending<F, G, H>(
    pid: Option<u32>,
    transcript_path: Option<&Path>,
    clone_path: Option<&Path>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    pid_alive_probe: F,
    worktree_age_probe: G,
    process_busy_probe: H,
    pending_permission: Option<PendingPermission>,
) -> (WorkerLivenessState, WorkerEvidence)
where
    F: FnOnce(u32) -> bool,
    G: FnOnce(&Path) -> Option<Duration>,
    H: FnOnce(u32) -> bool,
{
    classify_worker_with_probes(
        pid,
        transcript_path,
        clone_path,
        session_id,
        cli,
        pid_alive_probe,
        worktree_age_probe,
        process_busy_probe,
        background_processes_for,
        pending_permission,
    )
}

/// The classifier with every host observation injected, including the
/// worker's background process tree (cas-5a88). Production passes
/// [`background_processes_for`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn classify_worker_with_probes<F, G, H, B>(
    pid: Option<u32>,
    transcript_path: Option<&Path>,
    clone_path: Option<&Path>,
    session_id: &str,
    cli: cas_mux::SupervisorCli,
    pid_alive_probe: F,
    worktree_age_probe: G,
    process_busy_probe: H,
    background_probe: B,
    pending_permission: Option<PendingPermission>,
) -> (WorkerLivenessState, WorkerEvidence)
where
    F: FnOnce(u32) -> bool,
    G: FnOnce(&Path) -> Option<Duration>,
    H: FnOnce(u32) -> bool,
    B: FnOnce(u32) -> BackgroundProcessState,
{
    let pid_alive = pid.map(pid_alive_probe).unwrap_or(false);
    let process_busy = pid
        .filter(|_| pid_alive)
        .map(process_busy_probe)
        .unwrap_or(false);
    let (age_opt, sig, in_flight) = match transcript_path {
        Some(p) => (
            effective_transcript_age(p, cli),
            effective_crash_signature(p, cli),
            transcript_has_in_flight_tool_call(p, cli),
        ),
        None => (None, false, false),
    };
    let worktree_age = clone_path.and_then(worktree_age_probe);
    let background_processes = pid
        .filter(|_| pid_alive)
        .map(background_probe)
        .unwrap_or(BackgroundProcessState::Unavailable);
    // cas-4143: Claude writes the `tool_use` to the transcript before it
    // parks the call for leader approval, so a pending approval normally
    // looks like an in-flight call. The unread request plus an empty process
    // tree is the stronger evidence; an in-flight call must not hide it.
    let state = if is_leader_approval_hang(
        pid_alive,
        pending_permission.as_ref(),
        &background_processes,
    ) {
        WorkerLivenessState::ApprovalHang
    } else if background_processes.is_active() {
        classify_from_evidence_with_background(
            pid_alive,
            age_opt,
            sig,
            worktree_age,
            process_busy,
            activity_fresh_window(cli),
            in_flight,
            true,
        )
    } else {
        classify_from_evidence(
            pid_alive,
            age_opt,
            sig,
            worktree_age,
            process_busy,
            activity_fresh_window(cli),
            in_flight,
        )
    };
    let evidence = WorkerEvidence {
        pid,
        pid_alive,
        transcript_path: transcript_path.map(PathBuf::from),
        transcript_mtime_age_secs: age_opt.map(|d| d.as_secs()),
        crash_signature_match: sig,
        worktree_edit_age_secs: worktree_age.map(|d| d.as_secs()),
        session_id: session_id.to_string(),
        in_flight_tool_call: in_flight,
        background_processes,
        pending_permission,
    };
    (state, evidence)
}

/// Overlay the mapped OpenCode session signal on the generic process/worktree
/// classifier. The generic path is retained only as process/worktree evidence
/// when the plugin mapping is absent; it never supplies a Claude transcript.
pub(crate) fn overlay_opencode_liveness(
    fallback: WorkerLivenessState,
    verdict: cas_mux::OpenCodeLivenessVerdict,
    pid_alive: bool,
) -> WorkerLivenessState {
    match verdict {
        cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Busy) => {
            if pid_alive {
                WorkerLivenessState::Alive
            } else {
                WorkerLivenessState::Unverified
            }
        }
        cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Idle) => {
            if pid_alive {
                WorkerLivenessState::Alive
            } else {
                WorkerLivenessState::Dead
            }
        }
        cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Error) => {
            if pid_alive {
                WorkerLivenessState::Wedged
            } else {
                WorkerLivenessState::Dead
            }
        }
        cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Deleted) => {
            if pid_alive {
                WorkerLivenessState::Unverified
            } else {
                WorkerLivenessState::Dead
            }
        }
        cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Unknown)
        | cas_mux::OpenCodeLivenessVerdict::NotObserved => fallback,
        cas_mux::OpenCodeLivenessVerdict::ProcessAliveFallback => WorkerLivenessState::Alive,
    }
}

/// GH #160: pane names survive harness restarts. Prefer an Active identity
/// over Stale, then the newest registration within that status. Wake input
/// jobs and CLI evidence resolution must select the same transcript owner.
pub(crate) fn preferred_worker_registration<'a>(
    agents: &'a [cas_types::Agent],
    worker_name: &str,
) -> Option<&'a cas_types::Agent> {
    use cas_types::AgentStatus;
    let rank = |status| if status == AgentStatus::Active { 0 } else { 1 };
    agents
        .iter()
        .filter(|agent| {
            agent.name == worker_name
                && matches!(agent.status, AgentStatus::Active | AgentStatus::Stale)
        })
        .min_by(|a, b| {
            rank(a.status)
                .cmp(&rank(b.status))
                .then_with(|| b.registered_at.cmp(&a.registered_at))
        })
}

/// Resolve `(pid, clone_path, session_id, transcript_path)` for a worker by
/// name. Reads the active agent row from AgentStore. Returns an error if the
/// worker is unknown or has no registered PID — the verbs treat that as a
/// hard stop rather than making up evidence.
pub(crate) fn resolve_worker(cas_root: &Path, worker_name: &str) -> Result<ResolvedWorker> {
    use cas_store::{AgentStore, SqliteAgentStore};
    use cas_types::AgentStatus;
    let store = SqliteAgentStore::open(cas_root).with_context(|| "open agent store")?;
    let matches: Vec<_> = [AgentStatus::Active, AgentStatus::Stale]
        .iter()
        .flat_map(|s| store.list(Some(*s)).unwrap_or_default())
        .filter(|a| a.name == worker_name)
        .collect();
    let agent = preferred_worker_registration(&matches, worker_name)
        .cloned()
        .ok_or_else(|| anyhow!("no worker named `{worker_name}` in agent store"))?;
    let pid = agent.pid;
    let clone_path = agent.metadata.get("clone_path").cloned();
    // factory-mode agents: id IS the CC session UUID (see cas-900b caller
    // comment). cc_session_id is populated in some non-factory registration
    // flows; prefer it when available.
    let session_id = agent
        .cc_session_id
        .clone()
        .unwrap_or_else(|| agent.id.clone());
    // cas-058f / cas-c655 / cas-fa69: use the exact same harness-aware path
    // resolver as worker_status so the human and director stall surfaces
    // cannot disagree about which transcript is evidence.
    let cli = worker_cli_from_agent(&agent);
    let account_dir = agent.metadata.get("worker_account_dir").cloned();
    let transcript_path = resolve_worker_transcript_path_for_account(
        clone_path.as_deref(),
        &session_id,
        cli,
        agent.metadata.get("worker_account_dir").map(String::as_str),
    );
    Ok(ResolvedWorker {
        name: worker_name.to_string(),
        pid,
        registered_at: agent.registered_at,
        // cas-4513 adversarial P0: thread the pid_starttime fingerprint
        // from the agent row so `execute_kill` can guard against a PID
        // that was recycled after the agent record was written. Falls
        // back to the stringly-typed metadata key for legacy rows
        // predating cas-b157's typed promotion.
        pid_starttime: agent.pid_starttime.or_else(|| {
            agent
                .metadata
                .get(crate::mcp::daemon::PID_STARTTIME_KEY)
                .and_then(|s| s.parse::<u64>().ok())
        }),
        ppid: agent.ppid,
        ppid_starttime: agent
            .metadata
            .get(crate::mcp::daemon::PPID_STARTTIME_KEY)
            .and_then(|s| s.parse::<u64>().ok()),
        clone_path,
        session_id,
        cli,
        transcript_path,
        account_dir,
        factory_session: agent.factory_session.clone(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedWorker {
    pub name: String,
    pub pid: Option<u32>,
    pub registered_at: chrono::DateTime<chrono::Utc>,
    /// `/proc/<pid>/stat` starttime fingerprint, when the registration
    /// path captured one. Used by `execute_kill` to refuse SIGKILL on a
    /// PID whose fingerprint no longer matches (= PID was recycled).
    pub pid_starttime: Option<u64>,
    /// Harness PID and its own start-time fingerprint. Eager MCP
    /// registration records the `cas serve` helper as `pid` and the
    /// harness here (cas-9aa3).
    pub ppid: Option<u32>,
    pub ppid_starttime: Option<u64>,
    pub clone_path: Option<String>,
    pub session_id: String,
    /// The harness this worker runs (cas-058f) — determines transcript
    /// layout and freshness/crash-signature semantics in `classify_worker`.
    pub cli: cas_mux::SupervisorCli,
    pub transcript_path: Option<PathBuf>,
    pub account_dir: Option<String>,
    /// Native Claude Agent Teams session containing the lead inbox. Kept
    /// alongside the worker identity so `is-wedged` can inspect pending
    /// permission state without guessing from the current process env.
    pub factory_session: Option<String>,
}

// ---------------------------------------------------------------------------
// Subcommand execution — thin glue between clap args and the helpers above.
// ---------------------------------------------------------------------------

/// `cas factory is-wedged <worker>`: classify + print evidence + exit.
/// `cas factory approve|deny <worker>` (cas-4143): answer a teammate
/// permission request that Claude Code parked for a team lead nobody plays.
/// The answer is written to the worker's inbox as the lead, the only sender
/// its poller accepts. Without `--request`, the oldest unread request from
/// that worker is answered.
pub(crate) fn execute_answer_permission(
    cas_root: Option<&Path>,
    worker: &str,
    request_id: Option<&str>,
    approve: bool,
    reason: Option<&str>,
) -> Result<()> {
    use crate::factory_permission_relay as relay;
    let cas_root =
        cas_root.ok_or_else(|| anyhow!("--cas-root required or run from a Cassy project"))?;
    let w = resolve_worker(cas_root, worker)?;
    let env_factory_session = std::env::var("CAS_FACTORY_SESSION")
        .ok()
        .filter(|session| !session.trim().is_empty());
    let session = w
        .factory_session
        .clone()
        .or(env_factory_session)
        .ok_or_else(|| anyhow!("{} has no factory session; nothing to answer", w.name))?;
    let config_root = claude_config_root(w.account_dir.as_deref())
        .ok_or_else(|| anyhow!("cannot resolve the Claude config dir for {}", w.name))?;
    let request = relay::pending_requests(&config_root, &session)
        .into_iter()
        .filter(|request| request.worker == w.name)
        .find(|request| request_id.is_none_or(|id| request.request_id == id))
        .ok_or_else(|| {
            anyhow!(
                "no unread permission request from {}{} in {}",
                w.name,
                request_id.map(|id| format!(" with id {id}")).unwrap_or_default(),
                relay::inbox_path(&config_root, &session, relay::TEAM_LEAD).display()
            )
        })?;
    let reason = reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("Denied by the factory supervisor");
    relay::answer_request(&config_root, &session, &request, approve, reason)?;
    println!(
        "{} {} request {} from {} ({}s old): {}",
        if approve { "Approved" } else { "Denied" },
        request.tool_name,
        request.request_id,
        request.worker,
        request.age_secs,
        request.command_excerpt
    );
    Ok(())
}

/// A durable failed spawn is read-only evidence, never a synthetic Agent or
/// PID. Killing or answering permissions still requires `resolve_worker`.
fn failed_boot_record(cas_root: &Path, worker: &str) -> Result<Option<cas_store::SpawnLifecycle>> {
    Ok(cas_store::SqliteSpawnQueueStore::open(cas_root)?
        .find_spawn_lifecycle(worker)?
        .filter(|record| record.state == cas_store::SpawnLifecycleState::Failed))
}

fn print_boot_record(record: &cas_store::SpawnLifecycle, json: bool, tail: usize) {
    if json {
        println!("{}", serde_json::json!({
            "state": "unverified",
            "boot_state": record.state.as_str(),
            "request_id": record.id,
            "worker": record.worker_name,
            "task_id": record.task_id,
            "detail": record.detail,
            "state_at": record.state_at,
            "pid_alive": null,
        }));
    } else {
        println!("Worker boot failed: {} (spawn request {})",
            record.worker_name.as_deref().unwrap_or("unregistered"), record.id);
        println!("Process state: unverified; no registered worker evidence.");
        if let Some(task_id) = record.task_id.as_deref() {
            println!("Task: {task_id}");
        }
        let lines: Vec<_> = record.detail.as_deref().unwrap_or("Boot output unavailable").lines().collect();
        for line in &lines[lines.len().saturating_sub(tail)..] {
            println!("{line}");
        }
    }
}

pub(crate) fn execute_is_wedged(cas_root: Option<&Path>, worker: &str, json: bool) -> Result<()> {
    let cas_root =
        cas_root.ok_or_else(|| anyhow!("--cas-root required or run from a Cassy project"))?;
    // Scope the store opens so their SqliteConnection drops (running any
    // pending WAL checkpoint) before we call `std::process::exit` — that
    // function skips Rust destructors entirely. cas-4513 adversarial P2.
    let exit_code = {
        let w = match resolve_worker(cas_root, worker) {
            Ok(worker) => worker,
            Err(error) => {
                if let Some(record) = failed_boot_record(cas_root, worker)? {
                    print_boot_record(&record, json, 20);
                    std::process::exit(WorkerLivenessState::Unverified.exit_code());
                }
                return Err(error);
            }
        };
        // cas-c655 / cas-f781: the agent-store PID is frequently the MCP
        // `cas serve` child (self-registration), not the real worker. Prefer
        // a live process-table match (argv --agent-name / CAS_AGENT_NAME,
        // with codex binary preferred over cas-serve descendants).
        let resolved_pid = find_worker_pid(&RealProcessTable, &w.name);
        let pid = pick_kill_pid(w.pid, resolved_pid);
        let env_factory_session = std::env::var("CAS_FACTORY_SESSION")
            .ok()
            .filter(|session| !session.trim().is_empty());
        let factory_session = w
            .factory_session
            .as_deref()
            .or(env_factory_session.as_deref());
        let pending_permission =
            pending_permission_for_worker(&w.name, factory_session, w.account_dir.as_deref());
        let (fallback, mut evidence) = classify_worker_with_pending(
            pid,
            if w.cli == cas_mux::SupervisorCli::OpenCode {
                None
            } else {
                w.transcript_path.as_deref()
            },
            w.clone_path.as_deref().map(Path::new),
            &w.session_id,
            w.cli,
            crate::mcp::daemon::pid_alive,
            worktree_recent_edit_age,
            process_cpu_busy,
            pending_permission,
        );
        let fallback = unverified_death_without_identity(
            fallback,
            w.pid,
            evidence.pid_alive,
            resolved_pid,
        );
        let opencode_observation = if w.cli == cas_mux::SupervisorCli::OpenCode {
            opencode_liveness::observe(
                cas_root,
                &w.session_id,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_millis() as u64)
                    .unwrap_or_default(),
                evidence.pid_alive,
            )
        } else {
            None
        };
        let state = if let Some(observation) = opencode_observation.as_ref() {
            evidence.in_flight_tool_call = opencode_liveness::active_tool(observation);
            overlay_opencode_liveness(fallback, observation.verdict, evidence.pid_alive)
        } else {
            fallback
        };
        if json {
            if let Some(observation) = opencode_observation.as_ref() {
                println!(
                    "{}",
                    format_state_json_with_opencode(&state, &evidence, observation)
                );
            } else {
                println!("{}", format_state_json(&state, &evidence));
            }
        } else {
            println!("{}", format_state_human(&state, &evidence));
            if let Some(observation) = opencode_observation.as_ref() {
                println!(
                    "OpenCode: {}",
                    opencode_liveness::verdict_label(observation.verdict)
                );
                println!(
                    "OpenCode session: {}",
                    opencode_liveness::mapped_session_id(observation)
                        .unwrap_or("<pending ses_* mapping>")
                );
            } else if w.cli == cas_mux::SupervisorCli::OpenCode {
                println!("OpenCode session: <mapping unavailable/delayed>");
            }
        }
        state.exit_code()
    };
    std::process::exit(exit_code);
}

/// `cas factory debug <worker>`: print tail of worker transcript.
pub(crate) fn execute_debug(cas_root: Option<&Path>, worker: &str, tail: usize) -> Result<()> {
    let cas_root =
        cas_root.ok_or_else(|| anyhow!("--cas-root required or run from a Cassy project"))?;
    let w = match resolve_worker(cas_root, worker) {
        Ok(worker) => worker,
        Err(error) => {
            if let Some(record) = failed_boot_record(cas_root, worker)? {
                print_boot_record(&record, false, tail);
                return Ok(());
            }
            return Err(error);
        }
    };
    if w.cli == cas_mux::SupervisorCli::OpenCode {
        let process_alive = w.pid.is_some_and(crate::mcp::daemon::pid_alive);
        let observation = opencode_liveness::observe(
            cas_root,
            &w.session_id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or_default(),
            process_alive,
        )
        .ok_or_else(|| {
            anyhow!(
                "OpenCode session mapping unavailable/delayed for CAS session {}; no Claude transcript fallback",
                w.session_id
            )
        })?;
        let session_id = opencode_liveness::mapped_session_id(&observation).ok_or_else(|| {
            anyhow!(
                "OpenCode session mapping unavailable/delayed for CAS session {}; no Claude transcript fallback",
                w.session_id
            )
        })?;
        let export = opencode_liveness::export_session(&observation, w.account_dir.as_deref())
            .map_err(|error| anyhow!("bounded OpenCode export for {session_id} failed: {error}"))?;
        println!("# OpenCode session export: {session_id}");
        println!(
            "# liveness: {}",
            opencode_liveness::verdict_label(observation.verdict)
        );
        println!("# tail: bounded export ({} bytes)\n", export.len());
        print!("{export}");
        return Ok(());
    }
    let Some(path) = w.transcript_path.as_deref() else {
        bail!(
            "no transcript found for worker `{worker}` (session {}). Try `cas factory status` \
             to see what the agent store knows.",
            w.session_id
        );
    };
    let lines = read_last_lines(path, tail)
        .with_context(|| format!("read transcript at {}", path.display()))?;
    println!("# transcript: {}", path.display());
    println!("# session:    {}", w.session_id);
    println!("# tail:       {} lines\n", lines.len());
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// A tracked PID can belong to an MCP child or a recycled process. Without a
/// process-table identity match, a missing PID is unknown only if no tracked
/// PID has returned ESRCH; that syscall result is direct exit evidence.
fn unverified_death_without_identity(
    state: WorkerLivenessState,
    tracked_pid: Option<u32>,
    tracked_pid_alive: bool,
    resolved_pid: Option<u32>,
) -> WorkerLivenessState {
    #[cfg(not(target_os = "linux"))]
    if resolved_pid.is_none()
        && state == WorkerLivenessState::Dead
        && (tracked_pid.is_none() || tracked_pid_alive)
    {
        return WorkerLivenessState::Unverified;
    }
    #[cfg(target_os = "linux")]
    let _ = (tracked_pid, tracked_pid_alive, resolved_pid);
    state
}

/// Parse the process `state` (field 3) out of a raw `/proc/<pid>/stat` line,
/// `true` iff it's `Z` (zombie). Same comm-parsing caveat as
/// `daemon::parse_starttime_from_stat` (`comm` is parenthesized and may
/// itself contain spaces/parens) — split on the LAST `)` before reading
/// fields from the tail. Field 3 is the first field after the parens.
#[cfg(target_os = "linux")]
fn is_zombie_state(raw: &str) -> bool {
    let Some(last_paren) = raw.rfind(')') else {
        return false;
    };
    let Some(tail) = raw.get(last_paren + 1..) else {
        return false;
    };
    tail.trim_start().split_whitespace().next() == Some("Z")
}

fn format_state_human(state: &WorkerLivenessState, ev: &WorkerEvidence) -> String {
    let mut s = format!("state: {}\n", state.label());
    // cas-4513 maintainability P3: render pid as a bare integer so
    // `cas factory is-wedged | grep pid | awk '{print $2}' | xargs kill`
    // actually works — Rust's `{:?}` would print `Some(4242)`.
    let pid_str = ev
        .pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| "<none>".into());
    s.push_str(&format!("  pid: {pid_str} (alive: {})\n", ev.pid_alive));
    if let Some(ref p) = ev.transcript_path {
        s.push_str(&format!("  transcript: {}\n", p.display()));
    } else {
        s.push_str("  transcript: <unresolved>\n");
    }
    match ev.transcript_mtime_age_secs {
        Some(age) => s.push_str(&format!("  transcript mtime age: {age}s\n")),
        None => s.push_str("  transcript mtime age: <unknown>\n"),
    }
    s.push_str(&format!(
        "  crash signature match: {}\n",
        ev.crash_signature_match
    ));
    match ev.worktree_edit_age_secs {
        Some(age) => s.push_str(&format!("  worktree recent-edit age: {age}s\n")),
        None => s.push_str("  worktree recent-edit age: <unknown>\n"),
    }
    s.push_str(&format!("  session: {}\n", ev.session_id));
    s.push_str(&format!(
        "  in-flight tool call: {}\n",
        ev.in_flight_tool_call
    ));
    match &ev.background_processes {
        BackgroundProcessState::Available(processes) if processes.is_empty() => {
            s.push_str("  background processes: none\n");
        }
        BackgroundProcessState::Available(processes) => {
            let detail = processes
                .iter()
                .map(|process| format!("{} ({}s)", process.command, process.age_secs))
                .collect::<Vec<_>>()
                .join(", ");
            s.push_str(&format!("  background processes: {detail}\n"));
        }
        BackgroundProcessState::Unavailable => {
            s.push_str("  background-process state unavailable\n");
        }
    }
    if let Some(pending) = &ev.pending_permission {
        let request = pending
            .request_id
            .as_deref()
            .map(|id| format!(" request {id}"))
            .unwrap_or_default();
        s.push_str(&format!(
            "  pending permission: {}{} ({}s; command: {})\n",
            pending.tool_name, request, pending.age_secs, pending.command_excerpt
        ));
        if matches!(state, WorkerLivenessState::ApprovalHang) {
            s.push_str(
                "  awaiting leader approval: no active child process; inspect or resolve the team inbox request\n",
            );
        } else {
            s.push_str("  awaiting leader approval: request is still pending\n");
        }
    }
    s
}

fn format_state_json(state: &WorkerLivenessState, ev: &WorkerEvidence) -> String {
    // cas-4513 adversarial P2: use serde_json so backslashes, control
    // characters, and any non-ASCII session_id / path bytes are escaped
    // correctly. The prior hand-rolled escape only handled `"` and
    // produced malformed JSON for paths or session ids containing
    // backslashes or control chars.
    let transcript = ev
        .transcript_path
        .as_ref()
        .map(|p| serde_json::Value::String(p.display().to_string()))
        .unwrap_or(serde_json::Value::Null);
    let body = serde_json::json!({
        "state": state.label(),
        "pid": ev.pid,
        "pid_alive": ev.pid_alive,
        "transcript_path": transcript,
        "transcript_mtime_age_secs": ev.transcript_mtime_age_secs,
        "crash_signature_match": ev.crash_signature_match,
        "worktree_edit_age_secs": ev.worktree_edit_age_secs,
        "session_id": ev.session_id,
        "in_flight_tool_call": ev.in_flight_tool_call,
        "approval_status": ev.pending_permission.as_ref().map(|_| {
            if matches!(state, WorkerLivenessState::ApprovalHang) {
                "awaiting leader approval"
            } else {
                "leader approval pending"
            }
        }),
        "pending_permission": ev.pending_permission.as_ref().map(|pending| serde_json::json!({
            "request_id": pending.request_id,
            "tool_name": pending.tool_name,
            "command_excerpt": pending.command_excerpt,
            "age_secs": pending.age_secs,
        })),
        "background_processes": match &ev.background_processes {
            BackgroundProcessState::Available(processes) => serde_json::Value::Array(processes.iter().map(|process| serde_json::json!({
                "command": process.command,
                "age_secs": process.age_secs,
            })).collect()),
            BackgroundProcessState::Unavailable => serde_json::Value::Null,
        },
    });
    body.to_string()
}

fn format_state_json_with_opencode(
    state: &WorkerLivenessState,
    ev: &WorkerEvidence,
    observation: &opencode_liveness::OpenCodeObservation,
) -> String {
    let mut body: serde_json::Value =
        serde_json::from_str(&format_state_json(state, ev)).expect("state JSON is valid");
    if let serde_json::Value::Object(fields) = &mut body {
        fields.insert(
            "opencode_session_id".to_string(),
            serde_json::Value::String(
                opencode_liveness::mapped_session_id(observation)
                    .unwrap_or_default()
                    .to_string(),
            ),
        );
        fields.insert(
            "opencode_liveness".to_string(),
            serde_json::Value::String(
                opencode_liveness::verdict_label(observation.verdict).to_string(),
            ),
        );
    }
    body.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_liveness_overlay_covers_busy_idle_crash_and_fallback() {
        assert_eq!(
            overlay_opencode_liveness(
                WorkerLivenessState::Unverified,
                cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Busy),
                true,
            ),
            WorkerLivenessState::Alive
        );
        assert_eq!(
            overlay_opencode_liveness(
                WorkerLivenessState::Unverified,
                cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Idle),
                true,
            ),
            WorkerLivenessState::Alive
        );
        assert_eq!(
            overlay_opencode_liveness(
                WorkerLivenessState::Alive,
                cas_mux::OpenCodeLivenessVerdict::Signal(cas_mux::OpenCodeLiveness::Error),
                true,
            ),
            WorkerLivenessState::Wedged
        );
        assert_eq!(
            overlay_opencode_liveness(
                WorkerLivenessState::Unverified,
                cas_mux::OpenCodeLivenessVerdict::ProcessAliveFallback,
                true,
            ),
            WorkerLivenessState::Alive
        );
        assert_eq!(
            overlay_opencode_liveness(
                WorkerLivenessState::Unverified,
                cas_mux::OpenCodeLivenessVerdict::NotObserved,
                false,
            ),
            WorkerLivenessState::Unverified
        );
    }

    #[test]
    fn classify_dead_when_pid_gone_and_second_signal_corroborates() {
        // cas-f781 AC c: Dead requires TWO independent signals to agree —
        // pid gone AND (transcript stale AND worktree not recently edited).
        for sig in [true, false] {
            let got = classify_from_evidence(
                false,
                Some(Duration::from_secs(5 * 60)),
                sig,
                None,
                false,
                TRANSCRIPT_FRESH_WINDOW,
                false,
            );
            assert_eq!(got, WorkerLivenessState::Dead, "sig={sig}");
        }
    }

    #[test]
    fn classify_unverified_when_pid_gone_but_transcript_still_fresh() {
        // cas-f781 core fix: a pid-only "gone" reading contradicted by a
        // transcript still being written in the last minute must NOT be
        // reported as Dead — that combination is exactly the stale/wrong
        // tracked-pid bug (the real worker is still alive and writing).
        // Report Unverified so an operator investigates before a caller
        // (e.g. a supervisor auto-reset) treats it as ground truth.
        for sig in [true, false] {
            let got = classify_from_evidence(
                false,
                Some(Duration::from_secs(5)),
                sig,
                None,
                false,
                TRANSCRIPT_FRESH_WINDOW,
                false,
            );
            assert_eq!(got, WorkerLivenessState::Unverified, "sig={sig}");
        }
    }

    #[test]
    fn classify_unverified_when_pid_gone_but_worktree_recently_edited() {
        // Same contradiction, corroborated by worktree activity instead of
        // transcript mtime — matches the bug report's concrete repro
        // ("fresh worktree edits, 20s-old transcript").
        let got = classify_from_evidence(
            false,
            Some(Duration::from_secs(5 * 60)),
            false,
            Some(Duration::from_secs(20)),
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Unverified);
    }

    #[test]
    fn classify_dead_when_no_corroborating_signals_available_at_all() {
        // No transcript resolved, no worktree resolved, pid gone: nothing
        // contradicts "dead", so Dead still fires — matches the
        // no-pid-registered case (classify_worker_no_pid_short_circuits_to_dead).
        let got = classify_from_evidence(
            false,
            None,
            true,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Dead);
    }

    #[test]
    fn classify_wedged_when_alive_fresh_and_signature_matches() {
        let got = classify_from_evidence(
            true,
            Some(Duration::from_secs(5)),
            true,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Wedged);
    }

    #[test]
    fn classify_alive_when_fresh_and_no_signature() {
        let got = classify_from_evidence(
            true,
            Some(Duration::from_secs(5)),
            false,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Alive);
    }

    #[test]
    fn classify_starved_when_alive_but_stale() {
        // Stale wins over signature: a crashed-but-not-touched-in-5min
        // worker is functionally hung, not wedged — the recovery playbook
        // is the same (SIGKILL + respawn) but the label matters for
        // operator triage.
        // cas-7e85: TRANSCRIPT_FRESH_WINDOW widened 60s -> 3min, so the
        // fixture moved from 120s to 200s to stay past the window.
        for sig in [true, false] {
            let got = classify_from_evidence(
                true,
                Some(Duration::from_secs(200)),
                sig,
                None,
                false,
                TRANSCRIPT_FRESH_WINDOW,
                false,
            );
            assert_eq!(got, WorkerLivenessState::Starved, "sig={sig}");
        }
    }

    #[test]
    fn classify_unverified_when_no_mtime_available() {
        // cas-de95: missing/unresolved transcript is missing evidence, not
        // Starved — even if a crash needle were claimed without a file.
        let got = classify_from_evidence(
            true,
            None,
            true,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Unverified);
        let got_clean = classify_from_evidence(
            true,
            None,
            false,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got_clean, WorkerLivenessState::Unverified);
    }

    /// cas-de95: Claude + Codex with unresolved transcript + recent worktree → Alive.
    #[test]
    fn classify_claude_and_codex_unresolved_with_worktree_are_alive() {
        for window in [TRANSCRIPT_FRESH_WINDOW, CODEX_TRANSCRIPT_FRESH_WINDOW] {
            let got = classify_from_evidence(
                true,
                None,
                false,
                Some(Duration::from_secs(10)),
                false,
                window,
                false,
            );
            assert_eq!(got, WorkerLivenessState::Alive, "window={window:?}");
        }
    }

    /// cas-de95: genuine starvation requires a resolved cold transcript.
    #[test]
    fn classify_genuine_starvation_when_transcript_stale_and_no_activity() {
        let got = classify_from_evidence(
            true,
            Some(Duration::from_secs(10 * 60)),
            false,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Starved);
    }

    /// cas-c655 AC: missing transcript alone must not force Starved when the
    /// resolved process is busy (codex mid-inference).
    #[test]
    fn classify_alive_when_no_transcript_but_process_busy() {
        let got = classify_from_evidence(
            true,
            None,
            false,
            None,
            true,
            CODEX_TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Alive);
    }

    /// cas-c655 AC: fixture codex worker with recent worktree writes → not
    /// starved even with unresolved transcript.
    #[test]
    fn classify_alive_when_no_transcript_but_worktree_recent() {
        let got = classify_from_evidence(
            true,
            None,
            false,
            Some(Duration::from_secs(15)),
            false,
            CODEX_TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Alive);
    }

    /// cas-c655 edge: truly dead process with no corroborating activity
    /// still reports Dead.
    #[test]
    fn classify_dead_when_pid_gone_and_no_activity_codex_window() {
        let got = classify_from_evidence(
            false,
            None,
            false,
            None,
            false,
            CODEX_TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Dead);
    }

    /// cas-c655: a stale-but-within-codex-window transcript is still Alive.
    #[test]
    fn classify_codex_window_keeps_3min_transcript_fresh() {
        // cas-7e85: TRANSCRIPT_FRESH_WINDOW widened from 60s to 3min, so the
        // fixture moved to 4min to keep sitting strictly between the two
        // windows (Claude's widened 3min and Codex's 5min).
        let age = Duration::from_secs(4 * 60);
        assert!(
            age < CODEX_TRANSCRIPT_FRESH_WINDOW && age >= TRANSCRIPT_FRESH_WINDOW,
            "fixture must sit between the claude and codex windows"
        );
        let got = classify_from_evidence(
            true,
            Some(age),
            false,
            None,
            false,
            CODEX_TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(got, WorkerLivenessState::Alive);
        let claude = classify_from_evidence(
            true,
            Some(age),
            false,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
        );
        assert_eq!(claude, WorkerLivenessState::Starved);
    }

    #[test]
    fn classify_state_exit_codes_are_pinned() {
        // cas-4513 AC: supervisor bash scripts branch on exit code.
        assert_eq!(WorkerLivenessState::Alive.exit_code(), 0);
        assert_eq!(WorkerLivenessState::Wedged.exit_code(), 1);
        assert_eq!(WorkerLivenessState::ApprovalHang.exit_code(), 5);
        assert_eq!(WorkerLivenessState::Starved.exit_code(), 2);
        assert_eq!(WorkerLivenessState::Dead.exit_code(), 3);
        assert_eq!(WorkerLivenessState::Unverified.exit_code(), 4);
    }

    #[test]
    fn pending_permission_parser_uses_newest_unread_request_and_excerpt() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-06T18:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let inbox = serde_json::json!([
            {
                "from": "worker",
                "read": false,
                "timestamp": "2026-09-06T17:50:00Z",
                "text": serde_json::json!({
                    "type": "permission_request",
                    "request_id": "old",
                    "tool_name": "Bash",
                    "input": {"command": "echo old"}
                }).to_string()
            },
            {
                "from": "worker",
                "read": false,
                "timestamp": "2026-09-06T17:54:00Z",
                "text": serde_json::json!({
                    "type": "permission_request",
                    "request_id": "new",
                    "tool_name": "Bash",
                    "input": {"command": "python3 - <<'PY'\nrewrite target\nPY"}
                }).to_string()
            },
            {
                "from": "other-worker",
                "read": false,
                "timestamp": "2026-09-06T17:59:00Z",
                "text": serde_json::json!({
                    "type": "permission_request",
                    "request_id": "other",
                    "tool_name": "Bash",
                    "input": {"command": "echo other"}
                }).to_string()
            },
            {
                "from": "worker",
                "read": true,
                "timestamp": "2026-09-06T17:59:30Z",
                "text": serde_json::json!({"type": "permission_request"}).to_string()
            }
        ]);
        let pending = pending_permission_from_inbox(&inbox, "worker", now)
            .expect("unread worker permission request");
        assert_eq!(pending.request_id.as_deref(), Some("new"));
        assert_eq!(pending.tool_name, "Bash");
        assert_eq!(pending.age_secs, 360);
        assert_eq!(
            pending.command_excerpt,
            "python3 - <<'PY' rewrite target PY"
        );
    }

    #[test]
    fn pending_permission_requires_live_worker_and_empty_process_tree() {
        let pending = PendingPermission {
            request_id: Some("perm".to_string()),
            tool_name: "Bash".to_string(),
            command_excerpt: "rm -rf $B/$h/$sk".to_string(),
            age_secs: LEADER_APPROVAL_PENDING_THRESHOLD_SECS,
        };
        assert!(is_leader_approval_hang(
            true,
            Some(&pending),
            &BackgroundProcessState::Available(vec![])
        ));
        assert!(!is_leader_approval_hang(
            false,
            Some(&pending),
            &BackgroundProcessState::Available(vec![])
        ));
        assert!(!is_leader_approval_hang(
            true,
            Some(&pending),
            &BackgroundProcessState::Available(vec![BackgroundProcess {
                command: "python3".to_string(),
                age_secs: 1,
            }])
        ));
        assert!(!is_leader_approval_hang(
            true,
            Some(&pending),
            &BackgroundProcessState::Unavailable
        ));
    }

    #[test]
    fn classification_surfaces_pending_permission_without_transcript_tool_use() {
        let pending = PendingPermission {
            request_id: Some("perm".to_string()),
            tool_name: "Bash".to_string(),
            command_excerpt: "python3 -<<'PY' rewrite.html PY".to_string(),
            age_secs: LEADER_APPROVAL_PENDING_THRESHOLD_SECS,
        };
        let (state, evidence) = classify_worker_with_pending(
            Some(std::process::id()),
            None,
            None,
            "session",
            cas_mux::SupervisorCli::Claude,
            |_| true,
            |_| None,
            |_| false,
            Some(pending.clone()),
        );
        // Linux and macOS can prove that no child is doing the work. Other
        // platforms keep the pending request visible without that claim.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert_eq!(state, WorkerLivenessState::ApprovalHang);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        assert_eq!(state, WorkerLivenessState::Unverified);
        assert_eq!(evidence.pending_permission, Some(pending));
        assert!(!evidence.in_flight_tool_call);
        let human = format_state_human(&state, &evidence);

        assert!(human.contains("python3 -<<'PY' rewrite.html PY"));
        let json: serde_json::Value =
            serde_json::from_str(&format_state_json(&state, &evidence)).expect("valid JSON");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert_eq!(json["approval_status"], "awaiting leader approval");
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        assert_eq!(json["approval_status"], "leader approval pending");
        assert_eq!(json["pending_permission"]["tool_name"], "Bash");
        assert!(
            json["pending_permission"]["command_excerpt"]
                .as_str()
                .is_some_and(|command| command.contains("rewrite.html"))
        );
    }

    /// cas-4143: the observed shape. The transcript shows the Bash call in
    /// flight (Claude records it before asking the lead), and the unread
    /// request is five minutes old. That is an approval hang, not a busy
    /// worker.
    #[test]
    fn an_in_flight_call_does_not_hide_a_pending_leader_approval_cas_4143() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join("transcript.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_heredoc","name":"Bash","input":{"command":"cd hub-web && python3 - <<'EOF'"}}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        let pending = PendingPermission {
            request_id: Some("perm-1790189281659-ph1zl7g".to_string()),
            tool_name: "Bash".to_string(),
            command_excerpt: "cd hub-web && python3 - <<'EOF'".to_string(),
            age_secs: LEADER_APPROVAL_PENDING_THRESHOLD_SECS,
        };
        let (state, evidence) = classify_worker_with_pending(
            Some(std::process::id()),
            Some(transcript.as_path()),
            None,
            "session",
            cas_mux::SupervisorCli::Claude,
            |_| true,
            |_| None,
            |_| false,
            Some(pending),
        );
        assert!(evidence.in_flight_tool_call, "the fixture is an in-flight call");
        #[cfg(target_os = "linux")]
        assert_eq!(state, WorkerLivenessState::ApprovalHang);
        #[cfg(not(target_os = "linux"))]
        let _ = state;
    }

    #[test]
    fn worktree_recent_edit_age_detects_dirty_file() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let status = crate::bounded_process::Command::new("git")
            .arg("init")
            .arg("-q")
            .current_dir(repo)
            .status()
            .expect("git init should run");
        assert!(status.success());
        std::fs::write(repo.join("touched.txt"), "hello").unwrap();
        let age = worktree_recent_edit_age(repo).expect("dirty file should be detected");
        assert!(
            age < Duration::from_secs(5),
            "expected fresh edit age, got {age:?}"
        );
    }

    #[test]
    fn worktree_recent_edit_age_none_when_not_a_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(worktree_recent_edit_age(tmp.path()).is_none());
    }

    /// End-to-end through the full `classify_worker` orchestrator (not just
    /// the isolated helpers above): a Grok worker whose `updates.jsonl` looks
    /// stale (past `TRANSCRIPT_FRESH_WINDOW`) but whose sibling
    /// `signals.json` was just touched — a mid-think turn updating token
    /// counters without a new JSONL line yet — must classify `Alive`, not
    /// `Starved`. This is the AC's concrete "a grok worker mid-think is not
    /// false-flagged Dead"-adjacent scenario (Starved is the more precise
    /// wrong verdict a stale-mtime-only read would produce here; pid_alive
    /// is true throughout, so `Dead` was never in play — the risk this test
    /// pins is the *next* rung down).
    #[test]
    fn classify_worker_grok_prefers_fresh_signals_json_over_stale_updates_jsonl() {
        let tmp = tempfile::tempdir().unwrap();
        let updates = tmp.path().join("updates.jsonl");
        let signals = tmp.path().join("signals.json");
        std::fs::write(&updates, b"{}").unwrap();
        // Backdate updates.jsonl past the freshness window.
        let stale_time = std::time::SystemTime::now() - Duration::from_secs(120);
        let file = std::fs::File::open(&updates).unwrap();
        file.set_modified(stale_time).unwrap();
        // signals.json touched just now.
        std::fs::write(&signals, b"{\"turn\":7}").unwrap();

        let pid_probe = |_: u32| true;
        let worktree_probe = |_: &Path| None::<Duration>;
        let (state, ev) = classify_worker(
            Some(4242),
            Some(&updates),
            None,
            "grok-ses",
            cas_mux::SupervisorCli::Grok,
            pid_probe,
            worktree_probe,
            |_: u32| false,
        );
        assert_eq!(
            state,
            WorkerLivenessState::Alive,
            "signals.json freshness must win over stale updates.jsonl mtime: {ev:?}"
        );
    }

    #[test]
    fn classify_worker_orchestrator_threads_probe_fn() {
        // The orchestrating wrapper must actually call the injectable pid
        // probe (not hardcode a kill(0) call). Use a Cell to observe it.
        let called = std::cell::Cell::new(false);
        let probe = |_: u32| {
            called.set(true);
            true
        };
        let worktree_probe = |_: &Path| None::<Duration>;
        let (state, ev) = classify_worker(
            Some(1234),
            None,
            None,
            "ses",
            cas_mux::SupervisorCli::Claude,
            probe,
            worktree_probe,
            |_: u32| false,
        );
        assert!(called.get(), "probe must be called when pid is Some");
        // cas-de95: no transcript → Unverified (missing evidence), not Starved.
        assert_eq!(state, WorkerLivenessState::Unverified);
        assert_eq!(ev.pid, Some(1234));
        assert!(ev.pid_alive);
        assert!(!ev.crash_signature_match);
        assert_eq!(ev.session_id, "ses");
    }

    /// cas-5a88: a real process at `pid` with a live child, the host state
    /// that broke `classify_worker_orchestrator_threads_probe_fn` on CI when
    /// pid 1234 happened to exist there with a descendant.
    #[cfg(target_os = "linux")]
    struct HostTreeAtPid(std::process::Child);

    #[cfg(target_os = "linux")]
    impl HostTreeAtPid {
        fn spawn() -> Self {
            let parent = crate::bounded_process::Command::new("sh")
                .args(["-c", "sleep 30 & wait"])
                .spawn()
                .expect("spawn sh");
            let pid = parent.id();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !background_processes_for(pid).is_active() && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Self(parent)
        }
    }

    #[cfg(target_os = "linux")]
    impl Drop for HostTreeAtPid {
        fn drop(&mut self) {
            let _ = crate::bounded_process::Command::new("pkill")
                .args(["-P", &self.0.id().to_string()])
                .status();
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// cas-5a88: the classifier's verdict for a pid comes from its injected
    /// probes, never from whatever process tree the host has at that pid.
    #[cfg(target_os = "linux")]
    #[test]
    fn classify_worker_ignores_the_host_process_tree_at_its_pid_cas_5a88() {
        let host = HostTreeAtPid::spawn();
        let pid = host.0.id();
        assert!(
            background_processes_for(pid).is_active(),
            "fixture: the host has a live child at pid {pid}"
        );
        let (state, ev) = classify_worker(
            Some(pid),
            None,
            None,
            "ses",
            cas_mux::SupervisorCli::Claude,
            |_: u32| true,
            |_: &Path| None::<Duration>,
            |_: u32| false,
        );
        drop(host);
        assert_eq!(state, WorkerLivenessState::Unverified, "{ev:?}");
        assert_eq!(ev.background_processes, BackgroundProcessState::Unavailable);

        // The same evidence, injected, still drives the verdict.
        let (injected, ev) = classify_worker_with_probes(
            Some(1234),
            None,
            None,
            "ses",
            cas_mux::SupervisorCli::Claude,
            |_: u32| true,
            |_: &Path| None::<Duration>,
            |_: u32| false,
            |_: u32| {
                BackgroundProcessState::Available(vec![BackgroundProcess {
                    command: "sleep".into(),
                    age_secs: 0,
                }])
            },
            None,
        );
        assert_ne!(injected, WorkerLivenessState::Unverified, "{ev:?}");
        assert!(ev.background_processes.is_active());
    }

    #[test]
    fn classify_worker_no_pid_short_circuits_to_dead() {
        let probe = |_: u32| panic!("probe must not be called when pid is None");
        let worktree_probe = |_: &Path| None::<Duration>;
        let (state, ev) = classify_worker(
            None,
            None,
            None,
            "ses",
            cas_mux::SupervisorCli::Claude,
            probe,
            worktree_probe,
            |_: u32| false,
        );
        assert_eq!(state, WorkerLivenessState::Dead);
        assert!(!ev.pid_alive);
    }

    #[test]
    fn classify_worker_threads_worktree_probe_only_when_clone_path_present() {
        // clone_path=None must short-circuit without invoking the probe —
        // mirrors the existing no-pid short-circuit contract for the pid
        // probe. cas-f781.
        let pid_probe = |_: u32| false;
        let worktree_probe = |_: &Path| panic!("worktree probe must not run without a clone_path");
        let (state, ev) = classify_worker(
            None,
            None,
            None,
            "ses",
            cas_mux::SupervisorCli::Claude,
            pid_probe,
            worktree_probe,
            |_: u32| false,
        );
        assert_eq!(state, WorkerLivenessState::Dead);
        assert_eq!(ev.worktree_edit_age_secs, None);
    }

    #[test]
    fn classify_worker_surfaces_worktree_evidence_when_clone_path_present() {
        let pid_probe = |_: u32| false;
        let worktree_probe = |_: &Path| Some(Duration::from_secs(20));
        let (state, ev) = classify_worker(
            None,
            None,
            Some(Path::new("/some/clone/path")),
            "ses",
            cas_mux::SupervisorCli::Claude,
            pid_probe,
            worktree_probe,
            |_: u32| false,
        );
        // pid gone, transcript unresolved (not fresh), but worktree edited
        // 20s ago (fresh) — contradiction → Unverified, not Dead.
        assert_eq!(state, WorkerLivenessState::Unverified);
        assert_eq!(ev.worktree_edit_age_secs, Some(20));
    }

    #[test]
    fn format_state_human_surfaces_session_and_state() {
        let ev = WorkerEvidence {
            pid: Some(4242),
            pid_alive: true,
            transcript_path: Some(PathBuf::from("/p/a.jsonl")),
            transcript_mtime_age_secs: Some(7),
            crash_signature_match: true,
            worktree_edit_age_secs: Some(3),
            session_id: "ses-xyz".to_string(),
            in_flight_tool_call: false,
            background_processes: BackgroundProcessState::Available(vec![]),
            pending_permission: None,
        };
        let out = format_state_human(&WorkerLivenessState::Wedged, &ev);
        assert!(out.contains("state: wedged"));
        assert!(out.contains("session: ses-xyz"));
        // cas-4513 maintainability P3: bare integer, not Debug `Some(4242)`.
        assert!(
            out.contains("pid: 4242"),
            "expected bare integer, got:\n{out}"
        );
        assert!(!out.contains("Some(4242)"));
        assert!(out.contains("transcript: /p/a.jsonl"));
        assert!(out.contains("crash signature match: true"));
        assert!(out.contains("worktree recent-edit age: 3s"));
    }

    #[test]
    fn format_state_human_none_fields_render_placeholders() {
        // cas-4513 testing P3: the None branches for pid, transcript_path,
        // and transcript_mtime_age_secs must produce a legible placeholder
        // rather than nothing / a crash.
        let ev = WorkerEvidence {
            pid: None,
            pid_alive: false,
            transcript_path: None,
            transcript_mtime_age_secs: None,
            crash_signature_match: false,
            worktree_edit_age_secs: None,
            session_id: "ses-abc".to_string(),
            in_flight_tool_call: false,
            background_processes: BackgroundProcessState::Unavailable,
            pending_permission: None,
        };
        let out = format_state_human(&WorkerLivenessState::Dead, &ev);
        assert!(out.contains("pid: <none>"));
        assert!(out.contains("transcript: <unresolved>"));
        assert!(out.contains("transcript mtime age: <unknown>"));
        assert!(out.contains("worktree recent-edit age: <unknown>"));
        assert!(out.contains("session: ses-abc"));
    }

    #[test]
    fn format_state_json_escapes_quotes_and_is_valid() {
        let ev = WorkerEvidence {
            pid: Some(4242),
            pid_alive: true,
            transcript_path: Some(PathBuf::from("/p/with\"quote.jsonl")),
            transcript_mtime_age_secs: None,
            crash_signature_match: false,
            worktree_edit_age_secs: None,
            session_id: "ses\"id".to_string(),
            in_flight_tool_call: false,
            background_processes: BackgroundProcessState::Available(vec![]),
            pending_permission: None,
        };
        let out = format_state_json(&WorkerLivenessState::Alive, &ev);
        // Should be parseable as JSON.
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(parsed["state"], "alive");
        assert_eq!(parsed["pid"], 4242);
        assert_eq!(parsed["session_id"], "ses\"id");
        assert_eq!(parsed["transcript_mtime_age_secs"], serde_json::Value::Null);
    }

    /// cas-7e85 AC4: this is the SAME signal `classify_from_evidence` (the
    /// core of `cas factory is-wedged`) consults — a stale-by-mtime but
    /// in-flight transcript must classify Alive, not Starved, matching the
    /// director's suppression above one-for-one.
    #[test]
    fn classify_from_evidence_in_flight_call_overrides_stale_mtime() {
        let got = classify_from_evidence(
            true,
            Some(Duration::from_secs(10 * 60)), // long past every window
            false,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            true, // in-flight tool call
        );
        assert_eq!(
            got,
            WorkerLivenessState::Alive,
            "an in-flight tool call must classify Alive regardless of mtime age"
        );
    }

    /// cas-058e: a backgrounded command is a live activity signal even after
    /// the transcript records that no tool call is currently in flight.
    #[test]
    fn classify_background_process_overrides_stale_mtime() {
        let got = classify_from_evidence_with_background(
            true,
            Some(Duration::from_secs(10 * 60)),
            false,
            None,
            false,
            TRANSCRIPT_FRESH_WINDOW,
            false,
            true,
        );
        assert_eq!(got, WorkerLivenessState::Alive);
    }

    #[test]
    fn format_state_human_names_background_processes_and_unavailable_state() {
        let active = WorkerEvidence {
            pid: Some(42),
            pid_alive: true,
            transcript_path: None,
            transcript_mtime_age_secs: Some(600),
            crash_signature_match: false,
            worktree_edit_age_secs: None,
            session_id: "s".to_string(),
            in_flight_tool_call: false,
            background_processes: BackgroundProcessState::Available(vec![BackgroundProcess {
                command: "cargo".to_string(),
                age_secs: 1_832,
            }]),
            pending_permission: None,
        };
        assert!(
            format_state_human(&WorkerLivenessState::Alive, &active)
                .contains("background processes: cargo (1832s)")
        );
        let unavailable = WorkerEvidence {
            background_processes: BackgroundProcessState::Unavailable,
            ..active
        };
        assert!(
            format_state_human(&WorkerLivenessState::Unverified, &unavailable)
                .contains("background-process state unavailable")
        );
    }

    #[test]
    fn format_state_json_handles_backslash_and_control_chars() {
        // cas-4513 adversarial P2: the old hand-rolled escaper only
        // handled `"`; a path with `\` or a session_id with `\n` produced
        // malformed JSON. serde_json handles all of these.
        let ev = WorkerEvidence {
            pid: Some(4242),
            pid_alive: true,
            transcript_path: Some(PathBuf::from("/p/back\\slash\"quote.jsonl")),
            transcript_mtime_age_secs: None,
            crash_signature_match: false,
            worktree_edit_age_secs: None,
            // Newline + backslash inside session_id — worst-case.
            session_id: "ses\nfoo\\bar".to_string(),
            in_flight_tool_call: false,
            background_processes: BackgroundProcessState::Available(vec![]),
            pending_permission: None,
        };
        let out = format_state_json(&WorkerLivenessState::Alive, &ev);
        // Parse round-trip. If escaping is wrong, this panics with a clear
        // error — catching any regression back to the hand-rolled path.
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
        assert_eq!(parsed["session_id"], "ses\nfoo\\bar");
        assert_eq!(parsed["transcript_path"], "/p/back\\slash\"quote.jsonl");
    }

    /// End-to-end cas-c655 happy path through classify_worker: codex cli,
    /// unresolved transcript, process busy → Alive (not Starved).
    #[test]
    fn classify_worker_codex_busy_without_transcript_is_alive() {
        let pid_probe = |_: u32| true;
        let worktree_probe = |_: &Path| None::<Duration>;
        let (state, ev) = classify_worker(
            Some(222000),
            None,
            None,
            "codex-worker-android-2f828ac6-deadbeef",
            cas_mux::SupervisorCli::Codex,
            pid_probe,
            worktree_probe,
            |_: u32| true, // process busy
        );
        assert_eq!(
            state,
            WorkerLivenessState::Alive,
            "busy codex with unresolved transcript must not be Starved: {ev:?}"
        );
        assert_eq!(ev.pid, Some(222000));
        assert!(ev.transcript_path.is_none());
    }

    /// End-to-end cas-c655: recent worktree activity rescues missing transcript.
    #[test]
    fn classify_worker_codex_recent_worktree_without_transcript_is_alive() {
        let pid_probe = |_: u32| true;
        let worktree_probe = |_: &Path| Some(Duration::from_secs(10));
        let (state, _) = classify_worker(
            Some(222000),
            None,
            Some(Path::new("/tmp/clone")),
            "codex-worker-android-2f828ac6-deadbeef",
            cas_mux::SupervisorCli::Codex,
            pid_probe,
            worktree_probe,
            |_: u32| false,
        );
        assert_eq!(state, WorkerLivenessState::Alive);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn is_zombie_state_parses_z_state_from_stat_line() {
        // Pure-function coverage independent of a real /proc round-trip.
        // Synthetic stat line: "pid (comm) state ppid ...".
        assert!(is_zombie_state("1234 (sh) Z 1 1234 1234 0 -1 ..."));
        assert!(!is_zombie_state("1234 (sh) R 1 1234 1234 0 -1 ..."));
        assert!(!is_zombie_state("1234 (sh) S 1 1234 1234 0 -1 ..."));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn is_zombie_state_handles_comm_with_parens_and_spaces() {
        // comm can itself contain spaces/parens — must split on the LAST
        // `)`, same caveat as daemon::parse_starttime_from_stat.
        assert!(is_zombie_state(
            "1234 (my (weird) proc) Z 1 1234 1234 0 -1 ..."
        ));
    }

    #[test]
    fn missing_process_identity_never_proves_dead_on_macos() {
        let state = unverified_death_without_identity(WorkerLivenessState::Dead, None, false, None);
        #[cfg(target_os = "linux")]
        assert_eq!(state, WorkerLivenessState::Dead);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(state, WorkerLivenessState::Unverified);
        assert_eq!(
            unverified_death_without_identity(WorkerLivenessState::Alive, None, false, None),
            WorkerLivenessState::Alive
        );
        assert_eq!(
            unverified_death_without_identity(WorkerLivenessState::Dead, Some(42), false, None),
            WorkerLivenessState::Dead,
            "ESRCH on a tracked PID proves it exited"
        );
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            unverified_death_without_identity(WorkerLivenessState::Dead, Some(42), true, None),
            WorkerLivenessState::Unverified,
            "an existing tracked PID with no identity proof is unknown"
        );
    }
}
