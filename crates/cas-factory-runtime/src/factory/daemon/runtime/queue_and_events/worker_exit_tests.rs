use super::{
    ObservedWorkerExit, WORKER_DEATH_CORRELATION_WINDOW, WORKER_DEATH_TAIL_MAX_CHARS,
    closed_death_group, worker_exit_cause, worker_exit_info,
};

/// cas-2ffe (GH #915): the relay's exit cause keeps code and signal
/// apart, and redacts secrets from the harness tail before it leaves the
/// daemon.
// app-test #[test]
pub fn worker_exit_cause_is_structured_and_redacted_cas_2ffe() {
    let cause = worker_exit_cause(
        Some(0),
        Some("  "),
        Some("turn aborted\nOPENAI_API_KEY=sk-abcdef1234567890abcdef1234567890\nbye"),
    );
    assert_eq!(cause.exit_code, Some(0));
    assert_eq!(cause.exit_signal, None, "a blank signal is no signal");
    assert_eq!(cause.status(), "exited with code 0");
    let tail = cause.output_tail.expect("tail");
    assert!(tail.contains("turn aborted") && tail.contains("bye"), "{tail}");
    assert!(!tail.contains("sk-abcdef1234567890abcdef1234567890"), "{tail}");

    let signalled = worker_exit_cause(Some(1), Some("Killed"), None);
    assert_eq!(signalled.status(), "terminated by signal Killed");
    assert_eq!(signalled.output_tail, None);
}

/// cas-b06f (spec-6194 P2.8): a death relay's pane tail carries the
/// worker's last words, not the TUI. Spinner frames, box drawing and
/// status-bar chrome are stripped and the tail is capped well below the
/// ~2.9K-char bodies seen in the cas-447d storm.
// app-test #[test]
pub fn ct2_p2_pane_tail_clean_and_capped_cas_b06f() {
    let mut pane = String::from("╭──────────────────────────╮\n│ > Try \"fix the bug\"     │\n╰──────────────────────────╯\n");
    for frame in ["✻", "✶", "✳", "✢", "·", "✽", "⠋", "⠙", "⠹"] {
        pane.push_str(&format!("{frame} Hullaballooing… (12s · esc to interrupt)\n"));
    }
    pane.push_str("Error: connection reset by peer\nworker exiting\n");
    pane.push_str(&"⠋ Thinking…\n".repeat(200));
    let tail = worker_exit_cause(Some(1), None, Some(&pane))
        .output_tail
        .expect("the real output survives");
    assert!(tail.contains("Error: connection reset by peer"), "{tail}");
    assert!(tail.contains("worker exiting"), "{tail}");
    for glyph in ['✻', '✶', '✳', '✢', '✽', '⠋', '⠙', '⠹', '╭', '│', '╰', '─'] {
        assert!(!tail.contains(glyph), "{glyph:?} survived: {tail}");
    }
    assert!(!tail.contains("Hullaballooing"), "spinner status lines are dropped: {tail}");
    assert!(!tail.contains("Thinking…"), "spinner status lines are dropped: {tail}");
    assert!(
        tail.chars().count() <= WORKER_DEATH_TAIL_MAX_CHARS,
        "capped: {} chars",
        tail.chars().count()
    );
}

/// cas-2ffe (GH #915): the reported shape. Three exits within 1.2 s are
/// one group once the window closes. A later exit starts its own group.
// app-test #[test]
pub fn simultaneous_exits_group_once_the_window_closes_cas_2ffe() {
    let t0 = chrono::Utc::now() - chrono::Duration::seconds(30);
    let exit = |worker: &str, offset_ms: i64| ObservedWorkerExit {
        at: t0 + chrono::Duration::milliseconds(offset_ms),
        worker: worker.to_string(),
        status: "exited with code 0".to_string(),
        death: None,
        recording: false,
    };
    let exits = vec![
        exit("codex-a", 0),
        exit("codex-b", 700),
        exit("codex-c", 1_200),
        exit("codex-d", 20_000),
    ];
    let window = WORKER_DEATH_CORRELATION_WINDOW;

    assert!(
        closed_death_group(&exits, t0 + chrono::Duration::seconds(2), window).is_none(),
        "the window is still open"
    );
    let group = closed_death_group(&exits, chrono::Utc::now(), window).expect("closed");
    assert_eq!(
        group.iter().map(|exit| exit.worker.as_str()).collect::<Vec<_>>(),
        ["codex-a", "codex-b", "codex-c"]
    );
    let rest = &exits[group.len()..];
    let lone = closed_death_group(rest, chrono::Utc::now(), window).expect("closed");
    assert_eq!(lone.len(), 1, "a lone exit is dropped, not flagged");
    assert!(closed_death_group(&[], chrono::Utc::now(), window).is_none());
}


// app-test #[test]
pub fn worker_exit_info_reports_status_and_bounded_tail_without_guessing() {
    let code = worker_exit_info(Some(23), None, Some("last worker line"));
    assert!(code.contains("exited with code 23"), "{code}");
    assert!(code.contains("Last worker PTY output (bounded):"), "{code}");
    assert!(code.contains("last worker line"), "{code}");

    let signal = worker_exit_info(Some(143), Some("Terminated"), None);
    assert!(
        signal.contains("terminated by signal Terminated"),
        "{signal}"
    );
    assert!(
        signal.contains("Last worker PTY output: unavailable"),
        "{signal}"
    );

    let bounded = worker_exit_info(Some(1), None, Some(&"tail".repeat(2_100)));
    assert!(
        bounded.chars().count() < 2_100,
        "worker exit evidence must bound a caller-provided tail"
    );

    let unavailable = worker_exit_info(None, None, None);
    assert!(
        unavailable.contains("exit status unavailable"),
        "{unavailable}"
    );
    assert!(
        !unavailable.contains("exited with code")
            && !unavailable.contains("terminated by signal"),
        "missing child wait status must not be invented: {unavailable}"
    );
}
