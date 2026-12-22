//! Bounded reads of a worker's transcript tail, and what its child processes did.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use cas_runtime::process_liveness::{
    pid_matches_fingerprint, process_commandline, read_pid_starttime,
};
use cas_runtime::worker_process::{process_parent, worker_child_samples};
use chrono::{DateTime, Utc};
use serde_json::Value;

pub const TAIL_BYTES: u64 = 256 * 1024;

/// Visits each JSON record in the bounded tail ([`read_jsonl_tail`]). The line
/// the window cut and an unterminated last line (still being written) are
/// skipped; malformed JSON is ignored. Invalid UTF-8 is decoded lossily, so a
/// record containing it is visited with U+FFFD in place of the bad bytes. A
/// concurrent append is seen on the next poll.
pub fn tail_records(path: &Path, mut visit: impl FnMut(&Value)) {
    let Some((_, tail)) = read_jsonl_tail(path, TAIL_BYTES) else {
        return;
    };
    // A last line without its newline is still being written.
    for line in tail.split_inclusive('\n').filter(|line| line.ends_with('\n')) {
        if let Ok(value) = serde_json::from_str(line) {
            visit(&value);
        }
    }
}

/// The last `window` bytes of an append-only JSONL transcript, as text, with
/// the byte offset they start at (cas-b76b). Never more than the window, even
/// while the file grows. A window that starts inside a line drops that cut
/// line; one that starts exactly on a line boundary keeps its first line. The
/// seek point may split a UTF-8 character, so the bytes are decoded lossily.
pub fn read_jsonl_tail(path: &Path, window: u64) -> Option<(u64, String)> {
    let mut file = std::fs::File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(window);
    let from = start.saturating_sub(1);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(window + (start - from)).read_to_end(&mut bytes).ok()?;
    if start > 0 {
        let cut = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |newline| newline + 1);
        bytes.drain(..cut);
    }
    Some((start, String::from_utf8_lossy(&bytes).into_owned()))
}

/// A standalone rollout `error` ends the turn only as budget exhaustion or a
/// fatal provider refusal; any other error is one the turn can recover from.
pub fn codex_error_is_terminal(value: &Value) -> bool {
    use crate::factory_auth_health::{CodexRecordVerdict, codex_record_verdict};
    codex_budget_terminal(value) || matches!(codex_record_verdict(value), CodexRecordVerdict::Fatal(_))
}

pub const BUDGET_NEEDLES: [&str; 3] = [
    "rolloutbudgetexceeded",
    "rollout_budget_exceeded",
    "rollout token budget",
];

pub fn codex_budget_terminal(value: &Value) -> bool {
    let payload = &value["payload"];
    let reason = payload["reason"].as_str().unwrap_or_default();
    if reason == "budget_limited" || reason == "budget" {
        return true;
    }
    // Codex also exposes rolloutBudgetExceeded through its error information;
    // tolerate both the structured and human-readable terminal forms.
    ["error", "message", "codex_error_info"]
        .into_iter()
        .any(|field| {
            let body = payload[field].to_string().to_ascii_lowercase();
            BUDGET_NEEDLES.iter().any(|needle| body.contains(needle))
        })
}

/// Last measured advancement from a still-owned child incarnation. Two
/// readers share the timestamp, so a status read cannot consume a watchdog's
/// delta. A cold sample, changed session/PID, exited child or service heartbeat
/// supplies no progress. No transcript or arbitrary checkout mtime is trusted.
pub fn child_progress(agent: &cas_types::Agent, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let registered = agent.pid?;
    let expected = agent.pid_starttime?;
    if !pid_matches_fingerprint(registered, expected) { return None; }
    if agent.machine_id.as_ref().is_some_and(|machine| machine != &cas_types::Agent::get_or_generate_machine_id()) {
        return None;
    }
    let root = if let Some(parent) = agent.ppid {
        if !descends_from_harness(registered, parent) { return None; }
        parent
    } else { registered };
    if !process_commandline(root).is_some_and(|raw| is_harness_command(&raw)) { return None; }
    let start = read_pid_starttime(root)?;
    let current = worker_child_samples(root)?;
    if !pid_matches_fingerprint(registered, expected)
        || read_pid_starttime(root) != Some(start) { return None; }
    #[derive(Clone)]
    struct Sample { start: u64, cpu: u64, written: u64, advanced: Option<DateTime<Utc>> }
    type Samples = std::collections::HashMap<u32, Sample>;
    static SAMPLES: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Samples>>> =
        std::sync::LazyLock::new(Default::default);
    let key = format!("{}:{:?}:{}:{root}:{start}", agent.id, agent.factory_session, agent.registered_at);
    let mut all = SAMPLES.lock().ok()?;
    if all.len() > 128 { all.clear(); }
    let samples = all.entry(key).or_default();
    let mut next = Samples::new();
    for (pid, start, cpu, written) in current {
        let prior = samples.get(&pid).filter(|old| old.start == start);
        let advanced = prior.and_then(|old| {
            if cpu > old.cpu || written > old.written { Some(now) } else { old.advanced }
        });
        next.insert(pid, Sample { start, cpu, written, advanced });
    }
    *samples = next;
    samples.values().filter_map(|sample| sample.advanced).filter(|at| *at <= now).max()
}

/// The registered PID is the MCP child. `cas serve` runs a frontend that owns
/// a `--backend` grandchild, so the harness the row names as `ppid` can sit two
/// hops above the registered PID (cas-8ea3). Only `cas serve` hops may sit
/// between them, so an unrelated process is never mistaken for the owner.
fn descends_from_harness(registered: u32, harness: u32) -> bool {
    let mut at = registered;
    for _ in 0..3 {
        let Some(up) = process_parent(at) else { return false };
        if up == harness { return true; }
        if !process_commandline(up).is_some_and(|raw| crate::agent_id::is_cas_serve(&raw)) { return false; }
        at = up;
    }
    false
}

pub fn is_harness_command(raw: &[u8]) -> bool {
    let command = String::from_utf8_lossy(raw);
    command.split('\0').take(2).any(|arg| {
        let name = Path::new(arg)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        // codex-code-mode-host inherits the worker identity but is a tool
        // sidecar, so accepting arbitrary codex-* names recreates false life.
        matches!(name, "codex" | "claude" | "grok" | "opencode" | "agy")
    })
}

#[cfg(test)]
mod tests;
