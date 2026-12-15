//! Transcript freshness, crash signatures, and outstanding tool calls.

use anyhow::Result;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// Window in which a Claude transcript mtime counts as "recent" — used to
/// distinguish a worker that is still writing tool results (alive or
/// wedged) from one whose transcript has gone cold (starved or dead).
///
/// cas-7e85: widened from the original 60s to 3 minutes. The original
/// 60s value (30s heartbeat threshold + ~45s upper end of a single `cargo
/// test` run on a saturated host, cas-0bf4) undercounted this repo's real
/// full-gate duration badly — `cargo test --workspace --no-fail-fast` here
/// routinely runs multiple minutes, and workers correctly backgrounding it
/// with a `sleep N; check` loop (the low-token pattern supervisors ask for)
/// go quiet on the transcript for the whole wait. That produced four
/// confirmed false WorkerStalled alerts in one session (BUG report
/// 2026-07-27), each recommending `cas factory kill` against a live,
/// correctly-behaving worker. `has_in_flight_tool_call` (below) is the
/// primary fix for the long-single-call case (it works regardless of
/// window size), but this widened value is a real, evidence-based
/// complementary margin for the general "checkpoint cadence exceeds a
/// tight window" case — not just a nicety. Still deliberately shorter than
/// [`CODEX_TRANSCRIPT_FRESH_WINDOW`]; see
/// `classify_codex_window_keeps_3min_transcript_fresh` for the pinned
/// ordering.
///
/// Grok is intentionally NOT touched by this widening — see
/// [`GROK_TRANSCRIPT_FRESH_WINDOW`].
pub(crate) const TRANSCRIPT_FRESH_WINDOW: Duration = Duration::from_secs(3 * 60);

/// Grok's freshness window, held at the original 60s (cas-7e85: Grok is out
/// of scope for this task — no repro evidence involved a Grok worker, and
/// its `signals.json` corroborating signal (see [`grok_activity_age`]) is
/// already a finer-grained, more-precise-than-mtime activity signal than
/// what Claude/Codex have, so it doesn't share the same risk profile that
/// motivated widening [`TRANSCRIPT_FRESH_WINDOW`]). Deliberately a
/// SEPARATE constant from `TRANSCRIPT_FRESH_WINDOW` rather than a shared
/// one, precisely so a future widening of Claude's window can't silently
/// drag Grok's along with it again.
pub(crate) const GROK_TRANSCRIPT_FRESH_WINDOW: Duration = Duration::from_secs(60);

/// Codex workers routinely sit mid-inference for several minutes without a
/// Cassy tool call (and sometimes without a rollout append). A 60 s transcript
/// window false-flags them Starved; prefer a longer harness-specific window
/// (cas-c655 / 2026-07-21 bug report). Worktree + CPU activity still override
/// Starved even inside this window when the transcript is missing entirely.
pub(crate) const CODEX_TRANSCRIPT_FRESH_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Number of trailing JSONL lines inspected for the crash-screen signature.
///
/// Bumped to 200 from the original 20 after adversarial review (cas-4513)
/// flagged the tail-window gap: the Bun event loop can continue writing
/// transcript entries after an Ink crash renders on the PTY, and a single
/// long assistant reply can evict a 20-line crash block out of the
/// detection window. 200 lines comfortably covers roughly the last
/// half-dozen tool-call cycles on a typical transcript while still
/// bounding memory.
pub(crate) const CRASH_SIGNATURE_TAIL_LINES: usize = 200;

/// React-Ink + Bun bundle signature bytes that leak into stdout when the CLI
/// throws an unhandled rejection. A match on any of these inside the
/// transcript's last [`CRASH_SIGNATURE_TAIL_LINES`] lines is sufficient —
/// each one independently identifies the crash-screen (cas-4513 discovery
/// note 2026-04-23 15:11 UTC captured all three in one pane).
///
/// Ordered most-specific-first: the literal Ink guard-text is a near-zero
/// false-positive signal and lives at the front. The bundler-path signals
/// (`/$bunfs/root`, `createInstance (/`) could, hypothetically, appear in
/// legitimate diagnostic output — hitting them alone is still a strong
/// enough signal to classify Wedged, but if the cheaper string match up
/// front catches the common case that's a clear win.
const CRASH_SIGNATURE_NEEDLES: &[&str] = &[
    // Literal React-Ink runtime invariant — when this renders, the UI is
    // guaranteed wedged (upstream: anthropics/claude-code#52337).
    "<Box> can't be nested inside <Text>",
    // React-Ink element construction leaking through the error handler.
    "createElement(\"ink-",
    "ink-box",
    // Bun single-file-bundle prefix — only appears in stack frames dumped
    // by the error handler, never in normal transcripts.
    "/$bunfs/root",
    "createInstance (/",
];

