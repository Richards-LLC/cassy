use super::*;
use std::io::Cursor;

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