/// Harness-specific transcript freshness window. Codex gets the longest
/// grace period (cas-c655); Claude was widened to 3 minutes (cas-7e85);
/// Grok stays at the original 60s (cas-7e85: deliberately out of scope,
/// see [`GROK_TRANSCRIPT_FRESH_WINDOW`]).
pub(crate) fn activity_fresh_window(cli: cas_mux::SupervisorCli) -> Duration {
    match cli {
        cas_mux::SupervisorCli::Codex => CODEX_TRANSCRIPT_FRESH_WINDOW,
        // agy appends a step per finished model response or tool call, as
        // Claude does.
        cas_mux::SupervisorCli::Claude | cas_mux::SupervisorCli::Agy => TRANSCRIPT_FRESH_WINDOW,
        cas_mux::SupervisorCli::Grok => GROK_TRANSCRIPT_FRESH_WINDOW,
        // cas-7296 owns OpenCode liveness; zero never invents freshness.
        cas_mux::SupervisorCli::OpenCode => Duration::ZERO,
    }
}

/// Measure transcript mtime-age. `None` means the file doesn't exist or the
/// mtime could not be read — treated as "not fresh" by the classifier.
pub(crate) fn transcript_mtime_age(path: &Path) -> Option<Duration> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    SystemTime::now().duration_since(mtime).ok()
}

/// Collect the last `n` lines from `reader` via a bounded ring buffer.
/// Takes `Read` so tests drive it with `Cursor<Vec<u8>>`. A 0-line request
/// is a hard short-circuit — otherwise `VecDeque::with_capacity(0)` would
/// grow unboundedly as every iteration hits `ring.len() == 0` (a no-op
/// `pop_front` on empty, then `push_back`). cas-4513 P2 correctness catch.
pub(crate) fn collect_tail_lines<R: Read>(reader: R, n: usize) -> Vec<String> {
    if n == 0 {
        return Vec::new();
    }
    let bufread = BufReader::new(reader);
    let mut ring: std::collections::VecDeque<String> = std::collections::VecDeque::with_capacity(n);
    for line in bufread.lines().map_while(Result::ok) {
        if ring.len() == n {
            ring.pop_front();
        }
        ring.push_back(line);
    }
    ring.into_iter().collect()
}

/// Grep the last [`CRASH_SIGNATURE_TAIL_LINES`] lines of `reader` for any of
/// [`CRASH_SIGNATURE_NEEDLES`]. Takes `Read` so tests can point at a
/// `std::io::Cursor<Vec<u8>>` without touching the filesystem. Large
/// transcripts (thousands of lines) are fine — we only retain a bounded tail
/// window in memory.
pub(crate) fn has_crash_signature<R: Read>(reader: R, tail_lines: usize) -> bool {
    let tail = collect_tail_lines(reader, tail_lines);
    tail.iter().any(|l| {
        CRASH_SIGNATURE_NEEDLES
            .iter()
            .any(|needle| l.contains(*needle))
    })
}

/// Convenience wrapper that opens `path` and runs [`has_crash_signature`].
/// Missing or unreadable files read as "no signature" — the classifier then
/// treats the absence as Alive/Starved based on pid + mtime alone.
pub(crate) fn transcript_has_crash_signature(path: &Path, tail_lines: usize) -> bool {
    cas_store::lane_guard::note_blocking_call(cas_store::lane_guard::BlockingKind::Transcript, "transcript crash signature");
    match std::fs::File::open(path) {
        Ok(f) => has_crash_signature(f, tail_lines),
        Err(_) => false,
    }
}

/// Number of trailing JSONL lines inspected for an in-flight (unresolved)
/// tool call (cas-7e85). Mirrors [`CRASH_SIGNATURE_TAIL_LINES`]'s reasoning:
/// a single long assistant reply, or a burst of parallel tool calls, can
/// push the still-open call out of a smaller window.
pub(crate) const IN_FLIGHT_TAIL_LINES: usize = 200;

/// True when the trailing window of `reader`'s JSONL transcript contains a
/// tool/function call that has been requested but not yet completed — a
/// `tool_use`/`function_call`-shaped entry with no matching
/// `tool_result`/`function_call_output` later in the window.
///
/// cas-7e85: this is the decisive signal the WorkerStalled false positives
/// (BUG report 2026-07-27, four confirmed specimens) were missing. A worker
/// executing a long-running tool call — e.g. `Bash: sleep 280` while a
/// backgrounded `cargo test --no-fail-fast` gate runs — produces NO
/// transcript writes for the call's whole duration. Mtime-based freshness
/// can never distinguish that from a genuinely wedged worker, no matter how
/// the freshness window is tuned (widening the window only pushes the false
/// positive further out, it never eliminates it — see the widened
/// [`TRANSCRIPT_FRESH_WINDOW`] below, which is a complementary defense, not
/// a substitute for this check). But the transcript already recorded the
/// call's *start* before it went quiet; checking for that unresolved entry
/// is a structural signal, not a timing one, so it works regardless of how
/// long the call runs.
///
/// Deliberately broader than the ticket's literal "the LAST entry is an
/// unmatched tool_use": this scans the whole tail window and tracks ALL
/// pending call ids, not just whichever block happens to be the final JSON
/// line. A turn can end with plain assistant text after issuing a tool
/// call, or issue several parallel calls where only some have resolved —
/// either way, "a call this worker is waiting on has not come back yet" is
/// the property that actually matters, and the last-line-only reading would
/// miss both cases.
///
/// Harness-aware — see the harness-specific parsers below for schema
/// detail and confidence level:
/// - **Claude**: real, well-understood schema (Anthropic Messages API
///   shape); this is the harness all four reported false positives came
///   from, so it's implemented with confidence.
/// - **Codex**: best-effort. Inferred from the Responses-API-style
///   `response_item`/`payload.type` shape already used elsewhere in this
///   codebase for `session_meta` (`factory_ops.rs::resolve_codex_transcript`)
///   — no local fixture exists for the tool-call entries specifically
///   (grepped the repo for `function_call`/`local_shell_call`/`call_id`
///   before writing this: zero hits). Fails safe: an unrecognized entry
///   shape never reports "in flight" — it just falls through to the
///   pre-existing mtime-based classification unchanged. Confirm against a
///   real Codex rollout before trusting this path the way the Claude path
///   is trusted.
/// - **Grok**: out of scope for this pass (no repro evidence involved a
///   Grok worker, and its directory-per-session + `signals.json` layout is
///   the one wedged.rs's own comments actually flag as structurally
///   different — see the module doc). Always returns `false`, deferring
///   entirely to the existing `signals.json`/mtime-based freshness check.
/// - **agy**: counted from recorded transcripts ([`agy_has_pending_tool_call`]).
pub(crate) fn has_in_flight_tool_call<R: Read>(
    reader: R,
    cli: cas_mux::SupervisorCli,
    tail_lines: usize,
) -> bool {
    let lines = collect_tail_lines(reader, tail_lines);
    match cli {
        cas_mux::SupervisorCli::Grok => false,
        cas_mux::SupervisorCli::Claude => claude_has_pending_tool_call(&lines),
        cas_mux::SupervisorCli::Codex => codex_has_pending_tool_call(&lines),
        cas_mux::SupervisorCli::Agy => agy_has_pending_tool_call(&lines),
        // cas-7296 owns OpenCode tool-activity evidence.
        cas_mux::SupervisorCli::OpenCode => false,
    }
}

/// agy steps carry no call ids (see
/// [`AgyStep`](crate::tools::service::harness_observation::AgyStep)), so
/// calls are counted: a `PLANNER_RESPONSE` opens as many as it lists and each
/// `GENERIC` result closes one. A turn start or end closes the rest, as Claude's
/// does (cas-7b23): a call left unanswered by a finished turn is abandoned. A
/// background task's launch result closes its call; the task itself is the
/// process scan's evidence.
fn agy_has_pending_tool_call(lines: &[String]) -> bool {
    use crate::tools::service::harness_observation::{AgyStep, agy_step};
    let mut open = 0usize;
    for line in lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match agy_step(&value) {
            AgyStep::TurnStart | AgyStep::TurnEnd => open = 0,
            AgyStep::ToolCalls(calls) => open = calls,
            AgyStep::ToolResult => open = open.saturating_sub(1),
            AgyStep::Other => {}
        }
    }
    open > 0
}

/// Claude Code transcript entries are `{"type":"assistant"|"user"|..,
/// "message":{"role":..,"content":[...]}}`; tool blocks live inside
/// `content` as `{"type":"tool_use","id":"toolu_..","..}` (assistant turn)
/// and `{"type":"tool_result","tool_use_id":"toolu_..","..}` (the following
/// user/tool turn). Track every `tool_use` id seen, drop it when its
/// `tool_result` shows up; anything left pending after the whole window is
/// an outstanding call. Malformed/non-JSON lines (partial writes, etc.) and
/// lines with no `message.content` array are silently skipped — they carry
/// no tool-call evidence either way.
///
/// cas-3866: only the conversation's own records count: a `tool_use` from an
/// `assistant` record, a `tool_result` from a `user` record. Claude Code also
/// writes `api-request-blob` records that replay an assistant message's
/// content, `tool_use` blocks included, after that call's `tool_result`.
/// Counting the replay reopened every finished call, so an idle supervisor's
/// unchanging tail read "tool call in flight" and the wake gate declined its
/// reminders and relays for 12.6 h.
///
/// cas-7b23 (GH #2295): a turn end (the same predicate the director's liveness
/// uses) closes every call opened before it. A call left unanswered when the
/// turn ended is abandoned, not running, so it cannot hold a message to an
/// idle worker. Only a call opened after the last turn end is in flight.
fn claude_has_pending_tool_call(lines: &[String]) -> bool {
    let mut pending: std::collections::HashSet<String> = std::collections::HashSet::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if crate::tools::service::harness_observation::claude_is_turn_end(&value) {
            pending.clear();
            continue;
        }
        let record = value.get("type").and_then(|t| t.as_str());
        let Some(content) = value.pointer("/message/content").and_then(|c| c.as_array()) else {
            continue;
        };
        for block in content {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("tool_use") if record == Some("assistant") => {
                    if let Some(id) = block.get("id").and_then(|v| v.as_str()) {
                        pending.insert(id.to_string());
                    }
                }
                Some("tool_result") if record == Some("user") => {
                    if let Some(id) = block.get("tool_use_id").and_then(|v| v.as_str()) {
                        pending.remove(id);
                    }
                }
                _ => {}
            }
        }
    }
    !pending.is_empty()
}

/// Codex rollout entries relevant here are `{"type":"response_item",
/// "payload":{"type":"function_call"|"local_shell_call"|
/// "function_call_output"|"local_shell_call_output","call_id":"..",..}}`.
/// Same pending-id tracking as the Claude parser. See
/// [`has_in_flight_tool_call`]'s doc for the confidence caveat on this
/// schema — unrecognized shapes are silently skipped, never treated as
/// evidence of an in-flight call.
fn codex_has_pending_tool_call(lines: &[String]) -> bool {
    let mut pending: std::collections::HashSet<String> = std::collections::HashSet::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(|t| t.as_str()) != Some("response_item") {
            continue;
        }
        let Some(payload) = value.get("payload") else {
            continue;
        };
        let payload_type = payload.get("type").and_then(|t| t.as_str());
        let Some(call_id) = payload.get("call_id").and_then(|v| v.as_str()) else {
            continue;
        };
        // cas-9bf6: code-mode calls (`functions.exec` running orchestrated
        // exec_command calls) are `custom_tool_call` records; a long one is
        // as in-flight as a plain function call.
        match payload_type {
            Some("function_call" | "local_shell_call" | "custom_tool_call") => {
                pending.insert(call_id.to_string());
            }
            Some("function_call_output" | "local_shell_call_output" | "custom_tool_call_output") => {
                pending.remove(call_id);
            }
            _ => {}
        }
    }
    !pending.is_empty()
}

/// Convenience wrapper that opens `path` and runs [`has_in_flight_tool_call`].
/// Missing or unreadable files read as "no in-flight call" — fail safe,
/// falling through to mtime-based classification instead of masking a
/// genuine stall on a read error.
pub(crate) fn transcript_has_in_flight_tool_call(path: &Path, cli: cas_mux::SupervisorCli) -> bool {
    cas_store::lane_guard::note_blocking_call(cas_store::lane_guard::BlockingKind::Transcript, "transcript in-flight tool call");
    match std::fs::File::open(path) {
        Ok(f) => has_in_flight_tool_call(f, cli, IN_FLIGHT_TAIL_LINES),
        Err(_) => false,
    }
}

/// Age of the freshest available Grok activity signal for a resolved
/// transcript path (which points at `updates.jsonl`, the authoritative ACP
/// log — see `factory_ops::resolve_grok_transcript`). Prefers the sibling
/// `signals.json` file (rewritten on every turn/token-count change — a
/// finer-grained activity signal than JSONL mtime, cas-058f AC) when it
/// exists and is readable, falling back to `updates.jsonl`'s own mtime
/// otherwise. Both files live in the same `<session-uuid>` directory, so
/// `signals.json` is always a sibling of the resolved transcript path.
fn grok_activity_age(updates_jsonl_path: &Path) -> Option<Duration> {
    let signals_path = updates_jsonl_path.with_file_name("signals.json");
    let signals_age = transcript_mtime_age(&signals_path);
    let updates_age = transcript_mtime_age(updates_jsonl_path);
    // cas-921f P2: take the FRESHEST (minimum age) of the two, not a strict
    // "prefer signals.json, only fall back when it's absent" preference.
    // Grok appends to updates.jsonl continuously mid-turn but may only
    // rewrite signals.json at turn boundaries — an actively-working worker
    // can have a fresh updates.jsonl and a stale signals.json at the same
    // instant. Strictly preferring signals.json would return the STALE age
    // in that case and misclassify the worker Starved — exactly the
    // mid-think false-flag this whole harness-aware path exists to prevent.
    match (signals_age, updates_age) {
        (Some(s), Some(u)) => Some(s.min(u)),
        (Some(s), None) => Some(s),
        (None, Some(u)) => Some(u),
        (None, None) => None,
    }
}

/// Harness-aware transcript freshness: Grok prefers `signals.json` (see
/// [`grok_activity_age`]); Claude and Codex use the transcript/rollout's
/// own mtime (Codex rollouts resolved via `factory_ops::resolve_codex_transcript`,
/// cas-c655).
///
/// `pub(crate)` (cas-c2c2): reused by
/// `factory_ops::last_worker_activity_secs_with_transcript` so the
/// `worker_status` "last activity" display folds in the SAME per-harness
/// transcript-freshness primitive `is-wedged`/the director's stall gate
/// already trust, instead of a second ad-hoc mtime read that would drift
/// out of sync with Grok's `signals.json` preference.
pub(crate) fn effective_transcript_age(
    path: &Path,
    cli: cas_mux::SupervisorCli,
) -> Option<Duration> {
    match cli {
        cas_mux::SupervisorCli::Grok => grok_activity_age(path),
        cas_mux::SupervisorCli::Claude
        | cas_mux::SupervisorCli::Codex
        | cas_mux::SupervisorCli::Agy => transcript_mtime_age(path),
        // cas-7296 owns OpenCode session activity; shared DB mtime is invalid.
        cas_mux::SupervisorCli::OpenCode => None,
    }
}

/// Harness-aware crash-signature detection. [`CRASH_SIGNATURE_NEEDLES`] are
/// Claude/Bun/React-Ink-specific — cas-058f audited whether they apply to
/// Grok's UI stack and found no evidence they would (Grok isn't a Bun/Ink
/// CLI), and no Grok-specific crash signature is known yet. Codex is also
/// not a Bun/Ink CLI (cas-c655) — skip the check for both. `Wedged` simply
/// isn't a classification those harnesses support today; a stalled/crashed
/// worker still correctly falls into `Starved`/`Dead`/`Unverified` via the
/// other signals.
pub(crate) fn effective_crash_signature(path: &Path, cli: cas_mux::SupervisorCli) -> bool {
    match cli {
        cas_mux::SupervisorCli::Grok | cas_mux::SupervisorCli::Codex => false,
        // cas-7296 owns OpenCode crash evidence.
        cas_mux::SupervisorCli::OpenCode | cas_mux::SupervisorCli::Agy => false,
        cas_mux::SupervisorCli::Claude => {
            transcript_has_crash_signature(path, CRASH_SIGNATURE_TAIL_LINES)
        }
    }
}

pub(crate) fn read_last_lines(path: &Path, tail: usize) -> Result<Vec<String>> {
    cas_store::lane_guard::note_blocking_call(cas_store::lane_guard::BlockingKind::Transcript, "transcript tail");
    let f = std::fs::File::open(path)?;
    // cas-4513 correctness P2: delegates to the shared helper which
    // guards `tail == 0` against the unbounded-growth bug (empty ring
    // buffer + push_back would retain the entire file).
    Ok(collect_tail_lines(f, tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn activity_fresh_window_is_longer_for_codex() {
        assert_eq!(
            activity_fresh_window(cas_mux::SupervisorCli::Codex),
            CODEX_TRANSCRIPT_FRESH_WINDOW
        );
        assert_eq!(
            activity_fresh_window(cas_mux::SupervisorCli::Claude),
            TRANSCRIPT_FRESH_WINDOW
        );
        assert_eq!(
            activity_fresh_window(cas_mux::SupervisorCli::Grok),
            GROK_TRANSCRIPT_FRESH_WINDOW
        );
    }

    /// cas-7e85: Grok's window must stay at the original 60s, independent
    /// of any future widening of Claude's `TRANSCRIPT_FRESH_WINDOW` — the
    /// two are deliberately separate constants specifically to prevent this
    /// class of accidental coupling.
    #[test]
    // pin: Grok retains its independent sixty-second transcript freshness window when Claude thresholds change.
    fn grok_window_unaffected_by_claude_widening() {
        assert_eq!(GROK_TRANSCRIPT_FRESH_WINDOW, Duration::from_secs(60));
        assert_ne!(GROK_TRANSCRIPT_FRESH_WINDOW, TRANSCRIPT_FRESH_WINDOW);
    }

    // -------------------------------------------------------------------
    // cas-058f (EPIC cas-8888 Phase 4): Grok-aware liveness signals.
    // -------------------------------------------------------------------

    #[test]
    fn grok_activity_age_prefers_fresher_signals_json_when_updates_is_staler() {
        let tmp = tempfile::tempdir().unwrap();
        let updates = tmp.path().join("updates.jsonl");
        let signals = tmp.path().join("signals.json");
        // updates.jsonl written first (stale-ish), signals.json touched
        // just now — the fresher signals.json age must win.
        std::fs::write(&updates, b"{}").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&signals, b"{\"turn\":3}").unwrap();

        let age = grok_activity_age(&updates).expect("signals.json should be found");
        assert!(
            age < Duration::from_millis(40),
            "expected the fresher signals.json mtime to win, got {age:?}"
        );
    }

    /// cas-921f P2: the inverse ordering. Grok appends to `updates.jsonl`
    /// continuously mid-turn but may only rewrite `signals.json` at turn
    /// boundaries — an actively-working worker can have a FRESH
    /// updates.jsonl and a STALE signals.json at the same instant. A strict
    /// "prefer signals.json, fall back only if absent" rule would return the
    /// stale age here and misclassify the worker Starved; taking the min of
    /// the two must return the fresher updates.jsonl age instead.
    #[test]
    fn grok_activity_age_prefers_fresher_updates_jsonl_when_signals_is_staler() {
        let tmp = tempfile::tempdir().unwrap();
        let updates = tmp.path().join("updates.jsonl");
        let signals = tmp.path().join("signals.json");
        // signals.json written first (stale-ish), updates.jsonl touched
        // just now — the fresher updates.jsonl age must win.
        std::fs::write(&signals, b"{\"turn\":3}").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(&updates, b"{}").unwrap();

        let age = grok_activity_age(&updates).expect("updates.jsonl should be found");
        assert!(
            age < Duration::from_millis(40),
            "expected the fresher updates.jsonl mtime to win over a staler \
             signals.json, got {age:?}"
        );
    }

    #[test]
    fn grok_activity_age_falls_back_to_updates_jsonl_when_signals_json_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let updates = tmp.path().join("updates.jsonl");
        std::fs::write(&updates, b"{}").unwrap();
        // No signals.json written alongside it.
        let age = grok_activity_age(&updates).expect("updates.jsonl mtime should be used");
        assert!(age < Duration::from_secs(5));
    }

    #[test]
    fn effective_transcript_age_grok_uses_grok_activity_age() {
        let tmp = tempfile::tempdir().unwrap();
        let updates = tmp.path().join("updates.jsonl");
        std::fs::write(&updates, b"{}").unwrap();
        assert!(effective_transcript_age(&updates, cas_mux::SupervisorCli::Grok).is_some());
    }

    #[test]
    fn effective_transcript_age_claude_and_codex_use_plain_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("session.jsonl");
        std::fs::write(&path, b"{}").unwrap();
        assert!(effective_transcript_age(&path, cas_mux::SupervisorCli::Claude).is_some());
        assert!(effective_transcript_age(&path, cas_mux::SupervisorCli::Codex).is_some());
    }

    #[test]
    fn effective_crash_signature_skips_for_grok_even_when_claude_needle_present() {
        // cas-058f audit: Claude/Bun/React-Ink crash strings don't apply to
        // Grok's UI stack — must never fire for a Grok worker, even if the
        // literal needle text happens to appear in its transcript content.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("updates.jsonl");
        std::fs::write(&path, b"<Box> can't be nested inside <Text>").unwrap();
        assert!(
            !effective_crash_signature(&path, cas_mux::SupervisorCli::Grok),
            "crash-signature detection must be skipped entirely for Grok"
        );
        assert!(
            effective_crash_signature(&path, cas_mux::SupervisorCli::Claude),
            "the same content must still be detected for Claude (sanity check on the fixture)"
        );
    }

    #[test]
    fn crash_signature_matches_bun_root_path() {
        // Evidence from cas-4513 discovery note: `/$bunfs/root` prefix
        // inside a JS stack frame is the strongest single signal.
        let transcript = r#"{"type":"assistant","text":"..."}
{"type":"tool_use","name":"Bash"}
{"error":"at createInstance (/$bunfs/root/src/entrypoints/cli.js:496:249)"}"#;
        assert!(has_crash_signature(
            Cursor::new(transcript),
            CRASH_SIGNATURE_TAIL_LINES
        ));
    }

    #[test]
    fn crash_signature_matches_literal_ink_guard_text() {
        // Supervisor's cas-4513 nit: the literal Ink invariant text is a
        // stronger signal than bundler paths. If this regresses, the whole
        // crash-screen detection weakens to a path-heuristic only.
        let transcript = "normal\n{\"error\":\"<Box> can't be nested inside <Text>\"}\nmore";
        assert!(has_crash_signature(
            Cursor::new(transcript),
            CRASH_SIGNATURE_TAIL_LINES
        ));
    }

    #[test]
    fn crash_signature_matches_ink_createelement() {
        let transcript = "normal line\nanother line\ncreateElement(\"ink-box\", {ref:V})";
        assert!(has_crash_signature(
            Cursor::new(transcript),
            CRASH_SIGNATURE_TAIL_LINES
        ));
    }

    #[test]
    fn crash_signature_no_match_on_clean_transcript() {
        let transcript = r#"{"type":"user","text":"hi"}
{"type":"assistant","text":"hello"}
{"type":"tool_use","name":"Read"}"#;
        assert!(!has_crash_signature(
            Cursor::new(transcript),
            CRASH_SIGNATURE_TAIL_LINES
        ));
    }

    #[test]
    fn crash_signature_ignores_old_lines_outside_tail_window() {
        // cas-4513 scope note: we only look at the LAST N lines. A crash
        // signature buried earlier in a long transcript should NOT fire
        // — the worker recovered from it.
        let mut lines: Vec<String> = vec!["createElement(\"ink-\")".to_string()];
        for i in 0..50 {
            lines.push(format!("{{\"msg\":\"line {i}\"}}"));
        }
        let body = lines.join("\n");
        assert!(!has_crash_signature(Cursor::new(body), 20));
    }

    #[test]
    fn transcript_mtime_age_reads_recent_write() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fresh.jsonl");
        std::fs::write(&path, b"{}").unwrap();
        let age = transcript_mtime_age(&path).expect("fresh file must have mtime");
        assert!(
            age < Duration::from_secs(5),
            "just-written file should be < 5s old, got {age:?}"
        );
    }

    #[test]
    fn transcript_mtime_age_none_for_missing_file() {
        let missing = Path::new("/tmp/does-not-exist-cas-4513");
        assert!(transcript_mtime_age(missing).is_none());
    }

    #[test]
    fn transcript_has_crash_signature_missing_file_is_false() {
        let missing = Path::new("/tmp/does-not-exist-cas-4513");
        assert!(!transcript_has_crash_signature(missing, 20));
    }

    #[test]
    fn read_last_lines_returns_at_most_tail_count() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("long.jsonl");
        let body: String = (0..100).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, body).unwrap();
        let got = read_last_lines(&path, 5).unwrap();
        assert_eq!(got.len(), 5);
        assert_eq!(got[0], "line 95");
        assert_eq!(got[4], "line 99");
    }

    #[test]
    fn read_last_lines_short_file_returns_all() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("short.jsonl");
        std::fs::write(&path, "a\nb\nc\n").unwrap();
        let got = read_last_lines(&path, 100).unwrap();
        assert_eq!(got, vec!["a", "b", "c"]);
    }

    #[test]
    fn read_last_lines_tail_zero_returns_empty_not_unbounded() {
        // cas-4513 correctness P2: `tail = 0` used to grow the ring
        // buffer unboundedly (VecDeque::with_capacity(0) + len==0 guard
        // fires on every push). The shared helper now short-circuits.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("long.jsonl");
        let body: String = (0..10_000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&path, body).unwrap();
        let got = read_last_lines(&path, 0).unwrap();
        assert!(got.is_empty(), "tail=0 must return empty, not retain file");
    }

    #[test]
    fn has_crash_signature_tail_zero_is_false() {
        // cas-4513 testing P3: explicit coverage for the 0-line guard.
        let transcript = "<Box> can't be nested inside <Text>";
        assert!(!has_crash_signature(Cursor::new(transcript), 0));
    }

    #[test]
    fn collect_tail_lines_returns_bounded_window() {
        let body: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let got = collect_tail_lines(Cursor::new(body), 3);
        assert_eq!(got, vec!["line 47", "line 48", "line 49"]);
    }

    // --- cas-7e85: has_in_flight_tool_call -----------------------------------

    /// Real Claude Code transcript shape: a `sleep 280` Bash call requested
    /// (matches the actual `happy-sparrow-33`/`patient-cobra-45` repro
    /// specimens) with no `tool_result` line following it yet.
    #[test]
    fn claude_in_flight_tool_call_detected_when_unresolved() {
        let transcript = concat!(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Running the gate in the background."},{"type":"tool_use","id":"toolu_01abc","name":"Bash","input":{"command":"sleep 280"}}]}}"#,
            "\n",
        );
        assert!(has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Claude,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Same shape, but the `tool_result` has already come back — no call is
    /// outstanding.
    #[test]
    fn claude_no_in_flight_call_when_tool_result_present() {
        let transcript = concat!(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_01abc","name":"Bash","input":{"command":"sleep 280"}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_01abc","content":"done"}]}}"#,
            "\n",
        );
        assert!(!has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Claude,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// A transcript with no tool calls at all (plain assistant text) must
    /// not be misread as having an outstanding call.
    #[test]
    fn claude_no_in_flight_call_on_plain_text_transcript() {
        let transcript = concat!(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"All done."}]}}"#,
            "\n",
        );
        assert!(!has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Claude,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Malformed / non-JSON lines (partial writes) must not crash the parser
    /// or be misread as evidence either way.
    #[test]
    fn claude_malformed_lines_are_skipped_not_treated_as_in_flight() {
        let transcript = "not json at all\n{\"partial\": tr\n";
        assert!(!has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Claude,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Recorded agy transcripts (headless live runs, agy 1.5.26). Two parallel
    /// calls are in flight until both `GENERIC` results land; a background
    /// task's launch result closes its call, so a finished-turn transcript with a
    /// task still running reports none (the process scan covers the task).
    #[test]
    fn agy_in_flight_tool_call_follows_the_recorded_calls() {
        let parallel =
            include_str!("../../../../../../cas-cli/tests/fixtures/worker-liveness/agy-parallel-calls.jsonl");
        let background =
            include_str!("../../../../../../cas-cli/tests/fixtures/worker-liveness/agy-background-task.jsonl");
        let in_flight = |text: &str, lines: usize| {
            let prefix: String = text
                .lines()
                .take(lines)
                .map(|line| format!("{line}\n"))
                .collect();
            has_in_flight_tool_call(
                Cursor::new(prefix),
                cas_mux::SupervisorCli::Agy,
                IN_FLIGHT_TAIL_LINES,
            )
        };
        // user prompt; both calls listed; one result back; both back; turn end.
        assert_eq!(
            [1, 2, 3, 4, 5].map(|lines| in_flight(parallel, lines)),
            [false, true, true, false, false]
        );
        // launch results of two background tasks, then the turn ended with them running.
        assert_eq!(
            [2, 3, 4, 5, 6].map(|lines| in_flight(background, lines)),
            [true, false, true, false, false]
        );
    }

    /// Codex rollout shape (best-effort schema, see `has_in_flight_tool_call`
    /// doc): a `function_call` with no matching `function_call_output`.
    #[test]
    fn codex_in_flight_tool_call_detected_when_unresolved() {
        let transcript = concat!(
            r#"{"type":"session_meta","payload":{"cwd":"/tmp"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call","call_id":"call_01","name":"shell","arguments":"{\"command\":\"sleep 280\"}"}}"#,
            "\n",
        );
        assert!(has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Codex,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// cas-9bf6: a code-mode `functions.exec` call is a `custom_tool_call`
    /// record (the shape of the Codex workers' rollouts on 2026-10-15). An
    /// unresolved one is in flight; its `custom_tool_call_output` resolves it.
    #[test]
    fn codex_custom_tool_call_in_flight_until_its_output_cas_9bf6() {
        let open = concat!(
            r#"{"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call_x9","name":"exec","input":"..."}}"#,
            "\n",
        );
        assert!(has_in_flight_tool_call(
            Cursor::new(open),
            cas_mux::SupervisorCli::Codex,
            IN_FLIGHT_TAIL_LINES,
        ));
        let resolved = concat!(
            r#"{"type":"response_item","payload":{"type":"custom_tool_call","call_id":"call_x9","name":"exec","input":"..."}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_x9","output":"ok"}}"#,
            "\n",
        );
        assert!(!has_in_flight_tool_call(
            Cursor::new(resolved),
            cas_mux::SupervisorCli::Codex,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Codex: the matching `function_call_output` resolves the call.
    #[test]
    fn codex_no_in_flight_call_when_output_present() {
        let transcript = concat!(
            r#"{"type":"response_item","payload":{"type":"function_call","call_id":"call_01","name":"shell","arguments":"{}"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_01","output":"ok"}}"#,
            "\n",
        );
        assert!(!has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Codex,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Codex: the `local_shell_call` / `local_shell_call_output` variant
    /// (sandboxed shell tool) resolves the same way.
    #[test]
    fn codex_local_shell_call_pairing_resolves() {
        let transcript = concat!(
            r#"{"type":"response_item","payload":{"type":"local_shell_call","call_id":"call_02"}}"#,
            "\n",
            r#"{"type":"response_item","payload":{"type":"local_shell_call_output","call_id":"call_02","output":"ok"}}"#,
            "\n",
        );
        assert!(!has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Codex,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Grok is explicitly out of scope for cas-7e85 — always `false`,
    /// regardless of transcript content (falls back to the existing
    /// signals.json/mtime path).
    #[test]
    fn grok_in_flight_tool_call_always_false() {
        let transcript = concat!(
            r#"{"type":"response_item","payload":{"type":"function_call","call_id":"call_01"}}"#,
            "\n",
        );
        assert!(!has_in_flight_tool_call(
            Cursor::new(transcript),
            cas_mux::SupervisorCli::Grok,
            IN_FLIGHT_TAIL_LINES,
        ));
    }

    /// Convenience wrapper: missing file fails safe to `false`.
    #[test]
    fn transcript_has_in_flight_tool_call_missing_file_is_false() {
        let missing = Path::new("/tmp/does-not-exist-cas-7e85.jsonl");
        assert!(!transcript_has_in_flight_tool_call(
            missing,
            cas_mux::SupervisorCli::Claude
        ));
    }

    /// End-to-end through the file-reading wrapper, not just the `Read`
    /// core — proves `transcript_has_in_flight_tool_call` actually opens
    /// and parses the file it's given.
    #[test]
    fn transcript_has_in_flight_tool_call_reads_real_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_x","name":"Bash","input":{}}]}}"#,
                "\n",
            ),
        )
        .unwrap();
        assert!(transcript_has_in_flight_tool_call(
            &path,
            cas_mux::SupervisorCli::Claude
        ));
    }

    /// cas-7b23 (GH #2295): the file delivery and `is-wedged` both read. A call
    /// the turn ended without answering is abandoned and releases the worker; a
    /// call opened after that turn end is real and still holds it.
    #[test]
    fn claude_turn_end_releases_an_unanswered_call_but_not_a_later_one_cas_7b23() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("transcript.jsonl");
        let call = |id: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"{id}","name":"mcp__cas__task","input":{{}}}}]}}}}"#
            )
        };
        let turn_end = r#"{"type":"system","subtype":"turn_duration","durationMs":4474000}"#;
        std::fs::write(&path, format!("{}\n{turn_end}\n", call("toolu_stale"))).unwrap();
        assert!(!transcript_has_in_flight_tool_call(
            &path,
            cas_mux::SupervisorCli::Claude
        ));
        std::fs::write(
            &path,
            format!("{}\n{turn_end}\n{}\n", call("toolu_stale"), call("toolu_live")),
        )
        .unwrap();
        assert!(transcript_has_in_flight_tool_call(
            &path,
            cas_mux::SupervisorCli::Claude
        ));
    }
}
